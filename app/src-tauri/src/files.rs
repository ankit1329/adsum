//! Files sense: dropped paths -> text (capped) or name/type/size metadata.
use serde::Serialize;
use std::io::Read;
use std::path::Path;

const CAP: usize = 50 * 1024;
const TEXT_EXT: &[&str] = &[
    "txt", "md", "json", "csv", "tsv", "log", "xml", "yaml", "yml", "toml", "ini", "rs", "ts", "tsx", "js", "jsx", "py", "java",
    "cs", "go", "c", "h", "cpp", "hpp", "html", "css", "sql", "sh", "ps1", "bat", "cfg", "env", "rst", "tex",
];

#[derive(Serialize, Clone)]
pub struct FileItem {
    pub name: String,
    pub path: String,
    pub kind: String,
    pub size: u64,
    pub text: Option<String>,
    pub truncated: bool,
}

pub fn read(path: &str) -> FileItem {
    let p = Path::new(path);
    let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let size = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
    let mut item = FileItem { name, path: path.into(), kind: if ext.is_empty() { "file".into() } else { ext.clone() }, size, text: None, truncated: false };
    if TEXT_EXT.contains(&ext.as_str()) {
        if let Ok(f) = std::fs::File::open(p) {
            let mut buf = Vec::new();
            let _ = f.take(CAP as u64 + 1).read_to_end(&mut buf);
            item.truncated = buf.len() > CAP;
            buf.truncate(CAP);
            item.text = Some(String::from_utf8_lossy(&buf).into_owned());
        }
    }
    crate::diag::event("file", serde_json::json!({"ftype": item.kind, "size": item.size, "truncated": item.truncated, "resolved": item.text.is_some()}));
    if crate::diag::dev_on() {
        crate::diag::dev_json("file-text", &serde_json::json!({"name": item.name, "text": item.text}));
    }
    item
}
