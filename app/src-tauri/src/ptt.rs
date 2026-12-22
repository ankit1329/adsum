//! Push-to-talk: hold the "talk" hotkey, speak a question, release to send it.
//! Captures only that utterance on its own mic channel (the mic sense can stay off) and transcribes it locally with
//! the loaded speech model, or loads one just for this utterance (dropped afterwards). Live partial text is sent to
//! the surface about once a second while the key is held. Events: "ptt" {phase, text, level}.
use crate::AppState;
use serde_json::json;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};

static HELD: AtomicBool = AtomicBool::new(false);
static GEN: AtomicU64 = AtomicU64::new(0);
const MAX_SECS: u64 = 45;

pub fn press(app: &AppHandle) {
    if HELD.swap(true, Ordering::SeqCst) {
        return; // key repeat
    }
    let gen = GEN.fetch_add(1, Ordering::SeqCst) + 1;
    let app = app.clone();
    std::thread::Builder::new().name("ptt".into()).spawn(move || run(&app, gen)).ok();
}

pub fn release() {
    HELD.store(false, Ordering::SeqCst);
}

fn emit(app: &AppHandle, phase: &str, text: &str, level: f32) {
    let _ = app.emit_to("panel", "ptt", json!({"phase": phase, "text": text, "level": level}));
}

/// The last event must not be lost on a surface that is still loading (a cold start).
fn deliver(app: &AppHandle, phase: &str, text: &str) {
    let t = Instant::now();
    if !crate::panel::page_ready() {
        while !crate::panel::page_ready() && t.elapsed() < Duration::from_secs(8) {
            std::thread::sleep(Duration::from_millis(50));
        }
        std::thread::sleep(Duration::from_millis(200)); // its listeners register just after the load
    }
    emit(app, phase, text, 0.0);
}

fn run(app: &AppHandle, gen: u64) {
    let st = app.state::<Arc<AppState>>().inner().clone();
    let t0 = Instant::now();
    crate::panel::show(app);
    crate::diag::event("ptt", json!({"action": "start"}));
    // the model: the one already loaded for the audio senses, or one loaded for this utterance in parallel
    let shared = st.slot.lock().clone();
    let model: Arc<parking_lot::Mutex<Option<Result<Arc<crate::stt::Stt>, String>>>> = Arc::new(parking_lot::Mutex::new(shared.map(Ok)));
    if model.lock().is_none() {
        let m = model.clone();
        std::thread::spawn(move || {
            let r = match crate::stt::models_dir().and_then(|d| crate::stt::find_model(&d)) {
                Some(dir) => crate::stt::load_managed(&dir).map(Arc::new),
                None => Err("No speech model yet: turn on the microphone once to download it.".into()),
            };
            *m.lock() = Some(r);
        });
    }
    let ch = crate::audio::Channel::new("ptt");
    if let Err(e) = crate::audio::start(ch.clone(), false, None) {
        HELD.store(false, Ordering::SeqCst);
        crate::orb::set_ptt(false); // an earlier press may have left it to us
        deliver(app, "error", &format!("Microphone: {e}"));
        return;
    }
    crate::orb::set_ptt(true);
    // give the surface a moment to exist before the first event
    std::thread::sleep(Duration::from_millis(120));
    emit(app, "listening", "", 0.0);
    let mut last_partial = Instant::now();
    let mut partial = String::new();
    while HELD.load(Ordering::SeqCst) && GEN.load(Ordering::SeqCst) == gen && t0.elapsed() < Duration::from_secs(MAX_SECS) {
        std::thread::sleep(Duration::from_millis(80));
        let lv = ch.take_level();
        crate::orb::set_level(lv);
        let n = *ch.total_samples.lock() as usize;
        let ready = matches!(&*model.lock(), Some(Ok(_)));
        if ready && last_partial.elapsed() >= Duration::from_millis(900) && n > crate::audio::SR as usize / 2 {
            let m = model.lock().as_ref().and_then(|r| r.as_ref().ok().cloned());
            if let Some(m) = m {
                partial = m.transcribe(&ch.snapshot()).trim().to_string();
                last_partial = Instant::now();
            }
        }
        emit(app, "partial", &partial, lv);
    }
    ch.stop();
    if GEN.load(Ordering::SeqCst) == gen {
        crate::orb::set_ptt(false); // unless a newer press is already recording
    }
    let samples = ch.snapshot();
    if samples.len() < (crate::audio::SR as usize * 3) / 10 {
        emit(app, "cancel", "", 0.0);
        return;
    }
    emit(app, "transcribing", &partial, 0.0);
    // wait for the model if it is still loading (bounded)
    let w0 = Instant::now();
    while model.lock().is_none() && w0.elapsed() < Duration::from_secs(20) {
        std::thread::sleep(Duration::from_millis(50));
    }
    let res = model.lock().clone();
    match res {
        Some(Ok(m)) => {
            let text = m.transcribe(&samples).trim().to_string();
            crate::diag::event("ptt", json!({"action": "final", "secs": samples.len() as f32 / crate::audio::SR as f32, "took_ms": t0.elapsed().as_millis() as u64, "chars": text.chars().count()}));
            crate::diag::content("ptt", json!({"text": text}));
            if text.is_empty() {
                emit(app, "cancel", "", 0.0);
            } else {
                deliver(app, "final", &text);
            }
        }
        Some(Err(e)) => deliver(app, "error", &e),
        None => deliver(app, "error", "The speech model took too long to load."),
    }
    crate::orb::trim_memory();
}
