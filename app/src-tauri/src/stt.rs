//! Local speech-to-text through sherpa-onnx (official `sherpa-onnx` crate) + energy VAD.
//! Models are loaded from <app_local_data_dir>/models/<dir>; nothing is downloaded here.
use sherpa_onnx::{
    OfflineRecognizer, OfflineRecognizerConfig, OfflineSpeechDenoiser, OfflineSpeechDenoiserConfig, OnlineRecognizer,
    OnlineRecognizerConfig,
};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use parking_lot::Mutex;
use std::sync::Arc;

/// Shared slot holding the current recognizer; segmenters read it per segment so it can be hot-swapped.
pub type Slot = Arc<Mutex<Option<Arc<Stt>>>>;

/// Threads per recognizer: ADSUM_STT_THREADS (dev) else the tuned default.
fn threads(moonshine: bool) -> i32 {
    std::env::var("ADSUM_STT_THREADS").ok().and_then(|s| s.parse().ok()).unwrap_or(if moonshine { 1 } else { 2 })
}

/// onnxruntime options sherpa reads from "cpu:<file>". Without the memory pool each model holds about 20% less with
/// the same output; without spinning, idle threads stop burning CPU between operations.
const ORT_OPTIONS: &str = "EnableCpuMemArena=0\nEnableMemPattern=0\nSessionConfig.session.intra_op.allow_spinning=0\n";

/// Provider string: ADSUM_STT_PROVIDER (dev), else the CPU with ORT_OPTIONS.
fn provider() -> String {
    if let Ok(p) = std::env::var("ADSUM_STT_PROVIDER") {
        return p;
    }
    let file = models_dir().map(|d| d.join("ort-cpu.cfg"));
    // sherpa ends the process if it cannot open the file, and opens it by a narrow path: ASCII and present, or plain cpu
    match file.as_ref().and_then(|f| f.to_str().filter(|s| s.is_ascii()).map(|s| (f, s))) {
        Some((f, s)) if std::fs::read_to_string(f).is_ok_and(|t| t == ORT_OPTIONS) || std::fs::write(f, ORT_OPTIONS).is_ok() => format!("cpu:{s}"),
        _ => "cpu".into(),
    }
}

enum Engine {
    Offline(OfflineRecognizer),
    /// Streaming transducer (e.g. Zipformer): audio is fed in chunks.
    Online(OnlineRecognizer),
    /// Recognizer living in a child process (`sttw`), so its memory goes back to the OS when dropped.
    Worker(crate::sttw::WorkerStt),
}

/// Load for the app: in a worker process unless ADSUM_STT_INPROC=1 or the worker cannot start (two tries).
pub fn load_managed(dir: &Path) -> Result<Stt, String> {
    if std::env::var("ADSUM_STT_INPROC").map(|v| v == "1").unwrap_or(false) {
        return load(dir);
    }
    match crate::sttw::WorkerStt::start(dir) {
        Ok((w, model_name)) => Ok(Stt { rec: Engine::Worker(w), model_name }),
        Err(e) => {
            eprintln!("[stt] worker failed to start ({e}); loading in-process");
            crate::diag::event("stt_worker", serde_json::json!({"action": "fallback_inproc", "err": e}));
            load(dir)
        }
    }
}

pub struct Stt {
    rec: Engine,
    pub model_name: String,
}

/// Optional GTCRN speech-enhancement pass applied to audio before STT.
pub struct Denoiser(OfflineSpeechDenoiser);

impl Denoiser {
    /// Loads gtcrn_simple.onnx from ADSUM_DENOISE_MODEL, else <models_dir>/gtcrn_simple.onnx.
    pub fn load() -> Result<Denoiser, String> {
        let path = std::env::var("ADSUM_DENOISE_MODEL")
            .map(PathBuf::from)
            .ok()
            .or_else(|| models_dir().map(|d| d.join("gtcrn_simple.onnx")))
            .ok_or("no denoiser model path")?;
        let mut cfg = OfflineSpeechDenoiserConfig::default();
        cfg.model.gtcrn.model = Some(path.to_string_lossy().into_owned());
        cfg.model.num_threads = 1;
        OfflineSpeechDenoiser::create(&cfg).map(Denoiser).ok_or_else(|| format!("failed to load denoiser {}", path.display()))
    }

    pub fn run(&self, samples: &[f32]) -> Vec<f32> {
        let sr = self.0.sample_rate();
        let out = self.0.run(samples, 16_000);
        if sr != 16_000 {
            eprintln!("denoiser sample rate {sr} != 16000");
        }
        out.samples
    }
}

/// `ADSUM_DENOISE=1` turns the denoiser on (benchmark switch).
pub fn denoise_enabled() -> bool {
    std::env::var("ADSUM_DENOISE").map(|v| v == "1").unwrap_or(false)
}

/// Models folder: ADSUM_MODELS_DIR (dev only) or %LOCALAPPDATA%\com.adsum.app\models.
pub fn models_dir() -> Option<PathBuf> {
    std::env::var("ADSUM_MODELS_DIR")
        .map(PathBuf::from)
        .or_else(|_| std::env::var("LOCALAPPDATA").map(|l| PathBuf::from(l).join("com.adsum.app").join("models")))
        .ok()
}

/// A sub-directory of `models_dir` that holds a tokens.txt. Preference (from the 2026-12-19 office-noise
/// benchmark): ADSUM_STT_MODEL substring if set, then moonshine-tiny (default tier), moonshine-base, parakeet, any.
pub fn find_model(models_dir: &Path) -> Option<PathBuf> {
    let v: Vec<PathBuf> = std::fs::read_dir(models_dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir() && p.join("tokens.txt").exists())
        .collect();
    let name = |p: &PathBuf| p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    let wanted = std::env::var("ADSUM_STT_MODEL").ok().map(|s| s.to_lowercase());
    let order: Vec<String> = wanted.into_iter().chain(["moonshine-tiny", "moonshine-base", "parakeet"].map(String::from)).collect();
    order.iter().find_map(|w| v.iter().find(|p| name(p).contains(w.as_str())).cloned()).or_else(|| v.into_iter().next())
}

fn pick(dir: &Path, names: &[&str]) -> Option<String> {
    names.iter().map(|n| dir.join(n)).find(|p| p.exists()).map(|p| p.to_string_lossy().into_owned())
}

/// First file in `dir` whose name starts with `prefix` and ends in .onnx, preferring int8.
fn pick_prefixed(dir: &Path, prefix: &str) -> Option<String> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let n = p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
            n.starts_with(prefix) && n.ends_with(".onnx")
        })
        .collect();
    v.sort_by_key(|p| !p.to_string_lossy().contains("int8"));
    v.first().map(|p| p.to_string_lossy().into_owned())
}

/// Streaming transducer layout: encoder-*.onnx / decoder-*.onnx / joiner-*.onnx (dash, not dot).
fn load_online(dir: &Path) -> Option<Result<Stt, String>> {
    let (e, d, j) = (pick_prefixed(dir, "encoder-")?, pick_prefixed(dir, "decoder-")?, pick_prefixed(dir, "joiner-")?);
    let mut cfg = OnlineRecognizerConfig::default();
    let mc = &mut cfg.model_config;
    mc.tokens = pick(dir, &["tokens.txt"]);
    mc.num_threads = threads(false);
    mc.provider = Some(provider());
    mc.transducer.encoder = Some(e);
    mc.transducer.decoder = Some(d);
    mc.transducer.joiner = Some(j);
    cfg.decoding_method = Some("greedy_search".into());
    cfg.enable_endpoint = false;
    let name = dir.file_name().unwrap_or_default().to_string_lossy().into_owned();
    Some(OnlineRecognizer::create(&cfg).map(|r| Stt { rec: Engine::Online(r), model_name: name }).ok_or_else(|| "sherpa failed to create online recognizer".into()))
}

pub fn load(dir: &Path) -> Result<Stt, String> {
    if let Some(r) = load_online(dir) {
        return r;
    }
    let mut cfg = OfflineRecognizerConfig::default();
    let mc = &mut cfg.model_config;
    mc.tokens = pick(dir, &["tokens.txt"]);
    mc.num_threads = threads(false);
    mc.provider = Some(provider());
    if let (Some(e), Some(d), Some(j)) = (
        pick(dir, &["encoder.int8.onnx", "encoder.onnx"]),
        pick(dir, &["decoder.int8.onnx", "decoder.onnx"]),
        pick(dir, &["joiner.int8.onnx", "joiner.onnx"]),
    ) {
        // Parakeet TDT (NeMo transducer)
        mc.transducer.encoder = Some(e);
        mc.transducer.decoder = Some(d);
        mc.transducer.joiner = Some(j);
        mc.model_type = Some("nemo_transducer".into());
        cfg.decoding_method = Some("greedy_search".into());
    } else if let Some(pre) = pick(dir, &["preprocess.onnx"]) {
        // Moonshine v1 layout
        mc.num_threads = threads(true); // 1 thread: 40% of the CPU time of 2, a segment takes about 1.3x as long
        mc.moonshine.preprocessor = Some(pre);
        mc.moonshine.encoder = pick(dir, &["encode.int8.onnx", "encode.onnx"]);
        mc.moonshine.uncached_decoder = pick(dir, &["uncached_decode.int8.onnx", "uncached_decode.onnx"]);
        mc.moonshine.cached_decoder = pick(dir, &["cached_decode.int8.onnx", "cached_decode.onnx"]);
    } else {
        return Err("unrecognised model layout (need Parakeet transducer or Moonshine files)".into());
    }
    let rec = OfflineRecognizer::create(&cfg).ok_or("sherpa failed to create recognizer")?;
    Ok(Stt { rec: Engine::Offline(rec), model_name: dir.file_name().unwrap_or_default().to_string_lossy().into_owned() })
}

impl Stt {
    pub fn transcribe(&self, samples: &[f32]) -> String {
        self.transcribe_info(samples).0
    }

    /// Transcript plus, for streaming models, a note on partial-result latency.
    pub fn transcribe_info(&self, samples: &[f32]) -> (String, Option<String>) {
        match &self.rec {
            Engine::Worker(w) => (w.transcribe(0, samples), None),
            Engine::Offline(rec) => {
                let parts: Vec<String> = split_at_pauses(samples)
                    .into_iter()
                    .filter_map(|c| {
                        let s = rec.create_stream();
                        s.accept_waveform(16_000, c);
                        rec.decode(&s);
                        s.get_result().map(|r| r.text.trim().to_string()).filter(|t| !t.is_empty())
                    })
                    .collect();
                (parts.join(" "), None)
            }
            Engine::Online(rec) => {
                // Feed 100 ms chunks, decode whenever ready; track when text first appears and how long each chunk takes.
                const CHUNK: usize = 1600;
                let s = rec.create_stream();
                let (mut first_audio_s, mut max_chunk_ms, mut sum_chunk_ms, mut n) = (None, 0f32, 0f32, 0u32);
                let mut fed = 0usize;
                for c in samples.chunks(CHUNK) {
                    let t = std::time::Instant::now();
                    s.accept_waveform(16_000, c);
                    while rec.is_ready(&s) {
                        rec.decode(&s);
                    }
                    let ms = t.elapsed().as_secs_f32() * 1000.0;
                    max_chunk_ms = max_chunk_ms.max(ms);
                    sum_chunk_ms += ms;
                    n += 1;
                    fed += c.len();
                    if first_audio_s.is_none() && rec.get_result(&s).map(|r| !r.text.trim().is_empty()).unwrap_or(false) {
                        first_audio_s = Some(fed as f32 / 16000.0);
                    }
                }
                s.accept_waveform(16_000, &vec![0f32; 8000]); // tail padding flushes the last tokens
                s.input_finished();
                while rec.is_ready(&s) {
                    rec.decode(&s);
                }
                let text = rec.get_result(&s).map(|r| r.text.trim().to_string()).unwrap_or_default();
                let note = format!(
                    "streaming: first partial after {:.2}s of audio, per-100ms-chunk compute avg {:.1} ms / max {:.1} ms",
                    first_audio_s.unwrap_or(-1.0),
                    sum_chunk_ms / n.max(1) as f32,
                    max_chunk_ms
                );
                (text, Some(note))
            }
        }
    }
}

/// Pieces of at most 8 s, cut at the quietest 100 ms after the 5 s mark. onnxruntime keeps memory in proportion to
/// the longest audio it has decoded: 30 s at once costs Moonshine Tiny ~590 MB against ~210 MB.
fn split_at_pauses(samples: &[f32]) -> Vec<&[f32]> {
    const MAX: usize = 8 * 16_000;
    const MIN: usize = 5 * 16_000;
    const WIN: usize = 1600;
    let mut out = Vec::new();
    let mut rest = samples;
    while rest.len() > MAX {
        let energy = |i: usize| rest[i..i + WIN].iter().map(|v| v * v).sum::<f32>();
        let cut = (MIN..=MAX - WIN).step_by(WIN).min_by(|a, b| energy(*a).total_cmp(&energy(*b))).unwrap_or(MAX - WIN) + WIN / 2;
        out.push(&rest[..cut]);
        rest = &rest[cut..];
    }
    out.push(rest);
    out
}

#[cfg(test)]
mod split_tests {
    use super::split_at_pauses;

    #[test]
    fn long_audio_is_cut_at_the_pause_and_nothing_is_lost() {
        let mut a = vec![0.5f32; 20 * 16_000];
        a[6 * 16_000..6 * 16_000 + 3200].fill(0.0);
        let parts = split_at_pauses(&a);
        assert!(parts.iter().all(|p| p.len() <= 8 * 16_000));
        assert_eq!(parts.iter().map(|p| p.len()).sum::<usize>(), a.len());
        assert!((6 * 16_000..6 * 16_000 + 3200).contains(&parts[0].len()));
        assert_eq!(split_at_pauses(&a[..16_000]).len(), 1);
    }
}

/// Shared, smoothed SNR (dB) of one channel; None until there is enough speech + noise data, or when stale.
#[derive(Default)]
pub struct Meter(Mutex<Option<f32>>);
impl Meter {
    pub fn get(&self) -> Option<f32> {
        *self.0.lock()
    }
    pub fn set(&self, v: Option<f32>) {
        *self.0.lock() = v;
    }
}

/// Running SNR estimate. The energy VAD alone is biased in babble (it only sees the quiet frames as "noise" and the
/// loud ones as "speech"), so the level spread of the last ~15 s of 30 ms frames is used instead:
/// P90 (speech + noise) vs P10 (noise floor), minus a 6.5 dB offset calibrated on the benchmark clips
/// (babble 10 dB -> ~9.6, babble 5 dB -> ~5.3, clean -> 40+). Smoothed; None when there has been no speech for ~20 s.
pub struct Snr {
    ring: std::collections::VecDeque<f32>,
    n: u32,
    since_speech: u32,
    speech_n: u32,
    db: Option<f32>,
}

impl Snr {
    pub fn new() -> Self {
        Self { ring: Default::default(), n: 0, since_speech: 0, speech_n: 0, db: None }
    }
    /// One 30 ms frame of power (rms^2); `speech` = VAD decision.
    pub fn frame(&mut self, p: f32, speech: bool) {
        self.ring.push_back(p.max(1e-10));
        if self.ring.len() > 500 {
            self.ring.pop_front();
        }
        self.since_speech += 1;
        if speech {
            self.since_speech = 0;
            self.speech_n += 1;
        }
        self.n += 1;
        if self.n % 10 != 0 || self.ring.len() < 100 || self.speech_n < 30 {
            return;
        }
        let mut v: Vec<f32> = self.ring.iter().copied().collect();
        v.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let (lo, hi) = (v[v.len() / 10], v[v.len() * 9 / 10]);
        let inst = (10.0 * (hi / lo).log10() - 6.5).clamp(-5.0, 60.0);
        self.db = Some(match self.db {
            None => inst,
            Some(d) => d + (inst - d) * 0.1,
        });
    }
    /// Smoothed dB, None if no speech for ~20 s (stale).
    pub fn db(&self) -> Option<f32> {
        if self.since_speech > 20 * 1000 / 30 { None } else { self.db }
    }
}

/// Energy VAD + segment decoder. Runs until `rx` is closed (stream dropped).
/// Frame 30 ms; speech starts above max(0.008, 3x noise floor); a segment ends after 600 ms of
/// silence (200 ms once past 5 s) or 8 s of speech. The recognizer is read from `slot` at every segment, so it can be swapped live;
/// segments are skipped while the slot is empty (model downloading).
pub fn spawn_segmenter(
    who: &'static str,
    rx: Receiver<Vec<f32>>,
    slot: Slot,
    meter: Arc<Meter>,
    on_line: impl Fn(&'static str, String) + Send + 'static,
) {
    spawn_segmenter_timed(who, rx, slot, meter, move |w, t, _, _| on_line(w, t));
}

/// Same, but the callback also gets the segment's start and end instants (the segment is cut when speech ends).
pub fn spawn_segmenter_timed(
    who: &'static str,
    rx: Receiver<Vec<f32>>,
    slot: Slot,
    meter: Arc<Meter>,
    on_line: impl Fn(&'static str, String, std::time::Instant, std::time::Instant) + Send + 'static,
) {
    std::thread::Builder::new()
        .name(format!("stt-{who}"))
        .spawn(move || {
            const FRAME: usize = 480;
            const END_SILENCE: usize = 20; // frames
            const MAX_FRAMES: usize = 8 * 1000 / 30; // hard cap: Moonshine memory grows with segment length (see notes)
            const SOFT_FRAMES: usize = 5 * 1000 / 30; // after 5 s, cut at the first short pause
            const PREROLL: usize = 6;
            let mut pending: Vec<f32> = Vec::new();
            let mut preroll: std::collections::VecDeque<Vec<f32>> = Default::default();
            let mut seg: Vec<f32> = Vec::new();
            let (mut in_speech, mut sil, mut nframes, mut tick) = (false, 0usize, 0usize, 0u32);
            let mut noise = 0.003f32;
            let mut snr = Snr::new();
            // the model in use when speech started: still there for the last utterance if audio is switched off
            let mut held: Option<Arc<Stt>> = None;
            let flush = |seg: &mut Vec<f32>, held: Option<Arc<Stt>>| {
                if seg.len() > 16_000 / 3 {
                    let end = std::time::Instant::now();
                    let start = end.checked_sub(std::time::Duration::from_secs_f32(seg.len() as f32 / 16_000.0)).unwrap_or(end);
                    let cur = slot.lock().clone().or(held);
                    let dur = seg.len() as f32 / 16_000.0;
                    if crate::diag::dev_on() {
                        crate::diag::dev_blob(&format!("audio-{who}"), "wav", &crate::diag::wav16(seg));
                    }
                    if let Some(stt) = cur {
                        let t0 = std::time::Instant::now();
                        let t = stt.transcribe(seg);
                        let secs = t0.elapsed().as_secs_f32();
                        crate::diag::event("seg", serde_json::json!({"who": who, "dur_s": (dur * 100.0).round() / 100.0, "stt_ms": (secs * 1000.0).round(), "rtf": ((secs / dur.max(0.01)) * 1000.0).round() / 1000.0, "chars": t.chars().count(), "model": stt.model_name}));
                        crate::autopilot::note_segment(who, dur, &t);
                        if !t.is_empty() {
                            on_line(who, t, start, end);
                        }
                    } else {
                        crate::diag::event("seg_skipped", serde_json::json!({"who": who, "dur_s": dur, "why": "no model loaded"}));
                    }
                }
                seg.clear();
            };
            loop {
                let chunk = if in_speech {
                    match rx.recv_timeout(std::time::Duration::from_millis(700)) {
                        Ok(c) => c,
                        // loopback sends nothing while the PC is silent: end the utterance anyway
                        Err(RecvTimeoutError::Timeout) => {
                            flush(&mut seg, held.take());
                            in_speech = false;
                            sil = 0;
                            nframes = 0;
                            pending.clear();
                            continue;
                        }
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                } else {
                    match rx.recv() {
                        Ok(c) => c,
                        Err(_) => break,
                    }
                };
                pending.extend(chunk);
                while pending.len() >= FRAME {
                    let f: Vec<f32> = pending.drain(..FRAME).collect();
                    let rms = (f.iter().map(|v| v * v).sum::<f32>() / FRAME as f32).sqrt();
                    let thr = (noise * 3.0).max(0.008);
                    snr.frame(rms * rms, rms > thr);
                    crate::autopilot::note_vad(who, rms > thr);
                    tick += 1;
                    if tick % 10 == 0 {
                        meter.set(snr.db());
                    }
                    if tick % 333 == 0 {
                        crate::diag::event("snr", serde_json::json!({"who": who, "db": snr.db().map(|v| (v * 10.0).round() / 10.0), "noise_floor": (noise * 10000.0).round() / 10000.0}));
                    }
                    if rms > thr {
                        if !in_speech {
                            in_speech = true;
                            held = slot.lock().clone();
                            crate::diag::event("vad_start", serde_json::json!({"who": who}));
                            for p in preroll.drain(..) {
                                seg.extend(p);
                            }
                        }
                        sil = 0;
                        seg.extend(&f);
                        nframes += 1;
                    } else {
                        if !in_speech {
                            noise = noise * 0.95 + rms * 0.05;
                            preroll.push_back(f);
                            if preroll.len() > PREROLL {
                                preroll.pop_front();
                            }
                        } else {
                            sil += 1;
                            seg.extend(&f);
                            nframes += 1;
                        }
                    }
                    if in_speech && (sil >= if nframes > SOFT_FRAMES { 7 } else { END_SILENCE } || nframes >= MAX_FRAMES) {
                        flush(&mut seg, held.take());
                        in_speech = false;
                        sil = 0;
                        nframes = 0;
                    }
                }
            }
            if in_speech {
                flush(&mut seg, held.take());
            }
        })
        .ok();
}

