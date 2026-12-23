//! 利用者が自分で選んだローカルのパスの控え。
//!
//! 画面（WebView）が渡すパスは、そのままでは信用しない。ファイルダイアログで選ぶ・ウィンドウへ
//! ドロップするなど、利用者の操作でバックエンドが受け取ったパスだけをここに控え、コマンドは
//! 控えにあるパスだけを読み書きする。画面が乗っ取られても、任意のファイルを指定できない。

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// 控えておく数の上限。超えたら古いものから忘れる。
const MAX_APPROVED: usize = 10_000;

#[derive(Debug, Default)]
pub struct ApprovedPaths {
    paths: Mutex<VecDeque<PathBuf>>,
}

impl ApprovedPaths {
    pub fn approve(&self, path: impl Into<PathBuf>) {
        let path = path.into();
        // ロックの毒化は、控えの整合性を壊さないため無視してよい。
        let mut paths = self.paths.lock().unwrap_or_else(|e| e.into_inner());
        if paths.contains(&path) {
            return;
        }
        if paths.len() >= MAX_APPROVED {
            paths.pop_front();
        }
        paths.push_back(path);
    }

    pub fn approve_all<P: Into<PathBuf>>(&self, paths: impl IntoIterator<Item = P>) {
        for path in paths {
            self.approve(path);
        }
    }

    /// 控えにある、まさにそのパスか（親フォルダーや、中のファイルは別扱い）。
    pub fn contains(&self, path: &Path) -> bool {
        self.paths
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|p| p == path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_exact_paths_that_were_approved_are_accepted() {
        let approved = ApprovedPaths::default();
        assert!(!approved.contains(Path::new("/Users/me/a.txt")));
        approved.approve_all(["/Users/me/a.txt", "/Users/me/docs"]);
        assert!(approved.contains(Path::new("/Users/me/a.txt")));
        assert!(approved.contains(Path::new("/Users/me/docs")));
        // 選んだフォルダーの中や外、似た名前は、選んだことにならない。
        for other in [
            "/Users/me/docs/secret.txt",
            "/Users/me",
            "/Users/me/a.txt.bak",
            "/Users/me/docs/../.ssh/id_ed25519",
        ] {
            assert!(!approved.contains(Path::new(other)), "{other}");
        }
    }

    #[test]
    fn the_oldest_approvals_are_forgotten_when_the_list_is_full() {
        let approved = ApprovedPaths::default();
        for n in 0..=MAX_APPROVED {
            approved.approve(format!("/f/{n}"));
        }
        // 同じパスをもう一度控えても、増えない。
        approved.approve(format!("/f/{MAX_APPROVED}"));
        assert!(!approved.contains(Path::new("/f/0")));
        assert!(approved.contains(Path::new("/f/1")));
        assert!(approved.contains(Path::new(&format!("/f/{MAX_APPROVED}"))));
    }
}
