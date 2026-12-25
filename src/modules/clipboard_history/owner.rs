//! Per-app exclusions: which program put the content on the clipboard.

use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, HWND};
use windows::Win32::System::DataExchange::GetClipboardOwner;
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

/// Password managers whose copies are never recorded, even if they forget to mark them
/// as private (most of them do mark them; this is a second line of defence).
pub const DEFAULT_EXCLUDE: &str = "KeePass.exe; KeePassXC.exe; 1Password.exe; Bitwarden.exe";

/// `a.exe; B.EXE, C:\x\c.exe` -> `["a.exe", "b.exe", "c.exe"]`: lowercase file names.
pub fn parse_list(s: &str) -> Vec<String> {
    s.split([';', ','])
        .map(|p| file_name(p.trim()).to_lowercase())
        .filter(|p| !p.is_empty())
        .collect()
}

fn file_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

/// Whether the program at `path` is one of `list` (from `parse_list`). Case-insensitive.
pub fn is_excluded(path: &str, list: &[String]) -> bool {
    let name = file_name(path).to_lowercase();
    !name.is_empty() && list.contains(&name)
}

/// Full path of the program that owns the clipboard content: the process of
/// `GetClipboardOwner`, or of the foreground window when the content was set without an
/// owner window.
pub fn clipboard_source() -> Option<String> {
    unsafe {
        let hwnd = GetClipboardOwner().unwrap_or_else(|_| GetForegroundWindow());
        process_path(hwnd)
    }
}

fn process_path(hwnd: HWND) -> Option<String> {
    if hwnd.is_invalid() {
        return None;
    }
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return None;
        }
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(h);
        ok.then(|| String::from_utf16_lossy(&buf[..len as usize]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_lists_loosely() {
        assert_eq!(
            parse_list(" KeePassXC.exe; 1PASSWORD.exe ,, C:\\Tools\\Vault.EXE ;"),
            ["keepassxc.exe", "1password.exe", "vault.exe"]
        );
        assert!(parse_list("").is_empty());
        assert_eq!(parse_list(DEFAULT_EXCLUDE).len(), 4);
    }

    #[test]
    fn matches_by_file_name_ignoring_case() {
        let list = parse_list(DEFAULT_EXCLUDE);
        assert!(is_excluded(r"C:\Program Files\KeePassXC\KeePassXC.exe", &list));
        assert!(is_excluded("bitwarden.EXE", &list));
        assert!(!is_excluded(r"C:\Windows\notepad.exe", &list));
        assert!(!is_excluded(r"C:\KeePassXC.exe\other.exe", &list));
        assert!(!is_excluded("", &list));
    }
}
