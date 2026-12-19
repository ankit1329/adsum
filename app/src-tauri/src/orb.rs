//! Native orb: a layered, per-pixel-alpha, topmost tool window. No webview.
//! Left click toggles the panel, dragging moves it, right click shows a small menu.
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, Ordering};
use std::sync::OnceLock;
use tauri::{AppHandle, Manager};
use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::*;

static APP: OnceLock<AppHandle> = OnceLock::new();
static HWND_RAW: AtomicIsize = AtomicIsize::new(0);
static SIZE_PX: AtomicI32 = AtomicI32::new(64);
static DOWN: AtomicBool = AtomicBool::new(false);
static DRAGGED: AtomicBool = AtomicBool::new(false);
static CUR: [AtomicI32; 2] = [AtomicI32::new(0), AtomicI32::new(0)];
static ORG: [AtomicI32; 2] = [AtomicI32::new(0), AtomicI32::new(0)];
const WM_SET_STATE: u32 = WM_APP + 1;
const WM_SET_HINT: u32 = WM_APP + 2;
static HINT: AtomicBool = AtomicBool::new(false);
static PULSE: AtomicBool = AtomicBool::new(false);
static CUR_IMG: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

macro_rules! png {
    ($n:literal) => {
        [
            include_bytes!(concat!("../assets/adsum-orb-", $n, "-64.png")) as &[u8],
            include_bytes!(concat!("../assets/adsum-orb-", $n, "-128.png")) as &[u8],
        ]
    };
}
fn images(name: &str) -> [&'static [u8]; 2] {
    match name {
        "ears" => png!("ears"),
        "eyes" => png!("eyes"),
        "camera" => png!("camera"),
        "full" => png!("full"),
        _ => png!("idle"),
    }
}
const NAMES: [&str; 5] = ["idle", "ears", "eyes", "camera", "full"];

fn hwnd() -> HWND {
    HWND(HWND_RAW.load(Ordering::Relaxed) as *mut c_void)
}

/// Change the orb image (thread-safe; posts to the orb thread).
pub fn set(name: &str) {
    let i = NAMES.iter().position(|n| *n == name).unwrap_or(0);
    let h = HWND_RAW.load(Ordering::Relaxed);
    if h != 0 {
        unsafe {
            let _ = PostMessageW(hwnd(), WM_SET_STATE, WPARAM(i), LPARAM(0));
        }
    }
}

/// Show or hide the soft pulsing "hint" badge (a source is active while its sense is off).
pub fn set_hint(on: bool) {
    if HINT.swap(on, Ordering::Relaxed) == on {
        return;
    }
    let h = HWND_RAW.load(Ordering::Relaxed);
    if h != 0 {
        unsafe {
            let _ = PostMessageW(hwnd(), WM_SET_HINT, WPARAM(on as usize), LPARAM(0));
        }
    }
}

/// Orb rectangle (left, top, right, bottom) in physical pixels.
pub fn rect() -> Option<(i32, i32, i32, i32)> {
    if HWND_RAW.load(Ordering::Relaxed) == 0 {
        return None;
    }
    let mut r = RECT::default();
    unsafe { GetWindowRect(hwnd(), &mut r).ok()? };
    Some((r.left, r.top, r.right, r.bottom))
}

pub fn screen_height() -> i32 {
    unsafe { GetSystemMetrics(SM_CYSCREEN) }
}

pub fn start(app: AppHandle, initial: &'static str) {
    let _ = APP.set(app);
    std::thread::Builder::new()
        .name("orb".into())
        .spawn(move || unsafe { run(initial) })
        .ok();
}

unsafe fn run(initial: &str) {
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
    let size = if GetDpiForSystem() >= 144 { 128 } else { 64 };
    SIZE_PX.store(size, Ordering::Relaxed);
    let x = GetSystemMetrics(SM_CXSCREEN) - size - 40;
    let y = GetSystemMetrics(SM_CYSCREEN) - size - 120;
    let Ok(h) = CreateWindowExW(
        WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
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
    draw(h, initial);
    let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
    let mut msg = MSG::default();
    while GetMessageW(&mut msg, HWND::default(), 0, 0).as_bool() {
        let _ = TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
}

unsafe fn draw(h: HWND, name: &str) {
    let size = SIZE_PX.load(Ordering::Relaxed);
    let bytes = images(name)[if size >= 128 { 1 } else { 0 }];
    let Ok(img) = tauri::image::Image::from_bytes(bytes) else { return };
    let (w, hh) = (img.width() as i32, img.height() as i32);
    let rgba = img.rgba();
    let screen = GetDC(HWND::default());
    let mem = CreateCompatibleDC(screen);
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -hh,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut c_void = std::ptr::null_mut();
    if let Ok(bmp) = CreateDIBSection(mem, &bmi, DIB_RGB_COLORS, &mut bits, HANDLE::default(), 0) {
        if !bits.is_null() {
            let dst = std::slice::from_raw_parts_mut(bits as *mut u8, (w * hh * 4) as usize);
            for (d, s) in dst.chunks_exact_mut(4).zip(rgba.chunks_exact(4)) {
                let a = s[3] as u32;
                d[0] = (s[2] as u32 * a / 255) as u8; // premultiplied BGRA
                d[1] = (s[1] as u32 * a / 255) as u8;
                d[2] = (s[0] as u32 * a / 255) as u8;
                d[3] = s[3];
            }
            if crate::diag::dev_on() {
                // developer capture is on: red dot with a white ring, top right
                let (cx, cy, r) = (w as f32 * 0.8, hh as f32 * 0.2, w as f32 * 0.17);
                for y in 0..hh {
                    for x in 0..w {
                        let d = (((x as f32 - cx).powi(2) + (y as f32 - cy).powi(2)) as f32).sqrt();
                        let px = &mut dst[((y * w + x) * 4) as usize..][..4];
                        if d <= r * 0.72 {
                            px.copy_from_slice(&[0x2a, 0x2a, 0xe0, 0xff]); // BGRA red
                        } else if d <= r {
                            px.copy_from_slice(&[0xff, 0xff, 0xff, 0xff]);
                        }
                    }
                }
            }
            if HINT.load(Ordering::Relaxed) {
                // soft amber badge, bottom right; the halo breathes with PULSE
                let (cx, cy, r) = (w as f32 * 0.8, hh as f32 * 0.8, w as f32 * 0.13);
                let halo = r * if PULSE.load(Ordering::Relaxed) { 1.9 } else { 1.45 };
                for y in 0..hh {
                    for x in 0..w {
                        let d = (((x as f32 - cx).powi(2) + (y as f32 - cy).powi(2)) as f32).sqrt();
                        let a: f32 = if d <= r { 1.0 } else if d <= halo { 0.35 * (1.0 - (d - r) / (halo - r)) } else { continue };
                        let px = &mut dst[((y * w + x) * 4) as usize..][..4];
                        // premultiplied BGRA of amber (240,184,110) over what is there
                        let (b, g, rr) = (110.0 * a, 184.0 * a, 240.0 * a);
                        px[0] = (px[0] as f32 * (1.0 - a) + b) as u8;
                        px[1] = (px[1] as f32 * (1.0 - a) + g) as u8;
                        px[2] = (px[2] as f32 * (1.0 - a) + rr) as u8;
                        px[3] = (px[3] as f32 * (1.0 - a) + 255.0 * a) as u8;
                    }
                }
            }
            let old = SelectObject(mem, bmp);
            let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
            let sz = SIZE { cx: w, cy: hh };
            let src = POINT { x: 0, y: 0 };
            let _ = UpdateLayeredWindow(h, screen, None, Some(&sz), mem, Some(&src), COLORREF(0), Some(&blend), ULW_ALPHA);
            SelectObject(mem, old);
        }
        let _ = DeleteObject(bmp);
    }
    let _ = DeleteDC(mem);
    ReleaseDC(HWND::default(), screen);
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
        WM_SET_STATE => {
            CUR_IMG.store(wp.0, Ordering::Relaxed);
            draw(h, NAMES.get(wp.0).copied().unwrap_or("idle"));
            return LRESULT(0);
        }
        WM_SET_HINT => {
            if wp.0 != 0 {
                SetTimer(h, 77, 900, None);
            } else {
                let _ = KillTimer(h, 77);
            }
            PULSE.store(false, Ordering::Relaxed);
            draw(h, NAMES.get(CUR_IMG.load(Ordering::Relaxed)).copied().unwrap_or("idle"));
            return LRESULT(0);
        }
        WM_TIMER if wp.0 == 77 => {
            PULSE.fetch_xor(true, Ordering::Relaxed);
            draw(h, NAMES.get(CUR_IMG.load(Ordering::Relaxed)).copied().unwrap_or("idle"));
            return LRESULT(0);
        }
        WM_LBUTTONDOWN => {
            let (cx, cy) = cursor();
            let mut r = RECT::default();
            let _ = GetWindowRect(h, &mut r);
            CUR[0].store(cx, Ordering::Relaxed);
            CUR[1].store(cy, Ordering::Relaxed);
            ORG[0].store(r.left, Ordering::Relaxed);
            ORG[1].store(r.top, Ordering::Relaxed);
            DOWN.store(true, Ordering::Relaxed);
            DRAGGED.store(false, Ordering::Relaxed);
            SetCapture(h);
            return LRESULT(0);
        }
        WM_MOUSEMOVE if DOWN.load(Ordering::Relaxed) => {
            let (cx, cy) = cursor();
            let (dx, dy) = (cx - CUR[0].load(Ordering::Relaxed), cy - CUR[1].load(Ordering::Relaxed));
            if !DRAGGED.load(Ordering::Relaxed) && (dx * dx + dy * dy) > 16 {
                DRAGGED.store(true, Ordering::Relaxed);
            }
            if DRAGGED.load(Ordering::Relaxed) {
                let _ = SetWindowPos(h, HWND::default(), ORG[0].load(Ordering::Relaxed) + dx, ORG[1].load(Ordering::Relaxed) + dy, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
            }
            return LRESULT(0);
        }
        WM_LBUTTONUP => {
            let was = DOWN.swap(false, Ordering::Relaxed);
            let _ = ReleaseCapture();
            if was && !DRAGGED.load(Ordering::Relaxed) {
                if let Some(app) = APP.get() {
                    crate::toggle_panel(app);
                }
            }
            return LRESULT(0);
        }
        WM_RBUTTONUP => {
            if let Ok(m) = CreatePopupMenu() {
                let _ = AppendMenuW(m, MF_STRING, 1, w!("Show panel"));
                let _ = AppendMenuW(m, MF_STRING, 2, w!("Pause all"));
                let _ = AppendMenuW(m, MF_STRING, 4, w!("Export diagnostics..."));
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
                        _ => {}
                    }
                }
            }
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
