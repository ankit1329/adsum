//! Session-transcript rendering (append-only, cache friendly) and background condensing with Haiku.
//!
//! Context layout for an ask: [system] -> [session context = summary + lines older than STABLE_AGE_S]
//! (cache breakpoint) -> [volatile: newest lines, screen, camera, files, question].
//! Lines are rendered with absolute local clock times so a rendered line never changes; the stable block
//! therefore only grows at its end between consecutive asks and the cached prefix keeps hitting.
use crate::AppState;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// Lines newer than this stay in the volatile (uncached) part of the request.
pub const STABLE_AGE_S: u64 = 60;
/// Condense once summary + lines exceed this many estimated tokens (~4 chars/token).
pub const CONDENSE_TOKENS: usize = 6000;
/// After condensing, roughly this many tokens of the newest raw lines are kept.
pub const KEEP_TOKENS: usize = 2000;
/// Hard cap on raw lines kept in memory (used when condensing is impossible, e.g. budget exhausted).
pub const CAP_TOKENS: usize = 10_000;
/// Running summary is kept below this many chars.
pub const SUMMARY_MAX_CHARS: usize = 6000;

pub const HAIKU: &str = "claude-haiku-5-5";

static SEQ: AtomicU64 = AtomicU64::new(1);
pub fn next_seq() -> u64 {
    SEQ.fetch_add(1, Ordering::Relaxed)
}

pub fn est_tokens(chars: usize) -> usize {
    chars.div_ceil(4)
}

pub fn wall_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Local UTC offset in seconds (east positive), measured once per process so rendered lines stay byte-stable.
/// Derived from GetLocalTime vs GetSystemTime. Tests render in UTC.
pub fn utc_offset_secs() -> i64 {
    static OFF: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    *OFF.get_or_init(|| {
        if cfg!(test) {
            return 0;
        }
        use windows::Win32::System::SystemInformation::{GetLocalTime, GetSystemTime};
        let (l, u) = unsafe { (GetLocalTime(), GetSystemTime()) };
        let mut d = (l.wHour as i64 * 60 + l.wMinute as i64) - (u.wHour as i64 * 60 + u.wMinute as i64);
        if d > 14 * 60 {
            d -= 24 * 60;
        } else if d < -12 * 60 {
            d += 24 * 60;
        }
        d * 60
    })
}

/// "UTC+05:30" style label for the session context header.
pub fn offset_label() -> String {
    let o = utc_offset_secs();
    let (sign, a) = if o < 0 { ('-', -o) } else { ('+', o) };
    format!("UTC{sign}{:02}:{:02}", a / 3600, a % 3600 / 60)
}

/// "HH:MM:SS" local wall-clock time for a unix timestamp.
pub fn clock(wall: u64) -> String {
    let s = (wall as i64 + utc_offset_secs()).rem_euclid(86400) as u64;
    format!("{:02}:{:02}:{:02}", s / 3600, s % 3600 / 60, s % 60)
}

/// A rendered transcript line (decoupled from the app's Line type so it is testable).
#[derive(Clone, Debug)]
pub struct RLine {
    pub wall: u64,
    pub label: String,
    pub text: String,
}

/// Deterministic rendering: no relative times, no reordering.
pub fn render_line(l: &RLine) -> String {
    format!("[{} {}] {}", clock(l.wall), l.label, l.text)
}

pub fn render_lines(lines: &[RLine]) -> String {
    lines.iter().map(render_line).collect::<Vec<_>>().join("\n")
}

/// Split into (stable session-context text, volatile recent-lines text).
/// Lines are in arrival order, so "older than the cutoff" is a prefix.
pub fn split_context(summary: &str, lines: &[RLine], now: u64) -> (Option<String>, Option<String>) {
    let cutoff = now.saturating_sub(STABLE_AGE_S);
    let n = lines.iter().position(|l| l.wall >= cutoff).unwrap_or(lines.len());
    let mut stable = String::new();
    if !summary.trim().is_empty() {
        stable += &format!("[Session summary of earlier conversation (condensed)]\n{}\n", summary.trim());
    }
    if n > 0 {
        stable += &format!("[Session transcript, times are local, {}]\n{}", offset_label(), render_lines(&lines[..n]));
    }
    let vol = if n < lines.len() {
        Some(format!("[Recent transcript, times are local, {}; now is {}]\n{}", offset_label(), clock(now), render_lines(&lines[n..])))
    } else {
        None
    };
    ((!stable.trim().is_empty()).then_some(stable), vol)
}

/// How many of the oldest lines to condense, or None if under the threshold.
/// `lines_chars[i]` = rendered length of line i.
pub fn plan_condense(summary_chars: usize, lines_chars: &[usize]) -> Option<usize> {
    let total: usize = summary_chars + lines_chars.iter().sum::<usize>();
    if est_tokens(total) <= CONDENSE_TOKENS {
        return None;
    }
    // keep the newest lines up to KEEP_TOKENS; condense everything older
    let mut kept = 0usize;
    let mut keep_from = lines_chars.len();
    for (i, c) in lines_chars.iter().enumerate().rev() {
        if est_tokens(kept + c) > KEEP_TOKENS {
            break;
        }
        kept += c;
        keep_from = i;
    }
    (keep_from > 0).then_some(keep_from)
}

pub(crate) fn haiku_req(system: &str, user: String, max_tokens: u32) -> Value {
    // thinking is on by default and counts against max_tokens, which these small budgets cannot spare
    json!({"model": HAIKU, "max_tokens": max_tokens, "thinking": {"type": "disabled"}, "output_config": {"effort": "low"}, "system": system, "messages": [{"role":"user","content": user}]})
}

/// Fold the oldest chat turns into a short "earlier in this chat" summary (budget is checked by the caller).
pub fn fold_chat(prev: &str, turns: &str) -> Result<(String, f64), String> {
    let body = haiku_req("You maintain a short running summary of the earlier part of a chat between a user and a live desktop assistant. \
Merge the existing summary with the new chat turns. Keep the user's questions, key facts the assistant read from the screen, files or transcript, answers given, names, numbers and open threads; drop filler. \
Output only the summary as terse bullet points, under 400 words.",
        format!("Existing summary:\n{}\n\nChat turns to fold in:\n{}", if prev.trim().is_empty() { "(none)" } else { prev.trim() }, turns), 1000);
    call_haiku_body(&body)
}

fn haiku_body(summary: &str, lines: &str) -> Value {
    haiku_req("You maintain a running summary of a live conversation transcript (speech recognition, may misspell names). \
Merge the existing summary with the new transcript lines into one updated summary. Keep who said what, decisions, numbers, names, dates and action items; \
drop filler and small talk. Use the speaker labels as given. Output only the summary as terse bullet points, under 700 words.",
        format!("Existing summary:\n{}\n\nNew transcript lines:\n{}", if summary.trim().is_empty() {"(none)"} else {summary.trim()}, lines), 1500)
}

fn call_haiku(summary: &str, lines: &str) -> Result<(String, f64), String> {
    call_haiku_body(&haiku_body(summary, lines))
}

pub(crate) fn call_haiku_body(body: &Value) -> Result<(String, f64), String> {
    let key = crate::ask::get_key().ok_or("no key")?;
    let resp = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(60))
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
    let v: Value = resp.json().map_err(|e| format!("bad response: {e}"))?;
    if !status.is_success() {
        return Err(format!("API {status}: {}", v["error"]["message"].as_str().unwrap_or("error")));
    }
    let u = &v["usage"];
    let g = |k: &str| u[k].as_u64().unwrap_or(0);
    crate::usage::record_model(HAIKU, g("input_tokens"), g("output_tokens"), g("cache_read_input_tokens"), g("cache_creation_input_tokens"));
    if v["stop_reason"] == "max_tokens" || v["stop_reason"] == "refusal" {
        return Err("unusable summary".into());
    }
    let mut out = String::new();
    for b in v["content"].as_array().into_iter().flatten() {
        if b["type"] == "text" {
            out.push_str(b["text"].as_str().unwrap_or(""));
        }
    }
    if out.trim().is_empty() {
        return Err("empty summary".into());
    }
    let cost = crate::usage::cost_model(HAIKU, g("input_tokens"), g("output_tokens"), g("cache_read_input_tokens"), g("cache_creation_input_tokens"));
    Ok((out.chars().take(SUMMARY_MAX_CHARS).collect(), cost))
}

/// Drop oldest lines beyond the hard cap (lines_chars oldest first); returns how many to drop.
pub fn cap_drop(lines_chars: &[usize]) -> usize {
    let mut total: usize = lines_chars.iter().sum();
    let mut n = 0;
    while n < lines_chars.len() && est_tokens(total) > CAP_TOKENS {
        total -= lines_chars[n];
        n += 1;
    }
    n
}

fn rline(l: &crate::Line) -> RLine {
    RLine { wall: l.wall, label: l.speaker.clone().unwrap_or_else(|| l.who.to_string()), text: l.text.clone() }
}

/// One background pass: condense if over threshold (audio on, budget ok), else just enforce the cap.
fn pass(st: &Arc<AppState>, backoff_until: &mut std::time::Instant) {
    let f = *st.flags.lock();
    if !(f.mic || f.sys) {
        return;
    }
    let budget = st.settings.lock().budget_usd;
    let (summary, rl, last_seq, low) = {
        let t = st.transcript.lock();
        (st.summary.lock().clone(), t.iter().map(rline).collect::<Vec<_>>(), t.iter().map(|l| l.seq).collect::<Vec<_>>(), t.iter().map(|l| l.low).collect::<Vec<_>>())
    };
    let chars: Vec<usize> = rl.iter().map(|l| render_line(l).len() + 1).collect();
    let Some(n) = plan_condense(summary.len(), &chars) else { return };
    let can = std::time::Instant::now() >= *backoff_until && crate::usage::check_budget(budget).is_ok();
    if can {
        // autopilot's low-value lines (entertainment etc.) are dropped here, never sent to the paid summariser
        let keep: Vec<RLine> = rl[..n].iter().zip(&low[..n]).filter(|(_, l)| !**l).map(|(r, _)| r.clone()).collect();
        if keep.is_empty() {
            let upto = last_seq[n - 1];
            st.transcript.lock().retain(|l| l.seq > upto);
            return;
        }
        let lines_txt = render_lines(&keep);
        let t0 = std::time::Instant::now();
        let res = call_haiku(&summary, &lines_txt);
        let ms = t0.elapsed().as_millis();
        match res {
            Ok((new, cost)) => {
                crate::diag::event("condense", serde_json::json!({"lines_in": n, "chars_in": lines_txt.chars().count(), "summary_chars": new.chars().count(), "took_ms": ms, "cost_usd": cost}));
                let upto = last_seq[n - 1];
                let mut t = st.transcript.lock(); // same lock order as ask: transcript, then summary
                *st.summary.lock() = new;
                t.retain(|l| l.seq > upto);
                return;
            }
            Err(e) => {
                crate::diag::event("condense_error", serde_json::json!({"lines_in": n, "took_ms": ms, "err": e}));
                *backoff_until = std::time::Instant::now() + Duration::from_secs(120);
            }
        }
    }
    // fallback: keep the newest lines within the cap
    let drop = cap_drop(&chars);
    if drop > 0 {
        let upto = last_seq[drop - 1];
        st.transcript.lock().retain(|l| l.seq > upto);
    }
}

/// Starts the (tiny, mostly sleeping) background condenser.
pub fn spawn(st: Arc<AppState>) {
    let _ = std::thread::Builder::new().name("condense".into()).stack_size(1 << 20).spawn(move || {
        let mut backoff = std::time::Instant::now();
        loop {
            std::thread::sleep(Duration::from_secs(15));
            pass(&st, &mut backoff);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    fn l(wall: u64, t: &str) -> RLine {
        RLine { wall, label: "Them".into(), text: t.into() }
    }
    #[test]
    fn render_is_absolute_and_stable() {
        assert_eq!(render_line(&l(3600 * 14 + 61, "hi")), "[14:01:01 Them] hi");
    }
    #[test]
    fn append_only_across_builds() {
        let now = 100_000;
        let mut lines: Vec<RLine> = (0..10).map(|i| l(now - 300 + i * 10, &format!("line {i}"))).collect();
        let (s1, v1) = split_context("sum", &lines, now);
        // 30 s later one new line arrived and older volatile lines aged into the stable part
        lines.push(l(now + 25, "new"));
        let (s2, _) = split_context("sum", &lines, now + 30);
        let (s1, s2) = (s1.unwrap(), s2.unwrap());
        assert!(s2.starts_with(&s1), "stable block must only grow at its end");
        assert!(v1.is_none() || v1.unwrap().contains("line"));
        // same inputs => same bytes
        assert_eq!(split_context("sum", &lines, now + 30).0.unwrap(), s2);
    }
    #[test]
    fn condense_trigger() {
        assert_eq!(plan_condense(0, &vec![100; 50]), None); // 5000 chars
        let chars = vec![100usize; 300]; // 30000 chars = 7500 tok
        let n = plan_condense(0, &chars).unwrap();
        assert!(n > 0 && n < 300);
        let kept: usize = chars[n..].iter().sum();
        assert!(est_tokens(kept) <= KEEP_TOKENS);
        assert_eq!(cap_drop(&vec![100; 100]), 0);
        assert!(cap_drop(&vec![1000; 100]) > 0); // 25000 tok > cap
    }
    #[test]
    fn haiku_body_has_no_fallbacks() {
        let b = haiku_body("", "x");
        assert!(b.get("fallbacks").is_none());
        assert_eq!(b["model"], "claude-haiku-5-5");
        assert_eq!(b["output_config"]["effort"], "low");
        assert_eq!(b["thinking"]["type"], "disabled");
    }
}
