// アルバム編集：ジャケット（貼り付け・トリミング）、アルバム共通のタグ、曲ごとのタイトル・番号・ファイル名、フォルダ名。
// ジャケットはアプリのデータフォルダに保存し、音楽フォルダや mp3 には書き込まない。
import { invoke } from "@tauri-apps/api/core";
import { onFileDrop } from "./drop";

type FileTags = { path: string; tags: Record<string, string> };
type Op =
  | { op: "tags"; path: string; set: Record<string, string> }
  | { op: "rename"; from: string; to: string };

const $ = <T extends HTMLElement = HTMLElement>(id: string) => document.getElementById(id) as T;
const dlg = $<HTMLDialogElement>("album");
const ALBUM_FIELDS = ["album", "album_artist", "artist", "year", "genre"] as const;
const COVER_SIZE = 600;

export const dirOf = (p: string) => p.replace(/[\\/][^\\/]*$/, "");
const baseName = (p: string) => p.slice(dirOf(p).length + 1);
const sep = (p: string) => (p.includes("\\") ? "\\" : "/");
const esc = (s: string) =>
  s.replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c]!);

let dir = "";
let files: FileTags[] = [];
let extra: Record<string, string>[] = []; // JSON で指定された、フォームにない曲ごとの項目（artist など）
let onDone: () => Promise<void> = async () => {};
let confirmFn: (msg: string) => Promise<boolean> = async () => true;

/** アルバム編集を開く。done は保存後の再読み込み、confirm は確認ダイアログ */
export async function openAlbum(
  albumDir: string,
  coverUrl: string | undefined,
  done: () => Promise<void>,
  confirm: (msg: string) => Promise<boolean>,
) {
  dir = albumDir;
  onDone = done;
  confirmFn = confirm;
  files = await invoke<FileTags[]>("read_album", { dir });
  files.sort((a, b) => (+a.tags.track || 999) - (+b.tags.track || 999) || a.path.localeCompare(b.path));
  extra = files.map(() => ({}));
  showJson(false);

  $<HTMLInputElement>("al-folder").value = baseName(dir);
  for (const f of ALBUM_FIELDS) {
    const vals = new Set(files.map((x) => x.tags[f] ?? ""));
    const inp = $<HTMLInputElement>(`al-${f}`);
    inp.value = vals.size === 1 ? [...vals][0] : "";
    inp.placeholder = vals.size > 1 ? "（曲ごとに異なる）" : "";
    inp.dataset.orig = inp.value;
  }
  $("al-tracks").innerHTML = files
    .map(
      (x, i) => `<tr data-i="${i}">
        <td><input class="no" value="${esc(x.tags.track ?? "")}" inputmode="numeric"></td>
        <td><input class="ti" value="${esc(x.tags.title ?? "")}"></td>
        <td><input class="fn" value="${esc(baseName(x.path).replace(/\.mp3$/i, ""))}"></td></tr>`,
    )
    .join("");
  showCover(coverUrl);
  showCrop(false);
  $("al-msg").textContent = `${files.length} 曲`;
  dlg.showModal();
}

const rows = () => [...$("al-tracks").querySelectorAll("tr")] as HTMLTableRowElement[];
const cell = (tr: HTMLTableRowElement, cls: string) => tr.querySelector<HTMLInputElement>(`.${cls}`)!;

/** 入力内容と読み込み時の内容を比べて、変更操作の一覧を作る（タグ → ファイル名 → フォルダ名の順） */
function buildOps(): Op[] {
  const tagOps: Op[] = [], renames: Op[] = [];
  const common: Record<string, string> = {};
  for (const f of ALBUM_FIELDS) {
    const inp = $<HTMLInputElement>(`al-${f}`);
    if (inp.value.trim() !== inp.dataset.orig) common[f] = inp.value.trim();
  }
  rows().forEach((tr, i) => {
    const x = files[i];
    const set: Record<string, string> = { ...common };
    for (const [f, v] of Object.entries(extra[i])) if (v !== (x.tags[f] ?? "")) set[f] = v; // 曲ごとの指定が優先
    const no = cell(tr, "no").value.trim().replace(/^0+(?=\d)/, "");
    const ti = cell(tr, "ti").value.trim();
    if (no !== (x.tags.track ?? "")) set.track = no;
    if (ti !== (x.tags.title ?? "")) set.title = ti;
    if (Object.keys(set).length) tagOps.push({ op: "tags", path: x.path, set });
    const name = `${cell(tr, "fn").value.trim()}.mp3`;
    if (name !== baseName(x.path)) renames.push({ op: "rename", from: x.path, to: `${dir}${sep(dir)}${name}` });
  });
  const folder = $<HTMLInputElement>("al-folder").value.trim();
  if (folder !== baseName(dir)) renames.push({ op: "rename", from: dir, to: `${dirOf(dir)}${sep(dir)}${folder}` });
  return [...tagOps, ...renames];
}

async function apply() {
  const ops = buildOps();
  if (!ops.length) return dlg.close();
  const tags = ops.filter((o) => o.op === "tags").length;
  const ren = ops.filter((o) => o.op === "rename" && o.from !== dir).length;
  const fold = ops.some((o) => o.op === "rename" && o.from === dir);
  const msg = `タグ ${tags} 曲・ファイル名 ${ren} 件${fold ? "・フォルダ名" : ""}を変更します（「直前の変更を戻す」で取り消せます）`;
  if (!(await confirmFn(msg))) return;
  try {
    await invoke("apply_changes", { ops });
    dlg.close();
    await onDone();
  } catch (e) {
    $("al-msg").textContent = `⚠ ${e}`;
  }
}

// ---- JSON で編集（VS Code の設定と同じく、フォームと同じ内容を JSON でも読み書きできる） ----
const jsonBox = $<HTMLTextAreaElement>("al-json");
const PER_TRACK = ["artist", "album", "album_artist", "year", "genre"] as const;

/** 今のフォームの内容を JSON に。曲によって値が違う項目は、各曲の側に書く */
function toJson() {
  const mixed = ALBUM_FIELDS.filter((f) => {
    const inp = $<HTMLInputElement>(`al-${f}`);
    return inp.value === "" && inp.placeholder !== "";
  });
  const album: Record<string, unknown> = { folder: $<HTMLInputElement>("al-folder").value };
  for (const f of ALBUM_FIELDS) if (!mixed.includes(f)) album[f] = $<HTMLInputElement>(`al-${f}`).value;
  album.tracks = rows().map((tr, i) => {
    const t: Record<string, string | number> = { "#": i + 1, track: cell(tr, "no").value, title: cell(tr, "ti").value, file: cell(tr, "fn").value };
    for (const f of mixed) t[f] = extra[i][f] ?? files[i].tags[f] ?? "";
    // アルバム全体の値と違う、曲ごとの指定も書く
    for (const [f, v] of Object.entries(extra[i])) if (!(f in t) && v !== album[f]) t[f] = v;
    return t;
  });
  return album;
}

/** JSON をフォームに反映。曲は "#" で対応付け（なければ順番）。曲の追加・削除はできない */
function fromJson(text: string) {
  const a = text.indexOf("{"), b = text.lastIndexOf("}"); // AI の返答に説明文やコードブロックが付いていても読む
  const obj = JSON.parse(a >= 0 && b > a ? text.slice(a, b + 1) : text);
  const str = (v: unknown) => (v === null || v === undefined ? "" : String(v).trim());
  const tracks: Record<string, unknown>[] = Array.isArray(obj.tracks) ? obj.tracks : [];
  if (tracks.length !== files.length) throw new Error(`曲の数が合いません（JSON ${tracks.length} 曲／アルバム ${files.length} 曲）`);
  if ("folder" in obj) $<HTMLInputElement>("al-folder").value = str(obj.folder);
  for (const f of ALBUM_FIELDS) if (f in obj) $<HTMLInputElement>(`al-${f}`).value = str(obj[f]);
  const trs = rows();
  tracks.forEach((t, k) => {
    const i = Number(t["#"] ?? k + 1) - 1;
    if (!(i >= 0 && i < files.length)) throw new Error(`"#" が範囲外です: ${t["#"]}`);
    if ("track" in t) cell(trs[i], "no").value = str(t.track);
    if ("title" in t) cell(trs[i], "ti").value = str(t.title);
    if ("file" in t) cell(trs[i], "fn").value = str(t.file).replace(/\.mp3$/i, "");
    for (const f of PER_TRACK) if (f in t) extra[i][f] = str(t[f]);
  });
}

const AI_PROMPT = `以下は音楽アルバムの情報（JSON）です。依頼に従って修正し、同じ形式の JSON だけを返してください。
- キーの名前と "#" は変えない。曲の追加・削除はしない
- 曲によって違う値（artist など）は各曲の側に書いてよい。アルバム全体の値は上に書く
- file はファイル名（拡張子なし）。folder はフォルダ名。どちらも / \\ : * ? " < > | は使わない
- 年・曲番号は数字。わからない値は元のまま

依頼：（ここに依頼を書いてください）

`;

function showJson(on: boolean) {
  $("al-form").hidden = on;
  document.querySelector<HTMLElement>(".al-fields")!.hidden = on; // JSON 編集中はフォーム欄を隠す（二重編集を防ぐ）
  $("al-json-box").hidden = !on;
  $("al-json-toggle").textContent = on ? "フォームで編集" : "{ } JSON で編集";
  if (on) jsonBox.value = JSON.stringify(toJson(), null, 2);
}

async function copy(text: string, what: string) {
  try {
    await navigator.clipboard.writeText(text);
  } catch {
    // クリップボード API が使えない環境向け
    const t = document.createElement("textarea");
    t.value = text;
    document.body.append(t);
    t.select();
    document.execCommand("copy");
    t.remove();
  }
  $("al-msg").textContent = `${what}をコピーしました`;
}

$("al-json-toggle").addEventListener("click", () => showJson($("al-json-box").hidden));
$("al-json-copy").addEventListener("click", () => copy(jsonBox.value, "JSON "));
$("al-json-prompt").addEventListener("click", () => copy(`${AI_PROMPT}\`\`\`json\n${jsonBox.value}\n\`\`\`\n`, "AI 用の指示と JSON "));
$("al-json-apply").addEventListener("click", () => {
  try {
    fromJson(jsonBox.value);
    showJson(false);
    $("al-msg").textContent = "フォームに反映しました。内容を確認して「適用」してください";
  } catch (e) {
    $("al-msg").textContent = `⚠ ${e instanceof Error ? e.message : e}`;
  }
});

// ---- 一括操作 ----
const pad = (n: string) => n.padStart(Math.max(2, String(files.length).length), "0");
$("al-renumber").addEventListener("click", () => rows().forEach((tr, i) => (cell(tr, "no").value = String(i + 1))));
$("al-names").addEventListener("click", () =>
  rows().forEach((tr) => {
    const no = cell(tr, "no").value.trim(), ti = cell(tr, "ti").value.trim();
    if (ti) cell(tr, "fn").value = (no ? `${pad(no)} - ` : "") + ti.replace(/[<>:"/\\|?*]/g, "_");
  }),
);
$("al-apply").addEventListener("click", apply);
$("al-cancel").addEventListener("click", () => dlg.close());
$("al-undo").addEventListener("click", async () => {
  if (!(await confirmFn("直前に適用した変更（タグ・ファイル名・フォルダ名）を元に戻します"))) return;
  try {
    await invoke("undo_changes");
    dlg.close();
    await onDone();
  } catch (e) {
    $("al-msg").textContent = `⚠ ${e}`;
  }
});

// ---- ジャケット：貼り付け / ファイル / ドロップ → 正方形にトリミング → 保存 ----
const canvas = $<HTMLCanvasElement>("al-crop");
const zoom = $<HTMLInputElement>("al-zoom");
let img: HTMLImageElement | null = null;
let ox = 0, oy = 0; // 画像の表示位置（キャンバス座標）

function showCover(url?: string) {
  const el = $<HTMLImageElement>("al-cover");
  el.hidden = !url;
  if (url) el.src = url;
  $("al-cover-hint").hidden = !!url;
  $("al-cover-del").hidden = !url;
}

function showCrop(on: boolean) {
  $("al-crop-box").hidden = !on;
  $("al-crop-tools").hidden = !on;
  $("al-cover-box").hidden = on;
  $("al-cover-file").hidden = on;
  $("al-cover-del").hidden = on || $("al-cover").hidden;
}

const scale = () => {
  const base = Math.max(canvas.width / img!.width, canvas.height / img!.height); // 枠を埋める最小倍率
  return base * Number(zoom.value);
};

function draw() {
  if (!img) return;
  const s = scale(), w = img.width * s, h = img.height * s;
  ox = Math.min(0, Math.max(canvas.width - w, ox)); // 枠からはみ出さない範囲に制限
  oy = Math.min(0, Math.max(canvas.height - h, oy));
  const g = canvas.getContext("2d")!;
  g.clearRect(0, 0, canvas.width, canvas.height);
  g.drawImage(img, ox, oy, w, h);
}

async function loadImage(blob: Blob) {
  const url = URL.createObjectURL(blob);
  const im = new Image();
  im.onload = () => {
    img = im;
    zoom.value = "1";
    const s = scale();
    ox = (canvas.width - im.width * s) / 2;
    oy = (canvas.height - im.height * s) / 2;
    showCrop(true);
    draw();
  };
  im.src = url;
}

let drag: { x: number; y: number } | null = null;
canvas.addEventListener("pointerdown", (e) => { drag = { x: e.clientX, y: e.clientY }; canvas.setPointerCapture(e.pointerId); });
canvas.addEventListener("pointermove", (e) => {
  if (!drag) return;
  const k = canvas.width / canvas.clientWidth;
  ox += (e.clientX - drag.x) * k;
  oy += (e.clientY - drag.y) * k;
  drag = { x: e.clientX, y: e.clientY };
  draw();
});
canvas.addEventListener("pointerup", () => (drag = null));
zoom.addEventListener("input", () => {
  // 中心を保ったまま拡大縮小
  const before = scale(), c = canvas.width / 2;
  const ix = (c - ox) / before, iy = (c - oy) / before;
  const after = scale();
  ox = c - ix * after;
  oy = c - iy * after;
  draw();
});

$("al-crop-ok").addEventListener("click", async () => {
  const out = document.createElement("canvas");
  out.width = out.height = COVER_SIZE;
  const k = COVER_SIZE / canvas.width, s = scale() * k;
  out.getContext("2d")!.drawImage(img!, ox * k, oy * k, img!.width * s, img!.height * s);
  const blob = await new Promise<Blob>((r) => out.toBlob((b) => r(b!), "image/jpeg", 0.88));
  await invoke("set_cover", { dir, data: Array.from(new Uint8Array(await blob.arrayBuffer())) });
  showCover(URL.createObjectURL(blob));
  showCrop(false);
  await onDone();
});
$("al-crop-cancel").addEventListener("click", () => showCrop(false));
$("al-cover-del").addEventListener("click", async () => {
  await invoke("set_cover", { dir, data: null });
  showCover();
  await onDone();
});
const picker = $<HTMLInputElement>("al-file");
$("al-cover-file").addEventListener("click", () => picker.click());
picker.addEventListener("change", () => { if (picker.files?.[0]) loadImage(picker.files[0]); picker.value = ""; });

document.addEventListener("paste", (e) => {
  if (!dlg.open) return;
  const item = [...(e.clipboardData?.items ?? [])].find((i) => i.type.startsWith("image/"));
  const blob = item?.getAsFile();
  if (blob) { e.preventDefault(); loadImage(blob); }
});
const box = $("al-cover-box");
// Finder／エクスプローラーからのドロップ（パスで受け取り、Rust で読む）
onFileDrop(box, (paths) => {
  invoke<ArrayBuffer>("read_image_file", { path: paths[0] })
    .then((b) => loadImage(new Blob([b])))
    .catch((e) => ($("al-msg").textContent = String(e)));
});
