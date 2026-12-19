// Source hints: a line at the top of the panel ("Teams call detected - turn on ...?") and the Settings controls.
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

type Hint = { source: string; senses: string[]; text: string } | null;
type Mode = "off" | "hint" | "auto";

const bar = document.createElement("div");
bar.style.cssText = "display:none;align-items:center;gap:6px;background:#2a2417;border:1px solid #6b5a2e;border-radius:6px;padding:5px 6px;color:#f0d9a8";
const txt = document.createElement("span");
txt.style.flex = "1";
const mk = (label: string, alt: boolean) => {
  const b = document.createElement("button");
  b.className = alt ? "b alt" : "b";
  b.textContent = label;
  b.style.padding = "3px 8px";
  return b;
};
const on = mk("Turn on", false);
const later = mk("Not now", true);
bar.append(txt, on, later);
document.querySelector("header")?.after(bar);

function show(h: Hint) {
  bar.style.display = h ? "flex" : "none";
  txt.textContent = h ? h.text : "";
}
on.addEventListener("click", async () => {
  bar.style.display = "none";
  try {
    await invoke("hint_accept");
  } catch (e) {
    const a = document.getElementById("answer");
    if (a) a.textContent = `Could not turn on: ${e}`;
  }
});
later.addEventListener("click", () => {
  bar.style.display = "none";
  invoke("hint_snooze");
});
listen<Hint>("hint", (e) => show(e.payload));
invoke<Hint>("get_hint").then(show);

// settings
const details = document.querySelector("details");
const box = document.createElement("div");
box.style.cssText = "margin-top:6px;padding-top:4px;border-top:1px solid #2a2f38";
const sel = (id: string, label: string) =>
  `<div class="row" style="margin-top:4px;align-items:center;justify-content:space-between"><span>${label}</span><select id="${id}" style="background:#1d222a;color:inherit;border:1px solid #2a2f38;border-radius:6px;padding:3px"><option value="off">Off</option><option value="hint">Hint</option><option value="auto">Auto (turn on and off)</option></select></div>`;
box.innerHTML =
  `<label class="row" style="align-items:center"><input type="checkbox" id="hints" style="width:auto" /> Source hints (notice meetings and playing audio)</label>` +
  sel("hint_meeting", "Meeting detected") +
  sel("hint_audio", "Audio playing");
details?.append(box);
const el = (id: string) => document.getElementById(id) as HTMLInputElement & HTMLSelectElement;
invoke<{ settings: { hints: boolean; hint_meeting: Mode; hint_audio: Mode } }>("get_state").then((s) => {
  el("hints").checked = s.settings.hints;
  el("hint_meeting").value = s.settings.hint_meeting;
  el("hint_audio").value = s.settings.hint_audio;
});
el("hints").addEventListener("change", () => invoke("set_setting", { key: "hints", value: el("hints").checked }));
for (const k of ["hint_meeting", "hint_audio"]) el(k).addEventListener("change", () => invoke("set_setting", { key: k, value: el(k).value }));
