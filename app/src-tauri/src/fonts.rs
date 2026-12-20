//! Installed font families for the Settings autocomplete (registry: machine and per-user font lists).
use windows::core::PCWSTR;
use windows::Win32::System::Registry::{RegCloseKey, RegEnumValueW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ};

const STYLES: [&str; 16] = [
    "Regular", "Bold", "Italic", "Oblique", "Light", "Semilight", "SemiLight", "Semibold", "SemiBold", "Black", "Thin", "ExtraLight", "ExtraBold", "Medium", "Heavy", "Condensed",
];

/// "Cascadia Code Bold Italic (TrueType)" -> "Cascadia Code"; "Cambria & Cambria Math (TrueType)" -> both.
pub fn families_of(value_name: &str) -> Vec<String> {
    let base = value_name.split(" (").next().unwrap_or(value_name);
    base.split(" & ")
        .map(|f| {
            let mut words: Vec<&str> = f.split_whitespace().collect();
            while words.len() > 1 && STYLES.iter().any(|s| s.eq_ignore_ascii_case(words[words.len() - 1])) {
                words.pop();
            }
            words.join(" ")
        })
        .filter(|f| !f.is_empty() && !f.starts_with('@'))
        .collect()
}

fn read(root: HKEY, out: &mut Vec<String>) {
    let path: Vec<u16> = "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\Fonts\0".encode_utf16().collect();
    unsafe {
        let mut k = HKEY::default();
        if RegOpenKeyExW(root, PCWSTR(path.as_ptr()), 0, KEY_READ, &mut k).is_err() {
            return;
        }
        let mut i = 0u32;
        loop {
            let mut name = [0u16; 512];
            let mut len = name.len() as u32;
            if RegEnumValueW(k, i, windows::core::PWSTR(name.as_mut_ptr()), &mut len, None, None, None, None).is_err() {
                break;
            }
            out.extend(families_of(&String::from_utf16_lossy(&name[..len as usize])));
            i += 1;
            if i > 20_000 {
                break;
            }
        }
        let _ = RegCloseKey(k);
    }
}

#[tauri::command(async)]
pub fn list_fonts() -> Vec<String> {
    let mut v = vec![];
    read(HKEY_LOCAL_MACHINE, &mut v);
    read(HKEY_CURRENT_USER, &mut v);
    // variable fonts register their named cuts; keep the families people type
    for f in ["Segoe UI Variable Text", "Segoe UI Variable Display", "Segoe UI Variable Small"] {
        if v.iter().any(|x| x.starts_with("Segoe UI Variable")) {
            v.push(f.to_string());
        }
    }
    v.sort_by_key(|s| s.to_lowercase());
    v.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn family_names() {
        assert_eq!(families_of("Cascadia Code Bold Italic (TrueType)"), vec!["Cascadia Code"]);
        assert_eq!(families_of("Cambria & Cambria Math (TrueType)"), vec!["Cambria", "Cambria Math"]);
        assert_eq!(families_of("Segoe UI Variable (TrueType)"), vec!["Segoe UI Variable"]);
        assert_eq!(families_of("Black"), vec!["Black"]);
    }
}
