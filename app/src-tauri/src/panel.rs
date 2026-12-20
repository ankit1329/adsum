//! The surface window (label "panel"): ONE transparent, undecorated, always-on-top webview that morphs between
//!   hidden  - nothing on screen (the native orb is the only UI),
//!   peek    - a hint bubble and/or the live caption ticker beside the orb; never focused, click-through unless a
//!             hint with buttons is showing,
//!   open    - the command bar, which grows into the conversation (the page decides; it tells us its size).
//! Lifecycle (state machine below): created on first need, hidden when not needed (instant re-open), destroyed after
//! 10 minutes hidden to give the WebView2 memory back.
//! The native window is always exactly the size the page asks for (`surface_size`), so no invisible area blocks
//! clicks; the page animates inside it and the window only changes size at state boundaries.
//! Position: anchored to the orb (beside it, growing away from the nearest screen edge) until the user drags the
//! surface; then it snaps to screen edges within 24 px and is remembered per monitor ("re-attach to orb" undoes it).
//! Also here: the Settings window (created on demand, destroyed on close), the focus toggle and global hotkeys.
use parking_lot::Mutex;
use serde_json::json;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::window::Color;
use tauri::{AppHandle, Emitter, Manager, State, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITORINFOEXW, MONITOR_DEFAULTTONEAREST};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentProcessId, GetCurrentThreadId};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{keybd_event, KEYEVENTF_KEYUP};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, GetForegroundWindow, GetSystemMetrics, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, SetForegroundWindow, SetWindowPos, ShowWindow, HWND_TOPMOST, SM_CXSCREEN, SM_CYSCREEN,
    SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SW_RESTORE, SW_SHOWNOACTIVATE,
};

enum PS {
    None,
    Creating,
    Visible,
    Hidden(u64),
    Destroying { reopen: bool },
}
static STATE: Mutex<PS> = Mutex::new(PS::None);
static GEN: AtomicU64 = AtomicU64::new(0);
static T0: Mutex<Option<Instant>> = Mutex::new(None);
static FOCUS_ASK: AtomicBool = AtomicBool::new(false);
static PREV_FG: AtomicIsize = AtomicIsize::new(0);

/// The user summoned the surface (bar / conversation).
static OPEN: AtomicBool = AtomicBool::new(false);
/// The page wants a peek (hint bubble or caption ticker) while not open.
static PEEK: AtomicBool = AtomicBool::new(false);
/// The peek has buttons (hint): it must take clicks.
static PEEK_HIT: AtomicBool = AtomicBool::new(false);
/// Window sizes asked for by the page (CSS px): [open, peek], and for open: the distance from the window's bottom
/// edge to the composer's centre line (the orb's centre is aligned with it).
static SIZES: Mutex<[(f64, f64); 2]> = Mutex::new([(668.0, 92.0), (452.0, 96.0)]);
static ANCHOR: Mutex<f64> = Mutex::new(44.0);
/// Last layout sent to the page: (grows up, sits left of the orb).
static LAYOUT: Mutex<(bool, bool)> = Mutex::new((true, true));
/// Our own moves must not count as user drags.
static PROG_AT: AtomicU64 = AtomicU64::new(0);
static MOVE_GEN: AtomicU64 = AtomicU64::new(0);
static EPOCH: Mutex<Option<Instant>> = Mutex::new(None);

/// Transparent margin around the card (CSS px), room for its soft shadow. Must match panel.html (--m).
const MARGIN: f64 = 14.0;
const GAP: f64 = 8.0;
const SNAP: f64 = 24.0;
const SNAP_INSET: f64 = 10.0;

fn ms() -> u64 {
    EPOCH.lock().get_or_insert_with(Instant::now).elapsed().as_millis() as u64
}

#[derive(Clone, Copy, PartialEq)]
enum Act {
    Toggle,
    Show,
    Hide,
    /// make sure the webview exists but do not show it (camera hotkey, hints, captions)
    Warm,
}

fn idle_destroy() -> Duration {
    Duration::from_secs(std::env::var("ADSUM_PANEL_IDLE_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(600))
}

pub fn toggle(app: &AppHandle) {
    act(app, Act::Toggle);
}
pub fn show(app: &AppHandle) {
    act(app, Act::Show);
}
pub fn hide(app: &AppHandle) {
    act(app, Act::Hide);
}
pub fn warm(app: &AppHandle) {
    act(app, Act::Warm);
}
pub fn is_open() -> bool {
    OPEN.load(Ordering::SeqCst)
}

fn act(app: &AppHandle, a: Act) {
    let t0 = Instant::now();
    match a {
        Act::Toggle => {
            if OPEN.load(Ordering::SeqCst) {
                close_open(app);
            } else {
                open_now(app, t0);
            }
        }
        Act::Show => open_now(app, t0),
        Act::Hide => close_open(app),
        Act::Warm => {
            let mut s = STATE.lock();
            if matches!(*s, PS::None) {
                *s = PS::Creating;
                *T0.lock() = Some(t0);
                drop(s);
                let app = app.clone();
                std::thread::spawn(move || create(&app));
            }
        }
    }
}

fn open_now(app: &AppHandle, t0: Instant) {
    let f = foreign_fg();
    if f != 0 {
        PREV_FG.store(f, Ordering::SeqCst);
    }
    OPEN.store(true, Ordering::SeqCst);
    crate::orb::set_summoned(true);
    *T0.lock() = Some(t0);
    sync(app, true);
}

/// Collapse to the orb (the page may stay as a peek). Gives the keyboard back to the previous window when we had it.
fn close_open(app: &AppHandle) {
    if !OPEN.swap(false, Ordering::SeqCst) {
        return;
    }
    crate::orb::set_summoned(false);
    let had_fg = app.get_webview_window("panel").map(|p| hwnd_of(&p) == unsafe { GetForegroundWindow().0 as isize }).unwrap_or(false);
    sync(app, false);
    if had_fg {
        force_fg(PREV_FG.load(Ordering::SeqCst));
    }
    crate::diag::event("panel_close", json!({}));
}

/// Make the window match OPEN / PEEK. `focus`: an explicit summon (hotkey / orb click) takes the keyboard.
fn sync(app: &AppHandle, focus: bool) {
    let want = OPEN.load(Ordering::SeqCst) || PEEK.load(Ordering::SeqCst);
    let mut s = STATE.lock();
    match &mut *s {
        PS::None => {
            if want {
                *s = PS::Creating;
                if T0.lock().is_none() {
                    *T0.lock() = Some(Instant::now());
                }
                drop(s);
                let app = app.clone();
                std::thread::spawn(move || create(&app));
            }
        }
        PS::Creating => {} // create() calls sync again when the window exists
        PS::Visible => {
            if want {
                apply(app, focus);
            } else {
                do_hide(app, &mut s);
            }
        }
        PS::Hidden(_) => {
            if want {
                *s = PS::Visible;
                apply(app, focus);
            }
        }
        PS::Destroying { reopen } => *reopen = want,
    }
}

fn create(app: &AppHandle) {
    let (w, h) = SIZES.lock()[0];
    let built = WebviewWindowBuilder::new(app, "panel", WebviewUrl::App("panel.html".into()))
        .title("Adsum")
        .inner_size(w, h)
        .decorations(false)
        .transparent(true)
        .shadow(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .resizable(false)
        .maximizable(false)
        .minimizable(false)
        .focused(false)
        .background_color(Color(0, 0, 0, 0))
        .visible(false)
        .on_page_load(|_, p| {
            if matches!(p.event(), tauri::webview::PageLoadEvent::Finished) {
                if let Some(t) = *T0.lock() {
                    crate::diag::event("panel_loaded", json!({"load_ms": t.elapsed().as_millis() as u64}));
                }
            }
        })
        .build();
    if built.is_err() {
        crate::diag::event("panel_error", json!({"err": format!("{:?}", built.err())}));
        *STATE.lock() = PS::None;
        return;
    }
    {
        let mut s = STATE.lock();
        *s = PS::Hidden(0);
        let g = GEN.fetch_add(1, Ordering::SeqCst) + 1;
        *s = PS::Hidden(g);
        spawn_idle_destroy(app, g);
    }
    // the page needs a moment to boot; showing an empty transparent window is harmless, but give it ~1 frame
    sync(app, OPEN.load(Ordering::SeqCst));
}

/// Lock is held by the caller (state Visible). Resize + position in one call, then show.
fn apply(app: &AppHandle, focus: bool) {
    let Some(p) = app.get_webview_window("panel") else { return };
    let open = OPEN.load(Ordering::SeqCst);
    let h = hwnd_of(&p);
    let (x, y, w, hh, up, left) = place(app, open);
    PROG_AT.store(ms(), Ordering::SeqCst);
    unsafe {
        let _ = SetWindowPos(HWND(h as *mut _), HWND_TOPMOST, x, y, w, hh, SWP_NOACTIVATE);
    }
    let _ = p.set_ignore_cursor_events(!open && !PEEK_HIT.load(Ordering::SeqCst));
    let was_visible = unsafe { IsWindowVisible(HWND(h as *mut _)).as_bool() };
    if !was_visible {
        unsafe {
            let _ = ShowWindow(HWND(h as *mut _), SW_SHOWNOACTIVATE);
        }
    }
    if open && focus {
        force_fg(h);
        let _ = p.set_focus();
    }
    *LAYOUT.lock() = (up, left);
    let _ = app.emit_to("panel", "surface", json!({"open": open, "up": up, "left": left, "focus": open && focus}));
    if open && focus {
        if let Some(t) = T0.lock().take() {
            crate::diag::event("panel_open", json!({"open_ms": t.elapsed().as_millis() as u64, "warm": was_visible}));
        }
    }
}

/// Lock is held; hides and arms the idle destroy.
fn do_hide(app: &AppHandle, s: &mut PS) {
    if let Some(p) = app.get_webview_window("panel") {
        let _ = p.hide();
    }
    let _ = app.emit_to("panel", "surface", json!({"open": false, "hidden": true}));
    // The camera (held by the webview) deliberately stays on while hidden: the orb shows it, and the camera
    // hotkey must work with the surface closed. Destroying the webview (below) releases it.
    crate::orb::trim_memory();
    let gen = GEN.fetch_add(1, Ordering::SeqCst) + 1;
    *s = PS::Hidden(gen);
    spawn_idle_destroy(app, gen);
}

fn spawn_idle_destroy(app: &AppHandle, gen: u64) {
    let app = app.clone();
    std::thread::spawn(move || {
        let st = app.state::<Arc<crate::AppState>>().inner().clone();
        let mut s = loop {
            std::thread::sleep(idle_destroy());
            let s = STATE.lock();
            if !matches!(&*s, PS::Hidden(g) if *g == gen) {
                return; // shown again, or destroyed from elsewhere
            }
            if st.flags.lock().camera {
                continue; // camera in use: keep the webview that holds it
            }
            break s;
        };
        *s = PS::Destroying { reopen: false };
        drop(s);
        if let Some(p) = app.get_webview_window("panel") {
            let _ = p.destroy();
            for _ in 0..60 {
                if app.get_webview_window("panel").is_none() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        crate::diag::event("panel_destroyed_idle", json!({}));
        let reopen = {
            let mut s = STATE.lock();
            let r = matches!(&*s, PS::Destroying { reopen: true });
            *s = PS::None;
            r
        };
        PEEK.store(false, Ordering::SeqCst);
        crate::orb::trim_memory();
        if reopen {
            sync(&app, true);
        }
    });
}

/// The camera is held by the panel webview: leaving the panel releases it.
fn release_camera(app: &AppHandle) {
    crate::orb::trim_memory();
    let st = app.state::<Arc<crate::AppState>>().inner().clone();
    let was = std::mem::replace(&mut st.flags.lock().camera, false);
    if was {
        crate::emit_state(app, &st);
    }
}

/// Window event hooks (called from lib.rs on_window_event; they spawn so the main thread never takes our lock).
pub fn on_close_requested(app: &AppHandle) {
    let app = app.clone();
    std::thread::spawn(move || hide(&app));
}
pub fn on_destroyed(app: &AppHandle) {
    let app = app.clone();
    std::thread::spawn(move || {
        {
            let mut s = STATE.lock();
            if !matches!(&*s, PS::Destroying { .. }) {
                *s = PS::None; // destroyed from outside: next open recreates it
                OPEN.store(false, Ordering::SeqCst);
                PEEK.store(false, Ordering::SeqCst);
                crate::orb::set_summoned(false);
            }
        }
        release_camera(&app);
    });
}

/// Something wants the page alive while closed: a hint (bubble), or audio (captions).
pub fn hint_changed(app: &AppHandle, on: bool) {
    if on {
        warm(app);
    }
}
pub fn senses_changed(app: &AppHandle, audio: bool) {
    if audio {
        let st = app.state::<Arc<crate::AppState>>().inner().clone();
        if st.settings.lock().captions {
            warm(app);
        }
    }
}

// ---------------------------------------------------------------- geometry

struct Mon {
    wa: RECT,
    key: String,
    scale: f64,
}

fn mon_at(x: i32, y: i32) -> Mon {
    unsafe {
        let hm = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFOEXW::default();
        mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        let ok = GetMonitorInfoW(hm, &mut mi as *mut MONITORINFOEXW as *mut MONITORINFO).as_bool();
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(hm, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        let wa = if ok { mi.monitorInfo.rcWork } else { RECT { left: 0, top: 0, right: GetSystemMetrics(SM_CXSCREEN), bottom: GetSystemMetrics(SM_CYSCREEN) } };
        let n = mi.szDevice.iter().position(|c| *c == 0).unwrap_or(mi.szDevice.len());
        Mon { wa, key: String::from_utf16_lossy(&mi.szDevice[..n]), scale: dx.max(96) as f64 / 96.0 }
    }
}

/// Where the window goes: (x, y, w, h, grows up, left of the orb), physical px.
fn place(app: &AppHandle, open: bool) -> (i32, i32, i32, i32, bool, bool) {
    let (cw, ch) = SIZES.lock()[if open { 0 } else { 1 }];
    let anchor = *ANCHOR.lock();
    let orb = crate::orb::rect().unwrap_or_else(|| unsafe {
        let (sw, sh) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
        (sw - 112, sh - 192, sw - 40, sh - 120)
    });
    let (ocx, ocy) = ((orb.0 + orb.2) / 2, (orb.1 + orb.3) / 2);
    let m = mon_at(ocx, ocy);
    let s = m.scale;
    let (w, h) = ((cw * s).round() as i32, (ch * s).round() as i32);
    let mg = (MARGIN * s).round() as i32;
    let wa = m.wa;
    let (wcx, wcy) = ((wa.left + wa.right) / 2, (wa.top + wa.bottom) / 2);
    let clamp = |x: i32, y: i32| (x.min(wa.right - w + mg).max(wa.left - mg), y.min(wa.bottom - h + mg).max(wa.top - mg));
    if open {
        let st = app.state::<Arc<crate::AppState>>().inner().clone();
        let cfg = st.settings.lock();
        if cfg.surface_free {
            if let Some(&(dx, dy, up)) = cfg.surface_pos.get(&m.key) {
                let x = wa.left + dx;
                let y = if up { wa.top + dy - h } else { wa.top + dy };
                let (x, y) = clamp(x, y);
                return (x, y, w, h, up, x + w / 2 > ocx);
            }
        }
    }
    let left = ocx > wcx;
    let up = ocy > wcy;
    let gap = (GAP * s).round() as i32;
    let x = if left { orb.0 - gap - w + mg } else { orb.2 + gap - mg };
    let y = if open {
        if up { ocy + (anchor * s).round() as i32 - h } else { orb.1 - mg }
    } else if up {
        orb.3 + mg - h
    } else {
        orb.1 - mg
    };
    let (x, y) = clamp(x, y);
    (x, y, w, h, up, left)
}

/// WindowEvent::Moved for the surface: a user drag ends ~220 ms after the last move event.
pub fn on_moved(app: &AppHandle) {
    if !OPEN.load(Ordering::SeqCst) || ms().saturating_sub(PROG_AT.load(Ordering::SeqCst)) < 400 {
        return;
    }
    let gen = MOVE_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(220));
        if MOVE_GEN.load(Ordering::SeqCst) == gen {
            drag_end(&app);
        }
    });
}

fn drag_end(app: &AppHandle) {
    let Some(p) = app.get_webview_window("panel") else { return };
    let (Ok(pos), Ok(sz)) = (p.outer_position(), p.outer_size()) else { return };
    let (w, h) = (sz.width as i32, sz.height as i32);
    let m = mon_at(pos.x + w / 2, pos.y + h / 2);
    let s = m.scale;
    let (mg, snap, inset) = ((MARGIN * s).round() as i32, (SNAP * s).round() as i32, (SNAP_INSET * s).round() as i32);
    let wa = m.wa;
    let (mut x, mut y) = (pos.x, pos.y);
    let (cl, ct, cr, cb) = (x + mg, y + mg, x + w - mg, y + h - mg);
    if (cl - wa.left).abs() < snap + inset {
        x = wa.left + inset - mg;
    } else if (wa.right - cr).abs() < snap + inset {
        x = wa.right - inset - w + mg;
    }
    if (ct - wa.top).abs() < snap + inset {
        y = wa.top + inset - mg;
    } else if (wa.bottom - cb).abs() < snap + inset {
        y = wa.bottom - inset - h + mg;
    }
    x = x.min(wa.right - w + mg).max(wa.left - mg);
    y = y.min(wa.bottom - h + mg).max(wa.top - mg);
    let up = y + h / 2 > (wa.top + wa.bottom) / 2;
    let dy = if up { y + h - wa.top } else { y - wa.top };
    {
        let st = app.state::<Arc<crate::AppState>>().inner().clone();
        let mut cfg = st.settings.lock();
        cfg.surface_free = true;
        cfg.surface_pos.insert(m.key.clone(), (x - wa.left, dy, up));
        cfg.save();
    }
    if (x, y) != (pos.x, pos.y) {
        PROG_AT.store(ms(), Ordering::SeqCst);
        unsafe {
            let _ = SetWindowPos(HWND(hwnd_of(&p) as *mut _), HWND::default(), x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }
    let orb = crate::orb::rect().map(|o| (o.0 + o.2) / 2).unwrap_or(0);
    let left = x + w / 2 < orb;
    *LAYOUT.lock() = (up, left);
    let _ = app.emit_to("panel", "surface", json!({"open": true, "up": up, "left": left, "free": true}));
    crate::diag::event("surface_moved", json!({"snapped": (x, y) != (pos.x, pos.y)}));
}

/// The orb was dragged: an attached surface (or a peek) follows it.
pub fn orb_moved(app: &AppHandle) {
    let app = app.clone();
    std::thread::spawn(move || {
        let s = STATE.lock();
        if matches!(*s, PS::Visible) {
            apply(&app, false);
        }
    });
}

// ---------------------------------------------------------------- page commands

/// The page reports the size it needs for a mode ("open" or "peek"), in CSS px; for "open", `anchor` is the
/// distance from the window's bottom edge to the composer's centre. Returns the layout.
#[tauri::command]
pub fn surface_size(app: AppHandle, mode: String, w: f64, h: f64, anchor: Option<f64>) -> serde_json::Value {
    let i = if mode == "open" { 0 } else { 1 };
    let (w, h) = (w.clamp(120.0, 1400.0), h.clamp(40.0, 1400.0));
    let changed = {
        let mut sz = SIZES.lock();
        let old = sz[i];
        sz[i] = (w, h);
        let mut a = ANCHOR.lock();
        let ach = anchor.map(|v| (v - *a).abs() > 0.5).unwrap_or(false);
        if let Some(v) = anchor {
            *a = v;
        }
        (old.0 - w).abs() > 0.5 || (old.1 - h).abs() > 0.5 || ach
    };
    let showing_this = OPEN.load(Ordering::SeqCst) == (i == 0);
    if changed && showing_this {
        let s = STATE.lock();
        if matches!(*s, PS::Visible) {
            apply(&app, false);
        }
    }
    let (up, left) = *LAYOUT.lock();
    json!({"open": OPEN.load(Ordering::SeqCst), "up": up, "left": left})
}

/// Peek on/off while closed (hint bubble / caption ticker). `interactive`: it has buttons.
#[tauri::command]
pub fn surface_peek(app: AppHandle, on: bool, interactive: bool) {
    let was = PEEK.swap(on, Ordering::SeqCst);
    let hit_changed = PEEK_HIT.swap(interactive, Ordering::SeqCst) != interactive;
    if was != on || (on && hit_changed) {
        if OPEN.load(Ordering::SeqCst) {
            return;
        }
        sync(&app, false);
    }
}

/// Current mode for a page that just loaded.
#[tauri::command]
pub fn surface_state() -> serde_json::Value {
    let (up, left) = *LAYOUT.lock();
    json!({"open": OPEN.load(Ordering::SeqCst), "visible": matches!(*STATE.lock(), PS::Visible), "up": up, "left": left})
}

/// Forget the dragged position: the surface follows the orb again.
#[tauri::command]
pub fn surface_reattach(app: AppHandle) {
    {
        let st = app.state::<Arc<crate::AppState>>().inner().clone();
        let mut cfg = st.settings.lock();
        cfg.surface_free = false;
        cfg.surface_pos.clear();
        cfg.save();
    }
    let s = STATE.lock();
    if matches!(*s, PS::Visible) {
        apply(&app, false);
    }
}

// ---------------------------------------------------------------- settings window

pub fn open_settings(app: &AppHandle, section: Option<String>) {
    if let Some(w) = app.get_webview_window("settings") {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
        if let Some(s) = section {
            let _ = app.emit_to("settings", "settings-section", s);
        }
        return;
    }
    let url = format!("settings.html{}", section.map(|s| format!("#{s}")).unwrap_or_default());
    let name = {
        let st = app.state::<Arc<crate::AppState>>().inner().clone();
        let n = st.settings.lock().assistant_name.clone();
        n
    };
    let app = app.clone();
    std::thread::spawn(move || {
        let t0 = Instant::now();
        let r = WebviewWindowBuilder::new(&app, "settings", WebviewUrl::App(url.into()))
            .title(format!("{name} Settings"))
            .inner_size(920.0, 680.0)
            .min_inner_size(700.0, 480.0)
            .center()
            .background_color(Color(9, 20, 29, 255))
            .build();
        crate::diag::event("settings_open", json!({"ms": t0.elapsed().as_millis() as u64, "ok": r.is_ok()}));
    });
}

/// Open Settings (optionally at a section). The surface collapses so the window is not hidden behind it.
#[tauri::command(async)]
pub fn open_settings_window(app: AppHandle, section: Option<String>) {
    close_open(&app);
    open_settings(&app, section);
}

// ---------------------------------------------------------------- foreground / focus hotkey

fn hwnd_of(p: &WebviewWindow) -> isize {
    p.hwnd().map(|h| h.0 as isize).unwrap_or(0)
}

fn force_fg(h: isize) {
    if h == 0 {
        return;
    }
    unsafe {
        let hw = HWND(h as *mut _);
        if !IsWindow(hw).as_bool() {
            return;
        }
        if IsIconic(hw).as_bool() {
            let _ = ShowWindow(hw, SW_RESTORE);
        }
        let fg = GetForegroundWindow();
        let (cur, fgt) = (GetCurrentThreadId(), GetWindowThreadProcessId(fg, None));
        let attached = fgt != 0 && fgt != cur && AttachThreadInput(fgt, cur, true).as_bool();
        let _ = BringWindowToTop(hw);
        if !SetForegroundWindow(hw).as_bool() {
            keybd_event(0x12, 0, Default::default(), 0); // ALT trick
            keybd_event(0x12, 0, KEYEVENTF_KEYUP, 0);
            let _ = SetForegroundWindow(hw);
        }
        if attached {
            let _ = AttachThreadInput(fgt, cur, false);
        }
    }
}

fn foreign_fg() -> isize {
    unsafe {
        let fg = GetForegroundWindow();
        let mut pid = 0u32;
        GetWindowThreadProcessId(fg, Some(&mut pid));
        if fg.0.is_null() || pid == GetCurrentProcessId() { 0 } else { fg.0 as isize }
    }
}

/// Ctrl+Alt+A: from any app, jump into the ask box; pressed again (while we have the keyboard), go back to the
/// previous window and leave the surface open.
pub fn focus_toggle(app: &AppHandle) {
    let app = app.clone();
    std::thread::spawn(move || {
        let ph = app.get_webview_window("panel").map(|p| hwnd_of(&p)).unwrap_or(0);
        let fg = unsafe { GetForegroundWindow().0 as isize };
        let open = OPEN.load(Ordering::SeqCst);
        let action;
        if open && ph != 0 && fg == ph {
            action = "return";
            force_fg(PREV_FG.load(Ordering::SeqCst));
            let _ = app.emit_to("panel", "surface-blur", ());
        } else {
            FOCUS_ASK.store(true, Ordering::SeqCst);
            if open {
                action = "focus";
                let f = foreign_fg();
                if f != 0 {
                    PREV_FG.store(f, Ordering::SeqCst);
                }
                force_fg(ph);
                if let Some(p) = app.get_webview_window("panel") {
                    let _ = p.set_focus();
                }
            } else {
                action = "show";
                show(&app);
            }
            let _ = app.emit_to("panel", "focus-ask", ());
        }
        crate::diag::event("hotkey", json!({"key": "focus", "action": action}));
    });
}

#[tauri::command]
pub fn take_focus_ask() -> bool {
    FOCUS_ASK.swap(false, Ordering::SeqCst)
}

// ---------------------------------------------------------------- hotkeys
//
// ONE table drives everything: registration, the Settings UI (`hotkey_table`) and the handler.
// Overrides live in `Settings.hotkeys` (action id -> "Ctrl+Alt+X"); a missing entry means the default.

/// (action id, default combo, label shown in Settings)
pub const TABLE: [(&str, &str, &str); 7] = [
    ("main", "Ctrl+Alt+A", "Summon / focus Adsum (again: back to your previous window)"),
    ("pause", "Ctrl+Alt+P", "Pause / resume all senses"),
    ("mic", "Ctrl+Alt+1", "Toggle microphone"),
    ("sys", "Ctrl+Alt+2", "Toggle system audio"),
    ("screen", "Ctrl+Alt+3", "Toggle screen"),
    ("camera", "Ctrl+Alt+4", "Toggle camera"),
    ("all", "Ctrl+Alt+0", "Toggle all senses together"),
];
static REG: Mutex<[Option<Shortcut>; 7]> = Mutex::new([None, None, None, None, None, None, None]);
/// Senses that were on when everything was last switched off (pause / "all" toggle); [mic, sys, screen, camera, files].
static LAST_SET: Mutex<Option<[bool; 5]>> = Mutex::new(None);

fn effective(s: &crate::tiering::Settings, i: usize) -> String {
    s.hotkeys.get(TABLE[i].0).cloned().unwrap_or_else(|| TABLE[i].1.to_string())
}

/// Called by lib.rs `pause_all` (tray, hotkeys): remember what was on so resume can restore it.
pub fn remember_set(st: &crate::AppState) {
    let f = *st.flags.lock();
    if f.mic || f.sys || f.screen || f.camera || f.files {
        *LAST_SET.lock() = Some([f.mic, f.sys, f.screen, f.camera, f.files]);
    }
}

pub fn on_shortcut(app: &AppHandle, sc: &Shortcut) {
    let Some(i) = REG.lock().iter().position(|s| s.as_ref() == Some(sc)) else { return };
    let id = TABLE[i].0;
    let app = app.clone();
    // never work on the shortcut-handler thread: senses can take a moment to start
    std::thread::spawn(move || {
        let st = app.state::<Arc<crate::AppState>>().inner().clone();
        let f = *st.flags.lock();
        match id {
            "main" => focus_toggle(&app),
            "pause" | "all" => toggle_all(&app, &st, id),
            sense => {
                let on = match sense {
                    "mic" => f.mic,
                    "sys" => f.sys,
                    "screen" => f.screen,
                    _ => f.camera,
                };
                crate::diag::event("hotkey", json!({"key": id, "action": if on { "off" } else { "on" }}));
                set_sense_checked(&app, &st, sense, !on);
            }
        }
    });
}

fn set_sense_checked(app: &AppHandle, st: &Arc<crate::AppState>, name: &str, on: bool) {
    if name == "camera" && on {
        act(app, Act::Warm); // the camera is held by the panel webview: make sure it exists (hidden is fine)
    }
    if let Err(e) = crate::apply_sense(app, st, name, on) {
        crate::diag::event("hotkey_error", json!({"key": name, "err": e}));
        let _ = app.emit("hotkey-error", format!("Could not turn {name} {}: {e}", if on { "on" } else { "off" }));
    }
}

/// "pause" and "all": any sense on -> remember the set, turn everything off; otherwise restore the last set
/// (or Mic + System + Screen when there is none).
fn toggle_all(app: &AppHandle, st: &Arc<crate::AppState>, id: &str) {
    let f = *st.flags.lock();
    if f.mic || f.sys || f.screen || f.camera || f.files {
        crate::diag::event("hotkey", json!({"key": id, "action": "all_off"}));
        crate::pause_all(app, st); // remembers the set via remember_set
    } else {
        let set = (*LAST_SET.lock()).unwrap_or([true, true, true, false, false]);
        crate::diag::event("hotkey", json!({"key": id, "action": "all_on", "set": set}));
        for (name, on) in ["mic", "sys", "screen", "camera", "files"].into_iter().zip(set) {
            if on {
                set_sense_checked(app, st, name, true);
            }
        }
    }
}

fn parse(v: &str) -> Result<Shortcut, String> {
    let sc: Shortcut = v.trim().parse().map_err(|e| format!("not a valid shortcut ({e})"))?;
    if sc.mods.is_empty() {
        return Err("include Ctrl, Alt or Shift".into());
    }
    Ok(sc)
}

/// Startup: register the effective hotkeys; failures are logged and visible via `hotkey_table`.
pub fn register_all(app: &AppHandle) {
    let st = app.state::<Arc<crate::AppState>>().inner().clone();
    let s = st.settings.lock().clone();
    let gs = app.global_shortcut();
    for i in 0..TABLE.len() {
        match parse(&effective(&s, i)) {
            Ok(sc) => match gs.register(sc.clone()) {
                Ok(()) => REG.lock()[i] = Some(sc),
                Err(e) => crate::diag::event("hotkey_error", json!({"key": TABLE[i].0, "err": e.to_string()})),
            },
            Err(e) => crate::diag::event("hotkey_error", json!({"key": TABLE[i].0, "err": e})),
        }
    }
}

/// Rows for the Settings UI: id, label, default, current value, registered (false = taken by another app).
#[tauri::command]
pub fn hotkey_table(st: State<'_, Arc<crate::AppState>>) -> serde_json::Value {
    let s = st.settings.lock().clone();
    let reg = REG.lock();
    json!(TABLE.iter().enumerate().map(|(i, (id, def, label))| json!({"id": id, "label": label, "default": def, "value": effective(&s, i), "registered": reg[i].is_some()})).collect::<Vec<_>>())
}

/// Change a hotkey at runtime ("" = back to default). On failure (invalid, duplicate, taken by another app)
/// the old one stays and the error text is for inline display.
#[tauri::command(async)]
pub fn set_hotkey(app: AppHandle, st: State<'_, Arc<crate::AppState>>, id: String, value: String) -> Result<String, String> {
    let i = TABLE.iter().position(|t| t.0 == id).ok_or("unknown hotkey")?;
    let v = if value.trim().is_empty() { TABLE[i].1.to_string() } else { value.trim().to_string() };
    let sc = parse(&v)?;
    let old = REG.lock()[i].clone();
    if old.as_ref() == Some(&sc) {
        return Ok(v);
    }
    if REG.lock().iter().enumerate().any(|(j, s)| j != i && s.as_ref() == Some(&sc)) {
        return Err("already used by another Adsum shortcut".into());
    }
    let gs = app.global_shortcut();
    gs.register(sc.clone()).map_err(|_| "taken by another app, kept the old shortcut".to_string())?;
    if let Some(o) = old {
        let _ = gs.unregister(o);
    }
    REG.lock()[i] = Some(sc);
    {
        let mut s = st.settings.lock();
        if v == TABLE[i].1 {
            s.hotkeys.remove(TABLE[i].0);
        } else {
            s.hotkeys.insert(TABLE[i].0.to_string(), v.clone());
        }
        s.save();
    }
    crate::diag::event("hotkey_set", json!({"key": id, "value": v}));
    Ok(v)
}

/// After the assistant is renamed: "Ctrl+Alt+<first letter>" when that letter differs from the main hotkey's
/// letter (and is not already used by another Adsum shortcut), else None. The UI can offer it.
pub fn suggest_for_name(s: &crate::tiering::Settings, name: &str) -> Option<String> {
    let l = name.trim().chars().next().filter(|c| c.is_ascii_alphabetic())?.to_ascii_uppercase();
    let cand = format!("Ctrl+Alt+{l}");
    let main = effective(s, 0);
    if main.rsplit('+').next().map(|k| k.eq_ignore_ascii_case(&l.to_string())).unwrap_or(false) {
        return None;
    }
    if (0..TABLE.len()).any(|i| effective(s, i).eq_ignore_ascii_case(&cand)) {
        return None;
    }
    Some(cand)
}
#[tauri::command]
pub fn suggest_hotkey_for_name(st: State<'_, Arc<crate::AppState>>, name: String) -> Option<String> {
    suggest_for_name(&st.settings.lock(), &name)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn suggestions() {
        let s = crate::tiering::Settings::default();
        assert_eq!(suggest_for_name(&s, "Jarvis").as_deref(), Some("Ctrl+Alt+J"));
        assert_eq!(suggest_for_name(&s, "adsum"), None); // same letter as Ctrl+Alt+A
        assert_eq!(suggest_for_name(&s, "Pat"), None); // P is the pause hotkey
        assert_eq!(suggest_for_name(&s, "  "), None);
    }
    #[test]
    fn table_parses() {
        for (_, d, _) in TABLE {
            assert!(parse(d).is_ok(), "{d}");
        }
    }
}
