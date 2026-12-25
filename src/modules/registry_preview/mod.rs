//! Registry Preview: see what a `.reg` file would change before importing it.
//!
//! While the module is enabled, "Preview" sits in Explorer's context menu of `.reg` files
//! (a per-user verb under HKCU, removed when the module is disabled). The window shows
//! the file's keys as a tree on the left and, on the right, the values of the selected
//! key compared with the registry as it is now: new, changed (current → new), same,
//! deleted. The file is parsed by [`parse`] (pure Rust), folded and compared by [`diff`]
//! against [`live`], which only ever reads (`KEY_READ`). Parsing and comparing run on a
//! worker thread, so a huge export never freezes the window.
//!
//! **Import** runs `reg.exe import <file>` after a confirmation: elevated (one UAC prompt,
//! waited for on a worker thread) when the file writes outside HKEY_CURRENT_USER,
//! otherwise as the user. The comparison is then refreshed. "Open in Regedit" sets
//! Regedit's `LastKey` and starts it, and only on that explicit click. The window exists
//! only while open: the module holds nothing else.

pub mod diff;
pub mod live;
pub mod parse;

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicPtr, Ordering};

use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, COLORREF, ERROR_CANCELLED, HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Globalization::{MultiByteToWideChar, CP_ACP, CP_OEMCP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, EndPaint,
    GetMonitorInfoW, IntersectClipRect, InvalidateRect, MonitorFromPoint, RestoreDC, SaveDC, ScreenToClient,
    SelectObject, SetBkMode, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_PATH_ELLIPSIS, DT_RIGHT, DT_VCENTER,
    FW_NORMAL, FW_SEMIBOLD, HDC, HFONT, MONITORINFO, MONITOR_DEFAULTTONEAREST, PAINTSTRUCT, SRCCOPY,
    TRANSPARENT,
};
use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{
    RegDeleteTreeW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetExitCodeProcess, OpenProcessToken, WaitForSingleObject, INFINITE,
};
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, VIRTUAL_KEY, VK_CONTROL, VK_DOWN, VK_END, VK_ESCAPE, VK_F5, VK_HOME, VK_NEXT, VK_PRIOR,
    VK_UP,
};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FileOpenDialog, IFileOpenDialog, ShellExecuteExW, ShellExecuteW, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM,
    SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow, GetClientRect, GetCursorPos,
    GetWindowLongPtrW, IsIconic, LoadCursorW, MessageBoxW, PostMessageW, RegisterClassExW, SendMessageW,
    SetCursor, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow,
    CREATESTRUCTW, GWLP_USERDATA, HICON, ICON_BIG, ICON_SMALL, IDC_ARROW, IDC_HAND, IDYES, MB_DEFBUTTON2,
    MB_ICONWARNING, MB_YESNO, MINMAXINFO, SWP_NOACTIVATE, SWP_NOZORDER, SW_HIDE, SW_RESTORE, SW_SHOW,
    SW_SHOWNORMAL, WHEEL_DELTA, WINDOW_EX_STYLE, WM_APP, WM_CLOSE, WM_DPICHANGED, WM_ERASEBKGND,
    WM_GETMINMAXINFO, WM_KEYDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCCREATE, WM_NCDESTROY,
    WM_PAINT, WM_SETCURSOR, WM_SETICON, WM_SIZE, WNDCLASSEXW, WS_OVERLAPPEDWINDOW,
};

use super::Module;
use crate::config::Config;
use crate::ui::{contains, draw_text, fill, font, round_rect};
use crate::util::{app_icon, rgb, scale, wide};
use diff::{KeyPlan, KeyResult, KeyStatus, Summary, TreeRow, ValueStatus};
use parse::{KeyPath, RegFile};

const CLASS: PCWSTR = w!("RustToysRegistryPreview");
const TITLE: &str = "Registry Preview";
const VERB: &str = "RustToys.RegistryPreview";
/// A worker finished reading the file: wParam = generation, lParam = `Box<Loaded>`.
const WM_APP_LOADED: u32 = WM_APP + 1;
/// `reg.exe import` finished: wParam = exit code, lParam = `Box<String>` (its message).
const WM_APP_IMPORTED: u32 = WM_APP + 2;

/// Larger files (a full HKLM export) are refused rather than parsed for minutes.
const MAX_SIZE: u64 = 256 << 20;
const CANCELLED: u32 = ERROR_CANCELLED.0;
const LAUNCH_FAILED: u32 = u32::MAX;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const REGEDIT_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Applets\\Regedit";

// Layout, in 96-DPI pixels.
const WIDTH: i32 = 1000;
const HEIGHT: i32 = 660;
const MIN_WIDTH: i32 = 720;
const MIN_HEIGHT: i32 = 480;
const MARGIN: i32 = 20;
const TOOLBAR_TOP: i32 = 76;
const CONTROL_H: i32 = 32;
const PANES_TOP: i32 = 122;
const FOOTER: i32 = 48;
const GAP: i32 = 12;
const TREE_ROW: i32 = 26;
const INDENT: i32 = 14;
const KEY_HEAD: i32 = 58;
const COLUMNS_H: i32 = 24;
const LINE_H: i32 = 18;
const ROW_PAD: i32 = 6;
/// Lines of data shown per value at most.
const MAX_LINES: usize = 8;

#[derive(Default)]
pub struct RegistryPreview;

impl Module for RegistryPreview {
    fn id(&self) -> &'static str {
        "registry_preview"
    }
    fn name(&self) -> &'static str {
        TITLE
    }
    fn description(&self) -> &'static str {
        "Right-click a .reg file: see key by key what it would change in the registry, then import it"
    }
    fn glyph(&self) -> char {
        '\u{E943}' // Code
    }
    fn enable(&mut self, _cfg: &Config) {
        set_context_menu(true);
    }
    fn disable(&mut self) {
        set_context_menu(false);
        close();
    }
    fn activate(&mut self) {
        let owner = unsafe { WINDOW.load(Ordering::Relaxed).as_ref() }.map(|w| w.hwnd);
        if let Some(path) = pick_file(owner) {
            open_file(path);
        }
    }
    fn activate_with(&mut self, arg: &str) {
        let path = PathBuf::from(arg.trim().trim_matches('"'));
        if !path.is_file() {
            crate::notify(TITLE, &format!("\"{}\" is not a file.", path.display()));
            return;
        }
        open_file(path);
    }
    fn in_tray(&self) -> bool {
        true
    }
    fn tray_action(&self) -> bool {
        true
    }
}

fn open_file(path: PathBuf) {
    match unsafe { WINDOW.load(Ordering::Relaxed).as_mut() } {
        Some(win) if win.importing => {
            win.bring_to_front();
            crate::notify(TITLE, "Wait for the import in progress to finish.");
        }
        Some(win) => {
            win.message = None;
            win.load_file(path);
            win.bring_to_front();
        }
        None => Window::open(path),
    }
}

// ---------------------------------------------------------------------------
// Explorer integration and the file picker

fn set_context_menu(on: bool) {
    let Ok(exe) = std::env::current_exe() else { return };
    let exe = exe.display().to_string();
    let key = format!("Software\\Classes\\SystemFileAssociations\\.reg\\shell\\{VERB}");
    unsafe {
        if !on {
            let _ = RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(key));
            return;
        }
        let set = |sub: &str, name: Option<&str>, value: &str| {
            let sub = wide(sub);
            let name = name.map(wide);
            let value = wide(value);
            let _ = RegSetKeyValueW(
                HKEY_CURRENT_USER,
                PCWSTR(sub.as_ptr()),
                name.as_ref().map_or(PCWSTR::null(), |n| PCWSTR(n.as_ptr())),
                REG_SZ.0,
                Some(value.as_ptr() as *const _),
                (value.len() * 2) as u32,
            );
        };
        set(&key, None, "Preview");
        set(&key, Some("Icon"), &format!("\"{exe}\",0"));
        set(&key, Some("MultiSelectModel"), "Single");
        set(
            &format!("{key}\\command"),
            None,
            &format!("\"{exe}\" --run registry_preview \"%1\""),
        );
    }
}

/// "Open a registry file" (`IFileOpenDialog`). Modal; `None` when cancelled.
fn pick_file(owner: Option<HWND>) -> Option<PathBuf> {
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let filters = [
            COMDLG_FILTERSPEC {
                pszName: w!("Registry files (*.reg)"),
                pszSpec: w!("*.reg"),
            },
            COMDLG_FILTERSPEC {
                pszName: w!("All files (*.*)"),
                pszSpec: w!("*.*"),
            },
        ];
        let _ = dialog.SetFileTypes(&filters);
        let _ = dialog.SetDefaultExtension(w!("reg"));
        let _ = dialog.SetTitle(w!("Preview a registry file"));
        if let Ok(options) = dialog.GetOptions() {
            let _ = dialog.SetOptions(options | FOS_FILEMUSTEXIST | FOS_FORCEFILESYSTEM);
        }
        dialog.Show(owner).ok()?;
        let item = dialog.GetResult().ok()?;
        let name = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = name.to_string().ok();
        CoTaskMemFree(Some(name.0 as *const _));
        path.map(PathBuf::from)
    }
}

// ---------------------------------------------------------------------------
// Reading and comparing (worker thread)

/// Everything the window shows about a file.
struct Loaded {
    file: RegFile,
    plans: Vec<KeyPlan>,
    results: Vec<KeyResult>,
    tree: Vec<TreeRow>,
    summary: Summary,
    /// Writes outside HKEY_CURRENT_USER.
    needs_admin: bool,
}

/// Text in the system's ANSI (or OEM) code page.
fn code_page_text(bytes: &[u8], code_page: u32) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    unsafe {
        let n = MultiByteToWideChar(code_page, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), bytes, None);
        if n <= 0 {
            return bytes.iter().map(|&b| parse::cp1252(b)).collect();
        }
        let mut buf = vec![0u16; n as usize];
        let n = MultiByteToWideChar(code_page, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), bytes, Some(&mut buf));
        String::from_utf16_lossy(&buf[..n.max(0) as usize])
    }
}

fn analyze(path: &Path) -> Result<Loaded, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("Cannot read the file ({e})."))?;
    if meta.len() > MAX_SIZE {
        return Err(format!(
            "The file is too large to preview ({} MB; the limit is {} MB).",
            meta.len() >> 20,
            MAX_SIZE >> 20
        ));
    }
    let bytes = std::fs::read(path).map_err(|e| format!("Cannot read the file ({e})."))?;
    let text = parse::decode_text_with(&bytes, |b| code_page_text(b, CP_ACP));
    let file = parse::parse_text(&text).map_err(|e| e.message)?;
    let plans = diff::plan(&file);
    let results = diff::compare(&plans, &live::System);
    let changed: Vec<bool> = results.iter().map(KeyResult::has_changes).collect();
    let tree = diff::build_tree(&plans, &changed);
    let summary = diff::summarize(&plans, &results);
    let needs_admin = plans.iter().any(|p| p.path.root.needs_admin());
    Ok(Loaded {
        file,
        plans,
        results,
        tree,
        summary,
        needs_admin,
    })
}

// ---------------------------------------------------------------------------
// Importing (worker thread) and Regedit

fn system_exe(name: &str) -> PathBuf {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
    Path::new(&root).join("System32").join(name)
}

fn is_elevated() -> bool {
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

/// Runs `reg.exe import <file>`, elevated (UAC prompt) when asked, and waits for it.
/// Returns its exit code (or [`CANCELLED`], [`LAUNCH_FAILED`]) and what it printed.
/// Blocks: worker thread only.
fn run_import(owner: isize, file: &Path, elevate: bool) -> (u32, String) {
    let reg = system_exe("reg.exe");
    if !elevate {
        let out = std::process::Command::new(&reg)
            .arg("import")
            .arg(file)
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        return match out {
            Ok(out) => {
                let mut text = code_page_text(&out.stderr, CP_OEMCP);
                text.push('\n');
                text.push_str(&code_page_text(&out.stdout, CP_OEMCP));
                let first = text
                    .lines()
                    .map(str::trim)
                    .find(|l| !l.is_empty())
                    .unwrap_or("")
                    .to_string();
                (out.status.code().map_or(LAUNCH_FAILED, |c| c as u32), first)
            }
            Err(e) => (LAUNCH_FAILED, e.to_string()),
        };
    }
    let exe = wide(&reg.display().to_string());
    let params = wide(&format!("import \"{}\"", file.display()));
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
        let result = match ShellExecuteExW(&mut info) {
            Err(e) if e.code() == ERROR_CANCELLED.to_hresult() => (CANCELLED, String::new()),
            Err(e) => (LAUNCH_FAILED, e.message()),
            Ok(()) if info.hProcess.is_invalid() => (LAUNCH_FAILED, String::new()),
            Ok(()) => {
                WaitForSingleObject(info.hProcess, INFINITE);
                let mut code = LAUNCH_FAILED;
                if GetExitCodeProcess(info.hProcess, &mut code).is_err() {
                    code = LAUNCH_FAILED;
                }
                let _ = CloseHandle(info.hProcess);
                (code, String::new())
            }
        };
        if com {
            CoUninitialize();
        }
        result
    }
}

/// The footer message for the outcome of an import.
fn import_message(code: u32, detail: &str) -> (String, Tone) {
    let detail = detail.trim();
    let with = |s: &str| {
        if detail.is_empty() {
            format!("{s}.")
        } else {
            format!("{s}: {detail}")
        }
    };
    match code {
        0 => (
            "Imported. The comparison now shows the registry after the import.".into(),
            Tone::Ok,
        ),
        CANCELLED => (
            "Not imported: administrator approval was declined.".into(),
            Tone::Warn,
        ),
        LAUNCH_FAILED => (with("Not imported: could not start reg.exe"), Tone::Error),
        other => (
            with(&format!(
                "Import failed (reg.exe exit code {other}); part of it may have been applied"
            )),
            Tone::Error,
        ),
    }
}

/// The `LastKey` Regedit opens at for `path`, keeping the localized "Computer" prefix
/// Regedit itself last wrote.
fn regedit_last_key(previous: Option<&str>, path: &KeyPath) -> String {
    let prefix = previous
        .and_then(|p| p.find("\\HKEY_").map(|i| &p[..i]))
        .filter(|p| !p.is_empty() && !p.contains('\\'))
        .unwrap_or("Computer");
    format!("{prefix}\\{}", path.display())
}

fn read_last_key() -> Option<String> {
    let mut buf = vec![0u16; 2048];
    let mut size = (buf.len() * 2) as u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(REGEDIT_KEY),
            w!("LastKey"),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut size),
        )
    };
    if r.is_err() {
        return None;
    }
    let n = (size as usize / 2).min(buf.len());
    Some(
        String::from_utf16_lossy(&buf[..n])
            .trim_end_matches('\0')
            .to_string(),
    )
}

/// Points Regedit at `path` (or its closest existing parent) and starts a new instance
/// of it. Only on an explicit click: it writes Regedit's `LastKey` under HKCU.
/// Returns the key Regedit will show.
fn open_in_regedit(path: &KeyPath) -> KeyPath {
    let target = live::nearest_existing(path);
    let last = wide(&regedit_last_key(read_last_key().as_deref(), &target));
    let key = wide(REGEDIT_KEY);
    unsafe {
        let _ = RegSetKeyValueW(
            HKEY_CURRENT_USER,
            PCWSTR(key.as_ptr()),
            w!("LastKey"),
            REG_SZ.0,
            Some(last.as_ptr() as *const _),
            (last.len() * 2) as u32,
        );
    }
    // Regedit asks for elevation: start it off the UI thread so the prompt never blocks it.
    std::thread::spawn(|| unsafe {
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).is_ok();
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        let regedit = HSTRING::from(Path::new(&root).join("regedit.exe").as_os_str());
        // `-m` opens a new window even when Regedit is already running, so it reads LastKey.
        let r = ShellExecuteW(
            None,
            w!("open"),
            &regedit,
            w!("-m"),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
        if r.0 as usize <= 32 {
            crate::notify(TITLE, "Regedit did not start.");
        }
        if com {
            CoUninitialize();
        }
    });
    target
}

// ---------------------------------------------------------------------------
// Window

/// How a message or status is coloured: a role, so theme changes repaint it right.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tone {
    Ok,
    Normal,
    Quiet,
    Warn,
    Error,
}

impl Tone {
    fn color(self, t: &crate::theme::Theme) -> COLORREF {
        match self {
            Tone::Ok => t.accent,
            Tone::Normal => t.text,
            Tone::Quiet => t.subtle,
            Tone::Warn => {
                if t.dark {
                    rgb(0xFF, 0xC8, 0x57)
                } else {
                    rgb(0x9A, 0x67, 0x00)
                }
            }
            Tone::Error => t.danger,
        }
    }
}

/// A row of the tree pane.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Item {
    /// "Problems (N)": the lines of the file that could not be read.
    Problems,
    /// Index into the tree rows.
    Row(usize),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Hit {
    None,
    OnlyChanges,
    Open,
    Refresh,
    Regedit,
    Import,
    Tree(usize),
}

/// One cell of the values list: lines of text, or a dimmed placeholder.
struct Cell {
    lines: Vec<String>,
    quiet: bool,
}

impl Cell {
    fn text(lines: Vec<String>) -> Self {
        let mut lines = lines;
        if lines.len() > MAX_LINES {
            lines.truncate(MAX_LINES - 1);
            lines.push("…".into());
        }
        Cell { lines, quiet: false }
    }

    fn quiet(s: &str) -> Self {
        Cell {
            lines: vec![s.to_string()],
            quiet: true,
        }
    }
}

/// One row of the values list.
struct ValueRow {
    name: String,
    kind: String,
    status: &'static str,
    tone: Tone,
    current: Cell,
    new: Cell,
}

impl ValueRow {
    fn lines(&self) -> usize {
        self.current.lines.len().max(self.new.lines.len()).max(1)
    }
}

fn value_row(v: &parse::ValueLine, status: &ValueStatus) -> ValueRow {
    let name = if v.name.is_empty() {
        "(Default)".to_string()
    } else {
        v.name.clone()
    };
    let kind = match (&v.data, status) {
        (Some(d), ValueStatus::Changed(old)) if old.kind != d.kind => {
            format!("{} → {}", diff::type_name(old.kind), diff::type_name(d.kind))
        }
        (Some(d), _) => diff::type_name(d.kind),
        (None, ValueStatus::Delete(old)) => diff::type_name(old.kind),
        (None, _) => "—".into(),
    };
    let new = match &v.data {
        Some(_) if *status == ValueStatus::Same => Cell::quiet("(unchanged)"),
        Some(d) => Cell::text(diff::describe(d)),
        None if *status == ValueStatus::DeleteAbsent => Cell::quiet("(nothing to remove)"),
        None => Cell::quiet("(removed)"),
    };
    let (status, tone, current) = match status {
        ValueStatus::New => ("New", Tone::Ok, Cell::quiet("(not set)")),
        ValueStatus::Changed(old) => ("Changed", Tone::Warn, Cell::text(diff::describe(old))),
        ValueStatus::Same => (
            "Same",
            Tone::Quiet,
            Cell::text(v.data.as_ref().map(diff::describe).unwrap_or_default()),
        ),
        ValueStatus::Delete(old) => ("Delete", Tone::Error, Cell::text(diff::describe(old))),
        ValueStatus::DeleteAbsent => ("Already absent", Tone::Quiet, Cell::quiet("(not set)")),
    };
    ValueRow {
        name,
        kind,
        status,
        tone,
        current,
        new,
    }
}

/// The line under the key's path in the values pane.
fn key_status_text(status: Option<&KeyStatus>, changes: usize) -> (String, Tone) {
    let counts = |s: u32, v: u32| {
        let p = |n: u32, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
        format!("{}, {}", p(s, "subkey", "subkeys"), p(v, "value", "values"))
    };
    match status {
        None => (
            "Not in the file: shown to group the keys below it.".into(),
            Tone::Quiet,
        ),
        Some(KeyStatus::New) => ("New key: the import creates it.".into(), Tone::Ok),
        Some(KeyStatus::Existing) if changes == 0 => ("Existing key: nothing changes.".into(), Tone::Quiet),
        Some(KeyStatus::Existing) => (
            format!(
                "Existing key: {changes} {} change.",
                if changes == 1 { "value" } else { "values" }
            ),
            Tone::Warn,
        ),
        Some(KeyStatus::Delete { subkeys, values }) => (
            format!(
                "Deleted with everything below it (it now holds {}).",
                counts(*subkeys, *values)
            ),
            Tone::Error,
        ),
        Some(KeyStatus::DeleteAbsent) => (
            "To be deleted, but it does not exist: nothing happens.".into(),
            Tone::Quiet,
        ),
        Some(KeyStatus::Replace { subkeys, values }) => (
            format!(
                "Replaced: deleted with everything below it (now {}), then created with only these values.",
                counts(*subkeys, *values)
            ),
            Tone::Error,
        ),
    }
}

/// The short tag at the right of a tree row.
fn tree_tag(result: &KeyResult) -> (&'static str, Tone) {
    match result.status {
        KeyStatus::New => ("new", Tone::Ok),
        KeyStatus::Delete { .. } => ("delete", Tone::Error),
        KeyStatus::Replace { .. } => ("replace", Tone::Error),
        KeyStatus::DeleteAbsent => ("absent", Tone::Quiet),
        KeyStatus::Existing if result.has_changes() => ("changes", Tone::Warn),
        KeyStatus::Existing => ("same", Tone::Quiet),
    }
}

struct Fonts {
    title: HFONT,
    body: HFONT,
    bold: HFONT,
    small: HFONT,
    mono: HFONT,
    glyph: HFONT,
}

impl Fonts {
    fn new(dpi: u32) -> Self {
        let f = |px: i32, weight: u32, face: PCWSTR| font(px, weight, face, dpi);
        Self {
            title: f(20, FW_SEMIBOLD.0, w!("Segoe UI")),
            body: f(13, FW_NORMAL.0, w!("Segoe UI")),
            bold: f(13, FW_SEMIBOLD.0, w!("Segoe UI")),
            small: f(12, FW_NORMAL.0, w!("Segoe UI")),
            mono: f(13, FW_NORMAL.0, w!("Consolas")),
            glyph: f(12, FW_NORMAL.0, w!("Segoe Fluent Icons")),
        }
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        for f in [
            self.title, self.body, self.bold, self.small, self.mono, self.glyph,
        ] {
            unsafe {
                let _ = DeleteObject(f.into());
            }
        }
    }
}

struct Window {
    hwnd: HWND,
    dpi: u32,
    fonts: Fonts,
    app_icons: [HICON; 2],
    path: PathBuf,
    /// Bumped by every load: results of older loads are dropped.
    generation: usize,
    loading: bool,
    data: Option<Loaded>,
    /// Why the file could not be previewed.
    load_error: Option<String>,
    only_changes: bool,
    /// Tree rows shown (after the filter).
    visible: Vec<Item>,
    selected: Option<Item>,
    /// First visible tree row.
    tree_scroll: usize,
    /// Pixels scrolled in the values list.
    values_scroll: i32,
    hover: Hit,
    importing: bool,
    /// Outcome of the last action, in the footer.
    message: Option<(String, Tone)>,
}

static WINDOW: AtomicPtr<Window> = AtomicPtr::new(std::ptr::null_mut());

const STYLE: windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE = WS_OVERLAPPEDWINDOW;

impl Window {
    fn open(path: PathBuf) {
        unsafe {
            let Ok(hinst) = GetModuleHandleW(None) else { return };
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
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
                path: PathBuf::new(),
                generation: 0,
                loading: false,
                data: None,
                load_error: None,
                only_changes: false,
                visible: Vec::new(),
                selected: None,
                tree_scroll: 0,
                values_scroll: 0,
                hover: Hit::None,
                importing: false,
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
            win.load_file(path);
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
        }
    }

    fn s(&self, v: i32) -> i32 {
        scale(v, self.dpi)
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

    fn file_name(&self) -> String {
        self.path.file_name().map_or_else(
            || self.path.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        )
    }

    // State ---------------------------------------------------------------

    /// Reads and compares `path` on a worker thread; the current view stays until the
    /// result arrives (unless it is another file).
    fn load_file(&mut self, path: PathBuf) {
        if path != self.path {
            self.data = None;
            self.visible.clear();
            self.selected = None;
            self.tree_scroll = 0;
            self.values_scroll = 0;
        }
        self.path = path.clone();
        self.load_error = None;
        self.loading = true;
        self.generation += 1;
        let generation = self.generation;
        let hwnd = self.hwnd.0 as isize;
        unsafe {
            let _ = SetWindowTextW(
                self.hwnd,
                &HSTRING::from(format!("{} — {TITLE}", self.file_name())),
            );
        }
        std::thread::spawn(move || {
            let loaded: Box<Result<Loaded, String>> = Box::new(analyze(&path));
            let payload = Box::into_raw(loaded);
            unsafe {
                if PostMessageW(
                    Some(HWND(hwnd as *mut _)),
                    WM_APP_LOADED,
                    WPARAM(generation),
                    LPARAM(payload as isize),
                )
                .is_err()
                {
                    drop(Box::from_raw(payload)); // the window is gone
                }
            }
        });
        self.refresh();
    }

    fn reload(&mut self) {
        let path = self.path.clone();
        self.load_file(path);
    }

    fn loaded(&mut self, generation: usize, result: Result<Loaded, String>) {
        if generation != self.generation {
            return;
        }
        self.loading = false;
        // Keep the selected key across a refresh.
        let keep = match self.selected {
            Some(Item::Row(i)) => self
                .data
                .as_ref()
                .and_then(|d| d.tree.get(i))
                .map(|r| r.path.clone()),
            _ => None,
        };
        match result {
            Ok(data) => {
                self.load_error = None;
                self.selected = keep
                    .and_then(|p| data.tree.iter().position(|r| r.path.same(&p)))
                    .map(Item::Row);
                self.data = Some(data);
            }
            Err(e) => {
                self.data = None;
                self.selected = None;
                self.load_error = Some(e);
            }
        }
        self.refilter();
        self.refresh();
    }

    fn refilter(&mut self) {
        self.visible.clear();
        if let Some(d) = &self.data {
            if d.file.error_count > 0 {
                self.visible.push(Item::Problems);
            }
            for (i, row) in d.tree.iter().enumerate() {
                if !self.only_changes || row.subtree_changed {
                    self.visible.push(Item::Row(i));
                }
            }
        }
        if !self.selected.is_some_and(|s| self.visible.contains(&s)) {
            // The first key the import changes, else the first one.
            let first_change = self.data.as_ref().and_then(|d| {
                self.visible.iter().copied().find(|it| match it {
                    Item::Row(i) => d.tree[*i].changed,
                    Item::Problems => false,
                })
            });
            self.selected = first_change.or_else(|| {
                self.visible
                    .iter()
                    .copied()
                    .find(|it| matches!(it, Item::Row(_)))
                    .or(self.visible.first().copied())
            });
            self.values_scroll = 0;
        }
        self.clamp_tree_scroll();
        if let Some(i) = self.selected_index() {
            self.ensure_visible(i);
        }
    }

    fn selected_index(&self) -> Option<usize> {
        self.selected
            .and_then(|s| self.visible.iter().position(|&v| v == s))
    }

    fn select(&mut self, index: usize) {
        if let Some(&item) = self.visible.get(index) {
            if self.selected != Some(item) {
                self.selected = Some(item);
                self.values_scroll = 0;
            }
            self.ensure_visible(index);
            self.refresh();
        }
    }

    fn move_selection(&mut self, delta: isize) {
        if self.visible.is_empty() {
            return;
        }
        let cur = self.selected_index().map_or(-1, |i| i as isize);
        let next = (cur + delta).clamp(0, self.visible.len() as isize - 1) as usize;
        self.select(next);
    }

    fn toggle_only_changes(&mut self) {
        self.only_changes = !self.only_changes;
        self.values_scroll = 0;
        self.refilter();
        self.refresh();
    }

    fn import(&mut self) {
        if self.loading || self.importing {
            return;
        }
        let Some(d) = &self.data else { return };
        if d.plans.is_empty() {
            return;
        }
        let elevate = d.needs_admin && !is_elevated();
        let mut text = format!(
            "Import \"{}\" into the registry?\n\n{}.",
            self.file_name(),
            d.summary.text()
        );
        if d.file.error_count > 0 {
            text.push_str(&format!(
                "\n\n{} {} of the file could not be read; reg.exe may refuse the file or skip them.",
                d.file.error_count,
                if d.file.error_count == 1 { "line" } else { "lines" }
            ));
        }
        if d.needs_admin {
            text.push_str(
                "\n\nThe file writes outside HKEY_CURRENT_USER: Windows will ask for administrator rights.",
            );
        }
        text.push_str("\n\nThere is no undo: export the keys from Regedit first if you may want them back.");
        let answer = unsafe {
            MessageBoxW(
                Some(self.hwnd),
                &HSTRING::from(text),
                &HSTRING::from(TITLE),
                MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
            )
        };
        if answer != IDYES {
            return;
        }
        self.importing = true;
        self.message = None;
        self.hover = Hit::None;
        let hwnd = self.hwnd.0 as isize;
        let path = self.path.clone();
        std::thread::spawn(move || {
            let (code, detail) = run_import(hwnd, &path, elevate);
            let payload = Box::into_raw(Box::new(detail));
            unsafe {
                if PostMessageW(
                    Some(HWND(hwnd as *mut _)),
                    WM_APP_IMPORTED,
                    WPARAM(code as usize),
                    LPARAM(payload as isize),
                )
                .is_err()
                {
                    drop(Box::from_raw(payload));
                }
            }
        });
        self.refresh();
    }

    fn imported(&mut self, code: u32, detail: String) {
        self.importing = false;
        self.message = Some(import_message(code, &detail));
        self.reload();
    }

    fn selected_path(&self) -> Option<KeyPath> {
        match self.selected {
            Some(Item::Row(i)) => self.data.as_ref()?.tree.get(i).map(|r| r.path.clone()),
            _ => None,
        }
    }

    fn regedit(&mut self) {
        let Some(path) = self.selected_path() else { return };
        let target = open_in_regedit(&path);
        self.message = Some(if target.same(&path) {
            (format!("Regedit opens at {}.", path.display()), Tone::Quiet)
        } else {
            (
                format!(
                    "{} does not exist yet: Regedit opens at {}.",
                    path.display(),
                    target.display()
                ),
                Tone::Quiet,
            )
        });
        self.refresh();
    }

    fn open_other(&mut self) {
        if self.importing {
            return;
        }
        if let Some(path) = pick_file(Some(self.hwnd)) {
            self.message = None;
            self.load_file(path);
        }
    }

    fn try_close(&mut self) {
        // reg.exe runs on: closing only loses its outcome message.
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

    /// The "Only changes" checkbox and the four buttons: Open, Refresh, Regedit, Import.
    fn toolbar(&self) -> (RECT, [RECT; 4]) {
        let rc = self.client();
        let top = self.s(TOOLBAR_TOP);
        let bottom = top + self.s(CONTROL_H);
        let mut right = rc.right - self.s(MARGIN);
        let mut buttons = [RECT::default(); 4];
        for (i, w) in [(3, 110), (2, 130), (1, 90), (0, 90)] {
            buttons[i] = RECT {
                left: right - self.s(w),
                top,
                right,
                bottom,
            };
            right -= self.s(w + 8);
        }
        let check = RECT {
            left: self.s(MARGIN - 6),
            top,
            right: self.s(MARGIN + 140),
            bottom,
        };
        (check, buttons)
    }

    fn footer_top(&self) -> i32 {
        self.client().bottom - self.s(FOOTER)
    }

    /// The two cards: tree and values.
    fn panes(&self) -> (RECT, RECT) {
        let rc = self.client();
        let top = self.s(PANES_TOP);
        let bottom = self.footer_top().max(top + self.s(60));
        let inner = rc.right - 2 * self.s(MARGIN);
        let tree_w = (inner * 32 / 100).clamp(self.s(220), self.s(420));
        let tree = RECT {
            left: self.s(MARGIN),
            top,
            right: self.s(MARGIN) + tree_w,
            bottom,
        };
        let values = RECT {
            left: tree.right + self.s(GAP),
            top,
            right: rc.right - self.s(MARGIN),
            bottom,
        };
        (tree, values)
    }

    fn tree_list(&self) -> RECT {
        let (tree, _) = self.panes();
        RECT {
            left: tree.left + self.s(4),
            top: tree.top + self.s(4),
            right: tree.right - self.s(4),
            bottom: tree.bottom - self.s(4),
        }
    }

    fn tree_rows_visible(&self) -> usize {
        let r = self.tree_list();
        ((r.bottom - r.top) / self.s(TREE_ROW)).max(1) as usize
    }

    fn tree_row_rect(&self, v: usize) -> RECT {
        let r = self.tree_list();
        let top = r.top + (v as i32 - self.tree_scroll as i32) * self.s(TREE_ROW);
        RECT {
            left: r.left,
            top,
            right: r.right,
            bottom: top + self.s(TREE_ROW),
        }
    }

    fn clamp_tree_scroll(&mut self) {
        let max = self.visible.len().saturating_sub(self.tree_rows_visible());
        self.tree_scroll = self.tree_scroll.min(max);
    }

    fn ensure_visible(&mut self, v: usize) {
        let n = self.tree_rows_visible();
        if v < self.tree_scroll {
            self.tree_scroll = v;
        } else if v >= self.tree_scroll + n {
            self.tree_scroll = v + 1 - n;
        }
        self.clamp_tree_scroll();
    }

    /// The list part of the values card (below the key header and the column titles).
    fn values_list(&self) -> RECT {
        let (_, values) = self.panes();
        RECT {
            left: values.left,
            top: (values.top + self.s(KEY_HEAD + COLUMNS_H)).min(values.bottom),
            right: values.right,
            bottom: values.bottom - self.s(4),
        }
    }

    /// Left edges of the columns Name, Type, Status, Current, New, and the right edge.
    fn columns(&self) -> [i32; 6] {
        let r = self.values_list();
        let pad = self.s(12);
        let (l, w) = (r.left + pad, r.right - r.left - 2 * pad);
        let at = |pct: i32| l + w * pct / 100;
        [at(0), at(20), at(35), at(48), at(74), r.right - pad]
    }

    fn row_height(&self, lines: usize) -> i32 {
        self.s(2 * ROW_PAD + LINE_H * lines as i32)
    }

    fn value_rows(&self) -> Vec<ValueRow> {
        let Some(d) = &self.data else { return Vec::new() };
        let Some(Item::Row(i)) = self.selected else {
            return Vec::new();
        };
        let Some(p) = d.tree.get(i).and_then(|r| r.plan) else {
            return Vec::new();
        };
        let (plan, result) = (&d.plans[p], &d.results[p]);
        plan.values
            .iter()
            .zip(&result.values)
            .filter(|(_, s)| !self.only_changes || s.is_change())
            .map(|(v, s)| value_row(v, s))
            .collect()
    }

    fn problem_rows(&self) -> Vec<(String, String)> {
        let Some(d) = &self.data else { return Vec::new() };
        let mut rows: Vec<(String, String)> = d
            .file
            .errors
            .iter()
            .map(|e| (format!("Line {}", e.line), e.message.clone()))
            .collect();
        let more = d.file.error_count - d.file.errors.len();
        if more > 0 {
            rows.push(("…".into(), format!("and {more} more")));
        }
        rows
    }

    /// Total height of the values list content.
    fn values_content_height(&self) -> i32 {
        match self.selected {
            Some(Item::Problems) => self.problem_rows().len() as i32 * self.row_height(1),
            _ => self.value_rows().iter().map(|r| self.row_height(r.lines())).sum(),
        }
    }

    fn clamp_values_scroll(&mut self) {
        let r = self.values_list();
        let max = (self.values_content_height() - (r.bottom - r.top)).max(0);
        self.values_scroll = self.values_scroll.clamp(0, max);
    }

    fn import_enabled(&self) -> bool {
        !self.loading && !self.importing && self.data.as_ref().is_some_and(|d| !d.plans.is_empty())
    }

    fn hit(&self, pt: POINT) -> Hit {
        let (check, buttons) = self.toolbar();
        if contains(&check, pt.x, pt.y) {
            return Hit::OnlyChanges;
        }
        let enabled = [
            !self.importing,
            !self.loading && !self.importing,
            self.selected_path().is_some(),
            self.import_enabled(),
        ];
        for (i, hit) in [Hit::Open, Hit::Refresh, Hit::Regedit, Hit::Import]
            .into_iter()
            .enumerate()
        {
            if contains(&buttons[i], pt.x, pt.y) {
                return if enabled[i] { hit } else { Hit::None };
            }
        }
        let list = self.tree_list();
        if contains(&list, pt.x, pt.y) {
            let v = self.tree_scroll + ((pt.y - list.top) / self.s(TREE_ROW)) as usize;
            if v < self.visible.len() {
                return Hit::Tree(v);
            }
        }
        Hit::None
    }

    fn click(&mut self, pt: POINT) {
        match self.hit(pt) {
            Hit::OnlyChanges => self.toggle_only_changes(),
            Hit::Open => self.open_other(),
            Hit::Refresh => {
                self.message = None;
                self.reload();
            }
            Hit::Regedit => self.regedit(),
            Hit::Import => self.import(),
            Hit::Tree(v) => self.select(v),
            Hit::None => {}
        }
    }

    fn key_down(&mut self, vk: VIRTUAL_KEY) -> bool {
        let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
        let page = self.tree_rows_visible().saturating_sub(1).max(1) as isize;
        match vk {
            VK_UP => self.move_selection(-1),
            VK_DOWN => self.move_selection(1),
            VK_PRIOR => self.move_selection(-page),
            VK_NEXT => self.move_selection(page),
            VK_HOME => self.move_selection(isize::MIN / 2),
            VK_END => self.move_selection(isize::MAX / 2),
            VK_F5 if !self.importing => {
                self.message = None;
                self.reload();
            }
            VK_ESCAPE => self.try_close(),
            v if ctrl && v.0 == b'O' as u16 => self.open_other(),
            _ => return false,
        }
        true
    }

    // Painting ------------------------------------------------------------

    fn paint(&mut self) {
        self.clamp_values_scroll();
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(self.hwnd, &mut ps);
            let rc = self.client();
            let dc = CreateCompatibleDC(Some(hdc));
            let bmp = CreateCompatibleBitmap(hdc, rc.right.max(1), rc.bottom.max(1));
            let old = SelectObject(dc, bmp.into());
            let t = crate::ui::theme();
            fill(dc, rc, t.bg);
            SetBkMode(dc, TRANSPARENT);

            self.paint_header(dc);
            self.paint_toolbar(dc);
            let (tree, values) = self.panes();
            round_rect(dc, tree, self.s(6), t.card, Some(t.card_border));
            round_rect(dc, values, self.s(6), t.card, Some(t.card_border));
            self.paint_tree(dc);
            self.paint_values(dc);
            self.paint_footer(dc);

            let _ = BitBlt(hdc, 0, 0, rc.right, rc.bottom, Some(dc), 0, 0, SRCCOPY);
            SelectObject(dc, old);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(dc);
            let _ = EndPaint(self.hwnd, &ps);
        }
    }

    fn paint_header(&self, dc: HDC) {
        let t = crate::ui::theme();
        let rc = self.client();
        let m = self.s(MARGIN);
        draw_text(
            dc,
            self.fonts.title,
            t.text,
            &self.file_name(),
            RECT {
                left: m,
                top: self.s(14),
                right: rc.right - m,
                bottom: self.s(44),
            },
            DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
        );
        let mut detail = self
            .path
            .parent()
            .map_or_else(String::new, |p| p.display().to_string());
        if let Some(d) = &self.data {
            detail.push_str(&format!("  ·  {}", d.file.format.label()));
            if d.needs_admin {
                detail.push_str("  ·  needs administrator rights to import");
            }
        }
        draw_text(
            dc,
            self.fonts.small,
            t.subtle,
            &detail,
            RECT {
                left: m,
                top: self.s(46),
                right: rc.right - m,
                bottom: self.s(64),
            },
            DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
        );
    }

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

    fn paint_toolbar(&self, dc: HDC) {
        let t = crate::ui::theme();
        let (check, buttons) = self.toolbar();
        if self.hover == Hit::OnlyChanges {
            round_rect(dc, check, self.s(5), t.card, None);
        }
        let mid = (check.top + check.bottom) / 2;
        let d = self.s(18);
        let bx = RECT {
            left: check.left + self.s(6),
            top: mid - d / 2,
            right: check.left + self.s(6) + d,
            bottom: mid + d / 2,
        };
        if self.only_changes {
            round_rect(dc, bx, self.s(4), t.accent, None);
            draw_text(
                dc,
                self.fonts.glyph,
                t.accent_text,
                "\u{E73E}",
                bx,
                DT_CENTER | DT_VCENTER,
            );
        } else {
            round_rect(dc, bx, self.s(4), t.bg, Some(t.subtle));
        }
        draw_text(
            dc,
            self.fonts.body,
            t.text,
            "Only changes",
            RECT {
                left: bx.right + self.s(10),
                right: check.right,
                ..check
            },
            DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
        );
        let regedit_ok = self.selected_path().is_some();
        self.button(
            dc,
            buttons[0],
            "Open…",
            self.hover == Hit::Open,
            false,
            !self.importing,
        );
        self.button(
            dc,
            buttons[1],
            "Refresh",
            self.hover == Hit::Refresh,
            false,
            !self.loading && !self.importing,
        );
        self.button(
            dc,
            buttons[2],
            "Open in Regedit",
            self.hover == Hit::Regedit,
            false,
            regedit_ok,
        );
        let label = if self.importing { "Importing…" } else { "Import" };
        let enabled = self.import_enabled();
        self.button(dc, buttons[3], label, self.hover == Hit::Import, enabled, enabled);
    }

    fn paint_tree(&self, dc: HDC) {
        let t = crate::ui::theme();
        let list = self.tree_list();
        let Some(d) = &self.data else {
            let text = if self.loading { "Reading…" } else { "" };
            draw_text(
                dc,
                self.fonts.body,
                t.subtle,
                text,
                RECT {
                    left: list.left + self.s(8),
                    bottom: list.top + self.s(TREE_ROW),
                    ..list
                },
                DT_LEFT | DT_VCENTER,
            );
            return;
        };
        if self.visible.is_empty() {
            let text = if d.plans.is_empty() {
                "The file has no keys."
            } else {
                "Nothing changes."
            };
            draw_text(
                dc,
                self.fonts.body,
                t.subtle,
                text,
                RECT {
                    left: list.left + self.s(8),
                    bottom: list.top + self.s(TREE_ROW),
                    ..list
                },
                DT_LEFT | DT_VCENTER,
            );
            return;
        }
        unsafe {
            let saved = SaveDC(dc);
            IntersectClipRect(dc, list.left, list.top, list.right, list.bottom);
            let end = (self.tree_scroll + self.tree_rows_visible() + 1).min(self.visible.len());
            for v in self.tree_scroll..end {
                let r = self.tree_row_rect(v);
                let item = self.visible[v];
                let selected = self.selected == Some(item);
                if selected || self.hover == Hit::Tree(v) {
                    round_rect(dc, r, self.s(4), t.selected, None);
                }
                if selected {
                    let bar = RECT {
                        left: r.left + self.s(2),
                        top: r.top + self.s(6),
                        right: r.left + self.s(5),
                        bottom: r.bottom - self.s(6),
                    };
                    round_rect(dc, bar, self.s(1), t.accent, None);
                }
                let (label, color, tag, depth) = match item {
                    Item::Problems => (format!("Problems ({})", d.file.error_count), t.danger, None, 0),
                    Item::Row(i) => {
                        let row = &d.tree[i];
                        let tag = row.plan.map(|p| tree_tag(&d.results[p]));
                        let color = if row.plan.is_some() { t.text } else { t.subtle };
                        (row.label.clone(), color, tag, row.depth)
                    }
                };
                let tag_w = self.s(60);
                let left = r.left + self.s(10 + INDENT * depth.min(30) as i32);
                if let Some((text, tone)) = tag {
                    draw_text(
                        dc,
                        self.fonts.small,
                        tone.color(&t),
                        text,
                        RECT {
                            left: r.right - tag_w,
                            right: r.right - self.s(8),
                            ..r
                        },
                        DT_RIGHT | DT_VCENTER,
                    );
                }
                draw_text(
                    dc,
                    self.fonts.body,
                    color,
                    &label,
                    RECT {
                        left,
                        right: r.right - tag_w - self.s(4),
                        ..r
                    },
                    DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
                );
            }
            let _ = RestoreDC(dc, saved);
        }
        // A thin scroll indicator.
        let n = self.visible.len();
        let shown = self.tree_rows_visible();
        if n > shown {
            let h = list.bottom - list.top;
            let thumb = (h * shown as i32 / n as i32).max(self.s(24));
            let top = list.top + (h - thumb) * self.tree_scroll as i32 / (n - shown) as i32;
            let r = RECT {
                left: list.right - self.s(3),
                top,
                right: list.right,
                bottom: top + thumb,
            };
            round_rect(dc, r, self.s(1), t.chip_hover, None);
        }
    }

    fn paint_values(&self, dc: HDC) {
        let t = crate::ui::theme();
        let (_, card) = self.panes();
        let pad = self.s(12);
        let head = RECT {
            left: card.left + pad,
            top: card.top + self.s(8),
            right: card.right - pad,
            bottom: card.top + self.s(30),
        };
        let sub = RECT {
            top: head.bottom,
            bottom: head.bottom + self.s(20),
            ..head
        };
        if let Some(e) = &self.load_error {
            draw_text(
                dc,
                self.fonts.bold,
                t.danger,
                "Cannot preview this file",
                head,
                DT_LEFT | DT_VCENTER,
            );
            draw_text(
                dc,
                self.fonts.small,
                t.text,
                e,
                sub,
                DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
            );
            return;
        }
        let Some(d) = &self.data else { return };
        let list = self.values_list();
        match self.selected {
            None => {}
            Some(Item::Problems) => {
                draw_text(
                    dc,
                    self.fonts.bold,
                    t.danger,
                    "Lines that could not be read",
                    head,
                    DT_LEFT | DT_VCENTER,
                );
                draw_text(
                    dc,
                    self.fonts.small,
                    t.subtle,
                    "They are left out of the preview; reg.exe may refuse the file because of them.",
                    sub,
                    DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
                );
                let rows = self.problem_rows();
                unsafe {
                    let saved = SaveDC(dc);
                    IntersectClipRect(dc, list.left, list.top, list.right, list.bottom);
                    let h = self.row_height(1);
                    for (k, (line, message)) in rows.iter().enumerate() {
                        let top = list.top - self.values_scroll + k as i32 * h;
                        if top + h < list.top || top > list.bottom {
                            continue;
                        }
                        let r = RECT {
                            left: list.left + pad,
                            top,
                            right: list.right - pad,
                            bottom: top + h,
                        };
                        draw_text(
                            dc,
                            self.fonts.bold,
                            t.text,
                            line,
                            RECT {
                                right: r.left + self.s(90),
                                ..r
                            },
                            DT_LEFT | DT_VCENTER,
                        );
                        draw_text(
                            dc,
                            self.fonts.body,
                            t.text,
                            message,
                            RECT {
                                left: r.left + self.s(96),
                                ..r
                            },
                            DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
                        );
                    }
                    let _ = RestoreDC(dc, saved);
                }
            }
            Some(Item::Row(i)) => {
                let row = &d.tree[i];
                draw_text(
                    dc,
                    self.fonts.bold,
                    t.text,
                    &row.path.display(),
                    head,
                    DT_LEFT | DT_VCENTER | DT_PATH_ELLIPSIS,
                );
                let result = row.plan.map(|p| &d.results[p]);
                let changes = result.map_or(0, |r| r.values.iter().filter(|v| v.is_change()).count());
                let (text, tone) = key_status_text(result.map(|r| &r.status), changes);
                draw_text(
                    dc,
                    self.fonts.small,
                    tone.color(&t),
                    &text,
                    sub,
                    DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
                );
                if row.plan.is_none() {
                    return;
                }
                let cols = self.columns();
                let titles = RECT {
                    left: list.left,
                    top: list.top - self.s(COLUMNS_H),
                    right: list.right,
                    bottom: list.top,
                };
                for (k, title) in ["Name", "Type", "Status", "Current", "After import"]
                    .iter()
                    .enumerate()
                {
                    draw_text(
                        dc,
                        self.fonts.small,
                        t.subtle,
                        title,
                        RECT {
                            left: cols[k],
                            right: cols[k + 1] - self.s(8),
                            ..titles
                        },
                        DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
                    );
                }
                fill(
                    dc,
                    RECT {
                        left: list.left + pad,
                        top: list.top - 1,
                        right: list.right - pad,
                        bottom: list.top,
                    },
                    t.line,
                );
                let rows = self.value_rows();
                if rows.is_empty() {
                    let text = if self.only_changes {
                        "No value of this key changes."
                    } else {
                        "The file sets no values in this key."
                    };
                    draw_text(
                        dc,
                        self.fonts.body,
                        t.subtle,
                        text,
                        RECT {
                            left: list.left + pad,
                            top: list.top + self.s(8),
                            right: list.right - pad,
                            bottom: list.top + self.s(32),
                        },
                        DT_LEFT | DT_VCENTER,
                    );
                    return;
                }
                unsafe {
                    let saved = SaveDC(dc);
                    IntersectClipRect(dc, list.left, list.top, list.right, list.bottom);
                    let mut top = list.top - self.values_scroll;
                    let line_h = self.s(LINE_H);
                    for vr in &rows {
                        let h = self.row_height(vr.lines());
                        if top + h >= list.top && top <= list.bottom {
                            let first = top + self.s(ROW_PAD);
                            let line = |k: usize, col: usize| RECT {
                                left: cols[col],
                                top: first + k as i32 * line_h,
                                right: cols[col + 1] - self.s(8),
                                bottom: first + (k as i32 + 1) * line_h,
                            };
                            draw_text(
                                dc,
                                self.fonts.body,
                                t.text,
                                &vr.name,
                                line(0, 0),
                                DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
                            );
                            draw_text(
                                dc,
                                self.fonts.small,
                                t.subtle,
                                &vr.kind,
                                line(0, 1),
                                DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
                            );
                            draw_text(
                                dc,
                                self.fonts.bold,
                                vr.tone.color(&t),
                                vr.status,
                                line(0, 2),
                                DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
                            );
                            for (col, cell) in [(3, &vr.current), (4, &vr.new)] {
                                let (f, color) = if cell.quiet {
                                    (self.fonts.small, t.subtle)
                                } else {
                                    (self.fonts.mono, t.text)
                                };
                                for (k, text) in cell.lines.iter().enumerate() {
                                    draw_text(
                                        dc,
                                        f,
                                        color,
                                        text,
                                        line(k, col),
                                        DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
                                    );
                                }
                            }
                            fill(
                                dc,
                                RECT {
                                    left: list.left + pad,
                                    top: top + h - 1,
                                    right: list.right - pad,
                                    bottom: top + h,
                                },
                                t.line,
                            );
                        }
                        top += h;
                    }
                    let _ = RestoreDC(dc, saved);
                }
            }
        }
    }

    fn paint_footer(&self, dc: HDC) {
        let t = crate::ui::theme();
        let rc = self.client();
        let m = self.s(MARGIN);
        let r = RECT {
            left: m,
            top: self.footer_top(),
            right: rc.right - m,
            bottom: rc.bottom,
        };
        let (summary, tone) = if self.importing {
            ("Importing with reg.exe…".to_string(), Tone::Ok)
        } else if self.loading {
            ("Reading the file and the registry…".to_string(), Tone::Quiet)
        } else if let Some(d) = &self.data {
            let tone = if d.summary.has_changes() {
                Tone::Normal
            } else {
                Tone::Quiet
            };
            (d.summary.text(), tone)
        } else {
            (String::new(), Tone::Quiet)
        };
        let half = (r.right - r.left) / 2;
        draw_text(
            dc,
            self.fonts.bold,
            tone.color(&t),
            &summary,
            RECT {
                right: r.left + half,
                ..r
            },
            DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
        );
        if let Some((text, tone)) = &self.message {
            draw_text(
                dc,
                self.fonts.small,
                tone.color(&t),
                text,
                RECT {
                    left: r.left + half + self.s(12),
                    ..r
                },
                DT_RIGHT | DT_VCENTER | DT_END_ELLIPSIS,
            );
        }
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
                self.clamp_tree_scroll();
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
            WM_APP_LOADED => {
                let result = unsafe { Box::from_raw(lp.0 as *mut Result<Loaded, String>) };
                self.loaded(wp.0, *result);
            }
            WM_APP_IMPORTED => {
                let detail = unsafe { Box::from_raw(lp.0 as *mut String) };
                self.imported(wp.0 as u32, *detail);
            }
            WM_MOUSEMOVE => {
                let hit = self.hit(point());
                if hit != self.hover {
                    self.hover = hit;
                    self.refresh();
                }
            }
            WM_MOUSEWHEEL => {
                let delta = (wp.0 >> 16) as i16 as i32 / WHEEL_DELTA as i32;
                let mut pt = POINT::default();
                unsafe {
                    let _ = GetCursorPos(&mut pt);
                    let _ = ScreenToClient(self.hwnd, &mut pt);
                }
                let (_, values) = self.panes();
                if contains(&values, pt.x, pt.y) {
                    self.values_scroll -= delta * 3 * self.s(LINE_H);
                    self.clamp_values_scroll();
                } else {
                    let max = self.visible.len().saturating_sub(self.tree_rows_visible()) as i32;
                    self.tree_scroll = (self.tree_scroll as i32 - delta * 3).clamp(0, max) as usize;
                }
                self.hover = self.hit(pt);
                self.refresh();
            }
            WM_SETCURSOR if (lp.0 & 0xFFFF) as u32 == 1 => unsafe {
                let cursor = match self.hover {
                    Hit::None | Hit::Tree(_) => IDC_ARROW,
                    _ => IDC_HAND,
                };
                SetCursor(LoadCursorW(None, cursor).ok());
                return Some(LRESULT(1));
            },
            WM_LBUTTONUP => self.click(point()),
            WM_KEYDOWN => {
                if !self.key_down(VIRTUAL_KEY(wp.0 as u16)) {
                    return None;
                }
            }
            WM_CLOSE => self.try_close(),
            _ => return None,
        }
        Some(LRESULT(0))
    }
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
    use super::parse::{RegData, ValueLine, REG_SZ};
    use super::*;

    #[test]
    fn import_messages() {
        assert_eq!(import_message(0, "").1, Tone::Ok);
        assert_eq!(import_message(CANCELLED, "").1, Tone::Warn);
        let (text, tone) = import_message(1, "ERROR: Error accessing the registry.");
        assert_eq!(tone, Tone::Error);
        assert!(text.contains("exit code 1") && text.ends_with("Error accessing the registry."));
        assert!(import_message(LAUNCH_FAILED, "").0.ends_with("reg.exe."));
    }

    #[test]
    fn regedit_last_key_keeps_the_localized_prefix() {
        let p = KeyPath::parse("HKCU\\Software\\X").unwrap();
        assert_eq!(
            regedit_last_key(None, &p),
            "Computer\\HKEY_CURRENT_USER\\Software\\X"
        );
        assert_eq!(
            regedit_last_key(Some("Arbeitsplatz\\HKEY_LOCAL_MACHINE\\SOFTWARE"), &p),
            "Arbeitsplatz\\HKEY_CURRENT_USER\\Software\\X"
        );
        // Something unexpected falls back to the default.
        assert_eq!(
            regedit_last_key(Some("weird"), &p),
            "Computer\\HKEY_CURRENT_USER\\Software\\X"
        );
        assert_eq!(
            regedit_last_key(Some("\\HKEY_USERS"), &p),
            "Computer\\HKEY_CURRENT_USER\\Software\\X"
        );
    }

    #[test]
    fn value_rows_read_well() {
        let v = |name: &str, data: Option<RegData>| ValueLine {
            line: 1,
            name: name.into(),
            data,
        };
        let row = value_row(
            &v("", Some(RegData::dword(2))),
            &ValueStatus::Changed(RegData::string(REG_SZ, "x")),
        );
        assert_eq!(row.name, "(Default)");
        assert_eq!(row.kind, "REG_SZ → REG_DWORD");
        assert_eq!(row.status, "Changed");
        assert_eq!(row.current.lines, ["\"x\""]);
        assert_eq!(row.new.lines, ["0x00000002 (2)"]);

        let row = value_row(&v("a", None), &ValueStatus::Delete(RegData::dword(1)));
        assert_eq!((row.status, row.kind.as_str()), ("Delete", "REG_DWORD"));
        assert!(row.new.quiet);
        let row = value_row(&v("a", None), &ValueStatus::DeleteAbsent);
        assert_eq!(row.kind, "—");
        let row = value_row(&v("a", Some(RegData::dword(1))), &ValueStatus::Same);
        assert!(row.new.quiet && !row.current.quiet);

        // Long data is cut to MAX_LINES lines.
        let long = RegData {
            kind: parse::REG_MULTI_SZ,
            bytes: (0..20)
                .flat_map(|i| format!("item{i}\0").encode_utf16().collect::<Vec<_>>())
                .chain([0])
                .flat_map(u16::to_le_bytes)
                .collect(),
        };
        let row = value_row(&v("l", Some(long)), &ValueStatus::New);
        assert_eq!(row.new.lines.len(), MAX_LINES);
        assert_eq!(row.new.lines.last().unwrap(), "…");
        assert_eq!(row.lines(), MAX_LINES);
    }

    #[test]
    fn status_texts() {
        assert_eq!(key_status_text(None, 0).1, Tone::Quiet);
        assert_eq!(key_status_text(Some(&KeyStatus::Existing), 0).1, Tone::Quiet);
        assert!(key_status_text(Some(&KeyStatus::Existing), 2)
            .0
            .contains("2 values"));
        let (text, tone) = key_status_text(
            Some(&KeyStatus::Delete {
                subkeys: 1,
                values: 3,
            }),
            0,
        );
        assert_eq!(tone, Tone::Error);
        assert!(text.contains("1 subkey, 3 values"));
    }

    /// The whole pipeline on a temp file, read-only against the live registry.
    #[test]
    fn analyzes_a_file_end_to_end() {
        let dir = std::env::temp_dir().join(format!("rusttoys-regpreview-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("test.reg");
        let text = "Windows Registry Editor Version 5.00\r\n\r\n\
[HKEY_CURRENT_USER\\Software\\RustToys Registry Preview Test 9c41]\r\n\
\"Value\"=\"x\"\r\n\r\n\
[-HKEY_CURRENT_USER\\Software\\RustToys Registry Preview Test 9c41\\Gone]\r\n\r\n\
[HKEY_LOCAL_MACHINE\\SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion]\r\n\
\"SystemRoot\"=-\r\n\
oops\r\n";
        let mut bytes = vec![0xFF, 0xFE];
        bytes.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        std::fs::write(&file, bytes).unwrap();
        let loaded = analyze(&file).unwrap();
        assert_eq!(loaded.plans.len(), 3);
        assert!(loaded.needs_admin);
        assert_eq!(loaded.file.error_count, 1);
        assert_eq!(loaded.file.errors[0].line, 10);
        assert_eq!(loaded.results[0].status, KeyStatus::New);
        assert_eq!(loaded.results[0].values, [ValueStatus::New]);
        assert_eq!(loaded.results[1].status, KeyStatus::DeleteAbsent);
        assert_eq!(loaded.results[2].status, KeyStatus::Existing);
        assert!(matches!(loaded.results[2].values[0], ValueStatus::Delete(_)));
        assert_eq!(
            loaded.summary.text(),
            "3 keys, 2 values: 2 new, 0 changed, 1 deleted"
        );
        assert!(!loaded.tree.is_empty());

        std::fs::write(&file, b"not a reg file").unwrap();
        assert!(analyze(&file)
            .err()
            .is_some_and(|e| e.contains("Not a registry file")));
        assert!(analyze(&dir.join("missing.reg")).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
