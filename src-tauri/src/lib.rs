mod db;
mod edit;

use rusqlite::Connection;
use std::sync::{Arc, Mutex, MutexGuard};
use tauri::{AppHandle, Manager, State};

struct Db(Arc<Mutex<Connection>>);

type CmdResult<T> = Result<T, String>;

fn err<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

fn lock(m: &Mutex<Connection>) -> CmdResult<MutexGuard<'_, Connection>> {
    m.lock().map_err(err)
}

/// audio 要素から読めるように、フォルダをアセットプロトコルの許可範囲に追加
fn allow_dir(app: &AppHandle, path: &str) -> CmdResult<()> {
    app.asset_protocol_scope().allow_directory(path, true).map_err(err)
}

/// スキャンは時間がかかるので UI スレッド外で実行
async fn scan(db: &Db, folders: Vec<db::Folder>) -> CmdResult<db::ScanResult> {
    let conn = db.0.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let mut c = lock(&conn)?;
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
async fn add_folder(app: AppHandle, db: State<'_, Db>, path: String) -> CmdResult<db::ScanResult> {
    allow_dir(&app, &path)?;
    let id = db::add_folder(&*lock(&db.0)?, &path).map_err(err)?;
    scan(&db, vec![db::Folder { id, path }]).await
}

#[tauri::command]
async fn rescan_all(db: State<'_, Db>) -> CmdResult<db::ScanResult> {
    let folders = db::list_folders(&*lock(&db.0)?).map_err(err)?;
    scan(&db, folders).await
}

#[tauri::command]
fn list_tracks(db: State<'_, Db>) -> CmdResult<Vec<db::Track>> {
    db::list_tracks(&*lock(&db.0)?).map_err(err)
}

#[tauri::command]
fn mark_played(db: State<'_, Db>, id: i64) -> CmdResult<()> {
    db::mark_played(&*lock(&db.0)?, id).map_err(err)
}

// ---------------- アルバム編集（タグ・名前の変更と取り消し） ----------------

#[tauri::command]
async fn read_album(dir: String) -> CmdResult<Vec<edit::FileTags>> {
    edit::read_dir(std::path::Path::new(&dir))
}

/// 検証 → 実行 → 取り消し情報を保存 → DB のパスを更新 → 再スキャン
async fn run_ops(app: &AppHandle, db: &Db, ops: Vec<edit::Op>, keep_undo: bool) -> CmdResult<db::ScanResult> {
    let errs = edit::validate(&ops);
    if !errs.is_empty() {
        return Err(errs.join("\n"));
    }
    let undo = tauri::async_runtime::spawn_blocking({
        let ops = ops.clone();
        move || edit::apply(&ops)
    })
    .await
    .map_err(err)??;
    let folders = {
        let c = lock(&db.0)?;
        let saved = if keep_undo { Some(serde_json::to_string(&undo).map_err(err)?) } else { None };
        db::kv_set(&c, "undo", saved.as_deref()).map_err(err)?;
        for op in &ops {
            if let edit::Op::Rename { from, to } = op {
                db::rename_paths(&c, from, to).map_err(err)?;
                if std::path::Path::new(to).is_dir() {
                    allow_dir(app, to)?;
                }
            }
        }
        db::list_folders(&c).map_err(err)?
    };
    scan(db, folders).await
}

#[tauri::command]
async fn apply_changes(app: AppHandle, db: State<'_, Db>, ops: Vec<edit::Op>) -> CmdResult<db::ScanResult> {
    run_ops(&app, &db, ops, true).await
}

#[tauri::command]
async fn undo_changes(app: AppHandle, db: State<'_, Db>) -> CmdResult<db::ScanResult> {
    let saved = db::kv_get(&*lock(&db.0)?, "undo").map_err(err)?.ok_or("取り消せる変更はありません")?;
    let ops: Vec<edit::Op> = serde_json::from_str(&saved).map_err(err)?;
    run_ops(&app, &db, ops, false).await // 取り消しの取り消しはしない
}

// ---------------- ジャケット（アプリのデータフォルダに保存。音楽フォルダには書かない） ----------------

fn covers_dir(app: &AppHandle) -> CmdResult<std::path::PathBuf> {
    Ok(app.path().app_data_dir().map_err(err)?.join("covers"))
}

#[tauri::command]
fn list_covers(app: AppHandle, db: State<'_, Db>) -> CmdResult<Vec<(String, String)>> {
    let base = covers_dir(&app)?;
    let rows = db::list_covers(&*lock(&db.0)?).map_err(err)?;
    Ok(rows.into_iter().map(|(d, f)| (d, base.join(f).to_string_lossy().into_owned())).collect())
}

/// JPEG を保存して登録（古い画像は削除）。data は画面側で 600×600 に切り抜き済み
#[tauri::command]
fn set_cover(app: AppHandle, db: State<'_, Db>, dir: String, data: Option<Vec<u8>>) -> CmdResult<()> {
    use std::hash::{BuildHasher, RandomState};
    let base = covers_dir(&app)?;
    std::fs::create_dir_all(&base).map_err(err)?;
    let file = match &data {
        Some(bytes) => {
            let name = format!("{:016x}.jpg", RandomState::new().hash_one(&dir));
            std::fs::write(base.join(&name), bytes).map_err(err)?;
            Some(name)
        }
        None => None,
    };
    if let Some(old) = db::set_cover(&*lock(&db.0)?, &dir, file.as_deref()).map_err(err)? {
        let _ = std::fs::remove_file(base.join(old));
    }
    Ok(())
}

// ---------------- プレイリスト ----------------

fn clean_name(name: &str) -> CmdResult<&str> {
    let n = name.trim();
    if n.is_empty() {
        return Err("プレイリスト名を入力してください".into());
    }
    Ok(n)
}

fn name_err(e: rusqlite::Error) -> String {
    match e.sqlite_error_code() {
        Some(rusqlite::ErrorCode::ConstraintViolation) => "同じ名前のプレイリストがあります".into(),
        _ => e.to_string(),
    }
}

#[tauri::command]
fn list_playlists(db: State<'_, Db>) -> CmdResult<Vec<db::Playlist>> {
    db::list_playlists(&*lock(&db.0)?).map_err(err)
}

#[tauri::command]
fn create_playlist(db: State<'_, Db>, name: String, track_ids: Vec<i64>) -> CmdResult<i64> {
    db::create_playlist(&mut *lock(&db.0)?, clean_name(&name)?, &track_ids).map_err(name_err)
}

#[tauri::command]
fn rename_playlist(db: State<'_, Db>, id: i64, name: String) -> CmdResult<()> {
    db::rename_playlist(&*lock(&db.0)?, id, clean_name(&name)?).map_err(name_err)
}

#[tauri::command]
fn delete_playlist(db: State<'_, Db>, id: i64) -> CmdResult<()> {
    db::delete_playlist(&*lock(&db.0)?, id).map_err(err)
}

#[tauri::command]
fn playlist_tracks(db: State<'_, Db>, id: i64) -> CmdResult<Vec<db::Track>> {
    db::playlist_tracks(&*lock(&db.0)?, id).map_err(err)
}

#[tauri::command]
fn set_playlist_tracks(db: State<'_, Db>, id: i64, track_ids: Vec<i64>) -> CmdResult<()> {
    db::set_playlist_tracks(&mut *lock(&db.0)?, id, &track_ids).map_err(err)
}

#[tauri::command]
fn append_to_playlist(db: State<'_, Db>, id: i64, track_ids: Vec<i64>) -> CmdResult<()> {
    db::append_to_playlist(&mut *lock(&db.0)?, id, &track_ids).map_err(err)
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
            let covers = dir.join("covers");
            std::fs::create_dir_all(&covers)?;
            app.asset_protocol_scope().allow_directory(&covers, false)?;
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            add_folder,
            rescan_all,
            list_tracks,
            mark_played,
            list_playlists,
            create_playlist,
            rename_playlist,
            delete_playlist,
            playlist_tracks,
            set_playlist_tracks,
            append_to_playlist,
            read_album,
            apply_changes,
            undo_changes,
            list_covers,
            set_cover
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
