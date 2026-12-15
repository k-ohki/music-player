import { invoke, convertFileSrc } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow, LogicalSize } from "@tauri-apps/api/window";
import { open } from "@tauri-apps/plugin-dialog";
import { openAlbum, dirOf } from "./album";
import { openOrganizer } from "./org";
import { player } from "./player";
import "./fun"; // 遊び要素（play ブランチ）
import { onFileDrop, onOtherDrop } from "./drop";

type Track = {
  id: number;
  path: string;
  title: string;
  artist: string | null;
  album: string | null;
  duration_ms: number;
  bitrate: number;
  sample_rate: number;
  channels: number;
};
type Playlist = { id: number; name: string; count: number };
type Album = { dir: string; title: string; artist: string; tracks: Track[] };
type ScanResult = { added: number; updated: number; removed: number };
type Repeat = "off" | "all" | "one";

const $ = <T extends HTMLElement = HTMLElement>(id: string) => document.getElementById(id) as T;
const listEl = $<HTMLOListElement>("list");
const seek = $<HTMLInputElement>("seek");
const volume = $<HTMLInputElement>("volume");
const search = $<HTMLInputElement>("search");
const source = $<HTMLSelectElement>("source");
const dlg = $<HTMLDialogElement>("dlg");

// ---- 状態 ----
// リストは "lib"（ライブラリ）・"albums"（アルバム）・"pl:<id>"（プレイリスト）で表す
let view = "lib";
let albums: Album[] = []; // アルバム表示のときの行
let covers = new Map<string, string>(); // アルバムのフォルダ → ジャケット画像 URL
let playlists: Playlist[] = [];
let all: Track[] = []; // 表示中リストの全曲（プレイリストならこの順で保存）
let tracks: Track[] = []; // 検索で絞った表示分
let idxMap: number[] = []; // tracks[i] が all の何番目か
let selected = new Set<number>(); // tracks のインデックス
let anchor = -1;

let queue: Track[] = [];
let queueKey = "";
let current: Track | null = null;
let shuffle = false;
let repeat: Repeat = "off";
let seeking = false;

const isPl = () => view.startsWith("pl:");
const isAlb = () => view === "albums";
const rowCount = () => (isAlb() ? albums.length : tracks.length);
const rowTracks = (i: number) => (isAlb() ? albums[i].tracks : [tracks[i]]);
const plId = () => Number(view.slice(3));

const store = {
  get(k: string) { try { return localStorage.getItem(k); } catch { return null; } },
  set(k: string, v: string) { try { localStorage.setItem(k, v); } catch { /* noop */ } },
};

// ---- 表示 ----
const fmt = (sec: number) => {
  if (!isFinite(sec) || sec < 0) sec = 0;
  const h = Math.floor(sec / 3600), m = Math.floor((sec % 3600) / 60), s = Math.floor(sec % 60);
  const mm = String(m).padStart(2, "0"), ss = String(s).padStart(2, "0");
  return h ? `${h}:${mm}:${ss}` : `${mm}:${ss}`;
};
const esc = (s: string) =>
  s.replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c]!);
const label = (t: Track) => (t.artist ? `${t.artist} — ${t.title}` : t.title);
const setStatus = (msg: string) => ($("status").textContent = msg);
const fail = (e: unknown) => setStatus(`⚠ ${e}`);
const canReorder = () => isPl() && !search.value.trim();

function renderSource() {
  source.innerHTML =
    `<option value="lib">ライブラリ</option><option value="albums">アルバム</option>` +
    playlists.map((p) => `<option value="pl:${p.id}">♫ ${esc(p.name)} (${p.count})</option>`).join("");
  source.value = view;
  document.body.classList.toggle("in-playlist", isPl());
}

const coverImg = (dir: string) => {
  const url = covers.get(dir);
  return url ? `<img class="cv" src="${url}" loading="lazy" alt="">` : `<span class="cv none"></span>`;
};

function renderList() {
  listEl.innerHTML = isAlb()
    ? albums
        .map(
          (a, i) => `<li data-i="${i}">${coverImg(a.dir)}<span class="n">${i + 1}.</span>
        <span class="t">${esc(a.artist ? `${a.artist} — ${a.title}` : a.title)}</span>
        <span class="a">${a.tracks.length} 曲</span><span class="d">${sumTime(a.tracks)}</span></li>`,
        )
        .join("")
    : tracks
        .map(
          (t, i) => `<li data-i="${i}"><span class="n">${i + 1}.</span>
        <span class="t">${esc(label(t))}</span><span class="a">${esc(t.album ?? "")}</span>
        <span class="d">${fmt(t.duration_ms / 1000)}</span></li>`,
        )
        .join("");
  renderMarks();
}

/** 曲をフォルダ単位でアルバムにまとめる（名前はタグで最も多いもの、なければフォルダ名） */
function groupAlbums(ts: Track[]): Album[] {
  const by = new Map<string, Track[]>();
  for (const t of ts) by.set(dirOf(t.path), [...(by.get(dirOf(t.path)) ?? []), t]);
  const most = (vals: (string | null)[]) => {
    const n = new Map<string, number>();
    for (const v of vals) if (v) n.set(v, (n.get(v) ?? 0) + 1);
    return [...n].sort((a, b) => b[1] - a[1])[0]?.[0] ?? "";
  };
  return [...by]
    .map(([dir, list]) => ({
      dir,
      tracks: list,
      title: most(list.map((t) => t.album)) || dir.slice(dirOf(dir).length + 1),
      artist: new Set(list.map((t) => t.artist)).size > 1 ? "（複数のアーティスト）" : (list[0].artist ?? ""),
    }))
    .sort((a, b) => a.artist.localeCompare(b.artist) || a.title.localeCompare(b.title));
}

const sumTime = (ts: Track[]) => fmt(ts.reduce((a, t) => a + t.duration_ms, 0) / 1000);

/** 選択・再生中のハイライトと、下部の曲数・合計時間 */
function renderMarks() {
  const curDir = current ? dirOf(current.path) : "";
  [...listEl.children].forEach((li, i) => {
    li.classList.toggle("sel", selected.has(i));
    li.classList.toggle("active", isAlb() ? albums[i]?.dir === curDir : tracks[i]?.id === current?.id);
  });
  setStatus(`${isAlb() ? `${albums.length} アルバム・` : ""}${tracks.length} 曲 / ${sumTime(tracks)}`);
  $("sel").textContent = selected.size ? `選択 ${selected.size} 曲 / ${sumTime(selectedTracks())}` : "";
}

function renderNow() {
  $("now").textContent = current ? label(current) : "— no track —";
  $("kbps").textContent = current?.bitrate ? `${current.bitrate} kbps` : "—";
  $("khz").textContent = current?.sample_rate ? `${(current.sample_rate / 1000).toFixed(1)} kHz` : "—";
  $("ch").textContent = !current?.channels ? "—" : current.channels === 1 ? "mono" : "stereo";
  const cv = $<HTMLImageElement>("lcd-cover"), url = current && covers.get(dirOf(current.path));
  cv.hidden = !url;
  if (url) cv.src = url;
  updateMarquee();
  $("play").textContent = player.paused ? "▶" : "⏸";
  $("state").textContent = !current ? "STOP" : player.paused ? "PAUSE" : "PLAY";
  $("shuffle").classList.toggle("on", shuffle);
  $("repeat").classList.toggle("on", repeat !== "off");
  $("repeat").textContent = repeat === "one" ? "↻1" : "↻";
  renderMarks();
}

/** 表示幅に収まらない曲名だけ横に流す */
function updateMarquee() {
  const box = $("now").parentElement!, span = $("now");
  box.classList.remove("scroll");
  const over = span.scrollWidth - box.clientWidth;
  if (over > 0) {
    box.style.setProperty("--dist", `${span.scrollWidth + 3 * parseFloat(getComputedStyle(span).fontSize)}px`);
    box.style.setProperty("--dur", `${Math.max(6, span.scrollWidth / 30)}s`);
    box.classList.add("scroll");
  }
}
window.addEventListener("resize", updateMarquee);

// ---- 表示設定（密度・配色・表示項目） ----
type Ui = { density: string; theme: string; colNum: boolean; colAlbum: boolean; colTime: boolean };
const uiDefault: Ui = { density: "compact", theme: "classic", colNum: true, colAlbum: false, colTime: true };
let ui: Ui = { ...uiDefault };
try { ui = { ...uiDefault, ...JSON.parse(store.get("ui") ?? "{}") }; } catch { /* 既定値 */ }

function applyUi() {
  const b = document.body;
  b.dataset.density = ui.density;
  b.dataset.theme = ui.theme;
  b.classList.toggle("col-num", ui.colNum);
  b.classList.toggle("col-album", ui.colAlbum);
  b.classList.toggle("col-time", ui.colTime);
  store.set("ui", JSON.stringify(ui));
  updateMarquee();
}

const form = $<HTMLFormElement>("settings-form");
function openSettings() {
  for (const [k, v] of Object.entries(ui)) {
    const el = form.elements.namedItem(k) as HTMLInputElement | HTMLSelectElement;
    if (el instanceof HTMLInputElement && el.type === "checkbox") el.checked = v as boolean;
    else el.value = v as string;
  }
  $<HTMLInputElement>("ai-limit").value = store.get("aiLimit") ?? "30";
  invoke<boolean>("has_api_key").then((ok) => ($("api-key-state").textContent = ok ? "API キー：設定済み" : "API キー：未設定"));
  $<HTMLDialogElement>("settings").showModal();
}
$("api-key-save").addEventListener("click", async () => {
  const inp = $<HTMLInputElement>("api-key");
  await invoke("set_api_key", { key: inp.value }).catch(fail);
  inp.value = "";
  $("api-key-state").textContent = (await invoke<boolean>("has_api_key")) ? "API キー：設定済み" : "API キー：未設定（削除しました）";
});
$("ai-limit").addEventListener("change", (e) => store.set("aiLimit", (e.target as HTMLInputElement).value));
form.addEventListener("change", (e) => {
  const el = e.target as HTMLInputElement;
  if (!el.name) return;
  ui = { ...ui, [el.name]: el.type === "checkbox" ? el.checked : el.value };
  applyUi();
});

// ---- データ ----
/** "lib" / "albums" はライブラリ全体、"pl:<id>" はプレイリスト、"album:<dir>" はそのアルバムの曲 */
const fetchList = async (key: string) => {
  if (key.startsWith("pl:")) return invoke<Track[]>("playlist_tracks", { id: Number(key.slice(3)) });
  const lib = await invoke<Track[]>("list_tracks");
  return key.startsWith("album:") ? lib.filter((t) => dirOf(t.path) === key.slice(6)) : lib;
};

async function loadCovers() {
  const list = await invoke<[string, string][]>("list_covers");
  covers = new Map(list.map(([dir, path]) => [dir, convertFileSrc(path)]));
}

async function loadPlaylists() {
  playlists = await invoke<Playlist[]>("list_playlists");
  if (isPl() && !playlists.some((p) => p.id === plId())) view = "lib";
  renderSource();
}

function applyFilter() {
  const q = search.value.trim().toLowerCase();
  tracks = [];
  idxMap = [];
  all.forEach((t, i) => {
    if (!q || `${t.title} ${t.artist ?? ""} ${t.album ?? ""}`.toLowerCase().includes(q)) {
      tracks.push(t);
      idxMap.push(i);
    }
  });
  if (isAlb()) albums = groupAlbums(tracks);
  selected.clear();
  anchor = -1;
  renderList();
}

async function loadTracks() {
  all = await fetchList(view);
  if (current) current = all.find((t) => t.id === current!.id) ?? current; // 名前変更後の新しいパスに更新
  applyFilter();
}

/** アルバム編集の後：ジャケット・プレイリスト・一覧を読み直す */
async function reloadAll() {
  await loadCovers();
  await loadPlaylists();
  await loadTracks();
  renderNow();
}

async function editAlbum() {
  const i = selected.size ? Math.min(...selected) : -1;
  const dir = i >= 0 ? (isAlb() ? albums[i].dir : dirOf(tracks[i].path)) : current && dirOf(current.path);
  if (!dir) return setStatus("編集するアルバム（または曲）を選択してください");
  await openAlbum(dir, covers.get(dir), reloadAll, async (title) => !!(await ask({ title, ok: "実行" })));
}

async function switchView(key: string) {
  view = key;
  store.set("view", view);
  search.value = "";
  renderSource();
  await loadTracks();
}

/** プレイリストの全曲順を保存して再表示 */
async function savePlaylist(next: Track[], keepSel: number[] = []) {
  await invoke("set_playlist_tracks", { id: plId(), trackIds: next.map((t) => t.id) });
  all = next;
  if (queueKey === view) {
    queue = all.slice();
    sendNext();
  }
  await loadPlaylists();
  applyFilter();
  selected = new Set(keepSel);
  renderMarks();
}

async function scan(cmd: "add_folder" | "rescan_all", args?: Record<string, unknown>) {
  setStatus("スキャン中…");
  const r = await invoke<ScanResult>(cmd, args);
  await loadPlaylists(); // 消えた曲はプレイリストからも外れる
  await loadTracks();
  setStatus(`追加 ${r.added} / 更新 ${r.updated} / 削除 ${r.removed}・全 ${tracks.length} 曲`);
}

async function addFolder() {
  const dir = await open({ directory: true, multiple: false });
  if (typeof dir === "string") await scan("add_folder", { path: dir });
}

// ---- ダイアログ（WKWebView では prompt() が使えないため自前） ----
type AskOpts = { title: string; input?: string; options?: { value: string; label: string }[]; ok?: string };
function ask(o: AskOpts): Promise<{ input: string; choice: string } | null> {
  const inp = $<HTMLInputElement>("dlg-input");
  const sel = $<HTMLSelectElement>("dlg-select");
  $("dlg-title").textContent = o.title;
  $("dlg-ok").textContent = o.ok ?? "OK";
  sel.hidden = !o.options;
  sel.innerHTML = (o.options ?? []).map((x) => `<option value="${esc(x.value)}">${esc(x.label)}</option>`).join("");
  inp.value = o.input ?? "";
  // 選択肢がある場合は「新規」を選んだときだけ名前欄を出す
  const syncInput = () => (inp.hidden = o.input === undefined || (!!o.options && sel.value !== "new"));
  sel.onchange = () => { syncInput(); if (!inp.hidden) inp.focus(); };
  syncInput();
  return new Promise((resolve) => {
    dlg.onclose = () => resolve(dlg.returnValue === "ok" ? { input: inp.value.trim(), choice: sel.value } : null);
    dlg.returnValue = "";
    dlg.showModal();
    if (!inp.hidden) inp.select();
    else (sel.hidden ? $("dlg-ok") : sel).focus();
  });
}

const selectedTracks = () => [...selected].sort((a, b) => a - b).flatMap(rowTracks);
const defaultName = () => {
  const d = new Date();
  return `プレイリスト ${d.getMonth() + 1}/${d.getDate()} ${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
};

async function newPlaylist() {
  const picks = selectedTracks();
  const r = await ask({
    title: picks.length ? `選択した ${picks.length} 曲で新規プレイリスト` : "新規プレイリスト",
    input: defaultName(),
    ok: "作成",
  });
  if (!r) return;
  const id = await invoke<number>("create_playlist", { name: r.input, trackIds: picks.map((t) => t.id) });
  await loadPlaylists();
  await switchView(`pl:${id}`);
}

async function addToPlaylist() {
  const ids = selectedTracks().map((t) => t.id);
  if (!ids.length) return setStatus("追加する曲を選択してください（Ctrl/⌘・Shift で複数選択）");
  const r = await ask({
    title: `${ids.length} 曲を追加`,
    input: defaultName(),
    options: [
      ...playlists.map((p) => ({ value: String(p.id), label: `${p.name} (${p.count})` })),
      { value: "new", label: "＋ 新規プレイリスト…" },
    ],
    ok: "追加",
  });
  if (!r) return;
  if (r.choice === "new") await invoke("create_playlist", { name: r.input, trackIds: ids });
  else await invoke("append_to_playlist", { id: Number(r.choice), trackIds: ids });
  const name = r.choice === "new" ? r.input : playlists.find((p) => p.id === Number(r.choice))?.name;
  await loadPlaylists();
  setStatus(`「${name}」に ${ids.length} 曲追加しました`);
}

async function removeSelected() {
  if (!isPl() || !selected.size) return;
  const drop = new Set([...selected].map((i) => idxMap[i]));
  await savePlaylist(all.filter((_, i) => !drop.has(i)));
}

async function renamePlaylist() {
  const p = playlists.find((x) => x.id === plId());
  const r = p && (await ask({ title: "名前を変更", input: p.name, ok: "変更" }));
  if (!p || !r || r.input === p.name) return;
  await invoke("rename_playlist", { id: p.id, name: r.input });
  await loadPlaylists();
}

async function deletePlaylist() {
  const p = playlists.find((x) => x.id === plId());
  const r = p && (await ask({ title: `「${p.name}」を削除しますか？（曲ファイルは消えません）`, ok: "削除" }));
  if (!p || !r) return;
  await invoke("delete_playlist", { id: p.id });
  await loadPlaylists();
  await switchView("lib");
}

// ---- 並べ替え（ドラッグ）。ファイルのドロップと両立するよう、HTML の drag ではなくポインター操作で ----
let drag: { idx: number[]; y: number; moved: boolean } | null = null;
const clearDropMarks = () =>
  listEl.querySelectorAll(".drop-before,.drop-after").forEach((el) => el.classList.remove("drop-before", "drop-after"));
const rowOf = (e: Event) => (e.target as HTMLElement).closest("li");

listEl.addEventListener("pointerdown", (e) => {
  const li = rowOf(e);
  if (!li || !canReorder() || e.button !== 0 || e.shiftKey || e.ctrlKey || e.metaKey) return;
  const i = Number(li.dataset.i);
  drag = { idx: selected.has(i) ? [...selected].sort((a, b) => a - b) : [i], y: e.clientY, moved: false };
});
document.addEventListener("pointermove", (e) => {
  if (!drag || (!drag.moved && Math.abs(e.clientY - drag.y) < 5)) return;
  drag.moved = true;
  clearDropMarks();
  const r = listEl.getBoundingClientRect();
  if (e.clientY < r.top + 12) listEl.scrollTop -= 8; // 端に寄せたらスクロール
  else if (e.clientY > r.bottom - 12) listEl.scrollTop += 8;
  const li = document.elementFromPoint(r.left + 4, e.clientY)?.closest<HTMLElement>("#list li");
  if (!li) return;
  const lr = li.getBoundingClientRect();
  li.classList.add(e.clientY < lr.top + lr.height / 2 ? "drop-before" : "drop-after");
});
document.addEventListener("pointerup", () => {
  const d = drag;
  drag = null;
  if (!d?.moved) return;
  const li = listEl.querySelector<HTMLElement>(".drop-before,.drop-after");
  const after = li?.classList.contains("drop-after");
  clearDropMarks();
  if (!li) return;
  // ドラッグの後のクリックで選択が変わらないようにする
  listEl.addEventListener("click", (e) => e.stopImmediatePropagation(), { capture: true, once: true });
  // 並べ替え中は絞り込みなし → tracks と all の添字は同じ
  const moving = new Set(d.idx);
  let to = Number(li.dataset.i) + (after ? 1 : 0);
  to -= d.idx.filter((i) => i < to).length; // 抜いた分だけ挿入位置を詰める
  const next = all.filter((_, i) => !moving.has(i));
  next.splice(to, 0, ...d.idx.map((i) => all[i]));
  savePlaylist(next, d.idx.map((_, k) => to + k)).catch(fail);
});

// ---- 開いたファイル（ドロップ・「ファイルを開く」・関連付け） ----
/** 「開いたファイル」プレイリストを置き換えて、先頭から再生（Winamp と同じ） */
async function playFiles(paths: string[]) {
  const ts = await invoke<Track[]>("open_files", { paths });
  if (!ts.length) return setStatus("MP3 ファイルがありません");
  const id = await invoke<number>("opened_playlist");
  await invoke("set_playlist_tracks", { id, trackIds: ts.map((t) => t.id) });
  await loadPlaylists();
  await switchView(`pl:${id}`);
  playFromList(0);
}

/** 表示中のプレイリストの末尾に追加 */
async function appendFiles(paths: string[]) {
  const ts = await invoke<Track[]>("open_files", { paths });
  if (!ts.length) return setStatus("MP3 ファイルがありません");
  await invoke("append_to_playlist", { id: Number(view.slice(3)), trackIds: ts.map((t) => t.id) });
  await loadPlaylists();
  await loadTracks();
  if (queueKey === view) {
    queue = all.slice();
    sendNext();
  }
  setStatus(`${ts.length} 曲を追加しました`);
}

async function openDialog() {
  const r = await open({ multiple: true, filters: [{ name: "MP3", extensions: ["mp3"] }] });
  if (r?.length) await playFiles(r);
}

/** OS から渡されたファイル（起動時と、起動中に「このアプリで開く」をしたとき） */
async function takeOpened() {
  const paths = await invoke<string[]>("take_opened_files");
  if (paths.length) await playFiles(paths);
}

onFileDrop(listEl, (paths) => (isPl() ? appendFiles(paths) : playFiles(paths)).catch(fail));
onOtherDrop((paths) => playFiles(paths).catch(fail));
listen("open-files", () => takeOpened().catch(fail)).catch(fail);

// ---- プレイリストの表示・非表示（Winamp の PL ボタン）。隠すとウインドウをプレーヤー部分の高さに縮める ----
async function showPlaylist(show: boolean) {
  const win = getCurrentWindow();
  const w = window.innerWidth;
  if (!show && !document.body.classList.contains("pl-hidden")) store.set("plHeight", String(window.innerHeight));
  document.body.classList.toggle("pl-hidden", !show);
  $("pl-toggle").classList.toggle("on", show);
  store.set("pl", show ? "1" : "0");
  if (show) {
    await win.setMinSize(new LogicalSize(300, 320));
    await win.setSize(new LogicalSize(w, Math.max(320, Number(store.get("plHeight") ?? 560))));
  } else {
    const deck = document.querySelector<HTMLElement>(".deck")!;
    const bottom = Math.max(...[...deck.children].map((c) => c.getBoundingClientRect().bottom));
    const h = Math.ceil(bottom + parseFloat(getComputedStyle(deck).paddingBottom));
    await win.setMinSize(new LogicalSize(300, h));
    await win.setSize(new LogicalSize(w, h));
  }
}
const togglePlaylist = () => showPlaylist(document.body.classList.contains("pl-hidden"));

// ---- 再生（音は Rust 側のエンジン。ここでは曲の並びと次の曲を決める） ----
let shuffleNext: Track | null = null; // シャッフルで次に流す曲（先に決めてエンジンに先読みさせる）

function setCurrent(t: Track) {
  current = t;
  shuffleNext = null;
  renderNow();
  listEl.querySelector("li.active")?.scrollIntoView({ block: "nearest" });
}

/** 曲を読み込む。play が false なら一時停止のまま at の位置で待つ（続き再生・停止用） */
function load(t: Track, at = 0, play = false) {
  player.load(t, at, play).catch(fail);
  setCurrent(t);
  sendNext();
  saveResume();
}

const playTrack = (t: Track) => load(t, 0, true);

/** 今の曲が終わったら途切れずに続ける曲（リピート・シャッフルを反映） */
function peekNext(): Track | null {
  if (!current || !queue.length) return null;
  if (repeat === "one") return current;
  const cur = queue.findIndex((t) => t.id === current!.id);
  if (shuffle && queue.length > 1) {
    while (!shuffleNext || !queue.includes(shuffleNext) || shuffleNext === queue[cur]) {
      shuffleNext = queue[Math.floor(Math.random() * queue.length)];
    }
    return shuffleNext;
  }
  return queue[cur + 1] ?? (repeat === "all" ? queue[0] : null);
}

const sendNext = () => player.setNext(peekNext()).catch(fail);

/** 表示中のリストをキューにして i 番目から再生 */
function playFromList(i: number) {
  queue = isAlb() ? albums[i].tracks.slice() : tracks.slice();
  queueKey = isAlb() ? `album:${albums[i].dir}` : view;
  playTrack(isAlb() ? queue[0] : queue[i]);
}

function step(dir: 1 | -1) {
  if (!queue.length) return;
  const cur = current ? queue.findIndex((t) => t.id === current!.id) : -1;
  let n = cur + dir;
  if (shuffle && queue.length > 1) {
    n = dir === 1 && shuffleNext ? queue.indexOf(shuffleNext) : -1;
    while (n < 0 || n === cur) n = Math.floor(Math.random() * queue.length);
  } else if (n >= queue.length) {
    if (repeat !== "all") return stop();
    n = 0;
  } else if (n < 0) {
    n = repeat === "all" ? queue.length - 1 : 0;
  }
  playTrack(queue[n]);
}

/** 停止：今の曲の先頭に戻して一時停止 */
function stop() {
  if (current) load(current);
  renderNow();
}

function setPaused(p: boolean) {
  if (!current) return;
  player.setPaused(p).catch(fail);
  if (p) saveResume();
  renderNow();
}

function togglePlay() {
  if (current) setPaused(!player.paused);
  else if (tracks.length) playFromList(selected.size ? Math.min(...selected) : 0);
}

function prev() {
  if (player.pos > 3) player.seek(0).catch(fail); // 3秒以上再生していたら曲頭へ
  else step(-1);
}

const setVolume = (v: number) => {
  volume.value = String(Math.max(0, Math.min(100, v)));
  player.setVolume(Number(volume.value) / 100).catch(fail);
  store.set("volume", volume.value);
};

// ---- 続き再生：曲・位置・キューの元リストを保存し、起動時に一時停止状態で復元 ----
function saveResume() {
  if (current) store.set("resume", JSON.stringify({ id: current.id, pos: player.pos, key: queueKey }));
}

async function restoreResume() {
  let r: { id: number; pos: number; key: string };
  try { r = JSON.parse(store.get("resume") ?? ""); } catch { return; }
  const list: Track[] = await fetchList(r.key).catch(() => []); // プレイリスト削除済みなら空
  const t = list.find((x) => x.id === r.id);
  if (!t) return;
  queue = list;
  queueKey = r.key;
  load(t, r.pos);
  renderTime();
}

// ---- イベント ----
let lastSaved = 0;
let showRemain = store.get("remain") === "true";
const renderTime = () =>
  ($("time").textContent = showRemain && player.dur ? `-${fmt(player.dur - player.pos)}` : fmt(player.pos));
$("time").addEventListener("click", () => { showRemain = !showRemain; store.set("remain", String(showRemain)); renderTime(); });

player.listen({
  track(id, auto) {
    if (!auto) return renderNow(); // 自分で読み込んだ曲
    // 前の曲から途切れずに移った
    if (current) invoke("mark_played", { id: current.id }).catch(console.error);
    const t = queue.find((x) => x.id === id);
    if (t) setCurrent(t);
    sendNext();
    saveResume();
  },
  time() {
    renderTime();
    if (!seeking && player.dur) seek.value = String((player.pos / player.dur) * 1000);
    if (Math.abs(player.pos - lastSaved) >= 5) { lastSaved = player.pos; saveResume(); }
  },
  ended() {
    if (current) invoke("mark_played", { id: current.id }).catch(console.error);
    stop();
  },
  error(id, msg) {
    const t = queue.find((x) => x.id === id);
    setStatus(`再生できません: ${t?.path ?? id}（${msg}）`);
    if (id === current?.id) player.paused = true; // 今の曲が開けなかった
    if (!t || id === current?.id) return renderNow();
    // 次の曲が開けなかった：その次を渡す
    const i = queue.indexOf(t);
    const after = shuffle ? null : (queue[i + 1] ?? (repeat === "all" ? queue[0] : null));
    shuffleNext = null;
    player.setNext(shuffle ? peekNext() : after?.id === id ? null : after).catch(fail);
  },
  reset(id, pos) {
    if (current?.id === id) load(current, pos, !player.paused);
  },
  media(a) {
    if (a === "play" || a === "pause") setPaused(a === "pause");
    else if (a === "toggle") togglePlay();
    else if (a === "next") step(1);
    else if (a === "prev") prev();
    else if (a === "stop") stop();
  },
}).catch(fail);
window.addEventListener("beforeunload", saveResume);

seek.addEventListener("input", () => (seeking = true));
seek.addEventListener("change", () => {
  if (player.dur) player.seek((Number(seek.value) / 1000) * player.dur).catch(fail);
  seeking = false;
});
volume.addEventListener("input", () => setVolume(Number(volume.value)));

const on = (id: string, fn: () => unknown) =>
  $(id).addEventListener("click", () => Promise.resolve(fn()).catch(fail));
on("play", togglePlay);
on("stop", stop);
on("open-btn", openDialog);
on("pl-toggle", togglePlaylist);
on("settings-btn", openSettings);
on("prev", prev);
on("next", () => step(1));
on("shuffle", () => { shuffle = !shuffle; shuffleNext = null; store.set("shuffle", String(shuffle)); renderNow(); sendNext(); });
on("repeat", () => {
  repeat = repeat === "off" ? "all" : repeat === "all" ? "one" : "off";
  store.set("repeat", repeat);
  renderNow();
  sendNext();
});
on("add", addFolder);
on("rescan", () => scan("rescan_all"));
on("pl-new", newPlaylist);
on("alb-edit", editAlbum);
on("org-btn", () => openOrganizer(reloadAll, async (title) => !!(await ask({ title, ok: "実行" }))));
on("pl-add", addToPlaylist);
on("pl-remove", removeSelected);
on("pl-rename", renamePlaylist);
on("pl-delete", deletePlaylist);

source.addEventListener("change", () => switchView(source.value).catch(fail));

let searchTimer: number | undefined;
search.addEventListener("input", () => {
  clearTimeout(searchTimer);
  searchTimer = window.setTimeout(applyFilter, 150);
});

// 選択：クリック / Ctrl・⌘で追加 / Shiftで範囲
listEl.addEventListener("click", (e) => {
  const li = rowOf(e);
  if (!li) return;
  const i = Number(li.dataset.i);
  if (e.shiftKey && anchor >= 0) {
    selected = new Set();
    for (let k = Math.min(anchor, i); k <= Math.max(anchor, i); k++) selected.add(k);
  } else if (e.ctrlKey || e.metaKey) {
    selected.has(i) ? selected.delete(i) : selected.add(i);
    anchor = i;
  } else {
    selected = new Set([i]);
    anchor = i;
  }
  renderMarks();
});
listEl.addEventListener("dblclick", (e) => {
  const li = rowOf(e);
  if (li) playFromList(Number(li.dataset.i));
});

document.addEventListener("keydown", (e) => {
  if (document.querySelector("dialog[open]") || (e.target instanceof HTMLInputElement && e.target.type !== "range")) return;
  const key = e.key.toLowerCase();
  const plain = !e.ctrlKey && !e.metaKey && !e.altKey;
  if (e.code === "Space") { e.preventDefault(); togglePlay(); }
  // Winamp のキー：Z 前へ／X 再生／C 一時停止／V 停止／B 次へ／L 開く／Alt+E プレイリスト
  else if (plain && e.code === "KeyZ") prev();
  else if (plain && e.code === "KeyX") { if (!current) togglePlay(); else if (player.paused) setPaused(false); else player.seek(0).catch(fail); }
  else if (plain && e.code === "KeyC") { if (current) setPaused(!player.paused); }
  else if (plain && e.code === "KeyV") stop();
  else if (plain && e.code === "KeyB") step(1);
  else if (plain && e.code === "KeyL") openDialog().catch(fail);
  else if (e.altKey && e.code === "KeyE") { e.preventDefault(); togglePlaylist().catch(fail); }
  else if (key === "enter" && selected.size) playFromList(Math.min(...selected));
  else if ((key === "delete" || key === "backspace") && isPl()) { e.preventDefault(); removeSelected().catch(fail); }
  else if ((e.ctrlKey || e.metaKey) && key === "a") { e.preventDefault(); selected = new Set(Array.from({ length: rowCount() }, (_, i) => i)); renderMarks(); }
  else if (key === "arrowright") step(1);
  else if (key === "arrowleft") prev();
  else if (key === "arrowup") setVolume(+volume.value + 5);
  else if (key === "arrowdown") setVolume(+volume.value - 5);
});

// ---- 起動 ----
applyUi();
setVolume(Number(store.get("volume") ?? 80));
shuffle = store.get("shuffle") === "true";
repeat = (store.get("repeat") as Repeat) ?? "off";
view = store.get("view") ?? "lib";
(async () => {
  await loadCovers();
  await loadPlaylists(); // 消えたプレイリストならライブラリに戻る
  await loadTracks();
  await restoreResume();
  renderNow();
  if (store.get("pl") === "0") await showPlaylist(false);
  await takeOpened();
})().catch(fail);
