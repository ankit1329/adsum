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
Transcript lines are tagged 'Me' (the user's microphone) or 'Them' (system audio: all remote people mixed into one stream). \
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
    pub screen_jpeg: Option<Vec<u8>>,
    pub camera_jpeg: Option<Vec<u8>>,
    pub transcript: Option<String>,
    pub files: Option<String>,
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

pub fn build_body(question: &str, s: &Senses) -> Value {
    let mut c: Vec<Value> = vec![];
    if let Some(ocr) = &s.ocr {
        c.push(json!({"type":"text","text":format!("[Screen text via OCR, window: {}]\n{}", s.screen_title.clone().unwrap_or_default(), ocr)}));
    }
    if let Some(j) = &s.screen_jpeg {
        c.push(json!({"type":"text","text":"[Screenshot of the foreground window]"}));
        c.push(image_block(j));
    }
    if let Some(j) = &s.camera_jpeg {
        c.push(json!({"type":"text","text":"[Camera frame]"}));
        c.push(image_block(j));
    }
    if let Some(t) = &s.transcript {
        c.push(json!({"type":"text","text":format!("[Transcript, last ~2 min]\n{t}")}));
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
    let t0 = std::time::Instant::now();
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
    Ok(AskResult {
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
    })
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
}
