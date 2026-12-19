// Memory UI: toggle, retention days, stored-session list with per-session delete, "Forget everything".
// Self-contained: builds its own DOM inside the Settings <details>.
import { invoke } from "@tauri-apps/api/core";

type Sess = { id: number; started: number; title: string; people: string };
type Info = { count: number; sessions: Sess[] };

const css = document.createElement("style");
css.textContent = `
#mem { margin-top: 6px; border-top: 1px solid #2a2f38; padding-top: 6px; }
#mem label { display: flex; gap: 6px; align-items: center; margin-top: 3px; }
#mem input[type=checkbox] { width: auto; }
#memlist { max-height: 110px; overflow: auto; margin-top: 4px; font-size: 11px; }
#memlist .it { display: flex; gap: 6px; align-items: center; padding: 2px 0; border-bottom: 1px solid #20252d; }
#memlist .it span.t { flex: 1; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
#memlist .it span.d { color: #8a93a0; white-space: nowrap; }
#memlist .it button { background: none; border: 0; color: #e5604d; cursor: pointer; padding: 0 4px; }
`;
document.head.append(css);

const box = document.createElement("div");
box.id = "mem";
box.innerHTML = `
  <div style="color:#9aa3ad">Memory <span id="memcount" style="color:#8a93a0"></span></div>
  <label><input type="checkbox" id="memon" /> Remember session summaries</label>
  <div class="row" style="margin-top:3px;align-items:center"><label style="font-size:12px;color:#8a93a0;display:block">Keep for <input id="memdays" type="number" min="1" max="3650" step="1" style="width:64px" /> days</label></div>
  <div id="memlist"></div>
  <div class="row" style="margin-top:4px"><button class="b alt" id="memforget">Forget everything</button></div>
  <div id="memmsg" style="color:#8a93a0;font-size:11px"></div>`;
document.querySelector("details")?.append(box);

const $ = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;
const when = (s: number) => new Date(s * 1000).toLocaleString([], { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" });

async function refresh() {
  const i = await invoke<Info>("memory_info");
  $("memcount").textContent = `(${i.count} stored)`;
  const list = $("memlist");
  list.replaceChildren();
  for (const s of i.sessions) {
    const row = document.createElement("div");
    row.className = "it";
    const t = document.createElement("span");
    t.className = "t";
    t.textContent = s.title || "(untitled)";
    t.title = s.people;
    const d = document.createElement("span");
    d.className = "d";
    d.textContent = when(s.started);
    const x = document.createElement("button");
    x.textContent = "x";
    x.title = "Delete this session";
    x.addEventListener("click", async () => {
      await invoke("memory_delete", { id: s.id }).catch((e) => ($("memmsg").textContent = String(e)));
      refresh();
    });
    row.append(t, d, x);
    list.append(row);
  }
}

invoke<{ settings: { memory: boolean; memory_days: number } }>("get_state").then((s) => {
  $<HTMLInputElement>("memon").checked = s.settings.memory;
  $<HTMLInputElement>("memdays").value = String(s.settings.memory_days);
});
$("memon").addEventListener("change", (e) => invoke("set_setting", { key: "memory", value: (e.target as HTMLInputElement).checked }).catch((err) => alert(String(err))));
$("memdays").addEventListener("change", (e) => invoke("set_setting", { key: "memory_days", value: Number((e.target as HTMLInputElement).value) }).catch((err) => alert(String(err))));
$("memforget").addEventListener("click", async () => {
  if (!confirm("Forget everything Adsum remembers from past sessions? This cannot be undone.")) return;
  await invoke("memory_forget_all").catch((e) => ($("memmsg").textContent = String(e)));
  $("memmsg").textContent = "All memory deleted.";
  refresh();
});
document.querySelector("details")?.addEventListener("toggle", () => refresh());
refresh();
