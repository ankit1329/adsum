//! "The file the user is looking at": window title -> file name, name -> real path (recent files, VS Code
//! workspaces, Explorer selection), safe reading (text formats, docx, xlsx). Contents stay in memory only.
use std::io::Read;
use std::path::{Path, PathBuf};

pub const FILE_CAP: usize = 200 * 1024;
const READ_MAX: u64 = 8 * 1024 * 1024;
const OFFICE_MAX: u64 = 30 * 1024 * 1024;
pub const TEXT_EXT: &[&str] = &[
    "txt", "md", "markdown", "csv", "tsv", "json", "jsonc", "log", "xml", "yaml", "yml", "toml", "ini", "cfg", "conf", "rs", "ts", "tsx", "js", "jsx", "mjs",
    "py", "java", "kt", "cs", "go", "c", "h", "cpp", "hpp", "html", "htm", "css", "scss", "sql", "sh", "ps1", "bat", "cmd", "rst", "tex", "rb", "php", "swift", "vue", "svelte",
];

#[derive(Debug, PartialEq, Clone, Default)]
pub struct TitleFile {
    /// file name candidates (with extension)
    pub names: Vec<String>,
    /// containing folder / workspace name when the title carries one (VS Code)
    pub folder: Option<String>,
}

fn valid_file_name(s: &str) -> bool {
    if s.is_empty() || s.len() > 200 || s != s.trim() || s.chars().any(|c| "\\/:*?\"<>|".contains(c) || c.is_control()) {
        return false;
    }
    match s.rsplit_once('.') {
        Some((stem, ext)) => !stem.is_empty() && (1..=8).contains(&ext.len()) && ext.chars().all(|c| c.is_ascii_alphanumeric()) && ext.chars().any(|c| c.is_ascii_alphabetic()),
        None => false,
    }
}

fn clean_segment(seg: &str) -> String {
    let mut s = seg.trim().trim_start_matches(['*', '●', '•', '·']).trim().to_string();
    for suf in [" [Read-Only]", " (Read-Only)", " [Read Only]", " (Protected View)", " [Compatibility Mode]", " - Compatibility Mode", " - Saved", " - Saved to this PC"] {
        if let Some(x) = s.strip_suffix(suf) {
            s = x.trim().to_string();
        }
    }
    s
}

/// "name.ext - Folder - App" style titles. `app` is the process name (lowercase compare), used for Office name guesses.
pub fn parse_title(title: &str, app: &str) -> Option<TitleFile> {
    let norm = title.replace(" \u{2013} ", " - ").replace(" \u{2014} ", " - ");
    let segs: Vec<String> = norm.split(" - ").map(clean_segment).filter(|s| !s.is_empty()).collect();
    if segs.len() < 2 {
        return None; // a title that is just the app name or just a name
    }
    let body = &segs[..segs.len() - 1]; // last segment is the app
    let app = app.to_lowercase();
    // Office hides extensions by default: "Report - Word"
    let office: &[&str] = if app.contains("winword") {
        &["docx", "docm", "doc"]
    } else if app.contains("excel") {
        &["xlsx", "xlsm", "xls", "csv"]
    } else if app.contains("powerpnt") {
        &["pptx", "pptm", "ppt"]
    } else {
        &[]
    };
    let first = &body[0];
    if valid_file_name(first) {
        let folder = if app.contains("code") && body.len() >= 2 { Some(body[1].trim_end_matches(" [Administrator]").to_string()) } else { None };
        return Some(TitleFile { names: vec![first.clone()], folder });
    }
    if !office.is_empty() && !first.is_empty() && !first.chars().any(|c| "\\/:*?\"<>|".contains(c)) {
        return Some(TitleFile { names: office.iter().map(|e| format!("{first}.{e}")).collect(), folder: None });
    }
    None
}

/// Is the question about "this file / the doc / current sheet" etc.?
pub fn refers_to_file(q: &str) -> bool {
    const DET: &[&str] = &["this", "the", "current", "open", "my", "that", "opened"];
    const NOUN: &[&str] = &[
        "file", "doc", "document", "sheet", "spreadsheet", "workbook", "script", "code", "deck", "presentation", "note", "notes", "log", "csv", "json", "readme",
        "pdf", "program", "source", "config", "text", "report", "page",
    ];
    let toks: Vec<String> = q.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|t| !t.is_empty()).map(String::from).collect();
    toks.iter().enumerate().any(|(i, t)| DET.contains(&t.as_str()) && toks.iter().skip(i + 1).take(2).any(|n| NOUN.contains(&n.as_str())))
}

/// Where Adsum may read from: the user's profile, or the same drive outside system folders. Never credentials/keys.
pub fn path_allowed(p: &Path, profile: &Path) -> bool {
    let norm = |x: &Path| x.to_string_lossy().replace('/', "\\").to_lowercase();
    let (s, prof) = (norm(p), norm(profile));
    let name = p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    let ext = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    if matches!(ext.as_str(), "pem" | "key" | "kdbx" | "pfx" | "p12" | "ppk" | "keychain" | "kdb" | "gpg") || name.starts_with(".env") || name.starts_with("id_rsa") || name.starts_with("id_ed25519") || name.contains("credential") || name.contains("password") || name.contains("secret") {
        return false;
    }
    for bad in ["\\.ssh\\", "\\.aws\\", "\\.gnupg\\", "\\appdata\\", "\\windows\\", "\\program files", "\\programdata\\", "\\$recycle.bin\\"] {
        if s.contains(bad) {
            return false;
        }
    }
    let drive = |x: &str| x.chars().take(2).collect::<String>();
    s.starts_with(&prof) || (!prof.is_empty() && drive(&s) == drive(&prof) && drive(&s).ends_with(':'))
}

// ----------------------------------------------------------------- .lnk (Recent files)

fn u32_at(b: &[u8], o: usize) -> Option<usize> {
    b.get(o..o + 4).map(|x| u32::from_le_bytes([x[0], x[1], x[2], x[3]]) as usize)
}

fn cstr_at(b: &[u8], o: usize, wide: bool) -> Option<String> {
    let s = b.get(o..)?;
    if wide {
        let u: Vec<u16> = s.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|c| *c != 0).collect();
        Some(String::from_utf16_lossy(&u))
    } else {
        let e = s.iter().position(|c| *c == 0)?;
        Some(String::from_utf8_lossy(&s[..e]).into_owned())
    }
}

/// Target path of a Windows shortcut (local files only), parsed from the LinkInfo block.
pub fn lnk_target(b: &[u8]) -> Option<String> {
    if b.len() < 0x4c || u32_at(b, 0)? != 0x4c {
        return None;
    }
    let flags = u32_at(b, 0x14)?;
    let mut o = 0x4c;
    if flags & 1 != 0 {
        o += 2 + b.get(o..o + 2).map(|x| u16::from_le_bytes([x[0], x[1]]) as usize)?; // LinkTargetIDList
    }
    if flags & 2 == 0 {
        return None; // no LinkInfo
    }
    let li = o;
    let hdr = u32_at(b, li + 4)?;
    let lflags = u32_at(b, li + 8)?;
    if lflags & 1 == 0 {
        return None; // not a local path
    }
    let (base, suffix) = if hdr >= 0x24 {
        (cstr_at(b, li + u32_at(b, li + 0x1c)?, true)?, cstr_at(b, li + u32_at(b, li + 0x20)?, true)?)
    } else {
        (cstr_at(b, li + u32_at(b, li + 0x10)?, false)?, cstr_at(b, li + u32_at(b, li + 0x18)?, false)?)
    };
    Some(format!("{}{}", base, suffix))
}

// ----------------------------------------------------------------- resolution

fn profile() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE").map(PathBuf::from)
}

fn recent_dir() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join("Microsoft\\Windows\\Recent"))
}

fn from_recent(name: &str) -> Vec<PathBuf> {
    let Some(dir) = recent_dir() else { return vec![] };
    let want = format!("{}.lnk", name.to_lowercase());
    let mut hits: Vec<(std::time::SystemTime, PathBuf)> = vec![];
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            if e.file_name().to_string_lossy().to_lowercase() == want {
                let mt = e.metadata().and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH);
                if let Ok(b) = std::fs::read(e.path()) {
                    if let Some(t) = lnk_target(&b) {
                        hits.push((mt, PathBuf::from(t)));
                    }
                }
            }
        }
    }
    hits.sort_by(|a, b| b.0.cmp(&a.0));
    hits.into_iter().map(|h| h.1).collect()
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Workspace folders VS Code remembers (storage.json), as local paths.
fn vscode_folders() -> Vec<PathBuf> {
    let Some(a) = std::env::var_os("APPDATA") else { return vec![] };
    let Ok(txt) = std::fs::read_to_string(PathBuf::from(a).join("Code\\User\\globalStorage\\storage.json")) else { return vec![] };
    let mut v = vec![];
    let mut rest = txt.as_str();
    while let Some(i) = rest.find("file:///") {
        let tail = &rest[i + 8..];
        let end = tail.find('"').unwrap_or(tail.len());
        let p = PathBuf::from(percent_decode(&tail[..end]).replace('/', "\\"));
        if p.is_dir() && !v.contains(&p) {
            v.push(p);
        }
        rest = &tail[end..];
    }
    v
}

fn find_in(dir: &Path, name: &str, depth: u32, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let n = e.file_name().to_string_lossy().to_string();
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_file() && n.eq_ignore_ascii_case(name) {
            out.push(e.path());
        } else if ft.is_dir() && depth > 0 && !matches!(n.as_str(), "node_modules" | "target" | ".git" | "dist" | "build" | ".venv" | "__pycache__") && !n.starts_with('.') {
            find_in(&e.path(), name, depth - 1, out);
        }
    }
}

/// Resolve the file named in a window title to a real, allowed path.
pub fn resolve(t: &TitleFile) -> Result<PathBuf, String> {
    let prof = profile().ok_or("no user profile")?;
    let allowed = |p: &PathBuf| p.is_file() && path_allowed(p, &prof);
    for name in &t.names {
        let mut cands = from_recent(name);
        if let Some(folder) = &t.folder {
            // prefer the match inside the named workspace
            cands.sort_by_key(|p| !p.to_string_lossy().to_lowercase().contains(&folder.to_lowercase()));
            for ws in vscode_folders() {
                if ws.file_name().map(|n| n.to_string_lossy().eq_ignore_ascii_case(folder)).unwrap_or(false) {
                    find_in(&ws, name, 4, &mut cands);
                }
            }
        }
        for d in ["Desktop", "Documents", "Downloads"] {
            cands.push(prof.join(d).join(name));
        }
        if let Some(p) = cands.into_iter().find(|p| allowed(p)) {
            return Ok(p);
        }
    }
    Err(format!("could not locate \"{}\" in recent files", t.names.first().cloned().unwrap_or_default()))
}

/// Explorer: folder path + selected item display name (extension may be hidden) -> file.
pub fn resolve_explorer(folder: &Path, sel: &str) -> Result<PathBuf, String> {
    let prof = profile().ok_or("no user profile")?;
    let direct = folder.join(sel);
    let found = if direct.is_file() {
        Some(direct)
    } else {
        let m: Vec<PathBuf> = std::fs::read_dir(folder)
            .map_err(|e| e.to_string())?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file() && p.file_stem().map(|s| s.to_string_lossy().eq_ignore_ascii_case(sel)).unwrap_or(false))
            .collect();
        if m.len() == 1 { m.into_iter().next() } else { None }
    };
    match found {
        Some(p) if path_allowed(&p, &prof) => Ok(p),
        Some(_) => Err("selected file is in a protected location".into()),
        None => Err("could not match the selected Explorer item to one file".into()),
    }
}

// ----------------------------------------------------------------- reading

/// At most `cap` bytes of `text`, centred near the first long line of `anchor` (the visible text) when it is found.
pub fn relevant_slice(text: &str, anchor: Option<&str>, cap: usize) -> String {
    if text.len() <= cap {
        return text.to_string();
    }
    let pos = anchor
        .and_then(|a| a.lines().map(str::trim).find(|l| l.chars().count() >= 20))
        .and_then(|l| text.find(l.chars().take(80).collect::<String>().as_str()))
        .unwrap_or(0);
    let mut end = (pos.saturating_sub(cap / 4) + cap).min(text.len());
    let mut start = end.saturating_sub(cap);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let (mut s, mut e) = (start, end);
    if s > 0 {
        if let Some(n) = text[s..e].find('\n') {
            s += n + 1;
        }
    }
    if e < text.len() {
        if let Some(n) = text[s..e].rfind('\n') {
            e = s + n;
        }
    }
    text[s..e].to_string()
}

// -- tiny XML scanning (docx / xlsx); no XML crate

enum Tok<'a> {
    Open(&'a str, &'a str),
    Close(&'a str),
    Text(&'a str),
}

fn tokens(xml: &str) -> Vec<Tok<'_>> {
    let mut v = vec![];
    let mut i = 0;
    while i < xml.len() {
        if xml.as_bytes()[i] == b'<' {
            let Some(e) = xml[i..].find('>') else { break };
            let inner = &xml[i + 1..i + e];
            i += e + 1;
            if inner.starts_with('?') || inner.starts_with('!') {
                continue;
            }
            if let Some(c) = inner.strip_prefix('/') {
                v.push(Tok::Close(c.trim()));
            } else {
                let inner = inner.trim_end_matches('/');
                let (n, a) = inner.split_once(char::is_whitespace).unwrap_or((inner, ""));
                v.push(Tok::Open(n, a));
                if xml[..i].ends_with("/>") {
                    v.push(Tok::Close(n));
                }
            }
        } else {
            let e = xml[i..].find('<').map(|x| i + x).unwrap_or(xml.len());
            v.push(Tok::Text(&xml[i..e]));
            i = e;
        }
    }
    v
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

fn attr<'a>(attrs: &'a str, key: &str) -> Option<&'a str> {
    let i = attrs.find(&format!("{key}=\""))? + key.len() + 2;
    attrs[i..].split('"').next()
}

pub fn docx_text(xml: &str) -> String {
    let (mut out, mut in_t) = (String::new(), false);
    for t in tokens(xml) {
        match t {
            Tok::Open("w:t", _) => in_t = true,
            Tok::Close("w:t") => in_t = false,
            Tok::Open("w:tab", _) => out.push('\t'),
            Tok::Close("w:p") => out.push('\n'),
            Tok::Text(s) if in_t => out += &unescape(s),
            _ => {}
        }
    }
    out
}

pub fn shared_strings(xml: &str) -> Vec<String> {
    let (mut v, mut cur, mut in_t) = (vec![], String::new(), false);
    for t in tokens(xml) {
        match t {
            Tok::Open("si", _) => cur.clear(),
            Tok::Close("si") => v.push(std::mem::take(&mut cur)),
            Tok::Open("t", _) => in_t = true,
            Tok::Close("t") => in_t = false,
            Tok::Text(s) if in_t => cur += &unescape(s),
            _ => {}
        }
    }
    v
}

pub fn sheet_text(xml: &str, sst: &[String]) -> String {
    let (mut out, mut ty, mut in_v, mut in_t, mut val) = (String::new(), String::new(), false, false, String::new());
    let mut first_in_row = true;
    for t in tokens(xml) {
        match t {
            Tok::Open("row", _) => first_in_row = true,
            Tok::Close("row") => out.push('\n'),
            Tok::Open("c", a) => {
                ty = attr(a, "t").unwrap_or("").to_string();
                val.clear();
            }
            Tok::Open("v", _) => in_v = true,
            Tok::Close("v") => in_v = false,
            Tok::Open("t", _) => in_t = true,
            Tok::Close("t") => in_t = false,
            Tok::Text(s) if in_v || in_t => val += &unescape(s),
            Tok::Close("c") => {
                let cell = if ty == "s" { val.trim().parse::<usize>().ok().and_then(|i| sst.get(i).cloned()).unwrap_or_default() } else { val.clone() };
                if !first_in_row {
                    out.push('\t');
                }
                first_in_row = false;
                out += &cell;
            }
            _ => {}
        }
    }
    out
}

fn zip_entry(z: &mut zip::ZipArchive<std::fs::File>, name: &str) -> Option<String> {
    let mut f = z.by_name(name).ok()?;
    let mut s = String::new();
    (&mut f).take(40 * 1024 * 1024).read_to_string(&mut s).ok()?;
    Some(s)
}

/// Read the file for the model. `anchor` = text currently visible (to pick the relevant part of a big file).
/// Returns (text, note). Text formats, docx, xlsx; anything else is an error (never binaries).
pub fn read_for_model(path: &Path, anchor: Option<&str>) -> Result<(String, String), String> {
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let size = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    let text = if TEXT_EXT.contains(&ext.as_str()) {
        let mut buf = vec![];
        std::fs::File::open(path).map_err(|e| e.to_string())?.take(READ_MAX).read_to_end(&mut buf).map_err(|e| e.to_string())?;
        String::from_utf8_lossy(&buf).into_owned()
    } else if matches!(ext.as_str(), "docx" | "xlsx") {
        if size > OFFICE_MAX {
            return Err("Office file too large".into());
        }
        let mut z = zip::ZipArchive::new(std::fs::File::open(path).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
        if ext == "docx" {
            docx_text(&zip_entry(&mut z, "word/document.xml").ok_or("no document.xml")?)
        } else {
            let sst = zip_entry(&mut z, "xl/sharedStrings.xml").map(|x| shared_strings(&x)).unwrap_or_default();
            let sheet = zip_entry(&mut z, "xl/worksheets/sheet1.xml").ok_or("no sheet1")?;
            sheet_text(&sheet, &sst)
        }
    } else {
        return Err(format!(".{ext} is not a readable type yet (text, docx, xlsx only)"));
    };
    let part = relevant_slice(&text, anchor, FILE_CAP);
    let note = if part.len() < text.len() { format!("{} of {} bytes (relevant part)", part.len(), text.len()) } else { format!("{} bytes", part.len()) };
    Ok((part, note))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(t: &str, a: &str) -> Option<TitleFile> {
        parse_title(t, a)
    }

    #[test]
    fn titles_parse() {
        assert_eq!(p("notes.txt - Notepad", "notepad.exe").unwrap().names, vec!["notes.txt"]);
        assert_eq!(p("*notes.txt - Notepad", "notepad.exe").unwrap().names, vec!["notes.txt"]);
        let v = p("● lib.rs - adsum - Visual Studio Code", "Code.exe").unwrap();
        assert_eq!((v.names, v.folder), (vec!["lib.rs".to_string()], Some("adsum".to_string())));
        assert_eq!(p("Budget 2026.xlsx - Excel", "EXCEL.EXE").unwrap().names, vec!["Budget 2026.xlsx"]);
        assert_eq!(p("Plan.docx \u{2013} Word", "WINWORD.EXE").unwrap().names, vec!["Plan.docx"]);
        assert_eq!(p("Report.docx [Read-Only] - Word", "WINWORD.EXE").unwrap().names, vec!["Report.docx"]);
    }

    #[test]
    fn office_hidden_extension_guesses() {
        let t = p("Quarterly - Excel", "EXCEL.EXE").unwrap();
        assert!(t.names.contains(&"Quarterly.xlsx".to_string()));
        assert!(p("Quarterly - Notepad", "notepad.exe").is_none());
    }

    #[test]
    fn non_files_rejected() {
        assert!(p("Notepad", "notepad.exe").is_none());
        assert!(p("Inbox - Outlook", "olk.exe").is_none());
        assert!(p("Dr. Smith - Google Chrome", "chrome.exe").is_none());
        assert!(p("a/b.txt - Notepad", "notepad.exe").is_none());
    }

    #[test]
    fn question_refers_to_file() {
        assert!(refers_to_file("Summarize this file"));
        assert!(refers_to_file("what does the doc say about pricing?"));
        assert!(refers_to_file("review my open script"));
        assert!(!refers_to_file("what time is the meeting"));
        assert!(!refers_to_file("explain this error"));
    }

    #[test]
    fn path_policy() {
        let prof = Path::new("C:\\Users\\Me");
        assert!(path_allowed(Path::new("C:\\Users\\Me\\Documents\\a.txt"), prof));
        assert!(path_allowed(Path::new("C:\\work\\a.txt"), prof)); // same drive
        assert!(!path_allowed(Path::new("D:\\other\\a.txt"), prof));
        assert!(!path_allowed(Path::new("C:\\Windows\\System32\\a.txt"), prof));
        assert!(!path_allowed(Path::new("C:\\Users\\Me\\.ssh\\config"), prof));
        assert!(!path_allowed(Path::new("C:\\Users\\Me\\AppData\\Roaming\\x.txt"), prof));
        assert!(!path_allowed(Path::new("C:\\Users\\Me\\Documents\\.env"), prof));
        assert!(!path_allowed(Path::new("C:\\Users\\Me\\Documents\\vault.kdbx"), prof));
    }

    #[test]
    fn slice_picks_visible_part() {
        let big: String = (0..20000).map(|i| format!("line number {i} with some padding text\n")).collect();
        assert!(big.len() > FILE_CAP);
        let anchor = "xx\nline number 15000 with some padding text\nmore";
        let s = relevant_slice(&big, Some(anchor), FILE_CAP);
        assert!(s.len() <= FILE_CAP && s.contains("line number 15000 with"));
        let head = relevant_slice(&big, None, FILE_CAP);
        assert!(head.starts_with("line number 0 "));
        assert_eq!(relevant_slice("short", None, FILE_CAP), "short");
    }

    #[test]
    fn office_xml() {
        let d = "<w:document><w:body><w:p><w:r><w:t>Hello</w:t></w:r><w:r><w:t xml:space=\"preserve\"> &amp; world</w:t></w:r></w:p><w:p><w:r><w:t>Two</w:t></w:r></w:p></w:body></w:document>";
        assert_eq!(docx_text(d), "Hello & world\nTwo\n");
        let sst = shared_strings("<sst><si><t>Name</t></si><si><t>Qty</t></si></sst>");
        let sh = "<worksheet><sheetData><row r=\"1\"><c r=\"A1\" t=\"s\"><v>0</v></c><c r=\"B1\" t=\"s\"><v>1</v></c></row><row r=\"2\"><c r=\"A2\" t=\"inlineStr\"><is><t>Bolt</t></is></c><c r=\"B2\"><v>12</v></c></row></sheetData></worksheet>";
        assert_eq!(sheet_text(sh, &sst), "Name\tQty\nBolt\t12\n");
    }

    #[test]
    fn lnk_parse_ansi() {
        // minimal synthetic lnk: header(0x4c) with HasLinkInfo only, LinkInfo with local base path + suffix (ANSI)
        let mut b = vec![0u8; 0x4c];
        b[0] = 0x4c;
        b[0x14] = 2;
        let base = b"C:\\Users\\Me\\Documents\\\0";
        let suffix = b"a.txt\0";
        let li_hdr = 0x1c;
        let mut li = vec![0u8; li_hdr];
        let total = li_hdr + base.len() + suffix.len() + 1;
        li[0..4].copy_from_slice(&(total as u32).to_le_bytes());
        li[4..8].copy_from_slice(&(li_hdr as u32).to_le_bytes());
        li[8] = 1;
        li[0x10..0x14].copy_from_slice(&(li_hdr as u32).to_le_bytes());
        li[0x18..0x1c].copy_from_slice(&((li_hdr + base.len()) as u32).to_le_bytes());
        li.extend_from_slice(base);
        li.extend_from_slice(suffix);
        li.push(0);
        b.extend(li);
        assert_eq!(lnk_target(&b).unwrap(), "C:\\Users\\Me\\Documents\\a.txt");
    }
}
