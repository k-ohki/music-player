// 遊び要素（play ブランチ）：回るレコード盤と小さなレベルメーター。main.ts からは import 1 行だけ
// 描画は GPU（WebGL2）。CPU はアニメーションの数値計算と、左右 2 つの音量の受け渡しだけ
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { dirOf } from "../album";
import { onFileDrop } from "../drop";
import { Renderer } from "./gl";
import { cropper } from "./crop";
import "./fun.css";

type Opts = { open: boolean; mode: number; rpm: number; fps: number };
const SPEEDS = [8, 16, 33.3];
const store = {
  get(): Opts {
    const d = { open: true, mode: 0, rpm: 8, fps: 30 };
    try { return { ...d, ...JSON.parse(localStorage.getItem("fun") ?? "{}") }; } catch { return d; }
  },
  set(o: Opts) { try { localStorage.setItem("fun", JSON.stringify(o)); } catch { /* noop */ } },
};
const opts = store.get();

// ---- 画面 ----
const panel = document.createElement("section");
panel.className = "fun";
panel.tabIndex = -1; // クリックでフォーカスし、貼り付けを受け取る
panel.title = "盤面画像：マウスを乗せて ⌘/Ctrl+V で貼り付け、またはドロップ";
panel.innerHTML = `<canvas></canvas>
  <div class="fun-ctl">
    <button data-a="mode" title="盤の種類（ピクチャーディスク／デザイン盤）">盤</button>
    <button data-a="speed" title="回る速さ">速</button>
    <button data-a="img" title="このアルバムの盤面画像を選ぶ（盤に画像を貼り付け・ドロップでも可）">盤面…</button>
    <button data-a="del" title="このアルバムの盤面画像を削除（ジャケットから作る盤面に戻す）" hidden>削除</button>
  </div><input type="file" accept="image/*" hidden>`;
document.querySelector(".lcd")!.after(panel);
const canvas = panel.querySelector("canvas")!;
const file = panel.querySelector<HTMLInputElement>("input[type=file]")!;
const del = panel.querySelector<HTMLButtonElement>("[data-a=del]")!;

const toggle = document.createElement("button");
toggle.className = "toggle";
toggle.title = "レコード盤を表示";
toggle.textContent = "◉";
document.getElementById("settings-btn")!.before(toggle);

let renderer: Renderer | null = null;
try {
  renderer = new Renderer(canvas);
} catch (e) {
  console.warn(e); // WebGL2 が使えない環境では何も出さない
  panel.remove();
  toggle.remove();
}
if (renderer) start(renderer);

function start(gl: Renderer) {

  // ---- 状態 ----
  let playing = false;
  let ang = 0, spin = 0;
  const raw = new Float32Array(2), level = new Float32Array(2), peak = new Float32Array(2), hold = new Float32Array(2);
  let colors = { lo: [0, 1, 0], hi: [1, 1, 0], off: [0.1, 0.1, 0.1] };

  function readColors() {
    const cs = getComputedStyle(document.body);
    const rgb = (v: string) => {
      const m = cs.getPropertyValue(v).trim().match(/^#(..)(..)(..)$/);
      return m ? m.slice(1).map((h) => parseInt(h, 16) / 255) : [0.5, 0.5, 0.5];
    };
    const lo = rgb("--lcd"), hi = rgb("--accent"), bg = rgb("--lcd-bg");
    colors = { lo, hi, off: bg.map((b, i) => b + (lo[i] - b) * 0.12) };
  }

  // ---- 画像（IPC でバイト列を受け取る：同じオリジンなので WebGL で使える） ----
  const bitmap = (b: Blob) => createImageBitmap(b).catch(() => null);
  const fromPath = async (p: string) => bitmap(new Blob([await invoke<ArrayBuffer>("fun_image", { path: p })]));

  let coverDir = "";
  async function showCover(path: string) {
    const dir = dirOf(path);
    if (dir === coverDir) return;
    coverDir = dir;
    const list = await invoke<[string, string][]>("list_covers");
    const p = list.find(([d]) => d === dir)?.[1];
    const img = p ? await fromPath(p).catch(() => null) : null;
    if (dir !== coverDir) return;
    gl.setImage("cover", img);
    await loadDisc();
  }

  /** アルバムの盤面画像。なければジャケットから作る（シェーダー側） */
  async function loadDisc() {
    const dir = coverDir;
    const p = dir ? await invoke<string | null>("fun_disc", { dir }) : null;
    const img = p ? await fromPath(p).catch(() => null) : null;
    if (dir !== coverDir) return;
    gl.setImage("disc", img);
    del.hidden = !img;
    wake();
  }

  /** 画像を円形のプレビューで切り抜き、今のアルバムの盤面として保存 */
  async function setDisc(blob: Blob) {
    const dir = coverDir;
    if (!dir) return;
    const out = await cropper(blob, dir.split(/[\\/]/).pop() ?? "");
    if (!out) return;
    await invoke("fun_set_disc", { dir, data: [...new Uint8Array(await out.arrayBuffer())] });
    opts.mode = 1;
    store.set(opts);
    await loadDisc();
  }

  // ---- アニメーション：必要なときだけ回す ----
  let raf = 0, last = 0;
  const visible = () => opts.open && !document.hidden;

  function wake() {
    if (!raf && visible()) { last = performance.now(); raf = requestAnimationFrame(frame); }
  }

  function frame(now: number) {
    raf = 0;
    const dt = Math.min(0.1, (now - last) / 1000);
    // fps の上限：早すぎるフレームは描かずに待つ
    if (dt < 1 / opts.fps - 0.004) { raf = requestAnimationFrame(frame); return; }
    last = now;
    // 再生・一時停止でふわっと加速・減速
    spin += ((playing ? 1 : 0) - spin) * (1 - Math.exp(-dt / 0.7));
    ang -= spin * (opts.rpm / 60) * Math.PI * 2 * dt;
    ang %= Math.PI * 2;
    let busy = spin > 0.002 || playing;
    for (let i = 0; i < 2; i++) {
      // 上がるのは速く、下がるのはゆっくり
      level[i] = raw[i] > level[i] ? level[i] + (raw[i] - level[i]) * Math.min(1, dt * 30) : Math.max(raw[i], level[i] - dt * 0.8);
      if (level[i] >= peak[i]) { peak[i] = level[i]; hold[i] = 0.7; }
      else if ((hold[i] -= dt) < 0) peak[i] = Math.max(level[i], peak[i] - dt * 0.4);
      busy ||= peak[i] > 0.001;
    }
    gl.draw({ ang, mode: opts.mode, level, peak, colors });
    if (busy && visible()) raf = requestAnimationFrame(frame);
  }

  function apply() {
    panel.hidden = !opts.open;
    toggle.classList.toggle("on", opts.open);
    store.set(opts);
    invoke("fun_level", { on: visible() }).catch(console.error);
    if (visible()) { readColors(); wake(); }
  }

  // ---- イベント ----
  type Ev = { kind: string; item?: { path: string }; playing?: boolean };
  listen<Ev>("player", ({ payload: e }) => {
    if (e.kind === "track" && e.item) showCover(e.item.path).catch(console.error);
    else if (e.kind === "pos" && e.playing !== undefined && e.playing !== playing) { playing = e.playing; wake(); }
    else if (e.kind === "ended") { playing = false; wake(); }
  });
  listen<number[]>("fun-level", ({ payload }) => {
    payload.forEach((v, i) => (raw[i] = v / 255));
    wake();
  });

  toggle.addEventListener("click", () => { opts.open = !opts.open; apply(); });
  panel.querySelector(".fun-ctl")!.addEventListener("click", (e) => {
    const a = (e.target as HTMLElement).dataset.a;
    if (a === "mode") opts.mode = 1 - opts.mode;
    else if (a === "speed") opts.rpm = SPEEDS[(SPEEDS.indexOf(opts.rpm) + 1) % SPEEDS.length];
    else if (a === "img") return file.click();
    else if (a === "del") invoke("fun_set_disc", { dir: coverDir, data: null }).then(loadDisc).catch(console.error);
    store.set(opts);
    wake();
  });
  file.addEventListener("change", () => {
    if (file.files?.[0]) setDisc(file.files[0]).catch(console.error);
    file.value = "";
  });
  // 貼り付け：盤にマウスを乗せているか、クリックしてフォーカスしているとき（他のダイアログが開いていないとき）
  document.addEventListener("paste", (e) => {
    if (panel.hidden || document.querySelector("dialog[open]")) return;
    if (!panel.matches(":hover") && !panel.contains(document.activeElement)) return;
    const blob = [...(e.clipboardData?.items ?? [])].find((i) => i.type.startsWith("image/"))?.getAsFile();
    if (blob) { e.preventDefault(); setDisc(blob).catch(console.error); }
  });
  // Finder／エクスプローラーからのドロップ：画像なら盤面に。それ以外（音楽ファイル）はふつうのドロップとして再生
  onFileDrop(panel, (paths) => {
    if (!/\.(png|jpe?g|webp|gif|bmp)$/i.test(paths[0])) return false;
    invoke<ArrayBuffer>("read_image_file", { path: paths[0] }).then((b) => setDisc(new Blob([b]))).catch(console.error);
  });
  document.addEventListener("visibilitychange", apply);
  // 配色の切り替え（data-theme）に合わせる
  new MutationObserver(() => { readColors(); wake(); }).observe(document.body, { attributes: true, attributeFilter: ["data-theme"] });
  new ResizeObserver(() => wake()).observe(canvas);

  apply();
}
