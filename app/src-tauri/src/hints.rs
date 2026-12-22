//! Source hints: notice when a meeting / audio / mic / camera source is active while the matching sense is off, and
//! offer (or auto-start) the sense. Metadata only: process names, registry flags, audio-session states and window
//! titles used for matching (titles are never logged or stored). One low-priority poller thread (every ~3 s) that
//! exists only while "Source hints" is on; nothing is kept between polls except a few bytes of decision state.
//!
//! Decision logic (`Engine`) is pure and unit-tested; the OS probes are at the bottom.
use crate::AppState;
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};

pub const POLL: Duration = Duration::from_secs(3);
/// After a source stops, senses Adsum auto-started stay on this long before being turned off.
pub const RELEASE_AFTER: Duration = Duration::from_secs(60);
const DEBOUNCE: u8 = 2;

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub enum Source {
    Meeting,
    Audio,
    Mic,
    Camera,
}
impl Source {
    pub const ALL: [Source; 4] = [Source::Meeting, Source::Audio, Source::Mic, Source::Camera];
    pub fn id(self) -> &'static str {
        match self {
            Source::Meeting => "meeting",
            Source::Audio => "audio",
            Source::Mic => "mic",
            Source::Camera => "camera",
        }
    }
    #[allow(dead_code)]
    pub fn parse(s: &str) -> Option<Source> {
        Source::ALL.into_iter().find(|x| x.id() == s)
    }
    /// Senses worth offering for this source. The camera is never offered or started automatically.
    pub fn senses(self) -> &'static [&'static str] {
        match self {
            Source::Meeting => &["sys", "mic"],
            Source::Audio => &["sys"],
            Source::Mic | Source::Camera => &[],
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Off,
    Hint,
    Auto,
}
impl Mode {
    pub fn parse(s: &str) -> Mode {
        match s {
            "off" => Mode::Off,
            "auto" => Mode::Auto,
            _ => Mode::Hint,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Cfg {
    pub meeting: Mode,
    pub audio: Mode,
}
impl Cfg {
    fn mode(&self, s: Source) -> Mode {
        match s {
            Source::Meeting => self.meeting,
            Source::Audio => self.audio,
            _ => Mode::Hint,
        }
    }
}

#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct On {
    pub mic: bool,
    pub sys: bool,
}
impl On {
    fn has(&self, sense: &str) -> bool {
        match sense {
            "mic" => self.mic,
            "sys" => self.sys,
            _ => false,
        }
    }
}

/// One detected source. `app` = process name (logged), `label` = friendly name for the hint text.
#[derive(Clone, Debug, PartialEq)]
pub struct Det {
    pub src: Source,
    pub app: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HintView {
    pub source: Source,
    pub senses: Vec<&'static str>,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Show(HintView),
    ClearHint,
    AutoOn(&'static str),
    AutoOff(&'static str),
    Log { source: Source, app: String, action: &'static str },
}

fn sense_label(s: &str) -> &'static str {
    match s {
        "sys" => "System audio",
        "mic" => "Mic",
        _ => "?",
    }
}

#[derive(Default)]
pub struct Engine {
    hits: HashMap<Source, (u8, u8)>,
    active: BTreeMap<Source, Det>,
    snoozed: HashSet<Source>,
    owned: HashSet<&'static str>,
    release_at: HashMap<&'static str, Instant>,
    /// owned senses seen switched on at least once (auto-start is asynchronous: the flag may lag a poll)
    seen_on: HashSet<&'static str>,
    hint: Option<HintView>,
}

impl Engine {
    /// Sources that count for hints/auto-start: Audio is folded into Meeting while the meeting trigger is on.
    fn effective(&self, cfg: &Cfg) -> Vec<Source> {
        let meeting = self.active.contains_key(&Source::Meeting) && cfg.meeting != Mode::Off;
        self.active.keys().copied().filter(|s| !(*s == Source::Audio && meeting)).collect()
    }

    pub fn owned(&self) -> Vec<&'static str> {
        let mut v: Vec<_> = self.owned.iter().copied().collect();
        v.sort();
        v
    }
    pub fn hint(&self) -> Option<&HintView> {
        self.hint.as_ref()
    }
    pub fn snooze(&mut self, s: Source) {
        self.snoozed.insert(s);
        self.hint = None;
    }
    /// Auto-start failed (e.g. no device): the sense is not ours.
    pub fn failed(&mut self, sense: &str) {
        self.owned.retain(|o| *o != sense);
        self.release_at.retain(|o, _| *o != sense);
        self.seen_on.remove(sense);
    }
    #[allow(dead_code)]
    pub fn reset(&mut self) {
        *self = Engine::default();
    }

    pub fn step(&mut self, now: Instant, det: &[Det], on: On, cfg: &Cfg) -> Vec<Action> {
        let mut out = vec![];
        let eff_before = self.effective(cfg);
        // 1. debounce: a source must be seen twice in a row to start, and missed twice to stop
        for s in Source::ALL {
            let d = det.iter().find(|d| d.src == s);
            let e = self.hits.entry(s).or_insert((0, 0));
            match d {
                Some(d) => {
                    e.0 = (e.0 + 1).min(DEBOUNCE);
                    e.1 = 0;
                    if e.0 >= DEBOUNCE {
                        self.active.insert(s, d.clone());
                    }
                }
                None => {
                    e.1 = (e.1 + 1).min(DEBOUNCE);
                    if e.1 >= DEBOUNCE {
                        e.0 = 0;
                        if let Some(old) = self.active.remove(&s) {
                            out.push(Action::Log { source: s, app: old.app, action: "stopped" });
                        }
                        self.snoozed.remove(&s);
                    }
                }
            }
        }
        let eff_now = self.effective(cfg);
        // 2. sources that just started
        for s in &eff_now {
            if eff_before.contains(s) {
                continue;
            }
            let d = &self.active[s];
            let mode = cfg.mode(*s);
            let note = if s.senses().is_empty() {
                "noted"
            } else {
                match mode {
                    Mode::Off => "ignored",
                    Mode::Hint => "started",
                    Mode::Auto => "started_auto",
                }
            };
            out.push(Action::Log { source: *s, app: d.app.clone(), action: note });
            if mode == Mode::Auto {
                for sense in s.senses() {
                    if !on.has(sense) {
                        self.owned.insert(sense);
                        self.release_at.remove(sense);
                        out.push(Action::AutoOn(sense));
                    }
                }
            }
        }
        // 3. release senses we started once nothing needs them for RELEASE_AFTER
        for sense in self.owned() {
            let needed = eff_now.iter().any(|s| cfg.mode(*s) == Mode::Auto && s.senses().contains(&sense));
            let just_started = out.iter().any(|a| *a == Action::AutoOn(sense));
            if on.has(sense) {
                self.seen_on.insert(sense);
            }
            if !on.has(sense) && !just_started && self.seen_on.contains(sense) {
                self.owned.remove(sense); // the user turned it off themselves
                self.release_at.remove(sense);
                self.seen_on.remove(sense);
            } else if needed || just_started {
                self.release_at.remove(sense);
            } else {
                let at = *self.release_at.entry(sense).or_insert(now);
                if now.duration_since(at) >= RELEASE_AFTER {
                    self.owned.remove(sense);
                    self.release_at.remove(sense);
                    self.seen_on.remove(sense);
                    out.push(Action::AutoOff(sense));
                }
            }
        }
        // 4. hint line (first effective source in Hint mode with something missing, not snoozed)
        let mut want: Option<HintView> = None;
        for s in &eff_now {
            if cfg.mode(*s) != Mode::Hint || self.snoozed.contains(s) {
                continue;
            }
            let missing: Vec<&'static str> = s.senses().iter().copied().filter(|x| !on.has(x)).collect();
            if missing.is_empty() {
                continue;
            }
            let d = &self.active[s];
            let names: Vec<&str> = missing.iter().map(|x| sense_label(x)).collect();
            let text = match s {
                Source::Meeting => format!("{} call detected \u{2014} turn on {}?", d.label, names.join(" and ")),
                _ => format!("{} playing \u{2014} turn on {}?", d.label, names.join(" and ")),
            };
            want = Some(HintView { source: *s, senses: missing, text });
            break;
        }
        if want != self.hint {
            match &want {
                Some(h) => {
                    if self.hint.as_ref().map(|x| x.source) != Some(h.source) {
                        out.push(Action::Log { source: h.source, app: self.active[&h.source].app.clone(), action: "shown" });
                    }
                    out.push(Action::Show(h.clone()));
                }
                None => out.push(Action::ClearHint),
            }
            self.hint = want;
        }
        out
    }
}

// ------------------------------------------------------------------ runtime (thread + commands)

static ENG: Mutex<Option<Engine>> = Mutex::new(None);
static GEN: AtomicU64 = AtomicU64::new(0);

fn cfg_of(st: &AppState) -> (bool, Cfg) {
    let s = st.settings.lock();
    (s.hints, Cfg { meeting: Mode::parse(&s.hint_meeting), audio: Mode::parse(&s.hint_audio) })
}

fn view_json(h: Option<&HintView>) -> Value {
    match h {
        Some(h) => json!({"source": h.source.id(), "senses": h.senses, "text": h.text}),
        None => Value::Null,
    }
}

fn publish(app: &AppHandle, h: Option<&HintView>) {
    crate::orb::set_hint(h.is_some());
    crate::panel::hint_changed(app, h.is_some());
    let _ = app.emit("hint", view_json(h));
}

fn log(source: Source, app: &str, action: &str) {
    crate::diag::event("hint", json!({"source": source.id(), "app": app, "action": action}));
}

/// Start or stop the poller to match the "Source hints" setting. Safe to call any time.
pub fn apply(app: &AppHandle, st: &Arc<AppState>) {
    let (enabled, _) = cfg_of(st);
    let gen = GEN.fetch_add(1, Ordering::SeqCst) + 1;
    if !enabled {
        let owned = ENG.lock().take().map(|e| e.owned()).unwrap_or_default();
        crate::autopilot::disable();
        publish(app, None);
        // nothing would ever release what auto mode started: turn it off now
        if !owned.is_empty() {
            let (app, st) = (app.clone(), st.clone());
            std::thread::spawn(move || {
                for s in owned {
                    let _ = crate::apply_sense(&app, &st, s, false);
                }
            });
        }
        return;
    }
    {
        let mut g = ENG.lock();
        if g.is_none() {
            *g = Some(Engine::default());
        }
    }
    let (app, st) = (app.clone(), st.clone());
    let _ = std::thread::Builder::new().name("hints".into()).stack_size(512 * 1024).spawn(move || {
        unsafe {
            use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_IDLE};
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_IDLE);
        }
        let com = os::ComThread::new();
        while GEN.load(Ordering::SeqCst) == gen {
            let (enabled, cfg) = cfg_of(&st);
            if !enabled {
                break;
            }
            // our own mic / camera use must not count as "another app"
            let f = *st.flags.lock();
            let mut det = os::detect(&com);
            det.retain(|d| !(d.src == Source::Camera && f.camera) && !(d.src == Source::Mic && f.mic));
            let acts = {
                let mut g = ENG.lock();
                let Some(e) = g.as_mut() else { break };
                e.step(Instant::now(), &det, On { mic: f.mic, sys: f.sys }, &cfg)
            };
            let meeting_now = det.iter().any(|d| d.src == Source::Meeting);
            for a in acts {
                match a {
                    // autopilot blocks a restart right after it (or the user's "stop all") stopped the sense
                    Action::AutoOn(s) if !crate::autopilot::allow_auto_on(s, meeting_now) => {
                        if let Some(e) = ENG.lock().as_mut() {
                            e.failed(s);
                        }
                        crate::diag::event("hint", json!({"source": "auto", "app": "", "action": format!("auto_on_{s}_blocked")}));
                    }
                    Action::Show(h) => publish(&app, Some(&h)),
                    Action::ClearHint => publish(&app, None),
                    Action::Log { source, app: p, action } => log(source, &p, action),
                    Action::AutoOn(s) | Action::AutoOff(s) => {
                        let on = matches!(a, Action::AutoOn(_));
                        crate::diag::event("hint", json!({"source": "auto", "app": "", "action": if on { format!("auto_on_{s}") } else { format!("auto_off_{s}") }}));
                        let (app2, st2) = (app.clone(), st.clone());
                        // may load/unload the speech model: keep it off the polling thread
                        std::thread::spawn(move || {
                            let r = crate::apply_sense(&app2, &st2, s, on);
                            if let (Err(err), true) = (r, on) {
                                if let Some(e) = ENG.lock().as_mut() {
                                    e.failed(s);
                                }
                                crate::panel::notice(&app2, format!("Auto mode could not start {}: {err}", sense_label(s)), true);
                            }
                        });
                    }
                }
            }
            crate::autopilot::tick(&app, &st, &det);
            std::thread::sleep(POLL);
        }
    });
}

/// Senses auto mode started and still owns (autopilot only ever stops these).
pub fn owned_now() -> Vec<&'static str> {
    ENG.lock().as_ref().map(|e| e.owned()).unwrap_or_default()
}

/// Hand a sense over to the user (pinned, or autopilot already stopped it): auto mode forgets it.
pub fn release(sense: &str) {
    if let Some(e) = ENG.lock().as_mut() {
        e.failed(sense);
    }
}

#[tauri::command(async)]
pub fn get_hint() -> Value {
    view_json(ENG.lock().as_ref().and_then(|e| e.hint()))
}

#[tauri::command(async)]
pub fn hint_accept(app: AppHandle, st: tauri::State<'_, Arc<AppState>>) -> Result<(), String> {
    let h = ENG.lock().as_mut().and_then(|e| {
        let h = e.hint.take();
        h
    });
    publish(&app, None);
    let Some(h) = h else { return Ok(()) };
    log(h.source, "", "accepted");
    let mut err = None;
    for s in &h.senses {
        crate::autopilot::user_set(s, true); // accepted by hand: the user's own sense
        if let Err(e) = crate::apply_sense(&app, &st, s, true) {
            err = Some(e);
        }
    }
    err.map_or(Ok(()), Err)
}

#[tauri::command(async)]
pub fn hint_snooze(app: AppHandle) {
    let src = ENG.lock().as_mut().and_then(|e| {
        let s = e.hint.as_ref().map(|h| h.source);
        if let Some(s) = s {
            e.snooze(s);
        }
        s
    });
    publish(&app, None);
    if let Some(s) = src {
        log(s, "", "snoozed");
    }
}

// ------------------------------------------------------------------ OS probes

pub mod os {
    use super::*;
    use windows::core::{Interface, PCWSTR, PWSTR};
    use windows::Win32::Foundation::{CloseHandle, BOOL, HWND, LPARAM, WIN32_ERROR};
    use windows::Win32::Media::Audio::*;
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED};
    use windows::Win32::System::Registry::*;
    use windows::Win32::System::Threading::{GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION};
    use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetClassNameW, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible};

    /// COM initialised for the life of the polling thread.
    pub struct ComThread(bool);
    impl ComThread {
        pub fn new() -> Self {
            ComThread(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() })
        }
    }
    impl Drop for ComThread {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() }
            }
        }
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn subkeys(k: HKEY) -> Vec<String> {
        let mut v = vec![];
        for i in 0.. {
            let mut buf = [0u16; 512];
            let mut n = buf.len() as u32;
            let r = unsafe { RegEnumKeyExW(k, i, PWSTR(buf.as_mut_ptr()), &mut n, None, PWSTR::null(), None, None) };
            if r != WIN32_ERROR(0) {
                break;
            }
            v.push(String::from_utf16_lossy(&buf[..n as usize]));
        }
        v
    }

    fn qword(k: HKEY, name: &str) -> Option<u64> {
        let n = wide(name);
        let mut data = 0u64;
        let mut len = 8u32;
        let r = unsafe { RegQueryValueExW(k, PCWSTR(n.as_ptr()), None, None, Some(&mut data as *mut u64 as *mut u8), Some(&mut len)) };
        (r == WIN32_ERROR(0)).then_some(data)
    }

    fn open(parent: HKEY, path: &str) -> Option<HKEY> {
        let p = wide(path);
        let mut k = HKEY::default();
        let r = unsafe { RegOpenKeyExW(parent, PCWSTR(p.as_ptr()), 0, KEY_READ, &mut k) };
        (r == WIN32_ERROR(0)).then_some(k)
    }

    /// "C:#Program Files#Zoom#bin#Zoom.exe" -> "zoom.exe"; "MSTeams_8wekyb3d8bbwe" -> "msteams"
    pub fn app_from_consent_key(k: &str) -> String {
        let base = k.rsplit('#').next().unwrap_or(k);
        let base = if k.contains('#') { base.to_string() } else { base.split('_').next().unwrap_or(base).to_string() };
        base.to_lowercase()
    }

    /// Apps (lowercased names) whose entry under ConsentStore\<cap> says "in use now" (start set, stop == 0).
    pub fn consent_in_use(cap: &str) -> Vec<String> {
        let base = format!("Software\\Microsoft\\Windows\\CurrentVersion\\CapabilityAccessManager\\ConsentStore\\{cap}");
        let mut out = vec![];
        let Some(root) = open(HKEY_CURRENT_USER, &base) else { return out };
        let mut scan = |k: HKEY, name: &str| {
            if let Some(sub) = open(k, name) {
                let start = qword(sub, "LastUsedTimeStart").unwrap_or(0);
                let stop = qword(sub, "LastUsedTimeStop").unwrap_or(1);
                if start != 0 && stop == 0 {
                    out.push(app_from_consent_key(name));
                }
                unsafe {
                    let _ = RegCloseKey(sub);
                }
            }
        };
        for name in subkeys(root) {
            if name == "NonPackaged" {
                if let Some(np) = open(root, "NonPackaged") {
                    for n in subkeys(np) {
                        scan(np, &n);
                    }
                    unsafe {
                        let _ = RegCloseKey(np);
                    }
                }
            } else {
                scan(root, &name);
            }
        }
        unsafe {
            let _ = RegCloseKey(root);
        }
        out.retain(|a| !a.contains("adsum"));
        out.sort();
        out.dedup();
        out
    }

    pub fn process_name(pid: u32) -> Option<String> {
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
            let mut buf = [0u16; 520];
            let mut n = buf.len() as u32;
            let r = QueryFullProcessImageNameW(h, PROCESS_NAME_FORMAT(0), PWSTR(buf.as_mut_ptr()), &mut n);
            let _ = CloseHandle(h);
            r.ok()?;
            let p = String::from_utf16_lossy(&buf[..n as usize]);
            Some(p.rsplit('\\').next().unwrap_or(&p).to_lowercase())
        }
    }

    /// Processes with an active (rendering) audio session on the default output device. System sounds and
    /// our own process are skipped.
    pub fn audio_sessions(_c: &ComThread) -> Vec<String> {
        let mut out = vec![];
        let mut run = || -> windows::core::Result<()> {
            unsafe {
                let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
                let dev = en.GetDefaultAudioEndpoint(eRender, eConsole)?;
                let mgr: IAudioSessionManager2 = dev.Activate(CLSCTX_ALL, None)?;
                let list = mgr.GetSessionEnumerator()?;
                let me = GetCurrentProcessId();
                for i in 0..list.GetCount()? {
                    let c = list.GetSession(i)?;
                    if c.GetState()? != AudioSessionStateActive {
                        continue;
                    }
                    let c2: IAudioSessionControl2 = c.cast()?;
                    if c2.IsSystemSoundsSession().0 == 0 {
                        continue; // S_OK = this is the system sounds session
                    }
                    let pid = c2.GetProcessId()?;
                    if pid == 0 || pid == me {
                        continue;
                    }
                    if let Some(n) = process_name(pid) {
                        if !n.contains("adsum") {
                            out.push(n);
                        }
                    }
                }
                Ok(())
            }
        };
        let _ = run();
        out.sort();
        out.dedup();
        out
    }

    struct Win {
        class: String,
        title: String,
        pid: u32,
    }
    unsafe extern "system" fn cb(h: HWND, l: LPARAM) -> BOOL {
        if IsWindowVisible(h).as_bool() {
            let mut t = [0u16; 256];
            let m = GetWindowTextW(h, &mut t);
            if m > 0 {
                let mut c = [0u16; 64];
                let n = GetClassNameW(h, &mut c);
                let mut pid = 0u32;
                GetWindowThreadProcessId(h, Some(&mut pid));
                (*(l.0 as *mut Vec<Win>)).push(Win { class: String::from_utf16_lossy(&c[..n.max(0) as usize]), title: String::from_utf16_lossy(&t[..m as usize]), pid });
            }
        }
        BOOL(1)
    }

    /// (kind label, process) for each meeting window found. Titles are matched, never returned.
    pub fn meeting_windows(mic_apps: &[String], audio_apps: &[String]) -> Vec<(String, String)> {
        let mut wins: Vec<Win> = vec![];
        unsafe {
            let _ = EnumWindows(Some(cb), LPARAM(&mut wins as *mut _ as isize));
        }
        let mut out: Vec<(String, String)> = vec![];
        let mut teams_window = false;
        for w in &wins {
            let t = w.title.to_lowercase();
            let hit = if w.class == "TeamsWebView" {
                teams_window = true;
                crate::meeting::PAT.title.iter().any(|p| t.contains(p)).then(|| "Teams")
            } else if w.class == "ZPContentViewWndClass" || t == "zoom meeting" || t.starts_with("zoom meeting ") {
                Some("Zoom")
            } else if t.starts_with("webex meeting") || t.contains(" | webex meeting") || t.starts_with("meeting - webex") {
                Some("Webex")
            } else if is_meet_title(&t) {
                Some("Google Meet")
            } else {
                None
            };
            if let Some(k) = hit {
                // browser titles only count when the window belongs to a browser
                let p = process_name(w.pid).unwrap_or_default();
                if k == "Google Meet" && !is_browser(&p) {
                    continue;
                }
                out.push((k.to_string(), p));
            }
        }
        // Teams without a telling title: the Teams window is up and Teams is using the mic or playing sound
        if teams_window && !out.iter().any(|(k, _)| k == "Teams") {
            let is_teams = |a: &String| a.contains("teams");
            if mic_apps.iter().any(is_teams) {
                out.push(("Teams".into(), mic_apps.iter().find(|a| is_teams(a)).cloned().unwrap_or_default()));
            } else if audio_apps.iter().any(is_teams) && mic_apps.iter().any(is_teams) {
                out.push(("Teams".into(), "ms-teams.exe".into()));
            }
        }
        out.dedup();
        out
    }

    pub fn is_meet_title(t: &str) -> bool {
        (t.starts_with("meet - ") || t.starts_with("meet \u{2013} ") || t.starts_with("meet \u{2014} ") || t.contains("meet.google.com")) && !t.starts_with("meet - google")
    }
    pub fn is_browser(p: &str) -> bool {
        ["chrome", "msedge", "firefox", "brave", "opera", "vivaldi", "arc"].iter().any(|b| p.contains(b))
    }

    pub fn friendly(app: &str) -> String {
        let a = app.trim_end_matches(".exe");
        let a = a.replace(['_', '-'], " ");
        let mut c = a.chars();
        match c.next() {
            Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
            None => "Audio".into(),
        }
    }

    pub struct Raw {
        pub mic: Vec<String>,
        pub cam: Vec<String>,
        pub audio: Vec<String>,
        pub meetings: Vec<(String, String)>,
    }
    pub fn raw(c: &ComThread) -> Raw {
        let mic = consent_in_use("microphone");
        let cam = consent_in_use("webcam");
        let audio = audio_sessions(c);
        let meetings = meeting_windows(&mic, &audio);
        Raw { mic, cam, audio, meetings }
    }

    pub fn detect(c: &ComThread) -> Vec<Det> {
        let r = raw(c);
        let mut v = vec![];
        if let Some((k, p)) = r.meetings.first() {
            v.push(Det { src: Source::Meeting, app: p.clone(), label: k.clone() });
        }
        if let Some(a) = r.audio.first() {
            v.push(Det { src: Source::Audio, app: a.clone(), label: friendly(a) });
        }
        if let Some(a) = r.mic.first() {
            v.push(Det { src: Source::Mic, app: a.clone(), label: friendly(a) });
        }
        if let Some(a) = r.cam.first() {
            v.push(Det { src: Source::Camera, app: a.clone(), label: friendly(a) });
        }
        v
    }
}

/// `adsum.exe --hints-probe`: print what the detectors see right now (process names only, no titles).
pub fn probe() {
    let c = os::ComThread::new();
    let t = Instant::now();
    let r = os::raw(&c);
    println!("mic in use by:        {:?}", r.mic);
    println!("camera in use by:     {:?}", r.cam);
    println!("audio playing (WASAPI): {:?}", r.audio);
    println!("meeting windows:      {:?}", r.meetings);
    println!("detect: {} ms", t.elapsed().as_millis());
    for d in os::detect(&c) {
        println!("  source {:?}: app={} label={}", d.src, d.app, d.label);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn det(src: Source, app: &str, label: &str) -> Det {
        Det { src, app: app.into(), label: label.into() }
    }
    fn teams() -> Det {
        det(Source::Meeting, "ms-teams.exe", "Teams")
    }
    fn video() -> Det {
        det(Source::Audio, "chrome.exe", "Chrome")
    }
    const HINT: Cfg = Cfg { meeting: Mode::Hint, audio: Mode::Hint };
    const AUTO: Cfg = Cfg { meeting: Mode::Auto, audio: Mode::Auto };
    const OFF: On = On { mic: false, sys: false };

    /// run polls 3 s apart
    fn run(e: &mut Engine, t0: Instant, polls: &[(u64, Vec<Det>, On)], cfg: &Cfg) -> Vec<Action> {
        let mut all = vec![];
        for (sec, d, on) in polls {
            all.extend(e.step(t0 + Duration::from_secs(*sec), d, *on, cfg));
        }
        all
    }
    fn shows(a: &[Action]) -> Vec<&HintView> {
        a.iter().filter_map(|x| if let Action::Show(h) = x { Some(h) } else { None }).collect()
    }

    #[test]
    fn source_to_senses() {
        assert_eq!(Source::Meeting.senses(), &["sys", "mic"]);
        assert_eq!(Source::Audio.senses(), &["sys"]);
        assert!(Source::Camera.senses().is_empty() && Source::Mic.senses().is_empty());
        assert!(!Source::ALL.iter().any(|s| s.senses().contains(&"camera")));
    }

    #[test]
    fn debounce_then_hint() {
        let (mut e, t) = (Engine::default(), Instant::now());
        let a = e.step(t, &[teams()], OFF, &HINT);
        assert!(shows(&a).is_empty(), "one sighting is not enough");
        let a = e.step(t + POLL, &[teams()], OFF, &HINT);
        let h = shows(&a);
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].senses, vec!["sys", "mic"]);
        assert_eq!(h[0].text, "Teams call detected \u{2014} turn on System audio and Mic?");
        assert!(a.iter().any(|x| matches!(x, Action::Log { action: "shown", .. })));
    }

    #[test]
    fn hint_only_mentions_missing_senses_and_clears() {
        let (mut e, t) = (Engine::default(), Instant::now());
        let on = On { mic: true, sys: false };
        let a = run(&mut e, t, &[(0, vec![teams()], on), (3, vec![teams()], on)], &HINT);
        assert_eq!(shows(&a)[0].senses, vec!["sys"]);
        let a = e.step(t + Duration::from_secs(6), &[teams()], On { mic: true, sys: true }, &HINT);
        assert_eq!(a, vec![Action::ClearHint]);
    }

    #[test]
    fn audio_hint_and_meeting_suppresses_audio() {
        let (mut e, t) = (Engine::default(), Instant::now());
        let a = run(&mut e, t, &[(0, vec![video()], OFF), (3, vec![video()], OFF)], &HINT);
        assert_eq!(shows(&a)[0].text, "Chrome playing \u{2014} turn on System audio?");
        // a Teams call starts: hint switches to the meeting one, audio is not offered separately
        let a = run(&mut e, t, &[(6, vec![video(), teams()], OFF), (9, vec![video(), teams()], OFF)], &HINT);
        let h = shows(&a);
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].source, Source::Meeting);
    }

    #[test]
    fn mic_and_camera_are_notes_only() {
        let (mut e, t) = (Engine::default(), Instant::now());
        let d = vec![det(Source::Camera, "zoom.exe", "Zoom"), det(Source::Mic, "zoom.exe", "Zoom")];
        let a = run(&mut e, t, &[(0, d.clone(), OFF), (3, d, OFF)], &AUTO);
        assert!(shows(&a).is_empty());
        assert!(!a.iter().any(|x| matches!(x, Action::AutoOn(_))));
        assert_eq!(a.iter().filter(|x| matches!(x, Action::Log { action: "noted", .. })).count(), 2);
    }

    #[test]
    fn snooze_until_source_stops_and_restarts() {
        let (mut e, t) = (Engine::default(), Instant::now());
        run(&mut e, t, &[(0, vec![teams()], OFF), (3, vec![teams()], OFF)], &HINT);
        e.snooze(Source::Meeting);
        let a = run(&mut e, t, &[(6, vec![teams()], OFF), (9, vec![teams()], OFF)], &HINT);
        assert!(shows(&a).is_empty(), "snoozed");
        // source stops (two misses), then starts again
        run(&mut e, t, &[(12, vec![], OFF), (15, vec![], OFF)], &HINT);
        let a = run(&mut e, t, &[(18, vec![teams()], OFF), (21, vec![teams()], OFF)], &HINT);
        assert_eq!(shows(&a).len(), 1, "hint returns after the source restarts");
    }

    #[test]
    fn mode_off_is_silent() {
        let (mut e, t) = (Engine::default(), Instant::now());
        let cfg = Cfg { meeting: Mode::Off, audio: Mode::Off };
        let a = run(&mut e, t, &[(0, vec![teams(), video()], OFF), (3, vec![teams(), video()], OFF)], &cfg);
        assert!(shows(&a).is_empty() && !a.iter().any(|x| matches!(x, Action::AutoOn(_))));
    }

    #[test]
    fn auto_starts_missing_senses_and_stops_after_60s() {
        let (mut e, t) = (Engine::default(), Instant::now());
        let a = run(&mut e, t, &[(0, vec![teams()], OFF), (3, vec![teams()], OFF)], &AUTO);
        assert!(a.contains(&Action::AutoOn("sys")) && a.contains(&Action::AutoOn("mic")));
        assert!(shows(&a).is_empty(), "auto mode does not nag");
        let on = On { mic: true, sys: true };
        run(&mut e, t, &[(6, vec![teams()], on), (9, vec![teams()], on)], &AUTO);
        // call ends: two misses, then 60 s grace
        let a = run(&mut e, t, &[(12, vec![], on), (15, vec![], on), (60, vec![], on)], &AUTO);
        assert!(!a.iter().any(|x| matches!(x, Action::AutoOff(_))), "still inside the grace period");
        let a = e.step(t + Duration::from_secs(76), &[], on, &AUTO);
        assert!(a.contains(&Action::AutoOff("sys")) && a.contains(&Action::AutoOff("mic")), "{a:?}");
        assert!(e.owned().is_empty());
    }

    #[test]
    fn only_senses_we_started_are_stopped() {
        let (mut e, t) = (Engine::default(), Instant::now());
        // mic already on (user's own): auto-start only adds sys
        let mic_on = On { mic: true, sys: false };
        let a = run(&mut e, t, &[(0, vec![teams()], mic_on), (3, vec![teams()], mic_on)], &AUTO);
        assert!(a.contains(&Action::AutoOn("sys")) && !a.contains(&Action::AutoOn("mic")));
        let on = On { mic: true, sys: true };
        run(&mut e, t, &[(6, vec![teams()], on)], &AUTO);
        run(&mut e, t, &[(9, vec![], on), (12, vec![], on)], &AUTO);
        let a = e.step(t + Duration::from_secs(80), &[], on, &AUTO);
        assert_eq!(a.iter().filter(|x| matches!(x, Action::AutoOff(_))).count(), 1);
        assert!(a.contains(&Action::AutoOff("sys")));
    }

    #[test]
    fn restart_within_grace_keeps_senses_and_user_off_drops_ownership() {
        let (mut e, t) = (Engine::default(), Instant::now());
        run(&mut e, t, &[(0, vec![teams()], OFF), (3, vec![teams()], OFF)], &AUTO);
        let on = On { mic: true, sys: true };
        run(&mut e, t, &[(6, vec![], on), (9, vec![], on), (12, vec![teams()], on), (15, vec![teams()], on)], &AUTO);
        let a = e.step(t + Duration::from_secs(120), &[teams()], on, &AUTO);
        assert!(!a.iter().any(|x| matches!(x, Action::AutoOff(_))), "call is still going");
        // user turns the mic off by hand: no longer ours, never touched again
        let sys_only = On { mic: false, sys: true };
        e.step(t + Duration::from_secs(123), &[teams()], sys_only, &AUTO);
        assert_eq!(e.owned(), vec!["sys"]);
        run(&mut e, t, &[(126, vec![], sys_only), (129, vec![], sys_only)], &AUTO);
        let a = e.step(t + Duration::from_secs(200), &[], sys_only, &AUTO);
        assert_eq!(a.iter().filter(|x| matches!(x, Action::AutoOff(_))).count(), 1);
        assert!(!a.contains(&Action::AutoOff("mic")));
    }

    #[test]
    fn failed_autostart_is_not_owned() {
        let (mut e, t) = (Engine::default(), Instant::now());
        run(&mut e, t, &[(0, vec![teams()], OFF), (3, vec![teams()], OFF)], &AUTO);
        e.failed("mic");
        assert_eq!(e.owned(), vec!["sys"]);
    }

    #[test]
    fn consent_keys_and_titles() {
        assert_eq!(os::app_from_consent_key("C:#Program Files#Zoom#bin#Zoom.exe"), "zoom.exe");
        assert_eq!(os::app_from_consent_key("MSTeams_8wekyb3d8bbwe"), "msteams");
        assert!(os::is_meet_title("meet - abc-defg-hij - google chrome"));
        assert!(!os::is_meet_title("meet - google search"));
        assert!(!os::is_meet_title("my notes"));
        assert!(os::is_browser("msedge.exe") && !os::is_browser("notepad.exe"));
    }
}
