//! 整理ルール（機械的な処理）：ルートフォルダ配下のアルバムに、保存したルールを当てはめて変更セットを作る。
//! AI はこのルールを作る・点検するだけで、ここでの処理は毎回同じ結果になる。

use crate::edit::{self, FileTags, Op};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

/// 保存される機械的なルール
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Rules {
    /// アルバムのフォルダ名に当てる正規表現（名前付きグループを変数として使える）
    pub folder_pattern: Option<String>,
    /// ファイル名（拡張子なし）に当てる正規表現
    pub file_pattern: Option<String>,
    /// タグ項目 → テンプレート（例 "{ttl|title}"）
    pub tags: BTreeMap<String, String>,
    /// true なら空のタグだけを埋める
    pub only_if_empty: bool,
    /// ファイル名（拡張子なし）のテンプレート
    pub rename: Option<String>,
    /// アルバムのフォルダ名のテンプレート
    pub folder_rename: Option<String>,
    /// 置き換え辞書（誤字の修正など）。タグ値と名前に順に適用する
    pub replace: Vec<(String, String)>,
    /// 前後の空白除去・連続空白の圧縮・全角英数記号を半角に
    pub normalize: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Album {
    pub dir: String,
    pub files: Vec<FileTags>,
}

/// ルート直下から 2 階層下までの、mp3 を含むフォルダをアルバムとして読む
pub fn scan_root(root: &str) -> Result<Vec<Album>, String> {
    let mut out = vec![];
    for e in walkdir::WalkDir::new(root).max_depth(2).sort_by_file_name() {
        let e = e.map_err(|e| e.to_string())?;
        if e.file_type().is_dir() {
            let files = edit::read_dir(e.path())?;
            if !files.is_empty() {
                out.push(Album { dir: e.path().to_string_lossy().into(), files });
            }
        }
    }
    Ok(out)
}

fn name_of(p: &str) -> String {
    Path::new(p).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}
fn stem_of(p: &str) -> String {
    Path::new(p).file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// 全角英数記号・全角空白を半角に、空白を整える
fn normalize(s: &str) -> String {
    let half: String = s
        .chars()
        .map(|c| match c {
            '\u{FF01}'..='\u{FF5E}' => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
            '\u{3000}' => ' ',
            _ => c,
        })
        .collect();
    half.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// テンプレート展開："{a}" "{a|b}"（a が空なら b） "{track:02}"（ゼロ埋め）
fn render(tpl: &str, vars: &HashMap<String, String>) -> String {
    let re = Regex::new(r"\{([^{}]+)\}").unwrap();
    re.replace_all(tpl, |c: &regex::Captures| {
        let (keys, width) = match c[1].split_once(':') {
            Some((k, w)) => (k.to_string(), w.parse::<usize>().ok()),
            None => (c[1].to_string(), None),
        };
        let v = keys.split('|').map(|k| vars.get(k.trim()).cloned().unwrap_or_default()).find(|v| !v.is_empty());
        let v = v.unwrap_or_default();
        match width {
            Some(w) if v.chars().all(|c| c.is_ascii_digit()) && !v.is_empty() => {
                format!("{:0>w$}", v.trim_start_matches('0').parse::<u64>().unwrap_or(0))
            }
            _ => v,
        }
    })
    .into_owned()
}

fn captures(re: &Option<Regex>, text: &str, vars: &mut HashMap<String, String>) {
    if let Some(caps) = re.as_ref().and_then(|r| r.captures(text)) {
        for name in re.as_ref().unwrap().capture_names().flatten() {
            if let Some(m) = caps.name(name) {
                vars.insert(name.to_string(), m.as_str().to_string());
            }
        }
    }
}

/// ルールを当てはめて変更セットを作る（タグ → ファイル名 → アルバムのフォルダ名 → その上のフォルダ名の順）。
/// 上のフォルダ（アーティスト名など）は置き換え辞書・正規化だけを当てる。ルート自体は変えない。
pub fn plan(rules: &Rules, root: &str, albums: &[Album]) -> Result<Vec<Op>, String> {
    let compile = |p: &Option<String>| -> Result<Option<Regex>, String> {
        p.as_deref().filter(|s| !s.is_empty()).map(Regex::new).transpose().map_err(|e| e.to_string())
    };
    let (dir_re, file_re) = (compile(&rules.folder_pattern)?, compile(&rules.file_pattern)?);
    let fix = |s: String| -> String {
        let s = if rules.normalize { normalize(&s) } else { s };
        rules.replace.iter().fold(s, |acc, (a, b)| if a.is_empty() { acc } else { acc.replace(a, b) })
    };
    let (mut tag_ops, mut file_ops, mut dir_ops) = (vec![], vec![], vec![]);
    let mut parents: Vec<String> = vec![];
    for album in albums {
        let folder = name_of(&album.dir);
        let parent = Path::new(&album.dir).parent().map(|p| name_of(&p.to_string_lossy())).unwrap_or_default();
        let mut last_vars = HashMap::new();
        for (i, f) in album.files.iter().enumerate() {
            let mut vars: HashMap<String, String> = f.tags.clone().into_iter().collect();
            vars.insert("folder".into(), folder.clone());
            vars.insert("parent".into(), parent.clone());
            vars.insert("file".into(), stem_of(&f.path));
            vars.insert("index".into(), (i + 1).to_string());
            captures(&dir_re, &folder, &mut vars);
            captures(&file_re, &stem_of(&f.path), &mut vars);

            // タグ：テンプレートの指定がない項目にも置き換え辞書・正規化を当てる
            let mut set = BTreeMap::new();
            for field in edit::FIELDS {
                let cur = f.tags.get(field).cloned().unwrap_or_default();
                let new = match rules.tags.get(field) {
                    Some(t) if !(rules.only_if_empty && !cur.is_empty()) => fix(render(t, &vars)),
                    _ => fix(cur.clone()),
                };
                let new = if matches!(field, "track" | "year") { new.trim_start_matches('0').to_string() } else { new };
                if new != cur && !(field == "track" && new.is_empty() && cur == "0") {
                    vars.insert(field.into(), new.clone());
                    set.insert(field.to_string(), new);
                }
            }
            if !set.is_empty() {
                tag_ops.push(Op::Tags { path: f.path.clone(), set });
            }
            if let Some(t) = &rules.rename {
                let name = format!("{}.mp3", fix(render(t, &vars)).replace(['/', '\\'], "_"));
                if name != name_of(&f.path) && name != ".mp3" {
                    let to = Path::new(&album.dir).join(&name).to_string_lossy().into_owned();
                    file_ops.push(Op::Rename { from: f.path.clone(), to });
                }
            }
            last_vars = vars;
        }
        let new_folder = match &rules.folder_rename {
            Some(t) => fix(render(t, &last_vars)),
            None => fix(folder.clone()),
        };
        if !new_folder.is_empty() && new_folder != folder && Path::new(&album.dir) != Path::new(root) {
            let to = Path::new(&album.dir).with_file_name(&new_folder).to_string_lossy().into_owned();
            dir_ops.push(Op::Rename { from: album.dir.clone(), to });
        }
        if let Some(p) = Path::new(&album.dir).parent().filter(|p| p.starts_with(root) && *p != Path::new(root)) {
            let p = p.to_string_lossy().into_owned();
            if !parents.contains(&p) {
                parents.push(p);
            }
        }
    }
    for p in parents {
        let (name, new) = (name_of(&p), fix(name_of(&p)));
        if !new.is_empty() && new != name {
            dir_ops.push(Op::Rename { from: p.clone(), to: Path::new(&p).with_file_name(new).to_string_lossy().into_owned() });
        }
    }
    Ok([tag_ops, file_ops, dir_ops].concat())
}

// ---------------- AI に送るアルバムを絞るための、手元での異常検出 ----------------

fn lev(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut cur = vec![i + 1];
        for (j, cb) in b.iter().enumerate() {
            cur.push((prev[j] + (ca != *cb) as usize).min(prev[j + 1] + 1).min(cur[j] + 1));
        }
        prev = cur;
    }
    prev[b.len()]
}

/// 1〜2 文字だけ違う（誤字らしい）組み合わせか
fn near(a: &str, b: &str) -> bool {
    let (a, b) = (a.to_lowercase(), b.to_lowercase());
    a != b && a.chars().count() >= 4 && lev(&a, &b) <= 2
}

/// アルバムごとの「怪しい点」。空ならそのアルバムは AI に送らない
pub fn check(albums: &[Album]) -> Vec<Vec<String>> {
    let artists: Vec<String> = {
        let mut v: Vec<String> = albums.iter().flat_map(|a| a.files.iter().map(|f| f.tags["artist"].clone())).collect();
        v.sort();
        v.dedup();
        v.retain(|s| !s.is_empty());
        v
    };
    albums
        .iter()
        .map(|a| {
            let mut w = vec![];
            let vals = |f: &str| {
                let mut v: Vec<String> = a.files.iter().map(|x| x.tags[f].clone()).collect();
                v.sort();
                v.dedup();
                v
            };
            for f in ["album", "album_artist", "year"] {
                if vals(f).len() > 1 {
                    w.push(format!("{f} がそろっていない"));
                }
            }
            let tracks: Vec<String> = a.files.iter().map(|x| x.tags["track"].clone()).collect();
            if tracks.iter().any(|t| t.is_empty()) || vals("track").len() < a.files.len() {
                w.push("曲番号の抜け・重複".into());
            }
            if a.files.iter().any(|x| x.tags["title"].is_empty()) {
                w.push("曲名が空".into());
            }
            let all_text = a.files.iter().flat_map(|x| x.tags.values()).chain([&a.dir]).cloned().collect::<String>();
            if all_text.contains('\u{FFFD}') || all_text.contains('Ã') {
                w.push("文字化けの可能性".into());
            }
            let folder = name_of(&a.dir);
            if let Some(alb) = vals("album").first().filter(|s| !s.is_empty()) {
                if near(&folder, alb) {
                    w.push(format!("フォルダ名とアルバム名が少しだけ違う（{folder} / {alb}）"));
                }
            }
            for art in vals("artist").iter().filter(|s| !s.is_empty()) {
                if let Some(o) = artists.iter().find(|o| near(art, o)) {
                    w.push(format!("似たアーティスト名がある（{art} / {o}）"));
                }
            }
            w
        })
        .collect()
}
