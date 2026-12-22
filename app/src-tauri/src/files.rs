//! Files sense: dropped paths -> an excerpt (never a whole big file) or name/type/size metadata; images -> shrunk JPEG.
use serde::Serialize;
use std::path::Path;

/// The tray keeps at most this many files (lib.rs drops the oldest unpinned one).
pub const MAX_FILES: usize = 5;

#[derive(Serialize, Clone)]
pub struct FileItem {
    pub name: String,
    pub path: String,
    pub kind: String,
    pub size: u64,
    pub text: Option<String>,
    pub truncated: bool,
    /// images: shrunk JPEG (long edge <= 1280) for the model; not serialised to the UI
    #[serde(skip)]
    pub jpeg: Option<Vec<u8>>,
}

/// Excerpt for `question` (a follow-up like "show sheet 2" or "the pricing section" re-targets it).
pub fn excerpt_for(path: &str, question: &str, budget: usize) -> Result<String, String> {
    let p = Path::new(path);
    let ext = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    if ext == "env" {
        let t = std::fs::read_to_string(p).map_err(|e| e.to_string())?;
        return Ok(crate::winfile::excerpt(&t, question, budget, None, true, None, "env file"));
    }
    crate::winfile::read_for_model(p, None, question, budget).map(|r| r.0)
}

pub fn read(path: &str) -> FileItem {
    let p = Path::new(path);
    let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let size = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
    let mut item = FileItem { name, path: path.into(), kind: if ext.is_empty() { "file".into() } else { ext.clone() }, size, text: None, truncated: false, jpeg: None };
    if crate::winfile::is_image_ext(&ext) {
        if let Ok((j, _)) = crate::winfile::image_jpeg(p) {
            item.jpeg = Some(j);
        }
    } else {
        match excerpt_for(path, "", crate::winfile::FILE_BUDGET) {
            Ok(t) => {
                item.truncated = t.starts_with("[EXCERPT");
                item.text = Some(t);
            }
            Err(e) if e.contains("not supported") || e.contains("no text") => item.text = Some(format!("({e})")),
            Err(_) => {}
        }
    }
    crate::diag::event("file", serde_json::json!({"ftype": item.kind, "size": item.size, "truncated": item.truncated, "resolved": item.text.is_some() || item.jpeg.is_some()}));
    if crate::diag::dev_on() {
        crate::diag::dev_json("file-text", &serde_json::json!({"name": item.name, "text": item.text}));
    }
    item
}