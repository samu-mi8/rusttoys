//! Keyboard Manager: remaps keys and shortcuts, from rules in `config.ini`:
//!
//! ```ini
//! [keyboard_manager]
//! remap = CapsLock -> Esc; Ctrl+Q -> Alt+F4; ScrollLock -> None
//! ```
//!
//! A key mapped to a key (`CapsLock -> Ctrl`) is held down for as long as the original:
//! it works for modifiers too. Anything involving a shortcut is sent as one press.
//!
//! The low-level keyboard hook runs on a thread of its own with its own message loop, so
//! a busy window on the UI thread can never delay typing. It exists only while the module
//! is on and has at least one rule.

use std::collections::HashSet;
use std::sync::{mpsc, Mutex};
use std::thread::JoinHandle;

use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT,
    KEYBD_EVENT_FLAGS, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, PostThreadMessageW, SetWindowsHookExW,
    UnhookWindowsHookEx, KBDLLHOOKSTRUCT, MSG, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP, WM_QUIT, WM_SYSKEYDOWN,
    WM_SYSKEYUP,
};

use super::Module;
use crate::config::Config;

/// Marks the events we inject, so the hook lets them through untouched.
const MAGIC: usize = 0x5254_4B4D; // "RTKM"
/// An unassigned virtual key, tapped before releasing Alt or Win so that the release
/// does not open the menu bar or the Start menu.
const DUMMY: u16 = 0xE8;

const CTRL: u8 = 1;
const ALT: u8 = 2;
const SHIFT: u8 = 4;
const WIN: u8 = 8;

/// The specific keys behind each modifier bit.
const MODIFIER_KEYS: [(u8, [u16; 2]); 4] = [
    (CTRL, [0xA2, 0xA3]),
    (ALT, [0xA4, 0xA5]),
    (SHIFT, [0xA0, 0xA1]),
    (WIN, [0x5B, 0x5C]),
];

#[derive(Clone, Copy, Debug, PartialEq)]
struct Combo {
    mods: u8,
    vk: u16,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Target {
    Combo(Combo),
    /// `-> None`: the key does nothing.
    Disabled,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Rule {
    from: Combo,
    to: Target,
}

#[derive(Default)]
pub struct KeyboardManager {
    hook: Option<(u32, JoinHandle<()>)>,
}

impl Module for KeyboardManager {
    fn id(&self) -> &'static str {
        "keyboard_manager"
    }
    fn name(&self) -> &'static str {
        "Keyboard Manager"
    }
    fn description(&self) -> &'static str {
        "Remaps keys and shortcuts (CapsLock -> Esc, Ctrl+Q -> Alt+F4): rules in config.ini"
    }
    fn glyph(&self) -> char {
        '\u{E765}' // Keyboard
    }
    fn default_options(&self, cfg: &mut Config) {
        cfg.set_default("keyboard_manager.remap", "");
    }
    fn enable(&mut self, cfg: &Config) {
        let (rules, errors) = parse_rules(&cfg.str("keyboard_manager.remap", ""));
        if !errors.is_empty() {
            crate::notify(
                "Keyboard Manager",
                &format!(
                    "Ignored rules: {}. Check [keyboard_manager] in config.ini.",
                    errors.join(", ")
                ),
            );
        }
        if !rules.is_empty() {
            self.hook = start(rules);
        }
    }
    fn disable(&mut self) {
        if let Some((thread, handle)) = self.hook.take() {
            unsafe {
                let _ = PostThreadMessageW(thread, WM_QUIT, WPARAM(0), LPARAM(0));
            }
            let _ = handle.join();
        }
    }
    fn activate(&mut self) {
        let text = if self.hook.is_some() {
            "Remapping is on. Rules are in config.ini under [keyboard_manager]."
        } else {
            "No rules yet: add them to config.ini, e.g. remap = CapsLock -> Esc, then reload settings."
        };
        crate::notify("Keyboard Manager", text);
    }
}

// ---------------------------------------------------------------------------
// Parsing

/// Virtual key for a key name (case-insensitive). Generic modifiers (`Ctrl`) give the
/// generic code; `LCtrl`/`RCtrl` the specific ones.
fn key_vk(name: &str) -> Option<u16> {
    let n = name.trim().to_ascii_lowercase();
    let b = n.as_bytes();
    if b.len() == 1 && b[0].is_ascii_alphanumeric() {
        return Some(b[0].to_ascii_uppercase() as u16);
    }
    if let Some(num) = n.strip_prefix('f').and_then(|d| d.parse::<u16>().ok()) {
        if (1..=24).contains(&num) {
            return Some(0x70 + num - 1);
        }
    }
    if let Some(num) = n.strip_prefix("num").and_then(|d| d.parse::<u16>().ok()) {
        if num <= 9 {
            return Some(0x60 + num);
        }
    }
    Some(match n.as_str() {
        "ctrl" | "control" => 0x11,
        "lctrl" => 0xA2,
        "rctrl" => 0xA3,
        "alt" => 0x12,
        "lalt" => 0xA4,
        "ralt" | "altgr" => 0xA5,
        "shift" => 0x10,
        "lshift" => 0xA0,
        "rshift" => 0xA1,
        "win" | "lwin" => 0x5B,
        "rwin" => 0x5C,
        "esc" | "escape" => 0x1B,
        "tab" => 0x09,
        "enter" | "return" => 0x0D,
        "space" => 0x20,
        "backspace" => 0x08,
        "delete" | "del" => 0x2E,
        "insert" | "ins" => 0x2D,
        "home" => 0x24,
        "end" => 0x23,
        "pgup" | "pageup" => 0x21,
        "pgdn" | "pagedown" => 0x22,
        "left" => 0x25,
        "up" => 0x26,
        "right" => 0x27,
        "down" => 0x28,
        "capslock" => 0x14,
        "numlock" => 0x90,
        "scrolllock" => 0x91,
        "pause" => 0x13,
        "printscreen" | "prtsc" => 0x2C,
        "apps" | "menu" => 0x5D,
        "volumemute" => 0xAD,
        "volumedown" => 0xAE,
        "volumeup" => 0xAF,
        "medianext" => 0xB0,
        "mediaprev" => 0xB1,
        "mediastop" => 0xB2,
        "mediaplaypause" | "playpause" => 0xB3,
        "browserback" => 0xA6,
        "browserforward" => 0xA7,
        "backquote" | "`" => 0xC0,
        "minus" | "-" => 0xBD,
        "equals" | "=" => 0xBB,
        "comma" | "," => 0xBC,
        "period" | "." => 0xBE,
        _ => return None,
    })
}

/// The modifier bit of a modifier key (generic or specific), 0 otherwise.
fn modifier_bit(vk: u16) -> u8 {
    match vk {
        0x11 | 0xA2 | 0xA3 => CTRL,
        0x12 | 0xA4 | 0xA5 => ALT,
        0x10 | 0xA0 | 0xA1 => SHIFT,
        0x5B | 0x5C => WIN,
        _ => 0,
    }
}

/// `Ctrl+Shift+K`, `CapsLock`, `RAlt`. Modifiers before the last part, one key last.
fn parse_combo(s: &str) -> Option<Combo> {
    let parts: Vec<&str> = s.split('+').map(str::trim).collect();
    let (key, mods) = parts.split_last()?;
    let mut mask = 0;
    for m in mods {
        let bit = modifier_bit(key_vk(m)?);
        if bit == 0 {
            return None; // two non-modifier keys
        }
        mask |= bit;
    }
    Some(Combo {
        mods: mask,
        vk: key_vk(key)?,
    })
}

/// `"A -> B; C -> D"`. Returns the valid rules and the text of the invalid ones.
fn parse_rules(s: &str) -> (Vec<Rule>, Vec<String>) {
    let mut rules = Vec::new();
    let mut errors = Vec::new();
    for item in s.split(';').map(str::trim).filter(|i| !i.is_empty()) {
        let rule = item.split_once("->").and_then(|(from, to)| {
            let from = parse_combo(from)?;
            let to = to.trim();
            let to = if to.eq_ignore_ascii_case("none") || to.eq_ignore_ascii_case("disabled") {
                Target::Disabled
            } else {
                Target::Combo(parse_combo(to)?)
            };
            Some(Rule { from, to })
        });
        match rule {
            Some(r) => rules.push(r),
            None => errors.push(format!("\"{item}\"")),
        }
    }
    (rules, errors)
}

/// Whether `rule.from` names the key `vk` (a generic modifier covers both sides).
fn key_matches(from: u16, vk: u16) -> bool {
    from == vk
        || match from {
            0x11 => vk == 0xA2 || vk == 0xA3,
            0x12 => vk == 0xA4 || vk == 0xA5,
            0x10 => vk == 0xA0 || vk == 0xA1,
            _ => false,
        }
}

/// A key-to-key rule passes presses and releases through; the rest are sent as one tap.
fn is_key_to_key(rule: &Rule) -> bool {
    matches!(rule.to, Target::Combo(to) if to.mods == 0 && rule.from.mods == 0)
}

/// The key to inject for a generic modifier code (the left one).
fn concrete(vk: u16) -> u16 {
    match vk {
        0x11 => 0xA2,
        0x12 => 0xA4,
        0x10 => 0xA0,
        v => v,
    }
}

// ---------------------------------------------------------------------------
// Hook thread

struct HookState {
    rules: Vec<Rule>,
    /// Keys whose press was turned into a tap: their release is swallowed too.
    swallowed: HashSet<u16>,
    /// Key-to-key mappings currently held down: original key -> injected key.
    held: Vec<(u16, u16)>,
}

/// Touched only by the hook thread; a mutex because a static needs one.
static STATE: Mutex<Option<HookState>> = Mutex::new(None);

fn start(rules: Vec<Rule>) -> Option<(u32, JoinHandle<()>)> {
    let (tx, rx) = mpsc::channel();
    let handle = std::thread::spawn(move || unsafe {
        *STATE.lock().unwrap() = Some(HookState {
            rules,
            swallowed: HashSet::new(),
            held: Vec::new(),
        });
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let Ok(hook) = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook), Some(hinst.into()), 0) else {
            let _ = tx.send(None);
            return;
        };
        let _ = tx.send(Some(GetCurrentThreadId()));
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            DispatchMessageW(&msg);
        }
        let _ = UnhookWindowsHookEx(hook);
        // Release anything we are still holding down for the user.
        let held = STATE.lock().unwrap().take().map(|st| st.held).unwrap_or_default();
        let ups: Vec<INPUT> = held.iter().map(|&(_, to)| key_input(to, false)).collect();
        if !ups.is_empty() {
            SendInput(&ups, size_of::<INPUT>() as i32);
        }
    });
    match rx.recv() {
        Ok(Some(thread)) => Some((thread, handle)),
        _ => {
            let _ = handle.join();
            None
        }
    }
}

fn is_extended(vk: u16) -> bool {
    matches!(
        vk,
        0x21..=0x28 | 0x2C | 0x2D | 0x2E | 0x5B | 0x5C | 0x5D | 0x6F | 0x90 | 0xA3 | 0xA5 | 0xA6..=0xB7
    )
}

fn key_input(vk: u16, down: bool) -> INPUT {
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if !down {
        flags |= KEYEVENTF_KEYUP;
    }
    if is_extended(vk) {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } as u16,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: MAGIC,
            },
        },
    }
}

/// The specific modifier keys held down right now.
fn held_modifiers() -> Vec<u16> {
    MODIFIER_KEYS
        .iter()
        .flat_map(|(_, keys)| keys.iter().copied())
        .filter(|&k| unsafe { GetAsyncKeyState(k as i32) } < 0)
        .collect()
}

fn mask_of(keys: &[u16]) -> u8 {
    keys.iter().fold(0, |m, &k| m | modifier_bit(k))
}

/// The events that turn the current modifiers into `to.mods`, tap `to.vk`, and put the
/// user's modifiers back as they were.
fn tap_sequence(held: &[u16], to: Combo) -> Vec<INPUT> {
    let mut seq = Vec::new();
    let released: Vec<u16> = held
        .iter()
        .copied()
        .filter(|&k| to.mods & modifier_bit(k) == 0)
        .collect();
    if released.iter().any(|&k| modifier_bit(k) & (ALT | WIN) != 0) {
        seq.push(key_input(DUMMY, true));
        seq.push(key_input(DUMMY, false));
    }
    seq.extend(released.iter().map(|&k| key_input(k, false)));
    let held_mask = mask_of(held);
    let pressed: Vec<u16> = MODIFIER_KEYS
        .iter()
        .filter(|(bit, _)| to.mods & bit != 0 && held_mask & bit == 0)
        .map(|(_, keys)| keys[0])
        .collect();
    seq.extend(pressed.iter().map(|&k| key_input(k, true)));
    seq.push(key_input(concrete(to.vk), true));
    seq.push(key_input(concrete(to.vk), false));
    seq.extend(pressed.iter().rev().map(|&k| key_input(k, false)));
    if pressed.iter().any(|&k| modifier_bit(k) & (ALT | WIN) != 0) {
        // Releasing an Alt or Win we pressed must not open a menu either.
        let at = seq.len() - pressed.len();
        seq.insert(at, key_input(DUMMY, false));
        seq.insert(at, key_input(DUMMY, true));
    }
    seq.extend(released.iter().map(|&k| key_input(k, true)));
    seq
}

/// Decides what happens to one key event; `true` swallows it.
fn handle_key(state: &mut HookState, vk: u16, down: bool) -> bool {
    if !down {
        if let Some(i) = state.held.iter().position(|&(from, _)| from == vk) {
            let (_, to) = state.held.remove(i);
            send(&[key_input(to, false)]);
            return true;
        }
        return state.swallowed.remove(&vk);
    }
    let held = held_modifiers();
    // A modifier being pressed is not part of the "held" set for its own rule.
    let mods = mask_of(&held.iter().copied().filter(|&k| k != vk).collect::<Vec<_>>());
    let Some(rule) = state
        .rules
        .iter()
        .find(|r| {
            key_matches(r.from.vk, vk) && (r.from.mods == 0 && modifier_bit(vk) != 0 || r.from.mods == mods)
        })
        .or_else(|| {
            // Key-to-key rules apply whatever else is held (CapsLock -> Esc with Shift).
            state
                .rules
                .iter()
                .find(|r| key_matches(r.from.vk, vk) && is_key_to_key(r))
        })
        .copied()
    else {
        return false;
    };
    match rule.to {
        Target::Disabled => {
            state.swallowed.insert(vk);
        }
        Target::Combo(to) if is_key_to_key(&rule) => {
            let to = concrete(to.vk);
            if !state.held.iter().any(|&(f, _)| f == vk) {
                state.held.push((vk, to));
            }
            send(&[key_input(to, true)]); // auto-repeat repeats the injected key
        }
        Target::Combo(to) => {
            let others: Vec<u16> = held.into_iter().filter(|&k| k != vk).collect();
            send(&tap_sequence(&others, to));
            state.swallowed.insert(vk);
        }
    }
    true
}

fn send(inputs: &[INPUT]) {
    unsafe {
        SendInput(inputs, size_of::<INPUT>() as i32);
    }
}

unsafe extern "system" fn keyboard_hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code >= 0 {
        let info = &*(lp.0 as *const KBDLLHOOKSTRUCT);
        if info.dwExtraInfo != MAGIC {
            let down = matches!(wp.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
            let up = matches!(wp.0 as u32, WM_KEYUP | WM_SYSKEYUP);
            if down || up {
                // try_lock: never block typing, even if the hook were re-entered.
                let swallow = STATE.try_lock().is_ok_and(|mut st| {
                    st.as_mut()
                        .is_some_and(|st| handle_key(st, info.vkCode as u16, down))
                });
                if swallow {
                    return LRESULT(1);
                }
            }
        }
    }
    CallNextHookEx(None, code, wp, lp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rules() {
        let (rules, errors) =
            parse_rules("CapsLock -> Esc; Ctrl+Q -> Alt+F4 ; ScrollLock -> None; Foo -> A; ");
        assert_eq!(errors, vec!["\"Foo -> A\""]);
        assert_eq!(
            rules,
            vec![
                Rule {
                    from: Combo { mods: 0, vk: 0x14 },
                    to: Target::Combo(Combo { mods: 0, vk: 0x1B })
                },
                Rule {
                    from: Combo {
                        mods: CTRL,
                        vk: b'Q' as u16
                    },
                    to: Target::Combo(Combo { mods: ALT, vk: 0x73 })
                },
                Rule {
                    from: Combo { mods: 0, vk: 0x91 },
                    to: Target::Disabled
                },
            ]
        );
    }

    #[test]
    fn combos_need_one_key_last() {
        assert_eq!(
            parse_combo("ctrl + shift + k"),
            Some(Combo {
                mods: CTRL | SHIFT,
                vk: b'K' as u16
            })
        );
        assert_eq!(parse_combo("RAlt"), Some(Combo { mods: 0, vk: 0xA5 }));
        assert_eq!(parse_combo("A+B"), None);
        assert_eq!(parse_combo("Ctrl+"), None);
    }

    #[test]
    fn generic_modifiers_match_both_sides() {
        assert!(key_matches(0x11, 0xA3));
        assert!(!key_matches(0xA2, 0xA3));
        assert!(key_matches(0x14, 0x14));
    }

    #[test]
    fn tap_keeps_shared_modifiers_and_restores_the_rest() {
        let vk = |i: &INPUT| unsafe {
            (
                i.Anonymous.ki.wVk.0,
                i.Anonymous.ki.dwFlags.contains(KEYEVENTF_KEYUP),
            )
        };
        // Ctrl held, Ctrl+Q -> Alt+F4: Ctrl up, Alt down, F4, Alt up, Ctrl back down.
        let seq: Vec<(u16, bool)> = tap_sequence(&[0xA2], Combo { mods: ALT, vk: 0x73 })
            .iter()
            .map(vk)
            .collect();
        assert_eq!(
            seq,
            vec![
                (0xA2, true),
                (0xA4, false),
                (0x73, false),
                (0x73, true),
                (DUMMY, false),
                (DUMMY, true),
                (0xA4, true),
                (0xA2, false)
            ]
        );
        // Ctrl held, Ctrl+Shift+X -> Ctrl+C: nothing to release, nothing to press.
        let seq: Vec<(u16, bool)> = tap_sequence(
            &[0xA2],
            Combo {
                mods: CTRL,
                vk: b'C' as u16,
            },
        )
        .iter()
        .map(vk)
        .collect();
        assert_eq!(seq, vec![(b'C' as u16, false), (b'C' as u16, true)]);
    }
}
