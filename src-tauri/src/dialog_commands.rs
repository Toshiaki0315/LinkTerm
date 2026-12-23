//! ファイルダイアログを開くコマンド。
//!
//! ダイアログは、バックエンドが開く。画面（WebView）は、読み書きするファイルのパスを渡せない
//! （選ばれたパスの扱いは [`crate::file_dialogs`]）。

use std::path::PathBuf;

use tauri::State;

use crate::commands::{AppState, CommandError, CommandResult};

/// バックエンドが開くファイルダイアログ。読み書きするパスは、ここで利用者が選んだものだけにする
/// （画面からはパスを渡せない）。ダイアログが閉じるまで待つので、専用のスレッドで実行する。
pub(crate) async fn run_dialog<T, F>(app: &tauri::AppHandle, show: F) -> CommandResult<T>
where
    T: Send + 'static,
    F: FnOnce(tauri_plugin_dialog::FileDialogBuilder<tauri::Wry>) -> T + Send + 'static,
{
    use tauri_plugin_dialog::DialogExt;
    let builder = app.dialog().file();
    tauri::async_runtime::spawn_blocking(move || show(builder))
        .await
        .map_err(|e| CommandError::Invalid(format!("ダイアログの処理が中断されました: {e}")))
}

/// 選ばれたパスを取り出す（パスにできない場所は選べなかったものとして扱う）。
pub(crate) fn chosen(path: Option<tauri_plugin_dialog::FilePath>) -> Option<PathBuf> {
    path.and_then(|p| p.into_path().ok())
}

/// 画面の内容を、保存ダイアログで選んだ場所へテキストとして保存する（所有者のみ読み書き可）。
/// 保存したパスを返す（キャンセルなら `None`）。`default_name` は、ダイアログの初期のファイル名にだけ使う。
#[tauri::command]
pub async fn save_screen_text(
    app: tauri::AppHandle,
    content: String,
    default_name: String,
) -> CommandResult<Option<String>> {
    let name = crate::file_dialogs::safe_default_name(&default_name);
    let path = run_dialog(&app, move |d| {
        chosen(
            d.add_filter("テキスト", &["txt"])
                .set_file_name(name)
                .blocking_save_file(),
        )
    })
    .await?;
    crate::file_dialogs::save_text(&content, || path)
}

/// `.ttl` ファイルを、ファイルダイアログで選んで読む（UTF-8 または Shift_JIS）。キャンセルなら `None`。
#[tauri::command]
pub async fn pick_macro_file(
    app: tauri::AppHandle,
) -> CommandResult<Option<crate::file_dialogs::PickedMacro>> {
    let path = run_dialog(&app, |d| {
        chosen(
            d.add_filter("Tera Term マクロ", &["ttl"])
                .add_filter("すべてのファイル", &["*"])
                .blocking_pick_file(),
        )
    })
    .await?;
    crate::file_dialogs::read_macro(|| path)
}

/// 保存済みの接続をすべて、保存ダイアログで選んだファイルへ書き出す（パスワード類は含めない）。
/// キャンセルなら `None`。
#[tauri::command]
pub async fn export_profiles_dialog(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> CommandResult<Option<crate::file_dialogs::ExportDone>> {
    let path = run_dialog(&app, |d| {
        chosen(
            d.add_filter("LinkTerm の接続", &["json"])
                .set_file_name("linkterm-profiles.json")
                .blocking_save_file(),
        )
    })
    .await?;
    crate::file_dialogs::export_profiles(&state.profiles, || path)
}

/// 書き出したファイルを、ファイルダイアログで選んで、保存済みの接続を取り込む。同じ内容のものは加えない。
/// キャンセルなら `None`。
#[tauri::command]
pub async fn import_profiles_dialog(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> CommandResult<Option<crate::profiles::ImportReport>> {
    let path = run_dialog(&app, |d| {
        chosen(
            d.add_filter("LinkTerm の接続", &["json"])
                .add_filter("すべてのファイル", &["*"])
                .blocking_pick_file(),
        )
    })
    .await?;
    crate::file_dialogs::import_profiles(&state.profiles, || path)
}
