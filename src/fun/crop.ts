// 盤面画像の切り抜き：円形のプレビューで位置と大きさを決め、1024px の正方形 WebP にする
const SIZE = 1024;

const dlg = document.createElement("dialog");
dlg.className = "fun-crop";
dlg.innerHTML = `<p>盤面画像 <small></small></p>
  <div class="fun-crop-box"><canvas width="300" height="300" title="ドラッグで位置を調整"></canvas></div>
  <label>拡大 <input type="range" min="1" max="4" step="0.01" value="1"></label>
  <div class="fun-crop-btns"><button data-r="cancel">やめる</button><button data-r="ok" class="primary">切り抜いて保存</button></div>`;
document.body.append(dlg);
const canvas = dlg.querySelector("canvas")!;
const zoom = dlg.querySelector<HTMLInputElement>("input")!;
let img: ImageBitmap | null = null;
let ox = 0, oy = 0;

const scale = () => Math.max(canvas.width / img!.width, canvas.height / img!.height) * Number(zoom.value);

function draw() {
  const s = scale(), w = img!.width * s, h = img!.height * s;
  ox = Math.min(0, Math.max(canvas.width - w, ox));
  oy = Math.min(0, Math.max(canvas.height - h, oy));
  const g = canvas.getContext("2d")!;
  g.clearRect(0, 0, canvas.width, canvas.height);
  g.drawImage(img!, ox, oy, w, h);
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
  const before = scale(), c = canvas.width / 2;
  const ix = (c - ox) / before, iy = (c - oy) / before;
  const after = scale();
  ox = c - ix * after;
  oy = c - iy * after;
  draw();
});

/** 切り抜いた画像を返す。やめたら null */
export async function cropper(blob: Blob, album: string): Promise<Blob | null> {
  img = await createImageBitmap(blob);
  zoom.value = "1";
  const s = scale();
  ox = (canvas.width - img.width * s) / 2;
  oy = (canvas.height - img.height * s) / 2;
  dlg.querySelector("small")!.textContent = album;
  draw();
  dlg.showModal();
  const ok = await new Promise<boolean>((done) => {
    dlg.onclick = (e) => {
      const r = (e.target as HTMLElement).dataset.r;
      if (r) { dlg.close(); done(r === "ok"); }
    };
    dlg.oncancel = () => done(false);
  });
  if (!ok) return null;
  const out = new OffscreenCanvas(SIZE, SIZE);
  const k = SIZE / canvas.width, sc = scale() * k;
  out.getContext("2d")!.drawImage(img, ox * k, oy * k, img.width * sc, img.height * sc);
  return out.convertToBlob({ type: "image/webp", quality: 0.9 });
}
