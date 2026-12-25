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
pub const RESERVED: [&str; 2] = ["enabled", "prefix"];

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

/// The inverse of [`unescape`], for writing a text to the config file (where a value is
/// one line): `\` doubled, line breaks and tabs as `\n` and `\t`, `\r` dropped.
pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => {}
            c => out.push(c),
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Editor model: the snippet list of the Settings window's editor

/// One snippet as the editor shows it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SnippetRow {
    /// Without the prefix: `mail`.
    pub abbr: String,
    /// Executable it is limited to (`code.exe`); empty for every app.
    pub app: String,
    /// The text itself, with real line breaks and tabs.
    pub text: String,
}

impl SnippetRow {
    /// A row the user added and left empty: dropped on save.
    pub fn is_blank(&self) -> bool {
        self.abbr.trim().is_empty() && self.app.trim().is_empty() && self.text.is_empty()
    }

    /// The abbreviation as stored: INI keys are lowercase.
    fn key_abbr(&self) -> String {
        self.abbr.trim().to_ascii_lowercase()
    }

    /// The app as compared and stored (`Code` -> `code.exe`), empty for every app.
    fn key_app(&self) -> String {
        keys::normalize_app(&self.app)
    }

    /// The config key inside `[text_snippets]`: `mail` or `code.exe.log`.
    fn key(&self) -> String {
        match self.key_app() {
            app if app.is_empty() => self.key_abbr(),
            app => format!("{app}.{}", self.key_abbr()),
        }
    }
}

/// The snippets of the `[text_snippets]` entries (keys without the section), general ones
/// first, then by app, each group by abbreviation. Empty texts are kept so they can be
/// fixed.
pub fn rows_from_entries(entries: &[(String, String)]) -> Vec<SnippetRow> {
    let mut rows: Vec<SnippetRow> = entries
        .iter()
        .filter(|(k, _)| !RESERVED.contains(&k.as_str()))
        .map(|(k, v)| {
            let (app, abbr) = split_app(k);
            SnippetRow {
                abbr: abbr.to_string(),
                app: app.unwrap_or_default(),
                text: unescape(v),
            }
        })
        .collect();
    rows.sort_by(|a, b| (!a.app.is_empty(), &a.app, &a.abbr).cmp(&(!b.app.is_empty(), &b.app, &b.abbr)));
    rows
}

/// The `[text_snippets]` entries for the rows (blank rows left out), as they are written.
pub fn entries_from_rows(rows: &[SnippetRow]) -> Vec<(String, String)> {
    rows.iter()
        .filter(|r| !r.is_blank())
        .map(|r| (r.key(), escape(&r.text)))
        .collect()
}

/// Something to say about one row of the editor.
#[derive(Clone, Debug, PartialEq)]
pub struct Note {
    pub text: String,
    /// An error keeps the snippets from being saved; otherwise it is a warning.
    pub error: bool,
}

/// Checks every row: what would make it unreadable or lost (errors), and what would make
/// it not work as expected (warnings), in particular an abbreviation that never expands
/// because a shorter one that starts it fires first (`;m` hides `;mail`).
pub fn check_rows(prefix: &str, rows: &[SnippetRow]) -> Vec<Option<Note>> {
    let error = |text: String| Some(Note { text, error: true });
    let warning = |text: String| Some(Note { text, error: false });
    let keys: Vec<(String, String)> = rows.iter().map(|r| (r.key_app(), r.key_abbr())).collect();
    rows.iter()
        .enumerate()
        .map(|(i, row)| {
            if row.is_blank() {
                return None;
            }
            let (app, abbr) = &keys[i];
            let typed = row.abbr.trim();
            if abbr.is_empty() {
                return error("type an abbreviation".into());
            }
            if !prefix.is_empty() && typed.starts_with(prefix) {
                return error(format!("leave out the prefix: just {}", &typed[prefix.len()..]));
            }
            if abbr.contains(|c: char| c.is_whitespace() || c == '=') {
                return error("no spaces or = in an abbreviation".into());
            }
            if abbr.starts_with(['#', ';', '[']) {
                return error("an abbreviation cannot start with # ; or [".into());
            }
            if abbr.contains(".exe.") {
                return error("an abbreviation cannot contain .exe.".into());
            }
            if app.is_empty() && RESERVED.contains(&abbr.as_str()) {
                return error(format!("\"{abbr}\" is a setting, not an abbreviation"));
            }
            if !app.is_empty()
                && (!app.ends_with(".exe")
                    || app.contains(['=', '[', ']'])
                    || app.contains(".exe.")
                    || app.starts_with(['#', ';', '.']))
            {
                return error("the app must be an executable name, like code.exe".into());
            }
            let length = prefix.chars().count() + abbr.chars().count();
            if length > MEMORY {
                return error(format!(
                    "too long: prefix and abbreviation make {length} characters, at most {MEMORY}"
                ));
            }
            if row.text.is_empty() {
                return error("type the text it becomes".into());
            }
            if keys[..i].contains(&keys[i]) {
                return error(match app.is_empty() {
                    true => format!("{prefix}{abbr} is already above"),
                    false => format!("{prefix}{abbr} is already above for {app}"),
                });
            }
            let hider = keys.iter().enumerate().find(|&(j, (other_app, other))| {
                j != i
                    && !rows[j].is_blank()
                    && !other.is_empty()
                    && other.len() < abbr.len()
                    && abbr.starts_with(other.as_str())
                    && (other_app.is_empty() || app.is_empty() || other_app == app)
            });
            if let Some((_, (other_app, other))) = hider {
                return warning(match other_app.is_empty() || other_app == app {
                    true => format!("never expands: {prefix}{other} fires as soon as it is typed"),
                    false => format!("never expands in {other_app}: {prefix}{other} fires first there"),
                });
            }
            if row.text.starts_with(' ') || row.text.ends_with(' ') {
                return warning("spaces at the start or end of the text are dropped".into());
            }
            if typed != abbr.as_str() {
                return warning(format!("saved in lowercase: {abbr}"));
            }
            None
        })
        .collect()
}

/// "4 snippets, prefix ;" for the Settings row.
pub fn summary(prefix: &str, entries: &[(String, String)]) -> String {
    let rows = rows_from_entries(entries);
    let per_app = rows.iter().filter(|r| !r.app.is_empty()).count();
    let count = match (rows.len(), per_app) {
        (0, _) => return "No snippets yet".into(),
        (1, 0) => "1 snippet".to_string(),
        (n, 0) => format!("{n} snippets"),
        (n, p) => format!("{n} snippets ({p} per app)"),
    };
    match prefix {
        "" => format!("{count}, no prefix"),
        p => format!("{count}, prefix {p}"),
    }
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
        "Type an abbreviation (;mail) and it becomes a longer text, in any app"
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
        // The snippets row has no key of its own (the snippets are the other keys of the
        // section); its help line shows how many there are (`summary`).
        const OPTIONS: &[O] = &[
            O::text("prefix", "Prefix", "Typed before an abbreviation (;mail)"),
            O::button("snippets", "Snippets", "", "Edit snippets…"),
        ];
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
            "Snippets are on. Edit them in Settings > Text Snippets > Edit snippets…"
        } else {
            "No snippets yet: add them in Settings > Text Snippets > Edit snippets…"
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

    #[test]
    fn escaping_round_trips() {
        for s in ["a\nb\tc\\d", "¯\\_(ツ)_/¯", "\\n literally", "", "x\\"] {
            assert_eq!(unescape(&escape(s)), s, "{s:?}");
        }
        assert_eq!(escape("Bye,\r\nme\t\\"), "Bye,\\nme\\t\\\\");
        // An unknown escape read from the file keeps its meaning when written back.
        assert_eq!(unescape(&escape(&unescape(r"a\qb"))), r"a\qb");
    }

    fn row(abbr: &str, app: &str, text: &str) -> SnippetRow {
        SnippetRow {
            abbr: abbr.into(),
            app: app.into(),
            text: text.into(),
        }
    }

    #[test]
    fn editor_rows_round_trip() {
        let entries: Vec<(String, String)> = [
            ("prefix", ";"),
            ("enabled", "true"),
            ("sig", "Bye,\\nme"),
            ("code.exe.log", "console.log({cursor})"),
            ("mail", "me@example.com"),
            ("shrug", "¯\\\\_(ツ)_/¯"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let rows = rows_from_entries(&entries);
        assert_eq!(
            rows,
            vec![
                row("mail", "", "me@example.com"),
                row("shrug", "", "¯\\_(ツ)_/¯"),
                row("sig", "", "Bye,\nme"),
                row("log", "code.exe", "console.log({cursor})"),
            ]
        );
        let mut back = entries_from_rows(&rows);
        back.sort();
        let mut expected: Vec<(String, String)> = entries[2..].to_vec();
        expected.sort();
        assert_eq!(back, expected);
        assert!(check_rows(";", &rows).iter().all(Option::is_none));
        // What is written is what the module reads.
        let x = Expander::new(";", back);
        assert_eq!(x.snippets.len(), 4);
    }

    #[test]
    fn editor_rows_are_normalized_when_written() {
        let rows = [row(" Mail ", "", "a"), row("log", "Code", "b"), row("", "", "")];
        assert_eq!(
            entries_from_rows(&rows),
            vec![
                ("mail".to_string(), "a".to_string()),
                ("code.exe.log".to_string(), "b".to_string())
            ]
        );
        let notes = check_rows(";", &rows);
        assert_eq!(
            notes[0].as_ref().map(|n| n.error),
            Some(false),
            "lowercase warning"
        );
        assert_eq!(notes[1], None);
        assert_eq!(notes[2], None, "blank rows are dropped, not errors");
    }

    #[test]
    fn editor_reports_errors() {
        let is_error =
            |rows: &[SnippetRow], i: usize| check_rows(";", rows)[i].as_ref().is_some_and(|n| n.error);
        assert!(is_error(&[row("", "", "text")], 0));
        assert!(is_error(&[row(";mail", "", "text")], 0));
        assert!(is_error(&[row("a b", "", "text")], 0));
        assert!(is_error(&[row("a=b", "", "text")], 0));
        assert!(is_error(&[row("#x", "", "text")], 0));
        assert!(is_error(&[row("x.exe.y", "", "text")], 0));
        assert!(is_error(&[row("prefix", "", "text")], 0));
        assert!(!is_error(&[row("prefix", "code.exe", "text")], 0));
        assert!(is_error(&[row("x", "notes.txt", "text")], 0));
        assert!(is_error(&[row("x", "", "")], 0));
        assert!(is_error(&[row(&"a".repeat(MEMORY), "", "t")], 0));
        let dup = [row("mail", "", "a"), row("MAIL", "", "b")];
        assert!(!is_error(&dup, 0));
        assert!(is_error(&dup, 1));
        let same_abbr_other_app = [row("sig", "", "a"), row("sig", "code.exe", "b")];
        assert!(check_rows(";", &same_abbr_other_app).iter().all(Option::is_none));
    }

    #[test]
    fn editor_warns_when_a_short_abbreviation_hides_a_longer_one() {
        let rows = [
            row("mail", "", "long"),
            row("m", "", "short"),
            row("logx", "code.exe", "x"),
            row("log", "notepad.exe", "y"),
            row("sigs", "", "z"),
            row("sig", "outlook.exe", "w"),
        ];
        let notes = check_rows(";", &rows);
        let text = |i: usize| notes[i].as_ref().map(|n| (n.error, n.text.clone()));
        assert_eq!(
            text(0),
            Some((false, "never expands: ;m fires as soon as it is typed".into()))
        );
        assert_eq!(text(1), None);
        assert_eq!(text(2), None, "different apps never meet");
        assert_eq!(
            text(4),
            Some((
                false,
                "never expands in outlook.exe: ;sig fires first there".into()
            ))
        );
        // The real expander agrees.
        let mut x = Expander::new(";", entries_from_rows(&rows));
        assert_eq!(type_str(&mut x, ";m"), Some((1, "short".into())));
        assert_eq!(
            summary(";", &entries_from_rows(&rows)),
            "6 snippets (3 per app), prefix ;"
        );
        assert_eq!(summary("", &[]), "No snippets yet");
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
