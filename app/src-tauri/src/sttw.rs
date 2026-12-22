//! Speech recognition in a child process: the worker (`adsum.exe --stt-worker <model_dir> [threads]`) loads the
//! recognizer and decodes length-prefixed PCM segments from stdin; when audio turns off the parent kills it and all
//! of ONNX Runtime's memory goes back to the OS (the in-process allocator keeps ~75 MB otherwise).
//!
//! Frame (parent -> worker): u32 LE n, then n bytes: u8 kind (0 segment, 1 quit), u32 LE id, u8 channel (0 Me, 1 Them),
//! then f32 LE samples (16 kHz mono). Worker -> parent: JSON lines on stdout:
//! {"ready":true,"model":..,"load_ms":..} | {"error":..} | {"id":..,"text":..,"ms":..}.
use crate::stt::{self, Stt};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

const KIND_SEG: u8 = 0;
const KIND_QUIT: u8 = 1;

pub fn encode_frame(kind: u8, id: u32, ch: u8, samples: &[f32]) -> Vec<u8> {
    let n = 6 + samples.len() * 4;
    let mut v = Vec::with_capacity(4 + n);
    v.extend_from_slice(&(n as u32).to_le_bytes());
    v.push(kind);
    v.extend_from_slice(&id.to_le_bytes());
    v.push(ch);
    for s in samples {
        v.extend_from_slice(&s.to_le_bytes());
    }
    v
}

/// (kind, id, channel, samples)
pub fn decode_frame(p: &[u8]) -> Option<(u8, u32, u8, Vec<f32>)> {
    if p.len() < 6 {
        return None;
    }
    let id = u32::from_le_bytes(p[1..5].try_into().ok()?);
    let s = p[6..].chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
    Some((p[0], id, p[5], s))
}

// ------------------------------------------------------------------ worker side

pub fn worker_main(args: &[String]) {
    let Some(dir) = args.first() else { std::process::exit(64) };
    if let Some(t) = args.get(1) {
        std::env::set_var("ADSUM_STT_THREADS", t);
    }
    let out = Arc::new(Mutex::new(std::io::stdout()));
    let say = {
        let out = out.clone();
        move |s: String| {
            let mut o = out.lock();
            let _ = writeln!(o, "{s}");
            let _ = o.flush();
        }
    };
    let t0 = Instant::now();
    let m = match stt::load(std::path::Path::new(dir)) {
        Ok(m) => Arc::new(m),
        Err(e) => {
            say(serde_json::json!({"error": e}).to_string());
            std::process::exit(2);
        }
    };
    say(serde_json::json!({"ready": true, "model": m.model_name, "load_ms": t0.elapsed().as_millis() as u64}).to_string());
    // one decode at a time: mic and system audio decoding together doubles the CPU peak and grows the arena
    let (jobs, queue) = channel::<(u32, Vec<f32>)>();
    std::thread::spawn(move || {
        for (id, samples) in queue {
            let t = Instant::now();
            let text = m.transcribe(&samples);
            say(serde_json::json!({"id": id, "text": text, "ms": t.elapsed().as_millis() as u64}).to_string());
        }
    });
    let mut stdin = BufReader::new(std::io::stdin().lock());
    loop {
        let mut len = [0u8; 4];
        if stdin.read_exact(&mut len).is_err() {
            break;
        }
        let n = u32::from_le_bytes(len) as usize;
        if n > 64 * 1024 * 1024 {
            break;
        }
        let mut buf = vec![0u8; n];
        if stdin.read_exact(&mut buf).is_err() {
            break;
        }
        let Some((kind, id, _ch, samples)) = decode_frame(&buf) else { break };
        match kind {
            KIND_SEG => {
                if jobs.send((id, samples)).is_err() {
                    break;
                }
            }
            _ => break,
        }
    }
    std::process::exit(0);
}

// ------------------------------------------------------------------ parent side

type Pending = Arc<Mutex<HashMap<u32, Sender<(String, u64)>>>>;

pub struct Worker {
    child: Mutex<Child>,
    stdin: Mutex<ChildStdin>,
    pending: Pending,
    alive: Arc<AtomicBool>,
    next: AtomicU32,
    pub pid: u32,
    pub model: String,
    started: Instant,
}

fn exe() -> Option<std::path::PathBuf> {
    std::env::var("ADSUM_STT_WORKER_EXE").ok().map(Into::into).or_else(|| std::env::current_exe().ok())
}

impl Worker {
    pub fn spawn(dir: &std::path::Path) -> Result<Worker, String> {
        use std::os::windows::process::CommandExt;
        let t0 = Instant::now();
        let mut c = Command::new(exe().ok_or("no exe path")?);
        c.arg("--stt-worker").arg(dir);
        c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        let mut child = c.spawn().map_err(|e| format!("spawn: {e}"))?;
        let pid = child.id();
        let stdin = child.stdin.take().ok_or("no stdin")?;
        let stdout = child.stdout.take().ok_or("no stdout")?;
        let pending: Pending = Default::default();
        let alive = Arc::new(AtomicBool::new(true));
        let (rtx, rrx) = channel::<Result<String, String>>();
        {
            let (pending, alive) = (pending.clone(), alive.clone());
            std::thread::Builder::new()
                .name("stt-worker-rd".into())
                .spawn(move || {
                    for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                        let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) else { continue };
                        if v.get("ready").is_some() {
                            let _ = rtx.send(Ok(v["model"].as_str().unwrap_or("").to_string()));
                        } else if let Some(e) = v.get("error") {
                            let _ = rtx.send(Err(e.as_str().unwrap_or("worker error").to_string()));
                        } else if let Some(id) = v["id"].as_u64() {
                            if let Some(tx) = pending.lock().remove(&(id as u32)) {
                                let _ = tx.send((v["text"].as_str().unwrap_or("").to_string(), v["ms"].as_u64().unwrap_or(0)));
                            }
                        }
                    }
                    alive.store(false, Ordering::SeqCst);
                    pending.lock().clear(); // wakes waiters with Disconnected
                    let _ = rtx.send(Err("worker exited".into()));
                })
                .ok();
        }
        let mut w = Worker { child: Mutex::new(child), stdin: Mutex::new(stdin), pending, alive, next: AtomicU32::new(1), pid, model: String::new(), started: Instant::now() };
        match rrx.recv_timeout(Duration::from_secs(90)) {
            Ok(Ok(model)) => {
                w.model = model;
                crate::diag::event("stt_worker", serde_json::json!({"action": "start", "pid": pid, "ms": t0.elapsed().as_millis() as u64, "private_mb": crate::diag::private_mb(), "worker_mb": private_mb_of(pid)}));
                Ok(w)
            }
            Ok(Err(e)) => Err(e), // w dropped: kills the child
            Err(_) => Err("worker start timed out".into()),
        }
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    pub fn request(&self, ch: u8, samples: &[f32], timeout: Duration) -> Result<(String, u64), String> {
        if !self.is_alive() {
            return Err("worker not running".into());
        }
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = channel();
        self.pending.lock().insert(id, tx);
        let frame = encode_frame(KIND_SEG, id, ch, samples);
        {
            let mut si = self.stdin.lock();
            if let Err(e) = si.write_all(&frame).and_then(|_| si.flush()) {
                self.pending.lock().remove(&id);
                return Err(format!("write: {e}"));
            }
        }
        rx.recv_timeout(timeout).map_err(|e| {
            self.pending.lock().remove(&id);
            format!("no result: {e}")
        })
    }

    pub fn kill(&self) {
        let mut c = self.child.lock();
        let _ = c.kill();
        let _ = c.wait();
        self.alive.store(false, Ordering::SeqCst);
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.stdin.lock().write_all(&encode_frame(KIND_QUIT, 0, 0, &[]));
        self.kill();
        crate::diag::event("stt_worker", serde_json::json!({"action": "stop", "pid": self.pid, "ms": self.started.elapsed().as_millis() as u64, "private_mb": crate::diag::private_mb()}));
    }
}

/// Private bytes of another process, in MB.
pub fn private_mb_of(pid: u32) -> Option<f64> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut c = PROCESS_MEMORY_COUNTERS_EX::default();
        c.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        let r = GetProcessMemoryInfo(h, &mut c as *mut _ as *mut PROCESS_MEMORY_COUNTERS, c.cb);
        let _ = CloseHandle(h);
        r.ok()?;
        Some(((c.PrivateUsage as f64 / 1048576.0) * 10.0).round() / 10.0)
    }
}

/// Recognizer backed by a worker process. Restarts the worker once on a crash; if that fails too, decodes in-process.
pub struct WorkerStt {
    dir: std::path::PathBuf,
    w: Mutex<Option<Arc<Worker>>>,
    fallback: Mutex<Option<Arc<Stt>>>,
}

impl WorkerStt {
    /// Start the worker (two tries). Err when it cannot start.
    pub fn start(dir: &std::path::Path) -> Result<(WorkerStt, String), String> {
        let mut last = String::new();
        for _ in 0..2 {
            match Worker::spawn(dir) {
                Ok(w) => {
                    let model = w.model.clone();
                    return Ok((WorkerStt { dir: dir.to_path_buf(), w: Mutex::new(Some(Arc::new(w))), fallback: Mutex::new(None) }, model));
                }
                Err(e) => {
                    crate::diag::event("stt_worker", serde_json::json!({"action": "start_failed", "err": e}));
                    last = e;
                }
            }
        }
        Err(last)
    }

    fn get(&self) -> Result<Arc<Worker>, String> {
        let mut g = self.w.lock();
        if let Some(w) = g.as_ref().filter(|w| w.is_alive()) {
            return Ok(w.clone());
        }
        let w = Arc::new(Worker::spawn(&self.dir)?);
        *g = Some(w.clone());
        Ok(w)
    }

    pub fn transcribe(&self, ch: u8, samples: &[f32]) -> String {
        if let Some(f) = self.fallback.lock().clone() {
            return f.transcribe(samples);
        }
        let timeout = Duration::from_secs_f32(30.0 + samples.len() as f32 / 16_000.0 * 4.0);
        for _ in 0..2 {
            let Ok(w) = self.get() else { continue };
            match w.request(ch, samples, timeout) {
                Ok((text, _)) => return text,
                Err(e) => {
                    crate::diag::event("stt_worker", serde_json::json!({"action": "crash", "pid": w.pid, "err": e}));
                    w.kill();
                }
            }
        }
        eprintln!("[stt] worker failed twice, decoding in-process");
        match stt::load(&self.dir) {
            Ok(m) => {
                let m = Arc::new(m);
                let t = m.transcribe(samples);
                *self.fallback.lock() = Some(m);
                *self.w.lock() = None;
                t
            }
            Err(_) => String::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn frame_roundtrip() {
        let f = encode_frame(KIND_SEG, 7, 1, &[0.5, -1.0, 0.25]);
        let n = u32::from_le_bytes(f[..4].try_into().unwrap()) as usize;
        assert_eq!(n, f.len() - 4);
        let (k, id, ch, s) = decode_frame(&f[4..]).unwrap();
        assert_eq!((k, id, ch), (KIND_SEG, 7, 1));
        assert_eq!(s, vec![0.5, -1.0, 0.25]);
        assert!(decode_frame(&[0, 1]).is_none());
    }
}
