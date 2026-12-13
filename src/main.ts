import { invoke, convertFileSrc } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";

type Track = {
  id: number;
  path: string;
  title: string;
  artist: string | null;
  album: string | null;
  track_no: number | null;
  duration_ms: number;
  play_count: number;
};
type Playlist = { id: number; name: string; count: number; duration_ms: number };
type ScanResult = { added: number; updated: number; removed: number };
type Repeat = "off" | "all" | "one";
type View = { kind: "library" } | { kind: "playlist"; id: number };

const $ = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;
const audio = $<HTMLAudioElement>("audio");
const listEl = $<HTMLOListElement>("list");
const seek = $<HTMLInputElement>("seek");
const volume = $<HTMLInputElement>("volume");
const search = $<HTMLInputElement>("search");
const source = $<HTMLSelectElement>("source");

// ---- 状態 ----
let view: View = { kind: "library" };
let playlists: Playlist[] = [];
let plFull: Track[] = []; // プレイリスト表示中：検索で絞る前の全曲（保存対象）
let tracks: Track[] = []; // 画面に出している曲
let idxMap: number[] = []; // tracks[i] が plFull の何番目か
let selected = new Set<number>(); // tracks のインデックス
let anchor = -1;

let queue: Track[] = []; // 再生キュー（再生を始めたときの表示内容）
let queueKey = "";
let current: Track | null = null;
let shuffle = false;
let repeat: Repeat = "off";
let seeking = false;

const viewKey = (v: View = view) => (v.kind === "library" ? "lib" : `pl:${v.id}`);
const isPl = () => view.kind === "playlist";
const plId = () => (view.kind === "playlist" ? view.id : -1);

// ---- 設定の保存（失敗しても動くように） ----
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
    `<option value="lib">ライブラリ</option>` +
    playlists.map((p) => `<option value="pl:${p.id}">♫ ${esc(p.name)} (${p.count})</option>`).join("");
  source.value = viewKey();
  document.body.classList.toggle("in-playlist", isPl());
}

function renderList() {
  const drag = canReorder();
  listEl.innerHTML = tracks
    .map(
      (t, i) => `<li data-i="${i}" draggable="${drag}" class="${current?.id === t.id ? "active" : ""} ${selected.has(i) ? "sel" : ""}">
        <span class="t">${esc(label(t))}</span>
        <span class="d">${fmt(t.duration_ms / 1000)}</span></li>`,
    )
    .join("");
  const total = tracks.reduce((a, t) => a + t.duration_ms, 0) / 1000;
  setStatus(`${tracks.length} 曲・${fmt(total)}${selected.size ? `・${selected.size} 曲選択中` : ""}`);
}

function renderSelection() {
  [...listEl.children].forEach((li, i) => li.classList.toggle("sel", selected.has(i)));
  const total = tracks.reduce((a, t) => a + t.duration_ms, 0) / 1000;
  setStatus(`${tracks.length} 曲・${fmt(total)}${selected.size ? `・${selected.size} 曲選択中` : ""}`);
}

function renderNow() {
  $("now").textContent = current ? label(current) : "— no track —";
  $("play").textContent = audio.paused ? "▶" : "⏸";
  $("state").textContent = !current ? "STOP" : audio.paused ? "PAUSE" : "PLAY";
  $("shuffle").classList.toggle("on", shuffle);
  const r = $("repeat");
  r.classList.toggle("on", repeat !== "off");
  r.textContent = repeat === "one" ? "↻1" : "↻";
  [...listEl.children].forEach((li, i) => li.classList.toggle("active", tracks[i]?.id === current?.id));
}

// ---- データ ----
async function loadPlaylists() {
  playlists = await invoke<Playlist[]>("list_playlists");
  if (isPl() && !playlists.some((p) => p.id === plId())) view = { kind: "library" };
  renderSource();
}

async function loadTracks() {
  const q = search.value.trim().toLowerCase();
  if (view.kind === "library") {
    tracks = await invoke<Track[]>("list_tracks", { query: q || null });
    idxMap = [];
  } else {
    plFull = await invoke<Track[]>("playlist_tracks", { id: view.id });
    applyFilter(q);
  }
  selected.clear();
  anchor = -1;
  renderList();
}

function applyFilter(q: string) {
  idxMap = [];
  tracks = [];
  plFull.forEach((t, i) => {
    const hay = `${t.title} ${t.artist ?? ""} ${t.album ?? ""}`.toLowerCase();
    if (!q || hay.includes(q)) { tracks.push(t); idxMap.push(i); }
  });
}

async function switchView(v: View) {
  view = v;
  store.set("view", viewKey());
  search.value = "";
  renderSource();
  await loadTracks();
}

/** 編集したプレイリストを保存して再表示 */
async function savePlaylist(next: Track[]) {
  await invoke("set_playlist_tracks", { id: plId(), trackIds: next.map((t) => t.id) });
  plFull = next;
  applyFilter(search.value.trim().toLowerCase());
  if (queueKey === viewKey()) queue = plFull.slice();
  await loadPlaylists();
  renderList();
}

async function addFolder() {
  const dir = await open({ directory: true, multiple: false });
  if (typeof dir !== "string") return;
  setStatus("スキャン中…");
  const r = await invoke<ScanResult>("add_folder", { path: dir });
  await afterScan(r);
}

async function rescan() {
  setStatus("再スキャン中…");
  await afterScan(await invoke<ScanResult>("rescan_all"));
}

async function afterScan(r: ScanResult) {
  await loadPlaylists(); // 消えた曲はプレイリストからも外れる
  await loadTracks();
  setStatus(`追加 ${r.added} / 更新 ${r.updated} / 削除 ${r.removed}・全 ${tracks.length} 曲`);
}

// ---- ダイアログ（WKWebView では prompt() が使えないため自前） ----
type AskOpts = { title: string; input?: string; options?: { value: string; label: string }[]; ok?: string };
function ask(o: AskOpts): Promise<{ input: string; choice: string } | null> {
  const dlg = $<HTMLDialogElement>("dlg");
  const inp = $<HTMLInputElement>("dlg-input");
  const sel = $<HTMLSelectElement>("dlg-select");
  $("dlg-title").textContent = o.title;
  $("dlg-ok").textContent = o.ok ?? "OK";
  inp.hidden = o.input === undefined;
  inp.value = o.input ?? "";
  sel.hidden = !o.options;
  sel.innerHTML = (o.options ?? []).map((x) => `<option value="${esc(x.value)}">${esc(x.label)}</option>`).join("");
  // 「新規」を選んだときだけ名前欄を出す
  const syncNew = () => { if (o.options) inp.hidden = sel.value !== "new"; };
  sel.onchange = () => { syncNew(); if (!inp.hidden) inp.focus(); };
  syncNew();
  return new Promise((resolve) => {
    dlg.onclose = () =>
      resolve(dlg.returnValue === "ok" ? { input: inp.value.trim(), choice: sel.value } : null);
    dlg.returnValue = "";
    dlg.showModal();
    if (!inp.hidden) { inp.focus(); inp.select(); }
    else (sel.hidden ? $("dlg-ok") : sel).focus();
  });
}

const selectedTracks = () => [...selected].sort((a, b) => a - b).map((i) => tracks[i]);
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
  await switchView({ kind: "playlist", id });
}

async function addToPlaylist() {
  const picks = selectedTracks();
  if (!picks.length) return setStatus("追加する曲を選択してください（Ctrl/⌘・Shift で複数選択）");
  const r = await ask({
    title: `${picks.length} 曲を追加`,
    input: defaultName(),
    options: [
      ...playlists.map((p) => ({ value: String(p.id), label: `${p.name} (${p.count})` })),
      { value: "new", label: "＋ 新規プレイリスト…" },
    ],
    ok: "追加",
  });
  if (!r) return;
  const ids = picks.map((t) => t.id);
  if (r.choice === "new") {
    await invoke("create_playlist", { name: r.input, trackIds: ids });
    setStatus(`「${r.input}」を作成して ${ids.length} 曲追加しました`);
  } else {
    await invoke("append_to_playlist", { id: Number(r.choice), trackIds: ids });
    const name = playlists.find((p) => p.id === Number(r.choice))?.name;
    setStatus(`「${name}」に ${ids.length} 曲追加しました`);
  }
  await loadPlaylists();
}

async function removeSelected() {
  if (!isPl() || !selected.size) return;
  const drop = new Set([...selected].map((i) => idxMap[i]));
  await savePlaylist(plFull.filter((_, i) => !drop.has(i)));
  selected.clear();
  renderSelection();
}

async function renamePlaylist() {
  const p = playlists.find((x) => x.id === plId());
  if (!p) return;
  const r = await ask({ title: "名前を変更", input: p.name, ok: "変更" });
  if (!r || r.input === p.name) return;
  await invoke("rename_playlist", { id: p.id, name: r.input });
  await loadPlaylists();
}

async function deletePlaylist() {
  const p = playlists.find((x) => x.id === plId());
  if (!p) return;
  const r = await ask({ title: `「${p.name}」を削除しますか？（曲ファイルは消えません）`, ok: "削除" });
  if (!r) return;
  await invoke("delete_playlist", { id: p.id });
  await loadPlaylists();
  await switchView({ kind: "library" });
}

// ---- 並べ替え（ドラッグ＆ドロップ） ----
let dragIdx: number[] = [];
const clearDropMarks = () =>
  listEl.querySelectorAll(".drop-before,.drop-after").forEach((el) => el.classList.remove("drop-before", "drop-after"));

listEl.addEventListener("dragstart", (e) => {
  const li = (e.target as HTMLElement).closest("li");
  if (!li || !canReorder()) return e.preventDefault();
  const i = Number(li.dataset.i);
  dragIdx = selected.has(i) ? [...selected].sort((a, b) => a - b) : [i];
  e.dataTransfer!.effectAllowed = "move";
  e.dataTransfer!.setData("text/plain", ""); // Firefox 系対策
});
listEl.addEventListener("dragover", (e) => {
  if (!dragIdx.length) return;
  e.preventDefault();
  const li = (e.target as HTMLElement).closest("li");
  clearDropMarks();
  if (!li) return;
  const r = li.getBoundingClientRect();
  li.classList.add(e.clientY < r.top + r.height / 2 ? "drop-before" : "drop-after");
});
listEl.addEventListener("dragleave", (e) => { if (e.target === listEl) clearDropMarks(); });
listEl.addEventListener("dragend", () => { dragIdx = []; clearDropMarks(); });
listEl.addEventListener("drop", (e) => {
  e.preventDefault();
  const li = (e.target as HTMLElement).closest("li");
  const after = li?.classList.contains("drop-after");
  clearDropMarks();
  if (!dragIdx.length) return;
  let to = li ? Number(li.dataset.i) + (after ? 1 : 0) : tracks.length;
  const moving = dragIdx.map((i) => plFull[i]);
  const moveSet = new Set(dragIdx);
  to -= dragIdx.filter((i) => i < to).length; // 抜いた分だけ挿入位置を詰める
  const rest = plFull.filter((_, i) => !moveSet.has(i));
  rest.splice(to, 0, ...moving);
  dragIdx = [];
  selected = new Set(moving.map((_, k) => to + k));
  savePlaylist(rest).catch(fail);
});

// ---- 再生 ----
async function playTrack(t: Track) {
  current = t;
  audio.src = convertFileSrc(t.path);
  try {
    await audio.play();
  } catch (e) {
    setStatus(`再生できません: ${t.path}`);
    console.error(e);
  }
  updateMediaSession();
  renderNow();
  listEl.querySelector("li.active")?.scrollIntoView({ block: "nearest" });
}

/** 表示中のリストをキューにして i 番目から再生 */
function playFromList(i: number) {
  queue = tracks.slice();
  queueKey = viewKey();
  playTrack(queue[i]);
}

function step(dir: 1 | -1) {
  if (!queue.length) return;
  const cur = current ? queue.findIndex((t) => t.id === current!.id) : -1;
  if (shuffle && queue.length > 1) {
    let n: number;
    do n = Math.floor(Math.random() * queue.length); while (n === cur);
    return playTrack(queue[n]);
  }
  let n = cur + dir;
  if (n >= queue.length) { if (repeat === "all") n = 0; else return stop(); }
  if (n < 0) n = repeat === "all" ? queue.length - 1 : 0;
  playTrack(queue[n]);
}

function stop() {
  audio.pause();
  audio.currentTime = 0;
  renderNow();
}

function togglePlay() {
  if (!current) {
    if (tracks.length) playFromList(selected.size ? Math.min(...selected) : 0);
    return;
  }
  audio.paused ? audio.play() : audio.pause();
}

function prev() {
  // 3秒以上再生していたら曲頭へ
  if (audio.currentTime > 3) audio.currentTime = 0;
  else step(-1);
}

// ---- OS のメディアキー ----
function updateMediaSession() {
  if (!("mediaSession" in navigator) || !current) return;
  navigator.mediaSession.metadata = new MediaMetadata({
    title: current.title,
    artist: current.artist ?? "",
    album: current.album ?? "",
  });
}
if ("mediaSession" in navigator) {
  const ms = navigator.mediaSession;
  ms.setActionHandler("play", () => audio.play());
  ms.setActionHandler("pause", () => audio.pause());
  ms.setActionHandler("previoustrack", prev);
  ms.setActionHandler("nexttrack", () => step(1));
}

// ---- イベント ----
audio.addEventListener("timeupdate", () => {
  $("time").textContent = fmt(audio.currentTime);
  if (!seeking && audio.duration) seek.value = String((audio.currentTime / audio.duration) * 1000);
});
audio.addEventListener("play", renderNow);
audio.addEventListener("pause", renderNow);
audio.addEventListener("ended", () => {
  if (current) invoke("mark_played", { id: current.id }).catch(console.error);
  if (repeat === "one") { audio.currentTime = 0; audio.play(); }
  else step(1);
});
audio.addEventListener("error", () => current && setStatus(`読み込みエラー: ${current.path}`));

seek.addEventListener("input", () => (seeking = true));
seek.addEventListener("change", () => {
  if (audio.duration) audio.currentTime = (Number(seek.value) / 1000) * audio.duration;
  seeking = false;
});

volume.addEventListener("input", () => {
  audio.volume = Number(volume.value) / 100;
  store.set("volume", volume.value);
});

const on = (id: string, fn: () => unknown) =>
  $(id).addEventListener("click", () => Promise.resolve(fn()).catch(fail));
on("play", togglePlay);
on("prev", prev);
on("next", () => step(1));
on("shuffle", () => { shuffle = !shuffle; store.set("shuffle", String(shuffle)); renderNow(); });
on("repeat", () => {
  repeat = repeat === "off" ? "all" : repeat === "all" ? "one" : "off";
  store.set("repeat", repeat);
  renderNow();
});
on("add", addFolder);
on("rescan", rescan);
on("pl-new", newPlaylist);
on("pl-add", addToPlaylist);
on("pl-remove", removeSelected);
on("pl-rename", renamePlaylist);
on("pl-delete", deletePlaylist);

source.addEventListener("change", () => {
  const v = source.value;
  switchView(v === "lib" ? { kind: "library" } : { kind: "playlist", id: Number(v.slice(3)) }).catch(fail);
});

let searchTimer: number | undefined;
search.addEventListener("input", () => {
  clearTimeout(searchTimer);
  searchTimer = window.setTimeout(() => {
    if (isPl()) {
      applyFilter(search.value.trim().toLowerCase());
      selected.clear();
      renderList();
    } else loadTracks().catch(fail);
  }, 150);
});

// 選択：クリック / Ctrl・⌘で追加 / Shiftで範囲
listEl.addEventListener("click", (e) => {
  const li = (e.target as HTMLElement).closest("li");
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
  renderSelection();
});
listEl.addEventListener("dblclick", (e) => {
  const li = (e.target as HTMLElement).closest("li");
  if (li) playFromList(Number(li.dataset.i));
});

document.addEventListener("keydown", (e) => {
  if ($<HTMLDialogElement>("dlg").open) return;
  if (e.target instanceof HTMLInputElement && e.target.type !== "range") return;
  const mod = e.ctrlKey || e.metaKey;
  if (e.code === "Space") { e.preventDefault(); togglePlay(); }
  else if (e.key === "Enter" && selected.size) playFromList(Math.min(...selected));
  else if ((e.key === "Delete" || e.key === "Backspace") && isPl()) { e.preventDefault(); removeSelected().catch(fail); }
  else if (mod && e.key.toLowerCase() === "a") { e.preventDefault(); selected = new Set(tracks.map((_, i) => i)); renderSelection(); }
  else if (e.key === "ArrowRight") step(1);
  else if (e.key === "ArrowLeft") prev();
  else if (e.key === "ArrowUp") { volume.value = String(Math.min(100, +volume.value + 5)); volume.dispatchEvent(new Event("input")); }
  else if (e.key === "ArrowDown") { volume.value = String(Math.max(0, +volume.value - 5)); volume.dispatchEvent(new Event("input")); }
});

// ---- 起動 ----
volume.value = store.get("volume") ?? "80";
audio.volume = Number(volume.value) / 100;
shuffle = store.get("shuffle") === "true";
repeat = (store.get("repeat") as Repeat) ?? "off";
const saved = store.get("view");
if (saved?.startsWith("pl:")) view = { kind: "playlist", id: Number(saved.slice(3)) };
(async () => {
  await loadPlaylists(); // 消えたプレイリストならライブラリに戻る
  await loadTracks();
  renderNow();
})().catch(fail);
