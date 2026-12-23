//! 設定などを 1 つの JSON ファイルに保存する、各ストア共通の土台。
//!
//! - 読み込み: ファイルがなければ既定値。壊れていればエラー（黙って空にしない）。
//! - 書き込み: 所有者だけが読み書きできる一時ファイルに書いてから置き換える（[`crate::atomic_file`]）。
//! - 壊れたファイルは上書きしない: 読めなかったファイルは、別名で残してから新しい内容を書く。
//!   画面は読み込みに失敗すると空の一覧で動き続けるので、そのまま保存すると元の内容が消えてしまう。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use serde::Serialize;
use serde::de::DeserializeOwned;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum JsonFileError {
    #[error("{context}: {source}")]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },
    #[error("{path} を解析できません: {source}")]
    Parse {
        path: String,
        #[source]
        source: serde_json::Error,
    },
}

/// 各ストアのエラー型に、`Io { context, source }` と `Parse { path, source }` の2つの変種があれば、
/// [`JsonFileError`] からの変換を定義する（メッセージの前置きは、ストアごとのものを使う）。
#[macro_export]
macro_rules! impl_from_json_file_error {
    ($error:ty) => {
        impl From<$crate::json_file::JsonFileError> for $error {
            fn from(e: $crate::json_file::JsonFileError) -> Self {
                match e {
                    $crate::json_file::JsonFileError::Io { context, source } => {
                        Self::Io { context, source }
                    }
                    $crate::json_file::JsonFileError::Parse { path, source } => {
                        Self::Parse { path, source }
                    }
                }
            }
        }
    };
}

#[derive(Debug)]
pub struct JsonFile {
    path: PathBuf,
    /// 読み込み→更新→書き込みを直列化する（同じプロセスの中で）。
    lock: Mutex<()>,
    /// 同時に書く一時ファイルの名前を分ける。
    counter: AtomicU64,
}

impl JsonFile {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            lock: Mutex::new(()),
            counter: AtomicU64::new(0),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    // ロックの毒化は保護対象のデータを持たないため無視してよい。
    fn guard(&self) -> MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn io(&self, action: &str, source: std::io::Error) -> JsonFileError {
        JsonFileError::Io {
            context: format!("{} の{action}", self.path.display()),
            source,
        }
    }

    fn read<T: DeserializeOwned>(&self) -> Result<Option<T>, JsonFileError> {
        match std::fs::read_to_string(&self.path) {
            Ok(text) => {
                serde_json::from_str(&text)
                    .map(Some)
                    .map_err(|source| JsonFileError::Parse {
                        path: self.path.display().to_string(),
                        source,
                    })
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(self.io("読み込み", e)),
        }
    }

    /// 保存済みの値。ファイルがなければ既定値。壊れていればエラー。
    pub fn load<T: DeserializeOwned + Default>(&self) -> Result<T, JsonFileError> {
        let _guard = self.guard();
        Ok(self.read()?.unwrap_or_default())
    }

    /// 値を保存する。いまあるファイルが `T` として読めないときは、別名で残してから書く。
    pub fn save<T: Serialize + DeserializeOwned>(&self, value: &T) -> Result<(), JsonFileError> {
        let text = serde_json::to_string_pretty(value).map_err(|e| JsonFileError::Io {
            context: "シリアライズ".into(),
            source: std::io::Error::other(e),
        })?;
        let _guard = self.guard();
        if matches!(self.read::<T>(), Err(JsonFileError::Parse { .. })) {
            self.set_aside()?;
        }
        let unique = self.counter.fetch_add(1, Ordering::Relaxed);
        crate::atomic_file::write_private(&self.path, text.as_bytes(), unique)
            .map_err(|e| self.io("書き込み", e))
    }

    /// 読めないファイルを `<名前>.corrupt-<日時>` に改名して残す。
    fn set_aside(&self) -> Result<(), JsonFileError> {
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
        let mut name = self.path.file_name().unwrap_or_default().to_os_string();
        name.push(format!(".corrupt-{stamp}"));
        let mut backup = self.path.with_file_name(name);
        // 同じ秒に重なったら、番号を付けて避ける（先に残したものを上書きしない）。
        let mut n = 1;
        while backup.exists() {
            let mut numbered = backup.clone().into_os_string();
            numbered.push(format!("-{n}"));
            backup = PathBuf::from(numbered);
            n += 1;
        }
        std::fs::rename(&self.path, &backup).map_err(|e| self.io("退避", e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str) -> (JsonFile, PathBuf) {
        let dir = std::env::temp_dir().join(format!("linkterm-json-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        (JsonFile::new(dir.join("nested").join("items.json")), dir)
    }

    fn backups(dir: &Path) -> Vec<PathBuf> {
        std::fs::read_dir(dir.join("nested"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.to_string_lossy().contains(".corrupt-"))
            .collect()
    }

    #[test]
    fn missing_file_loads_the_default_and_saved_values_round_trip() {
        use std::os::unix::fs::PermissionsExt;
        let (f, dir) = file("roundtrip");
        assert_eq!(f.load::<Vec<String>>().unwrap(), Vec::<String>::new());
        f.save(&vec!["a".to_string(), "b".to_string()]).unwrap();
        assert_eq!(f.load::<Vec<String>>().unwrap(), vec!["a", "b"]);
        let mode = std::fs::metadata(f.path()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        // 読める内容なら、退避はしない。
        f.save(&vec!["c".to_string()]).unwrap();
        assert!(backups(&dir).is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn corrupt_file_is_an_error_on_load_and_is_kept_aside_on_save() {
        let (f, dir) = file("corrupt");
        std::fs::create_dir_all(f.path().parent().unwrap()).unwrap();
        std::fs::write(f.path(), "{ not json").unwrap();
        assert!(matches!(
            f.load::<Vec<String>>(),
            Err(JsonFileError::Parse { .. })
        ));
        // 読み込みでは、ファイルに触らない。
        assert_eq!(std::fs::read_to_string(f.path()).unwrap(), "{ not json");

        // 保存しても、元の内容は別名で残る。
        f.save(&vec!["new".to_string()]).unwrap();
        assert_eq!(f.load::<Vec<String>>().unwrap(), vec!["new"]);
        let kept = backups(&dir);
        assert_eq!(kept.len(), 1);
        assert_eq!(std::fs::read_to_string(&kept[0]).unwrap(), "{ not json");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_file_of_the_wrong_shape_is_also_kept_aside() {
        let (f, dir) = file("shape");
        std::fs::create_dir_all(f.path().parent().unwrap()).unwrap();
        // JSON としては正しいが、このストアの形ではない。
        std::fs::write(f.path(), r#"{"version": 2}"#).unwrap();
        f.save(&vec!["new".to_string()]).unwrap();
        f.save(&vec!["newer".to_string()]).unwrap();
        let kept = backups(&dir);
        assert_eq!(kept.len(), 1);
        assert_eq!(
            std::fs::read_to_string(&kept[0]).unwrap(),
            r#"{"version": 2}"#
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
