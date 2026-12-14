//! 遊び要素（play ブランチ）：音量のレベル、盤面画像の保存、画像の受け渡し
//! main との接点は lib.rs の `fun::init` とコマンドの登録だけ

use crate::player::Engine;
use rusqlite::OptionalExtension;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::Arc;
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager, State};

pub struct Fun {
    on: Arc<AtomicBool>,
}

/// エンジンの出力から左右のピークを取り、表示中だけ 15 回／秒送る（音が鳴っているかが分かる程度）
pub fn init(app: &AppHandle) {
    // アルバムごとの盤面画像（フォルダ名の変更は db::rename_paths で追従）
    if let Ok(c) = crate::lock(&app.state::<crate::Db>().0) {
        let _ = c.execute_batch("CREATE TABLE IF NOT EXISTS fun_discs (dir TEXT PRIMARY KEY, file TEXT NOT NULL);");
    }
    // 正の f32 はビット列の大小と値の大小が一致するので、fetch_max でピークを保てる
    let peaks = Arc::new([AtomicU32::new(0), AtomicU32::new(0)]);
    let p = peaks.clone();
    app.state::<Engine>().set_tap(Some(Box::new(move |s: &[f32]| {
        let (mut l, mut r) = (0.0f32, 0.0f32);
        for c in s.chunks_exact(2) {
            l = l.max(c[0].abs());
            r = r.max(c[1].abs());
        }
        p[0].fetch_max(l.to_bits(), Relaxed);
        p[1].fetch_max(r.to_bits(), Relaxed);
    })));
    let on = Arc::new(AtomicBool::new(false));
    app.manage(Fun { on: on.clone() });
    let h = app.clone();
    std::thread::Builder::new()
        .name("fun-level".into())
        .spawn(move || {
            let mut last = [0u8; 2];
            loop {
                std::thread::sleep(Duration::from_millis(66));
                let lv = peaks.each_ref().map(|a| level(f32::from_bits(a.swap(0, Relaxed))));
                if on.load(Relaxed) && (lv != last || lv != [0, 0]) {
                    last = lv;
                    let _ = h.emit("fun-level", lv);
                }
            }
        })
        .expect("thread");
}

/// ピーク（0〜1）を -48〜0 dB → 0〜255 に
fn level(peak: f32) -> u8 {
    let db = 20.0 * peak.max(1e-6).log10();
    (((db + 48.0) / 48.0).clamp(0.0, 1.0) * 255.0) as u8
}

#[tauri::command]
pub fn fun_level(fun: State<'_, Fun>, on: bool) {
    fun.on.store(on, Relaxed);
}

fn discs_dir(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(app.path().app_data_dir().map_err(|e| e.to_string())?.join("fun").join("discs"))
}

/// アプリのデータフォルダ内の画像（ジャケット・盤面）を渡す。
/// asset URL の画像を WebGL に使うと別オリジン扱いで読めないため、バイト列で渡す
#[tauri::command]
pub fn fun_image(app: AppHandle, path: String) -> Result<tauri::ipc::Response, String> {
    let base = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let p = std::fs::canonicalize(&path).map_err(|e| e.to_string())?;
    if !p.starts_with(std::fs::canonicalize(&base).map_err(|e| e.to_string())?) {
        return Err("アプリのデータフォルダ外の画像は読めません".into());
    }
    Ok(tauri::ipc::Response::new(std::fs::read(p).map_err(|e| e.to_string())?))
}

/// アルバムの盤面画像のパス（なければ None：ジャケットから作る）
#[tauri::command]
pub fn fun_disc(app: AppHandle, db: State<'_, crate::Db>, dir: String) -> Result<Option<String>, String> {
    let c = crate::lock(&db.0)?;
    let f: Option<String> = c
        .query_row("SELECT file FROM fun_discs WHERE dir = ?1", [&dir], |r| r.get(0))
        .optional()
        .map_err(|e| e.to_string())?;
    f.map(|f| discs_dir(&app).map(|d| d.join(f).to_string_lossy().into_owned())).transpose()
}

/// アルバムの盤面画像を保存（None で削除）。data は画面側で正方形に切り抜き済み
#[tauri::command]
pub fn fun_set_disc(app: AppHandle, db: State<'_, crate::Db>, dir: String, data: Option<Vec<u8>>) -> Result<(), String> {
    use std::hash::{BuildHasher, RandomState};
    let base = discs_dir(&app)?;
    let c = crate::lock(&db.0)?;
    let old: Option<String> = c
        .query_row("SELECT file FROM fun_discs WHERE dir = ?1", [&dir], |r| r.get(0))
        .optional()
        .map_err(|e| e.to_string())?;
    let e = |e: rusqlite::Error| e.to_string();
    match data {
        Some(bytes) => {
            std::fs::create_dir_all(&base).map_err(|e| e.to_string())?;
            let name = format!("{:016x}.webp", RandomState::new().hash_one(&dir));
            std::fs::write(base.join(&name), bytes).map_err(|e| e.to_string())?;
            c.execute("INSERT OR REPLACE INTO fun_discs(dir, file) VALUES (?1, ?2)", [&dir, &name]).map_err(e)?;
            if old.as_deref().is_some_and(|o| o != name) {
                let _ = std::fs::remove_file(base.join(old.unwrap()));
            }
        }
        None => {
            c.execute("DELETE FROM fun_discs WHERE dir = ?1", [&dir]).map_err(e)?;
            if let Some(o) = old {
                let _ = std::fs::remove_file(base.join(o));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn level_scale() {
        assert_eq!(super::level(0.0), 0);
        assert_eq!(super::level(1.0), 255);
        assert!((120..135).contains(&super::level(0.063))); // 約 -24 dB で中ほど
    }
}
