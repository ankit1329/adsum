//! Memory across sessions: one SQLite file (memory.db next to settings.json) holding a summary per session.
//! Raw transcript lines are never stored, only Haiku summaries. The database is opened per operation
//! (never held open), so idle memory is unaffected and no connection lingers.
//!
//! Encryption at rest: not in v1 (relies on the user-profile ACL / BitLocker). Every open goes through
//! `open_at`, so SQLCipher (rusqlite feature `bundled-sqlcipher` + `PRAGMA key`) or a DPAPI-wrapped key
//! can be added in that one place. `PRAGMA secure_delete` is on so deleted summaries are overwritten.
//!
//! Sessions: start when an audio or screen sense turns on and no session is active; end after 10 minutes
//! with every sense off (this also covers pause-all held 10 minutes) or on app exit. A running snapshot is
//! stored every ~30 minutes so a crash loses little.
use crate::AppState;
use parking_lot::Mutex;
use rusqlite::{params, Connection};
use serde_json::json;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const IDLE_END: Duration = Duration::from_secs(600);
pub const SNAPSHOT_EVERY: Duration = Duration::from_secs(1800);
const DAILY: Duration = Duration::from_secs(86_400);
/// ~2,500 tokens of recalled summaries (4 chars/token).
const RECALL_CHARS: usize = 10_000;
const RECALL_EACH: usize = 3_500;
const RECALL_MAX: usize = 3;

// ---------------------------------------------------------------- database

pub fn db_path() -> Option<PathBuf> {
    crate::stt::models_dir().and_then(|d| d.parent().map(|p| p.join("memory.db")))
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS sessions(
  id INTEGER PRIMARY KEY, started_at INTEGER NOT NULL, ended_at INTEGER, updated_at INTEGER NOT NULL,
  title TEXT NOT NULL DEFAULT '', apps TEXT NOT NULL DEFAULT '', summary TEXT NOT NULL DEFAULT '', participants TEXT NOT NULL DEFAULT '');
CREATE INDEX IF NOT EXISTS sessions_started ON sessions(started_at);
CREATE VIRTUAL TABLE IF NOT EXISTS sessions_fts USING fts5(title, summary, participants, content='sessions', content_rowid='id', tokenize='unicode61 remove_diacritics 2');
CREATE TRIGGER IF NOT EXISTS s_ai AFTER INSERT ON sessions BEGIN
  INSERT INTO sessions_fts(rowid,title,summary,participants) VALUES (new.id,new.title,new.summary,new.participants); END;
CREATE TRIGGER IF NOT EXISTS s_ad AFTER DELETE ON sessions BEGIN
  INSERT INTO sessions_fts(sessions_fts,rowid,title,summary,participants) VALUES ('delete',old.id,old.title,old.summary,old.participants); END;
CREATE TRIGGER IF NOT EXISTS s_au AFTER UPDATE ON sessions BEGIN
  INSERT INTO sessions_fts(sessions_fts,rowid,title,summary,participants) VALUES ('delete',old.id,old.title,old.summary,old.participants);
  INSERT INTO sessions_fts(rowid,title,summary,participants) VALUES (new.id,new.title,new.summary,new.participants); END;
";

fn init(c: &Connection) -> rusqlite::Result<()> {
    c.execute_batch(SCHEMA)
}

/// The single place a connection is opened (encryption hook).
pub fn open_at(p: &std::path::Path) -> Result<Connection, String> {
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let c = Connection::open(p).map_err(|e| e.to_string())?;
    c.execute_batch("PRAGMA secure_delete=ON; PRAGMA busy_timeout=3000;").map_err(|e| e.to_string())?;
    init(&c).map_err(|e| e.to_string())?;
    Ok(c)
}

fn open() -> Result<Connection, String> {
    open_at(&db_path().ok_or("no data dir")?)
}
/// Open only if the file already exists (read paths must not create it).
fn open_existing() -> Option<Connection> {
    let p = db_path()?;
    p.exists().then(|| open_at(&p).ok()).flatten()
}

fn count(c: &Connection) -> i64 {
    c.query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0)).unwrap_or(0)
}

fn now() -> u64 {
    crate::condense::wall_now()
}

/// Delete sessions older than `days`; mark crash orphans as ended. Returns deleted count.
pub fn purge(c: &Connection, days: u32, now: u64) -> usize {
    let cutoff = now.saturating_sub(days as u64 * 86_400) as i64;
    c.execute("DELETE FROM sessions WHERE COALESCE(ended_at, updated_at) < ?1", params![cutoff]).unwrap_or(0)
}
fn fix_orphans(c: &Connection) {
    let _ = c.execute("UPDATE sessions SET ended_at = updated_at WHERE ended_at IS NULL", []);
}

// ---------------------------------------------------------------- local time and past-question parsing

/// Days since 1970-01-01 for a civil date (Hinnant).
pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}
pub fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + if m <= 2 { 1 } else { 0 }, m, d)
}
/// Monday = 0.
fn weekday(day: i64) -> i64 {
    (day + 3).rem_euclid(7)
}
const WEEKDAYS: [&str; 7] = ["monday", "tuesday", "wednesday", "thursday", "friday", "saturday", "sunday"];
const WD_SHORT: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

fn words(q: &str) -> Vec<String> {
    q.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|s| !s.is_empty()).map(String::from).collect()
}

/// Time range (unix seconds, [start, end)) a question refers to, in local time; None if it names no past period.
/// Bare "today" is not a past reference; "earlier today", "this morning", "this week", "yesterday",
/// "last week", a weekday name (its most recent occurrence before today), "N days ago", "past week" are.
pub fn parse_range(q: &str, now: u64, off: i64) -> Option<(u64, u64)> {
    let lq = q.to_lowercase();
    let w = words(q);
    let has = |s: &str| w.iter().any(|x| x == s);
    let has_seq = |a: &[&str]| w.windows(a.len()).any(|win| win.iter().zip(a).all(|(x, y)| x == y));
    let today = (now as i64 + off).div_euclid(86_400);
    let utc = |day: i64| (day * 86_400 - off).max(0) as u64;
    let this_mon = today - weekday(today);
    let wd_idx = WEEKDAYS.iter().position(|n| has(n));
    if has_seq(&["last", "week"]) {
        return Some(match wd_idx {
            Some(i) => (utc(this_mon - 7 + i as i64), utc(this_mon - 6 + i as i64)),
            None => (utc(this_mon - 7), utc(this_mon)),
        });
    }
    if has_seq(&["this", "week"]) {
        return Some(match wd_idx {
            Some(i) if (i as i64) < weekday(today) => (utc(this_mon + i as i64), utc(this_mon + i as i64 + 1)),
            _ => (utc(this_mon), now + 1),
        });
    }
    if has("yesterday") {
        return Some((utc(today - 1), utc(today)));
    }
    if has_seq(&["earlier", "today"]) || has_seq(&["this", "morning"]) || has_seq(&["this", "afternoon"]) {
        return Some((utc(today), now + 1));
    }
    if has_seq(&["past", "week"]) || has_seq(&["last", "7", "days"]) || has_seq(&["last", "seven", "days"]) {
        return Some((now.saturating_sub(7 * 86_400), now + 1));
    }
    if let Some(i) = w.windows(3).position(|x| (x[1] == "days" || x[1] == "day") && x[2] == "ago" && x[0].parse::<i64>().is_ok()) {
        let n: i64 = w[i].parse().unwrap_or(1);
        if (1..=400).contains(&n) {
            return Some((utc(today - n), utc(today - n + 1)));
        }
    }
    if let Some(i) = wd_idx {
        let mut back = (weekday(today) - i as i64).rem_euclid(7);
        if back == 0 {
            back = 7;
        }
        return Some((utc(today - back), utc(today - back + 1)));
    }
    let _ = lq;
    None
}

const PAST_PHRASES: &[&str] = &[
    "last time", "previous call", "previous meeting", "previous session", "last call", "last meeting", "last session", "did we", "did i", "have we",
    "had we", "we discussed", "we decided", "remember when", "committed", "what did",
];
const LATEST_PHRASES: &[&str] = &["last time", "previous call", "previous meeting", "previous session", "last call", "last meeting"];

fn name_in_question(q: &str, names: &[String]) -> bool {
    let w = words(q);
    names.iter().any(|n| words(n).first().map(|f| f.chars().count() >= 3 && w.contains(f)).unwrap_or(false))
}

/// Names from the glossary (comma / semicolon / newline separated).
pub fn glossary_names(g: &str) -> Vec<String> {
    g.split(|c| c == ',' || c == ';' || c == '\n').map(|s| s.trim().to_string()).filter(|s| s.len() >= 3).collect()
}

/// Does the question refer to the past (so memory should be searched)?
pub fn is_past_query(q: &str, off: i64, names: &[String]) -> bool {
    let lq = q.to_lowercase();
    parse_range(q, 1_800_000_000, off).is_some() || PAST_PHRASES.iter().any(|p| lq.contains(p)) || name_in_question(q, names)
}

const STOP: &[&str] = &[
    "the", "and", "for", "what", "who", "when", "where", "why", "how", "did", "does", "was", "were", "are", "have", "has", "had", "with", "about", "that", "this",
    "from", "say", "said", "tell", "you", "your", "our", "his", "her", "their", "can", "could", "would", "should", "last", "previous", "time", "week", "earlier",
    "today", "yesterday", "morning", "afternoon", "ago", "days", "day", "call", "meeting", "session", "remember", "mean", "any", "there", "them", "they", "him",
    "but", "not", "out", "get", "got",
];

/// Search keywords: alphanumeric words of 3+ chars that are not stop words, weekdays or numbers.
pub fn keywords(q: &str) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for w in words(q) {
        if w.chars().count() >= 3 && !STOP.contains(&w.as_str()) && !WEEKDAYS.contains(&w.as_str()) && w.parse::<i64>().is_err() && !out.contains(&w) {
            out.push(w);
        }
    }
    out
}

/// FTS5 query: each keyword as a quoted prefix term, OR-ed.
pub fn fts_query(kw: &[String]) -> String {
    kw.iter().map(|k| format!("\"{}\"*", k.replace('"', ""))).collect::<Vec<_>>().join(" OR ")
}

// ---------------------------------------------------------------- retrieval

pub struct Hit {
    pub id: i64,
    pub started: i64,
    pub ended: Option<i64>,
    pub title: String,
    pub participants: String,
    pub summary: String,
}

fn row_hit(r: &rusqlite::Row) -> rusqlite::Result<Hit> {
    Ok(Hit { id: r.get(0)?, started: r.get(1)?, ended: r.get(2)?, title: r.get(3)?, participants: r.get(4)?, summary: r.get(5)? })
}
const COLS: &str = "s.id, s.started_at, s.ended_at, s.title, s.participants, s.summary";

/// Up to RECALL_MAX matching summaries. `range` filters by overlap with [lo, hi); `exclude` is the live session.
pub fn search(c: &Connection, kw: &[String], range: Option<(u64, u64)>, latest: bool, exclude: Option<i64>) -> Vec<Hit> {
    let (lo, hi) = range.map(|(a, b)| (a as i64, b as i64)).unwrap_or((0, i64::MAX));
    let ex = exclude.unwrap_or(-1);
    let mut hits = vec![];
    if !kw.is_empty() {
        let sql = format!(
            "SELECT {COLS} FROM sessions_fts JOIN sessions s ON s.id = sessions_fts.rowid WHERE sessions_fts MATCH ?1 AND s.started_at < ?3 AND COALESCE(s.ended_at, s.updated_at) >= ?2 \
             AND s.id != ?4 AND s.summary != '' ORDER BY bm25(sessions_fts) LIMIT {RECALL_MAX}"
        );
        if let Ok(mut st) = c.prepare(&sql) {
            if let Ok(rows) = st.query_map(params![fts_query(kw), lo, hi, ex], row_hit) {
                hits = rows.flatten().collect();
            }
        }
    }
    if hits.is_empty() && (range.is_some() || latest || kw.is_empty()) {
        let n = if range.is_none() { 1 } else { RECALL_MAX };
        let sql = format!(
            "SELECT {COLS} FROM sessions s WHERE s.started_at < ?2 AND COALESCE(s.ended_at, s.updated_at) >= ?1 AND s.id != ?3 AND s.summary != '' ORDER BY s.started_at DESC LIMIT {n}"
        );
        if let Ok(mut st) = c.prepare(&sql) {
            if let Ok(rows) = st.query_map(params![lo, hi, ex], row_hit) {
                hits = rows.flatten().collect();
            }
        }
    }
    hits.sort_by_key(|h| h.started);
    hits
}

fn local_label(start: i64, end: Option<i64>, off: i64) -> String {
    let l = start + off;
    let day = l.div_euclid(86_400);
    let (y, m, d) = civil_from_days(day);
    let hm = |t: i64| {
        let s = (t + off).rem_euclid(86_400);
        format!("{:02}:{:02}", s / 3600, s % 3600 / 60)
    };
    let mut s = format!("{} {y:04}-{m:02}-{d:02} {}", WD_SHORT[weekday(day) as usize], hm(start));
    if let Some(e) = end {
        s += &format!("-{}", hm(e));
    }
    s
}

/// The block added to the volatile part of an ask: <= ~2,500 tokens.
pub fn format_hits(hits: &[Hit], off: i64) -> Option<String> {
    if hits.is_empty() {
        return None;
    }
    let mut out = String::from("[Memory: summaries of earlier sessions retrieved for this question; times are local]\n");
    for h in hits {
        let room = RECALL_CHARS.saturating_sub(out.chars().count()).min(RECALL_EACH);
        if room < 200 {
            break;
        }
        let head = format!("## {} - {}\n{}", local_label(h.started, h.ended, off), if h.title.is_empty() { "(untitled)" } else { &h.title }, if h.participants.is_empty() { String::new() } else { format!("People: {}\n", h.participants) });
        let body: String = h.summary.chars().take(room.saturating_sub(head.chars().count())).collect();
        out += &format!("{head}{body}\n\n");
    }
    Some(out.trim_end().to_string())
}

/// Memory block for an ask, or None (not a past question, nothing matched, or no database yet).
pub fn recall(question: &str, glossary: &str) -> Option<String> {
    let t0 = Instant::now();
    let c = open_existing()?;
    let off = crate::condense::utc_offset_secs();
    let mut names = glossary_names(glossary);
    if let Ok(mut st) = c.prepare("SELECT DISTINCT participants FROM sessions WHERE participants != '' ORDER BY started_at DESC LIMIT 200") {
        if let Ok(rows) = st.query_map([], |r| r.get::<_, String>(0)) {
            for p in rows.flatten() {
                names.extend(p.split(',').map(|s| s.trim().to_string()).filter(|s| s.len() >= 3));
            }
        }
    }
    if !is_past_query(question, off, &names) {
        return None;
    }
    let lq = question.to_lowercase();
    let latest = LATEST_PHRASES.iter().any(|p| lq.contains(p));
    let exclude = TR.lock().active.as_ref().map(|a| a.id);
    let hits = search(&c, &keywords(question), parse_range(question, now(), off), latest, exclude);
    let out = format_hits(&hits, off);
    crate::diag::event("memory", json!({"action": "recall", "sessions": hits.len(), "ms": t0.elapsed().as_millis()}));
    out
}

// ---------------------------------------------------------------- summarising

pub struct Input {
    pub started: u64,
    pub ended: u64,
    pub participants: Vec<String>,
    pub running_summary: String,
    pub lines: String,
    pub user: String,
    pub meeting: bool,
}

const SYSTEM: &str = "You write the permanent memory record of a work session from a speech-recognition transcript (it may misspell names) and a running summary. \
Output exactly: first line `TITLE: <at most 8 words>`, second line `WHO: <comma-separated people who took part, using names where known>`, then terse bullet points under these headings, \
leaving out any heading with nothing under it: Key points, Decisions, Action items (owner - task - due date if said), Numbers (figures, dates, amounts), Open questions. \
Keep who said or committed to what. Drop filler and small talk. Under 500 words. Do not invent anything.";

fn prompt(i: &Input) -> String {
    let off = crate::condense::utc_offset_secs();
    format!(
        "Session: {} (local, {}){}\nSpeaker labels seen: {}. The user is{} (label Me).\n\nRunning summary so far:\n{}\n\nRemaining transcript lines:\n{}",
        local_label(i.started as i64, Some(i.ended as i64), off),
        crate::condense::offset_label(),
        if i.meeting { ", a Teams meeting" } else { "" },
        if i.participants.is_empty() { "(none)".to_string() } else { i.participants.join(", ") },
        if i.user.is_empty() { " the speaker".to_string() } else { format!(" {}", i.user) },
        if i.running_summary.trim().is_empty() { "(none)" } else { i.running_summary.trim() },
        if i.lines.trim().is_empty() { "(none)" } else { i.lines.trim() },
    )
}

/// (title, people, body) from the model output; tolerant of a missing header.
pub fn parse_summary(out: &str) -> (String, Vec<String>, String) {
    let (mut title, mut who, mut body) = (String::new(), vec![], vec![]);
    for l in out.lines() {
        let t = l.trim();
        let low = t.to_lowercase();
        if title.is_empty() && low.starts_with("title:") {
            title = t[6..].trim().trim_matches('*').trim().to_string();
        } else if who.is_empty() && low.starts_with("who:") {
            who = t[4..].split(',').map(|s| s.trim().trim_matches('*').trim().to_string()).filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("none")).collect();
        } else {
            body.push(l);
        }
    }
    let title: String = title.split_whitespace().take(8).collect::<Vec<_>>().join(" ");
    (title, who, body.join("\n").trim().to_string())
}

/// Production summariser: Haiku, effort low, budget-checked, cost recorded.
fn haiku(user: &str, budget: f64, timeout_s: u64) -> Result<String, String> {
    crate::usage::check_budget(budget)?;
    let key = crate::ask::get_key().ok_or("no key")?;
    let body = json!({
        "model": crate::condense::HAIKU, "max_tokens": 1500, "output_config": {"effort": "low"}, "system": SYSTEM,
        "messages": [{"role": "user", "content": user}]
    });
    let resp = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(timeout_s))
        .build()
        .map_err(|e| e.to_string())?
        .post("https://api.anthropic.com/v1/messages")
        .header("x-api-key", key)
        .header("anthropic-version", "2023-06-01")
        .header("content-type", "application/json")
        .body(body.to_string())
        .send()
        .map_err(|e| format!("network: {e}"))?;
    let status = resp.status();
    let v: serde_json::Value = resp.json().map_err(|e| format!("bad response: {e}"))?;
    if !status.is_success() {
        return Err(format!("API {status}: {}", v["error"]["message"].as_str().unwrap_or("error")));
    }
    let g = |k: &str| v["usage"][k].as_u64().unwrap_or(0);
    crate::usage::record_model(crate::condense::HAIKU, g("input_tokens"), g("output_tokens"), g("cache_read_input_tokens"), g("cache_creation_input_tokens"));
    if v["stop_reason"] == "max_tokens" || v["stop_reason"] == "refusal" {
        return Err("unusable summary".into());
    }
    let out: String = v["content"].as_array().into_iter().flatten().filter(|b| b["type"] == "text").map(|b| b["text"].as_str().unwrap_or("")).collect();
    if out.trim().is_empty() { Err("empty summary".into()) } else { Ok(out) }
}

/// Summarise `i` and write it into session `id` (ended or snapshot). On summariser failure the running
/// summary is stored as-is. Returns false when there was nothing worth storing (row removed if `final_`).
pub fn store(c: &Connection, id: i64, i: &Input, final_: bool, summarise: &dyn Fn(&str) -> Result<String, String>) -> bool {
    let empty = i.running_summary.trim().is_empty() && i.lines.trim().is_empty();
    let off = crate::condense::utc_offset_secs();
    let mut people: BTreeSet<String> = i.participants.iter().cloned().collect();
    let (mut title, mut body) = (String::new(), String::new());
    if !empty {
        match summarise(&prompt(i)) {
            Ok(out) => {
                let (t, who, b) = parse_summary(&out);
                title = t;
                people.extend(who);
                body = b;
            }
            Err(e) => {
                crate::diag::event("memory", json!({"action": "summarise_error", "err": e, "sessions": 0, "ms": 0}));
                body = if i.running_summary.trim().is_empty() { "(Summary unavailable: it could not be generated.)".into() } else { i.running_summary.trim().to_string() };
            }
        }
    }
    if body.trim().is_empty() && i.running_summary.trim().is_empty() {
        if final_ {
            let _ = c.execute("DELETE FROM sessions WHERE id = ?1", params![id]);
        }
        return false;
    }
    if title.is_empty() {
        title = format!("Session {}", local_label(i.started as i64, None, off));
    }
    let people: Vec<String> = people.into_iter().collect();
    let full = format!("Date: {}\n{}", local_label(i.started as i64, Some(i.ended as i64), off), body);
    crate::diag::content("memory", json!({"id": id, "title": title, "participants": people, "summary": full}));
    let _ = c.execute(
        "UPDATE sessions SET ended_at = ?2, updated_at = ?3, title = ?4, summary = ?5, participants = ?6, apps = ?7 WHERE id = ?1",
        params![id, if final_ { Some(i.ended as i64) } else { None }, i.ended as i64, title, full, people.join(", "), if i.meeting { "Teams meeting" } else { "" }],
    );
    true
}

// ---------------------------------------------------------------- live session tracking

#[derive(Clone)]
struct Active {
    id: i64,
    started: u64,
    people: BTreeSet<String>,
    meeting: bool,
    last_snap: Instant,
}
struct Tracker {
    active: Option<Active>,
    off_since: Option<Instant>,
    last_purge: Option<Instant>,
}
static TR: Mutex<Tracker> = Mutex::new(Tracker { active: None, off_since: None, last_purge: None });

fn enabled(st: &AppState) -> (bool, u32) {
    let s = st.settings.lock();
    (s.memory, s.memory_days)
}

/// Called when a sense changes (and by the tick): starts a session when audio or screen is on.
pub fn sense_changed(st: &Arc<AppState>) {
    let (on, _) = enabled(st);
    let f = *st.flags.lock();
    let any = f.mic || f.sys || f.screen || f.camera || f.files;
    let mut tr = TR.lock();
    if !on {
        tr.active = None;
        return;
    }
    if any {
        tr.off_since = None;
    } else if tr.off_since.is_none() {
        tr.off_since = Some(Instant::now());
    }
    if tr.active.is_none() && (f.mic || f.sys || f.screen) {
        let t = now();
        match open().and_then(|c| {
            c.execute("INSERT INTO sessions(started_at, updated_at) VALUES (?1, ?1)", params![t as i64]).map_err(|e| e.to_string())?;
            Ok(c.last_insert_rowid())
        }) {
            Ok(id) => {
                tr.active = Some(Active { id, started: t, people: BTreeSet::new(), meeting: false, last_snap: Instant::now() });
                crate::diag::event("memory", json!({"action": "session_start", "sessions": 1, "ms": 0}));
            }
            Err(e) => crate::diag::event("memory", json!({"action": "open_error", "err": e, "sessions": 0, "ms": 0})),
        }
    }
    if let Some(a) = tr.active.as_mut() {
        a.meeting |= crate::meeting::is_active();
    }
}

/// Speaker label seen in the live transcript (names only, never text).
pub fn note_speaker(label: &str) {
    if let Some(a) = TR.lock().active.as_mut() {
        if a.people.len() < 40 {
            a.people.insert(label.trim().to_string());
        }
    }
}

fn gather(st: &Arc<AppState>, a: &Active, ended: u64) -> Input {
    let t = st.transcript.lock(); // lock order: transcript, then summary
    let rl: Vec<crate::condense::RLine> = t.iter().map(|l| crate::condense::RLine { wall: l.wall, label: l.speaker.clone().unwrap_or_else(|| l.who.to_string()), text: l.text.clone() }).collect();
    let mut people = a.people.clone();
    for l in t.iter() {
        if let Some(s) = &l.speaker {
            people.insert(s.clone());
        }
    }
    Input {
        started: a.started,
        ended,
        participants: people.into_iter().collect(),
        running_summary: st.summary.lock().clone(),
        lines: crate::condense::render_lines(&rl),
        user: st.settings.lock().user_name.clone(),
        meeting: a.meeting,
    }
}

fn summariser(st: &Arc<AppState>, timeout_s: u64) -> impl Fn(&str) -> Result<String, String> {
    let budget = st.settings.lock().budget_usd;
    move |p: &str| haiku(p, budget, timeout_s)
}

/// End the live session: final summary, store, then clear the transcript and running summary.
pub fn end_session(st: &Arc<AppState>, timeout_s: u64) {
    let Some(a) = TR.lock().active.take() else { return };
    let t0 = Instant::now();
    let input = gather(st, &a, now());
    let stored = match open() {
        Ok(c) => {
            let ok = store(&c, a.id, &input, true, &summariser(st, timeout_s));
            crate::diag::event("memory", json!({"action": if ok { "session_end" } else { "session_empty" }, "sessions": count(&c), "ms": t0.elapsed().as_millis()}));
            ok
        }
        Err(_) => false,
    };
    let _ = stored;
    let f = *st.flags.lock();
    if !(f.mic || f.sys || f.screen || f.camera || f.files) {
        let mut t = st.transcript.lock();
        t.clear();
        st.summary.lock().clear();
    }
}

fn snapshot(st: &Arc<AppState>) {
    let a = {
        let mut tr = TR.lock();
        let Some(a) = tr.active.as_mut() else { return };
        a.last_snap = Instant::now();
        a.clone()
    }; // TR is released before gather (lock order: transcript, then TR)
    let (id, input) = (a.id, gather(st, &a, now()));
    let t0 = Instant::now();
    if let Ok(c) = open() {
        let ok = store(&c, id, &input, false, &summariser(st, 30));
        crate::diag::event("memory", json!({"action": if ok { "snapshot" } else { "snapshot_empty" }, "sessions": count(&c), "ms": t0.elapsed().as_millis()}));
    }
}

fn housekeeping(days: u32) {
    if let Some(c) = open_existing() {
        let t0 = Instant::now();
        fix_orphans_except_live(&c);
        let n = purge(&c, days, now());
        crate::diag::event("memory", json!({"action": "purge", "deleted": n, "sessions": count(&c), "ms": t0.elapsed().as_millis()}));
    }
}
fn fix_orphans_except_live(c: &Connection) {
    match TR.lock().active.as_ref().map(|a| a.id) {
        Some(id) => {
            let _ = c.execute("UPDATE sessions SET ended_at = updated_at WHERE ended_at IS NULL AND id != ?1", params![id]);
        }
        None => fix_orphans(c),
    }
}

fn tick(st: &Arc<AppState>) {
    let (on, days) = enabled(st);
    if !on {
        TR.lock().active = None;
        return;
    }
    let f = *st.flags.lock();
    if f.mic || f.sys || f.screen || f.camera || f.files {
        sense_changed(st); // starts a session after "forget everything" or a failed open
    }
    let (idle_over, snap_due, purge_due) = {
        let mut tr = TR.lock();
        let idle = tr.off_since.map(|t| t.elapsed() >= IDLE_END).unwrap_or(false) && tr.active.is_some();
        let snap = tr.active.as_ref().map(|a| a.last_snap.elapsed() >= SNAPSHOT_EVERY).unwrap_or(false);
        let purge = tr.last_purge.map(|t| t.elapsed() >= DAILY).unwrap_or(true);
        if purge {
            tr.last_purge = Some(Instant::now());
        }
        (idle, snap, purge)
    };
    if idle_over {
        end_session(st, 60);
    } else if snap_due {
        snapshot(st);
    }
    if purge_due {
        housekeeping(days);
    }
}

/// App exit: store the live session (short network timeout so quitting stays quick).
pub fn shutdown(st: &Arc<AppState>) {
    if enabled(st).0 {
        end_session(st, 8);
    }
}

/// Starts the (tiny, mostly sleeping) session ticker. Startup cleanup runs here, synchronously, only if the file exists.
pub fn spawn(st: Arc<AppState>) {
    let (on, days) = enabled(&st);
    if on {
        housekeeping(days);
        TR.lock().last_purge = Some(Instant::now());
    }
    let _ = std::thread::Builder::new().name("memory".into()).stack_size(1 << 20).spawn(move || loop {
        std::thread::sleep(Duration::from_secs(30));
        tick(&st);
    });
}

// ---------------------------------------------------------------- panel commands

#[tauri::command]
pub fn memory_info() -> serde_json::Value {
    let Some(c) = open_existing() else { return json!({"count": 0, "sessions": []}) };
    let live = TR.lock().active.as_ref().map(|a| a.id).unwrap_or(-1);
    let mut list = vec![];
    if let Ok(mut st) = c.prepare("SELECT id, started_at, title, participants, summary FROM sessions WHERE id != ?1 AND summary != '' ORDER BY started_at DESC LIMIT 300") {
        if let Ok(rows) = st.query_map(params![live], |r| Ok(json!({"id": r.get::<_, i64>(0)?, "started": r.get::<_, i64>(1)?, "title": r.get::<_, String>(2)?, "people": r.get::<_, String>(3)?}))) {
            list = rows.flatten().collect();
        }
    }
    json!({"count": list.len(), "sessions": list})
}

#[tauri::command]
pub fn memory_delete(id: i64) -> Result<(), String> {
    let c = open_existing().ok_or("no memory yet")?;
    c.execute("DELETE FROM sessions WHERE id = ?1", params![id]).map_err(|e| e.to_string())?;
    crate::diag::event("memory", json!({"action": "delete_one", "sessions": count(&c), "ms": 0}));
    Ok(())
}

/// Forget everything: drop the live session and delete the database file (no free pages left behind).
#[tauri::command]
pub fn memory_forget_all() -> Result<(), String> {
    TR.lock().active = None;
    if let Some(p) = db_path() {
        for ext in ["", "-journal", "-wal", "-shm"] {
            let f = PathBuf::from(format!("{}{ext}", p.display()));
            if f.exists() {
                std::fs::remove_file(&f).map_err(|e| e.to_string())?;
            }
        }
    }
    crate::diag::event("memory", json!({"action": "forget_all", "sessions": 0, "ms": 0}));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utc_of(y: i64, m: i64, d: i64, h: i64, mi: i64, off: i64) -> u64 {
        (days_from_civil(y, m, d) * 86_400 + h * 3600 + mi * 60 - off) as u64
    }
    // 2026-12-20 is a Sunday
    fn now_sun(off: i64) -> u64 {
        utc_of(2026, 12, 20, 10, 0, off)
    }

    #[test]
    fn civil_roundtrip() {
        assert_eq!(civil_from_days(days_from_civil(2026, 12, 20)), (2026, 12, 20));
        assert_eq!(weekday(days_from_civil(2026, 12, 20)), 6);
        assert_eq!(weekday(0), 3); // 1970-01-01 Thursday
    }

    #[test]
    fn ranges_local_time() {
        for off in [0i64, 19_800, -28_800] {
            let n = now_sun(off);
            let day = |y, m, d| utc_of(y, m, d, 0, 0, off);
            assert_eq!(parse_range("what did Priya commit to yesterday", n, off), Some((day(2026, 12, 19), day(2026, 12, 20))));
            assert_eq!(parse_range("what did we decide in Thursday's call", n, off), Some((day(2026, 12, 17), day(2026, 12, 18))));
            assert_eq!(parse_range("anything from Monday?", n, off), Some((day(2026, 12, 14), day(2026, 12, 15))));
            assert_eq!(parse_range("what about Sunday", n, off), Some((day(2026, 12, 13), day(2026, 12, 14)))); // today's weekday = a week ago
            assert_eq!(parse_range("what did Priya commit to last week", n, off), Some((day(2026, 12, 7), day(2026, 12, 14))));
            assert_eq!(parse_range("Thursday last week", n, off), Some((day(2026, 12, 10), day(2026, 12, 11))));
            assert_eq!(parse_range("3 days ago we talked", n, off), Some((day(2026, 12, 17), day(2026, 12, 18))));
            assert_eq!(parse_range("earlier today", n, off), Some((day(2026, 12, 20), n + 1)));
            assert_eq!(parse_range("this week", n, off), Some((day(2026, 12, 14), n + 1)));
            assert_eq!(parse_range("what is on the screen", n, off), None);
            assert_eq!(parse_range("what is the plan today", n, off), None);
        }
        // a moment late on Saturday in UTC is already Sunday morning in IST: "yesterday" must mean Saturday there
        let off = 19_800;
        let n = utc_of(2026, 12, 20, 1, 0, off); // 01:00 local Sunday (= Saturday 19:30 UTC)
        assert_eq!(parse_range("yesterday", n, off), Some((utc_of(2026, 12, 19, 0, 0, off), utc_of(2026, 12, 20, 0, 0, off))));
    }

    #[test]
    fn triggers() {
        let names = vec!["Priya Sharma".to_string(), "Kubernetes".to_string()];
        for q in [
            "what did Priya commit to last week?",
            "what did we decide about the budget in Thursday's call",
            "what did Dan say",
            "summarise the previous call",
            "did we agree on the date",
            "remind me what we said last time",
            "any update on kubernetes",
            "what happened earlier today",
            "tell me about priya",
        ] {
            assert!(is_past_query(q, 0, &names), "{q}");
        }
        for q in ["what is on my screen", "summarise this page", "explain this error", "what is the plan today", "make this shorter"] {
            assert!(!is_past_query(q, 0, &names), "{q}");
        }
        assert_eq!(glossary_names("Priya Sharma, Acme;\nOk"), vec!["Priya Sharma".to_string(), "Acme".to_string()]);
    }

    #[test]
    fn keywords_and_fts() {
        let k = keywords("What did Priya commit to last week about the budget?");
        assert_eq!(k, vec!["priya", "commit", "budget"]);
        assert_eq!(fts_query(&k), "\"priya\"* OR \"commit\"* OR \"budget\"*");
        assert!(keywords("what did we decide yesterday").contains(&"decide".to_string()));
        assert!(keywords("Monday call").is_empty());
        assert_eq!(fts_query(&["a\"b".to_string()]), "\"ab\"*");
    }

    fn mem() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        init(&c).unwrap();
        c
    }
    fn put(c: &Connection, start: u64, title: &str, who: &str, sum: &str) -> i64 {
        c.execute(
            "INSERT INTO sessions(started_at, ended_at, updated_at, title, summary, participants) VALUES (?1, ?2, ?2, ?3, ?4, ?5)",
            params![start as i64, start as i64 + 1800, title, sum, who],
        )
        .unwrap();
        c.last_insert_rowid()
    }

    #[test]
    fn search_filters_and_ranks() {
        let c = mem();
        let thu = utc_of(2026, 12, 17, 14, 0, 0);
        let mon = utc_of(2026, 12, 14, 9, 0, 0);
        let a = put(&c, thu, "Budget review", "Priya, Dan", "Decisions: cut cloud spend by 10 percent. Priya will send the revised budget by Friday.");
        let b = put(&c, mon, "Sprint planning", "Dan", "Planned the sprint. Budget not discussed in detail; hiring paused.");
        let n = now_sun(0);
        // keyword only: both mention budget, Priya's session ranks first
        let h = search(&c, &keywords("what did Priya commit to about the budget"), None, false, None);
        assert!(h.iter().any(|x| x.id == a) && h.len() == 2); // results are shown chronologically
        assert_eq!(search(&c, &keywords("priya"), None, false, None).iter().map(|x| x.id).collect::<Vec<_>>(), vec![a]);
        // date filter narrows to Thursday
        let day = |d| utc_of(2026, 12, d, 0, 0, 0);
        let h = search(&c, &keywords("budget"), Some((day(17), day(18))), false, None);
        assert_eq!(h.iter().map(|x| x.id).collect::<Vec<_>>(), vec![a]);
        // date only (no keyword hit): falls back to the range
        let h = search(&c, &keywords("what did we discuss"), Some((day(14), day(15))), false, None);
        assert_eq!(h.iter().map(|x| x.id).collect::<Vec<_>>(), vec![b]);
        // keyword miss without a time word: nothing (no noise added)
        assert!(search(&c, &keywords("kubernetes"), None, false, None).is_empty());
        // "last time": most recent session; the live session is excluded
        assert_eq!(search(&c, &[], None, true, None).first().map(|x| x.id), Some(a));
        assert_eq!(search(&c, &[], None, true, Some(a)).first().map(|x| x.id), Some(b));
        let _ = n;
        // block text fits the budget and is labelled
        let big = "x".repeat(20_000);
        for i in 0..5 {
            put(&c, thu + i, "Big", "P", &format!("budget {big}"));
        }
        let hits = search(&c, &keywords("budget"), None, false, None);
        assert!(hits.len() <= RECALL_MAX);
        let blk = format_hits(&hits, 0).unwrap();
        assert!(blk.chars().count() <= RECALL_CHARS + 200, "{}", blk.chars().count());
        assert!(blk.contains("[Memory:") && blk.contains("2026-12-17"));
        assert!(format_hits(&[], 0).is_none());
    }

    #[test]
    fn retention_and_delete_keep_fts_in_sync() {
        let c = mem();
        let t = utc_of(2026, 12, 20, 0, 0, 0);
        put(&c, t - 100 * 86_400, "Old", "A", "ancient zebra notes");
        let keep = put(&c, t - 10 * 86_400, "Recent", "B", "recent zebra notes");
        assert_eq!(purge(&c, 90, t), 1);
        assert_eq!(count(&c), 1);
        let h = search(&c, &keywords("zebra"), None, false, None);
        assert_eq!(h.iter().map(|x| x.id).collect::<Vec<_>>(), vec![keep]);
        c.execute("DELETE FROM sessions WHERE id = ?1", params![keep]).unwrap();
        assert!(search(&c, &keywords("zebra"), None, false, None).is_empty());
        // update keeps the index current
        let id = put(&c, t, "T", "", "alpha");
        c.execute("UPDATE sessions SET summary = 'omega' WHERE id = ?1", params![id]).unwrap();
        assert!(search(&c, &keywords("alpha"), None, false, None).is_empty());
        assert_eq!(search(&c, &keywords("omega"), None, false, None).len(), 1);
    }

    fn input(running: &str, lines: &str) -> Input {
        Input { started: utc_of(2026, 12, 17, 14, 0, 0), ended: utc_of(2026, 12, 17, 14, 45, 0), participants: vec!["Priya".into()], running_summary: running.into(), lines: lines.into(), user: "Ankit".into(), meeting: true }
    }

    #[test]
    fn parse_summary_header() {
        let (t, w, b) = parse_summary("TITLE: Budget review with the whole finance team for next year\nWHO: Priya, Dan, none\n\nDecisions\n- cut spend");
        assert_eq!(t, "Budget review with the whole finance team for");
        assert_eq!(w, vec!["Priya", "Dan"]);
        assert!(b.starts_with("Decisions") && !b.contains("TITLE"));
        let (t, w, b) = parse_summary("just text");
        assert!(t.is_empty() && w.is_empty() && b == "just text");
    }

    #[test]
    fn store_with_stub_summariser_and_fallbacks() {
        let c = mem();
        let id = c.execute("INSERT INTO sessions(started_at, updated_at) VALUES (1, 1)", []).map(|_| c.last_insert_rowid()).unwrap();
        let stub = |p: &str| -> Result<String, String> {
            assert!(p.contains("Priya") && p.contains("Remaining transcript lines"));
            Ok("TITLE: Budget review\nWHO: Priya, Dan\n- Priya commits to the revised budget by Friday".into())
        };
        assert!(store(&c, id, &input("", "[14:01:00 Priya] hello"), true, &stub));
        let (title, sum, who, ended): (String, String, String, Option<i64>) =
            c.query_row("SELECT title, summary, participants, ended_at FROM sessions WHERE id=?1", params![id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap();
        assert_eq!(title, "Budget review");
        assert!(sum.starts_with("Date: Thu 2026-12-17 14:00-14:45") && sum.contains("revised budget"));
        assert_eq!(who, "Dan, Priya");
        assert!(ended.is_some());
        assert_eq!(search(&c, &keywords("Priya budget"), None, false, None).len(), 1);

        // summariser failure: running summary stored as-is
        let id2 = c.execute("INSERT INTO sessions(started_at, updated_at) VALUES (2, 2)", []).map(|_| c.last_insert_rowid()).unwrap();
        let fail = |_: &str| -> Result<String, String> { Err("network".into()) };
        assert!(store(&c, id2, &input("- running point", "[14:02:00 Me] x"), true, &fail));
        let s2: String = c.query_row("SELECT summary FROM sessions WHERE id=?1", params![id2], |r| r.get(0)).unwrap();
        assert!(s2.contains("- running point"));

        // snapshot keeps the session open (ended_at NULL)
        let id3 = c.execute("INSERT INTO sessions(started_at, updated_at) VALUES (3, 3)", []).map(|_| c.last_insert_rowid()).unwrap();
        assert!(store(&c, id3, &input("", "[14:03:00 Me] y"), false, &stub));
        let e3: Option<i64> = c.query_row("SELECT ended_at FROM sessions WHERE id=?1", params![id3], |r| r.get(0)).unwrap();
        assert!(e3.is_none());

        // empty session is removed, nothing stored
        let id4 = c.execute("INSERT INTO sessions(started_at, updated_at) VALUES (4, 4)", []).map(|_| c.last_insert_rowid()).unwrap();
        assert!(!store(&c, id4, &input("", ""), true, &stub));
        assert_eq!(c.query_row::<i64, _, _>("SELECT COUNT(*) FROM sessions WHERE id=?1", params![id4], |r| r.get(0)).unwrap(), 0);

        // orphans (crashed sessions) get an end time
        fix_orphans(&c);
        assert_eq!(c.query_row::<i64, _, _>("SELECT COUNT(*) FROM sessions WHERE ended_at IS NULL", [], |r| r.get(0)).unwrap(), 0);
    }

    #[test]
    fn file_roundtrip_and_forget() {
        let dir = std::env::temp_dir().join(format!("adsum-mem-test-{}", std::process::id()));
        let p = dir.join("memory.db");
        {
            let c = open_at(&p).unwrap();
            put(&c, 100, "T", "P", "secret-ish summary");
        }
        assert!(p.exists());
        let c = open_at(&p).unwrap();
        assert_eq!(count(&c), 1);
        drop(c);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
