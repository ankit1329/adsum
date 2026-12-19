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
}
impl Default for Settings {
    fn default() -> Self {
        Self { tier: "auto".into(), recheck: false, user_name: String::new(), assistant_name: "Adsum".into(), glossary: String::new(), budget_usd: crate::usage::DEFAULT_BUDGET_USD, block_list: crate::guard::DEFAULT_BLOCK_LIST.into(), debug: false, debug_content: false, developer: false, hints: true, hint_meeting: "hint".into(), hint_audio: "hint".into(), memory: true, memory_days: 90 }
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
        Self::path().and_then(|p| std::fs::read_to_string(p).ok()).and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }
    pub fn save(&self) {
        if let Some(p) = Self::path() {
            if let Some(d) = p.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            let _ = std::fs::write(p, serde_json::to_string(self).unwrap_or_default());
        }
    }
}
