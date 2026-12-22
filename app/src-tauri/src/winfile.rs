//! "The file the user is looking at": window title -> file name, name -> real path (recent files, VS Code
//! workspaces, Explorer selection), safe reading (text formats, docx, xlsx). Contents stay in memory only.
use std::io::Read;
use std::path::{Path, PathBuf};

pub const FILE_CAP: usize = 200 * 1024;
const READ_MAX: u64 = 8 * 1024 * 1024;
const OFFICE_MAX: u64 = 30 * 1024 * 1024;
const OFFICE_TEXT_CAP: usize = 60_000;
const CSV_RAW_MAX: usize = 60_000;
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
            // sliced as bytes: a '%' followed by a non-ASCII character must not split it
            if let Some(v) = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) {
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


// ----------------------------------------------------------------- Explorer (Shell COM) and name lookup

#[derive(Debug, Default, Clone)]
pub struct ExplorerState {
    /// folder shown in the active tab (None for virtual folders such as This PC)
    pub folder: Option<PathBuf>,
    /// selected items that are real paths
    pub selected: Vec<PathBuf>,
}

mod shell {
    use super::ExplorerState;
    use std::path::PathBuf;
    use windows::core::{Interface, VARIANT};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IServiceProvider, CLSCTX_ALL, COINIT_APARTMENTTHREADED};
    use windows::Win32::UI::Shell::{
        IFolderView2, IPersistFolder2, IShellBrowser, IShellItemArray, IShellWindows, IWebBrowser2, SHGetPathFromIDListW, ShellWindows, SID_STopLevelBrowser, SIGDN_FILESYSPATH,
    };
    use windows::Win32::UI::WindowsAndMessaging::IsWindowVisible;

    unsafe fn selection(fv: &IFolderView2) -> Vec<PathBuf> {
        let mut out = vec![];
        if let Ok(arr) = fv.GetSelection::<bool>(false) {
            for i in 0..arr.GetCount().unwrap_or(0).min(50) {
                if let Ok(it) = arr.GetItemAt(i) {
                    if let Ok(n) = it.GetDisplayName(SIGDN_FILESYSPATH) {
                        out.push(PathBuf::from(n.to_string().unwrap_or_default()));
                        CoTaskMemFree(Some(n.0 as *const _));
                    }
                }
            }
        }
        out
    }

    unsafe fn folder(fv: &IFolderView2) -> Option<PathBuf> {
        let pf: IPersistFolder2 = fv.GetFolder().ok()?;
        let pidl = pf.GetCurFolder().ok()?;
        let mut buf = [0u16; 260];
        let ok = SHGetPathFromIDListW(pidl, &mut buf).as_bool();
        CoTaskMemFree(Some(pidl as *const _));
        if !ok {
            return None;
        }
        let n = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
        Some(PathBuf::from(String::from_utf16_lossy(&buf[..n])))
    }

    /// State of the Explorer window `hwnd`; with several tabs the visible (active) tab wins.
    pub fn state(hwnd: isize) -> Result<ExplorerState, String> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let r = (|| -> windows::core::Result<Option<ExplorerState>> {
                let sw: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_ALL)?;
                let mut fallback = None;
                for i in 0..sw.Count()? {
                    let Ok(d) = sw.Item(&VARIANT::from(i)) else { continue };
                    let Ok(wb) = d.cast::<IWebBrowser2>() else { continue };
                    if wb.HWND().map(|h| h.0 as isize).unwrap_or(0) != hwnd {
                        continue;
                    }
                    let Ok(sp) = d.cast::<IServiceProvider>() else { continue };
                    let Ok(sb) = sp.QueryService::<IShellBrowser>(&SID_STopLevelBrowser) else { continue };
                    let Ok(sv) = sb.QueryActiveShellView() else { continue };
                    let visible = sv.GetWindow().map(|w: HWND| IsWindowVisible(w).as_bool()).unwrap_or(true);
                    let Ok(fv) = sv.cast::<IFolderView2>() else { continue };
                    let st = ExplorerState { folder: folder(&fv), selected: selection(&fv) };
                    if visible {
                        return Ok(Some(st));
                    }
                    fallback.get_or_insert(st);
                }
                Ok(fallback)
            })();
            CoUninitialize();
            match r {
                Ok(Some(s)) => Ok(s),
                Ok(None) => Err("Explorer window not found in Shell windows".into()),
                Err(e) => Err(e.to_string()),
            }
        }
    }
}

/// Folder + selection of an Explorer window (Shell COM, a few ms; bounded by a hard timeout on a worker thread).
pub fn explorer_state(hwnd: isize) -> Result<ExplorerState, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    let _ = std::thread::Builder::new().name("explorer-com".into()).spawn(move || {
        let _ = tx.send(shell::state(hwnd));
    });
    rx.recv_timeout(std::time::Duration::from_millis(1500)).map_err(|_| "Explorer query timed out".to_string())?
}

/// Explorer windows that Shell COM does not list (separate-process windows): fall back to a folder path in the title.
pub fn explorer_state_or_title(hwnd: isize, title: &str) -> Result<ExplorerState, String> {
    explorer_state(hwnd).or_else(|e| {
        let t = title.rsplit_once(" - ").map(|x| x.0).unwrap_or(title).trim();
        let p = PathBuf::from(t);
        if p.is_absolute() && p.is_dir() {
            Ok(ExplorerState { folder: Some(p), selected: vec![] })
        } else {
            Err(e)
        }
    })
}

/// File names mentioned in a question ("what's in vr_file_paths.csv?"), in order, de-duplicated.
pub fn mentioned_names(q: &str) -> Vec<String> {
    let mut v: Vec<String> = vec![];
    for tok in q.split_whitespace() {
        let t = tok.trim_matches(|c: char| "\"'`()[]{}<>,;:!?".contains(c)).trim_end_matches('.');
        let t = t.rsplit(['\\', '/']).next().unwrap_or(t); // a pasted path -> its file name
        if valid_file_name(t) && !v.iter().any(|x| x.eq_ignore_ascii_case(t)) {
            v.push(t.to_string());
        }
    }
    v
}

fn norm_name(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

fn edit_distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut cur = vec![i];
        for j in 1..=b.len() {
            cur.push((prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + usize::from(a[i - 1] != b[j - 1])));
        }
        prev = cur;
    }
    prev[b.len()]
}

/// Pick `name` among a directory listing: exact (case-insensitive), then same normalised stem + extension
/// (ignoring `_`, spaces, "(1)"), then at most 2 typos in the stem. Returns (index, edit distance).
pub fn best_match(name: &str, listing: &[String]) -> Option<(usize, usize)> {
    if let Some(i) = listing.iter().position(|n| n.eq_ignore_ascii_case(name)) {
        return Some((i, 0));
    }
    let (stem, ext) = name.rsplit_once('.').unwrap_or((name, ""));
    let ns = norm_name(stem);
    let mut best: Option<(usize, usize)> = None;
    for (i, n) in listing.iter().enumerate() {
        let (s2, e2) = n.rsplit_once('.').unwrap_or((n, ""));
        if !e2.eq_ignore_ascii_case(ext) {
            continue;
        }
        let n2 = norm_name(s2);
        let d = if n2 == ns {
            1
        } else if n2.trim_end_matches(|c: char| c.is_ascii_digit()) == ns {
            2 // "name (1)"
        } else {
            edit_distance(&n2, &ns) + 1
        };
        let tol = if ns.chars().count() >= 8 { 3 } else { 2 }; // distance + 1
        if d <= tol && best.map(|b| d < b.1).unwrap_or(true) {
            best = Some((i, d));
        }
    }
    best
}

fn list_files(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir).map(|rd| rd.flatten().filter(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false)).map(|e| e.file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default()
}

/// Look for `name` in `dirs` (in order; an exact hit anywhere beats a fuzzy one). Only allowed paths.
pub fn find_named(name: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    find_named_d(name, dirs).map(|x| x.0)
}

/// `name` plus the up-to-3 words before it in the question ("vr file paths.csv" for a file called vr_file_paths.csv).
pub fn name_variants(q: &str, name: &str) -> Vec<String> {
    let words: Vec<&str> = q.split_whitespace().collect();
    let mut v = vec![name.to_string()];
    if let Some(i) = words.iter().position(|w| w.trim_matches(|c: char| "\"'`()[]{}<>,;:!?".contains(c)).trim_end_matches('.').eq_ignore_ascii_case(name)) {
        for k in 1..=3.min(i) {
            let pre: Vec<String> = words[i - k..i].iter().map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()).to_string()).collect();
            if pre.iter().all(|w| !w.is_empty()) {
                v.push(format!("{} {}", pre.join(" "), name));
            }
        }
    }
    v
}

pub fn find_named_d(name: &str, dirs: &[PathBuf]) -> Option<(PathBuf, usize)> {
    let prof = profile()?;
    let mut fuzzy: Option<(usize, PathBuf)> = None;
    for d in dirs {
        let listing = list_files(d);
        if let Some((i, dist)) = best_match(name, &listing) {
            let p = d.join(&listing[i]);
            if !path_allowed(&p, &prof) {
                continue;
            }
            if dist == 0 {
                return Some((p, 0));
            }
            if fuzzy.as_ref().map(|f| dist < f.0).unwrap_or(true) {
                fuzzy = Some((dist, p));
            }
        }
    }
    fuzzy.map(|f| (f.1, f.0))
}

fn user_dirs() -> Vec<PathBuf> {
    profile().map(|p| ["Downloads", "Desktop", "Documents"].iter().map(|d| p.join(d)).collect()).unwrap_or_default()
}

/// Which file(s) is the user pointing at? Order: a file named in the question (looked up in the Explorer folder when
/// `explorer` is given, then Downloads/Desktop/Documents), then the Explorer selection, then (`use_title`) the window title.
/// Returns (paths, how) or the reason nothing was found.
pub fn locate(question: &str, explorer: Option<&ExplorerState>, title: Option<&TitleFile>, use_title: bool) -> Result<(Vec<PathBuf>, String), String> {
    let prof = profile().ok_or("no user profile")?;
    let mut dirs: Vec<PathBuf> = explorer.and_then(|e| e.folder.clone()).into_iter().collect();
    dirs.extend(user_dirs());
    let mut hits: Vec<PathBuf> = vec![];
    let names = mentioned_names(question);
    for n in &names {
        let best = name_variants(question, n).iter().filter_map(|v| find_named_d(v, &dirs)).min_by_key(|x| x.1);
        if let Some((p, _)) = best {
            if !hits.contains(&p) {
                hits.push(p);
            }
        }
    }
    if !hits.is_empty() {
        hits.truncate(3);
        return Ok((hits, "named in question".into()));
    }
    if let Some(e) = explorer {
        let sel: Vec<PathBuf> = e.selected.iter().filter(|p| p.is_file()).cloned().collect();
        if let Some(p) = sel.iter().find(|p| !path_allowed(p, &prof)) {
            let _ = p;
            return Err("selected file is in a protected location".into());
        }
        if !sel.is_empty() {
            return Ok((sel.into_iter().take(3).collect(), "Explorer selection".into()));
        }
        if !use_title || names.is_empty() {
            return Err(if names.is_empty() { "nothing selected in Explorer".into() } else { format!("\"{}\" not found in the Explorer folder, Downloads, Desktop or Documents", names[0]) });
        }
    }
    if let Some(n) = names.first() {
        if title.is_none() || !use_title {
            return Err(format!("\"{n}\" not found in Downloads, Desktop or Documents"));
        }
    }
    match title {
        Some(t) if use_title => resolve(t).map(|p| (vec![p], "window title".into())),
        _ => Err("no file named or open".into()),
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


// -- tiny XML scanning (docx / xlsx); no XML crate. Lazy, so a huge sheet is never tokenised in full.

enum Tok<'a> {
    Open(&'a str, &'a str),
    Close(&'a str),
    Text(&'a str),
}

struct Toks<'a> {
    xml: &'a str,
    i: usize,
    pending: Option<&'a str>,
}

fn tokens(xml: &str) -> Toks<'_> {
    Toks { xml, i: 0, pending: None }
}

impl<'a> Iterator for Toks<'a> {
    type Item = Tok<'a>;
    fn next(&mut self) -> Option<Tok<'a>> {
        if let Some(n) = self.pending.take() {
            return Some(Tok::Close(n));
        }
        loop {
            if self.i >= self.xml.len() {
                return None;
            }
            if self.xml.as_bytes()[self.i] == b'<' {
                let e = self.xml[self.i..].find('>')?;
                let inner = &self.xml[self.i + 1..self.i + e];
                self.i += e + 1;
                if inner.starts_with('?') || inner.starts_with('!') {
                    continue;
                }
                if let Some(c) = inner.strip_prefix('/') {
                    return Some(Tok::Close(c.trim()));
                }
                let selfclose = inner.ends_with('/');
                let inner = inner.trim_end_matches('/');
                let (n, a) = inner.split_once(char::is_whitespace).unwrap_or((inner, ""));
                if selfclose {
                    self.pending = Some(n);
                }
                return Some(Tok::Open(n, a));
            }
            let e = self.xml[self.i..].find('<').map(|x| self.i + x).unwrap_or(self.xml.len());
            let t = &self.xml[self.i..e];
            self.i = e;
            return Some(Tok::Text(t));
        }
    }
}

fn unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out += &rest[..i];
        let tail = &rest[i..];
        let Some(e) = tail.find(';').filter(|e| *e <= 10) else {
            out.push('&');
            rest = &tail[1..];
            continue;
        };
        let ent = &tail[1..e];
        let ch = match ent {
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "amp" => Some('&'),
            _ => ent
                .strip_prefix("#x")
                .and_then(|h| u32::from_str_radix(h, 16).ok())
                .or_else(|| ent.strip_prefix('#').and_then(|d| d.parse().ok()))
                .and_then(char::from_u32),
        };
        match ch {
            Some(c) => out.push(c),
            None => out += &tail[..=e],
        }
        rest = &tail[e + 1..];
    }
    out + rest
}

fn attr<'a>(attrs: &'a str, key: &str) -> Option<&'a str> {
    let pat = format!("{key}=\"");
    let mut from = 0;
    while let Some(i) = attrs[from..].find(&pat) {
        let at = from + i;
        if at == 0 || attrs.as_bytes()[at - 1].is_ascii_whitespace() {
            return attrs[at + pat.len()..].split('"').next();
        }
        from = at + pat.len();
    }
    None
}

/// Paragraphs as lines; tables as one line per row with cells separated by " | ".
pub fn docx_text(xml: &str) -> String {
    let (mut out, mut in_t, mut tbl, mut heading, mut para_start) = (String::new(), false, 0usize, false, 0usize);
    for t in tokens(xml) {
        match t {
            Tok::Open("w:p", _) => {
                heading = false;
                para_start = out.len();
            }
            Tok::Open("w:pStyle", a) => {
                let v = attr(a, "w:val").unwrap_or("");
                heading = v.starts_with("Heading") || v == "Title";
            }
            Tok::Open("w:tbl", _) => tbl += 1,
            Tok::Close("w:tbl") => {
                tbl = tbl.saturating_sub(1);
                if tbl == 0 && !out.ends_with('\n') {
                    out.push('\n');
                }
            }
            Tok::Open("w:t", _) => in_t = true,
            Tok::Close("w:t") => in_t = false,
            Tok::Open("w:tab", _) => out.push('\t'),
            Tok::Open("w:br", _) | Tok::Open("w:cr", _) => out.push(if tbl > 0 { ' ' } else { '\n' }),
            Tok::Close("w:p") => {
                if heading && tbl == 0 && out.len() > para_start {
                    out.insert_str(para_start, "## ");
                }
                out.push(if tbl > 0 { ' ' } else { '\n' })
            }
            Tok::Close("w:tc") => {
                while out.ends_with(' ') {
                    out.pop();
                }
                out += " | ";
            }
            Tok::Close("w:tr") => {
                while out.ends_with(' ') || out.ends_with('|') {
                    out.pop();
                }
                out.push('\n');
            }
            Tok::Text(s) if in_t => out += &unescape(s),
            _ => {}
        }
    }
    out
}

/// Shared strings in index order; rich-text runs are joined, phonetic hints (rPh) skipped.
pub fn shared_strings(xml: &str) -> Vec<String> {
    let (mut v, mut cur, mut in_t, mut in_ph) = (vec![], String::new(), false, false);
    for t in tokens(xml) {
        match t {
            Tok::Open("si", _) => cur.clear(),
            Tok::Close("si") => v.push(std::mem::take(&mut cur)),
            Tok::Open("rPh", _) => in_ph = true,
            Tok::Close("rPh") => in_ph = false,
            Tok::Open("t", _) => in_t = true,
            Tok::Close("t") => in_t = false,
            Tok::Text(s) if in_t && !in_ph => cur += &unescape(s),
            _ => {}
        }
    }
    v
}

fn col_index(r: &str) -> Option<usize> {
    let letters: Vec<u8> = r.bytes().take_while(|b| b.is_ascii_alphabetic()).collect();
    if letters.is_empty() {
        return None;
    }
    Some(letters.iter().fold(0usize, |a, b| a * 26 + (b.to_ascii_uppercase() - b'A' + 1) as usize) - 1)
}

fn csv_field(s: &str, out: &mut String) {
    if s.contains([',', '"', '\n', '\r']) {
        out.push('"');
        out.push_str(&s.replace('"', "\"\""));
        out.push('"');
    } else {
        out.push_str(s);
    }
}

/// One worksheet as CSV lines in row/column order (sparse cells placed by their r="B3" reference; empty rows skipped).
/// Stops adding rows once `budget` chars are used. Returns (text, rows written, total rows in the sheet, cut short).
pub fn sheet_csv(xml: &str, sst: &[String], budget: usize) -> (String, usize, usize, bool) {
    let (mut out, mut written, mut total) = (String::new(), 0usize, 0usize);
    let mut cells: Vec<(usize, String)> = vec![];
    let (mut ty, mut col, mut val) = (String::new(), 0usize, String::new());
    let (mut in_v, mut in_t, mut in_ph, mut next_col, mut full) = (false, false, false, 0usize, false);
    for t in tokens(xml) {
        match t {
            Tok::Open("row", _) => {
                total += 1;
                cells.clear();
                next_col = 0;
            }
            Tok::Close("row") => {
                if !cells.is_empty() && !full {
                    let width = cells.iter().map(|c| c.0).max().unwrap_or(0) + 1;
                    let mut line = String::new();
                    let mut it = cells.iter().peekable();
                    for c in 0..width {
                        if c > 0 {
                            line.push(',');
                        }
                        if it.peek().map(|x| x.0 == c).unwrap_or(false) {
                            csv_field(&it.next().unwrap().1, &mut line);
                        }
                    }
                    if out.len() + line.len() > budget && written > 0 {
                        full = true;
                    } else {
                        out += &line;
                        out.push('\n');
                        written += 1;
                    }
                }
            }
            Tok::Open("c", a) => {
                ty = attr(a, "t").unwrap_or("n").to_string();
                col = attr(a, "r").and_then(col_index).unwrap_or(next_col);
                next_col = col + 1;
                val.clear();
            }
            Tok::Open("v", _) => in_v = true,
            Tok::Close("v") => in_v = false,
            Tok::Open("rPh", _) => in_ph = true,
            Tok::Close("rPh") => in_ph = false,
            Tok::Open("t", _) => in_t = true,
            Tok::Close("t") => in_t = false,
            Tok::Text(s) if (in_v || in_t) && !in_ph && !full => val += &unescape(s),
            Tok::Close("c") if !full => {
                let cell = match ty.as_str() {
                    "s" => val.trim().parse::<usize>().ok().and_then(|i| sst.get(i).cloned()).unwrap_or_default(),
                    "b" => match val.trim() {
                        "1" => "TRUE".into(),
                        "0" => "FALSE".into(),
                        x => x.into(),
                    },
                    _ => val.trim_end_matches('\n').to_string(),
                };
                if !cell.is_empty() {
                    cells.push((col, cell));
                }
            }
            _ => {}
        }
    }
    (out, written, total, full)
}

/// (sheet name, entry path inside the zip) in workbook order.
fn sheet_list(workbook: &str, rels: &str) -> Vec<(String, String)> {
    let mut targets = std::collections::HashMap::new();
    for t in tokens(rels) {
        if let Tok::Open("Relationship", a) = t {
            if let (Some(id), Some(tg)) = (attr(a, "Id"), attr(a, "Target")) {
                targets.insert(id.to_string(), tg.to_string());
            }
        }
    }
    let mut v = vec![];
    for t in tokens(workbook) {
        if let Tok::Open("sheet", a) = t {
            let name = unescape(attr(a, "name").unwrap_or("Sheet"));
            let rid = attr(a, "r:id").or_else(|| attr(a, "id"));
            if let Some(tg) = rid.and_then(|r| targets.get(r)) {
                let path = match tg.strip_prefix('/') {
                    Some(abs) => abs.to_string(),
                    None => format!("xl/{}", tg.trim_start_matches("./")),
                };
                v.push((name, path));
            }
        }
    }
    v
}

fn zip_entry<R: Read + std::io::Seek>(z: &mut zip::ZipArchive<R>, name: &str) -> Option<String> {
    let mut f = z.by_name(name).ok()?;
    let mut s = String::new();
    (&mut f).take(64 * 1024 * 1024).read_to_string(&mut s).ok()?;
    Some(s)
}

/// Every sheet as "## Sheet: name" + CSV; shared strings, inline strings, numbers, booleans resolved. At most `cap` chars.
pub fn xlsx_text<R: Read + std::io::Seek>(z: &mut zip::ZipArchive<R>, cap: usize) -> Result<String, String> {
    let sst = zip_entry(z, "xl/sharedStrings.xml").map(|x| shared_strings(&x)).unwrap_or_default();
    let mut sheets = match (zip_entry(z, "xl/workbook.xml"), zip_entry(z, "xl/_rels/workbook.xml.rels")) {
        (Some(w), Some(r)) => sheet_list(&w, &r),
        _ => vec![],
    };
    if sheets.is_empty() {
        sheets.push(("Sheet1".into(), "xl/worksheets/sheet1.xml".into()));
    }
    let mut out = String::new();
    let n = sheets.len();
    let mut any = false;
    for (i, (name, path)) in sheets.iter().enumerate() {
        let Some(xml) = zip_entry(z, path) else { continue };
        any = true;
        let left = cap.saturating_sub(out.len());
        let budget = (left / (n - i)).max(2000).min(left);
        let (csv, written, total, cut) = sheet_csv(&xml, &sst, budget);
        out += &format!("## Sheet {}: {name} ({total} rows)\n", i + 1);
        out += &csv;
        if cut {
            out += &format!("[sheet truncated: first {written} of {total} rows shown]\n");
        }
        if left == 0 {
            break;
        }
    }
    if !any {
        return Err("no readable worksheets in the workbook".into());
    }
    if out.len() > cap {
        let mut e = cap;
        while !out.is_char_boundary(e) {
            e -= 1;
        }
        out.truncate(e);
        out += "\n[truncated]\n";
    }
    Ok(out)
}

// -- big CSV/TSV: header + first rows + row count + column stats

fn csv_records(text: &str, delim: char, mut f: impl FnMut(&[String], usize) -> bool) {
    let (mut rec, mut field, mut quoted) = (Vec::<String>::new(), String::new(), false);
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if quoted {
            if c == '"' {
                if chars.peek().map(|x| x.1) == Some('"') {
                    field.push('"');
                    chars.next();
                } else {
                    quoted = false;
                }
            } else {
                field.push(c);
            }
        } else if c == '"' && field.is_empty() {
            quoted = true;
        } else if c == delim {
            rec.push(std::mem::take(&mut field));
        } else if c == '\n' || c == '\r' {
            if c == '\r' && chars.peek().map(|x| x.1) == Some('\n') {
                chars.next();
            }
            let end = chars.peek().map(|x| x.0).unwrap_or(text.len());
            if !(rec.is_empty() && field.is_empty()) {
                rec.push(std::mem::take(&mut field));
                if !f(&rec, end) {
                    return;
                }
            }
            rec.clear();
        } else {
            field.push(c);
        }
    }
    if !(rec.is_empty() && field.is_empty()) {
        rec.push(field);
        f(&rec, text.len());
    }
}

#[derive(Default)]
struct ColStat {
    filled: usize,
    nums: usize,
    min: f64,
    max: f64,
    sum: f64,
    distinct: std::collections::HashMap<String, usize>,
    overflow: bool,
}

/// Column stats over every row (whole text): "CSV: R data rows x C columns" + one line per column.
pub fn csv_stats(text: &str, delim: char, whole_file: bool) -> String {
    let mut header: Vec<String> = vec![];
    let mut stats: Vec<ColStat> = vec![];
    let mut rows = 0usize;
    csv_records(text, delim, |rec, _| {
        if header.is_empty() {
            header = rec.to_vec();
            stats = (0..header.len().min(40)).map(|_| ColStat { min: f64::MAX, max: f64::MIN, ..Default::default() }).collect();
            return true;
        }
        rows += 1;
        for (s, v) in stats.iter_mut().zip(rec.iter()) {
            let v = v.trim();
            if v.is_empty() {
                continue;
            }
            s.filled += 1;
            if let Ok(x) = v.replace(',', "").parse::<f64>() {
                if x.is_finite() {
                    s.nums += 1;
                    s.min = s.min.min(x);
                    s.max = s.max.max(x);
                    s.sum += x;
                }
            }
            if s.distinct.len() < 2000 || s.distinct.contains_key(v) {
                *s.distinct.entry(v.chars().take(40).collect()).or_insert(0) += 1;
            } else {
                s.overflow = true;
            }
        }
        true
    });
    let mut out = format!("{} data rows{} x {} columns. Column stats over all rows:\n", rows, if whole_file { "" } else { "+ (file larger than the read limit)" }, header.len());
    for (h, s) in header.iter().zip(stats.iter()) {
        let h: String = h.chars().take(40).collect();
        if s.filled == 0 {
            out += &format!("{h}: empty\n");
        } else if s.nums * 10 >= s.filled * 9 {
            out += &format!("{h}: {}/{} filled, numeric min {} max {} mean {:.4}\n", s.filled, rows, s.min, s.max, s.sum / s.nums as f64);
        } else {
            let mut top: Vec<(&String, &usize)> = s.distinct.iter().collect();
            top.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
            let tops: Vec<String> = top.iter().take(3).map(|(k, n)| format!("{k} ({n})")).collect();
            out += &format!("{h}: {}/{} filled, {}{} distinct, top: {}\n", s.filled, rows, s.distinct.len(), if s.overflow { "+" } else { "" }, tops.join("; "));
        }
    }
    out
}

// ----------------------------------------------------------------- pptx, pdf, images

fn slide_no(name: &str, prefix: &str) -> Option<usize> {
    name.strip_prefix(prefix)?.strip_suffix(".xml")?.parse().ok()
}

fn paragraphs_a(xml: &str) -> Vec<String> {
    let (mut v, mut cur, mut in_t) = (vec![], String::new(), false);
    for t in tokens(xml) {
        match t {
            Tok::Open("a:t", _) => in_t = true,
            Tok::Close("a:t") => in_t = false,
            Tok::Close("a:p") => {
                let l = cur.trim().to_string();
                if !l.is_empty() {
                    v.push(l);
                }
                cur.clear();
            }
            Tok::Open("a:br", _) => cur.push(' '),
            Tok::Text(s) if in_t => cur += &unescape(s),
            _ => {}
        }
    }
    v
}

/// "## Slide N: title" + the slide's text lines (+ speaker notes).
pub fn pptx_text<R: Read + std::io::Seek>(z: &mut zip::ZipArchive<R>) -> Result<String, String> {
    let mut slides: Vec<(usize, String)> = (0..z.len()).filter_map(|i| z.by_index_raw(i).ok().map(|f| String::from_utf8_lossy(f.name_raw()).into_owned())).filter_map(|n| slide_no(&n, "ppt/slides/slide").map(|k| (k, n))).collect();
    slides.sort();
    if slides.is_empty() {
        return Err("no slides found".into());
    }
    let mut out = String::new();
    for (n, name) in slides {
        let lines = paragraphs_a(&zip_entry(z, &name).unwrap_or_default());
        let title = lines.first().cloned().unwrap_or_default();
        out += &format!("## Slide {n}: {}\n", title.chars().take(100).collect::<String>());
        for l in lines.iter().skip(1) {
            out += l;
            out.push('\n');
        }
        if let Some(notes) = zip_entry(z, &format!("ppt/notesSlides/notesSlide{n}.xml")) {
            let nl: Vec<String> = paragraphs_a(&notes).into_iter().filter(|l| l.parse::<usize>().is_err()).collect();
            if !nl.is_empty() {
                out += &format!("(notes) {}\n", nl.join(" "));
            }
        }
    }
    Ok(out)
}

/// Pages rendered with Windows.Data.Pdf and read with Windows OCR (no extra binaries).
/// First `first` pages always; further pages (up to `max`) while `more` and under the time limit.
pub fn pdf_text(path: &Path, first: u32, max: u32, more: bool) -> Result<(String, u32), String> {
    let path = path.to_string_lossy().into_owned();
    let (tx, rx) = std::sync::mpsc::channel();
    let _ = std::thread::Builder::new().name("pdf-ocr".into()).spawn(move || {
        let _ = tx.send(pdf_worker(&path, first, max, more));
    });
    rx.recv_timeout(std::time::Duration::from_secs(40)).map_err(|_| "PDF reading timed out".to_string())?
}

fn pdf_worker(path: &str, first: u32, max: u32, more: bool) -> Result<(String, u32), String> {
    use windows::core::HSTRING;
    use windows::Data::Pdf::{PdfDocument, PdfPageRenderOptions};
    use windows::Storage::Streams::{DataReader, InMemoryRandomAccessStream};
    use windows::Storage::StorageFile;
    use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};
    let e = |x: windows::core::Error| x.to_string();
    unsafe {
        let _ = RoInitialize(RO_INIT_MULTITHREADED);
    }
    let full = std::fs::canonicalize(path).map_err(|x| x.to_string())?.to_string_lossy().trim_start_matches(r"\\?\").to_string();
    let file = StorageFile::GetFileFromPathAsync(&HSTRING::from(full)).map_err(e)?.get().map_err(e)?;
    let doc = PdfDocument::LoadFromFileAsync(&file).map_err(|x| format!("cannot open PDF ({})", x.message()))?.get().map_err(|x| format!("cannot open PDF ({})", x.message()))?;
    let count = doc.PageCount().map_err(e)?;
    let t0 = std::time::Instant::now();
    let mut out = String::new();
    for i in 0..count.min(max) {
        if i >= first && (!more || t0.elapsed().as_secs() > 20) {
            break;
        }
        let page = doc.GetPage(i).map_err(e)?;
        let opts = PdfPageRenderOptions::new().map_err(e)?;
        let w = page.Size().map(|s| s.Width).unwrap_or(612.0).max(1.0);
        opts.SetDestinationWidth((w * 2.2).clamp(900.0, 2200.0) as u32).map_err(e)?;
        let stream = InMemoryRandomAccessStream::new().map_err(e)?;
        page.RenderWithOptionsToStreamAsync(&stream, &opts).map_err(e)?.get().map_err(e)?;
        let size = stream.Size().map_err(e)? as u32;
        let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0).map_err(e)?).map_err(e)?;
        reader.LoadAsync(size).map_err(e)?.get().map_err(e)?;
        let mut bytes = vec![0u8; size as usize];
        reader.ReadBytes(&mut bytes).map_err(e)?;
        let img = image::load_from_memory(&bytes).map_err(|x| x.to_string())?.to_rgba8();
        let text = crate::vision::ocr(&img).unwrap_or_default();
        out += &format!("## Page {}\n{}\n", i + 1, text.trim());
    }
    Ok((out, count))
}

pub fn is_image_ext(ext: &str) -> bool {
    matches!(ext, "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp")
}

/// Shrunk JPEG (long edge <= 1280) of an image file, like the screen image. Returns (jpeg, (w, h) after shrinking).
pub fn image_jpeg(path: &Path) -> Result<(Vec<u8>, (u32, u32)), String> {
    if std::fs::metadata(path).map_err(|e| e.to_string())?.len() > 40 * 1024 * 1024 {
        return Err("image too large".into());
    }
    let img = image::open(path).map_err(|e| e.to_string())?.to_rgba8();
    crate::vision::reduce_jpeg(&img, 1280, 75).map(|(d, j)| (j, d))
}

// ----------------------------------------------------------------- excerpting (one function for every file type)

pub const FILE_BUDGET: usize = 12_000;
pub const ASK_BUDGET: usize = 30_000;
const WHOLE_MAX: usize = 8_000;
const LINE_MAX: usize = 600;

const STOP: &[&str] = &[
    "the", "and", "for", "that", "this", "with", "from", "what", "which", "who", "how", "why", "when", "where", "are", "was", "were", "have", "has", "does", "about", "show",
    "tell", "please", "can", "you", "your", "file", "files", "doc", "document", "sheet", "slide", "page", "pdf", "csv", "xlsx", "docx", "pptx", "txt", "json", "summarize",
    "summary", "explain", "read", "open", "give", "into", "there", "their", "them", "its", "any", "all", "section", "part", "parts", "current",
];

pub fn keywords(q: &str) -> Vec<String> {
    let mut v: Vec<String> = vec![];
    for t in q.to_lowercase().split(|c: char| !c.is_alphanumeric()) {
        if t.chars().count() >= 3 && !STOP.contains(&t) && !v.iter().any(|x| x == t) {
            v.push(t.to_string());
        }
    }
    v
}

fn code_def(line: &str) -> bool {
    const DEFS: &[&str] = &[
        "fn ", "pub fn ", "pub(crate) fn ", "async fn ", "pub async fn ", "struct ", "pub struct ", "enum ", "pub enum ", "impl ", "impl<", "trait ", "pub trait ", "mod ", "pub mod ", "class ", "export ",
        "def ", "async def ", "function ", "async function ", "interface ", "type ", "public class ", "func ", "namespace ", "package ", "CREATE TABLE", "create table",
    ];
    !line.starts_with([' ', '\t']) && DEFS.iter().any(|d| line.starts_with(d))
}

fn json_outline(text: &str) -> Option<Vec<String>> {
    let t = text.trim_start();
    if !(t.starts_with('{') || t.starts_with('[')) {
        return None;
    }
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    let desc = |x: &serde_json::Value| match x {
        serde_json::Value::Object(m) => format!("object, {} keys", m.len()),
        serde_json::Value::Array(a) => format!("array, {} items", a.len()),
        serde_json::Value::String(s) => format!("string, {} chars", s.chars().count()),
        other => other.to_string().chars().take(30).collect(),
    };
    Some(match &v {
        serde_json::Value::Object(m) => m.iter().take(40).map(|(k, x)| format!("{k}: {}", desc(x))).collect(),
        other => vec![format!("top level: {}", desc(other))],
    })
}

fn section_end(lines: &[&str], start: usize, heads: &[usize]) -> usize {
    heads.iter().copied().find(|h| *h > start).unwrap_or(lines.len())
}

/// "sheet 2", "slide 3", "page 7" in the question -> that number for the word.
fn asked_ordinals(q: &str) -> Vec<(String, usize)> {
    let toks: Vec<String> = q.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|t| !t.is_empty()).map(String::from).collect();
    let mut v = vec![];
    for w in toks.windows(2) {
        if matches!(w[0].as_str(), "sheet" | "slide" | "page" | "tab") {
            if let Ok(n) = w[1].parse::<usize>() {
                v.push((if w[0] == "tab" { "sheet".into() } else { w[0].clone() }, n));
            }
        }
    }
    v
}

/// The one excerpt function. Small text (<= ~8k chars) goes whole; bigger text becomes: a note, an outline
/// (headings / sheet + slide + page titles / JSON keys / code definitions), `stats` if given, the beginning, the part
/// at `focus` (what is visible on screen), headings/sections matching the question, and the lines that best match its
/// keywords. About `budget` chars in total.
pub fn excerpt(text: &str, question: &str, budget: usize, stats: Option<&str>, code: bool, focus: Option<&str>, label: &str) -> String {
    let total = text.chars().count();
    if total <= WHOLE_MAX && stats.is_none() {
        return text.to_string();
    }
    let lines: Vec<&str> = text.lines().collect();
    let heads: Vec<usize> = lines.iter().enumerate().filter(|(_, l)| l.starts_with("# ") || l.starts_with("## ") || l.starts_with("### ")).map(|x| x.0).collect();
    let mut outline: Vec<String> = heads.iter().take(60).map(|i| format!("L{}: {}", i + 1, lines[*i].trim_start_matches('#').trim().chars().take(80).collect::<String>())).collect();
    if outline.is_empty() {
        if let Some(j) = json_outline(text) {
            outline = j;
        } else if code {
            outline = lines.iter().enumerate().filter(|(_, l)| code_def(l)).take(60).map(|(i, l)| format!("L{}: {}", i + 1, l.trim_end_matches(['{', ' ']).chars().take(80).collect::<String>())).collect();
        }
    }
    let mut outline_txt = String::new();
    for o in &outline {
        if outline_txt.len() + o.len() > 1500 {
            outline_txt += "...\n";
            break;
        }
        outline_txt += o;
        outline_txt.push('\n');
    }
    let head_note = format!("[EXCERPT of {label}: {total} chars in all. Ask for a specific part (a sheet, slide, page, section, or keyword) to see more.]\n");
    let fixed = head_note.len() + if outline_txt.is_empty() { 0 } else { outline_txt.len() + 10 } + stats.map(|s| s.len() + 4).unwrap_or(0);
    let room = budget.saturating_sub(fixed).max(1500);

    let mut chosen = std::collections::BTreeSet::<usize>::new();
    let mut used = 0usize;
    let cost = |i: usize| lines[i].len().min(LINE_MAX) + 1;
    let mut add = |i: usize, chosen: &mut std::collections::BTreeSet<usize>, used: &mut usize, limit: usize| -> bool {
        if chosen.contains(&i) {
            return true;
        }
        if *used + cost(i) > limit {
            return false;
        }
        chosen.insert(i);
        *used += cost(i);
        true
    };
    // 1. sheet headers (first row after a "## Sheet" heading)
    for h in &heads {
        if lines[*h].starts_with("## Sheet") && *h + 1 < lines.len() {
            add(*h, &mut chosen, &mut used, room * 15 / 100);
            add(*h + 1, &mut chosen, &mut used, room * 15 / 100);
        }
    }
    // 2. what the user asked for by number or by heading words
    let kws = keywords(question);
    let target_limit = room * 55 / 100;
    for (word, n) in asked_ordinals(question) {
        let want = format!("{word} {n}");
        for h in &heads {
            let l = lines[*h].to_lowercase();
            if let Some(p) = l.find(&want) {
                if !l[p + want.len()..].starts_with(|c: char| c.is_ascii_digit()) {
                    for i in *h..section_end(&lines, *h, &heads) {
                        if !add(i, &mut chosen, &mut used, target_limit) {
                            break;
                        }
                    }
                }
            }
        }
    }
    if !kws.is_empty() {
        for h in &heads {
            let l = lines[*h].to_lowercase();
            if kws.iter().any(|k| l.contains(k.as_str())) {
                for i in *h..section_end(&lines, *h, &heads) {
                    if !add(i, &mut chosen, &mut used, target_limit) {
                        break;
                    }
                }
            }
        }
    }
    // 3. the visible part
    if let Some(pos) = focus.and_then(|a| a.lines().map(str::trim).find(|l| l.chars().count() >= 20)).and_then(|l| text.find(l.chars().take(80).collect::<String>().as_str())) {
        let at = text[..pos].matches('\n').count();
        for i in at.saturating_sub(5)..(at + 25).min(lines.len()) {
            if !add(i, &mut chosen, &mut used, room * 70 / 100) {
                break;
            }
        }
    }
    // 4. the beginning
    let head_limit = (room * 30 / 100).max(used);
    for i in 0..lines.len() {
        if !add(i, &mut chosen, &mut used, head_limit) {
            break;
        }
    }
    // 5. best keyword matches (+ neighbours)
    if !kws.is_empty() {
        let mut scored: Vec<(usize, usize)> = lines
            .iter()
            .enumerate()
            .filter_map(|(i, l)| {
                let low = l.to_lowercase();
                let s = kws.iter().filter(|k| low.contains(k.as_str())).count();
                (s > 0).then_some((s, i))
            })
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        for (_, i) in scored {
            if used >= room {
                break;
            }
            for j in [i, i.saturating_sub(1), i + 1] {
                if j < lines.len() {
                    add(j, &mut chosen, &mut used, room);
                }
            }
        }
    }
    // 6. fill with what follows the beginning
    for i in 0..lines.len() {
        if !add(i, &mut chosen, &mut used, room) {
            break;
        }
    }
    let mut out = head_note;
    if !outline_txt.is_empty() {
        out += &format!("Outline:\n{outline_txt}---\n");
    }
    if let Some(s) = stats {
        out += &format!("{}\n---\n", s.trim_end());
    }
    let mut last: Option<usize> = None;
    for &i in &chosen {
        match last {
            Some(l) if i > l + 1 => out += &format!("[... {} lines omitted ...]\n", i - l - 1),
            None if i > 0 => out += &format!("[... {i} lines omitted ...]\n"),
            _ => {}
        }
        let l = lines[i];
        if l.len() > LINE_MAX {
            let mut e = LINE_MAX;
            while !l.is_char_boundary(e) {
                e -= 1;
            }
            out += &l[..e];
            out += "...";
        } else {
            out += l;
        }
        out.push('\n');
        last = Some(i);
    }
    if let Some(l) = last {
        if l + 1 < lines.len() {
            out += &format!("[... {} more lines omitted ...]\n", lines.len() - l - 1);
        }
    }
    out
}

/// Read the file for the model as an excerpt (see `excerpt`): <= `budget` chars, shaped by `question` and `anchor`
/// (the text visible on screen). Returns (text, note). Text and code, csv/tsv, docx, xlsx/xlsm, pptx, pdf; never binaries.
pub fn read_for_model(path: &Path, anchor: Option<&str>, question: &str, budget: usize) -> Result<(String, String), String> {
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let size = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    let office = |p: &Path| -> Result<zip::ZipArchive<std::fs::File>, String> {
        if size > OFFICE_MAX {
            return Err("Office file too large".into());
        }
        zip::ZipArchive::new(std::fs::File::open(p).map_err(|e| e.to_string())?).map_err(|e| e.to_string())
    };
    let (mut stats, mut code, mut kind) = (None::<String>, false, ext.clone());
    let text = if TEXT_EXT.contains(&ext.as_str()) {
        let mut buf = vec![];
        std::fs::File::open(path).map_err(|e| e.to_string())?.take(READ_MAX).read_to_end(&mut buf).map_err(|e| e.to_string())?;
        let t = String::from_utf8_lossy(&buf).into_owned();
        if matches!(ext.as_str(), "csv" | "tsv") && t.chars().count() > WHOLE_MAX {
            stats = Some(csv_stats(&t, if ext == "tsv" { '\t' } else { ',' }, size <= READ_MAX));
        }
        code = !matches!(ext.as_str(), "txt" | "md" | "markdown" | "csv" | "tsv" | "log" | "rst" | "json" | "jsonc");
        t
    } else if matches!(ext.as_str(), "docx" | "docm") {
        docx_text(&zip_entry(&mut office(path)?, "word/document.xml").ok_or("no document.xml")?)
    } else if matches!(ext.as_str(), "xlsx" | "xlsm") {
        xlsx_text(&mut office(path)?, 2_000_000)?
    } else if ext == "pptx" || ext == "pptm" {
        pptx_text(&mut office(path)?)?
    } else if ext == "pdf" {
        let kws = keywords(question);
        let (t, pages) = pdf_text(path, 10, 40, !kws.is_empty() || !asked_ordinals(question).is_empty())?;
        kind = format!("pdf, {pages} pages");
        if t.trim().is_empty() {
            return Err(format!("PDF with {pages} pages: no text recognised (scanned images?)"));
        }
        t
    } else if ext == "xls" || ext == "doc" || ext == "ppt" {
        return Err(format!(".{ext} (old Office format) is not supported; save it as .{ext}x or .csv/.pdf"));
    } else if is_image_ext(&ext) {
        return Err("image file: sent as a picture, not text".into());
    } else {
        return Err(format!(".{ext} is not a readable type yet (text, code, csv, docx, xlsx, pptx, pdf, images)"));
    };
    let total = text.chars().count();
    let out = excerpt(&text, question, budget, stats.as_deref(), code, anchor, &format!("{} ({kind})", path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()));
    let note = if out.starts_with("[EXCERPT") { format!("{kind}, excerpt {} of {total} chars", out.chars().count()) } else { format!("{kind}, {total} chars, whole") };
    Ok((out, note))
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
        assert_eq!(sheet_csv(sh, &sst, 10_000).0, "Name,Qty\nBolt,12\n");
    }

    #[test]
    fn sparse_cells_booleans_and_rich_text() {
        let sst = shared_strings("<sst><si><r><t>Hel</t></r><r><t>lo</t></r><rPh><t>XX</t></rPh></si><si><t>a,b</t></si></sst>");
        assert_eq!(sst, vec!["Hello", "a,b"]);
        let sh = "<worksheet><sheetData><row r=\"1\"><c r=\"B1\" t=\"s\"><v>0</v></c><c r=\"D1\" t=\"b\"><v>1</v></c></row><row r=\"2\"/><row r=\"3\"><c r=\"A3\"><v>1.5</v></c><c r=\"B3\" s=\"2\"/><c r=\"C3\" t=\"s\"><v>1</v></c></row></sheetData></worksheet>";
        let (t, w, total, cut) = sheet_csv(sh, &sst, 10_000);
        assert_eq!((t.as_str(), w, total, cut), (",Hello,,TRUE\n1.5,,\"a,b\"\n", 2, 3, false));
    }

    #[test]
    fn sheet_budget_truncates() {
        let rows: String = (1..=500).map(|i| format!("<row r=\"{i}\"><c r=\"A{i}\"><v>{i}</v></c></row>")).collect();
        let (t, w, total, cut) = sheet_csv(&format!("<sheetData>{rows}</sheetData>"), &[], 100);
        assert!(cut && total == 500 && w < 100 && t.len() <= 100);
    }

    #[test]
    fn docx_tables() {
        let d = "<w:body><w:p><w:r><w:t>Intro</w:t></w:r></w:p><w:tbl><w:tr><w:tc><w:p><w:r><w:t>A</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>B</w:t></w:r></w:p></w:tc></w:tr><w:tr><w:tc><w:p><w:r><w:t>1</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>2</w:t></w:r></w:p></w:tc></w:tr></w:tbl><w:p><w:r><w:t>End</w:t></w:r></w:p></w:body>";
        assert_eq!(docx_text(d), "Intro\nA | B\n1 | 2\nEnd\n");
    }

    #[test]
    fn name_matching() {
        let l: Vec<String> = ["notes.txt", "VR_File_Paths.csv", "vr_file_paths (1).csv", "report_final.docx"].iter().map(|s| s.to_string()).collect();
        assert_eq!(best_match("vr_file_paths.csv", &l), Some((1, 0)));
        assert_eq!(best_match("vr file paths.csv", &l).map(|x| x.0), Some(1));
        assert_eq!(best_match("report_finl.docx", &l).map(|x| x.0), Some(3));
        assert_eq!(best_match("report_final.xlsx", &l), None);
        assert_eq!(best_match("other.txt", &l), None);
        let vs = name_variants("summarise vr file path.csv please", "path.csv");
        assert!(vs.contains(&"vr file path.csv".to_string()));
        assert_eq!(best_match("vr file path.csv", &l).map(|x| x.0), Some(1));
        assert_eq!(mentioned_names("what's in \"vr_file_paths.csv\"? and C:\\x\\report.xlsx."), vec!["vr_file_paths.csv", "report.xlsx"]);
    }

    #[test]
    fn big_csv_digest() {
        let mut t = String::from("id,name,amount\n");
        for i in 0..1000 {
            t += &format!("{i},\"n,{}\",{}.5\n", i % 3, i);
        }
        let st = csv_stats(&t, ',', true);
        assert!(st.contains("1000 data rows") && st.contains("id: 1000/1000 filled, numeric min 0 max 999"));
        assert!(st.contains("name: 1000/1000 filled, 3 distinct"));
        let d = excerpt(&t, "show rows for n,1 near 777", FILE_BUDGET, Some(&st), false, None, "x.csv");
        assert!(d.chars().count() < FILE_BUDGET + 800 && d.starts_with("[EXCERPT") && d.contains("id,name,amount\n0,") && d.contains("\n777,"));
        assert!(!d.contains("\n900,"));
    }

    #[test]
    fn real_office_files() {
        // generated by the node scripts in the scratchpad; skipped when absent
        let Some(dir) = std::env::var_os("ADSUM_TEST_FILES").map(PathBuf::from) else { return };
        let (x, _) = read_for_model(&dir.join("multi.xlsx"), None, "", FILE_BUDGET).unwrap();
        println!("{x}");
        assert!(x.contains("## Sheet 1: Sales") && x.contains("## Sheet 2: Notes & Q&A"));
        assert!(x.contains("Widget"), "shared strings");
        let (d, _) = read_for_model(&dir.join("table.docx"), None, "", FILE_BUDGET).unwrap();
        println!("{d}");
        assert!(d.contains(" | "));
        assert!(read_for_model(&dir.join("old.xls"), None, "", FILE_BUDGET).unwrap_err().contains("not supported"));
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
