//! Dev-only mocks for UI work without an API key or a microphone.
//!   ADSUM_MOCK_ASK=1         asks stream a canned markdown answer through the real events (thread, answer_status,
//!                            answer_delta, answer_done). A question containing "fail" returns an error.
//!   ADSUM_MOCK_TRANSCRIPT=1  emits speaker-labelled transcript lines every few seconds (and marks system audio on).
use crate::{AppState, Line};
use serde_json::json;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};

pub fn on() -> bool {
    std::env::var("ADSUM_MOCK_ASK").map(|v| v == "1").unwrap_or(false)
}

const ANSWER: &str = "Here is what I picked up from the call and your screen:\n\n\
**Decisions**\n\n\
- Ship the *orb redesign* behind a flag on **Friday**\n\
- Priya owns the rollout checklist\n\
- Budget stays at `$40` a month for the pilot\n\n\
**Next steps**\n\n\
1. Draft the release note\n\
2. Book a 15-minute review with design\n\
3. Re-run the latency test on the new build\n\n\
The query you had open counts active users per day:\n\n\
```sql\nSELECT day, COUNT(DISTINCT user_id) AS active\nFROM events\nGROUP BY day\nORDER BY day DESC;\n```\n\n\
Want me to turn this into an email to the team?\n\nFollow-ups: Draft the email to the team | What is the latency target? | Who reviews the release note?";

/// Stream a canned answer. Returns None when the mock is off.
pub fn ask(app: &AppHandle, st: &Arc<AppState>, question: &str) -> Option<Result<crate::ask::AskResult, String>> {
    if !on() {
        return None;
    }
    crate::thread::remember_app(app);
    let t0 = Instant::now();
    if question.to_lowercase().contains("fail") {
        std::thread::sleep(Duration::from_millis(600));
        return Some(Err("Mock failure: the API returned 529 (overloaded). Try again in a moment.".into()));
    }
    let hist = crate::thread::user_hist("", question);
    let user_id = crate::thread::push(st, "user", question.to_string(), None, hist);
    let turn_id = crate::thread::push(st, "assistant", String::new(), None, String::new());
    let lq = question.to_lowercase();
    if lq.contains("yesterday") || lq.contains("remember") || lq.contains("last week") {
        let _ = app.emit("answer_status", json!({"turn_id": turn_id, "text": "Searching memory\u{2026}"}));
        std::thread::sleep(Duration::from_millis(1400));
    } else {
        std::thread::sleep(Duration::from_millis(450));
    }
    let text = if lq.contains("short") { "Sure, **42** is the answer. Anything else?".to_string() } else { ANSWER.to_string() };
    let chars: Vec<char> = text.chars().collect();
    let mut acc = String::new();
    let mut i = 0;
    while i < chars.len() && !crate::ask::cancelled() {
        let n = 3 + (i * 7 % 9);
        let chunk: String = chars[i..(i + n).min(chars.len())].iter().collect();
        i += n;
        acc.push_str(&chunk);
        crate::thread::set_text(st, turn_id, &acc, None);
        let _ = app.emit("answer_delta", json!({"turn_id": turn_id, "text": chunk}));
        std::thread::sleep(Duration::from_millis(33));
    }
    let mut notes = vec!["mock answer".to_string(), "screen text: UI Automation 1840 chars".to_string()];
    if crate::ask::cancelled() {
        if acc.is_empty() {
            crate::thread::remove(st, turn_id);
            crate::thread::remove(st, user_id);
            crate::thread::emit(st);
            let _ = app.emit("answer_done", json!({"turn_id": turn_id}));
            return Some(Err("Stopped".into()));
        }
        notes.push("stopped".into());
    }
    crate::thread::set_text(st, turn_id, &acc, Some(notes.join("; ")));
    crate::thread::emit(st);
    let _ = app.emit("answer_done", json!({"turn_id": turn_id}));
    Some(Ok(crate::ask::AskResult {
        answer: acc,
        input_tokens: 4120,
        output_tokens: 186,
        cache_read_tokens: 3000,
        cache_write_tokens: 0,
        usage: Some(crate::usage::summary(st.settings.lock().budget_usd)),
        cost_usd: 0.0041,
        ms: t0.elapsed().as_millis(),
        model: "mock".into(),
        notes,
    }))
}

const LINES: [(&str, &str); 6] = [
    ("Priya", "Okay, so the orb redesign ships behind a flag on Friday."),
    ("Me", "Sounds good. I'll own the release note."),
    ("Daniel", "Can we keep the pilot budget at forty dollars a month?"),
    ("Priya", "Yes, and let's re-run the latency test on the new build."),
    ("Me", "I'll book fifteen minutes with design for a review."),
    ("Daniel", "Great, I'll send the checklist after this call."),
];

/// ADSUM_UI_DEMO=1: a hands-free UI run for screenshots and perf checks (never takes the keyboard):
/// opens the surface after 3 s, asks two mock questions, then collapses it after ~40 s.
pub fn start_ui_demo(app: &AppHandle) {
    let Ok(v) = std::env::var("ADSUM_UI_DEMO") else { return };
    let app = app.clone();
    std::thread::spawn(move || {
        let s = |ms: u64| std::thread::sleep(Duration::from_millis(ms));
        s(3000);
        crate::panel::open_quiet(&app);
        s(4000);
        if v.contains("ask") {
            let _ = app.emit_to("panel", "dev-ask", "Summarize the call and what is on my screen");
            s(14000);
            let _ = app.emit_to("panel", "dev-ask", "short: and the budget?");
        }
        s(20000);
        if v.contains("hide") {
            crate::panel::hide(&app);
        }
    });
}

pub fn start_transcript(app: &AppHandle, st: &Arc<AppState>) {
    if std::env::var("ADSUM_MOCK_TRANSCRIPT").map(|v| v != "1").unwrap_or(true) {
        return;
    }
    st.flags.lock().sys = true;
    let (app, st) = (app.clone(), st.clone());
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(3));
        crate::emit_state(&app, &st);
        let mut i = 0usize;
        loop {
            let (sp, text) = LINES[i % LINES.len()];
            let who: &'static str = if sp == "Me" { "Me" } else { "Them" };
            let speaker = (sp != "Me").then(|| sp.to_string());
            let _ = app.emit("transcript", json!({"who": who, "text": text, "speaker": speaker}));
            st.transcript.lock().push(Line { at: Instant::now(), wall: crate::condense::wall_now(), seq: crate::condense::next_seq(), who, text: text.to_string(), speaker, low: false });
            crate::orb::set_level(0.12);
            i += 1;
            std::thread::sleep(Duration::from_millis(if i % 6 == 0 { 14_000 } else { 2600 }));
        }
    });
}
