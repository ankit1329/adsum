//! Self-cleaning and clean removal.
//! - unused speech models (not used for 30 days) are deleted, except the default tier and a pinned one
//! - the WebView2 cache folders are capped (~100 MB) at startup, before any webview exists
//! - "Start with Windows" (HKCU Run value) kept in sync with the exe path
//! - "Wipe all Adsum data": key, Run entry, whole app data folder (deleted by a detached helper after we exit)
use crate::models::Tier;
use serde_json::json;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const UNUSED_DAYS: u64 = 30;
pub const CACHE_CAP_BYTES: u64 = 100 * 1024 * 1024;
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_NAME: &str = "Adsum";
const APP_DIR: &str = "com.adsum.app";

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// True when a dev override points the data folder somewhere else (tests): never touch the real key / Run entry.
fn dev_override() -> bool {
    std::env::var_os("ADSUM_MODELS_DIR").is_some()
}

fn dry_run() -> bool {
    std::env::var("ADSUM_WIPE_DRYRUN").map(|v| v == "1").unwrap_or(false)
}

// ---------------------------------------------------------------- unused models

fn used_path(data: &Path) -> PathBuf {
    data.join("models.json")
}
fn read_used(data: &Path) -> BTreeMap<String, u64> {
    std::fs::read_to_string(used_path(data)).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}
fn write_used(data: &Path, m: &BTreeMap<String, u64>) {
    let _ = std::fs::write(used_path(data), serde_json::to_string(m).unwrap_or_default());
}

/// Record that a tier was just used (writes at most once an hour per tier).
pub fn touch(t: Tier) {
    let Some(data) = crate::diag::data_dir() else { return };
    let mut m = read_used(&data);
    let now = now_secs();
    if m.get(t.id()).map_or(true, |&last| now.saturating_sub(last) > 3600) {
        m.insert(t.id().into(), now);
        let _ = std::fs::create_dir_all(&data);
        write_used(&data, &m);
    }
}

/// Which installed tiers are stale: last used more than `days` ago. The default tier and the pinned tier are never stale;
/// a tier with no record is not stale (the caller seeds it with "now").
pub fn stale_tiers(used: &BTreeMap<String, u64>, installed: &[Tier], now: u64, pinned: Option<Tier>, days: u64) -> Vec<Tier> {
    installed
        .iter()
        .copied()
        .filter(|t| *t != Tier::Tiny && Some(*t) != pinned)
        .filter(|t| used.get(t.id()).map_or(false, |&last| now.saturating_sub(last) > days * 86_400))
        .collect()
}

pub fn prune_models(models_dir: &Path, pinned: Option<Tier>, in_use: Option<Tier>) {
    let Some(data) = models_dir.parent() else { return };
    let mut m = read_used(data);
    let now = now_secs();
    let installed: Vec<Tier> = Tier::ALL.into_iter().filter(|t| crate::models::find(models_dir, *t).is_some()).collect();
    let mut changed = false;
    for t in &installed {
        if m.get(t.id()).is_none() || Some(*t) == in_use {
            m.insert(t.id().into(), now);
            changed = true;
        }
    }
    let stale = stale_tiers(&m, &installed, now, pinned, UNUSED_DAYS);
    for t in &stale {
        if let Some(p) = crate::models::find(models_dir, *t) {
            let ok = std::fs::remove_dir_all(&p).is_ok();
            m.remove(t.id());
            changed = true;
            crate::diag::event("hygiene", json!({"action": "model_deleted", "tier": t.id(), "unused_days": UNUSED_DAYS, "ok": ok}));
        }
    }
    if changed {
        write_used(data, &m);
    }
}

// ---------------------------------------------------------------- WebView2 cache

/// Where Tauri keeps the WebView2 profile: %LOCALAPPDATA%\com.adsum.app\EBWebView.
pub fn webview_dir() -> Option<PathBuf> {
    std::env::var("LOCALAPPDATA").ok().map(|l| PathBuf::from(l).join(APP_DIR).join("EBWebView"))
}

/// Cache-only folders of a WebView2 profile (never Local Storage, IndexedDB, Preferences, Cookies: those hold settings).
pub fn cache_dirs(web: &Path) -> Vec<PathBuf> {
    let mut v = vec![];
    for root in ["GraphiteDawnCache", "ShaderCache", "GrShaderCache"] {
        v.push(web.join(root));
    }
    for sub in ["Cache", "Code Cache", "GPUCache", "DawnGraphiteCache", "DawnWebGPUCache", "Service Worker/CacheStorage", "Service Worker/ScriptCache"] {
        v.push(web.join("Default").join(sub));
    }
    v.into_iter().filter(|p| p.is_dir()).collect()
}

fn dir_size(p: &Path) -> u64 {
    let Ok(rd) = std::fs::read_dir(p) else { return 0 };
    rd.flatten().map(|e| match e.metadata() {
        Ok(m) if m.is_dir() => dir_size(&e.path()),
        Ok(m) => m.len(),
        Err(_) => 0,
    }).sum()
}

/// Delete the cache folders when together they exceed `cap`. Returns bytes freed (None = under the cap).
/// Call only while no webview is running.
pub fn trim_cache(web: &Path, cap: u64) -> Option<u64> {
    let dirs = cache_dirs(web);
    let total: u64 = dirs.iter().map(|d| dir_size(d)).sum();
    if total <= cap {
        return None;
    }
    for d in &dirs {
        let _ = std::fs::remove_dir_all(d);
    }
    Some(total)
}

// ---------------------------------------------------------------- Start with Windows

/// The Run value: the exe path quoted, then --background.
pub fn run_value(exe: &Path) -> String {
    format!("\"{}\" --background", exe.display())
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

mod reg {
    use super::*;
    use windows::core::PCWSTR;
    use windows::Win32::System::Registry::*;

    fn open() -> Option<HKEY> {
        let k = wide(RUN_KEY);
        let mut h = HKEY::default();
        unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()), 0, KEY_SET_VALUE | KEY_QUERY_VALUE, &mut h) }.is_ok().then_some(h)
    }
    pub fn get() -> Option<String> {
        let h = open()?;
        let n = wide(RUN_NAME);
        let mut len = 0u32;
        let r = unsafe { RegQueryValueExW(h, PCWSTR(n.as_ptr()), None, None, None, Some(&mut len)) };
        let out = if r.is_ok() && len > 0 {
            let mut buf = vec![0u16; (len as usize + 1) / 2 + 1];
            let mut l2 = (buf.len() * 2) as u32;
            let r2 = unsafe { RegQueryValueExW(h, PCWSTR(n.as_ptr()), None, None, Some(buf.as_mut_ptr() as *mut u8), Some(&mut l2)) };
            r2.is_ok().then(|| String::from_utf16_lossy(&buf).trim_end_matches('\0').to_string())
        } else {
            None
        };
        unsafe { let _ = RegCloseKey(h); }
        out
    }
    pub fn set(v: &str) -> Result<(), String> {
        let h = open().ok_or("cannot open the Run key")?;
        let n = wide(RUN_NAME);
        let w = wide(v);
        let bytes = unsafe { std::slice::from_raw_parts(w.as_ptr() as *const u8, w.len() * 2) };
        let r = unsafe { RegSetValueExW(h, PCWSTR(n.as_ptr()), 0, REG_SZ, Some(bytes)) };
        unsafe { let _ = RegCloseKey(h); }
        if r.is_ok() { Ok(()) } else { Err(format!("cannot write the Run value ({:?})", r)) }
    }
    pub fn remove() {
        if let Some(h) = open() {
            let n = wide(RUN_NAME);
            unsafe {
                let _ = RegDeleteValueW(h, PCWSTR(n.as_ptr()));
                let _ = RegCloseKey(h);
            }
        }
    }
}

/// Turn "Start with Windows" on or off.
pub fn set_run(on: bool) -> Result<(), String> {
    if dev_override() {
        return Ok(()); // test runs never touch the real registry
    }
    if on {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        reg::set(&run_value(&exe))
    } else {
        reg::remove();
        Ok(())
    }
}

/// Startup: when enabled, rewrite the Run value if the exe moved.
fn sync_run(enabled: bool) {
    if !enabled || dev_override() {
        return;
    }
    if let Ok(exe) = std::env::current_exe() {
        let want = run_value(&exe);
        if reg::get().as_deref() != Some(want.as_str()) {
            let r = reg::set(&want);
            crate::diag::event("hygiene", json!({"action": "run_value_synced", "ok": r.is_ok()}));
        }
    }
}

// ---------------------------------------------------------------- startup + daily

/// Before any webview exists: Run-value sync, WebView2 cache cap, unused-model cleanup.
pub fn startup(st: &Arc<crate::AppState>) {
    let (run, pinned) = {
        let s = st.settings.lock();
        (s.start_with_windows, s.pin())
    };
    sync_run(run);
    if let Some(web) = webview_dir() {
        if let Some(freed) = trim_cache(&web, CACHE_CAP_BYTES) {
            crate::diag::event("hygiene", json!({"action": "webview_cache_cleared", "was_mb": freed / 1_048_576}));
        }
    }
    if let Some(d) = crate::stt::models_dir() {
        prune_models(&d, pinned, None);
    }
}

/// Daily model cleanup (the webview cache is only touched at startup).
pub fn spawn_daily(st: Arc<crate::AppState>) {
    let _ = std::thread::Builder::new().name("hygiene".into()).stack_size(1 << 20).spawn(move || loop {
        std::thread::sleep(std::time::Duration::from_secs(24 * 3600));
        let (pinned, cur) = (st.settings.lock().pin(), st.eng.lock().current);
        if let Some(d) = crate::stt::models_dir() {
            prune_models(&d, pinned, cur);
        }
    });
}

// ---------------------------------------------------------------- wipe

/// The folder a wipe may delete: only one named com.adsum.app.
pub fn safe_target(p: &Path) -> bool {
    p.file_name().map_or(false, |n| n == APP_DIR) && p.components().count() > 2
}

fn human(b: u64) -> String {
    if b >= 1_048_576 { format!("{:.0} MB", b as f64 / 1_048_576.0) } else { format!("{} KB", (b / 1024).max(1)) }
}

/// What a wipe removes, in plain words.
pub fn wipe_plan() -> Vec<String> {
    let mut v = vec![];
    let dev = dev_override();
    v.push(if dev { "API key: untouched (dev override active)".to_string() } else { "Your API key in Windows Credential Manager".to_string() });
    v.push(if dev { "Start-with-Windows entry: untouched (dev override active)".to_string() } else { "The Start-with-Windows entry".to_string() });
    match crate::diag::data_dir() {
        Some(d) if safe_target(&d) => {
            v.push(format!("The data folder {} ({}): speech models, memory and chats, usage, settings, logs, browser data", d.display(), human(dir_size(&d))));
        }
        Some(d) => v.push(format!("Data folder {} is not named {APP_DIR}: it will NOT be deleted", d.display())),
        None => v.push("No data folder found".into()),
    }
    v.push("The Adsum program file itself stays where it is (portable): delete it yourself".into());
    v
}

#[tauri::command]
pub fn wipe_preview() -> serde_json::Value {
    json!({"items": wipe_plan(), "dry_run": dry_run()})
}

/// Detached helper: wait for us to exit, then remove the folder (retrying while files are still held).
pub fn spawn_cleanup(dir: &Path, wait_s: u32) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    if !safe_target(dir) {
        return Err("refusing to delete a folder not named com.adsum.app".into());
    }
    let d = dir.display();
    let w = wait_s + 1;
    let line = format!("\"ping -n {w} 127.0.0.1 >nul & rmdir /s /q \"{d}\" & ping -n 4 127.0.0.1 >nul & rmdir /s /q \"{d}\" & ping -n 8 127.0.0.1 >nul & rmdir /s /q \"{d}\"\"");
    std::process::Command::new("cmd")
        .raw_arg("/d /s /c")
        .raw_arg(line)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(0x0800_0000 | 0x0000_0200) // CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("cannot start the cleanup helper: {e}"))
}

/// Wipe everything. With ADSUM_WIPE_DRYRUN=1 it only reports what it would do.
pub fn wipe_all(app: &tauri::AppHandle, st: &Arc<crate::AppState>) -> Result<serde_json::Value, String> {
    let plan = wipe_plan();
    if dry_run() {
        for p in &plan {
            eprintln!("[wipe dry-run] {p}");
        }
        crate::diag::event("hygiene", json!({"action": "wipe_dry_run"}));
        return Ok(json!({"dry_run": true, "items": plan}));
    }
    let dir = crate::diag::data_dir().filter(|d| safe_target(d)).ok_or("the data folder is not where Adsum expects it; nothing was deleted")?;
    crate::diag::event("hygiene", json!({"action": "wipe"}));
    crate::pause_all(app, st); // senses, workers, speech model
    let _ = crate::memory::memory_forget_all(); // so the exit hook stores nothing
    {
        let mut s = st.settings.lock();
        s.memory = false; // no summary on exit
    }
    if !dev_override() {
        crate::ask::delete_key();
        reg::remove();
    }
    crate::diag::apply(false, false, false);
    crate::diag::shutdown();
    spawn_cleanup(&dir, 2)?;
    let a = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(200));
        a.exit(0);
    });
    Ok(json!({"dry_run": false}))
}

/// Orb / tray entry: native confirm box, then the wipe.
pub fn confirm_and_wipe(app: &tauri::AppHandle) {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_TOPMOST, MB_YESNO};
    let app = app.clone();
    let _ = std::thread::Builder::new().name("wipe-confirm".into()).spawn(move || {
        let body = format!("This permanently removes:\n\n- {}\n\nThis cannot be undone. Adsum will quit.\n\nWipe everything?", wipe_plan().join("\n- "));
        let (t, b) = (wide("Wipe all Adsum data"), wide(&body));
        let r = unsafe { MessageBoxW(HWND::default(), PCWSTR(b.as_ptr()), PCWSTR(t.as_ptr()), MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2 | MB_TOPMOST) };
        if r == IDYES {
            use tauri::Manager;
            let st = app.state::<Arc<crate::AppState>>().inner().clone();
            if let Err(e) = wipe_all(&app, &st) {
                let m = wide(&e);
                unsafe { MessageBoxW(HWND::default(), PCWSTR(m.as_ptr()), PCWSTR(t.as_ptr()), MB_ICONWARNING | MB_TOPMOST) };
            }
        }
    });
}

#[tauri::command(async)]
pub fn wipe_all_data(app: tauri::AppHandle, st: tauri::State<'_, Arc<crate::AppState>>) -> Result<serde_json::Value, String> {
    wipe_all(&app, st.inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("adsum-hyg-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn retention_decision() {
        let now = 100 * 86_400;
        let mut used = BTreeMap::new();
        used.insert("base".to_string(), now - 31 * 86_400);
        used.insert("parakeet".to_string(), now - 31 * 86_400);
        used.insert("tiny".to_string(), now - 90 * 86_400);
        let all = [Tier::Tiny, Tier::Base, Tier::Parakeet];
        // default (tiny) never goes; base and parakeet are stale
        assert_eq!(stale_tiers(&used, &all, now, None, 30), vec![Tier::Base, Tier::Parakeet]);
        // pinned survives
        assert_eq!(stale_tiers(&used, &all, now, Some(Tier::Parakeet), 30), vec![Tier::Base]);
        // 29 days old is kept; no record is kept
        used.insert("base".into(), now - 29 * 86_400);
        used.remove("parakeet");
        assert!(stale_tiers(&used, &all, now, None, 30).is_empty());
    }

    #[test]
    fn cache_selection_and_cap() {
        let web = tmp("cache");
        for (p, kb) in [("Default/Cache", 300usize), ("Default/Code Cache/js", 300), ("Default/Local Storage/leveldb", 300), ("Default/IndexedDB", 300), ("ShaderCache", 100)] {
            let d = web.join(p);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("f.bin"), vec![0u8; kb * 1024]).unwrap();
        }
        std::fs::write(web.join("Default/Preferences"), b"{}").unwrap();
        let names: Vec<String> = cache_dirs(&web).iter().map(|p| p.strip_prefix(&web).unwrap().to_string_lossy().replace('\\', "/")).collect();
        assert!(names.contains(&"Default/Cache".to_string()) && names.contains(&"Default/Code Cache".to_string()) && names.contains(&"ShaderCache".to_string()));
        assert!(!names.iter().any(|n| n.contains("Local Storage") || n.contains("IndexedDB")));
        // under the cap: nothing happens
        assert!(trim_cache(&web, 10 * 1024 * 1024).is_none());
        assert!(web.join("Default/Cache").exists());
        // over the cap (700 KB of cache vs 500 KB cap): only caches go
        assert!(trim_cache(&web, 500 * 1024).is_some());
        assert!(!web.join("Default/Cache").exists() && !web.join("ShaderCache").exists());
        assert!(web.join("Default/Local Storage/leveldb/f.bin").exists() && web.join("Default/IndexedDB/f.bin").exists() && web.join("Default/Preferences").exists());
        let _ = std::fs::remove_dir_all(&web);
    }

    #[test]
    fn run_value_format() {
        assert_eq!(run_value(Path::new(r"C:\Users\A B\apps\adsum.exe")), r#""C:\Users\A B\apps\adsum.exe" --background"#);
    }

    #[test]
    fn wipe_target_guard() {
        assert!(safe_target(Path::new(r"C:\Users\x\AppData\Local\com.adsum.app")));
        assert!(!safe_target(Path::new(r"C:\Users\x\AppData\Local")));
        assert!(!safe_target(Path::new(r"C:\")));
        assert!(!safe_target(Path::new(r"C:\Users\x\Documents")));
    }

    #[test]
    fn detached_cleanup_removes_folder() {
        let base = tmp("wipe");
        let dir = base.join(APP_DIR);
        std::fs::create_dir_all(dir.join("models/m")).unwrap();
        std::fs::write(dir.join("models/m/a.bin"), b"x").unwrap();
        std::fs::write(dir.join("memory.db"), b"x").unwrap();
        assert!(spawn_cleanup(&base.join("other"), 1).is_err());
        spawn_cleanup(&dir, 1).unwrap();
        for _ in 0..40 {
            if !dir.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        assert!(!dir.exists(), "cleanup helper did not remove the folder");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn prune_deletes_only_stale() {
        let data = tmp("prune").join(APP_DIR);
        let models = data.join("models");
        for n in ["sherpa-onnx-moonshine-tiny-en-int8", "sherpa-onnx-moonshine-base-en-int8", "sherpa-onnx-nemo-parakeet-tdt-0.6b-v2-int8"] {
            std::fs::create_dir_all(models.join(n)).unwrap();
            std::fs::write(models.join(n).join("tokens.txt"), b"x").unwrap();
        }
        let old = now_secs() - 40 * 86_400;
        write_used(&data, &BTreeMap::from([("tiny".to_string(), old), ("base".to_string(), old), ("parakeet".to_string(), old)]));
        prune_models(&models, None, None);
        assert!(crate::models::find(&models, Tier::Tiny).is_some());
        assert!(crate::models::find(&models, Tier::Base).is_none());
        assert!(crate::models::find(&models, Tier::Parakeet).is_none());
        let _ = std::fs::remove_dir_all(data.parent().unwrap());
    }
}
