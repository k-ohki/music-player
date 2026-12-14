//! ファイル 1 本のデコード（ステレオ f32 インターリーブで取り出す）と、出力レートへの変換

use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{Fft, FixedSync, Resampler};
use std::fs::File;
use std::path::Path;
use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::codecs::CodecParameters;
use symphonia::core::errors::Error as SymErr;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo, TrackType};
use symphonia::core::io::{MediaSourceStream, MediaSourceStreamOptions};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::Time;

pub type Res<T> = Result<T, String>;

fn e<E: std::fmt::Display>(x: E) -> String {
    x.to_string()
}

pub struct Source {
    format: Box<dyn FormatReader>,
    dec: Box<dyn AudioDecoder>,
    track: u32,
    pub rate: u32,
    /// 曲の長さ（秒）。不明なら 0
    pub dur: f64,
    tmp: Vec<f32>,
    /// シーク直後に捨てるフレーム数（正確なシークのため）
    skip: usize,
}

impl Source {
    pub fn open(path: &Path) -> Res<Self> {
        let file = File::open(path).map_err(e)?;
        let mss = MediaSourceStream::new(Box::new(file), MediaSourceStreamOptions::default());
        let mut hint = Hint::new();
        if let Some(ext) = path.extension().and_then(|x| x.to_str()) {
            hint.with_extension(ext);
        }
        let format = symphonia::default::get_probe()
            .probe(&hint, mss, FormatOptions::default(), MetadataOptions::default())
            .map_err(e)?;
        let t = format.default_track(TrackType::Audio).ok_or("音声トラックがありません")?;
        let Some(CodecParameters::Audio(params)) = &t.codec_params else {
            return Err("音声トラックがありません".into());
        };
        // 既定で gapless が有効：エンコーダーが付けた先頭・末尾の無音を取り除く
        let dec = symphonia::default::get_codecs()
            .make_audio_decoder(params, &AudioDecoderOptions::default())
            .map_err(e)?;
        let rate = params.sample_rate.ok_or("サンプルレートが不明です")?;
        let frames = t.num_frames; // 先頭・末尾の無音を除いた長さ
        let track = t.id;
        Ok(Self {
            format,
            dec,
            track,
            rate,
            dur: frames.map_or(0.0, |n| n as f64 / rate as f64),
            tmp: Vec::new(),
            skip: 0,
        })
    }

    /// 正確なシーク。ずれた分は次の読み出しで捨てる
    pub fn seek(&mut self, secs: f64) -> Res<()> {
        let time = Time::try_from_secs_f64(secs.max(0.0)).ok_or("位置が不正です")?;
        let to = self
            .format
            .seek(SeekMode::Accurate, SeekTo::Time { time, track_id: Some(self.track) })
            .map_err(e)?;
        self.dec.reset();
        self.skip = (to.required_ts.get() - to.actual_ts.get()).max(0) as usize;
        Ok(())
    }

    /// 次のブロックをステレオで `out` に追記する。終端なら false
    pub fn read(&mut self, out: &mut Vec<f32>) -> Res<bool> {
        loop {
            let packet = match self.format.next_packet() {
                Ok(Some(p)) => p,
                Ok(None) => return Ok(false),
                Err(SymErr::IoError(err)) if err.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(false),
                Err(err) => return Err(e(err)),
            };
            if packet.track_id != self.track {
                continue;
            }
            let buf = match self.dec.decode(&packet) {
                Ok(b) => b,
                Err(SymErr::DecodeError(_)) => continue, // 壊れたパケットは飛ばす
                Err(err) => return Err(e(err)),
            };
            let ch = buf.spec().channels().count().max(1);
            buf.copy_to_vec_interleaved(&mut self.tmp);
            let n = self.tmp.len() / ch;
            let start = self.skip.min(n);
            self.skip -= start;
            for f in start..n {
                let s = &self.tmp[f * ch..f * ch + ch];
                out.extend_from_slice(&[s[0], s[ch.min(2) - 1]]); // モノラルは左右に複製、3ch 以上は先頭 2ch
            }
            if start < n {
                return Ok(true);
            }
        }
    }
}

/// サンプルレート変換（ステレオ）。同じレートならそのまま通す。
/// 同じ変換器を曲をまたいで使い続けるので、曲間でも波形が途切れない。
pub struct Conv {
    pub from: u32,
    rs: Option<Fft<f32>>,
    pending: Vec<f32>,
    out: Vec<f32>,
    /// 変換器の遅延分（先頭で捨てる）
    skip: usize,
    fed: u64,
    made: u64,
}

const CHUNK: usize = 1024;

impl Conv {
    pub fn new(from: u32, to: u32) -> Self {
        let rs = (from != to).then(|| {
            Fft::<f32>::new(from as usize, to as usize, CHUNK, 2, FixedSync::Input).expect("resampler")
        });
        let out = vec![0.0; rs.as_ref().map_or(0, |r| r.output_frames_max() * 2)];
        let skip = rs.as_ref().map_or(0, |r| r.output_delay());
        Self { from, rs, pending: Vec::new(), out, skip, fed: 0, made: 0 }
    }

    /// 入力を受け取り、変換できた分を `dst` に追記
    pub fn push(&mut self, input: &[f32], dst: &mut Vec<f32>) {
        if self.rs.is_none() {
            return dst.extend_from_slice(input);
        }
        self.pending.extend_from_slice(input);
        while self.pending.len() >= CHUNK * 2 {
            self.fed += CHUNK as u64;
            self.run(dst);
            self.pending.drain(..CHUNK * 2);
        }
    }

    /// 残りと遅延分を出し切る（レートが変わる曲の切り替えで使う）
    pub fn flush(&mut self, dst: &mut Vec<f32>) {
        let Some(rs) = &self.rs else { return };
        self.fed += (self.pending.len() / 2) as u64;
        let want = (self.fed as f64 * rs.resample_ratio()).round() as u64;
        while self.made < want {
            self.pending.resize(CHUNK * 2, 0.0); // 足りない分は無音で埋める
            self.run(dst);
            self.pending.clear();
        }
        dst.truncate(dst.len() - (self.made - want) as usize * 2);
        self.made = want;
    }

    fn run(&mut self, dst: &mut Vec<f32>) {
        let rs = self.rs.as_mut().unwrap();
        let inp = InterleavedSlice::new(&self.pending[..CHUNK * 2], 2, CHUNK).unwrap();
        let cap = self.out.len() / 2;
        let mut out = InterleavedSlice::new_mut(&mut self.out, 2, cap).unwrap();
        let (_, w) = rs.process_into_buffer(&inp, &mut out, None).unwrap();
        let drop = self.skip.min(w);
        self.skip -= drop;
        dst.extend_from_slice(&self.out[drop * 2..w * 2]);
        self.made += (w - drop) as u64;
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::process::Command;

    pub const RATE: usize = 44_100;
    pub const PARTS: [usize; 3] = [100_000, 77_777, 120_003];

    pub fn tone(i: usize) -> f32 {
        (i as f32 * 440.0 * std::f32::consts::TAU / RATE as f32).sin() * 0.125 // ffmpeg の sine の振幅
    }

    /// 1 本の正弦波を、サンプル単位で 3 つの MP3 に分けて作る（ffmpeg が必要）
    pub fn split_mp3s() -> Option<Vec<PathBuf>> {
        // テストは並列に走るので、呼ぶたびに別のフォルダにする
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("mp-gapless-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).ok()?;
        let mut start = 0;
        let mut out = vec![];
        for (k, n) in PARTS.iter().enumerate() {
            let p = dir.join(format!("{k}.mp3"));
            let f = format!("sine=f=440:r={RATE}:d=20,atrim=start_sample={start}:end_sample={}", start + n);
            let ok = Command::new("ffmpeg")
                .args(["-v", "error", "-y", "-f", "lavfi", "-i", &f, "-c:a", "libmp3lame", "-b:a", "256k"])
                .arg(&p)
                .status()
                .ok()?
                .success();
            if !ok {
                return None;
            }
            start += n;
            out.push(p);
        }
        Some(out)
    }

    #[test]
    fn mp3_parts_join_without_gap() {
        let Some(files) = split_mp3s() else { return eprintln!("ffmpeg がないので省略") };
        let mut all = vec![];
        for (f, n) in files.iter().zip(PARTS) {
            let mut s = Source::open(f).unwrap();
            assert!((s.dur - n as f64 / RATE as f64).abs() < 1e-3, "長さ {} ≠ {}", s.dur, n);
            let before = all.len();
            while s.read(&mut all).unwrap() {}
            assert_eq!((all.len() - before) / 2, n, "エンコーダーの無音が残っている");
        }
        // つなぎ目の前後も元の波形どおり（隙間やずれがあると大きく外れる）
        let mut edge = 0;
        for n in PARTS[..2].iter() {
            edge += n;
            for i in edge - 200..edge + 200 {
                assert!((all[i * 2] - tone(i)).abs() < 0.01, "{i} でずれ: {} vs {}", all[i * 2], tone(i));
            }
        }
    }

    #[test]
    fn seek_is_sample_accurate() {
        let Some(files) = split_mp3s() else { return };
        let mut s = Source::open(&files[0]).unwrap();
        s.seek(1.0).unwrap();
        let mut v = vec![];
        s.read(&mut v).unwrap();
        for i in 0..200 {
            assert!((v[i * 2] - tone(RATE + i)).abs() < 0.01, "{i}");
        }
    }

    #[test]
    fn conv_keeps_length_and_continuity() {
        let input: Vec<f32> = (0..RATE).flat_map(|i| [tone(i), tone(i)]).collect();
        let mut c = Conv::new(44_100, 48_000);
        let mut out = vec![];
        // 2 曲に分けて流しても 1 本の波形として出る
        c.push(&input[..30_001 * 2], &mut out);
        c.push(&input[30_001 * 2..], &mut out);
        c.flush(&mut out);
        assert_eq!(out.len() / 2, 48_000);
        let f = 440.0 * std::f32::consts::TAU / 48_000.0;
        for i in 1000..47_000 {
            assert!((out[i * 2] - (i as f32 * f).sin() * 0.125).abs() < 0.005, "{i}");
        }
    }
}
