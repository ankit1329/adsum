mod ask;
mod audio;
mod engine;
mod models;
mod tiering;
mod usage;
mod files;
mod meeting;
mod orb;
mod selftest;
mod stt;
mod vision;

use parking_lot::Mutex;
use serde::Serialize;
use serde_json::json;
use std::sync::mpsc::channel;
use std::sync::Arc;
use std::time::{Duration, Instant};
use engine::{App, Eng};
use models::Tier;
use tiering::Settings;
use tauri::menu::{Menu, MenuItem};
use tauri::{RunEvent, WebviewUrl, WebviewWindowBuilder, WindowEvent};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Emitter, Manager, PhysicalPosition, State};
use tauri_plugin_global_shortcut::{Code, GlobalShortcutExt, Modifiers, Shortcut, ShortcutState};

#[derive(Default, Clone, Copy, Serialize)]
struct Flags {
    mic: bool,
    sys: bool,
    screen: bool,
    camera: bool,
    files: bool,
}

struct Line {
    at: Instant,
    who: &'static str,
    text: String,
    speaker: Option<String>,
}

pub(crate) struct AppState {
    flags: Mutex<Flags>,
    mic: Arc<audio::Channel>,
    sys: Arc<audio::Channel>,
    slot: stt::Slot,
    mic_meter: Arc<stt::Meter>,
    sys_meter: Arc<stt::Meter>,
    eng: Mutex<Eng>,
    settings: Mutex<Settings>,
    stt_status: Mutex<String>,
    transcript: Mutex<Vec<Line>>,
    last_hash: Mutex<Option<u64>>,
    files: Mutex<Vec<files::FileItem>>,
    last_answer: Mutex<(String, String)>,
}
type St<'a> = State<'a, Arc<AppState>>;

fn orb_name(f: &Flags) -> &'static str {
    let audio = f.mic || f.sys;
    let vision = f.screen || f.camera;
    match (audio, vision) {
        (true, true) => "full",
        (true, false) => "ears",
        (false, true) => if f.camera { "camera" } else { "eyes" },
        _ => "idle",
    }
}

fn tier_id(st: &AppState) -> Option<&'static str> {
    st.eng.lock().current.map(|t| t.id())
}

fn snr_json(st: &AppState) -> serde_json::Value {
    let r = |m: &stt::Meter| m.get().map(|v| (v * 10.0).round() / 10.0);
    json!({"me": r(&st.mic_meter), "them": r(&st.sys_meter)})
}

fn emit_state(app: &AppHandle, st: &AppState) {
    let f = *st.flags.lock();
    let orb = orb_name(&f);
    orb::set(orb);
    let status = st.stt_status.lock().clone();
    let _ = app.emit("state", json!({"flags": f, "orb": orb, "stt": status, "tier": tier_id(st), "snr": snr_json(st)}));
    let tray = match orb { "ears" => "listening", "eyes" | "camera" => "seeing", "full" => "full", _ => "idle" };
    if let Some(t) = app.tray_by_id("main") {
        // tooltip carries model download progress (the native orb has no tooltip)
        let _ = t.set_tooltip(Some(if status.contains("ownload") || status.contains("npack") { format!("Adsum - {status}") } else { "Adsum".to_string() }));
        let bytes: &[u8] = match tray {
            "listening" => include_bytes!("../icons/adsum-tray-listening-dark-taskbar.ico"),
            "seeing" => include_bytes!("../icons/adsum-tray-seeing-dark-taskbar.ico"),
            "full" => include_bytes!("../icons/adsum-tray-full-dark-taskbar.ico"),
            _ => include_bytes!("../icons/adsum-tray-idle-dark-taskbar.ico"),
        };
        if let Ok(img) = tauri::image::Image::from_bytes(bytes) {
            let _ = t.set_icon(Some(img));
        }
    }
}

/// Drop the speech model once no audio sense is on.
fn release_stt(app: &AppHandle, st: &Arc<AppState>) {
    let f = *st.flags.lock();
    if !f.mic && !f.sys && st.slot.lock().take().is_some() {
        {
            let mut e = st.eng.lock();
            e.current = None;
            e.desired = None;
        }
        st.mic_meter.set(None);
        st.sys_meter.set(None);
        *st.stt_status.lock() = "STT idle (loads when audio is on)".into();
        orb::trim_memory();
        emit_state(app, st);
    }
}

fn start_audio(app: &AppHandle, st: &Arc<AppState>, who: &'static str) -> Result<(), String> {
    let ch = if who == "Me" { st.mic.clone() } else { st.sys.clone() };
    let a: App = Some(app.clone());
    engine::ensure_stt(&a, st); // loads, or starts the background download when no model is installed
    let (tx, rx) = channel();
    let (app2, st2) = (app.clone(), st.clone());
    let meter = if who == "Me" { st.mic_meter.clone() } else { st.sys_meter.clone() };
    stt::spawn_segmenter_timed(who, rx, st.slot.clone(), meter, move |who, text, seg_start, seg_end| {
        let speaker = if who == "Them" { meeting::label_for(seg_start, seg_end) } else { None };
        let _ = app2.emit("transcript", json!({"who": who, "text": text, "speaker": speaker}));
        let mut t = st2.transcript.lock();
        t.push(Line { at: Instant::now(), who, text, speaker });
        // self-cleaning: drop anything older than 10 minutes
        t.retain(|l| l.at.elapsed() < Duration::from_secs(600));
    });
    audio::start(ch, who == "Them", Some(tx))?;
    if who == "Them" {
        meeting::start(app);
    }
    engine::ensure_monitor(&a, st);
    Ok(())
}

fn apply_sense(app: &AppHandle, st: &Arc<AppState>, name: &str, on: bool) -> Result<(), String> {
    if !matches!(name, "mic" | "sys" | "screen" | "camera" | "files") {
        return Err(format!("unknown sense {name}"));
    }
    let set = |v: bool| {
        let mut f = st.flags.lock();
        match name {
            "mic" => f.mic = v,
            "sys" => f.sys = v,
            "screen" => f.screen = v,
            "camera" => f.camera = v,
            _ => f.files = v,
        }
    };
    match name {
        "mic" | "sys" => {
            if on {
                set(true); // flag first: the model loader / monitor consult it
                if let Err(e) = start_audio(app, st, if name == "mic" { "Me" } else { "Them" }) {
                    set(false);
                    release_stt(app, st);
                    return Err(e);
                }
            } else {
                if name == "mic" { st.mic.stop() } else { st.sys.stop(); meeting::stop(); }
                set(false);
            }
        }
        _ => set(on),
    }
    release_stt(app, st);
    emit_state(app, st);
    Ok(())
}

pub(crate) fn pause_all(app: &AppHandle, st: &Arc<AppState>) {
    st.mic.stop();
    st.sys.stop();
    meeting::stop();
    *st.flags.lock() = Flags::default();
    release_stt(app, st);
    emit_state(app, st);
}

/// The panel webview exists only while open: created on open, destroyed on close.
pub fn toggle_panel(app: &AppHandle) {
    let app = app.clone();
    std::thread::spawn(move || {
        if let Some(p) = app.get_webview_window("panel") {
            let _ = p.destroy();
            return;
        }
        let Ok(p) = WebviewWindowBuilder::new(&app, "panel", WebviewUrl::App("panel.html".into()))
            .title("Adsum panel")
            .inner_size(380.0, 560.0)
            .decorations(false)
            .always_on_top(true)
            .skip_taskbar(true)
            .resizable(false)
            .visible(false)
            .build()
        else {
            return;
        };
        if let (Some((l, t, r, _)), Ok(ps)) = (orb::rect(), p.outer_size()) {
            let gap = 8;
            let x = if l > ps.width as i32 + gap { l - ps.width as i32 - gap } else { r + gap };
            let y = t.min(orb::screen_height() - ps.height as i32 - 48).max(0);
            let _ = p.set_position(PhysicalPosition::new(x, y));
        }
        let _ = p.show();
        let _ = p.set_focus();
    });
}

// ---------------------------------------------------------------- commands

#[tauri::command(async)]
fn set_sense(app: AppHandle, st: St, name: String, on: bool) -> Result<(), String> {
    apply_sense(&app, &st, &name, on)
}

#[tauri::command(async)]
fn set_setting(app: AppHandle, st: St, key: String, value: serde_json::Value) -> Result<(), String> {
    {
        let mut s = st.settings.lock();
        match key.as_str() {
            "tier" => {
                let v = value.as_str().unwrap_or("");
                if v != "auto" && Tier::parse(v).is_none() {
                    return Err(format!("unknown tier {v}"));
                }
                s.tier = v.to_string();
            }
            "recheck" => s.recheck = value.as_bool().ok_or("recheck must be a bool")?,
            "user_name" => s.user_name = value.as_str().ok_or("user_name must be a string")?.chars().take(100).collect(),
            "assistant_name" => {
                let v: String = value.as_str().ok_or("assistant_name must be a string")?.trim().chars().take(100).collect();
                s.assistant_name = if v.is_empty() { "Adsum".into() } else { v };
            }
            "glossary" => s.glossary = value.as_str().ok_or("glossary must be a string")?.chars().take(4000).collect(),
            "budget_usd" => {
                let v = value.as_f64().ok_or("budget_usd must be a number")?;
                if !(1.0..=10000.0).contains(&v) {
                    return Err("budget must be between $1 and $10,000".into());
                }
                s.budget_usd = v;
            }
            _ => return Err(format!("unknown setting {key}")),
        }
        s.save();
    }
    if key == "tier" {
        engine::apply_tier_setting(&Some(app.clone()), &st);
    }
    emit_state(&app, &st);
    Ok(())
}

#[tauri::command]
fn get_state(st: St) -> serde_json::Value {
    let f = *st.flags.lock();
    let tr: Vec<_> = {
        let t = st.transcript.lock();
        let skip = t.len().saturating_sub(40);
        t.iter().skip(skip).map(|l| json!({"who": l.who, "text": l.text, "speaker": l.speaker})).collect()
    };
    let files: Vec<_> = st.files.lock().iter().map(|i| json!({"name": i.name, "kind": i.kind, "size": i.size, "text": i.text.is_some(), "truncated": i.truncated})).collect();
    let (answer, stats) = st.last_answer.lock().clone();
    let (settings, installed) = (st.settings.lock().clone(), Tier::ALL.iter().filter(|t| stt::models_dir().and_then(|d| models::find(&d, **t)).is_some()).map(|t| t.id()).collect::<Vec<_>>());
    json!({"flags": f, "orb": orb_name(&f), "stt": *st.stt_status.lock(), "tier": tier_id(&st), "snr": snr_json(&st), "settings": settings, "installed": installed, "key": ask::get_key().is_some(), "usage": usage::summary(st.settings.lock().budget_usd), "meeting": meeting::status(),
           "transcript": tr, "files": files, "answer": answer, "stats": stats})
}

#[tauri::command]
fn hide_panel(app: AppHandle) {
    if let Some(p) = app.get_webview_window("panel") {
        std::thread::spawn(move || {
            let _ = p.destroy();
        });
    }
}


#[tauri::command]
fn pause_all_cmd(app: AppHandle, st: St) {
    pause_all(&app, &st);
}

#[tauri::command]
fn save_key(key: String) -> Result<(), String> {
    if key.trim().is_empty() {
        return Err("empty key".into());
    }
    ask::set_key(&key)
}

#[tauri::command]
fn add_files(st: St, paths: Vec<String>) -> Vec<serde_json::Value> {
    let mut v = st.files.lock();
    for p in paths {
        v.push(files::read(&p));
    }
    // bounded: keep the last 5
    let n = v.len();
    if n > 5 {
        v.drain(..n - 5);
    }
    v.iter().map(|i| json!({"name": i.name, "kind": i.kind, "size": i.size, "text": i.text.is_some(), "truncated": i.truncated})).collect()
}

#[tauri::command]
fn clear_files(st: St) {
    st.files.lock().clear();
}

#[tauri::command]
fn peek() -> Result<serde_json::Value, String> {
    let f = vision::grab()?;
    Ok(json!({
        "title": f.title, "app": f.app, "orig": f.orig, "reduced": f.reduced, "jpeg_bytes": f.jpeg.len(),
        "est_tokens": f.est_tokens(), "ocr_chars": f.ocr.len(), "ocr_ms": f.ocr_ms, "capture_ms": f.capture_ms,
        "ocr_preview": f.ocr.chars().take(300).collect::<String>(),
    }))
}

#[tauri::command(async)]
fn ask(app: AppHandle, st: St, question: String, camera_jpeg_b64: Option<String>) -> Result<ask::AskResult, String> {
    use base64::Engine;
    usage::check_budget(st.settings.lock().budget_usd)?;
    let flags = *st.flags.lock();
    let mut s = ask::Senses::default();
    if flags.screen {
        match vision::grab() {
            Ok(f) => {
                let mut lh = st.last_hash.lock();
                let unchanged = lh.map(|h| vision::hash_distance(h, f.hash) <= 2).unwrap_or(false);
                *lh = Some(f.hash);
                s.screen_title = Some(f.title.clone());
                s.ocr = Some(f.ocr.clone());
                if unchanged {
                    s.notes.push("screen unchanged since last ask: image skipped, OCR text kept".into());
                } else {
                    s.notes.push(format!("screen image {}x{} -> {}x{}, {} KB, ~{} tok", f.orig.0, f.orig.1, f.reduced.0, f.reduced.1, f.jpeg.len() / 1024, f.est_tokens()));
                    s.screen_jpeg = Some(f.jpeg);
                }
                s.notes.push(format!("OCR {} chars in {} ms", f.ocr.len(), f.ocr_ms));
            }
            Err(e) => s.notes.push(format!("screen unavailable: {e}")),
        }
    }
    if flags.camera {
        if let Some(b) = camera_jpeg_b64 {
            if let Ok(j) = base64::engine::general_purpose::STANDARD.decode(b) {
                s.notes.push(format!("camera frame {} KB", j.len() / 1024));
                s.camera_jpeg = Some(j);
            }
        }
    }
    if flags.mic || flags.sys {
        // optional accurate re-check of the last 30 s (Parakeet, then unloaded): replaces live lines of that window
        let (re, note) = engine::recheck(&Some(app.clone()), &st);
        if let Some(n) = note {
            s.notes.push(n);
        }
        let t = st.transcript.lock();
        let mut txt: Vec<String> = t
            .iter()
            .filter(|l| l.at.elapsed() < Duration::from_secs(120))
            .filter(|l| !(l.at.elapsed() < Duration::from_secs(30) && re.iter().any(|(w, _)| *w == l.who)))
            .map(|l| format!("[{} {}s ago] {}", l.speaker.as_deref().unwrap_or(l.who), l.at.elapsed().as_secs(), l.text))
            .collect();
        for (w, text) in &re {
            txt.push(format!("[{w}, last 30s, accurate re-check] {text}"));
        }
        if !txt.is_empty() {
            s.notes.push(format!("transcript {} lines", txt.len()));
            s.transcript = Some(txt.join("\n"));
        }
    }
    if flags.files {
        let f = st.files.lock();
        if !f.is_empty() {
            let mut out = String::new();
            for i in f.iter() {
                out += &format!("--- {} ({}, {} bytes)\n", i.name, i.kind, i.size);
                match &i.text {
                    Some(t) => {
                        out += t;
                        if i.truncated {
                            out += "\n[truncated at 50 KB]";
                        }
                        out += "\n";
                    }
                    None => out += "(binary or unsupported type: metadata only)\n",
                }
            }
            s.files = Some(out);
        }
    }
    {
        let cfg = st.settings.lock();
        s.user_name = cfg.user_name.clone();
        s.assistant_name = cfg.assistant_name.clone();
        s.glossary = cfg.glossary.clone();
    }
    let r = ask::send(&question, s);
    if let Ok(a) = &r {
        // AskResult.input_tokens includes cache tokens; record the uncached part
        usage::record(a.input_tokens - a.cache_read_tokens - a.cache_write_tokens, a.output_tokens, a.cache_read_tokens, a.cache_write_tokens);
    }
    let r = r.map(|mut a| {
        a.usage = Some(usage::summary(st.settings.lock().budget_usd));
        a
    });
    *st.last_answer.lock() = match &r {
        Ok(a) => (a.answer.clone(), format!("in {} / out {} tok, ${:.4}, {:.1}s, {} | {}", a.input_tokens, a.output_tokens, a.cost_usd, a.ms as f64 / 1000.0, a.model, a.notes.join("; "))),
        Err(e) => (e.clone(), String::new()),
    };
    r
}

// ---------------------------------------------------------------- app

/// Fresh state; also self-cleans the models folder (stray .part files, half-extracted folders).
pub(crate) fn new_state() -> Arc<AppState> {
    if let Some(d) = stt::models_dir() {
        models::cleanup(&d);
    }
    Arc::new(AppState {
        flags: Mutex::new(Flags::default()),
        mic: audio::Channel::new("mic"),
        sys: audio::Channel::new("system"),
        slot: Arc::new(Mutex::new(None)),
        mic_meter: Arc::new(stt::Meter::default()),
        sys_meter: Arc::new(stt::Meter::default()),
        eng: Mutex::new(Eng::default()),
        settings: Mutex::new(Settings::load()),
        stt_status: Mutex::new(match stt::models_dir().and_then(|d| stt::find_model(&d)) {
            Some(_) => "STT idle (loads when audio is on)".into(),
            None => "STT model not installed (downloads when audio is on)".into(),
        }),
        transcript: Mutex::new(vec![]),
        last_hash: Mutex::new(None),
        files: Mutex::new(vec![]),
        last_answer: Mutex::new((String::new(), String::new())),
    })
}

pub fn run() {
    if std::env::args().any(|a| a == "--meeting-probe") {
        meeting::probe_once();
        return;
    }
    if std::env::args().any(|a| a == "--selftest") {
        selftest::run();
        return;
    }
    let state = new_state();
    tauri::Builder::default()
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|app, sc, ev| {
                    if ev.state() != ShortcutState::Pressed {
                        return;
                    }
                    if sc.matches(Modifiers::CONTROL | Modifiers::ALT, Code::Space) {
                        toggle_panel(app);
                    } else if sc.matches(Modifiers::CONTROL | Modifiers::ALT, Code::KeyP) {
                        let st = app.state::<Arc<AppState>>().inner().clone();
                        pause_all(app, &st);
                    }
                })
                .build(),
        )
        .manage(state.clone())
        .invoke_handler(tauri::generate_handler![
            set_sense, set_setting, meeting::set_meeting_setting, get_state, hide_panel, pause_all_cmd, save_key, add_files, clear_files, peek, ask
        ])
        .setup(move |app| {
            let h = app.handle().clone();
            // shortcuts
            let gs = app.global_shortcut();
            let _ = gs.register(Shortcut::new(Some(Modifiers::CONTROL | Modifiers::ALT), Code::Space));
            let _ = gs.register(Shortcut::new(Some(Modifiers::CONTROL | Modifiers::ALT), Code::KeyP));
            // tray
            let menu = Menu::with_items(
                app,
                &[
                    &MenuItem::with_id(app, "show", "Show panel", true, None::<&str>)?,
                    &MenuItem::with_id(app, "pause", "Pause all", true, None::<&str>)?,
                    &MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?,
                ],
            )?;
            let icon = tauri::image::Image::from_bytes(include_bytes!("../icons/adsum-tray-idle-dark-taskbar.ico"))?;
            let st2 = state.clone();
            TrayIconBuilder::with_id("main")
                .icon(icon)
                .tooltip("Adsum")
                .menu(&menu)
                .on_menu_event(move |app, ev| match ev.id.as_ref() {
                    "show" => toggle_panel(app),
                    "pause" => pause_all(app, &st2),
                    "quit" => app.exit(0),
                    _ => {}
                })
                .build(app)?;
            orb::start(h.clone(), "idle");
            // levels at ~10 Hz
            let (h3, st4) = (h.clone(), state.clone());
            std::thread::spawn(move || loop {
                std::thread::sleep(Duration::from_millis(100));
                let f = *st4.flags.lock();
                if f.mic || f.sys {
                    let _ = h3.emit("levels", json!({"mic": st4.mic.take_level(), "sys": st4.sys.take_level(), "snr": snr_json(&st4), "tier": tier_id(&st4)}));
                }
            });
            Ok(())
        })
        .on_window_event(|w, ev| {
            // camera is held by the panel webview: closing the panel releases it
            if w.label() == "panel" && matches!(ev, WindowEvent::Destroyed) {
                let app = w.app_handle().clone();
                let st = app.state::<Arc<AppState>>().inner().clone();
                orb::trim_memory();
                let was = std::mem::replace(&mut st.flags.lock().camera, false);
                if was {
                    emit_state(&app, &st);
                }
            }
        })
        .build(tauri::generate_context!())
        .expect("error while building Adsum")
        .run(|_app, ev| {
            // no windows exist while the panel is closed: keep running
            if let RunEvent::ExitRequested { api, code, .. } = ev {
                if code.is_none() {
                    api.prevent_exit();
                }
            }
        });
}

impl AppState {
    /// Current tier id (selftest/diagnostics).
    pub(crate) fn eng_tier(&self) -> Option<&'static str> {
        tier_id(self)
    }
}
