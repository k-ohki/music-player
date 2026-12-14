//! 再生エンジン：デコード（symphonia）→ レート変換（rubato）→ リングバッファ → 出力（cpal）
//!
//! - デコードスレッドは次の曲を先に開いておき、今の曲の終端で同じバッファに続けて書く（曲間なし）
//! - 出力コールバックはバッファから読むだけ（ロック待ち・確保なし）
//! - 制御スレッドは出力ストリームを持ち、再生位置と曲の切り替わりをイベントで知らせる

mod output;
pub mod source;

use ringbuf::traits::{Consumer, Observer, Producer, Split};
use ringbuf::{HeapCons, HeapProd, HeapRb};
use serde::{Deserialize, Serialize};
use source::{Conv, Source};
use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Item {
    pub id: i64,
    pub path: String,
    pub title: String,
    pub artist: Option<String>,
    pub album: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Event {
    /// 曲が聞こえ始めた。auto は前の曲から途切れずに移ったとき
    Track { item: Item, dur: f64, auto: bool },
    Pos { id: i64, pos: f64, dur: f64, playing: bool },
    /// 次の曲がなく、最後まで鳴り終えた
    Ended,
    Error { id: i64, msg: String },
    /// 出力デバイスのレートが変わった。この位置から読み直してほしい
    Reset { id: i64, pos: f64 },
}

/// 出力される音（音量をかける前のステレオ）を受け取る。リアルタイムで呼ばれるので軽い処理だけにする
pub type Tap = Box<dyn FnMut(&[f32]) + Send>;
type Emit = Arc<dyn Fn(Event) + Send + Sync>;

enum Mark {
    Track { item: Item, dur: f64, offset: f64, auto: bool },
    Seek(f64),
    End,
}

/// ストリーム上の位置（フレーム）に置く目印
struct Marker {
    at: u64,
    serial: u64,
    mark: Mark,
}

struct Shared {
    cons: Mutex<HeapCons<f32>>,
    /// 出力が読んだ（または捨てた）フレーム数
    played: AtomicU64,
    paused: AtomicBool,
    volume: AtomicU32,
    fade_in: AtomicBool,
    /// 出力が無音まで絞り切った
    quiet: AtomicBool,
    rate: AtomicU32,
    failed: AtomicBool,
    markers: Mutex<VecDeque<Marker>>,
    /// いま聞こえている曲（シーク先の判断に使う）
    heard: Mutex<Option<(Item, u64)>>,
    tap: Mutex<Option<Tap>>,
}

impl Shared {
    fn new() -> (Arc<Self>, HeapProd<f32>) {
        let (prod, cons) = HeapRb::<f32>::new(RING).split();
        let sh = Arc::new(Shared {
            cons: Mutex::new(cons),
            played: AtomicU64::new(0),
            paused: AtomicBool::new(true),
            volume: AtomicU32::new(0.8f32.to_bits()),
            fade_in: AtomicBool::new(false),
            quiet: AtomicBool::new(true),
            rate: AtomicU32::new(48_000),
            failed: AtomicBool::new(false),
            markers: Mutex::new(VecDeque::new()),
            heard: Mutex::new(None),
            tap: Mutex::new(None),
        });
        (sh, prod)
    }
}

enum Cmd {
    Load { item: Item, at: f64, play: bool },
    Next(Option<Item>),
    Seek(f64),
}

pub struct Engine {
    tx: Sender<Cmd>,
    sh: Arc<Shared>,
}

/// 約 2.7 秒（48kHz ステレオ）
const RING: usize = 1 << 18;

impl Engine {
    pub fn new(emit: impl Fn(Event) + Send + Sync + 'static) -> Self {
        let (sh, prod) = Shared::new();
        let emit: Emit = Arc::new(emit);
        // 出力レートが決まってからデコードを始める
        let (ready_tx, ready_rx) = channel();
        let (s, e) = (sh.clone(), emit.clone());
        std::thread::Builder::new()
            .name("player-out".into())
            .spawn(move || output::run(s, e, ready_tx))
            .expect("thread");
        let _ = ready_rx.recv_timeout(Duration::from_secs(3));
        let (tx, rx) = channel();
        let dec = Decoder::new(sh.clone(), prod, emit);
        std::thread::Builder::new()
            .name("player-dec".into())
            .spawn(move || dec.run(rx))
            .expect("thread");
        Self { tx, sh }
    }

    /// 曲を読み込む。play が false なら一時停止のまま at の位置で待つ
    pub fn load(&self, item: Item, at: f64, play: bool) {
        self.sh.paused.store(true, Relaxed); // 今の音を素早く絞ってから切り替える
        let _ = self.tx.send(Cmd::Load { item, at, play });
    }

    /// いま聞こえている曲の次に、途切れずに続ける曲
    pub fn set_next(&self, item: Option<Item>) {
        let _ = self.tx.send(Cmd::Next(item));
    }

    pub fn seek(&self, at: f64) {
        let _ = self.tx.send(Cmd::Seek(at));
    }

    pub fn set_paused(&self, paused: bool) {
        self.sh.paused.store(paused, Relaxed);
    }

    pub fn set_volume(&self, v: f32) {
        self.sh.volume.store(v.clamp(0.0, 1.0).to_bits(), Relaxed);
    }

    /// 出力のサンプルレート
    pub fn rate(&self) -> u32 {
        self.sh.rate.load(Relaxed)
    }

    pub fn set_tap(&self, tap: Option<Tap>) {
        *self.sh.tap.lock().unwrap() = tap;
    }
}

struct Decoder {
    sh: Arc<Shared>,
    prod: HeapProd<f32>,
    emit: Emit,
    cur: Option<(Item, Source, u64)>,
    next: Option<(Item, Source)>,
    conv: Conv,
    block: Vec<f32>,
    /// 変換済みでまだバッファに入っていない分
    buf: Vec<f32>,
    pos: usize,
    written: u64,
    serial: u64,
    /// 終端の目印を置いたが、まだ鳴り終えていない
    ending: bool,
}

impl Decoder {
    fn new(sh: Arc<Shared>, prod: HeapProd<f32>, emit: Emit) -> Self {
        let rate = sh.rate.load(Relaxed);
        Self {
            sh,
            prod,
            emit,
            cur: None,
            next: None,
            conv: Conv::new(rate, rate),
            block: Vec::new(),
            buf: Vec::new(),
            pos: 0,
            written: 0,
            serial: 0,
            ending: false,
        }
    }

    fn run(mut self, rx: Receiver<Cmd>) {
        loop {
            // 何も読み込んでいなければ指示を待つだけ。バッファが満杯なら少し待って空くのを待つ
            let idle = self.cur.is_none() && self.pos == self.buf.len();
            let wait = if self.can_work() { Duration::ZERO } else { Duration::from_millis(10) };
            let got = if idle { rx.recv().map_err(|_| RecvTimeoutError::Disconnected) } else { rx.recv_timeout(wait) };
            match got {
                Ok(cmd) => self.handle(cmd),
                Err(RecvTimeoutError::Timeout) => self.step(),
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    fn can_work(&self) -> bool {
        (self.pos < self.buf.len() || self.cur.is_some()) && self.prod.vacant_len() >= 4096
    }

    /// 変換済みの分をバッファへ書く。なければ次のブロックをデコードする
    fn step(&mut self) {
        if !self.can_work() {
            return;
        }
        if self.pos < self.buf.len() {
            let n = self.prod.push_slice(&self.buf[self.pos..]);
            self.pos += n;
            self.written += n as u64 / 2;
        } else {
            self.buf.clear();
            self.pos = 0;
            self.fill();
        }
    }

    fn handle(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Load { item, at, play } => {
                self.load(item, at);
                self.sh.paused.store(!play || self.cur.is_none(), Relaxed);
            }
            Cmd::Next(item) => self.set_next(item),
            Cmd::Seek(at) => {
                let Some((item, serial, announced)) = self.heard() else { return };
                match &mut self.cur {
                    Some((_, _, s)) if *s == serial => {
                        let paused = self.hush();
                        let (_, src, _) = self.cur.as_mut().unwrap();
                        let _ = src.seek(at);
                        let (rate, dur) = (src.rate, src.dur);
                        self.flush();
                        self.conv = Conv::new(rate, self.sh.rate.load(Relaxed));
                        // 曲の開始をまだ知らせていなければ（読み込み直後）、開始として置き直す
                        self.mark(if announced { Mark::Seek(at) } else { Mark::Track { item, dur, offset: at, auto: false } });
                        self.sh.paused.store(paused, Relaxed);
                    }
                    // 次の曲へ進んだ後（まだ聞こえていない）：聞こえている曲を開き直し、進んだ曲を次に戻す
                    _ => {
                        let ahead = self.cur.take().map(|(i, ..)| i);
                        let paused = self.hush();
                        self.load(item, at);
                        self.sh.paused.store(paused, Relaxed);
                        if ahead.is_some() {
                            self.set_next(ahead);
                        }
                    }
                }
            }
        }
    }

    /// いま聞こえている曲と、その開始を通知済みか。位置に届いたがまだ通知していない目印も含める
    fn heard(&self) -> Option<(Item, u64, bool)> {
        let played = self.sh.played.load(Relaxed);
        let q = self.sh.markers.lock().unwrap();
        let reached = q.iter().take_while(|m| m.at <= played).filter_map(|m| match &m.mark {
            Mark::Track { item, .. } => Some((item.clone(), m.serial, false)),
            _ => None,
        });
        reached.last().or_else(|| self.sh.heard.lock().unwrap().clone().map(|(i, s)| (i, s, true)))
    }

    /// 今の音を絞り切るまで少し待つ（切り替え時のプチッという音を防ぐ）。元の一時停止状態を返す
    fn hush(&self) -> bool {
        let was = self.sh.paused.swap(true, Relaxed);
        for _ in 0..20 {
            if self.sh.quiet.load(Relaxed) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        was
    }

    fn load(&mut self, item: Item, at: f64) {
        self.hush();
        self.flush();
        self.cur = None;
        match Source::open(Path::new(&item.path)) {
            Ok(mut src) => {
                if at > 0.0 {
                    let _ = src.seek(at);
                }
                self.conv = Conv::new(src.rate, self.sh.rate.load(Relaxed));
                self.serial += 1;
                self.mark(Mark::Track { item: item.clone(), dur: src.dur, offset: at, auto: false });
                self.cur = Some((item, src, self.serial));
            }
            Err(msg) => (self.emit)(Event::Error { id: item.id, msg }),
        }
    }

    fn set_next(&mut self, item: Option<Item>) {
        let same = matches!((&self.next, &item), (Some((a, _)), Some(b)) if a.id == b.id && a.path == b.path);
        if same {
            return;
        }
        self.next = item.and_then(|item| match Source::open(Path::new(&item.path)) {
            Ok(src) => Some((item, src)),
            Err(msg) => {
                (self.emit)(Event::Error { id: item.id, msg });
                None
            }
        });
        // 終端の目印を置いた後でも、まだ鳴り終えていなければ取り消して続ける
        if self.ending && self.next.is_some() {
            let mut m = self.sh.markers.lock().unwrap();
            if matches!(m.back(), Some(Marker { mark: Mark::End, .. })) {
                m.pop_back();
                drop(m);
                self.ending = false;
                self.advance();
            }
        }
    }

    /// 1 ブロック読んで変換する。終端なら次の曲へ
    fn fill(&mut self) {
        let Some((item, src, _)) = &mut self.cur else { return };
        self.block.clear();
        match src.read(&mut self.block) {
            Ok(true) => self.conv.push(&self.block, &mut self.buf),
            Ok(false) => self.advance(),
            Err(msg) => {
                (self.emit)(Event::Error { id: item.id, msg });
                self.advance();
            }
        }
    }

    fn advance(&mut self) {
        let rate = self.sh.rate.load(Relaxed);
        match self.next.take() {
            Some((item, src)) => {
                // レートが同じなら変換器をそのまま使い続ける（波形がつながる）
                if src.rate != self.conv.from {
                    self.conv.flush(&mut self.buf);
                    self.conv = Conv::new(src.rate, rate);
                }
                self.serial += 1;
                self.mark(Mark::Track { item: item.clone(), dur: src.dur, offset: 0.0, auto: true });
                self.cur = Some((item, src, self.serial));
            }
            None => {
                self.conv.flush(&mut self.buf);
                self.conv = Conv::new(rate, rate);
                self.mark(Mark::End);
                self.ending = true;
                self.cur = None;
            }
        }
    }

    /// 次に書くサンプルの位置に目印を置く
    fn mark(&mut self, mark: Mark) {
        let at = self.written + (self.buf.len() - self.pos) as u64 / 2;
        let serial = self.serial;
        self.sh.markers.lock().unwrap().push_back(Marker { at, serial, mark });
    }

    /// バッファに残っている音をすべて捨てる
    fn flush(&mut self) {
        self.buf.clear();
        self.pos = 0;
        {
            let mut c = self.sh.cons.lock().unwrap();
            let n = c.clear();
            self.sh.played.fetch_add(n as u64 / 2, Relaxed);
        }
        self.sh.markers.lock().unwrap().clear();
        self.sh.fade_in.store(true, Relaxed);
        self.ending = false;
        self.written = self.sh.played.load(Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::source::tests::{split_mp3s, tone, PARTS, RATE};
    use super::*;

    fn item(id: i64, p: &std::path::Path) -> Item {
        Item { id, path: p.to_string_lossy().into(), title: String::new(), artist: None, album: None }
    }

    /// 3 曲を次々に渡して最後まで流し、出力と目印の位置を返す
    fn play_through(out_rate: u32, late: bool) -> Option<(Vec<f32>, Vec<(u64, i64)>)> {
        let files = split_mp3s()?;
        let (sh, prod) = Shared::new();
        sh.rate.store(out_rate, Relaxed);
        let mut d = Decoder::new(sh.clone(), prod, Arc::new(|e| panic!("{e:?}")));
        d.load(item(0, &files[0]), 0.0);
        d.set_next(Some(item(1, &files[1])));
        let (mut out, mut marks, mut tmp) = (vec![], vec![], vec![0.0; 8192]);
        let mut gave_last = false;
        loop {
            d.step();
            let ready = if late { d.ending } else { matches!(&d.cur, Some((i, ..)) if i.id == 1) };
            if !gave_last && ready {
                d.set_next(Some(item(2, &files[2])));
                gave_last = true;
            }
            // 出力側のかわり：少し遅れて読み（実際の再生と同じくバッファに音が残る）、届いた目印を記録する
            let done = d.cur.is_none() && d.pos == d.buf.len();
            let mut c = sh.cons.lock().unwrap();
            let n = if c.occupied_len() >= 32_768 || done { c.pop_slice(&mut tmp) } else { 0 };
            drop(c);
            out.extend_from_slice(&tmp[..n]);
            let heard = out.len() as u64 / 2;
            let mut q = sh.markers.lock().unwrap();
            while q.front().is_some_and(|m| m.at <= heard) {
                let m = q.pop_front().unwrap();
                marks.push((m.at, match m.mark { Mark::Track { item, .. } => item.id, Mark::End => -1, Mark::Seek(_) => -2 }));
            }
            drop(q);
            if gave_last && done && n == 0 {
                return Some((out, marks));
            }
        }
    }

    #[test]
    fn three_tracks_play_without_gap() {
        let Some((out, marks)) = play_through(RATE as u32, false) else { return };
        let total: usize = PARTS.iter().sum();
        assert_eq!(out.len() / 2, total);
        let (a, b) = (PARTS[0] as u64, (PARTS[0] + PARTS[1]) as u64);
        assert_eq!(marks, vec![(0, 0), (a, 1), (b, 2), (total as u64, -1)]);
        for i in 0..total {
            assert!((out[i * 2] - tone(i)).abs() < 0.01, "{i}");
        }
    }

    #[test]
    fn late_next_still_joins() {
        // 次の曲の指定が終端の後になっても、鳴り終える前なら途切れずにつながる
        let (Some(a), Some(b)) = (play_through(RATE as u32, false), play_through(RATE as u32, true)) else { return };
        assert_eq!(a.1, b.1);
        assert_eq!(a.0.len(), b.0.len());
        assert!(a.0 == b.0);
    }

    #[test]
    fn resampled_tracks_stay_continuous() {
        // 曲をまたいで変換した結果が、つないだ音を一度に変換した結果と一致する
        let (Some((src, _)), Some((out, _))) = (play_through(RATE as u32, false), play_through(48_000, false)) else { return };
        let mut want = vec![];
        let mut c = Conv::new(RATE as u32, 48_000);
        c.push(&src, &mut want);
        c.flush(&mut want);
        assert_eq!(out.len(), want.len());
        let max = out.iter().zip(&want).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
        assert!(max < 1e-5, "差 {max}");
    }
}
