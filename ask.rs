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
    if !u.input.get("query").and_then(|q| q.as_str()).map(|q| !q.trim().is_empty()).unwrap_or(false) {
        return tool_result(&u.id, "Missing required string field 'query'. Retry the call with a search query.".into(), true);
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

