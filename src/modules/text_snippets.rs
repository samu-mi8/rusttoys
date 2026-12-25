//! Text Snippets: type an abbreviation and it turns into a longer text, in any app.
//!
//! ```ini
//! [text_snippets]
//! prefix = ;
//! mail = name@example.com
//! sig = Best regards,\nSamuele
//! today = {date}
//! ```
//!
//! Typing `;mail` replaces it with the address. In a text, `\n` is a new line, `\t` a tab,
//! `{date}` and `{time}` today's date and the time in the user's format.
//!
//! The module remembers only the last few characters typed, in memory, to recognise an
//! abbreviation; they are forgotten on `Enter`, `Tab`, arrow keys, shortcuts and when
//! another window comes to the front.

use std::sync::Mutex;

use windows::core::PCWSTR;
use windows::Win32::Globalization::{GetDateFormatEx, GetTimeFormatEx, DATE_SHORTDATE, TIME_NOSECONDS};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, GetKeyboardLayout, ToUnicodeEx};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

use super::Module;
use crate::config::Config;
use crate::keys::{self, HookThread, KeyEvent};

/// How many typed characters are remembered (longer abbreviations cannot match).
const MEMORY: usize = 40;
/// Config keys of the section that are settings, not snippets.
const RESERVED: [&str; 2] = ["enabled", "prefix"];

/// Recognises abbreviations in what is being typed. No Windows calls: easy to test.
#[derive(Default)]
struct Expander {
    /// `(abbreviation, text)`, longest abbreviation first.
    snippets: Vec<(String, String)>,
    typed: String,
}

impl Expander {
    fn new(prefix: &str, entries: Vec<(String, String)>) -> Self {
        let mut snippets: Vec<(String, String)> = entries
            .into_iter()
            .filter(|(k, v)| !RESERVED.contains(&k.as_str()) && !k.is_empty() && !v.is_empty())
            .map(|(k, v)| (format!("{prefix}{k}"), unescape(&v)))
            .filter(|(k, _)| k.chars().count() <= MEMORY)
            .collect();
        snippets.sort_by_key(|(k, _)| std::cmp::Reverse(k.chars().count()));
        Self {
            snippets,
            typed: String::new(),
        }
    }

    fn forget(&mut self) {
        self.typed.clear();
    }

    fn backspace(&mut self) {
        self.typed.pop();
    }

    /// Records a typed character. When it completes an abbreviation, returns how many
    /// characters already on screen to erase (the abbreviation minus this last character,
    /// which is never typed) and the text to type instead.
    fn typed(&mut self, c: char) -> Option<(usize, String)> {
        self.typed.push(c);
        let n = self.typed.chars().count();
        if n > MEMORY {
            let cut = self.typed.char_indices().nth(n - MEMORY).map_or(0, |(i, _)| i);
            self.typed.drain(..cut);
        }
        let (abbr, text) = self.snippets.iter().find(|(abbr, _)| {
            self.typed.strip_suffix(abbr.as_str()).is_some_and(|before| {
                // Only at the start of a word: "x;mail" does not expand.
                !before.chars().last().is_some_and(char::is_alphanumeric)
            })
        })?;
        let erase = abbr.chars().count() - 1;
        let text = text.clone();
        self.forget();
        Some((erase, text))
    }
}

/// `\n`, `\t` and `\\` escapes of the config file.
fn unescape(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('\\') => out.push('\\'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// Fills `{date}` and `{time}` in.
fn fill_placeholders(text: &str) -> String {
    if !text.contains('{') {
        return text.to_string();
    }
    let mut buf = [0u16; 128];
    let mut format = |date: bool| unsafe {
        let n = if date {
            GetDateFormatEx(
                PCWSTR::null(),
                DATE_SHORTDATE,
                None,
                PCWSTR::null(),
                Some(&mut buf),
                PCWSTR::null(),
            )
        } else {
            GetTimeFormatEx(
                PCWSTR::null(),
                TIME_NOSECONDS,
                None,
                PCWSTR::null(),
                Some(&mut buf),
            )
        };
        String::from_utf16_lossy(&buf[..(n.max(1) - 1) as usize])
    };
    let date = format(true);
    let time = format(false);
    text.replace("{date}", &date).replace("{time}", &time)
}

struct State {
    expander: Expander,
    /// The window being typed into; another one means a new context.
    window: isize,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

#[derive(Default)]
pub struct TextSnippets {
    hook: Option<HookThread>,
}

impl Module for TextSnippets {
    fn id(&self) -> &'static str {
        "text_snippets"
    }
    fn name(&self) -> &'static str {
        "Text Snippets"
    }
    fn description(&self) -> &'static str {
        "Type an abbreviation (;mail) and it becomes a longer text: snippets in config.ini"
    }
    fn glyph(&self) -> char {
        '\u{E8C8}' // Copy
    }
    fn default_enabled(&self) -> bool {
        false // watches typing: opt in
    }
    fn default_options(&self, cfg: &mut Config) {
        // Examples only on the first run, so deleting them sticks.
        if !cfg.has("text_snippets.prefix") {
            cfg.set("text_snippets.prefix", ";");
            cfg.set("text_snippets.date", "{date}");
            cfg.set("text_snippets.time", "{time}");
            cfg.set("text_snippets.shrug", "¯\\\\_(ツ)_/¯");
        }
    }
    fn enable(&mut self, cfg: &Config) {
        let expander = Expander::new(
            &cfg.str("text_snippets.prefix", ";"),
            cfg.section("text_snippets"),
        );
        if expander.snippets.is_empty() {
            return;
        }
        self.hook = HookThread::start(
            on_key,
            move || *STATE.lock().unwrap() = Some(State { expander, window: 0 }),
            || *STATE.lock().unwrap() = None,
        );
    }
    fn disable(&mut self) {
        self.hook = None;
    }
    fn activate(&mut self) {
        let text = if self.hook.is_some() {
            "Snippets are on. Add yours to config.ini under [text_snippets]."
        } else {
            "No snippets yet: add them to config.ini under [text_snippets], then reload settings."
        };
        crate::notify("Text Snippets", text);
    }
}

/// The text a key produces with the current modifiers and the foreground window's
/// keyboard layout, without disturbing dead-key state (`ToUnicodeEx` flag 4).
pub(super) fn key_text(e: KeyEvent, thread: u32) -> String {
    let mut state = [0u8; 256];
    for vk in [
        keys::VK_SHIFT,
        keys::VK_CONTROL,
        keys::VK_MENU,
        0xA0,
        0xA1,
        0xA2,
        0xA3,
        0xA4,
        0xA5,
    ] {
        if keys::is_down(vk) {
            state[vk as usize] = 0x80;
        }
    }
    if unsafe { GetKeyState(keys::VK_CAPITAL as i32) } & 1 != 0 {
        state[keys::VK_CAPITAL as usize] = 1;
    }
    let mut buf = [0u16; 8];
    let n = unsafe {
        let layout = GetKeyboardLayout(thread);
        ToUnicodeEx(e.vk as u32, e.scan, &state, &mut buf, 4, Some(layout))
    };
    if n <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..n as usize])
}

fn on_key(e: KeyEvent) -> bool {
    if !e.down {
        return false;
    }
    let Ok(mut guard) = STATE.try_lock() else {
        return false;
    };
    let Some(s) = guard.as_mut() else { return false };

    let (window, thread) = unsafe {
        let fg = GetForegroundWindow();
        (fg.0 as isize, GetWindowThreadProcessId(fg, None))
    };
    if window != s.window {
        s.window = window;
        s.expander.forget();
    }
    let ctrl = keys::is_down(keys::VK_CONTROL);
    let alt = keys::is_down(keys::VK_MENU);
    let win = keys::is_down(keys::VK_LWIN) || keys::is_down(keys::VK_RWIN);
    match e.vk {
        0x10..=0x12 | 0xA0..=0xA5 | keys::VK_CAPITAL => return false, // modifiers alone
        keys::VK_BACK if !ctrl => {
            s.expander.backspace();
            return false;
        }
        _ => {}
    }
    // Shortcuts (but not AltGr, which is Ctrl+Alt) do not type.
    if win || ctrl != alt {
        s.expander.forget();
        return false;
    }
    let text = key_text(e, thread);
    let mut typed: Vec<char> = text.chars().filter(|c| !c.is_control()).collect();
    if typed.is_empty() {
        s.expander.forget(); // Enter, Tab, arrows, Delete...
        return false;
    }
    let last = typed.pop();
    for c in typed {
        s.expander.typed(c);
    }
    let Some((erase, text)) = last.and_then(|c| s.expander.typed(c)) else {
        return false;
    };
    let mut inputs = Vec::new();
    for _ in 0..erase {
        inputs.extend(keys::tap(keys::VK_BACK));
    }
    inputs.extend(keys::text(&fill_placeholders(&text)));
    keys::send(&inputs);
    true // the abbreviation's last key is never typed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expander() -> Expander {
        Expander::new(
            ";",
            vec![
                ("enabled".into(), "true".into()),
                ("mail".into(), "me@example.com".into()),
                ("sig".into(), "Bye,\\nme".into()),
            ],
        )
    }

    fn type_str(x: &mut Expander, s: &str) -> Option<(usize, String)> {
        s.chars().map(|c| x.typed(c)).last().flatten()
    }

    #[test]
    fn expands_at_the_start_of_a_word() {
        let mut x = expander();
        assert_eq!(
            type_str(&mut x, "write to ;mail"),
            Some((4, "me@example.com".into()))
        );
        assert_eq!(type_str(&mut x, "x;mail"), None, "inside a word");
        x.forget();
        assert_eq!(type_str(&mut x, ";sig"), Some((3, "Bye,\nme".into())));
        assert!(
            x.snippets.iter().all(|(k, _)| k != ";enabled"),
            "settings are not snippets"
        );
    }

    #[test]
    fn backspace_fixes_typos() {
        let mut x = Expander::new(";", vec![("mail".into(), "me@example.com".into())]);
        assert_eq!(type_str(&mut x, ";maix"), None);
        x.backspace();
        assert_eq!(type_str(&mut x, "l"), Some((4, "me@example.com".into())));
    }

    #[test]
    fn a_shorter_abbreviation_fires_as_soon_as_it_is_typed() {
        // ";m" completes before ";mail" can: the user has to pick distinct abbreviations.
        let mut x = Expander::new(
            ";",
            vec![
                ("mail".into(), "me@example.com".into()),
                ("m".into(), "short".into()),
            ],
        );
        assert_eq!(type_str(&mut x, ";m"), Some((1, "short".into())));
    }

    #[test]
    fn memory_is_bounded() {
        let mut x = expander();
        type_str(&mut x, &"a".repeat(500));
        assert_eq!(x.typed.chars().count(), MEMORY);
    }

    #[test]
    fn escapes() {
        assert_eq!(unescape(r"a\nb\tc\\d\q"), "a\nb\tc\\d\\q");
        assert_eq!(fill_placeholders("no braces"), "no braces");
        assert!(!fill_placeholders("{date} {time}").contains('{'));
    }
}
