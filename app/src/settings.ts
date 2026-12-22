// Settings window: one scrolling page with a section nav. Every control saves on change (set_setting & co.).
// Created on demand by panel.rs and destroyed on close, so it costs nothing while closed.
import "./devmock";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { I, MARK } from "./icons";
import { esc } from "./md";
import { applyLook } from "./look";

type Usage = { today: number; month: number; budget: number; pct: number; exhausted?: boolean };
type S = {
  tier: string; recheck: boolean; user_name: string; assistant_name: string; glossary: string; budget_usd: number; block_list: string;
  debug: boolean; debug_content: boolean; developer: boolean; hints: boolean; hint_meeting: string; hint_audio: string; memory: boolean; memory_days: number;
  orb_opacity: number; captions: boolean; surface_free: boolean; orb_idle: string; glass: string; quick_actions: string[];
  font_ui: string; font_answer: string; font_code: string; font_caption: string; text_scale: number; accent: string;
};
type State = { settings: S; key: boolean; usage: Usage; stt: string; installed: string[]; tier: string | null; meeting: { cfg: { glow: string; log: boolean } } };
type HkRow = { id: string; label: string; default: string; value: string; registered: boolean };

const $ = <T extends HTMLElement = HTMLElement>(id: string) => document.getElementById(id) as T;
const err = (e: unknown) => String((e as { message?: string })?.message ?? e);
let st: State;

const SECTIONS: [string, string, string, string][] = [
  ["assistant", "Assistant", I.sparkle, "Names help speech recognition and make answers personal."],
  ["speech", "Speech", I.wave, "Local speech-to-text: nothing you say leaves this PC for transcription."],
  ["shortcuts", "Shortcuts", I.bolt, "Global shortcuts work from any app. Click a shortcut, then press the new keys."],
  ["orb", "Orb & surface", I.screen, "How the floating orb and the ask surface look and behave."],
  ["look", "Fonts & colour", I.compose, "Fonts by role, text size and the UI accent. Brand colours (the orb and logo) never change."],
  ["budget", "Budget & usage", I.chat, "Asks stop once this month's spend reaches the budget."],
  ["privacy", "Privacy", I.key, "Apps and windows Adsum never reads, whatever senses are on."],
  ["auto", "Auto mode", I.bolt, "Auto stops audio it started once it stops being worth it; what it may start is set under Source hints. It never touches the camera, and never stops a sense you pinned."],
  ["hints", "Source hints", I.info, "Notice meetings and playing audio, and offer the matching senses."],
  ["memory", "Memory", I.memory, "Summaries of past sessions and your chats, kept on this PC only."],
  ["debug", "Diagnostics", I.gear, "Logs for troubleshooting. All off by default; everything stays on this PC."],
  ["key", "API key", I.key, "Adsum answers with Claude using your Anthropic API key."],
];

$("nmark").innerHTML = MARK;
$("navlist").innerHTML = SECTIONS.map(([id, t, ic]) => `<a data-id="${id}" href="#${id}">${ic}<span>${t}</span></a>`).join("");
$("navlist").addEventListener("click", (e) => {
  const a = (e.target as HTMLElement).closest<HTMLAnchorElement>("a");
  if (!a) return;
  e.preventDefault();
  go(a.dataset.id!);
});
function go(id: string) {
  document.getElementById(`s-${id}`)?.scrollIntoView({ behavior: "smooth", block: "start" });
  mark(id);
}
function mark(id: string) {
  document.querySelectorAll("#navlist a").forEach((a) => a.classList.toggle("on", (a as HTMLElement).dataset.id === id));
}

// ------------------------------------------------------------------ building blocks
const set = (key: string, value: unknown) => invoke("set_setting", { key, value });
function row(label: string, sub: string, ctrl: string, cls = "") {
  return `<div class="row ${cls}"><div class="lab"><b>${label}</b>${sub ? `<small>${sub}</small>` : ""}</div>${ctrl}</div>`;
}
const sw = (id: string) => `<label class="sw"><input type="checkbox" id="${id}" /><i></i></label>`;
function section(id: string, body: string) {
  const s = SECTIONS.find((x) => x[0] === id)!;
  return `<section id="s-${id}"><h2>${s[2]}${s[1]}</h2><p class="lead">${s[3]}</p>${body}</section>`;
}
function bindSwitch(id: string, key: string, after?: () => void) {
  $<HTMLInputElement>(id).addEventListener("change", async (e) => {
    const el = e.target as HTMLInputElement;
    try {
      await set(key, el.checked);
      after?.();
    } catch (x) {
      el.checked = !el.checked;
      alertMsg(id, err(x));
    }
  });
}
function bindText(id: string, key: string, after?: (v: string) => void) {
  $<HTMLInputElement>(id).addEventListener("change", async (e) => {
    const v = (e.target as HTMLInputElement).value;
    try {
      await set(key, v);
      flash(id);
      after?.(v);
    } catch (x) {
      alertMsg(id, err(x));
    }
  });
}
function flash(id: string) {
  const el = $(id);
  el.style.boxShadow = "inset 0 0 0 1.5px var(--teal)";
  setTimeout(() => (el.style.boxShadow = ""), 700);
}
/** A message right under the row holding control `id`; "ok" ones fade by themselves. */
function alertMsg(id: string, m: string, kind: "err" | "ok" = "err") {
  clearMsg(id);
  const at = $(id).closest<HTMLElement>(".row");
  if (!at) return;
  const el = document.createElement("div");
  el.className = `msg ${kind} inline`;
  el.dataset.for = id;
  el.setAttribute("role", kind === "err" ? "alert" : "status");
  el.textContent = m;
  at.after(el);
  if (kind === "ok") setTimeout(() => el.remove(), 2500);
}
function clearMsg(id: string) {
  if (id) document.querySelectorAll(`.msg[data-for="${id}"]`).forEach((e) => e.remove());
}
/** Multi-line boxes also save while typing, so closing the window loses nothing. */
function bindArea(id: string, key: string, value: (v: string) => unknown = (v) => v, savedNote: (v: string) => string = () => "Saved") {
  let t = 0;
  let dirty = false;
  const save = async () => {
    clearTimeout(t);
    if (!dirty) return;
    dirty = false;
    const v = $<HTMLTextAreaElement>(id).value;
    try {
      await set(key, value(v));
      alertMsg(id, savedNote(v), "ok");
    } catch (x) {
      dirty = true;
      alertMsg(id, err(x));
    }
  };
  const el = $(id);
  el.addEventListener("input", () => {
    dirty = true;
    clearMsg(id);
    clearTimeout(t);
    t = window.setTimeout(save, 700);
  });
  el.addEventListener("blur", save);
}

// ------------------------------------------------------------------ page
$("main").innerHTML = [
  section(
    "assistant",
    `<div id="offer"></div><div class="grp">
      ${row("Your name", "Speech recognition often mishears names; this one it gets right.", `<input id="uname" class="w200" placeholder="Your name" />`)}
      ${row("Assistant name", "What it calls itself. After a rename you can switch to a matching summon shortcut.", `<input id="aname" class="w200" placeholder="Adsum" />`)}
      ${row("Start with Windows", "Launches Adsum quietly when you sign in (just the orb). If you move the program file, it updates the entry the next time it runs.", sw("startwin"))}
      ${row("Quick actions", "One per line. Alt+1 to Alt+6 run them from the surface; they also show as chips in a new chat.", "", "col")}
      <div class="row" style="border-top:0;padding-top:0"><textarea id="qa" rows="5" spellcheck="true"></textarea></div>
    </div>`,
  ),
  section(
    "speech",
    `<div class="grp">
      ${row("Speech model", `<span id="sttline"></span>`, `<select id="tier" class="w200"><option value="auto">Auto (adapts to noise)</option><option value="tiny">Tiny (fastest)</option><option value="base">Base (noisy rooms)</option><option value="parakeet">Parakeet (most accurate)</option></select>`)}
      ${row("Accurate re-check when I ask", "Re-transcribes the last 30 seconds with the best model before answering. A little slower.", sw("recheck"))}
      ${row("Names and terms", "People, products and jargon it may mishear, comma or line separated.", "", "col")}
      <div class="row" style="border-top:0;padding-top:0"><textarea id="gloss" rows="3" placeholder="Priya, Daniel, Kubernetes, OKR…"></textarea></div>
      ${row("Teams speaker detection", "Reads who is speaking from the Teams video glow when no other cue is available.", `<select id="glow" class="w120"><option value="auto">Auto</option><option value="on">On</option><option value="off">Off</option></select>`)}
      ${row("Meeting cue log", "Diagnostics: log speaker cues to a local file.", sw("mlog"))}
    </div>`,
  ),
  section("shortcuts", `<div class="grp" id="hklist"></div><div class="msg" id="hkmsg"></div>`),
  section(
    "orb",
    `<div class="grp">
      ${row("Orb opacity", "How solid the orb is at rest (100% is fully opaque). It turns fully solid on hover, drag and while answering.", `<div class="slider"><span class="orbprev" id="orbprev"></span><input type="range" id="opacity" min="50" max="100" step="1" /><span class="val" id="opv"></span></div>`)}
      ${row("When idle", "Dock: after a few quiet seconds near a screen edge it tucks in, leaving a slim sliver; hover it or press the summon shortcut to bring it back. It never docks while a sense is on.", `<select id="orbidle" class="w200"><option value="dock">Dock to the screen edge</option><option value="stay">Stay where it is</option><option value="hidden">Hidden (shortcut and tray only)</option></select>`)}
      ${row("Surface glass", "Tinted is the lightest. Frosted uses Windows' blur behind the surface, which can stutter while dragging on some PCs. Solid reduces transparency.", `<select id="glass" class="w200"><option value="tint">Tinted glass</option><option value="frost">Frosted (Windows blur)</option><option value="solid">Solid (reduce transparency)</option></select>`)}
      ${row("Instant first open", "Keeps the ask surface loaded in the background so it opens instantly, even the first time. Uses about 200 MB of memory while idle; turn off to free it (the first open then takes a second or two).", sw("instant"))}
      ${row("Live captions beside the orb", "While audio is on and the surface is closed, the latest lines float next to the orb, then fade.", sw("captions"))}
      ${row("Surface position", `<span id="posline"></span>`, `<button class="btn ghost" id="reattach">Re-attach to orb</button>`)}
    </div>`,
  ),
  section(
    "look",
    `<div class="grp">
      ${fontRow("font_ui", "Interface", "Bar, chips, menus and Settings.", "Ask Adsum anything · Screen · Transcript")}
      ${fontRow("font_answer", "Answers", "The text you read in answers.", "You agreed to ship the redesign on Friday.")}
      ${fontRow("font_code", "Code", "Code blocks and file excerpts.", "SELECT day, COUNT(*) FROM events;")}
      ${fontRow("font_caption", "Captions", "The live transcript strip.", "Priya: Okay, so it ships behind a flag.")}
      ${row("Text size", "Answers, captions and the ask box.", `<div class="slider"><input type="range" id="tscale" min="90" max="130" step="5" /><span class="val" id="tsv"></span></div>`)}
      ${row("UI accent", "Focus rings, selected chips, links and the send button. Text on it switches between ink and white for contrast.", `<div class="btns" id="accents"></div>`)}
    </div><datalist id="fontlist"></datalist>`,
  ),
  section(
    "budget",
    `<div class="grp">
      <div class="row col"><div class="stats"><div><b id="u-today">$0.00</b><small>Today</small></div><div><b id="u-month">$0.00</b><small>This month</small></div><div><b id="u-pct">0%</b><small>Of budget</small></div></div><div class="meter" id="u-meter"><i></i></div></div>
      ${row("Monthly budget (USD)", "Between $1 and $10,000.", `<input id="budget" type="number" min="1" max="10000" step="1" class="w120" />`)}
    </div>`,
  ),
  section(
    "privacy",
    `<div class="grp">
      ${row("Block list", "One app or window-title pattern per line; # starts a comment. Matching windows are never read or captured.", "", "col")}
      <div class="row" style="border-top:0;padding-top:0"><textarea id="blocklist" rows="7" spellcheck="false"></textarea></div>
    </div>
    <div class="grp">
      <div class="row"><div class="lab"><b>Wipe all Adsum data</b><small>Removes everything Adsum stored on this PC and quits. Unused speech models and old caches already clean themselves up.</small></div><button class="btn danger" id="wipe">Wipe all data...</button></div>
      <div class="row col" id="wipebox" hidden><div class="lab"><b>This permanently removes:</b></div><ul id="wipelist" style="margin:6px 0 10px 18px;padding:0"></ul><div class="btns"><button class="btn danger" id="wipego">Wipe and quit</button><button class="btn ghost" id="wipeno">Cancel</button></div><div class="msg" id="wipemsg"></div></div>
    </div>`,
  ),
  section(
    "auto",
    `<div class="grp">
      ${row("Auto mode", "Shown on the orb with a small teal badge; hover the orb to see why and to stop or pin a sense.", sw("ap_on"))}
      <div class="row" id="ap_why" hidden><div class="lab"><small>Auto has nothing to start yet: under Source hints, set Meeting detected or Audio playing to "automatically".</small></div><button class="btn ghost" id="ap_fix">Source hints</button></div>
      ${row("How eager", "Gentle keeps senses on longer; strict stops them as soon as they stop paying off.", `<select id="ap_level" class="w200"><option value="gentle">Gentle</option><option value="balanced">Balanced</option><option value="strict">Strict</option></select>`)}
      ${row("Smart content check", "Looks at what a sense is picking up (music, silence, an idle screen) to decide if it is worth keeping. Free checks only, unless it saves more than it costs.", sw("ap_smart"))}
    </div>`,
  ),
  section(
    "hints",
    `<div class="grp">
      ${row("Source hints", "Only app and device metadata is checked, never content.", sw("hints"))}
      ${row("Meeting detected", "Teams, Zoom, Meet and similar.", `<select id="hint_meeting" class="w200"><option value="off">Off</option><option value="hint">Offer to turn on audio</option><option value="auto">Turn audio on and off automatically</option></select>`)}
      ${row("Audio playing", "Video or audio playing in another app.", `<select id="hint_audio" class="w200"><option value="off">Off</option><option value="hint">Offer system audio</option><option value="auto">Turn system audio on and off automatically</option></select>`)}
    </div>`,
  ),
  section(
    "memory",
    `<div class="grp">
      ${row("Remember sessions and chats", "Stores a summary per session (never raw transcript) and your chats, so you can ask about earlier days and reopen past chats.", sw("memon"))}
      ${row("Keep for", "Older sessions and chats are deleted automatically.", `<div class="slider"><input id="memdays" type="number" min="1" max="3650" class="w90" /><span>days</span></div>`)}
    </div>
    <div class="grp"><div class="row"><div class="lab"><b>Stored sessions</b><small id="memcount"></small></div><button class="btn danger" id="memforget">Forget everything</button></div><div class="list" id="memlist"></div></div>`,
  ),
  section(
    "debug",
    `<div class="banner" id="devbanner">Developer logging is on: raw audio, frames and text are saved locally and deleted after 3 days.</div>
    <div class="grp">
      ${row("Debug log", "Metadata only: timings, sizes, errors. No content.", sw("dbg"))}
      ${row("Include content", "Adds transcripts, questions and answers. Auto-deleted after 7 days.", sw("dbgc"))}
      ${row("Developer mode", "Saves raw audio, frames, screen and file text and full requests. Deleted after 3 days.", sw("devm"))}
      <div class="row"><div class="lab"><b>Logs</b><small id="logpath">Turn on the debug log to write logs.</small></div><div class="btns"><button class="btn ghost" id="openlogs">Open folder</button><button class="btn ghost" id="copypath">Copy path</button></div></div>    </div>
    <div class="grp" id="export">
      <div class="row col"><div class="lab"><b>Export diagnostics</b><small>A zip for a bug report. The API key is never included. Sizes are before compression.</small></div>
        <label class="chk"><input type="checkbox" checked disabled /> <span>Metadata <span class="msg" id="sz-m"></span></span></label>
        <label class="chk"><input type="checkbox" id="ex-c" /> <span>Transcripts, questions and answers <span class="msg" id="sz-c"></span></span></label>
        <label class="chk"><input type="checkbox" id="ex-d" /> <span>Developer files: raw audio, images, screen and file text, full requests <span class="msg" id="sz-d"></span></span></label>
        <div class="btns"><input id="ex-dir" placeholder="Folder (empty = Desktop)" style="flex:1" /><button class="btn" id="ex-go">Export</button></div>
        <div class="msg" id="ex-msg"></div>
      </div>
    </div>
    <div class="grp"><div class="row"><div class="lab"><b>Peek at the screen sense</b><small>Shows what the screen sense would capture right now (the screen sense must be on).</small></div><button class="btn ghost" id="peek">Peek</button></div><div class="row" id="peekrow" hidden><div class="box" id="peekout" style="flex:1"></div></div></div>`,
  ),
  section(
    "key",
    `<div class="grp">
      ${row("Status", `<span id="keystat"></span>`, "")}
      <div class="row"><input id="key" type="password" placeholder="sk-ant-…" style="flex:1" autocomplete="off" spellcheck="false" /><button class="btn" id="savekey">Save key</button></div>    </div>`,
  ),
].join("");

function fontRow(id: string, label: string, sub: string, sample: string) {
  return `<div class="row col"><div style="display:flex;gap:16px;align-items:center"><div class="lab"><b>${label}</b><small>${sub}</small></div><input id="${id}" class="w200" list="fontlist" spellcheck="false" /><button class="reset" data-reset="${id}" title="Reset to the default">${I.back}</button></div><div class="fprev" id="${id}-prev">${esc(sample)}</div><div class="msg" id="${id}-msg"></div></div>`;
}

// scroll spy
const spy = new IntersectionObserver(
  (es) => {
    const vis = es.filter((e) => e.isIntersecting).sort((a, b) => a.boundingClientRect.top - b.boundingClientRect.top)[0];
    if (vis) mark(vis.target.id.slice(2));
  },
  { root: $("main"), rootMargin: "0px 0px -65% 0px" },
);
document.querySelectorAll("section").forEach((s) => spy.observe(s));

// ------------------------------------------------------------------ load + bind
async function load() {
  st = await invoke<State>("get_state");
  const s = st.settings;
  $("nname").textContent = s.assistant_name || "Adsum";
  document.title = `${s.assistant_name || "Adsum"} Settings`;
  $<HTMLInputElement>("uname").value = s.user_name;
  $<HTMLInputElement>("aname").value = s.assistant_name;
  $<HTMLSelectElement>("tier").value = s.tier;
  $<HTMLInputElement>("recheck").checked = s.recheck;
  $<HTMLTextAreaElement>("gloss").value = s.glossary;
  $<HTMLSelectElement>("glow").value = st.meeting?.cfg?.glow ?? "auto";
  $<HTMLInputElement>("mlog").checked = !!st.meeting?.cfg?.log;
  sttLine(st);
  setOpacity(s.orb_opacity ?? 90, false);
  $<HTMLInputElement>("captions").checked = s.captions !== false;
  $<HTMLInputElement>("instant").checked = (s as unknown as { instant_open?: boolean }).instant_open !== false;
  $<HTMLSelectElement>("orbidle").value = s.orb_idle || "dock";
  $<HTMLSelectElement>("glass").value = s.glass || "tint";
  $<HTMLTextAreaElement>("qa").value = (s.quick_actions || []).join("\n");
  posLine(s.surface_free);
  $<HTMLInputElement>("budget").value = String(s.budget_usd);
  showUsage(st.usage);
  $<HTMLTextAreaElement>("blocklist").value = s.block_list;
  $<HTMLInputElement>("hints").checked = s.hints;
  $<HTMLSelectElement>("hint_meeting").value = s.hint_meeting;
  $<HTMLSelectElement>("hint_audio").value = s.hint_audio;
  $<HTMLInputElement>("startwin").checked = !!(s as any).start_with_windows;
  $<HTMLInputElement>("memon").checked = s.memory;
  $<HTMLInputElement>("memdays").value = String(s.memory_days);
  $<HTMLInputElement>("dbg").checked = s.debug;
  $<HTMLInputElement>("dbgc").checked = s.debug_content;
  $<HTMLInputElement>("devm").checked = s.developer;
  $<HTMLInputElement>("dbgc").disabled = !s.debug;
  keyStat(st.key);
  const sa = s as unknown as Record<string, unknown>;
  $<HTMLInputElement>("ap_on").checked = sa.autopilot !== false && sa.autopilot !== undefined ? !!sa.autopilot : false;
  $<HTMLSelectElement>("ap_level").value = typeof sa.autopilot_level === "string" ? (sa.autopilot_level as string) : "balanced";
  $<HTMLInputElement>("ap_smart").checked = sa.autopilot_smart !== false;
  if (sa.autopilot === undefined) alertMsg("ap_on", "Auto mode arrives with the next core update; these controls are ready for it.");
  autoWhy();
  applyLook(s);
  for (const k of FONT_KEYS) $<HTMLInputElement>(k).value = (s as any)[k] || "";
  fontPreviews();
  setScale(s.text_scale || 100);
  accentButtons(s.accent || "");
  $("nfoot").innerHTML = `Summon from anywhere with <span class="kbdk" id="summonkey">Ctrl+Alt+A</span>. Esc closes the surface; / shows commands.`;
  diagInfo();
  buildHotkeys();
  memList();
}
function sttLine(s: State) {
  const inst = s.installed ?? [];
  const el = $("sttline");
  el.innerHTML = `${esc(s.stt)}${s.tier ? ` · using <b>${esc(s.tier)}</b>` : ""}${inst.length ? ` · installed: ${inst.map(esc).join(", ")}` : ""}`;
  el.style.color = /failed|no models/i.test(s.stt) ? "var(--err-text)" : "";
}
/** Say why auto mode would do nothing. */
function autoWhy() {
  const on = (id: string) => $<HTMLInputElement>(id).checked;
  const auto = (id: string) => $<HTMLSelectElement>(id).value === "auto";
  $("ap_why").hidden = !on("ap_on") || (on("hints") && (auto("hint_meeting") || auto("hint_audio")));
}
function keyStat(ok: boolean) {
  $("keystat").innerHTML = ok ? `<span class="status-dot ok"></span>Saved in Windows Credential Manager` : `<span class="status-dot bad"></span>Not set: asks will not work until you add one`;
}
function posLine(free: boolean) {
  $("posline").textContent = free ? "You placed the surface; it stays there on each monitor." : "Follows the orb. Drag the surface anywhere to place it.";
  $<HTMLButtonElement>("reattach").disabled = !free;
}

bindSwitch("startwin", "start_with_windows");
$("wipe").addEventListener("click", async () => {
  const p = await invoke<{ items: string[]; dry_run: boolean }>("wipe_preview").catch(() => ({ items: [] as string[], dry_run: false }));
  $("wipelist").innerHTML = p.items.map((i) => `<li>${esc(i)}</li>`).join("");
  $("wipebox").hidden = false;
});
$("wipeno").addEventListener("click", () => ($("wipebox").hidden = true));
$("wipego").addEventListener("click", async () => {
  $("wipemsg").textContent = "";
  try {
    await invoke("wipe_all_data");
    $("wipemsg").textContent = "Wiping. Adsum is closing.";
  } catch (e) {
    $("wipemsg").textContent = err(e);
  }
});

bindText("uname", "user_name");
bindText("aname", "assistant_name", async (v) => {
  $("nname").textContent = v || "Adsum";
  const sug = await invoke<string | null>("suggest_hotkey_for_name", { name: v }).catch(() => null);
  const box = $("offer");
  if (!sug) return void (box.innerHTML = "");
  box.innerHTML = `<div class="offer"><span class="t">Change the summon shortcut to <span class="kbdk">${esc(sug)}</span> to match the new name?</span><button class="btn" id="of-yes">Change</button><button class="btn ghost" id="of-no">Keep current</button></div>`;
  $("of-yes").addEventListener("click", async () => {
    try {
      const v2 = await invoke<string>("set_hotkey", { id: "main", value: sug });
      box.innerHTML = `<div class="offer"><span class="t">Summon is now <span class="kbdk">${esc(v2)}</span>.</span></div>`;
      buildHotkeys();
      setTimeout(() => (box.innerHTML = ""), 3000);
    } catch (e) {
      box.innerHTML = `<div class="offer"><span class="t">${esc(sug)}: ${esc(err(e))}</span></div>`;
    }
  });
  $("of-no").addEventListener("click", () => (box.innerHTML = ""));
});
$("tier").addEventListener("change", (e) => set("tier", (e.target as HTMLSelectElement).value).catch((x) => alertMsg("tier", err(x))));
bindSwitch("recheck", "recheck");
bindArea("gloss", "glossary");
// changing a control again drops its old error; capture phase, so it runs before the control saves
$("main").addEventListener("change", (e) => clearMsg((e.target as HTMLElement).id), true);
$("main").addEventListener("change", autoWhy);
$("ap_fix").addEventListener("click", () => go("hints"));
$("glow").addEventListener("change", (e) => invoke("set_meeting_setting", { key: "glow", value: (e.target as HTMLSelectElement).value }).catch((x) => alertMsg("glow", err(x))));
$("mlog").addEventListener("change", (e) => invoke("set_meeting_setting", { key: "log", value: (e.target as HTMLInputElement).checked }).catch((x) => alertMsg("mlog", err(x))));

// orb opacity: live preview, saved (and applied to the orb) while dragging, throttled
let opT = 0;
function setOpacity(v: number, save: boolean) {
  const r = $<HTMLInputElement>("opacity");
  r.value = String(v);
  r.style.setProperty("--p", `${((v - 50) / 50) * 100}%`);
  $("opv").textContent = `${v}%`;
  $("orbprev").style.opacity = String(v / 100);
  if (save) {
    clearTimeout(opT);
    opT = window.setTimeout(() => set("orb_opacity", v).catch((x) => alertMsg("opacity", err(x))), 60);
  }
}
$("opacity").addEventListener("input", (e) => setOpacity(Number((e.target as HTMLInputElement).value), true));
bindSwitch("captions", "captions");
bindSwitch("instant", "instant_open");
for (const [id, key] of [["orbidle", "orb_idle"], ["glass", "glass"]] as const) $(id).addEventListener("change", (e) => set(key, (e.target as HTMLSelectElement).value).then(() => flash(id)).catch((x) => alertMsg(id, err(x))));
const qaLines = (v: string) => v.split("\n").map((x) => x.trim()).filter(Boolean);
bindArea("qa", "quick_actions", qaLines, (v) => (qaLines(v).length > 6 ? "Saved. Only the first 6 lines are used." : "Saved"));
$("reattach").addEventListener("click", async () => {
  await invoke("surface_reattach");
  posLine(false);
});

function showUsage(u: Usage) {
  if (!u) return;
  $("u-today").textContent = `$${u.today.toFixed(2)}`;
  $("u-month").textContent = `$${u.month.toFixed(2)}`;
  $("u-pct").textContent = `${u.pct.toFixed(0)}%`;
  const m = $("u-meter");
  (m.firstElementChild as HTMLElement).style.width = `${Math.min(100, u.pct)}%`;
  m.classList.toggle("warn", u.pct >= 80 && !u.exhausted);
  m.classList.toggle("over", !!u.exhausted);
}
$("budget").addEventListener("change", async (e) => {
  try {
    await set("budget_usd", Number((e.target as HTMLInputElement).value));
    flash("budget");
    const s = await invoke<State>("get_state");
    showUsage(s.usage);
  } catch (x) {
    alertMsg("budget", err(x));
  }
});
bindArea("blocklist", "block_list");
bindSwitch("hints", "hints");
bindSwitch("ap_on", "autopilot");
bindSwitch("ap_smart", "autopilot_smart");
$("ap_level").addEventListener("change", (e) => set("autopilot_level", (e.target as HTMLSelectElement).value).then(() => flash("ap_level")).catch((x) => alertMsg("ap_level", err(x))));
for (const k of ["hint_meeting", "hint_audio"]) $(k).addEventListener("change", (e) => set(k, (e.target as HTMLSelectElement).value).catch((x) => alertMsg(k, err(x))));

// memory
bindSwitch("memon", "memory");
$("memdays").addEventListener("change", (e) =>
  set("memory_days", Number((e.target as HTMLInputElement).value))
    .then(() => flash("memdays"))
    .catch((x) => alertMsg("memdays", err(x))),
);
async function memList() {
  const i = await invoke<{ count: number; sessions: { id: number; started: number; title: string; people: string }[] }>("memory_info").catch(() => ({ count: 0, sessions: [] }));
  $("memcount").textContent = i.count ? `${i.count} stored on this PC` : "Nothing stored yet";
  const box = $("memlist");
  box.innerHTML = i.sessions.length ? "" : `<div class="empty">Past sessions appear here.</div>`;
  for (const s of i.sessions) {
    const d = document.createElement("div");
    d.className = "li";
    d.innerHTML = `<span class="t" title="${esc(s.people)}">${esc(s.title || "(untitled)")}</span><span class="d">${new Date(s.started * 1000).toLocaleString([], { month: "short", day: "numeric", hour: "numeric", minute: "2-digit" })}</span>`;
    const x = document.createElement("button");
    x.className = "reset";
    const disarm = () => {
      x.classList.remove("arm");
      x.title = "Delete this session";
      x.setAttribute("aria-label", x.title);
      x.innerHTML = I.trash;
    };
    disarm();
    x.addEventListener("click", async () => {
      // deletes for good, chats included: ask once
      if (!x.classList.contains("arm")) {
        x.classList.add("arm");
        x.textContent = "Delete session and its chats?";
        x.title = "Click again to delete permanently";
        x.setAttribute("aria-label", x.title);
        setTimeout(disarm, 4000);
        return;
      }
      await invoke("memory_delete", { id: s.id }).catch((e) => alertMsg("memon", err(e)));
      memList();
    });
    d.append(x);
    box.append(d);
  }
}
let forgetArmed = false;
$("memforget").addEventListener("click", async () => {
  const b = $<HTMLButtonElement>("memforget");
  if (!forgetArmed) {
    forgetArmed = true;
    b.textContent = "Click again: this cannot be undone";
    setTimeout(() => {
      forgetArmed = false;
      b.textContent = "Forget everything";
    }, 4000);
    return;
  }
  forgetArmed = false;
  b.textContent = "Forget everything";
  await invoke("memory_forget_all").catch((e) => alertMsg("memon", err(e)));
  memList();
});

// diagnostics
type Diag = { debug: boolean; content: boolean; dev: boolean; dir: string | null };
let diag: Diag = { debug: false, content: false, dev: false, dir: null };
async function diagInfo() {
  diag = await invoke<Diag>("diag_info").catch(() => diag);
  $("devbanner").style.display = diag.dev ? "block" : "none";
  $("logpath").textContent = diag.debug && diag.dir ? diag.dir : "Turn on the debug log to write logs.";
  $<HTMLButtonElement>("openlogs").disabled = !diag.debug;
  $<HTMLButtonElement>("copypath").disabled = !diag.debug;
}
for (const [id, key] of [["dbg", "debug"], ["dbgc", "debug_content"], ["devm", "developer"]] as const) {
  bindSwitch(id, key, async () => {
    const s = await invoke<State>("get_state");
    $<HTMLInputElement>("dbg").checked = s.settings.debug;
    $<HTMLInputElement>("dbgc").checked = s.settings.debug_content;
    $<HTMLInputElement>("devm").checked = s.settings.developer;
    $<HTMLInputElement>("dbgc").disabled = !s.settings.debug;
    diagInfo();
  });
}
$("openlogs").addEventListener("click", () => invoke("open_logs_folder").catch((e) => alertMsg("dbg", err(e))));
$("copypath").addEventListener("click", async () => {
  await navigator.clipboard.writeText(diag.dir ?? "");
  $("logpath").textContent = `Copied: ${diag.dir}`;
});
const mb = (n: number) => (n < 1048576 ? `${Math.max(1, Math.round(n / 1024))} KB` : `${(n / 1048576).toFixed(1)} MB`);
async function sizes() {
  const s = await invoke<{ metadata: number; content: number; dev: number }>("diag_sizes").catch(() => null);
  if (!s) return;
  $("sz-m").textContent = `(${mb(s.metadata)})`;
  $("sz-c").textContent = `(+${mb(s.content)})`;
  $("sz-d").textContent = `(+${mb(s.dev)})`;
}
$("ex-go").addEventListener("click", async () => {
  const b = $<HTMLButtonElement>("ex-go");
  b.disabled = true;
  const m = $("ex-msg");
  m.className = "msg";
  m.textContent = "Writing zip…";
  try {
    const p = await invoke<string>("export_diagnostics", { content: $<HTMLInputElement>("ex-c").checked, dev: $<HTMLInputElement>("ex-d").checked, dir: $<HTMLInputElement>("ex-dir").value || null });
    m.className = "msg ok";
    m.textContent = `Saved: ${p}`;
  } catch (e) {
    m.className = "msg err";
    m.textContent = `Failed: ${err(e)}`;
  }
  b.disabled = false;
});
function openExport() {
  sizes();
  setTimeout(() => $("export").scrollIntoView({ behavior: "smooth", block: "center" }), 250);
  mark("debug");
}
listen("open-export", openExport);
$("peek").addEventListener("click", async () => {
  $("peekrow").hidden = false;
  const out = $("peekout");
  out.textContent = "Capturing…";
  try {
    const p: any = await invoke("peek");
    out.textContent = `Window: ${p.title} (${p.app})\n${p.orig[0]}x${p.orig[1]} -> ${p.reduced[0]}x${p.reduced[1]}, JPEG ${Math.round(p.jpeg_bytes / 1024)} KB, ~${p.est_tokens} image tokens\nOCR ${p.ocr_chars} chars in ${p.ocr_ms} ms (capture ${p.capture_ms} ms)\n\n${p.ocr_preview}`;
  } catch (e) {
    out.textContent = err(e);
  }
});
sizes();

// API key
async function saveKey() {
  const k = $<HTMLInputElement>("key");
  const v = k.value.trim();
  if (!v) return alertMsg("key", "Paste your API key first.");
  try {
    await invoke("save_key", { key: v });
    k.value = "";
    keyStat(true);
    // saved either way: the warning only helps with a wrong paste
    if (v.startsWith("sk-ant-")) alertMsg("key", "Key saved.", "ok");
    else alertMsg("key", "Saved, but Anthropic keys start with sk-ant-. If asks fail, paste the key again.");
  } catch (e) {
    alertMsg("key", err(e));
  }
}
$("savekey").addEventListener("click", saveKey);
$("key").addEventListener("keydown", (e) => {
  if ((e as KeyboardEvent).key === "Enter") saveKey();
});
$("key").addEventListener("input", () => clearMsg("key"));

// shortcuts (rows come from the backend table, so new actions appear without UI changes)
function combo(ev: KeyboardEvent): string | null {
  const mods: string[] = [];
  if (ev.ctrlKey) mods.push("Ctrl");
  if (ev.altKey) mods.push("Alt");
  if (ev.shiftKey) mods.push("Shift");
  if (ev.metaKey) mods.push("Super");
  const c = ev.code;
  if (/^(Control|Alt|Shift|Meta)(Left|Right)$/.test(c)) return null;
  let key = "";
  if (/^Key[A-Z]$/.test(c)) key = c.slice(3);
  else if (/^Digit\d$/.test(c)) key = c.slice(5);
  else if (/^F\d{1,2}$/.test(c)) key = c;
  else if (c.startsWith("Arrow")) key = c.slice(5);
  else if (["Space", "Enter", "Tab", "Backspace", "Delete", "Insert", "Home", "End", "PageUp", "PageDown"].includes(c)) key = c;
  else return "?";
  // Shift alone would swallow ordinary typing in every app
  if (!ev.ctrlKey && !ev.altKey && !ev.metaKey) return "";
  return [...mods, key].join("+");
}
function hkMsg(t: string, kind: "" | "ok" | "err" = "") {
  const el = $("hkmsg");
  el.textContent = t;
  el.className = `msg ${kind}`;
}
async function buildHotkeys() {
  try {
    const rows = await invoke<HkRow[]>("hotkey_table");
    const box = $("hklist");
    box.replaceChildren();
    const bad: string[] = [];
    for (const r of rows) {
      if (r.id === "main" && $("summonkey")) $("summonkey").textContent = r.value;
      const d = document.createElement("div");
      d.className = "row";
      d.innerHTML = `<div class="lab"><b>${esc(r.label)}</b>${r.registered ? (r.value !== r.default ? `<small>Default ${esc(r.default)}</small>` : "") : `<small style="color:var(--err-text)">Could not register: another app probably uses it. Pick another.</small>`}</div>`;
      const inp = document.createElement("input");
      inp.className = "hk" + (r.registered ? "" : " bad");
      inp.readOnly = true;
      inp.value = r.value;
      inp.setAttribute("aria-label", `${r.label}: ${r.value}. Press keys to change.`);
      const rs = document.createElement("button");
      rs.className = "reset";
      rs.title = `Reset to ${r.default}`;
      rs.innerHTML = I.back;
      rs.style.visibility = r.value !== r.default ? "visible" : "hidden";
      rs.addEventListener("click", async () => {
        try {
          const v = await invoke<string>("set_hotkey", { id: r.id, value: "" });
          hkMsg(`Reset to ${v}.`, "ok");
          buildHotkeys();
        } catch (e) {
          hkMsg(err(e), "err");
        }
      });
      d.append(inp, rs);
      box.append(d);
      if (!r.registered) bad.push(r.value);
      let before = "";
      // while recording, the current global shortcuts are off so pressing one doesn't run it
      inp.addEventListener("focus", () => {
        before = inp.value;
        inp.classList.add("rec");
        inp.value = "Press keys…";
        invoke("suspend_hotkeys", { on: true }).catch((e) => hkMsg(err(e), "err"));
      });
      inp.addEventListener("blur", () => {
        inp.classList.remove("rec");
        if (inp.value === "Press keys…") inp.value = before;
        invoke("suspend_hotkeys", { on: false }).catch((e) => hkMsg(err(e), "err"));
      });
      inp.addEventListener("keydown", async (ev) => {
        if (ev.key === "Tab" && !ev.ctrlKey && !ev.altKey && !ev.metaKey) return; // keep keyboard navigation
        ev.preventDefault();
        if (ev.key === "Escape") {
          inp.value = before;
          inp.blur();
          return;
        }
        const c = combo(ev);
        if (c === null) return;
        if (c === "") return hkMsg("Use Ctrl or Alt (Shift is optional) together with a key.", "err");
        if (c === "?") return hkMsg("That key can't be used. Try a letter, number, F-key, arrow or Space.", "err");
        inp.blur();
        try {
          const v = await invoke<string>("set_hotkey", { id: r.id, value: c });
          hkMsg(`Saved ${v}.`, "ok");
          buildHotkeys();
        } catch (e) {
          inp.value = before;
          hkMsg(`${c}: ${err(e)}`, "err");
        }
      });
    }
    if (bad.length) hkMsg(`Could not register ${bad.join(", ")}. Another app is probably using them.`, "err");
  } catch (e) {
    hkMsg(err(e), "err");
  }
}

// ------------------------------------------------------------------ fonts & colour
const FONT_KEYS = ["font_ui", "font_answer", "font_code", "font_caption"] as const;
const FONT_DEFAULT: Record<string, string> = { font_ui: "Segoe UI Variable Text", font_answer: "Segoe UI Variable Text", font_code: "Cascadia Code", font_caption: "Segoe UI Variable Small" };
let installed: string[] = [];
invoke<string[]>("list_fonts")
  .then((l) => {
    installed = Array.isArray(l) ? l : [];
    $("fontlist").innerHTML = l.map((f) => `<option value="${esc(f)}"></option>`).join("");
    fontPreviews();
  })
  .catch(() => {});
function fontPreviews() {
  for (const k of FONT_KEYS) {
    const v = $<HTMLInputElement>(k).value.trim();
    const chain = k === "font_code" ? 'Consolas, monospace' : '"Segoe UI", system-ui, sans-serif';
    $(`${k}-prev`).style.fontFamily = v ? `"${v.replace(/"/g, "")}", ${chain}` : chain;
    const known = !v || v === FONT_DEFAULT[k] || !installed.length ||installed.some((f) => f.toLowerCase() === v.toLowerCase() || v.toLowerCase().startsWith(f.toLowerCase()));
    const m = $(`${k}-msg`);
    m.textContent = known ? "" : `"${v}" is not installed on this PC: the fallback font is used until it is.`;
    m.className = known ? "msg" : "msg err";
  }
}
for (const k of FONT_KEYS) {
  const el = $<HTMLInputElement>(k);
  el.addEventListener("input", fontPreviews);
  el.addEventListener("change", async () => {
    try {
      await set(k, el.value.trim());
      flash(k);
      const st2 = await invoke<State>("get_state");
      applyLook(st2.settings);
    } catch (x) {
      alertMsg(k, err(x));
    }
  });
}
document.addEventListener("click", async (e) => {
  const b = (e.target as HTMLElement).closest<HTMLElement>("[data-reset]");
  if (!b) return;
  const k = b.dataset.reset!;
  $<HTMLInputElement>(k).value = FONT_DEFAULT[k];
  fontPreviews();
  await set(k, "").catch(() => {});
  const st2 = await invoke<State>("get_state");
  applyLook(st2.settings);
});
function setScale(v: number) {
  const r = $<HTMLInputElement>("tscale");
  r.value = String(v);
  r.style.setProperty("--p", `${((v - 90) / 40) * 100}%`);
  $("tsv").textContent = `${v}%`;
}
let tsT = 0;
$("tscale").addEventListener("input", (e) => {
  const v = Number((e.target as HTMLInputElement).value);
  setScale(v);
  clearTimeout(tsT);
  tsT = window.setTimeout(() => set("text_scale", v).catch((x) => alertMsg("tscale", err(x))), 120);
});
const ACCENTS: [string, string][] = [["", "Brand teal"], ["#4fa8ff", "Sky"], ["#9b8cff", "Violet"], ["#ff7aa8", "Rose"], ["#8bd46a", "Lime"]];
function accentButtons(cur: string) {
  const box = $("accents");
  box.replaceChildren();
  for (const [v, name] of ACCENTS) {
    const b = document.createElement("button");
    b.className = "swatch" + ((cur || "") === v ? " on" : "");
    b.title = name;
    b.setAttribute("aria-label", name);
    b.style.setProperty("--sw", v || "var(--brand-teal)");
    b.addEventListener("click", () => pickAccent(v));
    box.append(b);
  }
  const c = document.createElement("input");
  c.type = "color";
  c.className = "swatch-custom";
  c.title = "Custom colour";
  c.value = cur || "#14c8bd";
  c.addEventListener("change", () => pickAccent(c.value));
  box.append(c);
}
async function pickAccent(v: string) {
  try {
    await set("accent", v);
    const st2 = await invoke<State>("get_state");
    applyLook(st2.settings);
    accentButtons(st2.settings.accent || "");
  } catch (x) {
    alertMsg("tscale", err(x));
  }
}

listen<string>("settings-section", (e) => go(e.payload));
listen<{ stt?: string }>("state", async (e) => {
  // model download progress shows here without waiting for get_state
  if (st && e.payload?.stt !== undefined) sttLine(Object.assign(st, { stt: e.payload.stt }));
  const s = await invoke<State>("get_state").catch(() => null);
  if (s) {
    st = s;
    sttLine(s);
    showUsage(s.usage);
    posLine(s.settings.surface_free);
  }
});
load().then(async () => {
  const h = location.hash.slice(1);
  if (h) setTimeout(() => go(h), 60);
  if (await invoke<boolean>("take_open_export").catch(() => false)) openExport();
});
