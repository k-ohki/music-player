//! 出力ストリーム（cpal）と、再生位置・曲の切り替わりの通知

use super::{Emit, Event, Item, Mark, Shared};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{ErrorKind, FromSample, SampleFormat, SizedSample, Stream, StreamConfig};
use ringbuf::traits::Consumer;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// 聞こえている曲の位置の基準
struct Cur {
    item: Item,
    dur: f64,
    at: u64,
    offset: f64,
}

pub(super) fn run(sh: Arc<Shared>, emit: Emit, ready: Sender<()>) {
    let mut stream = open(&sh);
    let _ = ready.send(());
    let mut retry = Instant::now();
    let mut cur: Option<Cur> = None;
    let mut last_emit = Instant::now();
    let mut was_paused = true;
    loop {
        std::thread::sleep(Duration::from_millis(40));

        // デバイスが外れた等：開き直す。レートが変わったら読み直しを頼む
        if (stream.is_none() || sh.failed.swap(false, Relaxed)) && Instant::now() >= retry {
            let old = sh.rate.load(Relaxed);
            drop(stream.take()); // 古いストリームを先に閉じる
            stream = open(&sh);
            retry = Instant::now() + Duration::from_secs(2);
            if let (Some(_), Some(c)) = (&stream, &cur) {
                if sh.rate.load(Relaxed) != old {
                    emit(Event::Reset { id: c.item.id, pos: pos(&sh, c) });
                }
            }
        }

        // 再生位置に届いた目印を処理する
        let played = sh.played.load(Relaxed);
        let mut changed = false;
        loop {
            let m = {
                let mut q = sh.markers.lock().unwrap();
                match q.front() {
                    Some(m) if m.at <= played => q.pop_front().unwrap(),
                    _ => break,
                }
            };
            changed = true;
            match m.mark {
                Mark::Track { item, dur, offset, auto } => {
                    *sh.heard.lock().unwrap() = Some((item.clone(), m.serial));
                    emit(Event::Track { item: item.clone(), dur, auto });
                    cur = Some(Cur { item, dur, at: m.at, offset });
                }
                Mark::Seek(offset) => {
                    if let Some(c) = &mut cur {
                        c.at = m.at;
                        c.offset = offset;
                    }
                }
                Mark::End => {
                    *sh.heard.lock().unwrap() = None;
                    cur = None;
                    emit(Event::Ended);
                }
            }
        }

        let paused = sh.paused.load(Relaxed);
        changed |= paused != was_paused;
        was_paused = paused;
        if let Some(c) = &cur {
            if changed || (!paused && last_emit.elapsed() >= Duration::from_millis(250)) {
                last_emit = Instant::now();
                emit(Event::Pos { id: c.item.id, pos: pos(&sh, c), dur: c.dur, playing: !paused });
            }
        }
    }
}

fn pos(sh: &Shared, c: &Cur) -> f64 {
    let frames = sh.played.load(Relaxed).saturating_sub(c.at);
    let p = c.offset + frames as f64 / sh.rate.load(Relaxed) as f64;
    if c.dur > 0.0 { p.min(c.dur) } else { p }
}

/// 既定の出力デバイスでストリームを開く（mac／Windows では既定デバイスの切り替えに自動で追従する）
fn open(sh: &Arc<Shared>) -> Option<Stream> {
    let dev = cpal::default_host().default_output_device()?;
    let cfg = dev.default_output_config().ok()?;
    let fmt = cfg.sample_format();
    let config: StreamConfig = cfg.into();
    sh.rate.store(config.sample_rate, Relaxed);
    let s = match fmt {
        SampleFormat::F32 => build::<f32>(&dev, &config, sh),
        SampleFormat::I16 => build::<i16>(&dev, &config, sh),
        SampleFormat::I32 => build::<i32>(&dev, &config, sh),
        SampleFormat::U16 => build::<u16>(&dev, &config, sh),
        _ => None,
    }?;
    s.play().ok()?;
    Some(s)
}

fn build<T: SizedSample + FromSample<f32>>(dev: &cpal::Device, config: &StreamConfig, sh: &Arc<Shared>) -> Option<Stream> {
    let ch = config.channels as usize;
    // 音量の変化と一時停止は約 5ms かけてなめらかに（プチッという音を防ぐ）
    let k = 1.0 - (-1.0 / (0.005 * config.sample_rate as f32)).exp();
    let mut gain = 0.0f32;
    let mut tmp = vec![0.0f32; 16384];
    let s = sh.clone();
    let on_err = {
        let s = sh.clone();
        move |e: cpal::Error| {
            if !matches!(e.kind(), ErrorKind::DeviceChanged | ErrorKind::Xrun | ErrorKind::RealtimeDenied) {
                s.failed.store(true, Relaxed);
            }
        }
    };
    let data = move |out: &mut [T], _: &cpal::OutputCallbackInfo| {
        let frames = out.len() / ch;
        if tmp.len() < frames * 2 {
            tmp.resize(frames * 2, 0.0);
        }
        if s.fade_in.swap(false, Relaxed) {
            gain = 0.0;
        }
        let target = if s.paused.load(Relaxed) { 0.0 } else { f32::from_bits(s.volume.load(Relaxed)) };
        let mut got = 0;
        s.quiet.store(target == 0.0 && gain < 1e-4, Relaxed);
        // 一時停止して音が絞り切れたら、バッファを読まずに位置を止める
        if target > 0.0 || gain > 1e-4 {
            if let Ok(mut c) = s.cons.try_lock() {
                got = c.pop_slice(&mut tmp[..frames * 2]) / 2;
                s.played.fetch_add(got as u64, Relaxed);
            }
        }
        if got > 0 {
            if let Ok(mut t) = s.tap.try_lock() {
                if let Some(f) = t.as_mut() {
                    f(&tmp[..got * 2]);
                }
            }
        }
        for (i, frame) in out.chunks_mut(ch).enumerate() {
            gain += (target - gain) * k;
            let (l, r) = if i < got { (tmp[i * 2], tmp[i * 2 + 1]) } else { (0.0, 0.0) };
            for (c, smp) in frame.iter_mut().enumerate() {
                let v = match (c, ch) {
                    (0, 1) => (l + r) * 0.5,
                    (0, _) => l,
                    (1, _) => r,
                    _ => 0.0,
                };
                *smp = T::from_sample(v * gain);
            }
        }
    };
    dev.build_output_stream(*config, data, on_err, None).ok()
}
