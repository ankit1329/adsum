//! One Claude Messages API call built from the reduced senses (raw HTTPS via reqwest).
use base64::Engine;
use serde::Serialize;
use serde_json::{json, Value};

/// Stable system prompt (glossary included) so it can carry the cache breakpoint.
pub fn system_prompt(user: &str, assistant: &str, glossary: &str) -> String {
    let assistant = if assistant.trim().is_empty() { "Adsum" } else { assistant.trim() };
    let mut t = format!(
        "You are {assistant}, a live desktop assistant. Answer briefly and directly from the provided senses \
(screen text and image, camera frame, recent transcript, and files). If the senses do not contain the answer, say so.\n\n\
Transcript lines look like [HH:MM:SS Label] text (local clock times; the session context states the UTC offset); the label is Me (the user's microphone), Them (system audio: all remote people mixed into one stream) or a speaker name. An earlier part of a long session may appear as a condensed summary. \
Transcripts come from local speech recognition and may misspell names and terms; correct them from context and the glossary below. \
When referring to remote people, use names visible on screen (participant tiles, captions, speaker highlight) when it is clear who spoke; \
otherwise say Person 1, Person 2, and so on, or use whatever cue is available (for example 'the presenter'). Never guess a name."
    );
    if !user.trim().is_empty() {
        t += &format!("\n\nThe user's name is {}. 'Me' lines are the user.", user.trim());
    }
    t += &format!("\nYour own name is {assistant}; the user may address you by it, and speech recognition may mishear it (for example as Edson, Adsim, Atsim).");
    if !glossary.trim().is_empty() {
        t += &format!("\n\nGlossary of names and terms the user cares about (people, products); transcripts may misspell these:\n{}", glossary.trim());
    }
    t
}

pub fn get_key() -> Option<String> {
    keyring::Entry::new("Adsum", "anthropic_api_key").ok()?.get_password().ok()
}
pub fn set_key(k: &str) -> Result<(), String> {
    keyring::Entry::new("Adsum", "anthropic_api_key")
        .and_then(|e| e.set_password(k.trim()))
        .map_err(|e| e.to_string())
}

#[derive(Default)]
pub struct Senses {
    pub screen_title: Option<String>,
    pub ocr: Option<String>,
    /// Where `ocr` came from: "OCR" (when empty) or "UI Automation".
    pub screen_src: String,
    pub image_dropped: bool,
    pub screen_jpeg: Option<Vec<u8>>,
    pub camera_jpeg: Option<Vec<u8>>,
    /// Stable session context (summary + older lines), cached; append-only between asks.
    pub transcript_context: Option<String>,
    /// Volatile newest lines.
    pub transcript: Option<String>,
    pub files: Option<String>,
    /// Summaries of earlier sessions retrieved from memory (volatile part, never cached).
    pub memory: Option<String>,
    pub notes: Vec<String>,
    pub user_name: String,
    pub assistant_name: String,
    pub glossary: String,
}

#[derive(Serialize)]
pub struct AskResult {
    pub answer: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub usage: Option<serde_json::Value>,
    pub cost_usd: f64,
    pub ms: u128,
    pub model: String,
    pub notes: Vec<String>,
}

fn image_block(jpeg: &[u8]) -> Value {
    json!({"type":"image","source":{"type":"base64","media_type":"image/jpeg",
        "data": base64::engine::general_purpose::STANDARD.encode(jpeg)}})
}

/// Heuristic: the screenshot is dropped (OCR text alone is sent) when OCR returned more than
/// `OCR_ENOUGH_CHARS` readable characters AND the question does not refer to visuals.
pub const OCR_ENOUGH_CHARS: usize = 200;
const VISUAL_WORDS: [&str; 14] = ["look", "see", "seeing", "chart", "image", "picture", "diagram", "colour", "color", "layout", "ui", "graph", "screenshot", "icon"];

pub fn should_drop_image(question: &str, ocr: &str) -> bool {
    let readable = ocr.chars().filter(|c| c.is_alphanumeric()).count();
    if readable <= OCR_ENOUGH_CHARS {
        return false;
    }
    let q = question.to_lowercase();
    !q.split(|c: char| !c.is_alphanumeric()).any(|w| VISUAL_WORDS.contains(&w))
}

/// Order: system (breakpoint 1) -> session context (breakpoint 2) -> volatile senses -> question.
/// Stable, append-only content first so repeat asks within 5 minutes hit the prompt cache.
pub fn build_body(question: &str, s: &Senses) -> Value {
    let mut c: Vec<Value> = vec![];
    if let Some(ctx) = &s.transcript_context {
        c.push(json!({"type":"text","text":ctx,"cache_control":{"type":"ephemeral"}}));
    }
    if let Some(ocr) = &s.ocr {
        c.push(json!({"type":"text","text":format!("[Screen text via {}, window: {}]\n{}", if s.screen_src.is_empty() { "OCR" } else { &s.screen_src }, s.screen_title.clone().unwrap_or_default(), ocr)}));
    }
    if let Some(j) = &s.screen_jpeg {
        c.push(json!({"type":"text","text":"[Screenshot of the foreground window]"}));
        c.push(image_block(j));
    }
    if let Some(j) = &s.camera_jpeg {
        c.push(json!({"type":"text","text":"[Camera frame]"}));
        c.push(image_block(j));
    }
    if let Some(m) = &s.memory {
        c.push(json!({"type":"text","text":m}));
    }
    if let Some(t) = &s.transcript {
        c.push(json!({"type":"text","text":t}));
    }
    if let Some(f) = &s.files {
        c.push(json!({"type":"text","text":format!("[Files]\n{f}")}));
    }
    c.push(json!({"type":"text","text":format!("Question: {question}")}));
    json!({
        "model": "claude-sonnet-5-5",
        "max_tokens": 16000,
        "output_config": {"effort": "low"},
        "fallbacks": "default",
        "system": [{"type":"text","text": system_prompt(&s.user_name, &s.assistant_name, &s.glossary), "cache_control": {"type":"ephemeral"}}],
        "messages": [{"role":"user","content": c}]
    })
}

pub fn send(question: &str, s: Senses) -> Result<AskResult, String> {
    let key = get_key().ok_or("No API key saved. Add it in settings.")?;
    let body = build_body(question, &s);
    if crate::diag::dev_on() {
        crate::diag::dev_json("request", &body);
    }
    let sources = sources_json(&s);
    let image_dropped = s.image_dropped;
    let transcript_sent = [s.transcript_context.clone(), s.transcript.clone()].into_iter().flatten().collect::<Vec<_>>().join("\n");
    let t0 = std::time::Instant::now();
    let r = send_inner(&key, &body, s, t0);
    match &r {
        Ok((a, stop)) => {
            crate::diag::event("ask", json!({"ms_total": a.ms, "model": a.model, "input_tokens": a.input_tokens, "output_tokens": a.output_tokens,
                "cache_read": a.cache_read_tokens, "cache_write": a.cache_write_tokens, "cost_usd": a.cost_usd, "sources": sources,
                "image_dropped": image_dropped, "stop_reason": stop, "notes": a.notes}));
            crate::diag::content("ask", json!({"question": question, "answer": a.answer, "transcript_sent": transcript_sent}));
        }
        Err(e) => crate::diag::event("ask_error", json!({"err": e})),
    }
    r.map(|x| x.0)
}

fn sources_json(s: &Senses) -> Value {
    let tl: usize = [&s.transcript_context, &s.transcript].iter().flat_map(|t| t.iter()).map(|t| t.lines().count()).sum();
    json!({
        "screen_text": s.ocr.as_ref().map(|t| json!({"src": if s.screen_src.is_empty() { "OCR" } else { &s.screen_src }, "chars": t.chars().count()})),
        "image": s.screen_jpeg.is_some(), "camera": s.camera_jpeg.is_some(),
        "files_chars": s.files.as_ref().map(|f| f.chars().count()),
        "transcript_lines": tl,
        "memory_chars": s.memory.as_ref().map(|m| m.chars().count()),
        "summary": s.transcript_context.as_deref().map(|c| c.contains("Session summary")).unwrap_or(false),
    })
}

fn send_inner(key: &str, body: &Value, s: Senses, t0: std::time::Instant) -> Result<(AskResult, String), String> {
    let resp = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(120))
        .build()
        .map_err(|e| e.to_string())?
        .post("https://api.anthropic.com/v1/messages")
        .header("x-api-key", key)
        .header("anthropic-version", "2023-06-01")
        .header("content-type", "application/json")
        .header("anthropic-beta", "server-side-fallback-2026-07-01")
        .body(body.to_string())
        .send()
        .map_err(|e| format!("network: {e}"))?;
    let status = resp.status();
    let v: Value = resp.json().map_err(|e| format!("bad response: {e}"))?;
    if crate::diag::dev_on() {
        crate::diag::dev_json("response", &v);
    }
    if !status.is_success() {
        let m = v["error"]["message"].as_str().unwrap_or("unknown error");
        return Err(format!("API {status}: {m}"));
    }
    let mut notes = s.notes;
    let stop = v["stop_reason"].as_str().unwrap_or("");
    let mut answer = String::new();
    if stop == "refusal" {
        answer = "The model declined to answer this request.".into();
    } else {
        // text blocks only; thinking / fallback blocks may be present
        for b in v["content"].as_array().into_iter().flatten() {
            if b["type"] == "text" {
                answer.push_str(b["text"].as_str().unwrap_or(""));
            }
        }
        if stop == "max_tokens" {
            notes.push("answer truncated at max_tokens".into());
        }
    }
    let u = &v["usage"];
    let g = |k: &str| u[k].as_u64().unwrap_or(0);
    let (i, o, cr, cw) = (g("input_tokens"), g("output_tokens"), g("cache_read_input_tokens"), g("cache_creation_input_tokens"));
    notes.push(format!("cache read {cr} / write {cw} tok (uncached input {i})"));
    Ok((AskResult {
        answer,
        input_tokens: i + cr + cw,
        output_tokens: o,
        cache_read_tokens: cr,
        cache_write_tokens: cw,
        usage: None,
        cost_usd: crate::usage::cost(i, o, cr, cw),
        ms: t0.elapsed().as_millis(),
        model: v["model"].as_str().unwrap_or("").into(),
        notes,
    }, stop.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn body_shape_and_order() {
        let s = Senses { ocr: Some("x".into()), transcript: Some("[Them 3s ago] hi".into()), user_name: "Ankit".into(), assistant_name: "Adsum".into(), glossary: "Foo, Bar".into(), ..Default::default() };
        let b = build_body("q?", &s);
        assert_eq!(b["model"], "claude-sonnet-5-5");
        assert_eq!(b["output_config"]["effort"], "low");
        assert_eq!(b["fallbacks"], "default");
        assert!(b.get("temperature").is_none() && b.get("thinking").is_none());
        assert_eq!(b["system"][0]["cache_control"]["type"], "ephemeral");
        let sys = b["system"][0]["text"].as_str().unwrap();
        assert!(sys.contains("Ankit") && sys.contains("Foo, Bar") && sys.contains("Person 1"));
        let c = b["messages"][0]["content"].as_array().unwrap();
        assert!(c.last().unwrap()["text"].as_str().unwrap().starts_with("Question:"));
    }
    #[test]
    fn breakpoints_and_order() {
        let s = Senses { ocr: Some("x".into()), transcript_context: Some("[Session transcript]\n[10:00:00 Them] old".into()), transcript: Some("[Recent]\n[10:05:00 Me] new".into()), files: Some("f".into()), ..Default::default() };
        let b = build_body("q?", &s);
        let c = b["messages"][0]["content"].as_array().unwrap();
        assert_eq!(c[0]["cache_control"]["type"], "ephemeral"); // session context first, with breakpoint
        assert!(c[1..].iter().all(|x| x.get("cache_control").is_none()));
        let n = b.to_string().matches("cache_control").count();
        assert_eq!(n, 2); // system + session context (max 4)
        assert!(c[0]["text"].as_str().unwrap().contains("old"));
        // without session context only the system breakpoint remains
        let b2 = build_body("q?", &Senses::default());
        assert_eq!(b2.to_string().matches("cache_control").count(), 1);
    }
    #[test]
    fn consecutive_builds_share_prefix() {
        use crate::condense::*;
        let mut lines: Vec<RLine> = (0..8).map(|i| RLine { wall: 1000 + i * 20, label: "Them".into(), text: format!("t{i}") }).collect();
        let mk = |lines: &[RLine], now| {
            let (ctx, vol) = split_context("sum", lines, now);
            build_body("q", &Senses { transcript_context: ctx, transcript: vol, ..Default::default() })
        };
        let a = mk(&lines, 1200);
        lines.push(RLine { wall: 1205, label: "Me".into(), text: "new".into() });
        let b = mk(&lines, 1210);
        assert_eq!(a["system"], b["system"]);
        let (ta, tb) = (a["messages"][0]["content"][0]["text"].as_str().unwrap(), b["messages"][0]["content"][0]["text"].as_str().unwrap());
        assert!(tb.starts_with(ta));
    }
    #[test]
    fn image_drop_heuristic() {
        let long = "word ".repeat(80); // 320 readable chars
        assert!(should_drop_image("summarize this page", &long));
        assert!(!should_drop_image("what colour is the button", &long));
        assert!(!should_drop_image("Look at this", &long));
        assert!(!should_drop_image("explain the UI", &long));
        assert!(!should_drop_image("summarize this page", "short text")); // OCR too thin
        assert!(should_drop_image("what does the guidance say", &long)); // 'guidance' is not 'ui'
    }
}
