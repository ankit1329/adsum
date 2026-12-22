mod ask;
mod thread;
mod audio;
mod condense;
mod memory;
mod diag;
mod engine;
mod models;
mod tiering;
mod usage;
mod files;
mod guard;
mod hints;
mod screentext;
mod winfile;
mod meeting;
mod orb;
mod panel;
mod selftest;
mod sttw;
mod stt;
mod vision;
mod ctx;
mod chats;
mod mock;
mod ptt;
mod fonts;
mod picker;
mod autopilot;
mod hygiene;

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
use tauri::{RunEvent, WindowEvent};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_global_shortcut::ShortcutState;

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
    wall: u64,
    seq: u64,
    who: &'static str,
    text: String,
    speaker: Option<String>,
    /// autopilot: not work-related content, kept for asks but never condensed or stored in memory
    low: bool,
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
    /// Running Haiku summary of the condensed (discarded) oldest transcript lines.
    summary: Mutex<String>,
    /// Chat thread (survives panel close/reopen); cleared when the session ends or by new_chat.
    thread: Mutex<thread::ThreadState>,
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
    orb::set_senses(f.mic || f.sys, f.screen, f.camera);
    if f.mic || f.sys || f.screen || f.camera || f.files {
        orb::set_paused(false);
    }
    panel::senses_changed(app, f.mic || f.sys);
    let status = st.stt_status.lock().clone();
    let settings = st.settings.lock().clone(); // so an open or peeking surface follows Settings live
    let _ = app.emit("state", json!({"flags": f, "orb": orb, "stt": status, "tier": tier_id(st), "snr": snr_json(st), "settings": settings}));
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
        diag::event("stt_unload", json!({"private_mb": diag::private_mb()}));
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
        diag::content("transcript", json!({"who": who, "speaker": speaker, "text": text, "dur_s": seg_end.duration_since(seg_start).as_secs_f32(), "tier": tier_id(&st2), "model": st2.slot.lock().as_ref().map(|s| s.model_name.clone())}));
        let _ = app2.emit("transcript", json!({"who": who, "text": text, "speaker": speaker}));
        // before the transcript lock: the memory snapshot takes its own lock first, then the transcript
        if let Some(sp) = &speaker {
            memory::note_speaker(sp);
        }
        let mut t = st2.transcript.lock();
        t.push(Line { at: Instant::now(), wall: condense::wall_now(), seq: condense::next_seq(), who, text, speaker, low: autopilot::is_low(who) });
        // self-cleaning: the background condenser replaces old lines with a summary; this is the hard cap
        let chars: Vec<usize> = t.iter().map(|l| l.text.len() + 24).collect();
        let n = condense::cap_drop(&chars);
        if n > 0 {
            t.drain(..n);
        }
    });
    audio::start(ch, who == "Them", Some(tx))?;
    if who == "Them" {
        meeting::start(app);
    }
    engine::ensure_monitor(&a, st);
    Ok(())
}

fn apply_sense(app: &AppHandle, st: &Arc<AppState>, name: &str, on: bool) -> Result<(), String> {
    diag::event("sense", json!({"name": name, "on": on}));
    let r = apply_sense_inner(app, st, name, on);
    if let Err(e) = &r {
        diag::event("sense_error", json!({"name": name, "on": on, "err": e}));
    }
    r
}

fn apply_sense_inner(app: &AppHandle, st: &Arc<AppState>, name: &str, on: bool) -> Result<(), String> {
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
            let stop = || {
                if name == "mic" {
                    st.mic.stop()
                } else {
                    st.sys.stop();
                    meeting::stop();
                }
            };
            if on {
                set(true); // flag first: the model loader / monitor consult it
                emit_state(app, st); // the orb lights up at once; loading the model can take a while
                if let Err(e) = start_audio(app, st, if name == "mic" { "Me" } else { "Them" }) {
                    set(false);
                    release_stt(app, st);
                    emit_state(app, st);
                    return Err(e);
                }
                // switched off (or paused) while the model was loading: never leave a stream running
                if !flag(st, name) {
                    stop();
                }
            } else {
                set(false); // flag first, so an "on" still in progress sees it and backs out
                stop();
            }
        }
        _ => set(on),
    }
    release_stt(app, st);
    emit_state(app, st);
    memory::sense_changed(st);
    Ok(())
}

fn flag(st: &AppState, name: &str) -> bool {
    let f = st.flags.lock();
    match name {
        "mic" => f.mic,
        "sys" => f.sys,
        "screen" => f.screen,
        "camera" => f.camera,
        _ => f.files,
    }
}

/// An audio device disappeared and could not be reopened: show the sense as off, never as listening.
pub(crate) fn sense_failed(app: &AppHandle, name: &str, reason: &str) {
    let st = app.state::<Arc<AppState>>().inner().clone();
    if !flag(&st, name) {
        return;
    }
    let _ = apply_sense(app, &st, name, false);
    let what = if name == "mic" { "Microphone" } else { "System audio" };
    panel::notice(app, format!("{what} stopped: {reason}"), true);
}

/// Stop everything because the user asked to.
pub(crate) fn pause_all(app: &AppHandle, st: &Arc<AppState>) {
    autopilot::suppress_all(); // or auto mode would turn things straight back on
    stop_all_senses(app, st);
}

/// Stop everything. Used directly for lock and sleep, which must not hold auto mode back afterwards.
pub(crate) fn stop_all_senses(app: &AppHandle, st: &Arc<AppState>) {
    diag::event("pause_all", json!({}));
    panel::remember_set(st); // so "resume" (pause / all hotkeys) can restore what was on
    *st.flags.lock() = Flags::default();
    st.mic.stop();
    st.sys.stop();
    meeting::stop();
    release_stt(app, st);
    emit_state(app, st);
    orb::set_paused(true); // desaturated until any sense is turned on again (emit_state clears it)
    memory::sense_changed(st);
}

/// The panel webview exists only while open: created on open, destroyed on close.
pub fn toggle_panel(app: &AppHandle) {
    panel::toggle(app);
}

// ---------------------------------------------------------------- commands

#[tauri::command(async)]
fn set_sense(app: AppHandle, st: St, name: String, on: bool) -> Result<(), String> {
    autopilot::user_set(&name, on); // a sense the user switches by hand is theirs: autopilot never touches it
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
            "block_list" => s.block_list = value.as_str().ok_or("block_list must be a string")?.chars().take(4000).collect(),
            "glossary" => s.glossary = value.as_str().ok_or("glossary must be a string")?.chars().take(4000).collect(),
            "debug" | "debug_content" | "developer" => {
                let v = value.as_bool().ok_or("must be a bool")?;
                match key.as_str() {
                    "debug" => s.debug = v,
                    "debug_content" => s.debug_content = v,
                    _ => s.developer = v,
                }
            }
            "memory" => s.memory = value.as_bool().ok_or("memory must be a bool")?,
            "memory_days" => {
                let v = value.as_u64().ok_or("memory_days must be a number")?;
                if !(1..=3650).contains(&v) {
                    return Err("keep between 1 and 3650 days".into());
                }
                s.memory_days = v as u32;
            }
            "hints" => s.hints = value.as_bool().ok_or("hints must be a bool")?,
            "hint_meeting" | "hint_audio" => {
                let v = value.as_str().unwrap_or("");
                if !matches!(v, "off" | "hint" | "auto") {
                    return Err("must be off, hint or auto".into());
                }
                if key == "hint_meeting" { s.hint_meeting = v.into() } else { s.hint_audio = v.into() }
            }
            "budget_usd" => {
                let v = value.as_f64().ok_or("budget_usd must be a number")?;
                if !(1.0..=10000.0).contains(&v) {
                    return Err("budget must be between $1 and $10,000".into());
                }
                s.budget_usd = v;
            }
            "orb_opacity" => {
                let v = value.as_f64().ok_or("orb_opacity must be a number")?.round().clamp(50.0, 100.0) as u32;
                s.orb_opacity = v;
                orb::set_opacity(v as f32 / 100.0);
            }
            "captions" => s.captions = value.as_bool().ok_or("captions must be a bool")?,
            "orb_idle" => {
                let v = value.as_str().unwrap_or("");
                if !matches!(v, "stay" | "dock" | "hidden") {
                    return Err("must be stay, dock or hidden".into());
                }
                s.orb_idle = v.into();
                orb::set_idle_mode(v);
            }
            "glass" => {
                let v = value.as_str().unwrap_or("");
                if !matches!(v, "frost" | "tint" | "solid") {
                    return Err("must be frost, tint or solid".into());
                }
                s.glass = v.into();
                panel::glass_changed(&app, v);
            }
            "quick_actions" => {
                let v: Vec<String> = value.as_array().ok_or("quick_actions must be a list")?.iter().filter_map(|x| x.as_str()).map(|x| x.trim().chars().take(400).collect::<String>()).filter(|x| !x.is_empty()).take(6).collect();
                s.quick_actions = if v.is_empty() { tiering::default_quick_actions() } else { v };
            }
            "font_ui" | "font_answer" | "font_code" | "font_caption" => {
                // a family name only: letters, digits, spaces and a few safe marks (it goes into CSS)
                let v: String = value.as_str().ok_or("font must be a string")?.trim().chars().filter(|c| c.is_alphanumeric() || " -_.&'".contains(*c)).take(80).collect();
                let d = tiering::Settings::default();
                let v = if v.is_empty() { match key.as_str() { "font_ui" => d.font_ui, "font_answer" => d.font_answer, "font_code" => d.font_code, _ => d.font_caption } } else { v };
                match key.as_str() {
                    "font_ui" => s.font_ui = v,
                    "font_answer" => s.font_answer = v,
                    "font_code" => s.font_code = v,
                    _ => s.font_caption = v,
                }
            }
            "text_scale" => s.text_scale = value.as_f64().ok_or("text_scale must be a number")?.round().clamp(90.0, 130.0) as u32,
            "instant_open" => {
                s.instant_open = value.as_bool().ok_or("instant_open must be a bool")?;
                if s.instant_open {
                    let app2 = app.clone();
                    std::thread::spawn(move || panel::warm(&app2));
                }
            }
            "accent" => {
                // UI accent for chrome only (never the brand art): "" = brand teal, else #rrggbb
                let v = value.as_str().ok_or("accent must be a string")?.trim().to_string();
                if !(v.is_empty() || (v.len() == 7 && v.starts_with('#') && v[1..].chars().all(|c| c.is_ascii_hexdigit()))) {
                    return Err("accent must be a #rrggbb colour".into());
                }
                s.accent = v;
            }
            "autopilot" => s.autopilot = value.as_bool().ok_or("autopilot must be a bool")?,
            "autopilot_smart" => s.autopilot_smart = value.as_bool().ok_or("autopilot_smart must be a bool")?,
            "start_with_windows" => {
                let v = value.as_bool().ok_or("start_with_windows must be a bool")?;
                hygiene::set_run(v)?;
                s.start_with_windows = v;
            }
            "autopilot_level" => {
                let v = value.as_str().unwrap_or("");
                if !matches!(v, "gentle" | "balanced" | "strict") {
                    return Err("must be gentle, balanced or strict".into());
                }
                s.autopilot_level = v.into();
            }
            _ => return Err(format!("unknown setting {key}")),
        }
        s.save();
    }
    if key.starts_with("memory") {
        memory::sense_changed(&st);
    }
    if key.starts_with("hint") {
        hints::apply(&app, &st);
    }
    if key == "tier" {
        engine::apply_tier_setting(&Some(app.clone()), &st);
    }
    if matches!(key.as_str(), "debug" | "debug_content" | "developer") {
        let (d, c, v) = {
            let s = st.settings.lock();
            (s.debug, s.debug_content, s.developer)
        };
        diag::apply(d, c, v);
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
    json!({"flags": f, "orb": orb_name(&f), "stt": *st.stt_status.lock(), "tier": tier_id(&st), "snr": snr_json(&st), "settings": settings, "installed": installed, "key": ask::get_key().is_some() || mock::on(), "usage": usage::summary(st.settings.lock().budget_usd), "meeting": meeting::status(),
           "transcript": tr, "files": files, "answer": answer, "stats": stats})
}

#[tauri::command]
fn hide_panel(app: AppHandle) {
    panel::hide(&app);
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

/// Read the files off the UI thread (a scanned PDF can take seconds), then add them.
fn attach(st: &AppState, paths: &[String]) -> Vec<serde_json::Value> {
    let skip = paths.len().saturating_sub(files::MAX_FILES);
    let read: Vec<files::FileItem> = paths[skip..].iter().map(|p| files::read(p)).collect();
    let mut v = st.files.lock();
    for i in read {
        v.retain(|x| x.path != i.path); // the same file dropped again is refreshed, not duplicated
        v.push(i);
    }
    while v.len() > files::MAX_FILES {
        // pinned files stay; the oldest unpinned one goes
        let at = v.iter().position(|i| !ctx::is_pinned(&i.path)).unwrap_or(0);
        v.remove(at);
    }
    v.iter().map(|i| json!({"name": i.name, "kind": i.kind, "size": i.size, "text": i.text.is_some(), "truncated": i.truncated})).collect()
}

#[tauri::command(async)]
fn add_files(st: St, paths: Vec<String>) -> Vec<serde_json::Value> {
    attach(&st, &paths)
}

#[tauri::command(async)]
fn pick_files(st: St) -> Vec<serde_json::Value> {
    let paths = picker::pick_files();
    attach(&st, &paths)
}

/// Links in answers open in the default browser. Web links only.
#[tauri::command]
fn open_url(url: String) -> Result<(), String> {
    let web = url.starts_with("https://") || url.starts_with("http://");
    if !web || url.len() > 2048 || url.chars().any(|c| c.is_control() || c.is_whitespace() || c == '"') {
        return Err("only web links can be opened".into());
    }
    let wide: Vec<u16> = url.encode_utf16().chain(Some(0)).collect();
    let r = unsafe {
        windows::Win32::UI::Shell::ShellExecuteW(
            None,
            windows::core::w!("open"),
            windows::core::PCWSTR(wide.as_ptr()),
            None,
            None,
            windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
        )
    };
    if r.0 as usize <= 32 {
        return Err("could not open the link".into());
    }
    Ok(())
}

#[tauri::command]
fn cancel_ask() {
    ask::cancel();
}

#[tauri::command]
fn clear_files(st: St) {
    st.files.lock().clear();
}

#[tauri::command(async)]
fn peek(app: AppHandle, st: St) -> Result<serde_json::Value, String> {
    if !st.flags.lock().screen {
        return Err("screen sense is off".into());
    }
    let list = st.settings.lock().block_list.clone();
    if let Ok(w) = vision::pick_window() {
        if guard::is_blocked(&list, w.app_name(), w.title()) {
            let _ = app.emit("blocked", json!({"what": "Blocked app"}));
            return Err("Blocked app".into());
        }
    }
    let f = vision::grab()?;
    Ok(json!({
        "title": f.title, "app": f.app, "orig": f.orig, "reduced": f.reduced, "jpeg_bytes": f.jpeg.len(),
        "est_tokens": f.est_tokens(), "ocr_chars": f.ocr.len(), "ocr_ms": f.ocr_ms, "capture_ms": f.capture_ms,
        "ocr_preview": f.ocr.chars().take(300).collect::<String>(),
    }))
}

/// The ask command: orb busy light around the whole ask, the dev mock, and the context tray's exclusions
/// ("screen", "files", "transcript", "memory", "camera", "history": left out of this one ask).
#[tauri::command(async)]
fn ask(app: AppHandle, st: St, question: String, camera_jpeg_b64: Option<String>, exclude: Option<Vec<String>>) -> Result<ask::AskResult, String> {
    // one answer at a time: two would interleave the conversation and could not both be stopped
    static BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    use std::sync::atomic::Ordering::SeqCst;
    if BUSY.swap(true, SeqCst) {
        return Err("Still answering the last question".into());
    }
    ask::reset_cancel();
    orb::set_busy(true);
    autopilot::note_ask();
    let r = match mock::ask(&app, &st, &question) {
        Some(r) => r,
        None => ask_run(app, st, question, camera_jpeg_b64, exclude),
    };
    orb::set_busy(false);
    BUSY.store(false, SeqCst);
    r
}

fn ask_run(app: AppHandle, st: St, question: String, camera_jpeg_b64: Option<String>, exclude: Option<Vec<String>>) -> Result<ask::AskResult, String> {
    let ex = |what: &str| ctx::excluded(&exclude, what);
    use base64::Engine;
    usage::check_budget(st.settings.lock().budget_usd)?;
    let flags = *st.flags.lock();
    thread::remember_app(&app);
    thread::expire_if_idle(&st, !(flags.mic || flags.sys || flags.screen || flags.camera || flags.files));
    let flags = Flags { screen: flags.screen && !ex("screen"), camera: flags.camera && !ex("camera"), files: flags.files && !ex("files"), ..flags };
    let user_ts = thread::push(&st, "user", question.clone(), None, String::new());
    let mut s = ask::Senses::default();
    if flags.screen {
        let block_list = st.settings.lock().block_list.clone();
        screentext::gather(&app, &block_list, &st.last_hash, &question, &mut s);
    }
    if flags.camera {
        if let Some(b) = camera_jpeg_b64 {
            if let Ok(j) = base64::engine::general_purpose::STANDARD.decode(b) {
                s.notes.push(format!("camera frame {} KB", j.len() / 1024));
                if diag::dev_on() {
                    diag::dev_blob("camera", "jpg", &j);
                }
                s.camera_jpeg = Some(j);
            }
        }
    }
    if !ex("transcript") {
        // the session transcript is included whenever the session has any, whichever senses are on now
        let (re, note) = if flags.mic || flags.sys { engine::recheck(&Some(app.clone()), &st) } else { (vec![], None) };
        if let Some(n) = note {
            s.notes.push(n);
        }
        let t = st.transcript.lock(); // lock order: transcript, then summary
        let lines: Vec<condense::RLine> = t
            .iter()
            .filter(|l| !(l.at.elapsed() < Duration::from_secs(30) && re.iter().any(|(w, _)| *w == l.who)))
            .map(|l| condense::RLine { wall: l.wall, label: l.speaker.clone().unwrap_or_else(|| l.who.to_string()), text: l.text.clone() })
            .collect();
        let (ctx, mut vol) = condense::split_context(&st.summary.lock(), &lines, condense::wall_now());
        for (w, text) in &re {
            vol = Some(format!("{}\n[{w}, last 30s, accurate re-check] {text}", vol.unwrap_or_else(|| "[Recent transcript]".into())));
        }
        if ctx.is_some() || vol.is_some() {
            s.notes.push(format!("transcript {} lines{}", lines.len(), if ctx.is_some() { " (cached context)" } else { "" }));
            s.transcript_context = ctx;
            s.transcript = vol;
        }
    }
    if flags.files {
        let f: Vec<files::FileItem> = st.files.lock().clone();
        if !f.is_empty() {
            let mut out = String::new();
            // at most 30k chars of file text per ask, shared by the text files; re-excerpted against this question
            const ASK_FILE_CHARS: usize = 30_000;
            let n_text = f.iter().filter(|i| i.jpeg.is_none()).count().max(1);
            let budget = (ASK_FILE_CHARS / n_text).max(2000);
            let img_from = f.iter().filter(|i| i.jpeg.is_some()).count().saturating_sub(2);
            let mut img_seen = 0;
            for i in f.iter() {
                out += &format!("--- {} ({}, {} bytes)\n", i.name, i.kind, i.size);
                if let Some(j) = &i.jpeg {
                    if img_seen >= img_from {
                        s.file_images.push((i.name.clone(), j.clone()));
                        out += "(image: attached below)\n";
                    } else {
                        out += "(image: not attached, only the 2 most recent dropped images are sent)\n";
                    }
                    img_seen += 1;
                    continue;
                }
                let text = match files::excerpt_for(&i.path, &question, budget) {
                    Ok(t) => Some(t),
                    Err(_) => i.text.clone(), // file moved or unreadable: fall back to the drop-time excerpt
                };
                match text {
                    Some(t) => {
                        let excerpt = t.starts_with("[EXCERPT");
                        out += &t;
                        if excerpt || i.truncated {
                            out += "\n(excerpt of a larger file; ask for a specific part)";
                        }
                        out += "\n";
                    }
                    None => out += "(binary or unsupported type: metadata only)\n",
                }
            }
            s.files = Some(match s.files.take() {
                Some(on_screen) => on_screen + &out,
                None => out,
            });
        }
    }
    {
        let cfg = st.settings.lock();
        s.user_name = cfg.user_name.clone();
        s.assistant_name = cfg.assistant_name.clone();
        s.glossary = cfg.glossary.clone();
        if cfg.memory && !ex("memory") {
            // model-driven: index + search_memory tool; keyword pre-fetch only on strong signals (date word + name)
            s.memory = memory::prefetch(&question, &cfg.glossary);
            if memory::has_data() {
                s.memory_index = memory::index_block();
            }
        }
    }
    let attach = thread::attach_text(&s);
    let user_notes = (!s.notes.is_empty()).then(|| s.notes.join("; "));
    thread::fold_if_needed(&st);
    if !ex("history") {
        s.history = thread::history(&st.thread.lock());
    }
    if let Some(e) = st.thread.lock().entries.iter_mut().rev().find(|e| e.turn.ts == user_ts) {
        e.hist = thread::user_hist(&attach, &question);
        e.turn.notes = user_notes;
    }
    // the assistant turn exists immediately (empty) and fills in as the answer streams
    let turn_id = thread::push(&st, "assistant", String::new(), None, String::new());
    let mut acc = String::new(); // whole answer so far
    let mut pending = String::new(); // not yet emitted
    let mut last_emit = Instant::now();
    let r = ask::send(&question, s, &mut |d| {
        acc.push_str(d);
        pending.push_str(d);
        if last_emit.elapsed() >= Duration::from_millis(33) {
            thread::set_text(&st, turn_id, &acc, None);
            let _ = app.emit("answer_delta", json!({"turn_id": turn_id, "text": std::mem::take(&mut pending)}));
            last_emit = Instant::now();
        }
    }, &mut |t| {
        let _ = app.emit("answer_status", json!({"turn_id": turn_id, "text": t}));
    });
    if !pending.is_empty() {
        let _ = app.emit("answer_delta", json!({"turn_id": turn_id, "text": std::mem::take(&mut pending)}));
    }
    let r = r.map(|mut a| {
        a.usage = Some(usage::summary(st.settings.lock().budget_usd));
        if let Some(u) = &a.usage {
            if u["exhausted"] == true {
                diag::event("budget", json!({"pct": u["pct"], "exhausted": true}));
            }
        }
        a
    });
    match &r {
        Ok(a) => {
            thread::set_text(&st, turn_id, &a.answer, Some(a.notes.join("; ")).filter(|n| !n.is_empty()));
            thread::emit(&st);
        }
        Err(_) => {
            // drop the unanswered question and its empty answer so roles keep alternating
            thread::remove(&st, turn_id);
            thread::remove(&st, user_ts);
            thread::emit(&st);
        }
    }
    let _ = app.emit("answer_done", json!({"turn_id": turn_id}));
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
        summary: Mutex::new(String::new()),
        thread: Mutex::new(thread::ThreadState::default()),
    })
}

pub fn run() {
    if let Some(i) = std::env::args().position(|a| a == "--stt-worker") {
        return sttw::worker_main(&std::env::args().skip(i + 1).collect::<Vec<_>>());
    }
    if std::env::args().any(|a| a == "--meeting-probe") {
        meeting::probe_once();
        return;
    }
    if std::env::args().any(|a| a == "--hints-probe") {
        hints::probe();
        return;
    }
    if std::env::args().any(|a| a == "--screen-probe") {
        screentext::probe();
        return;
    }
    if std::env::args().any(|a| a == "--selftest") {
        selftest::run();
        return;
    }
    // a second launch summons the running Adsum instead of adding a second orb
    if !orb::single_instance() {
        return;
    }
    diag::init();
    let state = new_state();
    {
        let s = state.settings.lock();
        diag::apply(s.debug, s.debug_content, s.developer);
    }
    // --background (start with Windows): the orb is the only thing that ever opens at launch, so nothing extra to suppress
    diag::event("startup", json!({"background": std::env::args().any(|a| a == "--background")}));
    hygiene::startup(&state); // cache cap + old models + Run-value sync, before any webview exists
    tauri::Builder::default()
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|app, sc, ev| {
                    // released matters only for hold-to-talk (panel::on_shortcut ignores it for the rest)
                    panel::on_shortcut(app, sc, ev.state() == ShortcutState::Pressed);
                })
                .build(),
        )
        .manage(state.clone())
        .invoke_handler(tauri::generate_handler![
            set_sense, set_setting, meeting::set_meeting_setting, get_state, hide_panel, pause_all_cmd, save_key, add_files, pick_files, open_url, cancel_ask, clear_files, peek, ask, thread::get_thread, thread::new_chat,
            panel::take_notices, panel::insert_target, panel::resume_set, panel::suspend_hotkeys,
            panel::set_hotkey, panel::hotkey_table, panel::suggest_hotkey_for_name, panel::take_focus_ask,
            memory::memory_info, memory::memory_delete, memory::memory_forget_all, hints::get_hint, hints::hint_accept, hints::hint_snooze, diag::diag_info, diag::open_logs_folder, diag::diag_sizes, diag::export_diagnostics, diag::take_open_export,
            panel::surface_size, panel::surface_peek, panel::surface_state, panel::surface_reattach, panel::open_settings_window, panel::insert_into_app, panel::surface_open, panel::resume_senses, fonts::list_fonts, autopilot::autopilot_state, autopilot::autopilot_info, autopilot::autopilot_pin, autopilot::autopilot_snooze, autopilot::autopilot_stop_all, hygiene::wipe_preview, hygiene::wipe_all_data,
            ctx::preview_context, ctx::ctx_pin, ctx::ctx_remove_file, ctx::ctx_after_ask, ctx::ctx_new_chat, ctx::chat_continue, chats::chat_list, chats::chat_get, chats::chat_delete
        ])
        .setup(move |app| {
            let h = app.handle().clone();
            // shortcuts
            panel::register_all(&h);
            // tray
            let menu = Menu::with_items(
                app,
                &[
                    &MenuItem::with_id(app, "show", "Ask Adsum", true, None::<&str>)?,
                    &MenuItem::with_id(app, "pause", "Pause all", true, None::<&str>)?,
                    &MenuItem::with_id(app, "settings", "Settings", true, None::<&str>)?,
                    &MenuItem::with_id(app, "wipe", "Wipe all Adsum data...", true, None::<&str>)?,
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
                    "settings" => panel::open_settings(app, None),
                    "wipe" => hygiene::confirm_and_wipe(app),
                    "quit" => app.exit(0),
                    _ => {}
                })
                .build(app)?;
            orb::start(h.clone(), "idle");
            condense::spawn(state.clone());
            memory::spawn(state.clone());
            hygiene::spawn_daily(state.clone());
            hints::apply(&h, &state);
            // levels at ~10 Hz
            let (h3, st4) = (h.clone(), state.clone());
            std::thread::spawn(move || loop {
                std::thread::sleep(Duration::from_millis(100));
                let f = *st4.flags.lock();
                if f.mic || f.sys {
                    let (mic, sys) = (st4.mic.take_level(), st4.sys.take_level());
                    orb::set_level(mic.max(sys));
                    let _ = h3.emit("levels", json!({"mic": mic, "sys": sys, "snr": snr_json(&st4), "tier": tier_id(&st4)}));
                }
            });
            mock::start_transcript(&h, &state);
            mock::start_ui_demo(&h);
            // "Instant first open": load the surface quietly a few seconds after start (it stays warm)
            if state.settings.lock().instant_open {
                let h4 = h.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_secs(5));
                    panel::warm(&h4);
                });
            }
            Ok(())
        })
        .on_window_event(|w, ev| {
            // camera is held by the panel webview: closing the panel releases it
            if w.label() == "panel" {
                match ev {
                    WindowEvent::CloseRequested { api, .. } => {
                        api.prevent_close();
                        panel::on_close_requested(w.app_handle());
                    }
                    WindowEvent::Destroyed => panel::on_destroyed(w.app_handle()),
                    WindowEvent::Moved(_) => panel::on_moved(w.app_handle()),
                    _ => {}
                }
            }
        })
        .build(tauri::generate_context!())
        .expect("error while building Adsum")
        .run(|app, ev| {
            if let RunEvent::Exit = ev {
                let st = app.state::<Arc<AppState>>().inner().clone();
                memory::shutdown(&st);
                diag::shutdown();
            }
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
