//! タグの文字化けの修復
//!
//! 古い日本の MP3 には、Shift_JIS（や UTF-8）のバイト列を「Latin-1」として書いたタグが多い
//! （ID3v1 は常に、ID3v2.3 も文字コードの指定が 0 のとき）。lofty はこれを Latin-1 として読むので、
//! 1 バイトが 1 文字（U+0000〜U+00FF）になって化ける。ここで元のバイト列に戻し、読み直す。

use std::borrow::Cow;

/// 化けた文字列なら直して返す。正しい Latin-1（例：Björk、Café）はそのまま
pub fn fix(s: &str) -> Cow<'_, str> {
    if s.is_ascii() || s.chars().any(|c| c as u32 > 0xFF) {
        return Cow::Borrowed(s); // 1 バイトずつ化けた形ではない
    }
    let bytes: Vec<u8> = s.chars().map(|c| c as u8).collect();
    if let Ok(u) = std::str::from_utf8(&bytes) {
        return Cow::Owned(u.to_string());
    }
    // ID3v1 は 30 バイトで切られるので、末尾の 2 バイト文字が欠けていることがある
    for b in [&bytes[..], &bytes[..bytes.len() - 1]] {
        let (t, _, bad) = encoding_rs::SHIFT_JIS.decode(b);
        if !bad && looks_japanese(&t) {
            return Cow::Owned(t.into_owned());
        }
    }
    Cow::Borrowed(s)
}

pub fn fix_owned(s: String) -> String {
    match fix(&s) {
        Cow::Borrowed(_) => s,
        Cow::Owned(t) => t,
    }
}

/// ASCII 以外がすべて日本語で使う文字で、全角の文字を 1 つ以上含む。
/// 半角カナだけの結果は、Latin-1 のアクセント付き文字（Ü→ﾜ など）の取り違えとみなす
fn looks_japanese(t: &str) -> bool {
    let mut wide = false;
    for c in t.chars().filter(|c| !c.is_ascii()) {
        match c as u32 {
            0xFF61..=0xFF9F => {}                                         // 半角カナ
            0x3000..=0x30FF | 0x4E00..=0x9FFF | 0xFF01..=0xFF60 | 0xFFE0..=0xFFEF => wide = true, // かな・漢字・全角
            0x2010..=0x266F | 0x0391..=0x03C9 | 0x0401..=0x0451 | 0x00A7 | 0x00A8 | 0x00B0 | 0x00B1 | 0x00B4 | 0x00B6 | 0x00D7 | 0x00F7 => {} // 記号・ギリシャ文字・キリル文字
            _ => return false,
        }
    }
    wide
}

#[cfg(test)]
mod tests {
    use super::fix;

    /// Shift_JIS のバイト列を Latin-1 として読んだ形を作る
    fn garble(s: &str, enc: &'static encoding_rs::Encoding) -> String {
        enc.encode(s).0.iter().map(|&b| b as char).collect()
    }

    #[test]
    fn repairs_shift_jis_and_utf8() {
        for s in ["夜明け前", "月見草", "ブルー・アワー（ライブ）", "Ａ面　～君の声～", "第9番 ★ 交響曲"] {
            assert_eq!(fix(&garble(s, encoding_rs::SHIFT_JIS)), s);
            assert_eq!(fix(&garble(s, encoding_rs::UTF_8)), s);
        }
    }

    #[test]
    fn repairs_truncated_id3v1() {
        let mut g = garble("あいうえおかきくけこさしすせそ", encoding_rs::SHIFT_JIS);
        g.pop(); // 30 バイトで切れて、最後の文字が半分だけ
        assert_eq!(fix(&g), "あいうえおかきくけこさしすせ");
    }

    #[test]
    fn keeps_correct_text() {
        for s in ["Björk", "Café del Mar", "Sigur Rós", "Über Alles", "Ålesund", "Mötley Crüe", "España", "Beyoncé", "夜明け前", "Plain ASCII", "Ç'est"] {
            assert_eq!(fix(s), s);
        }
    }
}

#[cfg(test)]
mod file_tests {
    /// 古いソフトが作るのと同じ形の ID3v2.3（文字コード 0 に Shift_JIS／UTF-8）と ID3v1 を付けた MP3
    pub fn mp3_with_legacy_tags() -> Option<(std::path::PathBuf, std::path::PathBuf)> {
        let src = crate::player::source::tests::split_mp3s()?.remove(0);
        let mut audio = std::fs::read(&src).ok()?;
        // ffmpeg が付けた ID3v2 を外す
        if audio.starts_with(b"ID3") {
            let n = audio[6..10].iter().fold(0usize, |a, &b| (a << 7) | b as usize) + 10;
            audio.drain(..n);
        }
        let frame = |id: &str, enc: u8, body: &[u8]| {
            let mut f = id.as_bytes().to_vec();
            f.extend_from_slice(&((body.len() + 1) as u32).to_be_bytes());
            f.extend_from_slice(&[0, 0, enc]);
            f.extend_from_slice(body);
            f
        };
        let sjis = |s: &str| encoding_rs::SHIFT_JIS.encode(s).0.into_owned();
        let mut frames = frame("TIT2", 0, &sjis("夜明け前"));
        frames.extend(frame("TPE1", 0, "月見草".as_bytes()));
        frames.extend(frame("TALB", 0, &sjis("帰り道（ライブ）")));
        let n = frames.len() as u32;
        let mut v2 = b"ID3\x03\x00\x00".to_vec();
        v2.extend([(n >> 21) as u8 & 0x7f, (n >> 14) as u8 & 0x7f, (n >> 7) as u8 & 0x7f, n as u8 & 0x7f]);
        v2.extend(frames);
        v2.extend(&audio);
        let a = src.with_file_name("v2.mp3");
        std::fs::write(&a, v2).ok()?;
        // ID3v1 だけ（128 バイト固定、曲名は 30 バイトで切れる）
        let mut v1 = audio.clone();
        let mut t = [0u8; 128];
        t[..3].copy_from_slice(b"TAG");
        let title = sjis("あいうえおかきくけこさしすせそ");
        t[3..33].copy_from_slice(&title[..30]);
        let artist = sjis("月見草");
        t[33..33 + artist.len()].copy_from_slice(&artist);
        t[127] = 255;
        v1.extend(t);
        let b = src.with_file_name("v1.mp3");
        std::fs::write(&b, v1).ok()?;
        Some((a, b))
    }

    #[test]
    fn legacy_tags_read_correctly() {
        let Some((v2, v1)) = mp3_with_legacy_tags() else { return };
        let t = crate::edit::read_tags(&v2).unwrap();
        assert_eq!((t["title"].as_str(), t["artist"].as_str(), t["album"].as_str()), ("夜明け前", "月見草", "帰り道（ライブ）"));
        let t = crate::edit::read_tags(&v1).unwrap();
        assert_eq!((t["title"].as_str(), t["artist"].as_str()), ("あいうえおかきくけこさしすせそ", "月見草"));
        let m = crate::db::tests::meta(&v2);
        assert_eq!((m.0.as_str(), m.1.as_deref(), m.2.as_deref()), ("夜明け前", Some("月見草"), Some("帰り道（ライブ）")));
        let m = crate::db::tests::meta(&v1);
        assert_eq!((m.0.as_str(), m.1.as_deref()), ("あいうえおかきくけこさしすせそ", Some("月見草")));
    }

    #[test]
    fn editing_saves_repaired_text() {
        let Some((v2, _)) = mp3_with_legacy_tags() else { return };
        let set = [("genre".to_string(), "Jazz".to_string())].into();
        crate::edit::apply(&[crate::edit::Op::Tags { path: v2.to_string_lossy().into(), set }]).unwrap();
        // 書き戻した後は、文字コードどおりに正しく入っている（修復なしで読んでも化けない）
        use lofty::prelude::*;
        let f = lofty::mpeg::MpegFile::read_from(&mut std::fs::File::open(&v2).unwrap(), lofty::config::ParseOptions::new()).unwrap();
        let t = f.id3v2().unwrap();
        assert_eq!(t.title().as_deref(), Some("夜明け前"));
        assert_eq!(t.album().as_deref(), Some("帰り道（ライブ）"));
        assert_eq!(t.genre().as_deref(), Some("Jazz"));
    }
}
