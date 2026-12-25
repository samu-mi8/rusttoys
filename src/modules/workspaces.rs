//! Workspaces: saves the open app windows (program, position, monitor, maximized or
//! minimized) under a name and brings them back with one hotkey.
//!
//! Restoring reuses windows that are already open (same program, closest title) and
//! starts the apps that are missing. Their new windows are caught by a WinEvent hook that
//! exists only while a restore is waiting for them, with a one-shot timer as deadline: no
//! polling. Workspaces live in `%APPDATA%\RustToys\workspaces.ini`, a plain text file.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicPtr, Ordering};

use windows::core::{w, BOOL, GUID, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_SUCCESS, HWND, LPARAM, LRESULT, POINT, PROPERTYKEY, RECT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DWM_WINDOW_CORNER_PREFERENCE,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, EndPaint,
    EnumDisplayMonitors, GetMonitorInfoW, InvalidateRect, MonitorFromPoint, MonitorFromRect,
    MonitorFromWindow, SelectObject, SetBkMode, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_RIGHT, DT_VCENTER,
    FW_NORMAL, FW_SEMIBOLD, HDC, HFONT, HMONITOR, MONITORINFO, MONITORINFOEXW, MONITOR_DEFAULTTONEAREST,
    MONITOR_DEFAULTTOPRIMARY, PAINTSTRUCT, SRCCOPY, TRANSPARENT,
};
use windows::Win32::Storage::Packaging::Appx::GetApplicationUserModelId;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PropVariantToStringAlloc};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SetFocus, VIRTUAL_KEY, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_NEXT, VK_PRIOR, VK_RETURN,
    VK_UP,
};
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, EnumChildWindows, GetAncestor, GetClientRect,
    GetCursorPos, GetWindowLongPtrW, GetWindowPlacement, GetWindowRect, GetWindowThreadProcessId, IsIconic,
    IsWindow, IsWindowVisible, IsZoomed, KillTimer, LoadCursorW, RegisterClassExW, SetForegroundWindow,
    SetTimer, SetWindowLongPtrW, SetWindowPlacement, SetWindowPos, ShowWindow, CS_DROPSHADOW,
    EVENT_OBJECT_NAMECHANGE, EVENT_OBJECT_SHOW, EVENT_OBJECT_UNCLOAKED, GA_ROOT, GWLP_USERDATA, HWND_TOPMOST,
    IDC_ARROW, MONITORINFOF_PRIMARY, OBJID_WINDOW, SHOW_WINDOW_CMD, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER,
    SWP_SHOWWINDOW, SW_HIDE, SW_SHOWMAXIMIZED, SW_SHOWMINNOACTIVE, SW_SHOWNOACTIVATE, SW_SHOWNORMAL,
    WINDOWPLACEMENT, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_ACTIVATE, WM_CHAR, WM_CLOSE,
    WM_DPICHANGED, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_TIMER,
    WNDCLASSEXW, WPF_ASYNCWINDOWPLACEMENT, WPF_RESTORETOMAXIMIZED, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use super::launcher::windows as open_windows;
use super::Module;
use crate::config::Config;
use crate::ui::{draw_text, fill, font, round_rect, text_width};
use crate::util::{scale, wide};

const CLASS: PCWSTR = w!("RustToysWorkspaces");
/// One-shot: the restore stops waiting for apps that have not opened a window.
const TIMEOUT_TIMER: usize = 1;
/// One-shot: launched windows are checked again once their app has settled.
const SETTLE_TIMER: usize = 2;
/// Apps often move their window once more while starting up (restoring their own last
/// position): placements of launched windows are checked again this long after the last.
const SETTLE_MS: u32 = 1200;
const DEFAULT_TIMEOUT_S: usize = 30;
const MAX_ROWS: usize = 8;
const MAX_NAME: usize = 60;

// Layout, in 96-DPI pixels.
const WIDTH: i32 = 460;
const HEADER_H: i32 = 44;
const ROW_H: i32 = 48;
const PAD: i32 = 6;
const HINT_H: i32 = 28;

const GLYPH: char = '\u{E7C4}'; // TaskView
const GLYPH_ADD: char = '\u{E710}';

/// `PKEY_AppUserModel_ID`: the id the taskbar groups a window by.
const PKEY_APP_USER_MODEL_ID: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x9F4C2855_9F79_4B39_A8D0_E1D42DE1D5F3),
    pid: 5,
};

/// The WinEvent callback has no user data, so it finds the state through this pointer
/// (set while the module is enabled; all access happens on the UI thread).
static STATE: AtomicPtr<State> = AtomicPtr::new(std::ptr::null_mut());

#[derive(Default)]
pub struct Workspaces {
    state: Option<Box<State>>,
}

impl Module for Workspaces {
    fn id(&self) -> &'static str {
        "workspaces"
    }
    fn name(&self) -> &'static str {
        "Workspaces"
    }
    fn description(&self) -> &'static str {
        "Saves the open app windows and their positions under a name, and brings them back"
    }
    fn glyph(&self) -> char {
        GLYPH
    }
    fn default_hotkey(&self) -> Option<&'static str> {
        Some("Win+Ctrl+Alt+W")
    }
    fn default_options(&self, cfg: &mut Config) {
        cfg.set_default("workspaces.launch_timeout", DEFAULT_TIMEOUT_S);
    }
    fn options(&self) -> &'static [crate::modules::OptionSpec] {
        use crate::modules::OptionSpec as O;
        const OPTIONS: &[O] = &[O::int(
            "launch_timeout",
            "Launch timeout",
            "Seconds a restore waits for the apps it starts",
            5,
            300,
            5,
        )];
        OPTIONS
    }
    fn enable(&mut self, cfg: &Config) {
        let timeout = cfg
            .usize("workspaces.launch_timeout", DEFAULT_TIMEOUT_S)
            .clamp(5, 300);
        let mut state = Box::new(State::new(timeout as u32 * 1000));
        STATE.store(&mut *state, Ordering::Relaxed);
        self.state = Some(state);
    }
    fn disable(&mut self) {
        STATE.store(std::ptr::null_mut(), Ordering::Relaxed);
        self.state = None; // Drop unhooks and destroys the window
    }
    fn activate(&mut self) {
        if let Some(s) = &mut self.state {
            s.toggle();
        }
    }
    fn activate_with(&mut self, arg: &str) {
        let Some(s) = &mut self.state else { return };
        match arg.trim() {
            "" => s.toggle(),
            name => s.restore_named(name),
        }
    }
    fn in_tray(&self) -> bool {
        true
    }
}

// ---------------------------------------------------------------------------
// File format

/// Window state, as written in the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Show {
    Normal,
    Maximized,
    Minimized,
    /// Minimized, and maximized again when restored.
    MinimizedMaximized,
}

impl Show {
    fn as_str(self) -> &'static str {
        match self {
            Show::Normal => "normal",
            Show::Maximized => "maximized",
            Show::Minimized => "minimized",
            Show::MinimizedMaximized => "minimized_maximized",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        Some(match s.to_ascii_lowercase().as_str() {
            "normal" => Show::Normal,
            "maximized" => Show::Maximized,
            "minimized" => Show::Minimized,
            "minimized_maximized" => Show::MinimizedMaximized,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
struct SavedWindow {
    show: Show,
    /// Position of the restored (not maximized) window, physical screen pixels.
    rect: RECT,
    /// Device name of its monitor (`\\.\DISPLAY1`) and that monitor's rectangle.
    monitor: String,
    monitor_rect: RECT,
    /// Path of the executable, or `shell:AppsFolder\<AppUserModelID>` for packaged apps.
    app: String,
    title: String,
}

#[derive(Clone, Debug, PartialEq)]
struct Workspace {
    name: String,
    windows: Vec<SavedWindow>,
}

const HEADER: &str = "\
# RustToys workspaces, written by the Workspaces picker (you can also edit them by hand).
# One line per window, front to back:
#   window = state | left,top,right,bottom | monitor@left,top,right,bottom | app | title
# state: normal, maximized, minimized or minimized_maximized. Coordinates are physical
# screen pixels of the restored (not maximized) window, and of its monitor when saved.
# app: path of the program, or shell:AppsFolder\\<AppUserModelID> for Store apps.
";

fn path() -> PathBuf {
    crate::config::dir().join("workspaces.ini")
}

fn load() -> Vec<Workspace> {
    parse(&std::fs::read_to_string(path()).unwrap_or_default())
}

fn store(list: &[Workspace]) -> bool {
    std::fs::write(path(), serialize(list)).is_ok()
}

fn parse(text: &str) -> Vec<Workspace> {
    let mut out: Vec<Workspace> = Vec::new();
    let mut current = None;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            let name = clean_name(name);
            current = if name.is_empty() {
                None
            } else {
                // A repeated name continues the earlier section.
                Some(match out.iter().position(|w| same_name(&w.name, &name)) {
                    Some(i) => i,
                    None => {
                        out.push(Workspace {
                            name,
                            windows: Vec::new(),
                        });
                        out.len() - 1
                    }
                })
            };
            continue;
        }
        let (Some(i), Some((key, value))) = (current, line.split_once('=')) else {
            continue;
        };
        if key.trim().eq_ignore_ascii_case("window") {
            if let Some(w) = parse_window(value) {
                out[i].windows.push(w);
            }
        }
    }
    out
}

fn parse_window(value: &str) -> Option<SavedWindow> {
    // The title goes last, so it may contain `|` itself.
    let mut parts = value.splitn(5, '|').map(str::trim);
    let show = Show::parse(parts.next()?)?;
    let rect = parse_rect(parts.next()?)?;
    let (monitor, monitor_rect) = parts.next()?.rsplit_once('@')?;
    let monitor_rect = parse_rect(monitor_rect)?;
    let app = parts.next()?.to_string();
    if app.is_empty() {
        return None;
    }
    Some(SavedWindow {
        show,
        rect,
        monitor: monitor.trim().to_string(),
        monitor_rect,
        app,
        title: parts.next().unwrap_or("").to_string(),
    })
}

fn parse_rect(s: &str) -> Option<RECT> {
    let v: Vec<i32> = s
        .split(',')
        .map(|n| n.trim().parse().ok())
        .collect::<Option<_>>()?;
    let [left, top, right, bottom] = v[..] else {
        return None;
    };
    (right > left && bottom > top).then_some(RECT {
        left,
        top,
        right,
        bottom,
    })
}

fn rect_str(r: RECT) -> String {
    format!("{},{},{},{}", r.left, r.top, r.right, r.bottom)
}

fn serialize(list: &[Workspace]) -> String {
    let mut out = String::from(HEADER);
    for ws in list {
        out.push_str(&format!("\n[{}]\n", ws.name));
        for w in &ws.windows {
            let title: String = w
                .title
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect();
            out.push_str(&format!(
                "window = {} | {} | {}@{} | {} | {}\n",
                w.show.as_str(),
                rect_str(w.rect),
                w.monitor,
                rect_str(w.monitor_rect),
                w.app,
                title.trim()
            ));
        }
    }
    out
}

/// A workspace name that survives the file format: one line, no brackets, not too long.
fn clean_name(s: &str) -> String {
    let s: String = s
        .chars()
        .filter(|c| !c.is_control() && *c != '[' && *c != ']')
        .collect();
    s.trim()
        .chars()
        .take(MAX_NAME)
        .collect::<String>()
        .trim()
        .to_string()
}

fn same_name(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

fn same_app(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// Short display name of an app: `C:\...\Code.exe` -> `Code`,
/// `shell:AppsFolder\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App` -> `WindowsCalculator`.
fn app_name(app: &str) -> String {
    match app.strip_prefix("shell:AppsFolder\\") {
        Some(aumid) => {
            let family = aumid.split(['_', '!']).next().unwrap_or(aumid);
            family.rsplit('.').next().unwrap_or(family).to_string()
        }
        None => Path::new(app)
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| app.to_string()),
    }
}

fn windows_label(n: usize) -> String {
    if n == 1 {
        "1 window".into()
    } else {
        format!("{n} windows")
    }
}

/// "3 windows · Code, chrome, explorer"
fn summary(ws: &Workspace) -> String {
    let mut names: Vec<String> = Vec::new();
    for w in &ws.windows {
        let n = app_name(&w.app);
        if !names.iter().any(|m| same_app(m, &n)) {
            names.push(n);
        }
    }
    let mut text = windows_label(ws.windows.len());
    if !names.is_empty() {
        let more = names.len() > 4;
        names.truncate(4);
        text.push_str("  ·  ");
        text.push_str(&names.join(", "));
        if more {
            text.push_str(", …");
        }
    }
    text
}

// ---------------------------------------------------------------------------
// Matching and monitors (pure)

fn words(s: &str) -> Vec<String> {
    s.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(String::from)
        .collect()
}

/// How well an open window's title matches a saved one; higher is better, never 0 so any
/// window of the right app can still be used.
fn title_score(saved: &str, current: &str) -> u32 {
    if saved == current {
        return 1000;
    }
    let current = words(current);
    let mut seen = HashSet::new();
    let shared = words(saved)
        .into_iter()
        .filter(|w| current.contains(w) && seen.insert(w.clone()))
        .count() as u32;
    1 + (shared * 10).min(990)
}

/// Pairs saved windows `(app, title)` with open ones of the same app, best title matches
/// first; every open window is used at most once. `result[i]` is the open window for
/// `saved[i]`. Ties keep the saved order and prefer the frontmost open window.
fn assign(saved: &[(&str, &str)], open: &[(&str, &str)]) -> Vec<Option<usize>> {
    let mut pairs = Vec::new();
    for (i, (app, title)) in saved.iter().enumerate() {
        for (j, (open_app, open_title)) in open.iter().enumerate() {
            if same_app(app, open_app) {
                pairs.push((title_score(title, open_title), i, j));
            }
        }
    }
    pairs.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    let mut result = vec![None; saved.len()];
    let mut used = vec![false; open.len()];
    for (_, i, j) in pairs {
        if result[i].is_none() && !used[j] {
            result[i] = Some(j);
            used[j] = true;
        }
    }
    result
}

#[derive(Clone, Debug)]
struct Monitor {
    device: String,
    rect: RECT,
    work: RECT,
    primary: bool,
}

fn offset(r: RECT, dx: i32, dy: i32) -> RECT {
    RECT {
        left: r.left + dx,
        top: r.top + dy,
        right: r.right + dx,
        bottom: r.bottom + dy,
    }
}

fn intersects(a: RECT, b: RECT) -> bool {
    a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom
}

/// `r` moved, and shrunk if needed, to lie inside `area`.
fn fit(r: RECT, area: RECT) -> RECT {
    let w = (r.right - r.left).min(area.right - area.left);
    let h = (r.bottom - r.top).min(area.bottom - area.top);
    let left = r.left.clamp(area.left, area.right - w);
    let top = r.top.clamp(area.top, area.bottom - h);
    RECT {
        left,
        top,
        right: left + w,
        bottom: top + h,
    }
}

/// Where a saved window goes on the monitors there are now. On an unchanged monitor it
/// keeps its exact position; on one that moved or changed resolution it keeps its place
/// relative to the monitor, inside the work area; if its monitor is gone it goes to the
/// primary monitor the same way.
fn target_rect(w: &SavedWindow, monitors: &[Monitor]) -> RECT {
    if monitors.iter().any(|m| m.rect == w.monitor_rect) {
        return w.rect;
    }
    let target = monitors
        .iter()
        .find(|m| m.device.eq_ignore_ascii_case(&w.monitor))
        .or_else(|| monitors.iter().find(|m| m.primary))
        .or_else(|| monitors.first());
    match target {
        Some(m) => fit(
            offset(
                w.rect,
                m.rect.left - w.monitor_rect.left,
                m.rect.top - w.monitor_rect.top,
            ),
            m.work,
        ),
        None => w.rect,
    }
}

// ---------------------------------------------------------------------------
// Windows, apps and monitors (Win32)

fn monitor_of(hmon: HMONITOR) -> Option<Monitor> {
    let mut mi = MONITORINFOEXW::default();
    mi.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    unsafe {
        if !GetMonitorInfoW(hmon, &mut mi as *mut MONITORINFOEXW as *mut MONITORINFO).as_bool() {
            return None;
        }
    }
    let n = mi
        .szDevice
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(mi.szDevice.len());
    Some(Monitor {
        device: String::from_utf16_lossy(&mi.szDevice[..n]),
        rect: mi.monitorInfo.rcMonitor,
        work: mi.monitorInfo.rcWork,
        primary: mi.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
    })
}

fn monitors() -> Vec<Monitor> {
    unsafe extern "system" fn visit(hmon: HMONITOR, _dc: HDC, _r: *mut RECT, lp: LPARAM) -> BOOL {
        let list = &mut *(lp.0 as *mut Vec<Monitor>);
        if let Some(m) = monitor_of(hmon) {
            list.push(m);
        }
        BOOL(1)
    }
    let mut list: Vec<Monitor> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(visit), LPARAM(&mut list as *mut _ as isize));
    }
    list
}

/// `GetWindowPlacement` speaks "workspace" coordinates, whose origin is the top-left
/// corner of the primary monitor's work area: this is that corner in screen coordinates.
fn workspace_origin() -> (i32, i32) {
    let primary = unsafe { MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY) };
    monitor_of(primary).map_or((0, 0), |m| (m.work.left, m.work.top))
}

/// AppUserModelID of a packaged process; `None` for classic desktop programs.
fn package_app_id(pid: u32) -> Option<String> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 256];
        let mut len = buf.len() as u32;
        let err = GetApplicationUserModelId(h, &mut len, Some(PWSTR(buf.as_mut_ptr())));
        let _ = CloseHandle(h);
        if err != ERROR_SUCCESS {
            return None;
        }
        let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..n])).filter(|s| !s.is_empty())
    }
}

/// The AppUserModelID the taskbar uses for a window (set by `ApplicationFrameHost` on the
/// frames of Store apps, also while their content is suspended or minimized).
fn window_app_id(hwnd: HWND) -> Option<String> {
    unsafe {
        let store: IPropertyStore = SHGetPropertyStoreForWindow(hwnd).ok()?;
        let mut value = store.GetValue(&PKEY_APP_USER_MODEL_ID).ok()?;
        let text = PropVariantToStringAlloc(&value).ok();
        let _ = PropVariantClear(&mut value);
        let p = text?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as _));
        s.filter(|s| !s.is_empty())
    }
}

/// Process of the app shown inside a Store app frame (a child window of another process).
fn hosted_pid(frame: HWND, frame_pid: u32) -> Option<u32> {
    struct Find {
        frame_pid: u32,
        found: u32,
    }
    unsafe extern "system" fn visit(hwnd: HWND, lp: LPARAM) -> BOOL {
        let f = &mut *(lp.0 as *mut Find);
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid != 0 && pid != f.frame_pid {
            f.found = pid;
            return BOOL(0);
        }
        BOOL(1)
    }
    let mut find = Find { frame_pid, found: 0 };
    unsafe {
        let _ = EnumChildWindows(Some(frame), Some(visit), LPARAM(&mut find as *mut _ as isize));
    }
    (find.found != 0).then_some(find.found)
}

/// What identifies the app that owns `hwnd`, and starts it again: the executable path, or
/// `shell:AppsFolder\<AUMID>` for packaged apps. `None` if neither can be found.
fn app_of(hwnd: HWND, image: &str) -> Option<String> {
    let mut pid = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    let frame_host = Path::new(image)
        .file_name()
        .is_some_and(|f| f.eq_ignore_ascii_case("ApplicationFrameHost.exe"));
    let aumid = if frame_host {
        hosted_pid(hwnd, pid)
            .and_then(package_app_id)
            .or_else(|| window_app_id(hwnd))
    } else {
        package_app_id(pid)
    };
    match aumid {
        Some(id) => Some(format!("shell:AppsFolder\\{id}")),
        None if !frame_host && !image.is_empty() => Some(image.to_string()),
        None => None,
    }
}

fn placement(hwnd: HWND) -> Option<WINDOWPLACEMENT> {
    let mut wp = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    unsafe { GetWindowPlacement(hwnd, &mut wp).ok()? };
    Some(wp)
}

fn window_rect(hwnd: HWND) -> Option<RECT> {
    let mut r = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut r).ok()? };
    Some(r)
}

/// The app windows on screen now, front to back, as they would be saved.
fn capture() -> Vec<SavedWindow> {
    let (ox, oy) = workspace_origin();
    open_windows::enumerate()
        .into_iter()
        .filter_map(|w| {
            let hwnd = HWND(w.hwnd as *mut _);
            let app = app_of(hwnd, &w.image)?;
            let wp = placement(hwnd)?;
            let (minimized, maximized) = unsafe { (IsIconic(hwnd).as_bool(), IsZoomed(hwnd).as_bool()) };
            let show = match (minimized, maximized) {
                (true, _) if wp.flags.contains(WPF_RESTORETOMAXIMIZED) => Show::MinimizedMaximized,
                (true, _) => Show::Minimized,
                (false, true) => Show::Maximized,
                (false, false) => Show::Normal,
            };
            // A window snapped to half the screen keeps its pre-snap size as the "normal"
            // position: for a window that is neither minimized nor maximized, save what is
            // actually on screen.
            let rect = match show {
                Show::Normal => window_rect(hwnd)?,
                _ => offset(wp.rcNormalPosition, ox, oy),
            };
            let hmon = unsafe {
                if minimized {
                    MonitorFromRect(&rect, MONITOR_DEFAULTTONEAREST)
                } else {
                    MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST)
                }
            };
            let m = monitor_of(hmon)?;
            // A window maximized after moving to another monitor may remember a normal
            // position on the old one: keep it on the monitor where it is maximized.
            let rect = if intersects(rect, m.rect) {
                rect
            } else {
                fit(rect, m.work)
            };
            Some(SavedWindow {
                show,
                rect,
                monitor: m.device,
                monitor_rect: m.rect,
                app,
                title: w.title,
            })
        })
        .collect()
}

/// Whether `hwnd` already shows as `show` at `rect` (screen coordinates).
fn already_placed(hwnd: HWND, show: Show, rect: RECT, origin: (i32, i32)) -> bool {
    let Some(wp) = placement(hwnd) else {
        return false;
    };
    let (minimized, maximized) = unsafe { (IsIconic(hwnd).as_bool(), IsZoomed(hwnd).as_bool()) };
    let normal = offset(wp.rcNormalPosition, origin.0, origin.1);
    match show {
        Show::Normal => !minimized && !maximized && window_rect(hwnd) == Some(rect),
        Show::Maximized => maximized && normal == rect,
        Show::Minimized | Show::MinimizedMaximized => minimized && normal == rect,
    }
}

/// Moves `hwnd` where `w` was saved. `false` if Windows refused (for example a window of
/// a program running as administrator, which a normal process may not move).
fn place(hwnd: HWND, w: &SavedWindow, monitors: &[Monitor], origin: (i32, i32)) -> bool {
    let rect = target_rect(w, monitors);
    if already_placed(hwnd, w.show, rect, origin) {
        return true;
    }
    let mut wp = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        // Posted to the window's thread, so a hung app cannot block RustToys.
        flags: WPF_ASYNCWINDOWPLACEMENT,
        rcNormalPosition: offset(rect, -origin.0, -origin.1),
        ..Default::default()
    };
    let mut set = |cmd: SHOW_WINDOW_CMD| {
        wp.showCmd = cmd.0 as u32;
        unsafe { SetWindowPlacement(hwnd, &wp).is_ok() }
    };
    // Moving to a monitor with another scale makes the app resize itself for the new DPI:
    // placing it a second time, once it is there, restores the exact size.
    match w.show {
        Show::Normal => set(SW_SHOWNOACTIVATE) && set(SW_SHOWNOACTIVATE),
        Show::Maximized => set(SW_SHOWNOACTIVATE) && set(SW_SHOWMAXIMIZED),
        Show::Minimized => set(SW_SHOWMINNOACTIVE),
        Show::MinimizedMaximized => {
            wp.flags |= WPF_RESTORETOMAXIMIZED;
            unsafe {
                wp.showCmd = SW_SHOWMINNOACTIVE.0 as u32;
                SetWindowPlacement(hwnd, &wp).is_ok()
            }
        }
    }
}

/// Starts an app (an executable path or `shell:AppsFolder\<AUMID>`).
fn launch(app: &str) -> bool {
    let file = wide(app);
    let dir = Path::new(app)
        .parent()
        .filter(|_| !app.starts_with("shell:"))
        .map(|p| wide(&p.to_string_lossy()));
    let dir_ptr = dir.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr()));
    let r = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(file.as_ptr()),
            None,
            dir_ptr,
            SW_SHOWNORMAL,
        )
    };
    r.0 as isize > 32
}

fn hook(event: u32) -> Option<HWINEVENTHOOK> {
    let h = unsafe {
        SetWinEventHook(
            event,
            event,
            None,
            Some(on_win_event),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        )
    };
    (!h.is_invalid()).then_some(h)
}

unsafe extern "system" fn on_win_event(
    _hook: HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if id_object != OBJID_WINDOW.0 || id_child != 0 || hwnd.is_invalid() {
        return;
    }
    if let Some(state) = STATE.load(Ordering::Relaxed).as_mut() {
        state.on_window(hwnd);
    }
}

// ---------------------------------------------------------------------------
// Restore

/// A restore waiting for apps it started to open their windows.
struct Restore {
    name: String,
    /// Alive only while `waiting` is not empty.
    hooks: Vec<HWINEVENTHOOK>,
    /// Saved windows whose app has been started but has not shown a window yet.
    waiting: Vec<SavedWindow>,
    /// Windows that were open when the restore began, or have been placed since.
    taken: HashSet<isize>,
    monitors: Vec<Monitor>,
    origin: (i32, i32),
    /// Apps that could not be started, or whose window Windows refused to move.
    failed: Vec<String>,
}

// ---------------------------------------------------------------------------
// Picker

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    List,
    /// Typing the name for "Save current windows as…".
    Naming,
    /// "Delete …?" on the selected workspace.
    ConfirmDelete,
}

struct Fonts {
    header: HFONT,
    title: HFONT,
    small: HFONT,
    glyph: HFONT,
}

impl Fonts {
    fn new(dpi: u32) -> Self {
        Self {
            header: font(15, FW_SEMIBOLD.0, w!("Segoe UI"), dpi),
            title: font(14, FW_SEMIBOLD.0, w!("Segoe UI"), dpi),
            small: font(12, FW_NORMAL.0, w!("Segoe UI"), dpi),
            glyph: font(16, FW_NORMAL.0, w!("Segoe Fluent Icons"), dpi),
        }
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        for f in [self.header, self.title, self.small, self.glyph] {
            unsafe {
                let _ = DeleteObject(f.into());
            }
        }
    }
}

struct State {
    /// The picker; created on first use, it also receives the restore timers.
    hwnd: HWND,
    timeout_ms: u32,
    workspaces: Vec<Workspace>,
    mode: Mode,
    name: String,
    pending_surrogate: Option<u16>,
    /// Windows "Save current windows as…" would store, counted when naming starts.
    open_count: usize,
    /// Row 0 is "Save current windows as…", row `i` is `workspaces[i - 1]`.
    selected: usize,
    scroll: usize,
    last_mouse: POINT,
    dpi: u32,
    fonts: Option<Fonts>,
    restore: Option<Restore>,
    /// Windows started by a restore, checked again when `SETTLE_TIMER` fires.
    settle: Vec<(isize, SavedWindow)>,
}

impl State {
    fn new(timeout_ms: u32) -> Self {
        Self {
            hwnd: HWND::default(),
            timeout_ms,
            workspaces: Vec::new(),
            mode: Mode::List,
            name: String::new(),
            pending_surrogate: None,
            open_count: 0,
            selected: 0,
            scroll: 0,
            last_mouse: POINT::default(),
            dpi: 96,
            fonts: None,
            restore: None,
            settle: Vec::new(),
        }
    }

    fn ensure_window(&mut self) -> bool {
        if !self.hwnd.is_invalid() {
            return true;
        }
        unsafe {
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                style: CS_DROPSHADOW,
                lpfnWndProc: Some(wndproc),
                hInstance: hinst.into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: CLASS,
                ..Default::default()
            };
            RegisterClassExW(&wc);
            let Ok(hwnd) = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                CLASS,
                w!("Workspaces"),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(hinst.into()),
                None,
            ) else {
                return false;
            };
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, self as *mut Self as isize);
            self.hwnd = hwnd;
            let corners = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &corners as *const _ as *const _,
                size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
            );
            crate::ui::apply_window_theme(hwnd);
        }
        true
    }

    // --- Restoring ---------------------------------------------------------

    fn restore_named(&mut self, name: &str) {
        match load().into_iter().find(|w| same_name(&w.name, name)) {
            Some(ws) => self.restore(ws),
            None => crate::notify("Workspaces", &format!("There is no workspace named \"{name}\".")),
        }
    }

    fn restore(&mut self, ws: Workspace) {
        // A restore still waiting for apps gives way to the new one.
        self.cancel_restore();
        if ws.windows.is_empty() || !self.ensure_window() {
            return;
        }
        let monitors = monitors();
        let origin = workspace_origin();
        let open: Vec<(isize, String, String)> = open_windows::enumerate()
            .into_iter()
            .filter_map(|w| Some((w.hwnd, app_of(HWND(w.hwnd as *mut _), &w.image)?, w.title)))
            .collect();
        let saved_keys: Vec<(&str, &str)> = ws
            .windows
            .iter()
            .map(|w| (w.app.as_str(), w.title.as_str()))
            .collect();
        let open_keys: Vec<(&str, &str)> = open.iter().map(|o| (o.1.as_str(), o.2.as_str())).collect();
        let matches = assign(&saved_keys, &open_keys);

        let mut r = Restore {
            name: ws.name.clone(),
            hooks: Vec::new(),
            waiting: Vec::new(),
            taken: open.iter().map(|o| o.0).collect(),
            monitors,
            origin,
            failed: Vec::new(),
        };
        for (w, m) in ws.windows.iter().zip(&matches) {
            match m {
                Some(j) => {
                    if !place(HWND(open[*j].0 as *mut _), w, &r.monitors, origin) {
                        r.failed.push(app_name(&w.app));
                    }
                }
                None => r.waiting.push(w.clone()),
            }
        }
        // One launch per missing window: a second start of most programs opens a second
        // window, and single-window apps simply come to the front again.
        r.waiting.retain(|w| {
            let ok = launch(&w.app);
            if !ok {
                r.failed.push(app_name(&w.app));
            }
            ok
        });
        let waiting = !r.waiting.is_empty();
        self.restore = Some(r);
        if !waiting {
            self.finish_restore();
            return;
        }
        // New windows announce themselves when shown; a window may still lack its title
        // then (it gets one a moment later) or be cloaked while a Store app starts.
        let hooks: Vec<HWINEVENTHOOK> = [EVENT_OBJECT_SHOW, EVENT_OBJECT_NAMECHANGE, EVENT_OBJECT_UNCLOAKED]
            .into_iter()
            .filter_map(hook)
            .collect();
        if let Some(r) = &mut self.restore {
            r.hooks = hooks;
        }
        unsafe {
            SetTimer(Some(self.hwnd), TIMEOUT_TIMER, self.timeout_ms, None);
        }
        // Apps started first may have opened their window while later ones were starting,
        // before the hooks existed: look once at what is on screen now.
        for w in open_windows::enumerate() {
            self.on_window(HWND(w.hwnd as *mut _));
        }
    }

    /// A window was shown, renamed or uncloaked while a restore waits: if it is a new
    /// window of an app the restore started, it takes the place of the best saved match.
    fn on_window(&mut self, hwnd: HWND) {
        let Some(r) = &mut self.restore else { return };
        let key = hwnd.0 as isize;
        if r.taken.contains(&key) || unsafe { GetAncestor(hwnd, GA_ROOT) } != hwnd {
            return;
        }
        // Not a window `enumerate` would list (yet): no title, cloaked, a tool window...
        let Some(info) = open_windows::describe_one(hwnd) else {
            return;
        };
        let Some(app) = app_of(hwnd, &info.image) else {
            return;
        };
        let best = r
            .waiting
            .iter()
            .enumerate()
            .filter(|(_, w)| same_app(&w.app, &app))
            .max_by_key(|(i, w)| (title_score(&w.title, &info.title), std::cmp::Reverse(*i)))
            .map(|(i, _)| i);
        let Some(i) = best else {
            // Its app is known and nothing waits for it: it never will (the list only
            // shrinks), so later events of this window are ignored straight away.
            r.taken.insert(key);
            return;
        };
        let saved = r.waiting.remove(i);
        r.taken.insert(key);
        if place(hwnd, &saved, &r.monitors, r.origin) {
            self.settle.push((key, saved));
            unsafe {
                SetTimer(Some(self.hwnd), SETTLE_TIMER, SETTLE_MS, None);
            }
        } else {
            r.failed.push(app_name(&saved.app));
        }
        if r.waiting.is_empty() {
            self.finish_restore();
        }
    }

    /// Places the launched windows again, in case their app moved them while starting.
    fn settle(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), SETTLE_TIMER);
        }
        if self.settle.is_empty() {
            return;
        }
        let monitors = monitors();
        let origin = workspace_origin();
        for (key, w) in self.settle.drain(..) {
            let hwnd = HWND(key as *mut _);
            if unsafe { IsWindow(Some(hwnd)).as_bool() } {
                place(hwnd, &w, &monitors, origin);
            }
        }
    }

    /// Stops waiting (unhooks, cancels the deadline) and returns what was left.
    fn cancel_restore(&mut self) -> Option<Restore> {
        let mut r = self.restore.take()?;
        unsafe {
            for h in r.hooks.drain(..) {
                let _ = UnhookWinEvent(h);
            }
            if !self.hwnd.is_invalid() {
                let _ = KillTimer(Some(self.hwnd), TIMEOUT_TIMER);
            }
        }
        Some(r)
    }

    /// Ends the restore and reports what could not be brought back, if anything.
    fn finish_restore(&mut self) {
        let Some(r) = self.cancel_restore() else { return };
        let mut problems = Vec::new();
        if !r.waiting.is_empty() {
            let names: Vec<String> = r.waiting.iter().map(|w| app_name(&w.app)).collect();
            problems.push(format!("No window appeared in time for {}.", list_names(&names)));
        }
        if !r.failed.is_empty() {
            problems.push(format!("Could not start or move {}.", list_names(&r.failed)));
        }
        if !problems.is_empty() {
            crate::notify(&format!("Workspace \"{}\"", r.name), &problems.join(" "));
        }
    }

    // --- Picker ------------------------------------------------------------

    fn is_open(&self) -> bool {
        !self.hwnd.is_invalid() && unsafe { IsWindowVisible(self.hwnd).as_bool() }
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

    fn row_count(&self) -> usize {
        self.workspaces.len() + 1
    }

    fn rows(&self) -> usize {
        self.row_count().min(MAX_ROWS)
    }

    fn height(&self) -> i32 {
        self.s(HEADER_H + self.rows() as i32 * ROW_H + 2 * PAD + HINT_H)
    }

    fn set_dpi(&mut self, dpi: u32) {
        if self.fonts.is_none() || dpi != self.dpi {
            self.dpi = dpi;
            self.fonts = Some(Fonts::new(dpi));
        }
    }

    fn show(&mut self) {
        if !self.ensure_window() {
            return;
        }
        self.workspaces = load();
        self.mode = Mode::List;
        self.name.clear();
        self.pending_surrogate = None;
        self.selected = usize::from(!self.workspaces.is_empty());
        self.scroll = 0;
        unsafe {
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            self.last_mouse = pt;
            let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
            let (mut dx, mut dy) = (96, 96);
            let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
            self.set_dpi(dx);
            let work = monitor_of(mon).map_or(RECT::default(), |m| m.work);
            let w = self.s(WIDTH);
            let x = work.left + (work.right - work.left - w) / 2;
            let y = work.top + (work.bottom - work.top) / 5;
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                x,
                y,
                w,
                self.height(),
                SWP_SHOWWINDOW,
            );
            let _ = SetForegroundWindow(self.hwnd);
            let _ = SetFocus(Some(self.hwnd));
        }
        self.repaint();
    }

    fn hide(&mut self) {
        self.mode = Mode::List;
        if !self.hwnd.is_invalid() {
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
        }
    }

    fn repaint(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    /// Fits the window to the number of rows and keeps the selection in view.
    fn relayout(&mut self) {
        let rows = self.rows();
        self.selected = self.selected.min(self.row_count() - 1);
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + rows {
            self.scroll = self.selected + 1 - rows;
        }
        self.scroll = self.scroll.min(self.row_count() - rows);
        if self.is_open() {
            unsafe {
                let _ = SetWindowPos(
                    self.hwnd,
                    None,
                    0,
                    0,
                    self.s(WIDTH),
                    self.height(),
                    SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOMOVE,
                );
            }
        }
        self.repaint();
    }

    fn move_selection(&mut self, delta: isize) {
        if self.mode != Mode::List {
            return;
        }
        let last = self.row_count() as isize - 1;
        self.selected = (self.selected as isize + delta).clamp(0, last) as usize;
        self.relayout();
    }

    fn row_at(&self, y: i32) -> Option<usize> {
        let top = self.s(HEADER_H + PAD);
        if y < top {
            return None;
        }
        let row = ((y - top) / self.s(ROW_H)) as usize;
        let idx = self.scroll + row;
        (row < self.rows() && idx < self.row_count()).then_some(idx)
    }

    fn activate_row(&mut self, row: usize) {
        self.selected = row;
        if row == 0 {
            self.start_naming(String::new());
        } else if let Some(ws) = self.workspaces.get(row - 1).cloned() {
            self.hide();
            self.restore(ws);
        }
    }

    fn start_naming(&mut self, initial: String) {
        self.mode = Mode::Naming;
        self.name = initial;
        self.pending_surrogate = None;
        self.selected = 0;
        self.open_count = capture().len();
        self.relayout();
    }

    /// Index of the workspace the typed name would replace.
    fn existing(&self, name: &str) -> Option<usize> {
        self.workspaces.iter().position(|w| same_name(&w.name, name))
    }

    fn save_named(&mut self) {
        let name = clean_name(&self.name);
        if name.is_empty() {
            return;
        }
        let windows = capture();
        if windows.is_empty() {
            crate::notify("Workspaces", "There are no app windows to save.");
            return;
        }
        let ws = Workspace { name, windows };
        // Re-read the file: it may have been edited by hand while the picker was open.
        self.workspaces = load();
        let i = match self.existing(&ws.name) {
            Some(i) => {
                self.workspaces[i] = ws;
                i
            }
            None => {
                self.workspaces.push(ws);
                self.workspaces.len() - 1
            }
        };
        if !store(&self.workspaces) {
            crate::notify("Workspaces", "Could not write workspaces.ini.");
        }
        self.mode = Mode::List;
        self.name.clear();
        self.selected = i + 1;
        self.relayout();
    }

    fn delete_selected(&mut self) {
        self.mode = Mode::List;
        if self.selected == 0 || self.selected > self.workspaces.len() {
            self.relayout();
            return;
        }
        let name = self.workspaces[self.selected - 1].name.clone();
        self.workspaces = load();
        if let Some(i) = self.existing(&name) {
            self.workspaces.remove(i);
            if !store(&self.workspaces) {
                crate::notify("Workspaces", "Could not write workspaces.ini.");
            }
        }
        self.relayout();
    }

    fn type_char(&mut self, unit: u16) {
        if self.mode == Mode::ConfirmDelete {
            return;
        }
        if self.mode == Mode::List {
            // Typing in the list starts naming a new workspace.
            if unit < 0x20 || unit == 0x7F {
                return;
            }
            self.start_naming(String::new());
        }
        match unit {
            0x08 => {
                self.name.pop();
            }
            0x7F => {
                // Ctrl+Backspace: delete the last word.
                let trimmed = self.name.trim_end().len();
                self.name.truncate(trimmed);
                let cut = self
                    .name
                    .char_indices()
                    .rev()
                    .find(|(_, c)| c.is_whitespace())
                    .map_or(0, |(i, c)| i + c.len_utf8());
                self.name.truncate(cut);
            }
            u if u < 0x20 => return,
            0xD800..=0xDBFF => {
                self.pending_surrogate = Some(unit);
                return;
            }
            0xDC00..=0xDFFF => match self.pending_surrogate.take() {
                Some(high) => self.name.push_str(&String::from_utf16_lossy(&[high, unit])),
                None => return,
            },
            u => {
                if let Some(c) = char::from_u32(u as u32) {
                    if self.name.chars().count() < MAX_NAME && c != '[' && c != ']' {
                        self.name.push(c);
                    }
                }
            }
        }
        self.repaint();
    }

    fn key_down(&mut self, vk: VIRTUAL_KEY) {
        match self.mode {
            Mode::List => {
                let page = MAX_ROWS as isize;
                match vk {
                    VK_ESCAPE => self.hide(),
                    VK_DOWN => self.move_selection(1),
                    VK_UP => self.move_selection(-1),
                    VK_NEXT => self.move_selection(page),
                    VK_PRIOR => self.move_selection(-page),
                    VK_HOME => self.move_selection(-(self.row_count() as isize)),
                    VK_END => self.move_selection(self.row_count() as isize),
                    VK_RETURN => self.activate_row(self.selected),
                    VK_DELETE if self.selected > 0 => {
                        self.mode = Mode::ConfirmDelete;
                        self.repaint();
                    }
                    _ => {}
                }
            }
            Mode::Naming => match vk {
                VK_ESCAPE => {
                    self.mode = Mode::List;
                    self.name.clear();
                    self.selected = usize::from(!self.workspaces.is_empty());
                    self.relayout();
                }
                VK_RETURN => self.save_named(),
                _ => {}
            },
            Mode::ConfirmDelete => match vk {
                VK_RETURN => self.delete_selected(),
                VK_ESCAPE => {
                    self.mode = Mode::List;
                    self.repaint();
                }
                _ => {}
            },
        }
    }

    /// Title and subtitle of a row, and whether the title is a warning.
    fn row_text(&self, row: usize) -> (String, String, bool) {
        if row == 0 {
            if self.mode != Mode::Naming {
                return (
                    "Save current windows as…".into(),
                    "Stores the open app windows, where they are and how big".into(),
                    false,
                );
            }
            let name = clean_name(&self.name);
            let count = windows_label(self.open_count);
            let sub = match self.existing(&name) {
                _ if name.is_empty() => format!("Type a name, Enter saves {count}"),
                Some(i) => format!("Enter replaces \"{}\" with {count}", self.workspaces[i].name),
                None => format!("Enter saves {count}"),
            };
            return (self.name.clone(), sub, false);
        }
        let ws = &self.workspaces[row - 1];
        if self.mode == Mode::ConfirmDelete && row == self.selected {
            return (
                format!("Delete \"{}\"?", ws.name),
                "Enter deletes it  ·  Esc keeps it".into(),
                true,
            );
        }
        (ws.name.clone(), summary(ws), false)
    }

    fn paint(&self) {
        let t = crate::ui::theme();
        let Some(fonts) = &self.fonts else { return };
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(self.hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(self.hwnd, &mut rc);
            let (w, h) = (rc.right, rc.bottom);
            let dc = CreateCompatibleDC(Some(hdc));
            let bmp = CreateCompatibleBitmap(hdc, w, h);
            let old = SelectObject(dc, bmp.into());
            fill(dc, rc, t.bg);
            SetBkMode(dc, TRANSPARENT);

            // Header.
            let header_h = self.s(HEADER_H);
            draw_text(
                dc,
                fonts.glyph,
                t.accent,
                &GLYPH.to_string(),
                RECT {
                    left: self.s(14),
                    top: 0,
                    right: self.s(40),
                    bottom: header_h,
                },
                DT_CENTER | DT_VCENTER,
            );
            draw_text(
                dc,
                fonts.header,
                t.text,
                "Workspaces",
                RECT {
                    left: self.s(48),
                    top: 0,
                    right: w - self.s(120),
                    bottom: header_h,
                },
                DT_LEFT | DT_VCENTER,
            );
            let saved = match self.workspaces.len() {
                0 => "none saved yet".to_string(),
                n => format!("{n} saved"),
            };
            draw_text(
                dc,
                fonts.small,
                t.subtle,
                &saved,
                RECT {
                    left: w - self.s(140),
                    top: 0,
                    right: w - self.s(16),
                    bottom: header_h,
                },
                DT_RIGHT | DT_VCENTER,
            );
            fill(
                dc,
                RECT {
                    left: 0,
                    top: header_h - 1,
                    right: w,
                    bottom: header_h,
                },
                t.line,
            );

            // Rows.
            let row_h = self.s(ROW_H);
            let list_top = header_h + self.s(PAD);
            let end = (self.scroll + self.rows()).min(self.row_count());
            for (slot, row) in (self.scroll..end).enumerate() {
                let top = list_top + slot as i32 * row_h;
                let r = RECT {
                    left: self.s(PAD),
                    top,
                    right: w - self.s(PAD),
                    bottom: top + row_h,
                };
                if row == self.selected {
                    round_rect(dc, r, self.s(6), t.selected, None);
                    let mid = top + row_h / 2;
                    round_rect(
                        dc,
                        RECT {
                            left: r.left,
                            top: mid - self.s(9),
                            right: r.left + self.s(3),
                            bottom: mid + self.s(9),
                        },
                        self.s(1),
                        t.accent,
                        None,
                    );
                }
                let glyph = if row == 0 { GLYPH_ADD } else { GLYPH };
                draw_text(
                    dc,
                    fonts.glyph,
                    if row == 0 { t.accent } else { t.subtle },
                    &glyph.to_string(),
                    RECT {
                        left: r.left + self.s(10),
                        top,
                        right: r.left + self.s(38),
                        bottom: top + row_h,
                    },
                    DT_CENTER | DT_VCENTER,
                );
                let left = r.left + self.s(46);
                let right = r.right - self.s(12);
                let (title, subtitle, warning) = self.row_text(row);
                let title_rect = RECT {
                    left,
                    top: top + self.s(5),
                    right,
                    bottom: top + self.s(27),
                };
                if row == 0 && self.mode == Mode::Naming {
                    // The name field, with its caret.
                    let caret_x = if title.is_empty() {
                        draw_text(
                            dc,
                            fonts.title,
                            t.subtle,
                            "Name of the workspace",
                            title_rect,
                            DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
                        );
                        left
                    } else {
                        let width = text_width(dc, fonts.title, &title);
                        let align = if width > right - left { DT_RIGHT } else { DT_LEFT };
                        draw_text(dc, fonts.title, t.text, &title, title_rect, align | DT_VCENTER);
                        (left + width).min(right)
                    };
                    let mid = (title_rect.top + title_rect.bottom) / 2;
                    fill(
                        dc,
                        RECT {
                            left: caret_x + 1,
                            top: mid - self.s(9),
                            right: caret_x + 1 + self.s(2).max(1),
                            bottom: mid + self.s(9),
                        },
                        t.accent,
                    );
                } else {
                    draw_text(
                        dc,
                        fonts.title,
                        if warning { t.danger } else { t.text },
                        &title,
                        title_rect,
                        DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
                    );
                }
                draw_text(
                    dc,
                    fonts.small,
                    t.subtle,
                    &subtitle,
                    RECT {
                        left,
                        top: top + self.s(26),
                        right,
                        bottom: top + self.s(44),
                    },
                    DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
                );
            }

            // Scroll indicator when not every row fits.
            let rows = self.rows();
            if self.row_count() > rows {
                let track = rows as i32 * row_h;
                let thumb = (track * rows as i32 / self.row_count() as i32).max(self.s(16));
                let max_scroll = (self.row_count() - rows) as i32;
                let y = list_top + (track - thumb) * self.scroll as i32 / max_scroll;
                round_rect(
                    dc,
                    RECT {
                        left: w - self.s(5),
                        top: y,
                        right: w - self.s(2),
                        bottom: y + thumb,
                    },
                    self.s(1),
                    t.line,
                    None,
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
            let hint = match self.mode {
                Mode::List => "Enter restores  ·  Del deletes  ·  Esc closes",
                Mode::Naming => "Enter saves  ·  Esc cancels",
                Mode::ConfirmDelete => "Enter deletes  ·  Esc cancels",
            };
            draw_text(
                dc,
                fonts.small,
                t.subtle,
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
            let _ = EndPaint(self.hwnd, &ps);
        }
    }

    fn handle(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_PAINT => self.paint(),
            WM_ERASEBKGND => return Some(LRESULT(1)),
            WM_ACTIVATE if wp.0 & 0xFFFF == 0 => self.hide(), // WA_INACTIVE: clicked elsewhere
            WM_CLOSE => self.hide(),
            WM_KEYDOWN => self.key_down(VIRTUAL_KEY(wp.0 as u16)),
            WM_CHAR => self.type_char(wp.0 as u16),
            WM_TIMER if wp.0 == TIMEOUT_TIMER => self.finish_restore(),
            WM_TIMER if wp.0 == SETTLE_TIMER => self.settle(),
            WM_MOUSEMOVE if self.mode == Mode::List => {
                // Only a real move (not the one Windows sends when the picker appears under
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
                if let Some(row) = self.row_at((lp.0 >> 16 & 0xFFFF) as i16 as i32) {
                    match self.mode {
                        Mode::Naming if row == 0 => {}
                        Mode::ConfirmDelete if row == self.selected => {}
                        _ => {
                            self.mode = Mode::List;
                            self.activate_row(row);
                        }
                    }
                }
            }
            WM_MOUSEWHEEL => {
                let delta = (wp.0 >> 16 & 0xFFFF) as i16 as isize;
                self.move_selection(-delta / 120 * 3);
            }
            WM_DPICHANGED => {
                // Keep the position chosen in `show`, only resize for the new scale.
                self.set_dpi((wp.0 & 0xFFFF) as u32);
                unsafe {
                    let _ = SetWindowPos(
                        self.hwnd,
                        None,
                        0,
                        0,
                        self.s(WIDTH),
                        self.height(),
                        SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOMOVE,
                    );
                }
                self.repaint();
            }
            _ => return None,
        }
        Some(LRESULT(0))
    }
}

impl Drop for State {
    fn drop(&mut self) {
        self.cancel_restore();
        if !self.hwnd.is_invalid() {
            unsafe {
                SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(self.hwnd); // also kills its timers
            }
        }
    }
}

/// "Code, chrome and 2 more"
fn list_names(names: &[String]) -> String {
    let mut unique: Vec<&str> = Vec::new();
    for n in names {
        if !unique.iter().any(|u| same_app(u, n)) {
            unique.push(n);
        }
    }
    match unique.len() {
        0 => String::new(),
        1..=3 => unique.join(", "),
        n => format!("{} and {} more", unique[..2].join(", "), n - 2),
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut State;
    if let Some(s) = state.as_mut() {
        if let Some(r) = s.handle(msg, wp, lp) {
            return r;
        }
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT {
            left,
            top,
            right,
            bottom,
        }
    }

    fn window(app: &str, title: &str) -> SavedWindow {
        SavedWindow {
            show: Show::Normal,
            rect: rect(100, 100, 900, 700),
            monitor: r"\\.\DISPLAY1".into(),
            monitor_rect: rect(0, 0, 1920, 1080),
            app: app.into(),
            title: title.into(),
        }
    }

    fn monitor(device: &str, r: RECT, primary: bool) -> Monitor {
        Monitor {
            device: device.into(),
            rect: r,
            work: RECT {
                bottom: r.bottom - 48,
                ..r
            },
            primary,
        }
    }

    #[test]
    fn file_round_trips() {
        let list = vec![
            Workspace {
                name: "Coding".into(),
                windows: vec![
                    SavedWindow {
                        show: Show::Maximized,
                        title: "main.rs | rusttoys - Visual Studio Code".into(),
                        ..window(r"C:\Program Files\VS Code\Code.exe", "")
                    },
                    SavedWindow {
                        show: Show::MinimizedMaximized,
                        rect: rect(-1800, 20, -200, 900),
                        monitor: r"\\.\DISPLAY2".into(),
                        monitor_rect: rect(-1920, 0, 0, 1080),
                        ..window(
                            r"shell:AppsFolder\Microsoft.WindowsTerminal_8wekyb3d8bbwe!App",
                            "",
                        )
                    },
                ],
            },
            Workspace {
                name: "Évening".into(),
                windows: vec![window(r"C:\Windows\explorer.exe", "Downloads")],
            },
        ];
        let text = serialize(&list);
        assert!(text.contains("[Coding]\nwindow = maximized | 100,100,900,700 | "));
        assert_eq!(parse(&text), list);
    }

    #[test]
    fn parse_skips_bad_lines_and_merges_repeated_names() {
        let text = "\
# comment
window = normal | 0,0,10,10 | m@0,0,10,10 | orphan.exe | before any section
[Work]
window = normal | 0,0,10,10 | m@0,0,10,10 | a.exe | A
window = sideways | 0,0,10,10 | m@0,0,10,10 | a.exe | bad state
window = normal | 0,0,10 | m@0,0,10,10 | a.exe | bad rect
window = normal | 10,10,0,0 | m@0,0,10,10 | a.exe | empty rect
window = normal | 0,0,10,10 | m | a.exe | no monitor rect
window = normal | 0,0,10,10 | m@0,0,10,10 |  | no app
other = ignored
[]
window = normal | 0,0,10,10 | m@0,0,10,10 | lost.exe | nameless section
[work]
WINDOW = minimized | 0,0,10,10 | m@0,0,10,10 | b.exe
";
        let list = parse(text);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "Work");
        let apps: Vec<&str> = list[0].windows.iter().map(|w| w.app.as_str()).collect();
        assert_eq!(apps, ["a.exe", "b.exe"]);
        assert_eq!(list[0].windows[1].title, "");
        assert_eq!(list[0].windows[1].show, Show::Minimized);
    }

    #[test]
    fn titles_with_newlines_stay_on_one_line() {
        let ws = Workspace {
            name: "x".into(),
            windows: vec![window("a.exe", "two\nlines")],
        };
        assert_eq!(parse(&serialize(&[ws]))[0].windows[0].title, "two lines");
    }

    #[test]
    fn names_are_cleaned() {
        assert_eq!(clean_name("  [My]\tday  "), "Myday");
        assert_eq!(clean_name(&"x".repeat(100)).len(), MAX_NAME);
        assert!(same_name("Évening", "éVENING"));
    }

    #[test]
    fn app_names_are_short() {
        assert_eq!(app_name(r"C:\Program Files\VS Code\Code.exe"), "Code");
        assert_eq!(
            app_name(r"shell:AppsFolder\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"),
            "WindowsCalculator"
        );
        assert_eq!(list_names(&["a".into(), "A".into(), "b".into()]), "a, b");
        assert_eq!(
            list_names(&["a".into(), "b".into(), "c".into(), "d".into()]),
            "a, b and 2 more"
        );
    }

    #[test]
    fn best_titles_win_and_windows_are_used_once() {
        let saved = [
            ("C:\\code.exe", "lib.rs - rusttoys - Visual Studio Code"),
            ("C:\\code.exe", "main.rs - other - Visual Studio Code"),
            ("C:\\notepad.exe", "notes.txt - Notepad"),
            ("C:\\code.exe", "third window"),
        ];
        let open = [
            ("c:\\CODE.exe", "main.rs - other - Visual Studio Code"),
            ("C:\\paint.exe", "notes.txt - Notepad"),
            ("C:\\code.exe", "lib.rs - rusttoys - Visual Studio Code"),
        ];
        assert_eq!(assign(&saved, &open), [Some(2), Some(0), None, None]);
    }

    #[test]
    fn any_window_of_the_app_beats_none() {
        let saved = [("a.exe", "Report 2024"), ("a.exe", "Budget")];
        let open = [("a.exe", "Something else"), ("a.exe", "Budget - draft")];
        assert_eq!(assign(&saved, &open), [Some(0), Some(1)]);
        assert!(title_score("x", "y") > 0);
        assert!(title_score("Budget", "Budget") > title_score("Budget", "Budget - draft"));
    }

    #[test]
    fn unchanged_monitor_keeps_exact_position() {
        let w = window("a.exe", "");
        let mons = [monitor(r"\\.\DISPLAY7", rect(0, 0, 1920, 1080), true)];
        assert_eq!(target_rect(&w, &mons), w.rect);
    }

    #[test]
    fn moved_monitor_keeps_relative_position() {
        let w = SavedWindow {
            monitor: r"\\.\DISPLAY2".into(),
            monitor_rect: rect(1920, 0, 3840, 1080),
            rect: rect(2020, 100, 2820, 700),
            ..window("a.exe", "")
        };
        let mons = [
            monitor(r"\\.\DISPLAY1", rect(0, 0, 1920, 1080), true),
            monitor(r"\\.\DISPLAY2", rect(-1920, 0, 0, 1080), false),
        ];
        assert_eq!(target_rect(&w, &mons), rect(-1820, 100, -1020, 700));
    }

    #[test]
    fn missing_monitor_falls_back_to_primary_work_area() {
        let w = SavedWindow {
            monitor: r"\\.\DISPLAY3".into(),
            monitor_rect: rect(1920, 0, 4480, 1440),
            rect: rect(2000, 300, 4400, 1400),
            ..window("a.exe", "")
        };
        let mons = [
            monitor(r"\\.\DISPLAY2", rect(-1280, 0, 0, 1024), false),
            monitor(r"\\.\DISPLAY1", rect(0, 0, 1920, 1080), true),
        ];
        // 2400x1100 does not fit 1920x1032: shrunk to the work area and moved inside it.
        assert_eq!(target_rect(&w, &mons), rect(0, 0, 1920, 1032));
    }

    #[test]
    fn fit_moves_inside_and_shrinks() {
        let area = rect(0, 0, 1000, 800);
        assert_eq!(fit(rect(900, 700, 1100, 900), area), rect(800, 600, 1000, 800));
        assert_eq!(fit(rect(-50, 10, 150, 110), area), rect(0, 10, 200, 110));
        assert_eq!(fit(rect(10, 10, 2000, 900), area), rect(0, 0, 1000, 800));
        assert_eq!(fit(rect(10, 10, 20, 20), area), rect(10, 10, 20, 20));
    }

    #[test]
    fn summary_lists_apps_once() {
        let ws = Workspace {
            name: "x".into(),
            windows: vec![
                window(r"C:\a\Code.exe", ""),
                window(r"C:\a\code.exe", ""),
                window(r"C:\b\chrome.exe", ""),
            ],
        };
        assert_eq!(summary(&ws), "3 windows  ·  Code, chrome");
    }
}
