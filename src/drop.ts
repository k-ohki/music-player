// ファイルのドラッグ＆ドロップ（Finder／エクスプローラーから）。
// パスを受け取れるよう OS 側の仕組み（Tauri の drag-drop イベント）を使い、落とした位置の要素に渡す
import { getCurrentWebview } from "@tauri-apps/api/webview";

/** false を返すと受け取らず、ふつうのドロップ（onOtherDrop）に回す */
type Handler = (paths: string[]) => unknown;
const targets: { el: HTMLElement; fn: Handler }[] = [];
let other: Handler = () => {};
let hot: HTMLElement | null = null;

/** el の上に落とされたファイルを受け取る（内側に登録した要素が優先） */
export const onFileDrop = (el: HTMLElement, fn: Handler) => targets.push({ el, fn });
/** どの要素にも当たらなかったとき */
export const onOtherDrop = (fn: Handler) => (other = fn);

function targetAt(pos: { x: number; y: number }) {
  const node = document.elementFromPoint(pos.x / devicePixelRatio, pos.y / devicePixelRatio);
  const dlg = document.querySelector("dialog[open]");
  if (!node || (dlg && !dlg.contains(node))) return null; // ダイアログを開いている間は、その中だけ
  const hit = targets.filter((t) => t.el.isConnected && t.el.contains(node));
  return hit.find((t) => !hit.some((u) => u !== t && t.el.contains(u.el))) ?? (dlg ? null : { el: null, fn: other });
}

function mark(el: HTMLElement | null) {
  if (hot === el) return;
  hot?.classList.remove("drop-hot");
  hot = el;
  hot?.classList.add("drop-hot");
}

getCurrentWebview()
  .onDragDropEvent(({ payload: p }) => {
    if (p.type === "enter" || p.type === "over") mark(targetAt(p.position)?.el ?? null);
    else if (p.type === "drop") {
      mark(null);
      const t = targetAt(p.position);
      if (t && t.fn(p.paths) === false && t.el) other(p.paths);
    } else mark(null);
  })
  .catch(console.error);
