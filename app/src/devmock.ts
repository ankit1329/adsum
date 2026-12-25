// Dev-only: lets `npm run dev` render the surface and Settings in a plain browser for design work.
// Installs a fake Tauri bridge when there is none. Vite drops this whole block from production builds.
// URL params: ?bg=dark|light|photo  ?open=1  ?chat=1 (seed a conversation)  ?audio=1  ?hint=1  ?nokey=1  ?notice=1
// From the console: __mock.emit("notice", { text: "...", error: true })
type Any = any; // eslint-disable-line @typescript-eslint/no-explicit-any
const W = window as Any;
if (import.meta.env.DEV && !W.__TAURI_INTERNALS__) {
  const qs = new URLSearchParams(location.search);
  const cbs = new Map<number, (x: unknown) => void>();
  const subs = new Map<string, number[]>();
  let nid = 1;
  const now = Date.now();
  const st: Any = {
    flags: { mic: qs.has("audio"), sys: qs.has("audio"), screen: true, camera: false, files: qs.has("files") },
    settings: { user_name: "Alex", assistant_name: "Adsum", captions: true, memory: true, surface_free: false, tier: "auto", recheck: false, glossary: "Priya, Daniel", budget_usd: 40, block_list: "1password\nbank", debug: false, debug_content: false, developer: false, hints: true, hint_meeting: "hint", hint_audio: "hint", memory_days: 90, orb_opacity: 90, quick_actions: ["What's on my screen? Explain it briefly.", "Summarise the meeting so far: key points and decisions.", "Draft a short reply to the message on my screen."] },
    key: !qs.has("nokey"),
    usage: { today: 0.42, month: 6.1, budget: 40, pct: 15.25, exhausted: false },
    stt: "STT ready (tiny)",
    installed: ["tiny", "base"],
    tier: "tiny",
    meeting: { cfg: { glow: "auto", log: false } },
    transcript: [],
  };
  let thread: Any[] = qs.has("chat")
    ? [
        { role: "user", text: "What did we decide about the release?", ts: now - 600000 },
        { role: "assistant", text: "You agreed to **ship the orb redesign on Friday** behind a flag. Priya owns the checklist; Daniel sends it after the call.", ts: now - 598000, notes: "transcript 34 lines; screen text: UI Automation 1840 chars" },
      ]
    : [];
  const emit = (event: string, payload: unknown) => (subs.get(event) || []).forEach((id) => cbs.get(id)?.({ event, id: 0, payload }));
  const files: Any[] = qs.has("files") ? [{ name: "Q4-plan.pdf", path: "C:/x/Q4-plan.pdf", kind: "pdf", size: 820000, text: true, excerpt: true, pinned: true, tokens: 7400, image: false }] : [];
  st.files = [...files];
  const ANSWER =
    "Here's what I picked up from the call and your screen:\n\n**Decisions**\n\n- Ship the *orb redesign* behind a flag on **Friday**\n- Priya owns the rollout checklist\n- Budget stays at `$40` a month for the pilot\n\n**Next steps**\n\n1. Draft the release note\n2. Book a 15-minute review with design\n3. Re-run the latency test on the new build\n\nThe query you had open counts active users per day:\n\n```sql\nSELECT day, COUNT(DISTINCT user_id) AS active\nFROM events\nGROUP BY day\nORDER BY day DESC;\n```\n\nWant me to turn this into an email to the team?\n\nFollow-ups: Draft the email to the team | What is the latency target? | Who reviews the release note?";
  let inFlight = false;
  let cancelled = false;
  async function ask(a: Any) {
    if (inFlight) throw "Still answering the last question";
    inFlight = true;
    cancelled = false;
    try {
      return await answer(a);
    } finally {
      inFlight = false;
    }
  }
  async function answer(a: Any) {
    const q = a.question as string;
    await new Promise((r) => setTimeout(r, 200));
    if (/fail/.test(q)) throw "Mock failure: the API returned 529 (overloaded). Try again in a moment.";
    const u = { role: "user", text: q, ts: Date.now() };
    thread = [...thread, u];
    emit("thread", thread);
    const id = Date.now() + 1;
    thread = [...thread, { role: "assistant", text: "", ts: id }];
    emit("thread", thread);
    if (/yesterday|remember/.test(q)) {
      emit("answer_status", { turn_id: id, text: "Searching memory…" });
      await new Promise((r) => setTimeout(r, 1500));
    } else await new Promise((r) => setTimeout(r, 500));
    const text = /short/.test(q) ? "Sure, **42** is the answer." : ANSWER;
    let got = 0;
    while (got < text.length && !cancelled) {
      const n = 3 + ((got * 7) % 9);
      emit("answer_delta", { turn_id: id, text: text.slice(got, got + n) });
      got += n;
      await new Promise((r) => setTimeout(r, 33));
    }
    const final = text.slice(0, got);
    if (!final) {
      thread = thread.filter((t) => t.ts !== id);
      emit("thread", thread);
      throw "Stopped";
    }
    thread = thread.map((t) => (t.ts === id ? { ...t, text: final, notes: "mock answer; screen text: UI Automation 1840 chars" } : t));
    emit("thread", thread);
    emit("answer_done", { turn_id: id });
    return { answer: final, input_tokens: 4120, output_tokens: 186, cost_usd: 0.0041, ms: 2600, model: "mock", notes: [], usage: st.usage };
  }
  const hotkeys = () => [
    { id: "main", label: "Summon / focus Adsum (again: back to your previous window)", default: "Ctrl+Alt+A", value: "Ctrl+Alt+A", registered: true },
    { id: "pause", label: "Pause / resume all senses", default: "Ctrl+Alt+P", value: "Ctrl+Alt+P", registered: true },
    { id: "mic", label: "Toggle microphone", default: "Ctrl+Alt+1", value: "Ctrl+Alt+1", registered: true },
  ];
  const addFiles = (names: string[]) => {
    for (const name of names) files.push({ name, path: `C:/x/${name}`, kind: name.split(".").pop() ?? "", size: 24000, text: !name.endsWith(".zip"), truncated: false, excerpt: false, pinned: false, tokens: 900, image: false });
    files.splice(0, Math.max(0, files.length - 5));
    st.files = [...files];
    return st.files;
  };
  const pinned: Record<string, boolean> = {};
  const items = [
    { kind: "chat", id: 1, ts: now / 1000 - 3600, last: now / 1000 - 3500, turns: 4, title: "How do I rotate the API key safely?", snippet: "Create the new key first, update the vault, then revoke the old one…", session: "" },
    { kind: "session", id: 7, ts: now / 1000 - 90000, last: now / 1000 - 87000, title: "Weekly product sync", snippet: "Decisions: ship on Friday; Priya owns the checklist", people: "Priya, Daniel" },
    { kind: "chat", id: 2, ts: now / 1000 - 400000, last: now / 1000 - 399000, turns: 2, title: "Summarize the Q4 plan PDF", snippet: "Three themes: retention, pricing, the orb launch…", session: "Planning" },
  ];
  const cmds: Record<string, (a: Any) => unknown> = {
    get_state: () => st,
    get_thread: () => thread,
    surface_state: () => ({ open: qs.has("open"), visible: true, up: true, left: true }),
    surface_size: () => ({ open: true, up: true, left: true }),
    preview_context: () => ({
      screen: st.flags.screen ? { app: "Code", title: "active_users.sql - Visual Studio Code", blocked: false, tokens: 2000 } : null,
      files: st.flags.files ? files : [],
      transcript: st.flags.mic || st.flags.sys ? { lines: 34, summary: true, tokens: 2100 } : null,
      memory: null,
      camera: st.flags.camera,
      history: { turns: thread.filter((t) => t.role === "user").length, tokens: 900, folded: false },
      cap: 30000,
      usage: st.usage,
      key: st.key,
    }),
    ask,
    cancel_ask: () => void (cancelled = true),
    add_files: (a) => addFiles((a.paths as string[]).map((p) => p.split(/[\\/]/).pop() ?? p)),
    pick_files: () => addFiles(["notes.md"]),
    open_url: (a) => void window.open(a.url, "_blank", "noopener"),
    take_notices: () => (qs.has("notice") ? [{ text: "Ctrl+Alt+1 could not be registered: another app uses it.", error: true }] : []),
    insert_target: () => "Code",
    insert_into_app: () => null,
    resume_set: () => [],
    suspend_hotkeys: () => null,
    autopilot_state: () => Object.fromEntries(Object.keys(st.flags).map((k) => [k, { on: st.flags[k], by_auto: false, pinned: !!pinned[k], reason: "", usd_per_hour: 0 }])),
    autopilot_pin: (a) => void (pinned[a.sense] = a.pinned),
    set_setting: (a) => {
      st.settings[a.key] = a.value;
      emit("state", st);
    },
    save_key: () => void (st.key = true),
    set_sense: (a) => {
      st.flags[a.name] = a.on;
      setTimeout(() => emit("state", st), 50);
    },
    pause_all_cmd: () => {
      for (const k of Object.keys(st.flags)) st.flags[k] = false;
      emit("state", st);
    },
    chat_list: () => ({ items, total: items.length }),
    chat_get: (a) => ({ kind: a.kind, id: a.id, turns: [{ role: "user", text: "How do I rotate the API key safely?" }, { role: "assistant", text: "1. Create the new key\n2. Update the vault\n3. Revoke the old key" }] }),
    get_hint: () => (qs.has("hint") ? { source: "meeting", senses: ["mic", "sys"], text: "Teams call detected. Turn on audio so I can follow along?" } : null),
    hotkey_table: hotkeys,
    memory_info: () => ({ count: 2, sessions: [{ id: 7, started: now / 1000 - 90000, title: "Weekly product sync", people: "Priya, Daniel" }] }),
    diag_info: () => ({ debug: false, content: false, dev: false, dir: null }),
    diag_sizes: () => ({ metadata: 120000, content: 0, dev: 0 }),
    ctx_after_ask: () => files,
    list_fonts: () => ["Arial", "Cascadia Code", "Cascadia Mono", "Consolas", "Georgia", "Segoe UI", "Segoe UI Variable Display", "Segoe UI Variable Small", "Segoe UI Variable Text"],
    take_focus_ask: () => true,
    "plugin:event|listen": (a) => {
      const arr = subs.get(a.event) || [];
      arr.push(a.handler);
      subs.set(a.event, arr);
      return a.handler;
    },
  };
  W.__TAURI_INTERNALS__ = {
    metadata: { currentWindow: { label: location.pathname.includes("settings") ? "settings" : "panel" }, currentWebview: { windowLabel: "panel", label: "panel" } },
    transformCallback(cb: (x: unknown) => void) {
      const id = nid++;
      cbs.set(id, cb);
      return id;
    },
    unregisterCallback(id: number) {
      cbs.delete(id);
    },
    convertFileSrc: (p: string) => p,
    invoke: async (cmd: string, args: Any) => {
      const f = cmds[cmd];
      return f ? f(args || {}) : null;
    },
  };
  W.__mock = { emit, st, thread: () => thread };
  const bg = qs.get("bg");
  if (bg) {
    const css: Record<string, string> = {
      dark: "linear-gradient(135deg,#1c2229,#0f1317)",
      light: "radial-gradient(60% 60% at 20% 20%,#ffffff,#dfe7ee 60%,#c9d6e2)",
      photo: "radial-gradient(70% 90% at 80% 10%,#ffb36b,transparent 60%),radial-gradient(60% 80% at 10% 90%,#3b7bd8,transparent 60%),linear-gradient(160deg,#f1d3a8,#7aa6d9)",
    };
    document.documentElement.style.background = css[bg] ?? bg;
  }
  if (qs.has("open")) setTimeout(() => emit("surface", { open: true, up: true, left: true, focus: true }), 300);
}
export {};
