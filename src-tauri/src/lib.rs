mod db;

use rusqlite::Connection;
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Manager, State};

struct Db(Arc<Mutex<Connection>>);

type CmdResult<T> = Result<T, String>;

fn err<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

/// audio 要素から読めるように、フォルダをアセットプロトコルの許可範囲に追加
fn allow_dir(app: &AppHandle, path: &str) -> CmdResult<()> {
    app.asset_protocol_scope().allow_directory(path, true).map_err(err)
}

#[tauri::command]
async fn add_folder(app: AppHandle, db: State<'_, Db>, path: String) -> CmdResult<db::ScanResult> {
    allow_dir(&app, &path)?;
    let conn = db.0.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let mut c = conn.lock().map_err(err)?;
        let id = db::add_folder(&c, &path).map_err(err)?;
        db::scan_folder(&mut c, id, &path).map_err(err)
    })
    .await
    .map_err(err)?
}

#[tauri::command]
async fn rescan_all(db: State<'_, Db>) -> CmdResult<db::ScanResult> {
    let conn = db.0.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let mut c = conn.lock().map_err(err)?;
        let folders = db::list_folders(&c).map_err(err)?;
        let mut total = db::ScanResult::default();
        for f in folders {
            let r = db::scan_folder(&mut c, f.id, &f.path).map_err(err)?;
            total.added += r.added;
            total.updated += r.updated;
            total.removed += r.removed;
        }
        Ok(total)
    })
    .await
    .map_err(err)?
}

#[tauri::command]
fn list_folders(db: State<'_, Db>) -> CmdResult<Vec<db::Folder>> {
    db::list_folders(&db.0.lock().map_err(err)?).map_err(err)
}

#[tauri::command]
fn remove_folder(db: State<'_, Db>, id: i64) -> CmdResult<()> {
    db::remove_folder(&db.0.lock().map_err(err)?, id).map_err(err)
}

#[tauri::command]
fn list_tracks(db: State<'_, Db>, query: Option<String>) -> CmdResult<Vec<db::Track>> {
    db::list_tracks(&db.0.lock().map_err(err)?, query.as_deref()).map_err(err)
}

#[tauri::command]
fn mark_played(db: State<'_, Db>, id: i64) -> CmdResult<()> {
    db::mark_played(&db.0.lock().map_err(err)?, id).map_err(err)
}

// ---------------- プレイリスト ----------------

fn clean_name(name: &str) -> CmdResult<String> {
    let n = name.trim();
    if n.is_empty() {
        return Err("プレイリスト名を入力してください".into());
    }
    Ok(n.to_string())
}

fn name_err(e: rusqlite::Error) -> String {
    match e.sqlite_error_code() {
        Some(rusqlite::ErrorCode::ConstraintViolation) => "同じ名前のプレイリストがあります".into(),
        _ => e.to_string(),
    }
}

#[tauri::command]
fn list_playlists(db: State<'_, Db>) -> CmdResult<Vec<db::Playlist>> {
    db::list_playlists(&db.0.lock().map_err(err)?).map_err(err)
}

#[tauri::command]
fn create_playlist(db: State<'_, Db>, name: String, track_ids: Option<Vec<i64>>) -> CmdResult<i64> {
    let name = clean_name(&name)?;
    let mut c = db.0.lock().map_err(err)?;
    db::create_playlist(&mut c, &name, track_ids.as_deref().unwrap_or(&[])).map_err(name_err)
}

#[tauri::command]
fn rename_playlist(db: State<'_, Db>, id: i64, name: String) -> CmdResult<()> {
    let name = clean_name(&name)?;
    db::rename_playlist(&db.0.lock().map_err(err)?, id, &name).map_err(name_err)
}

#[tauri::command]
fn delete_playlist(db: State<'_, Db>, id: i64) -> CmdResult<()> {
    db::delete_playlist(&db.0.lock().map_err(err)?, id).map_err(err)
}

#[tauri::command]
fn playlist_tracks(db: State<'_, Db>, id: i64) -> CmdResult<Vec<db::Track>> {
    db::playlist_tracks(&db.0.lock().map_err(err)?, id).map_err(err)
}

#[tauri::command]
fn set_playlist_tracks(db: State<'_, Db>, id: i64, track_ids: Vec<i64>) -> CmdResult<()> {
    db::set_playlist_tracks(&mut db.0.lock().map_err(err)?, id, &track_ids).map_err(err)
}

#[tauri::command]
fn append_to_playlist(db: State<'_, Db>, id: i64, track_ids: Vec<i64>) -> CmdResult<()> {
    db::append_to_playlist(&mut db.0.lock().map_err(err)?, id, &track_ids).map_err(err)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let dir = app.path().app_data_dir()?;
            std::fs::create_dir_all(&dir)?;
            let conn = db::open(&dir.join("library.db"))?;
            // 登録済みフォルダを起動時に再許可
            for f in db::list_folders(&conn)? {
                let _ = app.asset_protocol_scope().allow_directory(&f.path, true);
            }
            app.manage(Db(Arc::new(Mutex::new(conn))));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            add_folder,
            rescan_all,
            list_folders,
            remove_folder,
            list_tracks,
            mark_played,
            list_playlists,
            create_playlist,
            rename_playlist,
            delete_playlist,
            playlist_tracks,
            set_playlist_tracks,
            append_to_playlist
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
