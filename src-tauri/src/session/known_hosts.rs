//! SSHホスト鍵の検証。公開鍵のフィンガープリントのみを保存する（秘密情報ではない）。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;

use super::TerminalError;

/// 保存済みフィンガープリントと提示されたものの照合結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostKeyStatus {
    Trusted,
    /// 初回接続。ユーザーの承認が必要。
    Unknown,
    /// 保存済みと異なる。中間者攻撃の可能性があるため常に拒否する。
    Mismatch {
        expected: String,
    },
}

pub trait KnownHostsStore: Send + Sync {
    fn lookup(&self, host: &str, port: u16) -> Result<Option<String>, TerminalError>;
    fn save(&self, host: &str, port: u16, fingerprint: &str) -> Result<(), TerminalError>;
}

/// 未知のホスト鍵をユーザーに承認させる（UIのダイアログが実装する）。
#[async_trait]
pub trait HostKeyApprover: Send + Sync {
    async fn approve_unknown(&self, host: &str, port: u16, fingerprint: &str) -> bool;
}

pub fn check_host_key(
    store: &dyn KnownHostsStore,
    host: &str,
    port: u16,
    fingerprint: &str,
) -> Result<HostKeyStatus, TerminalError> {
    Ok(match store.lookup(host, port)? {
        None => HostKeyStatus::Unknown,
        Some(saved) if saved == fingerprint => HostKeyStatus::Trusted,
        Some(expected) => HostKeyStatus::Mismatch { expected },
    })
}

/// 照合し、未知の場合のみ承認を求めて保存する。受け入れ可なら `Ok(())`。
pub async fn verify_host_key(
    store: &dyn KnownHostsStore,
    approver: &dyn HostKeyApprover,
    host: &str,
    port: u16,
    fingerprint: &str,
) -> Result<(), TerminalError> {
    match check_host_key(store, host, port, fingerprint)? {
        HostKeyStatus::Trusted => Ok(()),
        HostKeyStatus::Unknown => {
            if approver.approve_unknown(host, port, fingerprint).await {
                store.save(host, port, fingerprint)
            } else {
                Err(TerminalError::HostKeyRejected(format!(
                    "{host}:{port} のホスト鍵が承認されませんでした"
                )))
            }
        }
        HostKeyStatus::Mismatch { expected } => {
            Err(changed_key(host, port, &expected, fingerprint))
        }
    }
}

fn changed_key(host: &str, port: u16, saved: &str, presented: &str) -> TerminalError {
    TerminalError::HostKeyRejected(format!(
        "{host}:{port} のホスト鍵が変更されています（保存済み: {saved}, 提示: {presented}）"
    ))
}

fn key(host: &str, port: u16) -> String {
    format!("{host}:{port}")
}

#[derive(Debug, Default)]
pub struct InMemoryKnownHosts {
    items: Mutex<HashMap<String, String>>,
}

impl KnownHostsStore for InMemoryKnownHosts {
    fn lookup(&self, host: &str, port: u16) -> Result<Option<String>, TerminalError> {
        let items = self.items.lock().expect("known_hostsのロックが破損");
        Ok(items.get(&key(host, port)).cloned())
    }

    fn save(&self, host: &str, port: u16, fingerprint: &str) -> Result<(), TerminalError> {
        let mut items = self.items.lock().expect("known_hostsのロックが破損");
        match items.get(&key(host, port)) {
            Some(saved) if saved == fingerprint => Ok(()),
            Some(saved) => Err(changed_key(host, port, saved, fingerprint)),
            None => {
                items.insert(key(host, port), fingerprint.into());
                Ok(())
            }
        }
    }
}

/// JSONファイルに保存するストア。
#[derive(Debug)]
pub struct FileKnownHosts {
    path: PathBuf,
    /// 読み込み→更新→書き込みを一連の処理として直列化する（同一プロセス内）。
    write_lock: Mutex<()>,
    tmp_counter: AtomicU64,
}

impl FileKnownHosts {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            write_lock: Mutex::new(()),
            tmp_counter: AtomicU64::new(0),
        }
    }

    fn read(&self) -> Result<HashMap<String, String>, TerminalError> {
        match std::fs::read_to_string(&self.path) {
            Ok(text) => serde_json::from_str(&text).map_err(|e| {
                TerminalError::io(
                    format!("{} の解析", self.path.display()),
                    std::io::Error::new(std::io::ErrorKind::InvalidData, e),
                )
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(HashMap::new()),
            Err(e) => Err(TerminalError::io(
                format!("{} の読み込み", self.path.display()),
                e,
            )),
        }
    }
}

impl KnownHostsStore for FileKnownHosts {
    fn lookup(&self, host: &str, port: u16) -> Result<Option<String>, TerminalError> {
        Ok(self.read()?.get(&key(host, port)).cloned())
    }

    fn save(&self, host: &str, port: u16, fingerprint: &str) -> Result<(), TerminalError> {
        // ロックの毒化は保護対象のデータを持たないため無視してよい。
        let _guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut all = self.read()?;
        match all.get(&key(host, port)) {
            Some(saved) if saved == fingerprint => return Ok(()),
            Some(saved) => return Err(changed_key(host, port, saved, fingerprint)),
            None => {}
        }
        all.insert(key(host, port), fingerprint.into());
        let text = serde_json::to_string_pretty(&all).map_err(|e| {
            TerminalError::io("known_hostsのシリアライズ", std::io::Error::other(e))
        })?;
        // 所有者だけが読み書きできる一時ファイルに書いてから置き換える（途中で失敗しても元を壊さない）。
        crate::atomic_file::write_private(
            &self.path,
            text.as_bytes(),
            self.tmp_counter.fetch_add(1, Ordering::Relaxed),
        )
        .map_err(|e| TerminalError::io(format!("{} の書き込み", self.path.display()), e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct FixedApprover {
        answer: bool,
        asked: AtomicUsize,
    }

    impl FixedApprover {
        fn new(answer: bool) -> Self {
            Self {
                answer,
                asked: AtomicUsize::new(0),
            }
        }
    }

    #[async_trait]
    impl HostKeyApprover for FixedApprover {
        async fn approve_unknown(&self, _: &str, _: u16, _: &str) -> bool {
            self.asked.fetch_add(1, Ordering::SeqCst);
            self.answer
        }
    }

    #[test]
    fn unknown_then_trusted_then_mismatch() {
        let store = InMemoryKnownHosts::default();
        assert_eq!(
            check_host_key(&store, "h", 22, "SHA256:a").unwrap(),
            HostKeyStatus::Unknown
        );
        store.save("h", 22, "SHA256:a").unwrap();
        assert_eq!(
            check_host_key(&store, "h", 22, "SHA256:a").unwrap(),
            HostKeyStatus::Trusted
        );
        assert_eq!(
            check_host_key(&store, "h", 22, "SHA256:b").unwrap(),
            HostKeyStatus::Mismatch {
                expected: "SHA256:a".into()
            }
        );
        // ポートが違えば別ホスト扱い
        assert_eq!(
            check_host_key(&store, "h", 2222, "SHA256:a").unwrap(),
            HostKeyStatus::Unknown
        );
    }

    #[tokio::test]
    async fn unknown_host_is_saved_only_when_approved() {
        let store = InMemoryKnownHosts::default();
        let no = FixedApprover::new(false);
        let r = verify_host_key(&store, &no, "h", 22, "SHA256:a").await;
        assert!(matches!(r, Err(TerminalError::HostKeyRejected(_))));
        assert!(store.lookup("h", 22).unwrap().is_none());

        let yes = FixedApprover::new(true);
        verify_host_key(&store, &yes, "h", 22, "SHA256:a")
            .await
            .unwrap();
        assert_eq!(store.lookup("h", 22).unwrap().as_deref(), Some("SHA256:a"));

        // 2回目は承認を求めない
        verify_host_key(&store, &yes, "h", 22, "SHA256:a")
            .await
            .unwrap();
        assert_eq!(yes.asked.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn mismatch_is_rejected_without_asking() {
        let store = InMemoryKnownHosts::default();
        store.save("h", 22, "SHA256:a").unwrap();
        let yes = FixedApprover::new(true);
        let r = verify_host_key(&store, &yes, "h", 22, "SHA256:evil").await;
        assert!(matches!(r, Err(TerminalError::HostKeyRejected(_))));
        assert_eq!(yes.asked.load(Ordering::SeqCst), 0);
        assert_eq!(store.lookup("h", 22).unwrap().as_deref(), Some("SHA256:a"));
    }

    #[test]
    fn file_store_persists_across_instances() {
        let dir = std::env::temp_dir().join(format!("linkterm-kh-{}", std::process::id()));
        let path = dir.join("nested").join("known_hosts.json");
        let _ = std::fs::remove_dir_all(&dir);

        let a = FileKnownHosts::new(&path);
        assert!(a.lookup("h", 22).unwrap().is_none());
        a.save("h", 22, "SHA256:a").unwrap();

        let b = FileKnownHosts::new(&path);
        assert_eq!(b.lookup("h", 22).unwrap().as_deref(), Some("SHA256:a"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_never_replaces_a_different_saved_key_and_keeps_the_file_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("linkterm-kh-keep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("known_hosts.json");
        let store = FileKnownHosts::new(&path);
        store.save("h", 22, "SHA256:a").unwrap();
        // 同じ鍵の保存は何度でもよい。
        store.save("h", 22, "SHA256:a").unwrap();
        // 別の鍵では上書きしない（2つの接続が同時に承認されても、後勝ちにしない）。
        let err = store.save("h", 22, "SHA256:b").unwrap_err();
        assert!(matches!(err, TerminalError::HostKeyRejected(_)), "{err}");
        assert_eq!(store.lookup("h", 22).unwrap().as_deref(), Some("SHA256:a"));
        let memory = InMemoryKnownHosts::default();
        memory.save("h", 22, "SHA256:a").unwrap();
        assert!(memory.save("h", 22, "SHA256:b").is_err());
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn corrupt_file_is_an_error_not_silently_reset() {
        let dir = std::env::temp_dir().join(format!("linkterm-kh-bad-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("known_hosts.json");
        std::fs::write(&path, "not json").unwrap();
        assert!(FileKnownHosts::new(&path).lookup("h", 22).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn concurrent_saves_do_not_lose_entries_or_corrupt_the_file() {
        let dir = std::env::temp_dir().join(format!("linkterm-kh-conc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("known_hosts.json");
        let store = Arc::new(FileKnownHosts::new(&path));
        let n = 32;
        let barrier = Arc::new(std::sync::Barrier::new(n));
        let handles: Vec<_> = (0..n)
            .map(|i| {
                let store = store.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    store
                        .save(&format!("host{i}"), 22, &format!("SHA256:fp{i}"))
                        .unwrap();
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        for i in 0..n {
            assert_eq!(
                store.lookup(&format!("host{i}"), 22).unwrap().as_deref(),
                Some(format!("SHA256:fp{i}").as_str()),
                "host{i} が失われた"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_leaves_no_temporary_files_behind() {
        let dir = std::env::temp_dir().join(format!("linkterm-kh-tmp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = FileKnownHosts::new(dir.join("known_hosts.json"));
        store.save("h", 22, "SHA256:a").unwrap();
        store.save("h2", 22, "SHA256:b").unwrap();
        let names: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["known_hosts.json".to_string()]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
