//! Autopilot: decides when a sense that auto mode (source hints) turned on should be turned off again, and which
//! captured lines are not worth paid background work. It never touches a sense the user turned on by hand, a
//! pinned sense, or anything while snoozed.
//!
//! What costs money (honest model): capture, local speech recognition and UI-Automation screen reading cost only CPU
//! and RAM. Money is spent by Haiku condensing (grows with transcript volume), memory snapshots / the final session
//! summary, and asks (user-initiated). So "costs money" = the sense is feeding text into paid background work:
//! an API key is set, the monthly budget is not exhausted and text is actually flowing (>= ~4 tokens/min).
//!
//! Value signals, cheapest first: meeting detected / user asked something this session (high), source app category
//! (music / media players, YouTube / Netflix style browser titles), VAD speech ratio + words per speech second
//! (music or noise looks like constant "speech" with hardly any words), time since the last real words, user idle
//! time, and (grey + paid cases only) a tiny Haiku relevance check on ~60 s of transcript, at most 12 per hour.
//!
//! Decision rule (value x cost):
//!   High                         -> keep
//!   Worthless (no speech / music) -> stop capture + STT (frees the STT worker's RAM), cost irrelevant
//!   Low or Grey, free            -> keep (low lines are marked: no paid summaries / memory)
//!   Low or Grey, paid            -> keep until the Haiku check says STOP (conservative: twice in a row), or, for
//!                                   clearly low content under balanced / eager, after a hold time without a KEEP
//! Anti-flap: every stop needs its condition to hold (hold time), a KEEP verdict protects for 15 min, a stopped sense
//! cannot be auto-started again for 10 min (except by a meeting), and a sense the user re-enables is theirs for good.
//!
//! The decision logic (`Pilot`) is pure and unit-tested; the OS / API plumbing is at the bottom.
use crate::AppState;
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};

pub const SENSES: [&str; 2] = ["mic", "sys"];
const WHO: [&str; 2] = ["Me", "Them"];
/// Haiku relevance checks: nominal spacing, quick re-check after a STOP, hourly cap.
const CHECK_EVERY: Duration = Duration::from_secs(300);
const RECHECK_AFTER_STOP: Duration = Duration::from_secs(90);
const MAX_CHECKS_PER_HOUR: usize = 12;
/// A KEEP verdict protects the sense from soft stops this long.
const KEEP_FOR: Duration = Duration::from_secs(900);
/// After an auto-stop the same sense is not auto-started again for this long (a meeting still can).
const SUPPRESS_FOR: Duration = Duration::from_secs(600);
/// After the user turns a sense off (or pauses all) nothing auto-starts it this long, meetings included; a meeting
/// that is running keeps extending it.
const HOLD_FOR: Duration = Duration::from_secs(900);
const ASKED_WINDOW_S: u64 = 900;
const AWAY_S: u64 = 1800;
/// Minimum transcript text in the last 60 s before a check is worth asking.
const CHECK_MIN_CHARS: u32 = 40;

// ------------------------------------------------------------------ pure policy

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Aggr {
    Conservative,
    Balanced,
    Eager,
}
impl Aggr {
    /// Settings level: gentle = conservative, balanced (default), strict = eager.
    pub fn parse(s: &str) -> Aggr {
        match s {
            "gentle" => Aggr::Conservative,
            "strict" => Aggr::Eager,
            _ => Aggr::Balanced,
        }
    }
    /// How long a soft "not worth it" condition must hold before the sense is stopped.
    fn hold(self) -> Duration {
        Duration::from_secs(match self {
            Aggr::Conservative => 180,
            Aggr::Balanced => 120,
            Aggr::Eager => 60,
        })
    }
    /// No real words for this long on the channel = worthless.
    fn silence(self) -> Duration {
        Duration::from_secs(match self {
            Aggr::Eager => 120,
            _ => 180,
        })
    }
    /// Consecutive STOP verdicts needed.
    fn need_stops(self) -> usize {
        if self == Aggr::Conservative { 2 } else { 1 }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cat {
    Unknown,
    Music,
    Media,
}

fn has_any(s: &str, pats: &[&str]) -> bool {
    pats.iter().any(|p| s.contains(p))
}

/// Category of an audio source by process name (lowercase, e.g. "spotify.exe").
pub fn cat_of_process(p: &str) -> Cat {
    let p = p.to_lowercase();
    if has_any(&p, &["spotify", "groove", "zunemusic", "music.ui", "itunes", "applemusic", "foobar", "musicbee", "winamp", "tidal", "deezer", "amazonmusic", "aimp", "pandora", "soundcloud"]) {
        Cat::Music
    } else if has_any(&p, &["vlc", "wmplayer", "mpc-hc", "potplayer", "mpv", "netflix", "primevideo", "disneyplus", "video.ui", "kodi", "plex", "hotstar"]) {
        Cat::Media
    } else {
        Cat::Unknown
    }
}

/// Category from a (foreground) browser window title. Matched only, never stored or logged.
pub fn cat_of_title(t: &str) -> Cat {
    let t = t.to_lowercase();
    if has_any(&t, &["youtube music", "spotify", "soundcloud", "deezer", "apple music", "amazon music"]) {
        Cat::Music
    } else if has_any(&t, &["youtube", "netflix", "prime video", "disney+", "hotstar", "twitch", "hulu", "crunchyroll", "vimeo", "dailymotion"]) {
        Cat::Media
    } else {
        Cat::Unknown
    }
}

/// Source category: the audio process decides; for a browser the foreground window title is the best clue we have.
pub fn source_cat(audio_proc: &str, fg_proc: &str, fg_title: &str) -> Cat {
    let c = cat_of_process(audio_proc);
    if c != Cat::Unknown {
        return c;
    }
    if crate::hints::os::is_browser(audio_proc) && crate::hints::os::is_browser(fg_proc) {
        return cat_of_title(fg_title);
    }
    Cat::Unknown
}

#[derive(Clone, Copy, Default, Debug)]
pub struct Delta {
    pub frames: u32,
    pub speech: u32,
    pub words: u32,
    pub chars: u32,
    pub seg_ms: u32,
}

#[derive(Clone, Debug)]
pub struct PCfg {
    pub enabled: bool,
    pub aggr: Aggr,
}

/// Everything one decision pass looks at. Index 0 = mic ("Me"), 1 = sys ("Them").
#[derive(Clone, Debug)]
pub struct Sig {
    pub now: Instant,
    pub wall: u64,
    pub on: [bool; 2],
    /// started by auto mode (hints) and not yet handed to the user
    pub owned: [bool; 2],
    pub meeting: Option<String>,
    pub cat: Cat,
    pub app_label: String,
    pub idle_s: u64,
    pub asked_recent: bool,
    pub key: bool,
    pub budget_ok: bool,
    pub check_ok: bool,
    pub delta: [Delta; 2],
    pub cfg: PCfg,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Val {
    High,
    Grey,
    Low,
    Worthless,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Ev {
    pub sense: &'static str,
    pub action: &'static str,
    pub reason: String,
    pub auto: bool,
    /// "capture" (the sense), "lines" (paid work skipped for its lines) or "autopilot" (the whole thing)
    pub what: &'static str,
    pub signals: Value,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Act {
    Event(Ev),
    Stop(usize),
    Check(usize),
}

#[derive(Default)]
struct Track {
    on_since: Option<Instant>,
    since_wall: u64,
    ring: VecDeque<(Instant, Delta)>,
    last_text: Option<Instant>,
    cand: Option<(&'static str, Instant)>,
    /// (when, stop?, why) newest last
    verdicts: Vec<(Instant, bool, String)>,
    keep_until: Option<Instant>,
    last_check: Option<Instant>,
    checking: Option<Instant>,
    low: bool,
    reason: String,
    ev_key: String,
    pinned: bool,
}

#[derive(Default)]
pub struct Pilot {
    t: [Track; 2],
    checks: VecDeque<Instant>,
    snooze_until: Option<Instant>,
    suppress: [Option<Instant>; 2],
    /// the user said off
    held: [Option<Instant>; 2],
    last_tpm: [f64; 2],
}

fn win(tr: &Track, now: Instant, secs: u64) -> (Delta, f64) {
    let from = now.checked_sub(Duration::from_secs(secs)).unwrap_or(now);
    let mut d = Delta::default();
    let mut first: Option<Instant> = None;
    for (t, x) in tr.ring.iter().filter(|(t, _)| *t >= from) {
        first.get_or_insert(*t);
        d.frames += x.frames;
        d.speech += x.speech;
        d.words += x.words;
        d.chars += x.chars;
        d.seg_ms += x.seg_ms;
    }
    (d, first.map(|f| now.duration_since(f).as_secs_f64()).unwrap_or(0.0))
}

/// Transcript tokens per minute over the last 5 min (4 chars per token).
fn tpm(tr: &Track, now: Instant) -> f64 {
    let (d, span) = win(tr, now, 300);
    if span < 30.0 {
        return 0.0;
    }
    d.chars as f64 / 4.0 / (span.max(60.0) / 60.0)
}

/// Rough background spend per hour (USD) if this much transcript keeps flowing: Haiku condensing (input once plus
/// the running summary each pass, one summary out) plus memory snapshots every 30 min. Honest, and small.
pub fn est_cost_per_hour(tok_per_min: f64, memory_on: bool) -> f64 {
    let (pi, po, _) = crate::usage::prices(crate::condense::HAIKU);
    let tok_h = tok_per_min * 60.0;
    let new_per_pass = (crate::condense::CONDENSE_TOKENS - crate::condense::KEEP_TOKENS) as f64;
    let passes = tok_h / new_per_pass;
    let per_pass = (new_per_pass + 1500.0) * pi / 1e6 + 1000.0 * po / 1e6;
    let snaps = if memory_on && tok_h > 0.0 { 2.0 } else { 0.0 };
    let per_snap = (tok_h.min(crate::condense::CAP_TOKENS as f64) + 1500.0) * pi / 1e6 + 1000.0 * po / 1e6;
    passes * per_pass + snaps * per_snap
}

struct Judged {
    val: Val,
    key: &'static str,
    reason: String,
    hold: Duration,
}

fn judge(tr: &Track, i: usize, s: &Sig) -> Judged {
    let now = s.now;
    let j = |val, key, reason: String, hold| Judged { val, key, reason, hold };
    if let Some(m) = &s.meeting {
        return j(Val::High, "meeting", format!("{m} meeting in progress"), Duration::ZERO);
    }
    if s.asked_recent {
        return j(Val::High, "asked", "You asked something this session".into(), Duration::ZERO);
    }
    let since = tr.last_text.or(tr.on_since).unwrap_or(now);
    let age = now.saturating_duration_since(since);
    let hold = s.cfg.aggr.hold();
    if i == 1 && s.cat == Cat::Music {
        return j(Val::Worthless, "music", format!("Music only ({})", s.app_label), hold);
    }
    let (d, span) = win(tr, now, 180);
    if span >= 120.0 && d.frames > 0 {
        let duty = d.speech as f64 / d.frames as f64;
        let wps = d.words as f64 / (d.seg_ms as f64 / 1000.0).max(1.0);
        if duty > 0.85 && wps < 0.6 {
            return j(Val::Worthless, "noise", "Music or noise only".into(), hold);
        }
    }
    if age >= s.cfg.aggr.silence() {
        return j(Val::Worthless, "silence", format!("No speech for {} min", age.as_secs().div_ceil(60).max(1)), Duration::ZERO);
    }
    if s.idle_s >= AWAY_S {
        return j(Val::Worthless, "away", "You have been away for 30+ min".into(), Duration::ZERO);
    }
    if i == 1 && s.cat == Cat::Media {
        return j(Val::Low, "media", format!("Not work-related ({})", s.app_label), hold);
    }
    j(Val::Grey, "grey", "Speech detected, relevance unclear".into(), hold)
}

/// (consecutive STOP verdicts within 15 min, latest STOP reason)
fn recent_stops(tr: &Track, now: Instant) -> (usize, String) {
    let mut n = 0;
    let mut why = String::new();
    for (t, stop, w) in tr.verdicts.iter().rev() {
        if now.duration_since(*t) > KEEP_FOR || !*stop {
            break;
        }
        if n == 0 {
            why = w.clone();
        }
        n += 1;
    }
    (n, why)
}

fn clean_reason(r: &str) -> String {
    let w: Vec<&str> = r.split_whitespace().take(8).collect();
    w.join(" ").chars().filter(|c| !c.is_control()).take(60).collect::<String>().trim_matches(|c: char| c == '.' || c == ':' || c == '-').trim().to_string()
}

/// Parse "KEEP: reason" / "STOP - reason". Anything unclear is KEEP (never stop on a garbled answer).
pub fn parse_verdict(text: &str) -> (bool, String) {
    let t = text.trim().trim_start_matches(|c: char| !c.is_alphanumeric());
    let up = t.to_uppercase();
    let stop = up.starts_with("STOP");
    let rest = if up.starts_with("STOP") || up.starts_with("KEEP") { &t[4..] } else { t };
    let r = clean_reason(rest.trim_start_matches(|c: char| !c.is_alphanumeric()));
    (stop, if r.is_empty() { "off topic".into() } else { r })
}

impl Pilot {
    pub fn low(&self, i: usize) -> bool {
        self.t[i].low
    }
    pub fn snoozed(&self, now: Instant) -> bool {
        self.snooze_until.is_some_and(|u| u > now)
    }
    /// Auto mode may start `sense` now? (Never right after the user turned it off; after an auto-stop only a meeting.)
    pub fn allow_auto_on(&self, i: usize, meeting: bool, now: Instant) -> bool {
        if self.held[i].is_some_and(|u| u > now) {
            return false;
        }
        meeting || self.suppress[i].is_none_or(|u| u <= now)
    }
    /// The user switched a sense by hand: it is theirs from now on.
    pub fn user_set(&mut self, i: usize, on: bool) {
        self.t[i] = Track::default();
        if on {
            self.suppress[i] = None;
            self.held[i] = None;
        } else {
            self.held[i] = Some(Instant::now() + HOLD_FOR);
        }
    }
    pub fn stop_all(&mut self, now: Instant) {
        for i in 0..2 {
            self.t[i] = Track::default();
            self.suppress[i] = Some(now + HOLD_FOR);
            self.held[i] = Some(now + HOLD_FOR);
        }
    }
    pub fn pin(&mut self, i: usize, on: bool, sense_on: bool) -> Result<Vec<Act>, String> {
        if on && !sense_on {
            return Err("turn the sense on first".into());
        }
        let tr = &mut self.t[i];
        tr.pinned = on;
        tr.cand = None;
        tr.low = false;
        let (action, reason) = if on { ("pinned", "Pinned on: autopilot will not stop it") } else { ("keep", "Unpinned: autopilot is watching it again") };
        tr.reason = reason.into();
        Ok(vec![Act::Event(Ev { sense: SENSES[i], action, reason: reason.into(), auto: false, what: "capture", signals: json!({"pinned": on}) })])
    }
    pub fn snooze(&mut self, minutes: u64, now: Instant) -> Vec<Act> {
        let (reason, until) = if minutes == 0 {
            ("Autopilot is back on".to_string(), None)
        } else {
            (format!("Autopilot snoozed for {minutes} min"), Some(now + Duration::from_secs(minutes * 60)))
        };
        self.snooze_until = until;
        vec![Act::Event(Ev { sense: "all", action: if minutes == 0 { "resume" } else { "pause" }, reason, auto: false, what: "autopilot", signals: json!({"minutes": minutes}) })]
    }

    /// Result of a Haiku relevance check (Err = the call failed: no verdict, back off).
    pub fn verdict(&mut self, i: usize, now: Instant, v: Result<(bool, String), String>) -> Vec<Act> {
        let tr = &mut self.t[i];
        tr.checking = None;
        let mut out = vec![];
        match v {
            Err(_) => tr.last_check = Some(now),
            Ok((stop, why)) => {
                tr.verdicts.retain(|(t, _, _)| now.duration_since(*t) <= KEEP_FOR);
                tr.verdicts.push((now, stop, why.clone()));
                if !stop {
                    tr.keep_until = Some(now + KEEP_FOR);
                    tr.low = false;
                    let reason = format!("Work-related: {why}");
                    tr.reason = reason.clone();
                    tr.ev_key = "verdict-keep".into();
                    out.push(Act::Event(Ev { sense: SENSES[i], action: "keep", reason, auto: true, what: "capture", signals: json!({"check": "keep"}) }));
                } else {
                    tr.keep_until = None;
                }
            }
        }
        out
    }

    pub fn step(&mut self, s: &Sig) -> Vec<Act> {
        let mut out = vec![];
        let now = s.now;
        if s.meeting.is_some() {
            for u in self.held.iter_mut().flatten() {
                if *u > now {
                    *u = (*u).max(now + HOLD_FOR);
                }
            }
        }
        if !s.cfg.enabled {
            for tr in &mut self.t {
                tr.low = false;
                tr.cand = None;
            }
            return out;
        }
        if let Some(u) = self.snooze_until {
            if u <= now {
                self.snooze_until = None;
                out.push(Act::Event(Ev { sense: "all", action: "resume", reason: "Autopilot is back on".into(), auto: true, what: "autopilot", signals: json!({}) }));
            }
        }
        let snoozed = self.snooze_until.is_some();
        for i in 0..2 {
            let name = SENSES[i];
            if !s.on[i] {
                self.t[i] = Track::default();
                self.last_tpm[i] = 0.0;
                continue;
            }
            let tr = &mut self.t[i];
            if tr.on_since.is_none() {
                tr.on_since = Some(now);
                tr.since_wall = s.wall;
            }
            let d = s.delta[i];
            tr.ring.push_back((now, d));
            while tr.ring.front().is_some_and(|(t, _)| now.duration_since(*t) > Duration::from_secs(300)) {
                tr.ring.pop_front();
            }
            if d.words >= 3 {
                tr.last_text = Some(now);
            }
            if tr.checking.is_some_and(|t| now.duration_since(t) > Duration::from_secs(90)) {
                tr.checking = None;
            }
            if !s.owned[i] {
                tr.low = false;
                tr.cand = None;
                tr.reason = if tr.pinned { "Pinned on".into() } else { "On (you turned it on)".into() };
                continue;
            }
            if tr.pinned {
                tr.low = false;
                tr.cand = None;
                tr.reason = "Pinned on".into();
                continue;
            }
            let rate = tpm(tr, now);
            self.last_tpm[i] = rate;
            let paid = s.key && s.budget_ok && rate >= 4.0;
            let j = judge(tr, i, s);
            let (nstop, why) = recent_stops(tr, now);
            let kept = tr.keep_until.is_some_and(|u| u > now);
            let (wd, _) = win(tr, now, 180);
            let signals = json!({
                "value": format!("{:?}", j.val).to_lowercase(), "key": j.key, "paid": paid, "tok_per_min": (rate * 10.0).round() / 10.0,
                "usd_per_hour": (est_cost_per_hour(rate, true) * 10000.0).round() / 10000.0,
                "cat": format!("{:?}", s.cat).to_lowercase(), "meeting": s.meeting.is_some(), "asked": s.asked_recent,
                "idle_s": s.idle_s, "speech_frames": wd.speech, "frames": wd.frames, "words_3m": wd.words,
                "silent_s": now.saturating_duration_since(tr.last_text.or(tr.on_since).unwrap_or(now)).as_secs(),
                "stop_verdicts": nstop, "kept": kept, "checks_1h": self.checks.len(), "aggr": format!("{:?}", s.cfg.aggr).to_lowercase(),
            });
            if snoozed {
                tr.reason = j.reason.clone();
                continue;
            }

            // lines worth no paid work: clearly low content, or a STOP verdict that is not yet confirmed
            let low_now = match j.val {
                Val::Low => !kept,
                Val::Grey => !kept && nstop >= 1,
                _ => false,
            };
            if low_now != tr.low {
                tr.low = low_now;
                let reason = if low_now {
                    let w = if why.is_empty() { j.reason.clone() } else { format!("Not work-related ({why})") };
                    format!("{w}: not condensed or saved to memory")
                } else {
                    "Back to normal: lines are condensed and saved again".into()
                };
                out.push(Act::Event(Ev { sense: name, action: if low_now { "pause" } else { "resume" }, reason, auto: true, what: "lines", signals: signals.clone() }));
            }

            // what would stop this sense
            let mut want: Option<(&'static str, String, Duration)> = None;
            match j.val {
                Val::High => {}
                Val::Worthless => want = Some((j.key, j.reason.clone(), j.hold)),
                Val::Low | Val::Grey => {
                    if paid && !kept {
                        if nstop >= s.cfg.aggr.need_stops() {
                            want = Some(("offtopic", format!("Not work-related ({why})"), Duration::ZERO));
                        } else if j.val == Val::Low && s.cfg.aggr != Aggr::Conservative && tr.checking.is_none() {
                            want = Some(("low", j.reason.clone(), j.hold));
                        }
                    }
                }
            }
            let mut stopped = false;
            match want {
                Some((key, reason, hold)) => {
                    let since = match tr.cand {
                        Some((k, t)) if k == key => t,
                        _ => {
                            tr.cand = Some((key, now));
                            now
                        }
                    };
                    if now.duration_since(since) >= hold {
                        stopped = true;
                        out.push(Act::Event(Ev { sense: name, action: "stop", reason: reason.clone(), auto: true, what: "capture", signals: signals.clone() }));
                        out.push(Act::Stop(i));
                        let meeting = s.meeting.is_some();
                        if !meeting {
                            self.suppress[i] = Some(now + SUPPRESS_FOR);
                        }
                        self.t[i] = Track::default();
                        self.last_tpm[i] = 0.0;
                    } else {
                        tr.reason = reason;
                    }
                }
                None => tr.cand = None,
            }
            if stopped {
                continue;
            }
            let tr = &mut self.t[i];
            if tr.cand.is_none() {
                tr.reason = if tr.low { format!("{}: not saved", j.reason) } else { j.reason.clone() };
            }
            let ev_key = format!("{:?}:{}", j.val, j.key);
            if matches!(j.val, Val::High | Val::Grey) && tr.ev_key != ev_key && tr.cand.is_none() {
                tr.ev_key = ev_key;
                out.push(Act::Event(Ev { sense: name, action: "keep", reason: j.reason.clone(), auto: true, what: "capture", signals: signals.clone() }));
            }

            // ask for a relevance check when the call is not obvious and it could matter for money
            let want_check = matches!(j.val, Val::Grey | Val::Low) && paid && s.check_ok && s.meeting.is_none() && !kept && tr.checking.is_none();
            if want_check {
                let (c60, _) = win(tr, now, 60);
                while self.checks.front().is_some_and(|t| now.duration_since(*t) > Duration::from_secs(3600)) {
                    self.checks.pop_front();
                }
                let tr = &mut self.t[i];
                let gap = if nstop >= 1 && nstop < s.cfg.aggr.need_stops() { RECHECK_AFTER_STOP } else { CHECK_EVERY };
                let due = tr.last_check.is_none_or(|t| now.duration_since(t) >= gap);
                if due && c60.chars >= CHECK_MIN_CHARS && self.checks.len() < MAX_CHECKS_PER_HOUR {
                    tr.checking = Some(now);
                    tr.last_check = Some(now);
                    self.checks.push_back(now);
                    out.push(Act::Check(i));
                }
            }
        }
        out
    }

    pub fn state(&self, now: Instant, on: [bool; 2], owned: [bool; 2], wall: u64) -> Value {
        let mut m = serde_json::Map::new();
        for i in 0..2 {
            let tr = &self.t[i];
            let reason = if !on[i] { String::new() } else if !tr.reason.is_empty() { tr.reason.clone() } else if owned[i] { "Started by auto mode".into() } else { "On (you turned it on)".into() };
            m.insert(
                SENSES[i].into(),
                json!({"on": on[i], "by_auto": on[i] && owned[i] && !tr.pinned, "pinned": on[i] && tr.pinned, "low": on[i] && tr.low, "reason": reason, "since": if on[i] { tr.since_wall.min(wall) } else { 0 },
                       "usd_per_hour": if on[i] && owned[i] { (est_cost_per_hour(self.last_tpm[i], true) * 10000.0).round() / 10000.0 } else { 0.0 }}),
            );
        }
        let snooze_s = self.snooze_until.map(|u| u.saturating_duration_since(now).as_secs()).filter(|s| *s > 0);
        m.insert("_snooze_s".into(), json!(snooze_s));
        Value::Object(m)
    }
}

// ------------------------------------------------------------------ runtime

struct Acc {
    frames: AtomicU32,
    speech: AtomicU32,
    words: AtomicU32,
    chars: AtomicU32,
    seg_ms: AtomicU32,
}
impl Acc {
    const fn new() -> Acc {
        Acc { frames: AtomicU32::new(0), speech: AtomicU32::new(0), words: AtomicU32::new(0), chars: AtomicU32::new(0), seg_ms: AtomicU32::new(0) }
    }
    fn take(&self) -> Delta {
        Delta { frames: self.frames.swap(0, Ordering::Relaxed), speech: self.speech.swap(0, Ordering::Relaxed), words: self.words.swap(0, Ordering::Relaxed), chars: self.chars.swap(0, Ordering::Relaxed), seg_ms: self.seg_ms.swap(0, Ordering::Relaxed) }
    }
}
static ACC: [Acc; 2] = [Acc::new(), Acc::new()];
static LOW: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];
static ASK_AT: AtomicU64 = AtomicU64::new(0);
static ACTIVE: AtomicBool = AtomicBool::new(false);

fn idx_of_who(who: &str) -> usize {
    if who == "Me" { 0 } else { 1 }
}
fn idx_of_sense(s: &str) -> Option<usize> {
    SENSES.iter().position(|x| *x == s)
}

/// One 30 ms VAD frame from the segmenter (atomics only).
pub fn note_vad(who: &str, speech: bool) {
    let a = &ACC[idx_of_who(who)];
    a.frames.fetch_add(1, Ordering::Relaxed);
    if speech {
        a.speech.fetch_add(1, Ordering::Relaxed);
    }
}

/// One decoded segment: its length and the text it produced.
pub fn note_segment(who: &str, dur_s: f32, text: &str) {
    let a = &ACC[idx_of_who(who)];
    a.seg_ms.fetch_add((dur_s * 1000.0) as u32, Ordering::Relaxed);
    a.words.fetch_add(text.split_whitespace().count() as u32, Ordering::Relaxed);
    a.chars.fetch_add(text.chars().count() as u32, Ordering::Relaxed);
}

/// The user asked something: the session is clearly in use.
pub fn note_ask() {
    ASK_AT.store(crate::condense::wall_now(), Ordering::Relaxed);
}

/// Should the transcript line just captured on this channel skip paid background work (condense / memory)?
pub fn is_low(who: &str) -> bool {
    LOW[idx_of_who(who)].load(Ordering::Relaxed)
}

/// True while autopilot is enabled, not snoozed, and at least one sense is being watched (for the orb).
pub fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

fn pilot() -> &'static Mutex<Pilot> {
    static P: OnceLock<Mutex<Pilot>> = OnceLock::new();
    P.get_or_init(|| Mutex::new(Pilot::default()))
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn emit_ev(app: &AppHandle, e: &Ev) {
    let _ = app.emit("autopilot", json!({"sense": e.sense, "action": e.action, "reason": e.reason, "auto": e.auto, "what": e.what, "ts": now_ms()}));
    // signals only, never content: the reason text can carry a model-written phrase, so it stays out of the log
    crate::diag::event("autopilot", json!({"sense": e.sense, "action": e.action, "what": e.what, "auto": e.auto, "signals": e.signals}));
}

pub fn user_set(sense: &str, on: bool) {
    if let Some(i) = idx_of_sense(sense) {
        pilot().lock().user_set(i, on);
        LOW[i].store(false, Ordering::Relaxed);
        crate::hints::release(SENSES[i]); // theirs now: the auto-release no longer applies
    }
}

/// Pause all: auto mode must not turn things straight back on.
pub(crate) fn suppress_all() {
    pilot().lock().stop_all(Instant::now());
    for l in &LOW {
        l.store(false, Ordering::Relaxed);
    }
    for s in SENSES {
        crate::hints::release(s);
    }
}

/// Source hints were switched off, so ticks stop: forget everything autopilot was tracking.
pub(crate) fn disable() {
    pilot().lock().t = Default::default();
    for l in &LOW {
        l.store(false, Ordering::Relaxed);
    }
    if ACTIVE.swap(false, Ordering::Relaxed) {
        crate::orb::set_auto(false);
    }
}

/// hints.rs asks before auto-starting `sense`.
pub fn allow_auto_on(sense: &str, meeting: bool) -> bool {
    if crate::orb::locked() {
        return false;
    }
    match idx_of_sense(sense) {
        Some(i) => pilot().lock().allow_auto_on(i, meeting, Instant::now()),
        None => true,
    }
}

fn foreground() -> (String, String) {
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowTextW, GetWindowThreadProcessId};
    unsafe {
        let h = GetForegroundWindow();
        if h.0.is_null() {
            return (String::new(), String::new());
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, Some(&mut pid));
        let mut t = [0u16; 256];
        let n = GetWindowTextW(h, &mut t);
        (crate::hints::os::process_name(pid).unwrap_or_default(), String::from_utf16_lossy(&t[..n.max(0) as usize]))
    }
}

fn idle_secs() -> u64 {
    use windows::Win32::System::SystemInformation::GetTickCount64;
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    unsafe {
        let mut li = LASTINPUTINFO { cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
        if !GetLastInputInfo(&mut li).as_bool() {
            return 0;
        }
        // dwTime is a 32-bit tick count: compare on the low 32 bits
        (GetTickCount64() as u32).wrapping_sub(li.dwTime) as u64 / 1000
    }
}

/// (key present, budget not exhausted), refreshed at most once a minute (keychain + usage file reads).
fn key_budget(budget: f64) -> (bool, bool) {
    static C: Mutex<Option<(Instant, bool, bool)>> = Mutex::new(None);
    let mut g = C.lock();
    if let Some((t, k, b)) = *g {
        if t.elapsed() < Duration::from_secs(60) {
            return (k, b);
        }
    }
    let k = crate::ask::get_key().is_some() && !crate::mock::on();
    let b = crate::usage::check_budget(budget).is_ok();
    *g = Some((Instant::now(), k, b));
    (k, b)
}

/// Called by the hints poller every ~3 s with the current detections. Cheap: no polling thread of its own.
pub fn tick(app: &AppHandle, st: &Arc<AppState>, det: &[crate::hints::Det]) {
    use crate::hints::Source;
    let (cfg, budget, check_setting) = {
        let s = st.settings.lock();
        (PCfg { enabled: s.autopilot, aggr: Aggr::parse(&s.autopilot_level) }, s.budget_usd, s.autopilot_smart)
    };
    let f = *st.flags.lock();
    let owned_v = crate::hints::owned_now();
    let owned = [owned_v.contains(&"mic"), owned_v.contains(&"sys")];
    let (key, budget_ok) = key_budget(budget);
    let meeting = det.iter().find(|d| d.src == Source::Meeting).map(|d| d.label.clone());
    let audio = det.iter().find(|d| d.src == Source::Audio);
    let (fg_p, fg_t) = foreground();
    let cat = audio.map(|a| source_cat(&a.app, &fg_p, &fg_t)).unwrap_or(Cat::Unknown);
    let wall = crate::condense::wall_now();
    let asked = ASK_AT.load(Ordering::Relaxed);
    let sig = Sig {
        now: Instant::now(),
        wall,
        on: [f.mic, f.sys],
        owned,
        meeting,
        cat,
        app_label: audio.map(|a| a.label.clone()).unwrap_or_else(|| "this audio".into()),
        idle_s: idle_secs(),
        asked_recent: asked > 0 && wall.saturating_sub(asked) < ASKED_WINDOW_S,
        key,
        budget_ok,
        check_ok: check_setting && key && budget_ok,
        delta: [ACC[0].take(), ACC[1].take()],
        cfg,
    };
    let acts = {
        let mut p = pilot().lock();
        let a = p.step(&sig);
        for i in 0..2 {
            LOW[i].store(p.low(i), Ordering::Relaxed);
        }
        let act = sig.cfg.enabled && !p.snoozed(sig.now) && (owned[0] && f.mic || owned[1] && f.sys);
        if ACTIVE.swap(act, Ordering::Relaxed) != act {
            crate::orb::set_auto(act); // orb badge: auto is managing at least one sense
        }
        a
    };
    for a in acts {
        match a {
            Act::Event(e) => emit_ev(app, &e),
            Act::Stop(i) => {
                let (app2, st2) = (app.clone(), st.clone());
                let name = SENSES[i];
                crate::hints::release(name);
                std::thread::spawn(move || {
                    let _ = crate::apply_sense(&app2, &st2, name, false);
                });
            }
            Act::Check(i) => {
                let (app2, st2) = (app.clone(), st.clone());
                let label = sig.app_label.clone();
                std::thread::spawn(move || run_check(&app2, &st2, i, &label));
            }
        }
    }
}

const CHECK_SYSTEM: &str = "You help a desktop assistant decide whether to keep capturing audio. Given about a minute of speech-recognition text from the user's PC (it may be wrong), decide if it is work-relevant conversation or content the user would plausibly want captured and summarised (meetings, calls, work discussion, training, technical talks). \
Entertainment, music lyrics, random videos and background chatter are not. When unsure, answer KEEP. Reply with exactly one line: KEEP: <reason> or STOP: <reason>, reason at most 8 words.";

fn excerpt(st: &AppState, who: &str) -> String {
    let t = st.transcript.lock();
    let mut v: Vec<&str> = t.iter().filter(|l| l.who == who && l.at.elapsed() <= Duration::from_secs(90)).map(|l| l.text.as_str()).collect();
    let mut total = 0usize;
    let mut keep = 0usize;
    for s in v.iter().rev() {
        total += s.len() + 1;
        if total > 1200 {
            break;
        }
        keep += 1;
    }
    let n = v.len();
    v.drain(..n - keep);
    v.join(" ")
}

fn haiku_check(label: &str, text: &str, budget: f64) -> Result<(bool, String), String> {
    crate::usage::check_budget(budget)?;
    let user = format!("Audio source: {label}\nRecent text:\n{text}");
    let body = crate::condense::haiku_req(CHECK_SYSTEM, user, 100);
    let (out, _cost) = crate::condense::call_haiku_body(&body)?; // records usage itself
    Ok(parse_verdict(&out))
}

fn run_check(app: &AppHandle, st: &Arc<AppState>, i: usize, label: &str) {
    let text = excerpt(st, WHO[i]);
    let budget = st.settings.lock().budget_usd;
    let r = if text.chars().count() < CHECK_MIN_CHARS as usize { Err("too little text".to_string()) } else { haiku_check(label, &text, budget) };
    match &r {
        Ok((stop, why)) => crate::diag::content("autopilot_check", json!({"sense": SENSES[i], "stop": stop, "why": why})),
        Err(e) => crate::diag::event("autopilot_check_error", json!({"sense": SENSES[i], "err": e})),
    }
    if let Ok((stop, _)) = &r {
        crate::diag::event("autopilot_check", json!({"sense": SENSES[i], "verdict": if *stop { "stop" } else { "keep" }, "chars": text.chars().count()}));
    }
    let acts = pilot().lock().verdict(i, Instant::now(), r);
    for a in acts {
        if let Act::Event(e) = a {
            emit_ev(app, &e);
        }
    }
}

// ------------------------------------------------------------------ commands

/// Per-sense state: {mic|sys|screen|camera|files: {on, by_auto, pinned, reason, since, low, usd_per_hour}}.
#[tauri::command]
pub fn autopilot_state(st: tauri::State<'_, Arc<AppState>>) -> Value {
    let f = *st.flags.lock();
    let owned_v = crate::hints::owned_now();
    let owned = [owned_v.contains(&"mic"), owned_v.contains(&"sys")];
    let mut v = pilot().lock().state(Instant::now(), [f.mic, f.sys], owned, crate::condense::wall_now());
    if let Some(o) = v.as_object_mut() {
        o.remove("_snooze_s");
        for (name, on) in [("screen", f.screen), ("camera", f.camera), ("files", f.files)] {
            o.insert(name.into(), json!({"on": on, "by_auto": false, "pinned": false, "low": false, "reason": if on { "On (you turned it on)" } else { "" }, "since": 0, "usd_per_hour": 0.0}));
        }
    }
    v
}

/// Autopilot-wide info: {enabled, level, smart, active, snoozed_s}.
#[tauri::command]
pub fn autopilot_info(st: tauri::State<'_, Arc<AppState>>) -> Value {
    let (enabled, level, smart) = {
        let s = st.settings.lock();
        (s.autopilot, s.autopilot_level.clone(), s.autopilot_smart)
    };
    let snooze = pilot().lock().state(Instant::now(), [false; 2], [false; 2], 0)["_snooze_s"].clone();
    json!({"enabled": enabled, "level": level, "smart": smart, "active": active(), "snoozed_s": snooze})
}

/// Keep a sense on: autopilot (and the 60 s auto-release) will not stop it. `false` hands it back to autopilot.
#[tauri::command(async)]
pub fn autopilot_pin(app: AppHandle, st: tauri::State<'_, Arc<AppState>>, sense: String, pinned: bool) -> Result<(), String> {
    let Some(i) = idx_of_sense(&sense) else { return Ok(()) }; // screen / camera / files are never auto-stopped
    let f = *st.flags.lock();
    let on = if i == 0 { f.mic } else { f.sys };
    let acts = pilot().lock().pin(i, pinned, on)?;
    if pinned {
        crate::hints::release(SENSES[i]); // pinned = manual: the auto-release no longer applies
    }
    for a in acts {
        if let Act::Event(e) = a {
            emit_ev(&app, &e);
        }
    }
    Ok(())
}

/// Autopilot stops deciding for `minutes` (0 = cancel the snooze). Senses stay as they are.
#[tauri::command]
pub fn autopilot_snooze(app: AppHandle, minutes: u64) {
    let acts = pilot().lock().snooze(minutes.min(24 * 60), Instant::now());
    for a in acts {
        if let Act::Event(e) = a {
            emit_ev(&app, &e);
        }
    }
}

/// Turn every sense off now (like Pause all) and keep auto mode from restarting audio for 15 min.
#[tauri::command(async)]
pub fn autopilot_stop_all(app: AppHandle, st: tauri::State<'_, Arc<AppState>>) {
    pilot().lock().stop_all(Instant::now());
    for l in &LOW {
        l.store(false, Ordering::Relaxed);
    }
    crate::pause_all(&app, &st);
    emit_ev(&app, &Ev { sense: "all", action: "stop", reason: "You stopped all senses".into(), auto: false, what: "capture", signals: json!({}) });
}

// ------------------------------------------------------------------ tests

#[cfg(test)]
mod tests {
    use super::*;

    struct H {
        p: Pilot,
        t0: Instant,
        sec: u64,
        /// set once a Stop was issued (the sense is really off then)
        off: bool,
    }
    fn sig(h: &H, f: impl FnOnce(&mut Sig)) -> Sig {
        let mut s = Sig {
            now: h.t0 + Duration::from_secs(h.sec),
            wall: 1_000_000 + h.sec,
            on: [false, !h.off],
            owned: [false, true],
            meeting: None,
            cat: Cat::Unknown,
            app_label: "Chrome".into(),
            idle_s: 0,
            asked_recent: false,
            key: true,
            budget_ok: true,
            check_ok: true,
            delta: [Delta::default(); 2],
            cfg: PCfg { enabled: true, aggr: Aggr::Conservative },
        };
        f(&mut s);
        s
    }
    /// talking-like traffic on sys: ~3 s of 30 ms frames, 40% speech, real words
    fn talk() -> Delta {
        Delta { frames: 100, speech: 40, words: 25, chars: 150, seg_ms: 2000 }
    }
    fn music() -> Delta {
        Delta { frames: 100, speech: 98, words: 1, chars: 6, seg_ms: 3000 }
    }
    fn quiet() -> Delta {
        Delta { frames: 100, speech: 0, words: 0, chars: 0, seg_ms: 0 }
    }
    fn new() -> H {
        H { p: Pilot::default(), t0: Instant::now(), sec: 0, off: false }
    }
    /// run `secs` seconds of 3 s ticks, returning every action
    fn run(h: &mut H, secs: u64, d: Delta, f: impl Fn(&mut Sig)) -> Vec<Act> {
        let mut all = vec![];
        let end = h.sec + secs;
        while h.sec < end {
            h.sec += 3;
            let s = sig(h, |s| {
                s.delta[1] = d;
                f(s);
            });
            let a = h.p.step(&s);
            if a.iter().any(|x| matches!(x, Act::Stop(_))) {
                h.off = true;
            }
            all.extend(a);
        }
        all
    }
    fn stops(a: &[Act]) -> usize {
        a.iter().filter(|x| matches!(x, Act::Stop(_))).count()
    }
    fn events<'a>(a: &'a [Act], action: &str) -> Vec<&'a Ev> {
        a.iter().filter_map(|x| if let Act::Event(e) = x { Some(e) } else { None }).filter(|e| e.action == action).collect()
    }
    fn checks(a: &[Act]) -> usize {
        a.iter().filter(|x| matches!(x, Act::Check(_))).count()
    }

    #[test]
    fn categories() {
        assert_eq!(cat_of_process("Spotify.exe"), Cat::Music);
        assert_eq!(cat_of_process("vlc.exe"), Cat::Media);
        assert_eq!(cat_of_process("ms-teams.exe"), Cat::Unknown);
        assert_eq!(source_cat("chrome.exe", "chrome.exe", "Funny cats - YouTube - Google Chrome"), Cat::Media);
        assert_eq!(source_cat("chrome.exe", "chrome.exe", "Lofi - YouTube Music"), Cat::Music);
        assert_eq!(source_cat("chrome.exe", "code.exe", "YouTube"), Cat::Unknown, "fg window is not the browser: no clue");
        assert_eq!(source_cat("chrome.exe", "chrome.exe", "Sprint planning"), Cat::Unknown);
    }

    #[test]
    fn cost_model_is_small_and_grows_with_volume() {
        assert_eq!(est_cost_per_hour(0.0, true), 0.0);
        let meeting = est_cost_per_hour(200.0, true); // ~150 words/min
        assert!(meeting > 0.005 && meeting < 0.2, "{meeting}");
        assert!(est_cost_per_hour(400.0, true) > meeting);
        assert!(est_cost_per_hour(200.0, false) < meeting);
    }

    #[test]
    fn verdict_parsing_is_fail_safe() {
        assert_eq!(parse_verdict("STOP: music lyrics, no work content"), (true, "music lyrics, no work content".into()));
        assert_eq!(parse_verdict("KEEP - sprint planning discussion.").0, false);
        assert!(!parse_verdict("hmm not sure").0, "garbled answers keep");
        assert!(!parse_verdict("").0);
        assert!(parse_verdict("STOP: a b c d e f g h i j k").1.split_whitespace().count() <= 8);
    }

    // ---- cost x value grid

    #[test]
    fn high_value_keeps_whatever_it_costs() {
        let mut h = new();
        let a = run(&mut h, 900, talk(), |s| s.meeting = Some("Teams".into()));
        assert_eq!(stops(&a), 0);
        assert_eq!(checks(&a), 0, "no money spent judging a meeting");
        // even total silence in a meeting is kept (everyone muted)
        let a = run(&mut h, 600, quiet(), |s| s.meeting = Some("Teams".into()));
        assert_eq!(stops(&a), 0);
        assert!(events(&a, "stop").is_empty());
    }

    #[test]
    fn asking_makes_the_session_valuable() {
        let mut h = new();
        let a = run(&mut h, 600, quiet(), |s| s.asked_recent = true);
        assert_eq!(stops(&a), 0);
    }

    #[test]
    fn worthless_silence_stops_after_3_min_even_when_free() {
        let mut h = new();
        run(&mut h, 60, talk(), |_| {});
        let a = run(&mut h, 170, quiet(), |s| s.key = false);
        assert_eq!(stops(&a), 0, "not yet 3 min since the last words");
        let a = run(&mut h, 30, quiet(), |s| s.key = false);
        assert_eq!(stops(&a), 1);
        let e = events(&a, "stop");
        assert_eq!(e.len(), 1);
        assert!(e[0].reason.starts_with("No speech for"), "{}", e[0].reason);
        assert!(e[0].auto && e[0].sense == "sys");
    }

    #[test]
    fn music_app_stops_after_hold_not_before() {
        let mut h = new();
        let a = run(&mut h, 150, music(), |s| {
            s.cat = Cat::Music;
            s.app_label = "Spotify".into();
        });
        assert_eq!(stops(&a), 0, "hold time not reached (conservative 3 min)");
        let a = run(&mut h, 60, music(), |s| {
            s.cat = Cat::Music;
            s.app_label = "Spotify".into();
        });
        assert_eq!(stops(&a), 1);
        assert_eq!(events(&a, "stop")[0].reason, "Music only (Spotify)");
    }

    #[test]
    fn unknown_app_constant_noise_without_words_is_music_like() {
        let mut h = new();
        let a = run(&mut h, 400, music(), |_| {});
        assert_eq!(stops(&a), 1);
        assert_eq!(events(&a, "stop")[0].reason, "Music or noise only");
    }

    #[test]
    fn grey_and_free_keeps() {
        let mut h = new();
        let a = run(&mut h, 1800, talk(), |s| {
            s.key = false;
        });
        assert_eq!(stops(&a), 0);
        assert_eq!(checks(&a), 0, "nothing paid: nothing to check");
    }

    #[test]
    fn grey_and_paid_asks_haiku_then_keep_protects() {
        let mut h = new();
        let a = run(&mut h, 90, talk(), |_| {});
        assert_eq!(checks(&a), 1, "first check once ~60 s of text exist");
        let ev = h.p.verdict(1, h.t0 + Duration::from_secs(h.sec), Ok((false, "sprint planning".into())));
        assert_eq!(events(&ev, "keep")[0].reason, "Work-related: sprint planning");
        let a = run(&mut h, 800, talk(), |_| {});
        assert_eq!(stops(&a), 0);
        assert_eq!(checks(&a), 0, "KEEP protects for 15 min: no more spend");
    }

    #[test]
    fn grey_and_paid_conservative_needs_two_stops() {
        let mut h = new();
        run(&mut h, 90, talk(), |_| {});
        h.p.verdict(1, h.t0 + Duration::from_secs(h.sec), Ok((true, "music lyrics".into())));
        // first STOP: lines are paused (no paid work) but the sense stays
        run(&mut h, 3, talk(), |_| {});
        assert!(h.p.low(1));
        let a = run(&mut h, 60, talk(), |_| {});
        assert_eq!(stops(&a), 0);
        assert_eq!(checks(&a), 1, "quick re-check after a STOP");
        let ev = h.p.verdict(1, h.t0 + Duration::from_secs(h.sec), Ok((true, "music lyrics".into())));
        let a = run(&mut h, 6, talk(), |_| {});
        let all: Vec<Act> = ev.into_iter().chain(a).collect();
        assert_eq!(stops(&all), 1);
        assert_eq!(events(&all, "stop")[0].reason, "Not work-related (music lyrics)");
    }

    #[test]
    fn balanced_one_stop_is_enough_and_check_failure_backs_off() {
        let mut h = new();
        let bal = |s: &mut Sig| s.cfg.aggr = Aggr::Balanced;
        run(&mut h, 90, talk(), bal);
        h.p.verdict(1, h.t0 + Duration::from_secs(h.sec), Err("network".into()));
        let a = run(&mut h, 120, talk(), bal);
        assert_eq!(checks(&a), 0, "failed check waits a full interval");
        assert_eq!(stops(&a), 0);
        let a = run(&mut h, 200, talk(), bal);
        assert_eq!(checks(&a), 1);
        let ev = h.p.verdict(1, h.t0 + Duration::from_secs(h.sec), Ok((true, "podcast".into())));
        let a = run(&mut h, 3, talk(), bal);
        assert_eq!(stops(&ev.into_iter().chain(a).collect::<Vec<_>>()), 1);
    }

    #[test]
    fn low_media_paid_marks_lines_then_conservative_waits_for_haiku_balanced_stops() {
        let media = |s: &mut Sig| {
            s.cat = Cat::Media;
            s.app_label = "YouTube".into();
        };
        let mut h = new();
        let a = run(&mut h, 400, talk(), media);
        assert_eq!(stops(&a), 0, "conservative: only Haiku can stop low content");
        assert!(h.p.low(1));
        assert_eq!(events(&a, "pause").len(), 1);
        assert_eq!(events(&a, "pause")[0].what, "lines");
        // balanced: stops after the hold (2 min) when no KEEP verdict arrived
        let mut h = new();
        let a = run(&mut h, 200, talk(), |s| {
            media(s);
            s.cfg.aggr = Aggr::Balanced;
            s.check_ok = false;
        });
        assert_eq!(stops(&a), 1);
        assert_eq!(events(&a, "stop")[0].reason, "Not work-related (YouTube)");
    }

    #[test]
    fn low_and_free_keeps_but_marks_lines() {
        let mut h = new();
        let a = run(&mut h, 900, talk(), |s| {
            s.cat = Cat::Media;
            s.key = false;
            s.cfg.aggr = Aggr::Eager;
        });
        assert_eq!(stops(&a), 0);
        assert!(h.p.low(1), "paid summaries are skipped for entertainment lines");
    }

    #[test]
    fn low_lines_resume_when_it_turns_into_a_meeting() {
        let mut h = new();
        run(&mut h, 300, talk(), |s| s.cat = Cat::Media);
        assert!(h.p.low(1));
        let a = run(&mut h, 6, talk(), |s| s.meeting = Some("Zoom".into()));
        assert!(!h.p.low(1));
        assert_eq!(events(&a, "resume").len(), 1);
    }

    #[test]
    fn user_away_stops_without_a_meeting_only() {
        let mut h = new();
        let a = run(&mut h, 30, talk(), |s| s.idle_s = 2000);
        assert_eq!(stops(&a), 1);
        let mut h = new();
        let a = run(&mut h, 30, talk(), |s| {
            s.idle_s = 2000;
            s.meeting = Some("Teams".into());
        });
        assert_eq!(stops(&a), 0);
    }

    #[test]
    fn check_budget_hourly_cap() {
        let mut h = new();
        h.sec = 4000;
        for k in 0..MAX_CHECKS_PER_HOUR as u64 {
            h.p.checks.push_back(h.t0 + Duration::from_secs(4000 - 60 * k));
        }
        assert_eq!(checks(&run(&mut h, 400, talk(), |_| {})), 0, "12 checks already in the last hour");
        // an hour later the window has emptied
        h.sec += 3600;
        assert!(checks(&run(&mut h, 400, talk(), |_| {})) >= 1);
    }

    #[test]
    fn check_needs_enough_text_and_a_usable_api() {
        let mut h = new();
        let thin = Delta { frames: 100, speech: 10, words: 0, chars: 1, seg_ms: 100 };
        assert_eq!(checks(&run(&mut h, 300, thin, |_| {})), 0, "too little text to judge");
        let mut h = new();
        assert_eq!(checks(&run(&mut h, 300, talk(), |s| s.check_ok = false)), 0, "check disabled / no key / budget gone");
    }

    // ---- manual, pin, snooze, anti-flap

    #[test]
    fn never_touches_a_sense_the_user_turned_on() {
        let mut h = new();
        let a = run(&mut h, 1200, quiet(), |s| s.owned = [false, false]);
        assert_eq!(stops(&a), 0);
        let st = h.p.state(h.t0 + Duration::from_secs(h.sec), [false, true], [false, false], 1_000_000);
        assert_eq!(st["sys"]["by_auto"], false);
        assert_eq!(st["sys"]["reason"], "On (you turned it on)");
    }

    #[test]
    fn pinned_sense_is_never_stopped() {
        let mut h = new();
        run(&mut h, 30, talk(), |_| {});
        let ev = h.p.pin(1, true, true).unwrap();
        assert_eq!(events(&ev, "pinned").len(), 1);
        let a = run(&mut h, 1200, quiet(), |_| {});
        assert_eq!(stops(&a), 0);
        let st = h.p.state(h.t0 + Duration::from_secs(h.sec), [false, true], [false, true], 1_000_000);
        assert_eq!(st["sys"]["pinned"], true);
        assert_eq!(st["sys"]["by_auto"], false);
        // unpin: autopilot watches again
        let ev = h.p.pin(1, false, true).unwrap();
        assert_eq!(events(&ev, "keep").len(), 1);
        let a = run(&mut h, 400, quiet(), |_| {});
        assert_eq!(stops(&a), 1);
        assert!(h.p.pin(0, true, false).is_err(), "cannot pin a sense that is off");
    }

    #[test]
    fn snooze_suspends_decisions_and_expires() {
        let mut h = new();
        let ev = h.p.snooze(10, h.t0 + Duration::from_secs(h.sec));
        assert_eq!(events(&ev, "pause")[0].what, "autopilot");
        let a = run(&mut h, 540, quiet(), |_| {});
        assert_eq!(stops(&a), 0);
        let a = run(&mut h, 120, quiet(), |_| {});
        assert_eq!(events(&a, "resume").len(), 1, "snooze ended");
        assert_eq!(stops(&a), 1, "silence is judged again once it is over");
    }

    #[test]
    fn disabled_does_nothing() {
        let mut h = new();
        let a = run(&mut h, 1200, quiet(), |s| s.cfg.enabled = false);
        assert!(a.is_empty());
    }

    #[test]
    fn auto_start_is_blocked_after_an_auto_stop_unless_a_meeting() {
        let mut h = new();
        let a = run(&mut h, 200, quiet(), |_| {});
        assert_eq!(stops(&a), 1);
        let now = h.t0 + Duration::from_secs(h.sec);
        assert!(!h.p.allow_auto_on(1, false, now), "no flapping back on for the same audio");
        assert!(h.p.allow_auto_on(1, true, now), "a meeting may start it");
        assert!(h.p.allow_auto_on(1, false, now + SUPPRESS_FOR + Duration::from_secs(1)));
        // the user turning it on clears the block and makes it manual
        h.p.user_set(1, true);
        assert!(h.p.allow_auto_on(1, false, now));
    }

    #[test]
    fn user_reenable_after_auto_stop_is_respected_for_good() {
        let mut h = new();
        let a = run(&mut h, 200, quiet(), |_| {});
        assert_eq!(stops(&a), 1);
        h.p.user_set(1, true);
        h.off = false;
        // hints no longer owns it, so every later pass sees a manual sense
        let a = run(&mut h, 1800, quiet(), |s| s.owned = [false, false]);
        assert_eq!(stops(&a), 0);
    }

    #[test]
    fn stop_all_blocks_auto_restart_for_15_min() {
        let mut h = new();
        run(&mut h, 30, talk(), |_| {});
        let now = h.t0 + Duration::from_secs(h.sec);
        h.p.stop_all(now);
        assert!(!h.p.allow_auto_on(0, false, now + Duration::from_secs(800)));
        assert!(h.p.allow_auto_on(0, false, now + Duration::from_secs(901)));
    }

    #[test]
    fn stopping_resets_so_a_restarted_sense_gets_a_fresh_grace() {
        let mut h = new();
        run(&mut h, 200, quiet(), |_| {});
        // off, then on again (meeting): must not be judged on the old silence
        run(&mut h, 6, quiet(), |s| s.on = [false, false]);
        h.off = false;
        let a = run(&mut h, 60, quiet(), |s| s.meeting = Some("Teams".into()));
        assert_eq!(stops(&a), 0);
    }

    #[test]
    fn state_shape() {
        let mut h = new();
        run(&mut h, 30, talk(), |_| {});
        let st = h.p.state(h.t0 + Duration::from_secs(h.sec), [false, true], [false, true], 1_000_030);
        let s = &st["sys"];
        assert_eq!(s["on"], true);
        assert_eq!(s["by_auto"], true);
        assert_eq!(s["pinned"], false);
        assert!(s["reason"].as_str().unwrap().len() > 3);
        assert_eq!(st["mic"]["on"], false);
    }
}
