//! 遊び要素（play ブランチ）：スペクトラムの計算、盤の画像の保存、画像の受け渡し
//! main との接点は lib.rs の `fun::init` とコマンドの登録だけ

use crate::player::Engine;
use ringbuf::traits::{Consumer, Producer, Split};
use ringbuf::HeapRb;
use rustfft::{num_complex::Complex, FftPlanner};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Arc;
use std::time::Duration;
use rusqlite::OptionalExtension;
use tauri::{AppHandle, Emitter, Manager, State};

pub struct Fun {
    on: Arc<AtomicBool>,
}

const N: usize = 2048; // FFT の長さ（48kHz で約 43ms）
const BANDS: usize = 24;

/// エンジンの出力を受け取り、表示中だけ 30 回／秒スペクトラムを送る
pub fn init(app: &AppHandle) {
    // アルバムごとの盤面画像（フォルダ名の変更は db::rename_paths で追従）
    if let Ok(c) = crate::lock(&app.state::<crate::Db>().0) {
        let _ = c.execute_batch("CREATE TABLE IF NOT EXISTS fun_discs (dir TEXT PRIMARY KEY, file TEXT NOT NULL);");
    }
    let (mut prod, mut cons) = HeapRb::<f32>::new(1 << 15).split();
    let engine = app.state::<Engine>();
    // 出力コールバック内で呼ばれる：モノラルにして積むだけ（確保なし）
    engine.set_tap(Some(Box::new(move |s: &[f32]| {
        prod.push_iter(s.chunks_exact(2).map(|c| (c[0] + c[1]) * 0.5));
    })));
    let on = Arc::new(AtomicBool::new(false));
    app.manage(Fun { on: on.clone() });
    let h = app.clone();
    std::thread::Builder::new()
        .name("fun-spectrum".into())
        .spawn(move || {
            let fft = FftPlanner::<f32>::new().plan_fft_forward(N);
            let hann: Vec<f32> = (0..N).map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / N as f32).cos()).collect();
            let mut win = vec![0.0f32; N];
            let mut buf = vec![Complex::new(0.0, 0.0); N];
            let mut tmp = vec![0.0f32; 1 << 15];
            let mut silent = true;
            loop {
                std::thread::sleep(Duration::from_millis(33));
                let n = cons.pop_slice(&mut tmp);
                if !on.load(Relaxed) {
                    continue;
                }
                if n == 0 {
                    // 止まったら 1 回だけ 0 を送る
                    if !silent {
                        silent = true;
                        let _ = h.emit("fun-spectrum", [0u8; BANDS]);
                    }
                    continue;
                }
                silent = false;
                // 直近 N サンプルの窓を更新
                let n = n.min(N);
                win.copy_within(n.., 0);
                win[N - n..].copy_from_slice(&tmp[..n]);
                for (b, (&x, &w)) in buf.iter_mut().zip(win.iter().zip(&hann)) {
                    *b = Complex::new(x * w, 0.0);
                }
                fft.process(&mut buf);
                let _ = h.emit("fun-spectrum", bands(&buf, h.state::<Engine>().rate()));
            }
        })
        .expect("thread");
}

/// 40Hz〜16kHz を対数で 24 帯域に分け、各帯域の最大値を -66〜0 dB → 0〜255 にする
fn bands(buf: &[Complex<f32>], rate: u32) -> [u8; BANDS] {
    let (lo, hi) = (40.0f32, 16_000.0f32);
    let bin = |f: f32| ((f * N as f32 / rate as f32).round() as usize).clamp(1, N / 2 - 1);
    let norm = 4.0 / N as f32; // 窓（ハン）の平均 0.5 と片側スペクトルの分
    let mut out = [0u8; BANDS];
    for (i, o) in out.iter_mut().enumerate() {
        let f0 = lo * (hi / lo).powf(i as f32 / BANDS as f32);
        let f1 = lo * (hi / lo).powf((i + 1) as f32 / BANDS as f32);
        let a = bin(f0);
        let b = (bin(f1) - 1).max(a); // 隣の帯域と同じ値を拾わないよう、上端は含めない
        let m = buf[a..=b].iter().map(|c| c.norm()).fold(0.0, f32::max) * norm;
        let db = 20.0 * m.max(1e-6).log10();
        *o = (((db + 66.0) / 66.0).clamp(0.0, 1.0) * 255.0) as u8;
    }
    out
}

#[tauri::command]
pub fn fun_spectrum(fun: State<'_, Fun>, on: bool) {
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
    use super::*;

    #[test]
    fn sine_lands_in_its_band() {
        let rate = 48_000;
        let mut buf: Vec<Complex<f32>> = (0..N)
            .map(|i| {
                let w = 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / N as f32).cos();
                Complex::new((std::f32::consts::TAU * 1000.0 * i as f32 / rate as f32).sin() * 0.5 * w, 0.0)
            })
            .collect();
        FftPlanner::new().plan_fft_forward(N).process(&mut buf);
        let b = bands(&buf, rate);
        let top = (0..BANDS).max_by_key(|&i| b[i]).unwrap();
        let f0 = 40.0 * 400f32.powf(top as f32 / BANDS as f32);
        let f1 = 40.0 * 400f32.powf((top + 1) as f32 / BANDS as f32);
        assert!(f0 <= 1000.0 && 1000.0 <= f1, "{top} {f0}-{f1} {b:?}");
        assert!(b[top] > 220, "-6dB の正弦波は上の方に届く: {}", b[top]);
        assert!(b[0] < 60 && b[BANDS - 1] < 60, "{b:?}");
    }
}
