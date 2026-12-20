//! `adsum --selftest`: capture 3 s mic + 3 s loopback, one screen frame, STT if a model exists.
//! Never calls the Claude API. Prints to the parent console.
use crate::{audio, stt, vision};
use std::time::{Duration, Instant};

fn rms(s: &[f32]) -> f32 {
    if s.is_empty() { 0.0 } else { (s.iter().map(|v| v * v).sum::<f32>() / s.len() as f32).sqrt() }
}

pub fn run() {
    #[cfg(windows)]
    unsafe {
        let _ = windows::Win32::System::Console::AttachConsole(windows::Win32::System::Console::ATTACH_PARENT_PROCESS);
    }
    if std::env::var("ADSUM_SELFTEST_PIPE").is_ok() { return pipeline(); }
    if let Ok(d) = std::env::var("ADSUM_SELFTEST_WORKER") { return worker_probe(&d); }
    if let Ok(d) = std::env::var("ADSUM_SELFTEST_MEM") { return mem_probe(&d); }
    if let Ok(d) = std::env::var("ADSUM_SELFTEST_RECHECK") { return recheck_probe(&d); }
    println!("== Adsum selftest ==");
    let mic = audio::Channel::new("mic");
    let sys = audio::Channel::new("system");
    let m = audio::start(mic.clone(), false, None);
    let s = audio::start(sys.clone(), true, None);
    println!("mic start: {:?}   loopback start: {:?}", m, s);
    // ADSUM_SELFTEST_SECS: capture length; when set, the caller supplies the audio (no tada.wav).
    let secs: u64 = std::env::var("ADSUM_SELFTEST_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(0);
    if secs == 0 {
        // play a Windows sound so loopback has something to hear
        let _ = std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", "Start-Sleep -Milliseconds 300; (New-Object Media.SoundPlayer 'C:\\Windows\\Media\\tada.wav').PlaySync()"])
            .spawn();
    }
    std::thread::sleep(Duration::from_secs(if secs == 0 { 5 } else { secs }));
    mic.stop();
    sys.stop();
    let (ms, ss) = (mic.snapshot(), sys.snapshot());
    println!("mic:      {} samples ({:.2}s @16k)  RMS {:.5}", ms.len(), ms.len() as f32 / 16000.0, rms(&ms));
    println!("loopback: {} samples ({:.2}s @16k)  RMS {:.5}  (tada.wav played)", ss.len(), ss.len() as f32 / 16000.0, rms(&ss));

    match vision::capture_foreground() {
        Ok((img, title, app)) => {
            println!("screen: window '{}' ({})", title, app);
            let t = Instant::now();
            let ocr = vision::ocr(&img);
            let ocr_ms = t.elapsed().as_millis();
            let red = vision::reduce_jpeg(&img, 1280, 75);
            if let Ok(((w, h), jpeg)) = red {
                println!(
                    "  original {}x{} ({:.1} MB raw RGBA) -> {}x{}, JPEG {} KB, est image tokens ~{}",
                    img.width(), img.height(), (img.width() * img.height() * 4) as f32 / 1e6, w, h, jpeg.len() / 1024, w * h / 750
                );
            }
            match ocr {
                Ok(t) => println!("  OCR {} ms, {} chars: {:?}", ocr_ms, t.len(), t.chars().take(200).collect::<String>()),
                Err(e) => println!("  OCR error: {e}"),
            }
        }
        Err(e) => println!("screen error: {e}"),
    }

    // ADSUM_MODELS_DIR (dev only) overrides the installed models folder.
    let dir = stt::models_dir();
    match dir.and_then(|d| stt::find_model(&d)) {
        None => println!("STT: model not installed (skipped)"),
        Some(p) => match { let t = Instant::now(); let m = stt::load(&p); println!("STT load {:.2}s from {}", t.elapsed().as_secs_f32(), p.display()); m } {
            Err(e) => println!("STT load error: {e}"),
            Ok(model) => {
                // ADSUM_SELFTEST_WAV: a 16 kHz mono 16-bit WAV to transcribe as well (speaker-independent test).
                let wav = std::env::var("ADSUM_SELFTEST_WAV").ok().and_then(|f| read_wav_16k_mono(&f)).unwrap_or_default();
                // ADSUM_DENOISE=1: GTCRN speech enhancement before STT (timed separately, counted in RTF).
                let den = if stt::denoise_enabled() {
                    let t = Instant::now();
                    match stt::Denoiser::load() {
                        Ok(d) => { println!("DENOISE load {:.2}s", t.elapsed().as_secs_f32()); Some(d) }
                        Err(e) => { println!("DENOISE load error: {e}"); None }
                    }
                } else { None };
                let wav_only = std::env::var("ADSUM_SELFTEST_WAV_ONLY").is_ok();
                for (name, buf) in [("mic", &ms), ("loopback", &ss), ("wav", &wav)] {
                    if buf.is_empty() || (wav_only && name != "wav") { continue; }
                    let t = Instant::now();
                    let dn;
                    let buf: &[f32] = match &den { Some(d) => { dn = d.run(buf); &dn } None => buf };
                    let dn_s = t.elapsed().as_secs_f32();
                    let (txt, note) = model.transcribe_info(buf);
                    let el = t.elapsed().as_secs_f32();
                    let dur = buf.len() as f32 / 16000.0;
                    println!("STT {}: {:?}  decode {:.2}s for {:.2}s audio, RTF {:.3} (denoise {:.2}s)", name, txt, el, dur, el / dur.max(0.001), dn_s);
                    if let Some(n) = note { println!("STT {} {}", name, n); }
                }
            }
        },
    }
}

/// Minimal reader for 16 kHz mono 16-bit PCM WAV: finds the "data" chunk, returns f32 samples.
fn read_wav_16k_mono(path: &str) -> Option<Vec<f32>> {
    let b = std::fs::read(path).ok()?;
    let mut i = 12;
    while i + 8 <= b.len() {
        let id = &b[i..i + 4];
        let len = u32::from_le_bytes(b[i + 4..i + 8].try_into().ok()?) as usize;
        if id == b"data" {
            let end = (i + 8 + len).min(b.len());
            return Some(b[i + 8..end].chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0).collect());
        }
        i += 8 + len + (len & 1);
    }
    None
}


/// Process private bytes (MB).
pub fn private_mb() -> f64 {
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
    use windows::Win32::System::Threading::GetCurrentProcess;
    unsafe {
        let mut c = PROCESS_MEMORY_COUNTERS_EX::default();
        c.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        let _ = GetProcessMemoryInfo(GetCurrentProcess(), &mut c as *mut _ as *mut PROCESS_MEMORY_COUNTERS, c.cb);
        c.PrivateUsage as f64 / 1048576.0
    }
}

/// ADSUM_SELFTEST_WORKER=<model folder>: main-process memory idle / with the worker / after it is dropped, and segment
/// latency worker vs in-process (ADSUM_SELFTEST_WAV, ADSUM_SELFTEST_N runs, default 5).
pub fn worker_probe(dir: &str) {
    let wav = std::env::var("ADSUM_SELFTEST_WAV").ok().and_then(|f| read_wav_16k_mono(&f)).unwrap_or_default();
    let n: usize = std::env::var("ADSUM_SELFTEST_N").ok().and_then(|s| s.parse().ok()).unwrap_or(5);
    let seg = &wav[..wav.len().min(16_000 * 6)];
    println!("main idle: {} MB", crate::diag::private_mb());
    let p = std::path::Path::new(dir);
    let t = Instant::now();
    let m = match stt::load_managed(p) { Ok(m) => m, Err(e) => { println!("load error {e}"); return; } };
    println!("worker load {:.2}s", t.elapsed().as_secs_f32());
    let mut lat = vec![];
    let mut txt = String::new();
    for _ in 0..n { let t = Instant::now(); txt = m.transcribe(seg); lat.push(t.elapsed().as_millis()); }
    println!("worker text: {txt}");
    println!("worker latencies ms {lat:?}; main {} MB", crate::diag::private_mb());
    drop(m);
    std::thread::sleep(Duration::from_secs(3));
    println!("main after worker dropped: {} MB", crate::diag::private_mb());
    let t = Instant::now();
    let m = stt::load(p).unwrap();
    println!("inproc load {:.2}s", t.elapsed().as_secs_f32());
    let mut lat = vec![];
    for _ in 0..n { let t = Instant::now(); txt = m.transcribe(seg); lat.push(t.elapsed().as_millis()); }
    println!("inproc text: {txt}");
    println!("inproc latencies ms {lat:?}; main {} MB", crate::diag::private_mb());
    drop(m);
    std::thread::sleep(Duration::from_secs(3));
    println!("main after inproc dropped: {} MB", crate::diag::private_mb());
}

/// ADSUM_SELFTEST_MEM=<model folder>: load, decode ADSUM_SELFTEST_WAV once, then sample private bytes for ADSUM_SELFTEST_HOLD s.
pub fn mem_probe(dir: &str) {
    let wav = std::env::var("ADSUM_SELFTEST_WAV").ok().and_then(|f| read_wav_16k_mono(&f)).unwrap_or_default();
    let hold: u64 = std::env::var("ADSUM_SELFTEST_HOLD").ok().and_then(|s| s.parse().ok()).unwrap_or(20);
    let before = private_mb();
    let t = Instant::now();
    let m = match stt::load(std::path::Path::new(dir)) { Ok(m) => m, Err(e) => { println!("load error {e}"); return; } };
    let load = t.elapsed().as_secs_f32();
    let after_load = private_mb();
    let t = Instant::now();
    let chunk: usize = std::env::var("ADSUM_SELFTEST_CHUNK").ok().and_then(|s| s.parse::<usize>().ok()).map(|s| s * 16000).unwrap_or(usize::MAX);
    let txt: String = wav.chunks(chunk.min(wav.len().max(1))).map(|c| m.transcribe(c)).collect::<Vec<_>>().join(" ");
    let el = t.elapsed().as_secs_f32();
    let dur = wav.len() as f32 / 16000.0;
    let mut peak = private_mb();
    println!("threads={} load {load:.2}s  private before {before:.0} MB, after load {after_load:.0} MB, decode {el:.2}s for {dur:.1}s audio (RTF {:.3}), {} chars", std::env::var("ADSUM_STT_THREADS").unwrap_or("default".into()), el / dur.max(0.01), txt.len());
    let mut samples = vec![];
    for _ in 0..hold / 2 {
        std::thread::sleep(Duration::from_secs(2));
        let p = private_mb();
        peak = peak.max(p);
        samples.push(p);
    }
    println!("  steady (last sample) {:.0} MB, peak {:.0} MB, samples {:?}", samples.last().copied().unwrap_or(0.0), peak, samples.iter().map(|v| *v as i64).collect::<Vec<_>>());
}

/// ADSUM_SELFTEST_RECHECK=<parakeet folder>: re-check latency on the last 30 s of ADSUM_SELFTEST_WAV (as the Me channel).
pub fn recheck_probe(dir: &str) {
    let wav = std::env::var("ADSUM_SELFTEST_WAV").ok().and_then(|f| read_wav_16k_mono(&f)).unwrap_or_default();
    let tail: Vec<f32> = wav[wav.len().saturating_sub(30 * 16000)..].to_vec();
    let m0 = private_mb();
    let t = Instant::now();
    match crate::engine::recheck_core(std::path::Path::new(dir), &[("Me", tail.clone())]) {
        Ok((out, load, dec)) => println!("recheck {:.1}s audio: total {:.2}s = load {load:.2}s + decode {dec:.2}s; private {m0:.0} MB before; text: {:?}", tail.len() as f32 / 16000.0, t.elapsed().as_secs_f32(), out),
        Err(e) => println!("recheck error {e}"),
    }
    std::thread::sleep(Duration::from_secs(2));
    println!("private after unload {:.0} MB", private_mb());
}

/// ADSUM_SELFTEST_PIPE=1 (+ ADSUM_MODELS_DIR on an EMPTY folder, ADSUM_TIER_TIMESCALE=10): the real engine end to end,
/// no audio device: auto-download tiny, feed clean then noisy-mic audio (-> base), then clean again (-> tiny).
pub fn pipeline() {
    use std::sync::mpsc::channel;
    let st = crate::new_state();
    st.flags.lock().mic = true;
    let t0 = Instant::now();
    crate::engine::ensure_stt(&None, &st);
    let mut last = String::new();
    while st.slot.lock().is_none() {
        let s = st.stt_status.lock().clone();
        if s != last && t0.elapsed().as_millis() % 1 == 0 {
            println!("[{:6.1}s] status: {s}", t0.elapsed().as_secs_f32());
            last = s;
        }
        if t0.elapsed().as_secs() > 900 { println!("timeout"); return; }
        std::thread::sleep(Duration::from_millis(200));
    }
    println!("[{:6.1}s] model ready: {}  (private {:.0} MB)", t0.elapsed().as_secs_f32(), st.stt_status.lock(), private_mb());
    crate::engine::ensure_monitor(&None, &st);
    let (tx, rx) = channel();
    crate::stt::spawn_segmenter("Me", rx, st.slot.clone(), st.mic_meter.clone(), |w, t| println!("   {w}: {t}"));
    let root = std::env::var("ADSUM_SELFTEST_ROOT").unwrap_or_else(|_| ".models".into());
    let clip = |p: &str| read_wav_16k_mono(&format!("{root}/{p}")).unwrap_or_default();
    let (clean, noisy) = (clip("speech-sample.wav"), clip("noise/babble5.wav"));
    let phases: Vec<(&str, &Vec<f32>, u32)> = vec![("clean", &clean, 1), ("noisy babble 5 dB", &noisy, 3), ("clean", &clean, 3)];
    let start = Instant::now();
    let mut ticks = 0u32;
    for (name, wav, passes) in phases {
        println!("--- phase: {name} x{passes} at {:.0}s", start.elapsed().as_secs_f32());
        for _ in 0..passes {
            for c in wav.chunks(1600) {
                let _ = tx.send(c.to_vec());
                std::thread::sleep(Duration::from_millis(100));
                ticks += 1;
                if ticks % 20 == 0 {
                    println!("   t={:.0}s tier={:?} snr={:?} status={}", start.elapsed().as_secs_f32(), st.eng_tier(), st.mic_meter.get().map(|v| (v * 10.0).round() / 10.0), st.stt_status.lock());
                }
            }
        }
    }
    println!("done; private {:.0} MB", private_mb());
}
