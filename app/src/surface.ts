// The Adsum surface: command bar -> conversation (one card), plus the peek layer (hint bubble, caption ticker).
// The Rust side owns the window (panel.rs): we tell it the size we need ("surface_size") and whether a peek is
// wanted ("surface_peek"); it positions the window beside the orb (or where the user dragged it) and emits
// "surface" {open, up, left, focus, hidden}. Nothing here runs on a timer while idle; rAF only while streaming.
import "./devmock";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { I, MARK } from "./icons";
import { md, Stream, esc } from "./md";
import { applyLook } from "./look";

// ------------------------------------------------------------------ types
type Flags = { mic: boolean; sys: boolean; screen: boolean; camera: boolean; files: boolean };
type Msg = { role: "user" | "assistant"; text: string; ts: number; notes?: string };
type Line = { who: string; text: string; speaker?: string | null };
type Usage = { today: number; month: number; budget: number; pct: number; exhausted?: boolean };
type Settings = { user_name: string; assistant_name: string; captions: boolean; memory: boolean; surface_free: boolean; glass?: string; quick_actions?: string[]; [k: string]: unknown };
type St = { flags: Flags; settings: Settings; key: boolean; usage: Usage; transcript?: Line[] };
type FileC = { name: string; path: string; kind: string; size: number; excerpt: boolean; pinned: boolean; tokens: number; image: boolean };
type Ctx = {
  screen: { app: string | null; title: string; blocked: boolean; tokens: number } | null;
  files: FileC[];
  transcript: { lines: number; summary: boolean; tokens: number } | null;
  memory: { tokens: number; preview: string } | null;
  camera: boolean;
  history: { turns: number; tokens: number; folded: boolean };
  cap: number;
  usage: Usage;
  key: boolean;
};
type Hint = { source: string; senses: string[]; text: string } | null;
type Item = { kind: "chat" | "session"; id: number; ts: number; last: number; title: string; snippet: string; turns?: number; session?: string; people?: string };
type AskRes = { answer: string; input_tokens: number; output_tokens: number; cost_usd: number; ms: number; model: string; notes: string[]; usage?: Usage };

const $ = <T extends HTMLElement = HTMLElement>(id: string) => document.getElementById(id) as T;
const H = document.documentElement;
const card = $("card"), q = $<HTMLTextAreaElement>("q"), thr = $("v-thread"), sendB = $<HTMLButtonElement>("b-send");
const W = 668; // window width: 640 card + 2 x 14 margin
let M = 14; // transparent margin around the card; 0 in "frost" (the window is the card)

// ------------------------------------------------------------------ state
let open = false;
let mode: "bar" | "chat" = "bar";
let view: "thread" | "history" | "read" = "thread";
let flags: Flags = { mic: false, sys: false, screen: false, camera: false, files: false };
let settings: Settings = { user_name: "", assistant_name: "Adsum", captions: true, memory: true, surface_free: false };
let hasKey = true;
let usage: Usage | null = null;
let turns: Msg[] = [];
let asking = false;
let errCard: HTMLElement | null = null;
const meta = new Map<number, string>();
const excluded = new Set<string>();
let ctx: Ctx | null = null;
let hint: Hint = null;
let lines: Line[] = [];
let lastType = 0;

// ------------------------------------------------------------------ static chrome
$("hmark").innerHTML = MARK;
$("b-mark").innerHTML = MARK;
$("b-history").innerHTML = I.clock;
$("b-new").innerHTML = I.compose;
$("b-more").innerHTML = I.more;
$("b-collapse").innerHTML = I.down;
$("b-send").innerHTML = I.send;
$("hsico").innerHTML = I.search;
$("r-back").innerHTML = I.back;
$("r-del").innerHTML = I.trash;
$("tr-close").innerHTML = I.close;
$("b-tr").innerHTML = I.up;
$("drop").innerHTML = `<div>${I.files}Drop to add to the context</div>`;

const SENSES: [keyof Flags, string, string][] = [
  ["mic", "Microphone", "Ctrl+Alt+1"],
  ["sys", "System audio", "Ctrl+Alt+2"],
  ["screen", "Screen", "Ctrl+Alt+3"],
  ["camera", "Camera", "Ctrl+Alt+4"],
  ["files", "Files", ""],
];
{
  const box = $("senses");
  for (const [k, label] of SENSES) {
    const b = document.createElement("button");
    b.className = "sense";
    b.dataset.s = k;
    b.setAttribute("aria-pressed", "false");
    b.innerHTML = (k === "mic" || k === "sys" ? '<span class="lvl"></span>' : "") + I[k];
    b.addEventListener("click", () => toggleSense(k));
    box.append(b);
  }
}

// ------------------------------------------------------------------ helpers
const err = (e: unknown) => String((e as { message?: string })?.message ?? e);
let toastT = 0;
function toast(msg: string, bad = false) {
  document.querySelectorAll(".toast").forEach((t) => t.remove());
  const t = document.createElement("div");
  t.className = "toast" + (bad ? " err" : "");
  t.textContent = msg;
  $("composer").append(t);
  clearTimeout(toastT);
  toastT = window.setTimeout(() => t.remove(), 3300);
}
window.addEventListener("unhandledrejection", (e) => {
  e.preventDefault();
  toast(err(e.reason), true);
});
const fmtK = (n: number) => (n >= 1000 ? `${(n / 1000).toFixed(n >= 10000 ? 0 : 1)}k` : `${n}`);
const timeOf = (ms: number) => new Date(ms).toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
function whoClass(l: Line) {
  if (l.who === "Me") return "who-me";
  const s = l.speaker || "Them";
  let h = 0;
  for (const c of s) h = (h * 31 + c.charCodeAt(0)) | 0;
  return `who-${Math.abs(h) % 5}`;
}
function openSettings(section?: string) {
  invoke("open_settings_window", { section: section ?? null }).catch((e) => toast(err(e), true));
}

// ------------------------------------------------------------------ window size / layout
let lastSize = "";
let sizeRaf = 0;
function chatH() {
  return Math.round(Math.min(640, Math.max(420, (window.screen.availHeight || 900) * 0.66)));
}
function reportSize() {
  if (!open) return;
  cancelAnimationFrame(sizeRaf);
  sizeRaf = requestAnimationFrame(() => {
    const comp = $("composer").offsetHeight || 60;
    let h: number, anchor: number;
    if (mode === "chat") {
      h = chatH();
      anchor = M + 8 + comp / 2;
    } else {
      h = Math.ceil(card.getBoundingClientRect().height) + 2 * M;
      anchor = M + comp / 2;
    }
    const key = `${h}|${anchor}`;
    if (key === lastSize) return;
    lastSize = key;
    card.style.setProperty("--cardh", `${h - 2 * M}px`);
    invoke<{ up: boolean; left: boolean }>("surface_size", { mode: "open", w: W, h, anchor }).then(layout).catch(() => {});
  });
}
function layout(l: { up?: boolean; left?: boolean }) {
  if (l.up !== undefined) {
    H.classList.toggle("up", l.up);
    H.classList.toggle("down", !l.up);
  }
  if (l.left !== undefined) {
    H.classList.toggle("left", l.left);
    H.classList.toggle("right", !l.left);
  }
}
new ResizeObserver(() => mode === "bar" && reportSize()).observe(card);

function setMode(m: "bar" | "chat", animate = true) {
  try {
    localStorage.setItem("adsum.mode", m); // re-open in the last mode
  } catch {
    /* storage unavailable */
  }
  if (m === mode) return;
  if (m === "chat") {
    const fromH = card.getBoundingClientRect().height;
    mode = "chat";
    H.classList.replace("bar", "chat");
    H.style.setProperty("--fromh", `${Math.max(56, fromH)}px`);
    card.style.height = `${chatH() - 2 * M}px`;
    if (animate) {
      H.classList.add("morph");
      setTimeout(() => H.classList.remove("morph"), 460);
    }
    renderThread(true);
    reportSize();
    requestAnimationFrame(() => scrollEnd(true));
  } else {
    const toH = $("composer").offsetHeight + ($("tray").classList.contains("none") ? 0 : 32);
    H.style.setProperty("--toh", `${toH}px`);
    const done = () => {
      H.classList.remove("unmorph");
      mode = "bar";
      H.classList.replace("chat", "bar");
      card.style.height = "";
      showView("thread");
      reportSize();
    };
    if (animate && open) {
      H.classList.add("unmorph");
      setTimeout(done, 190);
    } else done();
  }
}

// ------------------------------------------------------------------ open / close
function onSurface(p: { open: boolean; up?: boolean; left?: boolean; focus?: boolean; hidden?: boolean }) {
  layout(p);
  if (p.hidden) {
    H.classList.add("asleep");
    H.classList.remove("open", "closing", "peeking");
    if (open) wentClosed();
    return;
  }
  H.classList.remove("asleep");
  if (p.open && !open) {
    open = true;
    H.classList.remove("closing", "peek-out");
    H.classList.remove("settled");
    requestAnimationFrame(() => H.classList.add("open"));
    setTimeout(() => open && H.classList.add("settled"), 560);
    lastSize = "";
    refreshState();
    loadThread();
    loadCtx();
    renderHint();
    updatePeek();
    reportSize();
  } else if (!p.open && open) {
    wentClosed();
    updatePeek();
  }
  if (p.open && p.focus) focusInput();
}
function wentClosed() {
  open = false;
  H.classList.remove("settled", "lit");
  H.classList.remove("open", "closing");
  closeMenu();
  $("trpane").hidden = true;
}
function focusInput() {
  q.focus({ preventScroll: true });
  const n = q.value.length;
  q.setSelectionRange(n, n);
}
function closeSurface() {
  if (!open) return;
  H.classList.add("closing");
  setTimeout(() => invoke("hide_panel").catch(() => {}), 140);
}

// ------------------------------------------------------------------ state / senses
async function refreshState() {
  try {
    const s = await invoke<St>("get_state");
    applyState(s);
    if (s.transcript && !lines.length) lines = s.transcript.slice(-60);
    renderLive();
  } catch (e) {
    toast(err(e), true);
  }
}
function applyState(s: Partial<St>) {
  if (s.flags) flags = s.flags;
  if (s.settings) settings = s.settings;
  if (s.key !== undefined) hasKey = s.key;
  if (s.usage) usage = s.usage;
  $("aname").textContent = settings.assistant_name || "Adsum";
  applyGlass(settings.glass || "tint");
  applyLook(settings as Parameters<typeof applyLook>[0]);
  q.placeholder = `Ask ${settings.assistant_name || "Adsum"} anything…  ( / for commands )`;
  document.querySelectorAll<HTMLButtonElement>(".sense").forEach((b) => {
    const k = b.dataset.s as keyof Flags;
    const on = !!flags[k];
    b.classList.toggle("on", on);
    b.setAttribute("aria-pressed", String(on));
    const row = SENSES.find((r) => r[0] === k)!;
    b.title = `${row[1]}: ${on ? "on" : "off"}${row[2] ? ` (${row[2]})` : ""}`;
    b.setAttribute("aria-label", b.title);
  });
  renderPrivacy();
  renderLive();
  syncCamera();
}
function renderPrivacy() {
  const p = $("privacy");
  const out: string[] = [];
  if (flags.mic || flags.sys) out.push(`<span class="pill" title="${flags.mic && flags.sys ? "Microphone and system audio" : flags.mic ? "Microphone" : "System audio"} on"><i></i>Listening</span>`);
  if (flags.camera) out.push(`<span class="pill cam" title="Camera on"><i></i>Camera</span>`);
  if (flags.screen && !out.length) out.push(`<span class="pill paused" title="Screen sense on"><i></i>Screen</span>`);
  p.innerHTML = out.join("");
}
async function toggleSense(k: keyof Flags, force?: boolean) {
  const on = force ?? !flags[k];
  const b = document.querySelector<HTMLElement>(`.sense[data-s="${k}"]`);
  b?.classList.add("busy");
  try {
    if (k === "camera") await setCamera(on);
    await invoke("set_sense", { name: k, on });
    toast(`${SENSES.find((r) => r[0] === k)![1]} ${on ? "on" : "off"}`);
  } catch (e) {
    toast(`Could not turn ${k} ${on ? "on" : "off"}: ${err(e)}`, true);
    if (k === "camera") await setCamera(false).catch(() => {});
  }
  b?.classList.remove("busy");
}
async function pauseAll() {
  await invoke("pause_all_cmd").catch((e) => toast(err(e), true));
  toast("All senses paused");
}

// camera: this webview holds the stream (hotkeys / hints turn it on while closed too)
const video = $<HTMLVideoElement>("cam");
let stream: MediaStream | null = null;
let camStarting = false;
async function setCamera(on: boolean) {
  if (on && !stream) {
    stream = await navigator.mediaDevices.getUserMedia({ video: { width: 640, height: 480 } });
    video.srcObject = stream;
  } else if (!on && stream) {
    stream.getTracks().forEach((t) => t.stop());
    stream = null;
    video.srcObject = null;
  }
  document.querySelectorAll<HTMLVideoElement>(".chip.cam video").forEach((v) => (v.srcObject = stream));
}
function syncCamera() {
  if (flags.camera && !stream && !camStarting) {
    camStarting = true;
    setCamera(true)
      .catch((e) => toast(`Camera: ${err(e)}`, true))
      .finally(() => (camStarting = false));
  } else if (!flags.camera && stream) setCamera(false);
}
function grabCamera(): string | null {
  if (!stream || !video.videoWidth) return null;
  const scale = Math.min(1, 1024 / Math.max(video.videoWidth, video.videoHeight));
  const c = document.createElement("canvas");
  c.width = Math.round(video.videoWidth * scale);
  c.height = Math.round(video.videoHeight * scale);
  c.getContext("2d")!.drawImage(video, 0, 0, c.width, c.height);
  return c.toDataURL("image/jpeg", 0.75).split(",")[1];
}

// ------------------------------------------------------------------ thread
const els = new Map<number, HTMLElement>();
let stick = true;
thr.addEventListener("scroll", () => (stick = thr.scrollHeight - thr.scrollTop - thr.clientHeight < 48), { passive: true });
function scrollEnd(force = false) {
  if (thr.querySelector(".empty")) thr.scrollTop = 0; // the greeting reads from the top
  else if (force || stick) thr.scrollTop = thr.scrollHeight;
}

type Live = { id: number; el: HTMLElement; body: HTMLElement; st: Stream; full: string; shown: number; done: boolean; status: HTMLElement | null; raf: number };
let live: Live | null = null;

function userEl(m: Msg) {
  const d = document.createElement("div");
  d.className = "msg user";
  d.textContent = m.text;
  d.title = timeOf(m.ts);
  return d;
}
function aiEl(m: Msg) {
  const d = document.createElement("div");
  d.className = "msg ai";
  d.dataset.ts = String(m.ts);
  d.innerHTML = `<div class="av">${MARK}</div><div class="body"></div>`;
  const body = d.querySelector<HTMLElement>(".body")!;
  if (m.text) {
    const { text: body0, fups } = splitFollowups(m.text);
    body.innerHTML = md(body0);
    if (fups.length) d.append(fupsEl(fups));
    d.append(actsEl(m));
  }
  return d;
}
function actsEl(m: Msg) {
  const a = document.createElement("div");
  a.className = "acts";
  const ins = document.createElement("button");
  ins.innerHTML = `${I.continue}<span>Insert</span>`;
  ins.title = "Paste into the app you were in (Ctrl+Enter)";
  ins.addEventListener("click", () => insertText(splitFollowups(m.text).text));
  a.append(ins);
  const copy = document.createElement("button");
  copy.innerHTML = `${I.copy}<span>Copy</span>`;
  copy.title = "Copy answer (Ctrl+Shift+C)";
  copy.addEventListener("click", () => copyText(m.text, copy));
  a.append(copy);
  const info = meta.get(m.ts);
  if (m.notes || info) {
    const det = document.createElement("button");
    det.innerHTML = `${I.info}<span>Details</span>`;
    det.title = "What was used and what it cost";
    det.addEventListener("click", () => {
      const host = a.parentElement!;
      const ex = host.querySelector(".det");
      if (ex) return ex.remove();
      const box = document.createElement("div");
      box.className = "det";
      box.textContent = [info, m.notes ? m.notes.split("; ").join("\n") : ""].filter(Boolean).join("\n");
      host.append(box);
      scrollEnd();
    });
    a.append(det);
  }
  const t = document.createElement("span");
  t.className = "meta";
  t.textContent = timeOf(m.ts) + (info ? `  ·  ${info.split(" · ")[0]}` : "");
  a.append(t);
  return a;
}
async function copyText(t: string, btn?: HTMLElement) {
  try {
    await navigator.clipboard.writeText(t);
    if (btn) {
      const old = btn.innerHTML;
      btn.innerHTML = `${I.check}<span>Copied</span>`;
      setTimeout(() => (btn.innerHTML = old), 1400);
    } else toast("Copied");
  } catch (e) {
    toast(err(e), true);
  }
}
thr.addEventListener("click", (e) => {
  const b = (e.target as HTMLElement).closest<HTMLElement>("[data-copy]");
  if (b) copyText(b.closest(".code")?.querySelector("code")?.textContent ?? "", undefined);
});

function renderEmpty() {
  const hour = new Date().getHours();
  const part = hour < 5 ? "Working late" : hour < 12 ? "Good morning" : hour < 18 ? "Good afternoon" : "Good evening";
  const name = settings.user_name ? `, <em>${esc(settings.user_name.split(" ")[0])}</em>` : "";
  const sugs: [string, string, string][] = [];
  if (flags.mic || flags.sys) sugs.push([I.wave, "Summarize the call so far", "Summarize what has been said so far: key points, decisions and action items with owners."]);
  if (flags.screen) sugs.push([I.screen, "Explain what's on my screen", "Explain what is on my screen right now, briefly."]);
  if (!flags.mic && !flags.sys) sugs.push([I.mic, "Listen to a meeting", "/sys"]);
  if (!flags.screen) sugs.push([I.screen, "Let me see your screen", "/screen"]);
  if (settings.memory) sugs.push([I.memory, "What did I work on yesterday?", "What did I work on yesterday?"]);
  sugs.push([I.sparkle, "Draft a quick reply", "Draft a short, friendly reply to the message on my screen."]);
  const d = document.createElement("div");
  d.className = "empty";
  d.innerHTML = `<h2>${part}${name}</h2><p>Ask anything. Turn on a sense and ${esc(settings.assistant_name || "Adsum")} can use what it hears and sees.</p><div class="sugs"></div><div class="recent" hidden><h3>Recent</h3><div class="rl"></div></div>`;
  const box = d.querySelector(".sugs")!;
  const qa = quick();
  const QI = [I.screen, I.wave, I.compose, I.chat, I.check, I.sparkle];
  qa.forEach((act, i) => {
    const b = document.createElement("button");
    b.className = "sug";
    b.title = act;
    b.innerHTML = `${QI[i] ?? I.sparkle}<span>${esc(shortLabel(act))}</span><kbd>Alt+${i + 1}</kbd>`;
    b.addEventListener("click", () => send(act));
    box.append(b);
  });
  for (const [ic, label, act] of sugs.filter((x) => x[2].startsWith("/")).slice(0, 2)) {
    const b = document.createElement("button");
    b.className = "sug";
    b.innerHTML = `${ic}<span>${esc(label)}</span>`;
    b.addEventListener("click", () => runCmd(act.slice(1)));
    box.append(b);
  }
  invoke<{ items: Item[] }>("chat_list", { query: null })
    .then((r) => {
      const items = r.items.slice(0, 3);
      if (!items.length) return;
      const rec = d.querySelector<HTMLElement>(".recent")!;
      rec.hidden = false;
      const rl = rec.querySelector(".rl")!;
      items.forEach((it) => rl.append(histItem(it)));
    })
    .catch(() => {});
  return d;
}

function renderThread(full = false) {
  if (!open && !full) return;
  const ids = turns.map((t) => t.ts);
  const known = [...els.keys()];
  const prefixOk = known.every((k, i) => ids[i] === k);
  if (!prefixOk || full || !turns.length) {
    thr.replaceChildren();
    els.clear();
    if (!turns.length && !asking) thr.append(renderEmpty());
  }
  if (turns.length || asking) thr.querySelector(".empty")?.remove();
  for (const m of turns) {
    let el = els.get(m.ts);
    if (live && live.id === m.ts) {
      if (!el) {
        el = live.el;
        els.set(m.ts, el);
        thr.append(el);
      }
      continue;
    }
    if (!el) {
      if (m.role === "assistant" && !m.text && asking) {
        startLive(m.ts);
        el = live!.el;
      } else el = m.role === "user" ? userEl(m) : aiEl(m);
      els.set(m.ts, el);
      thr.append(el);
    } else if (m.role === "assistant" && el.dataset.text !== m.text && m.text) {
      // final text / notes arrived for a finished answer
      const n = aiEl(m);
      n.style.animation = "none";
      el.replaceWith(n);
      els.set(m.ts, n);
      el = n;
    }
    el.dataset.text = m.text;
  }
  thr.querySelectorAll(".msg.ai.last").forEach((e) => e.classList.remove("last"));
  const lastAi = Array.from(thr.querySelectorAll(".msg.ai")).pop();
  lastAi?.classList.add("last");
  if (errCard) thr.append(errCard);
  scrollEnd();
}

async function loadThread() {
  try {
    turns = await invoke<Msg[]>("get_thread");
  } catch {
    turns = [];
  }
  if ((turns.length || localStorage.getItem("adsum.mode") === "chat") && mode === "bar" && open) setMode("chat", false);
  renderThread(true);
}

function startLive(id: number) {
  const el = document.createElement("div");
  el.className = "msg ai streaming";
  el.dataset.ts = String(id);
  el.innerHTML = `<div class="av">${MARK}</div><div class="body"></div>`;
  const body = el.querySelector<HTMLElement>(".body")!;
  const status = document.createElement("div");
  status.className = "status";
  status.innerHTML = `<span class="dots"><i></i><i></i><i></i></span><span class="st"></span>`;
  el.append(status);
  live = { id, el, body, st: new Stream(body), full: "", shown: 0, done: false, status, raf: 0 };
}
function setStatus(text: string) {
  if (!live) return;
  if (!live.status) {
    live.status = document.createElement("div");
    live.status.className = "status";
    live.status.innerHTML = `<span class="dots"><i></i><i></i><i></i></span><span class="st"></span>`;
    live.el.append(live.status);
  }
  const st = live.status.querySelector<HTMLElement>(".st")!;
  st.textContent = text;
  st.className = text ? "st shim" : "st";
  scrollEnd();
}
function clearStatus() {
  live?.status?.remove();
  if (live) live.status = null;
}
function pump() {
  if (!live) return;
  const L = live;
  L.raf = 0;
  const backlog = L.full.length - L.shown;
  if (backlog > 0) {
    const n = Math.max(2, Math.ceil(backlog / (L.done ? 4 : 9)));
    L.shown = Math.min(L.full.length, L.shown + n);
    L.st.update(splitFollowups(L.full.slice(0, L.shown), true).text);
    scrollEnd();
  }
  if (L.shown < L.full.length) L.raf = requestAnimationFrame(pump);
  else if (L.done) finishLive();
}
function finishLive() {
  if (!live) return;
  const L = live;
  live = null;
  clearStatus();
  const fin = splitFollowups(L.full);
  L.st.update(fin.text, true);
  if (fin.fups.length) L.el.append(fupsEl(fin.fups));
  L.el.classList.remove("streaming");
  const m = turns.find((t) => t.ts === L.id) ?? { role: "assistant", text: L.full, ts: L.id };
  m.text = m.text || L.full;
  L.el.dataset.text = m.text;
  L.el.append(actsEl(m as Msg));
  thr.querySelectorAll(".msg.ai.last").forEach((e) => e.classList.remove("last"));
  L.el.classList.add("last");
  scrollEnd();
}

listen<Msg[]>("thread", (e) => {
  turns = e.payload;
  if (pendingEl && turns.some((t) => t.role === "user" && t.text === pendingQ)) clearPending();
  if (!asking && live) finishLive();
  renderThread();
});
listen<{ turn_id: number; text: string }>("answer_delta", (e) => {
  if (!live || live.id !== e.payload.turn_id) {
    if (live) finishLive();
    startLive(e.payload.turn_id);
    const old = els.get(e.payload.turn_id);
    if (old) old.replaceWith(live!.el);
    else thr.append(live!.el);
    els.set(e.payload.turn_id, live!.el);
  }
  clearStatus();
  live!.full += e.payload.text;
  if (!live!.raf) live!.raf = requestAnimationFrame(pump);
});
listen<{ turn_id: number; text: string }>("answer_status", (e) => {
  if (live && live.id === e.payload.turn_id) setStatus(e.payload.text);
});
listen<{ turn_id: number }>("answer_done", (e) => {
  if (live && live.id === e.payload.turn_id) {
    live.done = true;
    clearStatus();
    if (!live.raf) live.raf = requestAnimationFrame(pump);
  }
});

// ------------------------------------------------------------------ ask
function showError(msg: string, question: string) {
  errCard?.remove();
  const keyErr = /api key|x-api-key|authentication|401/i.test(msg);
  const budget = /budget/i.test(msg);
  const d = document.createElement("div");
  d.className = "errcard" + (keyErr ? " key" : "");
  d.setAttribute("role", "alert");
  const title = keyErr ? "Add your API key to start asking" : budget ? "Monthly budget reached" : "That didn't go through";
  const body = keyErr ? `${esc(settings.assistant_name || "Adsum")} answers with Claude. Paste an Anthropic API key in Settings; it is stored in Windows Credential Manager.` : esc(msg);
  d.innerHTML = `${keyErr ? I.key : I.warn}<div class="t"><b>${title}</b>${body}</div>`;
  const act = document.createElement("button");
  act.className = "btn";
  if (keyErr) {
    act.textContent = "Add API key";
    act.addEventListener("click", () => openSettings("key"));
  } else if (budget) {
    act.textContent = "Raise budget";
    act.addEventListener("click", () => openSettings("budget"));
  } else {
    act.textContent = "Retry";
    act.addEventListener("click", () => {
      errCard?.remove();
      errCard = null;
      send(question);
    });
  }
  d.append(act);
  errCard = d;
  thr.append(d);
  scrollEnd(true);
}

async function send(text?: string) {
  const question = (text ?? q.value).trim();
  if (!question || asking) return;
  if (question.startsWith("/") && !question.includes(" ")) {
    const c = CMDS.find((x) => x.k === question.slice(1).toLowerCase());
    if (c) {
      q.value = "";
      autosize();
      closeSlash();
      c.run();
      return;
    }
  }
  closeSlash();
  errCard?.remove();
  errCard = null;
  if (mode === "bar") setMode("chat");
  showView("thread");
  if (!hasKey) {
    q.value = "";
    autosize();
    showError("API key missing", question);
    q.value = question;
    autosize();
    return;
  }
  q.value = "";
  autosize();
  asking = true;
  showPending(question);
  H.classList.add("busy");
  updateSend();
  stick = true;
  const ex = [...excluded];
  let liveId: number | null = null;
  try {
    const r = await invoke<AskRes>("ask", { question, cameraJpegB64: excluded.has("camera") ? null : grabCamera(), exclude: ex });
    liveId = live?.id ?? null;
    const info = `$${r.cost_usd.toFixed(4)} · in ${fmtK(r.input_tokens)} / out ${fmtK(r.output_tokens)} tokens · ${(r.ms / 1000).toFixed(1)} s · ${r.model}`;
    const last = [...turns].reverse().find((t) => t.role === "assistant");
    const id = liveId ?? last?.ts;
    if (id) meta.set(id, info);
    if (r.usage) usage = r.usage;
    excluded.clear();
    invoke<FileC[]>("ctx_after_ask")
      .then((f) => {
        if (!f.length && flags.files) invoke("set_sense", { name: "files", on: false });
      })
      .catch(() => {});
  } catch (e) {
    if (live) {
      live.el.remove();
      live = null;
    }
    clearPending();
    showError(err(e), question);
    if (!q.value) {
      q.value = question;
      autosize();
    }
  }
  asking = false;
  H.classList.remove("busy");
  updateSend();
  if (live) {
    live.done = true;
    if (!live.raf) live.raf = requestAnimationFrame(pump);
  }
  // refresh the actions row once the cost is known
  setTimeout(() => {
    const id = liveId;
    if (id == null) return;
    const el = els.get(id);
    const m = turns.find((t) => t.ts === id);
    if (el && m && !el.classList.contains("streaming")) {
      el.querySelector(".acts")?.replaceWith(actsEl(m));
    }
  }, 700);
  loadCtx();
}

function updateSend() {
  sendB.disabled = asking || !q.value.trim();
}

// ------------------------------------------------------------------ composer
function autosize() {
  q.style.height = "auto";
  q.style.height = `${Math.min(154, q.scrollHeight)}px`;
  updateSend();
}
let ctxT = 0;
q.addEventListener("input", () => {
  lastType = Date.now();
  autosize();
  updateSlash();
  clearTimeout(ctxT);
  ctxT = window.setTimeout(loadCtx, 650);
});
sendB.addEventListener("click", () => send());
$("b-mark").addEventListener("click", () => {
  if (mode === "bar") setMode("chat");
  else focusInput();
});

// slash commands
type Cmd = { k: string; d: string; run: () => void };
const CMDS: Cmd[] = [
  { k: "new", d: "New chat", run: () => newChat() },
  { k: "history", d: "Past chats", run: () => showHistory() },
  { k: "summary", d: "Summarize so far", run: () => send("Summarize what has been said and done so far: key points, decisions, action items with owners.") },
  { k: "screen", d: "Screen on/off", run: () => toggleSense("screen") },
  { k: "mic", d: "Microphone on/off", run: () => toggleSense("mic") },
  { k: "sys", d: "System audio on/off", run: () => toggleSense("sys") },
  { k: "camera", d: "Camera on/off", run: () => toggleSense("camera") },
  { k: "files", d: "Files on/off", run: () => toggleSense("files") },
  { k: "pause", d: "Pause all senses", run: () => pauseAll() },
  { k: "transcript", d: "Live transcript", run: () => showTranscript() },
  { k: "captions", d: "Captions on/off", run: () => setCaptions(!settings.captions) },
  { k: "copy", d: "Copy last answer", run: () => copyLast() },
  { k: "settings", d: "Settings", run: () => openSettings() },
  { k: "budget", d: "Budget & usage", run: () => openSettings("budget") },
  { k: "shortcuts", d: "Shortcuts", run: () => openSettings("shortcuts") },
  { k: "key", d: "API key", run: () => openSettings("key") },
  { k: "reattach", d: "Re-attach to orb", run: () => reattach() },
];
let slashSel = 0;
let slashList: Cmd[] = [];
function updateSlash() {
  const v = q.value;
  const m = /^\/(\S*)$/.exec(v);
  const box = $("slash");
  if (!m) return closeSlash();
  const f = m[1].toLowerCase();
  slashList = CMDS.filter((c) => c.k.startsWith(f) || c.d.toLowerCase().includes(f));
  if (!slashList.length) return closeSlash();
  slashSel = Math.min(slashSel, slashList.length - 1);
  box.replaceChildren(
    ...slashList.map((c, i) => {
      const b = document.createElement("button");
      b.className = i === slashSel ? "sel" : "";
      b.setAttribute("role", "option");
      b.innerHTML = `<b>/${c.k}</b> ${esc(c.d)}`;
      b.addEventListener("mousedown", (e) => {
        e.preventDefault();
        q.value = "";
        autosize();
        closeSlash();
        c.run();
      });
      return b;
    }),
  );
  box.hidden = false;
  $("chips").hidden = true;
  $("tray").classList.remove("none");
  box.querySelector(".sel")?.scrollIntoView({ inline: "nearest", block: "nearest" });
}
function closeSlash() {
  const box = $("slash");
  if (box.hidden) return;
  box.hidden = true;
  $("chips").hidden = false;
  slashSel = 0;
  renderTray();
}

q.addEventListener("keydown", (e) => {
  const slashOpen = !$("slash").hidden;
  if (slashOpen && (e.key === "Tab" || e.key === "ArrowRight" || e.key === "ArrowLeft")) {
    e.preventDefault();
    const d = e.key === "ArrowLeft" || (e.key === "Tab" && e.shiftKey) ? -1 : 1;
    slashSel = (slashSel + d + slashList.length) % slashList.length;
    updateSlash();
    return;
  }
  if (e.key === "Enter" && !e.shiftKey && !e.isComposing) {
    e.preventDefault();
    if (slashOpen && slashList[slashSel]) {
      const c = slashList[slashSel];
      q.value = "";
      autosize();
      closeSlash();
      c.run();
      return;
    }
    send();
    return;
  }
  if (e.key === "ArrowUp" && !q.value) {
    const lastQ = [...turns].reverse().find((t) => t.role === "user");
    if (lastQ) {
      e.preventDefault();
      q.value = lastQ.text;
      autosize();
      focusInput();
    }
  }
});

// ------------------------------------------------------------------ global keys
document.addEventListener("keydown", (e) => {
  const k = e.key.toLowerCase();
  if (e.key === "Escape") {
    e.preventDefault();
    if (!$("menu").hidden) return closeMenu();
    if (!$("slash").hidden) {
      q.value = "";
      autosize();
      return closeSlash();
    }
    if (!$("trpane").hidden) return void ($("trpane").hidden = true);
    if (view !== "thread") return showView(view === "read" ? "history" : "thread");
    if (q.value) {
      q.value = "";
      autosize();
      return;
    }
    if (mode === "chat" && !asking) return setMode("bar");
    return closeSurface();
  }
  if (e.altKey && !e.ctrlKey && /^Digit[1-6]$/.test(e.code)) {
    const qa = quick();
    const i = Number(e.code.slice(5)) - 1;
    if (qa[i]) {
      e.preventDefault();
      send(qa[i]);
    }
    return;
  }
  if (e.ctrlKey && e.key === "Enter" && !q.value.trim()) {
    e.preventDefault();
    insertLast();
    return;
  }
  if (e.ctrlKey && !e.altKey) {
    if (k === ",") {
      e.preventDefault();
      openSettings();
    } else if (k === "n" && !e.shiftKey) {
      e.preventDefault();
      newChat();
    } else if (k === "h") {
      e.preventDefault();
      view === "history" ? showView("thread") : showHistory();
    } else if (k === "c" && e.shiftKey) {
      e.preventDefault();
      copyLast();
    } else if (k === "l") {
      e.preventDefault();
      focusInput();
    }
  }
});
function copyLast() {
  const a = [...turns].reverse().find((t) => t.role === "assistant" && t.text);
  if (a) copyText(a.text);
  else toast("No answer to copy yet");
}

// ------------------------------------------------------------------ header + menu
$("b-collapse").addEventListener("click", () => (mode === "chat" ? setMode("bar") : closeSurface()));
$("b-new").addEventListener("click", () => newChat());
$("b-history").addEventListener("click", () => (view === "history" ? showView("thread") : showHistory()));
$("b-more").addEventListener("click", (e) => {
  e.stopPropagation();
  const m = $("menu");
  if (!m.hidden) return closeMenu();
  const any = flags.mic || flags.sys || flags.screen || flags.camera || flags.files;
  const item = (icon: string, label: string, kbd: string, fn: () => void) => {
    const b = document.createElement("button");
    b.setAttribute("role", "menuitem");
    b.innerHTML = `${icon}<span>${label}</span>${kbd ? `<kbd>${kbd}</kbd>` : ""}`;
    b.addEventListener("click", () => {
      closeMenu();
      fn();
    });
    return b;
  };
  const hr = () => document.createElement("hr");
  m.replaceChildren(
    ...(settings.surface_free ? [item(I.magnet, "Re-attach to the orb", "", reattach)] : []),
    item(I.cc, settings.captions ? "Captions beside the orb: on" : "Captions beside the orb: off", "", () => setCaptions(!settings.captions)),
    item(I.wave, "Live transcript", "", showTranscript),
    ...(any ? [item(I.pause, "Pause all senses", "Ctrl+Alt+P", pauseAll)] : []),
    hr(),
    item(I.gear, "Settings", "Ctrl+,", () => openSettings()),
    item(I.bolt, "Shortcuts", "", () => openSettings("shortcuts")),
    hr(),
    item(I.minus, "Hide", "Esc", closeSurface),
  );
  m.hidden = false;
  (m.querySelector("button") as HTMLElement)?.focus();
});
function closeMenu() {
  $("menu").hidden = true;
}
document.addEventListener("mousedown", (e) => {
  if (!$("menu").hidden && !(e.target as HTMLElement).closest(".menu, #b-more")) closeMenu();
});
async function reattach() {
  await invoke("surface_reattach").catch((e) => toast(err(e), true));
  settings.surface_free = false;
  toast("Back beside the orb");
}
async function setCaptions(on: boolean) {
  await invoke("set_setting", { key: "captions", value: on }).catch((e) => toast(err(e), true));
  settings.captions = on;
  toast(on ? "Captions on" : "Captions off");
}
async function newChat() {
  if (asking) return;
  await invoke("ctx_new_chat").catch((e) => toast(err(e), true));
  turns = [];
  errCard = null;
  excluded.clear();
  meta.clear();
  showView("thread");
  renderThread(true);
  loadCtx();
  focusInput();
  if (flags.files) invoke("set_sense", { name: "files", on: false }).catch(() => {});
}

// drag the surface from any empty area (snap + per-monitor memory happen in Rust)
card.addEventListener("mousedown", (e) => {
  if (e.button !== 0) return;
  const t = e.target as HTMLElement;
  if (t.closest("button, textarea, input, a, .msg, .hitem, .rbody, .trlist, .menu, video, .det, .errcard, .empty .sug, .chip")) return;
  e.preventDefault();
  getCurrentWindow().startDragging().catch(() => {});
});

// ------------------------------------------------------------------ views: history / read
function showView(v: typeof view) {
  view = v;
  $("v-thread").hidden = v !== "thread";
  $("v-history").hidden = v !== "history";
  $("v-read").hidden = v !== "read";
  $("b-history").classList.toggle("on", v !== "thread");
  if (v === "thread") requestAnimationFrame(() => scrollEnd(true));
}
function dayLabel(sec: number) {
  const d = new Date(sec * 1000);
  const now = new Date();
  const start = new Date(now.getFullYear(), now.getMonth(), now.getDate()).getTime();
  const t = d.getTime();
  if (t >= start) return "Today";
  if (t >= start - 86400000) return "Yesterday";
  if (t >= start - 6 * 86400000) return "This week";
  return d.toLocaleDateString([], { month: "long", year: "numeric" });
}
function whenLabel(sec: number) {
  const d = new Date(sec * 1000);
  const now = new Date();
  const today = d.toDateString() === now.toDateString();
  return today ? d.toLocaleTimeString([], { hour: "numeric", minute: "2-digit" }) : d.toLocaleDateString([], { month: "short", day: "numeric" });
}
function histItem(it: Item) {
  const b = document.createElement("button");
  b.className = "hitem";
  const tag = it.kind === "session" ? `<span class="tag">Session</span>` : it.session ? `<span class="tag" title="During: ${esc(it.session)}">${esc(it.session.slice(0, 24))}</span>` : "";
  b.innerHTML = `<div class="r1"><span class="tt">${esc(it.title || "(untitled)")}</span><span class="dt">${whenLabel(it.ts)}</span></div><div class="sn">${tag}${esc(it.snippet || (it.people ? `With ${it.people}` : ""))}</div>`;
  b.addEventListener("click", () => openItem(it));
  return b;
}
let histQ = "";
let histT = 0;
async function showHistory() {
  if (mode === "bar") setMode("chat");
  showView("history");
  const inp = $<HTMLInputElement>("hq");
  inp.value = histQ;
  inp.focus();
  loadHistory();
}
async function loadHistory() {
  const list = $("hlist");
  try {
    const r = await invoke<{ items: Item[]; total: number }>("chat_list", { query: histQ || null });
    list.replaceChildren();
    if (!r.items.length) {
      list.innerHTML = `<div class="hnone">${histQ ? "Nothing matches that search." : settings.memory ? "No past chats yet. Chats are kept when you start a new one or after 10 quiet minutes." : "Memory is off, so past chats are not kept. Turn it on in Settings > Memory."}</div>`;
      return;
    }
    let group = "";
    for (const it of r.items) {
      const g = dayLabel(it.ts);
      if (g !== group) {
        group = g;
        const h = document.createElement("div");
        h.className = "hgroup";
        h.textContent = g;
        list.append(h);
      }
      list.append(histItem(it));
    }
  } catch (e) {
    list.innerHTML = `<div class="hnone">${esc(err(e))}</div>`;
  }
}
$("hq").addEventListener("input", (e) => {
  histQ = (e.target as HTMLInputElement).value;
  clearTimeout(histT);
  histT = window.setTimeout(loadHistory, 180);
});
let reading: Item | null = null;
async function openItem(it: Item) {
  if (mode === "bar") setMode("chat");
  reading = it;
  showView("read");
  $("r-title").textContent = it.title || "(untitled)";
  const body = $("r-body");
  body.innerHTML = `<div class="rnote">${it.kind === "session" ? "Session record" : "Chat"} · ${new Date(it.ts * 1000).toLocaleString([], { dateStyle: "medium", timeStyle: "short" })} · read-only</div>`;
  $("r-del").dataset.armed = "";
  $("r-del").title = "Delete from memory";
  try {
    const r = await invoke<{ turns: { role: string; text: string }[] }>("chat_get", { kind: it.kind, id: it.id });
    const showTurns = it.kind === "session" ? r.turns.filter((t) => t.role === "assistant") : r.turns;
    for (const t of showTurns) body.append(t.role === "user" ? userEl({ role: "user", text: t.text, ts: it.ts * 1000 }) : aiEl({ role: "assistant", text: t.text, ts: it.ts * 1000 }));
    body.querySelectorAll(".acts .meta").forEach((m) => m.remove());
  } catch (e) {
    body.append(Object.assign(document.createElement("div"), { className: "hnone", textContent: err(e) }));
  }
}
$("r-back").addEventListener("click", () => showView("history"));
$("r-cont").addEventListener("click", async () => {
  if (!reading) return;
  try {
    await invoke("chat_continue", { kind: reading.kind, id: reading.id });
    turns = await invoke<Msg[]>("get_thread");
    showView("thread");
    renderThread(true);
    toast("Continuing this chat");
    focusInput();
    loadCtx();
  } catch (e) {
    toast(err(e), true);
  }
});
$("r-del").addEventListener("click", async () => {
  const b = $("r-del");
  if (!reading) return;
  if (!b.dataset.armed) {
    b.dataset.armed = "1";
    b.title = "Click again to delete permanently";
    toast("Click delete again to remove it from memory");
    setTimeout(() => (b.dataset.armed = ""), 3000);
    return;
  }
  try {
    await invoke("chat_delete", { kind: reading.kind, id: reading.id });
    toast("Deleted from memory");
    showView("history");
    loadHistory();
  } catch (e) {
    toast(err(e), true);
  }
});

// ------------------------------------------------------------------ context tray
let ctxSeq = 0;
async function loadCtx() {
  if (!open) return;
  const seq = ++ctxSeq;
  try {
    const c = await invoke<Ctx>("preview_context", { question: q.value });
    if (seq !== ctxSeq) return;
    ctx = c;
    if (c.usage) usage = c.usage;
    hasKey = c.key;
    renderTray();
  } catch {
    /* backend busy: keep the old tray */
  }
}
function chip(icon: string, name: string, sub: string, id: string | null, title: string, extra?: (el: HTMLElement) => void, cls = "") {
  const d = document.createElement("span");
  const off = id !== null && excluded.has(id);
  d.className = `chip ${cls}${off ? " off" : ""}`;
  d.title = off ? `${title} (left out of the next ask)` : title;
  d.innerHTML = `${icon}<span class="nm">${esc(name)}</span>${sub ? `<span class="sub">${esc(sub)}</span>` : ""}`;
  extra?.(d);
  if (id !== null) {
    const x = document.createElement("button");
    x.innerHTML = off ? I.plus : I.close;
    x.title = off ? "Include again" : "Leave out of the next ask";
    x.setAttribute("aria-label", x.title);
    x.addEventListener("click", () => {
      off ? excluded.delete(id) : excluded.add(id);
      renderTray();
    });
    d.append(x);
  }
  return d;
}
function renderTray() {
  const box = $("chips");
  const tray = $("tray");
  box.replaceChildren();
  let est = Math.ceil(q.value.length / 4);
  const c = ctx;
  if (c) {
    if (c.screen) {
      if (c.screen.blocked) box.append(chip(I.screen, "Blocked app", "not read", null, "This window is on your block list: nothing is read", undefined, "warn"));
      else if (c.screen.app) {
        box.append(chip(I.screen, c.screen.app, "screen", "screen", `Screen: ${c.screen.title}`));
        if (!excluded.has("screen")) est += c.screen.tokens;
      }
    }
    for (const f of c.files) {
      const d = chip(I.files, f.name, f.excerpt ? "excerpt" : f.image ? "image" : "", null, `${f.name} · ${f.kind} · ${Math.round(f.size / 1024)} KB${f.excerpt ? " · large: only the parts relevant to your question are sent" : ""}\n${f.pinned ? "Pinned: kept for every ask until removed or a new chat" : "Used for the next ask only. Pin it to keep it."}`);
      const pin = document.createElement("button");
      pin.innerHTML = I.pin;
      pin.className = f.pinned ? "pinned" : "";
      pin.title = f.pinned ? "Unpin" : "Pin: keep for every ask";
      pin.addEventListener("click", async () => {
        await invoke("ctx_pin", { path: f.path, on: !f.pinned });
        loadCtx();
      });
      const x = document.createElement("button");
      x.innerHTML = I.close;
      x.title = "Remove file";
      x.addEventListener("click", async () => {
        const left = await invoke<FileC[]>("ctx_remove_file", { path: f.path });
        if (!left.length) await invoke("set_sense", { name: "files", on: false }).catch(() => {});
        loadCtx();
      });
      d.append(pin, x);
      box.append(d);
      est += f.tokens;
    }
    if (c.transcript) {
      box.append(chip(I.wave, "Transcript", `${c.transcript.lines} lines${c.transcript.summary ? " + summary" : ""}`, "transcript", "This session's transcript (older parts summarised)"));
      if (!excluded.has("transcript")) est += c.transcript.tokens;
    }
    if (c.memory) {
      box.append(chip(I.memory, "Memory", "recall", "memory", `Your question refers to the past; this is pulled from memory:\n${c.memory.preview}…`));
      if (!excluded.has("memory")) est += c.memory.tokens;
    }
    if (c.camera || flags.camera) {
      box.append(
        chip(I.camera, "Camera", "frame", "camera", "A camera frame is attached", (el) => {
          const v = document.createElement("video");
          v.muted = true;
          v.autoplay = true;
          v.playsInline = true;
          v.srcObject = stream;
          el.querySelector("svg")?.replaceWith(v);
        }, "cam"),
      );
      if (!excluded.has("camera")) est += 1500;
    }
    if (c.history.turns > 0) {
      box.append(chip(I.chat, "Chat", `${c.history.turns} turn${c.history.turns > 1 ? "s" : ""}${c.history.folded ? " + summary" : ""}`, "history", "Earlier questions and answers in this chat"));
      if (!excluded.has("history")) est += c.history.tokens;
    }
  }
  const any = box.children.length > 0 || !$("slash").hidden;
  tray.classList.toggle("none", !any);
  // fullness ring: estimated tokens vs the thread cap, coloured by the monthly budget too
  const cap = c?.cap ?? 30000;
  const pct = Math.min(1, est / cap);
  const fg = $("fullfg");
  fg.setAttribute("stroke-dashoffset", String(50.27 * (1 - Math.max(0.02, pct))));
  $("fulltxt").textContent = `~${fmtK(est)}`;
  const fb = $("fullness");
  const bpct = usage?.pct ?? 0;
  fb.classList.toggle("warn", pct > 0.7 || bpct >= 80);
  fb.classList.toggle("over", pct >= 1 || !!usage?.exhausted);
  fb.title = `Next ask: about ${fmtK(est)} tokens of context (chat cap ${fmtK(cap)}; older turns are summarised beyond it)` + (usage ? `\nSpend: $${usage.today.toFixed(2)} today · $${usage.month.toFixed(2)} of $${usage.budget.toFixed(0)} this month (${usage.pct.toFixed(0)}%)` : "");
  if (mode === "bar") reportSize();
}

// ------------------------------------------------------------------ live captions (card strip, full pane, peek ticker)
function lineHtml(l: Line) {
  return `<b class="${whoClass(l)}">${esc(l.speaker || (l.who === "Me" ? "You" : "Them"))}</b>${esc(l.text)}`;
}
function renderLive() {
  const on = flags.mic || flags.sys;
  $("live").hidden = !on;
  const last = lines[lines.length - 1];
  $("liveline").innerHTML = last ? lineHtml(last) : `<span style="color:var(--text-3)">Listening… captions appear here</span>`;
}
function showTranscript() {
  if (mode === "bar") setMode("chat");
  const pane = $("trpane");
  pane.hidden = false;
  const list = $("trlist");
  list.innerHTML = lines.length ? lines.map((l) => `<div>${lineHtml(l)}</div>`).join("") : `<div class="hnone">No transcript yet. Turn on the microphone or system audio.</div>`;
  list.scrollTop = list.scrollHeight;
}
$("b-tr").addEventListener("click", showTranscript);
$("tr-close").addEventListener("click", () => ($("trpane").hidden = true));

let tickerOn = false;
let tickT = 0;
listen<Line>("transcript", (e) => {
  lines.push(e.payload);
  if (lines.length > 60) lines.shift();
  if (open) {
    renderLive();
    const pane = $("trpane");
    if (!pane.hidden) {
      const list = $("trlist");
      const near = list.scrollHeight - list.scrollTop - list.clientHeight < 40;
      list.querySelector(".hnone")?.remove();
      const d = document.createElement("div");
      d.innerHTML = lineHtml(e.payload);
      list.append(d);
      while (list.children.length > 60) list.firstElementChild!.remove();
      if (near) list.scrollTop = list.scrollHeight;
    }
    return;
  }
  if (!settings.captions) return;
  const tl = $("tl");
  const recent = lines.slice(-2);
  tl.innerHTML = recent.map((l, i) => `<div class="${i < recent.length - 1 ? "old" : ""}">${lineHtml(l)}</div>`).join("");
  tickerOn = true;
  clearTimeout(tickT);
  tickT = window.setTimeout(() => {
    tickerOn = false;
    updatePeek();
  }, 9000);
  updatePeek();
});
listen<{ mic: number; sys: number }>("levels", (e) => {
  if (!open) return;
  const f = (v: number) => Math.min(1, Math.sqrt(v) * 2.4);
  for (const k of ["mic", "sys"] as const) {
    const el = document.querySelector<HTMLElement>(`.sense[data-s="${k}"] .lvl`);
    if (!el) continue;
    const v = flags[k] ? f(e.payload[k]) : 0;
    el.style.opacity = String(v);
    el.style.transform = `scale(${0.6 + v * 0.6})`;
  }
  const m = f(Math.max(e.payload.mic, e.payload.sys));
  document.querySelectorAll<HTMLElement>(".live .eq i").forEach((b, i) => (b.style.transform = `scaleY(${0.25 + m * (0.5 + 0.5 * Math.abs(Math.sin(Date.now() / 160 + i * 1.7)))})`));
});
listen<{ name: string | null; presenter: string | null; active: boolean }>("speaking", (e) => {
  const p = e.payload;
  $("speaking").textContent = p.active && p.name ? `${p.name} speaking${p.presenter ? ` · ${p.presenter} presenting` : ""}` : "";
});

// ------------------------------------------------------------------ hints (peek bubble when closed, banner when open)
let hintGone = false;
let hintT = 0;
function hintButtons(host: HTMLElement) {
  const on = document.createElement("button");
  on.className = "btn amber";
  on.textContent = "Turn on";
  on.addEventListener("click", async () => {
    hint = null;
    renderHint();
    updatePeek();
    try {
      await invoke("hint_accept");
    } catch (e) {
      toast(`Could not turn on: ${err(e)}`, true);
    }
  });
  const no = document.createElement("button");
  no.className = "btn ghost";
  no.textContent = "Not now";
  no.addEventListener("click", () => {
    hint = null;
    renderHint();
    updatePeek();
    invoke("hint_snooze").catch(() => {});
  });
  host.append(on, no);
}
function renderHint() {
  const ch = $("cardhint");
  if (!hint || !open) {
    ch.hidden = true;
    return;
  }
  const wait = 4000 - (Date.now() - lastType);
  if (document.activeElement === q && q.value && wait > 0) {
    setTimeout(renderHint, wait + 50); // never interrupt typing
    ch.hidden = true;
    return;
  }
  ch.innerHTML = `<span class="t">${esc(hint.text)}</span>`;
  hintButtons(ch);
  ch.hidden = false;
}
function renderPeekHint() {
  const b = $("phint");
  b.innerHTML = `<span class="hic">${hint?.senses.includes("camera") ? I.camera : hint?.senses.some((s) => s === "mic" || s === "sys") ? I.wave : I.sparkle}</span><span class="t">${esc(hint?.text ?? "")}<small>${esc(settings.assistant_name || "Adsum")} noticed this. Nothing is read until you say so.</small></span><i class="timer"></i>`;
  hintButtons(b);
}
listen<Hint>("hint", (e) => {
  hint = e.payload;
  hintGone = false;
  clearTimeout(hintT);
  if (hint) {
    renderPeekHint();
    hintT = window.setTimeout(() => {
      hintGone = true; // the bubble leaves after 12 s; the orb keeps its badge until the hint expires
      updatePeek();
    }, 12000);
  }
  renderHint();
  updatePeek();
});

// ------------------------------------------------------------------ peek window (closed)
let peekWas = false;
function updatePeek() {
  const showHint = !!hint && !hintGone && !open;
  const showTicker = tickerOn && !open && settings.captions && (flags.mic || flags.sys);
  const showMenu = menuOn && !open;
  const showToast = !!apToast && !open;
  $("phint").hidden = !showHint;
  $("ticker").hidden = !showTicker;
  $("pmenu").hidden = !showMenu;
  $("ptoast").hidden = !showToast;
  const on = showHint || showTicker || showMenu || showToast;
  const interactive = showHint || showMenu || showToast;
  if (on) {
    H.classList.add("peeking");
    H.classList.remove("peek-out", "asleep");
    const r = $("peek").getBoundingClientRect();
    invoke("surface_size", { mode: "peek", w: 420 + 2 * M, h: Math.ceil(r.height) + 2 * M }).catch(() => {});
    invoke("surface_peek", { on: true, interactive }).catch(() => {});
  } else if (peekWas) {
    H.classList.add("peek-out");
    setTimeout(() => {
      if (!(hint && !hintGone && !open) && !(tickerOn && !open) && !menuOn && !apToast) {
        H.classList.remove("peeking", "peek-out");
        invoke("surface_peek", { on: false, interactive: false }).catch(() => {});
      }
    }, 230);
  }
  peekWas = on;
}

// ------------------------------------------------------------------ files (Tauri drag-drop gives real paths)
getCurrentWebview().onDragDropEvent(async (e) => {
  const p = e.payload;
  if (!open) return;
  if (p.type === "enter" || p.type === "over") $("drop").hidden = false;
  else if (p.type === "leave") $("drop").hidden = true;
  else if (p.type === "drop") {
    $("drop").hidden = true;
    try {
      await invoke("add_files", { paths: p.paths });
      if (!flags.files) await invoke("set_sense", { name: "files", on: true });
      toast(`${p.paths.length} file${p.paths.length > 1 ? "s" : ""} added for the next ask`);
      loadCtx();
      focusInput();
    } catch (er) {
      toast(err(er), true);
    }
  }
});

// ------------------------------------------------------------------ backend events
listen<St>("state", (e) => {
  applyState(e.payload);
  if (open) loadCtx();
});
listen<{ open: boolean; up?: boolean; left?: boolean; focus?: boolean; hidden?: boolean }>("surface", (e) => onSurface(e.payload));
listen("focus-ask", () => {
  invoke<boolean>("take_focus_ask").catch(() => false);
  if (open) focusInput();
});
listen("blocked", () => toast("Blocked app: nothing was read"));
listen<string>("dev-ask", (e) => send(e.payload)); // ADSUM_UI_DEMO only (mock.rs)
listen<string>("hotkey-error", (e) => toast(e.payload, true));

// ------------------------------------------------------------------ boot
(async () => {
  await refreshState();
  try {
    hint = await invoke<Hint>("get_hint");
    if (hint) {
      renderPeekHint();
      hintT = window.setTimeout(() => {
        hintGone = true;
        updatePeek();
      }, 12000);
    }
  } catch {
    hint = null;
  }
  const s = await invoke<{ open: boolean; visible: boolean; up: boolean; left: boolean }>("surface_state");
  layout(s);
  if (s.open) {
    const focus = await invoke<boolean>("take_focus_ask").catch(() => false);
    onSurface({ open: true, focus: focus || true });
  } else updatePeek();
})();

function runCmd(k: string) {
  CMDS.find((c) => c.k === k)?.run();
}

// ------------------------------------------------------------------ speed features
function quick(): string[] {
  const q = settings.quick_actions;
  return Array.isArray(q) && q.length ? q.slice(0, 6) : ["What's on my screen? Explain it briefly.", "What did they just say? Summarise the last 2 minutes of the conversation.", "Draft a short reply to the message on my screen.", "Summarise the meeting so far: key points and decisions.", "List the action items so far, with owners and due dates if mentioned."];
}
function shortLabel(t: string) {
  const first = t.split(/[.?!:,]/)[0].trim();
  const q = t.trim().length > first.length && t.trim()[first.length] === "?" ? "?" : "";
  return first.length > 34 ? first.slice(0, 32) + "…" : first + q;
}

/** Answers may end with a line "Follow-ups: a | b | c" (asked for in the prompt): shown as chips, not as text. */
function splitFollowups(t: string, streaming = false): { text: string; fups: string[] } {
  const m = /\n\s*(?:\*\*)?(?:suggested )?follow-?ups?(?:\*\*)?\s*:(?:\*\*)?\s*([^\n]*)\s*$/i.exec(t);
  if (m) {
    const fups = m[1].split("|").map((x) => x.replace(/^[\s"'\-*]+|[\s"'*]+$/g, "")).filter((x) => x.length > 2).slice(0, 3);
    return { text: t.slice(0, m.index).trimEnd(), fups };
  }
  if (streaming) {
    // a footer that is still arriving ("Fol", "Follow-u", "Suggested f…"): keep it out of view
    const i = t.lastIndexOf("\n");
    if (i >= 0) {
      const last = t.slice(i + 1).replace(/\*/g, "").trim().toLowerCase();
      if (last && ("follow-ups:".startsWith(last) || "followups:".startsWith(last) || "suggested follow-ups:".startsWith(last) || /^(suggested )?follow-?ups?:/.test(last))) return { text: t.slice(0, i), fups: [] };
    }
  }
  return { text: t, fups: [] };
}
function fupsEl(f: string[]) {
  const d = document.createElement("div");
  d.className = "fups";
  for (const x of f) {
    const b = document.createElement("button");
    b.className = "fup";
    b.textContent = x;
    b.addEventListener("click", () => send(x));
    d.append(b);
  }
  return d;
}

// the question bubble and a thinking shimmer appear at once; the real turns replace them when the core echoes back
let pendingEl: HTMLElement | null = null;
let pendingQ = "";
function showPending(question: string) {
  clearPending();
  pendingQ = question;
  const box = document.createElement("div");
  box.style.display = "contents";
  const u = userEl({ role: "user", text: question, ts: Date.now() });
  u.classList.add("pending");
  const a = document.createElement("div");
  a.className = "msg ai pending";
  a.innerHTML = `<div class="av">${MARK}</div><div class="status"><span class="dots"><i></i><i></i><i></i></span><span class="st shim">Gathering context…</span></div>`;
  box.append(u, a);
  thr.querySelector(".empty")?.remove();
  thr.append(box);
  pendingEl = box;
  scrollEnd(true);
}
function clearPending() {
  pendingEl?.remove();
  pendingEl = null;
}

async function insertText(t: string) {
  if (!t.trim()) return;
  try {
    await invoke("insert_into_app", { text: t });
    toast("Inserted into your app");
  } catch (e) {
    toast(err(e), true);
  }
}
function insertLast() {
  const a = [...turns].reverse().find((t) => t.role === "assistant" && t.text);
  if (a) insertText(splitFollowups(a.text).text);
  else toast("No answer to insert yet");
}

// glass material
function applyGlass(g: string) {
  for (const k of ["frost", "tint", "solid"]) H.classList.toggle(`glass-${k}`, k === g);
  const nm = g === "frost" ? 0 : 14;
  if (nm !== M) {
    M = nm;
    lastSize = "";
    reportSize();
  }
}
listen<string>("glass", (e) => {
  settings.glass = e.payload;
  applyGlass(e.payload);
});

// cursor sheen: one transformed element, moved in rAF only while the pointer is over the card
{
  const sheen = $("sheen");
  let raf = 0;
  let mx = 0;
  let my = 0;
  const reduce = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
  card.addEventListener("pointerenter", () => !reduce && card.classList.add("lit"));
  card.addEventListener("pointerleave", () => card.classList.remove("lit"));
  card.addEventListener("pointermove", (e) => {
    if (reduce) return;
    const r = card.getBoundingClientRect();
    mx = e.clientX - r.left;
    my = e.clientY - r.top;
    if (!raf)
      raf = requestAnimationFrame(() => {
        raf = 0;
        sheen.style.transform = `translate(${mx}px, ${my}px)`;
      });
  });
}

// push-to-talk (hold the talk hotkey): live partial text in the bar, release sends
listen<{ phase: string; text: string; level: number }>("ptt", (e) => {
  const p = e.payload;
  const box = $("ptt");
  const tx = $("ptttext");
  const comp = $("composer");
  if (p.phase === "listening" || p.phase === "partial") {
    box.hidden = false;
    comp.classList.add("ptt-on");
    tx.textContent = p.text || "Listening… release to send";
    tx.classList.toggle("dim", !p.text);
    box.style.setProperty("--l", String(Math.min(1, 0.15 + Math.sqrt(p.level || 0) * 2.2)));
  } else if (p.phase === "transcribing") {
    tx.textContent = p.text || "Transcribing…";
    box.style.setProperty("--l", "0.15");
  } else {
    box.hidden = true;
    comp.classList.remove("ptt-on");
    if (p.phase === "final" && p.text) send(p.text);
    else if (p.phase === "error") toast(p.text, true);
  }
});

// ------------------------------------------------------------------ orb quick actions + autopilot
// Hover the orb (~150 ms intent) and a liquid-glass panel springs out beside it: every sense with its state, the
// auto badge and reason, pin, Stop all / Resume, snooze auto and Ask. It leaves when the pointer leaves both.
type Ap = { on?: boolean; by_auto?: boolean; pinned?: boolean; reason?: string; since?: number };
let apState: Record<string, Ap> = {};
let apAvail = true;
let menuOn = false;
let orbHover = false;
let menuHover = false;
let menuT = 0;
let hideT = 0;
let apToast: { sense: string; text: string } | null = null;
let apToastT = 0;
const SENSE_NAME: Record<string, string> = { mic: "Mic", sys: "Audio", screen: "Screen", camera: "Camera", files: "Files" };

async function loadAp() {
  if (!apAvail) return;
  try {
    const r = await invoke<Record<string, Ap> | { senses: Record<string, Ap> }>("autopilot_state");
    apState = ((r as { senses?: Record<string, Ap> }).senses ?? r) as Record<string, Ap>;
  } catch {
    apAvail = false; // backend without auto mode: the menu still works from the sense flags
    apState = {};
  }
}
function renderMenu() {
  const m = $("pmenu");
  const auto = Object.values(apState).some((a) => a && a.by_auto);
  const any = flags.mic || flags.sys || flags.screen || flags.camera || flags.files;
  const reasons = Object.entries(apState).filter(([, a]) => a && a.by_auto && a.reason).map(([k, a]) => `${SENSE_NAME[k] ?? k}: ${a.reason}`);
  m.innerHTML = `<div class="qhead"><span>${esc(settings.assistant_name || "Adsum")}</span>${auto ? '<span class="apill"><i></i>Auto is managing</span>' : ""}<span class="grow"></span><span style="text-transform:none;letter-spacing:0;font-weight:500">Ctrl+Alt+A to ask</span></div><div class="qgrid"></div>${reasons.length ? `<div class="qreason">${esc(reasons.join(" · "))}</div>` : ""}<div class="qacts"></div>`;
  const grid = m.querySelector(".qgrid")!;
  for (const [k] of SENSES) {
    const a = apState[k] || {};
    const on = !!flags[k];
    const b = document.createElement("button");
    b.className = `qs${on ? " on" : ""}${k === "camera" ? " cam" : ""}`;
    b.setAttribute("role", "menuitemcheckbox");
    b.setAttribute("aria-checked", String(on));
    b.title = `${SENSE_NAME[k]}: ${on ? "on" : "off"}${a.reason ? " · " + a.reason : ""}`;
    b.innerHTML = `${a.by_auto ? '<span class="ab">AUTO</span>' : ""}${I[k as keyof typeof I]}<span>${SENSE_NAME[k]}</span><span class="st">${esc(a.by_auto && a.reason ? a.reason : on ? "On" : "Off")}</span>`;
    if (apAvail) {
      const pin = document.createElement("span");
      pin.className = "pin" + (a.pinned ? " on" : "");
      pin.title = a.pinned ? "Pinned: auto will not stop it" : "Pin: auto never stops it";
      pin.innerHTML = I.pin;
      pin.addEventListener("click", async (e) => {
        e.stopPropagation();
        await invoke("autopilot_pin", { sense: k, on: !a.pinned }).catch(() => {});
        await loadAp();
        renderMenu();
      });
      b.append(pin);
    }
    b.addEventListener("click", async () => {
      await toggleSense(k);
    });
    grid.append(b);
  }
  const acts = m.querySelector(".qacts")!;
  const mk = (label: string, cls: string, fn: () => void) => {
    const x = document.createElement("button");
    x.className = "btn " + cls;
    x.textContent = label;
    x.addEventListener("click", fn);
    acts.append(x);
  };
  mk("Ask", "", () => {
    hideMenu(true);
    invoke("surface_open").catch(() => {});
  });
  if (any) mk("Stop all", "ghost", () => (apAvail ? invoke("autopilot_stop_all").catch(() => invoke("pause_all_cmd")) : invoke("pause_all_cmd")).finally(() => setTimeout(renderMenu, 150)));
  else mk("Resume", "ghost", () => invoke("resume_senses").catch(() => {}).finally(() => setTimeout(renderMenu, 150)));
  if (apAvail && auto) mk("Snooze auto 30 min", "ghost", () => invoke("autopilot_snooze", { minutes: 30 }).catch(() => {}).finally(() => { loadAp().then(renderMenu); }));
}
async function showMenu() {
  if (open || menuOn) return;
  await loadAp();
  renderMenu();
  $("pmenu").classList.remove("out");
  menuOn = true;
  updatePeek();
}
function hideMenu(now = false) {
  if (!menuOn) return;
  const m = $("pmenu");
  if (now) {
    menuOn = false;
    updatePeek();
    return;
  }
  m.classList.add("out");
  setTimeout(() => {
    if (orbHover || menuHover) return m.classList.remove("out");
    menuOn = false;
    updatePeek();
  }, 160);
}
function scheduleHide() {
  clearTimeout(hideT);
  hideT = window.setTimeout(() => !orbHover && !menuHover && hideMenu(), 450);
}
listen<boolean>("orb-hover", (e) => {
  orbHover = e.payload;
  clearTimeout(menuT);
  if (orbHover) menuT = window.setTimeout(() => orbHover && showMenu(), 150);
  else scheduleHide();
});
$("pmenu").addEventListener("pointerenter", () => {
  menuHover = true;
  clearTimeout(hideT);
});
$("pmenu").addEventListener("pointerleave", () => {
  menuHover = false;
  scheduleHide();
});
listen<St>("state", () => menuOn && renderMenu());

// autopilot feedback: "Stopped System audio: music only · Undo" beside the orb (6 s); Undo turns it back on and pins it
listen<{ sense: string; action: string; reason?: string; auto?: boolean }>("autopilot", async (e) => {
  const p = e.payload;
  await loadAp();
  if (menuOn) renderMenu();
  if (p.action !== "stop" || !p.auto) return;
  const name = SENSES.find((r) => r[0] === p.sense)?.[1] ?? p.sense;
  apToast = { sense: p.sense, text: `Stopped ${name}${p.reason ? ": " + p.reason : ""}` };
  const t = $("ptoast");
  t.innerHTML = `<span class="t">${esc(apToast.text)}</span>`;
  const undo = document.createElement("button");
  undo.className = "btn";
  undo.textContent = "Undo";
  const sense = p.sense;
  undo.addEventListener("click", async () => {
    apToast = null;
    updatePeek();
    await toggleSense(sense as keyof Flags, true);
    await invoke("autopilot_pin", { sense, on: true }).catch(() => {});
  });
  t.append(undo);
  if (open) toast(apToast.text);
  clearTimeout(apToastT);
  apToastT = window.setTimeout(() => {
    apToast = null;
    updatePeek();
  }, 6000);
  updatePeek();
});
