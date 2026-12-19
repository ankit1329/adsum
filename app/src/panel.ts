import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import "./diagpanel";
import "./memorypanel";
import "./hints";

const $ = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;
type Flags = { mic: boolean; sys: boolean; screen: boolean; camera: boolean; files: boolean };
type Line = { who: string; text: string; speaker?: string | null };
type Speaking = { name: string | null; presenter: string | null; active: boolean };
type FileInfo = { name: string; kind: string; size: number; text: boolean; truncated: boolean };
type State = { flags: Flags; orb: string; stt: string; key?: boolean; transcript?: Line[]; files?: FileInfo[]; answer?: string; stats?: string };

const video = $<HTMLVideoElement>("cam");
const tr = $("transcript");
let lines = 0;
let stream: MediaStream | null = null;

function render(s: State) {
  document.querySelectorAll<HTMLElement>(".sense").forEach((el) => {
    el.classList.toggle("on", s.flags[el.dataset.s as keyof Flags]);
  });
  $("stt").textContent = s.stt;
  if (!s.flags.mic) ($("m-mic") as HTMLElement).style.width = "0";
  if (!s.flags.sys) ($("m-sys") as HTMLElement).style.width = "0";
  if (s.key !== undefined) $("keystat").textContent = s.key ? "- key saved" : "- no key";
  if (s.transcript) {
    tr.textContent = s.transcript.length ? "" : "Transcript";
    lines = s.transcript.length;
    s.transcript.forEach(addLine);
  }
  if (s.files) showFiles(s.files);
  if (s.answer !== undefined) $("answer").textContent = s.answer;
  if (s.stats) $("stats").textContent = s.stats;
}

async function setCamera(on: boolean) {
  if (on) {
    stream = await navigator.mediaDevices.getUserMedia({ video: { width: 640, height: 480 } });
    video.srcObject = stream;
    video.style.display = "block";
  } else {
    stream?.getTracks().forEach((t) => t.stop());
    stream = null;
    video.srcObject = null;
    video.style.display = "none";
  }
}

document.querySelectorAll<HTMLElement>(".sense").forEach((el) => {
  el.addEventListener("click", async () => {
    const name = el.dataset.s!;
    const on = !el.classList.contains("on");
    try {
      if (name === "camera") await setCamera(on);
      await invoke("set_sense", { name, on });
    } catch (e) {
      $("answer").textContent = `Could not turn ${name} ${on ? "on" : "off"}: ${e}`;
      if (name === "camera") await setCamera(false);
    }
  });
});

listen<State>("state", async (e) => {
  render(e.payload);
  if (!e.payload.flags.camera && stream) await setCamera(false); // paused from tray/hotkey
});
listen<{ mic: number; sys: number }>("levels", (e) => {
  // rms is small; map to a log-ish bar
  const w = (v: number) => `${Math.min(100, Math.sqrt(v) * 160)}%`;
  ($("m-mic") as HTMLElement).style.width = w(e.payload.mic);
  ($("m-sys") as HTMLElement).style.width = w(e.payload.sys);
});

function addLine(l: Line) {
  const d = document.createElement("div");
  const who = l.speaker || l.who;
  d.innerHTML = `<b class="${l.who === "Me" ? "me" : "them"}"></b> `;
  d.firstElementChild!.textContent = who + ":";
  d.append(document.createTextNode(l.text));
  tr.append(d);
  while (tr.children.length > 40) tr.firstElementChild!.remove(); // bounded
  tr.scrollTop = tr.scrollHeight;
}
listen<Line>("transcript", (e) => {
  if (lines++ === 0) tr.textContent = "";
  addLine(e.payload);
});

function grabCamera(): string | null {
  if (!stream || !video.videoWidth) return null;
  const scale = Math.min(1, 1024 / Math.max(video.videoWidth, video.videoHeight));
  const c = document.createElement("canvas");
  c.width = Math.round(video.videoWidth * scale);
  c.height = Math.round(video.videoHeight * scale);
  c.getContext("2d")!.drawImage(video, 0, 0, c.width, c.height);
  return c.toDataURL("image/jpeg", 0.75).split(",")[1];
}

async function doAsk() {
  const q = $<HTMLTextAreaElement>("q").value.trim();
  if (!q) return;
  $("answer").textContent = "Thinking...";
  try {
    const r = await invoke<{ answer: string; input_tokens: number; output_tokens: number; cost_usd: number; ms: number; model: string; notes: string[] }>(
      "ask",
      { question: q, cameraJpegB64: grabCamera() }
    );
    $("answer").textContent = r.answer;
    showSpend((r as { usage?: Usage }).usage);
    $("stats").textContent = `in ${r.input_tokens} / out ${r.output_tokens} tok, $${r.cost_usd.toFixed(4)}, ${(r.ms / 1000).toFixed(1)}s, ${r.model} | ${r.notes.join("; ")}`;
  } catch (e) {
    $("answer").textContent = String(e);
  }
}
$("ask").addEventListener("click", doAsk);
$("q").addEventListener("keydown", (e) => {
  if (e.key === "Enter" && e.ctrlKey) doAsk();
});

$("peek").addEventListener("click", async () => {
  $("answer").textContent = "Capturing...";
  try {
    const p: any = await invoke("peek");
    $("answer").textContent = `Window: ${p.title} (${p.app})\n${p.orig[0]}x${p.orig[1]} -> ${p.reduced[0]}x${p.reduced[1]}, JPEG ${Math.round(p.jpeg_bytes / 1024)} KB, ~${p.est_tokens} image tokens\nOCR ${p.ocr_chars} chars in ${p.ocr_ms} ms (capture ${p.capture_ms} ms)\n\n${p.ocr_preview}`;
  } catch (e) {
    $("answer").textContent = String(e);
  }
});

$("close").addEventListener("click", () => invoke("hide_panel"));

$("savekey").addEventListener("click", async () => {
  const k = $<HTMLInputElement>("key");
  try {
    await invoke("save_key", { key: k.value });
    k.value = "";
    $("keystat").textContent = "- key saved";
  } catch (e) {
    $("keystat").textContent = `- ${e}`;
  }
});

// files: Tauri drag-drop gives real paths
function showFiles(fs: FileInfo[]) {
  $("files").textContent = fs.length
    ? fs.map((f) => `${f.name} (${f.kind}, ${f.size} B${f.text !== null ? (f.truncated ? ", text, truncated" : ", text") : ", metadata only"})`).join("\n")
    : "Drop files here";
}
getCurrentWebview().onDragDropEvent(async (e) => {
  const p = e.payload;
  if (p.type === "drop") {
    showFiles(await invoke<FileInfo[]>("add_files", { paths: p.paths }));
    if (!document.querySelector('.sense[data-s="files"]')!.classList.contains("on")) await invoke("set_sense", { name: "files", on: true });
  }
});
$("files").addEventListener("dblclick", async () => {
  await invoke("clear_files");
  showFiles([]);
});

invoke<State>("get_state").then(render);

// speech tier + SNR (subtle), settings
type Snr = { me: number | null; them: number | null };
function showSnr(tier: string | null | undefined, snr?: Snr) {
  const f = (v: number | null | undefined) => (v == null ? "-" : `${v.toFixed(0)}`);
  $("snr").textContent = tier ? `${tier} | SNR me ${f(snr?.me)} them ${f(snr?.them)} dB` : "";
}
listen<{ snr: Snr; tier: string | null }>("levels", (e) => showSnr(e.payload.tier, e.payload.snr));
listen<{ snr: Snr; tier: string | null }>("state", (e) => showSnr(e.payload.tier, e.payload.snr));
type Usage = { today: number; month: number; budget: number; pct: number; exhausted?: boolean };
function showSpend(u?: Usage | null) {
  if (!u) return;
  const el = $("spend");
  el.textContent = `Spend today $${u.today.toFixed(2)} | this month $${u.month.toFixed(2)} of $${u.budget.toFixed(0)} (${u.pct.toFixed(0)}%)`;
  el.classList.toggle("warn", u.pct >= 80 && !u.exhausted);
  el.classList.toggle("over", !!u.exhausted);
  if (u.exhausted) el.textContent += " — budget reached, asks paused";
}
for (const [id, key] of [["uname", "user_name"], ["aname", "assistant_name"], ["gloss", "glossary"]] as const) {
  $(id).addEventListener("change", (e) => invoke("set_setting", { key, value: (e.target as HTMLInputElement).value }));
}
invoke<{ tier: string | null; snr: Snr; usage: Usage; settings: { tier: string; recheck: boolean; user_name: string; assistant_name: string; glossary: string; budget_usd: number } }>("get_state").then((s) => {
  showSpend(s.usage);
  $<HTMLInputElement>("uname").value = s.settings.user_name;
  $<HTMLInputElement>("aname").value = s.settings.assistant_name;
  $<HTMLTextAreaElement>("gloss").value = s.settings.glossary;
  $<HTMLInputElement>("budget").value = String(s.settings.budget_usd);
  showSnr(s.tier, s.snr);
  $<HTMLSelectElement>("tier").value = s.settings.tier;
  $<HTMLInputElement>("recheck").checked = s.settings.recheck;
});
$("tier").addEventListener("change", (e) => invoke("set_setting", { key: "tier", value: (e.target as HTMLSelectElement).value }));
$("recheck").addEventListener("change", (e) => invoke("set_setting", { key: "recheck", value: (e.target as HTMLInputElement).checked }));
$("budget").addEventListener("change", (e) => {
  const v = Number((e.target as HTMLInputElement).value);
  invoke("set_setting", { key: "budget_usd", value: v }).then(() => invoke<{ usage: Usage }>("get_state").then((s) => showSpend(s.usage))).catch((err) => alert(String(err)));
});

// subtle "Speaking: <name>" line, only while a Teams meeting is being read
const spk = document.createElement("div");
spk.style.cssText = "font-size:10px;color:#6b7480;min-height:12px;display:none";
tr.before(spk);
listen<Speaking>("speaking", (e) => {
  const p = e.payload;
  spk.style.display = p.active ? "block" : "none";
  spk.textContent = p.active ? `Speaking: ${p.name ?? "-"}${p.presenter ? `  |  Presenting: ${p.presenter}` : ""}` : "";
});

// app block list (privacy) + brief "Blocked app" notice
invoke<{ settings: { block_list: string } }>("get_state").then((s) => {
  $<HTMLTextAreaElement>("blocklist").value = s.settings.block_list;
});
$("blocklist").addEventListener("change", (e) => invoke("set_setting", { key: "block_list", value: (e.target as HTMLTextAreaElement).value }).catch((err) => alert(String(err))));
listen("blocked", () => {
  const b = $("blockedmsg");
  b.style.display = "block";
  setTimeout(() => (b.style.display = "none"), 3000);
});
