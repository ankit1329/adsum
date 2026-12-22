//! Conversation thread: the chat survives panel close/reopen (it lives here, in the core), is sent to Claude as real
//! user/assistant messages, and is cleared when the session ends (10 min idle) or by `new_chat`.
//!
//! Cache layout: [system bp] -> prior turns (append-only; bp on the last two assistant turns) -> live user message
//! (session transcript, volatile senses, question). Prior user turns are stored in a compact deterministic form
//! so their bytes never change between asks.
use crate::ask::{Hist, Senses};
use crate::AppState;
use parking_lot::Mutex;
use serde::Serialize;
use serde_json::json;
use std::sync::Arc;
use tauri::{AppHandle, Emitter};

/// Per prior user turn: at most this many chars of screen text / file text are kept.
pub const ATTACH_CHARS: usize = 2000;
/// Thread sent to the model is capped at this many estimated tokens; beyond it the oldest turns are folded.
pub const THREAD_CAP_TOKENS: usize = 30_000;
/// After folding, roughly this many tokens of the newest turns remain.
pub const FOLD_KEEP_TOKENS: usize = 15_000;
/// Chat idle this long with every sense off ends it (mirrors memory.rs IDLE_END).
pub const IDLE_S: u64 = 600;
const SUMMARY_MAX_CHARS: usize = 4000;

#[derive(Clone, Serialize, Debug)]
pub struct Turn {
    pub role: String,
    pub text: String,
    pub ts: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub turn: Turn,
    /// Compact form of a user turn as sent in later requests (attached context + question). Empty for assistant turns.
    pub hist: String,
    /// Folded into `ThreadState::summary` (still shown in the UI, no longer sent verbatim).
    pub folded: bool,
    /// Loaded from memory.db ("continue this chat"): already stored, so never saved or summarised again.
    pub stored: bool,
}

#[derive(Default, Debug)]
pub struct ThreadState {
    pub entries: Vec<Entry>,
    pub summary: String,
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

static APP: Mutex<Option<AppHandle>> = Mutex::new(None);
pub fn remember_app(app: &AppHandle) {
    let mut a = APP.lock();
    if a.is_none() {
        *a = Some(app.clone());
    }
}

pub fn snapshot(t: &ThreadState) -> Vec<Turn> {
    t.entries.iter().map(|e| e.turn.clone()).collect()
}

/// Emit the full thread (called after every change, with the lock released).
pub fn emit(st: &Arc<AppState>) {
    let snap = snapshot(&st.thread.lock());
    if let Some(app) = APP.lock().clone() {
        let _ = app.emit("thread", snap);
    }
}

pub fn clear(st: &Arc<AppState>) {
    {
        let mut t = st.thread.lock();
        if t.entries.is_empty() && t.summary.is_empty() {
            return;
        }
        *t = ThreadState::default();
    }
    emit(st);
}

/// Text-only Q&A of the current thread (ts ms, role, text); never images; skips empty (pending) turns and turns
/// that are already stored. The "Follow-ups: …" footer is UI-only and is stripped here.
pub fn qa(st: &Arc<AppState>) -> Vec<(u64, String, String)> {
    qa_of(&st.thread.lock())
}

fn qa_of(t: &ThreadState) -> Vec<(u64, String, String)> {
    t.entries.iter().filter(|e| !e.stored && !e.turn.text.trim().is_empty()).map(|e| (e.turn.ts, e.turn.role.clone(), strip_followups(&e.turn.text))).collect()
}

/// A question is in the thread and its answer turn is not there yet (the senses are still being gathered).
pub fn awaiting_answer(st: &Arc<AppState>) -> bool {
    st.thread.lock().entries.last().map(|e| e.turn.role == "user").unwrap_or(false)
}

/// When the newest turn (stored ones included) was added, if the thread has any.
pub fn last_ts(st: &Arc<AppState>) -> Option<u64> {
    st.thread.lock().entries.last().map(|e| e.turn.ts)
}

/// Remove a trailing "Follow-ups: q1 | q2 | q3" line (also "**Follow-ups:**", "Suggested follow-ups:"),
/// which the UI turns into chips, so it is never fed back as context or stored in memory.
pub fn strip_followups(text: &str) -> String {
    let t = text.trim_end();
    let pos = t.rfind('\n').map(|p| p + 1).unwrap_or(0);
    let last = t[pos..].trim().trim_start_matches('*').trim().to_lowercase();
    let last = last.strip_prefix("suggested ").unwrap_or(&last);
    let is_footer = ["follow-ups", "follow-up", "followups", "follow ups"].iter().any(|p| {
        last.strip_prefix(p).map(|r| r.trim_start_matches('*').trim_start().starts_with(':')).unwrap_or(false)
    });
    if is_footer { t[..pos].trim_end().to_string() } else { text.to_string() }
}

/// Render Q&A for the session summary: newest kept within ~12k chars, each turn within 1.5k chars.
pub fn render_qa(qa: &[(u64, String, String)]) -> String {
    let mut lines: Vec<String> = qa.iter().map(|(_, r, t)| format!("{}: {}", if r == "user" { "User" } else { "Assistant" }, trunc_chars(t, 1500))).collect();
    let mut total: usize = lines.iter().map(|l| l.len() + 1).sum();
    let mut drop = 0;
    while total > 12_000 && drop < lines.len() {
        total -= lines[drop].len() + 1;
        drop += 1;
    }
    lines.drain(..drop);
    lines.join("\n")
}

/// Store the chat in memory.db, then clear it (new chat / idle expiry).
pub fn save_and_clear(st: &Arc<AppState>) {
    crate::memory::save_chat(st);
    clear(st);
}

/// Lazy session expiry: an old thread with every sense off is dropped (memory.rs also clears it when the session ends).
pub fn expire_if_idle(st: &Arc<AppState>, all_senses_off: bool) {
    if !all_senses_off {
        return;
    }
    let last = st.thread.lock().entries.last().map(|e| e.turn.ts);
    if let Some(ts) = last {
        if now_ms().saturating_sub(ts) >= IDLE_S * 1000 {
            save_and_clear(st);
        }
    }
}

pub fn trunc_chars(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return s.to_string();
    }
    let mut o: String = s.chars().take(n).collect();
    o.push_str(" ...[truncated]");
    o
}

/// Compact record of what Adsum saw/read for this ask, stored with the user turn (deterministic).
pub fn attach_text(s: &Senses) -> String {
    let mut o = String::new();
    let title = s.screen_title.clone().unwrap_or_default();
    if let Some(t) = &s.ocr {
        let src = if s.screen_src.is_empty() { "OCR" } else { &s.screen_src };
        o += &format!("[Screen text via {src}, window: {title}]\n{}\n", trunc_chars(t, ATTACH_CHARS));
    }
    if s.screen_jpeg.is_some() {
        o += &format!("[screenshot of {} was shown]\n", if title.is_empty() { "the foreground window" } else { &title });
    }
    if s.camera_jpeg.is_some() {
        o += "[a camera frame was shown]\n";
    }
    for (name, _) in &s.file_images {
        o += &format!("[image file {name} was shown]\n");
    }
    if let Some(f) = &s.files {
        o += &format!("[Files]\n{}\n", trunc_chars(f, ATTACH_CHARS));
    }
    o
}

pub fn user_hist(attach: &str, question: &str) -> String {
    format!("{attach}Question: {question}")
}

/// Complete, unfolded (user, assistant) pairs in order; a trailing pending user turn is excluded.
pub fn history(t: &ThreadState) -> Hist {
    let mut turns = vec![];
    let mut i = 0;
    while i + 1 < t.entries.len() {
        let (u, a) = (&t.entries[i], &t.entries[i + 1]);
        if u.turn.role == "user" && a.turn.role == "assistant" {
            if !u.folded {
                turns.push((u.hist.clone(), strip_followups(&a.turn.text)));
            }
            i += 2;
        } else {
            i += 1;
        }
    }
    Hist { summary: t.summary.clone(), turns }
}

fn est(chars: usize) -> usize {
    chars.div_ceil(4)
}

/// Given the char size of each active pair (oldest first), how many of the oldest pairs to fold, or None under the cap.
/// Always keeps at least the newest pair.
pub fn plan_fold(pair_chars: &[usize], summary_chars: usize) -> Option<usize> {
    let total: usize = summary_chars + pair_chars.iter().sum::<usize>();
    if est(total) <= THREAD_CAP_TOKENS || pair_chars.len() < 2 {
        return None;
    }
    let mut kept = 0usize;
    let mut keep_from = pair_chars.len();
    for (i, c) in pair_chars.iter().enumerate().rev() {
        if keep_from < pair_chars.len() && est(kept + c) > FOLD_KEEP_TOKENS {
            break;
        }
        kept += c;
        keep_from = i;
    }
    (keep_from > 0).then_some(keep_from)
}

/// Fold the oldest turns into the running summary when over the cap (Haiku, budget-checked; plain drop if that fails).
pub fn fold_if_needed(st: &Arc<AppState>) {
    let (pairs, summary) = {
        let t = st.thread.lock();
        let h = history(&t);
        (h.turns, t.summary.clone())
    };
    let chars: Vec<usize> = pairs.iter().map(|(u, a)| u.len() + a.len()).collect();
    let Some(n) = plan_fold(&chars, summary.len()) else { return };
    let text: String = pairs[..n].iter().map(|(u, a)| format!("User: {u}\nAssistant: {a}\n")).collect::<Vec<_>>().join("\n");
    let budget = st.settings.lock().budget_usd;
    let t0 = std::time::Instant::now();
    let new = if crate::usage::check_budget(budget).is_ok() {
        match crate::condense::fold_chat(&summary, &text) {
            Ok((s, cost)) => {
                crate::diag::event("thread_fold", json!({"pairs": n, "chars_in": text.len(), "took_ms": t0.elapsed().as_millis(), "cost_usd": cost}));
                Some(s.chars().take(SUMMARY_MAX_CHARS).collect::<String>())
            }
            Err(e) => {
                crate::diag::event("thread_fold_error", json!({"pairs": n, "err": e}));
                None
            }
        }
    } else {
        None
    };
    let mut t = st.thread.lock();
    if let Some(s) = new {
        t.summary = s;
    }
    // mark the n oldest active user turns (and their answers) as folded either way: the cap must hold
    let mut users = 0usize;
    for e in t.entries.iter_mut() {
        if e.folded {
            continue;
        }
        if e.turn.role == "user" {
            users += 1;
            if users > n {
                break;
            }
        }
        e.folded = true;
    }
}

/// Mark the answer's pair as part of history. (Folded flag on assistant turns is informational only.)
/// Append a turn and emit the thread; returns the turn's id (its ts, bumped to stay unique and increasing).
pub fn push(st: &Arc<AppState>, role: &str, text: String, notes: Option<String>, hist: String) -> u64 {
    append(st, role, text, notes, hist, false)
}

/// `push` for a turn that memory.db already holds.
pub fn push_stored(st: &Arc<AppState>, role: &str, text: String, hist: String) -> u64 {
    append(st, role, text, None, hist, true)
}

fn append(st: &Arc<AppState>, role: &str, text: String, notes: Option<String>, hist: String, stored: bool) -> u64 {
    let ts = {
        let mut t = st.thread.lock();
        let ts = now_ms().max(t.entries.last().map(|e| e.turn.ts + 1).unwrap_or(0));
        t.entries.push(Entry { turn: Turn { role: role.into(), text, ts, notes }, hist, folded: false, stored });
        ts
    };
    emit(st);
    ts
}

/// Update the text (and notes) of the turn with id `ts` without emitting (streaming progress; get_thread sees it).
pub fn set_text(st: &Arc<AppState>, ts: u64, text: &str, notes: Option<String>) {
    if let Some(e) = st.thread.lock().entries.iter_mut().rev().find(|e| e.turn.ts == ts) {
        e.turn.text = text.to_string();
        if notes.is_some() {
            e.turn.notes = notes;
        }
    }
}

/// Remove the turn with id `ts` (failed ask).
pub fn remove(st: &Arc<AppState>, ts: u64) {
    st.thread.lock().entries.retain(|e| e.turn.ts != ts);
}

#[tauri::command]
pub fn get_thread(app: AppHandle, st: tauri::State<'_, Arc<AppState>>) -> Vec<Turn> {
    remember_app(&app);
    let f = *st.flags.lock();
    expire_if_idle(&st, !(f.mic || f.sys || f.screen || f.camera || f.files));
    snapshot(&st.thread.lock())
}

#[tauri::command]
pub fn new_chat(app: AppHandle, st: tauri::State<'_, Arc<AppState>>) {
    crate::ask::cancel(); // an answer still streaming belongs to the chat being closed
    remember_app(&app);
    save_and_clear(&st);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn strips_followup_footer() {
        assert_eq!(strip_followups("Answer.\n\nFollow-ups: A? | B?"), "Answer.");
        assert_eq!(strip_followups("Answer.\n**Follow-ups:** A? | B?\n"), "Answer.");
        assert_eq!(strip_followups("Answer.\nSuggested follow-ups: A?"), "Answer.");
        assert_eq!(strip_followups("No footer here.\nFollow the steps: x"), "No footer here.\nFollow the steps: x");
        assert_eq!(strip_followups("Plain"), "Plain");
    }
    fn e(role: &str, text: &str, hist: &str) -> Entry {
        Entry { turn: Turn { role: role.into(), text: text.into(), ts: 1, notes: None }, hist: hist.into(), folded: false, stored: false }
    }
    #[test]
    fn stored_turns_are_sent_but_not_saved_again() {
        let mut t = ThreadState::default();
        t.entries = vec![e("user", "old q", "h1"), e("assistant", "old a", ""), e("user", "new q", "h2"), e("assistant", "new a", "")];
        t.entries[0].stored = true;
        t.entries[1].stored = true;
        assert_eq!(history(&t).turns.len(), 2);
        assert_eq!(qa_of(&t).iter().map(|x| x.2.as_str()).collect::<Vec<_>>(), vec!["new q", "new a"]);
    }
    #[test]
    fn turn_serde_shape() {
        let t = Turn { role: "user".into(), text: "hi".into(), ts: 5, notes: None };
        assert_eq!(serde_json::to_value(&t).unwrap(), json!({"role":"user","text":"hi","ts":5}));
        let t = Turn { notes: Some("n".into()), ..t };
        assert_eq!(serde_json::to_value(&t).unwrap()["notes"], "n");
    }
    #[test]
    fn history_pairs_skip_pending_and_folded() {
        let mut t = ThreadState::default();
        t.entries = vec![e("user", "q1", "h1"), e("assistant", "a1", ""), e("user", "q2", "h2"), e("assistant", "a2", ""), e("user", "q3", "h3")];
        assert_eq!(history(&t).turns, vec![("h1".to_string(), "a1".to_string()), ("h2".to_string(), "a2".to_string())]);
        t.entries[0].folded = true;
        assert_eq!(history(&t).turns.len(), 1);
    }
    #[test]
    fn fold_trigger_and_keep() {
        assert_eq!(plan_fold(&vec![4000; 10], 0), None); // 10k tokens
        let sizes = vec![4000usize; 100]; // 100k tokens
        let n = plan_fold(&sizes, 0).unwrap();
        assert!(n > 0 && n < 100);
        let kept: usize = sizes[n..].iter().sum();
        assert!(est(kept) <= FOLD_KEEP_TOKENS);
        assert_eq!(plan_fold(&[500_000], 0), None); // single huge pair is never folded away
        assert_eq!(plan_fold(&[500_000, 10], 0), Some(1));
    }
    #[test]
    fn attach_truncates_and_notes_images() {
        let s = Senses {
            screen_title: Some("Mail (outlook)".into()),
            ocr: Some("x".repeat(5000)),
            screen_src: "UI Automation".into(),
            screen_jpeg: Some(vec![1]),
            camera_jpeg: Some(vec![1]),
            ..Default::default()
        };
        let a = attach_text(&s);
        assert!(a.contains("[screenshot of Mail (outlook) was shown]"));
        assert!(a.contains("[a camera frame was shown]"));
        assert!(a.contains("[truncated]"));
        assert!(a.len() < 2300);
        assert_eq!(attach_text(&Senses::default()), "");
        assert_eq!(user_hist("", "why?"), "Question: why?");
    }
}
