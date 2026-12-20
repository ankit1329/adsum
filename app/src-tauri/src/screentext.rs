//! Screen sense, "text over pixels": read the foreground window's text through UI Automation first
//! (bounded, 400 ms), fall back to OCR when it is thin or the window is a canvas. Also finds the file on screen.
//! Nothing here logs or stores text: notes carry lengths, sources and timings only.
use crate::{ask, ask::Senses, guard, vision, winfile};
use parking_lot::Mutex;
use serde_json::json;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};

pub const UIA_CAP: usize = 12_000;
pub const UIA_TIMEOUT: Duration = Duration::from_millis(400);
/// below this many characters UIA text counts as thin and OCR takes over
pub const THIN: usize = 200;

#[derive(Debug, PartialEq, Clone, Copy)]
pub enum Source {
    Uia,
    Ocr,
}

/// Source fallback decision (pure).
pub fn decide(uia_chars: usize, canvas: bool) -> Source {
    if canvas || uia_chars < THIN {
        Source::Ocr
    } else {
        Source::Uia
    }
}

/// Windows whose content is pixels, not text.
pub fn is_canvas(app: &str, title: &str) -> bool {
    let a = app.to_lowercase();
    let t = title.to_lowercase();
    ["mspaint", "photos", "vlc", "mpv", "wmplayer", "mediaplayer", "media.player", "snippingtool", "screenclippinghost", "gimp", "photoshop", "krita", "obs64"].iter().any(|x| a.contains(x))
        || [".png", ".jpg", ".jpeg", ".gif", ".bmp", ".webp", ".mp4", ".mkv", ".avi", ".mov"].iter().any(|x| t.contains(&format!("{x} -")) || t.ends_with(x))
}

pub fn cap_chars(s: &str, n: usize) -> String {
    match s.char_indices().nth(n) {
        Some((i, _)) => s[..i].to_string(),
        None => s.to_string(),
    }
}

pub struct UiaText {
    pub text: String,
    pub truncated: bool,
    pub method: &'static str,
    pub ms: u128,
    /// Explorer only: (folder path, selected item name)
    pub explorer: Option<(Option<String>, Option<String>)>,
}

// ------------------------------------------------------------------ UI Automation (created only when needed)

use windows::core::{BSTR, VARIANT};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::WindowsAndMessaging::GetClassNameW;

pub fn class_of(hwnd: isize) -> String {
    let mut b = [0u16; 128];
    let n = unsafe { GetClassNameW(HWND(hwnd as *mut _), &mut b) };
    String::from_utf16_lossy(&b[..n.max(0) as usize])
}

type R<T> = windows::core::Result<T>;

unsafe fn text_patterns(auto: &IUIAutomation, root: &IUIAutomationElement, deadline: Instant) -> R<(String, bool)> {
    let cond = auto.CreatePropertyCondition(UIA_IsTextPatternAvailablePropertyId, &VARIANT::from(true))?;
    let arr = root.FindAll(TreeScope_Descendants, &cond)?;
    let mut parts: Vec<String> = vec![];
    let mut truncated = false;
    for i in 0..arr.Length()?.min(12) {
        if Instant::now() > deadline {
            break;
        }
        let e = arr.GetElement(i)?;
        if e.CurrentIsPassword().map(|b| b.as_bool()).unwrap_or(false) || e.CurrentIsOffscreen().map(|b| b.as_bool()).unwrap_or(false) {
            continue;
        }
        let Ok(p) = e.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId) else { continue };
        let Ok(doc) = p.DocumentRange() else { continue };
        let Ok(full) = doc.GetText(UIA_CAP as i32 + 1) else { continue };
        let full = full.to_string();
        let t = if full.chars().count() > UIA_CAP {
            // big document: the visible part is what matters
            truncated = true;
            let mut vis = String::new();
            if let Ok(rs) = p.GetVisibleRanges() {
                for k in 0..rs.Length().unwrap_or(0) {
                    if let Ok(r) = rs.GetElement(k) {
                        if let Ok(x) = r.GetText(UIA_CAP as i32) {
                            vis += &x.to_string();
                            vis.push('\n');
                        }
                    }
                }
            }
            if vis.trim().is_empty() { cap_chars(&full, UIA_CAP) } else { vis }
        } else {
            full
        };
        let t = t.trim().to_string();
        if t.is_empty() || parts.iter().any(|x| x.contains(&t)) {
            continue;
        }
        parts.retain(|x| !t.contains(x.as_str()));
        parts.push(t);
    }
    Ok((cap_chars(&parts.join("\n\n"), UIA_CAP), truncated))
}

unsafe fn names_values(auto: &IUIAutomation, root: &IUIAutomationElement, deadline: Instant) -> R<String> {
    let cr = auto.CreateCacheRequest()?;
    for p in [UIA_NamePropertyId, UIA_ControlTypePropertyId, UIA_IsOffscreenPropertyId, UIA_IsPasswordPropertyId, UIA_ValueValuePropertyId] {
        cr.AddProperty(p)?;
    }
    cr.SetAutomationElementMode(AutomationElementMode_None)?;
    let mut cond: Option<IUIAutomationCondition> = None;
    for ct in [UIA_TextControlTypeId, UIA_EditControlTypeId, UIA_DocumentControlTypeId, UIA_ListItemControlTypeId, UIA_DataItemControlTypeId, UIA_HyperlinkControlTypeId] {
        let c = auto.CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(ct.0))?;
        cond = Some(match cond {
            None => c,
            Some(prev) => auto.CreateOrCondition(&prev, &c)?,
        });
    }
    let arr = root.FindAllBuildCache(TreeScope_Descendants, &cond.unwrap(), &cr)?;
    let mut out = String::new();
    let mut last = String::new();
    for i in 0..arr.Length()? {
        if Instant::now() > deadline || out.len() > UIA_CAP * 8 {
            break;
        }
        let e = arr.GetElement(i)?;
        if e.CachedIsPassword().map(|b| b.as_bool()).unwrap_or(false) || e.CachedIsOffscreen().map(|b| b.as_bool()).unwrap_or(false) {
            continue;
        }
        let val = e.GetCachedPropertyValue(UIA_ValueValuePropertyId).ok().and_then(|v| BSTR::try_from(&v).ok()).map(|b| b.to_string()).unwrap_or_default();
        let name = e.CachedName().map(|b| b.to_string()).unwrap_or_default();
        let t = if !val.trim().is_empty() { val } else { name };
        let t = t.trim();
        if t.is_empty() || t == last || t.chars().count() > 4000 {
            continue;
        }
        out += t;
        out.push('\n');
        last = t.to_string();
    }
    // visible elements are in top-to-bottom order: when too long keep the end (newest chat messages sit at the bottom)
    Ok(tail_chars(out.trim_end(), UIA_CAP))
}

pub fn tail_chars(s: &str, n: usize) -> String {
    let total = s.chars().count();
    if total <= n {
        return s.to_string();
    }
    s.chars().skip(total - n).collect()
}

unsafe fn explorer_info(auto: &IUIAutomation, root: &IUIAutomationElement) -> (Option<String>, Option<String>) {
    let mut folder = None;
    if let Ok(c) = auto.CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(UIA_ToolBarControlTypeId.0)) {
        if let Ok(arr) = root.FindAll(TreeScope_Descendants, &c) {
            for i in 0..arr.Length().unwrap_or(0) {
                if let Ok(e) = arr.GetElement(i) {
                    let n = e.CurrentName().map(|b| b.to_string()).unwrap_or_default();
                    if let Some(p) = n.strip_prefix("Address: ") {
                        folder = Some(p.trim().to_string());
                        break;
                    }
                }
            }
        }
    }
    let mut sel = None;
    if let Ok(c) = auto.CreatePropertyCondition(UIA_SelectionItemIsSelectedPropertyId, &VARIANT::from(true)) {
        if let Ok(e) = root.FindFirst(TreeScope_Descendants, &c) {
            sel = e.CurrentName().ok().map(|b| b.to_string()).filter(|s| !s.is_empty());
        }
    }
    (folder, sel)
}

fn extract(hwnd: isize, explorer: bool, deadline: Instant) -> R<UiaText> {
    let t0 = Instant::now();
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let res = (|| -> R<UiaText> {
            let auto: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
            let root = auto.ElementFromHandle(HWND(hwnd as *mut _))?;
            let ex = if explorer { Some(explorer_info(&auto, &root)) } else { None };
            let (mut text, truncated) = text_patterns(&auto, &root, deadline).unwrap_or_default();
            let mut method = "TextPattern";
            if text.chars().count() < THIN && Instant::now() < deadline {
                let nv = names_values(&auto, &root, deadline).unwrap_or_default();
                if nv.chars().count() > text.chars().count() {
                    text = nv;
                    method = "Name/Value";
                }
            }
            Ok(UiaText { text, truncated, method, ms: t0.elapsed().as_millis(), explorer: ex })
        })();
        CoUninitialize();
        res
    }
}

/// Read the window text on a worker thread with a hard timeout (the thread is abandoned if a provider hangs).
pub fn read_window_text(hwnd: isize, explorer: bool, timeout: Duration) -> Result<UiaText, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    let deadline = Instant::now() + timeout;
    let _ = std::thread::Builder::new().name("uia-text".into()).spawn(move || {
        let _ = tx.send(extract(hwnd, explorer, deadline).map_err(|e| e.to_string()));
    });
    rx.recv_timeout(timeout + Duration::from_millis(50)).map_err(|_| format!("UIA timed out after {} ms", timeout.as_millis()))?
}

// ------------------------------------------------------------------ orchestration (called by the ask command)

fn note_file(s: &mut Senses, add: String) {
    s.files = Some(match s.files.take() {
        Some(x) => x + &add,
        None => add,
    });
}

/// Fill `s` with the screen sense for this ask. Blocked apps yield nothing.
pub fn gather(app: &AppHandle, block_list: &str, last_hash: &Mutex<Option<u64>>, question: &str, s: &mut Senses) {
    let t_all = Instant::now();
    let w = match vision::pick_window() {
        Ok(w) => w,
        Err(e) => {
            s.notes.push(format!("screen unavailable: {e}"));
            return;
        }
    };
    let (title, appname, hwnd) = (w.title().to_string(), w.app_name().to_string(), w.id() as isize);
    if guard::is_blocked(block_list, &appname, &title) {
        let _ = app.emit("blocked", json!({"what": "Blocked app"}));
        crate::diag::event("blocked", json!({"app_class": class_of(hwnd)}));
        crate::diag::event("vision", json!({"source": null, "uia_chars": 0, "ocr_chars": 0, "took_ms": t_all.elapsed().as_millis(), "blocked": true}));
        s.notes.push("screen: blocked app, nothing read".into());
        return;
    }
    let canvas = is_canvas(&appname, &title);
    let explorer = class_of(hwnd) == "CabinetWClass";
    let uia = if canvas { None } else { Some(read_window_text(hwnd, false, UIA_TIMEOUT)) };
    let (uia_chars, uia_ms) = match &uia {
        Some(Ok(u)) => (u.text.chars().count(), u.ms),
        _ => (0, 0),
    };
    let source = decide(uia_chars, canvas);
    s.screen_title = Some(format!("{title} ({appname})"));
    let mut anchor: Option<String> = None;
    let mut uia_truncated = false;
    let mut ocr_chars = 0usize;
    let mut image_dropped = false;

    match (&uia, source) {
        (Some(Ok(u)), Source::Uia) => {
            s.ocr = Some(if u.truncated { format!("(document longer than shown; this is the visible part)\n{}", u.text) } else { u.text.clone() });
            s.screen_src = "UI Automation".into();
            s.notes.push(format!("screen text: UI Automation ({}) {} chars in {} ms{}", u.method, uia_chars, u.ms, if u.truncated { ", truncated" } else { "" }));
            anchor = Some(u.text.clone());
            uia_truncated = u.truncated;
            *last_hash.lock() = None;
        }
        _ => {
            let why = match &uia {
                None => "canvas window".to_string(),
                Some(Ok(_)) => format!("UIA text thin ({uia_chars} chars, {uia_ms} ms)"),
                Some(Err(e)) => format!("UIA failed: {e}"),
            };
            s.notes.push(format!("screen text: OCR fallback ({why})"));
        }
    }

    // image: always needed for OCR fallback windows; for UIA text only when the question is visual
    let uia_text_len_ok = anchor.as_deref().map(|t| !ask::should_drop_image(question, t)).unwrap_or(false);
    if source == Source::Ocr || uia_text_len_ok {
        match vision::grab() {
            Ok(f) => {
                if guard::is_blocked(block_list, &f.app, &f.title) {
                    // the foreground changed to a blocked app between the checks: drop everything
                    let _ = app.emit("blocked", json!({"what": "Blocked app"}));
                    crate::diag::event("blocked", json!({"app_class": class_of(hwnd)}));
                    crate::diag::event("vision", json!({"source": null, "uia_chars": uia_chars, "ocr_chars": 0, "took_ms": t_all.elapsed().as_millis(), "blocked": true}));
                    s.ocr = None;
                    s.screen_title = None;
                    s.files = None;
                    s.notes.push("screen: blocked app, nothing read".into());
                    return;
                }
                let mut lh = last_hash.lock();
                let unchanged = lh.map(|h| vision::hash_distance(h, f.hash) <= 2).unwrap_or(false);
                let drop_img = source == Source::Ocr && ask::should_drop_image(question, &f.ocr);
                if !drop_img {
                    *lh = Some(f.hash); // only track images actually sent
                }
                if source == Source::Ocr {
                    s.ocr = Some(f.ocr.clone());
                    s.screen_src = "OCR".into();
                    ocr_chars = f.ocr.chars().count();
                    s.notes.push(format!("OCR {} chars in {} ms", f.ocr.len(), f.ocr_ms));
                }
                image_dropped = drop_img;
                if drop_img {
                    s.notes.push("screen image dropped: OCR text is enough for this question".into());
                } else if unchanged {
                    s.notes.push("screen unchanged since last ask: image skipped, OCR text kept".into());
                } else {
                    s.notes.push(format!("screen image {}x{} -> {}x{}, {} KB, ~{} tok", f.orig.0, f.orig.1, f.reduced.0, f.reduced.1, f.jpeg.len() / 1024, f.est_tokens()));
                    s.screen_jpeg = Some(f.jpeg);
                }
            }
            Err(e) => s.notes.push(format!("screen capture unavailable: {e}")),
        }
    }

    // the file on screen: only when the question points at it, or the visible text is cut off
    let refers = winfile::refers_to_file(question);
    let mentions = !winfile::mentioned_names(question).is_empty();
    if refers || uia_truncated || mentions {
        let t_file = Instant::now();
        let ex = if explorer { Some(winfile::explorer_state_or_title(hwnd, &title)) } else { None };
        let title_file = winfile::parse_title(&title, &appname);
        let resolved = match &ex {
            Some(Err(e)) => Err(format!("Explorer: {e}")),
            _ => winfile::locate(question, ex.as_ref().and_then(|r| r.as_ref().ok()), title_file.as_ref(), refers || uia_truncated),
        };
        match resolved {
            Ok((paths, how)) => {
                for p in paths {
                    if guard::is_blocked(block_list, "", &p.to_string_lossy()) {
                        s.notes.push("file on screen: blocked path, not read".into());
                        continue;
                    }
                    let left = winfile::ASK_BUDGET.saturating_sub(s.files.as_ref().map(|f| f.chars().count()).unwrap_or(0));
                    if left < 1500 {
                        s.notes.push("file not read: per-ask file budget used up".into());
                        continue;
                    }
                    if p.extension().map(|e| winfile::is_image_ext(&e.to_string_lossy().to_lowercase())).unwrap_or(false) {
                        s.notes.push(format!("image file {} found; pictures are sent from dropped files only", p.file_name().unwrap_or_default().to_string_lossy()));
                        continue;
                    }
                    match winfile::read_for_model(&p, anchor.as_deref(), question, left.min(winfile::FILE_BUDGET)) {
                        Ok((text, note)) => {
                            let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                            crate::diag::event("file", json!({"ftype": p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default(), "size": std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0), "truncated": note.contains("trunc") || note.contains("relevant"), "resolved": true, "origin": how}));
                            if crate::diag::dev_on() {
                                crate::diag::dev_json("file-text", &json!({"name": name, "note": note, "text": text}));
                            }
                            note_file(s, format!("--- file ({how}): {name} ({note})\n{text}\n"));
                            s.notes.push(format!("file ({how}) read from disk: {note}, {} ms", t_file.elapsed().as_millis()));
                        }
                        Err(e) => s.notes.push(format!("file ({how}) not read: {e}")),
                    }
                }
            }
            Err(e) => {
                // only worth a note when the user pointed at a file; a bare Explorer window with no file question stays quiet
                if refers || mentions || uia_truncated {
                    crate::diag::event("file", json!({"ftype": null, "size": 0, "truncated": false, "resolved": false, "origin": "on_screen", "err": e}));
                    s.notes.push(format!("file not resolved: {e}"));
                }
            }
        }
    }
    s.image_dropped = image_dropped;
    let src = if source == Source::Uia && anchor.is_some() { "uia" } else { "ocr" };
    crate::diag::event("vision", json!({"source": src, "image": s.screen_jpeg.is_some(), "uia_chars": uia_chars, "ocr_chars": ocr_chars, "took_ms": t_all.elapsed().as_millis(), "blocked": false}));
    if crate::diag::dev_on() {
        crate::diag::dev_json("screen-text", &json!({"title": s.screen_title, "src": s.screen_src, "text": s.ocr}));
    }
    s.notes.push(format!("screen sense {} ms total", t_all.elapsed().as_millis()));
}

// ------------------------------------------------------------------ probe (dev): timings per window, lengths only

pub fn probe() {
    // `--screen-probe "question"`: only the file lookup for that question (Explorer windows + named files)
    let args: Vec<String> = std::env::args().collect();
    if let Some(q) = args.iter().position(|a| a == "--screen-probe").and_then(|i| args.get(i + 1)) {
        return file_probe(q);
    }
    let list = crate::tiering::Settings::load().block_list;
    let me = std::process::id();
    let wins = xcap::Window::all().unwrap_or_default();
    println!("window | blocked | UIA chars/ms/method/trunc | OCR chars/ms | file");
    for w in wins.iter().filter(|w| w.process_id() != me && !w.is_minimized() && !w.title().is_empty() && w.width() > 100 && w.height() > 100) {
        let (title, app) = (w.title().to_string(), w.app_name().to_string());
        if guard::is_blocked(&list, &app, &title) {
            println!("{app} | BLOCKED");
            continue;
        }
        let hwnd = w.id() as isize;
        let explorer = class_of(hwnd) == "CabinetWClass";
        let t = Instant::now();
        let uia = read_window_text(hwnd, false, Duration::from_millis(1500));
        let wall = t.elapsed().as_millis();
        let u = match &uia {
            Ok(u) => format!("{} / {} ms (wall {wall}) / {} / trunc={}", u.text.chars().count(), u.ms, u.method, u.truncated),
            Err(e) => format!("ERR {e} (wall {wall})"),
        };
        let o = match w.capture_image().map_err(|e| e.to_string()).and_then(|img| {
            let t = Instant::now();
            vision::ocr(&img).map(|x| (x.len(), t.elapsed().as_millis()))
        }) {
            Ok((n, ms)) => format!("{n} / {ms} ms"),
            Err(e) => format!("ERR {e}"),
        };
        let f = if explorer {
            let t = Instant::now();
            match winfile::explorer_state(hwnd) {
                Ok(st) => {
                    let sel: Vec<String> = st.selected.iter().map(|p| p.file_name().unwrap_or_default().to_string_lossy().into_owned()).collect();
                    format!("explorer (COM {} ms): folder={:?} selected={:?}", t.elapsed().as_millis(), st.folder, sel)
                }
                Err(e) => format!("explorer error: {e}"),
            }
        } else {
            match winfile::parse_title(&title, &app) {
                Some(t) => match winfile::resolve(&t) {
                    Ok(p) => format!("resolved {}", p.file_name().unwrap_or_default().to_string_lossy()),
                    Err(e) => e,
                },
                None => "no file in title".into(),
            }
        };
        println!("{app} | no | UIA {u} | OCR {o} | {f}");
    }
}

/// --file-probe "question text": what would be read for that question with the foreground/Explorer windows as they are now (lengths only).
pub fn file_probe(question: &str) {
    println!("names mentioned: {:?}", winfile::mentioned_names(question));
    for w in xcap::Window::all().unwrap_or_default().iter().filter(|w| w.process_id() != std::process::id() && !w.is_minimized() && w.width() > 100) {
        let hwnd = w.id() as isize;
        if class_of(hwnd) != "CabinetWClass" {
            continue;
        }
        let t = Instant::now();
        let st = winfile::explorer_state_or_title(hwnd, w.title());
        println!("Explorer window \"{}\": state in {} ms: {:?}", w.title(), t.elapsed().as_millis(), st.as_ref().map(|s| (&s.folder, s.selected.len())));
        let r = winfile::locate(question, st.as_ref().ok(), None, false);
        match r {
            Ok((paths, how)) => {
                for p in paths {
                    match winfile::read_for_model(&p, None, question, winfile::FILE_BUDGET) {
                        Ok((text, note)) => println!("  -> {} via {how}: {note}, {} chars", p.display(), text.chars().count()),
                        Err(e) => println!("  -> {} via {how}: not read: {e}", p.display()),
                    }
                }
            }
            Err(e) => println!("  not resolved: {e}"),
        }
    }
    match winfile::locate(question, None, None, false) {
        Ok((paths, how)) => println!("without Explorer: {} via {how}", paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join("; ")),
        Err(e) => println!("without Explorer: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_fallback() {
        assert_eq!(decide(5000, false), Source::Uia);
        assert_eq!(decide(THIN, false), Source::Uia);
        assert_eq!(decide(THIN - 1, false), Source::Ocr);
        assert_eq!(decide(0, false), Source::Ocr);
        assert_eq!(decide(9000, true), Source::Ocr); // canvas always OCR
    }

    #[test]
    fn canvas_and_image_questions() {
        assert!(is_canvas("mspaint.exe", "Untitled - Paint"));
        assert!(is_canvas("Microsoft.Media.Player.exe", "clip.mp4 - Media Player"));
        assert!(!is_canvas("notepad.exe", "notes.txt - Notepad"));
    }

    #[test]
    fn cap_is_char_safe() {
        assert_eq!(cap_chars("héllo wörld", 5), "héllo");
        assert_eq!(cap_chars("abc", 10), "abc");
        assert_eq!(tail_chars("héllo wörld", 5), "wörld");
    }
}
