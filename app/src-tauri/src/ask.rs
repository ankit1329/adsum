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
You are a continuous assistant in an ongoing session: the conversation so far is real earlier turns, and you may refer to them, to the session transcript, and to screens, files and camera views you saw in earlier turns (earlier turns record what was read from the screen; old screenshots are replaced by a note, so rely on your earlier answers and the recorded text). A sense that is turned off now does not erase what it showed earlier. When you lack something you need, say which sense to turn on (screen, camera, system audio, microphone or files).\n\n\
Transcript lines look like [HH:MM:SS Label] text (local clock times; the session context states the UTC offset); the label is Me (the user's microphone), Them (system audio: all remote people mixed into one stream) or a speaker name. An earlier part of a long session may appear as a condensed summary. \
Transcripts come from local speech recognition and may misspell names and terms; correct them from context and the glossary below. \
When referring to remote people, use names visible on screen (participant tiles, captions, speaker highlight) when it is clear who spoke; \
otherwise say Person 1, Person 2, and so on, or use whatever cue is available (for example 'the presenter'). Never guess a name.\n\n\
End every answer with one final line, exactly: `Follow-ups: <q1> | <q2> | <q3>` with 2 or 3 short questions (under 8 words each) the user is likely to ask next. No other text after it."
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

/// Remove the key from Windows Credential Manager (wipe).
pub fn delete_key() {
    if let Ok(e) = keyring::Entry::new("Adsum", "anthropic_api_key") {
        let _ = e.delete_credential();
    }
}

/// Prior chat turns as sent to the model: (compact user text, assistant text) pairs plus a folded summary of older ones.
#[derive(Default, Clone)]
pub struct Hist {
    pub summary: String,
    pub turns: Vec<(String, String)>,
}

#[derive(Default)]
pub struct Senses {
    pub history: Hist,
    pub screen_title: Option<String>,
    pub ocr: Option<String>,
    /// Where `ocr` came from: "OCR" (when empty) or "UI Automation".
    pub screen_src: String,
    pub image_dropped: bool,
    pub screen_jpeg: Option<Vec<u8>>,
    pub camera_jpeg: Option<Vec<u8>>,
    /// Dropped image files (name, shrunk JPEG), at most 2.
    pub file_images: Vec<(String, Vec<u8>)>,
    /// Stable session context (summary + older lines), cached; append-only between asks.
    pub transcript_context: Option<String>,
    /// Volatile newest lines.
    pub transcript: Option<String>,
    pub files: Option<String>,
    /// Summaries of earlier sessions retrieved from memory (volatile part, never cached).
    pub memory: Option<String>,
    /// Memory index + guidance for the cacheable system part; Some enables the `search_memory` tool.
    pub memory_index: Option<String>,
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

/// Order: system (bp) -> prior turns as real messages (bp on the last two assistant turns; append-only) ->
/// live user message: session context, screen/camera, memory, recent transcript, files, question.
/// Breakpoints: 1 system + at most 2 on prior assistant turns = 3 (limit 4).
pub fn build_body(question: &str, s: &Senses) -> Value {
    let mut messages: Vec<Value> = vec![];
    let n = s.history.turns.len();
    for (i, (u, a)) in s.history.turns.iter().enumerate() {
        let mut ut = u.clone();
        if i == 0 && !s.history.summary.trim().is_empty() {
            ut = format!("[Earlier in this chat (condensed)]\n{}\n\n{}", s.history.summary.trim(), u);
        }
        messages.push(json!({"role":"user","content":[{"type":"text","text":ut}]}));
        let a = if a.trim().is_empty() { "(no answer)" } else { a.as_str() };
        let mut blk = json!({"type":"text","text":a});
        if i + 2 >= n {
            blk["cache_control"] = json!({"type":"ephemeral"});
        }
        messages.push(json!({"role":"assistant","content":[blk]}));
    }
    let mut c: Vec<Value> = vec![];
    if let Some(ctx) = &s.transcript_context {
        c.push(json!({"type":"text","text":ctx}));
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
    for (name, j) in &s.file_images {
        c.push(json!({"type":"text","text":format!("[Dropped image file: {name}]")}));
        c.push(image_block(j));
    }
    c.push(json!({"type":"text","text":format!("Question: {question}")}));
    messages.push(json!({"role":"user","content": c}));
    // system: stable prompt, then the memory index (changes rarely); one breakpoint on the last system block
    let mut system = vec![json!({"type":"text","text": system_prompt(&s.user_name, &s.assistant_name, &s.glossary)})];
    if let Some(ix) = &s.memory_index {
        system.push(json!({"type":"text","text": ix}));
    }
    system.last_mut().unwrap()["cache_control"] = json!({"type":"ephemeral"});
    let mut body = json!({
        "model": "claude-sonnet-5-5",
        "max_tokens": 16000,
        "output_config": {"effort": "low"},
        "fallbacks": "default",
        "system": system,
        "messages": messages
    });
    if s.memory_index.is_some() {
        body["tools"] = json!([memory_tool()]);
    }
    body
}

pub const TOOL_NAME: &str = "search_memory";
/// Tool rounds allowed per ask (a final answer round may follow).
pub const MAX_TOOL_ROUNDS: usize = 3;

pub fn memory_tool() -> Value {
    json!({
        "name": TOOL_NAME,
        "description": "Search the user's saved memory of earlier sessions (summaries of meetings, calls and screen sessions) and earlier chats with you. Use it whenever the question depends on an earlier session or chat that is not already in the current context: implicit references (\"as discussed\", \"the pricing thing\", \"where we left off\"), project or people names you do not see here, or anything about past days. Do not use it for what is on screen or in the current session transcript. Search is keyword based (word forms like cost/costs/costing match), so put several synonyms and related words in `terms` (for example [\"budget\",\"cost\",\"spend\",\"pricing\"]); any term may match.  Returns the best matching summaries and chat excerpts.",
        "eager_input_streaming": true,
        "input_schema": {
            "type": "object",
            "properties": {
                "terms": {"type": "array", "items": {"type": "string"}, "minItems": 1, "maxItems": 8, "description": "1-8 search words: the key topic plus synonyms and related words. Preferred."},
                "query": {"type": "string", "description": "Alternative or addition to terms: a few keywords (names, topics), not a full sentence."},
                "from": {"type": "string", "description": "Optional start date, YYYY-MM-DD (local)."},
                "to": {"type": "string", "description": "Optional end date, YYYY-MM-DD (local, inclusive)."},
                "kind": {"type": "string", "enum": ["sessions", "chats", "both"], "description": "What to search; default both."}
            }
        }
    })
}

/// Streams the answer (SSE); `on_delta` receives text chunks as they arrive, `on_status` short progress texts
/// ("Searching memory…") while a tool runs. Tool rounds (at most `MAX_TOOL_ROUNDS`) are handled here.
pub fn send(question: &str, s: Senses, on_delta: &mut dyn FnMut(&str), on_status: &mut dyn FnMut(&str)) -> Result<AskResult, String> {
    let key = get_key().ok_or("No API key saved. Add it in settings.")?;
    let body = build_body(question, &s);
    if crate::diag::dev_on() {
        crate::diag::dev_json("request", &body);
    }
    let sources = sources_json(&s);
    let image_dropped = s.image_dropped;
    let transcript_sent = [s.transcript_context.clone(), s.transcript.clone()].into_iter().flatten().collect::<Vec<_>>().join("\n");
    let t0 = std::time::Instant::now();
    let mut transport = |b: &Value, d: &mut dyn FnMut(&str)| http_round(&key, b, d);
    let mut runner = |_name: &str, input: &Value| crate::memory::tool_search(input);
    let r = run_loop(body, &mut transport, &mut runner, on_delta, on_status).map(|o| {
        let mut notes = s.notes.clone();
        if o.tool_calls > 0 {
            notes.push(format!("memory searched {}x", o.tool_calls));
        }
        notes.extend(o.notes);
        let (a, stop) = finish(o.model, &o.stop, o.text, o.usage, notes, t0);
        (a, stop, o.tool_calls)
    });
    match &r {
        Ok((a, stop, tools)) => {
            crate::diag::event("ask", json!({"ms_total": a.ms, "model": a.model, "input_tokens": a.input_tokens, "output_tokens": a.output_tokens,
                "cache_read": a.cache_read_tokens, "cache_write": a.cache_write_tokens, "cost_usd": a.cost_usd, "sources": sources,
                "image_dropped": image_dropped, "stop_reason": stop, "tool_calls": tools, "notes": a.notes}));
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
        "memory_index_chars": s.memory_index.as_ref().map(|m| m.chars().count()),
        "history_turns": s.history.turns.len(),
        "summary": s.transcript_context.as_deref().map(|c| c.contains("Session summary")).unwrap_or(false),
    })
}

/// Accumulates a Messages API SSE stream (message_start, content blocks and their deltas, message_delta, error).
/// `blocks` keeps every content block as the API returned it (text, thinking with signature, tool_use with parsed input, ...)
/// so the assistant message can be appended to the history unchanged.
#[derive(Default, Debug)]
pub struct StreamAcc {
    pub text: String,
    pub stop: String,
    pub model: String,
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub error: Option<String>,
    pub done: bool,
    pub blocks: Vec<Value>,
    partial: Vec<String>,
    /// Indexes of tool_use blocks whose streamed input was not valid JSON.
    pub bad_json: Vec<usize>,
    pub interrupted: Option<String>,
}

pub struct ToolUse {
    pub id: String,
    pub name: String,
    pub input: Value,
    pub bad_json: bool,
}

impl StreamAcc {
    /// The tool_use blocks of this message, in order.
    pub fn tool_uses(&self) -> Vec<ToolUse> {
        self.blocks
            .iter()
            .enumerate()
            .filter(|(_, b)| b["type"] == "tool_use")
            .map(|(i, b)| ToolUse { id: b["id"].as_str().unwrap_or("").into(), name: b["name"].as_str().unwrap_or("").into(), input: b["input"].clone(), bad_json: self.bad_json.contains(&i) })
            .collect()
    }

    /// Feed one SSE line; `on_delta` gets each text chunk as it arrives.
    pub fn feed_line(&mut self, line: &str, on_delta: &mut dyn FnMut(&str)) {
        let Some(d) = line.strip_prefix("data:") else { return };
        let d = d.trim();
        if d.is_empty() || d == "[DONE]" {
            return;
        }
        let Ok(v) = serde_json::from_str::<Value>(d) else { return };
        let g = |u: &Value, k: &str| u[k].as_u64();
        let idx = v["index"].as_u64().map(|i| i as usize);
        match v["type"].as_str().unwrap_or("") {
            "message_start" => {
                let m = &v["message"];
                self.model = m["model"].as_str().unwrap_or("").into();
                let u = &m["usage"];
                self.input = g(u, "input_tokens").unwrap_or(0);
                self.cache_read = g(u, "cache_read_input_tokens").unwrap_or(0);
                self.cache_write = g(u, "cache_creation_input_tokens").unwrap_or(0);
                self.output = g(u, "output_tokens").unwrap_or(0);
            }
            "content_block_start" => {
                if let Some(i) = idx {
                    while self.blocks.len() <= i {
                        self.blocks.push(Value::Null);
                        self.partial.push(String::new());
                    }
                    self.blocks[i] = v["content_block"].clone();
                    self.partial[i].clear();
                }
            }
            "content_block_delta" => {
                let dt = v["delta"]["type"].as_str().unwrap_or("");
                if dt == "text_delta" {
                    if let Some(t) = v["delta"]["text"].as_str() {
                        self.text.push_str(t);
                        if let Some(b) = idx.and_then(|i| self.blocks.get_mut(i)) {
                            let cur = b["text"].as_str().unwrap_or("").to_string();
                            b["text"] = json!(cur + t);
                        }
                        on_delta(t);
                    }
                } else if let Some(b) = idx.and_then(|i| self.blocks.get_mut(i)) {
                    match dt {
                        "thinking_delta" => {
                            let cur = b["thinking"].as_str().unwrap_or("").to_string();
                            b["thinking"] = json!(cur + v["delta"]["thinking"].as_str().unwrap_or(""));
                        }
                        "signature_delta" => {
                            let cur = b["signature"].as_str().unwrap_or("").to_string();
                            b["signature"] = json!(cur + v["delta"]["signature"].as_str().unwrap_or(""));
                        }
                        "input_json_delta" => {
                            if let Some(p) = idx.and_then(|i| self.partial.get_mut(i)) {
                                p.push_str(v["delta"]["partial_json"].as_str().unwrap_or(""));
                            }
                        }
                        _ => {}
                    }
                }
            }
            "content_block_stop" => {
                if let Some(i) = idx {
                    if self.blocks.get(i).map(|b| b["type"] == "tool_use").unwrap_or(false) {
                        let raw = self.partial[i].trim();
                        let parsed = if raw.is_empty() { Some(json!({})) } else { serde_json::from_str::<Value>(raw).ok() };
                        match parsed {
                            Some(p) => self.blocks[i]["input"] = p,
                            None => {
                                self.blocks[i]["input"] = json!({});
                                self.bad_json.push(i);
                            }
                        }
                    }
                }
            }
            "message_delta" => {
                if let Some(s) = v["delta"]["stop_reason"].as_str() {
                    self.stop = s.into();
                }
                let u = &v["usage"];
                if let Some(o) = g(u, "output_tokens") {
                    self.output = o;
                }
                // usage on message_delta is cumulative; take input/cache counts when present and non-zero
                for (k, dst) in [("input_tokens", &mut self.input), ("cache_read_input_tokens", &mut self.cache_read), ("cache_creation_input_tokens", &mut self.cache_write)] {
                    if let Some(x) = g(u, k).filter(|x| *x > 0) {
                        *dst = x;
                    }
                }
            }
            "message_stop" => self.done = true,
            "error" => self.error = Some(v["error"]["message"].as_str().unwrap_or("stream error").to_string()),
            _ => {}
        }
    }
}

/// A complete (non-streamed) Messages response as an accumulator.
pub fn acc_from_message(v: &Value) -> StreamAcc {
    let u = &v["usage"];
    let g = |k: &str| u[k].as_u64().unwrap_or(0);
    let blocks: Vec<Value> = v["content"].as_array().cloned().unwrap_or_default();
    let text = blocks.iter().filter(|b| b["type"] == "text").map(|b| b["text"].as_str().unwrap_or("")).collect::<String>();
    StreamAcc {
        text,
        stop: v["stop_reason"].as_str().unwrap_or("").into(),
        model: v["model"].as_str().unwrap_or("").into(),
        input: g("input_tokens"),
        output: g("output_tokens"),
        cache_read: g("cache_read_input_tokens"),
        cache_write: g("cache_creation_input_tokens"),
        done: true,
        partial: vec![String::new(); blocks.len()],
        blocks,
        ..Default::default()
    }
}

fn finish(model: String, stop: &str, text: String, usage: (u64, u64, u64, u64), mut notes: Vec<String>, t0: std::time::Instant) -> (AskResult, String) {
    let (i, o, cr, cw) = usage;
    let mut answer = text;
    if stop == "refusal" {
        answer = "The model declined to answer this request.".into();
    } else if stop == "max_tokens" {
        notes.push("answer truncated at max_tokens".into());
    }
    notes.push(format!("cache read {cr} / write {cw} tok (uncached input {i})"));
    (
        AskResult {
            answer,
            input_tokens: i + cr + cw,
            output_tokens: o,
            cache_read_tokens: cr,
            cache_write_tokens: cw,
            usage: None,
            cost_usd: crate::usage::cost(i, o, cr, cw),
            ms: t0.elapsed().as_millis(),
            model,
            notes,
        },
        stop.to_string(),
    )
}

fn post(key: &str, body: &Value) -> Result<reqwest::blocking::Response, String> {
    reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(180))
        .build()
        .map_err(|e| e.to_string())?
        .post("https://api.anthropic.com/v1/messages")
        .header("x-api-key", key)
        .header("anthropic-version", "2023-06-01")
        .header("content-type", "application/json")
        .header("anthropic-beta", "server-side-fallback-2026-07-01")
        .body(body.to_string())
        .send()
        .map_err(|e| format!("network: {e}"))
}

/// Failure of one round: `api` errors are real server answers (retrying without streaming is pointless).
pub struct StreamErr {
    pub msg: String,
    pub api: bool,
}

/// One request/response round: streaming, falling back to a plain request on a transport error.
fn http_round(key: &str, body: &Value, on_delta: &mut dyn FnMut(&str)) -> Result<StreamAcc, StreamErr> {
    match stream_round(key, body, on_delta) {
        Err(e) if !e.api => {
            crate::diag::event("stream_fallback", json!({"err": e.msg}));
            plain_round(key, body)
        }
        r => r,
    }
}

fn stream_round(key: &str, body: &Value, on_delta: &mut dyn FnMut(&str)) -> Result<StreamAcc, StreamErr> {
    use std::io::{BufRead, BufReader};
    let mut b = body.clone();
    b["stream"] = json!(true);
    let resp = post(key, &b).map_err(|msg| StreamErr { msg, api: false })?;
    let status = resp.status();
    if !status.is_success() {
        let v: Value = resp.json().unwrap_or(Value::Null);
        return Err(StreamErr { msg: format!("API {status}: {}", v["error"]["message"].as_str().unwrap_or("unknown error")), api: true });
    }
    let mut acc = StreamAcc::default();
    let mut read_err: Option<String> = None;
    for line in BufReader::new(resp).lines() {
        match line {
            Ok(l) => acc.feed_line(&l, on_delta),
            Err(e) => {
                read_err = Some(format!("stream: {e}"));
                break;
            }
        }
        if acc.done || acc.error.is_some() {
            break;
        }
    }
    if let Some(e) = acc.error.take().or(read_err).or_else(|| (!acc.done).then(|| "stream ended early".to_string())) {
        if acc.text.is_empty() {
            return Err(StreamErr { msg: e, api: false });
        }
        acc.interrupted = Some(e);
    }
    if crate::diag::dev_on() {
        crate::diag::dev_json("response", &json!({"streamed": true, "stop": acc.stop, "blocks": acc.blocks, "usage": [acc.input, acc.output, acc.cache_read, acc.cache_write]}));
    }
    Ok(acc)
}

/// Non-streaming round.
fn plain_round(key: &str, body: &Value) -> Result<StreamAcc, StreamErr> {
    let api = |msg: String| StreamErr { msg, api: true };
    let resp = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(120))
        .build()
        .map_err(|e| api(e.to_string()))?
        .post("https://api.anthropic.com/v1/messages")
        .header("x-api-key", key)
        .header("anthropic-version", "2023-06-01")
        .header("content-type", "application/json")
        .header("anthropic-beta", "server-side-fallback-2026-07-01")
        .body(body.to_string())
        .send()
        .map_err(|e| api(format!("network: {e}")))?;
    let status = resp.status();
    let v: Value = resp.json().map_err(|e| api(format!("bad response: {e}")))?;
    if crate::diag::dev_on() {
        crate::diag::dev_json("response", &v);
    }
    if !status.is_success() {
        return Err(api(format!("API {status}: {}", v["error"]["message"].as_str().unwrap_or("unknown error"))));
    }
    Ok(acc_from_message(&v))
}

pub struct LoopOut {
    pub text: String,
    pub stop: String,
    pub model: String,
    pub usage: (u64, u64, u64, u64),
    pub notes: Vec<String>,
    pub tool_calls: usize,
}

pub type Transport<'a> = dyn FnMut(&Value, &mut dyn FnMut(&str)) -> Result<StreamAcc, StreamErr> + 'a;
pub type Runner<'a> = dyn FnMut(&str, &Value) -> Result<String, String> + 'a;

fn tool_result(id: &str, content: String, is_error: bool) -> Value {
    let mut r = json!({"type":"tool_result","tool_use_id":id,"content":content});
    if is_error {
        r["is_error"] = json!(true);
    }
    r
}

/// Run one tool_use block: validate its input, run it, produce the tool_result block.
fn run_tool(u: &ToolUse, runner: &mut Runner) -> Value {
    if u.name != TOOL_NAME {
        return tool_result(&u.id, format!("Unknown tool '{}'.", u.name), true);
    }
    if u.bad_json {
        return tool_result(&u.id, "The tool input was not valid JSON. Retry the call with a JSON object containing a 'query' string.".into(), true);
    }
    let has_query = u.input.get("query").and_then(|q| q.as_str()).map(|q| !q.trim().is_empty()).unwrap_or(false);
    let has_terms = u.input.get("terms").and_then(|t| t.as_array()).map(|t| !t.is_empty()).unwrap_or(false);
    if !has_query && !has_terms {
        return tool_result(&u.id, "Missing search input: provide 'terms' (1-8 words including synonyms) or a 'query' string. Retry the call.".into(), true);
    }
    match runner(&u.name, &u.input) {
        Ok(t) => tool_result(&u.id, t, false),
        Err(e) => tool_result(&u.id, e, true),
    }
}

/// The manual tool loop. Each round's assistant content is appended exactly as returned, followed by one user message
/// holding the tool_result blocks. `tool_choice` stays auto. After `MAX_TOOL_ROUNDS` further tool requests are
/// answered with an error and one last round is made so the model can answer from what it has.
pub fn run_loop(mut body: Value, transport: &mut Transport, runner: &mut Runner, on_delta: &mut dyn FnMut(&str), on_status: &mut dyn FnMut(&str)) -> Result<LoopOut, String> {
    let mut out = LoopOut { text: String::new(), stop: String::new(), model: String::new(), usage: (0, 0, 0, 0), notes: vec![], tool_calls: 0 };
    let (mut tool_rounds, mut exhausted) = (0usize, false);
    loop {
        let sep = !out.text.is_empty() && !out.text.ends_with(char::is_whitespace);
        let mut need_sep = sep;
        let mut wrapped = |d: &str| {
            if need_sep {
                on_delta("\n\n");
                need_sep = false;
            }
            on_delta(d);
        };
        let acc = transport(&body, &mut wrapped).map_err(|e| e.msg)?;
        if sep && !acc.text.is_empty() {
            out.text.push_str("\n\n");
        }
        out.text.push_str(&acc.text);
        out.stop = acc.stop.clone();
        if !acc.model.is_empty() {
            out.model = acc.model.clone();
        }
        out.usage = (out.usage.0 + acc.input, out.usage.1 + acc.output, out.usage.2 + acc.cache_read, out.usage.3 + acc.cache_write);
        crate::diag::event("ask_round", json!({"round": tool_rounds, "stop": acc.stop, "input": acc.input, "output": acc.output, "cache_read": acc.cache_read, "cache_write": acc.cache_write}));
        if let Some(e) = &acc.interrupted {
            out.notes.push(format!("answer interrupted: {e}"));
        }
        let uses = acc.tool_uses();
        if acc.stop != "tool_use" || uses.is_empty() {
            break;
        }
        if exhausted {
            out.notes.push("tool round limit reached".into());
            break;
        }
        let results: Vec<Value> = if tool_rounds >= MAX_TOOL_ROUNDS {
            exhausted = true;
            uses.iter().map(|u| tool_result(&u.id, "Tool budget exhausted for this question. Answer now with what you have.".into(), true)).collect()
        } else {
            tool_rounds += 1;
            on_status("Searching memory…");
            uses.iter()
                .map(|u| {
                    out.tool_calls += 1;
                    run_tool(u, runner)
                })
                .collect()
        };
        let msgs = body["messages"].as_array_mut().ok_or("bad request body")?;
        // keep a single moving breakpoint on the newest tool_result (total stays <= 4)
        for m in msgs.iter_mut() {
            if let Some(c) = m["content"].as_array_mut() {
                for b in c.iter_mut().filter(|b| b["type"] == "tool_result") {
                    if let Some(o) = b.as_object_mut() {
                        o.remove("cache_control");
                    }
                }
            }
        }
        let mut results = results;
        if let Some(last) = results.last_mut() {
            last["cache_control"] = json!({"type":"ephemeral"});
        }
        msgs.push(json!({"role":"assistant","content": acc.blocks}));
        msgs.push(json!({"role":"user","content": results}));
    }
    if out.text.trim().is_empty() && out.stop == "tool_use" {
        out.text = "I could not finish looking that up.".into();
    }
    on_status("");
    Ok(out)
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
    fn hist(n: usize) -> Hist {
        Hist { summary: String::new(), turns: (0..n).map(|i| (format!("Question: q{i}"), format!("a{i}"))).collect() }
    }
    fn bps(b: &Value) -> usize {
        b.to_string().matches("cache_control").count()
    }
    #[test]
    fn breakpoints_and_order() {
        let s = Senses { ocr: Some("x".into()), transcript_context: Some("[Session transcript]\n[10:00:00 Them] old".into()), transcript: Some("[Recent]\n[10:05:00 Me] new".into()), files: Some("f".into()), ..Default::default() };
        let b = build_body("q?", &s);
        let m = b["messages"].as_array().unwrap();
        assert_eq!(m.len(), 1);
        let c = m[0]["content"].as_array().unwrap();
        assert!(c[0]["text"].as_str().unwrap().contains("old")); // session context first
        assert!(c.iter().all(|x| x.get("cache_control").is_none()));
        assert_eq!(bps(&b), 1); // system only
    }
    #[test]
    fn request_shape_with_three_prior_turns() {
        let mut s = Senses { screen_jpeg: Some(vec![1, 2]), transcript_context: Some("[Session transcript]\nold".into()), ..Default::default() };
        s.history = hist(3);
        let b = build_body("next?", &s);
        let m = b["messages"].as_array().unwrap();
        assert_eq!(m.len(), 7);
        assert_eq!(m[0]["role"], "user");
        for (i, x) in m.iter().enumerate() {
            assert_eq!(x["role"], if i % 2 == 0 { "user" } else { "assistant" });
        }
        // breakpoints: system + last two assistant turns only
        assert_eq!(bps(&b), 3);
        assert!(m[1]["content"][0].get("cache_control").is_none());
        assert!(m[3]["content"][0].get("cache_control").is_some());
        assert!(m[5]["content"][0].get("cache_control").is_some());
        assert!(m[6]["content"].to_string().contains("Question: next?"));
        // the only image is in the live message
        assert_eq!(b.to_string().matches("\"type\":\"image\"").count(), 1);
        assert!(m[6]["content"].to_string().contains("\"type\":\"image\""));
        assert!(!m[..6].iter().any(|x| x.to_string().contains("\"image\"")));
        // single prior turn: one breakpoint on it
        s.history = hist(1);
        assert_eq!(bps(&build_body("q", &s)), 2);
    }
    #[test]
    fn folded_summary_prefixes_first_turn() {
        let mut s = Senses::default();
        s.history = hist(2);
        s.history.summary = "- asked about X".into();
        let b = build_body("q", &s);
        let first = b["messages"][0]["content"][0]["text"].as_str().unwrap();
        assert!(first.starts_with("[Earlier in this chat") && first.contains("asked about X") && first.ends_with("Question: q0"));
    }
    #[test]
    fn consecutive_asks_are_append_only_prefix() {
        // ask 1 -> answer -> ask 2: everything before the live message of ask 2 extends ask 1's prior turns unchanged
        let mut s1 = Senses::default();
        s1.history = hist(2);
        let b1 = build_body("q2", &s1);
        let mut s2 = Senses::default();
        s2.history = hist(3);
        let b2 = build_body("q3", &s2);
        assert_eq!(b1["system"], b2["system"]);
        let (m1, m2) = (b1["messages"].as_array().unwrap(), b2["messages"].as_array().unwrap());
        // m1[..4] are the 2 prior pairs; identical bytes in ask 2 except the cache marker moving
        for i in 0..4 {
            let strip = |v: &Value| v.to_string().replace("\"cache_control\":{\"type\":\"ephemeral\"},", "").replace(",\"cache_control\":{\"type\":\"ephemeral\"}", "");
            assert_eq!(strip(&m1[i]), strip(&m2[i]));
        }
        // the previously cached assistant turn (index 3) still carries a breakpoint, so ask 2 reads it
        assert!(m2[3]["content"][0].get("cache_control").is_some());
    }
    #[test]
    fn transcript_included_with_all_senses_off() {
        // a session that has transcript text sends it even though no sense flag is set (build_body is flag-agnostic)
        let s = Senses { transcript_context: Some("[Session transcript]\n[10:00:00 Them] budget is 5k".into()), transcript: Some("[Recent transcript]\n[10:05:00 Me] ok".into()), ..Default::default() };
        let b = build_body("what was the budget?", &s);
        let t = b["messages"][0]["content"].to_string();
        assert!(t.contains("budget is 5k") && t.contains("[10:05:00 Me] ok"));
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
    fn sse_stream_accumulates_text_usage_and_stop() {
        let sse = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"model\":\"claude-sonnet-5-5\",\"usage\":{\"input_tokens\":12,\"cache_read_input_tokens\":3000,\"cache_creation_input_tokens\":200,\"output_tokens\":1}}}\n\n\
event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n\
event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hel\"}}\n\n\
data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"hmm\"}}\n\
data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"lo\"}}\n\
data: {\"type\":\"ping\"}\n\
data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":42}}\n\
data: {\"type\":\"message_stop\"}\n";
        let mut acc = StreamAcc::default();
        let mut got: Vec<String> = vec![];
        for l in sse.lines() {
            acc.feed_line(l, &mut |d| got.push(d.to_string()));
        }
        assert_eq!(got, vec!["Hel", "lo"]);
        assert_eq!((acc.text.as_str(), acc.stop.as_str(), acc.model.as_str()), ("Hello", "end_turn", "claude-sonnet-5-5"));
        assert_eq!((acc.input, acc.output, acc.cache_read, acc.cache_write), (12, 42, 3000, 200));
        assert!(acc.done && acc.error.is_none());
        let (r, stop) = finish(acc.model.clone(), &acc.stop, acc.text.clone(), (12, 42, 3000, 200), vec![], std::time::Instant::now());
        assert_eq!((r.answer.as_str(), stop.as_str(), r.input_tokens), ("Hello", "end_turn", 3212));
        let (r, _) = finish("m".into(), "refusal", "partial".into(), (1, 1, 0, 0), vec![], std::time::Instant::now());
        assert!(r.answer.contains("declined"));
        let mut e = StreamAcc::default();
        e.feed_line("data: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}", &mut |_| {});
        assert_eq!(e.error.as_deref(), Some("Overloaded"));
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

    // ---- tool use

    const TOOL_SSE: &str = "data: {\"type\":\"message_start\",\"message\":{\"model\":\"claude-sonnet-5-5\",\"usage\":{\"input_tokens\":100,\"cache_read_input_tokens\":2000,\"cache_creation_input_tokens\":0,\"output_tokens\":1}}}\n\
data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\"}}\n\
data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"need memory\"}}\n\
data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"SIG\"}}\n\
data: {\"type\":\"content_block_stop\",\"index\":0}\n\
data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\
data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"Checking.\"}}\n\
data: {\"type\":\"content_block_stop\",\"index\":1}\n\
data: {\"type\":\"content_block_start\",\"index\":2,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"search_memory\",\"input\":{}}}\n\
data: {\"type\":\"content_block_delta\",\"index\":2,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"query\\\": \\\"pri\"}}\n\
data: {\"type\":\"content_block_delta\",\"index\":2,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"cing\\\", \\\"kind\\\":\\\"both\\\"}\"}}\n\
data: {\"type\":\"content_block_stop\",\"index\":2}\n\
data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":30}}\n\
data: {\"type\":\"message_stop\"}\n";

    fn final_sse(text: &str) -> String {
        format!("data: {{\"type\":\"message_start\",\"message\":{{\"model\":\"claude-sonnet-5-5\",\"usage\":{{\"input_tokens\":50,\"cache_read_input_tokens\":2100,\"cache_creation_input_tokens\":10,\"output_tokens\":1}}}}}}\n\
data: {{\"type\":\"content_block_start\",\"index\":0,\"content_block\":{{\"type\":\"text\",\"text\":\"\"}}}}\n\
data: {{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{{\"type\":\"text_delta\",\"text\":\"{text}\"}}}}\n\
data: {{\"type\":\"content_block_stop\",\"index\":0}}\n\
data: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"end_turn\"}},\"usage\":{{\"output_tokens\":12}}}}\n\
data: {{\"type\":\"message_stop\"}}\n")
    }


    fn tool_only_sse(parts: &[&str]) -> String {
        let mut s = String::from("data: {\"type\":\"message_start\",\"message\":{\"model\":\"claude-sonnet-5-5\",\"usage\":{\"input_tokens\":1,\"output_tokens\":1}}}\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_9\",\"name\":\"search_memory\",\"input\":{}}}\n");
        for p in parts {
            s += &format!("data: {}\n", json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":p}}));
        }
        s + "data: {\"type\":\"content_block_stop\",\"index\":0}\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":5}}\ndata: {\"type\":\"message_stop\"}\n"
    }
    fn feed(sse: &str, d: &mut dyn FnMut(&str)) -> StreamAcc {
        let mut a = StreamAcc::default();
        for l in sse.lines() {
            a.feed_line(l, d);
        }
        a
    }

    #[test]
    fn sse_tool_use_block_with_input_json_delta() {
        let mut got = vec![];
        let a = feed(TOOL_SSE, &mut |d| got.push(d.to_string()));
        assert_eq!(got, vec!["Checking."]);
        assert_eq!(a.stop, "tool_use");
        assert_eq!(a.blocks.len(), 3);
        assert_eq!(a.blocks[0]["thinking"], "need memory");
        assert_eq!(a.blocks[0]["signature"], "SIG");
        assert_eq!(a.blocks[1]["text"], "Checking.");
        let u = a.tool_uses();
        assert_eq!(u.len(), 1);
        assert_eq!((u[0].id.as_str(), u[0].name.as_str(), u[0].bad_json), ("toolu_1", "search_memory", false));
        assert_eq!(u[0].input, json!({"query":"pricing","kind":"both"}));
        assert_eq!((a.input, a.output, a.cache_read), (100, 30, 2000));
        // truncated / invalid JSON is flagged, input falls back to {}
        let a = feed(&tool_only_sse(&["{\"query\": \"pri", "cing\", \"kind"]), &mut |_| {});
        assert!(a.tool_uses()[0].bad_json);
        assert_eq!(a.tool_uses()[0].input, json!({}));
    }

    #[test]
    fn tool_definition_and_breakpoints() {
        let s = Senses { memory_index: Some("Memory: index\n- 2026-12-18: Pricing".into()), ..Default::default() };
        let b = build_body("q", &s);
        let t = &b["tools"][0];
        assert_eq!((t["name"].as_str(), t["eager_input_streaming"].as_bool()), (Some("search_memory"), Some(true)));
        assert_eq!(t["input_schema"]["properties"]["terms"]["maxItems"], 8);
        assert!(t["description"].as_str().unwrap().contains("synonyms"));
        assert!(b.get("tool_choice").is_none());
        let sys = b["system"].as_array().unwrap();
        assert_eq!(sys.len(), 2);
        assert!(sys[0].get("cache_control").is_none() && sys[1]["cache_control"]["type"] == "ephemeral");
        assert_eq!(sys[1]["text"], "Memory: index\n- 2026-12-18: Pricing");
        // without memory: no tools, no extra system block
        let b = build_body("q", &Senses::default());
        assert!(b.get("tools").is_none() && b["system"].as_array().unwrap().len() == 1);
    }

    #[test]
    fn loop_one_tool_round_then_final_text() {
        let s = Senses { memory_index: Some("idx".into()), history: hist(2), ..Default::default() };
        let body = build_body("what about the pricing thing?", &s);
        let mut reqs: Vec<Value> = vec![];
        let mut n = 0;
        let mut transport = |b: &Value, d: &mut dyn FnMut(&str)| -> Result<StreamAcc, StreamErr> {
            reqs.push(b.clone());
            n += 1;
            Ok(if n == 1 { feed(TOOL_SSE, d) } else { feed(&final_sse("We agreed on tiers."), d) })
        };
        let mut ran: Vec<Value> = vec![];
        let mut runner = |name: &str, i: &Value| -> Result<String, String> {
            assert_eq!(name, "search_memory");
            ran.push(i.clone());
            Ok("## Fri 2026-12-18 - Pricing\nTiers agreed".into())
        };
        let (mut text, mut status) = (String::new(), vec![]);
        let out = run_loop(body, &mut transport, &mut runner, &mut |d| text.push_str(d), &mut |t| status.push(t.to_string())).unwrap();
        assert_eq!(ran, vec![json!({"query":"pricing","kind":"both"})]);
        assert_eq!(status, vec!["Searching memory…", ""]);
        assert_eq!(out.text, "Checking.\n\nWe agreed on tiers.");
        assert_eq!(text, out.text);
        assert_eq!((out.stop.as_str(), out.tool_calls), ("end_turn", 1));
        // usage summed over both rounds
        assert_eq!(out.usage, (150, 42, 4100, 10));
        // second request: history + assistant content verbatim (thinking + signature kept) + tool_result user message
        assert_eq!(reqs.len(), 2);
        let m1 = reqs[0]["messages"].as_array().unwrap();
        let m2 = reqs[1]["messages"].as_array().unwrap();
        assert_eq!(m2.len(), m1.len() + 2);
        assert_eq!(&m2[..m1.len()], &m1[..]); // append-only
        let asst = &m2[m1.len()];
        assert_eq!(asst["role"], "assistant");
        assert_eq!(asst["content"][0]["type"], "thinking");
        assert_eq!(asst["content"][0]["signature"], "SIG");
        assert_eq!(asst["content"][2]["input"], json!({"query":"pricing","kind":"both"}));
        let res = &m2[m1.len() + 1];
        assert_eq!(res["role"], "user");
        assert_eq!(res["content"][0]["type"], "tool_result");
        assert_eq!(res["content"][0]["tool_use_id"], "toolu_1");
        assert!(res["content"][0].get("is_error").is_none());
        assert!(res["content"][0]["content"].as_str().unwrap().contains("Tiers agreed"));
        // tools stay defined, tool_choice untouched, breakpoints <= 4
        assert!(reqs[1].get("tools").is_some() && reqs[1].get("tool_choice").is_none());
        assert!(bps(&reqs[1]) <= 4, "{}", bps(&reqs[1]));
    }

    #[test]
    fn loop_invalid_tool_input_returns_is_error_and_retry_works() {
        let bad = tool_only_sse(&["{\"kind\":", "\"both\"}"]);
        let missing = feed(&bad, &mut |_| {});
        assert_eq!(missing.tool_uses()[0].input, json!({"kind":"both"}));
        // loop-level: missing query -> is_error, runner not called; second round answers
        let mut n = 0;
        let mut reqs: Vec<Value> = vec![];
        let mut transport = |b: &Value, d: &mut dyn FnMut(&str)| -> Result<StreamAcc, StreamErr> {
            reqs.push(b.clone());
            n += 1;
            Ok(if n == 1 { feed(&bad, d) } else { feed(&final_sse("Sorry, nothing."), d) })
        };
        let mut calls = 0;
        let mut runner = |_: &str, _: &Value| -> Result<String, String> {
            calls += 1;
            Ok("x".into())
        };
        let out = run_loop(build_body("q", &Senses { memory_index: Some("i".into()), ..Default::default() }), &mut transport, &mut runner, &mut |_| {}, &mut |_| {}).unwrap();
        assert_eq!(calls, 0);
        assert!(out.text.ends_with("Sorry, nothing."));
        let m = reqs[1]["messages"].as_array().unwrap();
        let r = &m[m.len() - 1]["content"][0];
        assert_eq!(r["is_error"], true);
        assert!(r["content"].as_str().unwrap().contains("query"));
        // bad JSON -> is_error too
        let u = feed(&tool_only_sse(&["{\"query\": \"x", "y"]), &mut |_| {}).tool_uses();
        let r = run_tool(&u[0], &mut |_: &str, _: &Value| Ok("x".into()));
        assert_eq!(r["is_error"], true);
        assert!(r["content"].as_str().unwrap().contains("not valid JSON"));
    }

    #[test]
    fn loop_caps_tool_rounds_and_stops_on_non_tool_stop() {
        // model keeps asking: 3 tool rounds run, the 4th request gets an error result, then one last round
        let mut reqs = 0;
        let mut transport = |_: &Value, d: &mut dyn FnMut(&str)| -> Result<StreamAcc, StreamErr> {
            reqs += 1;
            Ok(feed(TOOL_SSE, d))
        };
        let mut ran = 0;
        let mut runner = |_: &str, _: &Value| -> Result<String, String> {
            ran += 1;
            Ok("r".into())
        };
        let out = run_loop(build_body("q", &Senses { memory_index: Some("i".into()), ..Default::default() }), &mut transport, &mut runner, &mut |_| {}, &mut |_| {}).unwrap();
        assert_eq!(ran, MAX_TOOL_ROUNDS);
        assert_eq!(reqs, MAX_TOOL_ROUNDS + 2);
        assert!(out.notes.iter().any(|n| n.contains("limit")));
        // max_tokens / refusal never loop
        let mt = final_sse("cut").replace("end_turn", "max_tokens");
        let mut transport = |_: &Value, d: &mut dyn FnMut(&str)| -> Result<StreamAcc, StreamErr> { Ok(feed(&mt, d)) };
        let out = run_loop(json!({"messages":[]}), &mut transport, &mut |_: &str, _: &Value| Ok(String::new()), &mut |_| {}, &mut |_| {}).unwrap();
        assert_eq!((out.stop.as_str(), out.tool_calls), ("max_tokens", 0));
    }

    #[test]
    fn non_streamed_message_converts_to_acc() {
        let v = json!({"model":"m","stop_reason":"tool_use","usage":{"input_tokens":5,"output_tokens":6},
            "content":[{"type":"text","text":"hi"},{"type":"tool_use","id":"t","name":"search_memory","input":{"query":"a"}}]});
        let a = acc_from_message(&v);
        assert_eq!((a.text.as_str(), a.stop.as_str(), a.tool_uses().len()), ("hi", "tool_use", 1));
        assert_eq!(a.tool_uses()[0].input, json!({"query":"a"}));
    }
}
