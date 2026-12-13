//! Parsing of human-readable hotkeys such as `Alt+Space` or `Ctrl+Shift+F2`.

use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN,
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hotkey {
    pub mods: HOT_KEY_MODIFIERS,
    pub vk: u32,
}

pub fn parse(s: &str) -> Option<Hotkey> {
    let mut mods = MOD_NOREPEAT;
    let mut vk = None;
    for part in s.split('+').map(str::trim).filter(|p| !p.is_empty()) {
        match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => mods |= MOD_CONTROL,
            "alt" => mods |= MOD_ALT,
            "shift" => mods |= MOD_SHIFT,
            "win" | "super" => mods |= MOD_WIN,
            key => {
                if vk.is_some() {
                    return None; // two non-modifier keys
                }
                vk = Some(key_code(key)?);
            }
        }
    }
    Some(Hotkey { mods, vk: vk? })
}

fn key_code(key: &str) -> Option<u32> {
    let b = key.as_bytes();
    if b.len() == 1 && b[0].is_ascii_alphanumeric() {
        return Some(b[0].to_ascii_uppercase() as u32);
    }
    if let Some(n) = key.strip_prefix('f').and_then(|n| n.parse::<u32>().ok()) {
        if (1..=24).contains(&n) {
            return Some(0x70 + n - 1);
        }
    }
    Some(match key {
        "space" => 0x20,
        "enter" | "return" => 0x0D,
        "tab" => 0x09,
        "esc" | "escape" => 0x1B,
        "backquote" | "`" => 0xC0,
        _ => return None,
    })
}

/// Display name of a virtual key that `parse` understands, e.g. `0x20 -> "Space"`.
pub fn key_name(vk: u32) -> Option<String> {
    Some(match vk {
        0x30..=0x39 | 0x41..=0x5A => char::from_u32(vk)?.to_string(),
        0x70..=0x87 => format!("F{}", vk - 0x70 + 1),
        0x20 => "Space".into(),
        0x0D => "Enter".into(),
        0x09 => "Tab".into(),
        0x1B => "Esc".into(),
        0xC0 => "Backquote".into(),
        _ => return None,
    })
}

/// Canonical text for a combination, in the order Win, Ctrl, Alt, Shift.
pub fn format(win: bool, ctrl: bool, alt: bool, shift: bool, vk: u32) -> Option<String> {
    let mut parts = Vec::new();
    for (on, name) in [(win, "Win"), (ctrl, "Ctrl"), (alt, "Alt"), (shift, "Shift")] {
        if on {
            parts.push(name.to_string());
        }
    }
    if parts.is_empty() {
        return None; // a global hotkey without modifiers would swallow normal typing
    }
    parts.push(key_name(vk)?);
    Some(parts.join("+"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_common_hotkeys() {
        let h = parse("Alt+Space").unwrap();
        assert_eq!(h.vk, 0x20);
        assert_eq!(h.mods, MOD_ALT | MOD_NOREPEAT);
        assert_eq!(parse("ctrl + shift + f2").unwrap().vk, 0x71);
        assert_eq!(parse("Win+r").unwrap().vk, b'R' as u32);
    }

    #[test]
    fn format_round_trips() {
        let text = format(true, true, false, false, b'T' as u32).unwrap();
        assert_eq!(text, "Win+Ctrl+T");
        assert_eq!(parse(&text).unwrap().vk, b'T' as u32);
        assert_eq!(format(false, false, false, false, b'T' as u32), None);
        assert_eq!(format(false, false, true, false, 0x20).unwrap(), "Alt+Space");
    }

    #[test]
    fn rejects_garbage() {
        assert!(parse("Alt").is_none());
        assert!(parse("Alt+A+B").is_none());
        assert!(parse("Alt+Nope").is_none());
    }
}
