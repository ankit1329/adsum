//! Native orb: a layered, per-pixel-alpha, topmost tool window. No webview.
//! A pre-rendered 3D glass sphere (assets/orb3d) is composed at runtime with state overlays
//! (audio arcs, screen arc, camera dot, hint badge, developer dot, busy arc, hover, paused).
//! A timer runs only while something is animating; otherwise the orb costs zero CPU.
//! Left click toggles the panel, dragging moves it, right click shows a small menu.
use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, AtomicU32, AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::Instant;
use tauri::{AppHandle, Manager};
use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::WindowsAndMessaging::*;

static APP: OnceLock<AppHandle> = OnceLock::new();
static T0: OnceLock<Instant> = OnceLock::new();
static HWND_RAW: AtomicIsize = AtomicIsize::new(0);
static DOWN: AtomicBool = AtomicBool::new(false);
static DRAGGED: AtomicBool = AtomicBool::new(false);
static CUR: [AtomicI32; 2] = [AtomicI32::new(0), AtomicI32::new(0)];
static ORG: [AtomicI32; 2] = [AtomicI32::new(0), AtomicI32::new(0)];
const WM_REFRESH: u32 = WM_APP + 1;
const TIMER_ANIM: usize = 1;
const WM_MOUSELEAVE: u32 = 0x02A3;

// state (set from any thread, read on the orb thread)
static AUDIO: AtomicBool = AtomicBool::new(false);
static SCREEN: AtomicBool = AtomicBool::new(false);
static CAMERA: AtomicBool = AtomicBool::new(false);
static BUSY: AtomicBool = AtomicBool::new(false);
static HINT: AtomicBool = AtomicBool::new(false);
static PAUSED: AtomicBool = AtomicBool::new(false);
static HOVER: AtomicBool = AtomicBool::new(false);
static LEVEL: AtomicU32 = AtomicU32::new(0);
static LEVEL_AT: AtomicU64 = AtomicU64::new(0);
static TIMER_ON: AtomicBool = AtomicBool::new(false);
static SUMMONED: AtomicBool = AtomicBool::new(false);
static PRESSED: AtomicBool = AtomicBool::new(false);
static CLICK_AT: AtomicU64 = AtomicU64::new(0);
static HOVER_CB: OnceLock<fn(bool)> = OnceLock::new();
/// Push-to-talk is recording (shown like any other listening).
static PTT: AtomicBool = AtomicBool::new(false);
static HINT_AT: AtomicU64 = AtomicU64::new(0);
const HINT_BREATHE_MS: u64 = 8000;
/// The PC is locked: nothing may switch itself on.
static LOCKED: AtomicBool = AtomicBool::new(false);
/// Another launch asks this instance to show itself (wParam = data folder tag).
const WM_SUMMON: u32 = WM_APP + 2;

pub(crate) fn app() -> Option<&'static AppHandle> {
    APP.get()
}

pub fn locked() -> bool {
    LOCKED.load(Ordering::Relaxed)
}

pub fn set_ptt(on: bool) {
    flag(&PTT, on);
}

/// FNV-1a of the data folder: test copies with their own folder don't collide.
fn instance_tag() -> u64 {
    let dir = crate::diag::data_dir().map(|d| d.to_string_lossy().to_lowercase()).unwrap_or_default();
    dir.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3))
}

/// One Adsum per data folder. False = another one is running (it was asked to show itself): exit.
pub fn single_instance() -> bool {
    use windows::Win32::System::Threading::CreateMutexW;
    let tag = instance_tag();
    let name: Vec<u16> = format!("Local\\Adsum-{tag:016x}").encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let Ok(h) = CreateMutexW(None, false, windows::core::PCWSTR(name.as_ptr())) else { return true };
        if GetLastError() != ERROR_ALREADY_EXISTS {
            return true; // the handle is deliberately never closed: held for the life of the process
        }
        let _ = CloseHandle(h);
        if !std::env::args().any(|a| a == "--background") {
            let mut prev = HWND::default();
            while let Ok(w) = FindWindowExW(HWND::default(), prev, w!("AdsumOrb"), windows::core::PCWSTR::null()) {
                let mut pid = 0u32;
                GetWindowThreadProcessId(w, Some(&mut pid));
                let _ = AllowSetForegroundWindow(pid); // so it can take the keyboard
                let _ = PostMessageW(w, WM_SUMMON, WPARAM(tag as usize), LPARAM(0));
                prev = w;
            }
        }
    }
    false
}

/// Why senses were paused behind the user's back (1 = locked, 2 = slept), to be told when they are back.
static AWAY: AtomicU32 = AtomicU32::new(0);

/// Locked or going to sleep: nothing keeps listening or watching.
fn pause_for(why: u32) {
    let Some(app) = APP.get() else { return };
    let app = app.clone();
    std::thread::spawn(move || {
        let st = app.state::<std::sync::Arc<crate::AppState>>().inner().clone();
        let f = *st.flags.lock();
        if !(f.mic || f.sys || f.screen || f.camera || f.files) {
            return;
        }
        crate::stop_all_senses(&app, &st);
        AWAY.store(why, Ordering::Relaxed);
    });
}

/// The user is back: a message posted while away would have expired unseen.
fn welcome_back() {
    let why = match AWAY.swap(0, Ordering::Relaxed) {
        1 => "was locked",
        2 => "went to sleep",
        _ => return,
    };
    let Some(app) = APP.get() else { return };
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(1500));
        crate::panel::notice(&app, format!("Senses were paused because the PC {why}. Resume turns them back on."), false);
    });
}

/// Monitors changed: keep the orb's home on a connected screen.
unsafe fn rehome(h: HWND) {
    let mut r = RECT::default();
    let _ = GetWindowRect(h, &mut r);
    let sz = r.right - r.left;
    let (hx, hy) = (HOME[0].load(Ordering::Relaxed), HOME[1].load(Ordering::Relaxed));
    let hm = MonitorFromPoint(POINT { x: hx + sz / 2, y: hy + sz / 2 }, MONITOR_DEFAULTTONEAREST);
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    if !GetMonitorInfoW(hm, &mut mi).as_bool() {
        return;
    }
    let wa = mi.rcWork;
    let x = hx.clamp(wa.left, (wa.right - sz).max(wa.left));
    let y = hy.clamp(wa.top, (wa.bottom - sz).max(wa.top));
    HOME[0].store(x, Ordering::Relaxed);
    HOME[1].store(y, Ordering::Relaxed);
    DOCKED.store(false, Ordering::Relaxed);
    DOCK_ARMED.store(false, Ordering::Relaxed);
    let _ = KillTimer(h, TIMER_DOCK);
    SLIDE.with(|s| s.set(None));
    let _ = SetWindowPos(h, HWND::default(), x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
    on_refresh(h);
    if let Some(app) = APP.get() {
        crate::panel::orb_moved(app);
    }
}

static OPACITY: AtomicU32 = AtomicU32::new(0x3F666666); // 0.9

/// Resting opacity of the orb, 0.3..1.0 (default 0.9). It eases to 1.0 while hovered, dragged or busy.
pub fn set_opacity(v: f32) {
    OPACITY.store(v.clamp(0.3, 1.0).to_bits(), Ordering::Relaxed);
    refresh();
}

fn op_target() -> f32 {
    if HOVER.load(Ordering::Relaxed) || DOWN.load(Ordering::Relaxed) || BUSY.load(Ordering::Relaxed) {
        1.0
    } else {
        f32::from_bits(OPACITY.load(Ordering::Relaxed))
    }
}

/// The conversation surface is open: the orb dims and settles back.
pub fn set_summoned(on: bool) {
    flag(&SUMMONED, on);
}

/// Pointer is over the orb.
pub fn is_hovered() -> bool {
    HOVER.load(Ordering::Relaxed)
}

/// Register a callback for hover enter/leave (runs on the orb thread: keep it tiny, e.g. emit an event).
/// The app also emits the Tauri event "orb-hover" (bool payload) on every change.
pub fn on_hover(cb: fn(bool)) {
    let _ = HOVER_CB.set(cb);
}

fn hover_changed(on: bool) {
    if let Some(cb) = HOVER_CB.get() {
        cb(on);
    }
    if let Some(app) = APP.get() {
        use tauri::Emitter;
        let _ = app.emit("orb-hover", on);
        crate::panel::orb_hover(app, on);
    }
}

static AUTO: AtomicBool = AtomicBool::new(false);
/// Auto mode is managing senses: a small teal badge (static: no animation loop) at the top left of the orb.
pub fn set_auto(on: bool) {
    flag(&AUTO, on);
}

// logical design size of the orb window and the pre-rendered scales (72 * 1, 1.5, 2, 3)
const SIZES: [i32; 4] = [72, 108, 144, 216];
static SPRITES: [&[u8]; 4] = [
    include_bytes!("../assets/orb3d/orb-72.png"),
    include_bytes!("../assets/orb3d/orb-108.png"),
    include_bytes!("../assets/orb3d/orb-144.png"),
    include_bytes!("../assets/orb3d/orb-216.png"),
];

fn hwnd() -> HWND {
    HWND(HWND_RAW.load(Ordering::Relaxed) as *mut c_void)
}

fn now_ms() -> u64 {
    T0.get_or_init(Instant::now).elapsed().as_millis() as u64
}

fn refresh() {
    if HWND_RAW.load(Ordering::Relaxed) != 0 {
        unsafe {
            let _ = PostMessageW(hwnd(), WM_REFRESH, WPARAM(0), LPARAM(0));
        }
    }
}

fn flag(a: &AtomicBool, on: bool) {
    if a.swap(on, Ordering::Relaxed) != on {
        refresh();
    }
}

/// Legacy state name from the app: "idle", "ears" (audio), "eyes" (screen), "camera", "full" (audio + screen).
/// Prefer `set_senses`, which can express every combination (including camera + audio).
pub fn set(name: &str) {
    let (a, s, c) = match name {
        "ears" => (true, false, false),
        "eyes" => (false, true, false),
        "camera" => (false, false, true),
        "full" => (true, true, false),
        _ => (false, false, false),
    };
    set_senses(a, s, c);
}

/// Which senses are on: audio (mic or system), screen, camera.
pub fn set_senses(audio: bool, screen: bool, camera: bool) {
    let ch = (AUDIO.swap(audio, Ordering::Relaxed) != audio)
        | (SCREEN.swap(screen, Ordering::Relaxed) != screen)
        | (CAMERA.swap(camera, Ordering::Relaxed) != camera);
    if ch {
        refresh();
    }
}

/// Soft amber "hint" badge (a source is active while its sense is off).
pub fn set_hint(on: bool) {
    if on && !HINT.load(Ordering::Relaxed) {
        HINT_AT.store(now_ms(), Ordering::Relaxed);
    }
    flag(&HINT, on);
}

/// The badge breathes for a few seconds, then stays still (no animation loop for as long as music plays).
fn hint_breathing() -> bool {
    HINT.load(Ordering::Relaxed) && now_ms().saturating_sub(HINT_AT.load(Ordering::Relaxed)) < HINT_BREATHE_MS
}

/// A slow rotating light arc around the rim while an ask is running.
pub fn set_busy(on: bool) {
    flag(&BUSY, on);
}

/// Everything paused: the orb is desaturated.
pub fn set_paused(on: bool) {
    flag(&PAUSED, on);
}

/// Audio level 0..1 (raw RMS-ish; boosted internally). Cheap: no message is posted,
/// the running animation timer picks it up.
pub fn set_level(v: f32) {
    LEVEL.store(v.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    LEVEL_AT.store(now_ms(), Ordering::Relaxed);
}

/// Orb "home" rectangle (left, top, right, bottom) in physical pixels: where it sits when not docked away
/// (surfaces anchor here even while the orb is tucked into the screen edge or hidden).
pub fn rect() -> Option<(i32, i32, i32, i32)> {
    if HWND_RAW.load(Ordering::Relaxed) == 0 {
        return None;
    }
    let mut r = RECT::default();
    unsafe { GetWindowRect(hwnd(), &mut r).ok()? };
    let sz = r.right - r.left;
    let (x, y) = (HOME[0].load(Ordering::Relaxed), HOME[1].load(Ordering::Relaxed));
    if HOME_SET.load(Ordering::Relaxed) {
        return Some((x, y, x + sz, y + sz));
    }
    Some((r.left, r.top, r.right, r.bottom))
}

// ---------------------------------------------------------------- idle behaviour, click-through

/// 0 = stay, 1 = dock to edge (default), 2 = hidden (hotkey and tray only).
static IDLE_MODE: AtomicU32 = AtomicU32::new(1);
static DOCKED: AtomicBool = AtomicBool::new(false);
static DOCK_ARMED: AtomicBool = AtomicBool::new(false);
static HOME: [AtomicI32; 2] = [AtomicI32::new(0), AtomicI32::new(0)];
static HOME_SET: AtomicBool = AtomicBool::new(false);
const TIMER_DOCK: usize = 2;
const DOCK_AFTER_MS: u32 = 5000;
const SLIDE_MS: f32 = 260.0;
thread_local!(static SLIDE: std::cell::Cell<Option<(i32, i32, i32, i32, u64)>> = const { std::cell::Cell::new(None) });

/// "stay" | "dock" | "hidden"
pub fn set_idle_mode(mode: &str) {
    IDLE_MODE.store(match mode { "stay" => 0, "hidden" => 2, _ => 1 }, Ordering::Relaxed);
    refresh();
}

fn active() -> bool {
    BUSY.load(Ordering::Relaxed)
        || HINT.load(Ordering::Relaxed)
        || AUDIO.load(Ordering::Relaxed)
        || SCREEN.load(Ordering::Relaxed)
        || CAMERA.load(Ordering::Relaxed)
        || SUMMONED.load(Ordering::Relaxed)
        || HOVER.load(Ordering::Relaxed)
        || DOWN.load(Ordering::Relaxed)
        || PTT.load(Ordering::Relaxed)
}

fn sliding() -> bool {
    SLIDE.with(|s| s.get().is_some())
}

unsafe fn slide_to(h: HWND, x: i32, y: i32) {
    let mut r = RECT::default();
    let _ = GetWindowRect(h, &mut r);
    if (r.left, r.top) == (x, y) {
        return;
    }
    SLIDE.with(|s| s.set(Some((r.left, r.top, x, y, now_ms()))));
    SetTimer(h, TIMER_ANIM, 16, None);
    TIMER_ON.store(true, Ordering::Relaxed);
}

/// One animation step of a dock / undock slide (ease-out cubic).
unsafe fn slide_step(h: HWND) {
    let Some((fx, fy, tx, ty, t0)) = SLIDE.with(|s| s.get()) else { return };
    let t = (now_ms().saturating_sub(t0) as f32 / SLIDE_MS).min(1.0);
    let e = 1.0 - (1.0 - t).powi(3);
    let (x, y) = (fx + ((tx - fx) as f32 * e).round() as i32, fy + ((ty - fy) as f32 * e).round() as i32);
    let _ = SetWindowPos(h, HWND::default(), x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
    if t >= 1.0 {
        SLIDE.with(|s| s.set(None));
    }
}

/// Tuck into the nearest screen edge (within ~60 px), leaving a slim sliver of the sphere. Only edges with nothing
/// beyond them (no taskbar, no neighbouring monitor).
unsafe fn try_dock(h: HWND) {
    let mut r = RECT::default();
    let _ = GetWindowRect(h, &mut r);
    let sz = r.right - r.left;
    let (hx, hy) = (HOME[0].load(Ordering::Relaxed), HOME[1].load(Ordering::Relaxed));
    let hm = MonitorFromPoint(POINT { x: hx + sz / 2, y: hy + sz / 2 }, MONITOR_DEFAULTTONEAREST);
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    if !GetMonitorInfoW(hm, &mut mi).as_bool() {
        return;
    }
    let (wa, mr) = (mi.rcWork, mi.rcMonitor);
    let s = sz as f32 / 72.0;
    let near = (60.0 * s) as i32;
    let sliver = (14.0 * s) as i32;
    let off = |u: f32| (sz as f32 * u / 288.0) as i32; // sphere edges inside the sprite
    let (sl, sr, st, sb) = (hx + off(CX - R), hx + off(CX + R), hy + off(CY - R), hy + off(CY + R));
    let free = |x: i32, y: i32| MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONULL).is_invalid();
    let cy = hy + sz / 2;
    let cx = hx + sz / 2;
    let mut best: Option<(i32, i32, i32)> = None; // (distance, x, y)
    let mut consider = |d: i32, ok: bool, x: i32, y: i32| {
        if ok && d <= near && best.map(|b| d < b.0).unwrap_or(true) {
            best = Some((d, x, y));
        }
    };
    consider(wa.right - sr, wa.right == mr.right && free(mr.right + 2, cy), wa.right - sliver - off(CX - R), hy);
    consider(sl - wa.left, wa.left == mr.left && free(mr.left - 3, cy), wa.left + sliver - off(CX + R), hy);
    consider(st - wa.top, wa.top == mr.top && free(cx, mr.top - 3), hx, wa.top + sliver - off(CY + R));
    consider(wa.bottom - sb, wa.bottom == mr.bottom && free(cx, mr.bottom + 2), hx, wa.bottom - sliver - off(CY - R));
    if let Some((_, x, y)) = best {
        DOCKED.store(true, Ordering::Relaxed);
        slide_to(h, x, y);
    }
}

unsafe fn undock(h: HWND) {
    if DOCKED.swap(false, Ordering::Relaxed) {
        slide_to(h, HOME[0].load(Ordering::Relaxed), HOME[1].load(Ordering::Relaxed));
    }
}

/// Called after every state change on the orb thread: visibility by mode, dock countdown, undock when anything
/// is going on.
unsafe fn idle_tick(h: HWND) {
    let mode = IDLE_MODE.load(Ordering::Relaxed);
    let vis = IsWindowVisible(h).as_bool();
    // "hidden" only hides an orb with nothing on: listening / watching always shows
    let sensing = AUDIO.load(Ordering::Relaxed) || SCREEN.load(Ordering::Relaxed) || CAMERA.load(Ordering::Relaxed) || PTT.load(Ordering::Relaxed);
    if mode == 2 && !sensing {
        if vis {
            let _ = ShowWindow(h, SW_HIDE);
        }
        let _ = KillTimer(h, TIMER_DOCK);
        return;
    } else if !vis {
        let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
    }
    if mode == 1 && !active() {
        // arm once per idle stretch (refreshes during animations must not keep restarting the countdown)
        if !DOCKED.load(Ordering::Relaxed) && !sliding() && !DOCK_ARMED.swap(true, Ordering::Relaxed) {
            SetTimer(h, TIMER_DOCK, DOCK_AFTER_MS, None);
        }
    } else {
        if DOCK_ARMED.swap(false, Ordering::Relaxed) {
            let _ = KillTimer(h, TIMER_DOCK);
        }
        undock(h);
    }
}


pub fn screen_height() -> i32 {
    unsafe { GetSystemMetrics(SM_CYSCREEN) }
}

pub fn start(app: AppHandle, initial: &'static str) {
    let _ = APP.set(app);
    {
        let s = crate::tiering::Settings::load();
        set_opacity(s.orb_opacity as f32 / 100.0);
        set_idle_mode(&s.orb_idle);
    }
    let _ = T0.set(Instant::now());
    set(initial);
    // debug probe: ADSUM_ORB_DEMO=busy,audio,screen,camera,hint,paused forces those states
    if let Ok(d) = std::env::var("ADSUM_ORB_DEMO") {
        set_senses(d.contains("audio"), d.contains("screen"), d.contains("camera"));
        BUSY.store(d.contains("busy"), Ordering::Relaxed);
        HINT.store(d.contains("hint"), Ordering::Relaxed);
        PAUSED.store(d.contains("paused"), Ordering::Relaxed);
        if d.contains("audio") {
            std::thread::spawn(|| loop {
                std::thread::sleep(std::time::Duration::from_millis(80));
                let t = now_ms() as f32 / 1000.0;
                set_level(((t * 3.0).sin() * 0.5 + 0.5) * 0.2);
            });
        }
    }
    std::thread::Builder::new()
        .name("orb".into())
        .spawn(move || unsafe { run() })
        .ok();
}

/// Index into SIZES for a DPI (nearest pre-rendered scale, ties go up).
fn scale_index(dpi: u32) -> usize {
    let s = dpi.max(96) as f32 / 96.0;
    let mut best = 0;
    for (i, sz) in SIZES.iter().enumerate() {
        if (*sz as f32 / 72.0 - s).abs() <= (SIZES[best] as f32 / 72.0 - s).abs() {
            best = i;
        }
    }
    best
}

unsafe fn run() {
    let Ok(hinst) = GetModuleHandleW(None) else { return };
    let class = w!("AdsumOrb");
    let wc = WNDCLASSW {
        lpfnWndProc: Some(wndproc),
        hInstance: hinst.into(),
        lpszClassName: class,
        hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
        ..Default::default()
    };
    RegisterClassW(&wc);
    let size = SIZES[scale_index(GetDpiForSystem())];
    let (mut x, mut y) = (GetSystemMetrics(SM_CXSCREEN) - size - 40, GetSystemMetrics(SM_CYSCREEN) - size - 120);
    // remembered position, if it is still on a connected monitor
    if let Some((sx, sy)) = crate::tiering::Settings::load().orb_pos {
        if !MonitorFromPoint(POINT { x: sx + size / 2, y: sy + size / 2 }, MONITOR_DEFAULTTONULL).is_invalid() {
            (x, y) = (sx, sy);
        }
    }
    let Ok(h) = CreateWindowExW(
        WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
        class,
        w!("Adsum"),
        WS_POPUP,
        x,
        y,
        size,
        size,
        HWND::default(),
        HMENU::default(),
        hinst,
        None,
    ) else {
        return;
    };
    HWND_RAW.store(h.0 as isize, Ordering::Relaxed);
    // the window may land on a monitor with a different DPI than the system one
    let want = SIZES[scale_index(GetDpiForWindow(h))];
    if want != size {
        resize_keep_center(h, want);
    }
    set_home(h);
    if IDLE_MODE.load(Ordering::Relaxed) != 2 {
        let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
    }
    create_hit(hinst.into());
    let _ = windows::Win32::System::RemoteDesktop::WTSRegisterSessionNotification(h, windows::Win32::System::RemoteDesktop::NOTIFY_FOR_THIS_SESSION);
    on_refresh(h);
    let mut msg = MSG::default();
    while GetMessageW(&mut msg, HWND::default(), 0, 0).as_bool() {
        let _ = TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
}

unsafe fn resize_keep_center(h: HWND, new: i32) {
    let mut r = RECT::default();
    let _ = GetWindowRect(h, &mut r);
    let (cx, cy) = ((r.left + r.right) / 2, (r.top + r.bottom) / 2);
    let _ = SetWindowPos(h, HWND::default(), cx - new / 2, cy - new / 2, new, new, SWP_NOZORDER | SWP_NOACTIVATE);
    if !DOCKED.load(Ordering::Relaxed) {
        set_home(h);
    }
}

/// Remember the current position as home (not while docked away).
unsafe fn set_home(h: HWND) {
    let mut r = RECT::default();
    let _ = GetWindowRect(h, &mut r);
    HOME[0].store(r.left, Ordering::Relaxed);
    HOME[1].store(r.top, Ordering::Relaxed);
    HOME_SET.store(true, Ordering::Relaxed);
}

// ---------------------------------------------------------------- surface + base sprite

struct Surf {
    mem: HDC,
    bmp: HBITMAP,
    bits: *mut u8,
    px: i32,
}
thread_local! {
    static SURF: RefCell<Option<Surf>> = const { RefCell::new(None) };
    static BASE: RefCell<Option<(i32, Vec<u8>)>> = const { RefCell::new(None) };
}

/// Premultiplied BGRA pixels of the sprite for this size index.
fn load_base(idx: usize) -> Option<Vec<u8>> {
    let img = tauri::image::Image::from_bytes(SPRITES[idx]).ok()?;
    let mut out = img.rgba().to_vec();
    for p in out.chunks_exact_mut(4) {
        let a = p[3] as u32;
        let (r, g, b) = (p[0] as u32, p[1] as u32, p[2] as u32);
        p[0] = (b * a / 255) as u8;
        p[1] = (g * a / 255) as u8;
        p[2] = (r * a / 255) as u8;
    }
    Some(out)
}

unsafe fn ensure_surf(px: i32) -> bool {
    SURF.with(|s| {
        let mut s = s.borrow_mut();
        if let Some(cur) = s.as_ref() {
            if cur.px == px {
                return true;
            }
            let _ = DeleteObject(cur.bmp);
            let _ = DeleteDC(cur.mem);
            *s = None;
        }
        let screen = GetDC(HWND::default());
        let mem = CreateCompatibleDC(screen);
        ReleaseDC(HWND::default(), screen);
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: px,
                biHeight: -px,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        match CreateDIBSection(mem, &bmi, DIB_RGB_COLORS, &mut bits, HANDLE::default(), 0) {
            Ok(bmp) if !bits.is_null() => {
                SelectObject(mem, bmp);
                *s = Some(Surf { mem, bmp, bits: bits as *mut u8, px });
                true
            }
            _ => {
                let _ = DeleteDC(mem);
                false
            }
        }
    })
}

// ---------------------------------------------------------------- composing

const CX: f32 = 144.0;
const CY: f32 = 138.0;
const R: f32 = 98.0;

struct Frame {
    audio: bool,
    screen: bool,
    camera: bool,
    busy: bool,
    hint: bool,
    paused: bool,
    hover: f32,
    summon: f32,
    sq: f32,
    pulse: f32, // click pulse progress 0..1, or -1
    dev: bool,
    auto: bool,
    /// the hint badge has stopped breathing
    still: bool,
    t: f32,
    energy: f32,
    op: f32,
}

/// Spring-animated scalars (orb thread only): hover 0..1, summon 0..1, squash (+ pressed, - stretch).
#[derive(Clone, Copy, Default)]
struct Anim {
    hx: f32, hv: f32,
    sx: f32, sv: f32,
    qx: f32, qv: f32,
    ox: f32,
    last: u64,
}
thread_local!(static ANIM: std::cell::Cell<Anim> = std::cell::Cell::new(Anim::default()));

fn spring(x: &mut f32, v: &mut f32, target: f32, k: f32, c: f32, dt: f32) {
    *v += (k * (target - *x) - c * *v) * dt;
    *x += *v * dt;
}

fn anim_targets() -> (f32, f32, f32) {
    (
        HOVER.load(Ordering::Relaxed) as u8 as f32,
        SUMMONED.load(Ordering::Relaxed) as u8 as f32,
        if PRESSED.load(Ordering::Relaxed) { 0.1 } else { 0.0 },
    )
}

fn pulse_progress() -> f32 {
    let at = CLICK_AT.load(Ordering::Relaxed);
    if at == 0 {
        return -1.0;
    }
    let p = now_ms().saturating_sub(at) as f32 / 380.0;
    if p >= 1.0 { -1.0 } else { p }
}

fn settled() -> bool {
    let a = ANIM.with(|a| a.get());
    let (h, s, q) = anim_targets();
    (a.hx - h).abs() < 0.004 && a.hv.abs() < 0.02 && (a.sx - s).abs() < 0.004 && a.sv.abs() < 0.02 && (a.qx - q).abs() < 0.002 && a.qv.abs() < 0.02 && pulse_progress() < 0.0 && (a.ox - op_target()).abs() < 0.004
}

fn needs_anim() -> bool {
    sliding()
        || BUSY.load(Ordering::Relaxed)
        || hint_breathing()
        || (AUDIO.load(Ordering::Relaxed) && !PAUSED.load(Ordering::Relaxed))
        || PTT.load(Ordering::Relaxed)
        || !settled()
}

type Rgb = (f32, f32, f32);
const TEAL: Rgb = (20.0, 200.0, 189.0);
const AQUA: Rgb = (91.0, 232.0, 220.0);
const CORAL: Rgb = (255.0, 110.0, 70.0);
const AMBER: Rgb = (240.0, 184.0, 110.0);
const RED: Rgb = (224.0, 42.0, 42.0);
const WHITE: Rgb = (255.0, 255.0, 255.0);
const OUTLINE: Rgb = (2.0, 8.0, 12.0);

#[inline]
fn put(p: &mut [u8], c: Rgb, a: f32) {
    if a <= 0.002 {
        return;
    }
    let a = a.min(1.0);
    let ia = 1.0 - a;
    p[0] = (c.2 * a + p[0] as f32 * ia).min(255.0) as u8;
    p[1] = (c.1 * a + p[1] as f32 * ia).min(255.0) as u8;
    p[2] = (c.0 * a + p[2] as f32 * ia).min(255.0) as u8;
    p[3] = (255.0 * a + p[3] as f32 * ia).min(255.0) as u8;
}

#[inline]
fn cov(sdf: f32, aa: f32) -> f32 {
    (0.5 - sdf / aa).clamp(0.0, 1.0)
}

fn wrap_deg(a: f32) -> f32 {
    let mut a = a % 360.0;
    if a > 180.0 {
        a -= 360.0;
    } else if a < -180.0 {
        a += 360.0;
    }
    a
}

/// Coverage of a ring segment: radius r0, width wd, centred on angle thc (deg), half span h (deg).
#[inline]
fn arc(d: f32, th: f32, r0: f32, wd: f32, thc: f32, h: f32, aa: f32) -> f32 {
    let radial = cov((d - r0).abs() - wd * 0.5, aa);
    if radial <= 0.0 {
        return 0.0;
    }
    let dt = wrap_deg(th - thc).abs();
    radial * ((h - dt).to_radians() * d / aa + 0.5).clamp(0.0, 1.0)
}

/// Filled disc (canvas units), AA, drawn into the bbox only.
fn disc(dst: &mut [u8], px: i32, pxu: f32, cx: f32, cy: f32, r: f32, c: Rgb, a: f32) {
    let (x0, x1) = (((cx - r - 2.0) / pxu).floor().max(0.0) as i32, ((cx + r + 2.0) / pxu).ceil().min(px as f32) as i32);
    let (y0, y1) = (((cy - r - 2.0) / pxu).floor().max(0.0) as i32, ((cy + r + 2.0) / pxu).ceil().min(px as f32) as i32);
    for y in y0..y1 {
        for x in x0..x1 {
            let (dx, dy) = ((x as f32 + 0.5) * pxu - cx, (y as f32 + 0.5) * pxu - cy);
            let k = cov((dx * dx + dy * dy).sqrt() - r, pxu) * a;
            put(&mut dst[((y * px + x) * 4) as usize..][..4], c, k);
        }
    }
}

/// Soft radial halo from r0 (alpha a0) fading to 0 at r1.
fn halo(dst: &mut [u8], px: i32, pxu: f32, cx: f32, cy: f32, r0: f32, r1: f32, c: Rgb, a0: f32) {
    let (x0, x1) = (((cx - r1) / pxu).floor().max(0.0) as i32, ((cx + r1) / pxu).ceil().min(px as f32) as i32);
    let (y0, y1) = (((cy - r1) / pxu).floor().max(0.0) as i32, ((cy + r1) / pxu).ceil().min(px as f32) as i32);
    for y in y0..y1 {
        for x in x0..x1 {
            let (dx, dy) = ((x as f32 + 0.5) * pxu - cx, (y as f32 + 0.5) * pxu - cy);
            let d = (dx * dx + dy * dy).sqrt();
            if d > r0 && d < r1 {
                let k = 1.0 - (d - r0) / (r1 - r0);
                put(&mut dst[((y * px + x) * 4) as usize..][..4], c, a0 * k * k);
            }
        }
    }
}

/// A badge: dark outline, white ring, coloured core with a small highlight.
fn badge(dst: &mut [u8], px: i32, pxu: f32, cx: f32, cy: f32, r: f32, c: Rgb) {
    disc(dst, px, pxu, cx, cy, r + 5.5, OUTLINE, 0.55);
    disc(dst, px, pxu, cx, cy, r + 3.0, WHITE, 1.0);
    disc(dst, px, pxu, cx, cy, r, c, 1.0);
    disc(dst, px, pxu, cx - r * 0.3, cy - r * 0.3, r * 0.38, WHITE, 0.45);
}

fn compose(dst: &mut [u8], base: &[u8], px: i32, f: &Frame) {
    let pxu = 288.0 / px as f32;
    if f.sq.abs() > 0.003 {
        // squash / stretch against the contact point (bilinear resample of the sprite)
        let (sx, sy) = (1.0 + f.sq * 0.6, 1.0 - f.sq);
        let oy = CY + R;
        for y in 0..px {
            for x in 0..px {
                let (u, v) = (CX + ((x as f32 + 0.5) * pxu - CX) / sx, oy + ((y as f32 + 0.5) * pxu - oy) / sy);
                let (fx, fy) = (u / pxu - 0.5, v / pxu - 0.5);
                let (x0, y0) = (fx.floor() as i32, fy.floor() as i32);
                let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
                let mut acc = [0.0f32; 4];
                for (ox, oy2, w) in [(0, 0, (1.0 - tx) * (1.0 - ty)), (1, 0, tx * (1.0 - ty)), (0, 1, (1.0 - tx) * ty), (1, 1, tx * ty)] {
                    let (xx, yy) = (x0 + ox, y0 + oy2);
                    if xx >= 0 && yy >= 0 && xx < px && yy < px {
                        let s = &base[((yy * px + xx) * 4) as usize..][..4];
                        for i in 0..4 {
                            acc[i] += s[i] as f32 * w;
                        }
                    }
                }
                let d = &mut dst[((y * px + x) * 4) as usize..][..4];
                for i in 0..4 {
                    d[i] = acc[i] as u8;
                }
            }
        }
    } else {
        dst.copy_from_slice(base);
    }

    // base adjustments: paused -> desaturated and dimmer; hover -> brighter; summoned -> dimmer
    if f.paused || f.hover > 0.01 || f.summon > 0.01 {
        let dim = 1.0 - 0.45 * f.summon.clamp(0.0, 1.0);
        for y in 0..px {
            for x in 0..px {
                let p = &mut dst[((y * px + x) * 4) as usize..][..4];
                if p[3] == 0 {
                    continue;
                }
                if f.paused {
                    let g = (p[0] as f32 * 0.114 + p[1] as f32 * 0.587 + p[2] as f32 * 0.299) * 0.82;
                    for c in &mut p[..3] {
                        *c = (*c as f32 * 0.15 + g * 0.85) as u8;
                    }
                }
                let a = p[3] as f32 / 255.0;
                let hv = if a > 0.98 { f.hover.max(0.0) * 0.16 } else { 0.0 };
                for c in &mut p[..3] {
                    let v = *c as f32;
                    *c = ((v + (255.0 * a - v) * hv) * dim) as u8;
                }
            }
        }
    }

    // ring-band overlays
    let ring = f.audio || f.screen || f.busy || f.hover > 0.01 || f.pulse >= 0.0;
    if ring {
        let e = f.energy;
        let head = (f.t * 225.0) % 360.0; // slow: one turn in 1.6 s
        let lo = ((R - 9.0) / pxu) as i32;
        let (ylo, yhi) = (((CY - R - 26.0) / pxu).floor().max(0.0) as i32, ((CY + R + 26.0) / pxu).ceil().min(px as f32) as i32);
        let (xlo, xhi) = (((CX - R - 26.0) / pxu).floor().max(0.0) as i32, ((CX + R + 26.0) / pxu).ceil().min(px as f32) as i32);
        let _ = lo;
        for y in ylo..yhi {
            for x in xlo..xhi {
                let (dx, dy) = ((x as f32 + 0.5) * pxu - CX, (y as f32 + 0.5) * pxu - (CY));
                let d = (dx * dx + dy * dy).sqrt();
                if d < R - 9.0 || d > R + 26.0 {
                    continue;
                }
                let th = dy.atan2(dx).to_degrees();
                let p = &mut dst[((y * px + x) * 4) as usize..][..4];
                if f.hover > 0.01 {
                    // soft "ready" ring just outside the rim, with a faint halo
                    put(p, AQUA, cov((d - (R + 6.0)).abs() - 1.6, pxu) * 0.7 * f.hover);
                    if d > R + 4.0 {
                        let k = (1.0 - (d - R - 4.0) / 14.0).max(0.0);
                        put(p, TEAL, k * k * 0.16 * f.hover);
                    }
                }
                if f.pulse >= 0.0 {
                    let q = 1.0 - f.pulse;
                    put(p, WHITE, cov((d - (R + 2.0 + 22.0 * (1.0 - q * q))).abs() - 2.2, pxu) * q * q * 0.75);
                    if d < R {
                        put(p, AQUA, 0.25 * q * q * ((d - (R - 9.0)) / 9.0).clamp(0.0, 1.0));
                    }
                }
                if f.audio {
                    // rim glow that follows the level, soft halo outside, two sound arcs on each side
                    let rim = cov((d - (R - 3.0)).abs() - 2.6, pxu);
                    put(p, AQUA, rim * (0.12 + 0.75 * e));
                    if d > R {
                        let k = (1.0 - (d - R) / 9.0).max(0.0);
                        put(p, TEAL, k * k * (0.08 + 0.4 * e));
                    }
                    for (r0, wd, a) in [(R + 11.0, 5.5, 0.4 + 0.6 * e), (R + 20.0, 5.0, 0.15 + 0.7 * e * e)] {
                        for thc in [0.0, 180.0] {
                            put(p, AQUA, arc(d, th, r0, wd, thc, 24.0, pxu) * a);
                        }
                    }
                }
                if f.screen {
                    put(p, TEAL, arc(d, th, R + 9.0, 5.5, -90.0, 36.0, pxu) * 0.95);
                }
                if f.busy {
                    let t = wrap_deg(head - th);
                    let t = if t < 0.0 { t + 360.0 } else { t };
                    let span = 120.0;
                    if t < span + 4.0 {
                        let radial = cov((d - (R - 2.5)).abs() - 2.6, pxu);
                        let tail = (1.0 - t / span).clamp(0.0, 1.0);
                        let headcap = (t.to_radians() * d / pxu + 0.5).clamp(0.0, 1.0);
                        put(p, (210.0, 255.0, 250.0), radial * tail.powf(1.4) * headcap * 0.95);
                    }
                }
            }
        }
    }

    // badges
    if f.camera {
        badge(dst, px, pxu, CX - 70.0, CY + 70.0, 17.0, CORAL);
    }
    if f.hint {
        let breathe = if f.still { 0.5 } else { 0.5 + 0.5 * (f.t * 2.8).sin() };
        halo(dst, px, pxu, CX + 70.0, CY + 70.0, 15.0, 15.0 + 12.0 + 14.0 * breathe, AMBER, 0.55);
        badge(dst, px, pxu, CX + 70.0, CY + 70.0, 14.0, AMBER);
    }
    if f.dev {
        badge(dst, px, pxu, CX + 75.0, CY - 63.0, 13.0, RED);
    }
    if f.auto {
        badge(dst, px, pxu, CX - 75.0, CY - 63.0, 11.0, TEAL);
    }
}

fn frame_now() -> Frame {
    let t = now_ms();
    let ptt = PTT.load(Ordering::Relaxed);
    let audio = ptt || (AUDIO.load(Ordering::Relaxed) && !PAUSED.load(Ordering::Relaxed));
    let ts = t as f32 / 1000.0;
    let age = t.saturating_sub(LEVEL_AT.load(Ordering::Relaxed));
    let lv = f32::from_bits(LEVEL.load(Ordering::Relaxed));
    let target = if age < 1500 { (lv * 4.0).min(1.0).powf(0.6) } else { 0.0 };
    let breath = 0.18 + 0.14 * (ts * std::f32::consts::TAU / 3.2).sin();
    // smooth towards the target so the glow does not flicker
    thread_local!(static SM: std::cell::Cell<f32> = const { std::cell::Cell::new(0.0) });
    let sm = SM.with(|c| {
        let v = c.get();
        let nv = v + (target - v) * if target > v { 0.5 } else { 0.18 };
        c.set(nv);
        nv
    });
    let an = ANIM.with(|c| {
        let mut a = c.get();
        let first = a.last == 0;
        let dt = if a.last == 0 { 0.016 } else { (t.saturating_sub(a.last) as f32 / 1000.0).clamp(0.001, 0.05) };
        a.last = t.max(1);
        let (h, s, q) = anim_targets();
        spring(&mut a.hx, &mut a.hv, h, 260.0, 24.0, dt);
        spring(&mut a.sx, &mut a.sv, s, 180.0, 26.0, dt);
        spring(&mut a.qx, &mut a.qv, q, 420.0, 16.0, dt);
        let ot = op_target();
        a.ox = if first { ot } else { a.ox + (ot - a.ox) * (1.0 - (-dt * 9.0).exp()) };
        if (a.ox - ot).abs() < 0.004 { a.ox = ot; }
        if (a.hx - h).abs() < 0.004 && a.hv.abs() < 0.02 { a.hx = h; a.hv = 0.0; }
        if (a.sx - s).abs() < 0.004 && a.sv.abs() < 0.02 { a.sx = s; a.sv = 0.0; }
        if (a.qx - q).abs() < 0.002 && a.qv.abs() < 0.02 { a.qx = q; a.qv = 0.0; }
        c.set(a);
        a
    });
    Frame {
        audio,
        screen: SCREEN.load(Ordering::Relaxed),
        camera: CAMERA.load(Ordering::Relaxed),
        busy: BUSY.load(Ordering::Relaxed),
        hint: HINT.load(Ordering::Relaxed),
        paused: PAUSED.load(Ordering::Relaxed) && !ptt,
        still: !hint_breathing(),
        hover:an.hx.clamp(0.0, 1.0),
        summon: an.sx.clamp(0.0, 1.0),
        sq: an.qx,
        pulse: pulse_progress(),
        op: an.ox.clamp(0.3, 1.0),
        dev: crate::diag::dev_on(),
        auto: AUTO.load(Ordering::Relaxed),
        t: ts,
        energy: sm.max(breath),
    }
}

unsafe fn draw(h: HWND) {
    let mut r = RECT::default();
    let _ = GetWindowRect(h, &mut r);
    let px = r.right - r.left;
    let Some(idx) = SIZES.iter().position(|s| *s == px) else { return };
    let base_ok = BASE.with(|b| {
        let mut b = b.borrow_mut();
        if b.as_ref().map(|x| x.0) != Some(px) {
            *b = load_base(idx).map(|v| (px, v));
        }
        b.is_some()
    });
    if !base_ok || !ensure_surf(px) {
        return;
    }
    let f = frame_now();
    SURF.with(|s| {
        BASE.with(|b| {
            let (s, b) = (s.borrow(), b.borrow());
            let (Some(s), Some(b)) = (s.as_ref(), b.as_ref()) else { return };
            let dst = std::slice::from_raw_parts_mut(s.bits, (px * px * 4) as usize);
            compose(dst, &b.1, px, &f);
            let screen = GetDC(HWND::default());
            let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: (f.op * 255.0).round() as u8, AlphaFormat: AC_SRC_ALPHA as u8 };
            let sz = SIZE { cx: px, cy: px };
            let src = POINT { x: 0, y: 0 };
            let _ = UpdateLayeredWindow(h, screen, None, Some(&sz), s.mem, Some(&src), COLORREF(0), Some(&blend), ULW_ALPHA);
            ReleaseDC(HWND::default(), screen);
        });
    });
}

unsafe fn on_refresh(h: HWND) {
    slide_step(h);
    draw(h);
    idle_tick(h);
    sync_hit();
    let need = needs_anim();
    if need {
        let ms = if !settled() { 16 } else if BUSY.load(Ordering::Relaxed) { 33 } else { 50 };
        SetTimer(h, TIMER_ANIM, ms, None);
        TIMER_ON.store(true, Ordering::Relaxed);
    } else if TIMER_ON.swap(false, Ordering::Relaxed) {
        let _ = KillTimer(h, TIMER_ANIM);
    }
}

fn cursor() -> (i32, i32) {
    let mut p = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut p);
    }
    (p.x, p.y)
}

unsafe extern "system" fn wndproc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_TIMER if wp.0 == TIMER_DOCK => {
            let _ = KillTimer(h, TIMER_DOCK);
            if IDLE_MODE.load(Ordering::Relaxed) == 1 && !active() && !DOCKED.load(Ordering::Relaxed) {
                try_dock(h);
            }
            return LRESULT(0);
        }
        WM_REFRESH => {
            on_refresh(h);
            return LRESULT(0);
        }
        WM_TIMER if wp.0 == TIMER_ANIM => {
            on_refresh(h);
            return LRESULT(0);
        }
        WM_DPICHANGED => {
            let want = SIZES[scale_index((wp.0 & 0xffff) as u32)];
            let mut r = RECT::default();
            let _ = GetWindowRect(h, &mut r);
            if want != r.right - r.left {
                resize_keep_center(h, want);
            }
            on_refresh(h);
            return LRESULT(0);
        }
        WM_SUMMON => {
            if wp.0 == instance_tag() as usize {
                if let Some(app) = APP.get() {
                    let app = app.clone();
                    std::thread::spawn(move || crate::panel::show(&app));
                }
            }
            return LRESULT(0);
        }
        WM_WTSSESSION_CHANGE => {
            match wp.0 as u32 {
                WTS_SESSION_LOCK => {
                    LOCKED.store(true, Ordering::Relaxed);
                    pause_for(1);
                }
                WTS_SESSION_UNLOCK => {
                    LOCKED.store(false, Ordering::Relaxed);
                    welcome_back();
                }
                _ => {}
            }
            return LRESULT(0);
        }
        WM_POWERBROADCAST => {
            match wp.0 as u32 {
                PBT_APMSUSPEND => pause_for(2),
                PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND if !LOCKED.load(Ordering::Relaxed) => welcome_back(),
                _ => {}
            }
            return LRESULT(1);
        }
        WM_DISPLAYCHANGE => {
            rehome(h);
            return LRESULT(0);
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            return LRESULT(0);
        }
        _ => {}
    }
    DefWindowProcW(h, msg, wp, lp)
}


// ---------------------------------------------------------------- hit window
//
// The visual orb window is WS_EX_TRANSPARENT: glow, shadow, rings and arcs never catch a click. A second,
// invisible (alpha 1/255) window with a circular region sits exactly over the sphere and takes the mouse:
// hover, click, drag and the right-click menu. It follows the orb on every move.

static HIT_RAW: AtomicIsize = AtomicIsize::new(0);
static HIT_GEOM: [AtomicI32; 3] = [AtomicI32::new(i32::MIN), AtomicI32::new(0), AtomicI32::new(0)];

fn hit() -> HWND {
    HWND(HIT_RAW.load(Ordering::Relaxed) as *mut c_void)
}

/// Keep the hit circle on the sphere (and hidden with the orb). Cheap: only moves when something changed.
unsafe fn sync_hit() {
    let (o, hh) = (hwnd(), hit());
    if hh.0.is_null() {
        return;
    }
    if !IsWindowVisible(o).as_bool() {
        if IsWindowVisible(hh).as_bool() {
            let _ = ShowWindow(hh, SW_HIDE);
        }
        return;
    }
    let mut r = RECT::default();
    let _ = GetWindowRect(o, &mut r);
    let k = (r.right - r.left) as f32 / 288.0;
    let d = ((R + 2.0) * 2.0 * k).round() as i32;
    let (x, y) = ((r.left as f32 + CX * k) as i32 - d / 2, (r.top as f32 + CY * k) as i32 - d / 2);
    let size_changed = HIT_GEOM[0].swap(d, Ordering::Relaxed) != d;
    let moved = (HIT_GEOM[1].swap(x, Ordering::Relaxed) != x) | (HIT_GEOM[2].swap(y, Ordering::Relaxed) != y);
    if size_changed {
        let rgn = CreateEllipticRgn(0, 0, d + 1, d + 1);
        let _ = SetWindowPos(hh, HWND_TOPMOST, x, y, d, d, SWP_NOACTIVATE);
        SetWindowRgn(hh, rgn, true); // the system owns the region now
    } else if moved {
        let _ = SetWindowPos(hh, HWND_TOPMOST, x, y, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE);
    }
    if !IsWindowVisible(hh).as_bool() {
        let _ = ShowWindow(hh, SW_SHOWNOACTIVATE);
    }
}

unsafe fn create_hit(hinst: HINSTANCE) {
    let class = w!("AdsumOrbHit");
    let wc = WNDCLASSW { lpfnWndProc: Some(hit_proc), hInstance: hinst, lpszClassName: class, hCursor: LoadCursorW(None, IDC_HAND).unwrap_or_default(), ..Default::default() };
    RegisterClassW(&wc);
    if let Ok(hh) = CreateWindowExW(WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE, class, w!("Adsum orb"), WS_POPUP, 0, 0, 1, 1, HWND::default(), HMENU::default(), hinst, None) {
        let _ = SetLayeredWindowAttributes(hh, COLORREF(0), 1, LWA_ALPHA);
        HIT_RAW.store(hh.0 as isize, Ordering::Relaxed);
        sync_hit();
    }
}

unsafe extern "system" fn hit_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let o = hwnd();
    match msg {
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_LBUTTONDOWN => {
            let (cx, cy) = cursor();
            let mut r = RECT::default();
            let _ = GetWindowRect(o, &mut r);
            CUR[0].store(cx, Ordering::Relaxed);
            CUR[1].store(cy, Ordering::Relaxed);
            ORG[0].store(r.left, Ordering::Relaxed);
            ORG[1].store(r.top, Ordering::Relaxed);
            DOWN.store(true, Ordering::Relaxed);
            DRAGGED.store(false, Ordering::Relaxed);
            PRESSED.store(true, Ordering::Relaxed);
            on_refresh(o);
            SetCapture(h);
            return LRESULT(0);
        }
        WM_MOUSEMOVE => {
            if !HOVER.swap(true, Ordering::Relaxed) {
                let mut t = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0 };
                let _ = TrackMouseEvent(&mut t);
                on_refresh(o);
                hover_changed(true);
            }
            if DOWN.load(Ordering::Relaxed) {
                let (cx, cy) = cursor();
                let (dx, dy) = (cx - CUR[0].load(Ordering::Relaxed), cy - CUR[1].load(Ordering::Relaxed));
                if !DRAGGED.load(Ordering::Relaxed) && (dx * dx + dy * dy) > 16 {
                    DRAGGED.store(true, Ordering::Relaxed);
                    PRESSED.store(false, Ordering::Relaxed);
                    on_refresh(o);
                }
                if DRAGGED.load(Ordering::Relaxed) {
                    let _ = SetWindowPos(o, HWND::default(), ORG[0].load(Ordering::Relaxed) + dx, ORG[1].load(Ordering::Relaxed) + dy, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
                    sync_hit();
                }
            }
            return LRESULT(0);
        }
        WM_MOUSELEAVE => {
            if HOVER.swap(false, Ordering::Relaxed) {
                on_refresh(o);
                hover_changed(false);
            }
            return LRESULT(0);
        }
        WM_LBUTTONUP => {
            let was = DOWN.swap(false, Ordering::Relaxed);
            let _ = ReleaseCapture();
            PRESSED.store(false, Ordering::Relaxed);
            if was && !DRAGGED.load(Ordering::Relaxed) {
                CLICK_AT.store(now_ms().max(1), Ordering::Relaxed);
            }
            on_refresh(o);
            if was && !DRAGGED.load(Ordering::Relaxed) {
                if let Some(app) = APP.get() {
                    crate::toggle_panel(app);
                }
            } else if was {
                drag_done(o);
            }
            return LRESULT(0);
        }
        WM_RBUTTONUP => {
            if let Ok(m) = CreatePopupMenu() {
                let _ = AppendMenuW(m, MF_STRING, 1, w!("Ask Adsum"));
                let _ = AppendMenuW(m, MF_STRING, 2, w!("Pause all senses"));
                let _ = AppendMenuW(m, MF_STRING, 5, w!("Settings"));
                let _ = AppendMenuW(m, MF_STRING, 4, w!("Export diagnostics..."));
                let _ = AppendMenuW(m, MF_STRING, 6, w!("Wipe all Adsum data..."));
                let _ = AppendMenuW(m, MF_STRING, 3, w!("Quit"));
                let (cx, cy) = cursor();
                let _ = SetForegroundWindow(h);
                let cmd = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, cx, cy, 0, h, None);
                let _ = DestroyMenu(m);
                if let Some(app) = APP.get() {
                    match cmd.0 {
                        1 => crate::toggle_panel(app),
                        2 => {
                            let st = app.state::<std::sync::Arc<crate::AppState>>().inner().clone();
                            crate::pause_all(app, &st);
                        }
                        3 => app.exit(0),
                        4 => crate::diag::open_export(app),
                        5 => crate::panel::open_settings(app, None),
                        6 => crate::hygiene::confirm_and_wipe(app),
                        _ => {}
                    }
                }
            }
            return LRESULT(0);
        }
        _ => {}
    }
    DefWindowProcW(h, msg, wp, lp)
}

/// After a drag: snap to the work-area edges within ~24 px (one third of the orb window), remember the
/// position, and let an attached surface follow.
unsafe fn drag_done(h: HWND) {
    let mut r = RECT::default();
    let _ = GetWindowRect(h, &mut r);
    let sz = r.right - r.left;
    let hm = MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST);
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    if !GetMonitorInfoW(hm, &mut mi).as_bool() {
        return;
    }
    let wa = mi.rcWork;
    let snap = sz / 3;
    let (mut x, mut y) = (r.left, r.top);
    if (x - wa.left).abs() < snap {
        x = wa.left;
    } else if (wa.right - r.right).abs() < snap {
        x = wa.right - sz;
    }
    if (y - wa.top).abs() < snap {
        y = wa.top;
    } else if (wa.bottom - r.bottom).abs() < snap {
        y = wa.bottom - sz;
    }
    x = x.clamp(wa.left, (wa.right - sz).max(wa.left));
    y = y.clamp(wa.top, (wa.bottom - sz).max(wa.top));
    if (x, y) != (r.left, r.top) {
        let _ = SetWindowPos(h, HWND::default(), x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
    }
    DOCKED.store(false, Ordering::Relaxed);
    set_home(h);
    sync_hit();
    if let Some(app) = APP.get() {
        let st = app.state::<std::sync::Arc<crate::AppState>>().inner().clone();
        {
            let mut s = st.settings.lock();
            s.orb_pos = Some((x, y));
            s.save();
        }
        crate::panel::orb_moved(app);
    }
}

/// Hand freed heap pages back to the OS (called after the model or the panel is released).
pub fn trim_memory() {
    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_millis(1500));
        unsafe {
            use windows::Win32::System::Memory::{GetProcessHeap, HeapCompact, HEAP_FLAGS};
            if let Ok(h) = GetProcessHeap() {
                let _ = HeapCompact(h, HEAP_FLAGS(0));
            }
        }
    });
}
