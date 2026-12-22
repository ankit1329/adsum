//! Noise-driven tier policy (tiny <-> base) with hysteresis, plus the small persisted settings file.
use crate::models::Tier;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub const LOW_DB: f32 = 8.0;
pub const HIGH_DB: f32 = 12.0;

/// Switch to base after `low` below LOW_DB; back to tiny after `high` above HIGH_DB.
pub struct Policy {
    low: Duration,
    high: Duration,
    low_since: Option<Instant>,
    high_since: Option<Instant>,
}

impl Policy {
    /// `scale` shrinks the windows (dev/testing only: ADSUM_TIER_TIMESCALE=10 -> 2 s / 6 s).
    pub fn new(scale: f32) -> Self {
        Self { low: Duration::from_secs_f32(20.0 / scale), high: Duration::from_secs_f32(60.0 / scale), low_since: None, high_since: None }
    }
    pub fn from_env() -> Self {
        Self::new(std::env::var("ADSUM_TIER_TIMESCALE").ok().and_then(|s| s.parse().ok()).unwrap_or(1.0))
    }
    pub fn reset(&mut self) {
        self.low_since = None;
        self.high_since = None;
    }
    /// `snr` = the worst SNR among active channels that have a measurement (None = no information: timers hold).
    pub fn step(&mut self, now: Instant, current: Tier, snr: Option<f32>) -> Option<Tier> {
        let snr = snr?;
        if snr < LOW_DB {
            let s = *self.low_since.get_or_insert(now);
            self.high_since = None;
            if current == Tier::Tiny && now.duration_since(s) >= self.low {
                self.reset();
                return Some(Tier::Base);
            }
        } else if snr > HIGH_DB {
            let s = *self.high_since.get_or_insert(now);
            self.low_since = None;
            if current == Tier::Base && now.duration_since(s) >= self.high {
                self.reset();
                return Some(Tier::Tiny);
            }
        } else {
            // dead band: neither timer runs (prevents flapping)
            self.reset();
        }
        None
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// "auto" | "tiny" | "base" | "parakeet"
    pub tier: String,
    /// accurate (parakeet) re-check of the last 30 s when the user asks
    pub recheck: bool,
    /// the user's own name (speech recognition mishears it)
    pub user_name: String,
    /// the assistant's name
    pub assistant_name: String,
    /// free text: people, products, terms
    pub glossary: String,
    /// monthly API spend limit in USD; asks stop once this month's spend reaches it
    pub budget_usd: f64,
    /// apps / window-title patterns Adsum never reads (one per line)
    pub block_list: String,
    /// diagnostics: metadata logging (off by default)
    pub debug: bool,
    /// diagnostics: also log transcripts, questions and answers (needs debug)
    pub debug_content: bool,
    /// diagnostics: developer capture (raw audio, frames, texts, requests); implies the other two
    pub developer: bool,
    /// source hints: notice active meetings / audio and offer the matching senses (metadata only)
    pub hints: bool,
    /// "off" | "hint" | "auto"
    pub hint_meeting: String,
    pub hint_audio: String,
    /// memory across sessions: store a summary per session (never raw transcript)
    pub memory: bool,
    /// sessions older than this many days are deleted
    pub memory_days: u32,
    /// hotkey overrides by action id (see panel::TABLE); missing = default
    pub hotkeys: std::collections::BTreeMap<String, String>,
    /// panel size (physical px) and position relative to the orb, remembered between opens
    pub panel_set: bool,
    pub panel_w: u32,
    pub panel_h: u32,
    pub panel_dx: i32,
    pub panel_dy: i32,
    /// orb opacity at rest, percent 50..100 (eases to 100 on hover, drag and busy)
    pub orb_opacity: u32,
    /// live caption ticker beside the orb while audio is on (surface closed)
    pub captions: bool,
    /// the surface was dragged away from the orb: use `surface_pos` (per monitor) instead of following the orb
    pub surface_free: bool,
    /// monitor device name -> (x from the work area's left, anchor y from its top, grows up: anchor is the bottom edge)
    pub surface_pos: std::collections::BTreeMap<String, (i32, i32, bool)>,
    /// orb position (physical px, top-left), remembered between runs
    pub orb_pos: Option<(i32, i32)>,
    /// orb when idle: "stay" | "dock" (tuck into the nearest screen edge after a few idle seconds) | "hidden"
    pub orb_idle: String,
    /// surface material: "frost" (Windows acrylic blur behind) | "tint" (translucent tint, no blur) | "solid"
    pub glass: String,
    /// one-key prompts in the surface (Alt+1..Alt+5), editable in Settings
    pub quick_actions: Vec<String>,
    /// fonts by role (a family name installed on this PC; the UI keeps a fallback chain) and a reading-text scale
    pub font_ui: String,
    pub font_answer: String,
    pub font_code: String,
    pub font_caption: String,
    /// percent, 90..130
    pub text_scale: u32,
    /// UI accent for chrome (focus, selection, send button); "" = brand teal. Brand art never changes.
    pub accent: String,
    /// keep the ask surface loaded in the background (first open is instant; costs memory while idle)
    pub instant_open: bool,
    /// autopilot: decides when senses that auto mode started should stop (never touches senses the user turned on)
    pub autopilot: bool,
    /// "gentle" | "balanced" | "strict"
    pub autopilot_level: String,
    /// allow the tiny Haiku relevance check in grey cases that cost money
    pub autopilot_smart: bool,
    /// launch at Windows sign-in (HKCU Run value, with --background)
    pub start_with_windows: bool,
}

pub fn default_quick_actions() -> Vec<String> {
    [
        "What's on my screen? Explain it briefly.",
        "What did they just say? Summarise the last 2 minutes of the conversation.",
        "Draft a short reply to the message on my screen.",
        "Summarise the meeting so far: key points and decisions.",
        "List the action items so far, with owners and due dates if mentioned.",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

impl Default for Settings {
    fn default() -> Self {
        Self { tier: "auto".into(), recheck: false, user_name: String::new(), assistant_name: "Adsum".into(), glossary: String::new(), budget_usd: crate::usage::DEFAULT_BUDGET_USD, block_list: crate::guard::DEFAULT_BLOCK_LIST.into(), debug: false, debug_content: false, developer: false, hints: true, hint_meeting: "hint".into(), hint_audio: "hint".into(), memory: true, memory_days: 90, hotkeys: Default::default(), panel_set: false, panel_w: 0, panel_h: 0, panel_dx: 0, panel_dy: 0, orb_opacity: 90, captions: true, surface_free: false, surface_pos: Default::default(), orb_pos: None, orb_idle: "dock".into(), glass: "tint".into(), quick_actions: default_quick_actions(), font_ui: "Segoe UI Variable Text".into(), font_answer: "Segoe UI Variable Text".into(), font_code: "Cascadia Code".into(), font_caption: "Segoe UI Variable Small".into(), text_scale: 100, accent: String::new(), instant_open: false, autopilot: true, autopilot_level: "balanced".into(), autopilot_smart: true, start_with_windows: false }
    }
}
impl Settings {
    pub fn pin(&self) -> Option<Tier> {
        Tier::parse(&self.tier)
    }
    pub fn path() -> Option<PathBuf> {
        crate::stt::models_dir().and_then(|d| d.parent().map(|p| p.join("settings.json")))
    }
    pub fn load() -> Self {
        let Some(p) = Self::path() else { return Self::default() };
        let Ok(s) = std::fs::read_to_string(&p) else { return Self::default() };
        serde_json::from_str(&s).unwrap_or_else(|_| {
            let _ = std::fs::write(p.with_extension("json.bad"), &s); // keep what the user had before defaults replace it
            Self::default()
        })
    }
    pub fn save(&self) {
        if let Some(p) = Self::path() {
            let _ = write_atomic(&p, &serde_json::to_string(self).unwrap_or_default());
        }
    }
}

/// Replace a file in one step (write beside it, then rename over it), so a crash never leaves half a file.
pub fn write_atomic(p: &std::path::Path, data: &str) -> std::io::Result<()> {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = p.with_extension(format!("{}-{}.tmp", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    std::fs::write(&tmp, data)?;
    if std::fs::rename(&tmp, p).is_err() {
        // something holds the target open: write in place rather than lose the update
        let r = std::fs::write(p, data);
        let _ = std::fs::remove_file(&tmp);
        return r;
    }
    Ok(())
}

#[cfg(test)]
mod write_tests {
    #[test]
    fn atomic_write_replaces_and_leaves_no_temp_file() {
        let d = std::env::temp_dir().join(format!("adsum-atomic-{}", std::process::id()));
        let p = d.join("x.json");
        super::write_atomic(&p, "one").unwrap();
        super::write_atomic(&p, "two").unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "two");
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(d);
    }
}
