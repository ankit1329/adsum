//! Context tray: what the next ask will include (pieces + token estimates), file pins, a fresh chat, and
//! "continue this chat" from history. Pure reads of app state; the ask command applies the page's exclusions.
use crate::AppState;
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::sync::Arc;
use tauri::{AppHandle, State};

/// Paths of pinned files: kept across asks until removed or a new chat. Unpinned files are used for one ask.
static PINS: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn est(chars: usize) -> u64 {
    chars.div_ceil(4) as u64
}

/// A friendlier app name: "Code.exe" -> "Code", "msedge" -> "Edge".
pub fn pretty_app(a: &str) -> String {
    let a = a.trim_end_matches(".exe").trim_end_matches(".EXE");
    match a.to_ascii_lowercase().as_str() {
        "msedge" => "Edge".into(),
        "chrome" => "Chrome".into(),
        "firefox" => "Firefox".into(),
        "winword" => "Word".into(),
        "excel" => "Excel".into(),
        "powerpnt" => "PowerPoint".into(),
        "outlook" | "olk" => "Outlook".into(),
        "ms-teams" | "teams" => "Teams".into(),
        "explorer" => "File Explorer".into(),
        "windowsterminal" => "Terminal".into(),
        _ => {
            let mut c = a.chars();
            match c.next() {
                Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
                None => String::new(),
            }
        }
    }
}

fn files_json(st: &AppState) -> Vec<Value> {
    let pins = PINS.lock().clone();
    let f = st.files.lock();
    let n_text = f.iter().filter(|i| i.jpeg.is_none()).count().max(1);
    let budget = (30_000 / n_text).max(2000);
    f.iter()
        .map(|i| {
            let tokens = if i.jpeg.is_some() { 1600 } else { est(i.text.as_ref().map(|t| t.chars().count()).unwrap_or(0).min(budget)) };
            let excerpt = i.truncated || i.text.as_ref().map(|t| t.starts_with("[EXCERPT") || t.chars().count() > budget).unwrap_or(false);
            json!({"name": i.name, "path": i.path, "kind": i.kind, "size": i.size, "text": i.text.is_some(), "image": i.jpeg.is_some(), "excerpt": excerpt, "pinned": pins.contains(&i.path), "tokens": tokens})
        })
        .collect()
}

/// What the next ask would include for `question`, with rough token sizes. Cheap: no screen text is read.
#[tauri::command(async)]
pub fn preview_context(st: State<'_, Arc<AppState>>, question: String) -> Value {
    let f = *st.flags.lock();
    let cfg = st.settings.lock().clone();
    let screen = if f.screen {
        match crate::vision::pick_window() {
            Ok(w) => {
                let blocked = crate::guard::is_blocked(&cfg.block_list, w.app_name(), w.title());
                json!({"app": pretty_app(w.app_name()), "title": w.title(), "blocked": blocked, "tokens": if blocked { 0 } else { 2000 }})
            }
            Err(_) => json!({"app": null, "title": "", "blocked": false, "tokens": 0}),
        }
    } else {
        Value::Null
    };
    let files = if f.files { files_json(&st) } else { vec![] };
    let transcript = {
        let t = st.transcript.lock();
        let sum = st.summary.lock();
        if t.is_empty() && sum.is_empty() {
            Value::Null
        } else {
            let chars: usize = t.iter().map(|l| l.text.len() + 24).sum::<usize>() + sum.len();
            json!({"lines": t.len(), "summary": !sum.is_empty(), "tokens": est(chars)})
        }
    };
    let memory = if cfg.memory && question.trim().chars().count() >= 6 {
        // mirrors the ask: a strong-signal pre-fetch (the model can also search memory itself while answering)
        crate::memory::prefetch(&question, &cfg.glossary).map(|m| json!({"tokens": est(m.chars().count()), "preview": m.chars().take(220).collect::<String>()}))
    } else {
        None
    };
    let history = {
        let t = st.thread.lock();
        let h = crate::thread::history(&t);
        let chars: usize = h.turns.iter().map(|(u, a)| u.len() + a.len()).sum::<usize>() + h.summary.len();
        json!({"turns": h.turns.len(), "tokens": est(chars), "folded": !h.summary.is_empty()})
    };
    json!({
        "screen": screen, "files": files, "transcript": transcript, "memory": memory, "camera": f.camera, "history": history,
        "cap": crate::thread::THREAD_CAP_TOKENS, "usage": crate::usage::summary(cfg.budget_usd), "key": crate::ask::get_key().is_some() || crate::mock::on(),
    })
}

/// Exclusions the page sends with an ask ("screen", "files", "transcript", "memory", "camera", "history").
pub fn excluded(ex: &Option<Vec<String>>, what: &str) -> bool {
    ex.as_ref().map(|v| v.iter().any(|s| s == what)).unwrap_or(false)
}

#[tauri::command]
pub fn ctx_pin(path: String, on: bool) {
    let mut p = PINS.lock();
    p.retain(|x| *x != path);
    if on {
        p.push(path);
    }
}

#[tauri::command]
pub fn ctx_remove_file(st: State<'_, Arc<AppState>>, path: String) -> Vec<Value> {
    st.files.lock().retain(|i| i.path != path);
    PINS.lock().retain(|x| *x != path);
    files_json(&st)
}

/// After a successful ask: unpinned files were used once and leave the tray.
#[tauri::command]
pub fn ctx_after_ask(st: State<'_, Arc<AppState>>) -> Vec<Value> {
    let pins = PINS.lock().clone();
    st.files.lock().retain(|i| pins.contains(&i.path));
    files_json(&st)
}

/// New chat: store the current one in memory, clear the thread, files and pins.
#[tauri::command]
pub fn ctx_new_chat(app: AppHandle, st: State<'_, Arc<AppState>>) {
    crate::thread::remember_app(&app);
    crate::thread::save_and_clear(&st);
    st.files.lock().clear();
    PINS.lock().clear();
}

/// "Continue this chat": the current chat is stored, then the old one's Q&A becomes the new thread's prior turns.
#[tauri::command]
pub fn chat_continue(app: AppHandle, st: State<'_, Arc<AppState>>, kind: String, id: i64) -> Result<(), String> {
    let turns = crate::chats::chat_turns(&kind, id)?;
    if turns.is_empty() {
        return Err("nothing to continue".into());
    }
    crate::thread::remember_app(&app);
    crate::thread::save_and_clear(&st);
    for (role, text) in turns {
        let hist = if role == "user" { crate::thread::user_hist("", &text) } else { String::new() };
        crate::thread::push(&st, &role, text, None, hist);
    }
    crate::diag::event("chat_continue", json!({"kind": kind}));
    Ok(())
}
