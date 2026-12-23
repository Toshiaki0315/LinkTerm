//! セッションのログ（受信内容のファイルへの記録）のコマンド。
//!
//! 保存先は、バックエンドが既定として渡したパスか、利用者が保存ダイアログで選んだパスだけ。

use std::path::PathBuf;

use tauri::{AppHandle, Manager, State};

use crate::commands::{AppState, CommandError, CommandResult};
use crate::dialog_commands::{chosen, run_dialog};
use crate::manager::{ManagerError, SessionManager};
use crate::session::{LogConfig, SessionLogger, TerminalError};

/// ログファイル名に使えるよう、英数字・`-`・`_`・`.` 以外を `_` に置き換える。
fn sanitize_file_stem(title: &str) -> String {
    let stem: String = title
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let stem = stem.trim_matches('.');
    if stem.is_empty() {
        "session".into()
    } else {
        stem.to_owned()
    }
}

/// 既定ログパスの予約簿。
///
/// 存在確認だけでは同時に呼ばれたときに同じ候補を返してしまうため、返したパスを記録して以後は避ける。
#[derive(Debug, Default)]
pub struct LogPathReserver {
    reserved: std::sync::Mutex<std::collections::HashSet<PathBuf>>,
}

impl LogPathReserver {
    /// `<dir>/<stem>-<timestamp>.log`。存在する、または予約済みなら `-1`, `-2` … を付けて避け、
    /// 返すパスを予約する。
    pub fn reserve(&self, dir: &std::path::Path, stem: &str, timestamp: &str) -> PathBuf {
        // 確認と予約を同じロック内で行い、同時呼び出しでも重複させない。
        // ロックの毒化は集合の整合性を壊さないため無視してよい。
        let mut reserved = self.reserved.lock().unwrap_or_else(|e| e.into_inner());
        let candidates = std::iter::once(dir.join(format!("{stem}-{timestamp}.log")))
            .chain((1..).map(|n| dir.join(format!("{stem}-{timestamp}-{n}.log"))));
        for path in candidates {
            if !path.exists() && reserved.insert(path.clone()) {
                return path;
            }
        }
        unreachable!("候補は無限に続く")
    }

    /// 利用者が保存ダイアログで選んだパスを、ログの保存先として使えるようにする。
    pub fn approve(&self, path: PathBuf) {
        self.reserved
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(path);
    }

    /// 既定の保存先として渡したパスか、利用者がダイアログで選んだパスか。
    pub fn is_approved(&self, path: &std::path::Path) -> bool {
        self.reserved
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(path)
    }
}

/// ログの保存先の既定値（`~/Library/Logs/<identifier>/<title>-<日時>.log`）。ディレクトリも作成する。
#[tauri::command]
pub fn default_log_path(
    app: AppHandle,
    state: State<'_, AppState>,
    title: String,
) -> CommandResult<String> {
    let dir = app
        .path()
        .app_log_dir()
        .map_err(|e| CommandError::Invalid(format!("ログディレクトリを取得できません: {e}")))?;
    std::fs::create_dir_all(&dir).map_err(|e| {
        CommandError::Terminal(TerminalError::io(format!("{} の作成", dir.display()), e))
    })?;
    let timestamp = chrono::Local::now().format("%Y%m%d-%H%M%S-%3f");
    let path = state
        .log_paths
        .reserve(&dir, &sanitize_file_stem(&title), &timestamp.to_string());
    Ok(path.to_string_lossy().into_owned())
}

#[tauri::command]
pub async fn start_session_log(
    state: State<'_, AppState>,
    id: String,
    config: LogConfig,
) -> CommandResult<()> {
    begin_session_log(&state.manager, &state.log_paths, &id, &config).await
}

/// ログの保存先を、保存ダイアログで選ぶ。選んだパスは、ログの保存先として使えるようになる。
/// キャンセルなら `None`。`default_name` は、ダイアログの初期のファイル名にだけ使う。
#[tauri::command]
pub async fn pick_log_path(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    default_name: String,
) -> CommandResult<Option<String>> {
    let name = crate::file_dialogs::safe_default_name(&default_name);
    let path = run_dialog(&app, move |d| {
        chosen(
            d.add_filter("ログ", &["log", "txt"])
                .set_file_name(name)
                .blocking_save_file(),
        )
    })
    .await?;
    Ok(path.map(|path| {
        let shown = path.to_string_lossy().into_owned();
        state.log_paths.approve(path);
        shown
    }))
}

/// ログを開始する。ファイルを開く（上書きなら切り詰める）前に、保存先とセッションを確認する。
///
/// 保存先は、既定として渡したパスか、利用者が保存ダイアログで選んだパスだけ。画面（WebView）が
/// 乗っ取られても、任意のファイルへ書き込ませない。
async fn begin_session_log(
    manager: &SessionManager,
    paths: &LogPathReserver,
    id: &str,
    config: &LogConfig,
) -> CommandResult<()> {
    if !paths.is_approved(&config.path) {
        return Err(CommandError::Invalid(format!(
            "{} は、選んだ保存先ではないため、ログを記録できません。「変更…」から選び直してください",
            config.path.display()
        )));
    }
    if !manager.contains(id).await {
        return Err(ManagerError::UnknownSession(id.to_owned()).into());
    }
    let logger = SessionLogger::open(config)?;
    Ok(manager.set_logger(id, Some(logger)).await?)
}

#[tauri::command]
pub async fn stop_session_log(state: State<'_, AppState>, id: String) -> CommandResult<()> {
    Ok(state.manager.set_logger(&id, None).await?)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use super::*;
    use crate::manager::EventSink;
    use crate::session::{Codec, LocalShellConfig, LocalShellSession, TerminalSize};

    #[test]
    fn sanitize_file_stem_replaces_unsafe_characters() {
        assert_eq!(sanitize_file_stem("alice@example.com"), "alice_example.com");
        assert_eq!(sanitize_file_stem("../../etc/passwd"), "_.._etc_passwd");
        assert_eq!(
            sanitize_file_stem("cu.usbserial @115200"),
            "cu.usbserial__115200"
        );
        assert_eq!(sanitize_file_stem("..."), "session");
        assert_eq!(sanitize_file_stem(""), "session");
    }

    #[test]
    fn reserve_is_plain_when_free() {
        let dir = std::env::temp_dir().join(format!("linkterm-ulp-free-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(
            LogPathReserver::default().reserve(&dir, "alice", "20260101-000000-123"),
            dir.join("alice-20260101-000000-123.log")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reserve_avoids_existing_files() {
        let dir = std::env::temp_dir().join(format!("linkterm-ulp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let reserver = LogPathReserver::default();
        let mut seen = std::collections::HashSet::new();
        for _ in 0..5 {
            let p = reserver.reserve(&dir, "t", "20260101-000000-000");
            assert!(seen.insert(p.clone()), "重複: {p:?}");
            std::fs::write(&p, "x").unwrap();
        }
        assert!(dir.join("t-20260101-000000-000-1.log").exists());
        assert!(dir.join("t-20260101-000000-000-4.log").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reserve_returns_distinct_paths_even_before_files_exist() {
        let dir = std::env::temp_dir().join(format!("linkterm-resv-{}", std::process::id()));
        let reserver = LogPathReserver::default();
        let a = reserver.reserve(&dir, "t", "20260101-000000-000");
        let b = reserver.reserve(&dir, "t", "20260101-000000-000");
        assert_ne!(a, b);
        assert_eq!(b, dir.join("t-20260101-000000-000-1.log"));
    }

    #[test]
    fn concurrent_reservations_never_collide() {
        let dir = std::env::temp_dir().join(format!("linkterm-resv-conc-{}", std::process::id()));
        let reserver = Arc::new(LogPathReserver::default());
        let n = 32;
        let barrier = Arc::new(std::sync::Barrier::new(n));
        let handles: Vec<_> = (0..n)
            .map(|_| {
                let (r, b, d) = (reserver.clone(), barrier.clone(), dir.clone());
                std::thread::spawn(move || {
                    b.wait();
                    r.reserve(&d, "t", "20260101-000000-000")
                })
            })
            .collect();
        let paths: std::collections::HashSet<_> =
            handles.into_iter().map(|h| h.join().unwrap()).collect();
        assert_eq!(paths.len(), n);
    }

    struct NoopSink;
    impl EventSink for NoopSink {
        fn data(&self, _: &str, _: &[u8]) {}
        fn closed(&self, _: &str, _: Option<String>) {}
        fn log_error(&self, _: &str, _: &str) {}
        fn echo_changed(&self, _: &str, _: bool) {}
    }

    fn log_config(path: PathBuf, append: bool) -> LogConfig {
        LogConfig {
            path,
            mode: crate::session::LogMode::Text,
            timestamps: false,
            append,
        }
    }

    fn approved(path: &std::path::Path) -> LogPathReserver {
        let paths = LogPathReserver::default();
        paths.approve(path.to_path_buf());
        paths
    }

    #[tokio::test]
    async fn a_log_path_the_user_did_not_choose_is_refused_without_touching_the_file() {
        let dir = std::env::temp_dir().join(format!("linkterm-bsl-deny-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let victim = dir.join("victim.txt");
        std::fs::write(&victim, "keep me\n").unwrap();
        let manager = SessionManager::new(Arc::new(NoopSink));
        let session = LocalShellSession::spawn(LocalShellConfig {
            program: "/bin/cat".into(),
            args: vec![],
            size: TerminalSize::new(80, 24).unwrap(),
            cwd: None,
        })
        .unwrap();
        let id = manager.start(Box::new(session), Codec::utf8()).await;
        // 既定の保存先として渡したパスと、ダイアログで選んだパスだけを受け付ける。
        let paths = LogPathReserver::default();
        let reserved = paths.reserve(&dir, "tab", "20260101-000000-000");
        let r = begin_session_log(&manager, &paths, &id, &log_config(victim.clone(), false)).await;
        assert!(matches!(r, Err(CommandError::Invalid(_))), "{r:?}");
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep me\n");
        begin_session_log(&manager, &paths, &id, &log_config(reserved.clone(), false))
            .await
            .unwrap();
        assert!(reserved.exists());
        manager.close_all().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn begin_session_log_with_unknown_id_does_not_touch_the_file() {
        let dir = std::env::temp_dir().join(format!("linkterm-bsl-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("existing.log");
        std::fs::write(&path, "keep me\n").unwrap();
        let manager = SessionManager::new(Arc::new(NoopSink));
        let r = begin_session_log(
            &manager,
            &approved(&path),
            "no-such-session",
            &log_config(path.clone(), false),
        )
        .await;
        assert!(matches!(
            r,
            Err(CommandError::Manager(ManagerError::UnknownSession(_)))
        ));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "keep me\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn begin_session_log_starts_logging_for_a_live_session() {
        let dir = std::env::temp_dir().join(format!("linkterm-bsl-ok-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s.log");
        let manager = SessionManager::new(Arc::new(NoopSink));
        let session = LocalShellSession::spawn(LocalShellConfig {
            program: "/bin/cat".into(),
            args: vec![],
            size: TerminalSize::new(80, 24).unwrap(),
            cwd: None,
        })
        .unwrap();
        let id = manager.start(Box::new(session), Codec::utf8()).await;
        begin_session_log(
            &manager,
            &approved(&path),
            &id,
            &log_config(path.clone(), false),
        )
        .await
        .unwrap();
        manager.write(&id, "logged-line\r").await.unwrap();
        let ok = tokio::time::timeout(Duration::from_secs(5), async {
            while !std::fs::read_to_string(&path).is_ok_and(|t| t.contains("logged-line")) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        assert!(ok.is_ok());
        manager.close_all().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn overwrite_log_is_truncated_once_registered_with_a_live_session() {
        let dir = std::env::temp_dir().join(format!("linkterm-bsl-trunc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s.log");
        std::fs::write(&path, "old content\n").unwrap();
        let manager = SessionManager::new(Arc::new(NoopSink));
        let session = LocalShellSession::spawn(LocalShellConfig {
            program: "/bin/cat".into(),
            args: vec![],
            size: TerminalSize::new(80, 24).unwrap(),
            cwd: None,
        })
        .unwrap();
        let id = manager.start(Box::new(session), Codec::utf8()).await;
        begin_session_log(
            &manager,
            &approved(&path),
            &id,
            &log_config(path.clone(), false),
        )
        .await
        .unwrap();
        // 開始コマンドの応答の時点で切り詰め済み（待たずに確認できる）。
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "");
        manager.close_all().await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
