//! `russh` によるSSHセッション。
//!
//! チャネルは専用タスクが所有し、読み書き・リサイズ・終了はメッセージ経由で行う。
//! これにより受信待ち中でも送信できる。

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use russh::client::{self, Handle, Msg};
use russh::keys::{HashAlg, PublicKey, load_secret_key};
use russh::{Channel, ChannelMsg, ChannelWriteHalf, Disconnect, keys::PublicKeyOrCertificate};
use tokio::sync::mpsc;
use zeroize::Zeroizing;

use super::outbox::{FLUSH_ON_CLOSE, MAX_PENDING_BYTES, overflow_error};
use super::{
    HostKeyApprover, KnownHostsStore, SftpTransport, TerminalError, TerminalSession, TerminalSize,
    verify_host_key,
};

const OUTPUT_CAPACITY: usize = 64;
const COMMAND_CAPACITY: usize = 64;
/// 応答のないキープアライブがこの回数続いたら切断とみなす。
const KEEPALIVE_MAX: usize = 3;
/// 切断の後始末（チャネルを閉じる・切断を伝える）を待つ時間。相手が応答しなくても、ここで打ち切る。
const TEARDOWN_TIMEOUT: Duration = Duration::from_secs(3);

pub enum SshAuth {
    Password(Zeroizing<String>),
    PrivateKey {
        path: PathBuf,
        passphrase: Option<Zeroizing<String>>,
    },
    /// `SSH_AUTH_SOCK` のSSH Agentを使う。
    Agent,
}

/// 踏み台（ProxyJump）の1段分。目的のホストへは、この踏み台を通って接続する。
///
/// 踏み台の認証には、SSH Agent・`identity_files`・（鍵認証なら）目的のホストと同じ鍵を、この順に試す。
/// 目的のホストのパスワードは、踏み台には絶対に送らない。
#[derive(Debug, Clone)]
pub struct JumpHost {
    pub host: String,
    pub port: u16,
    pub username: String,
    /// 試す秘密鍵（パスフレーズなしで読めるもの）。
    pub identity_files: Vec<PathBuf>,
}

pub struct SshConfig {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub auth: SshAuth,
    pub size: TerminalSize,
    pub term: String,
    pub keepalive_interval: Option<Duration>,
    /// 1つのホストへの接続（TCP・鍵交換）を待つ時間。ホスト鍵の承認を待つ時間は含めない。
    pub connect_timeout: Duration,
    /// 経由する踏み台。先頭から順に接続する。
    pub jump_hosts: Vec<JumpHost>,
    /// ローカルポートフォワード（`-L`）。
    pub forwards: Vec<LocalForward>,
    /// SOCKS5 プロキシ（`-D`）の待ち受けポート。127.0.0.1 のみ。
    pub dynamic_forwards: Vec<u16>,
    /// リモートフォワード（`-R`）。
    pub remote_forwards: Vec<RemoteForward>,
    /// SSH Agent を接続先へ転送する（`-A`）。接続先が、あなたの鍵で（秘密鍵は渡さずに）署名できるようになる。
    /// 信頼できる接続先だけで使うこと。
    pub agent_forwarding: bool,
    /// 転送する SSH Agent の Unix ソケット（通常は環境変数 `SSH_AUTH_SOCK`）。`agent_forwarding` のときに必要。
    pub agent_socket: Option<PathBuf>,
}

/// リモートフォワード（`ssh -R [bind_address:]bind_port:dest_host:dest_port`）。
/// サーバー側の `bind_address:bind_port` への接続を、このMacから `dest_host:dest_port` へ中継する。
/// `bind_address` を省略するとループバック（`localhost`）。`*` はすべてのインターフェース
/// （サーバー側で `GatewayPorts` が許可されている場合のみ有効）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteForward {
    pub bind_port: u16,
    pub dest_host: String,
    pub dest_port: u16,
    /// サーバー側の待ち受けアドレス。省略は `localhost`。
    #[serde(default)]
    pub bind_address: Option<String>,
}

/// サーバーへ伝える待ち受けアドレスにする。省略は `localhost`、`*` は空（RFC 4254 の「すべて」）。
/// ホスト名・IPアドレスに使える文字だけを許す。
fn remote_bind_address(address: Option<&str>) -> Result<String, TerminalError> {
    match address {
        None | Some("") => Ok("localhost".into()),
        Some("*") => Ok(String::new()),
        Some(a)
            if a.len() <= 253
                && a.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | ':' | '-' | '_')) =>
        {
            Ok(a.to_owned())
        }
        Some(a) => Err(TerminalError::ConnectionFailed(format!(
            "リモートフォワードの待ち受けアドレスが不正です: {a}"
        ))),
    }
}

/// ローカルポートフォワード（`ssh -L bind_port:dest_host:dest_port`）。
/// 待ち受けは安全のため 127.0.0.1 に限る。`bind_port` が 0 なら空いているポートが割り当てられる。
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalForward {
    pub bind_port: u16,
    pub dest_host: String,
    pub dest_port: u16,
}

/// ホスト鍵を検証するクライアントハンドラ。拒否理由は呼び出し側へ伝えるため共有する。
struct ClientHandler {
    host: String,
    port: u16,
    known_hosts: Arc<dyn KnownHostsStore>,
    approver: Arc<dyn HostKeyApprover>,
    rejection: Arc<Mutex<Option<TerminalError>>>,
    /// ホスト鍵の承認を利用者に求めている間だけ `true`（接続のタイムアウトに数えないため）。
    approving: Arc<AtomicBool>,
    /// リモートフォワード（`-R`）で、サーバーが開くチャネルの中継先。キーはサーバー側の待ち受けポート。
    remote_forwards: RemoteTable,
    /// エージェント転送を許す接続先（目的のホスト）だけが持つ、手元のエージェントのソケット。
    /// `None` のとき、サーバーが開くエージェントのチャネルは拒否する。
    agent_socket: Option<PathBuf>,
}

/// サーバー側のポート → このMac側の中継先 `(ホスト, ポート)`。
type RemoteTable = Arc<Mutex<std::collections::HashMap<u32, (String, u16)>>>;

impl client::Handler for ClientHandler {
    type Error = russh::Error;

    async fn server_channel_open_forwarded_tcpip(
        &mut self,
        channel: Channel<Msg>,
        _connected_address: &str,
        connected_port: u32,
        _originator_address: &str,
        _originator_port: u32,
        reply: client::ChannelOpenHandle,
        _session: &mut client::Session,
    ) -> Result<(), Self::Error> {
        let destination = self
            .remote_forwards
            .lock()
            .ok()
            .and_then(|table| table.get(&connected_port).cloned());
        // 登録のないポートへの要求は拒否する（`reply` を破棄すると拒否になる）。
        let Some((host, port)) = destination else {
            return Ok(());
        };
        tokio::spawn(async move {
            let Ok(mut local) = tokio::net::TcpStream::connect((host.as_str(), port)).await else {
                return;
            };
            reply.accept().await;
            let mut stream = channel.into_stream();
            let _ = tokio::io::copy_bidirectional(&mut local, &mut stream).await;
        });
        Ok(())
    }

    async fn server_channel_open_agent_forward(
        &mut self,
        channel: Channel<Msg>,
        reply: client::ChannelOpenHandle,
        _session: &mut client::Session,
    ) -> Result<(), Self::Error> {
        // 転送を求めていない接続（踏み台を含む）では、開かれても拒否する（`reply` を破棄すると拒否になる）。
        let Some(path) = self.agent_socket.clone() else {
            return Ok(());
        };
        tokio::spawn(async move {
            let Ok(mut local) = tokio::net::UnixStream::connect(&path).await else {
                return;
            };
            reply.accept().await;
            let mut stream = channel.into_stream();
            let _ = tokio::io::copy_bidirectional(&mut local, &mut stream).await;
        });
        Ok(())
    }

    async fn check_server_key(
        &mut self,
        key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let fingerprint = match key {
            PublicKeyOrCertificate::PublicKey { key, .. } => key.fingerprint(HashAlg::Sha256),
            PublicKeyOrCertificate::Certificate(cert) => {
                cert.public_key().fingerprint(HashAlg::Sha256)
            }
        }
        .to_string();
        self.approving.store(true, Ordering::SeqCst);
        let verified = verify_host_key(
            self.known_hosts.as_ref(),
            self.approver.as_ref(),
            &self.host,
            self.port,
            &fingerprint,
        )
        .await;
        self.approving.store(false, Ordering::SeqCst);
        match verified {
            Ok(()) => Ok(true),
            Err(e) => {
                if let Ok(mut slot) = self.rejection.lock() {
                    *slot = Some(e);
                }
                Ok(false)
            }
        }
    }
}

enum Command {
    Data(Vec<u8>),
    Resize(TerminalSize),
    /// SFTP サブシステム用の新しいチャネルを開く。
    OpenSftp(tokio::sync::oneshot::Sender<Result<SftpTransport, TerminalError>>),
    Close,
}

/// 同じ接続の上に、SFTP サブシステムのチャネルを開く。
async fn open_sftp_channel(handle: &Handle<ClientHandler>) -> Result<SftpTransport, TerminalError> {
    let mut channel = handle
        .channel_open_session()
        .await
        .map_err(|e| TerminalError::Disconnected(format!("SFTP用のチャネルを開けません: {e}")))?;
    let refused = |detail: String| {
        TerminalError::Unsupported(format!(
            "SFTP を開始できません（サーバーが SFTP を許可していない可能性があります）{detail}"
        ))
    };
    channel
        .request_subsystem(true, "sftp")
        .await
        .map_err(|e| refused(format!(": {e}")))?;
    // サーバーの応答（成功・失敗）を待つ。
    loop {
        match channel.wait().await {
            Some(ChannelMsg::Success) => break,
            Some(ChannelMsg::Failure) => return Err(refused(String::new())),
            Some(_) => {}
            None => return Err(refused(": 応答の前に接続が閉じられました".into())),
        }
    }
    Ok(Box::new(channel.into_stream()))
}

type Output = Result<Vec<u8>, TerminalError>;

pub struct SshSession {
    remote_ports: Vec<u16>,
    forward_addrs: Vec<std::net::SocketAddr>,
    commands: mpsc::Sender<Command>,
    output: mpsc::Receiver<Output>,
    closed: bool,
}

/// 接続する1段。
enum Hop<'a> {
    Jump(&'a JumpHost),
    Target { host: &'a str, port: u16 },
}

impl Hop<'_> {
    fn address(&self) -> (&str, u16) {
        match self {
            Hop::Jump(j) => (&j.host, j.port),
            Hop::Target { host, port } => (host, *port),
        }
    }

    /// エラーメッセージに入れる、接続先の説明。
    fn label(&self) -> String {
        let (host, port) = self.address();
        match self {
            Hop::Jump(_) => format!("踏み台 {host}:{port}"),
            Hop::Target { .. } => format!("{host}:{port}"),
        }
    }
}

/// どの段（踏み台・目的のホスト）への接続でも共通の設定。
#[derive(Clone)]
struct ConnectContext {
    client_config: Arc<client::Config>,
    known_hosts: Arc<dyn KnownHostsStore>,
    approver: Arc<dyn HostKeyApprover>,
    /// 1段の接続（TCP・鍵交換）を待つ時間。
    connect_timeout: Duration,
}

/// 1つのホストへ接続する。`via` があれば、その踏み台を通って（direct-tcpip で）接続する。
/// ホスト鍵は、このホストのものを確認する。
async fn open_hop(
    via: Option<(&Handle<ClientHandler>, &JumpHost)>,
    hop: Hop<'_>,
    context: &ConnectContext,
    remote_forwards: RemoteTable,
    agent_socket: Option<PathBuf>,
) -> Result<Handle<ClientHandler>, TerminalError> {
    let ConnectContext {
        client_config,
        known_hosts,
        approver,
        connect_timeout,
    } = context.clone();
    let (host, port) = hop.address();
    let rejection = Arc::new(Mutex::new(None));
    let approving = Arc::new(AtomicBool::new(false));
    let handler = ClientHandler {
        host: host.to_owned(),
        port,
        known_hosts,
        approver,
        rejection: rejection.clone(),
        approving: approving.clone(),
        remote_forwards,
        agent_socket,
    };
    let connecting = async {
        match via {
            None => client::connect(client_config, (host, port), handler)
                .await
                .map_err(|e| connect_error(&hop, e)),
            Some((previous, previous_hop)) => {
                let channel = previous
                    .channel_open_direct_tcpip(host, u32::from(port), "127.0.0.1", 0)
                    .await
                    .map_err(|e| {
                        TerminalError::ConnectionFailed(format!(
                            "踏み台 {}:{} が {host}:{port} への転送を許可しませんでした: {e}",
                            previous_hop.host, previous_hop.port
                        ))
                    })?;
                client::connect_stream(client_config, channel.into_stream(), handler)
                    .await
                    .map_err(|e| connect_error(&hop, e))
            }
        }
    };
    let connected = tokio::select! {
        r = connecting => r,
        () = stalled(connect_timeout, &approving) => Err(TerminalError::ConnectionFailed(format!(
            "{} から{}秒以内に応答がありません",
            hop.label(),
            connect_timeout.as_secs_f32()
        ))),
    };
    // ホスト鍵が拒否された場合、russh側のエラーより具体的な理由を優先する。
    if let Some(e) = rejection.lock().ok().and_then(|mut r| r.take()) {
        return Err(e);
    }
    connected
}

fn connect_error(hop: &Hop<'_>, e: russh::Error) -> TerminalError {
    TerminalError::ConnectionFailed(format!("{} への接続: {e}", hop.label()))
}

/// 接続が `limit` のあいだ進まなければ戻る。ホスト鍵の承認を待っている時間は数えない
/// （承認が済んでから、あらためて `limit` だけ待つ）。
async fn stalled(limit: Duration, approving: &AtomicBool) {
    const POLL: Duration = Duration::from_millis(100);
    loop {
        tokio::time::sleep(limit).await;
        if !approving.load(Ordering::SeqCst) {
            return;
        }
        while approving.load(Ordering::SeqCst) {
            tokio::time::sleep(POLL).await;
        }
    }
}

impl SshSession {
    /// ローカルポートフォワードの実際の待ち受けアドレス（設定の順）。
    pub fn forward_addrs(&self) -> &[std::net::SocketAddr] {
        &self.forward_addrs
    }

    /// リモートフォワードで、サーバー側が実際に待ち受けているポート（設定の順）。
    pub fn remote_ports(&self) -> &[u16] {
        &self.remote_ports
    }

    /// ローカルポートフォワードの実際の待ち受けポート（設定の順）。
    pub fn forward_ports(&self) -> Vec<u16> {
        self.forward_addrs.iter().map(|a| a.port()).collect()
    }

    pub async fn connect(
        config: SshConfig,
        known_hosts: Arc<dyn KnownHostsStore>,
        approver: Arc<dyn HostKeyApprover>,
    ) -> Result<Self, TerminalError> {
        let context = ConnectContext {
            client_config: Arc::new(client::Config {
                keepalive_interval: config.keepalive_interval,
                keepalive_max: KEEPALIVE_MAX,
                ..Default::default()
            }),
            known_hosts,
            approver,
            connect_timeout: config.connect_timeout,
        };

        // エージェント転送は、求めたときだけ。手元のエージェントがなければ、接続する前に失敗させる。
        let agent_socket = if config.agent_forwarding {
            Some(config.agent_socket.clone().ok_or_else(|| {
                TerminalError::ConnectionFailed(
                    "エージェント転送には、環境変数 SSH_AUTH_SOCK の SSH Agent が必要です（起動していません）"
                        .into(),
                )
            })?)
        } else {
            None
        };

        // 踏み台を順に経由する。各ホストの鍵は、それぞれ確認・保存する。
        let mut jumps: Vec<Handle<ClientHandler>> = Vec::new();
        for hop in &config.jump_hosts {
            let via = jumps.last().zip(
                jumps
                    .len()
                    .checked_sub(1)
                    .and_then(|i| config.jump_hosts.get(i)),
            );
            let mut handle = open_hop(
                via,
                Hop::Jump(hop),
                &context,
                RemoteTable::default(),
                // 踏み台には、エージェントを渡さない。
                None,
            )
            .await?;
            authenticate_jump(&mut handle, hop, &config.auth).await?;
            jumps.push(handle);
        }
        let via = jumps.last().zip(config.jump_hosts.last());
        let remote_table = RemoteTable::default();
        let mut handle = open_hop(
            via,
            Hop::Target {
                host: &config.host,
                port: config.port,
            },
            &context,
            remote_table.clone(),
            agent_socket.clone(),
        )
        .await?;

        authenticate(&mut handle, &config.username, &config.auth).await?;
        let remote_ports =
            start_remote_forwards(&handle, &config.remote_forwards, &remote_table).await?;

        let channel = handle
            .channel_open_session()
            .await
            .map_err(|e| TerminalError::ConnectionFailed(format!("チャネルを開けません: {e}")))?;
        channel
            .request_pty(
                false,
                &config.term,
                config.size.cols.into(),
                config.size.rows.into(),
                0,
                0,
                &[],
            )
            .await
            .map_err(|e| TerminalError::ConnectionFailed(format!("PTY要求に失敗: {e}")))?;
        if agent_socket.is_some() {
            channel.agent_forward(false).await.map_err(|e| {
                TerminalError::ConnectionFailed(format!("エージェント転送の要求に失敗: {e}"))
            })?;
        }
        channel
            .request_shell(false)
            .await
            .map_err(|e| TerminalError::ConnectionFailed(format!("シェル要求に失敗: {e}")))?;

        let handle = Arc::new(handle);
        let (forwarders, forward_addrs) =
            start_forwards(&handle, &config.forwards, &config.dynamic_forwards).await?;

        let (cmd_tx, cmd_rx) = mpsc::channel(COMMAND_CAPACITY);
        let (out_tx, out_rx) = mpsc::channel(OUTPUT_CAPACITY);
        tokio::spawn(pump(handle, jumps, forwarders, channel, cmd_rx, out_tx));

        Ok(Self {
            forward_addrs,
            remote_ports,
            commands: cmd_tx,
            output: out_rx,
            closed: false,
        })
    }
}

/// チャネルの入出力を仲介する。
///
/// 正常終了（リモートの `Close`、またはこちらからの終了要求）では `output` を閉じるだけにし、
/// 送信失敗や予期しない切断はエラーとして `output` へ流して読み取り側へ理由を伝える。
async fn pump(
    handle: Arc<Handle<ClientHandler>>,
    // 目的のホストへの通り道。セッションが終わるまで保持する（閉じるとトンネルが切れる）。
    jumps: Vec<Handle<ClientHandler>>,
    // ポートフォワードの待ち受け。セッションの終了とともに止める。
    forwarders: Vec<tokio::task::JoinHandle<()>>,
    channel: Channel<Msg>,
    mut commands: mpsc::Receiver<Command>,
    output: mpsc::Sender<Output>,
) {
    // 送信は、別のタスクで行う。相手が受け取らず送信が止まっても、受信と「閉じる」を処理し続ける
    // （受信を止めると、相手もこちらの受信待ちで止まり、互いに待ち続けることがある）。
    let (mut reader, writer) = channel.split();
    let (outgoing, jobs) = mpsc::unbounded_channel();
    let queued = Arc::new(AtomicUsize::new(0));
    let mut sender = tokio::spawn(send_queued(writer, jobs, queued.clone()));
    let mut sender_result = None;
    let failure: Option<TerminalError> = loop {
        tokio::select! {
            cmd = commands.recv() => match cmd {
                Some(Command::Data(data)) => {
                    // 送信待ちが増え続けるなら、相手は受け取っていない。メモリを使い切る前に切る。
                    if queued.fetch_add(data.len(), Ordering::Relaxed) + data.len() > MAX_PENDING_BYTES {
                        break Some(overflow_error(MAX_PENDING_BYTES));
                    }
                    // 送信タスクが終わっていれば、その結果を下の分岐が受け取る。
                    let _ = outgoing.send(Outgoing::Data(data));
                }
                Some(Command::Resize(size)) => {
                    let _ = outgoing.send(Outgoing::Resize(size));
                }
                Some(Command::OpenSftp(reply)) => {
                    // 開くのに時間がかかっても、端末の入出力を止めないよう別タスクで行う。
                    let handle = handle.clone();
                    tokio::spawn(async move {
                        let _ = reply.send(open_sftp_channel(&handle).await);
                    });
                }
                Some(Command::Close) | None => break None,
            },
            msg = reader.wait() => match msg {
                Some(ChannelMsg::Data { data }) | Some(ChannelMsg::ExtendedData { data, .. }) => {
                    if output.send(Ok(data.to_vec())).await.is_err() {
                        break None;
                    }
                }
                Some(ChannelMsg::Close) => break None,
                // Close を受け取らずに受信が尽きた = 接続が途中で切れた。
                None => break Some(TerminalError::Disconnected(
                    "リモートから予期せず切断されました".into(),
                )),
                Some(_) => {}
            },
            // 送信タスクが終わるのは、送信に失敗したときだけ（送る側を閉じるのは、このあと）。
            done = &mut sender => {
                let error = match &done {
                    Ok((_, Some(e))) => TerminalError::Disconnected(e.clone()),
                    _ => TerminalError::Disconnected("SSH送信が中断されました".into()),
                };
                sender_result = Some(done);
                break Some(error);
            }
        }
    };
    if let Some(e) = failure {
        // 読み取り側が既にいなければ通知先はない。
        let _ = output.send(Err(e)).await;
    }
    for forwarder in &forwarders {
        forwarder.abort();
    }
    // 送信待ちの残りを送りきってから閉じる。相手が受け取らないなら、待たずに打ち切る。
    drop(outgoing);
    let sender_result = match sender_result {
        Some(done) => Some(done),
        None => match tokio::time::timeout(FLUSH_ON_CLOSE, &mut sender).await {
            Ok(done) => Some(done),
            Err(_) => {
                sender.abort();
                None
            }
        },
    };
    // 相手が応答しなくても、後始末で止まらない。
    let _ = tokio::time::timeout(TEARDOWN_TIMEOUT, async {
        if let Some(Ok((writer, _))) = sender_result {
            let _ = writer.close().await;
        }
        let _ = handle.disconnect(Disconnect::ByApplication, "", "en").await;
        for jump in jumps.iter().rev() {
            let _ = jump.disconnect(Disconnect::ByApplication, "", "en").await;
        }
    })
    .await;
}

/// 送信タスクへ渡す仕事。順番どおりに送る。
enum Outgoing {
    Data(Vec<u8>),
    Resize(TerminalSize),
}

/// 送信待ちを、順に送る。失敗したら、そこでやめて理由を返す。チャネルの送信側は、閉じるために返す。
async fn send_queued(
    writer: ChannelWriteHalf<Msg>,
    mut jobs: mpsc::UnboundedReceiver<Outgoing>,
    queued: Arc<AtomicUsize>,
) -> (ChannelWriteHalf<Msg>, Option<String>) {
    while let Some(job) = jobs.recv().await {
        let result = match job {
            Outgoing::Data(data) => {
                let sent = writer.data(&data[..]).await;
                queued.fetch_sub(data.len(), Ordering::Relaxed);
                sent.map_err(|e| format!("SSH送信に失敗しました: {e}"))
            }
            Outgoing::Resize(size) => writer
                .window_change(size.cols.into(), size.rows.into(), 0, 0)
                .await
                .map_err(|e| format!("SSHのリサイズ通知に失敗しました: {e}")),
        };
        if let Err(e) = result {
            return (writer, Some(e));
        }
    }
    (writer, None)
}

#[async_trait]
impl TerminalSession for SshSession {
    async fn write(&mut self, data: &[u8]) -> Result<(), TerminalError> {
        if self.closed {
            return Err(TerminalError::Closed);
        }
        self.commands
            .send(Command::Data(data.to_vec()))
            .await
            .map_err(|_| TerminalError::Closed)
    }

    async fn read(&mut self) -> Result<Option<Vec<u8>>, TerminalError> {
        self.output.recv().await.transpose()
    }

    async fn resize(&mut self, size: TerminalSize) -> Result<(), TerminalError> {
        if self.closed {
            return Err(TerminalError::Closed);
        }
        self.commands
            .send(Command::Resize(size))
            .await
            .map_err(|_| TerminalError::Closed)
    }

    async fn open_sftp(&mut self) -> Result<SftpTransport, TerminalError> {
        if self.closed {
            return Err(TerminalError::Closed);
        }
        let (reply, answer) = tokio::sync::oneshot::channel();
        self.commands
            .send(Command::OpenSftp(reply))
            .await
            .map_err(|_| TerminalError::Closed)?;
        answer.await.map_err(|_| TerminalError::Closed)?
    }

    async fn close(&mut self) -> Result<(), TerminalError> {
        if !self.closed {
            self.closed = true;
            // 既にタスクが終了している場合は送信失敗してよい。
            let _ = self.commands.send(Command::Close).await;
        }
        Ok(())
    }
}

mod auth;
mod forward;
mod socks;

use auth::{authenticate, authenticate_jump};
use forward::{start_forwards, start_remote_forwards};

#[cfg(test)]
mod tests;
