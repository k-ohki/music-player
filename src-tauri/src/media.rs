//! OS のメディア操作（メディアキー、コントロールセンター、Windows のメディアオーバーレイ）
//! 操作はフロントへ "media" イベントで渡す（曲の並びはフロントが持つため）

use crate::player::Event;
use souvlaki::{MediaControlEvent as E, MediaControls, MediaMetadata, MediaPlayback, PlatformConfig};
use std::cell::RefCell;
use std::time::Duration;
use tauri::{AppHandle, Emitter};

thread_local! {
    // MediaControls はメインスレッドで作り、メインスレッドだけで触る
    static MC: RefCell<Option<MediaControls>> = const { RefCell::new(None) };
}

pub fn init(app: &AppHandle) {
    #[cfg(windows)]
    let hwnd = {
        use tauri::Manager;
        app.get_webview_window("main").and_then(|w| w.hwnd().ok()).map(|h| h.0 as *mut std::ffi::c_void)
    };
    #[cfg(not(windows))]
    let hwnd = None;
    let cfg = PlatformConfig { display_name: "Music Player", dbus_name: "io.github.kohki.musicplayer", hwnd };
    let Ok(mut mc) = MediaControls::new(cfg) else { return };
    let h = app.clone();
    let attached = mc.attach(move |e| {
        let action = match e {
            E::Play => "play",
            E::Pause => "pause",
            E::Toggle => "toggle",
            E::Next => "next",
            E::Previous => "prev",
            E::Stop => "stop",
            _ => return,
        };
        let _ = h.emit("media", action);
    });
    if attached.is_ok() {
        MC.with(|m| *m.borrow_mut() = Some(mc));
    }
}

thread_local! {
    static PLAYING: RefCell<Option<bool>> = const { RefCell::new(None) };
}

/// エンジンのイベントに合わせて、OS に表示する曲名と再生状態を更新する
pub fn update(app: &AppHandle, ev: &Event) {
    let ev = match ev {
        Event::Track { .. } | Event::Ended | Event::Pos { .. } => ev.clone(),
        _ => return,
    };
    let _ = app.run_on_main_thread(move || {
        MC.with(|m| {
            let mut m = m.borrow_mut();
            let Some(mc) = m.as_mut() else { return };
            let state = match &ev {
                Event::Track { item, dur, .. } => {
                    let _ = mc.set_metadata(MediaMetadata {
                        title: Some(&item.title),
                        artist: item.artist.as_deref(),
                        album: item.album.as_deref(),
                        duration: (*dur > 0.0).then(|| Duration::from_secs_f64(*dur)),
                        ..Default::default()
                    });
                    None
                }
                Event::Pos { playing, .. } => Some(*playing),
                _ => Some(false),
            };
            // 状態が変わったときだけ知らせる
            if let Some(p) = state {
                if PLAYING.with(|x| x.replace(Some(p))) != Some(p) {
                    let _ = mc.set_playback(if p { MediaPlayback::Playing { progress: None } } else { MediaPlayback::Paused { progress: None } });
                }
            }
        })
    });
}
