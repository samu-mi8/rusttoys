//! Hosts File Editor: view, toggle and edit the entries of the Windows `hosts` file.
//!
//! The window lists the entries of `%SystemRoot%\System32\drivers\etc\hosts` (a line
//! commented out with `#` is a disabled entry) with a filter, and edits them in memory;
//! everything else in the file is kept byte for byte (see [`parse`]). Reading needs no
//! rights. Saving writes directly when RustToys already runs elevated; otherwise the new
//! content goes to a temp file and an elevated copy of `rusttoys.exe --hosts-save <file>`
//! (one UAC prompt) checks it, backs up `hosts` and replaces it, then exits with a code
//! the editor reports. The app itself is never elevated for this. The window exists only
//! while open: the module holds nothing otherwise.

pub mod parse;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicPtr, Ordering};

use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, COLORREF, ERROR_CANCELLED, HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, EndPaint, GetDC,
    GetMonitorInfoW, InvalidateRect, MonitorFromPoint, ReleaseDC, SelectObject, SetBkMode, DT_CENTER,
    DT_END_ELLIPSIS, DT_LEFT, DT_PATH_ELLIPSIS, DT_RIGHT, DT_VCENTER, FW_NORMAL, FW_SEMIBOLD, HDC, HFONT,
    MONITORINFO, MONITOR_DEFAULTTONEAREST, PAINTSTRUCT, SRCCOPY, TRANSPARENT,
};
use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows::Win32::System::Com::{
    CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetExitCodeProcess, OpenProcessToken, WaitForSingleObject, INFINITE,
};
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, VIRTUAL_KEY, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_NEXT,
    VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_TAB, VK_UP,
};
use windows::Win32::UI::Shell::{
    ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow, GetClientRect, GetCursorPos,
    GetWindowLongPtrW, IsIconic, LoadCursorW, MessageBoxW, PostMessageW, RegisterClassExW, SendMessageW,
    SetCursor, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow,
    CREATESTRUCTW, CS_DBLCLKS, GWLP_USERDATA, HICON, ICON_BIG, ICON_SMALL, IDC_ARROW, IDC_HAND, IDC_IBEAM,
    IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_YESNO, MINMAXINFO, SWP_NOACTIVATE, SWP_NOZORDER, SW_HIDE,
    SW_RESTORE, SW_SHOW, WHEEL_DELTA, WINDOW_EX_STYLE, WM_APP, WM_CHAR, WM_CLOSE, WM_DPICHANGED,
    WM_ERASEBKGND, WM_GETMINMAXINFO, WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL,
    WM_NCCREATE, WM_NCDESTROY, WM_PAINT, WM_SETCURSOR, WM_SETICON, WM_SIZE, WNDCLASSEXW, WS_OVERLAPPEDWINDOW,
};

use super::Module;
use crate::config::Config;
use crate::ui::{draw_text, fill, font, round_rect, text_width};
use crate::util::{app_icon, clipboard_text, rgb, scale, wide};
use parse::{Entry, HostsFile, Problem};

const CLASS: PCWSTR = w!("RustToysHostsEditor");
const TITLE: &str = "Hosts File Editor";
/// The elevated helper finished: wParam = its exit code (or one of the codes below).
const WM_APP_SAVED: u32 = WM_APP + 1;

const BACKUP_NAME: &str = "hosts.rusttoys.bak";
const TEMP_PREFIX: &str = "rusttoys-hosts-";
/// Larger "hosts" files (huge block lists) are refused by the helper.
const MAX_SIZE: u64 = 64 << 20;

// Exit codes of `--hosts-save`, plus two the editor makes up.
const EXIT_OK: u32 = 0;
const EXIT_BAD_FILE: u32 = 2;
const EXIT_BACKUP: u32 = 3;
const EXIT_WRITE: u32 = 4;
pub(crate) const CANCELLED: u32 = ERROR_CANCELLED.0;
pub(crate) const LAUNCH_FAILED: u32 = u32::MAX;

// Layout, in 96-DPI pixels.
const WIDTH: i32 = 860;
const HEIGHT: i32 = 620;
const MIN_WIDTH: i32 = 640;
const MIN_HEIGHT: i32 = 460;
const MARGIN: i32 = 20;
const TOOLBAR_TOP: i32 = 72;
const CONTROL_H: i32 = 32;
const COLUMNS_TOP: i32 = 114;
const LIST_TOP: i32 = 136;
const ROW_H: i32 = 36;
const PANEL_H: i32 = 118;
const FOOTER: i32 = 60;
const BUTTON_W: i32 = 100;
const ADD_W: i32 = 120;
const CHECK_COL: i32 = 40;
const ADDRESS_COL: i32 = 210;
const ACTIONS_W: i32 = 100;

#[derive(Default)]
pub struct HostsEditor;

impl Module for HostsEditor {
    fn id(&self) -> &'static str {
        "hosts_editor"
    }
    fn name(&self) -> &'static str {
        TITLE
    }
    fn description(&self) -> &'static str {
        "View, switch on and off and edit the entries of the hosts file; admin rights only to save"
    }
    fn glyph(&self) -> char {
        '\u{E774}' // Globe
    }
    fn enable(&mut self, _cfg: &Config) {}
    fn disable(&mut self) {
        close();
    }
    fn activate(&mut self) {
        match unsafe { WINDOW.load(Ordering::Relaxed).as_ref() } {
            Some(win) => win.bring_to_front(),
            None => Window::open(),
        }
    }
    fn in_tray(&self) -> bool {
        true
    }
    fn tray_action(&self) -> bool {
        true
    }
}

// ---------------------------------------------------------------------------
// Reading and writing the file

pub fn hosts_path() -> PathBuf {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
    Path::new(&root).join("System32\\drivers\\etc\\hosts")
}

#[derive(Debug, PartialEq)]
enum SaveError {
    /// The temp file handed to the helper is not one the editor wrote.
    BadFile,
    Backup(String),
    Write(String),
}

impl SaveError {
    fn code(&self) -> u32 {
        match self {
            SaveError::BadFile => EXIT_BAD_FILE,
            SaveError::Backup(_) => EXIT_BACKUP,
            SaveError::Write(_) => EXIT_WRITE,
        }
    }

    fn message(&self) -> String {
        let detail = |d: &str| {
            if d.is_empty() {
                String::new()
            } else {
                format!(" ({d})")
            }
        };
        match self {
            SaveError::BadFile => "Not saved: the administrator helper refused the temporary file.".into(),
            SaveError::Backup(d) => format!(
                "Not saved: could not back up hosts to {BACKUP_NAME}{}.",
                detail(d)
            ),
            SaveError::Write(d) => format!(
                "Not saved: could not write hosts{}. It may be read-only or locked by security software.",
                detail(d)
            ),
        }
    }
}

/// How a status message is coloured: kept as a role, not a colour, so a theme change
/// repaints it correctly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tone {
    Ok,
    Quiet,
    Warn,
    Error,
}

impl Tone {
    pub(crate) fn color(self, t: &crate::theme::Theme) -> COLORREF {
        match self {
            Tone::Ok => t.accent,
            Tone::Quiet => t.subtle,
            Tone::Warn => warn_color(t),
            Tone::Error => t.danger,
        }
    }
}

/// Amber for warnings: bright on the dark theme, dark enough to read on the light one.
pub(crate) fn warn_color(t: &crate::theme::Theme) -> COLORREF {
    if t.dark {
        rgb(0xFF, 0xC8, 0x57)
    } else {
        rgb(0x9A, 0x67, 0x00)
    }
}

/// Message for the result of a save, from the helper's exit code.
fn save_result_message(code: u32) -> (String, Tone) {
    match code {
        EXIT_OK => (
            format!("Saved. The previous version is in {BACKUP_NAME}, next to hosts."),
            Tone::Ok,
        ),
        CANCELLED => (
            "Not saved: administrator approval was declined.".into(),
            Tone::Warn,
        ),
        LAUNCH_FAILED => (
            "Not saved: could not start the administrator helper.".into(),
            Tone::Error,
        ),
        EXIT_BAD_FILE => (SaveError::BadFile.message(), Tone::Error),
        EXIT_BACKUP => (SaveError::Backup(String::new()).message(), Tone::Error),
        EXIT_WRITE => (SaveError::Write(String::new()).message(), Tone::Error),
        other => (
            format!("Not saved: the administrator helper failed (code {other})."),
            Tone::Error,
        ),
    }
}

/// Copies the current `hosts` to `hosts.rusttoys.bak`, then writes `bytes` in place (so
/// the file keeps its permissions).
fn replace_hosts(hosts: &Path, bytes: &[u8]) -> Result<(), SaveError> {
    if hosts.exists() {
        std::fs::copy(hosts, hosts.with_file_name(BACKUP_NAME))
            .map_err(|e| SaveError::Backup(e.to_string()))?;
    }
    std::fs::write(hosts, bytes).map_err(|e| SaveError::Write(e.to_string()))
}

/// The content of a temp file written by the editor: named as the editor names them, a
/// plain file (not a link), not huge, and text.
fn read_temp(path: &Path) -> Result<Vec<u8>, SaveError> {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if !path.is_absolute() || !name.starts_with(TEMP_PREFIX) || !name.ends_with(".tmp") {
        return Err(SaveError::BadFile);
    }
    let meta = std::fs::symlink_metadata(path).map_err(|_| SaveError::BadFile)?;
    if !meta.is_file() || meta.len() > MAX_SIZE {
        return Err(SaveError::BadFile);
    }
    let bytes = std::fs::read(path).map_err(|_| SaveError::BadFile)?;
    if bytes.contains(&0) {
        return Err(SaveError::BadFile);
    }
    Ok(bytes)
}

/// `rusttoys.exe --hosts-save <file>`: started elevated by the editor, before any of the
/// app's start-up. Checks the file, backs up `hosts` and replaces it; the exit code tells
/// the editor how it went.
pub fn save_from_temp(arg: &str) -> i32 {
    let result = read_temp(Path::new(arg)).and_then(|bytes| replace_hosts(&hosts_path(), &bytes));
    match result {
        Ok(()) => EXIT_OK as i32,
        Err(e) => e.code() as i32,
    }
}

pub(crate) fn is_elevated() -> bool {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elevation as *mut _ as *mut _),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && elevation.TokenIsElevated != 0
    }
}

/// Writes `bytes` to a new temp file for the elevated helper.
fn write_temp(bytes: &[u8]) -> std::io::Result<PathBuf> {
    use std::io::Write;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let path = std::env::temp_dir().join(format!("{TEMP_PREFIX}{}-{stamp}.tmp", std::process::id()));
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)?;
    f.write_all(bytes)?;
    Ok(path)
}

/// Runs `rusttoys.exe <flag> <temp>` elevated (UAC prompt) and waits for it.
/// Returns its exit code, [`CANCELLED`] or [`LAUNCH_FAILED`]. Blocks: worker thread only.
pub(crate) fn run_elevated_helper(owner: isize, flag: &str, temp: &Path) -> u32 {
    let Ok(exe) = std::env::current_exe() else {
        return LAUNCH_FAILED;
    };
    let exe = wide(&exe.display().to_string());
    let params = wide(&format!("{flag} \"{}\"", temp.display()));
    unsafe {
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).is_ok();
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
            hwnd: HWND(owner as *mut _),
            lpVerb: w!("runas"),
            lpFile: PCWSTR(exe.as_ptr()),
            lpParameters: PCWSTR(params.as_ptr()),
            nShow: SW_HIDE.0,
            ..Default::default()
        };
        let code = match ShellExecuteExW(&mut info) {
            Err(e) if e.code() == ERROR_CANCELLED.to_hresult() => CANCELLED,
            Err(_) => LAUNCH_FAILED,
            Ok(()) if info.hProcess.is_invalid() => LAUNCH_FAILED,
            Ok(()) => {
                WaitForSingleObject(info.hProcess, INFINITE);
                let mut code = LAUNCH_FAILED;
                if GetExitCodeProcess(info.hProcess, &mut code).is_err() {
                    code = LAUNCH_FAILED;
                }
                let _ = CloseHandle(info.hProcess);
                code
            }
        };
        if com {
            CoUninitialize();
        }
        code
    }
}

// ---------------------------------------------------------------------------
// Text fields

/// A one-line text box: the text and a caret (byte index on a char boundary).
#[derive(Clone, Debug, Default)]
pub(crate) struct TextField {
    pub(crate) text: String,
    pub(crate) caret: usize,
    surrogate: Option<u16>,
}

impl TextField {
    pub(crate) fn with(text: &str) -> Self {
        Self {
            text: text.to_string(),
            caret: text.len(),
            surrogate: None,
        }
    }

    pub(crate) fn clear(&mut self) {
        *self = Self::default();
    }

    fn prev(&self) -> usize {
        self.text[..self.caret]
            .chars()
            .next_back()
            .map_or(0, |c| self.caret - c.len_utf8())
    }

    fn next(&self) -> usize {
        self.text[self.caret..]
            .chars()
            .next()
            .map_or(self.caret, |c| self.caret + c.len_utf8())
    }

    /// Inserts `s` at the caret, without control characters (a pasted line break ends it).
    pub(crate) fn insert(&mut self, s: &str) {
        let clean: String = s
            .split(['\r', '\n'])
            .next()
            .unwrap_or("")
            .chars()
            .map(|c| if c == '\t' { ' ' } else { c })
            .filter(|c| !c.is_control())
            .collect();
        self.text.insert_str(self.caret, &clean);
        self.caret += clean.len();
    }

    /// A `WM_CHAR` code unit. Returns whether the text changed.
    pub(crate) fn type_unit(&mut self, unit: u16) -> bool {
        match unit {
            0x08 => {
                let p = self.prev();
                self.text.replace_range(p..self.caret, "");
                self.caret = p;
            }
            0x7F => {
                // Ctrl+Backspace: delete the word before the caret.
                let before = &self.text[..self.caret];
                let trimmed = before.trim_end();
                let start = trimmed
                    .char_indices()
                    .rev()
                    .find(|(_, c)| c.is_whitespace())
                    .map_or(0, |(i, c)| i + c.len_utf8());
                self.text.replace_range(start..self.caret, "");
                self.caret = start;
            }
            u if u < 0x20 => return false,
            0xD800..=0xDBFF => {
                self.surrogate = Some(unit);
                return false;
            }
            0xDC00..=0xDFFF => match self.surrogate.take() {
                Some(high) => self.insert(&String::from_utf16_lossy(&[high, unit])),
                None => return false,
            },
            u => match char::from_u32(u as u32) {
                Some(c) => self.insert(c.encode_utf8(&mut [0; 4])),
                None => return false,
            },
        }
        true
    }

    /// Caret keys and `Delete`. Returns whether the key was used.
    pub(crate) fn key(&mut self, vk: VIRTUAL_KEY) -> bool {
        match vk {
            VK_LEFT => self.caret = self.prev(),
            VK_RIGHT => self.caret = self.next(),
            VK_HOME => self.caret = 0,
            VK_END => self.caret = self.text.len(),
            VK_DELETE => {
                let n = self.next();
                self.text.replace_range(self.caret..n, "");
            }
            _ => return false,
        }
        true
    }
}

// ---------------------------------------------------------------------------
// Window

static WINDOW: AtomicPtr<Window> = AtomicPtr::new(std::ptr::null_mut());

#[derive(Clone, Copy, Debug, PartialEq)]
enum Hit {
    None,
    Filter,
    Add,
    Toggle(usize),
    Edit(usize),
    Delete(usize),
    Row(usize),
    Field(usize),
    Apply,
    Cancel,
    Revert,
    Save,
}

#[derive(Clone, Copy, PartialEq)]
enum Focus {
    Filter,
    Field(usize),
}

/// The entry being edited or added, in the panel above the footer.
struct Draft {
    /// `None` for a new entry.
    line: Option<usize>,
    enabled: bool,
    /// Address, host names, comment.
    fields: [TextField; 3],
    error: Option<&'static str>,
}

impl Draft {
    fn entry(&self) -> Entry {
        Entry {
            enabled: self.enabled,
            address: self.fields[0].text.trim().to_string(),
            hosts: self.fields[1]
                .text
                .split_whitespace()
                .map(str::to_string)
                .collect(),
            comment: self.fields[2].text.trim().to_string(),
        }
    }
}

struct Fonts {
    title: HFONT,
    body: HFONT,
    small: HFONT,
    glyph: HFONT,
}

impl Fonts {
    fn new(dpi: u32) -> Self {
        let f = |px: i32, weight: u32, face: PCWSTR| font(px, weight, face, dpi);
        Self {
            title: f(20, FW_SEMIBOLD.0, w!("Segoe UI")),
            body: f(13, FW_NORMAL.0, w!("Segoe UI")),
            small: f(12, FW_NORMAL.0, w!("Segoe UI")),
            glyph: f(14, FW_NORMAL.0, w!("Segoe Fluent Icons")),
        }
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        for f in [self.title, self.body, self.small, self.glyph] {
            unsafe {
                let _ = DeleteObject(f.into());
            }
        }
    }
}

/// Where each part of a row goes.
struct Columns {
    check: RECT,
    address: RECT,
    hosts: RECT,
    comment: RECT,
    warn: RECT,
    edit: RECT,
    delete: RECT,
}

struct Window {
    hwnd: HWND,
    dpi: u32,
    fonts: Fonts,
    app_icons: [HICON; 2],
    path: PathBuf,
    /// Bytes on disk when last loaded: tells unsaved changes, and changes made by others.
    loaded: Vec<u8>,
    /// Why the file could not be read; saving is off then, so it is never overwritten blind.
    load_error: Option<String>,
    hosts: HostsFile,
    problems: HashMap<usize, Vec<Problem>>,
    /// Line indices of the entries matching the filter, in file order.
    rows: Vec<usize>,
    filter: TextField,
    draft: Option<Draft>,
    focus: Focus,
    /// Line index of the selected entry.
    selected: Option<usize>,
    scroll: usize,
    hover: Hit,
    dirty: bool,
    saving: bool,
    /// Set after warning that the file changed on disk: the next Save overwrites it.
    overwrite: bool,
    /// Outcome of the last action, shown in the footer until the next edit.
    message: Option<(String, Tone)>,
}

const STYLE: windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE = WS_OVERLAPPEDWINDOW;

impl Window {
    fn open() {
        unsafe {
            let Ok(hinst) = GetModuleHandleW(None) else { return };
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                style: CS_DBLCLKS,
                lpfnWndProc: Some(wndproc),
                hInstance: hinst.into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: CLASS,
                ..Default::default()
            };
            RegisterClassExW(&wc);

            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let _ = GetMonitorInfoW(mon, &mut mi);
            let (mut dpi, mut _dy) = (96, 96);
            let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dpi, &mut _dy);

            let me = Box::into_raw(Box::new(Window {
                hwnd: HWND::default(),
                dpi,
                fonts: Fonts::new(dpi),
                app_icons: [app_icon(scale(32, dpi)), app_icon(scale(16, dpi))],
                path: hosts_path(),
                loaded: Vec::new(),
                load_error: None,
                hosts: HostsFile::default(),
                problems: HashMap::new(),
                rows: Vec::new(),
                filter: TextField::default(),
                draft: None,
                focus: Focus::Filter,
                selected: None,
                scroll: 0,
                hover: Hit::None,
                dirty: false,
                saving: false,
                overwrite: false,
                message: None,
            }));
            let work = mi.rcWork;
            let (w, h) = (*me).outer_size(WIDTH, HEIGHT);
            let (w, h) = (w.min(work.right - work.left), h.min(work.bottom - work.top));
            let x = work.left + (work.right - work.left - w) / 2;
            let y = work.top + (work.bottom - work.top - h) / 2;
            let Ok(hwnd) = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                CLASS,
                &HSTRING::from(TITLE),
                STYLE,
                x,
                y,
                w,
                h,
                None,
                None,
                Some(hinst.into()),
                Some(me as *const _),
            ) else {
                drop(Box::from_raw(me));
                return;
            };
            WINDOW.store(me, Ordering::Relaxed);
            let win = &mut *me;
            win.hwnd = hwnd;
            crate::ui::apply_window_theme(hwnd);
            SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_BIG as usize)),
                Some(LPARAM(win.app_icons[0].0 as isize)),
            );
            SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_SMALL as usize)),
                Some(LPARAM(win.app_icons[1].0 as isize)),
            );
            win.load();
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
        }
    }

    fn s(&self, v: i32) -> i32 {
        scale(v, self.dpi)
    }

    /// Window size for a client area of `w`×`h` (96-DPI pixels).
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

    fn refresh(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn bring_to_front(&self) {
        unsafe {
            if IsIconic(self.hwnd).as_bool() {
                let _ = ShowWindow(self.hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(self.hwnd);
        }
    }

    // State ---------------------------------------------------------------

    /// (Re)reads the file from disk, dropping unsaved changes.
    fn load(&mut self) {
        match std::fs::read(&self.path) {
            Ok(bytes) => {
                self.hosts = HostsFile::from_bytes(&bytes);
                self.loaded = bytes;
                self.load_error = None;
            }
            // No file yet: saving creates it.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.hosts = HostsFile::default();
                self.loaded = Vec::new();
                self.load_error = None;
            }
            Err(e) => {
                self.hosts = HostsFile::default();
                self.loaded = Vec::new();
                self.load_error = Some(format!("Cannot read the hosts file: {e}"));
            }
        }
        self.draft = None;
        self.focus = Focus::Filter;
        self.overwrite = false;
        self.changed();
        self.message = None;
    }

    /// After every change to the entries: warnings, unsaved state, visible rows.
    fn changed(&mut self) {
        self.problems = self.hosts.problems();
        let dirty = self.load_error.is_none() && self.hosts.to_bytes() != self.loaded;
        if dirty != self.dirty {
            self.dirty = dirty;
            let title = if dirty {
                format!("{TITLE} *")
            } else {
                TITLE.to_string()
            };
            unsafe {
                let _ = SetWindowTextW(self.hwnd, &HSTRING::from(title));
            }
        }
        self.message = None;
        self.overwrite = false;
        self.refilter();
    }

    fn refilter(&mut self) {
        let q = self.filter.text.trim().to_lowercase();
        self.rows = self
            .hosts
            .entries()
            .filter(|(_, e)| {
                q.is_empty()
                    || e.address.to_lowercase().contains(&q)
                    || e.hosts.iter().any(|h| h.to_lowercase().contains(&q))
                    || e.comment.to_lowercase().contains(&q)
            })
            .map(|(line, _)| line)
            .collect();
        self.clamp_scroll();
        self.refresh();
    }

    fn clamp_scroll(&mut self) {
        let max = self.rows.len().saturating_sub(self.visible_rows());
        self.scroll = self.scroll.min(max);
    }

    fn ensure_visible(&mut self, line: usize) {
        if let Some(i) = self.rows.iter().position(|&l| l == line) {
            let n = self.visible_rows();
            if i < self.scroll {
                self.scroll = i;
            } else if i >= self.scroll + n {
                self.scroll = i + 1 - n;
            }
        }
    }

    fn move_selection(&mut self, delta: isize) {
        if self.rows.is_empty() {
            return;
        }
        let current = self.selected.and_then(|l| self.rows.iter().position(|&r| r == l));
        let i = match current {
            Some(i) => (i as isize + delta).clamp(0, self.rows.len() as isize - 1) as usize,
            None if delta < 0 => self.rows.len() - 1,
            None => 0,
        };
        self.selected = Some(self.rows[i]);
        self.ensure_visible(self.rows[i]);
        self.refresh();
    }

    fn toggle(&mut self, line: usize) {
        if let Some(e) = self.hosts.entry(line) {
            let on = !e.enabled;
            self.hosts.set_enabled(line, on);
            self.selected = Some(line);
            self.changed();
        }
    }

    fn delete(&mut self, line: usize) {
        self.hosts.remove(line);
        let shift = |l: usize| if l > line { l - 1 } else { l };
        self.selected = self.selected.filter(|&l| l != line).map(shift);
        if let Some(d) = &mut self.draft {
            match d.line {
                Some(l) if l == line => {
                    self.draft = None;
                    self.focus = Focus::Filter;
                }
                Some(l) => d.line = Some(shift(l)),
                None => {}
            }
        }
        self.changed();
    }

    fn open_draft(&mut self, line: Option<usize>) {
        let entry = line.and_then(|l| self.hosts.entry(l)).cloned().unwrap_or(Entry {
            enabled: true,
            ..Default::default()
        });
        self.draft = Some(Draft {
            line,
            enabled: entry.enabled,
            fields: [
                TextField::with(&entry.address),
                TextField::with(&entry.hosts.join(" ")),
                TextField::with(&entry.comment),
            ],
            error: None,
        });
        if let Some(l) = line {
            self.selected = Some(l);
        }
        self.focus = Focus::Field(0);
        self.clamp_scroll();
        if let Some(l) = line {
            self.ensure_visible(l);
        }
        self.refresh();
    }

    fn close_draft(&mut self) {
        self.draft = None;
        self.focus = Focus::Filter;
        self.clamp_scroll();
        self.refresh();
    }

    fn apply_draft(&mut self) {
        let Some(d) = &mut self.draft else { return };
        let entry = d.entry();
        if let Err(e) = entry.well_formed() {
            d.error = Some(e);
            self.refresh();
            return;
        }
        let line = match d.line {
            Some(l) => {
                self.hosts.set_entry(l, entry);
                l
            }
            None => {
                // Show the new entry even if the filter would hide it.
                self.filter.clear();
                self.hosts.add(entry)
            }
        };
        self.draft = None;
        self.focus = Focus::Filter;
        self.selected = Some(line);
        self.changed();
        self.ensure_visible(line);
    }

    fn revert(&mut self) {
        self.load();
        self.message = Some(("Reloaded from disk.".into(), Tone::Quiet));
    }

    fn save(&mut self) {
        if self.saving || !self.dirty || self.load_error.is_some() {
            return;
        }
        // Somebody else (an installer, another editor) changed the file meanwhile?
        let disk = match std::fs::read(&self.path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => {
                self.message = Some((
                    format!("Not saved: cannot read the hosts file ({e})."),
                    Tone::Error,
                ));
                return self.refresh();
            }
        };
        if disk != self.loaded && !self.overwrite {
            self.overwrite = true;
            self.message = Some((
                "The hosts file changed on disk since it was opened: Save again to overwrite it, \
                 or Revert to load the new version."
                    .into(),
                Tone::Warn,
            ));
            return self.refresh();
        }
        let bytes = self.hosts.to_bytes();
        if is_elevated() {
            match replace_hosts(&self.path, &bytes) {
                Ok(()) => self.saved(EXIT_OK),
                Err(e) => {
                    self.message = Some((e.message(), Tone::Error));
                    self.refresh();
                }
            }
            return;
        }
        let temp = match write_temp(&bytes) {
            Ok(p) => p,
            Err(e) => {
                self.message = Some((
                    format!("Not saved: cannot write a temporary file ({e})."),
                    Tone::Error,
                ));
                return self.refresh();
            }
        };
        self.saving = true;
        self.message = None;
        let hwnd = self.hwnd.0 as isize;
        std::thread::spawn(move || {
            let code = run_elevated_helper(hwnd, "--hosts-save", &temp);
            let _ = std::fs::remove_file(&temp);
            unsafe {
                // Fails harmlessly if the window was closed meanwhile.
                let _ = PostMessageW(
                    Some(HWND(hwnd as *mut _)),
                    WM_APP_SAVED,
                    WPARAM(code as usize),
                    LPARAM(0),
                );
            }
        });
        self.refresh();
    }

    fn saved(&mut self, code: u32) {
        self.saving = false;
        if code == EXIT_OK {
            // Reload what is now on disk (the bytes just written), keeping the view and
            // an entry being edited.
            let (selected, scroll, filter) = (self.selected, self.scroll, self.filter.clone());
            let (draft, focus) = (self.draft.take(), self.focus);
            self.load();
            self.filter = filter;
            self.selected = selected.filter(|&l| self.hosts.entry(l).is_some());
            if let Some(d) = draft.filter(|d| d.line.is_none_or(|l| self.hosts.entry(l).is_some())) {
                self.draft = Some(d);
                self.focus = focus;
            }
            self.scroll = scroll;
            self.refilter();
        }
        self.message = Some(save_result_message(code));
        self.refresh();
    }

    /// Closing with unsaved changes asks first.
    fn try_close(&mut self) {
        if self.dirty {
            let answer = unsafe {
                MessageBoxW(
                    Some(self.hwnd),
                    &HSTRING::from("Discard the unsaved changes to the hosts file?"),
                    &HSTRING::from(TITLE),
                    MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
                )
            };
            if answer != IDYES {
                return;
            }
        }
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }

    // Geometry ------------------------------------------------------------

    fn client(&self) -> RECT {
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut rc);
        }
        rc
    }

    fn add_rect(&self) -> RECT {
        let rc = self.client();
        let top = self.s(TOOLBAR_TOP);
        RECT {
            left: rc.right - self.s(MARGIN) - self.s(ADD_W),
            top,
            right: rc.right - self.s(MARGIN),
            bottom: top + self.s(CONTROL_H),
        }
    }

    fn filter_rect(&self) -> RECT {
        let top = self.s(TOOLBAR_TOP);
        RECT {
            left: self.s(MARGIN),
            top,
            right: self.add_rect().left - self.s(10),
            bottom: top + self.s(CONTROL_H),
        }
    }

    fn footer_top(&self) -> i32 {
        self.client().bottom - self.s(FOOTER)
    }

    fn list_bottom(&self) -> i32 {
        let panel = if self.draft.is_some() { self.s(PANEL_H) } else { 0 };
        self.footer_top() - panel
    }

    fn visible_rows(&self) -> usize {
        ((self.list_bottom() - self.s(LIST_TOP)) / self.s(ROW_H)).max(1) as usize
    }

    fn row_rect(&self, v: usize) -> RECT {
        let top = self.s(LIST_TOP) + v as i32 * self.s(ROW_H);
        RECT {
            left: self.s(MARGIN),
            top,
            right: self.client().right - self.s(MARGIN),
            bottom: top + self.s(ROW_H) - self.s(2),
        }
    }

    fn columns(&self, row: RECT) -> Columns {
        let (top, bottom) = (row.top, row.bottom);
        let span = |left: i32, right: i32| RECT {
            left,
            top,
            right,
            bottom,
        };
        let check_left = row.left + self.s(12);
        let address_left = row.left + self.s(CHECK_COL);
        let address_right = address_left + self.s(ADDRESS_COL);
        let actions = row.right - self.s(ACTIONS_W);
        let rest = (actions - address_right).max(0);
        let hosts_right = address_right + rest * 3 / 5;
        let button = self.s(32);
        let delete = row.right - self.s(4) - button;
        let edit = delete - button;
        let mid = (top + bottom) / 2;
        let box_half = self.s(9);
        Columns {
            check: RECT {
                left: check_left,
                top: mid - box_half,
                right: check_left + 2 * box_half,
                bottom: mid + box_half,
            },
            address: span(address_left, address_right - self.s(10)),
            hosts: span(address_right, hosts_right - self.s(10)),
            comment: span(hosts_right, actions),
            warn: span(actions, edit),
            edit: span(edit, edit + button),
            delete: span(delete, delete + button),
        }
    }

    /// The three fields of the edit panel, then Cancel and Apply.
    fn panel_rects(&self) -> ([RECT; 3], RECT, RECT) {
        let rc = self.client();
        let m = self.s(MARGIN);
        let top = self.list_bottom() + self.s(30);
        let bottom = top + self.s(CONTROL_H);
        let gap = self.s(10);
        let width = rc.right - 2 * m;
        let address = RECT {
            left: m,
            top,
            right: m + self.s(ADDRESS_COL).min(width / 3),
            bottom,
        };
        let rest = rc.right - m - address.right - gap;
        let hosts = RECT {
            left: address.right + gap,
            top,
            right: address.right + gap + rest * 3 / 5 - gap,
            bottom,
        };
        let comment = RECT {
            left: hosts.right + gap,
            top,
            right: rc.right - m,
            bottom,
        };
        let btop = bottom + self.s(10);
        let apply = RECT {
            left: rc.right - m - self.s(90),
            top: btop,
            right: rc.right - m,
            bottom: btop + self.s(CONTROL_H - 4),
        };
        let cancel = RECT {
            left: apply.left - gap - self.s(90),
            right: apply.left - gap,
            ..apply
        };
        ([address, hosts, comment], cancel, apply)
    }

    /// Status text, Revert, Save.
    fn footer_rects(&self) -> (RECT, RECT, RECT) {
        let rc = self.client();
        let m = self.s(MARGIN);
        let top = self.footer_top() + (self.s(FOOTER) - self.s(CONTROL_H)) / 2;
        let bottom = top + self.s(CONTROL_H);
        let save = RECT {
            left: rc.right - m - self.s(BUTTON_W),
            top,
            right: rc.right - m,
            bottom,
        };
        let revert = RECT {
            left: save.left - self.s(10) - self.s(BUTTON_W),
            right: save.left - self.s(10),
            ..save
        };
        let status = RECT {
            left: m,
            top,
            right: revert.left - self.s(16),
            bottom,
        };
        (status, revert, save)
    }

    fn hit(&self, pt: POINT) -> Hit {
        let inside = |r: RECT| crate::ui::contains(&r, pt.x, pt.y);
        let (_, revert, save) = self.footer_rects();
        if inside(save) {
            return Hit::Save;
        }
        if inside(revert) {
            return Hit::Revert;
        }
        if inside(self.add_rect()) {
            return Hit::Add;
        }
        if inside(self.filter_rect()) {
            return Hit::Filter;
        }
        if self.draft.is_some() {
            let (fields, cancel, apply) = self.panel_rects();
            if inside(apply) {
                return Hit::Apply;
            }
            if inside(cancel) {
                return Hit::Cancel;
            }
            if let Some(i) = fields.iter().position(|&r| inside(r)) {
                return Hit::Field(i);
            }
        }
        if pt.y < self.list_bottom() {
            for v in 0..self.visible_rows() {
                let Some(&line) = self.rows.get(self.scroll + v) else {
                    break;
                };
                let row = self.row_rect(v);
                if !inside(row) {
                    continue;
                }
                let c = self.columns(row);
                let check = RECT {
                    left: row.left,
                    right: c.address.left,
                    ..row
                };
                return if inside(check) {
                    Hit::Toggle(line)
                } else if inside(c.edit) {
                    Hit::Edit(line)
                } else if inside(c.delete) {
                    Hit::Delete(line)
                } else {
                    Hit::Row(line)
                };
            }
        }
        Hit::None
    }

    /// Caret position in `field` for a click at `x`, given the field's rectangle.
    fn caret_at(&self, field: &TextField, r: RECT, x: i32) -> usize {
        unsafe {
            let dc = GetDC(Some(self.hwnd));
            let inner_w = r.right - r.left - 2 * self.s(10);
            let start = view_start(dc, self.fonts.body, field, inner_w);
            let left = r.left + self.s(10);
            let mut best = (i32::MAX, start);
            for (i, _) in field.text[start..]
                .char_indices()
                .map(|(i, c)| (start + i, c))
                .chain(std::iter::once((field.text.len(), ' ')))
            {
                let d = (left + text_width(dc, self.fonts.body, &field.text[start..i]) - x).abs();
                if d < best.0 {
                    best = (d, i);
                }
            }
            ReleaseDC(Some(self.hwnd), dc);
            best.1
        }
    }

    fn click(&mut self, pt: POINT) {
        let hit = self.hit(pt);
        let busy = self.saving;
        match hit {
            Hit::Filter => {
                self.focus = Focus::Filter;
                self.filter.caret = self.caret_at(&self.filter, self.filter_rect(), pt.x);
                self.refresh();
            }
            Hit::Field(i) => {
                let r = self.panel_rects().0[i];
                let caret = self.draft.as_ref().map(|d| self.caret_at(&d.fields[i], r, pt.x));
                if let (Some(caret), Some(d)) = (caret, &mut self.draft) {
                    d.fields[i].caret = caret;
                }
                self.focus = Focus::Field(i);
                self.refresh();
            }
            Hit::Row(line) => {
                self.selected = Some(line);
                self.refresh();
            }
            Hit::Cancel => self.close_draft(),
            _ if busy => {}
            Hit::Add => self.open_draft(None),
            Hit::Toggle(line) => self.toggle(line),
            Hit::Edit(line) => self.open_draft(Some(line)),
            Hit::Delete(line) => self.delete(line),
            Hit::Apply => self.apply_draft(),
            Hit::Revert if self.dirty || self.overwrite => self.revert(),
            Hit::Save => self.save(),
            Hit::Revert | Hit::None => {}
        }
    }

    fn escape(&mut self) {
        if self.draft.is_some() {
            self.close_draft();
        } else if !self.filter.text.is_empty() {
            self.filter.clear();
            self.refilter();
        } else {
            self.try_close();
        }
    }

    fn key_down(&mut self, vk: VIRTUAL_KEY) {
        let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
        let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
        let page = self.visible_rows() as isize;
        match vk {
            VK_ESCAPE => self.escape(),
            VK_RETURN => match self.focus {
                Focus::Field(_) if !self.saving => self.apply_draft(),
                Focus::Filter if !self.saving => {
                    if let Some(line) = self.selected {
                        self.open_draft(Some(line));
                    }
                }
                _ => {}
            },
            VK_TAB => {
                self.focus = match (self.focus, self.draft.is_some(), shift) {
                    (Focus::Field(i), true, false) if i < 2 => Focus::Field(i + 1),
                    (Focus::Field(i), true, true) if i > 0 => Focus::Field(i - 1),
                    (Focus::Filter, true, false) => Focus::Field(0),
                    (Focus::Filter, true, true) => Focus::Field(2),
                    _ => Focus::Filter,
                };
                self.refresh();
            }
            VK_UP => self.move_selection(-1),
            VK_DOWN => self.move_selection(1),
            VK_PRIOR => self.move_selection(-page),
            VK_NEXT => self.move_selection(page),
            v if ctrl && v.0 == b'S' as u16 => self.save(),
            v if ctrl && v.0 == b'N' as u16 && !self.saving => self.open_draft(None),
            _ => {
                let used = match self.focus {
                    Focus::Filter => self.filter.key(vk),
                    Focus::Field(i) => self.draft.as_mut().is_some_and(|d| d.fields[i].key(vk)),
                };
                if used {
                    if self.focus == Focus::Filter && vk == VK_DELETE {
                        self.refilter();
                    }
                    self.refresh();
                }
            }
        }
    }

    fn type_char(&mut self, unit: u16) {
        let pasted = if unit == 0x16 {
            clipboard_text(self.hwnd)
        } else {
            None
        };
        match self.focus {
            Focus::Filter => {
                let changed = match &pasted {
                    Some(text) => {
                        self.filter.insert(text);
                        true
                    }
                    None => self.filter.type_unit(unit),
                };
                if changed {
                    self.refilter();
                }
            }
            Focus::Field(i) => {
                if let Some(d) = &mut self.draft {
                    let changed = match &pasted {
                        Some(text) => {
                            d.fields[i].insert(text);
                            true
                        }
                        None => d.fields[i].type_unit(unit),
                    };
                    if changed {
                        d.error = None;
                        self.refresh();
                    }
                }
            }
        }
    }

    // Painting ------------------------------------------------------------

    /// `primary` buttons are filled with the accent; disabled ones are dimmed.
    fn button(&self, dc: HDC, r: RECT, label: &str, hovered: bool, primary: bool, enabled: bool) {
        let t = crate::ui::theme();
        let (bg, fg) = match (enabled, primary, hovered) {
            (false, _, _) => (t.card, t.subtle),
            (true, true, _) => (t.accent, t.accent_text),
            (true, false, true) => (t.chip_hover, t.text),
            (true, false, false) => (t.chip, t.text),
        };
        round_rect(dc, r, self.s(5), bg, None);
        draw_text(dc, self.fonts.body, fg, label, r, DT_CENTER | DT_VCENTER);
    }

    fn draw_field(&self, dc: HDC, r: RECT, field: &TextField, placeholder: &str, focused: bool) {
        let t = crate::ui::theme();
        round_rect(
            dc,
            r,
            self.s(5),
            t.chip,
            Some(if focused { t.accent } else { t.chip }),
        );
        let inner = RECT {
            left: r.left + self.s(10),
            right: r.right - self.s(10),
            ..r
        };
        let caret_x = if field.text.is_empty() {
            draw_text(
                dc,
                self.fonts.body,
                t.subtle,
                placeholder,
                inner,
                DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
            );
            inner.left
        } else {
            let start = view_start(dc, self.fonts.body, field, inner.right - inner.left);
            // DrawText clips to the rectangle.
            draw_text(
                dc,
                self.fonts.body,
                t.text,
                &field.text[start..],
                inner,
                DT_LEFT | DT_VCENTER,
            );
            inner.left + text_width(dc, self.fonts.body, &field.text[start..field.caret])
        };
        if focused {
            let mid = (r.top + r.bottom) / 2;
            fill(
                dc,
                RECT {
                    left: caret_x,
                    top: mid - self.s(8),
                    right: caret_x + self.s(1).max(1),
                    bottom: mid + self.s(8),
                },
                t.accent,
            );
        }
    }

    /// The footer's status line: what happened last, or what is wrong.
    fn status(&self) -> (String, Tone) {
        if self.saving {
            return ("Saving: waiting for administrator approval…".into(), Tone::Quiet);
        }
        if let Some(e) = &self.load_error {
            return (e.clone(), Tone::Error);
        }
        if let Some(m) = &self.message {
            return m.clone();
        }
        let focus_line = match self.hover {
            Hit::Row(l) | Hit::Toggle(l) | Hit::Edit(l) | Hit::Delete(l) => Some(l),
            _ => self.selected,
        };
        if let Some(p) = focus_line
            .and_then(|l| self.problems.get(&l))
            .and_then(|p| p.first())
        {
            return (p.message(), Tone::Warn);
        }
        match self.problems.len() {
            0 => (String::new(), Tone::Quiet),
            1 => ("1 entry has a warning".into(), Tone::Warn),
            n => (format!("{n} entries have warnings"), Tone::Warn),
        }
    }

    fn paint(&self) {
        let t = crate::ui::theme();
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(self.hwnd, &mut ps);
            let rc = self.client();
            let dc = CreateCompatibleDC(Some(hdc));
            let bmp = CreateCompatibleBitmap(hdc, rc.right, rc.bottom);
            let old = SelectObject(dc, bmp.into());
            fill(dc, rc, t.bg);
            SetBkMode(dc, TRANSPARENT);
            self.paint_header(dc, rc);
            self.paint_rows(dc, rc);
            self.paint_panel(dc, rc);
            self.paint_footer(dc);
            let _ = BitBlt(hdc, 0, 0, rc.right, rc.bottom, Some(dc), 0, 0, SRCCOPY);
            SelectObject(dc, old);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(dc);
            let _ = EndPaint(self.hwnd, &ps);
        }
    }

    fn paint_header(&self, dc: HDC, rc: RECT) {
        let t = crate::ui::theme();
        let m = self.s(MARGIN);
        let title = RECT {
            left: m,
            top: self.s(12),
            right: rc.right - m,
            bottom: self.s(42),
        };
        draw_text(dc, self.fonts.title, t.text, TITLE, title, DT_LEFT | DT_VCENTER);
        if self.dirty {
            draw_text(
                dc,
                self.fonts.body,
                warn_color(&t),
                "\u{25CF}  Unsaved changes",
                title,
                DT_RIGHT | DT_VCENTER,
            );
        }
        let total = self.hosts.entries().count();
        let off = self.hosts.entries().filter(|(_, e)| !e.enabled).count();
        let mut counts = match total {
            1 => format!("1 entry, {off} off"),
            n => format!("{n} entries, {off} off"),
        };
        if self.hosts.encoding() == parse::Encoding::Latin1 {
            // Characters beyond Latin-1 typed into such a file are saved as `?`.
            counts.push_str("  ·  ANSI file");
        }
        let counts_w = text_width(dc, self.fonts.small, &counts);
        let line = RECT {
            left: m,
            top: self.s(42),
            right: rc.right - m,
            bottom: self.s(60),
        };
        draw_text(
            dc,
            self.fonts.small,
            t.subtle,
            &counts,
            line,
            DT_RIGHT | DT_VCENTER,
        );
        draw_text(
            dc,
            self.fonts.small,
            t.subtle,
            &self.path.display().to_string(),
            RECT {
                right: line.right - counts_w - self.s(16),
                ..line
            },
            DT_LEFT | DT_VCENTER | DT_PATH_ELLIPSIS,
        );

        self.draw_field(
            dc,
            self.filter_rect(),
            &self.filter,
            "Filter by address, host name or comment",
            self.focus == Focus::Filter,
        );
        self.button(
            dc,
            self.add_rect(),
            "Add entry",
            self.hover == Hit::Add,
            false,
            !self.saving,
        );

        let c = self.columns(RECT {
            left: m,
            top: self.s(COLUMNS_TOP),
            right: rc.right - m,
            bottom: self.s(LIST_TOP),
        });
        let check = RECT {
            left: m,
            right: c.address.left,
            ..c.address
        };
        for (r, label, fmt) in [
            (check, "On", DT_CENTER),
            (c.address, "Address", DT_LEFT),
            (c.hosts, "Host names", DT_LEFT),
            (c.comment, "Comment", DT_LEFT),
        ] {
            draw_text(dc, self.fonts.small, t.subtle, label, r, fmt | DT_VCENTER);
        }
    }

    fn paint_rows(&self, dc: HDC, rc: RECT) {
        let t = crate::ui::theme();
        let m = self.s(MARGIN);
        if self.rows.is_empty() {
            let text = if self.load_error.is_some() {
                "The hosts file could not be read."
            } else if self.hosts.entries().next().is_none() {
                "No entries yet: \"Add entry\" maps a host name to an address."
            } else {
                "No entry matches the filter."
            };
            let r = self.row_rect(0);
            round_rect(dc, r, self.s(6), t.card, None);
            draw_text(
                dc,
                self.fonts.body,
                t.subtle,
                text,
                RECT {
                    left: r.left + self.s(16),
                    right: r.right - self.s(16),
                    ..r
                },
                DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
            );
        }
        for v in 0..self.visible_rows() {
            let Some(&line) = self.rows.get(self.scroll + v) else {
                break;
            };
            let Some(e) = self.hosts.entry(line) else { continue };
            let r = self.row_rect(v);
            let editing = self.draft.as_ref().is_some_and(|d| d.line == Some(line));
            let bg = if self.selected == Some(line) || editing {
                t.selected
            } else {
                t.card
            };
            round_rect(dc, r, self.s(6), bg, if editing { Some(t.accent) } else { None });
            let c = self.columns(r);

            if e.enabled {
                round_rect(dc, c.check, self.s(4), t.accent, None);
                draw_text(
                    dc,
                    self.fonts.glyph,
                    t.accent_text,
                    "\u{E73E}", // CheckMark
                    c.check,
                    DT_CENTER | DT_VCENTER,
                );
            } else {
                let hovered = self.hover == Hit::Toggle(line);
                round_rect(
                    dc,
                    c.check,
                    self.s(4),
                    bg,
                    Some(if hovered { t.text } else { t.subtle }),
                );
            }

            let problems = self.problems.get(&line);
            let bad_address = problems.is_some_and(|p| p.contains(&Problem::InvalidAddress));
            let main = if !e.enabled {
                t.subtle
            } else if bad_address {
                t.danger
            } else {
                t.text
            };
            let fmt = DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS;
            draw_text(dc, self.fonts.body, main, &e.address, c.address, fmt);
            draw_text(
                dc,
                self.fonts.body,
                if e.enabled { t.text } else { t.subtle },
                &e.hosts.join("  "),
                c.hosts,
                fmt,
            );
            draw_text(dc, self.fonts.small, t.subtle, &e.comment, c.comment, fmt);
            if problems.is_some() {
                draw_text(
                    dc,
                    self.fonts.glyph,
                    warn_color(&t),
                    "\u{E7BA}", // Warning
                    c.warn,
                    DT_CENTER | DT_VCENTER,
                );
            }
            for (rect, glyph, hit) in [
                (c.edit, "\u{E70F}", Hit::Edit(line)),     // Edit
                (c.delete, "\u{E74D}", Hit::Delete(line)), // Delete
            ] {
                let hovered = self.hover == hit && !self.saving;
                if hovered {
                    let pad = self.s(4);
                    round_rect(
                        dc,
                        RECT {
                            left: rect.left + pad,
                            top: rect.top + pad,
                            right: rect.right - pad,
                            bottom: rect.bottom - pad,
                        },
                        self.s(4),
                        t.chip_hover,
                        None,
                    );
                }
                let color = match (hovered, hit) {
                    (true, Hit::Delete(_)) => t.danger,
                    (true, _) => t.text,
                    _ => t.subtle,
                };
                draw_text(dc, self.fonts.glyph, color, glyph, rect, DT_CENTER | DT_VCENTER);
            }
        }
        if self.rows.len() > self.visible_rows() {
            let shown = format!(
                "{}–{} of {}",
                self.scroll + 1,
                (self.scroll + self.visible_rows()).min(self.rows.len()),
                self.rows.len()
            );
            draw_text(
                dc,
                self.fonts.small,
                t.subtle,
                &shown,
                RECT {
                    left: m,
                    top: self.s(COLUMNS_TOP),
                    right: rc.right - m,
                    bottom: self.s(LIST_TOP),
                },
                DT_RIGHT | DT_VCENTER,
            );
        }
    }

    fn paint_panel(&self, dc: HDC, rc: RECT) {
        let t = crate::ui::theme();
        let Some(d) = &self.draft else { return };
        let top = self.list_bottom();
        fill(
            dc,
            RECT {
                left: 0,
                top,
                right: rc.right,
                bottom: self.footer_top(),
            },
            t.card,
        );
        let (fields, cancel, apply) = self.panel_rects();
        let title = if d.line.is_some() {
            "Edit entry"
        } else {
            "New entry"
        };
        let labels = ["Address", "Host names (separated by spaces)", "Comment"];
        let placeholders = ["127.0.0.1", "example.local", "optional"];
        for i in 0..3 {
            let label = RECT {
                left: fields[i].left,
                top: top + self.s(8),
                right: fields[i].right,
                bottom: fields[i].top - self.s(2),
            };
            let text = if i == 0 {
                format!("{title}  ·  {}", labels[0])
            } else {
                labels[i].to_string()
            };
            draw_text(
                dc,
                self.fonts.small,
                t.subtle,
                &text,
                label,
                DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
            );
            self.draw_field(
                dc,
                fields[i],
                &d.fields[i],
                placeholders[i],
                self.focus == Focus::Field(i),
            );
        }
        // Live check of the draft: what stops it, or what is worth knowing.
        let entry = d.entry();
        let (note, color) = match d.error {
            Some(e) => (e.to_string(), t.danger),
            None => match self.hosts.problems_for(&entry, d.line).first() {
                Some(p) => (p.message(), warn_color(&t)),
                None => (
                    "Enter applies, Esc cancels. Nothing is written until you save.".into(),
                    t.subtle,
                ),
            },
        };
        draw_text(
            dc,
            self.fonts.small,
            color,
            &note,
            RECT {
                left: self.s(MARGIN),
                top: cancel.top,
                right: cancel.left - self.s(12),
                bottom: cancel.bottom,
            },
            DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
        );
        self.button(dc, cancel, "Cancel", self.hover == Hit::Cancel, false, true);
        let label = if d.line.is_some() { "Apply" } else { "Add" };
        self.button(dc, apply, label, self.hover == Hit::Apply, true, !self.saving);
    }

    fn paint_footer(&self, dc: HDC) {
        let (status, revert, save) = self.footer_rects();
        let t = crate::ui::theme();
        let (text, tone) = self.status();
        let color = tone.color(&t);
        draw_text(
            dc,
            self.fonts.small,
            color,
            &text,
            status,
            DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
        );
        let can_revert = (self.dirty || self.overwrite) && !self.saving;
        self.button(dc, revert, "Revert", self.hover == Hit::Revert, false, can_revert);
        let can_save = self.dirty && !self.saving && self.load_error.is_none();
        let label = if self.saving { "Saving…" } else { "Save" };
        self.button(dc, save, label, self.hover == Hit::Save, can_save, can_save);
    }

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
                self.refresh();
            }
            WM_GETMINMAXINFO => {
                let (w, h) = self.outer_size(MIN_WIDTH, MIN_HEIGHT);
                let info = unsafe { &mut *(lp.0 as *mut MINMAXINFO) };
                info.ptMinTrackSize = POINT { x: w, y: h };
            }
            WM_DPICHANGED => {
                self.dpi = (wp.0 & 0xFFFF) as u32;
                self.fonts = Fonts::new(self.dpi);
                let r = unsafe { &*(lp.0 as *const RECT) };
                unsafe {
                    let _ = SetWindowPos(
                        self.hwnd,
                        None,
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
                self.refresh();
            }
            WM_APP_SAVED => self.saved(wp.0 as u32),
            WM_MOUSEMOVE => {
                let hit = self.hit(point());
                if hit != self.hover {
                    self.hover = hit;
                    self.refresh();
                }
            }
            WM_MOUSEWHEEL => {
                let delta = (wp.0 >> 16) as i16 as i32 / WHEEL_DELTA as i32;
                let max = self.rows.len().saturating_sub(self.visible_rows()) as i32;
                self.scroll = (self.scroll as i32 - delta * 3).clamp(0, max) as usize;
                // The row under the cursor changed.
                let mut pt = POINT::default();
                unsafe {
                    let _ = GetCursorPos(&mut pt);
                    let _ = windows::Win32::Graphics::Gdi::ScreenToClient(self.hwnd, &mut pt);
                }
                self.hover = self.hit(pt);
                self.refresh();
            }
            WM_SETCURSOR if (lp.0 & 0xFFFF) as u32 == 1 => unsafe {
                let cursor = match self.hover {
                    Hit::None | Hit::Row(_) => IDC_ARROW,
                    Hit::Filter | Hit::Field(_) => IDC_IBEAM,
                    _ => IDC_HAND,
                };
                SetCursor(LoadCursorW(None, cursor).ok());
                return Some(LRESULT(1));
            },
            WM_LBUTTONUP => self.click(point()),
            WM_LBUTTONDBLCLK => {
                if let (Hit::Row(line), false) = (self.hit(point()), self.saving) {
                    self.open_draft(Some(line));
                }
            }
            WM_KEYDOWN => self.key_down(VIRTUAL_KEY(wp.0 as u16)),
            WM_CHAR => self.type_char(wp.0 as u16),
            WM_CLOSE => self.try_close(),
            _ => return None,
        }
        Some(LRESULT(0))
    }
}

/// First byte of `field` to draw so the caret stays inside `width` pixels.
pub(crate) fn view_start(dc: HDC, font: HFONT, field: &TextField, width: i32) -> usize {
    let before = &field.text[..field.caret];
    if text_width(dc, font, before) <= width {
        return 0;
    }
    // The width of `before[i..]` shrinks as `i` grows: a binary search for the first start
    // that fits keeps long values (a 30,000-character variable) quick to draw.
    let starts: Vec<usize> = before.char_indices().map(|(i, _)| i).collect();
    let fits = starts.partition_point(|&i| text_width(dc, font, &before[i..]) > width);
    starts.get(fits).copied().unwrap_or(field.caret)
}

impl Drop for Window {
    fn drop(&mut self) {
        for icon in self.app_icons {
            unsafe {
                let _ = DestroyIcon(icon);
            }
        }
    }
}

fn close() {
    if let Some(win) = unsafe { WINDOW.load(Ordering::Relaxed).as_ref() } {
        unsafe {
            let _ = DestroyWindow(win.hwnd); // WM_NCDESTROY frees the rest
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lp.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
    }
    let me = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Window;
    if msg == WM_NCDESTROY {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        if !me.is_null() {
            WINDOW.store(std::ptr::null_mut(), Ordering::Relaxed);
            drop(Box::from_raw(me));
        }
    } else if let Some(win) = me.as_mut() {
        win.hwnd = hwnd;
        if let Some(r) = win.handle(msg, wp, lp) {
            return r;
        }
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rusttoys-hosts-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn replace_backs_up_then_writes() {
        let dir = temp_dir("replace");
        let hosts = dir.join("hosts");
        std::fs::write(&hosts, b"# old\r\n").unwrap();
        replace_hosts(&hosts, b"127.0.0.1 new\r\n").unwrap();
        assert_eq!(std::fs::read(&hosts).unwrap(), b"127.0.0.1 new\r\n");
        assert_eq!(std::fs::read(dir.join(BACKUP_NAME)).unwrap(), b"# old\r\n");
        // No hosts file yet: nothing to back up, the file is created.
        let fresh = dir.join("sub");
        std::fs::create_dir_all(&fresh).unwrap();
        replace_hosts(&fresh.join("hosts"), b"x").unwrap();
        assert!(!fresh.join(BACKUP_NAME).exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn replace_reports_a_read_only_file() {
        let dir = temp_dir("readonly");
        let hosts = dir.join("hosts");
        std::fs::write(&hosts, b"old").unwrap();
        let mut perms = std::fs::metadata(&hosts).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&hosts, perms.clone()).unwrap();
        assert!(matches!(replace_hosts(&hosts, b"new"), Err(SaveError::Write(_))));
        assert_eq!(std::fs::read(&hosts).unwrap(), b"old");
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        std::fs::set_permissions(&hosts, perms).unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn helper_accepts_only_editor_temp_files() {
        let path = write_temp(b"127.0.0.1 a\r\n").unwrap();
        assert_eq!(read_temp(&path).unwrap(), b"127.0.0.1 a\r\n");
        let _ = std::fs::remove_file(&path);
        assert_eq!(read_temp(&path), Err(SaveError::BadFile), "missing");

        let dir = temp_dir("names");
        for name in ["hosts", "rusttoys-hosts-x.txt", "evil.tmp"] {
            let p = dir.join(name);
            std::fs::write(&p, b"x").unwrap();
            assert_eq!(read_temp(&p), Err(SaveError::BadFile), "{name}");
        }
        let binary = dir.join(format!("{TEMP_PREFIX}bin.tmp"));
        std::fs::write(&binary, b"a\0b").unwrap();
        assert_eq!(read_temp(&binary), Err(SaveError::BadFile));
        assert_eq!(
            read_temp(Path::new("rusttoys-hosts-1.tmp")),
            Err(SaveError::BadFile),
            "relative"
        );
        let folder = dir.join(format!("{TEMP_PREFIX}dir.tmp"));
        std::fs::create_dir_all(&folder).unwrap();
        assert_eq!(read_temp(&folder), Err(SaveError::BadFile));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn exit_codes_map_to_messages() {
        for e in [
            SaveError::BadFile,
            SaveError::Backup(String::new()),
            SaveError::Write(String::new()),
        ] {
            assert_eq!(save_result_message(e.code()).0, e.message());
        }
        assert!(save_result_message(EXIT_OK).0.starts_with("Saved"));
        assert!(save_result_message(CANCELLED).0.contains("declined"));
        assert!(save_result_message(77).0.contains("77"));
    }

    #[test]
    fn text_field_editing() {
        let mut f = TextField::with("héllo");
        assert_eq!(f.caret, f.text.len());
        assert!(f.key(VK_LEFT));
        f.type_unit(b'!' as u16);
        assert_eq!(f.text, "héll!o");
        f.key(VK_HOME);
        f.key(VK_RIGHT);
        f.key(VK_RIGHT);
        f.key(VK_DELETE);
        assert_eq!(f.text, "hél!o");
        f.type_unit(0x08);
        assert_eq!(f.text, "hl!o");
        f.key(VK_END);
        f.insert(" two\twords\r\nignored");
        assert_eq!(f.text, "hl!o two words");
        f.type_unit(0x7F);
        assert_eq!(f.text, "hl!o two ");
        f.type_unit(0xD83D);
        f.type_unit(0xDE00);
        assert_eq!(f.text, "hl!o two 😀");
        assert!(!f.type_unit(0x0D), "control characters are ignored");
        f.clear();
        assert!(f.text.is_empty() && f.caret == 0);
        f.key(VK_LEFT);
        f.type_unit(0x08);
        assert_eq!(f.caret, 0, "nothing to move over or delete");
    }

    #[test]
    fn draft_reads_its_fields() {
        let d = Draft {
            line: None,
            enabled: true,
            fields: [
                TextField::with(" 10.0.0.1 "),
                TextField::with("a.local   b.local "),
                TextField::with("  note "),
            ],
            error: None,
        };
        let e = d.entry();
        assert_eq!(e.address, "10.0.0.1");
        assert_eq!(e.hosts, ["a.local", "b.local"]);
        assert_eq!(e.comment, "note");
        assert!(e.well_formed().is_ok());
    }
}
