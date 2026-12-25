//! Keyboard Manager: remaps keys and shortcuts, from rules in `config.ini`:
//!
//! ```ini
//! [keyboard_manager]
//! remap = CapsLock -> Esc; Ctrl+Q -> Alt+F4; ScrollLock -> None; F13 -> "Best regards"
//! ```
//!
//! A key mapped to a key (`CapsLock -> Ctrl`) is held down for as long as the original:
//! it works for modifiers too. Anything involving a shortcut is sent as one press; a
//! quoted target is typed as text.
//!
//! A rule can start with a list of apps (executable names): `[code.exe, devenv] Ctrl+Q ->
//! Alt+F4` applies only in those apps, `[!game.exe] CapsLock -> Esc` everywhere but there.
//! Rules for named apps win over the others for the same key.
//!
//! The low-level keyboard hook runs on a thread of its own with its own message loop, so
//! a busy window on the UI thread can never delay typing. It exists only while the module
//! is on and has at least one rule. With per-app rules, that thread also keeps the name of
//! the foreground app up to date (a WinEvent hook, see `keys::watch_foreground`).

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

#[derive(Clone, Debug, PartialEq)]
enum Target {
    Combo(Combo),
    /// `-> None`: the key does nothing.
    Disabled,
    /// `-> "text"`: types the text.
    Text(String),
}

/// Where a rule applies, by foreground executable (normalized names).
#[derive(Clone, Debug, PartialEq)]
enum Scope {
    All,
    /// `[code.exe, devenv.exe]`
    Only(Vec<String>),
    /// `[!game.exe]`
    Except(Vec<String>),
}

impl Scope {
    fn applies(&self, app: &str) -> bool {
        match self {
            Scope::All => true,
            Scope::Only(apps) => apps.iter().any(|a| a == app),
            Scope::Except(apps) => !apps.iter().any(|a| a == app),
        }
    }

    /// Rules for named apps are tried first.
    fn rank(&self) -> u8 {
        match self {
            Scope::Only(_) => 0,
            Scope::Except(_) => 1,
            Scope::All => 2,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Rule {
    scope: Scope,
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
        "Remaps keys and shortcuts (CapsLock -> Esc, Ctrl+Q -> Alt+F4), also per app or to a text"
    }
    fn glyph(&self) -> char {
        '\u{E765}' // Keyboard
    }
    fn default_options(&self, cfg: &mut Config) {
        cfg.set_default("keyboard_manager.remap", "");
    }
    fn options(&self) -> &'static [crate::modules::OptionSpec] {
        use crate::modules::OptionSpec as O;
        // The help line shows how many rules there are (`summary`) instead.
        const OPTIONS: &[O] = &[O::button("remap", "Rules", "", "Edit rules…")];
        OPTIONS
    }
    fn enable(&mut self, cfg: &Config) {
        let (rules, errors) = parse_rules(&cfg.str("keyboard_manager.remap", ""));
        if !errors.is_empty() {
            crate::notify(
                "Keyboard Manager",
                &format!(
                    "Ignored rules: {}. Fix them in Settings > Keyboard Manager > Edit rules…",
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
            "Remapping is on. Edit the rules in Settings > Keyboard Manager > Edit rules…"
        } else {
            "No rules yet: add them in Settings > Keyboard Manager > Edit rules…"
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

/// Splits the rules at `;`, except inside a quoted text (where `\"` does not end it).
fn split_rules(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut start, mut quoted, mut escaped) = (0, false, false);
    for (i, c) in s.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            ';' if !quoted => {
                out.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&s[start..]);
    out.into_iter().map(str::trim).filter(|i| !i.is_empty()).collect()
}

/// `"text"` with `\n`, `\t`, `\"` and `\\` escapes.
fn parse_text(s: &str) -> Result<String, String> {
    let inner = s
        .strip_prefix('"')
        .and_then(|r| r.strip_suffix('"'))
        .ok_or("the text needs a closing quote")?;
    let mut out = String::new();
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Err("a quote inside the text must be written \\\"".into()),
            '\\' => match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => return Err("the text needs a closing quote".into()),
            },
            c => out.push(c),
        }
    }
    if out.is_empty() {
        return Err("the text is empty".into());
    }
    Ok(out)
}

/// `[a.exe, b]` or `[!a.exe]` at the start of a rule: the scope and the rest.
fn parse_scope(item: &str) -> Result<(Scope, &str), String> {
    let Some(rest) = item.strip_prefix('[') else {
        return Ok((Scope::All, item));
    };
    let (list, rest) = rest.split_once(']').ok_or("the app list needs a closing ]")?;
    let (except, list) = match list.trim().strip_prefix('!') {
        Some(l) => (true, l),
        None => (false, list),
    };
    let apps: Vec<String> = list
        .split(',')
        .map(keys::normalize_app)
        .filter(|a| !a.is_empty())
        .collect();
    if apps.is_empty() {
        return Err("the app list is empty".into());
    }
    if apps.iter().any(|a| a.starts_with('!')) {
        return Err("put ! once, before the whole list: [!a.exe, b.exe]".into());
    }
    let scope = if except {
        Scope::Except(apps)
    } else {
        Scope::Only(apps)
    };
    Ok((scope, rest.trim()))
}

/// One rule: `[apps] From -> To`, To being a key, a shortcut, `None` or `"text"`.
fn parse_rule(item: &str) -> Result<Rule, String> {
    let (scope, rest) = parse_scope(item)?;
    let (from, to) = rest.split_once("->").ok_or("missing ->")?;
    let (from, to) = (from.trim(), to.trim());
    let from = parse_combo(from).ok_or_else(|| format!("unknown key or shortcut \"{from}\""))?;
    let to = if to.eq_ignore_ascii_case("none") || to.eq_ignore_ascii_case("disabled") {
        Target::Disabled
    } else if to.starts_with('"') {
        Target::Text(parse_text(to)?)
    } else {
        Target::Combo(parse_combo(to).ok_or_else(|| format!("unknown key or shortcut \"{to}\""))?)
    };
    Ok(Rule { scope, from, to })
}

/// `"A -> B; [app.exe] C -> D"`. Returns the valid rules (per-app ones first, otherwise in
/// the written order) and, for the invalid ones, their text with the reason. Rules
/// switched off in the editor (`# A -> B`) are skipped.
fn parse_rules(s: &str) -> (Vec<Rule>, Vec<String>) {
    let mut rules = Vec::new();
    let mut errors = Vec::new();
    for item in split_rules(s) {
        if item.starts_with('#') {
            continue;
        }
        match parse_rule(item) {
            Ok(r) => rules.push(r),
            Err(why) => errors.push(format!("\"{item}\" ({why})")),
        }
    }
    rules.sort_by_key(|r| r.scope.rank()); // stable: keeps the written order otherwise
    (rules, errors)
}

// ---------------------------------------------------------------------------
// Editor model: the rule list of the Settings window's editor

/// One rule as the editor shows it: its parts as typed, and whether it is on. A rule
/// switched off is kept in `remap` with a `#` in front (`# CapsLock -> Esc`), which
/// [`parse_rules`] skips.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RuleRow {
    pub enabled: bool,
    /// `code.exe, devenv` or `!game.exe`; empty for every app.
    pub apps: String,
    pub from: String,
    pub to: String,
}

impl RuleRow {
    /// A row the user added and left empty: dropped on save.
    pub fn is_blank(&self) -> bool {
        self.apps.trim().is_empty() && self.from.trim().is_empty() && self.to.trim().is_empty()
    }

    /// The rule as written in `remap`, without the `#` of a rule switched off.
    fn rule_text(&self) -> String {
        let (apps, from, to) = (self.apps.trim(), self.from.trim(), self.to.trim());
        if apps.is_empty() {
            format!("{from} -> {to}")
        } else {
            format!("[{apps}] {from} -> {to}")
        }
    }

    /// Checks the rule with the parser the module uses; the reason when it would be
    /// ignored (or would not come back as the same row).
    pub fn check(&self) -> Result<(), String> {
        let from = self.from.trim();
        if from.is_empty() {
            return Err("press Record or type a key or shortcut".into());
        }
        if self.to.trim().is_empty() {
            return Err("say what it becomes: a key, a shortcut, None or \"text\"".into());
        }
        if self.apps.contains(['[', ']', ';', '"']) {
            return Err("app names cannot contain [ ] ; or \"".into());
        }
        if from.starts_with(['#', '[']) {
            return Err("a key cannot start with # or [".into());
        }
        let text = self.rule_text();
        if split_rules(&text).len() != 1 {
            return Err("a ; outside quotes would split the rule".into());
        }
        parse_rule(&text).map(|_| ())
    }
}

/// The rows of a `remap` value, in the written order, invalid rules included (so they
/// can be fixed).
pub fn rows_from_remap(s: &str) -> Vec<RuleRow> {
    split_rules(s)
        .into_iter()
        .map(|item| {
            let (enabled, item) = match item.strip_prefix('#') {
                Some(rest) => (false, rest.trim_start()),
                None => (true, item),
            };
            let (apps, rest) = match item.strip_prefix('[').and_then(|r| r.split_once(']')) {
                Some((apps, rest)) => (apps.trim(), rest.trim()),
                None => ("", item),
            };
            let (from, to) = rest
                .split_once("->")
                .map_or((rest, ""), |(f, t)| (f.trim(), t.trim()));
            RuleRow {
                enabled,
                apps: apps.to_string(),
                from: from.to_string(),
                to: to.to_string(),
            }
        })
        .collect()
}

/// The `remap` value for the rows, in their order; blank rows are left out.
pub fn remap_from_rows(rows: &[RuleRow]) -> String {
    rows.iter()
        .filter(|r| !r.is_blank())
        .map(|r| match r.enabled {
            true => r.rule_text(),
            false => format!("# {}", r.rule_text()),
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// For each row, the index of an earlier rule that takes the same key in the same apps,
/// so that this one never applies. Only valid rules that are on count.
pub fn shadowed_by(rows: &[RuleRow]) -> Vec<Option<usize>> {
    let parsed: Vec<Option<Rule>> = rows
        .iter()
        .map(|r| {
            (r.enabled && r.check().is_ok())
                .then(|| parse_rule(&r.rule_text()).ok())
                .flatten()
        })
        .collect();
    parsed
        .iter()
        .enumerate()
        .map(|(i, rule)| {
            let rule = rule.as_ref()?;
            parsed[..i].iter().position(|o| {
                o.as_ref()
                    .is_some_and(|o| o.scope == rule.scope && o.from == rule.from)
            })
        })
        .collect()
}

/// "3 rules, 1 off" for the Settings row.
pub fn summary(remap: &str) -> String {
    let rows = rows_from_remap(remap);
    let off = rows.iter().filter(|r| !r.enabled).count();
    match (rows.len(), off) {
        (0, _) => "No rules yet".into(),
        (1, 0) => "1 rule".into(),
        (n, 0) => format!("{n} rules"),
        (n, off) => format!("{n} rules, {off} off"),
    }
}

/// The name [`key_vk`] reads back for a virtual key, `None` for keys it does not know.
pub fn key_name(vk: u16) -> Option<String> {
    let name = match vk {
        0x30..=0x39 | 0x41..=0x5A => return Some((vk as u8 as char).to_string()),
        0x70..=0x87 => return Some(format!("F{}", vk - 0x70 + 1)),
        0x60..=0x69 => return Some(format!("Num{}", vk - 0x60)),
        0x11 => "Ctrl",
        0xA2 => "LCtrl",
        0xA3 => "RCtrl",
        0x12 => "Alt",
        0xA4 => "LAlt",
        0xA5 => "RAlt",
        0x10 => "Shift",
        0xA0 => "LShift",
        0xA1 => "RShift",
        0x5B => "Win",
        0x5C => "RWin",
        0x1B => "Esc",
        0x09 => "Tab",
        0x0D => "Enter",
        0x20 => "Space",
        0x08 => "Backspace",
        0x2E => "Delete",
        0x2D => "Insert",
        0x24 => "Home",
        0x23 => "End",
        0x21 => "PgUp",
        0x22 => "PgDn",
        0x25 => "Left",
        0x26 => "Up",
        0x27 => "Right",
        0x28 => "Down",
        0x14 => "CapsLock",
        0x90 => "NumLock",
        0x91 => "ScrollLock",
        0x13 => "Pause",
        0x2C => "PrintScreen",
        0x5D => "Apps",
        0xAD => "VolumeMute",
        0xAE => "VolumeDown",
        0xAF => "VolumeUp",
        0xB0 => "MediaNext",
        0xB1 => "MediaPrev",
        0xB2 => "MediaStop",
        0xB3 => "PlayPause",
        0xA6 => "BrowserBack",
        0xA7 => "BrowserForward",
        0xC0 => "Backquote",
        0xBD => "Minus",
        0xBB => "Equals",
        0xBC => "Comma",
        0xBE => "Period",
        _ => return None,
    };
    Some(name.into())
}

/// `Ctrl+Shift+K` for a key pressed with modifiers, as the rules spell it.
pub fn combo_name(ctrl: bool, alt: bool, shift: bool, win: bool, vk: u16) -> Option<String> {
    let mut out = String::new();
    for (on, name) in [(ctrl, "Ctrl+"), (alt, "Alt+"), (shift, "Shift+"), (win, "Win+")] {
        if on {
            out.push_str(name);
        }
    }
    out.push_str(&key_name(vk)?);
    Some(out)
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
    /// Some rules depend on the foreground app.
    per_app: bool,
    /// Keys whose press was turned into a tap: their release is swallowed too.
    swallowed: HashSet<u16>,
    /// Key-to-key mappings currently held down: original key -> injected key.
    held: Vec<(u16, u16)>,
}

/// Touched only by the hook thread; a mutex because a static needs one.
static STATE: Mutex<Option<HookState>> = Mutex::new(None);

fn start(rules: Vec<Rule>) -> Option<HookThread> {
    let per_app = rules.iter().any(|r| r.scope != Scope::All);
    HookThread::start(
        on_key,
        move || {
            if per_app {
                keys::watch_foreground();
            }
            *STATE.lock().unwrap() = Some(HookState {
                rules,
                per_app,
                swallowed: HashSet::new(),
                held: Vec::new(),
            })
        },
        || {
            keys::unwatch_foreground();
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

/// The events that type `text` with none of the user's modifiers active (so `Ctrl+M ->
/// "x"` does not send `Ctrl+x`), then put them back as they were.
fn text_sequence(held: &[u16], text: &str) -> Vec<INPUT> {
    let mut seq = Vec::new();
    if held.iter().any(|&k| modifier_bit(k) & (ALT | WIN) != 0) {
        seq.push(keys::key(DUMMY, true));
        seq.push(keys::key(DUMMY, false));
    }
    seq.extend(held.iter().map(|&k| keys::key(k, false)));
    seq.extend(keys::text(text));
    seq.extend(held.iter().map(|&k| keys::key(k, true)));
    seq
}

/// The rule for key `vk` pressed with the modifiers `mods` (not counting `vk` itself) in
/// `app`, if any.
fn find_rule<'a>(rules: &'a [Rule], vk: u16, mods: u8, app: &str) -> Option<&'a Rule> {
    let applicable = || {
        rules
            .iter()
            .filter(|r| key_matches(r.from.vk, vk) && r.scope.applies(app))
    };
    applicable()
        .find(|r| r.from.mods == 0 && modifier_bit(vk) != 0 || r.from.mods == mods)
        // Key-to-key rules apply whatever else is held (CapsLock -> Esc with Shift).
        .or_else(|| applicable().find(|r| is_key_to_key(r)))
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
    // Cheap test first: most keys have no rule at all.
    if !state.rules.iter().any(|r| key_matches(r.from.vk, vk)) {
        return false;
    }
    let held = held_modifiers();
    // A modifier being pressed is not part of the "held" set for its own rule.
    let mods = mask_of(&held.iter().copied().filter(|&k| k != vk).collect::<Vec<_>>());
    let rule = if state.per_app {
        keys::with_foreground_exe(|app| find_rule(&state.rules, vk, mods, app).cloned())
    } else {
        find_rule(&state.rules, vk, mods, "").cloned()
    };
    let Some(rule) = rule else {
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
        Target::Text(ref text) => {
            let others: Vec<u16> = held.into_iter().filter(|&k| k != vk).collect();
            keys::send(&text_sequence(&others, text));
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
        assert_eq!(errors, vec!["\"Foo -> A\" (unknown key or shortcut \"Foo\")"]);
        assert_eq!(
            rules,
            vec![
                Rule {
                    scope: Scope::All,
                    from: Combo { mods: 0, vk: 0x14 },
                    to: Target::Combo(Combo { mods: 0, vk: 0x1B })
                },
                Rule {
                    scope: Scope::All,
                    from: Combo {
                        mods: CTRL,
                        vk: b'Q' as u16
                    },
                    to: Target::Combo(Combo { mods: ALT, vk: 0x73 })
                },
                Rule {
                    scope: Scope::All,
                    from: Combo { mods: 0, vk: 0x91 },
                    to: Target::Disabled
                },
            ]
        );
    }

    #[test]
    fn parses_per_app_rules_and_puts_them_first() {
        let (rules, errors) = parse_rules(
            "CapsLock -> Esc; [code.exe, DevEnv] Ctrl+Q -> Alt+F4; [ !Game.exe ] CapsLock -> None",
        );
        assert!(errors.is_empty(), "{errors:?}");
        let scopes: Vec<&Scope> = rules.iter().map(|r| &r.scope).collect();
        assert_eq!(
            scopes,
            vec![
                &Scope::Only(vec!["code.exe".into(), "devenv.exe".into()]),
                &Scope::Except(vec!["game.exe".into()]),
                &Scope::All,
            ]
        );
        assert!(rules[0].scope.applies("devenv.exe"));
        assert!(!rules[0].scope.applies("notepad.exe"));
        assert!(!rules[1].scope.applies("game.exe"));
        assert!(rules[1].scope.applies(""));
    }

    #[test]
    fn parses_key_to_text() {
        let (rules, errors) = parse_rules(r#"F13 -> "Best regards; me"; Ctrl+Alt+M -> "a\"b\\c\nd""#);
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(rules[0].from, Combo { mods: 0, vk: 0x7C });
        assert_eq!(
            rules[0].to,
            Target::Text("Best regards; me".into()),
            "; inside quotes"
        );
        assert_eq!(rules[1].from.mods, CTRL | ALT);
        assert_eq!(rules[1].to, Target::Text("a\"b\\c\nd".into()));
        assert!(!is_key_to_key(&rules[0]), "text is sent as one press");
    }

    #[test]
    fn reports_errors_with_the_rule_text() {
        let (rules, errors) = parse_rules(
            r#"CapsLock; [code.exe Ctrl+Q -> Esc; [] A -> B; [a.exe, !b.exe] A -> B; F14 -> "";
               F15 -> "a" "b"; A -> Ctrl+Nope; F16 -> "open; rest"#,
        );
        assert!(rules.is_empty(), "{rules:?}");
        assert_eq!(
            errors,
            vec![
                "\"CapsLock\" (missing ->)",
                "\"[code.exe Ctrl+Q -> Esc\" (the app list needs a closing ])",
                "\"[] A -> B\" (the app list is empty)",
                "\"[a.exe, !b.exe] A -> B\" (put ! once, before the whole list: [!a.exe, b.exe])",
                "\"F14 -> \"\"\" (the text is empty)",
                "\"F15 -> \"a\" \"b\"\" (a quote inside the text must be written \\\")",
                "\"A -> Ctrl+Nope\" (unknown key or shortcut \"Ctrl+Nope\")",
                "\"F16 -> \"open; rest\" (the text needs a closing quote)",
            ]
        );
        assert_eq!(
            parse_rule(r#"F13 -> "x"#).unwrap_err(),
            "the text needs a closing quote"
        );
    }

    #[test]
    fn finds_the_rule_for_the_foreground_app() {
        let (rules, _) =
            parse_rules("[code.exe] CapsLock -> F1; [!game.exe] CapsLock -> Esc; Ctrl+Q -> Alt+F4");
        let to = |app: &str, vk: u16, mods: u8| find_rule(&rules, vk, mods, app).map(|r| r.to.clone());
        let key = |vk| Some(Target::Combo(Combo { mods: 0, vk }));
        assert_eq!(to("code.exe", 0x14, 0), key(0x70), "the app's own rule wins");
        assert_eq!(to("notepad.exe", 0x14, 0), key(0x1B));
        assert_eq!(to("game.exe", 0x14, 0), None);
        assert_eq!(to("game.exe", 0x14, SHIFT), None);
        assert_eq!(
            to("notepad.exe", 0x14, SHIFT),
            key(0x1B),
            "key to key ignores modifiers"
        );
        assert!(to("game.exe", b'Q' as u16, CTRL).is_some());
        assert_eq!(to("game.exe", b'Q' as u16, 0), None);
    }

    #[test]
    fn text_releases_modifiers_and_puts_them_back() {
        let seq: Vec<(u16, u16, bool)> = text_sequence(&[0xA2, 0xA4], "é")
            .iter()
            .map(|i| unsafe {
                let k = i.Anonymous.ki;
                (k.wVk.0, k.wScan, k.dwFlags.contains(KEYEVENTF_KEYUP))
            })
            .map(|(vk, scan, up)| (vk, if vk == 0 { scan } else { 0 }, up))
            .collect();
        assert_eq!(
            seq,
            vec![
                (DUMMY, 0, false),
                (DUMMY, 0, true),
                (0xA2, 0, true),
                (0xA4, 0, true),
                (0, 0xE9, false),
                (0, 0xE9, true),
                (0xA2, 0, false),
                (0xA4, 0, false),
            ]
        );
    }

    #[test]
    fn rules_switched_off_are_skipped() {
        let (rules, errors) = parse_rules("# CapsLock -> Esc; #Foo -> ; Ctrl+Q -> Alt+F4; #");
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].from.vk, b'Q' as u16);
    }

    #[test]
    fn editor_rows_round_trip() {
        let remap = r#"CapsLock -> Esc; # [code.exe, devenv] Ctrl+Q -> Alt+F4; [!game.exe] Win -> None; F13 -> "a; b -> c\n""#;
        let rows = rows_from_remap(remap);
        assert_eq!(
            rows,
            vec![
                RuleRow {
                    enabled: true,
                    apps: "".into(),
                    from: "CapsLock".into(),
                    to: "Esc".into()
                },
                RuleRow {
                    enabled: false,
                    apps: "code.exe, devenv".into(),
                    from: "Ctrl+Q".into(),
                    to: "Alt+F4".into()
                },
                RuleRow {
                    enabled: true,
                    apps: "!game.exe".into(),
                    from: "Win".into(),
                    to: "None".into()
                },
                RuleRow {
                    enabled: true,
                    apps: "".into(),
                    from: "F13".into(),
                    to: r#""a; b -> c\n""#.into()
                },
            ]
        );
        assert!(rows.iter().all(|r| r.check().is_ok()));
        assert_eq!(remap_from_rows(&rows), remap);
        assert_eq!(rows_from_remap(&remap_from_rows(&rows)), rows);
        // The module reads the same rules as before, minus the one switched off.
        let (rules, errors) = parse_rules(&remap_from_rows(&rows));
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(rules.len(), 3);
    }

    #[test]
    fn editor_keeps_invalid_rules_to_fix_them() {
        let rows = rows_from_remap("CapsLock; [code.exe Ctrl+Q -> Esc; Foo -> A");
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].from, "CapsLock");
        assert_eq!(rows[1].apps, "");
        assert_eq!(rows[1].from, "[code.exe Ctrl+Q");
        assert!(rows.iter().all(|r| r.check().is_err()));
        assert_eq!(remap_from_rows(&rows[1..]), "[code.exe Ctrl+Q -> Esc; Foo -> A");
    }

    #[test]
    fn editor_rows_are_checked_by_the_parser() {
        let row = |apps: &str, from: &str, to: &str| RuleRow {
            enabled: true,
            apps: apps.into(),
            from: from.into(),
            to: to.into(),
        };
        assert_eq!(
            row("", "Foo", "A").check(),
            Err("unknown key or shortcut \"Foo\"".into())
        );
        assert!(row("", "", "A").check().is_err());
        assert!(row("", "A", "").check().is_err());
        assert!(row("a.exe]", "A", "B").check().is_err());
        assert!(row("", "#A", "B").check().is_err());
        assert!(row("", "A", "B; C -> D").check().is_err());
        assert!(row("", "A", r#""x; y""#).check().is_ok());
        assert!(row("!a.exe, b", "Ctrl+Alt+K", "None").check().is_ok());
        assert!(row(" ", " ", " ").is_blank());
        let blank = RuleRow::default();
        assert_eq!(remap_from_rows(&[blank, row("", "A", "B")]), "A -> B");
        assert_eq!(summary(""), "No rules yet");
        assert_eq!(summary("A -> B"), "1 rule");
        assert_eq!(summary("A -> B; # C -> D"), "2 rules, 1 off");
    }

    #[test]
    fn finds_rules_hidden_by_an_earlier_one() {
        let rows = rows_from_remap(
            "CapsLock -> Esc; capslock -> F1; [code.exe] CapsLock -> F2; [Code] CapsLock -> F3; \
             # CapsLock -> F4; Foo -> A; Ctrl+CapsLock -> F5",
        );
        assert_eq!(
            shadowed_by(&rows),
            vec![None, Some(0), None, Some(2), None, None, None]
        );
    }

    #[test]
    fn recorded_keys_read_back() {
        for vk in 0..=255u16 {
            if let Some(name) = key_name(vk) {
                assert_eq!(key_vk(&name), Some(vk), "{name}");
            }
        }
        assert_eq!(
            combo_name(true, false, true, false, b'K' as u16).as_deref(),
            Some("Ctrl+Shift+K")
        );
        assert_eq!(
            combo_name(false, false, false, false, 0x14).as_deref(),
            Some("CapsLock")
        );
        assert_eq!(
            combo_name(true, true, true, true, 0x73).as_deref(),
            Some("Ctrl+Alt+Shift+Win+F4")
        );
        assert_eq!(combo_name(false, false, false, false, 0xFF), None);
        let c = combo_name(true, true, false, false, 0x2E).unwrap();
        assert_eq!(
            parse_combo(&c),
            Some(Combo {
                mods: CTRL | ALT,
                vk: 0x2E
            })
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
