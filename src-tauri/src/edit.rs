//! 変更セット：タグ書き換えと名前変更（ファイル・フォルダ）を検証してから順に実行し、元に戻せるように逆操作を返す。
//! 音楽フォルダにはタグと名前以外の変更を一切しない（画像なども書かない）。

use lofty::config::{ParseOptions, WriteOptions};
use lofty::id3::v2::{Frame, FrameId, Id3v2Tag, TextInformationFrame};
use lofty::prelude::*;
use lofty::probe::Probe;
use lofty::TextEncoding;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

pub const FIELDS: [&str; 7] = ["title", "artist", "album", "album_artist", "track", "year", "genre"];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
pub enum Op {
    /// タグを書き換える（空文字はその項目を削除）
    Tags { path: String, set: BTreeMap<String, String> },
    /// 同じフォルダ内での名前変更（ファイル・フォルダ共通）
    Rename { from: String, to: String },
}

#[derive(Debug, Clone, Serialize)]
pub struct FileTags {
    pub path: String,
    pub tags: BTreeMap<String, String>,
}

const TPE2: FrameId<'static> = FrameId::Valid(Cow::Borrowed("TPE2")); // アルバムアーティスト

fn get(tag: &Id3v2Tag, f: &str) -> String {
    let v = match f {
        "title" => tag.title().map(|s| s.into_owned()),
        "artist" => tag.artist().map(|s| s.into_owned()),
        "album" => tag.album().map(|s| s.into_owned()),
        "genre" => tag.genre().map(|s| s.into_owned()),
        "album_artist" => tag.get_text(&TPE2).map(str::to_string),
        "track" => tag.track().map(|n| n.to_string()),
        "year" => tag.year().map(|n| n.to_string()),
        _ => None,
    };
    v.map(crate::text::fix_owned).unwrap_or_default()
}

fn set(tag: &mut Id3v2Tag, f: &str, v: &str) -> Result<(), String> {
    let num = || v.parse::<u32>().map_err(|_| format!("{f} は数字で指定してください: {v}"));
    match (f, v.is_empty()) {
        ("title", true) => tag.remove_title(),
        ("title", false) => tag.set_title(v.into()),
        ("artist", true) => tag.remove_artist(),
        ("artist", false) => tag.set_artist(v.into()),
        ("album", true) => tag.remove_album(),
        ("album", false) => tag.set_album(v.into()),
        ("genre", true) => tag.remove_genre(),
        ("genre", false) => tag.set_genre(v.into()),
        ("album_artist", true) => tag.remove(&TPE2).for_each(drop),
        ("album_artist", false) => {
            tag.insert(Frame::Text(TextInformationFrame::new(TPE2, TextEncoding::UTF16, v.into())));
        }
        ("track", true) => tag.remove_track(),
        ("track", false) => tag.set_track(num()?),
        ("year", true) => tag.remove_year(),
        ("year", false) => tag.set_year(num()?),
        _ => return Err(format!("未対応の項目: {f}")),
    }
    Ok(())
}

/// mp3 の ID3v2 タグをそのまま読む（他のフレームを失わないよう汎用タグに変換しない）。
/// ID3v2 がなく ID3v1/APE だけのファイルは、その内容を引き継いだ ID3v2 を作る。
fn load(path: &Path) -> Result<Id3v2Tag, String> {
    let err = |e: lofty::error::LoftyError| format!("{}: {e}", path.display());
    let mut file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mpeg = lofty::mpeg::MpegFile::read_from(&mut file, ParseOptions::new()).map_err(err)?;
    let mut tag = match mpeg.id3v2() {
        Some(t) => t.clone(),
        None => {
            let tf = Probe::open(path).and_then(|p| p.read()).map_err(err)?;
            tf.first_tag().cloned().map(Id3v2Tag::from).unwrap_or_default()
        }
    };
    fix_text(&mut tag);
    Ok(tag)
}

/// 化けた文字のテキストフレームを直す（書き戻すときに、化けたまま UTF-16 で保存しないように）
fn fix_text(tag: &mut Id3v2Tag) {
    let fixed: Vec<Frame<'static>> = (&*tag)
        .into_iter()
        .filter_map(|f| match f {
            Frame::Text(t) => match crate::text::fix(&t.value) {
                Cow::Owned(v) => {
                    let id = FrameId::new(t.id().as_str().to_string()).ok()?;
                    Some(Frame::Text(TextInformationFrame::new(id, TextEncoding::UTF16, v)))
                }
                Cow::Borrowed(_) => None,
            },
            _ => None,
        })
        .collect();
    for f in fixed {
        tag.insert(f);
    }
}

pub fn read_tags(path: &Path) -> Result<BTreeMap<String, String>, String> {
    let tag = load(path)?;
    Ok(FIELDS.iter().map(|f| (f.to_string(), get(&tag, f))).collect())
}

/// フォルダ直下の mp3 のタグ（アルバム編集・AI 整理用）
pub fn read_dir(dir: &Path) -> Result<Vec<FileTags>, String> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| e.to_string())?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_file() && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("mp3")))
        .collect();
    files.sort();
    files.iter().map(|p| Ok(FileTags { path: p.to_string_lossy().into(), tags: read_tags(p)? })).collect()
}

/// Windows でも使えない文字・末尾のピリオドや空白を含む名前を弾く
fn check_name(name: &str) -> Result<(), String> {
    let bad = name.is_empty()
        || name.chars().any(|c| c.is_control() || r#"<>:"/\|?*"#.contains(c))
        || name.ends_with(['.', ' '])
        || name.starts_with(' ');
    if bad { Err(format!("使えない名前です: 「{name}」")) } else { Ok(()) }
}

/// 実行前の検証。名前変更は順に仮想的に当てはめて、重複や存在しない対象を見つける。
/// 結果は操作ごとのエラー（問題なければ None）。エラーの操作は当てはめずに先へ進む。
pub fn check_ops(ops: &[Op]) -> Vec<Option<String>> {
    let mut gone: HashSet<PathBuf> = HashSet::new();
    let mut made: HashSet<PathBuf> = HashSet::new();
    let exists = |p: &Path, gone: &HashSet<PathBuf>, made: &HashSet<PathBuf>| {
        made.contains(p) || (p.exists() && !gone.contains(p))
    };
    ops.iter()
        .map(|op| match op {
            Op::Tags { path, set } => {
                if !exists(Path::new(path), &gone, &made) {
                    return Some(format!("ファイルがありません: {path}"));
                }
                set.iter().find_map(|(f, v)| {
                    if !FIELDS.contains(&f.as_str()) {
                        Some(format!("未対応の項目: {f}"))
                    } else if matches!(f.as_str(), "track" | "year") && !v.is_empty() && v.parse::<u32>().is_err() {
                        Some(format!("{f} が数字ではありません: {v}（{path}）"))
                    } else {
                        None
                    }
                })
            }
            Op::Rename { from, to } => {
                let (f, t) = (PathBuf::from(from), PathBuf::from(to));
                let name = t.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let e = if let Err(e) = check_name(&name) {
                    Some(e)
                } else if f.parent() != t.parent() {
                    Some(format!("別のフォルダへは移動できません: {to}"))
                } else if !exists(&f, &gone, &made) {
                    Some(format!("対象がありません: {from}"))
                } else if from.to_lowercase() != to.to_lowercase() && exists(&t, &gone, &made) {
                    Some(format!("同じ名前がすでにあります: {to}"))
                } else {
                    None
                };
                if e.is_none() {
                    gone.insert(f.clone());
                    made.remove(&f);
                    made.insert(t);
                }
                e
            }
        })
        .collect()
}

pub fn validate(ops: &[Op]) -> Vec<String> {
    check_ops(ops).into_iter().flatten().collect()
}

/// 順に実行し、元に戻すための逆操作（実行順）を返す。途中で失敗したらそこまでの逆操作で巻き戻す。
pub fn apply(ops: &[Op]) -> Result<Vec<Op>, String> {
    let mut undo: Vec<Op> = vec![];
    for op in ops {
        let r = match op {
            Op::Tags { path, set: values } => (|| {
                let p = Path::new(path);
                let mut tag = load(p)?;
                let old = values.keys().map(|f| (f.clone(), get(&tag, f))).collect();
                for (f, v) in values {
                    set(&mut tag, f, v)?;
                }
                // ID3v2 だけを書き直す。触らない項目（画像・歌詞など）や ID3v1 はそのまま
                tag.save_to_path(p, WriteOptions::new()).map_err(|e| format!("{path}: {e}"))?;
                Ok(Op::Tags { path: path.clone(), set: old })
            })(),
            Op::Rename { from, to } => rename(from, to).map(|_| Op::Rename { from: to.clone(), to: from.clone() }),
        };
        match r {
            Ok(inv) => undo.push(inv),
            Err(e) => {
                undo.reverse();
                let _ = apply(&undo);
                return Err(format!("{e}（それまでの変更は元に戻しました）"));
            }
        }
    }
    undo.reverse();
    Ok(undo)
}

fn rename(from: &str, to: &str) -> Result<(), String> {
    let err = |e: std::io::Error| format!("{from} → {to}: {e}");
    if from.to_lowercase() == to.to_lowercase() {
        // 大文字・小文字だけの変更は、大小を区別しない OS 向けに一時名を経由する
        let tmp = format!("{from}.renaming");
        std::fs::rename(from, &tmp).map_err(err)?;
        std::fs::rename(&tmp, to).map_err(err)
    } else {
        std::fs::rename(from, to).map_err(err)
    }
}
