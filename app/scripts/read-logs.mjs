// Summarise Adsum diagnostic logs (JSON Lines).
// Usage: node app/scripts/read-logs.mjs [YYYYMMDD | path-to-folder-or-file] [--errors] [--kind=<kind>]
// Default folder: %LOCALAPPDATA%\com.adsum.app\logs (or ADSUM_MODELS_DIR's parent), default day: the newest one.
import fs from "node:fs";
import path from "node:path";

const args = process.argv.slice(2);
const flags = args.filter((a) => a.startsWith("--"));
const pos = args.filter((a) => !a.startsWith("--"))[0];
const dataDir = process.env.ADSUM_MODELS_DIR ? path.dirname(process.env.ADSUM_MODELS_DIR) : path.join(process.env.LOCALAPPDATA ?? ".", "com.adsum.app");
let dir = path.join(dataDir, "logs");
let day = null;
let files = [];
if (pos && fs.existsSync(pos)) {
  if (fs.statSync(pos).isDirectory()) dir = pos;
  else files = [pos];
} else if (pos) day = pos;
if (!files.length) {
  const all = fs.existsSync(dir) ? fs.readdirSync(dir).filter((f) => /^adsum-\d{8}.*\.jsonl$/.test(f)) : [];
  if (!day) day = all.map((f) => f.match(/\d{8}/)[0]).sort().pop();
  files = all.filter((f) => f.includes(day)).sort().map((f) => path.join(dir, f));
}
if (!files.length) {
  console.log(`No log files found in ${dir}${day ? ` for ${day}` : ""}`);
  process.exit(1);
}

const ev = [];
let bad = 0;
for (const f of files) {
  for (const l of fs.readFileSync(f, "utf8").split("\n")) {
    if (!l.trim()) continue;
    try {
      ev.push(JSON.parse(l));
    } catch {
      bad++;
    }
  }
}
ev.sort((a, b) => a.ms - b.ms);
const by = (k) => ev.filter((e) => e.kind === k);
const avg = (a) => (a.length ? a.reduce((x, y) => x + y, 0) / a.length : NaN);
const pct = (a, p) => (a.length ? [...a].sort((x, y) => x - y)[Math.min(a.length - 1, Math.floor(a.length * p))] : NaN);
const f = (v, d = 2) => (Number.isFinite(v) ? v.toFixed(d) : "-");
const t = (e) => (e?.ts ?? "").slice(11, 19);
const out = [];
const h = (s) => out.push(`\n== ${s}`);

out.push(`Files: ${files.map((x) => path.basename(x)).join(", ")}  (${ev.length} events${bad ? `, ${bad} unreadable lines` : ""})`);
if (ev.length) out.push(`Span: ${ev[0].ts} .. ${ev.at(-1).ts}`);

h("Events by kind");
const counts = {};
ev.forEach((e) => (counts[e.kind] = (counts[e.kind] ?? 0) + 1));
Object.entries(counts).sort((a, b) => b[1] - a[1]).forEach(([k, n]) => out.push(`${String(n).padStart(7)}  ${k}`));

const starts = ev.filter((e) => e.kind === "app_start" || e.kind === "debug_on");
if (starts.length) {
  h("App starts");
  starts.forEach((e) => out.push(`${e.ts}  v${e.sys?.version} git ${e.sys?.git}  Windows ${e.sys?.windows}  ${e.sys?.cpu}  ${e.sys?.cores} cores  ${e.sys?.ram_mb} MB RAM`));
  out.push(`app_stop events: ${by("app_stop").length} (fewer than starts = crash or kill)`);
}

h("Errors and panics");
const isErr = (e) => /error|failed|panic|dropped/i.test(e.kind) || e.err || (e.kind === "meeting" && e.k === "error");
const errs = ev.filter(isErr);
if (!errs.length) out.push("none");
errs.slice(0, 60).forEach((e) => out.push(`${t(e)} ${e.kind} ${JSON.stringify({ ...e, ts: undefined, ms: undefined, kind: undefined, backtrace: e.backtrace ? e.backtrace.slice(0, 400) : undefined })}`));
if (errs.length > 60) out.push(`... ${errs.length - 60} more (use --errors)`);

h("Senses");
by("sense").forEach((e) => out.push(`${t(e)} ${e.name} ${e.on ? "ON" : "off"}`));
by("audio_device").forEach((e) => out.push(`${t(e)} device ${e.channel}: ${e.device} ${e.rate} Hz x${e.channels} ${e.format}`));

h("Speech models and tier switches");
by("stt_load").forEach((e) => out.push(`${t(e)} loaded ${e.model} in ${e.load_s}s${e.replaced ? " (replaced)" : ""}, private ${e.private_mb} MB`));
by("stt_unload").forEach((e) => out.push(`${t(e)} unloaded, private ${e.private_mb} MB`));
by("tier_switch").forEach((e) => out.push(`${t(e)} ${e.from} -> ${e.to} (${e.reason}${e.snr_db != null ? `, SNR ${f(e.snr_db, 1)} dB` : ""})`));
by("model_downloaded").forEach((e) => out.push(`${t(e)} downloaded ${e.tier} in ${f(e.secs, 1)}s`));

h("STT segments");
for (const who of ["Me", "Them"]) {
  const s = by("seg").filter((e) => e.who === who);
  if (!s.length) continue;
  const rtf = s.map((e) => e.rtf);
  out.push(`${who}: ${s.length} segments, speech ${f(s.reduce((a, e) => a + e.dur_s, 0) / 60, 1)} min, chars ${s.reduce((a, e) => a + e.chars, 0)}, empty ${s.filter((e) => !e.chars).length}`);
  out.push(`  RTF avg ${f(avg(rtf), 3)}  p50 ${f(pct(rtf, 0.5), 3)}  p95 ${f(pct(rtf, 0.95), 3)}  max ${f(Math.max(...rtf), 3)}   seg length avg ${f(avg(s.map((e) => e.dur_s)), 1)}s`);
}
out.push(`skipped (no model): ${by("seg_skipped").length}`);
const snr = by("snr");
if (snr.length) {
  for (const who of ["Me", "Them"]) {
    const v = snr.filter((e) => e.who === who && e.db != null).map((e) => e.db);
    if (v.length) out.push(`SNR ${who}: min ${f(Math.min(...v), 1)} avg ${f(avg(v), 1)} max ${f(Math.max(...v), 1)} dB (${v.length} readings)`);
  }
}

h("Ask");
const asks = ev.filter((e) => e.kind === "ask");
if (!asks.length) out.push("no ask events");
else {
  const ms = asks.map((e) => e.ms_total ?? e.latency_ms ?? e.ms_taken).filter(Number.isFinite);
  out.push(`${asks.length} asks; latency avg ${f(avg(ms), 0)} ms p95 ${f(pct(ms, 0.95), 0)} ms`);
  const cost = asks.map((e) => e.cost_usd).filter(Number.isFinite);
  if (cost.length) out.push(`cost total $${f(cost.reduce((a, b) => a + b, 0), 4)}`);
  const rd = asks.reduce((a, e) => a + (e.cache_read ?? 0), 0), inp = asks.reduce((a, e) => a + (e.input_tokens ?? 0), 0);
  if (inp) out.push(`tokens in ${inp} (cache hit ${f((rd / inp) * 100, 0)}%), out ${asks.reduce((a, e) => a + (e.output_tokens ?? 0), 0)}; image dropped ${asks.filter((e) => e.image_dropped).length}; stop reasons ${JSON.stringify(Object.fromEntries([...new Set(asks.map((e) => e.stop_reason))].map((r) => [r, asks.filter((e) => e.stop_reason === r).length])))}`);
  const src = (k) => asks.filter((e) => e.sources?.[k]).length;
  out.push(`sources used: screen text ${src("screen_text")} (UIA ${asks.filter((e) => e.sources?.screen_text?.src === "UI Automation").length}, OCR ${asks.filter((e) => e.sources?.screen_text?.src === "OCR").length}), image ${src("image")}, camera ${src("camera")}, files ${asks.filter((e) => e.sources?.files_chars != null).length}, transcript ${asks.filter((e) => e.sources?.transcript_lines > 0).length}, summary ${src("summary")}`);
  asks.slice(-5).forEach((e) => out.push(`${t(e)} ${JSON.stringify({ ...e, ts: undefined, ms: undefined, kind: undefined })}`));
}

h("Vision / files / budget / condense");
const vis = by("vision");
if (vis.length) {
  const live = vis.filter((e) => !e.blocked);
  out.push(`vision: ${vis.length} reads (${vis.length - live.length} blocked); source uia ${live.filter((e) => e.source === "uia").length}, ocr ${live.filter((e) => e.source === "ocr").length}; ms avg ${f(avg(live.map((e) => e.took_ms)), 0)} p95 ${f(pct(live.map((e) => e.took_ms), 0.95), 0)}; chars uia avg ${f(avg(live.map((e) => e.uia_chars)), 0)} ocr avg ${f(avg(live.map((e) => e.ocr_chars)), 0)}`);
}
const bl = by("blocked");
if (bl.length) out.push(`blocked hits: ${bl.length} (${[...new Set(bl.map((e) => e.app_class))].join(", ")})`);
const fl = by("file");
if (fl.length) out.push(`files: ${fl.length} (${fl.filter((e) => e.resolved).length} resolved, ${fl.filter((e) => e.truncated).length} truncated; kinds ${[...new Set(fl.map((e) => e.ftype))].join(", ")})`);
by("budget").forEach((e) => out.push(`${t(e)} budget ${f(e.pct, 0)}%${e.exhausted ? " EXHAUSTED" : ""}${e.refused ? " (ask refused)" : ""}`));
const cd = by("condense");
if (cd.length) out.push(`condense: ${cd.length} passes, ${cd.reduce((a, e) => a + e.lines_in, 0)} lines in, summary ${f(avg(cd.map((e) => e.summary_chars)), 0)} chars avg, ${f(avg(cd.map((e) => e.took_ms)), 0)} ms avg, $${f(cd.reduce((a, e) => a + (e.cost_usd ?? 0), 0), 4)}`);

h("Memory (private MB)");
const mem = [...by("memory").map((e) => e.private_mb), ...by("stt_load").map((e) => e.private_mb)].filter(Number.isFinite);
if (mem.length) out.push(`min ${f(Math.min(...mem), 1)}  avg ${f(avg(mem), 1)}  max ${f(Math.max(...mem), 1)}  (${mem.length} samples)`);
else out.push("no samples");

h("Meeting cues");
const mt = by("meeting");
if (!mt.length) out.push("none");
else {
  const k = {};
  mt.forEach((e) => (k[e.k] = (k[e.k] ?? 0) + 1));
  out.push(Object.entries(k).sort((a, b) => b[1] - a[1]).map(([a, n]) => `${a}=${n}`).join("  "));
  const polls = mt.filter((e) => e.k === "poll").map((e) => Number(/^(\d+) ms/.exec(e.msg ?? "")?.[1])).filter(Number.isFinite);
  if (polls.length) out.push(`UIA poll read time: avg ${f(avg(polls), 0)} ms max ${Math.max(...polls)} ms (sampled)`);
  const cues = mt.filter((e) => String(e.k).startsWith("cue:")).length;
  const segsThem = by("seg").filter((e) => e.who === "Them").length;
  out.push(`speaker cues ${cues} vs system-audio segments ${segsThem}`);
}

h("Panel / hotkeys");
out.push(`panel opens ${by("panel_open").length}, closes ${by("panel_close").length}, hotkeys ${by("hotkey").length}, pause_all ${by("pause_all").length}`);

const content = ev.filter((e) => e.kind === "transcript");
if (content.length) {
  h("Content present");
  out.push(`${content.length} transcript lines (adsum-*.content.jsonl) - read the file for the text`);
}

if (flags.includes("--errors")) {
  h("All errors");
  errs.forEach((e) => out.push(JSON.stringify(e)));
}
const kf = flags.find((x) => x.startsWith("--kind="));
if (kf) {
  h(`Events of kind ${kf.slice(7)}`);
  by(kf.slice(7)).forEach((e) => out.push(JSON.stringify(e)));
}
console.log(out.join("\n"));
