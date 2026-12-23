//! 保存データ（設定・保存済みの接続・スニペット・マクロなど）を読み書きするコマンド。

use tauri::State;

use crate::commands::{AppState, CommandResult};
use crate::highlights::HighlightRule;
use crate::keybindings::KeyBinding;
use crate::macros::Macro;
use crate::profiles::{Placement, Profile};
use crate::recent::RecentConnection;
use crate::session_state::SessionState;
use crate::settings::Settings;
use crate::snippets::Snippet;

/// 前回終了時のタブ構成（接続先のみ）。
#[tauri::command]
pub fn get_session_state(state: State<'_, AppState>) -> CommandResult<SessionState> {
    Ok(state.session_state.load()?)
}

/// 保存済みのショートカット（初期値から変えたものだけ）。
#[tauri::command]
pub fn get_keybindings(state: State<'_, AppState>) -> CommandResult<Vec<KeyBinding>> {
    Ok(state.keybindings.load()?)
}

/// ショートカットを検証して保存し、保存した内容を返す。
#[tauri::command]
pub fn save_keybindings(
    state: State<'_, AppState>,
    bindings: Vec<KeyBinding>,
) -> CommandResult<Vec<KeyBinding>> {
    Ok(state.keybindings.save(bindings)?)
}

/// 保存済みのハイライト規則。
#[tauri::command]
pub fn get_highlight_rules(state: State<'_, AppState>) -> CommandResult<Vec<HighlightRule>> {
    Ok(state.highlights.load()?)
}

/// ハイライト規則を検証して保存し、保存した内容を返す。
#[tauri::command]
pub fn save_highlight_rules(
    state: State<'_, AppState>,
    rules: Vec<HighlightRule>,
) -> CommandResult<Vec<HighlightRule>> {
    Ok(state.highlights.save(rules)?)
}

/// 保存済みのスニペット。
#[tauri::command]
pub fn get_snippets(state: State<'_, AppState>) -> CommandResult<Vec<Snippet>> {
    Ok(state.snippets.load()?)
}

/// スニペットを検証して保存し、保存した内容を返す。
#[tauri::command]
pub fn save_snippets(
    state: State<'_, AppState>,
    snippets: Vec<Snippet>,
) -> CommandResult<Vec<Snippet>> {
    Ok(state.snippets.save(snippets)?)
}

/// 保存済みのマクロ。
#[tauri::command]
pub fn get_macros(state: State<'_, AppState>) -> CommandResult<Vec<Macro>> {
    Ok(state.macros.load()?)
}

/// マクロを検証して保存し、保存した内容を返す。
#[tauri::command]
pub fn save_macros(state: State<'_, AppState>, macros: Vec<Macro>) -> CommandResult<Vec<Macro>> {
    Ok(state.macros.save(macros)?)
}

/// 最近使った接続先（新しい順）。
#[tauri::command]
pub fn get_recent_connections(state: State<'_, AppState>) -> CommandResult<Vec<RecentConnection>> {
    Ok(state.recent.load()?)
}

/// 最近使った接続先を保存する。パスワード類は保存されない。
#[tauri::command]
pub fn save_recent_connections(
    state: State<'_, AppState>,
    entries: Vec<RecentConnection>,
) -> CommandResult<()> {
    state.recent.save(entries)?;
    Ok(())
}

/// タブ構成を保存する。パスワード類は保存されない。
#[tauri::command]
pub fn save_session_state(state: State<'_, AppState>, session: SessionState) -> CommandResult<()> {
    state.session_state.save(session)?;
    Ok(())
}

#[tauri::command]
pub fn get_settings(state: State<'_, AppState>) -> CommandResult<Settings> {
    Ok(state.settings.load()?)
}

/// 設定を検証して保存し、保存した値を返す。
#[tauri::command]
pub fn save_settings(state: State<'_, AppState>, settings: Settings) -> CommandResult<Settings> {
    Ok(state.settings.save(settings)?)
}

#[tauri::command]
pub fn list_profiles(state: State<'_, AppState>) -> CommandResult<Vec<Profile>> {
    Ok(state.profiles.list()?)
}

/// 接続プロファイルを保存する（`id` があれば更新）。パスワード類は保存されない。
/// `tags` を渡したときだけ、フォルダーとタグも更新する（省略すると今のまま・新規なら空）。
#[tauri::command]
pub fn save_profile(
    state: State<'_, AppState>,
    id: Option<String>,
    name: String,
    values: serde_json::Value,
    folder: Option<String>,
    tags: Option<Vec<String>>,
) -> CommandResult<Profile> {
    let placement = match tags {
        Some(tags) => Some(Placement::normalized(folder.as_deref(), &tags)?),
        None => None,
    };
    Ok(state
        .profiles
        .save_with(id.as_deref(), &name, values, placement)?)
}

/// 接続プロファイルの名前・フォルダー・タグだけを変える。存在しなければ `None`。
#[tauri::command]
pub fn update_profile(
    state: State<'_, AppState>,
    id: String,
    name: String,
    folder: Option<String>,
    tags: Vec<String>,
) -> CommandResult<Option<Profile>> {
    let placement = Placement::normalized(folder.as_deref(), &tags)?;
    Ok(state.profiles.update_meta(&id, &name, placement)?)
}

#[tauri::command]
pub fn delete_profile(state: State<'_, AppState>, id: String) -> CommandResult<bool> {
    Ok(state.profiles.delete(&id)?)
}
