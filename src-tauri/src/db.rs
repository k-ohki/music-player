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
    pub track_no: Option<i64>,
    pub duration_ms: i64,
    pub play_count: i64,
}

#[derive(Debug, Serialize)]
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
            folder_id   INTEGER NOT NULL REFERENCES folders(id) ON DELETE CASCADE,
            path        TEXT NOT NULL UNIQUE,
            title       TEXT NOT NULL,
            artist      TEXT,
            album       TEXT,
            track_no    INTEGER,
            duration_ms INTEGER NOT NULL DEFAULT 0,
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
        "#,
    )?;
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

pub fn remove_folder(conn: &Connection, id: i64) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM folders WHERE id = ?1", [id])?;
    Ok(())
}

struct Meta {
    title: String,
    artist: Option<String>,
    album: Option<String>,
    track_no: Option<i64>,
    duration_ms: i64,
}

fn read_meta(path: &Path) -> Meta {
    let fallback = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut m = Meta { title: fallback, artist: None, album: None, track_no: None, duration_ms: 0 };
    let Ok(probe) = Probe::open(path) else { return m };
    let Ok(tagged) = probe.read() else { return m };
    m.duration_ms = tagged.properties().duration().as_millis() as i64;
    if let Some(tag) = tagged.primary_tag().or_else(|| tagged.first_tag()) {
        if let Some(t) = tag.title().filter(|t| !t.trim().is_empty()) {
            m.title = t.into_owned();
        }
        m.artist = tag.artist().map(|s| s.into_owned()).filter(|s| !s.trim().is_empty());
        m.album = tag.album().map(|s| s.into_owned()).filter(|s| !s.trim().is_empty());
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
        let mut get = tx.prepare("SELECT mtime FROM tracks WHERE path = ?1")?;
        let mut upsert = tx.prepare(
            "INSERT INTO tracks(folder_id, path, title, artist, album, track_no, duration_ms, mtime)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(path) DO UPDATE SET
               title=excluded.title, artist=excluded.artist, album=excluded.album,
               track_no=excluded.track_no, duration_ms=excluded.duration_ms, mtime=excluded.mtime",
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
            let existing: Option<i64> = get.query_row([&path_s], |r| r.get(0)).optional()?;
            if existing == Some(mtime) {
                continue;
            }
            let m = read_meta(p);
            upsert.execute(params![
                folder_id, path_s, m.title, m.artist, m.album, m.track_no, m.duration_ms, mtime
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

pub fn list_tracks(conn: &Connection, query: Option<&str>) -> rusqlite::Result<Vec<Track>> {
    let q = query.map(str::trim).unwrap_or("");
    let like = format!("%{}%", q.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
    let mut st = conn.prepare(
        "SELECT id, path, title, artist, album, track_no, duration_ms, play_count FROM tracks
         WHERE ?1 = '' OR title LIKE ?2 ESCAPE '\\' OR artist LIKE ?2 ESCAPE '\\' OR album LIKE ?2 ESCAPE '\\'
         ORDER BY artist COLLATE NOCASE, album COLLATE NOCASE, track_no, title COLLATE NOCASE",
    )?;
    let rows = st.query_map(params![q, like], row_to_track)?;
    rows.collect()
}

/// SELECT id, path, title, artist, album, track_no, duration_ms, play_count の順で取る前提
fn row_to_track(r: &rusqlite::Row) -> rusqlite::Result<Track> {
    Ok(Track {
        id: r.get(0)?,
        path: r.get(1)?,
        title: r.get(2)?,
        artist: r.get(3)?,
        album: r.get(4)?,
        track_no: r.get(5)?,
        duration_ms: r.get(6)?,
        play_count: r.get(7)?,
    })
}

// ---------------- プレイリスト ----------------

#[derive(Debug, Serialize)]
pub struct Playlist {
    pub id: i64,
    pub name: String,
    pub count: i64,
    pub duration_ms: i64,
}

pub fn list_playlists(conn: &Connection) -> rusqlite::Result<Vec<Playlist>> {
    let mut st = conn.prepare(
        "SELECT p.id, p.name, COUNT(t.id), COALESCE(SUM(t.duration_ms), 0)
         FROM playlists p
         LEFT JOIN playlist_tracks pt ON pt.playlist_id = p.id
         LEFT JOIN tracks t ON t.id = pt.track_id
         GROUP BY p.id ORDER BY p.name COLLATE NOCASE",
    )?;
    let rows = st.query_map([], |r| {
        Ok(Playlist { id: r.get(0)?, name: r.get(1)?, count: r.get(2)?, duration_ms: r.get(3)? })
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
    let mut st = conn.prepare(
        "SELECT t.id, t.path, t.title, t.artist, t.album, t.track_no, t.duration_ms, t.play_count
         FROM playlist_tracks pt JOIN tracks t ON t.id = pt.track_id
         WHERE pt.playlist_id = ?1 ORDER BY pt.position",
    )?;
    let rows = st.query_map([id], row_to_track)?;
    rows.collect()
}

/// 並べ替え・削除後の全曲順をまとめて保存（位置は 0.. に振り直す）
pub fn set_playlist_tracks(conn: &mut Connection, id: i64, track_ids: &[i64]) -> rusqlite::Result<()> {
    let tx = conn.transaction()?;
    tx.execute("DELETE FROM playlist_tracks WHERE playlist_id = ?1", [id])?;
    insert_entries(&tx, id, 0, track_ids)?;
    tx.execute("UPDATE playlists SET updated_at = ?2 WHERE id = ?1", params![id, now()])?;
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
    tx.execute("UPDATE playlists SET updated_at = ?2 WHERE id = ?1", params![id, now()])?;
    tx.commit()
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
