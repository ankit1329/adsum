//! Chat history view: past chats (chats table, grouped per saved chat) and session records (sessions table) from
//! memory.db, newest first, with full-text search; read one; delete one. "Continue" lives in ctx.rs.
use rusqlite::{params, Connection};
use serde_json::{json, Value};

const GROUP: &str = "CASE WHEN chat != 0 THEN chat ELSE -(session_id + 1) END";

fn open() -> Option<Connection> {
    let p = crate::memory::db_path()?;
    p.exists().then(|| crate::memory::open_at(&p).ok()).flatten()
}

fn clip(s: &str, n: usize) -> String {
    let t: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if t.chars().count() <= n {
        t
    } else {
        t.chars().take(n).collect::<String>() + "\u{2026}"
    }
}

/// SQL condition keeping only the search hits, applied before the row limit so old matches are listed too.
fn among(column: &str, only: Option<&[i64]>) -> String {
    match only {
        // numbers only, so safe to inline; an empty list matches nothing
        Some(ids) => format!("{column} IN ({})", ids.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(",")),
        None => "1".into(),
    }
}

fn chat_items(c: &Connection, only: Option<&[i64]>) -> Vec<(i64, Value)> {
    let filter = among("g", only);
    let sql = format!("SELECT g, MIN(ts), MAX(ts), COUNT(*), MAX(session_id), MIN(id) FROM (SELECT *, {GROUP} AS g FROM chats) WHERE {filter} GROUP BY g ORDER BY MAX(ts) DESC LIMIT 300");
    let mut out = vec![];
    let Ok(mut st) = c.prepare(&sql) else { return out };
    let rows: Vec<(i64, i64, i64, i64, i64, i64)> = st
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))
        .map(|it| it.flatten().collect())
        .unwrap_or_default();
    for (g, t0, t1, n, sid, _) in rows {
        let first: String = c
            .query_row(&format!("SELECT text FROM chats WHERE {GROUP} = ?1 AND role = 'user' ORDER BY id LIMIT 1"), params![g], |r| r.get(0))
            .unwrap_or_default();
        let answer: String = c
            .query_row(&format!("SELECT text FROM chats WHERE {GROUP} = ?1 AND role = 'assistant' ORDER BY id LIMIT 1"), params![g], |r| r.get(0))
            .unwrap_or_default();
        let session: String = if sid > 0 { c.query_row("SELECT title FROM sessions WHERE id = ?1", params![sid], |r| r.get(0)).unwrap_or_default() } else { String::new() };
        out.push((t1, json!({"kind": "chat", "id": g, "ts": t0, "last": t1, "turns": n, "title": clip(&first, 90), "snippet": clip(&answer, 140), "session": session})));
    }
    out
}

fn session_items(c: &Connection, only: Option<&[i64]>) -> Vec<(i64, Value)> {
    let mut out = vec![];
    let filter = among("id", only);
    let sql = format!("SELECT id, started_at, COALESCE(ended_at, updated_at), title, participants, summary FROM sessions WHERE summary != '' AND {filter} ORDER BY started_at DESC LIMIT 300");
    let Ok(mut st) = c.prepare(&sql) else { return out };
    let rows: Vec<(i64, i64, i64, String, String, String)> = st
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))
        .map(|it| it.flatten().collect())
        .unwrap_or_default();
    for (id, t0, t1, title, people, summary) in rows {
        let snippet = summary.lines().filter(|l| !l.trim().is_empty() && !l.starts_with("TITLE") && !l.starts_with("WHO")).take(2).collect::<Vec<_>>().join(" ");
        out.push((t0, json!({"kind": "session", "id": id, "ts": t0, "last": t1, "title": if title.is_empty() { "Session".to_string() } else { title }, "people": people, "snippet": clip(&snippet, 140)})));
    }
    out
}

/// Past chats and sessions, newest first; `query` filters with the full-text index (prefix terms, OR-ed).
#[tauri::command(async)]
pub fn chat_list(query: Option<String>) -> Value {
    let Some(c) = open() else { return json!({"items": [], "total": 0}) };
    let q = query.unwrap_or_default();
    let (chats, sessions) = if q.trim().is_empty() {
        (chat_items(&c, None), session_items(&c, None))
    } else {
        let mut kw = crate::memory::keywords(&q);
        if kw.is_empty() {
            kw = q.split_whitespace().map(|w| w.to_lowercase()).filter(|w| w.len() >= 2).collect();
        }
        if kw.is_empty() {
            return json!({"items": [], "total": 0});
        }
        let fq = crate::memory::fts_query(&kw);
        let gs: Vec<i64> = c
            .prepare(&format!("SELECT DISTINCT {GROUP} FROM chats_fts JOIN chats ON chats.id = chats_fts.rowid WHERE chats_fts MATCH ?1 ORDER BY chats.id DESC LIMIT 300"))
            .and_then(|mut s| s.query_map(params![fq], |r| r.get(0)).map(|it| it.flatten().collect()))
            .unwrap_or_default();
        let ss: Vec<i64> = c
            .prepare("SELECT rowid FROM sessions_fts WHERE sessions_fts MATCH ?1 ORDER BY rowid DESC LIMIT 300")
            .and_then(|mut s| s.query_map(params![fq], |r| r.get(0)).map(|it| it.flatten().collect()))
            .unwrap_or_default();
        (chat_items(&c, Some(&gs)), session_items(&c, Some(&ss)))
    };
    let mut all: Vec<(i64, Value)> = chats.into_iter().chain(sessions).collect();
    all.sort_by(|a, b| b.0.cmp(&a.0));
    let total = all.len();
    json!({"items": all.into_iter().take(200).map(|x| x.1).collect::<Vec<_>>(), "total": total})
}

/// (role, text) turns of a stored chat, or a session record as one Q&A pair.
pub fn chat_turns(kind: &str, id: i64) -> Result<Vec<(String, String)>, String> {
    let c = open().ok_or("no memory yet")?;
    if kind == "session" {
        let (title, started, summary): (String, i64, String) =
            c.query_row("SELECT title, started_at, summary FROM sessions WHERE id = ?1", params![id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).map_err(|e| e.to_string())?;
        let when = crate::memory::civil_from_days((started + crate::condense::utc_offset_secs()).div_euclid(86_400)); // local date
        return Ok(vec![
            ("user".into(), format!("Here is my record of an earlier session \"{}\" ({}-{:02}-{:02}). Use it for my next questions.", if title.is_empty() { "Session" } else { &title }, when.0, when.1, when.2)),
            ("assistant".into(), summary),
        ]);
    }
    let mut st = c.prepare(&format!("SELECT role, text FROM chats WHERE {GROUP} = ?1 ORDER BY id")).map_err(|e| e.to_string())?;
    let rows = st.query_map(params![id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).map_err(|e| e.to_string())?;
    Ok(rows.flatten().collect())
}

#[tauri::command(async)]
pub fn chat_get(kind: String, id: i64) -> Result<Value, String> {
    let turns = chat_turns(&kind, id)?;
    let c = open().ok_or("no memory yet")?;
    let ts: Vec<i64> = if kind == "chat" {
        c.prepare(&format!("SELECT ts FROM chats WHERE {GROUP} = ?1 ORDER BY id"))
            .and_then(|mut s| s.query_map(params![id], |r| r.get(0)).map(|it| it.flatten().collect()))
            .unwrap_or_default()
    } else {
        vec![]
    };
    Ok(json!({"kind": kind, "id": id, "turns": turns.iter().enumerate().map(|(i, (r, t))| json!({"role": r, "text": t, "ts": ts.get(i).map(|v| v * 1000)})).collect::<Vec<_>>()}))
}

#[tauri::command(async)]
pub fn chat_delete(kind: String, id: i64) -> Result<(), String> {
    if kind == "session" {
        return crate::memory::memory_delete(id);
    }
    let c = open().ok_or("no memory yet")?;
    c.execute(&format!("DELETE FROM chats WHERE {GROUP} = ?1"), params![id]).map_err(|e| e.to_string())?;
    crate::diag::event("memory", json!({"action": "chat_delete"}));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn groups_and_search() {
        let dir = std::env::temp_dir().join(format!("adsum-chats-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let p = dir.join("m.db");
        let _ = std::fs::remove_file(&p);
        let c = crate::memory::open_at(&p).unwrap();
        crate::memory::save_chat_rows(&c, 0, &[(1_000_000, "user".into(), "penguin budget?".into()), (1_001_000, "assistant".into(), "forty".into())]);
        crate::memory::save_chat_rows(&c, 0, &[(2_000_000, "user".into(), "second chat".into()), (2_001_000, "assistant".into(), "ok".into())]);
        let items = chat_items(&c, None);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].1["title"], "second chat");
        assert_eq!(items[1].1["turns"], 2);
        let g = items[1].1["id"].as_i64().unwrap();
        let fq = crate::memory::fts_query(&crate::memory::keywords("penguin"));
        let hit: i64 = c.query_row(&format!("SELECT {GROUP} FROM chats_fts JOIN chats ON chats.id = chats_fts.rowid WHERE chats_fts MATCH ?1"), params![fq], |r| r.get(0)).unwrap();
        assert_eq!(hit, g);
        assert_eq!(chat_items(&c, Some(&[g])).len(), 1);
        assert!(chat_items(&c, Some(&[])).is_empty());
        drop(c);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
