//! App block list: apps / window-title patterns Adsum must never read (screen text, OCR, capture, file read).
//! One pattern per line, case-insensitive substring, matched against "app | window title". `#` starts a comment.

pub const DEFAULT_BLOCK_LIST: &str = "\
# Never read: one pattern per line, matched against the app name and window title
1password
bitwarden
keepass
lastpass
dashlane
nordpass
enpass
roboform
windows security
credential
windows hello
user account control
# private browsing
inprivate
incognito
private browsing
private window
# banking (title keywords)
bank
paypal
netbanking
";

/// True when the foreground app / title matches any pattern in `list`.
pub fn is_blocked(list: &str, app: &str, title: &str) -> bool {
    let hay = format!("{} | {}", app, title).to_lowercase();
    list.lines().map(|l| l.trim().to_lowercase()).any(|p| !p.is_empty() && !p.starts_with('#') && hay.contains(&p))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_block_sensitive_apps() {
        let d = DEFAULT_BLOCK_LIST;
        assert!(is_blocked(d, "1Password.exe", "1Password"));
        assert!(is_blocked(d, "Bitwarden.exe", "My vault"));
        assert!(is_blocked(d, "KeePassXC.exe", "Database.kdbx - KeePassXC"));
        assert!(is_blocked(d, "msedge.exe", "News - [InPrivate] - Microsoft Edge"));
        assert!(is_blocked(d, "chrome.exe", "Inbox - Google Chrome (Incognito)"));
        assert!(is_blocked(d, "firefox.exe", "Mozilla Firefox Private Browsing"));
        assert!(is_blocked(d, "CredentialUIBroker.exe", "Windows Security"));
        assert!(is_blocked(d, "chrome.exe", "Online Banking - Chase Bank"));
    }

    #[test]
    fn normal_windows_pass_and_comments_ignored() {
        let d = DEFAULT_BLOCK_LIST;
        assert!(!is_blocked(d, "notepad.exe", "notes.txt - Notepad"));
        assert!(!is_blocked(d, "Code.exe", "lib.rs - adsum - Visual Studio Code"));
        // the comment header itself must not act as a pattern
        assert!(!is_blocked(d, "x.exe", "Never read: one pattern per line"));
        assert!(!is_blocked("", "1password.exe", "x"));
        assert!(is_blocked("  Secret Project \n", "notepad.exe", "the secret project plan"));
    }
}
