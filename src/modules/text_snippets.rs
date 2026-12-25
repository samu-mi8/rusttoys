//! Text Snippets: type an abbreviation and it turns into a longer text, in any app.
//!
//! ```ini
//! [text_snippets]
//! prefix = ;
//! mail = name@example.com
//! sig = Best regards,\nSamuele
//! today = {date}
//!
//! [text_snippets.code.exe]
//! log = console.log({cursor})
//! ```
//!
//! The second section holds snippets that expand only in `code.exe`; it flattens to keys
//! like `text_snippets.code.exe.log`, which is also how it can be written inside
//! `[text_snippets]` (`code.exe.log = ...`). In that app they win over a general snippet
//! with the same abbreviation. The foreground app is cached by `keys::watch_foreground`,
//! only when such snippets exist.
//!
//! Typing `;mail` replaces it with the address. In a text, `\n` is a new line, `\t` a tab,
//! `{date}` and `{time}` today's date and the time in the user's format, `{clipboard}`
//! the text in the clipboard; the caret ends up where `{cursor}` is.
//!
//! The module remembers only the last few characters typed, in memory, to recognise an
//! abbreviation; they are forgotten on `Enter`, `Tab`, arrow keys, shortcuts and when
//! another window comes to the front.

use std::sync::Mutex;

use windows::core::PCWSTR;
use windows::Win32::Foundation::HWND;
use windows::Win32::Globalization::{GetDateFormatEx, GetTimeFormatEx, DATE_SHORTDATE, TIME_NOSECONDS};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, GetKeyboardLayout, ToUnicodeEx};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

use super::Module;
use crate::config::Config;
use crate::keys::{self, HookThread, KeyEvent};
use crate::util::clipboard_text;

/// How many typed characters are remembered (longer abbreviations cannot match).
const MEMORY: usize = 40;
/// Config keys of the section that are settings, not snippets.
const RESERVED: [&str; 2] = ["enabled", "prefix"];

/// One abbreviation and what it becomes, everywhere or only in one app.
#[derive(Debug, PartialEq)]
struct Snippet {
    /// With the prefix: `;mail`.
    abbr: String,
    text: String,
    /// Normalized executable name (`code.exe`); `None` for every app.
    app: Option<String>,
}

/// `code.exe.log` -> (`Some("code.exe")`, `log`); `mail` -> (`None`, `mail`). A key names
/// an app when it contains `.exe.`: that is what `[text_snippets.code.exe]` + `log = ...`
/// flattens to, and how the Settings window writes it back.
fn split_app(key: &str) -> (Option<String>, &str) {
    // ASCII lowercasing keeps byte offsets (INI keys are lowercase already).
    match key.to_ascii_lowercase().find(".exe.") {
        Some(i) if i > 0 => (Some(keys::normalize_app(&key[..i + 4])), &key[i + 5..]),
        _ => (None, key),
    }
}

/// Recognises abbreviations in what is being typed. No Windows calls: easy to test.
#[derive(Default)]
struct Expander {
    /// Longest abbreviation first; for the same length, per-app snippets first.
    snippets: Vec<Snippet>,
    typed: String,
}

impl Expander {
    fn new(prefix: &str, entries: Vec<(String, String)>) -> Self {
        let mut snippets: Vec<Snippet> = entries
            .iter()
            .filter(|(k, v)| !RESERVED.contains(&k.as_str()) && !v.is_empty())
            .filter_map(|(k, v)| {
                let (app, abbr) = split_app(k);
                (!abbr.is_empty()).then(|| Snippet {
                    abbr: format!("{prefix}{abbr}"),
                    text: unescape(v),
                    app,
                })
            })
            .filter(|s| s.abbr.chars().count() <= MEMORY)
            .collect();
        snippets.sort_by_key(|s| (std::cmp::Reverse(s.abbr.chars().count()), s.app.is_none()));
        Self {
            snippets,
            typed: String::new(),
        }
    }

    /// Whether some snippets apply only in some apps.
    fn per_app(&self) -> bool {
        self.snippets.iter().any(|s| s.app.is_some())
    }

    fn forget(&mut self) {
        self.typed.clear();
    }

    fn backspace(&mut self) {
        self.typed.pop();
    }

    /// Records a character typed in `app` (the foreground executable, normalized). When it
    /// completes an abbreviation, returns how many characters already on screen to erase
    /// (the abbreviation minus this last character, which is never typed) and the text to
    /// type instead.
    fn typed(&mut self, c: char, app: &str) -> Option<(usize, String)> {
        self.typed.push(c);
        let n = self.typed.chars().count();
        if n > MEMORY {
            let cut = self.typed.char_indices().nth(n - MEMORY).map_or(0, |(i, _)| i);
            self.typed.drain(..cut);
        }
        let snippet = self.snippets.iter().find(|s| {
            s.app.as_deref().is_none_or(|a| a == app)
                && self.typed.strip_suffix(s.abbr.as_str()).is_some_and(|before| {
                    // Only at the start of a word: "x;mail" does not expand.
                    !before.chars().last().is_some_and(char::is_alphanumeric)
                })
        })?;
        let erase = snippet.abbr.chars().count() - 1;
        let text = snippet.text.clone();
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

/// Fills the placeholders of a snippet in one pass, asking `value` for each `{name}`
/// (`None`: not a placeholder, kept as typed). The first `{cursor}` marks where the caret
/// should end up; returns the text and how many `Left` presses take the caret there from
/// the end of the text. A `{cursor}` inside a value (the clipboard's) stays text.
fn expand(text: &str, mut value: impl FnMut(&str) -> Option<String>) -> (String, usize) {
    let mut out = String::new();
    let mut cursor = None;
    let mut rest = text;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let Some(close) = after.find('}') else {
            rest = &rest[open..];
            break;
        };
        let name = &after[..close];
        if name == "cursor" {
            cursor.get_or_insert(out.len()); // later ones are dropped
        } else if let Some(v) = value(name) {
            out.push_str(&v);
        } else {
            // Not ours: keep the brace and look for placeholders after it.
            out.push('{');
            rest = after;
            continue;
        }
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    let left = cursor.map_or(0, |at| caret_steps(&out[at..]));
    (out, left)
}

/// How many `Left` presses move the caret back over `s` once typed: one per line break
/// and per user-perceived character. Combining marks, variation selectors, skin tones,
/// emoji joined with ZWJ and flag pairs belong to the character before them; `\r` is
/// not typed at all (`\n` is the line break).
fn caret_steps(s: &str) -> usize {
    let mut steps = 0;
    let mut prev = None;
    let mut flag_half = false;
    for c in s.chars() {
        let mut joins = matches!(c,
            '\r'
            | '\u{0300}'..='\u{036F}'
            | '\u{1AB0}'..='\u{1AFF}'
            | '\u{1DC0}'..='\u{1DFF}'
            | '\u{200D}'
            | '\u{20D0}'..='\u{20FF}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FE20}'..='\u{FE2F}'
            | '\u{1F3FB}'..='\u{1F3FF}'
            | '\u{E0020}'..='\u{E007F}')
            || prev == Some('\u{200D}');
        if ('\u{1F1E6}'..='\u{1F1FF}').contains(&c) {
            // Regional indicators pair up into one flag.
            joins |= flag_half;
            flag_half = !flag_half;
        } else {
            flag_half = false;
        }
        if !joins {
            steps += 1;
        }
        prev = Some(c);
    }
    steps
}

/// Fills `{date}`, `{time}`, `{clipboard}` and `{cursor}` in: the text to type and how
/// many `Left` presses to send after it. Each value is looked up only when used.
fn fill_placeholders(text: &str) -> (String, usize) {
    if !text.contains('{') {
        return (text.to_string(), 0);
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
    expand(text, |name| match name {
        "date" => Some(format(true)),
        "time" => Some(format(false)),
        "clipboard" => Some(clipboard_text(HWND::default()).unwrap_or_default()),
        _ => None,
    })
}

/// Erases the abbreviation, types the snippet and puts the caret on its `{cursor}`.
fn type_snippet(erase: usize, text: &str) {
    let (text, left) = fill_placeholders(text);
    let mut inputs = Vec::new();
    for _ in 0..erase {
        inputs.extend(keys::tap(keys::VK_BACK));
    }
    inputs.extend(keys::text(&text));
    for _ in 0..left {
        inputs.extend(keys::tap(keys::VK_LEFT));
    }
    keys::send(&inputs);
}

struct State {
    expander: Expander,
    /// Some snippets depend on the foreground app (cached by `keys::watch_foreground`).
    per_app: bool,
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
    fn options(&self) -> &'static [crate::modules::OptionSpec] {
        use crate::modules::OptionSpec as O;
        const OPTIONS: &[O] = &[O::text(
            "prefix",
            "Prefix",
            "Typed before an abbreviation; the snippets are in config.ini",
        )];
        OPTIONS
    }
    fn enable(&mut self, cfg: &Config) {
        let expander = Expander::new(
            &cfg.str("text_snippets.prefix", ";"),
            cfg.section("text_snippets"),
        );
        if expander.snippets.is_empty() {
            return;
        }
        let per_app = expander.per_app();
        self.hook = HookThread::start(
            on_key,
            move || {
                if per_app {
                    keys::watch_foreground();
                }
                *STATE.lock().unwrap() = Some(State {
                    expander,
                    per_app,
                    window: 0,
                })
            },
            || {
                keys::unwatch_foreground();
                *STATE.lock().unwrap() = None
            },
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
    let mut feed = |app: &str| {
        for &c in &typed {
            s.expander.typed(c, app);
        }
        last.and_then(|c| s.expander.typed(c, app))
    };
    let found = if s.per_app {
        keys::with_foreground_exe(feed)
    } else {
        feed("")
    };
    let Some((erase, text)) = found else {
        return false;
    };
    if text.contains("{clipboard}") {
        // Reading the clipboard can wait on the app that owns it (delayed rendering):
        // never inside the hook, which Windows drops if it is slow.
        std::thread::spawn(move || type_snippet(erase, &text));
    } else {
        type_snippet(erase, &text);
    }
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
        type_in(x, s, "")
    }

    fn type_in(x: &mut Expander, s: &str, app: &str) -> Option<(usize, String)> {
        s.chars().map(|c| x.typed(c, app)).last().flatten()
    }

    #[test]
    fn keys_with_exe_name_an_app() {
        assert_eq!(split_app("code.exe.log"), (Some("code.exe".into()), "log"));
        assert_eq!(split_app("Code.EXE.x.y"), (Some("code.exe".into()), "x.y"));
        assert_eq!(split_app("e.g"), (None, "e.g"));
        assert_eq!(split_app("mail"), (None, "mail"));
        assert_eq!(split_app(".exe.x"), (None, ".exe.x"));
        assert_eq!(split_app("code.exe."), (Some("code.exe".into()), ""));
    }

    #[test]
    fn per_app_snippets() {
        let mut x = Expander::new(
            ";",
            vec![
                ("sig".into(), "Regards".into()),
                ("code.exe.sig".into(), "// signed".into()),
                ("code.exe.log".into(), "console.log({cursor})".into()),
                ("outlook.exe.".into(), "no abbreviation".into()),
            ],
        );
        assert!(x.per_app());
        assert_eq!(x.snippets.len(), 3, "an app without abbreviation is ignored");
        assert_eq!(type_in(&mut x, ";sig", "code.exe"), Some((3, "// signed".into())));
        assert_eq!(
            type_in(&mut x, ";sig", "notepad.exe"),
            Some((3, "Regards".into()))
        );
        assert_eq!(type_in(&mut x, ";log", "notepad.exe"), None, "only in its app");
        x.forget();
        assert_eq!(
            type_in(&mut x, ";log", "code.exe"),
            Some((3, "console.log({cursor})".into()))
        );
        assert!(!expander().per_app());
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
            x.snippets.iter().all(|s| s.abbr != ";enabled"),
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
        assert_eq!(fill_placeholders("no braces"), ("no braces".into(), 0));
        assert!(!fill_placeholders("{date} {time}").0.contains('{'));
    }

    fn fill(text: &str) -> (String, usize) {
        expand(text, |name| match name {
            "date" => Some("25/12/2026".into()),
            "clipboard" => Some("pasted {cursor} {date}".into()),
            _ => None,
        })
    }

    #[test]
    fn placeholders() {
        assert_eq!(fill("on {date}."), ("on 25/12/2026.".into(), 0));
        assert_eq!(
            fill("[{clipboard}]"),
            ("[pasted {cursor} {date}]".into(), 0),
            "values are not expanded again"
        );
        assert_eq!(fill("{unknown} {date"), ("{unknown} {date".into(), 0));
        assert_eq!(fill("{{date}}"), ("{25/12/2026}".into(), 0));
        assert_eq!(fill(""), (String::new(), 0));
    }

    #[test]
    fn cursor_counts_left_presses() {
        assert_eq!(fill("<b>{cursor}</b>"), ("<b></b>".into(), 4));
        assert_eq!(fill("{cursor}"), (String::new(), 0));
        assert_eq!(fill("x{cursor}"), ("x".into(), 0));
        assert_eq!(
            fill("Dear {cursor},\nBye"),
            ("Dear ,\nBye".into(), 5),
            "a line break is one press"
        );
        assert_eq!(
            fill("a{cursor}b{cursor}c"),
            ("abc".into(), 2),
            "the first one wins"
        );
        assert_eq!(fill("({cursor}) {date}").1, 12, "after filling the values");
        assert_eq!(fill("{cursor}{clipboard}").1, 22);
        assert_eq!(fill("{cursor}\r\n").1, 1, "\\r is not typed");
    }

    #[test]
    fn caret_steps_follow_characters() {
        assert_eq!(caret_steps("abc"), 3);
        assert_eq!(caret_steps("è"), 1, "precomposed");
        assert_eq!(caret_steps("e\u{301}"), 1, "combining accent");
        assert_eq!(caret_steps("😀"), 1, "one char, two UTF-16 units");
        assert_eq!(caret_steps("👍🏽"), 1, "skin tone");
        assert_eq!(caret_steps("👩‍💻!"), 2, "ZWJ sequence");
        assert_eq!(caret_steps("🇮🇹🇫🇷"), 2, "two flags");
        assert_eq!(caret_steps("❤\u{FE0F}"), 1, "variation selector");
        assert_eq!(caret_steps("a\tb"), 3);
    }
}
