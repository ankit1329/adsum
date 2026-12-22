//! Diagnostics: optional debug logging, an always-on small in-memory event ring, developer capture and export.
//!
//! Levels (all off by default; env ADSUM_DEBUG / ADSUM_DEBUG_CONTENT / ADSUM_DEV = 1 force them on):
//!   debug          metadata events -> <data>/logs/adsum-YYYYMMDD.jsonl
//!   debug_content  + transcripts / questions / answers -> <data>/logs/adsum-YYYYMMDD.content.jsonl (needs debug)
//!   developer      + raw audio, frames, screen/file text, full requests -> <data>/logs/dev/YYYYMMDD/ (implies the others)
//! Cost when everything is off: no thread, no file handle. `event()` only appends to a small ring that is
//! allocated on the first event (<= 2000 events / 15 min / ~1 MB), which `export_diagnostics` can dump.
//! The API key is never written: every line and JSON value is scrubbed (see `scrub`).
use crate::AppState;
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender};
use std::sync::Arc;
use std::time::{Duration, Instant};

const FILE_CAP: u64 = 20 * 1024 * 1024;
const LOG_DAYS: u64 = 7;
const DEV_DAYS: u64 = 3;
const DEV_CAP: u64 = 2 * 1024 * 1024 * 1024;
const PENDING_CAP: usize = 64 * 1024 * 1024;
const RING_MAX: usize = 2000;
const RING_BYTES: usize = 1024 * 1024;
const RING_AGE_MS: u64 = 15 * 60 * 1000;
const MAX_LINE: usize = 256 * 1024;

static DEBUG: AtomicBool = AtomicBool::new(false);
static CONTENT: AtomicBool = AtomicBool::new(false);
static DEV: AtomicBool = AtomicBool::new(false);
static DROPPED: AtomicU64 = AtomicU64::new(0);
static PENDING: AtomicUsize = AtomicUsize::new(0);
static TX: Mutex<Option<SyncSender<Msg>>> = Mutex::new(None);

struct Ring {
    q: VecDeque<(u64, String)>,
    bytes: usize,
}
static RING: Mutex<Option<Ring>> = Mutex::new(None);
static THROTTLE: Mutex<Option<std::collections::HashMap<String, u64>>> = Mutex::new(None);

enum Msg {
    Line { content: bool, line: String },
    File { kind: String, ext: String, bytes: Vec<u8> },
    Flush(std::sync::mpsc::Sender<()>),
}

// ------------------------------------------------------------------ public API

pub fn debug_on() -> bool {
    DEBUG.load(Ordering::Relaxed)
}
pub fn content_on() -> bool {
    CONTENT.load(Ordering::Relaxed)
}
/// Developer capture on (raw audio / frames / text / requests are saved). Callers check this before building large payloads.
pub fn dev_on() -> bool {
    DEV.load(Ordering::Relaxed)
}

/// Metadata event. Always goes to the in-memory ring; to disk only when debug is on. Never put content in here.
pub fn event(kind: &str, mut fields: Value) {
    // file errors quote the name that was looked for; names are content, not metadata
    if kind == "file" {
        if let Some(e) = fields.get("err").and_then(|e| e.as_str()).map(without_quoted) {
            fields["err"] = json!(e);
        }
    }
    let line = build(kind, fields);
    ring_push(line.clone());
    if debug_on() {
        send(Msg::Line { content: false, line });
    }
}

fn without_quoted(s: &str) -> String {
    s.split('"').enumerate().map(|(i, part)| if i % 2 == 1 { "<name>" } else { part }).collect::<Vec<_>>().join("\"")
}

/// Like `event`, but at most once per `every_ms` per kind (for noisy sources).
pub fn event_throttled(kind: &str, fields: Value, every_ms: u64) {
    let now = unix_ms();
    {
        let mut g = THROTTLE.lock();
        let m = g.get_or_insert_with(Default::default);
        if let Some(last) = m.get(kind) {
            if now.saturating_sub(*last) < every_ms {
                return;
            }
        }
        m.insert(kind.to_string(), now);
    }
    event(kind, fields);
}

/// Content event (transcript lines, questions, answers). Written only when debug AND debug_content are on; never kept in the ring.
pub fn content(kind: &str, fields: Value) {
    if debug_on() && content_on() {
        send(Msg::Line { content: true, line: build(kind, fields) });
    }
}

/// Developer capture of a binary file (raw audio WAV, JPEG frame...). Saved as <dev dir>/HHMMSS-mmm-<kind>.<ext>.
/// Do not pass anything containing the API key. No-op unless developer mode is on.
pub fn dev_blob(kind: &str, ext: &str, bytes: &[u8]) {
    if !dev_on() || PENDING.load(Ordering::Relaxed) + bytes.len() > PENDING_CAP {
        if dev_on() {
            DROPPED.fetch_add(1, Ordering::Relaxed);
        }
        return;
    }
    PENDING.fetch_add(bytes.len(), Ordering::Relaxed);
    send(Msg::File { kind: kind.into(), ext: ext.into(), bytes: bytes.to_vec() });
}

/// Developer capture of a JSON document (full request/response, screen text...). Keys named like API keys / auth headers
/// are removed and anything shaped like an Anthropic key is redacted. No-op unless developer mode is on.
pub fn dev_json(kind: &str, value: &Value) {
    if !dev_on() {
        return;
    }
    let mut v = value.clone();
    scrub_value(&mut v);
    let s = scrub(serde_json::to_string_pretty(&v).unwrap_or_default());
    dev_blob(kind, "json", s.as_bytes());
}

/// 16 kHz mono f32 -> 16-bit PCM WAV bytes.
pub fn wav16(samples: &[f32]) -> Vec<u8> {
    let n = (samples.len() * 2) as u32;
    let mut o = Vec::with_capacity(44 + n as usize);
    o.extend(b"RIFF");
    o.extend((36 + n).to_le_bytes());
    o.extend(b"WAVEfmt ");
    o.extend(16u32.to_le_bytes());
    o.extend(1u16.to_le_bytes());
    o.extend(1u16.to_le_bytes());
    o.extend(16_000u32.to_le_bytes());
    o.extend(32_000u32.to_le_bytes());
    o.extend(2u16.to_le_bytes());
    o.extend(16u16.to_le_bytes());
    o.extend(b"data");
    o.extend(n.to_le_bytes());
    for s in samples {
        o.extend(((s.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
    }
    o
}

/// Apply the three settings (plus env overrides). Starts/stops the writer thread as needed.
pub fn apply(debug: bool, debug_content: bool, developer: bool) {
    let env = |n: &str| std::env::var(n).map_or(false, |v| v == "1");
    let dev = developer || env("ADSUM_DEV");
    let content = (debug_content && debug) || env("ADSUM_DEBUG_CONTENT") || dev;
    let dbg = debug || env("ADSUM_DEBUG") || content;
    let was = DEBUG.swap(dbg, Ordering::SeqCst);
    CONTENT.store(content, Ordering::SeqCst);
    DEV.store(dev, Ordering::SeqCst);
    if dbg && !was {
        if let Some(dir) = logs_dir() {
            let _ = std::fs::create_dir_all(&dir);
            let (tx, rx) = sync_channel::<Msg>(4096);
            if std::thread::Builder::new().name("diag-writer".into()).spawn(move || writer(rx)).is_ok() {
                *TX.lock() = Some(tx);
                event("debug_on", json!({"content": content, "developer": dev, "sys": sysinfo()}));
            }
        }
    } else if !dbg && was {
        event("debug_off", json!({}));
        *TX.lock() = None; // writer drains, flushes and exits
    }
}

/// Startup: panic hook, old-log cleanup (cheap, no thread), start event.
pub fn init() {
    install_panic_hook();
    if let Some(d) = logs_dir() {
        cleanup(&d);
    }
    event("app_start", json!({"sys": sysinfo()}));
}

/// App exit: record it and flush (bounded wait).
pub fn shutdown() {
    event("app_stop", json!({"dropped": DROPPED.load(Ordering::Relaxed)}));
    flush();
}

pub fn flush() {
    let (a, r) = std::sync::mpsc::channel();
    let sent = {
        let g = TX.lock();
        g.as_ref().map_or(false, |tx| tx.send_timeout_compat(Msg::Flush(a)))
    };
    if sent {
        let _ = r.recv_timeout(Duration::from_millis(1500));
    }
}
trait SendCompat {
    fn send_timeout_compat(&self, m: Msg) -> bool;
}
impl SendCompat for SyncSender<Msg> {
    fn send_timeout_compat(&self, m: Msg) -> bool {
        // try for up to ~200 ms (queue may be momentarily full)
        let mut m = Some(m);
        for _ in 0..20 {
            match self.try_send(m.take().unwrap()) {
                Ok(()) => return true,
                Err(std::sync::mpsc::TrySendError::Full(x)) => {
                    m = Some(x);
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => return false,
            }
        }
        false
    }
}

pub fn data_dir() -> Option<PathBuf> {
    crate::stt::models_dir().and_then(|d| d.parent().map(|p| p.to_path_buf()))
}
pub fn logs_dir() -> Option<PathBuf> {
    data_dir().map(|d| d.join("logs"))
}
fn dev_root() -> Option<PathBuf> {
    logs_dir().map(|d| d.join("dev"))
}

/// Private bytes of this process in MB (0 if unavailable).
pub fn private_mb() -> f64 {
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
    use windows::Win32::System::Threading::GetCurrentProcess;
    unsafe {
        let mut c = PROCESS_MEMORY_COUNTERS_EX::default();
        c.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        let _ = GetProcessMemoryInfo(GetCurrentProcess(), &mut c as *mut _ as *mut PROCESS_MEMORY_COUNTERS, c.cb);
        ((c.PrivateUsage as f64 / 1048576.0) * 10.0).round() / 10.0
    }
}

// ------------------------------------------------------------------ building lines

fn unix_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis() as u64
}

/// (year, month, day, hour, minute, second, ms) in local time.
fn local() -> (u16, u16, u16, u16, u16, u16, u16) {
    use windows::Win32::System::SystemInformation::GetLocalTime;
    let t = unsafe { GetLocalTime() };
    (t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds)
}
fn day_str() -> String {
    let t = local();
    format!("{:04}{:02}{:02}", t.0, t.1, t.2)
}

fn build(kind: &str, fields: Value) -> String {
    let t = local();
    let mut s = format!(
        "{{\"ts\":\"{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}\",\"ms\":{},\"kind\":{}",
        t.0, t.1, t.2, t.3, t.4, t.5, t.6, unix_ms(), Value::String(kind.into())
    );
    match fields {
        Value::Object(m) => {
            for (k, v) in m {
                if k == "ts" || k == "ms" || k == "kind" {
                    continue;
                }
                s += &format!(",{}:{}", Value::String(k), v);
            }
        }
        Value::Null => {}
        other => s += &format!(",\"v\":{other}"),
    }
    s.push('}');
    if s.len() > MAX_LINE {
        s = format!("{{\"ts\":\"{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}\",\"ms\":{},\"kind\":{},\"truncated\":{}}}", t.0, t.1, t.2, t.3, t.4, t.5, t.6, unix_ms(), Value::String(kind.into()), s.len());
    }
    scrub(s)
}

/// Redact anything shaped like an Anthropic API key. Applied to every line written anywhere.
fn scrub(mut s: String) -> String {
    while let Some(i) = s.find("sk-ant-") {
        let end = s[i..].find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_')).map_or(s.len(), |e| i + e);
        s.replace_range(i..end, "[REDACTED]");
    }
    s
}

fn scrub_value(v: &mut Value) {
    match v {
        Value::Object(m) => {
            for (k, x) in m.iter_mut() {
                let kl = k.to_ascii_lowercase();
                if matches!(kl.as_str(), "x-api-key" | "api_key" | "apikey" | "api-key" | "authorization" | "anthropic-api-key" | "key") {
                    *x = Value::String("[REDACTED]".into());
                } else {
                    scrub_value(x);
                }
            }
        }
        Value::Array(a) => a.iter_mut().for_each(scrub_value),
        _ => {}
    }
}

fn ring_push(line: String) {
    let now = unix_ms();
    let mut g = RING.lock();
    let r = g.get_or_insert_with(|| Ring { q: VecDeque::new(), bytes: 0 });
    r.bytes += line.len();
    r.q.push_back((now, line));
    while r.q.len() > RING_MAX || r.bytes > RING_BYTES || r.q.front().map_or(false, |(t, _)| now.saturating_sub(*t) > RING_AGE_MS) {
        if let Some((_, l)) = r.q.pop_front() {
            r.bytes -= l.len();
        } else {
            break;
        }
    }
}

fn send(m: Msg) {
    let g = TX.lock();
    match g.as_ref() {
        Some(tx) => {
            if let Err(e) = tx.try_send(m) {
                DROPPED.fetch_add(1, Ordering::Relaxed);
                if let std::sync::mpsc::TrySendError::Full(Msg::File { bytes, .. }) | std::sync::mpsc::TrySendError::Disconnected(Msg::File { bytes, .. }) = e {
                    PENDING.fetch_sub(bytes.len(), Ordering::Relaxed);
                }
            }
        }
        None => {
            if let Msg::File { bytes, .. } = m {
                PENDING.fetch_sub(bytes.len(), Ordering::Relaxed);
            }
        }
    }
}

// ------------------------------------------------------------------ system info

#[repr(C)]
struct OsVer {
    size: u32,
    major: u32,
    minor: u32,
    build: u32,
    platform: u32,
    csd: [u16; 128],
}
#[link(name = "ntdll")]
extern "system" {
    fn RtlGetVersion(v: *mut OsVer) -> i32;
}

pub fn sysinfo() -> Value {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut v: OsVer = unsafe { std::mem::zeroed() };
    v.size = std::mem::size_of::<OsVer>() as u32;
    unsafe { RtlGetVersion(&mut v) };
    let mut m = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    let ram_mb = unsafe { GlobalMemoryStatusEx(&mut m).ok() }.map_or(0, |_| m.ullTotalPhys / 1048576);
    json!({
        "version": env!("CARGO_PKG_VERSION"),
        "git": env!("ADSUM_GIT"),
        "windows": format!("{}.{}.{}", v.major, v.minor, v.build),
        "cpu": std::env::var("PROCESSOR_IDENTIFIER").unwrap_or_default(),
        "cores": std::thread::available_parallelism().map_or(0, |n| n.get()),
        "ram_mb": ram_mb,
    })
}

// ------------------------------------------------------------------ panic hook

fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        let bt = std::backtrace::Backtrace::force_capture();
        let thread = std::thread::current().name().unwrap_or("?").to_string();
        let line = build("panic", json!({"thread": thread, "info": info.to_string(), "backtrace": bt.to_string()}));
        ring_push(line.clone());
        // synchronous: with panic=abort nothing after this hook runs. Always leave a crash file (tiny, 7-day cleanup).
        if let Some(d) = logs_dir() {
            let _ = std::fs::create_dir_all(&d);
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(d.join(format!("adsum-{}.crash.jsonl", day_str()))) {
                let _ = writeln!(f, "{line}");
                let _ = f.flush();
            }
        }
        eprintln!("panic: {info}");
    }));
}

// ------------------------------------------------------------------ writer thread

struct Out {
    w: std::io::BufWriter<std::fs::File>,
    bytes: u64,
    day: String,
}

#[derive(Default)]
struct Writer {
    meta: Option<Out>,
    cont: Option<Out>,
    files: u32,
    dirty: bool,
}

fn open_part(dir: &Path, day: &str, content: bool) -> Option<Out> {
    for i in 0..1000 {
        let name = match (content, i) {
            (false, 0) => format!("adsum-{day}.jsonl"),
            (false, n) => format!("adsum-{day}.{n}.jsonl"),
            (true, 0) => format!("adsum-{day}.content.jsonl"),
            (true, n) => format!("adsum-{day}.content.{n}.jsonl"),
        };
        let p = dir.join(name);
        let len = std::fs::metadata(&p).map_or(0, |m| m.len());
        if len < FILE_CAP {
            let f = std::fs::OpenOptions::new().create(true).append(true).open(p).ok()?;
            return Some(Out { w: std::io::BufWriter::new(f), bytes: len, day: day.into() });
        }
    }
    None
}

impl Writer {
    fn line(&mut self, content: bool, line: &str) {
        let Some(dir) = logs_dir() else { return };
        let day = day_str();
        let slot = if content { &mut self.cont } else { &mut self.meta };
        if slot.as_ref().map_or(true, |o| o.day != day || o.bytes >= FILE_CAP) {
            if let Some(mut o) = slot.take() {
                let _ = o.w.flush();
            }
            *slot = open_part(&dir, &day, content);
        }
        if let Some(o) = slot {
            if writeln!(o.w, "{line}").is_ok() {
                o.bytes += line.len() as u64 + 1;
                self.dirty = true;
            }
        }
    }
    fn file(&mut self, kind: &str, ext: &str, bytes: Vec<u8>) {
        PENDING.fetch_sub(bytes.len(), Ordering::Relaxed);
        let Some(root) = dev_root() else { return };
        let t = local();
        let dir = root.join(day_str());
        if std::fs::create_dir_all(&dir).is_err() {
            return;
        }
        let safe = |s: &str| s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect::<String>();
        let p = dir.join(format!("{:02}{:02}{:02}-{:03}-{}.{}", t.3, t.4, t.5, t.6, safe(kind), safe(ext)));
        let _ = std::fs::write(p, bytes);
        self.files += 1;
        if self.files % 500 == 0 {
            trim_dev(&root);
        }
    }
    fn flush(&mut self) {
        if self.dirty {
            for o in [self.meta.as_mut(), self.cont.as_mut()].into_iter().flatten() {
                let _ = o.w.flush();
            }
            self.dirty = false;
        }
    }
}

fn writer(rx: Receiver<Msg>) {
    let mut w = Writer::default();
    if let Some(d) = logs_dir() {
        cleanup(&d);
    }
    let (mut last_mem, mut last_maint, mut last_flush) = (Instant::now(), Instant::now(), Instant::now());
    loop {
        match rx.recv_timeout(Duration::from_secs(1)) {
            Ok(Msg::Line { content, line }) => w.line(content, &line),
            Ok(Msg::File { kind, ext, bytes }) => w.file(&kind, &ext, bytes),
            Ok(Msg::Flush(ack)) => {
                w.flush();
                let _ = ack.send(());
            }
            Err(RecvTimeoutError::Timeout) => w.flush(),
            Err(RecvTimeoutError::Disconnected) => {
                w.flush();
                break;
            }
        }
        if last_flush.elapsed() >= Duration::from_secs(1) {
            w.flush();
            last_flush = Instant::now();
        }
        if last_mem.elapsed() >= Duration::from_secs(60) {
            last_mem = Instant::now();
            event("memory", json!({"private_mb": private_mb()}));
            let d = DROPPED.swap(0, Ordering::Relaxed);
            if d > 0 {
                event("diag_dropped", json!({"count": d}));
            }
        }
        if last_maint.elapsed() >= Duration::from_secs(3600) {
            last_maint = Instant::now();
            if let Some(d) = logs_dir() {
                cleanup(&d);
            }
        }
    }
}

fn older_than(p: &Path, days: u64) -> bool {
    std::fs::metadata(p).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).map_or(false, |a| a > Duration::from_secs(days * 86400))
}

/// 7-day log deletion, 3-day developer-file deletion, 2 GB developer cap. Cheap when the folder does not exist.
fn cleanup(logs: &Path) {
    let Ok(rd) = std::fs::read_dir(logs) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_file() && e.file_name().to_string_lossy().starts_with("adsum-") && older_than(&p, LOG_DAYS) {
            let _ = std::fs::remove_file(p);
        }
    }
    trim_dev(&logs.join("dev"));
}

fn dev_files(root: &Path) -> Vec<(PathBuf, std::time::SystemTime, u64)> {
    let mut v = vec![];
    if let Ok(days) = std::fs::read_dir(root) {
        for d in days.flatten() {
            if let Ok(fs) = std::fs::read_dir(d.path()) {
                for f in fs.flatten() {
                    if let Ok(m) = f.metadata() {
                        v.push((f.path(), m.modified().unwrap_or(std::time::UNIX_EPOCH), m.len()));
                    }
                }
            }
        }
    }
    v
}

fn trim_dev(root: &Path) {
    if !root.exists() {
        return;
    }
    let mut v = dev_files(root);
    v.retain(|(p, _, _)| {
        if older_than(p, DEV_DAYS) {
            let _ = std::fs::remove_file(p);
            false
        } else {
            true
        }
    });
    v.sort_by_key(|(_, t, _)| *t);
    let mut total: u64 = v.iter().map(|x| x.2).sum();
    for (p, _, n) in &v {
        if total <= DEV_CAP {
            break;
        }
        if std::fs::remove_file(p).is_ok() {
            total -= n;
        }
    }
    if let Ok(days) = std::fs::read_dir(root) {
        for d in days.flatten() {
            let _ = std::fs::remove_dir(d.path()); // only succeeds when empty
        }
    }
}

// ------------------------------------------------------------------ panel commands + export

fn log_files(content: bool) -> Vec<PathBuf> {
    let mut v = vec![];
    if let Some(Ok(rd)) = logs_dir().map(std::fs::read_dir) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if n.starts_with("adsum-") && n.ends_with(".jsonl") && n.contains(".content.") == content {
                v.push(e.path());
            }
        }
    }
    v.sort();
    v
}
fn total(v: &[PathBuf]) -> u64 {
    v.iter().filter_map(|p| std::fs::metadata(p).ok()).map(|m| m.len()).sum()
}
fn ring_dump() -> String {
    RING.lock().as_ref().map(|r| r.q.iter().map(|(_, l)| l.as_str()).collect::<Vec<_>>().join("\n")).unwrap_or_default()
}

#[tauri::command]
pub fn diag_info() -> Value {
    json!({"debug": debug_on(), "content": content_on(), "dev": dev_on(), "dir": logs_dir().map(|p| p.to_string_lossy().into_owned())})
}

#[tauri::command]
pub fn open_logs_folder() -> Result<(), String> {
    let d = logs_dir().ok_or("no data folder")?;
    let _ = std::fs::create_dir_all(&d);
    std::process::Command::new("explorer").arg(d).spawn().map(|_| ()).map_err(|e| e.to_string())
}

/// Bytes each export option would add (uncompressed).
#[tauri::command]
pub fn diag_sizes() -> Value {
    let dev: u64 = dev_root().map(|r| dev_files(&r).iter().map(|x| x.2).sum()).unwrap_or(0);
    json!({"metadata": total(&log_files(false)) + ring_dump().len() as u64, "content": total(&log_files(true)), "dev": dev})
}

fn desktop() -> PathBuf {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{FOLDERID_Desktop, SHGetKnownFolderPath, KF_FLAG_DEFAULT};
    unsafe {
        if let Ok(p) = SHGetKnownFolderPath(&FOLDERID_Desktop, KF_FLAG_DEFAULT, None) {
            let s = p.to_string();
            CoTaskMemFree(Some(p.0 as _));
            if let Ok(s) = s {
                return PathBuf::from(s);
            }
        }
    }
    PathBuf::from(std::env::var("USERPROFILE").unwrap_or_default()).join("Desktop")
}

fn zip_err<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

#[tauri::command(async)]
pub fn export_diagnostics(st: tauri::State<Arc<AppState>>, content: bool, dev: bool, dir: Option<String>) -> Result<String, String> {
    flush();
    let out_dir = dir.filter(|d| !d.trim().is_empty()).map(PathBuf::from).filter(|p| p.is_dir()).unwrap_or_else(desktop);
    let t = local();
    let path = out_dir.join(format!("adsum-diagnostics-{:04}{:02}{:02}-{:02}{:02}{:02}.zip", t.0, t.1, t.2, t.3, t.4, t.5));
    let f = std::fs::File::create(&path).map_err(zip_err)?;
    let mut zw = zip::ZipWriter::new(std::io::BufWriter::new(f));
    let opt = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    let add_bytes = |zw: &mut zip::ZipWriter<_>, name: &str, b: &[u8]| -> Result<(), String> {
        zw.start_file(name, opt).map_err(zip_err)?;
        zw.write_all(b).map_err(zip_err)
    };
    let mut included: Vec<String> = vec![];
    let mut files: Vec<PathBuf> = log_files(false);
    if content {
        files.extend(log_files(true));
    }
    // crash files are metadata
    if let Some(Ok(rd)) = logs_dir().map(std::fs::read_dir) {
        for e in rd.flatten() {
            if e.file_name().to_string_lossy().ends_with(".crash.jsonl") && !files.contains(&e.path()) {
                files.push(e.path());
            }
        }
    }
    for p in files.iter() {
        let name = format!("logs/{}", p.file_name().unwrap_or_default().to_string_lossy());
        zw.start_file(&name, opt).map_err(zip_err)?;
        if let Ok(mut r) = std::fs::File::open(p) {
            std::io::copy(&mut r, &mut zw).map_err(zip_err)?;
        }
        included.push(name);
    }
    let ring = ring_dump();
    add_bytes(&mut zw, "recent-events.jsonl", ring.as_bytes())?;
    included.push("recent-events.jsonl".into());
    let mut devn = 0;
    if dev {
        if let Some(root) = dev_root() {
            for (p, _, _) in dev_files(&root) {
                let rel = p.strip_prefix(&root).unwrap_or(&p).to_string_lossy().replace('\\', "/");
                zw.start_file(format!("logs/dev/{rel}"), opt).map_err(zip_err)?;
                if let Ok(mut r) = std::fs::File::open(&p) {
                    std::io::copy(&mut r, &mut zw).map_err(zip_err)?;
                }
                devn += 1;
            }
        }
    }
    // summary
    let (settings, models) = {
        let mut s = serde_json::to_value(&*st.settings.lock()).unwrap_or_default();
        if !content {
            for k in ["user_name", "assistant_name", "glossary", "block_list"] {
                if let Some(x) = s.get(k).and_then(|x| x.as_str()).map(|x| x.chars().count()) {
                    s[k] = json!(format!("<{x} chars, not included>"));
                }
            }
            if let Some(n) = s.get("quick_actions").and_then(|x| x.as_array()).map(|a| a.len()) {
                s["quick_actions"] = json!(format!("<{n} prompts, not included>"));
            }
        }
        let m: Vec<String> = crate::stt::models_dir()
            .and_then(|d| std::fs::read_dir(d).ok())
            .map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
            .unwrap_or_default();
        (s, m)
    };
    let si = sysinfo();
    let summary = format!(
        "Adsum diagnostics summary\nversion: {}\ngit: {}\nwindows: {}\ncpu: {} ({} cores)\nram: {} MB\nprivate memory now: {} MB\napi key present: {}\ninstalled models: {}\nlevels now: debug={} content={} developer={}\nsettings: {}\n",
        si["version"], si["git"], si["windows"], si["cpu"], si["cores"], si["ram_mb"], private_mb(), crate::ask::get_key().is_some(), models.join(", "),
        debug_on(), content_on(), dev_on(), serde_json::to_string_pretty(&settings).unwrap_or_default()
    );
    add_bytes(&mut zw, "summary.txt", summary.as_bytes())?;
    let readme = format!(
        "Adsum diagnostics export\n\nIncluded:\n- summary.txt: version, git hash, Windows, CPU/RAM, installed models, settings (API key shown only as present true/false), current memory.\n- recent-events.jsonl: the last ~15 minutes of metadata events kept in memory (no content).\n- logs/adsum-*.jsonl: metadata logs (only exist if Debug was on). {} metadata/crash file(s) in total with the in-memory events.\n{}{}\nNever included at any level: the API key.\nRead with: node app/scripts/read-logs.mjs <folder with the jsonl files>\n",
        included.len() - 1,
        if content { "- logs/adsum-*.content.jsonl: transcripts, questions and answers (opt-in; only exist if Include content was on).\n" } else { "- Transcripts, questions and answers: NOT included.\n" },
        if dev { format!("- logs/dev/: developer files ({devn}): raw audio WAVs, frames, screen/file text, full requests (opt-in).\n") } else { "- Developer files (raw audio, images, screen/file text, full requests): NOT included.\n".into() },
    );
    add_bytes(&mut zw, "README.txt", readme.as_bytes())?;
    zw.finish().map_err(zip_err)?;
    event("export", json!({"content": content, "dev": dev, "files": included.len(), "dev_files": devn}));
    Ok(path.to_string_lossy().into_owned())
}

// ------------------------------------------------------------------ "Export diagnostics" entry from the orb menu

static OPEN_EXPORT: AtomicBool = AtomicBool::new(false);

/// Orb right-click -> Export diagnostics: opens the panel with the export dialog showing.
pub fn open_export(app: &tauri::AppHandle) {
    use tauri::{Emitter, Manager};
    // the export dialog lives in the Settings window (Debug & diagnostics)
    if app.get_webview_window("settings").is_some() {
        let _ = app.emit_to("settings", "open-export", ());
    } else {
        OPEN_EXPORT.store(true, Ordering::SeqCst);
    }
    crate::panel::open_settings(app, Some("debug".into()));
}

/// The panel asks once on load whether it was opened for the export dialog.
#[tauri::command]
pub fn take_open_export() -> bool {
    OPEN_EXPORT.swap(false, Ordering::SeqCst)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrubs_keys() {
        assert_eq!(scrub("a sk-ant-api03-AbC_d-1 b".into()), "a [REDACTED] b");
        let mut v = json!({"headers": {"x-api-key": "sk-ant-zzz", "X-Api-Key2": "k"}, "msg": [{"authorization": "Bearer x"}]});
        scrub_value(&mut v);
        let s = scrub(v.to_string());
        assert!(!s.contains("sk-ant") && !s.contains("Bearer"));
    }

    #[test]
    fn wav_header() {
        let w = wav16(&[0.0, 1.0, -1.0]);
        assert_eq!(&w[..4], b"RIFF");
        assert_eq!(w.len(), 44 + 6);
    }

    #[test]
    fn end_to_end_files() {
        let dir = std::env::temp_dir().join(format!("adsum-diag-test-{}", unix_ms()));
        std::env::set_var("ADSUM_MODELS_DIR", dir.join("models"));
        apply(true, true, true);
        event("t_meta", json!({"a": 1, "key": "sk-ant-secret123"}));
        content("t_content", json!({"text": "hello"}));
        dev_blob("audio-Me", "wav", &wav16(&[0.1; 160]));
        dev_json("req", &json!({"x-api-key": "sk-ant-x", "model": "m"}));
        flush();
        let logs = dir.join("logs");
        let all: Vec<String> = std::fs::read_dir(&logs).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        println!("{all:?}");
        let meta = std::fs::read_to_string(logs.join(all.iter().find(|n| n.ends_with(".jsonl") && !n.contains("content")).unwrap())).unwrap();
        println!("{meta}");
        assert!(meta.contains("t_meta") && !meta.contains("secret123"));
        let c = std::fs::read_to_string(logs.join(all.iter().find(|n| n.contains(".content.")).unwrap())).unwrap();
        assert!(c.contains("hello"));
        let devd: Vec<_> = dev_files(&logs.join("dev"));
        assert_eq!(devd.len(), 2, "{devd:?}");
        apply(false, false, false);
        assert!(!debug_on() && TX.lock().is_none());
        assert!(ring_dump().contains("t_meta"));
        let _ = std::fs::remove_dir_all(dir);
    }
}
