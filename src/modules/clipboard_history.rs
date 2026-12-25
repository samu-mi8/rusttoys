//! Clipboard History: remembers the last texts and images you copied and pastes any of
//! them again.
//!
//! While enabled, a message-only window is told about every clipboard change
//! (`AddClipboardFormatListener`, no polling). Entries live in memory; only when
//! `persist = true` are pinned texts (and, with `persist_recent`, the recent ones) also
//! written to a DPAPI-encrypted file (see `store`). Content that password managers mark
//! as private, or that comes from an excluded program, is skipped. The hotkey opens a list
//! next to the text caret (or the mouse): type to filter, `Enter` pastes into the window
//! that was active, `Ctrl+P` pins.

mod dib;
mod owner;
mod store;

use std::cell::RefCell;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DWM_WINDOW_CORNER_PREFERENCE,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, ClientToScreen, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject,
    EndPaint, GetMonitorInfoW, InvalidateRect, MonitorFromPoint, SelectObject, SetBkMode, SetBrushOrgEx,
    SetStretchBltMode, StretchDIBits, BITMAPINFO, DIB_RGB_COLORS, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT,
    DT_RIGHT, DT_VCENTER, FW_NORMAL, HALFTONE, HBITMAP, HDC, HFONT, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    PAINTSTRUCT, SRCCOPY, TRANSPARENT,
};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, RemoveClipboardFormatListener,
    SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::{CF_BITMAP, CF_DIB, CF_DIBV5, CF_UNICODETEXT};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, SetFocus, VIRTUAL_KEY, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_NEXT,
    VK_PRIOR, VK_RETURN, VK_UP,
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
/// One-shot timer that writes the encrypted file a moment after the last change.
const SAVE_TIMER: usize = 2;
const SAVE_DELAY_MS: u32 = 1500;
/// Texts longer than this many bytes are not remembered.
const MAX_TEXT: usize = 1 << 20;
/// Images larger than this (as a packed DIB) are not remembered.
const MAX_IMAGE: usize = 32 << 20;
const MAX_ROWS: usize = 8;

// Layout, in 96-DPI pixels.
const WIDTH: i32 = 480;
const SEARCH_H: i32 = 46;
const ROW_H: i32 = 48;
const PAD: i32 = 6;
const HINT_H: i32 = 28;

const PIN_W: i32 = 30;
const VK_P: VIRTUAL_KEY = VIRTUAL_KEY(b'P' as u16);
const THUMB_W: i32 = 64;
const THUMB_H: i32 = 38;

const GLYPH_SEARCH: char = '\u{E721}';
const GLYPH_PIN: char = '\u{E718}';
const GLYPH_PINNED: char = '\u{E840}';

/// Problems with the saved file are reported once per run, not on every enable.
static STORE_WARNED: AtomicBool = AtomicBool::new(false);

fn warn_store_once(text: &str) {
    if !STORE_WARNED.swap(true, Ordering::Relaxed) {
        crate::notify("Clipboard History", text);
    }
}

struct Settings {
    max_items: usize,
    max_images: usize,
    exclude: Vec<String>,
    persist: bool,
    persist_recent: bool,
}

impl Settings {
    fn read(cfg: &Config) -> Self {
        Self {
            max_items: cfg.usize("clipboard_history.max_items", 30).clamp(1, 500),
            max_images: cfg.usize("clipboard_history.max_images", 5).min(50),
            exclude: owner::parse_list(&cfg.str("clipboard_history.exclude", owner::DEFAULT_EXCLUDE)),
            persist: cfg.bool("clipboard_history.persist", false),
            persist_recent: cfg.bool("clipboard_history.persist_recent", false),
        }
    }
}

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
        "Remembers the texts and images you copied, with pins, and pastes them again"
    }
    fn glyph(&self) -> char {
        '\u{E81C}' // History
    }
    fn default_hotkey(&self) -> Option<&'static str> {
        Some("Win+Alt+V")
    }
    fn default_options(&self, cfg: &mut Config) {
        cfg.set_default("clipboard_history.max_items", 30);
        cfg.set_default("clipboard_history.max_images", 5);
        cfg.set_default("clipboard_history.exclude", owner::DEFAULT_EXCLUDE);
        cfg.set_default("clipboard_history.persist", false);
        cfg.set_default("clipboard_history.persist_recent", false);
    }
    fn options(&self) -> &'static [crate::modules::OptionSpec] {
        use crate::modules::OptionSpec as O;
        const OPTIONS: &[O] = &[
            O::int(
                "max_items",
                "Texts kept",
                "How many copied texts are remembered (pinned ones do not count)",
                1,
                500,
                5,
            ),
            O::int(
                "max_images",
                "Images kept",
                "How many copied images are remembered, in memory only; 0 ignores images",
                0,
                50,
                1,
            ),
            O::text(
                "exclude",
                "Excluded programs",
                "Copies from these programs are not remembered (names separated by ;)",
            ),
            O::bool(
                "persist",
                "Keep pinned texts after restarting",
                "Saved encrypted with your Windows account (DPAPI); off deletes the file",
            ),
            O::bool(
                "persist_recent",
                "Also keep recent texts",
                "With the option above, the unpinned texts are saved too",
            ),
        ];
        OPTIONS
    }
    fn enable(&mut self, cfg: &Config) {
        let settings = Settings::read(cfg);
        if !settings.persist {
            // Persistence switched off (or never on): nothing may stay on disk.
            store::remove(&store::path());
        }
        self.state = State::new(settings);
    }
    /// Updates the running module in place, so the history in memory survives.
    fn reconfigure(&mut self, cfg: &Config) {
        match &mut self.state {
            Some(state) => state.reconfigure(Settings::read(cfg)),
            None => self.enable(cfg),
        }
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

/// A scaled copy of an image for its row, made at paint time and kept until the size
/// (DPI) changes or the entry goes.
struct Thumb {
    w: i32,
    h: i32,
    max: (i32, i32),
    bmp: HBITMAP,
}

impl Drop for Thumb {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteObject(self.bmp.into());
        }
    }
}

struct Image {
    /// Packed DIB, exactly as read (`CF_DIBV5` layout when `v5`).
    data: Vec<u8>,
    v5: bool,
    width: i32,
    height: i32,
    hash: u64,
    thumb: RefCell<Option<Thumb>>,
}

enum Content {
    Text(String),
    Image(Image),
}

struct Entry {
    content: Content,
    /// Normalized copy for filtering.
    key: String,
    preview: String,
    /// Subtitle without the age.
    detail: String,
    copied: SystemTime,
    pinned: bool,
}

impl Entry {
    /// `None` for blank or oversized texts.
    fn text(text: String) -> Option<Self> {
        if text.trim().is_empty() || text.len() > MAX_TEXT {
            return None;
        }
        let lines = text.lines().count().max(1);
        let lines = if lines == 1 {
            "1 line".to_string()
        } else {
            format!("{lines} lines")
        };
        Some(Self {
            key: normalize(&text),
            preview: preview(&text),
            detail: format!("{lines}  ·  {} characters", text.chars().count()),
            copied: SystemTime::now(),
            pinned: false,
            content: Content::Text(text),
        })
    }

    /// `None` unless `data` is a DIB we can show and paste back.
    fn image(data: Vec<u8>, v5: bool) -> Option<Self> {
        if data.len() > MAX_IMAGE {
            return None;
        }
        let info = dib::parse(&data)?;
        let mut h = std::collections::hash_map::DefaultHasher::new();
        data.hash(&mut h);
        let (w, ht) = (info.width, info.height);
        Some(Self {
            key: normalize(&format!("image {w}x{ht}")),
            preview: format!("Image  {w} × {ht}"),
            detail: size_text(data.len()),
            copied: SystemTime::now(),
            pinned: false,
            content: Content::Image(Image {
                hash: h.finish(),
                data,
                v5,
                width: w,
                height: ht,
                thumb: RefCell::new(None),
            }),
        })
    }

    fn same(&self, other: &Content) -> bool {
        match (&self.content, other) {
            (Content::Text(a), Content::Text(b)) => a == b,
            (Content::Image(a), Content::Image(b)) => a.hash == b.hash && a.data.len() == b.data.len(),
            _ => false,
        }
    }

    fn is_text(&self) -> bool {
        matches!(self.content, Content::Text(_))
    }
}

fn size_text(bytes: usize) -> String {
    match bytes {
        0..=1023 => format!("{bytes} bytes"),
        1024..=1_048_575 => format!("{} KB", bytes / 1024),
        _ => format!("{:.1} MB", bytes as f64 / 1_048_576.0),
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

/// The entries, most recent first. Pinned entries keep their place in this order but are
/// shown first and never evicted.
struct History {
    entries: Vec<Entry>,
    max_items: usize,
    max_images: usize,
}

impl History {
    fn new(max_items: usize, max_images: usize) -> Self {
        Self {
            entries: Vec::new(),
            max_items,
            max_images,
        }
    }

    /// Adds `entry` at the front; content already in the list moves to the front instead
    /// (keeping its pin).
    fn push(&mut self, entry: Entry) {
        match self.entries.iter().position(|e| e.same(&entry.content)) {
            Some(i) => {
                let mut e = self.entries.remove(i);
                e.copied = SystemTime::now();
                self.entries.insert(0, e);
            }
            None => {
                self.entries.insert(0, entry);
                self.trim();
            }
        }
    }

    /// Keeps the newest `max_items` unpinned texts and `max_images` unpinned images.
    fn trim(&mut self) {
        let (mut texts, mut images) = (0, 0);
        let (max_items, max_images) = (self.max_items, self.max_images);
        self.entries.retain(|e| {
            if e.pinned {
                return true;
            }
            if e.is_text() {
                texts += 1;
                texts <= max_items
            } else {
                images += 1;
                images <= max_images
            }
        });
    }

    /// Indices of the entries matching `q` (normalized): pinned ones first, then the
    /// others, each group most recent first. Also returns how many are pinned.
    fn order(&self, q: &str) -> (Vec<usize>, usize) {
        let matches = |i: &usize| q.is_empty() || self.entries[*i].key.contains(q);
        let pinned: Vec<usize> = (0..self.entries.len())
            .filter(|&i| self.entries[i].pinned)
            .filter(matches)
            .collect();
        let n = pinned.len();
        let rest = (0..self.entries.len())
            .filter(|&i| !self.entries[i].pinned)
            .filter(matches);
        (pinned.into_iter().chain(rest).collect(), n)
    }

    /// Removes every unpinned entry; returns whether any text went.
    fn forget_unpinned(&mut self) -> bool {
        let texts = self.entries.iter().any(|e| !e.pinned && e.is_text());
        self.entries.retain(|e| e.pinned);
        texts
    }

    /// The texts to write to disk: pinned ones, plus the others with `recent`.
    fn snapshot(&self, recent: bool) -> Vec<store::Saved> {
        self.entries
            .iter()
            .filter(|e| e.pinned || recent)
            .filter_map(|e| match &e.content {
                Content::Text(t) => Some(store::Saved {
                    text: t.clone(),
                    pinned: e.pinned,
                    copied: e.copied.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()),
                }),
                Content::Image(_) => None,
            })
            .collect()
    }

    /// Adds saved texts after the current entries (only at start-up, when the list is
    /// still empty). With `recent` false the unpinned ones are dropped; returns whether
    /// anything was dropped, so the file can be rewritten without them.
    fn restore(&mut self, saved: Vec<store::Saved>, recent: bool) -> bool {
        let mut dropped = false;
        for s in saved {
            if !s.pinned && !recent {
                dropped = true;
                continue;
            }
            if self
                .entries
                .iter()
                .any(|e| e.same(&Content::Text(s.text.clone())))
            {
                continue;
            }
            if let Some(mut e) = Entry::text(s.text) {
                e.pinned = s.pinned;
                e.copied = UNIX_EPOCH + Duration::from_secs(s.copied);
                self.entries.push(e);
            }
        }
        let before = self.entries.len();
        self.trim();
        dropped || self.entries.len() != before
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
    let secs = e.copied.elapsed().map_or(0, |d| d.as_secs());
    format!("{}  ·  {}", e.detail, age(secs))
}

enum Read {
    Text(String),
    /// A packed DIB, and whether it is in `CF_DIBV5` layout.
    Image(Vec<u8>, bool),
    /// Nothing to remember: no text or image, content marked as private, or copied from
    /// an excluded program.
    Skip,
    /// Another program still has the clipboard open.
    Busy,
}

/// Reads the clipboard text (or, without text, image) unless the source asked clipboard
/// tools to ignore it (password managers, Windows' own "don't keep in history" flag) or
/// is one of the `exclude`d programs. `images` false ignores images.
fn read_clipboard(owner: HWND, exclude: &[String], images: bool) -> Read {
    unsafe {
        let text_available = IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32).is_ok();
        let image_available = images
            && (IsClipboardFormatAvailable(CF_DIB.0 as u32).is_ok()
                || IsClipboardFormatAvailable(CF_DIBV5.0 as u32).is_ok());
        if !text_available && !image_available {
            return Read::Skip;
        }
        if !exclude.is_empty() && owner::clipboard_source().is_some_and(|p| owner::is_excluded(&p, exclude)) {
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
        let allowed = read_global(history, 4).is_none_or(|bytes| bytes.get(..4) != Some(&[0, 0, 0, 0]));
        let read = if !allowed {
            Read::Skip
        } else if text_available {
            read_global(CF_UNICODETEXT.0 as u32, MAX_TEXT * 2 + 2).map_or(Read::Skip, |bytes| {
                let units: Vec<u16> = bytes
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|&c| u16::from_le_bytes(c))
                    .take_while(|&u| u != 0)
                    .collect();
                Read::Text(String::from_utf16_lossy(&units))
            })
        } else {
            read_image()
        };
        let _ = CloseClipboard();
        read
    }
}

/// The clipboard image (the clipboard must be open), in the layout its owner used:
/// `CF_DIBV5` if that was placed before `CF_DIB`/`CF_BITMAP`, else `CF_DIB`. Images over
/// `MAX_IMAGE` are skipped rather than cut.
unsafe fn read_image() -> Read {
    let mut format = 0;
    let mut v5 = false;
    for _ in 0..1000 {
        format = EnumClipboardFormats(format);
        if format == 0 {
            break;
        }
        if format == CF_DIBV5.0 as u32 {
            v5 = true;
            break;
        }
        if format == CF_DIB.0 as u32 || format == CF_BITMAP.0 as u32 {
            break;
        }
    }
    let format = if v5 { CF_DIBV5 } else { CF_DIB }.0 as u32;
    let Ok(h) = GetClipboardData(format) else {
        return Read::Skip;
    };
    let size = GlobalSize(HGLOBAL(h.0));
    if size == 0 || size > MAX_IMAGE {
        return Read::Skip;
    }
    match read_global(format, MAX_IMAGE) {
        Some(bytes) => Read::Image(bytes, v5),
        None => Read::Skip,
    }
}

/// Copies one clipboard format (the clipboard must be open), at most `cap` bytes.
/// Bounded by `GlobalSize`, so a text without its terminator cannot make us read past
/// the block.
unsafe fn read_global(format: u32, cap: usize) -> Option<Vec<u8>> {
    if format == 0 || IsClipboardFormatAvailable(format).is_err() {
        return None;
    }
    let h = GetClipboardData(format).ok()?;
    let mem = HGLOBAL(h.0);
    let size = GlobalSize(mem).min(cap);
    let p = GlobalLock(mem) as *const u8;
    if p.is_null() {
        return None;
    }
    let bytes = std::slice::from_raw_parts(p, size).to_vec();
    let _ = GlobalUnlock(mem);
    Some(bytes)
}

/// Puts an image back on the clipboard: as `CF_DIB`, and also as the original
/// `CF_DIBV5` when it was copied that way (keeps transparency for apps that read it).
fn set_clipboard_image(owner: HWND, img: &Image) -> bool {
    let classic = if img.v5 {
        match dib::to_classic(&img.data) {
            Some(c) => c,
            None => return false,
        }
    } else {
        img.data.clone()
    };
    unsafe {
        if OpenClipboard(Some(owner)).is_err() {
            return false;
        }
        let mut ok = EmptyClipboard().is_ok();
        if ok && img.v5 {
            ok = put_global(CF_DIBV5.0 as u32, &img.data);
        }
        if ok {
            ok = put_global(CF_DIB.0 as u32, &classic);
        }
        let _ = CloseClipboard();
        ok
    }
}

/// `SetClipboardData` with a copy of `bytes` (the clipboard must be open and emptied).
unsafe fn put_global(format: u32, bytes: &[u8]) -> bool {
    let Ok(mem) = GlobalAlloc(GMEM_MOVEABLE, bytes.len()) else {
        return false;
    };
    let dst = GlobalLock(mem) as *mut u8;
    if dst.is_null() {
        let _ = GlobalFree(Some(mem));
        return false;
    }
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
    let _ = GlobalUnlock(mem);
    // On success the clipboard owns `mem`; on failure it is still ours.
    if SetClipboardData(format, Some(HANDLE(mem.0))).is_err() {
        let _ = GlobalFree(Some(mem));
        return false;
    }
    true
}

// ---------------------------------------------------------------------------
// Listener and popup

struct Fonts {
    query: HFONT,
    body: HFONT,
    small: HFONT,
    glyph: HFONT,
    icon: HFONT,
}

impl Fonts {
    fn new(dpi: u32) -> Self {
        Self {
            query: font(16, FW_NORMAL.0, w!("Segoe UI"), dpi),
            body: font(14, FW_NORMAL.0, w!("Segoe UI"), dpi),
            small: font(12, FW_NORMAL.0, w!("Segoe UI"), dpi),
            glyph: font(16, FW_NORMAL.0, w!("Segoe Fluent Icons"), dpi),
            icon: font(14, FW_NORMAL.0, w!("Segoe Fluent Icons"), dpi),
        }
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        for f in [self.query, self.body, self.small, self.glyph, self.icon] {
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
    history: History,
    exclude: Vec<String>,
    /// Where pinned (and with `persist_recent`, recent) texts are saved; `None` when
    /// persistence is off.
    store: Option<PathBuf>,
    persist_recent: bool,
    /// Something to save is waiting for `SAVE_TIMER`.
    dirty: bool,
    /// Entry (index into `history.entries`) whose `Del` is waiting for confirmation.
    confirm: Option<usize>,
    retries: u32,
    /// Window that was active when the list opened: the paste goes there.
    target: HWND,
    query: String,
    pending_surrogate: Option<u16>,
    /// Indices into `history.entries` that match the query, pinned ones first.
    visible: Vec<usize>,
    /// How many of `visible` are pinned.
    pinned_visible: usize,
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
    fn new(settings: Settings) -> Option<Box<Self>> {
        register_class(LISTENER_CLASS, listener_proc, false);
        let mut me = Box::new(Self {
            listener: HWND::default(),
            popup: HWND::default(),
            history: History::new(settings.max_items, settings.max_images),
            exclude: settings.exclude,
            store: settings.persist.then(store::path),
            persist_recent: settings.persist_recent,
            dirty: false,
            confirm: None,
            retries: 0,
            target: HWND::default(),
            query: String::new(),
            pending_surrogate: None,
            visible: Vec::new(),
            pinned_visible: 0,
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
        me.load();
        Some(me)
    }

    /// Reads the saved texts (persistence on). A file that cannot be decrypted or parsed
    /// is ignored (and replaced at the next save), with one notification.
    fn load(&mut self) {
        let Some(path) = self.store.clone() else {
            return;
        };
        match store::load(&path, MAX_TEXT) {
            store::Loaded::Missing => {}
            store::Loaded::Corrupt => warn_store_once(
                "The saved clipboard history could not be read (damaged, or from another \
                 Windows account) and was ignored.",
            ),
            store::Loaded::Items(items) => {
                if self.history.restore(items, self.persist_recent) {
                    self.changed(true);
                }
            }
        }
    }

    /// Something in the history changed; `on_disk` says whether it affects what the file
    /// holds. Saving waits for a quiet moment (one-shot timer), never polls.
    fn changed(&mut self, on_disk: bool) {
        if self.store.is_none() || !on_disk {
            return;
        }
        self.dirty = true;
        unsafe {
            SetTimer(Some(self.listener), SAVE_TIMER, SAVE_DELAY_MS, None);
        }
    }

    /// Whether `e` is (or, being pinned, would be) written to the file.
    fn on_disk(&self, e: &Entry) -> bool {
        self.store.is_some() && e.is_text() && (e.pinned || self.persist_recent)
    }

    fn save(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.listener), SAVE_TIMER);
        }
        if !self.dirty {
            return;
        }
        self.dirty = false;
        let Some(path) = &self.store else { return };
        let items = self.history.snapshot(self.persist_recent);
        if store::save(path, &items).is_err() {
            warn_store_once("The clipboard history could not be saved to disk.");
        }
    }

    /// Applies changed options without losing the entries in memory: limits trim the
    /// list, exclusions apply from the next copy, and switching persistence on writes the
    /// file soon while switching it off deletes it.
    fn reconfigure(&mut self, settings: Settings) {
        self.history.max_items = settings.max_items;
        self.history.max_images = settings.max_images;
        self.history.trim();
        self.exclude = settings.exclude;
        self.persist_recent = settings.persist_recent;
        if settings.persist {
            if self.store.is_none() {
                self.store = Some(store::path());
            }
            // Limits or `persist_recent` may change what the file holds.
            self.changed(true);
        } else {
            unsafe {
                let _ = KillTimer(Some(self.listener), SAVE_TIMER);
            }
            self.dirty = false;
            self.store = None;
            store::remove(&store::path());
        }
        if self.is_open() {
            // Indices into the list may have changed.
            self.filter();
        } else {
            self.confirm = None;
            self.visible.clear();
        }
    }

    fn add(&mut self, entry: Option<Entry>) {
        let Some(entry) = entry else { return };
        self.history.push(entry);
        self.changed(self.on_disk(&self.history.entries[0]));
        if self.is_open() {
            self.filter();
        }
    }

    fn capture(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.listener), RETRY_TIMER);
        }
        match read_clipboard(self.listener, &self.exclude, self.history.max_images > 0) {
            Read::Text(text) => {
                self.retries = 0;
                self.add(Entry::text(text));
            }
            Read::Image(data, v5) => {
                self.retries = 0;
                self.add(Entry::image(data, v5));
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
        if self.history.entries.is_empty() {
            crate::notify(
                "Clipboard History",
                "Still empty: copy some text or an image and you will find it here.",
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

    fn hide(&mut self) {
        self.confirm = None;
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
        (self.visible, self.pinned_visible) = self.history.order(&q);
        self.confirm = None;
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

    /// Whether client x `x` is on the pin button of a row.
    fn on_pin(&self, x: i32) -> bool {
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(self.popup, &mut rc);
        }
        x >= rc.right - self.s(PAD + 6 + PIN_W)
    }

    fn paste(&mut self, idx: usize) {
        let Some(&entry) = self.visible.get(idx) else {
            return;
        };
        let target = self.target;
        self.hide();
        // The clipboard change comes back through WM_CLIPBOARDUPDATE and moves the
        // entry to the top of the list.
        let ok = match &self.history.entries[entry].content {
            Content::Text(text) => set_clipboard_text(self.listener, text),
            Content::Image(img) => set_clipboard_image(self.listener, img),
        };
        if ok {
            unsafe {
                let _ = SetForegroundWindow(target);
            }
            super::plain_paste::paste_when_released();
        }
    }

    /// Puts the selection back on entry `entry` (an index into `history.entries`) after
    /// the list was rebuilt, or near visible row `fallback` if it is gone.
    fn reselect(&mut self, entry: Option<usize>, fallback: usize) {
        self.selected = entry
            .and_then(|e| self.visible.iter().position(|&v| v == e))
            .unwrap_or(fallback)
            .min(self.visible.len().saturating_sub(1));
        self.move_selection(0);
    }

    fn toggle_pin(&mut self, idx: usize) {
        let Some(&entry) = self.visible.get(idx) else {
            return;
        };
        let e = &mut self.history.entries[entry];
        e.pinned = !e.pinned;
        let on_disk = e.is_text() && self.store.is_some();
        self.changed(on_disk);
        self.filter();
        self.reselect(Some(entry), idx);
    }

    /// `Del`: forgets the entry. A pinned one needs a second `Del` to confirm.
    fn delete(&mut self, idx: usize) {
        let Some(&entry) = self.visible.get(idx) else {
            return;
        };
        if self.history.entries[entry].pinned && self.confirm != Some(entry) {
            self.confirm = Some(entry);
            self.repaint();
            return;
        }
        let removed = self.history.entries.remove(entry);
        self.changed(self.on_disk(&removed));
        if self.history.entries.is_empty() {
            self.hide();
            return;
        }
        self.filter();
        self.reselect(None, idx);
    }

    /// `Ctrl+Del`: forgets every entry that is not pinned.
    fn forget_unpinned(&mut self) {
        let texts = self.history.forget_unpinned();
        self.changed(texts && self.persist_recent);
        if self.history.entries.is_empty() {
            self.hide();
            return;
        }
        self.filter();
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
        let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
        // Any key answers a pending "forget this pinned entry?": Del confirms, the rest
        // (Esc included) keeps it.
        if let Some(pending) = self.confirm.take() {
            self.repaint();
            match vk {
                VK_DELETE if !ctrl && self.visible.get(self.selected) == Some(&pending) => {
                    self.confirm = Some(pending);
                    self.delete(self.selected);
                }
                VK_ESCAPE => {}
                _ => self.key_down(vk),
            }
            return;
        }
        match vk {
            VK_P if ctrl => self.toggle_pin(self.selected),
            VK_DELETE if ctrl => self.forget_unpinned(),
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

    /// Draws the thumbnail of `img` centred in `bx` on the off-screen `dc`, scaling it
    /// (HALFTONE) the first time and whenever the box size changes.
    fn draw_thumb(&self, screen: HDC, dc: HDC, img: &Image, bx: RECT) {
        let t = theme();
        let (bw, bh) = (bx.right - bx.left, bx.bottom - bx.top);
        round_rect(dc, bx, self.s(4), t.card, Some(t.line));
        let mut cache = img.thumb.borrow_mut();
        if cache.as_ref().is_none_or(|c| c.max != (bw, bh)) {
            *cache = make_thumb(screen, img, bw - 2, bh - 2).map(|(w, h, bmp)| Thumb {
                w,
                h,
                max: (bw, bh),
                bmp,
            });
        }
        let Some(th) = cache.as_ref() else { return };
        unsafe {
            let src = CreateCompatibleDC(Some(dc));
            let old = SelectObject(src, th.bmp.into());
            let _ = BitBlt(
                dc,
                bx.left + (bw - th.w) / 2,
                bx.top + (bh - th.h) / 2,
                th.w,
                th.h,
                Some(src),
                0,
                0,
                SRCCOPY,
            );
            SelectObject(src, old);
            let _ = DeleteDC(src);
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
            let count = format!("{} of {}", self.visible.len(), self.history.entries.len());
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
                    "Nothing copied matches this search",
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
                let e = &self.history.entries[self.visible[idx]];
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
                // The pinned group ends with a hairline.
                if self.pinned_visible > 0 && idx == self.pinned_visible && slot > 0 {
                    fill(
                        dc,
                        RECT {
                            left: row.left + self.s(14),
                            top: top - 1,
                            right: row.right - self.s(14),
                            bottom: top,
                        },
                        t.line,
                    );
                }
                let pin = RECT {
                    left: row.right - self.s(6 + PIN_W),
                    top,
                    right: row.right - self.s(6),
                    bottom: top + row_h,
                };
                if e.pinned || idx == self.selected {
                    let (glyph, color) = if e.pinned {
                        (GLYPH_PINNED, t.accent)
                    } else {
                        (GLYPH_PIN, t.subtle)
                    };
                    draw_text(
                        dc,
                        fonts.icon,
                        color,
                        &glyph.to_string(),
                        pin,
                        DT_CENTER | DT_VCENTER,
                    );
                }
                let mut left = row.left + self.s(14);
                let right = pin.left - self.s(4);
                if let Content::Image(img) = &e.content {
                    let bx = RECT {
                        left,
                        top: top + (row_h - self.s(THUMB_H)) / 2,
                        right: left + self.s(THUMB_W),
                        bottom: top + (row_h + self.s(THUMB_H)) / 2,
                    };
                    self.draw_thumb(hdc, dc, img, bx);
                    left = bx.right + self.s(12);
                }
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
            let (hint, hint_color) = if self.confirm.is_some() {
                (
                    "Forget this pinned entry? Del again to confirm, Esc keeps it",
                    t.danger,
                )
            } else {
                (
                    "Enter pastes  ·  Ctrl+P pins  ·  Del forgets  ·  Esc closes",
                    t.subtle,
                )
            };
            draw_text(
                dc,
                fonts.small,
                hint_color,
                hint,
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
                        self.confirm = None;
                        self.repaint();
                    }
                }
            }
            WM_LBUTTONUP => {
                if let Some(i) = self.row_at((lp.0 >> 16 & 0xFFFF) as i16 as i32) {
                    if self.on_pin((lp.0 & 0xFFFF) as i16 as i32) {
                        self.toggle_pin(i);
                    } else {
                        self.paste(i);
                    }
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
        // A change still waiting for the debounce timer is written now (switch-off, exit).
        self.save();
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

/// `img` scaled to fit `max_w`×`max_h` with HALFTONE filtering, as a bitmap compatible
/// with `screen`: (width, height, bitmap).
fn make_thumb(screen: HDC, img: &Image, max_w: i32, max_h: i32) -> Option<(i32, i32, HBITMAP)> {
    let info = dib::parse(&img.data)?;
    let (w, h) = dib::fit(img.width, img.height, max_w, max_h);
    unsafe {
        let bmp = CreateCompatibleBitmap(screen, w, h);
        if bmp.is_invalid() {
            return None;
        }
        let dc = CreateCompatibleDC(Some(screen));
        let old = SelectObject(dc, bmp.into());
        SetStretchBltMode(dc, HALFTONE);
        let _ = SetBrushOrgEx(dc, 0, 0, None);
        let lines = StretchDIBits(
            dc,
            0,
            0,
            w,
            h,
            0,
            0,
            img.width,
            img.height,
            Some(img.data.as_ptr().add(info.bits_offset) as *const _),
            img.data.as_ptr() as *const BITMAPINFO,
            DIB_RGB_COLORS,
            SRCCOPY,
        );
        SelectObject(dc, old);
        let _ = DeleteDC(dc);
        if lines == 0 {
            let _ = DeleteObject(bmp.into());
            return None;
        }
        Some((w, h, bmp))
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
            WM_TIMER if wp.0 == SAVE_TIMER => {
                s.save();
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

    fn texts(h: &History) -> Vec<&str> {
        h.entries
            .iter()
            .map(|e| match &e.content {
                Content::Text(t) => t.as_str(),
                Content::Image(_) => "<image>",
            })
            .collect()
    }

    fn push_text(h: &mut History, t: &str) {
        if let Some(e) = Entry::text(t.into()) {
            h.push(e);
        }
    }

    #[test]
    fn push_dedupes_and_limits() {
        let mut h = History::new(2, 5);
        for t in ["one", "two", "three"] {
            push_text(&mut h, t);
        }
        assert_eq!(texts(&h), ["three", "two"]);
        push_text(&mut h, "two");
        assert_eq!(texts(&h), ["two", "three"]);
        push_text(&mut h, "   \n");
        assert_eq!(h.entries.len(), 2, "blank text is not remembered");
    }

    #[test]
    fn pinned_entries_are_never_evicted_and_come_first() {
        let mut h = History::new(2, 5);
        push_text(&mut h, "keep");
        h.entries[0].pinned = true;
        for t in ["a", "b", "c", "d"] {
            push_text(&mut h, t);
        }
        assert_eq!(texts(&h), ["d", "c", "keep"]);
        let (order, pinned) = h.order("");
        assert_eq!(pinned, 1);
        assert_eq!(order, [2, 0, 1]);
        let (order, pinned) = h.order("c");
        assert_eq!((order, pinned), (vec![1], 0));
        push_text(&mut h, "keep");
        assert!(h.entries[0].pinned, "copying again keeps the pin");
        assert!(h.forget_unpinned());
        assert_eq!(texts(&h), ["keep"]);
    }

    #[test]
    fn images_have_their_own_limit_and_dedupe() {
        let mut h = History::new(10, 2);
        for w in 1..=3 {
            h.push(Entry::image(dib::sample(w, 2), false).unwrap());
        }
        push_text(&mut h, "text");
        assert_eq!(texts(&h), ["text", "<image>", "<image>"]);
        h.push(Entry::image(dib::sample(2, 2), false).unwrap());
        assert_eq!(h.entries.len(), 3, "the same picture moves to the top");
        assert!(matches!(&h.entries[0].content, Content::Image(i) if i.width == 2));
        assert_eq!(h.order(&normalize("Image 2x2")).0, [0]);
        assert!(Entry::image(vec![1, 2, 3], false).is_none());
    }

    #[test]
    fn snapshot_and_restore() {
        let mut h = History::new(10, 5);
        push_text(&mut h, "recent");
        push_text(&mut h, "pinned");
        h.entries[0].pinned = true;
        h.push(Entry::image(dib::sample(1, 1), false).unwrap());
        h.entries[0].pinned = true; // pinned images still stay in memory only
        let only_pins = h.snapshot(false);
        assert_eq!(only_pins.len(), 1);
        assert_eq!(
            (only_pins[0].text.as_str(), only_pins[0].pinned),
            ("pinned", true)
        );
        let all = h.snapshot(true);
        assert_eq!(all.len(), 2);

        let mut back = History::new(10, 5);
        assert!(
            back.restore(all.clone(), false),
            "dropping the recent text asks for a rewrite"
        );
        assert_eq!(texts(&back), ["pinned"]);
        let mut back = History::new(10, 5);
        assert!(!back.restore(all, true));
        assert_eq!(texts(&back), ["pinned", "recent"]);
        assert!(back.entries[0].pinned && !back.entries[1].pinned);
    }

    #[test]
    fn ages_read_naturally() {
        assert_eq!(age(5), "just now");
        assert_eq!(age(125), "2 min ago");
        assert_eq!(age(7200), "2 h ago");
        assert_eq!(age(200_000), "2 d ago");
    }
}
