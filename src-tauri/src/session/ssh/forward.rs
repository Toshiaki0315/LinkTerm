//! ポートフォワード（ローカル `-L`、SOCKS5 `-D`、リモート `-R`）の待ち受けと中継。

use super::*;

/// ローカルポートフォワードの待ち受けを始める。全部の待ち受けに成功しなければエラー。
pub(super) async fn start_forwards(
    handle: &Arc<Handle<ClientHandler>>,
    forwards: &[LocalForward],
    dynamic_ports: &[u16],
) -> Result<(Vec<tokio::task::JoinHandle<()>>, Vec<std::net::SocketAddr>), TerminalError> {
    let wanted = forwards
        .iter()
        .map(|f| (f.bind_port, ForwardKind::Fixed(f.clone())))
        .chain(dynamic_ports.iter().map(|p| (*p, ForwardKind::Socks)));
    let mut listeners = Vec::new();
    for (bind_port, kind) in wanted {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", bind_port))
            .await
            .map_err(|e| {
                TerminalError::ConnectionFailed(format!(
                    "ポートフォワード 127.0.0.1:{bind_port} を待ち受けできません: {e}"
                ))
            })?;
        listeners.push((listener, kind));
    }
    let mut tasks = Vec::new();
    let mut addrs = Vec::new();
    for (listener, kind) in listeners {
        addrs.push(
            listener
                .local_addr()
                .map_err(|e| TerminalError::io("ポートフォワードの待ち受けアドレスの取得", e))?,
        );
        tasks.push(tokio::spawn(forward_accept_loop(
            listener,
            kind,
            handle.clone(),
        )));
    }
    Ok((tasks, addrs))
}

/// リモートフォワードをサーバーに要求し、中継先を登録する。サーバーが拒否したらエラー。
/// 戻り値は、サーバー側で実際に待ち受けているポート（設定の順）。
pub(super) async fn start_remote_forwards(
    handle: &Handle<ClientHandler>,
    forwards: &[RemoteForward],
    table: &RemoteTable,
) -> Result<Vec<u16>, TerminalError> {
    // 1つでも不正な指定があれば、サーバーへは何も要求しない。
    let addresses = forwards
        .iter()
        .map(|f| remote_bind_address(f.bind_address.as_deref()))
        .collect::<Result<Vec<_>, _>>()?;
    let mut ports = Vec::new();
    for (forward, address) in forwards.iter().zip(addresses) {
        let granted = handle
            .tcpip_forward(address, u32::from(forward.bind_port))
            .await
            .map_err(|e| {
                TerminalError::ConnectionFailed(format!(
                    "サーバーがリモートフォワード（ポート {}）を許可しませんでした: {e}",
                    forward.bind_port
                ))
            })?;
        // ポート 0 を指定したときは、サーバーが割り当てたポートが返る。
        let actual = if forward.bind_port == 0 {
            granted
        } else {
            u32::from(forward.bind_port)
        };
        if let Ok(mut t) = table.lock() {
            t.insert(actual, (forward.dest_host.clone(), forward.dest_port));
        }
        ports.push(u16::try_from(actual).unwrap_or(forward.bind_port));
    }
    Ok(ports)
}

/// 待ち受けの種類。
#[derive(Clone)]
pub(super) enum ForwardKind {
    /// 決まった転送先へ中継する（`-L`）。
    Fixed(LocalForward),
    /// SOCKS5 で要求された転送先へ中継する（`-D`）。
    Socks,
}

/// SOCKS5 のあいさつを待つ最長時間（応答しないクライアントで資源を占有されないように）。
pub(super) const SOCKS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// 接続を受け付け、1接続ごとにSSHのdirect-tcpipチャネルへ中継する。
/// このタスクが止まると、`JoinSet` の破棄で中継中の接続もまとめて止まる。
pub(super) async fn forward_accept_loop(
    listener: tokio::net::TcpListener,
    kind: ForwardKind,
    handle: Arc<Handle<ClientHandler>>,
) {
    let mut connections = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let Ok((socket, peer)) = accepted else { break };
                connections.spawn(relay_connection(
                    socket,
                    peer.port(),
                    kind.clone(),
                    handle.clone(),
                ));
            }
            // 終わった接続のタスクを回収する。
            Some(_) = connections.join_next(), if !connections.is_empty() => {}
        }
    }
}

/// 1接続分の中継。転送先に繋がらなければ、この接続だけを閉じる。
pub(super) async fn relay_connection(
    mut socket: tokio::net::TcpStream,
    peer_port: u16,
    kind: ForwardKind,
    handle: Arc<Handle<ClientHandler>>,
) {
    let (host, port, socks) = match kind {
        ForwardKind::Fixed(f) => (f.dest_host, f.dest_port, false),
        ForwardKind::Socks => {
            let request =
                tokio::time::timeout(SOCKS_HANDSHAKE_TIMEOUT, socks::accept_request(&mut socket))
                    .await;
            match request {
                Ok(Ok((host, port))) => (host, port, true),
                _ => return,
            }
        }
    };
    let opened = handle
        .channel_open_direct_tcpip(
            host.as_str(),
            u32::from(port),
            "127.0.0.1",
            u32::from(peer_port),
        )
        .await;
    let channel = match opened {
        Ok(channel) => channel,
        Err(_) => {
            if socks {
                let _ = socks::send_reply(&mut socket, socks::Reply::ConnectionRefused).await;
            }
            return;
        }
    };
    if socks
        && socks::send_reply(&mut socket, socks::Reply::Succeeded)
            .await
            .is_err()
    {
        return;
    }
    let mut stream = channel.into_stream();
    let _ = tokio::io::copy_bidirectional(&mut socket, &mut stream).await;
}
