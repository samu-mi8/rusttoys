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
use std::sync::Mutex;

use windows::Win32::UI::Input::KeyboardAndMouse::INPUT;

use super::Module;
use crate::config::Config;
use crate::keys::{self, HookThread, KeyEvent};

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
    hook: Option<HookThread>,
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
    fn options(&self) -> &'static [crate::modules::OptionSpec] {
        use crate::modules::OptionSpec as O;
        const OPTIONS: &[O] = &[O::text(
            "remap",
            "Rules",
            "CapsLock -> Esc; Ctrl+Q -> Alt+F4 (separated by ;)",
        )];
        OPTIONS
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
        self.hook = None; // dropping it unhooks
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

fn start(rules: Vec<Rule>) -> Option<HookThread> {
    HookThread::start(
        on_key,
        move || {
            *STATE.lock().unwrap() = Some(HookState {
                rules,
                swallowed: HashSet::new(),
                held: Vec::new(),
            })
        },
        || {
            // Release anything we are still holding down for the user.
            let held = STATE.lock().unwrap().take().map(|st| st.held).unwrap_or_default();
            let ups: Vec<INPUT> = held.iter().map(|&(_, to)| keys::key(to, false)).collect();
            keys::send(&ups);
        },
    )
}

fn on_key(e: KeyEvent) -> bool {
    // try_lock: never block typing, even if the hook were re-entered.
    STATE
        .try_lock()
        .is_ok_and(|mut st| st.as_mut().is_some_and(|st| handle_key(st, e.vk, e.down)))
}

/// The specific modifier keys held down right now.
fn held_modifiers() -> Vec<u16> {
    MODIFIER_KEYS
        .iter()
        .flat_map(|(_, keys)| keys.iter().copied())
        .filter(|&k| keys::is_down(k))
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
        seq.push(keys::key(DUMMY, true));
        seq.push(keys::key(DUMMY, false));
    }
    seq.extend(released.iter().map(|&k| keys::key(k, false)));
    let held_mask = mask_of(held);
    let pressed: Vec<u16> = MODIFIER_KEYS
        .iter()
        .filter(|(bit, _)| to.mods & bit != 0 && held_mask & bit == 0)
        .map(|(_, keys)| keys[0])
        .collect();
    seq.extend(pressed.iter().map(|&k| keys::key(k, true)));
    seq.push(keys::key(concrete(to.vk), true));
    seq.push(keys::key(concrete(to.vk), false));
    seq.extend(pressed.iter().rev().map(|&k| keys::key(k, false)));
    if pressed.iter().any(|&k| modifier_bit(k) & (ALT | WIN) != 0) {
        // Releasing an Alt or Win we pressed must not open a menu either.
        let at = seq.len() - pressed.len();
        seq.insert(at, keys::key(DUMMY, false));
        seq.insert(at, keys::key(DUMMY, true));
    }
    seq.extend(released.iter().map(|&k| keys::key(k, true)));
    seq
}

/// Decides what happens to one key event; `true` swallows it.
fn handle_key(state: &mut HookState, vk: u16, down: bool) -> bool {
    if !down {
        if let Some(i) = state.held.iter().position(|&(from, _)| from == vk) {
            let (_, to) = state.held.remove(i);
            keys::send(&[keys::key(to, false)]);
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
            keys::send(&[keys::key(to, true)]); // auto-repeat repeats the injected key
        }
        Target::Combo(to) => {
            let others: Vec<u16> = held.into_iter().filter(|&k| k != vk).collect();
            keys::send(&tap_sequence(&others, to));
            state.swallowed.insert(vk);
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::Input::KeyboardAndMouse::KEYEVENTF_KEYUP;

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
