use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use russh::ChannelOpenFailure;
use russh::keys::{Algorithm, PrivateKey, ssh_key::LineEnding};
use russh::server::{self, Auth, Msg, Server as _, Session, VerifiedPublicKey};
use russh::{Channel, ChannelId, Pty};
use tokio::net::TcpListener;
use tokio::time::timeout;
use zeroize::Zeroizing;

use super::*;
use crate::session::{HostKeyApprover, InMemoryKnownHosts, KnownHostsStore};

#[derive(Default)]
struct ServerState {
    /// 以降のデータを処理しない（受け取るのをやめたサーバーの再現）。
    stalled: std::sync::atomic::AtomicBool,
    window: Mutex<Option<(u32, u32)>>,
    pty_requested: Mutex<bool>,
    /// 受けた direct-tcpip（踏み台としての転送）要求 `(host, port)`。
    direct: Mutex<Vec<(String, u32)>>,
    /// 転送用のチャネル。シェルのエコー処理の対象にしない。
    forwarded: Mutex<std::collections::HashSet<ChannelId>>,
    /// パスワード認証の試行回数（踏み台にパスワードが送られていないことの確認用）。
    password_attempts: std::sync::atomic::AtomicUsize,
    /// 受けた tcpip-forward 要求 `(address, port)`。
    remote_requests: Mutex<Vec<(String, u32)>>,
    /// サーバー側で実際に待ち受けたポート。
    remote_listen: Mutex<Vec<u16>>,
    /// 要求を受けたサブシステム名。
    subsystems: Mutex<Vec<String>>,
    /// サブシステム要求を拒否する。
    reject_subsystem: std::sync::atomic::AtomicBool,
    /// エージェント転送を要求されたか。
    agent_requested: std::sync::atomic::AtomicBool,
    /// 転送されたエージェントのチャネルで、手元のソケットから返ってきたデータ。
    agent_reply: Mutex<Option<Vec<u8>>>,
    /// エージェント転送を受けたあと、転送先のチャネルを開こうとするか（試験用）。
    open_agent_channel: std::sync::atomic::AtomicBool,
    /// PTY の要求で受けた端末の種類（TERM）。
    pty_term: Mutex<Option<String>>,
    /// 指定すると、`sftp` サブシステムでこのフォルダーを根にした本物の SFTP サーバーを動かす。
    sftp_root: Mutex<Option<PathBuf>>,
    /// SFTP 用に預かったセッションのチャネル。
    sftp_channels: Mutex<std::collections::HashMap<ChannelId, Channel<Msg>>>,
}

#[derive(Clone)]
struct MockServer {
    state: Arc<ServerState>,
    authorized_key: Option<russh::keys::PublicKey>,
    /// 踏み台としての転送（direct-tcpip）を許可するか。
    allow_forwarding: bool,
}

impl server::Server for MockServer {
    type Handler = Self;
    fn new_client(&mut self, _: Option<std::net::SocketAddr>) -> Self {
        self.clone()
    }
}

impl server::Handler for MockServer {
    type Error = russh::Error;

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        self.state
            .password_attempts
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if user == "alice" && password == "secret" {
            Ok(Auth::Accept)
        } else {
            Ok(Auth::reject())
        }
    }

    async fn auth_publickey(
        &mut self,
        user: &str,
        key: VerifiedPublicKey<'_>,
    ) -> Result<Auth, Self::Error> {
        match &self.authorized_key {
            Some(k) if user == "alice" && k == key.public_key => Ok(Auth::Accept),
            _ => Ok(Auth::reject()),
        }
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: server::ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        if self.state.sftp_root.lock().unwrap().is_some() {
            self.state
                .sftp_channels
                .lock()
                .unwrap()
                .insert(channel.id(), channel);
        }
        reply.accept().await;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn channel_open_direct_tcpip(
        &mut self,
        channel: Channel<Msg>,
        host_to_connect: &str,
        port_to_connect: u32,
        _originator_address: &str,
        _originator_port: u32,
        reply: server::ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.state
            .direct
            .lock()
            .unwrap()
            .push((host_to_connect.to_owned(), port_to_connect));
        self.state.forwarded.lock().unwrap().insert(channel.id());
        if !self.allow_forwarding {
            reply
                .reject(ChannelOpenFailure::AdministrativelyProhibited)
                .await;
            return Ok(());
        }
        match tokio::net::TcpStream::connect((host_to_connect, port_to_connect as u16)).await {
            Ok(mut tcp) => {
                reply.accept().await;
                tokio::spawn(async move {
                    let mut stream = channel.into_stream();
                    let _ = tokio::io::copy_bidirectional(&mut stream, &mut tcp).await;
                });
            }
            Err(_) => reply.reject(ChannelOpenFailure::ConnectFailed).await,
        }
        Ok(())
    }

    async fn tcpip_forward(
        &mut self,
        address: &str,
        port: &mut u32,
        session: &mut Session,
    ) -> Result<bool, Self::Error> {
        self.state
            .remote_requests
            .lock()
            .unwrap()
            .push((address.to_owned(), *port));
        if !self.allow_forwarding {
            return Ok(false);
        }
        let Ok(listener) = TcpListener::bind(("127.0.0.1", *port as u16)).await else {
            return Ok(false);
        };
        *port = u32::from(listener.local_addr().unwrap().port());
        self.state.remote_listen.lock().unwrap().push(*port as u16);
        let handle = session.handle();
        let state = self.state.clone();
        let address = address.to_owned();
        let connected_port = *port;
        tokio::spawn(async move {
            while let Ok((mut tcp, peer)) = listener.accept().await {
                let handle = handle.clone();
                let state = state.clone();
                let address = address.clone();
                tokio::spawn(async move {
                    let Ok(channel) = handle
                        .channel_open_forwarded_tcpip(
                            address,
                            connected_port,
                            "127.0.0.1",
                            u32::from(peer.port()),
                        )
                        .await
                    else {
                        return;
                    };
                    state.forwarded.lock().unwrap().insert(channel.id());
                    let mut stream = channel.into_stream();
                    let _ = tokio::io::copy_bidirectional(&mut stream, &mut tcp).await;
                });
            }
        });
        Ok(true)
    }

    async fn pty_request(
        &mut self,
        channel: ChannelId,
        term: &str,
        col: u32,
        row: u32,
        _pw: u32,
        _ph: u32,
        _modes: &[(Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        *self.state.pty_requested.lock().unwrap() = true;
        *self.state.pty_term.lock().unwrap() = Some(term.to_owned());
        *self.state.window.lock().unwrap() = Some((col, row));
        session.channel_success(channel)
    }

    async fn shell_request(
        &mut self,
        channel: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)?;
        session.data(channel, b"welcome\r\n".to_vec())
    }

    async fn agent_request(
        &mut self,
        channel: ChannelId,
        session: &mut Session,
    ) -> Result<bool, Self::Error> {
        self.state
            .agent_requested
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = channel;
        if self
            .state
            .open_agent_channel
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            // サーバーから、エージェント用のチャネルを開き、データを送って、返事を記録する。
            let handle = session.handle();
            let state = self.state.clone();
            tokio::spawn(async move {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let Ok(channel) = handle.channel_open_agent().await else {
                    return;
                };
                let mut stream = channel.into_stream();
                if stream.write_all(b"ping").await.is_err() {
                    return;
                }
                let mut buf = [0u8; 4];
                if stream.read_exact(&mut buf).await.is_ok() {
                    *state.agent_reply.lock().unwrap() = Some(buf.to_vec());
                }
            });
        }
        Ok(true)
    }

    async fn subsystem_request(
        &mut self,
        channel: ChannelId,
        name: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.state.subsystems.lock().unwrap().push(name.to_owned());
        let root = self.state.sftp_root.lock().unwrap().clone();
        if let (Some(root), "sftp") = (root, name) {
            let channel = self.state.sftp_channels.lock().unwrap().remove(&channel);
            if let Some(channel) = channel {
                // この後のデータは SFTP のストリームが処理する（エコーしない）。
                self.state.forwarded.lock().unwrap().insert(channel.id());
                session.channel_success(channel.id())?;
                russh_sftp::server::run(
                    channel.into_stream(),
                    crate::sftp_e2e_tests::DirServer::new(root),
                )
                .await;
                return Ok(());
            }
        }
        if self
            .state
            .reject_subsystem
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            session.channel_failure(channel)
        } else {
            // この試験のサーバーは、受け取ったデータをそのまま返す（SFTP の代わり）。
            session.channel_success(channel)
        }
    }

    async fn window_change_request(
        &mut self,
        _channel: ChannelId,
        col: u32,
        row: u32,
        _pw: u32,
        _ph: u32,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        *self.state.window.lock().unwrap() = Some((col, row));
        Ok(())
    }

    async fn data(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if self.state.forwarded.lock().unwrap().contains(&channel) {
            // 転送チャネルのデータは、チャネルのストリーム側が処理する。
            return Ok(());
        }
        if self.state.stalled.load(std::sync::atomic::Ordering::SeqCst) {
            // 受け取るのをやめたサーバー（以降、何も処理しない）。
            std::future::pending::<()>().await;
        }
        if data == b"stall" {
            self.state
                .stalled
                .store(true, std::sync::atomic::Ordering::SeqCst);
            return Ok(());
        }
        if data == b"drop" {
            // 接続を異常切断する（チャネルのCloseを送らない）。
            return Err(russh::Error::Disconnect);
        }
        if data == b"exit\n" {
            session.eof(channel)?;
            session.close(channel)?;
        } else {
            session.data(channel, data.to_vec())?;
        }
        Ok(())
    }
}

struct Harness {
    port: u16,
    state: Arc<ServerState>,
    host_fingerprint: String,
}

async fn start_server(authorized_key: Option<russh::keys::PublicKey>) -> Harness {
    start_server_with(authorized_key, false).await
}

async fn start_server_with(
    authorized_key: Option<russh::keys::PublicKey>,
    allow_forwarding: bool,
) -> Harness {
    let host_key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
    let host_fingerprint = host_key
        .public_key()
        .fingerprint(russh::keys::HashAlg::Sha256)
        .to_string();
    let config = Arc::new(server::Config {
        keys: vec![host_key],
        auth_rejection_time: Duration::from_millis(1),
        auth_rejection_time_initial: Some(Duration::from_millis(0)),
        ..Default::default()
    });
    let state = Arc::new(ServerState::default());
    let mut srv = MockServer {
        state: state.clone(),
        authorized_key,
        allow_forwarding,
    };
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = srv.run_on_socket(config, &listener).await;
    });
    Harness {
        port,
        state,
        host_fingerprint,
    }
}

struct Approve(bool);

#[async_trait]
impl HostKeyApprover for Approve {
    async fn approve_unknown(&self, _: &str, _: u16, _: &str) -> bool {
        self.0
    }
}

fn config(port: u16, auth: SshAuth) -> SshConfig {
    SshConfig {
        host: "127.0.0.1".into(),
        port,
        username: "alice".into(),
        auth,
        size: TerminalSize::new(80, 24).unwrap(),
        term: "xterm-256color".into(),
        keepalive_interval: Some(Duration::from_secs(30)),
        connect_timeout: Duration::from_secs(10),
        jump_hosts: vec![],
        forwards: vec![],
        dynamic_forwards: vec![],
        remote_forwards: vec![],
        agent_forwarding: false,
        agent_socket: None,
    }
}

fn password(p: &str) -> SshAuth {
    SshAuth::Password(Zeroizing::new(p.into()))
}

async fn connect(
    h: &Harness,
    auth: SshAuth,
    hosts: Arc<InMemoryKnownHosts>,
    approve: bool,
) -> Result<SshSession, TerminalError> {
    SshSession::connect(config(h.port, auth), hosts, Arc::new(Approve(approve))).await
}

async fn read_until(s: &mut SshSession, needle: &str) -> String {
    let mut out = Vec::new();
    let r = timeout(Duration::from_secs(5), async {
        while let Some(c) = s.read().await.unwrap() {
            out.extend(c);
            if String::from_utf8_lossy(&out).contains(needle) {
                break;
            }
        }
    })
    .await;
    assert!(
        r.is_ok(),
        "タイムアウト: {:?}",
        String::from_utf8_lossy(&out)
    );
    String::from_utf8_lossy(&out).into_owned()
}

#[tokio::test]
async fn password_login_echo_and_pty() {
    let h = start_server(None).await;
    let hosts = Arc::new(InMemoryKnownHosts::default());
    let mut s = connect(&h, password("secret"), hosts.clone(), true)
        .await
        .unwrap();
    read_until(&mut s, "welcome").await;
    s.write(b"ping\n").await.unwrap();
    read_until(&mut s, "ping").await;
    assert!(*h.state.pty_requested.lock().unwrap());
    assert_eq!(*h.state.window.lock().unwrap(), Some((80, 24)));
    // 承認されたホスト鍵が保存される
    assert_eq!(
        hosts.lookup("127.0.0.1", h.port).unwrap().as_deref(),
        Some(h.host_fingerprint.as_str())
    );
    s.close().await.unwrap();
}

#[tokio::test]
async fn wrong_password_is_authentication_failure() {
    let h = start_server(None).await;
    let r = connect(
        &h,
        password("wrong"),
        Arc::new(InMemoryKnownHosts::default()),
        true,
    )
    .await;
    assert!(matches!(r, Err(TerminalError::AuthenticationFailed(_))));
}

#[tokio::test]
async fn unapproved_unknown_host_is_rejected() {
    let h = start_server(None).await;
    let hosts = Arc::new(InMemoryKnownHosts::default());
    let r = connect(&h, password("secret"), hosts.clone(), false).await;
    assert!(matches!(r, Err(TerminalError::HostKeyRejected(_))));
    assert!(hosts.lookup("127.0.0.1", h.port).unwrap().is_none());
}

#[tokio::test]
async fn changed_host_key_is_rejected_even_if_user_would_approve() {
    let h = start_server(None).await;
    let hosts = Arc::new(InMemoryKnownHosts::default());
    hosts.save("127.0.0.1", h.port, "SHA256:other").unwrap();
    let r = connect(&h, password("secret"), hosts, true).await;
    assert!(matches!(r, Err(TerminalError::HostKeyRejected(_))));
}

#[tokio::test]
async fn resize_sends_window_change() {
    let h = start_server(None).await;
    let mut s = connect(
        &h,
        password("secret"),
        Arc::new(InMemoryKnownHosts::default()),
        true,
    )
    .await
    .unwrap();
    s.resize(TerminalSize::new(132, 43).unwrap()).await.unwrap();
    // サーバー側の反映を待つ
    let r = timeout(Duration::from_secs(5), async {
        while *h.state.window.lock().unwrap() != Some((132, 43)) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert!(r.is_ok());
}

#[tokio::test]
async fn read_ends_when_remote_closes_channel() {
    let h = start_server(None).await;
    let mut s = connect(
        &h,
        password("secret"),
        Arc::new(InMemoryKnownHosts::default()),
        true,
    )
    .await
    .unwrap();
    s.write(b"exit\n").await.unwrap();
    let r = timeout(Duration::from_secs(5), async {
        while s.read().await.unwrap().is_some() {}
    })
    .await;
    assert!(r.is_ok());
    assert!(matches!(s.write(b"x").await, Err(TerminalError::Closed)));
}

#[tokio::test]
async fn close_is_idempotent_and_blocks_further_use() {
    let h = start_server(None).await;
    let mut s = connect(
        &h,
        password("secret"),
        Arc::new(InMemoryKnownHosts::default()),
        true,
    )
    .await
    .unwrap();
    s.close().await.unwrap();
    s.close().await.unwrap();
    assert!(matches!(s.write(b"x").await, Err(TerminalError::Closed)));
    assert!(matches!(
        s.resize(TerminalSize::new(80, 24).unwrap()).await,
        Err(TerminalError::Closed)
    ));
}

fn write_key(dir: &std::path::Path, key: &PrivateKey) -> PathBuf {
    let path = dir.join("id_ed25519");
    std::fs::write(&path, key.to_openssh(LineEnding::LF).unwrap()).unwrap();
    path
}

#[tokio::test]
async fn private_key_login() {
    let user_key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
    let dir = std::env::temp_dir().join(format!("linkterm-ssh-key-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = write_key(&dir, &user_key);

    let h = start_server(Some(user_key.public_key().clone())).await;
    let mut s = connect(
        &h,
        SshAuth::PrivateKey {
            path: path.clone(),
            passphrase: None,
        },
        Arc::new(InMemoryKnownHosts::default()),
        true,
    )
    .await
    .unwrap();
    read_until(&mut s, "welcome").await;

    // 別の鍵では認証できない
    let other = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
    let other_path = dir.join("other");
    std::fs::write(&other_path, other.to_openssh(LineEnding::LF).unwrap()).unwrap();
    let r = connect(
        &h,
        SshAuth::PrivateKey {
            path: other_path,
            passphrase: None,
        },
        Arc::new(InMemoryKnownHosts::default()),
        true,
    )
    .await;
    assert!(matches!(r, Err(TerminalError::AuthenticationFailed(_))));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn missing_key_file_is_authentication_error_with_context() {
    let h = start_server(None).await;
    let r = connect(
        &h,
        SshAuth::PrivateKey {
            path: "/nonexistent/key".into(),
            passphrase: None,
        },
        Arc::new(InMemoryKnownHosts::default()),
        true,
    )
    .await;
    match r {
        Err(TerminalError::AuthenticationFailed(m)) => assert!(m.contains("/nonexistent/key")),
        other => panic!("unexpected: {:?}", other.err()),
    }
}

#[tokio::test]
async fn connection_refused_is_connection_failed() {
    // 使われていないポートを確保してから解放する
    let l = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = l.local_addr().unwrap().port();
    drop(l);
    let r = SshSession::connect(
        config(port, password("secret")),
        Arc::new(InMemoryKnownHosts::default()),
        Arc::new(Approve(true)),
    )
    .await;
    assert!(matches!(r, Err(TerminalError::ConnectionFailed(_))));
}

#[tokio::test]
async fn a_server_that_accepts_but_never_answers_times_out() {
    // TCP は受け付けるが、SSH のあいさつを返さないサーバー。
    let l = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = l.local_addr().unwrap().port();
    let silent = tokio::spawn(async move {
        let _held = l.accept().await;
        std::future::pending::<()>().await;
    });
    let mut cfg = config(port, password("secret"));
    cfg.connect_timeout = Duration::from_millis(200);
    let r = tokio::time::timeout(
        Duration::from_secs(5),
        SshSession::connect(
            cfg,
            Arc::new(InMemoryKnownHosts::default()),
            Arc::new(Approve(true)),
        ),
    )
    .await
    .expect("接続の試みが終わらない");
    match r {
        Err(TerminalError::ConnectionFailed(m)) => assert!(m.contains("応答"), "{m}"),
        Err(e) => panic!("{e}"),
        Ok(_) => panic!("接続できてしまった"),
    }
    silent.abort();
}

#[tokio::test]
async fn abrupt_disconnect_is_reported_as_an_error_not_a_clean_eof() {
    let h = start_server(None).await;
    let mut s = connect(
        &h,
        password("secret"),
        Arc::new(InMemoryKnownHosts::default()),
        true,
    )
    .await
    .unwrap();
    s.write(b"drop").await.unwrap();
    let r = timeout(Duration::from_secs(5), async {
        loop {
            match s.read().await {
                Ok(Some(_)) => continue,
                other => return other,
            }
        }
    })
    .await
    .expect("タイムアウト");
    assert!(
        matches!(r, Err(TerminalError::Disconnected(_))),
        "予期しない切断はエラーとして伝わるべき: {r:?}"
    );
}

// ---- 踏み台（ProxyJump） ----

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("linkterm-jump-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// 鍵を作り、秘密鍵ファイルのパスと公開鍵を返す。
fn new_key(dir: &std::path::Path, file: &str) -> (PathBuf, russh::keys::PublicKey) {
    let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
    let path = dir.join(file);
    std::fs::write(&path, key.to_openssh(LineEnding::LF).unwrap()).unwrap();
    (path, key.public_key().clone())
}

fn jump(h: &Harness, identity: Option<&PathBuf>) -> JumpHost {
    JumpHost {
        host: "127.0.0.1".into(),
        port: h.port,
        username: "alice".into(),
        identity_files: identity.cloned().into_iter().collect(),
    }
}

async fn connect_via(
    target: &Harness,
    jumps: Vec<JumpHost>,
    auth: SshAuth,
    hosts: Arc<InMemoryKnownHosts>,
    approve: bool,
) -> Result<SshSession, TerminalError> {
    let mut cfg = config(target.port, auth);
    cfg.jump_hosts = jumps;
    SshSession::connect(cfg, hosts, Arc::new(Approve(approve))).await
}

#[tokio::test]
async fn connects_through_a_jump_host_without_sending_the_password_to_it() {
    let dir = temp_dir("basic");
    let (key_path, public) = new_key(&dir, "jump_key");
    let target = start_server(None).await;
    let bastion = start_server_with(Some(public), true).await;
    let hosts = Arc::new(InMemoryKnownHosts::default());
    let mut s = connect_via(
        &target,
        vec![jump(&bastion, Some(&key_path))],
        password("secret"),
        hosts.clone(),
        true,
    )
    .await
    .unwrap();
    read_until(&mut s, "welcome").await;
    s.write(b"ping\n").await.unwrap();
    read_until(&mut s, "ping").await;

    // 目的のホストへは、踏み台の転送を通って接続している。
    assert_eq!(
        *bastion.state.direct.lock().unwrap(),
        vec![("127.0.0.1".to_string(), target.port as u32)]
    );
    // 踏み台にはパスワード認証を試みていない（目的のホストのパスワードを漏らさない）。
    assert_eq!(
        bastion
            .state
            .password_attempts
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    // 各ホストの鍵がそれぞれ確認・保存されている。
    assert_eq!(
        hosts.lookup("127.0.0.1", bastion.port).unwrap().as_deref(),
        Some(bastion.host_fingerprint.as_str())
    );
    assert_eq!(
        hosts.lookup("127.0.0.1", target.port).unwrap().as_deref(),
        Some(target.host_fingerprint.as_str())
    );
    s.close().await.unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn chains_through_multiple_jump_hosts_in_order() {
    let dir = temp_dir("chain");
    let (key_path, public) = new_key(&dir, "jump_key");
    let target = start_server(None).await;
    let second = start_server_with(Some(public.clone()), true).await;
    let first = start_server_with(Some(public), true).await;
    let mut s = connect_via(
        &target,
        vec![
            jump(&first, Some(&key_path)),
            jump(&second, Some(&key_path)),
        ],
        password("secret"),
        Arc::new(InMemoryKnownHosts::default()),
        true,
    )
    .await
    .unwrap();
    read_until(&mut s, "welcome").await;
    assert_eq!(
        *first.state.direct.lock().unwrap(),
        vec![("127.0.0.1".to_string(), second.port as u32)]
    );
    assert_eq!(
        *second.state.direct.lock().unwrap(),
        vec![("127.0.0.1".to_string(), target.port as u32)]
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn the_targets_private_key_is_also_tried_on_the_jump_host() {
    let dir = temp_dir("samekey");
    let (key_path, public) = new_key(&dir, "shared_key");
    let target = start_server(Some(public.clone())).await;
    let bastion = start_server_with(Some(public), true).await;
    let mut s = connect_via(
        &target,
        vec![jump(&bastion, None)], // 踏み台には鍵を指定していない
        SshAuth::PrivateKey {
            path: key_path,
            passphrase: None,
        },
        Arc::new(InMemoryKnownHosts::default()),
        true,
    )
    .await
    .unwrap();
    read_until(&mut s, "welcome").await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn jump_host_authentication_failure_names_the_jump_host_and_never_contacts_the_target() {
    let dir = temp_dir("authfail");
    let (key_path, _unauthorized) = new_key(&dir, "wrong_key");
    let (_, other_public) = new_key(&dir, "other_key");
    let target = start_server(None).await;
    let bastion = start_server_with(Some(other_public), true).await;
    let r = connect_via(
        &target,
        vec![jump(&bastion, Some(&key_path))],
        password("secret"),
        Arc::new(InMemoryKnownHosts::default()),
        true,
    )
    .await;
    match r {
        Err(TerminalError::AuthenticationFailed(m)) => {
            assert!(m.contains("踏み台"), "{m}");
            assert!(m.contains(&bastion.port.to_string()), "{m}");
        }
        other => panic!("unexpected: {:?}", other.err()),
    }
    assert!(target.state.direct.lock().unwrap().is_empty());
    assert_eq!(
        target
            .state
            .password_attempts
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn a_jump_host_that_forbids_forwarding_is_reported() {
    let dir = temp_dir("noforward");
    let (key_path, public) = new_key(&dir, "jump_key");
    let target = start_server(None).await;
    let bastion = start_server_with(Some(public), false).await;
    let r = connect_via(
        &target,
        vec![jump(&bastion, Some(&key_path))],
        password("secret"),
        Arc::new(InMemoryKnownHosts::default()),
        true,
    )
    .await;
    match r {
        Err(TerminalError::ConnectionFailed(m)) => {
            assert!(m.contains("踏み台"), "{m}");
            assert!(m.contains("転送"), "{m}");
        }
        other => panic!("unexpected: {:?}", other.err()),
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn an_unreachable_jump_host_is_a_connection_failure_mentioning_it() {
    let l = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let dead_port = l.local_addr().unwrap().port();
    drop(l);
    let target = start_server(None).await;
    let r = connect_via(
        &target,
        vec![JumpHost {
            host: "127.0.0.1".into(),
            port: dead_port,
            username: "alice".into(),
            identity_files: vec![],
        }],
        password("secret"),
        Arc::new(InMemoryKnownHosts::default()),
        true,
    )
    .await;
    match r {
        Err(TerminalError::ConnectionFailed(m)) => {
            assert!(m.contains(&dead_port.to_string()), "{m}")
        }
        other => panic!("unexpected: {:?}", other.err()),
    }
}

#[tokio::test]
async fn an_unapproved_jump_host_key_stops_the_connection_before_the_target() {
    let dir = temp_dir("hostkey");
    let (key_path, public) = new_key(&dir, "jump_key");
    let target = start_server(None).await;
    let bastion = start_server_with(Some(public), true).await;
    let hosts = Arc::new(InMemoryKnownHosts::default());
    let r = connect_via(
        &target,
        vec![jump(&bastion, Some(&key_path))],
        password("secret"),
        hosts.clone(),
        false,
    )
    .await;
    match r {
        Err(TerminalError::HostKeyRejected(m)) => {
            assert!(m.contains(&bastion.port.to_string()), "{m}")
        }
        other => panic!("unexpected: {:?}", other.err()),
    }
    assert!(hosts.lookup("127.0.0.1", target.port).unwrap().is_none());
    assert!(bastion.state.direct.lock().unwrap().is_empty());
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn a_changed_host_key_on_a_jump_host_is_rejected() {
    let dir = temp_dir("hostkey-changed");
    let (key_path, public) = new_key(&dir, "jump_key");
    let target = start_server(None).await;
    let bastion = start_server_with(Some(public), true).await;
    let hosts = Arc::new(InMemoryKnownHosts::default());
    hosts
        .save("127.0.0.1", bastion.port, "SHA256:other")
        .unwrap();
    let r = connect_via(
        &target,
        vec![jump(&bastion, Some(&key_path))],
        password("secret"),
        hosts,
        true,
    )
    .await;
    assert!(matches!(r, Err(TerminalError::HostKeyRejected(_))));
    let _ = std::fs::remove_dir_all(dir);
}

// ---- ローカルポートフォワード (-L) ----

async fn echo_server() -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            tokio::spawn(async move {
                let (mut r, mut w) = sock.split();
                let _ = tokio::io::copy(&mut r, &mut w).await;
            });
        }
    });
    port
}

fn forward(bind_port: u16, dest_port: u16) -> LocalForward {
    LocalForward {
        bind_port,
        dest_host: "127.0.0.1".into(),
        dest_port,
    }
}

async fn connect_with_forwards(
    h: &Harness,
    forwards: Vec<LocalForward>,
) -> Result<SshSession, TerminalError> {
    let mut cfg = config(h.port, password("secret"));
    cfg.forwards = forwards;
    SshSession::connect(
        cfg,
        Arc::new(InMemoryKnownHosts::default()),
        Arc::new(Approve(true)),
    )
    .await
}

#[tokio::test]
async fn local_forward_relays_tcp_through_the_ssh_connection() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let echo = echo_server().await;
    let h = start_server_with(None, true).await;
    let mut s = connect_with_forwards(&h, vec![forward(0, echo)])
        .await
        .unwrap();
    let ports = s.forward_ports();
    assert_eq!(ports.len(), 1);

    let mut client = tokio::net::TcpStream::connect(("127.0.0.1", ports[0]))
        .await
        .unwrap();
    client.write_all(b"hello").await.unwrap();
    let mut buf = [0u8; 5];
    timeout(Duration::from_secs(5), client.read_exact(&mut buf))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&buf, b"hello");
    assert_eq!(
        *h.state.direct.lock().unwrap(),
        vec![("127.0.0.1".to_string(), echo as u32)]
    );
    s.close().await.unwrap();
}

#[tokio::test]
async fn local_forward_handles_several_connections_and_forwards() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (e1, e2) = (echo_server().await, echo_server().await);
    let h = start_server_with(None, true).await;
    let s = connect_with_forwards(&h, vec![forward(0, e1), forward(0, e2)])
        .await
        .unwrap();
    let ports = s.forward_ports();
    assert_eq!(ports.len(), 2);
    for (i, port) in ports.iter().enumerate() {
        for _ in 0..2 {
            let mut c = tokio::net::TcpStream::connect(("127.0.0.1", *port))
                .await
                .unwrap();
            let msg = format!("m{i}");
            c.write_all(msg.as_bytes()).await.unwrap();
            let mut buf = vec![0u8; msg.len()];
            timeout(Duration::from_secs(5), c.read_exact(&mut buf))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(buf, msg.as_bytes());
        }
    }
}

#[tokio::test]
async fn local_forward_listens_on_loopback_only() {
    let echo = echo_server().await;
    let h = start_server_with(None, true).await;
    let s = connect_with_forwards(&h, vec![forward(0, echo)])
        .await
        .unwrap();
    // 127.0.0.1 では繋がる。ワイルドカードで待ち受けていれば、他のIPでも同じポートで繋がってしまう。
    let port = s.forward_ports()[0];
    assert!(
        tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_ok()
    );
    assert!(s.forward_addrs().iter().all(|a| a.ip().is_loopback()));
}

#[tokio::test]
async fn local_forward_bind_failure_names_the_port() {
    let echo = echo_server().await;
    let busy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let busy_port = busy.local_addr().unwrap().port();
    let h = start_server_with(None, true).await;
    match connect_with_forwards(&h, vec![forward(busy_port, echo)]).await {
        Err(TerminalError::ConnectionFailed(m)) => {
            assert!(m.contains(&busy_port.to_string()), "{m}")
        }
        other => panic!("{:?}", other.err()),
    }
}

#[tokio::test]
async fn local_forward_stops_when_the_session_closes() {
    let echo = echo_server().await;
    let h = start_server_with(None, true).await;
    let mut s = connect_with_forwards(&h, vec![forward(0, echo)])
        .await
        .unwrap();
    let port = s.forward_ports()[0];
    s.close().await.unwrap();
    timeout(Duration::from_secs(5), async {
        while tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_ok()
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("待ち受けが閉じない");
}

#[tokio::test]
async fn local_forward_to_an_unreachable_destination_closes_only_that_connection() {
    use tokio::io::AsyncReadExt;
    let h = start_server_with(None, true).await;
    // 何も待ち受けていないポート
    let dead = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let s = connect_with_forwards(&h, vec![forward(0, dead)])
        .await
        .unwrap();
    let mut c = tokio::net::TcpStream::connect(("127.0.0.1", s.forward_ports()[0]))
        .await
        .unwrap();
    let mut buf = [0u8; 1];
    let n = timeout(Duration::from_secs(5), c.read(&mut buf))
        .await
        .unwrap()
        .unwrap_or(0);
    assert_eq!(n, 0);
    // セッションは生きている
    assert!(
        tokio::net::TcpStream::connect(("127.0.0.1", s.forward_ports()[0]))
            .await
            .is_ok()
    );
}

// ---- ダイナミックフォワード (-D, SOCKS5) ----

async fn connect_with_socks(h: &Harness) -> SshSession {
    let mut cfg = config(h.port, password("secret"));
    cfg.dynamic_forwards = vec![0];
    SshSession::connect(
        cfg,
        Arc::new(InMemoryKnownHosts::default()),
        Arc::new(Approve(true)),
    )
    .await
    .unwrap()
}

/// SOCKS5 で `target_port` の 127.0.0.1 へ CONNECT を依頼し、応答コードと接続を返す。
async fn socks_connect(proxy: u16, target_port: u16) -> (u8, tokio::net::TcpStream) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut c = tokio::net::TcpStream::connect(("127.0.0.1", proxy))
        .await
        .unwrap();
    c.write_all(&[5, 1, 0]).await.unwrap();
    let mut sel = [0u8; 2];
    c.read_exact(&mut sel).await.unwrap();
    assert_eq!(sel, [5, 0]);
    let mut req = vec![5, 1, 0, 3, 9];
    req.extend_from_slice(b"127.0.0.1");
    req.extend_from_slice(&target_port.to_be_bytes());
    c.write_all(&req).await.unwrap();
    let mut rep = [0u8; 10];
    timeout(Duration::from_secs(5), c.read_exact(&mut rep))
        .await
        .unwrap()
        .unwrap();
    (rep[1], c)
}

#[tokio::test]
async fn socks_proxy_relays_to_the_requested_destination() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let echo = echo_server().await;
    let h = start_server_with(None, true).await;
    let mut s = connect_with_socks(&h).await;
    let proxy = s.forward_ports()[0];
    assert!(s.forward_addrs()[0].ip().is_loopback());

    let (code, mut c) = socks_connect(proxy, echo).await;
    assert_eq!(code, 0);
    c.write_all(b"via socks").await.unwrap();
    let mut buf = [0u8; 9];
    timeout(Duration::from_secs(5), c.read_exact(&mut buf))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&buf, b"via socks");
    assert_eq!(
        *h.state.direct.lock().unwrap(),
        vec![("127.0.0.1".to_string(), echo as u32)]
    );
    s.close().await.unwrap();
}

#[tokio::test]
async fn socks_proxy_reports_an_unreachable_destination_and_keeps_working() {
    let echo = echo_server().await;
    let dead = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let h = start_server_with(None, true).await;
    let s = connect_with_socks(&h).await;
    let proxy = s.forward_ports()[0];
    let (code, _) = socks_connect(proxy, dead).await;
    assert_ne!(code, 0);
    let (code, _) = socks_connect(proxy, echo).await;
    assert_eq!(code, 0);
}

#[tokio::test]
async fn socks_proxy_drops_clients_that_do_not_speak_socks5() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let h = start_server_with(None, true).await;
    let s = connect_with_socks(&h).await;
    let mut c = tokio::net::TcpStream::connect(("127.0.0.1", s.forward_ports()[0]))
        .await
        .unwrap();
    c.write_all(b"GET / HTTP/1.0\r\n\r\n").await.unwrap();
    let mut buf = [0u8; 16];
    let n = timeout(Duration::from_secs(5), c.read(&mut buf))
        .await
        .unwrap()
        .unwrap_or(0);
    assert_eq!(n, 0);
}

// ---- リモートフォワード (-R) ----

fn remote(bind_port: u16, dest_port: u16) -> RemoteForward {
    RemoteForward {
        bind_port,
        dest_host: "127.0.0.1".into(),
        dest_port,
        bind_address: None,
    }
}

async fn connect_with_remote(
    h: &Harness,
    forwards: Vec<RemoteForward>,
) -> Result<SshSession, TerminalError> {
    let mut cfg = config(h.port, password("secret"));
    cfg.remote_forwards = forwards;
    SshSession::connect(
        cfg,
        Arc::new(InMemoryKnownHosts::default()),
        Arc::new(Approve(true)),
    )
    .await
}

#[tokio::test]
async fn remote_forward_relays_server_side_connections_to_a_local_destination() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let echo = echo_server().await;
    let h = start_server_with(None, true).await;
    let mut s = connect_with_remote(&h, vec![remote(0, echo)])
        .await
        .unwrap();
    let server_port = s.remote_ports()[0];
    assert_ne!(server_port, 0);
    // サーバー側はループバックで待ち受けるよう要求している。
    assert_eq!(h.state.remote_requests.lock().unwrap()[0].0, "localhost");

    let mut c = tokio::net::TcpStream::connect(("127.0.0.1", server_port))
        .await
        .unwrap();
    c.write_all(b"from server").await.unwrap();
    let mut buf = [0u8; 11];
    timeout(Duration::from_secs(5), c.read_exact(&mut buf))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&buf, b"from server");
    s.close().await.unwrap();
}

#[tokio::test]
async fn remote_forward_bind_address_is_sent_to_the_server() {
    let h = start_server_with(None, true).await;
    let mut forwards = vec![remote(0, 1), remote(0, 2), remote(0, 3), remote(0, 4)];
    forwards[0].bind_address = Some("0.0.0.0".into());
    forwards[1].bind_address = Some("*".into()); // すべてのインターフェース（空の指定で伝える）
    forwards[2].bind_address = Some("localhost".into());
    // 指定なしは、これまでどおりループバック。
    let mut s = connect_with_remote(&h, forwards).await.unwrap();
    let addrs: Vec<String> = h
        .state
        .remote_requests
        .lock()
        .unwrap()
        .iter()
        .map(|(a, _)| a.clone())
        .collect();
    assert_eq!(addrs, ["0.0.0.0", "", "localhost", "localhost"]);
    s.close().await.unwrap();
}

#[tokio::test]
async fn invalid_remote_bind_address_is_rejected_before_any_request() {
    let h = start_server_with(None, true).await;
    for bad in ["bad host", "a;b", "x/y", "\n", &"a".repeat(300)] {
        let mut f = remote(0, 1);
        f.bind_address = Some(bad.into());
        match connect_with_remote(&h, vec![remote(0, 2), f]).await {
            Err(TerminalError::ConnectionFailed(m)) => {
                assert!(m.contains("待ち受けアドレス"), "{m}");
            }
            other => panic!("拒否されるはず: {:?}", other.err()),
        }
    }
    // 不正な指定があったら、前の転送も含めて、サーバーへは何も要求しない。
    assert!(h.state.remote_requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn remote_forward_denied_by_the_server_fails_the_connection_with_the_port() {
    let h = start_server_with(None, false).await;
    match connect_with_remote(&h, vec![remote(9123, 1)]).await {
        Err(TerminalError::ConnectionFailed(m)) => assert!(m.contains("9123"), "{m}"),
        other => panic!("{:?}", other.err()),
    }
}

#[tokio::test]
async fn remote_forward_to_an_unreachable_local_destination_only_closes_that_connection() {
    use tokio::io::AsyncReadExt;
    let echo = echo_server().await;
    let dead = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let h = start_server_with(None, true).await;
    let s = connect_with_remote(&h, vec![remote(0, dead), remote(0, echo)])
        .await
        .unwrap();
    let ports = s.remote_ports().to_vec();
    let mut c = tokio::net::TcpStream::connect(("127.0.0.1", ports[0]))
        .await
        .unwrap();
    let mut buf = [0u8; 1];
    let n = timeout(Duration::from_secs(5), c.read(&mut buf))
        .await
        .unwrap()
        .unwrap_or(0);
    assert_eq!(n, 0);
    // 別のフォワードは使える。
    assert!(
        tokio::net::TcpStream::connect(("127.0.0.1", ports[1]))
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn no_remote_forwards_means_no_server_requests() {
    let h = start_server_with(None, true).await;
    let _s = connect_with_remote(&h, vec![]).await.unwrap();
    assert!(h.state.remote_requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn open_sftp_requests_the_sftp_subsystem_and_returns_a_working_stream() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let h = start_server(None).await;
    let mut s = SshSession::connect(
        config(h.port, password("secret")),
        Arc::new(InMemoryKnownHosts::default()),
        Arc::new(Approve(true)),
    )
    .await
    .unwrap();
    let mut stream = s.open_sftp().await.unwrap();
    assert_eq!(*h.state.subsystems.lock().unwrap(), ["sftp"]);
    stream.write_all(b"ping").await.unwrap();
    let mut buf = [0u8; 4];
    stream.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"ping");
    s.close().await.unwrap();
}

#[tokio::test]
async fn the_requested_terminal_type_is_sent_in_the_pty_request() {
    let h = start_server(None).await;
    let mut cfg = config(h.port, password("secret"));
    cfg.term = "vt100".into();
    let mut s = SshSession::connect(
        cfg,
        Arc::new(InMemoryKnownHosts::default()),
        Arc::new(Approve(true)),
    )
    .await
    .unwrap();
    read_until(&mut s, "welcome").await;
    assert_eq!(h.state.pty_term.lock().unwrap().as_deref(), Some("vt100"));
    s.close().await.unwrap();
}

/// 本物の SFTP サーバー（一時フォルダーが根）を動かす。
fn sftp_root(h: &Harness, root: &std::path::Path) {
    *h.state.sftp_root.lock().unwrap() = Some(root.to_owned());
}

async fn sftp_over(s: &mut SshSession) -> crate::sftp::SftpFs {
    let stream = s.open_sftp().await.unwrap();
    crate::sftp::SftpFs(
        russh_sftp::client::SftpSession::new(stream)
            .await
            .expect("SFTP の初期化"),
    )
}

async fn round_trip_files(
    fs: &crate::sftp::SftpFs,
    work: &std::path::Path,
    remote: &std::path::Path,
) {
    use crate::sftp::{CancelToken, download, list_dir, upload};
    let src = work.join("hello.txt");
    std::fs::write(&src, "こんにちは").unwrap();
    let up = upload(
        fs,
        &src,
        "/",
        false,
        &CancelToken::default(),
        &mut |_, _| {},
    )
    .await
    .unwrap();
    assert_eq!(up, "/hello.txt");
    assert_eq!(
        std::fs::read_to_string(remote.join("hello.txt")).unwrap(),
        "こんにちは"
    );
    let names: Vec<_> = list_dir(fs, "/")
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.name)
        .collect();
    assert_eq!(names, ["hello.txt"]);
    let down = work.join("down");
    std::fs::create_dir(&down).unwrap();
    let saved = download(
        fs,
        "/hello.txt",
        &down,
        &CancelToken::default(),
        &mut |_, _| {},
    )
    .await
    .unwrap();
    assert_eq!(std::fs::read_to_string(saved).unwrap(), "こんにちは");
}

#[tokio::test]
async fn sftp_transfers_files_over_a_real_ssh_connection() {
    let work = temp_dir("sftp-direct-work");
    let remote = temp_dir("sftp-direct-remote");
    let h = start_server(None).await;
    sftp_root(&h, &remote);
    let mut s = SshSession::connect(
        config(h.port, password("secret")),
        Arc::new(InMemoryKnownHosts::default()),
        Arc::new(Approve(true)),
    )
    .await
    .unwrap();
    let fs = sftp_over(&mut s).await;
    round_trip_files(&fs, &work, &remote).await;
    s.close().await.unwrap();
    let _ = std::fs::remove_dir_all(work);
    let _ = std::fs::remove_dir_all(remote);
}

#[tokio::test]
async fn sftp_also_works_through_a_jump_host() {
    let dir = temp_dir("sftp-jump-keys");
    let work = temp_dir("sftp-jump-work");
    let remote = temp_dir("sftp-jump-remote");
    let (key_path, public) = new_key(&dir, "jump_key");
    let target = start_server(None).await;
    sftp_root(&target, &remote);
    let bastion = start_server_with(Some(public), true).await;
    let mut s = connect_via(
        &target,
        vec![jump(&bastion, Some(&key_path))],
        password("secret"),
        Arc::new(InMemoryKnownHosts::default()),
        true,
    )
    .await
    .unwrap();
    let fs = sftp_over(&mut s).await;
    round_trip_files(&fs, &work, &remote).await;
    assert_eq!(bastion.state.direct.lock().unwrap().len(), 1);
    s.close().await.unwrap();
    for d in [dir, work, remote] {
        let _ = std::fs::remove_dir_all(d);
    }
}

#[tokio::test]
async fn two_sftp_sessions_on_one_connection_work_independently() {
    // 分割画面のペインは、それぞれ別の SSH 接続だが、同じサーバーへ同時に SFTP を張っても
    // 互いの操作が混ざらないこと。
    let remote = temp_dir("sftp-two-remote");
    let h = start_server(None).await;
    sftp_root(&h, &remote);
    let mut a = SshSession::connect(
        config(h.port, password("secret")),
        Arc::new(InMemoryKnownHosts::default()),
        Arc::new(Approve(true)),
    )
    .await
    .unwrap();
    let mut b = SshSession::connect(
        config(h.port, password("secret")),
        Arc::new(InMemoryKnownHosts::default()),
        Arc::new(Approve(true)),
    )
    .await
    .unwrap();
    let fa = sftp_over(&mut a).await;
    let fb = sftp_over(&mut b).await;
    use crate::sftp::RemoteFs;
    {
        use tokio::io::AsyncWriteExt;
        let mut w = fa.create_new("/from-a.txt").await.unwrap();
        w.write_all(b"A").await.unwrap();
        w.shutdown().await.unwrap();
    }
    assert!(fb.stat("/from-a.txt").await.unwrap().is_some());
    a.close().await.unwrap();
    b.close().await.unwrap();
    let _ = std::fs::remove_dir_all(remote);
}

#[tokio::test]
async fn open_sftp_fails_with_a_clear_error_when_the_server_refuses() {
    let h = start_server(None).await;
    h.state
        .reject_subsystem
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let mut s = SshSession::connect(
        config(h.port, password("secret")),
        Arc::new(InMemoryKnownHosts::default()),
        Arc::new(Approve(true)),
    )
    .await
    .unwrap();
    let err = s.open_sftp().await.err().expect("拒否されるはず");
    assert!(err.to_string().contains("SFTP"), "{err}");
    s.close().await.unwrap();
}

#[tokio::test]
async fn open_sftp_on_a_closed_session_is_an_error() {
    let h = start_server(None).await;
    let mut s = SshSession::connect(
        config(h.port, password("secret")),
        Arc::new(InMemoryKnownHosts::default()),
        Arc::new(Approve(true)),
    )
    .await
    .unwrap();
    s.close().await.unwrap();
    assert!(s.open_sftp().await.is_err());
}

/// 手元のエージェントの代わりの Unix ソケット（受け取った4バイトを大文字にして返す）。
async fn fake_agent_socket(dir: &std::path::Path) -> std::path::PathBuf {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let path = dir.join("agent.sock");
    let listener = tokio::net::UnixListener::bind(&path).unwrap();
    tokio::spawn(async move {
        while let Ok((mut conn, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 4];
                if conn.read_exact(&mut buf).await.is_ok() {
                    let _ = conn.write_all(&buf.to_ascii_uppercase()).await;
                }
            });
        }
    });
    path
}

async fn connect_with_agent(
    h: &Harness,
    forwarding: bool,
    socket: Option<std::path::PathBuf>,
) -> Result<SshSession, TerminalError> {
    let mut cfg = config(h.port, password("secret"));
    cfg.agent_forwarding = forwarding;
    cfg.agent_socket = socket;
    SshSession::connect(
        cfg,
        Arc::new(InMemoryKnownHosts::default()),
        Arc::new(Approve(true)),
    )
    .await
}

async fn wait_for<T>(mut f: impl FnMut() -> Option<T>) -> Option<T> {
    for _ in 0..100 {
        if let Some(v) = f() {
            return Some(v);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    None
}

#[tokio::test]
async fn agent_forwarding_relays_the_servers_agent_channel_to_the_local_socket() {
    let dir = temp_dir("agent");
    let socket = fake_agent_socket(&dir).await;
    let h = start_server(None).await;
    h.state
        .open_agent_channel
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let mut s = connect_with_agent(&h, true, Some(socket)).await.unwrap();
    // 要求は返事を待たずに送るため、サーバーが受けるまで少し待つ。
    assert!(
        wait_for(|| h
            .state
            .agent_requested
            .load(std::sync::atomic::Ordering::SeqCst)
            .then_some(()))
        .await
        .is_some()
    );
    let reply = wait_for(|| h.state.agent_reply.lock().unwrap().clone()).await;
    assert_eq!(reply.as_deref(), Some(&b"PING"[..]));
    s.close().await.unwrap();
}

#[tokio::test]
async fn agent_forwarding_is_off_by_default_and_requires_a_local_agent() {
    let h = start_server(None).await;
    // 指定しなければ、エージェント転送を要求しない。
    let mut s = connect_with_agent(&h, false, None).await.unwrap();
    assert!(
        !h.state
            .agent_requested
            .load(std::sync::atomic::Ordering::SeqCst)
    );
    s.close().await.unwrap();
    // 転送を求めたのに、手元のエージェントがなければ、接続前に分かりやすく失敗する。
    match connect_with_agent(&h, true, None).await {
        Err(TerminalError::ConnectionFailed(m)) => assert!(m.contains("SSH_AUTH_SOCK"), "{m}"),
        other => panic!("失敗するはず: {:?}", other.err()),
    }
}

#[tokio::test]
async fn agent_channels_are_refused_when_forwarding_was_not_requested() {
    let dir = temp_dir("agent-off");
    let socket = fake_agent_socket(&dir).await;
    let h = start_server(None).await;
    h.state
        .open_agent_channel
        .store(true, std::sync::atomic::Ordering::SeqCst);
    // 転送を求めていない（ソケットがあっても使わない）。サーバーが勝手に開いたチャネルは拒否される。
    let mut s = connect_with_agent(&h, false, Some(socket)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(h.state.agent_reply.lock().unwrap().is_none());
    s.close().await.unwrap();
}

#[tokio::test]
async fn a_server_that_stops_reading_does_not_block_writing_or_closing() {
    let h = start_server(None).await;
    let mut s = SshSession::connect(
        config(h.port, password("secret")),
        Arc::new(InMemoryKnownHosts::default()),
        Arc::new(Approve(true)),
    )
    .await
    .unwrap();
    s.write(b"stall").await.unwrap();
    // 相手が受け取らない量（約 25MB）を送っても、書き込みは返る。
    let chunk = vec![b'x'; 64 * 1024];
    tokio::time::timeout(Duration::from_secs(5), async {
        for _ in 0..400 {
            s.write(&chunk).await.unwrap();
        }
    })
    .await
    .expect("送信が詰まると、書き込みが返らない");
    tokio::time::timeout(Duration::from_secs(2), s.close())
        .await
        .expect("送信が詰まると、閉じられない")
        .unwrap();
    // 後始末も終わる（読み取り側が終わりを受け取る）。
    tokio::time::timeout(Duration::from_secs(10), async {
        while let Ok(Some(_)) = s.read().await {}
    })
    .await
    .expect("送信が詰まると、セッションが終わらない");
}
