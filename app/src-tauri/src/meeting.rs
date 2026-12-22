//! Meeting speaker labels for Teams (new client, WebView2), read from what the meeting window shows.
//!
//! Nothing here loads until the system-audio sense is on AND a `TeamsWebView` window exists; UI Automation is only
//! created once such a window is found, and dropped again when it goes away. Cues (live-caption speaker, speaking
//! indicator on a tile, "X is presenting") are kept in a small in-memory timeline, matched against "Them" speech
//! segments by time, and cleared when the meeting or the sense ends. No identities are stored, no audio is analysed
//! per person. Chat/message elements are deny-listed: their names are never read, logged or kept.
//!
//! Everything Monday's live test may need to change is in `PAT` below (role + id/class/name substring patterns).
use parking_lot::Mutex;
use serde_json::json;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};

// ------------------------------------------------------------------ pattern table (edit here after a live test)

pub struct Patterns {
    /// elements whose id/class matches are skipped entirely (subtree included); their names are never read
    pub deny: &'static [&'static str],
    /// Button name/id that means "a call is running" (lowercase substrings)
    pub leave_btn: &'static [&'static str],
    /// ...unless the name also contains one of these (e.g. "Leave team")
    pub leave_btn_not: &'static [&'static str],
    /// window title hints (lowercase) that count as a meeting on their own
    pub title: &'static [&'static str],
    /// id/class substrings of the live-captions container
    pub caption: &'static [&'static str],
    /// id/class substrings of a participant tile (stage/gallery)
    pub tile: &'static [&'static str],
    /// id/class substrings of the roster (People panel) list; ListItems below it are participants
    pub roster: &'static [&'static str],
    /// tile name/status substrings that mean "this person is speaking"
    pub speaking: &'static [&'static str],
    pub not_speaking: &'static [&'static str],
    /// name substring giving "<who> is presenting"
    pub presenting: &'static [&'static str],
    /// id/class substrings worth logging as hints for Monday (diagnostics only)
    pub hint: &'static [&'static str],
}

pub const PAT: Patterns = Patterns {
    deny: &["chat", "message", "reply", "compose", "ckeditor", "conversation", "post-", "author-", "mail", "channel-pane"],
    leave_btn: &["leave", "hang up", "hangup", "end call", "end meeting"],
    leave_btn_not: &["team", "channel", "group", "chat"],
    title: &["meeting with", "call with", "meeting |"],
    caption: &["caption"],
    tile: &["video-tile", "participant-tile", "participant-card", "tile", "stage-participant"],
    roster: &["roster", "participants-list", "participant-list"],
    speaking: &["is speaking", "speaking"],
    not_speaking: &["not speaking", "stopped speaking", "no one is speaking"],
    presenting: &[" is presenting", " presenting"],
    hint: &["caption", "tile", "roster", "participant", "speaker", "speaking", "presenter", "presenting", "stage", "spotlight", "raise", "mute"],
};

// UIA control type ids
const CT_BUTTON: i32 = 50000;
const CT_IMAGE: i32 = 50006;
const CT_LISTITEM: i32 = 50007;
const CT_TEXT: i32 = 50020;
const CT_CUSTOM: i32 = 50025;
const CT_GROUP: i32 = 50026;
const CT_PANE: i32 = 50033;

// ------------------------------------------------------------------ element tree + analysis (pure, unit-tested)

#[derive(Clone, Default, Debug)]
pub struct Node {
    pub role: i32,
    pub id: String,
    pub class: String,
    pub name: String,
    pub status: String,
    pub denied: bool,
    pub kids: Vec<Node>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Tile {
    pub key: String,
    pub name: String,
    pub speaking: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Hint {
    pub role: i32,
    pub idpat: String,
    pub name: String,
}

#[derive(Debug, Default)]
pub struct Snapshot {
    pub in_meeting: bool,
    /// (speaker, text) per visible caption item, oldest first
    pub captions: Vec<(Option<String>, String)>,
    pub tiles: Vec<Tile>,
    pub presenter: Option<String>,
    pub hints: Vec<Hint>,
    pub nodes: usize,
}

fn has_any(hay: &str, pats: &[&str]) -> bool {
    let h = hay.to_lowercase();
    pats.iter().any(|p| h.contains(p))
}

pub fn trunc(s: &str, n: usize) -> String {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() > n { format!("{}...", s.chars().take(n).collect::<String>()) } else { s }
}

/// "Alice Smith, Muted" / "Alice Smith (Guest) is speaking" -> "Alice Smith" (max 40 chars)
pub fn clean_name(s: &str) -> String {
    let mut s = s.trim().to_string();
    for sep in [",", "\n", " is speaking", " is presenting", " (", " - ", " | "] {
        if let Some(i) = s.find(sep) {
            s.truncate(i);
        }
    }
    trunc(s.trim(), 40)
}

fn id_pattern(id: &str) -> String {
    let mut out = String::new();
    let mut digits = 0;
    for c in id.chars() {
        if c.is_ascii_digit() {
            digits += 1;
            if digits == 4 {
                out.push_str("<n>");
            } else if digits > 4 {
                continue;
            } else {
                out.push(c);
            }
        } else {
            digits = 0;
            out.push(c);
        }
    }
    // collapse guids / long hex-ish tokens
    let parts: Vec<String> = out
        .split(|c| c == '-' || c == '_' || c == ':')
        .map(|p| if p.len() >= 12 && p.chars().all(|c| c.is_ascii_alphanumeric()) { "<long>".to_string() } else { p.to_string() })
        .collect();
    trunc(&parts.join("-"), 48)
}

fn collect_texts(n: &Node, out: &mut Vec<String>) {
    if n.denied {
        return;
    }
    if n.role == CT_TEXT && !n.name.trim().is_empty() {
        out.push(n.name.trim().to_string());
    }
    for k in &n.kids {
        collect_texts(k, out);
    }
}

/// Caption items: descend single-child wrappers until the list branches; each branch is one caption entry.
fn caption_items(c: &Node) -> Vec<&Node> {
    let mut cur = c;
    while cur.kids.len() == 1 {
        cur = &cur.kids[0];
    }
    if cur.kids.len() > 1 { cur.kids.iter().collect() } else { vec![cur] }
}

fn parse_caption(item: &Node) -> Option<(Option<String>, String)> {
    let mut t = vec![];
    collect_texts(item, &mut t);
    if t.is_empty() && !item.name.trim().is_empty() {
        t.push(item.name.trim().to_string());
    }
    match t.len() {
        0 => None,
        1 => Some((None, t.remove(0))),
        _ => {
            let speaker = t.remove(0);
            if speaker.chars().count() <= 40 { Some((Some(clean_name(&speaker)), t.join(" "))) } else { Some((None, format!("{speaker} {}", t.join(" ")))) }
        }
    }
}

pub fn analyze(root: &Node, pat: &Patterns) -> Snapshot {
    let mut s = Snapshot::default();
    walk(root, pat, false, &mut s);
    s.hints.truncate(80);
    s
}

fn walk(n: &Node, pat: &Patterns, in_roster: bool, s: &mut Snapshot) {
    s.nodes += 1;
    if n.denied {
        return;
    }
    let idc = format!("{} {}", n.id, n.class);
    let name_l = n.name.to_lowercase();
    // meeting control
    if n.role == CT_BUTTON
        && (has_any(&n.id, pat.leave_btn) || pat.leave_btn.iter().any(|p| name_l.starts_with(p)))
        && !pat.leave_btn_not.iter().any(|p| name_l.contains(p))
    {
        s.in_meeting = true;
    }
    if has_any(&idc, pat.hint) && s.hints.len() < 200 {
        s.hints.push(Hint { role: n.role, idpat: id_pattern(&n.id), name: trunc(&n.name, 40) });
    }
    // live captions
    if has_any(&idc, pat.caption) && n.role != CT_BUTTON {
        for it in caption_items(n) {
            if let Some(c) = parse_caption(it) {
                s.captions.push(c);
            }
        }
        return;
    }
    // presenting
    if !n.name.is_empty() && n.name.len() < 120 && matches!(n.role, CT_TEXT | CT_GROUP | CT_PANE | CT_CUSTOM) {
        for p in pat.presenting {
            if let Some(i) = name_l.find(p) {
                let who = clean_name(&n.name[..i.min(n.name.len())]);
                if !who.is_empty() && !who.to_lowercase().starts_with("you") && s.presenter.is_none() {
                    s.presenter = Some(who);
                }
                break;
            }
        }
    }
    let roster_here = in_roster || has_any(&idc, pat.roster);
    let is_tile = matches!(n.role, CT_GROUP | CT_LISTITEM | CT_CUSTOM | CT_PANE | CT_IMAGE) && has_any(&idc, pat.tile);
    let is_roster_item = roster_here && n.role == CT_LISTITEM;
    if (is_tile || is_roster_item) && !n.name.trim().is_empty() && n.name.len() < 160 {
        let st = format!("{} {}", n.name, n.status);
        let speaking = has_any(&st, pat.speaking) && !has_any(&st, pat.not_speaking);
        let key = if n.id.is_empty() { clean_name(&n.name) } else { n.id.clone() };
        s.tiles.push(Tile { key, name: clean_name(&n.name), speaking });
    }
    for k in &n.kids {
        walk(k, pat, roster_here, s);
    }
}

// ------------------------------------------------------------------ cue timeline + attribution (pure, unit-tested)

#[derive(Debug, Clone)]
pub struct Obs {
    pub at: Instant,
    /// (stable key, name; empty when unknown) for everyone shown as speaking right now
    pub speaking: Vec<(String, String)>,
    /// speaker of a caption that appeared/grew since the previous poll
    pub caption: Option<String>,
}

#[derive(Default)]
pub struct Timeline {
    obs: VecDeque<Obs>,
    persons: HashMap<String, usize>,
}

const CAPTION_LAG_BEFORE: f32 = 0.5;
const CAPTION_LAG_AFTER: f32 = 3.0;
const SPEAK_PAD_BEFORE: f32 = 0.3;
const SPEAK_PAD_AFTER: f32 = 0.5;

impl Timeline {
    pub fn push(&mut self, o: Obs) {
        self.obs.push_back(o);
        while self.obs.len() > 2000 || self.obs.front().map_or(false, |f| f.at.elapsed() > Duration::from_secs(600)) {
            self.obs.pop_front();
        }
    }
    pub fn clear(&mut self) {
        self.obs.clear();
        self.persons.clear();
    }
    fn person(&mut self, key: &str) -> String {
        let n = self.persons.len() + 1;
        format!("Person {}", *self.persons.entry(key.to_string()).or_insert(n))
    }
    fn secs(a: Instant, b: Instant) -> f32 {
        if b >= a { b.duration_since(a).as_secs_f32() } else { -a.duration_since(b).as_secs_f32() }
    }
    /// Speaker for a speech segment [start, end]: caption name > speaking-indicator name > "Person N" > None.
    pub fn label(&mut self, start: Instant, end: Instant) -> Option<String> {
        let mut cap: Vec<(String, u32)> = vec![];
        let mut spk: Vec<(String, u32)> = vec![];
        fn bump(v: &mut Vec<(String, u32)>, k: String) {
            match v.iter_mut().find(|(n, _)| *n == k) {
                Some(e) => e.1 += 1,
                None => v.push((k, 1)),
            }
        }
        let obs: Vec<Obs> = self.obs.iter().cloned().collect();
        for o in &obs {
            let from_start = Self::secs(start, o.at);
            let from_end = Self::secs(end, o.at);
            if let Some(c) = &o.caption {
                if from_start >= -CAPTION_LAG_BEFORE && from_end <= CAPTION_LAG_AFTER {
                    bump(&mut cap, c.clone());
                }
            }
            if from_start >= -SPEAK_PAD_BEFORE && from_end <= SPEAK_PAD_AFTER {
                for (key, name) in &o.speaking {
                    let l = if name.is_empty() { self.person(key) } else { name.clone() };
                    bump(&mut spk, l);
                }
            }
        }
        let best = |v: &Vec<(String, u32)>| v.iter().fold(None::<&(String, u32)>, |b, e| if b.map_or(true, |b| e.1 > b.1) { Some(e) } else { b }).map(|e| e.0.clone());
        best(&cap).or_else(|| best(&spk))
    }
    /// Who looks active right now (last 3 s): caption speaker first, else a named speaking tile.
    pub fn current(&self) -> Option<String> {
        for o in self.obs.iter().rev() {
            if o.at.elapsed() > Duration::from_secs(3) {
                break;
            }
            if let Some(c) = &o.caption {
                return Some(c.clone());
            }
            if let Some((_, n)) = o.speaking.iter().find(|(_, n)| !n.is_empty()) {
                return Some(n.clone());
            }
        }
        None
    }
}

// ------------------------------------------------------------------ settings (own small file, no dependency on the panel settings)

#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Cfg {
    /// "auto" (only when UIA shows no speaking cue) | "on" | "off"
    pub glow: String,
    /// write the diagnostics cue log (also enabled by env ADSUM_MEETING_LOG=1)
    pub log: bool,
}
impl Default for Cfg {
    fn default() -> Self {
        Self { glow: "auto".into(), log: false }
    }
}
fn cfg_path() -> Option<std::path::PathBuf> {
    crate::tiering::Settings::path().and_then(|p| p.parent().map(|d| d.join("meeting.json")))
}
fn load_cfg() -> Cfg {
    let mut c: Cfg = cfg_path().and_then(|p| std::fs::read_to_string(p).ok()).and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    if let Ok(g) = std::env::var("ADSUM_MEETING_GLOW") {
        if matches!(g.as_str(), "auto" | "on" | "off") {
            c.glow = g;
        }
    }
    if std::env::var("ADSUM_MEETING_LOG").map_or(false, |v| v == "1") {
        c.log = true;
    }
    c
}

// ------------------------------------------------------------------ shared state + public API

struct Shared {
    tl: Timeline,
    cfg: Cfg,
    active: bool,
    presenter: Option<String>,
    speaking: Option<String>,
    emitted: (Option<String>, Option<String>, bool),
    glow_running: bool,
    app: Option<AppHandle>,
    log: Option<std::fs::File>,
}

fn sh() -> &'static Mutex<Shared> {
    static S: OnceLock<Mutex<Shared>> = OnceLock::new();
    S.get_or_init(|| {
        Mutex::new(Shared {
            tl: Timeline::default(),
            cfg: Cfg::default(),
            active: false,
            presenter: None,
            speaking: None,
            emitted: (None, None, false),
            glow_running: false,
            app: None,
            log: None,
        })
    })
}

static RUNNING: AtomicBool = AtomicBool::new(false);
static GEN: AtomicU64 = AtomicU64::new(0);
static ACTIVE_HWND: AtomicIsize = AtomicIsize::new(0);
static GLOW_WANTED: AtomicBool = AtomicBool::new(false);

fn alive(gen: u64) -> bool {
    RUNNING.load(Ordering::Relaxed) && GEN.load(Ordering::Relaxed) == gen
}

/// Meeting diagnostics go through diag (callers already truncate and never pass chat text). Messages that carry
/// people's names, captions or window titles are content: they are written only with "Include content" on;
/// the metadata log gets just the kind and the message length.
fn log(kind: &str, msg: &str) {
    let has_names = kind.starts_with("cue:") || matches!(kind, "hint" | "hint-gone" | "glow" | "window");
    if has_names {
        crate::diag::event("meeting", json!({"k": kind, "len": msg.chars().count()}));
        crate::diag::content("meeting", json!({"k": kind, "msg": msg}));
    } else if kind == "poll" {
        crate::diag::event_throttled("meeting", json!({"k": kind, "msg": msg}), 10_000);
    } else {
        crate::diag::event("meeting", json!({"k": kind, "msg": msg}));
    }
}

/// Start watching (call when the system-audio sense turns on). Cheap: one idle thread until a Teams window exists.
pub fn start(app: &AppHandle) {
    if RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    let gen = GEN.fetch_add(1, Ordering::SeqCst) + 1;
    {
        let mut g = sh().lock();
        g.cfg = load_cfg();
        g.app = Some(app.clone());
        g.tl.clear();
        g.log = None;
    }
    log("start", "meeting watcher on (waiting for a TeamsWebView window)");
    let _ = std::thread::Builder::new().name("meeting".into()).spawn(move || worker(gen));
}

/// Stop and forget everything (system audio off, pause, or app exit).
pub fn stop() {
    if !RUNNING.swap(false, Ordering::SeqCst) {
        return;
    }
    log("stop", "meeting watcher off");
    GLOW_WANTED.store(false, Ordering::Relaxed);
    let mut g = sh().lock();
    g.tl.clear();
    g.active = false;
    g.presenter = None;
    g.speaking = None;
    g.log = None;
    let app = g.app.take();
    drop(g);
    if let Some(a) = app {
        let _ = a.emit("speaking", json!({"name": null, "presenter": null, "active": false}));
    }
}

pub fn is_active() -> bool {
    RUNNING.load(Ordering::Relaxed) && sh().lock().active
}

/// Speaker label for a "Them" segment, or None (plain "Them"). When a meeting is active this waits until captions had
/// time to arrive (segment end + ~2.5 s); absolute deadline, so a backlog never accumulates.
pub fn label_for(start: Instant, end: Instant) -> Option<String> {
    if !is_active() {
        return None;
    }
    let due = end + Duration::from_millis(2500);
    let now = Instant::now();
    if due > now {
        std::thread::sleep(due - now);
    }
    sh().lock().tl.label(start, end)
}

pub fn status() -> serde_json::Value {
    let g = sh().lock();
    json!({"active": RUNNING.load(Ordering::Relaxed) && g.active, "speaking": g.speaking, "presenter": g.presenter, "glow": g.glow_running, "cfg": g.cfg})
}

pub fn set_cfg(key: &str, v: &serde_json::Value) -> Result<(), String> {
    let mut g = sh().lock();
    match key {
        "glow" => {
            let s = v.as_str().unwrap_or("");
            if !matches!(s, "auto" | "on" | "off") {
                return Err("glow must be auto|on|off".into());
            }
            g.cfg.glow = s.into();
        }
        "log" => g.cfg.log = v.as_bool().ok_or("log must be a bool")?,
        _ => return Err(format!("unknown meeting setting {key}")),
    }
    if let Some(p) = cfg_path() {
        let _ = std::fs::write(p, serde_json::to_string(&g.cfg).unwrap_or_default());
    }
    Ok(())
}

#[tauri::command]
pub fn set_meeting_setting(key: String, value: serde_json::Value) -> Result<(), String> {
    set_cfg(&key, &value)
}

/// Emit "speaking" to the panel when it changes.
fn notify() {
    let mut g = sh().lock();
    let cur = g.tl.current();
    g.speaking = cur.clone();
    let now = (cur.clone(), g.presenter.clone(), g.active);
    if now != g.emitted {
        g.emitted = now.clone();
        if let Some(a) = g.app.clone() {
            drop(g);
            let _ = a.emit("speaking", json!({"name": now.0, "presenter": now.1, "active": now.2}));
        }
    }
}

fn end_meeting() {
    let was = {
        let mut g = sh().lock();
        let was = g.active;
        g.active = false;
        g.presenter = None;
        g.tl.clear();
        was
    };
    GLOW_WANTED.store(false, Ordering::Relaxed);
    ACTIVE_HWND.store(0, Ordering::Relaxed);
    if was {
        log("meeting", "ended; cues cleared");
    }
    notify();
}

// ------------------------------------------------------------------ worker: windows + UI Automation

use windows::core::BSTR;
use windows::Win32::Foundation::{BOOL, HWND, LPARAM};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::core::VARIANT;
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetClassNameW, GetWindowTextW, IsWindowVisible};

struct Win {
    hwnd: isize,
    title: String,
}

unsafe extern "system" fn enum_cb(h: HWND, l: LPARAM) -> BOOL {
    let v = &mut *(l.0 as *mut Vec<Win>);
    let mut cls = [0u16; 64];
    let n = GetClassNameW(h, &mut cls);
    if n > 0 && String::from_utf16_lossy(&cls[..n as usize]) == "TeamsWebView" && IsWindowVisible(h).as_bool() {
        let mut t = [0u16; 256];
        let m = GetWindowTextW(h, &mut t);
        v.push(Win { hwnd: h.0 as isize, title: String::from_utf16_lossy(&t[..m.max(0) as usize]) });
    }
    BOOL(1)
}

fn teams_windows() -> Vec<Win> {
    let mut v: Vec<Win> = vec![];
    unsafe {
        let _ = EnumWindows(Some(enum_cb), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

struct Uia {
    auto: IUIAutomation,
    cr_tree: IUIAutomationCacheRequest,
    cr_btn: IUIAutomationCacheRequest,
    btn_cond: IUIAutomationCondition,
}

fn s(b: windows::core::Result<BSTR>) -> String {
    b.map(|b| b.to_string()).unwrap_or_default()
}

impl Uia {
    unsafe fn new() -> windows::core::Result<Self> {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let auto: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
        let cr_tree = auto.CreateCacheRequest()?;
        for p in [UIA_NamePropertyId, UIA_AutomationIdPropertyId, UIA_ClassNamePropertyId, UIA_ControlTypePropertyId, UIA_ItemStatusPropertyId] {
            cr_tree.AddProperty(p)?;
        }
        cr_tree.SetTreeScope(TreeScope_Subtree)?;
        cr_tree.SetAutomationElementMode(AutomationElementMode_None)?;
        cr_tree.SetTreeFilter(&auto.ControlViewCondition()?)?;
        let cr_btn = auto.CreateCacheRequest()?;
        cr_btn.AddProperty(UIA_NamePropertyId)?;
        cr_btn.AddProperty(UIA_AutomationIdPropertyId)?;
        cr_btn.SetAutomationElementMode(AutomationElementMode_None)?;
        let btn_cond = auto.CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(CT_BUTTON))?;
        Ok(Self { auto, cr_tree, cr_btn, btn_cond })
    }

    /// Cheap meeting check: one cached query for buttons only. Returns (leave button found, button count).
    unsafe fn detect(&self, hwnd: isize) -> windows::core::Result<(bool, usize)> {
        let root = self.auto.ElementFromHandle(HWND(hwnd as *mut _))?;
        let arr = root.FindAllBuildCache(TreeScope_Descendants, &self.btn_cond, &self.cr_btn)?;
        let n = arr.Length()?;
        let mut found = false;
        for i in 0..n {
            let e = arr.GetElement(i)?;
            let id = s(e.CachedAutomationId());
            if has_any(&id, PAT.deny) && !has_any(&id, PAT.leave_btn) {
                continue;
            }
            let name = s(e.CachedName()).to_lowercase();
            if (has_any(&id, PAT.leave_btn) || PAT.leave_btn.iter().any(|p| name.starts_with(p))) && !PAT.leave_btn_not.iter().any(|p| name.contains(p)) {
                found = true;
                break;
            }
        }
        Ok((found, n as usize))
    }

    /// Cached subtree -> Node tree. Deny-listed elements (chat, messages) are not read at all.
    unsafe fn tree(&self, hwnd: isize) -> windows::core::Result<Node> {
        let root = self.auto.ElementFromHandle(HWND(hwnd as *mut _))?.BuildUpdatedCache(&self.cr_tree)?;
        let mut budget = 8000usize;
        Ok(build(&root, 0, &mut budget))
    }
}

unsafe fn build(e: &IUIAutomationElement, depth: usize, budget: &mut usize) -> Node {
    *budget = budget.saturating_sub(1);
    let role = e.CachedControlType().map(|c| c.0).unwrap_or(0);
    let id = s(e.CachedAutomationId());
    let class = s(e.CachedClassName());
    let mut n = Node { role, id, class, ..Default::default() };
    if has_any(&format!("{} {}", n.id, n.class), PAT.deny) {
        n.denied = true;
        return n;
    }
    n.name = s(e.CachedName());
    n.status = s(e.CachedItemStatus());
    if depth < 40 && *budget > 0 {
        if let Ok(arr) = e.GetCachedChildren() {
            for i in 0..arr.Length().unwrap_or(0) {
                if let Ok(c) = arr.GetElement(i) {
                    if *budget == 0 {
                        break;
                    }
                    n.kids.push(build(&c, depth + 1, budget));
                }
            }
        }
    }
    n
}

fn sleep_while(gen: u64, d: Duration) {
    let end = Instant::now() + d;
    while alive(gen) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(100).min(end.saturating_duration_since(Instant::now())));
    }
}

fn worker(gen: u64) {
    let mut uia: Option<Uia> = None;
    let mut woken: HashSet<isize> = HashSet::new();
    let mut misses = 0u32;
    let mut active_since: Option<Instant> = None;
    let mut prev_hints: HashMap<String, String> = HashMap::new();
    let mut prev_cap: Option<(Option<String>, String)> = None;
    let mut prev_presenter: Option<String> = None;
    let mut uia_speaking_seen = false;
    let mut caption_seen = false;
    let mut logged_windows: HashSet<isize> = HashSet::new();

    while alive(gen) {
        let wins = teams_windows();
        if wins.is_empty() {
            if uia.take().is_some() {
                log("window", "no TeamsWebView window: UI Automation released");
            }
            woken.clear();
            logged_windows.clear();
            if active_since.take().is_some() {
                end_meeting();
            }
            sleep_while(gen, Duration::from_secs(3));
            continue;
        }
        if uia.is_none() {
            match unsafe { Uia::new() } {
                Ok(u) => uia = Some(u),
                Err(e) => {
                    log("error", &format!("UIA init failed: {e}"));
                    sleep_while(gen, Duration::from_secs(10));
                    continue;
                }
            }
        }
        let u = uia.as_ref().unwrap();
        // prefer the window that was active, else look at each
        let mut pick: Option<(isize, bool)> = None;
        for w in &wins {
            if logged_windows.insert(w.hwnd) {
                log("window", &format!("TeamsWebView found, title='{}'", trunc(&w.title, 40)));
            }
            if !woken.contains(&w.hwnd) {
                // the web tree is cold on the first query (~33 nodes): touch it, look again after a pause
                let _ = unsafe { u.detect(w.hwnd) };
                woken.insert(w.hwnd);
                sleep_while(gen, Duration::from_millis(2000));
                continue;
            }
            let t = Instant::now();
            let (btn, nbtn) = unsafe { u.detect(w.hwnd) }.unwrap_or((false, 0));
            let title_hint = has_any(&w.title, PAT.title);
            if btn || title_hint {
                pick = Some((w.hwnd, btn));
                log("detect", &format!("candidate window: leave-button={btn} title-hint={title_hint} buttons={nbtn} in {} ms", t.elapsed().as_millis()));
                break;
            }
        }
        let Some((hwnd, btn)) = pick else {
            misses += 1;
            if misses >= 2 && active_since.take().is_some() {
                end_meeting();
            }
            sleep_while(gen, Duration::from_secs(4));
            continue;
        };
        misses = 0;
        if active_since.is_none() {
            active_since = Some(Instant::now());
            ACTIVE_HWND.store(hwnd, Ordering::Relaxed);
            sh().lock().active = true;
            log("meeting", &format!("active (leave-button={btn})"));
            notify();
        }
        // read the window
        let t = Instant::now();
        let node = match unsafe { u.tree(hwnd) } {
            Ok(n) => n,
            Err(e) => {
                log("error", &format!("tree read failed: {e}"));
                sleep_while(gen, Duration::from_secs(2));
                continue;
            }
        };
        let snap = analyze(&node, &PAT);
        let read_ms = t.elapsed().as_millis();
        drop(node);

        // diagnostics: hint elements appearing / changing / disappearing
        let mut cur_hints: HashMap<String, String> = HashMap::new();
        for h in &snap.hints {
            let k = format!("role={} id={}", h.role, h.idpat);
            let e = cur_hints.entry(k).or_default();
            if !e.is_empty() {
                e.push_str(" | ");
            }
            e.push_str(&format!("'{}'", h.name));
        }
        for (k, v) in &cur_hints {
            if prev_hints.get(k) != Some(v) {
                log("hint", &format!("{k} name={}", trunc(v, 120)));
            }
        }
        for k in prev_hints.keys() {
            if !cur_hints.contains_key(k) {
                log("hint-gone", k);
            }
        }
        prev_hints = cur_hints;

        // caption cue: the newest caption entry changed or grew -> its speaker is talking now
        let last = snap.captions.last().cloned();
        let mut cap_speaker = None;
        if let Some((spk, txt)) = &last {
            if prev_cap.as_ref() != last.as_ref() {
                caption_seen = true;
                cap_speaker = spk.clone();
                log("cue:caption", &format!("speaker='{}' text='{}'", spk.clone().unwrap_or_default(), trunc(txt, 60)));
            }
        }
        prev_cap = last;
        let speaking: Vec<(String, String)> = snap.tiles.iter().filter(|t| t.speaking).map(|t| (t.key.clone(), t.name.clone())).collect();
        for (k, n) in &speaking {
            log("cue:speaking", &format!("tile={} name='{}'", id_pattern(k), trunc(n, 40)));
        }
        if !speaking.is_empty() {
            uia_speaking_seen = true;
        }
        if snap.presenter != prev_presenter {
            log("cue:presenting", &format!("name='{}'", snap.presenter.clone().unwrap_or_default()));
            prev_presenter = snap.presenter.clone();
        }
        log("poll", &format!("{read_ms} ms nodes={} tiles={} captions={} in_meeting={}", snap.nodes, snap.tiles.len(), snap.captions.len(), snap.in_meeting));
        {
            let mut g = sh().lock();
            g.presenter = snap.presenter.clone();
            if !speaking.is_empty() || cap_speaker.is_some() {
                g.tl.push(Obs { at: Instant::now(), speaking, caption: cap_speaker });
            }
        }
        // glow fallback decision
        let glow_cfg = sh().lock().cfg.glow.clone();
        let since = active_since.map_or(0, |t| t.elapsed().as_secs());
        let want = match glow_cfg.as_str() {
            "on" => true,
            "off" => false,
            _ => since >= 15 && !uia_speaking_seen && !caption_seen,
        };
        if want != GLOW_WANTED.swap(want, Ordering::Relaxed) {
            log("glow", &format!("fallback {}", if want { "enabled" } else { "disabled" }));
        }
        if want {
            ensure_glow(gen);
        }
        notify();
        // adaptive pace: never spend more than ~a third of the time reading
        sleep_while(gen, Duration::from_millis((read_ms as u64 * 2).clamp(1000, 3000)));
    }
}

// ------------------------------------------------------------------ speaking-glow fallback (screen capture, in memory)

const GLOW_PALETTE: &[(u8, u8, u8)] = &[(0x7B, 0x83, 0xEB), (0x5B, 0x5F, 0xC7), (0x62, 0x64, 0xA7), (0x8B, 0x8C, 0xC7)];
const GLOW_TOL: i32 = 28;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

fn is_glow(p: &[u8]) -> bool {
    GLOW_PALETTE.iter().any(|(r, g, b)| (p[0] as i32 - *r as i32).abs() <= GLOW_TOL && (p[1] as i32 - *g as i32).abs() <= GLOW_TOL && (p[2] as i32 - *b as i32).abs() <= GLOW_TOL)
}

/// Find hollow rectangles drawn in the highlight colour (the active speaker's tile border), in image pixels.
/// Works on a max-pooled mask so a 2-3 px border survives downscaling.
pub fn detect_highlights(img: &image::RgbaImage) -> Vec<Rect> {
    let (w, h) = img.dimensions();
    let k = ((w + 959) / 960).max(1);
    let (gw, gh) = ((w / k) as usize, (h / k) as usize);
    if gw < 20 || gh < 20 {
        return vec![];
    }
    let mut mask = vec![false; gw * gh];
    let raw = img.as_raw();
    for gy in 0..gh {
        for gx in 0..gw {
            'blk: for dy in 0..k as usize {
                for dx in 0..k as usize {
                    let (x, y) = (gx * k as usize + dx, gy * k as usize + dy);
                    let i = (y * w as usize + x) * 4;
                    if is_glow(&raw[i..i + 3]) {
                        mask[gy * gw + gx] = true;
                        break 'blk;
                    }
                }
            }
        }
    }
    let mut seen = vec![false; gw * gh];
    let mut out = vec![];
    for sy in 0..gh {
        for sx in 0..gw {
            if !mask[sy * gw + sx] || seen[sy * gw + sx] {
                continue;
            }
            let (mut x0, mut y0, mut x1, mut y1, mut cnt) = (sx, sy, sx, sy, 0usize);
            let mut st = vec![(sx, sy)];
            seen[sy * gw + sx] = true;
            while let Some((x, y)) = st.pop() {
                cnt += 1;
                x0 = x0.min(x);
                x1 = x1.max(x);
                y0 = y0.min(y);
                y1 = y1.max(y);
                for (dx, dy) in [(-1i32, -1i32), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1)] {
                    let (nx, ny) = (x as i32 + dx, y as i32 + dy);
                    if nx < 0 || ny < 0 || nx >= gw as i32 || ny >= gh as i32 {
                        continue;
                    }
                    let i = ny as usize * gw + nx as usize;
                    if mask[i] && !seen[i] {
                        seen[i] = true;
                        st.push((nx as usize, ny as usize));
                    }
                }
            }
            let (bw, bh) = (x1 - x0 + 1, y1 - y0 + 1);
            let perim = 2 * (bw + bh);
            // hollow frame: big enough, mostly its own outline, not a filled blob
            if bw >= 40 && bh >= 30 && cnt * 10 >= perim * 6 && cnt * 100 <= bw * bh * 35 {
                out.push(Rect { x: x0 as u32 * k, y: y0 as u32 * k, w: bw as u32 * k, h: bh as u32 * k });
            }
        }
    }
    out.sort_by_key(|r| std::cmp::Reverse(r.w * r.h));
    out.truncate(3);
    out
}

fn ensure_glow(gen: u64) {
    {
        let mut g = sh().lock();
        if g.glow_running {
            return;
        }
        g.glow_running = true;
    }
    let _ = std::thread::Builder::new().name("meeting-glow".into()).spawn(move || {
        let mut names: HashMap<String, String> = HashMap::new();
        let mut gate: Option<(Instant, bool)> = None;
        while alive(gen) {
            if !GLOW_WANTED.load(Ordering::Relaxed) {
                break;
            }
            let hwnd = ACTIVE_HWND.load(Ordering::Relaxed);
            if hwnd != 0 && glow_allowed(hwnd, &mut gate) {
                if let Some(img) = capture_hwnd(hwnd) {
                    let rects = detect_highlights(&img);
                    let mut spk = vec![];
                    for r in rects {
                        let key = format!("glow{}:{}", r.x / 60, r.y / 60);
                        if names.len() > 32 {
                            names.clear();
                        }
                        let name = names
                            .entry(key.clone())
                            .or_insert_with(|| {
                                let crop = image::imageops::crop_imm(&img, r.x, r.y + r.h * 78 / 100, r.w, r.h * 22 / 100).to_image();
                                let t = crate::vision::ocr(&crop).unwrap_or_default();
                                let n = clean_name(t.lines().map(|l| l.trim()).find(|l| l.chars().count() >= 2).unwrap_or(""));
                                log("glow", &format!("tile {key} ocr name='{}'", n));
                                n
                            })
                            .clone();
                        spk.push((key, name));
                    }
                    if !spk.is_empty() {
                        log("cue:speaking", &format!("glow tiles={} first='{}'", spk.len(), trunc(&spk[0].1, 40)));
                        sh().lock().tl.push(Obs { at: Instant::now(), speaking: spk, caption: None });
                        notify();
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        sh().lock().glow_running = false;
    });
}

/// Block-list check for the glow fallback capture (re-evaluated every 5 s: settings are read from disk).
fn glow_allowed(hwnd: isize, gate: &mut Option<(Instant, bool)>) -> bool {
    if let Some((at, ok)) = gate {
        if at.elapsed() < Duration::from_secs(5) {
            return *ok;
        }
    }
    let list = crate::tiering::Settings::load().block_list;
    let ok = match xcap::Window::all().ok().and_then(|ws| ws.into_iter().find(|w| w.id() as isize == hwnd)) {
        Some(w) => !crate::guard::is_blocked(&list, w.app_name(), w.title()),
        None => false,
    };
    if !ok {
        crate::diag::event("blocked", serde_json::json!({"app_class": crate::screentext::class_of(hwnd), "where": "glow"}));
    }
    *gate = Some((Instant::now(), ok));
    ok
}

/// In-memory capture of one window (matched by its HWND), no files.
fn capture_hwnd(hwnd: isize) -> Option<image::RgbaImage> {
    let w = xcap::Window::all().ok()?.into_iter().find(|w| w.id() as isize == hwnd && !w.is_minimized())?;
    w.capture_image().ok()
}

// ------------------------------------------------------------------ tests

#[cfg(test)]
mod tests {
    use super::*;

    fn n(role: i32, id: &str, name: &str, kids: Vec<Node>) -> Node {
        Node { role, id: id.into(), name: name.into(), kids, ..Default::default() }
    }

    #[test]
    fn analyze_synthetic_meeting() {
        let tree = n(CT_PANE, "root", "", vec![
            n(CT_BUTTON, "hangup-button", "Leave", vec![]),
            n(CT_BUTTON, "x", "Leave team", vec![]),
            n(CT_GROUP, "chat-pane-list", "", vec![n(CT_TEXT, "message-body-1", "SECRET MESSAGE", vec![])]),
            n(CT_GROUP, "stage", "", vec![
                n(CT_GROUP, "video-tile-12345", "Alice Smith, Unmuted, is speaking", vec![]),
                n(CT_GROUP, "video-tile-67890", "Bob, Muted", vec![]),
            ]),
            n(CT_TEXT, "", "Carol is presenting", vec![]),
            n(CT_GROUP, "closed-captions-v2", "", vec![n(CT_GROUP, "list", "", vec![
                n(CT_LISTITEM, "c1", "", vec![n(CT_TEXT, "", "Bob", vec![]), n(CT_TEXT, "", "hello there", vec![])]),
                n(CT_LISTITEM, "c2", "", vec![n(CT_TEXT, "", "Alice Smith", vec![]), n(CT_TEXT, "", "hi bob", vec![])]),
            ])]),
        ]);
        // chat nodes are denied by id: mark like build() does
        let mut tree = tree;
        tree.kids[2].denied = true;
        tree.kids[2].kids.clear();
        let s = analyze(&tree, &PAT);
        assert!(s.in_meeting);
        assert_eq!(s.tiles.len(), 2);
        assert!(s.tiles[0].speaking && s.tiles[0].name == "Alice Smith");
        assert!(!s.tiles[1].speaking);
        assert_eq!(s.presenter.as_deref(), Some("Carol"));
        assert_eq!(s.captions.last().unwrap(), &(Some("Alice Smith".to_string()), "hi bob".to_string()));
        assert_eq!(s.captions.len(), 2);
        assert!(!format!("{:?}", s).contains("SECRET"));
    }

    #[test]
    fn leave_team_is_not_a_meeting() {
        let t = n(CT_PANE, "", "", vec![n(CT_BUTTON, "b", "Leave team", vec![])]);
        assert!(!analyze(&t, &PAT).in_meeting);
    }

    fn at(base: Instant, ms: u64) -> Instant {
        base + Duration::from_millis(ms)
    }

    #[test]
    fn attribution_caption_beats_speaking_and_person_n_is_stable() {
        let b = Instant::now();
        let mut tl = Timeline::default();
        // segment 1 [0,2s]: speaking glow on tile A (no name), caption names Bob 1 s after end
        tl.push(Obs { at: at(b, 500), speaking: vec![("A".into(), "".into())], caption: None });
        tl.push(Obs { at: at(b, 3000), speaking: vec![], caption: Some("Bob".into()) });
        assert_eq!(tl.label(at(b, 0), at(b, 2000)).as_deref(), Some("Bob"));
        // segment 2 [10s,12s]: only unnamed speaking tiles B then A
        tl.push(Obs { at: at(b, 10500), speaking: vec![("B".into(), "".into())], caption: None });
        tl.push(Obs { at: at(b, 11000), speaking: vec![("B".into(), "".into())], caption: None });
        let p1 = tl.label(at(b, 10000), at(b, 12000)).unwrap();
        assert!(p1.starts_with("Person "));
        assert_eq!(tl.label(at(b, 10000), at(b, 12000)).unwrap(), p1); // stable
        // segment 3: tile A (seen unnamed earlier as key A only in the first seg: caption won, so A is new) differs from B
        tl.push(Obs { at: at(b, 20500), speaking: vec![("A".into(), "".into())], caption: None });
        let p2 = tl.label(at(b, 20000), at(b, 22000)).unwrap();
        assert_ne!(p1, p2);
        // named speaking tile
        tl.push(Obs { at: at(b, 30500), speaking: vec![("t".into(), "Dana".into())], caption: None });
        assert_eq!(tl.label(at(b, 30000), at(b, 32000)).as_deref(), Some("Dana"));
        // no cue
        assert_eq!(tl.label(at(b, 40000), at(b, 42000)), None);
        // clear
        tl.clear();
        assert_eq!(tl.label(at(b, 30000), at(b, 32000)), None);
    }

    #[test]
    fn majority_wins_overlapping_speakers() {
        let b = Instant::now();
        let mut tl = Timeline::default();
        for ms in [100, 600, 1100] {
            tl.push(Obs { at: at(b, ms), speaking: vec![("1".into(), "Eve".into())], caption: None });
        }
        tl.push(Obs { at: at(b, 900), speaking: vec![("2".into(), "Fay".into())], caption: None });
        assert_eq!(tl.label(at(b, 0), at(b, 1500)).as_deref(), Some("Eve"));
    }

    #[test]
    fn names_and_ids() {
        assert_eq!(clean_name("Alice Smith (Guest), Muted"), "Alice Smith");
        assert_eq!(clean_name(&"x".repeat(80)).chars().count(), 43);
        assert_eq!(id_pattern("video-tile-1234567"), "video-tile-123<n>");
    }

    #[test]
    fn glow_detects_hollow_frame_only() {
        let mut img = image::RgbaImage::from_pixel(1280, 720, image::Rgba([30, 30, 30, 255]));
        // hollow 3 px frame 400x250 at (100,80)
        for x in 100..500 {
            for t in 0..3 {
                img.put_pixel(x, 80 + t, image::Rgba([0x7B, 0x83, 0xEB, 255]));
                img.put_pixel(x, 329 - t, image::Rgba([0x7B, 0x83, 0xEB, 255]));
            }
        }
        for y in 80..330 {
            for t in 0..3 {
                img.put_pixel(100 + t, y, image::Rgba([0x7B, 0x83, 0xEB, 255]));
                img.put_pixel(499 - t, y, image::Rgba([0x7B, 0x83, 0xEB, 255]));
            }
        }
        // a filled blob of the same colour must be ignored
        for x in 700..900 {
            for y in 400..550 {
                img.put_pixel(x, y, image::Rgba([0x7B, 0x83, 0xEB, 255]));
            }
        }
        let r = detect_highlights(&img);
        assert_eq!(r.len(), 1, "{r:?}");
        assert!((r[0].x as i32 - 100).abs() <= 2 && (r[0].w as i32 - 400).abs() <= 3 && (r[0].h as i32 - 250).abs() <= 3, "{:?}", r[0]);
    }
}

/// `adsum.exe --meeting-probe`: one detection + one tree read against the running Teams window, printed (no names).
pub fn probe_once() {
    let wins = teams_windows();
    println!("TeamsWebView windows: {}", wins.len());
    if wins.is_empty() {
        return;
    }
    let u = match unsafe { Uia::new() } {
        Ok(u) => u,
        Err(e) => return println!("UIA init failed: {e}"),
    };
    for w in &wins {
        println!("window title='{}'", trunc(&w.title, 40));
        for pass in 1..=3 {
            let t = Instant::now();
            let d = unsafe { u.detect(w.hwnd) };
            println!("  pass {pass}: detect (leave button, buttons) = {:?} in {} ms", d.map_err(|e| e.to_string()), t.elapsed().as_millis());
            let t = Instant::now();
            match unsafe { u.tree(w.hwnd) } {
                Ok(n) => {
                    let s = analyze(&n, &PAT);
                    println!("  pass {pass}: tree {} nodes in {} ms; in_meeting={} tiles={} captions={} presenter={:?} hints={}", s.nodes, t.elapsed().as_millis(), s.in_meeting, s.tiles.len(), s.captions.len(), s.presenter, s.hints.len());
                }
                Err(e) => println!("  pass {pass}: tree failed {e}"),
            }
            std::thread::sleep(Duration::from_millis(1500));
        }
    }
}
