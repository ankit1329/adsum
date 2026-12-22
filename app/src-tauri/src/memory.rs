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
CREATE VIRTUAL TABLE IF NOT EXISTS sessions_fts USING fts5(title, summary, participants, content='sessions', content_rowid='id', tokenize='porter unicode61 remove_diacritics 2');
CREATE TRIGGER IF NOT EXISTS s_ai AFTER INSERT ON sessions BEGIN
  INSERT INTO sessions_fts(rowid,title,summary,participants) VALUES (new.id,new.title,new.summary,new.participants); END;
CREATE TRIGGER IF NOT EXISTS s_ad AFTER DELETE ON sessions BEGIN
  INSERT INTO sessions_fts(sessions_fts,rowid,title,summary,participants) VALUES ('delete',old.id,old.title,old.summary,old.participants); END;
CREATE TRIGGER IF NOT EXISTS s_au AFTER UPDATE ON sessions BEGIN
  INSERT INTO sessions_fts(sessions_fts,rowid,title,summary,participants) VALUES ('delete',old.id,old.title,old.summary,old.participants);
  INSERT INTO sessions_fts(rowid,title,summary,participants) VALUES (new.id,new.title,new.summary,new.participants); END;
CREATE TABLE IF NOT EXISTS chats(
  id INTEGER PRIMARY KEY, session_id INTEGER NOT NULL, ts INTEGER NOT NULL, role TEXT NOT NULL, text TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS chats_ts ON chats(ts);
CREATE VIRTUAL TABLE IF NOT EXISTS chats_fts USING fts5(text, content='chats', content_rowid='id', tokenize='porter unicode61 remove_diacritics 2');
CREATE TRIGGER IF NOT EXISTS c_ai AFTER INSERT ON chats BEGIN
  INSERT INTO chats_fts(rowid,text) VALUES (new.id,new.text); END;
CREATE TRIGGER IF NOT EXISTS c_ad AFTER DELETE ON chats BEGIN
  INSERT INTO chats_fts(chats_fts,rowid,text) VALUES ('delete',old.id,old.text); END;
";

fn init(c: &Connection) -> rusqlite::Result<()> {
    // FTS indexes created before the porter tokenizer are dropped and rebuilt from the content tables
    let mut rebuild: Vec<&str> = vec![];
    for t in ["sessions_fts", "chats_fts"] {
        let sql: Option<String> = c.query_row("SELECT sql FROM sqlite_master WHERE name = ?1", params![t], |r| r.get(0)).ok();
        if sql.map(|s| !s.contains("porter")).unwrap_or(false) {
            c.execute_batch(&format!("DROP TABLE {t}"))?;
            rebuild.push(t);
        }
    }
    c.execute_batch(SCHEMA)?;
    for t in rebuild {
        c.execute_batch(&format!("INSERT INTO {t}({t}) VALUES('rebuild')"))?;
    }
    // chats.chat groups the rows of one saved chat (history view); 0 = saved before the column existed
    let has: bool = c.prepare("SELECT 1 FROM pragma_table_info('chats') WHERE name = 'chat'")?.exists([])?;
    if !has {
        c.execute_batch("ALTER TABLE chats ADD COLUMN chat INTEGER NOT NULL DEFAULT 0")?;
    }
    Ok(())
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
    let _ = c.execute("DELETE FROM chats WHERE ts < ?1", params![cutoff]);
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
    "did you", "you told", "you said", "you tell", "we talked", "i asked", "i told you",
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

const STOP: [&str; 62] = [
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
    let kw = keywords(question);
    let range = parse_range(question, now(), off);
    let hits = search(&c, &kw, range, latest, exclude);
    let chats = search_chats(&c, &kw, range, off);
    let out = match (format_hits(&hits, off), chats) {
        (Some(a), Some(b)) => Some(format!("{a}\n\n{b}")),
        (a, b) => a.or(b),
    };
    crate::diag::event("memory", json!({"action": "recall", "sessions": hits.len(), "ms": t0.elapsed().as_millis()}));
    out
}

const CHAT_RECALL_CHARS: usize = 3_000;
const CHAT_EACH: usize = 600;

/// Earlier chat Q&A (text only) matching the keywords (and the time range if the question names one).
/// Each matching row is shown with its partner turn (question <-> answer).
pub fn search_chats(c: &Connection, kw: &[String], range: Option<(u64, u64)>, off: i64) -> Option<String> {
    if kw.is_empty() {
        return None;
    }
    let (lo, hi) = range.map(|(a, b)| (a as i64, b as i64)).unwrap_or((0, i64::MAX));
    let mut ids: Vec<i64> = vec![];
    let sql = "SELECT ch.id, ch.role FROM chats_fts JOIN chats ch ON ch.id = chats_fts.rowid WHERE chats_fts MATCH ?1 AND ch.ts >= ?2 AND ch.ts < ?3 ORDER BY bm25(chats_fts) LIMIT 4";
    if let Ok(mut st) = c.prepare(sql) {
        if let Ok(rows) = st.query_map(params![fts_query(kw), lo, hi], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))) {
            for (id, role) in rows.flatten() {
                for x in if role == "user" { [id, id + 1] } else { [id - 1, id] } {
                    if !ids.contains(&x) {
                        ids.push(x);
                    }
                }
            }
        }
    }
    if ids.is_empty() {
        return None;
    }
    ids.sort();
    let mut out = String::from("[Memory: earlier chat with the assistant, retrieved for this question; times are local]\n");
    for id in ids {
        let row = c.query_row("SELECT ts, role, text FROM chats WHERE id = ?1", params![id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)));
        if let Ok((ts, role, text)) = row {
            if out.chars().count() > CHAT_RECALL_CHARS {
                break;
            }
            let t: String = text.chars().take(CHAT_EACH).collect();
            out += &format!("[{}] {}: {}\n", local_label(ts, None, off), if role == "user" { "User" } else { "Assistant" }, t);
        }
    }
    Some(out.trim_end().to_string())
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
    /// The user's questions and Adsum's answers during the session (text only).
    pub chat: String,
}

const SYSTEM: &str = "You write the permanent memory record of a work session from a speech-recognition transcript (it may misspell names) and a running summary. \
Output exactly: first line `TITLE: <at most 8 words>`, second line `WHO: <comma-separated people who took part, using names where known>`, third line `KEYWORDS: <8 to 15 topic words people might later search for, including obvious synonyms and related words, for example budget, cost, spend, pricing>`, then terse bullet points under these headings, \
leaving out any heading with nothing under it: Key points, Decisions, Action items (owner - task - due date if said), Numbers (figures, dates, amounts), Open questions. \
Keep who said or committed to what. Drop filler and small talk. Under 500 words. Do not invent anything.";

fn prompt(i: &Input) -> String {
    let off = crate::condense::utc_offset_secs();
    format!(
        "Session: {} (local, {}){}\nSpeaker labels seen: {}. The user is{} (label Me).\n\nRunning summary so far:\n{}\n\nRemaining transcript lines:\n{}\n\nChat between the user and the assistant during this session (questions asked and answers given; also record what was asked and answered):\n{}",
        local_label(i.started as i64, Some(i.ended as i64), off),
        crate::condense::offset_label(),
        if i.meeting { ", a Teams meeting" } else { "" },
        if i.participants.is_empty() { "(none)".to_string() } else { i.participants.join(", ") },
        if i.user.is_empty() { " the speaker".to_string() } else { format!(" {}", i.user) },
        if i.running_summary.trim().is_empty() { "(none)" } else { i.running_summary.trim() },
        if i.lines.trim().is_empty() { "(none)" } else { i.lines.trim() },
        if i.chat.trim().is_empty() { "(none)" } else { i.chat.trim() },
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
        "model": crate::condense::HAIKU, "max_tokens": 1500, "thinking": {"type": "disabled"}, "output_config": {"effort": "low"}, "system": SYSTEM,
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

const UNAVAILABLE: &str = "(Summary unavailable: it could not be generated.)";

/// Summarise `i` and write it into session `id` (ended or snapshot). On summariser failure a summary already
/// stored by an earlier snapshot is kept; failing that the running summary is stored as-is.
/// Returns false when there was nothing worth storing (row removed if `final_`).
pub fn store(c: &Connection, id: i64, i: &Input, final_: bool, summarise: &dyn Fn(&str) -> Result<String, String>) -> bool {
    let empty = i.running_summary.trim().is_empty() && i.lines.trim().is_empty() && i.chat.trim().is_empty();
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
                let kept: String = c.query_row("SELECT summary FROM sessions WHERE id = ?1", params![id], |r| r.get(0)).unwrap_or_default();
                if !kept.is_empty() && !kept.contains(UNAVAILABLE) {
                    let _ = c.execute("UPDATE sessions SET ended_at = ?2, updated_at = ?3 WHERE id = ?1", params![id, if final_ { Some(i.ended as i64) } else { None }, i.ended as i64]);
                    return true;
                }
                body = if i.running_summary.trim().is_empty() { UNAVAILABLE.into() } else { i.running_summary.trim().to_string() };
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
    /// the retention setting the last purge used
    last_days: u32,
}
static TR: Mutex<Tracker> = Mutex::new(Tracker { active: None, off_since: None, last_purge: None, last_days: 0 });
static STATE: std::sync::OnceLock<Arc<AppState>> = std::sync::OnceLock::new();

/// A finished session whose summary could not be generated. Held in memory only (it carries transcript lines,
/// which are never written to disk) and retried while the app runs.
struct Retry {
    id: i64,
    input: Input,
    tries: u32,
    at: Instant,
}
static RETRY: Mutex<Vec<Retry>> = Mutex::new(Vec::new());
const RETRY_EVERY: Duration = Duration::from_secs(900);
const RETRY_TRIES: u32 = 8;
const RETRY_KEEP: usize = 5;

fn queue_retry(r: Retry) {
    let mut q = RETRY.lock();
    q.push(r);
    while q.len() > RETRY_KEEP {
        q.remove(0);
    }
}

/// `store`, also saying whether the summariser failed.
fn store_tracked(c: &Connection, id: i64, i: &Input, final_: bool, summarise: &dyn Fn(&str) -> Result<String, String>) -> (bool, bool) {
    let failed = std::cell::Cell::new(false);
    let stored = store(c, id, i, final_, &|p: &str| {
        let r = summarise(p);
        failed.set(r.is_err());
        r
    });
    (stored, failed.get())
}

fn retry_failed(st: &Arc<AppState>) {
    let due = {
        let mut q = RETRY.lock();
        q.iter().position(|r| r.at.elapsed() >= RETRY_EVERY).map(|i| q.remove(i))
    };
    let Some(mut r) = due else { return };
    let Ok(c) = open() else { return queue_retry(r) };
    // the session may have been deleted (and its id reused) since
    if c.query_row("SELECT 1 FROM sessions WHERE id = ?1 AND started_at = ?2", params![r.id, r.input.started as i64], |_| Ok(())).is_err() {
        return;
    }
    let (_, failed) = store_tracked(&c, r.id, &r.input, true, &summariser(st, 30));
    r.tries += 1;
    if failed && r.tries < RETRY_TRIES {
        r.at = Instant::now();
        queue_retry(r);
    }
}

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
    // tracked with memory off too: the idle end also clears the transcript and chat
    if any {
        tr.off_since = None;
    } else if tr.off_since.is_none() {
        tr.off_since = Some(Instant::now());
    }
    if !on {
        tr.active = None;
        return;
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
    // autopilot's low-value lines are never summarised into memory
    let rl: Vec<crate::condense::RLine> = t.iter().filter(|l| !l.low).map(|l| crate::condense::RLine { wall: l.wall, label: l.speaker.clone().unwrap_or_else(|| l.who.to_string()), text: l.text.clone() }).collect();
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
        chat: crate::thread::render_qa(&crate::thread::qa(st)),
    }
}

/// Store a chat's Q&A (text only) under `session_id` (0 = no live session).
pub fn save_chat_rows(c: &Connection, session_id: i64, qa: &[(u64, String, String)]) {
    for (ts_ms, role, text) in qa {
        let chat = qa.first().map(|q| q.0 as i64).unwrap_or(0); // first turn's ms timestamp: one id per saved chat
        let _ = c.execute("INSERT INTO chats(session_id, ts, role, text, chat) VALUES (?1, ?2, ?3, ?4, ?5)", params![session_id, (*ts_ms / 1000) as i64, role, text, chat]);
    }
}

/// Save the current thread's Q&A to memory.db (when memory is on). Returns whether anything was stored.
pub fn save_chat(st: &Arc<AppState>) -> bool {
    if !enabled(st).0 {
        return false;
    }
    let qa = crate::thread::qa(st);
    if qa.is_empty() {
        return false;
    }
    let sid = TR.lock().active.as_ref().map(|a| a.id).unwrap_or(0);
    match open() {
        Ok(c) => {
            save_chat_rows(&c, sid, &qa);
            crate::diag::event("memory", json!({"action": "chat_saved", "turns": qa.len(), "sessions": count(&c), "ms": 0}));
            true
        }
        Err(_) => false,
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
    let input = gather(st, &a, now()); // includes the chat Q&A in the summary prompt
    let qa = crate::thread::qa(st);
    crate::thread::clear(st); // the chat ends with the session (its Q&A is stored below)
    if let Ok(c) = open() {
        let (ok, failed) = store_tracked(&c, a.id, &input, true, &summariser(st, timeout_s));
        if enabled(st).0 {
            save_chat_rows(&c, a.id, &qa);
        }
        crate::diag::event("memory", json!({"action": if ok { "session_end" } else { "session_empty" }, "sessions": count(&c), "ms": t0.elapsed().as_millis()}));
        if failed {
            queue_retry(Retry { id: a.id, input, tries: 0, at: Instant::now() });
        }
    }
    let f = *st.flags.lock();
    if !(f.mic || f.sys || f.screen || f.camera || f.files) {
        let mut t = st.transcript.lock();
        t.clear();
        st.summary.lock().clear();
    }
}

fn snapshot(st: &Arc<AppState>) {
    let (id, input) = {
        let mut tr = TR.lock();
        let Some(a) = tr.active.as_mut() else { return };
        a.last_snap = Instant::now();
        let a = tr.active.as_ref().unwrap();
        (a.id, gather(st, a, now()))
    };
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

/// Nothing being answered, and no chat turn for as long as the idle limit: typing counts as activity.
fn chat_quiet(st: &Arc<AppState>) -> bool {
    !crate::ask::in_flight()
        && !crate::thread::awaiting_answer(st)
        && crate::thread::last_ts(st).map_or(true, |t| crate::thread::now_ms().saturating_sub(t) >= IDLE_END.as_millis() as u64)
}

/// Senses off and chat quiet for the idle limit: end the session, or with none just drop what is in memory.
fn end_idle(st: &Arc<AppState>) {
    if TR.lock().active.is_some() {
        end_session(st, 60);
        return;
    }
    crate::thread::save_and_clear(st); // saves only when memory is on
    st.transcript.lock().clear();
    st.summary.lock().clear();
}

fn tick(st: &Arc<AppState>) {
    let (on, days) = enabled(st);
    let f = *st.flags.lock();
    let any = f.mic || f.sys || f.screen || f.camera || f.files;
    if on && any {
        sense_changed(st); // starts a session after "forget everything" or a failed open
    }
    let (idle_over, snap_due, purge_due) = {
        let mut tr = TR.lock();
        if !on {
            tr.active = None;
        }
        if any {
            tr.off_since = None;
        } else if tr.off_since.is_none() {
            tr.off_since = Some(Instant::now());
        }
        let idle = tr.off_since.map(|t| t.elapsed() >= IDLE_END).unwrap_or(false);
        let snap = tr.active.as_ref().map(|a| a.last_snap.elapsed() >= SNAPSHOT_EVERY).unwrap_or(false);
        // retention applies to what is already stored, whether or not memory is on now
        let purge = tr.last_purge.map(|t| t.elapsed() >= DAILY).unwrap_or(true) || tr.last_days != days;
        if purge {
            tr.last_purge = Some(Instant::now());
            tr.last_days = days;
        }
        (idle, snap, purge)
    };
    if idle_over && chat_quiet(st) {
        end_idle(st);
    } else if snap_due {
        snapshot(st);
    }
    if purge_due {
        housekeeping(days);
    }
    if on {
        retry_failed(st);
    } else {
        RETRY.lock().clear();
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
    let _ = STATE.set(st.clone());
    let (_, days) = enabled(&st);
    housekeeping(days);
    {
        let mut tr = TR.lock();
        tr.last_purge = Some(Instant::now());
        tr.last_days = days;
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
    let _ = c.execute("DELETE FROM chats WHERE session_id = ?1", params![id]);
    *INDEX_CACHE.lock() = None;
    RETRY.lock().retain(|r| r.id != id);
    crate::diag::event("memory", json!({"action": "delete_one", "sessions": count(&c), "ms": 0}));
    Ok(())
}

/// Forget everything: drop the live session, the chat and transcript held in memory, and delete the database
/// file (no free pages left behind).
#[tauri::command]
pub fn memory_forget_all() -> Result<(), String> {
    TR.lock().active = None;
    RETRY.lock().clear();
    *INDEX_CACHE.lock() = None;
    if let Some(st) = STATE.get() {
        crate::ask::cancel();
        crate::thread::clear(st);
        st.transcript.lock().clear();
        st.summary.lock().clear();
    }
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
        Input { started: utc_of(2026, 12, 17, 14, 0, 0), ended: utc_of(2026, 12, 17, 14, 45, 0), participants: vec!["Priya".into()], running_summary: running.into(), lines: lines.into(), user: "Ankit".into(), meeting: true, chat: String::new() }
    }

    #[test]
    fn chats_stored_searched_purged_and_fed_to_summary() {
        let c = mem();
        let t = utc_of(2026, 12, 20, 10, 0, 0);
        let day = utc_of(2026, 12, 19, 15, 0, 0);
        save_chat_rows(&c, 7, &[
            (day * 1000, "user".into(), "what is the penguin migration deadline".into()),
            (day * 1000 + 5, "assistant".into(), "The penguin migration is due Friday.".into()),
        ]);
        save_chat_rows(&c, 0, &[((t - 100 * 86_400) * 1000, "user".into(), "ancient penguin question".into())]);
        // found by keyword, with the answer paired in
        let out = search_chats(&c, &keywords("what did you tell me about penguin"), None, 0).unwrap();
        assert!(out.contains("User: what is the penguin migration deadline") && out.contains("Assistant: The penguin migration is due Friday"));
        // time range: yesterday finds it, a different day does not
        let y = parse_range("what did you tell me about penguin yesterday", t, 0);
        assert!(search_chats(&c, &keywords("penguin yesterday"), y, 0).is_some());
        assert!(search_chats(&c, &keywords("penguin"), Some((t, t + 100)), 0).is_none());
        // past-question detection for chat recall
        assert!(is_past_query("what did you tell me about penguin", 0, &[]));
        // retention follows memory_days
        purge(&c, 90, t);
        assert_eq!(c.query_row::<i64, _, _>("SELECT COUNT(*) FROM chats", [], |r| r.get(0)).unwrap(), 2);
        assert!(search_chats(&c, &keywords("ancient"), None, 0).is_none());
        // the chat is part of the summary prompt and keeps an otherwise empty session alive
        let mut i = input("", "");
        i.chat = "User: what is the deadline\nAssistant: Friday".into();
        assert!(prompt(&i).contains("User: what is the deadline"));
        let id = c.execute("INSERT INTO sessions(started_at, updated_at) VALUES (1, 1)", []).map(|_| c.last_insert_rowid()).unwrap();
        let stub = |p: &str| -> Result<String, String> {
            assert!(p.contains("Friday"));
            Ok("TITLE: Deadline\n- asked about deadline, answered Friday".into())
        };
        assert!(store(&c, id, &i, true, &stub));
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

        // a failed final summary keeps what an earlier one stored
        assert_eq!(store_tracked(&c, id, &input("- later", "[14:04:00 Me] z"), true, &fail), (true, true));
        let kept: String = c.query_row("SELECT summary FROM sessions WHERE id=?1", params![id], |r| r.get(0)).unwrap();
        assert!(kept.contains("revised budget") && !kept.contains("- later"));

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

// ---------------------------------------------------------------- model-driven recall (index + search_memory tool)

const INDEX_DAYS: u64 = 14;
const INDEX_CHARS: usize = 1_600; // ~400 tokens
const TOOL_CHARS: usize = 12_000; // ~3,000 tokens

static INDEX_CACHE: Mutex<Option<(String, String)>> = Mutex::new(None);

pub fn has_data() -> bool {
    open_existing()
        .map(|c| count(&c) > 0 || c.query_row("SELECT COUNT(*) FROM chats", [], |r| r.get::<_, i64>(0)).unwrap_or(0) > 0)
        .unwrap_or(false)
}

/// Pure formatting of the index block (deterministic: same rows -> identical text). Rows are (started, title, participants), oldest first.
pub fn format_index(rows: &[(i64, String, String)], off: i64) -> String {
    let head = "Memory: you can look up earlier sessions and chats with the search_memory tool. Recent sessions (last 14 days, local dates) are listed below; use search_memory whenever the question depends on an earlier session or chat that is not in the current context (references like \"as discussed\", \"the pricing thing\", \"where we left off\", or older topics), and do not guess about them.\n";
    let mut lines: Vec<String> = vec![];
    for (started, title, people) in rows {
        let (y, m, d) = civil_from_days((started + off).div_euclid(86_400));
        let t: String = title.chars().take(70).collect();
        let p: Vec<&str> = people.split(',').map(|s| s.trim()).filter(|s| !s.is_empty()).take(3).collect();
        let mut l = format!("- {y:04}-{m:02}-{d:02}: {}", if t.is_empty() { "(untitled)" } else { &t });
        if !p.is_empty() {
            l += &format!(" ({})", p.join(", "));
        }
        lines.push(l);
    }
    // keep the newest lines that fit
    let mut used = head.chars().count();
    let mut keep = 0;
    for l in lines.iter().rev() {
        used += l.chars().count() + 1;
        if used > INDEX_CHARS {
            break;
        }
        keep += 1;
    }
    let body = if lines.is_empty() { "(no sessions in the last 14 days)".to_string() } else { lines[lines.len() - keep..].join("\n") };
    format!("{head}{body}")
}

/// Index text for the cacheable system block; rebuilt only when a session was added or removed.
pub fn index_text(c: &Connection, now: u64, off: i64) -> String {
    let cutoff = now.saturating_sub(INDEX_DAYS * 86_400) as i64;
    let key: String = c
        .query_row(
            "SELECT COUNT(*) || ':' || COALESCE(MAX(id),0) || ':' || COALESCE(SUM(id),0) FROM sessions WHERE ended_at IS NOT NULL AND summary != '' AND ended_at >= ?1",
            params![cutoff],
            |r| r.get(0),
        )
        .unwrap_or_default();
    if let Some((k, t)) = INDEX_CACHE.lock().as_ref() {
        if *k == key {
            return t.clone();
        }
    }
    let mut rows: Vec<(i64, String, String)> = vec![];
    if let Ok(mut st) = c.prepare("SELECT started_at, title, participants FROM sessions WHERE ended_at IS NOT NULL AND summary != '' AND ended_at >= ?1 ORDER BY started_at, id") {
        if let Ok(it) = st.query_map(params![cutoff], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))) {
            rows = it.flatten().collect();
        }
    }
    let t = format_index(&rows, off);
    *INDEX_CACHE.lock() = Some((key, t.clone()));
    t
}

/// The block for the request's system prompt, or None when there is nothing to search.
pub fn index_block() -> Option<String> {
    let c = open_existing()?;
    Some(index_text(&c, now(), crate::condense::utc_offset_secs()))
}

/// Cheap pre-fetch: only with strong signals (an explicit date word AND a known name); otherwise the model uses the tool.
pub fn prefetch(question: &str, glossary: &str) -> Option<String> {
    let c = open_existing()?;
    let off = crate::condense::utc_offset_secs();
    parse_range(question, now(), off)?;
    let mut names = glossary_names(glossary);
    if let Ok(mut st) = c.prepare("SELECT DISTINCT participants FROM sessions WHERE participants != '' ORDER BY started_at DESC LIMIT 200") {
        if let Ok(rows) = st.query_map([], |r| r.get::<_, String>(0)) {
            for p in rows.flatten() {
                names.extend(p.split(',').map(|s| s.trim().to_string()).filter(|s| s.len() >= 3));
            }
        }
    }
    if !name_in_question(question, &names) {
        return None;
    }
    drop(c);
    recall(question, glossary)
}

#[derive(Debug, PartialEq)]
pub struct ToolArgs {
    pub query: String,
    /// Model-supplied search terms (synonyms and related words), 1-8; OR-ed with prefix matching.
    pub terms: Vec<String>,
    pub from: Option<u64>,
    pub to: Option<u64>,
    pub kind: String,
}

fn parse_date(s: &str, off: i64) -> Result<u64, String> {
    let p: Vec<&str> = s.split('-').collect();
    let n: Vec<i64> = p.iter().filter_map(|x| x.parse().ok()).collect();
    if p.len() != 3 || n.len() != 3 || p[0].len() != 4 || !(1..=12).contains(&n[1]) || !(1..=31).contains(&n[2]) {
        return Err(format!("invalid date '{s}', expected YYYY-MM-DD"));
    }
    Ok((days_from_civil(n[0], n[1], n[2]) * 86_400 - off).max(0) as u64)
}

/// Validate the tool input against the schema {query: string, from?: date, to?: date, kind?: sessions|chats|both}.
pub fn parse_tool_args(v: &serde_json::Value, off: i64) -> Result<ToolArgs, String> {
    let o = v.as_object().ok_or("input must be a JSON object")?;
    let query = o.get("query").and_then(|q| q.as_str()).map(|q| q.trim().to_string()).unwrap_or_default();
    let mut terms: Vec<String> = vec![];
    match o.get("terms") {
        None | Some(serde_json::Value::Null) => {}
        Some(serde_json::Value::Array(a)) => {
            for t in a.iter().take(8) {
                let t = t.as_str().ok_or("'terms' must be an array of strings")?;
                let t: String = t.replace('"', " ").split_whitespace().collect::<Vec<_>>().join(" ").chars().take(40).collect();
                if t.chars().count() >= 2 && !terms.iter().any(|x| x.eq_ignore_ascii_case(&t)) {
                    terms.push(t);
                }
            }
        }
        Some(_) => return Err("'terms' must be an array of strings".into()),
    }
    if query.is_empty() && terms.is_empty() {
        return Err("provide 'terms' (1-8 search words including synonyms) or a 'query'; retry with one of them".into());
    }
    let date = |k: &str| -> Result<Option<u64>, String> {
        match o.get(k) {
            None | Some(serde_json::Value::Null) => Ok(None),
            Some(x) => parse_date(x.as_str().ok_or(format!("'{k}' must be a string YYYY-MM-DD"))?, off).map(Some),
        }
    };
    let (from, to) = (date("from")?, date("to")?);
    let kind = match o.get("kind").and_then(|k| k.as_str()) {
        None => "both".to_string(),
        Some(k @ ("sessions" | "chats" | "both")) => k.to_string(),
        Some(k) => return Err(format!("invalid kind '{k}', expected sessions, chats or both")),
    };
    Ok(ToolArgs { query, terms, from, to, kind })
}

/// Run the search_memory tool on a connection (testable core). `to` includes that whole day.
pub fn tool_search_in(c: &Connection, a: &ToolArgs, off: i64, exclude: Option<i64>) -> String {
    let range = match (a.from, a.to) {
        (None, None) => None,
        (f, t) => Some((f.unwrap_or(0), t.map(|t| t + 86_400).unwrap_or(u64::MAX / 2))),
    };
    // the model's terms (with synonyms) first, then keywords of the free-text query; OR-ed, prefix-matched, bm25-ranked
    let mut kw: Vec<String> = a.terms.iter().map(|t| t.to_lowercase()).collect();
    let mut extra = keywords(&a.query);
    if extra.is_empty() {
        extra = words(&a.query).into_iter().filter(|w| w.chars().count() >= 3).collect();
    }
    for k in extra {
        if !kw.contains(&k) {
            kw.push(k);
        }
    }
    kw.truncate(16);
    let mut parts: Vec<String> = vec![];
    if a.kind != "chats" {
        if let Some(s) = format_hits(&search(c, &kw, range, false, exclude), off) {
            parts.push(s);
        }
    }
    if a.kind != "sessions" {
        if let Some(s) = search_chats(c, &kw, range, off) {
            parts.push(s);
        }
    }
    if parts.is_empty() {
        return "No matching memory found. Try different keywords or a wider date range.".into();
    }
    let out = parts.join("\n\n");
    if out.chars().count() > TOOL_CHARS { out.chars().take(TOOL_CHARS).collect() } else { out }
}

pub fn tool_search(input: &serde_json::Value) -> Result<String, String> {
    let t0 = Instant::now();
    let off = crate::condense::utc_offset_secs();
    let a = parse_tool_args(input, off)?;
    let Some(c) = open_existing() else { return Ok("No memory stored yet.".into()) };
    let exclude = TR.lock().active.as_ref().map(|x| x.id);
    let out = tool_search_in(&c, &a, off, exclude);
    crate::diag::event("memory", json!({"action": "tool_search", "kind": a.kind, "chars": out.chars().count(), "ms": t0.elapsed().as_millis()}));
    Ok(out)
}

#[cfg(test)]
mod recall_tool_tests {
    use super::*;
    use serde_json::json;

    fn db(tag: &str) -> Connection {
        let p = std::env::temp_dir().join(format!("adsum-recall-{tag}-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&p);
        open_at(&p).unwrap()
    }
    fn add(c: &Connection, start: i64, title: &str, people: &str, summary: &str) {
        c.execute("INSERT INTO sessions(started_at, ended_at, updated_at, title, participants, summary) VALUES (?1, ?2, ?2, ?3, ?4, ?5)", params![start, start + 600, title, people, summary]).unwrap();
    }

    #[test]
    fn index_is_stable_and_bounded() {
        let c = db("index");
        *INDEX_CACHE.lock() = None;
        let now = 1_800_000_000u64;
        for i in 0..60 {
            add(&c, now as i64 - 3600 * (i + 1), &format!("Session {i} about a fairly long pricing and roadmap topic"), "Priya, Dan, Lee, Mo", "s");
        }
        add(&c, now as i64 - 40 * 86_400, "Old one", "", "s");
        let a = index_text(&c, now, 0);
        let b = index_text(&c, now, 0);
        assert_eq!(a, b);
        assert!(a.chars().count() <= INDEX_CHARS + 20, "{}", a.chars().count());
        assert!(!a.contains("Old one") && !a.contains("Mo)"));
        assert!(a.contains("Session 0 ") && a.contains("(Priya, Dan, Lee)"));
        *INDEX_CACHE.lock() = None;
        assert_eq!(a, index_text(&c, now, 0)); // rebuilt from scratch: byte-identical
        add(&c, now as i64 - 10, "Brand new", "", "s");
        assert!(index_text(&c, now, 0).contains("Brand new"));
    }

    #[test]
    fn tool_args_validation() {
        let ok = parse_tool_args(&json!({"query":"pricing","from":"2026-12-01","kind":"chats"}), 0).unwrap();
        assert_eq!((ok.query.as_str(), ok.kind.as_str(), ok.from.is_some(), ok.to), ("pricing", "chats", true, None));
        assert_eq!(parse_tool_args(&json!({"query":"x"}), 0).unwrap().kind, "both");
        assert!(parse_tool_args(&json!({}), 0).is_err());
        assert!(parse_tool_args(&json!({"query":"  "}), 0).is_err());
        assert!(parse_tool_args(&json!({"query":"x","kind":"all"}), 0).is_err());
        assert!(parse_tool_args(&json!({"query":"x","from":"12/01/2026"}), 0).is_err());
        assert!(parse_tool_args(&json!("x"), 0).is_err());
    }

    #[test]
    fn tool_search_finds_and_filters() {
        let c = db("search");
        let d = |day: i64| days_from_civil(2026, 12, day) * 86_400 + 36_000;
        add(&c, d(10), "Pricing review", "Priya", "Agreed the enterprise pricing tiers and discount policy.");
        add(&c, d(18), "Standup", "Dan", "Talked about the release schedule.");
        let a = parse_tool_args(&json!({"query":"pricing tiers","kind":"sessions"}), 0).unwrap();
        let r = tool_search_in(&c, &a, 0, None);
        assert!(r.contains("Pricing review") && !r.contains("Standup"));
        let a = parse_tool_args(&json!({"query":"pricing","from":"2026-12-15","to":"2026-12-19"}), 0).unwrap();
        assert!(!tool_search_in(&c, &a, 0, None).contains("Pricing review"));
        let a = parse_tool_args(&json!({"query":"zzzz"}), 0).unwrap();
        assert!(tool_search_in(&c, &a, 0, None).starts_with("No matching"));
    }

    #[test]
    fn porter_stemming_matches_word_forms() {
        let c = db("porter");
        add(&c, 1_800_000_000, "Costing review", "Priya", "We discussed costs and the costing model.");
        for q in ["cost", "costs", "costing"] {
            let a = parse_tool_args(&json!({"terms":[q]}), 0).unwrap();
            assert!(tool_search_in(&c, &a, 0, None).contains("Costing review"), "{q}");
        }
        // chats too: "budgets" matches "budgeting"
        save_chat_rows(&c, 0, &[(1_800_000_000_000, "user".into(), "how is the budgeting going".into())]);
        let a = parse_tool_args(&json!({"terms":["budgets"],"kind":"chats"}), 0).unwrap();
        assert!(tool_search_in(&c, &a, 0, None).contains("budgeting"));
    }

    #[test]
    fn or_of_terms_ranks_more_matches_first_and_finds_synonyms() {
        let c = db("orrank");
        add(&c, 1_800_000_000, "Alpha", "", "Reviewed the budget and the cost of the pricing tiers. KEYWORDS: budget, cost, spend, pricing");
        add(&c, 1_800_100_000, "Beta", "", "Only a lunch plan was discussed.");
        add(&c, 1_800_200_000, "Gamma", "", "The spend was mentioned briefly.");
        // the user said "costs", the summary only says "spend": the model's synonym terms bridge it
        let a = parse_tool_args(&json!({"terms":["costs","budget","spend","pricing"],"kind":"sessions"}), 0).unwrap();
        assert_eq!(a.terms.len(), 4);
        let r = tool_search_in(&c, &a, 0, None);
        assert!(r.contains("Gamma") && r.contains("Alpha") && !r.contains("Beta"));
        // sessions are listed oldest first for display, so check the ranking through search() order
        let kw: Vec<String> = a.terms.clone();
        let q = fts_query(&kw);
        assert!(q.contains(" OR ") && q.contains("\"spend\"*"));
        let first: String = c
            .query_row("SELECT s.title FROM sessions_fts JOIN sessions s ON s.id = sessions_fts.rowid WHERE sessions_fts MATCH ?1 ORDER BY bm25(sessions_fts) LIMIT 1", params![q], |r| r.get(0))
            .unwrap();
        assert_eq!(first, "Alpha");
    }

    #[test]
    fn terms_validation() {
        assert!(parse_tool_args(&json!({"terms":[]}), 0).is_err());
        assert!(parse_tool_args(&json!({"terms":"cost"}), 0).is_err());
        let a = parse_tool_args(&json!({"terms":["cost","Cost","\"x\"y","a"]}), 0).unwrap();
        assert_eq!(a.terms, vec!["cost", "x y"]);
        assert!(parse_tool_args(&json!({"query":"pricing"}), 0).is_ok());
    }

    #[test]
    fn old_fts_tables_are_migrated_to_porter() {
        let p = std::env::temp_dir().join(format!("adsum-recall-migrate-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&p);
        {
            let c = Connection::open(&p).unwrap();
            c.execute_batch(&SCHEMA.replace("porter unicode61", "unicode61")).unwrap();
            c.execute("INSERT INTO sessions(started_at, ended_at, updated_at, title, summary) VALUES (1, 2, 2, 'T', 'discussing costs')", []).unwrap();
        }
        let c = open_at(&p).unwrap();
        let sql: String = c.query_row("SELECT sql FROM sqlite_master WHERE name='sessions_fts'", [], |r| r.get(0)).unwrap();
        assert!(sql.contains("porter"));
        let n: i64 = c.query_row("SELECT COUNT(*) FROM sessions_fts WHERE sessions_fts MATCH 'cost'", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
    }
}
