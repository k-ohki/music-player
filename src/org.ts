// AI 整理：自然言語のルール → 機械的なルール（保存可）→ プレビュー → AI 点検の提案を選ぶ → 実行（取り消し可）。
// 実行内容は必ずこの画面で確認してから。AI がファイルを直接書き換えることはない。
import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";

type Op = { op: "tags"; path: string; set: Record<string, string> } | { op: "rename"; from: string; to: string };
type Item = { op: Op; error: string | null; old: Record<string, string> | null };
type Proposal = { dir: string; reason: string; ops: Op[]; replace: [string, string][] };
type Usage = { input: number; output: number; cached: number };
type Rule = { name: string; prompt: string; json: string };
type Preview = { items: Item[]; albums: number; review_albums: number; review_cached: number; review_tokens: number };

const $ = <T extends HTMLElement = HTMLElement>(id: string) => document.getElementById(id) as T;
const dlg = $<HTMLDialogElement>("org");
const esc = (s: string) =>
  s.replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c]!);
const store = {
  get: (k: string) => { try { return localStorage.getItem(k); } catch { return null; } },
  set: (k: string, v: string) => { try { localStorage.setItem(k, v); } catch { /* noop */ } },
};
const LIMIT = () => Number(store.get("aiLimit") ?? 30); // 1 回の点検で送る最大アルバム数

let root = "";
let items: Item[] = [];
let proposals: Proposal[] = [];
let used: Usage = { input: 0, output: 0, cached: 0 };
let onDone: () => Promise<void> = async () => {};
let confirmFn: (msg: string) => Promise<boolean> = async () => true;

const msg = (t: string) => ($("org-msg").textContent = t);
const rel = (p: string) => (root && p.startsWith(root) ? p.slice(root.length + 1) || "." : p);
const rulesJson = () => JSON.parse($<HTMLTextAreaElement>("org-json").value || "{}");

export async function openOrganizer(done: () => Promise<void>, confirm: (msg: string) => Promise<boolean>) {
  onDone = done;
  confirmFn = confirm;
  root = store.get("orgRoot") ?? "";
  $("org-root").textContent = root || "（未選択）";
  await loadRules();
  showUsage();
  dlg.showModal();
}

async function loadRules(select?: string) {
  const rules = await invoke<Rule[]>("list_rules");
  const sel = $<HTMLSelectElement>("org-rules");
  sel.innerHTML = `<option value="">（新しいルール）</option>` +
    rules.map((r) => `<option value="${esc(r.name)}">${esc(r.name)}</option>`).join("");
  sel.onchange = () => {
    const r = rules.find((x) => x.name === sel.value);
    $<HTMLTextAreaElement>("org-text").value = r?.prompt ?? "";
    $<HTMLTextAreaElement>("org-json").value = r?.json ?? "";
    $<HTMLInputElement>("org-name").value = r?.name ?? "";
    clearPreview();
  };
  if (select !== undefined) sel.value = select;
}

function showUsage() {
  $("org-usage").textContent = used.input || used.output
    ? `この画面での使用量：入力 ${used.input} / 出力 ${used.output} トークン（キャッシュ読込 ${used.cached}）`
    : "";
}
const addUsage = (u: Usage) => { used = { input: used.input + u.input, output: used.output + u.output, cached: used.cached + u.cached }; showUsage(); };

function clearPreview() {
  items = [];
  proposals = [];
  $("org-list").innerHTML = "";
  $("org-summary").textContent = "";
  $<HTMLButtonElement>("org-review").disabled = true;
}

// ---- ルール ----
async function compile() {
  const text = $<HTMLTextAreaElement>("org-text").value.trim();
  if (!root || !text) return msg("ルートフォルダと整理ルールを入力してください");
  msg("AI がルールに変換中…");
  const r = await invoke<{ rules: unknown; usage: Usage }>("org_compile", { root, text });
  $<HTMLTextAreaElement>("org-json").value = JSON.stringify(r.rules, null, 2);
  addUsage(r.usage);
  msg("変換しました。内容を確認して「プレビュー」へ");
  clearPreview();
}

async function saveRule() {
  const name = $<HTMLInputElement>("org-name").value.trim();
  await invoke("save_rule", { name, prompt: $<HTMLTextAreaElement>("org-text").value, rules: rulesJson() });
  await loadRules(name);
  msg(`ルール「${name}」を保存しました`);
}

async function deleteRule() {
  const name = $<HTMLSelectElement>("org-rules").value;
  if (!name || !(await confirmFn(`ルール「${name}」を削除します`))) return;
  await invoke("delete_rule", { name });
  await loadRules("");
}

// ---- プレビュー・点検 ----
function opText(op: Op, old: Record<string, string> | null) {
  if (op.op === "rename") return `${esc(rel(op.from))} → <b>${esc(op.to.split(/[\\/]/).pop()!)}</b>`;
  const ch = Object.entries(op.set).map(([k, v]) => `${k}: ${esc(old?.[k] ?? "")} → <b>${esc(v) || "（空）"}</b>`);
  return `${esc(rel(op.path))}<br>${ch.join("、")}`;
}

function render() {
  const rows = items.map(
    (it, i) => `<tr class="${it.error ? "err" : ""}"><td><input type="checkbox" data-i="${i}" ${it.error ? "disabled" : "checked"}></td>
      <td>${it.op.op === "tags" ? "タグ" : "名前"}</td><td>${opText(it.op, it.old)}${it.error ? `<br>⚠ ${esc(it.error)}` : ""}</td></tr>`,
  );
  const ai = proposals.map(
    (p, i) => `<tr class="ai"><td><input type="checkbox" data-p="${i}" checked></td><td>AI</td>
      <td><b>${esc(rel(p.dir))}</b>：${esc(p.reason)}<br>${p.ops.map((o) => opText(o, null)).join("<br>")}
      ${p.replace.length ? `<br>辞書に追加：${p.replace.map(([a, b]) => `${esc(a)} → ${esc(b)}`).join("、")}` : ""}</td></tr>`,
  );
  $("org-list").innerHTML = [...ai, ...rows].slice(0, 1000).join("");
}

async function preview() {
  if (!root) return msg("ルートフォルダを選んでください");
  msg("プレビューを作成中…");
  const p = await invoke<Preview>("org_preview", { root, rules: rulesJson() });
  items = p.items;
  proposals = [];
  render();
  const errs = items.filter((i) => i.error).length;
  const todo = p.review_albums - p.review_cached;
  $("org-summary").textContent =
    `${p.albums} アルバム・変更 ${items.length - errs} 件${errs ? `（実行できない ${errs} 件）` : ""}。` +
    `AI 点検の対象 ${p.review_albums} アルバム（点検済み ${p.review_cached}、送信予定 ${Math.min(todo, LIMIT())}・約 ${p.review_tokens} トークン）`;
  $<HTMLButtonElement>("org-review").disabled = p.review_albums === 0;
  msg("");
}

async function review() {
  msg("AI が点検中…");
  const r = await invoke<{ proposals: Proposal[]; usage: Usage; sent: number }>("org_review", { root, rules: rulesJson(), limit: LIMIT() });
  proposals = r.proposals;
  addUsage(r.usage);
  render();
  msg(`点検しました（送信 ${r.sent} アルバム・提案 ${proposals.length} 件）。不要な提案はチェックを外してください`);
}

// ---- 実行 ----
async function run() {
  const checked = (attr: string) =>
    [...$("org-list").querySelectorAll<HTMLInputElement>(`input[data-${attr}]:checked`)].map((c) => Number(c.dataset[attr]));
  const picked = checked("p").map((i) => proposals[i]);
  const ops = [...checked("i").map((i) => items[i].op), ...picked.flatMap((p) => p.ops)];
  if (!ops.length) return msg("実行する変更がありません");
  const errs = (await invoke<(string | null)[]>("check_ops", { ops })).filter(Boolean);
  if (errs.length) return msg(`⚠ ${errs[0]}${errs.length > 1 ? ` ほか ${errs.length - 1} 件` : ""}`);
  if (!(await confirmFn(`${ops.length} 件の変更を実行します（「直前の変更を戻す」で取り消せます）`))) return;
  await invoke("apply_changes", { ops });
  // 採用した提案の辞書は、ルールに追加（保存は「保存」で）
  const dict = picked.flatMap((p) => p.replace);
  if (dict.length) {
    const r = rulesJson();
    r.replace = [...(r.replace ?? []), ...dict];
    $<HTMLTextAreaElement>("org-json").value = JSON.stringify(r, null, 2);
  }
  clearPreview();
  msg(`実行しました${dict.length ? `。辞書に ${dict.length} 件追加したので、ルールを保存すると次回から機械的に直せます` : ""}`);
  await onDone();
}

const on = (id: string, fn: () => Promise<unknown> | unknown) =>
  $(id).addEventListener("click", () => Promise.resolve(fn()).catch((e) => msg(`⚠ ${e}`)));
on("org-pick", async () => {
  const d = await open({ directory: true, multiple: false });
  if (typeof d !== "string") return;
  root = d;
  store.set("orgRoot", d);
  $("org-root").textContent = d;
  clearPreview();
});
on("org-compile", compile);
on("org-save", saveRule);
on("org-delete", deleteRule);
on("org-preview", preview);
on("org-review", review);
on("org-run", run);
on("org-undo", async () => {
  if (!(await confirmFn("直前に適用した変更を元に戻します"))) return;
  await invoke("undo_changes");
  msg("元に戻しました");
  await onDone();
});
on("org-close", () => dlg.close());
$("org-json").addEventListener("input", clearPreview);
