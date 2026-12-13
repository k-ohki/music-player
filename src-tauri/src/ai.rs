//! Claude API：自然言語の整理ルールを機械的なルールに変換し、ルール適用後のアルバムを点検して直しを提案する。
//! トークン節約：怪しいアルバムだけ送る／同じ内容は再送しない（呼び出し側でキャッシュ）／
//! アルバム共通の値は 1 回だけ書く表形式／毎回同じ指示文はプロンプトキャッシュ／点検は軽量モデル。

use crate::organize::{Album, Rules};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::Path;

pub const MODEL_RULES: &str = "claude-sonnet-5-5";
pub const MODEL_REVIEW: &str = "claude-haiku-5-5";
const KEYRING: (&str, &str) = ("music-player", "anthropic-api-key");

// ---------------- API キー（OS の安全な保管場所） ----------------

fn entry() -> Result<keyring::Entry, String> {
    keyring::Entry::new(KEYRING.0, KEYRING.1).map_err(|e| e.to_string())
}

pub fn set_key(key: &str) -> Result<(), String> {
    let e = entry()?;
    if key.trim().is_empty() {
        let _ = e.delete_credential();
        Ok(())
    } else {
        e.set_password(key.trim()).map_err(|e| e.to_string())
    }
}

pub fn has_key() -> bool {
    entry().and_then(|e| e.get_password().map_err(|e| e.to_string())).is_ok()
}

// ---------------- 呼び出し ----------------

#[derive(Debug, Default, Clone, Serialize)]
pub struct Usage {
    pub input: u64,
    pub output: u64,
    pub cached: u64,
}

async fn call(model: &str, system: &str, messages: &[Value], max_tokens: u32, usage: &mut Usage) -> Result<String, String> {
    let key = entry()?.get_password().map_err(|_| "Claude の API キーが設定されていません（⚙ 表示設定）".to_string())?;
    let body = json!({
        "model": model,
        "max_tokens": max_tokens,
        "system": [{ "type": "text", "text": system, "cache_control": { "type": "ephemeral" } }],
        "messages": messages,
    });
    let res = reqwest::Client::new()
        .post("https://api.anthropic.com/v1/messages")
        .header("x-api-key", key)
        .header("anthropic-version", "2023-06-01")
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("API に接続できません: {e}"))?;
    let status = res.status();
    let v: Value = res.json().await.map_err(|e| e.to_string())?;
    if !status.is_success() {
        return Err(format!("API エラー（{status}）: {}", v["error"]["message"].as_str().unwrap_or("")));
    }
    let n = |k: &str| v["usage"][k].as_u64().unwrap_or(0);
    usage.input += n("input_tokens") + n("cache_creation_input_tokens");
    usage.cached += n("cache_read_input_tokens");
    usage.output += n("output_tokens");
    Ok(v["content"].as_array().into_iter().flatten().filter_map(|b| b["text"].as_str()).collect())
}

/// 応答から最初の JSON（{…} または […]）を取り出す
fn json_part(text: &str) -> &str {
    let start = text.find(['{', '[']).unwrap_or(0);
    let end = text.rfind(['}', ']']).map(|i| i + 1).unwrap_or(text.len());
    &text[start..end.max(start)]
}

// ---------------- 送る形式：アルバム共通の値は 1 回だけ、曲は表形式 ----------------

const COLS: [&str; 7] = ["title", "artist", "album", "album_artist", "track", "year", "genre"];

fn name(p: &str) -> String {
    Path::new(p).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// 例：
/// ## 0: Neon Orchad/Night Bus
/// 共通: artist=Neon Orchad; album=Night Bus; year=2019
/// #|file|title|track
/// 1|01 - Last Stop.mp3|Last Stop|1
pub fn compact(id: usize, a: &Album, root: &str, max_files: usize) -> String {
    let rel = Path::new(&a.dir).strip_prefix(root).map(|p| p.to_string_lossy().into_owned()).unwrap_or(a.dir.clone());
    // 全曲で同じ値は「共通」に 1 回だけ、全曲で空の項目は省く
    let same = |c: &str| a.files.iter().all(|f| f.tags[c] == a.files[0].tags[c]);
    let empty = |c: &str| a.files.iter().all(|f| f.tags[c].is_empty());
    let common: Vec<&str> = COLS.iter().copied().filter(|c| a.files.len() > 1 && same(c) && !empty(c)).collect();
    let cols: Vec<&str> = COLS.iter().copied().filter(|c| !common.contains(c) && !empty(c)).collect();
    let mut s = format!("## {id}: {}\n", if rel.is_empty() { ".".into() } else { rel });
    if !common.is_empty() {
        let kv: Vec<String> = common.iter().map(|c| format!("{c}={}", a.files[0].tags[*c])).collect();
        s += &format!("共通: {}\n", kv.join("; "));
    }
    s += &format!("#|file|{}\n", cols.join("|"));
    for (i, f) in a.files.iter().take(max_files).enumerate() {
        let vals: Vec<&str> = cols.iter().map(|c| f.tags[*c].as_str()).collect();
        s += &format!("{}|{}|{}\n", i + 1, name(&f.path), vals.join("|"));
    }
    if a.files.len() > max_files {
        s += &format!("…ほか {} 曲\n", a.files.len() - max_files);
    }
    s
}

/// 送信量の目安（日本語を含むので文字数 ÷ 2 程度で見積もる）
pub fn estimate_tokens(text: &str) -> u64 {
    (text.chars().count() as u64) / 2 + 1
}

// ---------------- ① 自然言語 → 機械的なルール ----------------

const RULES_SYSTEM: &str = r##"あなたは mp3 ライブラリ整理ツールのルール作成係です。ユーザーの自然言語の整理ルールを、次の JSON 形式の「機械的なルール」に変換してください。出力は JSON オブジェクト 1 つだけ（説明文やコードブロックは不要）。

{
  "folder_pattern": アルバムのフォルダ名に当てる正規表現（Rust regex。名前付きグループ (?<name>...) が変数になる）または null,
  "file_pattern": ファイル名（拡張子なし）に当てる正規表現 または null,
  "tags": { タグ項目: テンプレート }  項目は title, artist, album, album_artist, track, year, genre のみ。変えない項目は書かない,
  "only_if_empty": true なら空のタグだけ埋める,
  "rename": ファイル名（拡張子なし）のテンプレート または null（変えない）,
  "folder_rename": アルバムのフォルダ名のテンプレート または null（変えない）,
  "replace": [["誤", "正"], ...] 文字列の置き換え辞書（タグ値・ファイル名・フォルダ名に適用。アーティスト名などの誤字の統一に使う）,
  "normalize": true なら前後の空白除去・連続空白の圧縮・全角英数記号を半角に
}

テンプレート：{変数} を値に置き換える。{a|b} は a が空なら b。{track:02} は 2 桁ゼロ埋め。
変数：現在のタグ（title, artist, album, album_artist, track, year, genre。ルールで書き換えた後の値）、folder（アルバムのフォルダ名）、parent（その 1 つ上のフォルダ名）、file（ファイル名・拡張子なし）、index（フォルダ内の名前順の番号）、正規表現の名前付きグループ。
注意：既存の正しいタグを壊さないよう、ファイル名から取った値は {title|ttl} のように既存タグを優先するのが基本（ユーザーが「ファイル名を優先」と言った場合は逆）。ファイル名・フォルダ名に / \ : * ? " < > | は使えない。"##;

/// 自然言語のルールを変換し、サンプルに当てはめて検証する。エラーなら AI に伝えて直させる（最大 3 回）
pub async fn compile_rules(text: &str, root: &str, sample: &[Album], usage: &mut Usage) -> Result<Rules, String> {
    let shown: String = sample.iter().enumerate().map(|(i, a)| compact(i, a, root, 8)).collect();
    let mut messages = vec![json!({ "role": "user", "content": format!("整理ルール：\n{text}\n\n実際のフォルダの例：\n{shown}") })];
    let mut last_err = String::new();
    for _ in 0..3 {
        let reply = call(MODEL_RULES, RULES_SYSTEM, &messages, 1500, usage).await?;
        let result = serde_json::from_str::<Rules>(json_part(&reply))
            .map_err(|e| format!("JSON の形式が正しくありません: {e}"))
            .and_then(|r| crate::organize::plan(&r, root, sample).map(|_| r));
        match result {
            Ok(r) => return Ok(r),
            Err(e) => {
                last_err = e.clone();
                messages.push(json!({ "role": "assistant", "content": reply }));
                messages.push(json!({ "role": "user", "content": format!("エラー：{e}\n修正した JSON だけを出力してください。") }));
            }
        }
    }
    Err(format!("ルールに変換できませんでした: {last_err}"))
}

// ---------------- ② ルール適用後のアルバムを点検して直しを提案 ----------------

const REVIEW_SYSTEM: &str = r##"あなたは mp3 ライブラリの点検係です。整理ルールを当てはめた後のアルバム一覧（各アルバムに「気になる点」付き）を見て、ルールでは直せない誤り（アーティスト名・アルバム名・曲名・フォルダ名の誤字、表記ゆれ、曲番号の抜け・重複、文字化け）だけを直してください。確信が持てないもの、好みの問題は提案しないでください。
出力は次の JSON だけ：
{"fixes":[{"id":アルバム番号,"reason":"短い理由","tags":{"*":{項目:値},"曲番号(#)":{項目:値}},"files":{"#":"新しいファイル名（拡張子なし）"},"folder":"新しいアルバムフォルダ名","replace":[["誤","正"]]}]}
"*" はアルバムの全曲。項目は title, artist, album, album_artist, track, year, genre。不要なキーは省略。直す必要がなければ {"fixes":[]}。
replace は、今後もルールで機械的に直せる誤字（例：アーティスト名の綴り）を辞書として提案するもの。"##;

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default)]
struct Fix {
    id: usize,
    reason: String,
    tags: std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>,
    files: std::collections::BTreeMap<String, String>,
    folder: Option<String>,
    replace: Vec<(String, String)>,
}

/// AI の提案（1 アルバム分）。ops はルール適用後のパスに対する操作
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Proposal {
    pub dir: String,
    pub reason: String,
    pub ops: Vec<crate::edit::Op>,
    pub replace: Vec<(String, String)>,
}

fn to_proposal(fix: Fix, a: &Album) -> Proposal {
    use crate::edit::Op;
    let mut ops = vec![];
    for (i, f) in a.files.iter().enumerate() {
        let key = (i + 1).to_string();
        let mut set: std::collections::BTreeMap<String, String> = fix.tags.get("*").cloned().unwrap_or_default();
        set.extend(fix.tags.get(&key).cloned().unwrap_or_default());
        set.retain(|k, v| f.tags.get(k) != Some(v));
        if !set.is_empty() {
            ops.push(Op::Tags { path: f.path.clone(), set });
        }
    }
    for (i, f) in a.files.iter().enumerate() {
        if let Some(n) = fix.files.get(&(i + 1).to_string()) {
            let to = Path::new(&f.path).with_file_name(format!("{n}.mp3")).to_string_lossy().into_owned();
            if to != f.path {
                ops.push(Op::Rename { from: f.path.clone(), to });
            }
        }
    }
    if let Some(n) = fix.folder.filter(|n| !n.is_empty() && *n != name(&a.dir)) {
        ops.push(Op::Rename { from: a.dir.clone(), to: Path::new(&a.dir).with_file_name(n).to_string_lossy().into_owned() });
    }
    Proposal { dir: a.dir.clone(), reason: fix.reason, ops, replace: fix.replace }
}

/// AI の応答を提案に変換（範囲外の番号・変更のない提案は捨てる）
pub fn parse_fixes(reply: &str, items: &[(Album, Vec<String>)], range: std::ops::Range<usize>) -> Vec<Proposal> {
    let fixes: Vec<Fix> = serde_json::from_str::<Value>(json_part(reply))
        .ok()
        .and_then(|v| serde_json::from_value(v["fixes"].clone()).ok())
        .unwrap_or_default();
    fixes
        .into_iter()
        .filter(|f| range.contains(&f.id))
        .map(|f| to_proposal(f.clone(), &items[f.id].0))
        .filter(|p| !p.ops.is_empty() || !p.replace.is_empty())
        .collect()
}

/// 点検対象（ルール適用後の状態と気になる点）を、1 回の送信が大きくなりすぎないようにまとめて送る
pub async fn review(items: &[(Album, Vec<String>)], root: &str, usage: &mut Usage) -> Result<Vec<Proposal>, String> {
    const BATCH_CHARS: usize = 6000;
    let mut out = vec![];
    let mut start = 0;
    while start < items.len() {
        let mut text = String::new();
        let mut end = start;
        while end < items.len() && (end == start || text.len() < BATCH_CHARS) {
            let (a, warns) = &items[end];
            text += &compact(end, a, root, 40);
            text += &format!("気になる点: {}\n\n", warns.join("、"));
            end += 1;
        }
        let reply = call(MODEL_REVIEW, REVIEW_SYSTEM, &[json!({ "role": "user", "content": text })], 2000, usage).await?;
        out.extend(parse_fixes(&reply, items, start..end));
        start = end;
    }
    Ok(out)
}

/// ルール適用後の状態を手元で再現する（AI にはこの状態を見せる）
pub fn simulate(albums: &[Album], ops: &[crate::edit::Op]) -> Vec<Album> {
    use crate::edit::Op;
    let mut albums: Vec<Album> = albums.to_vec();
    for op in ops {
        match op {
            Op::Tags { path, set } => {
                for f in albums.iter_mut().flat_map(|a| a.files.iter_mut()).filter(|f| &f.path == path) {
                    f.tags.extend(set.clone());
                }
            }
            Op::Rename { from, to } => {
                let moved = |p: &str| -> Option<String> {
                    let rest = p.strip_prefix(from.as_str())?;
                    (rest.is_empty() || rest.starts_with(['/', '\\'])).then(|| format!("{to}{rest}"))
                };
                for a in albums.iter_mut() {
                    if let Some(d) = moved(&a.dir) {
                        a.dir = d;
                    }
                    for f in a.files.iter_mut() {
                        if let Some(p) = moved(&f.path) {
                            f.path = p;
                        }
                    }
                }
            }
        }
    }
    albums
}
