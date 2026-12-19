// Diagnostics UI: debug / content / developer toggles, logs folder helpers, Export diagnostics dialog.
// Self-contained: builds its own DOM inside the Settings <details> so panel.html stays untouched.
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

type Info = { debug: boolean; content: boolean; dev: boolean; dir: string | null };
type Sizes = { metadata: number; content: number; dev: number };
const mb = (n: number) => (n < 1024 * 1024 ? `${Math.max(1, Math.round(n / 1024))} KB` : `${(n / 1048576).toFixed(1)} MB`);

const css = document.createElement("style");
css.textContent = `
#diag { margin-top: 6px; border-top: 1px solid #2a2f38; padding-top: 6px; }
#diag label { display: flex; gap: 6px; align-items: center; margin-top: 3px; }
#diag input[type=checkbox] { width: auto; }
#diag .note { color: #8a93a0; font-size: 11px; margin-left: 22px; }
#devbanner { display: none; background: #4a1c1c; border: 1px solid #e5604d; color: #ffd6d0; border-radius: 6px; padding: 4px 6px; font-size: 11px; }
#expdlg { display: none; position: fixed; inset: 0; background: rgba(0,0,0,.6); z-index: 9; align-items: center; justify-content: center; }
#expdlg .card { background: #1a1e25; border: 1px solid #2a2f38; border-radius: 8px; padding: 10px; width: 330px; }
#expdlg label { display: block; margin: 5px 0; }
#expdlg input[type=checkbox] { width: auto; margin-right: 6px; }
`;
document.head.append(css);

const diag = document.createElement("div");
diag.id = "diag";
diag.innerHTML = `
  <div style="color:#9aa3ad">Diagnostics</div>
  <label><input type="checkbox" id="dbg" /> Debug log (no content)</label>
  <label><input type="checkbox" id="dbgc" /> Include content</label>
  <div class="note">Includes transcripts, questions and answers. Stays on this PC, auto-deleted after 7 days.</div>
  <label><input type="checkbox" id="devm" /> Developer mode</label>
  <div class="note">Saves raw audio, frames, screen and file text and full requests locally, deleted after 3 days.</div>
  <div class="row" id="logbtns" style="margin-top:4px;display:none"><button class="b alt" id="openlogs">Open logs folder</button><button class="b alt" id="copypath">Copy log path</button></div>
  <div class="row" style="margin-top:4px"><button class="b alt" id="exportbtn">Export diagnostics...</button></div>
  <div id="diagmsg" class="note" style="margin-left:0"></div>`;
document.querySelector("details")?.append(diag);

const banner = document.createElement("div");
banner.id = "devbanner";
banner.textContent = "Developer logging on: raw audio, frames and text are saved locally, deleted after 3 days";
document.querySelector("header")?.after(banner);

const dlg = document.createElement("div");
dlg.id = "expdlg";
dlg.innerHTML = `<div class="card">
  <div style="font-weight:600;margin-bottom:4px">Export diagnostics</div>
  <label><input type="checkbox" checked disabled /> Metadata <span id="sz-m" style="color:#8a93a0"></span></label>
  <label><input type="checkbox" id="ex-c" /> Transcripts, questions and answers <span id="sz-c" style="color:#8a93a0"></span></label>
  <label><input type="checkbox" id="ex-d" /> Developer files (raw audio, images, screen/file text, full requests) <span id="sz-d" style="color:#8a93a0"></span></label>
  <input id="ex-dir" placeholder="Folder (empty = Desktop)" style="margin-top:4px" />
  <div class="note" style="margin-left:0;margin-top:4px">Sizes are before zip compression. The API key is never included.</div>
  <div id="ex-msg" style="margin-top:4px;word-break:break-all;font-size:11px"></div>
  <div class="row" style="margin-top:6px;justify-content:flex-end"><button class="b alt" id="ex-cancel">Close</button><button class="b" id="ex-go">Export</button></div>
</div>`;
document.body.append(dlg);

const $ = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;
let info: Info = { debug: false, content: false, dev: false, dir: null };

function show(i: Info, s?: { debug: boolean; debug_content: boolean; developer: boolean }) {
  info = i;
  if (s) {
    $<HTMLInputElement>("dbg").checked = s.debug;
    $<HTMLInputElement>("dbgc").checked = s.debug_content;
    $<HTMLInputElement>("devm").checked = s.developer;
  }
  $<HTMLInputElement>("dbgc").disabled = !$<HTMLInputElement>("dbg").checked;
  $("logbtns").style.display = i.debug ? "flex" : "none";
  banner.style.display = i.dev ? "block" : "none";
}
async function refresh() {
  const [i, s] = await Promise.all([invoke<Info>("diag_info"), invoke<{ settings: { debug: boolean; debug_content: boolean; developer: boolean } }>("get_state")]);
  show(i, s.settings);
}
async function set(key: string, value: boolean) {
  try {
    await invoke("set_setting", { key, value });
  } catch (e) {
    $("diagmsg").textContent = String(e);
  }
  await refresh();
}
$("dbg").addEventListener("change", (e) => set("debug", (e.target as HTMLInputElement).checked));
$("dbgc").addEventListener("change", (e) => set("debug_content", (e.target as HTMLInputElement).checked));
$("devm").addEventListener("change", (e) => set("developer", (e.target as HTMLInputElement).checked));
$("openlogs").addEventListener("click", () => invoke("open_logs_folder").catch((e) => ($("diagmsg").textContent = String(e))));
$("copypath").addEventListener("click", async () => {
  await navigator.clipboard.writeText(info.dir ?? "");
  $("diagmsg").textContent = info.dir ? `Copied: ${info.dir}` : "No log path";
});

async function openExport() {
  $("ex-msg").textContent = "";
  const s = await invoke<Sizes>("diag_sizes");
  $("sz-m").textContent = `(${mb(s.metadata)})`;
  $("sz-c").textContent = `(+${mb(s.content)})`;
  $("sz-d").textContent = `(+${mb(s.dev)})`;
  dlg.style.display = "flex";
}
$("exportbtn").addEventListener("click", openExport);
$("ex-cancel").addEventListener("click", () => (dlg.style.display = "none"));
$("ex-go").addEventListener("click", async () => {
  const go = $<HTMLButtonElement>("ex-go");
  go.disabled = true;
  $("ex-msg").textContent = "Writing zip...";
  try {
    const p = await invoke<string>("export_diagnostics", { content: $<HTMLInputElement>("ex-c").checked, dev: $<HTMLInputElement>("ex-d").checked, dir: $<HTMLInputElement>("ex-dir").value || null });
    $("ex-msg").textContent = `Saved: ${p}`;
  } catch (e) {
    $("ex-msg").textContent = `Failed: ${e}`;
  }
  go.disabled = false;
});
listen("open-export", openExport);
invoke<boolean>("take_open_export").then((b) => { if (b) openExport(); });
listen("state", () => invoke<Info>("diag_info").then((i) => show(i)));
refresh();
