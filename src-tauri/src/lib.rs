mod ai;
mod db;
mod edit;
mod fun;
mod media;
mod organize;
mod player;
mod text;

use rusqlite::Connection;
use std::sync::{Arc, Mutex, MutexGuard};
use tauri::{AppHandle, Emitter, Manager, State};

struct Db(Arc<Mutex<Connection>>);

type CmdResult<T> = Result<T, String>;

fn err<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

fn lock(m: &Mutex<Connection>) -> CmdResult<MutexGuard<'_, Connection>> {
    m.lock().map_err(err)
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
async fn add_folder(db: State<'_, Db>, path: String) -> CmdResult<db::ScanResult> {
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

// ---------------- 再生（エンジンは Rust 側。曲の並びと次の曲はフロントが決める） ----------------

#[tauri::command]
fn player_load(p: State<'_, player::Engine>, item: player::Item, at: f64, play: bool) {
    p.load(item, at, play);
}

#[tauri::command]
fn player_next(p: State<'_, player::Engine>, item: Option<player::Item>) {
    p.set_next(item);
}

#[tauri::command]
fn player_seek(p: State<'_, player::Engine>, at: f64) {
    p.seek(at);
}

#[tauri::command]
fn player_pause(p: State<'_, player::Engine>, paused: bool) {
    p.set_paused(paused);
}

#[tauri::command]
fn player_volume(p: State<'_, player::Engine>, v: f32) {
    p.set_volume(v);
}

// ---------------- アルバム編集（タグ・名前の変更と取り消し） ----------------

#[tauri::command]
async fn read_album(dir: String) -> CmdResult<Vec<edit::FileTags>> {
    edit::read_dir(std::path::Path::new(&dir))
}

/// 検証 → 実行 → 取り消し情報を保存 → DB のパスを更新 → 再スキャン
async fn run_ops(db: &Db, ops: Vec<edit::Op>, keep_undo: bool) -> CmdResult<db::ScanResult> {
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
            }
        }
        db::list_folders(&c).map_err(err)?
    };
    scan(db, folders).await
}

#[tauri::command]
async fn apply_changes(db: State<'_, Db>, ops: Vec<edit::Op>) -> CmdResult<db::ScanResult> {
    run_ops(&db, ops, true).await
}

#[tauri::command]
async fn undo_changes(db: State<'_, Db>) -> CmdResult<db::ScanResult> {
    let saved = db::kv_get(&*lock(&db.0)?, "undo").map_err(err)?.ok_or("取り消せる変更はありません")?;
    let ops: Vec<edit::Op> = serde_json::from_str(&saved).map_err(err)?;
    run_ops(&db, ops, false).await // 取り消しの取り消しはしない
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

// ---------------- AI 整理 ----------------

#[tauri::command]
fn set_api_key(key: String) -> CmdResult<()> {
    ai::set_key(&key)
}

#[tauri::command]
fn has_api_key() -> bool {
    ai::has_key()
}

#[tauri::command]
fn list_rules(db: State<'_, Db>) -> CmdResult<Vec<db::Rule>> {
    db::list_rules(&*lock(&db.0)?).map_err(err)
}

#[tauri::command]
fn save_rule(db: State<'_, Db>, name: String, prompt: String, rules: organize::Rules) -> CmdResult<()> {
    let json = serde_json::to_string_pretty(&rules).map_err(err)?;
    db::save_rule(&*lock(&db.0)?, clean_name(&name)?, &prompt, &json).map_err(err)
}

#[tauri::command]
fn delete_rule(db: State<'_, Db>, name: String) -> CmdResult<()> {
    db::delete_rule(&*lock(&db.0)?, &name).map_err(err)
}

async fn scan_root(root: String) -> CmdResult<Vec<organize::Album>> {
    tauri::async_runtime::spawn_blocking(move || organize::scan_root(&root)).await.map_err(err)?
}

#[derive(serde::Serialize)]
struct Compiled {
    rules: organize::Rules,
    usage: ai::Usage,
}

/// 自然言語 → 機械的なルール。サンプルは「気になる点」があるアルバムを優先して最大 3 つ
#[tauri::command]
async fn org_compile(root: String, text: String) -> CmdResult<Compiled> {
    let albums = scan_root(root.clone()).await?;
    let warns = organize::check(&albums);
    let mut idx: Vec<usize> = (0..albums.len()).collect();
    idx.sort_by_key(|&i| std::cmp::Reverse(warns[i].len()));
    let sample: Vec<organize::Album> = idx.into_iter().take(3).map(|i| albums[i].clone()).collect();
    let mut usage = ai::Usage::default();
    let rules = ai::compile_rules(&text, &root, &sample, &mut usage).await?;
    Ok(Compiled { rules, usage })
}

#[derive(serde::Serialize)]
struct PlanItem {
    op: edit::Op,
    error: Option<String>,
    /// タグ変更なら変更前の値（プレビュー表示用）
    old: Option<std::collections::BTreeMap<String, String>>,
}

fn plan_items(rules: &organize::Rules, root: &str, albums: &[organize::Album]) -> CmdResult<Vec<PlanItem>> {
    let ops = organize::plan(rules, root, albums)?;
    let tags: std::collections::HashMap<&str, &std::collections::BTreeMap<String, String>> =
        albums.iter().flat_map(|a| a.files.iter().map(|f| (f.path.as_str(), &f.tags))).collect();
    Ok(edit::check_ops(&ops)
        .into_iter()
        .zip(ops)
        .map(|(error, op)| {
            let old = match &op {
                edit::Op::Tags { path, set } => tags
                    .get(path.as_str())
                    .map(|t| set.keys().map(|k| (k.clone(), t.get(k).cloned().unwrap_or_default())).collect()),
                _ => None,
            };
            PlanItem { op, error, old }
        })
        .collect())
}

/// ルール適用後の状態で、AI に点検してもらう対象（気になる点があり、未点検のもの）
struct ReviewTarget {
    album: organize::Album,
    warns: Vec<String>,
    key: String,
}

fn review_targets(root: &str, albums: &[organize::Album], items: &[PlanItem]) -> Vec<ReviewTarget> {
    use std::hash::{Hash, Hasher};
    let ok_ops: Vec<edit::Op> = items.iter().filter(|i| i.error.is_none()).map(|i| i.op.clone()).collect();
    let after = ai::simulate(albums, &ok_ops);
    let warns = organize::check(&after);
    after
        .into_iter()
        .zip(warns)
        .filter(|(_, w)| !w.is_empty())
        .map(|(album, warns)| {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            (ai::MODEL_REVIEW, ai::compact(0, &album, root, 40)).hash(&mut h);
            ReviewTarget { album, warns, key: format!("ai:{:016x}", h.finish()) }
        })
        .collect()
}

#[derive(serde::Serialize)]
struct Preview {
    items: Vec<PlanItem>,
    albums: usize,
    review_albums: usize,
    review_cached: usize,
    review_tokens: u64,
}

#[tauri::command]
async fn org_preview(db: State<'_, Db>, root: String, rules: organize::Rules) -> CmdResult<Preview> {
    let albums = scan_root(root.clone()).await?;
    let items = plan_items(&rules, &root, &albums)?;
    let targets = review_targets(&root, &albums, &items);
    let c = lock(&db.0)?;
    let cached = targets.iter().filter(|t| db::kv_get(&c, &t.key).ok().flatten().is_some()).count();
    let tokens = targets
        .iter()
        .filter(|t| db::kv_get(&c, &t.key).ok().flatten().is_none())
        .map(|t| ai::estimate_tokens(&ai::compact(0, &t.album, &root, 40)) + 30)
        .sum::<u64>();
    Ok(Preview { items, albums: albums.len(), review_albums: targets.len(), review_cached: cached, review_tokens: tokens })
}

#[derive(serde::Serialize)]
struct Reviewed {
    proposals: Vec<ai::Proposal>,
    usage: ai::Usage,
    sent: usize,
}

/// 点検：未点検のものを最大 limit アルバムだけ送り、結果をキャッシュ。点検済みはキャッシュから返す
#[tauri::command]
async fn org_review(db: State<'_, Db>, root: String, rules: organize::Rules, limit: usize) -> CmdResult<Reviewed> {
    let albums = scan_root(root.clone()).await?;
    let items = plan_items(&rules, &root, &albums)?;
    let targets = review_targets(&root, &albums, &items);
    let mut proposals: Vec<ai::Proposal> = vec![];
    let mut todo = vec![];
    {
        let c = lock(&db.0)?;
        for t in targets {
            match db::kv_get(&c, &t.key).map_err(err)? {
                Some(saved) => proposals.extend(serde_json::from_str::<Vec<ai::Proposal>>(&saved).unwrap_or_default()),
                None if todo.len() < limit => todo.push(t),
                None => {}
            }
        }
    }
    let mut usage = ai::Usage::default();
    let batch: Vec<(organize::Album, Vec<String>)> = todo.iter().map(|t| (t.album.clone(), t.warns.clone())).collect();
    let found = ai::review(&batch, &root, &mut usage).await?;
    let c = lock(&db.0)?;
    for t in &todo {
        let mine: Vec<&ai::Proposal> = found.iter().filter(|p| p.dir == t.album.dir).collect();
        db::kv_set(&c, &t.key, Some(&serde_json::to_string(&mine).map_err(err)?)).map_err(err)?;
    }
    proposals.extend(found);
    Ok(Reviewed { proposals, usage, sent: todo.len() })
}

/// 実行前の最終確認用：操作ごとのエラー
#[tauri::command]
fn check_ops(ops: Vec<edit::Op>) -> Vec<Option<String>> {
    edit::check_ops(&ops)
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

// ---------------- 開いたファイル（関連付け・ドラッグ＆ドロップ・「ファイルを開く」） ----------------

/// OS から渡されたファイルのうち、画面がまだ受け取っていないもの
#[derive(Default)]
struct Opened(Mutex<Vec<String>>);

/// ファイルを渡す：画面ができていればイベントで、まだなら取っておく（起動時は take_opened_files で受け取る）
fn hand_over(app: &AppHandle, paths: Vec<String>) {
    if paths.is_empty() {
        return;
    }
    app.state::<Opened>().0.lock().unwrap().extend(paths);
    let _ = app.emit("open-files", ());
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}

#[tauri::command]
fn take_opened_files(opened: State<'_, Opened>) -> Vec<String> {
    std::mem::take(&mut *opened.0.lock().unwrap())
}

/// ファイル・フォルダ（中の MP3）を曲として返す。ライブラリにない曲はライブラリ外として登録
#[tauri::command]
async fn open_files(db: State<'_, Db>, paths: Vec<String>) -> CmdResult<Vec<db::Track>> {
    let db = db.inner().0.clone();
    tauri::async_runtime::spawn_blocking(move || db::open_paths(&mut *lock(&db)?, &paths).map_err(err))
        .await
        .map_err(err)?
}

/// 開いたファイルを入れるプレイリストの id
#[tauri::command]
fn opened_playlist(db: State<'_, Db>) -> CmdResult<i64> {
    db::opened_playlist(&mut *lock(&db.0)?).map_err(err)
}

/// ドロップされた画像ファイルを読む（ジャケットなどの貼り付け用。画像の拡張子だけ）
#[tauri::command]
fn read_image_file(path: String) -> CmdResult<tauri::ipc::Response> {
    let p = std::path::Path::new(&path);
    let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    if !["png", "jpg", "jpeg", "webp", "gif", "bmp"].contains(&ext.as_str()) {
        return Err("画像ファイルではありません".into());
    }
    if p.metadata().map_err(err)?.len() > 50 << 20 {
        return Err("画像が大きすぎます".into());
    }
    Ok(tauri::ipc::Response::new(std::fs::read(p).map_err(err)?))
}

/// 起動引数のうち、存在するファイル・フォルダ（Windows で「このアプリで開く」をしたとき）
fn file_args(args: impl IntoIterator<Item = String>) -> Vec<String> {
    args.into_iter().skip(1).filter(|a| !a.starts_with('-') && std::path::Path::new(a).exists()).collect()
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        // 2 つ目の起動は、ファイルを今のウインドウに渡して終わる
        .plugin(tauri_plugin_single_instance::init(|app, argv, _cwd| hand_over(app, file_args(argv))))
        .plugin(tauri_plugin_dialog::init())
        .manage(Opened::default())
        .setup(|app| {
            let dir = app.path().app_data_dir()?;
            std::fs::create_dir_all(&dir)?;
            let conn = db::open(&dir.join("library.db"))?;
            media::init(app.handle());
            hand_over(app.handle(), file_args(std::env::args()));
            let h = app.handle().clone();
            app.manage(player::Engine::new(move |ev| {
                media::update(&h, &ev);
                let _ = h.emit("player", ev);
            }));
            app.manage(Db(Arc::new(Mutex::new(conn))));
            fun::init(app.handle());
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
            player_load,
            player_next,
            player_seek,
            player_pause,
            player_volume,
            fun::fun_level,
            fun::fun_image,
            fun::fun_disc,
            fun::fun_set_disc,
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
            set_cover,
            set_api_key,
            has_api_key,
            list_rules,
            save_rule,
            delete_rule,
            org_compile,
            org_preview,
            org_review,
            check_ops,
            take_opened_files,
            open_files,
            opened_playlist,
            read_image_file
        ])
        .build(tauri::generate_context!())
        .expect("error while running tauri application")
        .run(|_app, _ev| {
            // macOS：Finder の「このアプリで開く」・ダブルクリック
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Opened { urls } = _ev {
                let paths = urls.iter().filter_map(|u| u.to_file_path().ok()).map(|p| p.to_string_lossy().into_owned()).collect();
                hand_over(_app, paths);
            }
        });
}
