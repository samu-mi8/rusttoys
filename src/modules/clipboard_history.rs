//! Clipboard History: remembers the last texts you copied and pastes any of them again.
//!
//! While enabled, a message-only window is told about every clipboard change
//! (`AddClipboardFormatListener`, no polling). Texts are kept in memory only: nothing is
//! written to disk, and switching the module off forgets them. Content that password
//! managers mark as private is skipped. The hotkey opens a list next to the text caret
//! (or the mouse): type to filter, `Enter` pastes into the window that was active.

use std::time::Instant;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HGLOBAL, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DWM_WINDOW_CORNER_PREFERENCE,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, ClientToScreen, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject,
    EndPaint, GetMonitorInfoW, InvalidateRect, MonitorFromPoint, SelectObject, SetBkMode, DT_CENTER,
    DT_END_ELLIPSIS, DT_LEFT, DT_RIGHT, DT_VCENTER, FW_NORMAL, HFONT, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    PAINTSTRUCT, SRCCOPY, TRANSPARENT,
};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, RemoveClipboardFormatListener,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SetFocus, VIRTUAL_KEY, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_NEXT, VK_PRIOR, VK_RETURN,
    VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetCursorPos, GetForegroundWindow,
    GetGUIThreadInfo, GetWindowLongPtrW, GetWindowThreadProcessId, IsWindowVisible, KillTimer, LoadCursorW,
    RegisterClassExW, SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    CS_DROPSHADOW, GUITHREADINFO, GWLP_USERDATA, HWND_MESSAGE, HWND_TOPMOST, IDC_ARROW, SWP_SHOWWINDOW,
    SW_HIDE, WINDOW_EX_STYLE, WINDOW_STYLE, WM_ACTIVATE, WM_CHAR, WM_CLIPBOARDUPDATE, WM_CLOSE,
    WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_TIMER, WNDCLASSEXW,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use super::launcher::matcher::normalize;
use super::Module;
use crate::config::Config;
use crate::ui::{apply_window_theme, draw_text, fill, font, round_rect, text_width, theme};
use crate::util::{scale, set_clipboard_text};

const LISTENER_CLASS: PCWSTR = w!("RustToysClipListener");
const POPUP_CLASS: PCWSTR = w!("RustToysClipHistory");
const RETRY_TIMER: usize = 1;
/// Texts longer than this many bytes are not remembered.
const MAX_TEXT: usize = 1 << 20;
const MAX_ROWS: usize = 8;

// Layout, in 96-DPI pixels.
const WIDTH: i32 = 480;
const SEARCH_H: i32 = 46;
const ROW_H: i32 = 48;
const PAD: i32 = 6;
const HINT_H: i32 = 28;

const GLYPH_SEARCH: char = '\u{E721}';

#[derive(Default)]
pub struct ClipboardHistory {
    state: Option<Box<State>>,
}

impl Module for ClipboardHistory {
    fn id(&self) -> &'static str {
        "clipboard_history"
    }
    fn name(&self) -> &'static str {
        "Clipboard History"
    }
    fn description(&self) -> &'static str {
        "Remembers the last texts you copied (in memory only) and pastes them again"
    }
    fn glyph(&self) -> char {
        '\u{E81C}' // History
    }
    fn default_hotkey(&self) -> Option<&'static str> {
        Some("Win+Alt+V")
    }
    fn default_options(&self, cfg: &mut Config) {
        cfg.set_default("clipboard_history.max_items", 30);
    }
    fn options(&self) -> &'static [crate::modules::OptionSpec] {
        use crate::modules::OptionSpec as O;
        const OPTIONS: &[O] = &[O::int(
            "max_items",
            "Texts kept",
            "How many copied texts are remembered",
            1,
            500,
            5,
        )];
        OPTIONS
    }
    fn enable(&mut self, cfg: &Config) {
        let max_items = cfg.usize("clipboard_history.max_items", 30).clamp(1, 500);
        self.state = State::new(max_items);
    }
    fn disable(&mut self) {
        self.state = None; // Drop removes the listener and destroys the windows
    }
    fn activate(&mut self) {
        if let Some(s) = &mut self.state {
            s.toggle();
        }
    }
    fn in_tray(&self) -> bool {
        true
    }
}

// ---------------------------------------------------------------------------
// History

struct Entry {
    text: String,
    /// Normalized copy for filtering.
    key: String,
    preview: String,
    lines: usize,
    chars: usize,
    copied: Instant,
}

impl Entry {
    fn new(text: String) -> Self {
        Self {
            key: normalize(&text),
            preview: preview(&text),
            lines: text.lines().count().max(1),
            chars: text.chars().count(),
            copied: Instant::now(),
            text,
        }
    }
}

/// One line for the list: whitespace runs collapsed, line breaks shown as `↵`.
fn preview(text: &str) -> String {
    let mut out = String::new();
    let mut space = false;
    for c in text.trim().chars().take(400) {
        if c == '\n' {
            out.truncate(out.trim_end().len());
            out.push_str(" ↵ ");
            space = true;
        } else if c.is_whitespace() {
            if !space {
                out.push(' ');
            }
            space = true;
        } else {
            out.push(c);
            space = false;
        }
    }
    out
}

/// Adds `text` at the front; a text already in the list moves to the front instead.
fn push(entries: &mut Vec<Entry>, text: String, max: usize) {
    if text.trim().is_empty() || text.len() > MAX_TEXT {
        return;
    }
    match entries.iter().position(|e| e.text == text) {
        Some(i) => {
            let mut e = entries.remove(i);
            e.copied = Instant::now();
            entries.insert(0, e);
        }
        None => {
            entries.insert(0, Entry::new(text));
            entries.truncate(max);
        }
    }
}

fn age(secs: u64) -> String {
    match secs {
        0..=59 => "just now".into(),
        60..=3599 => format!("{} min ago", secs / 60),
        3600..=86_399 => format!("{} h ago", secs / 3600),
        _ => format!("{} d ago", secs / 86_400),
    }
}

fn subtitle(e: &Entry) -> String {
    let lines = if e.lines == 1 {
        "1 line".to_string()
    } else {
        format!("{} lines", e.lines)
    };
    format!(
        "{lines}  ·  {} characters  ·  {}",
        e.chars,
        age(e.copied.elapsed().as_secs())
    )
}

enum Read {
    Text(String),
    /// Nothing to remember: no text, or content marked as private.
    Skip,
    /// Another program still has the clipboard open.
    Busy,
}

/// Reads the clipboard text unless the source asked clipboard tools to ignore it
/// (password managers, Windows' own "don't keep in history" flag).
fn read_clipboard(owner: HWND) -> Read {
    unsafe {
        if IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32).is_err() {
            return Read::Skip;
        }
        for name in [
            w!("ExcludeClipboardContentFromMonitorProcessing"),
            w!("Clipboard Viewer Ignore"),
        ] {
            let f = RegisterClipboardFormatW(name);
            if f != 0 && IsClipboardFormatAvailable(f).is_ok() {
                return Read::Skip;
            }
        }
        if OpenClipboard(Some(owner)).is_err() {
            return Read::Busy;
        }
        let history = RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory"));
        let allowed = read_global(history).is_none_or(|bytes| bytes.get(..4) != Some(&[0, 0, 0, 0]));
        let text = if allowed {
            read_global(CF_UNICODETEXT.0 as u32).map(|bytes| {
                let units: Vec<u16> = bytes
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|&c| u16::from_le_bytes(c))
                    .take_while(|&u| u != 0)
                    .collect();
                String::from_utf16_lossy(&units)
            })
        } else {
            None
        };
        let _ = CloseClipboard();
        match text {
            Some(t) => Read::Text(t),
            None => Read::Skip,
        }
    }
}

/// Copies one clipboard format (the clipboard must be open). Bounded by `GlobalSize`,
/// so a text without its terminator cannot make us read past the block.
unsafe fn read_global(format: u32) -> Option<Vec<u8>> {
    if format == 0 || IsClipboardFormatAvailable(format).is_err() {
        return None;
    }
    let h = GetClipboardData(format).ok()?;
    let mem = HGLOBAL(h.0);
    let size = GlobalSize(mem).min(MAX_TEXT * 2 + 2);
    let p = GlobalLock(mem) as *const u8;
    if p.is_null() {
        return None;
    }
    let bytes = std::slice::from_raw_parts(p, size).to_vec();
    let _ = GlobalUnlock(mem);
    Some(bytes)
}

// ---------------------------------------------------------------------------
// Listener and popup

struct Fonts {
    query: HFONT,
    body: HFONT,
    small: HFONT,
    glyph: HFONT,
}

impl Fonts {
    fn new(dpi: u32) -> Self {
        Self {
            query: font(16, FW_NORMAL.0, w!("Segoe UI"), dpi),
            body: font(14, FW_NORMAL.0, w!("Segoe UI"), dpi),
            small: font(12, FW_NORMAL.0, w!("Segoe UI"), dpi),
            glyph: font(16, FW_NORMAL.0, w!("Segoe Fluent Icons"), dpi),
        }
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        for f in [self.query, self.body, self.small, self.glyph] {
            unsafe {
                let _ = DeleteObject(f.into());
            }
        }
    }
}

struct State {
    listener: HWND,
    /// Created the first time the list is shown.
    popup: HWND,
    max_items: usize,
    entries: Vec<Entry>,
    retries: u32,
    /// Window that was active when the list opened: the paste goes there.
    target: HWND,
    query: String,
    pending_surrogate: Option<u16>,
    /// Indices into `entries` that match the query.
    visible: Vec<usize>,
    selected: usize,
    scroll: usize,
    last_mouse: POINT,
    dpi: u32,
    fonts: Option<Fonts>,
}

fn register_class(
    name: PCWSTR,
    proc: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
    shadow: bool,
) {
    unsafe {
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: if shadow { CS_DROPSHADOW } else { Default::default() },
            lpfnWndProc: Some(proc),
            hInstance: GetModuleHandleW(None).unwrap_or_default().into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: name,
            ..Default::default()
        };
        RegisterClassExW(&wc);
    }
}

impl State {
    fn new(max_items: usize) -> Option<Box<Self>> {
        register_class(LISTENER_CLASS, listener_proc, false);
        let mut me = Box::new(Self {
            listener: HWND::default(),
            popup: HWND::default(),
            max_items,
            entries: Vec::new(),
            retries: 0,
            target: HWND::default(),
            query: String::new(),
            pending_surrogate: None,
            visible: Vec::new(),
            selected: 0,
            scroll: 0,
            last_mouse: POINT::default(),
            dpi: 96,
            fonts: None,
        });
        unsafe {
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                LISTENER_CLASS,
                w!(""),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(GetModuleHandleW(None).ok()?.into()),
                None,
            )
            .ok()?;
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, &mut *me as *mut Self as isize);
            me.listener = hwnd;
            AddClipboardFormatListener(hwnd).ok()?;
        }
        Some(me)
    }

    fn capture(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.listener), RETRY_TIMER);
        }
        match read_clipboard(self.listener) {
            Read::Text(text) => {
                self.retries = 0;
                push(&mut self.entries, text, self.max_items);
                if self.is_open() {
                    self.filter();
                }
            }
            Read::Busy if self.retries < 5 => {
                self.retries += 1;
                unsafe {
                    SetTimer(Some(self.listener), RETRY_TIMER, 40, None);
                }
            }
            Read::Busy | Read::Skip => self.retries = 0,
        }
    }

    fn is_open(&self) -> bool {
        !self.popup.is_invalid() && unsafe { IsWindowVisible(self.popup).as_bool() }
    }

    fn toggle(&mut self) {
        if self.is_open() {
            self.hide();
        } else {
            self.show();
        }
    }

    fn s(&self, v: i32) -> i32 {
        scale(v, self.dpi)
    }

    fn rows(&self) -> usize {
        self.visible.len().clamp(1, MAX_ROWS)
    }

    fn height(&self) -> i32 {
        self.s(SEARCH_H + self.rows() as i32 * ROW_H + 2 * PAD + HINT_H)
    }

    fn ensure_popup(&mut self) -> bool {
        if !self.popup.is_invalid() {
            return true;
        }
        register_class(POPUP_CLASS, popup_proc, true);
        unsafe {
            let Ok(hwnd) = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                POPUP_CLASS,
                w!("Clipboard History"),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                GetModuleHandleW(None).ok().map(Into::into),
                None,
            ) else {
                return false;
            };
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, self as *mut Self as isize);
            self.popup = hwnd;
            let corners = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &corners as *const _ as *const _,
                size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
            );
            apply_window_theme(hwnd);
        }
        true
    }

    fn show(&mut self) {
        if self.entries.is_empty() {
            crate::notify(
                "Clipboard History",
                "Still empty: copy some text and you will find it here.",
            );
            return;
        }
        if !self.ensure_popup() {
            return;
        }
        unsafe {
            self.target = GetForegroundWindow();
            let (anchor, caret_h) = caret_or_cursor(self.target);
            let mut cursor = POINT::default();
            let _ = GetCursorPos(&mut cursor);
            self.last_mouse = cursor;

            let mon = MonitorFromPoint(anchor, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let _ = GetMonitorInfoW(mon, &mut mi);
            let (mut dpi, mut _dy) = (96, 96);
            let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dpi, &mut _dy);
            if self.fonts.is_none() || dpi != self.dpi {
                self.dpi = dpi;
                self.fonts = Some(Fonts::new(dpi));
            }

            self.query.clear();
            self.pending_surrogate = None;
            self.filter();

            let (w, h) = (self.s(WIDTH), self.height());
            let work = mi.rcWork;
            let x = anchor.x.clamp(work.left, (work.right - w).max(work.left));
            // Below the caret if it fits, otherwise above it.
            let below = anchor.y + self.s(6);
            let y = if below + h <= work.bottom {
                below
            } else {
                (anchor.y - caret_h - h - self.s(6)).max(work.top)
            };
            let _ = SetWindowPos(self.popup, Some(HWND_TOPMOST), x, y, w, h, SWP_SHOWWINDOW);
            let _ = SetForegroundWindow(self.popup);
            let _ = SetFocus(Some(self.popup));
            self.repaint();
        }
    }

    fn hide(&self) {
        if !self.popup.is_invalid() {
            unsafe {
                let _ = ShowWindow(self.popup, SW_HIDE);
            }
        }
    }

    fn repaint(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.popup), None, false);
        }
    }

    /// Recomputes the visible entries for the query and resizes the popup.
    fn filter(&mut self) {
        let q = normalize(self.query.trim());
        self.visible = (0..self.entries.len())
            .filter(|&i| q.is_empty() || self.entries[i].key.contains(&q))
            .collect();
        self.selected = 0;
        self.scroll = 0;
        if self.is_open() {
            let mut r = RECT::default();
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::GetWindowRect(self.popup, &mut r);
                let _ = SetWindowPos(
                    self.popup,
                    Some(HWND_TOPMOST),
                    r.left,
                    r.top,
                    r.right - r.left,
                    self.height(),
                    SWP_SHOWWINDOW,
                );
            }
        }
        self.repaint();
    }

    fn move_selection(&mut self, delta: isize) {
        if self.visible.is_empty() {
            return;
        }
        let last = self.visible.len() as isize - 1;
        self.selected = (self.selected as isize + delta).clamp(0, last) as usize;
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + MAX_ROWS {
            self.scroll = self.selected + 1 - MAX_ROWS;
        }
        self.repaint();
    }

    fn row_at(&self, y: i32) -> Option<usize> {
        let top = self.s(SEARCH_H + PAD);
        if y < top {
            return None;
        }
        let row = ((y - top) / self.s(ROW_H)) as usize;
        let idx = self.scroll + row;
        (row < self.rows() && idx < self.visible.len()).then_some(idx)
    }

    fn paste(&mut self, idx: usize) {
        let Some(&entry) = self.visible.get(idx) else {
            return;
        };
        let text = self.entries[entry].text.clone();
        let target = self.target;
        self.hide();
        // The clipboard change comes back through WM_CLIPBOARDUPDATE and moves the
        // entry to the top of the list.
        if set_clipboard_text(self.listener, &text) {
            unsafe {
                let _ = SetForegroundWindow(target);
            }
            super::plain_paste::paste_when_released();
        }
    }

    fn delete(&mut self, idx: usize) {
        let Some(&entry) = self.visible.get(idx) else {
            return;
        };
        self.entries.remove(entry);
        if self.entries.is_empty() {
            self.hide();
            return;
        }
        let keep = idx;
        self.filter();
        self.selected = keep.min(self.visible.len().saturating_sub(1));
        self.move_selection(0);
    }

    fn type_char(&mut self, unit: u16) {
        match unit {
            0x08 => {
                self.query.pop();
            }
            0x7F => {
                // Ctrl+Backspace: delete the last word.
                let trimmed = self.query.trim_end().len();
                self.query.truncate(trimmed);
                let cut = self
                    .query
                    .char_indices()
                    .rev()
                    .find(|(_, c)| c.is_whitespace())
                    .map_or(0, |(i, c)| i + c.len_utf8());
                self.query.truncate(cut);
            }
            u if u < 0x20 => return,
            0xD800..=0xDBFF => {
                self.pending_surrogate = Some(unit);
                return;
            }
            0xDC00..=0xDFFF => match self.pending_surrogate.take() {
                Some(high) => self.query.push_str(&String::from_utf16_lossy(&[high, unit])),
                None => return,
            },
            u => {
                if let Some(c) = char::from_u32(u as u32) {
                    self.query.push(c);
                }
            }
        }
        self.filter();
    }

    fn key_down(&mut self, vk: VIRTUAL_KEY) {
        let page = MAX_ROWS as isize;
        match vk {
            VK_ESCAPE if self.query.is_empty() => self.hide(),
            VK_ESCAPE => {
                self.query.clear();
                self.filter();
            }
            VK_DOWN => self.move_selection(1),
            VK_UP => self.move_selection(-1),
            VK_NEXT => self.move_selection(page),
            VK_PRIOR => self.move_selection(-page),
            VK_HOME => self.move_selection(-(self.visible.len() as isize)),
            VK_END => self.move_selection(self.visible.len() as isize),
            VK_RETURN => self.paste(self.selected),
            VK_DELETE => self.delete(self.selected),
            _ => {}
        }
    }

    fn paint(&self) {
        let Some(fonts) = &self.fonts else { return };
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(self.popup, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(self.popup, &mut rc);
            let (w, h) = (rc.right, rc.bottom);
            let dc = CreateCompatibleDC(Some(hdc));
            let bmp = CreateCompatibleBitmap(hdc, w, h);
            let old = SelectObject(dc, bmp.into());
            let t = theme();
            fill(dc, rc, t.bg);
            SetBkMode(dc, TRANSPARENT);

            // Search line.
            let search_h = self.s(SEARCH_H);
            draw_text(
                dc,
                fonts.glyph,
                t.subtle,
                &GLYPH_SEARCH.to_string(),
                RECT {
                    left: self.s(14),
                    top: 0,
                    right: self.s(40),
                    bottom: search_h,
                },
                DT_CENTER | DT_VCENTER,
            );
            let count = format!("{} of {}", self.visible.len(), self.entries.len());
            let count_w = text_width(dc, fonts.small, &count);
            let text_left = self.s(46);
            let text_right = w - self.s(16) - count_w - self.s(12);
            draw_text(
                dc,
                fonts.small,
                t.subtle,
                &count,
                RECT {
                    left: text_right,
                    top: 0,
                    right: w - self.s(16),
                    bottom: search_h,
                },
                DT_RIGHT | DT_VCENTER,
            );
            let caret_x = if self.query.is_empty() {
                draw_text(
                    dc,
                    fonts.query,
                    t.subtle,
                    "Search clipboard history",
                    RECT {
                        left: text_left,
                        top: 0,
                        right: text_right,
                        bottom: search_h,
                    },
                    DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
                );
                text_left
            } else {
                let width = text_width(dc, fonts.query, &self.query);
                let align = if width > text_right - text_left {
                    DT_RIGHT
                } else {
                    DT_LEFT
                };
                draw_text(
                    dc,
                    fonts.query,
                    t.text,
                    &self.query,
                    RECT {
                        left: text_left,
                        top: 0,
                        right: text_right,
                        bottom: search_h,
                    },
                    align | DT_VCENTER,
                );
                (text_left + width).min(text_right)
            };
            let half = self.s(10);
            fill(
                dc,
                RECT {
                    left: caret_x + 1,
                    top: search_h / 2 - half,
                    right: caret_x + 1 + self.s(2).max(1),
                    bottom: search_h / 2 + half,
                },
                t.accent,
            );
            fill(
                dc,
                RECT {
                    left: 0,
                    top: search_h - 1,
                    right: w,
                    bottom: search_h,
                },
                t.line,
            );

            // Entries.
            let row_h = self.s(ROW_H);
            let list_top = search_h + self.s(PAD);
            if self.visible.is_empty() {
                draw_text(
                    dc,
                    fonts.body,
                    t.subtle,
                    "No copied text matches this search",
                    RECT {
                        left: self.s(PAD + 12),
                        top: list_top,
                        right: w - self.s(PAD + 12),
                        bottom: list_top + row_h,
                    },
                    DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
                );
            }
            let end = (self.scroll + MAX_ROWS).min(self.visible.len());
            for (slot, idx) in (self.scroll..end).enumerate() {
                let e = &self.entries[self.visible[idx]];
                let top = list_top + slot as i32 * row_h;
                let row = RECT {
                    left: self.s(PAD),
                    top,
                    right: w - self.s(PAD),
                    bottom: top + row_h,
                };
                if idx == self.selected {
                    round_rect(dc, row, self.s(6), t.selected, None);
                    let mid = top + row_h / 2;
                    round_rect(
                        dc,
                        RECT {
                            left: row.left,
                            top: mid - self.s(9),
                            right: row.left + self.s(3),
                            bottom: mid + self.s(9),
                        },
                        self.s(1),
                        t.accent,
                        None,
                    );
                }
                let left = row.left + self.s(14);
                let right = row.right - self.s(12);
                draw_text(
                    dc,
                    fonts.body,
                    t.text,
                    &e.preview,
                    RECT {
                        left,
                        top: top + self.s(5),
                        right,
                        bottom: top + self.s(27),
                    },
                    DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
                );
                draw_text(
                    dc,
                    fonts.small,
                    t.subtle,
                    &subtitle(e),
                    RECT {
                        left,
                        top: top + self.s(26),
                        right,
                        bottom: top + self.s(44),
                    },
                    DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
                );
            }

            // Hints.
            let hint_top = h - self.s(HINT_H);
            fill(
                dc,
                RECT {
                    left: 0,
                    top: hint_top,
                    right: w,
                    bottom: hint_top + 1,
                },
                t.line,
            );
            draw_text(
                dc,
                fonts.small,
                t.subtle,
                "Enter pastes  ·  Del forgets  ·  Esc closes",
                RECT {
                    left: self.s(16),
                    top: hint_top,
                    right: w - self.s(16),
                    bottom: h,
                },
                DT_LEFT | DT_VCENTER,
            );

            let _ = BitBlt(hdc, 0, 0, w, h, Some(dc), 0, 0, SRCCOPY);
            SelectObject(dc, old);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(dc);
            let _ = EndPaint(self.popup, &ps);
        }
    }

    fn handle_popup(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_PAINT => self.paint(),
            WM_ERASEBKGND => return Some(LRESULT(1)),
            WM_ACTIVATE if wp.0 & 0xFFFF == 0 => self.hide(),
            WM_CLOSE => self.hide(),
            WM_KEYDOWN => self.key_down(VIRTUAL_KEY(wp.0 as u16)),
            WM_CHAR => self.type_char(wp.0 as u16),
            WM_MOUSEMOVE => {
                // Only a real move (not the one Windows sends when the popup appears under
                // a still cursor) takes over the keyboard selection.
                let mut screen = POINT::default();
                unsafe {
                    let _ = GetCursorPos(&mut screen);
                }
                if screen != self.last_mouse {
                    self.last_mouse = screen;
                    let y = (lp.0 >> 16 & 0xFFFF) as i16 as i32;
                    if let Some(i) = self.row_at(y).filter(|&i| i != self.selected) {
                        self.selected = i;
                        self.repaint();
                    }
                }
            }
            WM_LBUTTONUP => {
                if let Some(i) = self.row_at((lp.0 >> 16 & 0xFFFF) as i16 as i32) {
                    self.paste(i);
                }
            }
            WM_MOUSEWHEEL => {
                let delta = (wp.0 >> 16 & 0xFFFF) as i16 as isize;
                self.move_selection(-delta / 120 * 3);
            }
            _ => return None,
        }
        Some(LRESULT(0))
    }
}

impl Drop for State {
    fn drop(&mut self) {
        unsafe {
            let _ = RemoveClipboardFormatListener(self.listener);
            for hwnd in [self.listener, self.popup] {
                if !hwnd.is_invalid() {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    let _ = DestroyWindow(hwnd);
                }
            }
        }
    }
}

/// Bottom-left corner of the text caret of `target` (screen coordinates) and its height,
/// or the mouse position for apps without a Win32 caret (browsers, most modern apps).
pub(crate) fn caret_or_cursor(target: HWND) -> (POINT, i32) {
    unsafe {
        let thread = GetWindowThreadProcessId(target, None);
        let mut info = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        if thread != 0 && GetGUIThreadInfo(thread, &mut info).is_ok() && !info.hwndCaret.is_invalid() {
            let r = info.rcCaret;
            let mut pt = POINT {
                x: r.left,
                y: r.bottom,
            };
            if ClientToScreen(info.hwndCaret, &mut pt).as_bool() && (r.bottom - r.top) > 0 {
                return (pt, r.bottom - r.top);
            }
        }
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        (pt, 0)
    }
}

unsafe extern "system" fn listener_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut State;
    if let Some(s) = state.as_mut() {
        match msg {
            WM_CLIPBOARDUPDATE => {
                s.capture();
                return LRESULT(0);
            }
            WM_TIMER if wp.0 == RETRY_TIMER => {
                s.capture();
                return LRESULT(0);
            }
            _ => {}
        }
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

unsafe extern "system" fn popup_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut State;
    if let Some(s) = state.as_mut() {
        if let Some(r) = s.handle_popup(msg, wp, lp) {
            return r;
        }
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_is_one_tidy_line() {
        assert_eq!(preview("  hello\n\tbig   world \n"), "hello ↵ big world");
        assert_eq!(preview("a\r\nb"), "a ↵ b");
    }

    #[test]
    fn push_dedupes_and_limits() {
        let mut v = Vec::new();
        for t in ["one", "two", "three"] {
            push(&mut v, t.into(), 2);
        }
        assert_eq!(
            v.iter().map(|e| e.text.as_str()).collect::<Vec<_>>(),
            ["three", "two"]
        );
        push(&mut v, "two".into(), 2);
        assert_eq!(v[0].text, "two");
        assert_eq!(v.len(), 2);
        push(&mut v, "   \n".into(), 2);
        assert_eq!(v.len(), 2, "blank text is not remembered");
    }

    #[test]
    fn ages_read_naturally() {
        assert_eq!(age(5), "just now");
        assert_eq!(age(125), "2 min ago");
        assert_eq!(age(7200), "2 h ago");
        assert_eq!(age(200_000), "2 d ago");
    }
}
