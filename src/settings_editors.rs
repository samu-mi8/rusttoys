//! Editors the Settings window opens for values too rich for an option row: the
//! Keyboard Manager rules and the Text Snippets.
//!
//! A module asks for one with an [`OptionKind::Button`] option; clicking the button opens
//! a small window owned by the Settings window (it closes with it). Both editors are the
//! same list window with different columns:
//!
//! - **Rules**: on/off, From, To, Apps, with Record buttons that capture a key or shortcut
//!   by pressing it, up/down to reorder and a delete button. Each row is checked with the
//!   module's own parser as it is typed. Saved as the `remap` value, a rule switched off
//!   with a `#` in front (see `keyboard_manager::RuleRow`).
//! - **Snippets**: abbreviation, app and text; the text of the selected snippet is edited
//!   with real line breaks in a box under the list. Saved as the keys of
//!   `[text_snippets]` (`mail`, `code.exe.log`), escaped, replacing the old ones.
//!
//! Nothing is written until Save; Cancel (or closing and answering No) drops the changes.
//! The pure logic (round trips, checks) lives in the modules and is unit-tested there.
//!
//! [`OptionKind::Button`]: crate::options::OptionKind::Button

use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, EndPaint, GetDC,
    GetMonitorInfoW, IntersectClipRect, InvalidateRect, MonitorFromWindow, ReleaseDC, RestoreDC, SaveDC,
    ScreenToClient, SelectObject, SetBkMode, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_VCENTER, FW_NORMAL,
    FW_SEMIBOLD, HDC, HFONT, MONITORINFO, MONITOR_DEFAULTTONEAREST, PAINTSTRUCT, SRCCOPY, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, SetFocus, VK_BACK, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT,
    VK_LWIN, VK_MENU, VK_RCONTROL, VK_RETURN, VK_RIGHT, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT, VK_TAB,
    VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow, GetClientRect, GetWindowLongPtrW,
    GetWindowRect, IsIconic, LoadCursorW, MessageBoxW, PostMessageW, RegisterClassExW, SendMessageW,
    SetCursor, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow, CREATESTRUCTW,
    GWLP_USERDATA, HICON, ICON_BIG, ICON_SMALL, IDCANCEL, IDC_ARROW, IDC_HAND, IDC_IBEAM, IDYES,
    MB_ICONQUESTION, MB_YESNOCANCEL, MINMAXINFO, SWP_NOACTIVATE, SWP_NOZORDER, SW_RESTORE, SW_SHOW,
    WHEEL_DELTA, WINDOW_EX_STYLE, WINDOW_STYLE, WM_ACTIVATE, WM_APP, WM_CHAR, WM_CLOSE, WM_DPICHANGED,
    WM_ERASEBKGND, WM_GETMINMAXINFO, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_MOUSEWHEEL,
    WM_NCCREATE, WM_NCDESTROY, WM_PAINT, WM_SETCURSOR, WM_SETICON, WM_SIZE, WM_SYSCHAR, WM_SYSKEYDOWN,
    WM_SYSKEYUP, WNDCLASSEXW, WS_CAPTION, WS_MAXIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU, WS_THICKFRAME,
};

use crate::modules::keyboard_manager::{self, RuleRow};
use crate::modules::text_snippets::{self, Note, SnippetRow};
use crate::ui::{apply_window_theme, draw_text, fill, font, round_rect, text_width, theme};
use crate::util::{app_icon, clipboard_text, scale, set_clipboard_text};
use crate::Host;

const CLASS: PCWSTR = w!("RustToysSettingsEditor");
/// Posted to the Settings window when an editor window is gone; `wParam` is its handle.
pub const WM_APP_EDITOR_CLOSED: u32 = WM_APP + 0x45;

const STYLE: WINDOW_STYLE =
    WINDOW_STYLE(WS_OVERLAPPED.0 | WS_CAPTION.0 | WS_SYSMENU.0 | WS_THICKFRAME.0 | WS_MAXIMIZEBOX.0);

// Layout, in 96-DPI pixels.
const WIDTH: i32 = 880;
const HEIGHT: i32 = 600;
const MIN_WIDTH: i32 = 640;
const MIN_HEIGHT: i32 = 460;
const MARGIN: i32 = 20;
const HEAD_TOP: i32 = 92;
const LIST_TOP: i32 = 114;
/// One row: the fields, and a line for its error or warning.
const ROW_H: i32 = 52;
const FIELD_H: i32 = 28;
const BTN: i32 = 28;
const GAP: i32 = 8;
const CHECK: i32 = 20;
/// The text box of the Snippets editor, under the list.
const PANEL_H: i32 = 190;
const FOOTER: i32 = 64;
const BUTTON_W: i32 = 100;
const LINE_H: i32 = 18;
/// Longest text a field accepts, in characters.
const MAX_FIELD: usize = 8000;

const GLYPH_CHECK: char = '\u{E73E}';
const GLYPH_RECORD: char = '\u{E7C8}';
const GLYPH_UP: char = '\u{E70E}';
const GLYPH_DOWN: char = '\u{E70D}';
const GLYPH_DELETE: char = '\u{E74D}';
const GLYPH_ADD: char = '\u{E710}';

/// Which list the window edits.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Rules,
    Snippets,
}

impl Kind {
    /// The editor behind the `key` button of module `module`.
    fn of(module: &str, key: &str) -> Option<Self> {
        match (module, key) {
            ("keyboard_manager", "remap") => Some(Kind::Rules),
            ("text_snippets", "snippets") => Some(Kind::Snippets),
            _ => None,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Kind::Rules => "Keyboard Manager rules",
            Kind::Snippets => "Text Snippets",
        }
    }

    fn columns(self) -> [&'static str; 3] {
        match self {
            Kind::Rules => ["From", "To", "Apps (empty: all)"],
            Kind::Snippets => ["Abbreviation", "App (empty: all)", "Text"],
        }
    }

    /// Shown in an empty field.
    fn placeholders(self) -> [&'static str; 3] {
        match self {
            Kind::Rules => ["key or shortcut", "key, shortcut, None or \"text\"", "all apps"],
            Kind::Snippets => ["mail", "all apps", ""],
        }
    }

    /// Singular and plural.
    fn noun(self) -> (&'static str, &'static str) {
        match self {
            Kind::Rules => ("rule", "rules"),
            Kind::Snippets => ("snippet", "snippets"),
        }
    }
}

/// What the Settings row of an editor's button says under its label: how many rules or
/// snippets there are. `None` if `key` names no editor.
pub fn summary(host: &Host, slot: usize, key: &str) -> Option<String> {
    let id = host.slots.get(slot)?.module.id();
    Some(match Kind::of(id, key)? {
        Kind::Rules => keyboard_manager::summary(&host.option_value(slot, "remap")),
        Kind::Snippets => {
            text_snippets::summary(&host.option_value(slot, "prefix"), &host.section_entries(slot))
        }
    })
}

/// `s` as drawn: a tab takes four spaces.
fn vis(chars: &[char]) -> String {
    let mut out = String::with_capacity(chars.len());
    for &c in chars {
        if c == '\t' {
            out.push_str("    ");
        } else {
            out.push(c);
        }
    }
    out
}

fn is_modifier(vk: u16) -> bool {
    matches!(vk, 0x10..=0x12 | 0x5B | 0x5C | 0xA0..=0xA5)
}

fn key_down(vk: u16) -> bool {
    unsafe { GetKeyState(vk as i32) < 0 }
}

// ---------------------------------------------------------------------------
// Text fields

/// A text box's content and caret. One line, or several for a snippet's text.
#[derive(Clone, Default)]
struct Field {
    text: Vec<char>,
    /// In characters.
    caret: usize,
    /// Everything is selected: typing replaces it.
    all: bool,
    /// First half of a UTF-16 surrogate pair typed with `WM_CHAR`.
    high: Option<u16>,
}

impl Field {
    fn new(s: &str) -> Self {
        let text: Vec<char> = s.chars().collect();
        Self {
            caret: text.len(),
            text,
            all: false,
            high: None,
        }
    }

    fn string(&self) -> String {
        self.text.iter().collect()
    }

    fn replace_selection(&mut self) {
        if self.all {
            self.text.clear();
            self.caret = 0;
            self.all = false;
        }
    }

    /// Inserts `s` at the caret: one line only unless `multiline`, where line breaks and
    /// tabs are kept.
    fn insert(&mut self, s: &str, multiline: bool) {
        self.replace_selection();
        let normalized = s.replace("\r\n", "\n").replace('\r', "\n");
        let text = if multiline {
            normalized.as_str()
        } else {
            normalized.split('\n').next().unwrap_or("")
        };
        let keep = |c: &char| !c.is_control() || multiline && (*c == '\n' || *c == '\t');
        for c in text.chars().filter(keep) {
            if self.text.len() >= MAX_FIELD {
                break;
            }
            self.text.insert(self.caret, c);
            self.caret += 1;
        }
    }

    /// The lines of the text (one when there is no line break).
    fn lines(&self) -> Vec<&[char]> {
        self.text.split(|&c| c == '\n').collect()
    }

    /// (line, column) of the caret.
    fn line_col(&self) -> (usize, usize) {
        let before = &self.text[..self.caret];
        let line = before.iter().filter(|&&c| c == '\n').count();
        let col = before.iter().rev().take_while(|&&c| c != '\n').count();
        (line, col)
    }

    /// The position of column `col` of line `line`, both clamped.
    fn index_of(&self, line: usize, col: usize) -> usize {
        let mut start = 0;
        for (i, l) in self.lines().iter().enumerate() {
            if i == line {
                return start + col.min(l.len());
            }
            start += l.len() + 1;
        }
        self.text.len()
    }

    /// Caret and editing keys. `true` if the key was used.
    fn key(&mut self, vk: u16, ctrl: bool, multiline: bool, hwnd: HWND) -> bool {
        let len = self.text.len();
        let (line, col) = self.line_col();
        match vk {
            v if v == VK_LEFT.0 => self.caret = if self.all { 0 } else { self.caret.saturating_sub(1) },
            v if v == VK_RIGHT.0 => self.caret = if self.all { len } else { (self.caret + 1).min(len) },
            v if v == VK_HOME.0 => self.caret = if multiline && !ctrl { self.caret - col } else { 0 },
            v if v == VK_END.0 => {
                self.caret = if multiline && !ctrl {
                    self.index_of(line, usize::MAX)
                } else {
                    len
                }
            }
            v if v == VK_UP.0 && multiline => {
                if line > 0 {
                    self.caret = self.index_of(line - 1, col);
                }
            }
            v if v == VK_DOWN.0 && multiline => {
                if line + 1 < self.lines().len() {
                    self.caret = self.index_of(line + 1, col);
                }
            }
            v if v == VK_BACK.0 || v == VK_DELETE.0 => {
                if self.all {
                    self.replace_selection();
                } else if v == VK_BACK.0 && self.caret > 0 {
                    // Ctrl+Backspace deletes back to the start of the word.
                    let mut from = self.caret - 1;
                    if ctrl {
                        while from > 0 && self.text[from - 1].is_whitespace() {
                            from -= 1;
                        }
                        while from > 0 && !self.text[from - 1].is_whitespace() {
                            from -= 1;
                        }
                    }
                    self.text.drain(from..self.caret);
                    self.caret = from;
                } else if v == VK_DELETE.0 && self.caret < len {
                    self.text.remove(self.caret);
                }
            }
            0x41 if ctrl => {
                self.all = true; // Ctrl+A
                return true;
            }
            0x43 if ctrl => {
                set_clipboard_text(hwnd, &self.string()); // Ctrl+C copies the whole field
                return true;
            }
            0x58 if ctrl => {
                // Ctrl+X cuts the whole field.
                set_clipboard_text(hwnd, &self.string());
                self.text.clear();
                self.caret = 0;
            }
            0x56 if ctrl => {
                if let Some(text) = clipboard_text(hwnd) {
                    self.insert(&text, multiline);
                }
            }
            _ => return false,
        }
        self.all = false;
        true
    }

    /// A `WM_CHAR` code unit; control characters come as keys. `true` if text was typed.
    fn char(&mut self, unit: u16) -> bool {
        let c = match unit {
            0xD800..=0xDBFF => {
                self.high = Some(unit);
                return false;
            }
            0xDC00..=0xDFFF => match self.high.take() {
                Some(high) => char::decode_utf16([high, unit]).next().and_then(Result::ok),
                None => None,
            },
            _ => char::from_u32(unit as u32),
        };
        match c.filter(|c| !c.is_control()) {
            Some(c) => {
                self.insert(c.encode_utf8(&mut [0; 4]), false);
                true
            }
            None => false,
        }
    }
}

// ---------------------------------------------------------------------------
// Window

#[derive(Clone, Copy, PartialEq, Debug)]
enum Hit {
    None,
    Check(usize),
    /// Row, column.
    Cell(usize, usize),
    Record(usize, usize),
    Up(usize),
    Down(usize),
    Delete(usize),
    Row(usize),
    /// The text box of the selected snippet.
    Panel,
    Add,
    Save,
    Cancel,
}

struct Row {
    /// Rules only: off rules are kept, with `#`.
    enabled: bool,
    /// From, To, Apps / Abbreviation, App, Text.
    cells: [Field; 3],
    note: Option<Note>,
}

impl Row {
    fn new(enabled: bool, cells: [&str; 3]) -> Self {
        Self {
            enabled,
            cells: cells.map(Field::new),
            note: None,
        }
    }
}

/// Where each part of a row goes.
struct RowRects {
    row: RECT,
    check: Option<RECT>,
    cells: [RECT; 3],
    record: [Option<RECT>; 2],
    up: Option<RECT>,
    down: Option<RECT>,
    delete: RECT,
    note: RECT,
}

struct Fonts {
    title: HFONT,
    body: HFONT,
    small: HFONT,
    icon: HFONT,
}

impl Fonts {
    fn new(dpi: u32) -> Self {
        let f = |px: i32, weight: u32, face: PCWSTR| font(px, weight, face, dpi);
        Self {
            title: f(20, FW_SEMIBOLD.0, w!("Segoe UI")),
            body: f(13, FW_NORMAL.0, w!("Segoe UI")),
            small: f(12, FW_NORMAL.0, w!("Segoe UI")),
            icon: f(13, FW_NORMAL.0, w!("Segoe Fluent Icons")),
        }
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        for f in [self.title, self.body, self.small, self.icon] {
            unsafe {
                let _ = DeleteObject(f.into());
            }
        }
    }
}

pub struct Editor {
    hwnd: HWND,
    /// The Settings window, told when this one is gone.
    owner: HWND,
    host: *mut Host,
    slot: usize,
    key: &'static str,
    kind: Kind,
    dpi: u32,
    fonts: Fonts,
    icons: [HICON; 2],
    rows: Vec<Row>,
    selected: Option<usize>,
    /// The field being typed in: (row, column).
    focus: Option<(usize, usize)>,
    /// How far the list is scrolled, in physical pixels.
    scroll: i32,
    /// First line shown in the snippet text box.
    panel_scroll: usize,
    hover: Hit,
    /// The From or To field waiting for a key press.
    recording: Option<(usize, usize)>,
    /// A modifier pressed while recording: recorded alone if released before a key.
    rec_mod: Option<u16>,
    /// The key just recorded on its press: its release is swallowed too (`F10` or `Alt`
    /// released would otherwise put the window in menu mode).
    swallow_up: Option<u16>,
    dirty: bool,
    errors: usize,
    /// Outcome of the last action, until the next edit.
    message: Option<String>,
}

impl Editor {
    /// Opens the editor behind the `key` button of module `slot`, owned by `owner` (the
    /// Settings window). `None` if there is no such editor or the window failed.
    pub fn open(host: *mut Host, owner: HWND, slot: usize, key: &'static str) -> Option<Box<Self>> {
        let kind = Kind::of(unsafe { &*host }.slots.get(slot)?.module.id(), key)?;
        unsafe {
            let hinst = GetModuleHandleW(None).ok()?;
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(wndproc),
                hInstance: hinst.into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: CLASS,
                ..Default::default()
            };
            RegisterClassExW(&wc);

            // On the Settings window's monitor, centred over it.
            let mon = MonitorFromWindow(owner, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let _ = GetMonitorInfoW(mon, &mut mi);
            let (mut dpi, mut _dy) = (96, 96);
            let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dpi, &mut _dy);

            let mut me = Box::new(Self {
                hwnd: HWND::default(),
                owner,
                host,
                slot,
                key,
                kind,
                dpi,
                fonts: Fonts::new(dpi),
                icons: [app_icon(scale(32, dpi)), app_icon(scale(16, dpi))],
                rows: Vec::new(),
                selected: None,
                focus: None,
                scroll: 0,
                panel_scroll: 0,
                hover: Hit::None,
                recording: None,
                rec_mod: None,
                swallow_up: None,
                dirty: false,
                errors: 0,
                message: None,
            });
            me.load();
            let work = mi.rcWork;
            let (w, h) = me.outer_size(WIDTH, HEIGHT);
            let (w, h) = (w.min(work.right - work.left), h.min(work.bottom - work.top));
            let mut around = work;
            let _ = GetWindowRect(owner, &mut around);
            let x = (around.left + (around.right - around.left - w) / 2)
                .clamp(work.left, (work.right - w).max(work.left));
            let y = (around.top + (around.bottom - around.top - h) / 2)
                .clamp(work.top, (work.bottom - h).max(work.top));
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                CLASS,
                &HSTRING::from(kind.title()),
                STYLE,
                x,
                y,
                w,
                h,
                Some(owner),
                None,
                Some(hinst.into()),
                Some(&mut *me as *mut Self as *const _),
            )
            .ok()?;
            me.hwnd = hwnd;
            apply_window_theme(hwnd);
            SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_BIG as usize)),
                Some(LPARAM(me.icons[0].0 as isize)),
            );
            SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_SMALL as usize)),
                Some(LPARAM(me.icons[1].0 as isize)),
            );
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
            Some(me)
        }
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    /// Whether this is the editor behind the `key` button of module `slot`.
    pub fn is_for(&self, slot: usize, key: &str) -> bool {
        self.slot == slot && self.key == key
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn bring_to_front(&self) {
        unsafe {
            if IsIconic(self.hwnd).as_bool() {
                let _ = ShowWindow(self.hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(self.hwnd);
        }
    }

    fn host(&self) -> &Host {
        unsafe { &*self.host }
    }

    /// The host outlives the Settings window, which owns this editor; all of them run on
    /// the UI thread, so the pointer is valid whenever a message is handled.
    fn host_mut(&mut self) -> &mut Host {
        unsafe { &mut *self.host }
    }

    fn s(&self, v: i32) -> i32 {
        scale(v, self.dpi)
    }

    fn refresh(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn outer_size(&self, w: i32, h: i32) -> (i32, i32) {
        let mut r = RECT {
            left: 0,
            top: 0,
            right: self.s(w),
            bottom: self.s(h),
        };
        unsafe {
            let _ = AdjustWindowRectExForDpi(&mut r, STYLE, false, WINDOW_EX_STYLE(0), self.dpi);
        }
        (r.right - r.left, r.bottom - r.top)
    }

    fn prefix(&self) -> String {
        match self.kind {
            Kind::Snippets => self.host().option_value(self.slot, "prefix"),
            Kind::Rules => String::new(),
        }
    }

    // State ---------------------------------------------------------------

    fn load(&mut self) {
        self.rows = match self.kind {
            Kind::Rules => keyboard_manager::rows_from_remap(&self.host().option_value(self.slot, "remap"))
                .into_iter()
                .map(|r| Row::new(r.enabled, [&r.from, &r.to, &r.apps]))
                .collect(),
            Kind::Snippets => text_snippets::rows_from_entries(&self.host().section_entries(self.slot))
                .into_iter()
                .map(|r| Row::new(true, [&r.abbr, &r.app, &r.text]))
                .collect(),
        };
        self.selected = (!self.rows.is_empty()).then_some(0);
        self.validate();
    }

    fn rule_rows(&self) -> Vec<RuleRow> {
        self.rows
            .iter()
            .map(|r| RuleRow {
                enabled: r.enabled,
                from: r.cells[0].string(),
                to: r.cells[1].string(),
                apps: r.cells[2].string(),
            })
            .collect()
    }

    fn snippet_rows(&self) -> Vec<SnippetRow> {
        self.rows
            .iter()
            .map(|r| SnippetRow {
                abbr: r.cells[0].string(),
                app: r.cells[1].string(),
                text: r.cells[2].string(),
            })
            .collect()
    }

    /// Checks every row again (after an edit, or when the prefix may have changed).
    fn validate(&mut self) {
        let notes: Vec<Option<Note>> = match self.kind {
            Kind::Rules => {
                let rows = self.rule_rows();
                let shadowed = keyboard_manager::shadowed_by(&rows);
                rows.iter()
                    .zip(shadowed)
                    .map(|(r, by)| {
                        if r.is_blank() {
                            return None;
                        }
                        if let Err(text) = r.check() {
                            return Some(Note { text, error: true });
                        }
                        by.map(|_| Note {
                            text: format!(
                                "a rule above already takes {} in the same apps: this one never applies",
                                r.from.trim()
                            ),
                            error: false,
                        })
                    })
                    .collect()
            }
            Kind::Snippets => text_snippets::check_rows(&self.prefix(), &self.snippet_rows()),
        };
        self.errors = notes.iter().flatten().filter(|n| n.error).count();
        for (row, note) in self.rows.iter_mut().zip(notes) {
            row.note = note;
        }
    }

    /// After any edit.
    fn changed(&mut self) {
        self.dirty = true;
        self.message = None;
        self.validate();
    }

    /// Writes the list through the host (which saves `config.ini` and applies it to the
    /// module). `false`, with the reason in the footer, while some row has an error.
    fn save(&mut self) -> bool {
        self.validate();
        if self.errors > 0 {
            if let Some(r) = self
                .rows
                .iter()
                .position(|r| r.note.as_ref().is_some_and(|n| n.error))
            {
                self.select(r);
                self.ensure_visible(r);
            }
            let (one, many) = self.kind.noun();
            self.message = Some(format!(
                "Fix the {} marked in red first, or delete {}",
                if self.errors == 1 { one } else { many },
                if self.errors == 1 { "it" } else { "them" }
            ));
            self.refresh();
            return false;
        }
        let slot = self.slot;
        match self.kind {
            Kind::Rules => {
                let value = keyboard_manager::remap_from_rows(&self.rule_rows());
                self.host_mut().set_option_value(slot, "remap", &value);
            }
            Kind::Snippets => {
                let entries = text_snippets::entries_from_rows(&self.snippet_rows());
                self.host_mut()
                    .replace_section_entries(slot, &text_snippets::RESERVED, &entries);
            }
        }
        self.dirty = false;
        true
    }

    fn close(&mut self) {
        self.end_recording();
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }

    /// Closing with unsaved changes asks whether to save them.
    fn try_close(&mut self) {
        self.end_recording();
        if self.dirty {
            let answer = unsafe {
                MessageBoxW(
                    Some(self.hwnd),
                    &HSTRING::from(format!("Save the changes to the {}?", self.kind.noun().1)),
                    &HSTRING::from(self.kind.title()),
                    MB_YESNOCANCEL | MB_ICONQUESTION,
                )
            };
            if answer == IDCANCEL || answer == IDYES && !self.save() {
                return;
            }
        }
        self.close();
    }

    fn select(&mut self, r: usize) {
        if self.selected != Some(r) {
            self.selected = Some(r);
            self.panel_scroll = 0;
        }
    }

    fn is_multiline(&self, col: usize) -> bool {
        self.kind == Kind::Snippets && col == 2
    }

    fn field_mut(&mut self, (r, c): (usize, usize)) -> Option<&mut Field> {
        self.rows.get_mut(r).map(|row| &mut row.cells[c])
    }

    /// Puts the caret in a field; `select_all` as when tabbing into it.
    fn set_focus(&mut self, at: (usize, usize), select_all: bool) {
        self.select(at.0);
        self.focus = Some(at);
        if let Some(f) = self.field_mut(at) {
            f.all = select_all && !f.text.is_empty();
        }
        self.ensure_visible(at.0);
        self.ensure_panel_caret();
        unsafe {
            let _ = SetFocus(Some(self.hwnd));
        }
    }

    /// Tab / Shift+Tab: the next or previous field, across rows.
    fn move_focus(&mut self, dir: i32) {
        let Some((r, c)) = self.focus else { return };
        let i = (r * 3 + c) as i32 + dir;
        if i < 0 || i >= self.rows.len() as i32 * 3 {
            return;
        }
        self.set_focus((i as usize / 3, i as usize % 3), true);
    }

    fn add_row(&mut self) {
        self.end_recording();
        self.rows.push(Row::new(true, ["", "", ""]));
        let r = self.rows.len() - 1;
        self.changed();
        self.set_focus((r, 0), false);
    }

    fn delete_row(&mut self, r: usize) {
        if r >= self.rows.len() {
            return;
        }
        self.rows.remove(r);
        self.focus = None;
        self.selected = match self.rows.len() {
            0 => None,
            n => Some(r.min(n - 1)),
        };
        self.panel_scroll = 0;
        self.changed();
        self.clamp_scroll();
    }

    /// Swaps rows `r` and `r + 1`.
    fn swap_rows(&mut self, r: usize) {
        if r + 1 >= self.rows.len() {
            return;
        }
        self.rows.swap(r, r + 1);
        let moved = |i: usize| match i {
            i if i == r => r + 1,
            i if i == r + 1 => r,
            i => i,
        };
        self.selected = self.selected.map(moved);
        self.focus = self.focus.map(|(i, c)| (moved(i), c));
        self.changed();
    }

    // Recording -----------------------------------------------------------

    /// The From or To field of row `r` waits for a key: hotkeys and the module's own hook
    /// are off meanwhile, so the key arrives as pressed.
    fn start_recording(&mut self, r: usize, c: usize) {
        self.end_recording();
        self.select(r);
        self.focus = None;
        self.recording = Some((r, c));
        self.rec_mod = None;
        self.swallow_up = None;
        let slot = self.slot;
        self.host_mut().suspend_hotkeys();
        self.host_mut().pause_module(slot, true);
        unsafe {
            let _ = SetFocus(Some(self.hwnd));
        }
    }

    fn end_recording(&mut self) {
        if self.recording.take().is_some() {
            self.rec_mod = None;
            let slot = self.slot;
            self.host_mut().pause_module(slot, false);
            self.host_mut().resume_hotkeys();
        }
    }

    fn recorded(&mut self, name: String) {
        if let Some(at) = self.recording {
            if let Some(f) = self.field_mut(at) {
                *f = Field::new(&name);
            }
            self.end_recording();
            self.changed();
        }
    }

    fn record_down(&mut self, vk: u16) {
        if is_modifier(vk) {
            // The left key records as the generic name (both sides), the right one as
            // its own (RCtrl).
            let specific = match vk {
                0x10 if key_down(VK_RSHIFT.0) => 0xA1,
                0x11 if key_down(VK_RCONTROL.0) => 0xA3,
                0x12 if key_down(VK_RMENU.0) => 0xA5,
                0x10 | 0xA0 => 0x10,
                0x11 | 0xA2 => 0x11,
                0x12 | 0xA4 => 0x12,
                v => v,
            };
            self.rec_mod = Some(specific);
            return;
        }
        self.rec_mod = None;
        let name = keyboard_manager::combo_name(
            key_down(VK_CONTROL.0),
            key_down(VK_MENU.0),
            key_down(VK_SHIFT.0),
            key_down(VK_LWIN.0) || key_down(VK_RWIN.0),
            vk,
        );
        match name {
            Some(name) => {
                self.swallow_up = Some(vk);
                self.recorded(name);
            }
            None => self.message = Some("RustToys has no name for that key: type it in the field".into()),
        }
    }

    fn record_up(&mut self, vk: u16) {
        if is_modifier(vk) {
            if let Some(name) = self.rec_mod.take().and_then(keyboard_manager::key_name) {
                self.recorded(name);
            }
        }
    }

    // Layout --------------------------------------------------------------

    fn client(&self) -> RECT {
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut rc);
        }
        rc
    }

    /// Top and bottom of the scrolling list, in physical pixels.
    fn list_area(&self) -> (i32, i32) {
        let panel = if self.kind == Kind::Snippets {
            self.s(PANEL_H)
        } else {
            0
        };
        let bottom = self.client().bottom - self.s(FOOTER) - panel;
        (self.s(LIST_TOP), bottom.max(self.s(LIST_TOP)))
    }

    fn max_scroll(&self) -> i32 {
        let (top, bottom) = self.list_area();
        (self.rows.len() as i32 * self.s(ROW_H) - (bottom - top)).max(0)
    }

    fn clamp_scroll(&mut self) {
        self.scroll = self.scroll.clamp(0, self.max_scroll());
    }

    fn ensure_visible(&mut self, r: usize) {
        let (top, bottom) = self.list_area();
        let row_top = r as i32 * self.s(ROW_H);
        let row_bottom = row_top + self.s(ROW_H);
        if row_top < self.scroll {
            self.scroll = row_top;
        } else if row_bottom > self.scroll + (bottom - top) {
            self.scroll = row_bottom - (bottom - top);
        }
        self.clamp_scroll();
    }

    fn row_rects(&self, r: usize) -> RowRects {
        let rc = self.client();
        let (list_top, _) = self.list_area();
        let (left, right) = (self.s(MARGIN), rc.right - self.s(MARGIN));
        let top = list_top + r as i32 * self.s(ROW_H) - self.scroll;
        let row = RECT {
            left,
            top,
            right,
            bottom: top + self.s(ROW_H) - self.s(4),
        };
        let ftop = top + self.s(6);
        let rect = |l: i32, w: i32| RECT {
            left: l,
            top: ftop,
            right: l + w,
            bottom: ftop + self.s(FIELD_H),
        };
        let (btn, gap) = (self.s(BTN), self.s(GAP));
        let delete = rect(right - self.s(10) - btn, btn);
        let mut x = left + self.s(10);
        match self.kind {
            Kind::Rules => {
                let check = RECT {
                    left: x,
                    top: ftop + (self.s(FIELD_H) - self.s(CHECK)) / 2,
                    right: x + self.s(CHECK),
                    bottom: ftop + (self.s(FIELD_H) - self.s(CHECK)) / 2 + self.s(CHECK),
                };
                x = check.right + self.s(12);
                let down = rect(delete.left - self.s(4) - btn, btn);
                let up = rect(down.left - self.s(4) - btn, btn);
                let end = up.left - gap;
                let flex = (end - x - 2 * (btn + self.s(4)) - 2 * gap).max(self.s(120));
                let from_w = flex * 30 / 100;
                let to_w = flex * 40 / 100;
                let from = rect(x, from_w);
                let rec_from = rect(from.right + self.s(4), btn);
                let to = rect(rec_from.right + gap, to_w);
                let rec_to = rect(to.right + self.s(4), btn);
                let apps = rect(rec_to.right + gap, (end - rec_to.right - gap).max(self.s(40)));
                RowRects {
                    row,
                    check: Some(check),
                    note: RECT {
                        left: from.left,
                        top: from.bottom + self.s(1),
                        right: end,
                        bottom: row.bottom,
                    },
                    cells: [from, to, apps],
                    record: [Some(rec_from), Some(rec_to)],
                    up: Some(up),
                    down: Some(down),
                    delete,
                }
            }
            Kind::Snippets => {
                let end = delete.left - gap;
                let abbr = rect(x, self.s(150));
                let app = rect(abbr.right + gap, self.s(150));
                let text = rect(app.right + gap, (end - app.right - gap).max(self.s(60)));
                RowRects {
                    row,
                    check: None,
                    note: RECT {
                        left: abbr.left,
                        top: abbr.bottom + self.s(1),
                        right: end,
                        bottom: row.bottom,
                    },
                    cells: [abbr, app, text],
                    record: [None, None],
                    up: None,
                    down: None,
                    delete,
                }
            }
        }
    }

    /// The snippet text box: (its label, the box, the help line under it).
    fn panel_rects(&self) -> (RECT, RECT, RECT) {
        let rc = self.client();
        let (_, list_bottom) = self.list_area();
        let (left, right) = (self.s(MARGIN), rc.right - self.s(MARGIN));
        let bottom = rc.bottom - self.s(FOOTER);
        let label = RECT {
            left,
            top: list_bottom + self.s(8),
            right,
            bottom: list_bottom + self.s(30),
        };
        let help = RECT {
            left,
            top: bottom - self.s(22),
            right,
            bottom,
        };
        let text_box = RECT {
            left,
            top: label.bottom + self.s(2),
            right,
            bottom: (help.top - self.s(4)).max(label.bottom + self.s(30)),
        };
        (label, text_box, help)
    }

    /// Add, Cancel, Save and the message between them.
    fn footer_rects(&self) -> (RECT, RECT, RECT, RECT) {
        let rc = self.client();
        let mid = rc.bottom - self.s(FOOTER) / 2;
        let h = self.s(32);
        let rect = |l: i32, w: i32| RECT {
            left: l,
            top: mid - h / 2,
            right: l + w,
            bottom: mid - h / 2 + h,
        };
        let add = rect(self.s(MARGIN), self.s(140));
        let save = rect(rc.right - self.s(MARGIN) - self.s(BUTTON_W), self.s(BUTTON_W));
        let cancel = rect(save.left - self.s(8) - self.s(BUTTON_W), self.s(BUTTON_W));
        let message = RECT {
            left: add.right + self.s(16),
            right: cancel.left - self.s(16),
            ..add
        };
        (add, cancel, save, message)
    }

    fn panel_lines(&self) -> usize {
        let (_, b, _) = self.panel_rects();
        ((b.bottom - b.top - self.s(12)) / self.s(LINE_H)).max(1) as usize
    }

    /// Scrolls the snippet text box so that its caret is in view.
    fn ensure_panel_caret(&mut self) {
        let Some((r, 2)) = self.focus.filter(|_| self.kind == Kind::Snippets) else {
            return;
        };
        let (line, _) = self.rows[r].cells[2].line_col();
        let shown = self.panel_lines();
        if line < self.panel_scroll {
            self.panel_scroll = line;
        } else if line >= self.panel_scroll + shown {
            self.panel_scroll = line + 1 - shown;
        }
    }

    fn hit(&self, pt: POINT) -> Hit {
        let inside = |r: &RECT| pt.x >= r.left && pt.x < r.right && pt.y >= r.top && pt.y < r.bottom;
        let (add, cancel, save, _) = self.footer_rects();
        if inside(&add) {
            return Hit::Add;
        }
        if inside(&cancel) {
            return Hit::Cancel;
        }
        if inside(&save) {
            return Hit::Save;
        }
        if self.kind == Kind::Snippets && inside(&self.panel_rects().1) {
            return Hit::Panel;
        }
        let (top, bottom) = self.list_area();
        if pt.y < top || pt.y >= bottom {
            return Hit::None;
        }
        for r in 0..self.rows.len() {
            let rr = self.row_rects(r);
            if !inside(&rr.row) {
                continue;
            }
            if rr.check.as_ref().is_some_and(inside) {
                return Hit::Check(r);
            }
            if let Some(c) = rr.cells.iter().position(inside) {
                return Hit::Cell(r, c);
            }
            if let Some(c) = rr.record.iter().position(|x| x.as_ref().is_some_and(inside)) {
                return Hit::Record(r, c);
            }
            if rr.up.as_ref().is_some_and(inside) {
                return Hit::Up(r);
            }
            if rr.down.as_ref().is_some_and(inside) {
                return Hit::Down(r);
            }
            if inside(&rr.delete) {
                return Hit::Delete(r);
            }
            return Hit::Row(r);
        }
        Hit::None
    }

    fn inner(&self, r: RECT) -> RECT {
        RECT {
            left: r.left + self.s(8),
            right: r.right - self.s(8),
            ..r
        }
    }

    /// How far a field's text is shifted left so that its caret stays in view.
    fn offset(&self, caret_x: i32, inner_width: i32) -> i32 {
        (caret_x - inner_width + self.s(2)).max(0)
    }

    /// The character position under `pt` in field `at` (which has the focus or gets it).
    fn caret_at(&self, at: (usize, usize), pt: POINT) -> usize {
        let Some(row) = self.rows.get(at.0) else { return 0 };
        let field = &row.cells[at.1];
        let focused = self.focus == Some(at);
        unsafe {
            let dc = GetDC(Some(self.hwnd));
            let width = |chars: &[char]| text_width(dc, self.fonts.body, &vis(chars));
            let result = if self.is_multiline(at.1) {
                let (_, b, _) = self.panel_rects();
                let inner = self.inner(b);
                let lines = field.lines();
                let (line, col) = field.line_col();
                let shift = if focused {
                    self.offset(width(&lines[line][..col]), inner.right - inner.left)
                } else {
                    0
                };
                let target_line = (((pt.y - b.top - self.s(6)).max(0) / self.s(LINE_H)) as usize
                    + self.panel_scroll)
                    .min(lines.len() - 1);
                let l = lines[target_line];
                let x = pt.x - inner.left + shift;
                let col = (0..=l.len())
                    .min_by_key(|&n| (width(&l[..n]) - x).abs())
                    .unwrap_or(0);
                field.index_of(target_line, col)
            } else {
                let inner = self.inner(self.row_rects(at.0).cells[at.1]);
                let shift = if focused {
                    self.offset(width(&field.text[..field.caret]), inner.right - inner.left)
                } else {
                    0
                };
                let x = pt.x - inner.left + shift;
                (0..=field.text.len())
                    .min_by_key(|&n| (width(&field.text[..n]) - x).abs())
                    .unwrap_or(0)
            };
            ReleaseDC(Some(self.hwnd), dc);
            result
        }
    }

    // Input ---------------------------------------------------------------

    fn click(&mut self, pt: POINT) {
        let hit = self.hit(pt);
        if let Some((r, c)) = self.recording {
            // Any click ends recording; the same button again just cancels it.
            self.end_recording();
            if hit == Hit::Record(r, c) {
                self.refresh();
                return;
            }
        }
        self.message = None;
        match hit {
            Hit::Check(r) => {
                self.select(r);
                self.focus = None;
                self.rows[r].enabled = !self.rows[r].enabled;
                self.changed();
            }
            Hit::Cell(r, c) => {
                let at = (r, c);
                let caret = if self.is_multiline(c) {
                    None // the preview: the caret goes to the end of the text below
                } else {
                    Some(self.caret_at(at, pt))
                };
                let again = self.focus == Some(at);
                if !again {
                    self.set_focus(at, false);
                }
                if let Some(f) = self.field_mut(at) {
                    f.all = false;
                    if let Some(caret) = caret {
                        f.caret = caret;
                    }
                }
                self.ensure_panel_caret();
            }
            Hit::Panel => {
                if let Some(r) = self.selected.filter(|&r| r < self.rows.len()) {
                    let caret = self.caret_at((r, 2), pt);
                    self.set_focus((r, 2), false);
                    if let Some(f) = self.field_mut((r, 2)) {
                        f.caret = caret;
                        f.all = false;
                    }
                    self.ensure_panel_caret();
                }
            }
            Hit::Record(r, c) => self.start_recording(r, c),
            Hit::Up(r) if r > 0 => self.swap_rows(r - 1),
            Hit::Down(r) => self.swap_rows(r),
            Hit::Delete(r) => self.delete_row(r),
            Hit::Row(r) => {
                self.select(r);
                self.focus = None;
            }
            Hit::Add => self.add_row(),
            Hit::Save => {
                if self.save() {
                    self.close();
                    return;
                }
            }
            Hit::Cancel => {
                self.close();
                return;
            }
            Hit::Up(_) | Hit::None => self.focus = None,
        }
        self.hover = self.hit(pt);
        self.refresh();
    }

    fn key(&mut self, vk: u16) {
        let ctrl = key_down(VK_CONTROL.0);
        let shift = key_down(VK_SHIFT.0);
        if ctrl && vk == 0x53 {
            // Ctrl+S
            if self.save() {
                self.close();
            }
            return;
        }
        let Some(at) = self.focus else { return };
        let multiline = self.is_multiline(at.1);
        if vk == VK_ESCAPE.0 {
            self.focus = None;
            return;
        }
        if !multiline && (vk == VK_TAB.0 || vk == VK_RETURN.0) || multiline && vk == VK_TAB.0 && shift {
            self.move_focus(if shift { -1 } else { 1 });
            return;
        }
        let hwnd = self.hwnd;
        let Some(field) = self.field_mut(at) else { return };
        let before = field.text.clone();
        if multiline && (vk == VK_RETURN.0 || vk == VK_TAB.0) {
            field.insert(if vk == VK_RETURN.0 { "\n" } else { "\t" }, true);
        } else {
            field.key(vk, ctrl, multiline, hwnd);
        }
        if field.text != before {
            self.changed();
        }
        self.ensure_panel_caret();
    }

    fn char(&mut self, unit: u16) {
        let Some(at) = self.focus else { return };
        if self.field_mut(at).is_some_and(|f| f.char(unit)) {
            self.changed();
            self.ensure_panel_caret();
        }
    }

    fn wheel(&mut self, notches: i32, screen: POINT) {
        let mut pt = screen;
        unsafe {
            let _ = ScreenToClient(self.hwnd, &mut pt);
        }
        if self.hit(pt) == Hit::Panel {
            let lines = self
                .selected
                .and_then(|r| self.rows.get(r))
                .map_or(1, |r| r.cells[2].lines().len());
            let max = lines.saturating_sub(self.panel_lines());
            let next = self.panel_scroll as i32 - notches * 3;
            self.panel_scroll = (next.max(0) as usize).min(max);
        } else {
            self.scroll -= notches * self.s(ROW_H);
            self.clamp_scroll();
        }
        self.hover = self.hit(pt);
        self.refresh();
    }

    // Painting ------------------------------------------------------------

    fn paint(&self) {
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(self.hwnd, &mut ps);
            let rc = self.client();
            let dc = CreateCompatibleDC(Some(hdc));
            let bmp = CreateCompatibleBitmap(hdc, rc.right, rc.bottom);
            let old = SelectObject(dc, bmp.into());
            SetBkMode(dc, TRANSPARENT);
            self.paint_into(dc, rc);
            let _ = BitBlt(hdc, 0, 0, rc.right, rc.bottom, Some(dc), 0, 0, SRCCOPY);
            SelectObject(dc, old);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(dc);
            let _ = EndPaint(self.hwnd, &ps);
        }
    }

    fn paint_into(&self, dc: HDC, rc: RECT) {
        let t = theme();
        fill(dc, rc, t.bg);
        let (left, right) = (self.s(MARGIN), rc.right - self.s(MARGIN));
        let line = |top: i32, h: i32| RECT {
            left,
            top: self.s(top),
            right,
            bottom: self.s(top + h),
        };
        draw_text(
            dc,
            self.fonts.title,
            t.text,
            self.kind.title(),
            line(12, 30),
            DT_LEFT | DT_VCENTER,
        );
        let prefix = self.prefix();
        let help = match self.kind {
            Kind::Rules => [
                "From: a key or shortcut (Record, or type it: CapsLock, Ctrl+Q). To: a key, a shortcut, None, or \"text\" (\\n is a new line).".to_string(),
                "Apps: \"code.exe, devenv\" limits a rule to them, \"!game.exe\" applies it everywhere else. Unchecked rules are kept, but off.".to_string(),
            ],
            Kind::Snippets => [
                format!("Type the prefix ({}) and an abbreviation anywhere and it becomes the text. App: only in that program (code.exe).", if prefix.is_empty() { "none" } else { &prefix }),
                format!("A short abbreviation fires as soon as it is typed, so {prefix}m would hide {prefix}mail: such rows get a warning. The prefix is in Settings."),
            ],
        };
        for (i, text) in help.iter().enumerate() {
            draw_text(
                dc,
                self.fonts.small,
                t.subtle,
                text,
                line(46 + i as i32 * 18, 18),
                DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
            );
        }

        // Column headers, aligned with the fields.
        let first = self.row_rects(0);
        let head = |r: RECT| RECT {
            left: r.left + self.s(2),
            top: self.s(HEAD_TOP),
            right: r.right,
            bottom: self.s(HEAD_TOP + 18),
        };
        for (c, name) in self.kind.columns().iter().enumerate() {
            draw_text(
                dc,
                self.fonts.small,
                t.subtle,
                name,
                head(first.cells[c]),
                DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
            );
        }
        if let Some(check) = first.check {
            draw_text(
                dc,
                self.fonts.small,
                t.subtle,
                "On",
                RECT {
                    left: check.left - self.s(4),
                    right: check.right + self.s(4),
                    ..head(check)
                },
                DT_CENTER | DT_VCENTER,
            );
        }

        // Rows, clipped to the list.
        let (top, bottom) = self.list_area();
        unsafe {
            let saved = SaveDC(dc);
            IntersectClipRect(dc, 0, top, rc.right, bottom);
            for r in 0..self.rows.len() {
                let rr = self.row_rects(r);
                if rr.row.bottom < top || rr.row.top > bottom {
                    continue;
                }
                self.paint_row(dc, r, &rr);
            }
            if self.rows.is_empty() {
                let (_, many) = self.kind.noun();
                let add = match self.kind {
                    Kind::Rules => "Add rule",
                    Kind::Snippets => "Add snippet",
                };
                draw_text(
                    dc,
                    self.fonts.body,
                    t.subtle,
                    &format!("No {many} yet: click {add} below."),
                    RECT {
                        left,
                        top,
                        right,
                        bottom: top + self.s(60),
                    },
                    DT_CENTER | DT_VCENTER,
                );
            }
            let _ = RestoreDC(dc, saved);
        }
        let max = self.max_scroll();
        if max > 0 {
            let track = bottom - top;
            let thumb_h = (track * track / (track + max)).max(self.s(24));
            let thumb_top = top + (track - thumb_h) * self.scroll / max;
            round_rect(
                dc,
                RECT {
                    left: right + self.s(6),
                    top: thumb_top,
                    right: right + self.s(10),
                    bottom: thumb_top + thumb_h,
                },
                self.s(2),
                t.chip_hover,
                None,
            );
        }

        if self.kind == Kind::Snippets {
            self.paint_panel(dc, &prefix);
        }
        self.paint_footer(dc, rc);
    }

    fn paint_row(&self, dc: HDC, r: usize, rr: &RowRects) {
        let t = theme();
        let row = &self.rows[r];
        let selected = self.selected == Some(r);
        round_rect(
            dc,
            rr.row,
            self.s(6),
            if selected { t.selected } else { t.card },
            Some(t.card_border),
        );
        if let Some(check) = rr.check {
            let hovered = self.hover == Hit::Check(r);
            if row.enabled {
                round_rect(dc, check, self.s(4), t.accent, None);
                draw_text(
                    dc,
                    self.fonts.icon,
                    t.accent_text,
                    &GLYPH_CHECK.to_string(),
                    check,
                    DT_CENTER | DT_VCENTER,
                );
            } else {
                round_rect(
                    dc,
                    check,
                    self.s(4),
                    t.bg,
                    Some(if hovered { t.text } else { t.subtle }),
                );
            }
        }
        let placeholders = self.kind.placeholders();
        for (c, placeholder) in placeholders.into_iter().enumerate() {
            let at = (r, c);
            let cell = rr.cells[c];
            let hovered = self.hover == Hit::Cell(r, c);
            if self.recording == Some(at) {
                round_rect(dc, cell, self.s(4), t.bg, Some(t.accent));
                draw_text(
                    dc,
                    self.fonts.body,
                    t.accent,
                    "Press a key or shortcut…",
                    self.inner(cell),
                    DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
                );
            } else if self.is_multiline(c) {
                // A one-line preview of the text edited in the box below.
                let focused = self.focus == Some(at);
                let border = if focused {
                    t.accent
                } else if hovered {
                    t.subtle
                } else {
                    t.card_border
                };
                round_rect(dc, cell, self.s(4), t.chip, Some(border));
                let lines = row.cells[c].lines();
                let mut preview = vis(lines[0]);
                if lines.len() > 1 {
                    preview.push_str("  ↵ …");
                }
                draw_text(
                    dc,
                    self.fonts.body,
                    t.text,
                    &preview,
                    self.inner(cell),
                    DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
                );
            } else {
                let color = if row.enabled { t.text } else { t.subtle };
                self.paint_field(
                    dc,
                    cell,
                    &row.cells[c],
                    self.focus == Some(at),
                    hovered,
                    color,
                    placeholder,
                );
            }
        }
        for (c, rec) in rr.record.iter().enumerate() {
            let Some(rec) = *rec else { continue };
            let recording = self.recording == Some((r, c));
            let hovered = self.hover == Hit::Record(r, c);
            let (bg, fg) = match (recording, hovered) {
                (true, _) => (t.accent, t.accent_text),
                (false, true) => (t.chip_hover, t.text),
                (false, false) => (t.chip, t.subtle),
            };
            round_rect(dc, rec, self.s(4), bg, None);
            draw_text(
                dc,
                self.fonts.icon,
                fg,
                &GLYPH_RECORD.to_string(),
                rec,
                DT_CENTER | DT_VCENTER,
            );
        }
        let mut buttons = Vec::new();
        if let Some(up) = rr.up {
            buttons.push((up, Hit::Up(r), GLYPH_UP, r > 0));
        }
        if let Some(down) = rr.down {
            buttons.push((down, Hit::Down(r), GLYPH_DOWN, r + 1 < self.rows.len()));
        }
        buttons.push((rr.delete, Hit::Delete(r), GLYPH_DELETE, true));
        for (rect, hit, glyph, active) in buttons {
            let hovered = active && self.hover == hit;
            if hovered {
                round_rect(dc, rect, self.s(4), t.chip_hover, None);
            }
            let color = match (active, hovered, hit) {
                (false, _, _) => t.line,
                (true, true, Hit::Delete(_)) => t.danger,
                (true, true, _) => t.text,
                (true, false, _) => t.subtle,
            };
            draw_text(
                dc,
                self.fonts.icon,
                color,
                &glyph.to_string(),
                rect,
                DT_CENTER | DT_VCENTER,
            );
        }
        if let Some(note) = &row.note {
            draw_text(
                dc,
                self.fonts.small,
                if note.error { t.danger } else { t.accent },
                &note.text,
                rr.note,
                DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
            );
        }
    }

    /// A one-line text box: the text, or while it has the focus, the text and caret.
    #[allow(clippy::too_many_arguments)]
    fn paint_field(
        &self,
        dc: HDC,
        r: RECT,
        field: &Field,
        focused: bool,
        hovered: bool,
        color: windows::Win32::Foundation::COLORREF,
        placeholder: &str,
    ) {
        let t = theme();
        let border = match (focused, hovered) {
            (true, _) => t.accent,
            (false, true) => t.subtle,
            (false, false) => t.card_border,
        };
        round_rect(dc, r, self.s(4), t.bg, Some(border));
        let inner = self.inner(r);
        if !focused {
            let (text, color) = match field.text.is_empty() {
                true => (placeholder.to_string(), t.line),
                false => (vis(&field.text), color),
            };
            draw_text(
                dc,
                self.fonts.body,
                color,
                &text,
                inner,
                DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
            );
            return;
        }
        let typed = vis(&field.text);
        let full = text_width(dc, self.fonts.body, &typed);
        let caret_x = text_width(dc, self.fonts.body, &vis(&field.text[..field.caret]));
        let x0 = inner.left - self.offset(caret_x, inner.right - inner.left);
        let band = RECT {
            top: r.top + self.s(5),
            bottom: r.bottom - self.s(5),
            ..r
        };
        unsafe {
            let saved = SaveDC(dc);
            IntersectClipRect(dc, inner.left - 1, r.top, inner.right + 1, r.bottom);
            let color = if field.all && !field.text.is_empty() {
                fill(
                    dc,
                    RECT {
                        left: x0,
                        right: x0 + full,
                        ..band
                    },
                    t.accent,
                );
                t.accent_text
            } else {
                t.text
            };
            draw_text(
                dc,
                self.fonts.body,
                color,
                &typed,
                RECT {
                    left: x0,
                    right: x0 + full + self.s(4),
                    ..r
                },
                DT_LEFT | DT_VCENTER,
            );
            if !field.all || field.text.is_empty() {
                let x = x0 + caret_x;
                fill(
                    dc,
                    RECT {
                        left: x,
                        right: x + self.s(1).max(1),
                        ..band
                    },
                    t.text,
                );
            }
            let _ = RestoreDC(dc, saved);
        }
    }

    /// The text box of the selected snippet, with real line breaks.
    fn paint_panel(&self, dc: HDC, prefix: &str) {
        let t = theme();
        let (label, text_box, help) = self.panel_rects();
        let row = self.selected.and_then(|r| self.rows.get(r).map(|row| (r, row)));
        let title = match row {
            None => "Select a snippet to edit its text".to_string(),
            Some((_, row)) => {
                let abbr = row.cells[0].string();
                let app = keys_app(&row.cells[1].string());
                match (abbr.trim(), app.as_str()) {
                    ("", _) => "Text of the new snippet".to_string(),
                    (abbr, "") => format!("Text of {prefix}{}", abbr.to_ascii_lowercase()),
                    (abbr, app) => format!("Text of {prefix}{} in {app}", abbr.to_ascii_lowercase()),
                }
            }
        };
        draw_text(
            dc,
            self.fonts.body,
            t.text,
            &title,
            label,
            DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
        );
        draw_text(
            dc,
            self.fonts.small,
            t.subtle,
            "{date} {time} {clipboard} are filled in when it is typed; {cursor} is where the caret ends up. Enter: new line, Tab: tab.",
            help,
            DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
        );
        let focused = row.is_some_and(|(r, _)| self.focus == Some((r, 2)));
        let border = match (focused, self.hover == Hit::Panel && row.is_some()) {
            (true, _) => t.accent,
            (false, true) => t.subtle,
            (false, false) => t.card_border,
        };
        round_rect(dc, text_box, self.s(4), t.card, Some(border));
        let Some((_, row)) = row else { return };
        let field = &row.cells[2];
        let inner = self.inner(text_box);
        let lines = field.lines();
        let (caret_line, caret_col) = field.line_col();
        let caret_x = text_width(dc, self.fonts.body, &vis(&lines[caret_line][..caret_col]));
        let shift = if focused {
            self.offset(caret_x, inner.right - inner.left)
        } else {
            0
        };
        let x0 = inner.left - shift;
        let line_h = self.s(LINE_H);
        let shown = self.panel_lines();
        unsafe {
            let saved = SaveDC(dc);
            IntersectClipRect(
                dc,
                inner.left - 1,
                text_box.top + 1,
                inner.right + 1,
                text_box.bottom - 1,
            );
            for (i, l) in lines.iter().enumerate().skip(self.panel_scroll).take(shown) {
                let y = text_box.top + self.s(6) + (i - self.panel_scroll) as i32 * line_h;
                let text = vis(l);
                let line_rect = RECT {
                    left: x0,
                    top: y,
                    right: x0 + text_width(dc, self.fonts.body, &text) + self.s(4),
                    bottom: y + line_h,
                };
                let color = if focused && field.all && !field.text.is_empty() {
                    fill(dc, line_rect, t.accent);
                    t.accent_text
                } else {
                    t.text
                };
                draw_text(dc, self.fonts.body, color, &text, line_rect, DT_LEFT | DT_VCENTER);
                if focused && i == caret_line && (!field.all || field.text.is_empty()) {
                    let x = x0 + caret_x;
                    fill(
                        dc,
                        RECT {
                            left: x,
                            top: y + self.s(1),
                            right: x + self.s(1).max(1),
                            bottom: y + line_h - self.s(1),
                        },
                        t.text,
                    );
                }
            }
            let _ = RestoreDC(dc, saved);
        }
    }

    fn paint_footer(&self, dc: HDC, rc: RECT) {
        let t = theme();
        let (add, cancel, save, message) = self.footer_rects();
        fill(
            dc,
            RECT {
                left: 0,
                top: rc.bottom - self.s(FOOTER),
                right: rc.right,
                bottom: rc.bottom - self.s(FOOTER) + 1,
            },
            t.line,
        );
        let chip = |r: RECT, hit: Hit| {
            round_rect(
                dc,
                r,
                self.s(6),
                if self.hover == hit { t.chip_hover } else { t.chip },
                None,
            );
        };
        chip(add, Hit::Add);
        let add_label = match self.kind {
            Kind::Rules => "Add rule",
            Kind::Snippets => "Add snippet",
        };
        draw_text(
            dc,
            self.fonts.icon,
            t.text,
            &GLYPH_ADD.to_string(),
            RECT {
                left: add.left + self.s(12),
                right: add.left + self.s(32),
                ..add
            },
            DT_CENTER | DT_VCENTER,
        );
        draw_text(
            dc,
            self.fonts.body,
            t.text,
            add_label,
            RECT {
                left: add.left + self.s(38),
                ..add
            },
            DT_LEFT | DT_VCENTER,
        );
        chip(cancel, Hit::Cancel);
        draw_text(
            dc,
            self.fonts.body,
            t.text,
            "Cancel",
            cancel,
            DT_CENTER | DT_VCENTER,
        );
        round_rect(
            dc,
            save,
            self.s(6),
            t.accent,
            (self.hover == Hit::Save).then_some(t.text),
        );
        draw_text(
            dc,
            self.fonts.body,
            t.accent_text,
            "Save",
            save,
            DT_CENTER | DT_VCENTER,
        );

        let (one, many) = self.kind.noun();
        let count = self
            .rows
            .iter()
            .filter(|r| r.cells.iter().any(|c| !c.text.is_empty()))
            .count();
        let (text, color) = match &self.message {
            Some(m) => (m.clone(), if self.errors > 0 { t.danger } else { t.subtle }),
            None if self.errors > 0 => (
                format!(
                    "{} {} to fix before saving",
                    self.errors,
                    if self.errors == 1 { one } else { many }
                ),
                t.danger,
            ),
            None if self.dirty => ("Unsaved changes".to_string(), t.subtle),
            None => (
                format!("{count} {}", if count == 1 { one } else { many }),
                t.subtle,
            ),
        };
        draw_text(
            dc,
            self.fonts.small,
            color,
            &text,
            message,
            DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
        );
    }

    // Messages ------------------------------------------------------------

    fn handle(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        let point = || POINT {
            x: (lp.0 & 0xFFFF) as i16 as i32,
            y: (lp.0 >> 16 & 0xFFFF) as i16 as i32,
        };
        match msg {
            WM_PAINT => self.paint(),
            WM_ERASEBKGND => return Some(LRESULT(1)),
            WM_SIZE => {
                self.clamp_scroll();
                self.ensure_panel_caret();
                self.refresh();
            }
            WM_GETMINMAXINFO => {
                let (w, h) = self.outer_size(MIN_WIDTH, MIN_HEIGHT);
                let info = unsafe { &mut *(lp.0 as *mut MINMAXINFO) };
                info.ptMinTrackSize = POINT { x: w, y: h };
            }
            WM_MOUSEMOVE => {
                let hit = self.hit(point());
                if hit != self.hover {
                    self.hover = hit;
                    self.refresh();
                }
            }
            WM_SETCURSOR if (lp.0 & 0xFFFF) as u32 == 1 => unsafe {
                // HTCLIENT: an I-beam over text, a hand over anything clickable.
                let cursor = match self.hover {
                    Hit::Cell(_, c) if !self.is_multiline(c) => IDC_IBEAM,
                    Hit::Panel if self.selected.is_some() => IDC_IBEAM,
                    Hit::None | Hit::Row(_) | Hit::Panel => IDC_ARROW,
                    Hit::Up(0) => IDC_ARROW,
                    Hit::Down(r) if r + 1 >= self.rows.len() => IDC_ARROW,
                    _ => IDC_HAND,
                };
                SetCursor(LoadCursorW(None, cursor).ok());
                return Some(LRESULT(1));
            },
            // On press, like a text box: the caret moves as soon as the button goes down.
            WM_LBUTTONDOWN => self.click(point()),
            WM_MOUSEWHEEL => {
                let notches = (wp.0 >> 16 & 0xFFFF) as i16 as i32 / WHEEL_DELTA as i32;
                self.wheel(notches, point());
            }
            WM_KEYDOWN | WM_SYSKEYDOWN if self.recording.is_some() => {
                self.record_down(wp.0 as u16);
                self.refresh();
            }
            WM_KEYUP | WM_SYSKEYUP if self.recording.is_some() => {
                self.record_up(wp.0 as u16);
                self.refresh();
            }
            WM_KEYUP | WM_SYSKEYUP if self.swallow_up.is_some() => {
                if self.swallow_up == Some(wp.0 as u16) {
                    self.swallow_up = None;
                }
                if msg == WM_KEYUP {
                    return None;
                }
            }
            // Swallow the characters (and the Alt menu beep) produced while recording.
            WM_CHAR | WM_SYSCHAR if self.recording.is_some() => {}
            WM_KEYDOWN => {
                self.key(wp.0 as u16);
                self.refresh();
            }
            WM_CHAR => {
                self.char(wp.0 as u16);
                self.refresh();
            }
            WM_ACTIVATE => {
                if wp.0 & 0xFFFF == 0 {
                    self.end_recording();
                } else {
                    // The prefix may have changed in the Settings window meanwhile.
                    self.validate();
                }
                self.refresh();
                return None;
            }
            WM_DPICHANGED => unsafe {
                self.dpi = (wp.0 & 0xFFFF) as u32;
                self.fonts = Fonts::new(self.dpi);
                let r = &*(lp.0 as *const RECT);
                let _ = SetWindowPos(
                    self.hwnd,
                    None,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                self.clamp_scroll();
                self.refresh();
            },
            WM_CLOSE => self.try_close(),
            _ => return None,
        }
        Some(LRESULT(0))
    }
}

/// The app of a snippet as it is stored (`Code` -> `code.exe`).
fn keys_app(app: &str) -> String {
    crate::keys::normalize_app(app)
}

impl Drop for Editor {
    fn drop(&mut self) {
        unsafe {
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.hwnd);
            for icon in self.icons {
                let _ = DestroyIcon(icon);
            }
        }
        // Recording, if any, already ended: deactivation (sent before the window goes)
        // and WM_NCDESTROY both end it.
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lp.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
    }
    let me = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Editor;
    if msg == WM_NCDESTROY {
        if let Some(e) = me.as_mut() {
            e.end_recording();
            // The Settings window owns the Editor box: let it drop it outside this callback.
            let _ = PostMessageW(
                Some(e.owner),
                WM_APP_EDITOR_CLOSED,
                WPARAM(hwnd.0 as usize),
                LPARAM(0),
            );
        }
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
    } else if let Some(e) = me.as_mut() {
        e.hwnd = hwnd;
        if let Some(r) = e.handle(msg, wp, lp) {
            return r;
        }
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multiline_fields_move_by_line() {
        let mut f = Field::new("ab\ncdef\ng");
        assert_eq!(f.line_col(), (2, 1));
        assert_eq!(f.lines().len(), 3);
        f.key(VK_UP.0, false, true, HWND::default());
        assert_eq!(f.line_col(), (1, 1));
        f.key(VK_END.0, false, true, HWND::default());
        assert_eq!(f.line_col(), (1, 4));
        f.key(VK_UP.0, false, true, HWND::default());
        assert_eq!(f.line_col(), (0, 2), "clamped to the shorter line");
        f.key(VK_HOME.0, false, true, HWND::default());
        assert_eq!(f.caret, 0);
        f.insert("x\r\ny\tz", true);
        assert_eq!(f.string(), "x\ny\tzab\ncdef\ng");
        let mut one = Field::new("");
        one.insert("first\nsecond", false);
        assert_eq!(one.string(), "first");
    }

    #[test]
    fn fields_type_and_delete() {
        let mut f = Field::new("hello world");
        f.key(VK_BACK.0, true, false, HWND::default());
        assert_eq!(f.string(), "hello ");
        assert!(f.char('é' as u16));
        assert!(!f.char(0x0D), "Enter comes as a key");
        assert!(!f.char(0xD83D));
        assert!(f.char(0xDE00));
        assert_eq!(f.string(), "hello é😀");
        f.all = true;
        assert!(f.char('x' as u16));
        assert_eq!(f.string(), "x");
        assert_eq!(vis(&['a', '\t', 'b']), "a    b");
    }

    #[test]
    fn editors_are_found_by_module_and_key() {
        assert_eq!(Kind::of("keyboard_manager", "remap"), Some(Kind::Rules));
        assert_eq!(Kind::of("text_snippets", "snippets"), Some(Kind::Snippets));
        assert_eq!(Kind::of("text_snippets", "prefix"), None);
        // Every editor button a module declares has an editor here.
        for m in crate::modules::all() {
            for spec in m.options() {
                if let crate::options::OptionKind::Button(_) = spec.kind {
                    assert!(Kind::of(m.id(), spec.key).is_some(), "{}.{}", m.id(), spec.key);
                }
            }
        }
    }
}
