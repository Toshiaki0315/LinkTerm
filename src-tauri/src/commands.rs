//! Tauri IPC（Commands / Events）。ロジックは `SessionManager` と各セッションに置き、ここは変換のみ行う。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State};
use zeroize::Zeroizing;

use crate::approvals::{ApprovalBook, HostKeyRequest};
use crate::fonts::{FontError, FontFamily};
use crate::highlights::{HighlightError, HighlightStore};
use crate::keybindings::{KeybindingError, KeybindingStore};
use crate::log_commands::LogPathReserver;
use crate::macros::{MacroError, MacroStore};
use crate::manager::{DisplayMode, EventSink, ManagerError, SessionManager};
use crate::profiles::{ProfileError, ProfileStore};
use crate::recent::{RecentError, RecentStore};
use crate::session::{
    Codec, ControlSignal, CredentialStore, FileKnownHosts, HostKeyApprover, KeychainStore,
    LocalForward, LocalShellConfig, LocalShellSession, LogError, RemoteForward, RxNewline,
    SerialConfig, SerialSession, SshAuth, SshConfig, SshSession, TelnetConfig, TelnetSession,
    TerminalError, TerminalSession, TerminalSize, TxNewline, list_ports,
};
use crate::session_state::{SessionStateError, SessionStateStore};
use crate::settings::{SettingsError, SettingsStore};
use crate::snippets::{SnippetError, SnippetStore};
use crate::ssh_config::{
    RequestedTarget, SshConfig as SshConfigFile, SshConfigError, build_jump_hosts,
    default_config_path, merge_forwards, merge_remote_forwards, pick_identity_file, resolve_target,
};

pub const EVENT_DATA: &str = "terminal-data";
pub const EVENT_CLOSED: &str = "terminal-closed";
pub const EVENT_LOG_ERROR: &str = "terminal-log-error";
pub const EVENT_ECHO: &str = "terminal-echo";
pub const EVENT_HOST_KEY_REQUEST: &str = "ssh-host-key-request";
/// 操作は成功したが、知らせておくことがある（画面の通知欄に出す文字列）。
pub const EVENT_NOTICE: &str = "app-notice";

const KEYCHAIN_SERVICE: &str = "com.linkterm.app";
const HOST_KEY_APPROVAL_TIMEOUT: Duration = Duration::from_secs(120);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const SSH_KEEPALIVE: Duration = Duration::from_secs(30);
/// SSH の接続（踏み台1段ごと）を待つ時間。応答しない相手で、接続が終わらなくなるのを防ぐ。
const SSH_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_TERM: &str = "xterm-256color";
/// 選べる端末の種類（TERM）。リモートへ送る文字列なので、許可したものだけを通す。
const TERM_TYPES: &[&str] = &[
    "xterm-256color",
    "xterm",
    "vt100",
    "vt102",
    "vt220",
    "ansi",
    "linux",
];

/// フロントエンドへ返すエラー。文脈つきメッセージの文字列として渡す。
#[derive(Debug, thiserror::Error)]
pub enum CommandError {
    #[error(transparent)]
    Terminal(#[from] TerminalError),
    #[error(transparent)]
    Manager(#[from] ManagerError),
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Log(#[from] LogError),
    #[error(transparent)]
    Profile(#[from] ProfileError),
    #[error(transparent)]
    Settings(#[from] SettingsError),
    #[error(transparent)]
    Font(#[from] FontError),
    #[error(transparent)]
    SshConfig(#[from] SshConfigError),
    #[error(transparent)]
    SessionState(#[from] SessionStateError),
    #[error(transparent)]
    Recent(#[from] RecentError),
    #[error(transparent)]
    Snippet(#[from] SnippetError),
    #[error(transparent)]
    Macro(#[from] MacroError),
    #[error(transparent)]
    Sftp(#[from] crate::sftp::SftpError),
    #[error(transparent)]
    Highlight(#[from] HighlightError),
    #[error(transparent)]
    Keybinding(#[from] KeybindingError),
    #[error(transparent)]
    Export(#[from] crate::export::ExportError),
    #[error("認証情報の操作に失敗しました: {0}")]
    Credential(#[from] crate::session::CredentialError),
}

impl Serialize for CommandError {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_string())
    }
}

pub type CommandResult<T> = Result<T, CommandError>;

#[derive(Clone, Serialize)]
struct DataPayload<'a> {
    id: &'a str,
    /// base64（生バイト列。エンコーディング変換はフロントで行う）
    data: String,
}

#[derive(Clone, Serialize)]
struct ClosedPayload<'a> {
    id: &'a str,
    reason: Option<String>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct EchoPayload<'a> {
    id: &'a str,
    remote_echo: bool,
}

#[derive(Clone, Serialize)]
struct LogErrorPayload<'a> {
    id: &'a str,
    message: &'a str,
}

struct TauriSink(AppHandle);

impl EventSink for TauriSink {
    fn data(&self, id: &str, data: &[u8]) {
        let payload = DataPayload {
            id,
            data: BASE64.encode(data),
        };
        if let Err(e) = self.0.emit(EVENT_DATA, payload) {
            eprintln!("イベント送信に失敗しました ({EVENT_DATA}): {e}");
        }
    }

    fn closed(&self, id: &str, reason: Option<String>) {
        if let Err(e) = self.0.emit(EVENT_CLOSED, ClosedPayload { id, reason }) {
            eprintln!("イベント送信に失敗しました ({EVENT_CLOSED}): {e}");
        }
    }

    fn echo_changed(&self, id: &str, remote_echo: bool) {
        if let Err(e) = self.0.emit(EVENT_ECHO, EchoPayload { id, remote_echo }) {
            eprintln!("イベント送信に失敗しました ({EVENT_ECHO}): {e}");
        }
    }

    fn log_error(&self, id: &str, message: &str) {
        if let Err(e) = self
            .0
            .emit(EVENT_LOG_ERROR, LogErrorPayload { id, message })
        {
            eprintln!("イベント送信に失敗しました ({EVENT_LOG_ERROR}): {e}");
        }
    }
}

/// 未知のホスト鍵をフロントのダイアログで承認させる。
struct TauriApprover {
    app: AppHandle,
    book: Arc<ApprovalBook>,
}

#[async_trait]
impl HostKeyApprover for TauriApprover {
    async fn approve_unknown(&self, host: &str, port: u16, fingerprint: &str) -> bool {
        let (request, rx) = self.book.register(host, port, fingerprint);
        let request_id = request.request_id.clone();
        // フロントの購読前でも `pending_host_key_requests` で取り込めるよう、登録してから通知する。
        if self.app.emit(EVENT_HOST_KEY_REQUEST, request).is_err() {
            self.book.cancel(&request_id);
            return false;
        }
        // タイムアウト・ウィンドウ破棄時は拒否（安全側）。
        let answer = tokio::time::timeout(HOST_KEY_APPROVAL_TIMEOUT, rx).await;
        self.book.cancel(&request_id);
        matches!(answer, Ok(Ok(true)))
    }
}

pub struct AppState {
    pub manager: SessionManager,
    known_hosts: Arc<FileKnownHosts>,
    credentials: KeychainStore,
    approver: Arc<TauriApprover>,
    approvals: Arc<ApprovalBook>,
    pub(crate) log_paths: LogPathReserver,
    pub(crate) profiles: ProfileStore,
    pub(crate) settings: SettingsStore,
    pub(crate) session_state: SessionStateStore,
    pub(crate) recent: RecentStore,
    pub(crate) snippets: SnippetStore,
    pub(crate) macros: MacroStore,
    pub(crate) highlights: HighlightStore,
    pub(crate) keybindings: KeybindingStore,
}

impl AppState {
    pub fn new(app: &AppHandle) -> Result<Self, tauri::Error> {
        let dir = app.path().app_data_dir()?;
        let approvals = Arc::new(ApprovalBook::default());
        Ok(Self {
            manager: SessionManager::new(Arc::new(TauriSink(app.clone()))),
            known_hosts: Arc::new(FileKnownHosts::new(dir.join("known_hosts.json"))),
            credentials: KeychainStore::new(KEYCHAIN_SERVICE),
            approver: Arc::new(TauriApprover {
                app: app.clone(),
                book: approvals.clone(),
            }),
            approvals,
            log_paths: LogPathReserver::default(),
            profiles: ProfileStore::new(dir.join("profiles.json")),
            settings: SettingsStore::new(dir.join("settings.json")),
            session_state: SessionStateStore::new(dir.join("session_state.json")),
            recent: RecentStore::new(dir.join("recent.json")),
            snippets: SnippetStore::new(dir.join("snippets.json")),
            macros: MacroStore::new(dir.join("macros.json")),
            highlights: HighlightStore::new(dir.join("highlights.json")),
            keybindings: KeybindingStore::new(dir.join("keybindings.json")),
        })
    }
}

/// 未指定なら `xterm-256color`。許可した種類以外は拒否する。
fn term_for(label: Option<&str>) -> CommandResult<String> {
    match label {
        None => Ok(DEFAULT_TERM.into()),
        Some(t) if TERM_TYPES.contains(&t) => Ok(t.into()),
        Some(t) => Err(CommandError::Invalid(format!(
            "未対応の端末の種類です: {t}"
        ))),
    }
}

fn size(cols: u16, rows: u16) -> CommandResult<TerminalSize> {
    Ok(TerminalSize::new(cols, rows)?)
}

/// 未指定ならUTF-8。
fn codec_for(label: Option<&str>) -> CommandResult<Codec> {
    Ok(match label {
        None => Codec::utf8(),
        Some(l) => Codec::new(l)?,
    })
}

fn credential_account(username: &str, host: &str, port: u16) -> String {
    format!("{username}@{host}:{port}")
}

/// 起動するシェル。ユーザー入力は受け取らず、環境の `SHELL` を `/etc/shells` で検証する。
fn login_shell() -> String {
    const FALLBACK: &str = "/bin/zsh";
    let Ok(shell) = std::env::var("SHELL") else {
        return FALLBACK.into();
    };
    let allowed = std::fs::read_to_string("/etc/shells")
        .map(|t| t.lines().any(|l| l.trim() == shell))
        .unwrap_or(false);
    if allowed { shell } else { FALLBACK.into() }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartLocalShell {
    cols: u16,
    rows: u16,
    encoding: Option<String>,
}

#[tauri::command]
pub async fn start_local_shell(
    state: State<'_, AppState>,
    req: StartLocalShell,
) -> CommandResult<String> {
    let codec = codec_for(req.encoding.as_deref())?;
    let session = LocalShellSession::spawn(LocalShellConfig {
        program: login_shell(),
        args: vec!["-l".into()],
        size: size(req.cols, req.rows)?,
        cwd: None,
    })?;
    Ok(state.manager.start(Box::new(session), codec).await)
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum SshAuthRequest {
    Password {
        /// 受け取った時点から、解放時に消去される型で持つ（途中でエラーになっても残さない）。
        password: Zeroizing<String>,
        remember: bool,
    },
    /// Keychain に保存済みのパスワードを使う。
    Keychain,
    #[serde(rename_all = "camelCase")]
    KeyFile {
        path: PathBuf,
        passphrase: Option<Zeroizing<String>>,
    },
    Agent,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartSsh {
    host: String,
    port: u16,
    username: String,
    auth: SshAuthRequest,
    cols: u16,
    rows: u16,
    encoding: Option<String>,
    /// 端末の種類（TERM）。未指定は `xterm-256color`。
    #[serde(default)]
    term_type: Option<String>,
    /// `~/.ssh/config` を使う（別名・User・Port・IdentityFile・ProxyJump の解決）。
    #[serde(default = "default_true")]
    use_ssh_config: bool,
    /// 踏み台（`[user@]host[:port],...`）。空なら `~/.ssh/config` の ProxyJump を使う。
    #[serde(default)]
    jump_hosts: String,
    /// ローカルポートフォワード（`-L`）。
    #[serde(default)]
    forwards: Vec<LocalForward>,
    /// SOCKS5 プロキシ（`-D`）の待ち受けポート。
    #[serde(default)]
    dynamic_forwards: Vec<u16>,
    /// リモートフォワード（`-R`）。
    #[serde(default)]
    remote_forwards: Vec<RemoteForward>,
    /// SSH Agent を接続先へ転送する（`-A`）。~/.ssh/config の `ForwardAgent yes` でも有効になる。
    #[serde(default)]
    agent_forwarding: bool,
}

fn default_true() -> bool {
    true
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// `~/.ssh/config` を読む。使わない設定・ホームが不明な場合は空の設定。
fn load_ssh_config(enabled: bool) -> Result<SshConfigFile, SshConfigError> {
    match (enabled, home_dir()) {
        (true, Some(home)) => SshConfigFile::load(&default_config_path(&home), Some(&home)),
        _ => Ok(SshConfigFile::default()),
    }
}

/// ダイアログのホスト名の候補にする、`~/.ssh/config` の別名。
#[tauri::command]
pub fn list_ssh_hosts() -> CommandResult<Vec<String>> {
    Ok(load_ssh_config(true)?.host_aliases())
}

#[tauri::command]
pub async fn start_ssh(
    app: AppHandle,
    state: State<'_, AppState>,
    req: StartSsh,
) -> CommandResult<String> {
    let codec = codec_for(req.encoding.as_deref())?;
    let config = load_ssh_config(req.use_ssh_config)?;
    let target = resolve_target(
        &config,
        &RequestedTarget {
            host: req.host.clone(),
            port: req.port,
            username: req.username.clone(),
            jump_hosts: req.jump_hosts.clone(),
        },
    )?;
    let account = credential_account(&target.username, &target.hostname, target.port);
    let mut remember: Option<Zeroizing<String>> = None;
    let auth = match req.auth {
        SshAuthRequest::Password {
            password,
            remember: r,
        } => {
            if r {
                remember = Some(password.clone());
            }
            SshAuth::Password(password)
        }
        SshAuthRequest::Keychain => {
            let saved = state.credentials.load(&account)?.ok_or_else(|| {
                CommandError::Invalid(format!("{account} のパスワードがKeychainにありません"))
            })?;
            SshAuth::Password(saved)
        }
        SshAuthRequest::KeyFile { path, passphrase } => SshAuth::PrivateKey {
            // 空なら、`~/.ssh/config` の IdentityFile から選ぶ。
            path: pick_identity_file(&path, &target.identity_files, home_dir().as_deref())?,
            passphrase,
        },
        SshAuthRequest::Agent => SshAuth::Agent,
    };
    // ~/.ssh/config の LocalForward / DynamicForward も合わせる（use_ssh_config が false なら空）。
    let (forwards, dynamic_forwards) = merge_forwards(
        req.forwards.clone(),
        req.dynamic_forwards.clone(),
        target.local_forwards.clone(),
        target.dynamic_forwards.clone(),
    );
    let remote_forwards =
        merge_remote_forwards(req.remote_forwards.clone(), target.remote_forwards.clone());
    let session = SshSession::connect(
        SshConfig {
            host: target.hostname.clone(),
            port: target.port,
            username: target.username.clone(),
            auth,
            size: size(req.cols, req.rows)?,
            term: term_for(req.term_type.as_deref())?,
            keepalive_interval: Some(SSH_KEEPALIVE),
            connect_timeout: SSH_CONNECT_TIMEOUT,
            jump_hosts: build_jump_hosts(&config, &target.jumps, &target.username),
            forwards,
            dynamic_forwards,
            remote_forwards,
            agent_forwarding: req.agent_forwarding || target.forward_agent,
            agent_socket: std::env::var_os("SSH_AUTH_SOCK").map(PathBuf::from),
        },
        state.known_hosts.clone(),
        state.approver.clone(),
    )
    .await?;
    // 認証に成功した場合のみ保存する。保存できなくても、できた接続は捨てない。
    if let Some(password) = remember
        && let Some(warning) = remember_password(&state.credentials, &account, &password)
        && let Err(e) = app.emit(EVENT_NOTICE, warning)
    {
        eprintln!("イベント送信に失敗しました ({EVENT_NOTICE}): {e}");
    }
    Ok(state.manager.start(Box::new(session), codec).await)
}

/// パスワードを Keychain に保存する。失敗したら、画面に出す知らせを返す（秘密は含めない）。
fn remember_password(
    credentials: &dyn CredentialStore,
    account: &str,
    password: &str,
) -> Option<String> {
    credentials.save(account, password).err().map(|e| {
        format!("接続しましたが、{account} のパスワードを Keychain に保存できませんでした: {e}")
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForgetSshPassword {
    host: String,
    port: u16,
    username: String,
    #[serde(default = "default_true")]
    use_ssh_config: bool,
}

/// Keychain に保存したパスワードを消し、消したアカウント名を返す。
///
/// アカウント名は、接続のとき（保存・読み出し）と同じ決め方にする。踏み台の指定は関係しないので、
/// 設定ファイルの経由先に従えなくても消せるように、踏み台なしとして解決する。
fn forget_password(
    credentials: &dyn CredentialStore,
    config: &SshConfigFile,
    req: &ForgetSshPassword,
) -> CommandResult<String> {
    let target = resolve_target(
        config,
        &RequestedTarget {
            host: req.host.clone(),
            port: req.port,
            username: req.username.clone(),
            jump_hosts: "none".into(),
        },
    )?;
    let account = credential_account(&target.username, &target.hostname, target.port);
    credentials.delete(&account)?;
    Ok(account)
}

/// この接続先の、Keychain に保存したパスワードを消す。保存していなくてもエラーにしない。
#[tauri::command]
pub fn forget_ssh_password(
    state: State<'_, AppState>,
    req: ForgetSshPassword,
) -> CommandResult<String> {
    let config = load_ssh_config(req.use_ssh_config)?;
    forget_password(&state.credentials, &config, &req)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartTelnet {
    host: String,
    port: u16,
    cols: u16,
    rows: u16,
    encoding: Option<String>,
    /// 端末の種類（TERM）。未指定は `xterm-256color`。
    #[serde(default)]
    term_type: Option<String>,
    #[serde(default)]
    tx_newline: TxNewline,
    #[serde(default)]
    rx_newline: RxNewline,
}

#[tauri::command]
pub async fn start_telnet(state: State<'_, AppState>, req: StartTelnet) -> CommandResult<String> {
    let codec = codec_for(req.encoding.as_deref())?;
    let session = TelnetSession::connect(TelnetConfig {
        host: req.host,
        port: req.port,
        size: size(req.cols, req.rows)?,
        term: term_for(req.term_type.as_deref())?,
        tx_newline: req.tx_newline,
        rx_newline: req.rx_newline,
        connect_timeout: CONNECT_TIMEOUT,
    })
    .await?;
    Ok(state.manager.start(Box::new(session), codec).await)
}

#[tauri::command]
pub async fn start_serial(
    state: State<'_, AppState>,
    config: SerialConfig,
    encoding: Option<String>,
) -> CommandResult<String> {
    let codec = codec_for(encoding.as_deref())?;
    let session: Box<dyn TerminalSession> = Box::new(SerialSession::open(&config)?);
    Ok(state.manager.start(session, codec).await)
}

#[tauri::command]
pub fn list_serial_ports() -> CommandResult<Vec<String>> {
    Ok(list_ports()?)
}

#[tauri::command]
pub async fn terminal_write(
    state: State<'_, AppState>,
    id: String,
    data: String,
) -> CommandResult<()> {
    Ok(state.manager.write(&id, &data).await?)
}

#[tauri::command]
pub async fn terminal_resize(
    state: State<'_, AppState>,
    id: String,
    cols: u16,
    rows: u16,
) -> CommandResult<()> {
    Ok(state.manager.resize(&id, size(cols, rows)?).await?)
}

/// シリアルの制御信号（DTR/RTS）を設定する。
#[tauri::command]
pub async fn serial_set_control(
    state: State<'_, AppState>,
    id: String,
    signal: ControlSignal,
    on: bool,
) -> CommandResult<()> {
    Ok(state.manager.set_control(&id, signal, on).await?)
}

/// シリアルにブレーク信号を送る。
#[tauri::command]
pub async fn serial_send_break(state: State<'_, AppState>, id: String) -> CommandResult<()> {
    Ok(state.manager.send_break(&id).await?)
}

/// 受信データの表示方法（テキスト／16進ダンプ）を切り替える。
#[tauri::command]
pub async fn set_display_mode(
    state: State<'_, AppState>,
    id: String,
    mode: DisplayMode,
) -> CommandResult<()> {
    Ok(state.manager.set_display(&id, mode).await?)
}

#[tauri::command]
pub async fn terminal_close(
    state: State<'_, AppState>,
    sftp: State<'_, crate::sftp_commands::SftpState>,
    id: String,
) -> CommandResult<()> {
    sftp.forget(&id).await;
    Ok(state.manager.close(&id).await?)
}

#[tauri::command]
pub async fn respond_host_key(
    state: State<'_, AppState>,
    request_id: String,
    approved: bool,
) -> CommandResult<()> {
    if state.approvals.respond(&request_id, approved) {
        Ok(())
    } else {
        Err(CommandError::Invalid(format!(
            "承認要求 {request_id} は存在しないか期限切れです"
        )))
    }
}

/// インストール済みのフォントの一覧（設定画面の選択肢）。時間がかかり得るため別スレッドで取得する。
#[tauri::command]
pub async fn list_fonts() -> CommandResult<Vec<FontFamily>> {
    tauri::async_runtime::spawn_blocking(crate::fonts::installed_families)
        .await
        .map_err(|e| CommandError::Invalid(format!("フォント一覧の取得が中断されました: {e}")))?
        .map_err(CommandError::from)
}

/// 未応答のホスト鍵承認要求。フロントが購読を始める前に出た要求を取り込むために使う。
#[tauri::command]
pub fn pending_host_key_requests(state: State<'_, AppState>) -> Vec<HostKeyRequest> {
    state.approvals.pending()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forgetting_a_saved_password_removes_the_entry_the_connection_would_use() {
        use crate::session::{CredentialStore, InMemoryStore};
        let store = InMemoryStore::default();
        store.save("deploy@prod.example.com:2222", "pw").unwrap();
        store.save("alice@other:22", "keep").unwrap();
        // 接続のときと同じく、~/.ssh/config の別名・User・Port を解決してから探す。
        let config = SshConfigFile::parse(
            "Host prod\n  HostName prod.example.com\n  User deploy\n  Port 2222\n  ProxyCommand nc %h %p\n",
            None,
        );
        let account = forget_password(
            &store,
            &config,
            &ForgetSshPassword {
                host: "prod".into(),
                port: 22,
                username: String::new(),
                use_ssh_config: true,
            },
        )
        .unwrap();
        assert_eq!(account, "deploy@prod.example.com:2222");
        assert!(store.load(&account).unwrap().is_none());
        assert!(store.load("alice@other:22").unwrap().is_some());
        // 無くてもエラーにしない（何度押してもよい）。ユーザー名が決まらなければエラー。
        let again = ForgetSshPassword {
            host: "nowhere".into(),
            port: 22,
            username: "u".into(),
            use_ssh_config: true,
        };
        assert!(forget_password(&store, &config, &again).is_ok());
        let nameless = ForgetSshPassword {
            host: "nowhere".into(),
            port: 22,
            username: String::new(),
            use_ssh_config: true,
        };
        assert!(forget_password(&store, &config, &nameless).is_err());
    }

    #[test]
    fn a_password_that_cannot_be_saved_is_a_warning_not_a_failed_connection() {
        use crate::session::{CredentialError, CredentialStore, InMemoryStore};
        struct Broken;
        impl CredentialStore for Broken {
            fn save(&self, _: &str, _: &str) -> Result<(), CredentialError> {
                Err(CredentialError::Poisoned)
            }
            fn load(&self, _: &str) -> Result<Option<Zeroizing<String>>, CredentialError> {
                Ok(None)
            }
            fn delete(&self, _: &str) -> Result<(), CredentialError> {
                Ok(())
            }
        }
        let warning = remember_password(&Broken, "alice@host:22", "pw").unwrap();
        assert!(warning.contains("alice@host:22"), "{warning}");
        assert!(warning.contains("ロックが破損"), "{warning}");
        assert!(!warning.contains("pw"), "{warning}");

        let store = InMemoryStore::default();
        assert_eq!(remember_password(&store, "alice@host:22", "pw"), None);
        assert!(store.load("alice@host:22").unwrap().is_some());
    }

    #[test]
    fn credential_account_format() {
        assert_eq!(
            credential_account("alice", "example.com", 22),
            "alice@example.com:22"
        );
    }

    #[test]
    fn term_for_defaults_and_allows_only_known_types() {
        assert_eq!(term_for(None).unwrap(), "xterm-256color");
        assert_eq!(term_for(Some("vt100")).unwrap(), "vt100");
        assert_eq!(term_for(Some("linux")).unwrap(), "linux");
        assert!(term_for(Some("")).is_err());
        assert!(term_for(Some("xterm; rm -rf /")).is_err());
        assert!(term_for(Some("VT100")).is_err());
    }

    #[test]
    fn login_shell_is_an_absolute_path() {
        assert!(login_shell().starts_with('/'));
    }

    #[test]
    fn codec_for_defaults_to_utf8_and_validates_label() {
        assert_eq!(codec_for(None).unwrap().name(), "UTF-8");
        assert_eq!(codec_for(Some("Shift_JIS")).unwrap().name(), "Shift_JIS");
        assert!(codec_for(Some("bogus")).is_err());
    }

    #[test]
    fn size_rejects_zero() {
        assert!(size(0, 10).is_err());
        assert!(size(80, 24).is_ok());
    }

    #[test]
    fn command_error_serializes_as_message() {
        let e = CommandError::Invalid("x".into());
        assert_eq!(serde_json::to_string(&e).unwrap(), "\"x\"");
    }

    #[test]
    fn ssh_auth_request_deserializes_by_kind() {
        let a: SshAuthRequest =
            serde_json::from_str(r#"{"kind":"password","password":"p","remember":true}"#).unwrap();
        assert!(matches!(a, SshAuthRequest::Password { remember: true, .. }));
        let a: SshAuthRequest =
            serde_json::from_str(r#"{"kind":"keyFile","path":"/k","passphrase":null}"#).unwrap();
        assert!(matches!(a, SshAuthRequest::KeyFile { .. }));
        assert!(serde_json::from_str::<SshAuthRequest>(r#"{"kind":"agent"}"#).is_ok());
        assert!(serde_json::from_str::<SshAuthRequest>(r#"{"kind":"bogus"}"#).is_err());
    }
}
