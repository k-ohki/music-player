use lofty::prelude::*;
use lofty::probe::Probe;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use std::collections::HashSet;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};
use walkdir::WalkDir;

#[derive(Debug, Serialize, Clone)]
pub struct Track {
    pub id: i64,
    pub path: String,
    pub title: String,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub duration_ms: i64,
    pub bitrate: i64,
    pub sample_rate: i64,
    pub channels: i64,
}

pub struct Folder {
    pub id: i64,
    pub path: String,
}

#[derive(Debug, Serialize, Default)]
pub struct ScanResult {
    pub added: usize,
    pub updated: usize,
    pub removed: usize,
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn open(path: &Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open(path)?;
    conn.execute_batch(
        r#"
        PRAGMA journal_mode = WAL;
        PRAGMA foreign_keys = ON;
        CREATE TABLE IF NOT EXISTS folders (
            id       INTEGER PRIMARY KEY,
            path     TEXT NOT NULL UNIQUE,
            added_at INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS tracks (
            id          INTEGER PRIMARY KEY,
            -- NULL はライブラリ外のファイル（開いた・ドロップした曲。プレイリストからだけ使う）
            folder_id   INTEGER REFERENCES folders(id) ON DELETE CASCADE,
            path        TEXT NOT NULL UNIQUE,
            title       TEXT NOT NULL,
            artist      TEXT,
            album       TEXT,
            track_no    INTEGER,
            duration_ms INTEGER NOT NULL DEFAULT 0,
            bitrate     INTEGER NOT NULL DEFAULT 0,
            sample_rate INTEGER NOT NULL DEFAULT 0,
            channels    INTEGER NOT NULL DEFAULT 0,
            mtime       INTEGER NOT NULL DEFAULT 0,
            play_count  INTEGER NOT NULL DEFAULT 0,
            last_played INTEGER
        );
        CREATE INDEX IF NOT EXISTS idx_tracks_folder ON tracks(folder_id);
        CREATE INDEX IF NOT EXISTS idx_tracks_sort ON tracks(artist, album, track_no);
        CREATE TABLE IF NOT EXISTS playlists (
            id         INTEGER PRIMARY KEY,
            name       TEXT NOT NULL UNIQUE COLLATE NOCASE,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS playlist_tracks (
            playlist_id INTEGER NOT NULL REFERENCES playlists(id) ON DELETE CASCADE,
            position    INTEGER NOT NULL,
            track_id    INTEGER NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
            PRIMARY KEY (playlist_id, position)
        ) WITHOUT ROWID;
        CREATE INDEX IF NOT EXISTS idx_pt_track ON playlist_tracks(track_id);
        -- ジャケット：画像はアプリのデータフォルダに置き、アルバムのフォルダとの対応だけを持つ
        CREATE TABLE IF NOT EXISTS covers (
            dir  TEXT PRIMARY KEY,
            file TEXT NOT NULL
        );
        -- 整理ルール：自然言語の説明と、変換した機械的なルール（JSON）
        CREATE TABLE IF NOT EXISTS rules (
            name    TEXT PRIMARY KEY,
            prompt  TEXT NOT NULL,
            json    TEXT NOT NULL,
            updated INTEGER NOT NULL
        );
        -- 小さな設定値・直前の変更の取り消し情報など
        CREATE TABLE IF NOT EXISTS kv (
            key   TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );
        "#,
    )?;
    // v0.1 の DB には音声情報の列がない → 追加して次回スキャンで全曲を読み直す
    let has_bitrate: bool = conn
        .prepare("SELECT 1 FROM pragma_table_info('tracks') WHERE name = 'bitrate'")?
        .exists([])?;
    if !has_bitrate {
        conn.execute_batch(
            "ALTER TABLE tracks ADD COLUMN bitrate INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE tracks ADD COLUMN sample_rate INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE tracks ADD COLUMN channels INTEGER NOT NULL DEFAULT 0;
             UPDATE tracks SET mtime = 0;",
        )?;
    }
    // v0.3 までは folder_id が必須だった → ライブラリ外のファイルを入れられるよう作り直す
    let notnull: bool = conn.query_row("SELECT \"notnull\" FROM pragma_table_info('tracks') WHERE name = 'folder_id'", [], |r| r.get(0))?;
    if notnull {
        let sql: String = conn.query_row("SELECT sql FROM sqlite_master WHERE name = 'tracks'", [], |r| r.get(0))?;
        let sql = regex::Regex::new(r"folder_id\s+INTEGER\s+NOT\s+NULL").unwrap().replace(&sql, "folder_id INTEGER");
        let sql = sql.replacen("CREATE TABLE tracks", "CREATE TABLE tracks_new", 1);
        // 作り直しでプレイリストの中身が消えないよう、外部キーを一時的に切る
        conn.execute_batch(&format!(
            "PRAGMA foreign_keys = OFF;
             BEGIN;
             {sql};
             INSERT INTO tracks_new SELECT * FROM tracks;
             DROP TABLE tracks;
             ALTER TABLE tracks_new RENAME TO tracks;
             CREATE INDEX IF NOT EXISTS idx_tracks_folder ON tracks(folder_id);
             COMMIT;
             PRAGMA foreign_keys = ON;"
        ))?;
    }
    // どのプレイリストにも入っていないライブラリ外の曲は消す
    conn.execute("DELETE FROM tracks WHERE folder_id IS NULL AND id NOT IN (SELECT track_id FROM playlist_tracks)", [])?;
    // v0.3 までに読んだタグには、Shift_JIS が化けたままのものがある → 保存済みの文字列を直す
    if kv_get(&conn, "text_fixed")?.is_none() {
        let rows: Vec<(i64, String, Option<String>, Option<String>)> = conn
            .prepare("SELECT id, title, artist, album FROM tracks")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<Result<_, _>>()?;
        let tx = conn.unchecked_transaction()?;
        for (id, t, a, b) in rows {
            let f = |s: Option<String>| s.map(crate::text::fix_owned);
            tx.execute(
                "UPDATE tracks SET title = ?2, artist = ?3, album = ?4 WHERE id = ?1",
                params![id, crate::text::fix_owned(t), f(a), f(b)],
            )?;
        }
        tx.execute("INSERT OR REPLACE INTO kv(key, value) VALUES ('text_fixed', '1')", [])?;
        tx.commit()?;
    }
    Ok(conn)
}

pub fn list_folders(conn: &Connection) -> rusqlite::Result<Vec<Folder>> {
    let mut st = conn.prepare("SELECT id, path FROM folders ORDER BY path")?;
    let rows = st.query_map([], |r| Ok(Folder { id: r.get(0)?, path: r.get(1)? }))?;
    rows.collect()
}

pub fn add_folder(conn: &Connection, path: &str) -> rusqlite::Result<i64> {
    conn.execute(
        "INSERT OR IGNORE INTO folders(path, added_at) VALUES (?1, ?2)",
        params![path, now()],
    )?;
    conn.query_row("SELECT id FROM folders WHERE path = ?1", [path], |r| r.get(0))
}

struct Meta {
    title: String,
    artist: Option<String>,
    album: Option<String>,
    track_no: Option<i64>,
    duration_ms: i64,
    bitrate: i64,
    sample_rate: i64,
    channels: i64,
}

fn read_meta(path: &Path) -> Meta {
    let fallback = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut m = Meta { title: fallback, artist: None, album: None, track_no: None, duration_ms: 0, bitrate: 0, sample_rate: 0, channels: 0 };
    let Ok(probe) = Probe::open(path) else { return m };
    let Ok(tagged) = probe.read() else { return m };
    let pr = tagged.properties();
    m.duration_ms = pr.duration().as_millis() as i64;
    m.bitrate = pr.audio_bitrate().unwrap_or(0) as i64;
    m.sample_rate = pr.sample_rate().unwrap_or(0) as i64;
    m.channels = pr.channels().unwrap_or(0) as i64;
    if let Some(tag) = tagged.primary_tag().or_else(|| tagged.first_tag()) {
        let text = |v: Option<std::borrow::Cow<str>>| v.map(|s| crate::text::fix_owned(s.into_owned())).filter(|s| !s.trim().is_empty());
        if let Some(t) = text(tag.title()) {
            m.title = t;
        }
        m.artist = text(tag.artist());
        m.album = text(tag.album());
        m.track_no = tag.track().map(|n| n as i64);
    }
    m
}

fn is_mp3(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("mp3"))
        .unwrap_or(false)
}

/// フォルダを走査して差分だけDBに反映する（mtime が同じファイルはタグを読み直さない）
pub fn scan_folder(conn: &mut Connection, folder_id: i64, root: &str) -> rusqlite::Result<ScanResult> {
    let mut res = ScanResult::default();
    let tx = conn.transaction()?;
    let mut seen: HashSet<String> = HashSet::new();
    {
        let mut get = tx.prepare("SELECT mtime, folder_id FROM tracks WHERE path = ?1")?;
        let mut upsert = tx.prepare(
            "INSERT INTO tracks(folder_id, path, title, artist, album, track_no, duration_ms, mtime,
                                bitrate, sample_rate, channels)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT(path) DO UPDATE SET
               folder_id=COALESCE(tracks.folder_id, excluded.folder_id),
               title=excluded.title, artist=excluded.artist, album=excluded.album,
               track_no=excluded.track_no, duration_ms=excluded.duration_ms, mtime=excluded.mtime,
               bitrate=excluded.bitrate, sample_rate=excluded.sample_rate, channels=excluded.channels",
        )?;
        for entry in WalkDir::new(root).follow_links(true).into_iter().filter_map(Result::ok) {
            let p = entry.path();
            if !entry.file_type().is_file() || !is_mp3(p) {
                continue;
            }
            let path_s = p.to_string_lossy().into_owned();
            let mtime = entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            seen.insert(path_s.clone());
            let existing: Option<(i64, Option<i64>)> = get.query_row([&path_s], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
            // 変わっていなければ読まない（ライブラリ外として登録済みの曲は、ここでライブラリに入れる）
            if matches!(existing, Some((m, Some(_))) if m == mtime) {
                continue;
            }
            let m = read_meta(p);
            upsert.execute(params![
                folder_id, path_s, m.title, m.artist, m.album, m.track_no, m.duration_ms, mtime,
                m.bitrate, m.sample_rate, m.channels
            ])?;
            if existing.is_some() { res.updated += 1 } else { res.added += 1 }
        }
        // 消えたファイルを削除
        let mut list = tx.prepare("SELECT id, path FROM tracks WHERE folder_id = ?1")?;
        let gone: Vec<i64> = list
            .query_map([folder_id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?
            .filter_map(Result::ok)
            .filter(|(_, p)| !seen.contains(p))
            .map(|(id, _)| id)
            .collect();
        for id in gone {
            tx.execute("DELETE FROM tracks WHERE id = ?1", [id])?;
            res.removed += 1;
        }
    }
    tx.commit()?;
    Ok(res)
}

pub fn list_tracks(conn: &Connection) -> rusqlite::Result<Vec<Track>> {
    let mut st = conn.prepare(&format!(
        "SELECT {TRACK_COLS} FROM tracks t WHERE t.folder_id IS NOT NULL
         ORDER BY t.artist COLLATE NOCASE, t.album COLLATE NOCASE, t.track_no, t.title COLLATE NOCASE"
    ))?;
    let rows = st.query_map([], row_to_track)?;
    rows.collect()
}

const TRACK_COLS: &str =
    "t.id, t.path, t.title, t.artist, t.album, t.duration_ms, t.bitrate, t.sample_rate, t.channels";

fn row_to_track(r: &rusqlite::Row) -> rusqlite::Result<Track> {
    Ok(Track {
        id: r.get(0)?,
        path: r.get(1)?,
        title: r.get(2)?,
        artist: r.get(3)?,
        album: r.get(4)?,
        duration_ms: r.get(5)?,
        bitrate: r.get(6)?,
        sample_rate: r.get(7)?,
        channels: r.get(8)?,
    })
}

// ---------------- プレイリスト ----------------

#[derive(Debug, Serialize)]
pub struct Playlist {
    pub id: i64,
    pub name: String,
    pub count: i64,
}

pub fn list_playlists(conn: &Connection) -> rusqlite::Result<Vec<Playlist>> {
    let mut st = conn.prepare(
        "SELECT p.id, p.name, COUNT(pt.track_id) FROM playlists p
         LEFT JOIN playlist_tracks pt ON pt.playlist_id = p.id
         GROUP BY p.id ORDER BY p.name COLLATE NOCASE",
    )?;
    let rows = st.query_map([], |r| {
        Ok(Playlist { id: r.get(0)?, name: r.get(1)?, count: r.get(2)? })
    })?;
    rows.collect()
}

pub fn create_playlist(conn: &mut Connection, name: &str, track_ids: &[i64]) -> rusqlite::Result<i64> {
    let tx = conn.transaction()?;
    let t = now();
    tx.execute(
        "INSERT INTO playlists(name, created_at, updated_at) VALUES (?1, ?2, ?2)",
        params![name, t],
    )?;
    let id = tx.last_insert_rowid();
    insert_entries(&tx, id, 0, track_ids)?;
    tx.commit()?;
    Ok(id)
}

pub fn rename_playlist(conn: &Connection, id: i64, name: &str) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE playlists SET name = ?2, updated_at = ?3 WHERE id = ?1",
        params![id, name, now()],
    )?;
    Ok(())
}

pub fn delete_playlist(conn: &Connection, id: i64) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM playlists WHERE id = ?1", [id])?;
    Ok(())
}

pub fn playlist_tracks(conn: &Connection, id: i64) -> rusqlite::Result<Vec<Track>> {
    let mut st = conn.prepare(&format!(
        "SELECT {TRACK_COLS} FROM playlist_tracks pt JOIN tracks t ON t.id = pt.track_id
         WHERE pt.playlist_id = ?1 ORDER BY pt.position"
    ))?;
    let rows = st.query_map([id], row_to_track)?;
    rows.collect()
}

/// 並べ替え・削除後の全曲順をまとめて保存（位置は 0.. に振り直す）
pub fn set_playlist_tracks(conn: &mut Connection, id: i64, track_ids: &[i64]) -> rusqlite::Result<()> {
    let tx = conn.transaction()?;
    tx.execute("DELETE FROM playlist_tracks WHERE playlist_id = ?1", [id])?;
    insert_entries(&tx, id, 0, track_ids)?;
    touch(&tx, id)?;
    tx.commit()
}

/// 末尾に追加
pub fn append_to_playlist(conn: &mut Connection, id: i64, track_ids: &[i64]) -> rusqlite::Result<()> {
    let tx = conn.transaction()?;
    let next: i64 = tx.query_row(
        "SELECT COALESCE(MAX(position) + 1, 0) FROM playlist_tracks WHERE playlist_id = ?1",
        [id],
        |r| r.get(0),
    )?;
    insert_entries(&tx, id, next, track_ids)?;
    touch(&tx, id)?;
    tx.commit()
}

fn touch(conn: &Connection, id: i64) -> rusqlite::Result<()> {
    conn.execute("UPDATE playlists SET updated_at = ?2 WHERE id = ?1", params![id, now()])?;
    Ok(())
}

fn insert_entries(conn: &Connection, id: i64, start: i64, track_ids: &[i64]) -> rusqlite::Result<()> {
    let mut ins = conn.prepare(
        "INSERT INTO playlist_tracks(playlist_id, position, track_id) VALUES (?1, ?2, ?3)",
    )?;
    for (i, tid) in track_ids.iter().enumerate() {
        ins.execute(params![id, start + i as i64, tid])?;
    }
    Ok(())
}

pub fn mark_played(conn: &Connection, id: i64) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE tracks SET play_count = play_count + 1, last_played = ?2 WHERE id = ?1",
        params![id, now()],
    )?;
    Ok(())
}

// ---------------- ジャケット・設定値・名前変更の反映 ----------------

pub fn list_covers(conn: &Connection) -> rusqlite::Result<Vec<(String, String)>> {
    let mut st = conn.prepare("SELECT dir, file FROM covers")?;
    let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    rows.collect()
}

/// 登録して、置き換えられた古い画像ファイル名を返す
pub fn set_cover(conn: &Connection, dir: &str, file: Option<&str>) -> rusqlite::Result<Option<String>> {
    let old: Option<String> =
        conn.query_row("SELECT file FROM covers WHERE dir = ?1", [dir], |r| r.get(0)).optional()?;
    match file {
        Some(f) => conn.execute("INSERT OR REPLACE INTO covers(dir, file) VALUES (?1, ?2)", params![dir, f])?,
        None => conn.execute("DELETE FROM covers WHERE dir = ?1", [dir])?,
    };
    Ok(old)
}

pub fn kv_get(conn: &Connection, key: &str) -> rusqlite::Result<Option<String>> {
    conn.query_row("SELECT value FROM kv WHERE key = ?1", [key], |r| r.get(0)).optional()
}

pub fn kv_set(conn: &Connection, key: &str, value: Option<&str>) -> rusqlite::Result<()> {
    match value {
        Some(v) => conn.execute("INSERT OR REPLACE INTO kv(key, value) VALUES (?1, ?2)", params![key, v])?,
        None => conn.execute("DELETE FROM kv WHERE key = ?1", [key])?,
    };
    Ok(())
}

/// ファイル・フォルダの名前変更を DB の各パスに反映（配下のパスも含む）。
/// 再生回数・プレイリスト・ジャケットの対応はそのまま引き継がれる。
pub fn rename_paths(conn: &Connection, from: &str, to: &str) -> rusqlite::Result<()> {
    let sep = std::path::MAIN_SEPARATOR.to_string();
    for (table, col) in [("tracks", "path"), ("folders", "path"), ("covers", "dir"), ("fun_discs", "dir")] {
        conn.execute(
            &format!(
                "UPDATE {table} SET {col} = ?2 || substr({col}, length(?1) + 1)
                 WHERE {col} = ?1 OR substr({col}, 1, length(?1) + 1) = ?1 || ?3"
            ),
            params![from, to, sep],
        )?;
    }
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct Rule {
    pub name: String,
    pub prompt: String,
    pub json: String,
}

pub fn list_rules(conn: &Connection) -> rusqlite::Result<Vec<Rule>> {
    let mut st = conn.prepare("SELECT name, prompt, json FROM rules ORDER BY updated DESC")?;
    let rows = st.query_map([], |r| Ok(Rule { name: r.get(0)?, prompt: r.get(1)?, json: r.get(2)? }))?;
    rows.collect()
}

pub fn save_rule(conn: &Connection, name: &str, prompt: &str, json: &str) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO rules(name, prompt, json, updated) VALUES (?1, ?2, ?3, ?4)",
        params![name, prompt, json, now()],
    )?;
    Ok(())
}

pub fn delete_rule(conn: &Connection, name: &str) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM rules WHERE name = ?1", [name])?;
    Ok(())
}

/// 開いた・ドロップしたファイルとフォルダ（中の MP3 をパス順に）を曲として返す。
/// ライブラリにない曲は「ライブラリ外」（folder_id なし）として登録する
pub fn open_paths(conn: &mut Connection, paths: &[String]) -> rusqlite::Result<Vec<Track>> {
    let mut files: Vec<std::path::PathBuf> = vec![];
    for p in paths.iter().map(Path::new) {
        if p.is_dir() {
            let mut v: Vec<_> = WalkDir::new(p)
                .follow_links(true)
                .into_iter()
                .filter_map(Result::ok)
                .filter(|e| e.file_type().is_file() && is_mp3(e.path()))
                .map(|e| e.into_path())
                .collect();
            v.sort();
            files.extend(v);
        } else if p.is_file() && is_mp3(p) {
            files.push(p.to_path_buf());
        }
    }
    let tx = conn.transaction()?;
    let mut out = vec![];
    {
        let mut get = tx.prepare(&format!("SELECT {TRACK_COLS} FROM tracks t WHERE t.path = ?1"))?;
        for f in files {
            let path_s = f.to_string_lossy().into_owned();
            if let Some(t) = get.query_row([&path_s], row_to_track).optional()? {
                out.push(t);
                continue;
            }
            let m = read_meta(&f);
            let mtime = f
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs() as i64);
            tx.execute(
                "INSERT INTO tracks(folder_id, path, title, artist, album, track_no, duration_ms, mtime,
                                    bitrate, sample_rate, channels)
                 VALUES (NULL, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![path_s, m.title, m.artist, m.album, m.track_no, m.duration_ms, mtime, m.bitrate, m.sample_rate, m.channels],
            )?;
            out.push(get.query_row([&path_s], row_to_track)?);
        }
    }
    tx.commit()?;
    Ok(out)
}

/// 開いたファイルを入れるプレイリスト（なければ作る）
pub fn opened_playlist(conn: &mut Connection) -> rusqlite::Result<i64> {
    if let Some(id) = kv_get(conn, "opened_playlist")?.and_then(|v| v.parse::<i64>().ok()) {
        if conn.prepare("SELECT 1 FROM playlists WHERE id = ?1")?.exists([id])? {
            return Ok(id);
        }
    }
    let id = create_playlist(conn, "開いたファイル", &[])?;
    kv_set(conn, "opened_playlist", Some(&id.to_string()))?;
    Ok(id)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn migrates_folder_id_and_keeps_playlists() {
        let dir = std::env::temp_dir().join(format!("mp-db-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("old.db");
        let _ = std::fs::remove_file(&p);
        {
            // v0.3 の形（folder_id 必須）を作る
            let mut c = open(&p).unwrap();
            c.execute_batch(
                "PRAGMA foreign_keys = OFF; DROP TABLE tracks;
                 CREATE TABLE tracks (id INTEGER PRIMARY KEY, folder_id   INTEGER NOT NULL REFERENCES folders(id) ON DELETE CASCADE,
                   path TEXT NOT NULL UNIQUE, title TEXT NOT NULL, artist TEXT, album TEXT, track_no INTEGER,
                   duration_ms INTEGER NOT NULL DEFAULT 0, bitrate INTEGER NOT NULL DEFAULT 0, sample_rate INTEGER NOT NULL DEFAULT 0,
                   channels INTEGER NOT NULL DEFAULT 0, mtime INTEGER NOT NULL DEFAULT 0);
                 PRAGMA foreign_keys = ON;",
            )
            .unwrap();
            let f = add_folder(&c, "/m").unwrap();
            c.execute("INSERT INTO tracks(folder_id, path, title) VALUES (?1, '/m/a.mp3', 'A')", [f]).unwrap();
            let id = c.last_insert_rowid();
            create_playlist(&mut c, "P", &[id]).unwrap();
        }
        let mut c = open(&p).unwrap();
        let nn: bool = c.query_row("SELECT \"notnull\" FROM pragma_table_info('tracks') WHERE name = 'folder_id'", [], |r| r.get(0)).unwrap();
        assert!(!nn);
        let pl = list_playlists(&c).unwrap();
        assert_eq!(playlist_tracks(&c, pl[0].id).unwrap().len(), 1, "プレイリストの中身が残る");
        // ライブラリ外の曲：一覧には出ず、プレイリストにだけ入る
        let Some(src) = crate::player::source::tests::split_mp3s() else { return };
        let ts = open_paths(&mut c, &[src[0].parent().unwrap().to_string_lossy().into()]).unwrap();
        assert_eq!(ts.len(), 3);
        assert_eq!(list_tracks(&c).unwrap().len(), 1);
        let op = opened_playlist(&mut c).unwrap();
        assert_eq!(op, opened_playlist(&mut c).unwrap());
        set_playlist_tracks(&mut c, op, &ts.iter().map(|t| t.id).collect::<Vec<_>>()).unwrap();
        drop(c);
        // 再起動後も残り、プレイリストから外れた曲は消える
        let mut c = open(&p).unwrap();
        assert_eq!(playlist_tracks(&c, op).unwrap().len(), 3);
        set_playlist_tracks(&mut c, op, &[]).unwrap();
        drop(c);
        let c = open(&p).unwrap();
        let n: i64 = c.query_row("SELECT COUNT(*) FROM tracks", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
    }

    pub fn meta(p: &std::path::Path) -> (String, Option<String>, Option<String>) {
        let m = super::read_meta(p);
        (m.title, m.artist, m.album)
    }
}
