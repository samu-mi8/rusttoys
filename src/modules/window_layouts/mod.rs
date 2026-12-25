//! Window Layouts: each monitor has a layout of zones (two columns, a grid, a wide centre
//! column...). Drag a window with `Shift` held and the zones appear over the monitor
//! under the cursor; drop it and it fills the zone under the cursor. `Ctrl+Shift` spans
//! from the zone where `Ctrl` was pressed to the current one. `Win+Ctrl+Alt+Left/Right`
//! move the active window to the previous or next zone, on to the next monitor past the
//! last zone. A snapped window dragged out of its zone gets back the size it had before.
//!
//! While enabled the module holds one WinEvent hook for the start and end of window
//! moves (no polling). Only during a drag does it follow the dragged window
//! (`EVENT_OBJECT_LOCATIONCHANGE`, scoped to that window's thread), re-read `Shift` and
//! `Ctrl` on a short timer, and show the overlay; all of them go when the drag ends.
//! The sizes of snapped windows are kept in a small map, with a WinEvent hook for
//! window destruction only while the map has entries.
//! The module hotkey opens a chooser of layouts for the monitor under the cursor; the
//! choice is stored per monitor in `config.ini`.

mod chooser;
mod overlay;
mod zones;

use std::collections::HashMap;
use std::sync::atomic::{AtomicPtr, Ordering};

use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayDevicesW, EnumDisplayMonitors, GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow,
    DISPLAY_DEVICEW, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_WIN,
    VIRTUAL_KEY, VK_CONTROL, VK_LEFT, VK_RIGHT, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClassNameW, GetCursorPos, GetForegroundWindow,
    GetWindowLongPtrW, GetWindowPlacement, GetWindowRect, GetWindowThreadProcessId, IsIconic,
    IsWindowArranged, IsZoomed, KillTimer, RegisterClassExW, SetTimer, SetWindowPos, ShowWindow,
    CHILDID_SELF, EDD_GET_DEVICE_INTERFACE_NAME, EVENT_OBJECT_DESTROY, EVENT_OBJECT_LOCATIONCHANGE,
    EVENT_SYSTEM_MOVESIZEEND, EVENT_SYSTEM_MOVESIZESTART, GWL_STYLE, HWND_MESSAGE, OBJID_WINDOW,
    SWP_NOACTIVATE, SWP_NOOWNERZORDER, SWP_NOZORDER, SW_RESTORE, WINDOWPLACEMENT, WINDOW_EX_STYLE,
    WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_HOTKEY, WNDCLASSEXW, WS_CHILD, WS_POPUP,
    WS_THICKFRAME,
};

use super::Module;
use crate::config::Config;
use crate::util::scale;
use overlay::Overlay;
use zones::{Grid, Template};

const KEYS_CLASS: PCWSTR = w!("RustToysWindowLayoutsKeys");
const HOTKEY_PREV: i32 = 1;
const HOTKEY_NEXT: i32 = 2;
/// How often a drag re-reads `Shift` and `Ctrl` while the mouse is still, in ms.
const KEY_POLL_MS: u32 = 50;
/// Zone spacing, at 96 DPI.
const DEFAULT_SPACING: usize = 8;
/// The top resize border lies inside the visible frame; a drag starting this close to
/// the top edge (at 96 DPI) is a resize, not a move.
const TOP_RESIZE_BAND: i32 = 6;

/// A monitor, as the module needs it.
pub struct Monitor {
    handle: HMONITOR,
    work: RECT,
    dpi: u32,
    /// Stable name used in `config.ini` (see [`zones::monitor_key`]).
    key: String,
    /// "Display 1", for the chooser.
    name: String,
}

fn from_wide(s: &[u16]) -> String {
    let n = s.iter().position(|&c| c == 0).unwrap_or(s.len());
    String::from_utf16_lossy(&s[..n])
}

fn monitor(handle: HMONITOR) -> Option<Monitor> {
    unsafe {
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        GetMonitorInfoW(handle, &mut info as *mut _ as *mut MONITORINFO)
            .ok()
            .ok()?;
        let device = from_wide(&info.szDevice);
        let mut dd = DISPLAY_DEVICEW {
            cb: size_of::<DISPLAY_DEVICEW>() as u32,
            ..Default::default()
        };
        let interface = if EnumDisplayDevicesW(
            PCWSTR(info.szDevice.as_ptr()),
            0,
            &mut dd,
            EDD_GET_DEVICE_INTERFACE_NAME,
        )
        .as_bool()
        {
            from_wide(&dd.DeviceID)
        } else {
            String::new()
        };
        let (mut dx, mut dy) = (96, 96);
        let _ = GetDpiForMonitor(handle, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        let number: String = device.chars().filter(char::is_ascii_digit).collect();
        Some(Monitor {
            handle,
            work: info.monitorInfo.rcWork,
            dpi: dx.max(96),
            key: zones::monitor_key(&interface, &device),
            name: if number.is_empty() {
                "this display".into()
            } else {
                format!("Display {number}")
            },
        })
    }
}

struct Options {
    /// At 96 DPI.
    spacing: i32,
    default: Template,
    custom: Option<Grid>,
    /// The template chosen for each monitor key.
    layouts: HashMap<String, Template>,
    move_hotkeys: bool,
}

impl Options {
    fn usable(&self, t: Template) -> bool {
        t != Template::Custom || self.custom.is_some()
    }

    fn template_for(&self, key: &str) -> Template {
        self.layouts
            .get(key)
            .copied()
            .filter(|&t| self.usable(t))
            .or(Some(self.default).filter(|&t| self.usable(t)))
            .unwrap_or(Template::PriorityGrid)
    }

    fn zones_for(&self, m: &Monitor) -> Vec<RECT> {
        let template = self.template_for(&m.key);
        match template.grid(self.custom.as_ref()) {
            Some(grid) => zones::zones(&grid, m.work, scale(self.spacing, m.dpi)),
            None => Vec::new(),
        }
    }
}

/// A window being dragged.
struct Drag {
    window: HWND,
    /// Following the window while it moves.
    hook: HWINEVENTHOOK,
    timer: usize,
    overlay: Option<Box<Overlay>>,
    /// The monitor under the cursor and its zones.
    monitor: Option<(Monitor, Vec<RECT>)>,
    /// Where `Ctrl+Shift` spanning started.
    span_from: Option<usize>,
    /// What a drop now would fill.
    target: Option<RECT>,
    /// The window sat in the zone it was snapped to when the drag started.
    was_snapped: bool,
}

/// A window this module snapped.
struct Snapped {
    /// Its whole window size before the first snap, given back when it leaves the zone.
    size: (i32, i32),
    /// Its visible frame right after the last snap: while it still matches, the window
    /// is in its zone.
    frame: RECT,
}

struct State {
    options: Options,
    hook: Option<HWINEVENTHOOK>,
    drag: Option<Drag>,
    /// Receives `Win+Ctrl+Alt+Left/Right` (only when they could be registered).
    keys: Option<HWND>,
    /// Snapped windows by handle.
    snapped: HashMap<isize, Snapped>,
    /// Tells when a window is destroyed, so `snapped` forgets it; only while it has entries.
    destroy_hook: Option<HWINEVENTHOOK>,
}

/// Callbacks have no user data, so they find the state through this pointer (set while
/// the module is enabled; all access happens on the UI thread).
static STATE: AtomicPtr<State> = AtomicPtr::new(std::ptr::null_mut());

#[derive(Default)]
pub struct WindowLayouts {
    state: Option<Box<State>>,
}

impl Module for WindowLayouts {
    fn id(&self) -> &'static str {
        "window_layouts"
    }
    fn name(&self) -> &'static str {
        "Window Layouts"
    }
    fn description(&self) -> &'static str {
        "Drag a window with Shift held to snap it into a zone; the hotkey picks each monitor's layout"
    }
    fn glyph(&self) -> char {
        '\u{F0E2}' // GridView
    }
    /// `Win+Ctrl+Alt+Z` ("zones"): letters exist on every keyboard layout (the backquote
    /// key of the old `Win+Shift+Backquote` does not, on the Italian one), it sits with the
    /// `Win+Ctrl+Alt+Left/Right` zone moves, and Windows uses no `Win+Ctrl+Alt+letter`.
    /// `L` is avoided: any combination with `Win+L` locks the PC.
    fn default_hotkey(&self) -> Option<&'static str> {
        Some("Win+Ctrl+Alt+Z")
    }
    fn default_options(&self, cfg: &mut Config) {
        cfg.set_default("window_layouts.default_layout", Template::PriorityGrid.id());
        cfg.set_default("window_layouts.spacing", DEFAULT_SPACING);
        cfg.set_default("window_layouts.custom", "cols 30 40 30");
        cfg.set_default("window_layouts.move_hotkeys", true);
    }
    fn options(&self) -> &'static [crate::modules::OptionSpec] {
        use crate::modules::OptionSpec as O;
        const OPTIONS: &[O] = &[
            O::choice(
                "default_layout",
                "Default layout",
                "For monitors without a layout picked in the chooser",
                &[
                    ("two_columns", "2 columns"),
                    ("three_columns", "3 columns"),
                    ("two_rows", "2 rows"),
                    ("grid", "2 × 2 grid"),
                    ("priority_grid", "Priority grid"),
                    ("custom", "Custom"),
                ],
            ),
            O::int(
                "spacing",
                "Spacing",
                "Gap around and between zones, in pixels at 100%",
                0,
                100,
                2,
            ),
            O::text(
                "custom",
                "Custom layout",
                "Relative sizes: cols 30 40 30, rows 60 40, or both",
            ),
            O::bool(
                "move_hotkeys",
                "Move with the keyboard",
                "Win+Ctrl+Alt+Left/Right move the active window between zones",
            ),
        ];
        OPTIONS
    }
    fn enable(&mut self, cfg: &Config) {
        let custom_text = cfg.str("window_layouts.custom", "");
        let custom = match custom_text.trim() {
            "" => None,
            text => match zones::parse_custom(text) {
                Ok(grid) => Some(grid),
                Err(e) => {
                    crate::notify(
                        "Window Layouts",
                        &format!("The custom layout \"{text}\" cannot be read: {e}."),
                    );
                    None
                }
            },
        };
        let layouts = cfg
            .section("window_layouts")
            .into_iter()
            .filter_map(|(k, v)| Some((k.strip_prefix("layout_")?.to_string(), Template::from_id(&v)?)))
            .collect();
        let options = Options {
            spacing: cfg.usize("window_layouts.spacing", DEFAULT_SPACING).min(100) as i32,
            default: Template::from_id(&cfg.str("window_layouts.default_layout", ""))
                .unwrap_or(Template::PriorityGrid),
            custom,
            layouts,
            move_hotkeys: cfg.bool("window_layouts.move_hotkeys", true),
        };
        overlay::register_class();
        chooser::register_class();
        let mut state = Box::new(State {
            options,
            hook: None,
            drag: None,
            keys: None,
            snapped: HashMap::new(),
            destroy_hook: None,
        });
        unsafe {
            let hook = SetWinEventHook(
                EVENT_SYSTEM_MOVESIZESTART,
                EVENT_SYSTEM_MOVESIZEEND,
                None,
                Some(on_win_event),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            );
            state.hook = (!hook.is_invalid()).then_some(hook);
        }
        if state.options.move_hotkeys {
            state.keys = register_move_hotkeys();
        }
        STATE.store(&mut *state, Ordering::Relaxed);
        self.state = Some(state);
    }
    fn disable(&mut self) {
        chooser::close();
        if let Some(state) = &mut self.state {
            end_drag(state);
            state.snapped.clear();
            for hook in [state.hook.take(), state.destroy_hook.take()]
                .into_iter()
                .flatten()
            {
                unsafe {
                    let _ = UnhookWinEvent(hook);
                }
            }
            if let Some(keys) = state.keys.take() {
                unsafe {
                    let _ = UnregisterHotKey(Some(keys), HOTKEY_PREV);
                    let _ = UnregisterHotKey(Some(keys), HOTKEY_NEXT);
                    let _ = DestroyWindow(keys);
                }
            }
        }
        STATE.store(std::ptr::null_mut(), Ordering::Relaxed);
        self.state = None;
    }
    /// Opens the layout chooser for the monitor under the cursor; again closes it.
    fn activate(&mut self) {
        if chooser::is_open() {
            chooser::close();
            return;
        }
        let Some(state) = &self.state else { return };
        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
        }
        let Some(m) = monitor(unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) }) else {
            return;
        };
        let o = &state.options;
        let choices = Template::ALL
            .into_iter()
            .filter_map(|t| Some((t, t.grid(o.custom.as_ref())?)))
            .collect();
        let current = o.template_for(&m.key);
        chooser::open(m, choices, current);
    }
    fn in_tray(&self) -> bool {
        true
    }
}

/// The chooser picked `template` for the monitor `key`.
fn pick(key: &str, template: Template) {
    if let Some(state) = unsafe { STATE.load(Ordering::Relaxed).as_mut() } {
        state.options.layouts.insert(key.to_string(), template);
        crate::set_option(&format!("window_layouts.layout_{key}"), template.id());
    }
}

fn key_down(vk: VIRTUAL_KEY) -> bool {
    unsafe { GetAsyncKeyState(vk.0 as i32) as u16 & 0x8000 != 0 }
}

/// The visible frame of a window (without the invisible resize borders), on screen.
fn frame_of(hwnd: HWND) -> Option<RECT> {
    let mut r = RECT::default();
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut r as *mut _ as *mut _,
            size_of::<RECT>() as u32,
        )
        .ok()?;
    }
    (r.right > r.left && r.bottom > r.top).then_some(r)
}

fn window_rect(hwnd: HWND) -> Option<RECT> {
    let mut r = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut r).ok()? };
    Some(r)
}

/// Resizable top-level windows of other programs, but not the desktop or the taskbar.
fn snappable(hwnd: HWND) -> bool {
    if hwnd.is_invalid() {
        return false;
    }
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
        if style & WS_CHILD.0 != 0 || style & WS_THICKFRAME.0 == 0 {
            return false;
        }
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == GetCurrentProcessId() {
            return false;
        }
        let mut buf = [0u16; 64];
        let n = GetClassNameW(hwnd, &mut buf) as usize;
        let class = String::from_utf16_lossy(&buf[..n]);
        !["Progman", "WorkerW", "Shell_TrayWnd", "Shell_SecondaryTrayWnd"].contains(&class.as_str())
    }
}

/// Moves and sizes `hwnd` so that its visible frame fills `target`.
fn snap(hwnd: HWND, target: RECT) {
    unsafe {
        if IsZoomed(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        // The invisible borders depend on the window's DPI, which changes when it lands
        // on another monitor: measure again after the first move.
        for _ in 0..2 {
            let (Some(window), Some(frame)) = (window_rect(hwnd), frame_of(hwnd)) else {
                return;
            };
            let r = zones::compensate(target, window, frame);
            if r == window {
                return;
            }
            let _ = SetWindowPos(
                hwnd,
                None,
                r.left,
                r.top,
                r.right - r.left,
                r.bottom - r.top,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Remembering the size of snapped windows

/// How far (in pixels) a frame may be from where it was snapped and still count as in
/// its zone.
const SNAP_TOLERANCE: i32 = 2;

/// The whole window size, or for a maximized or minimized window its restored size.
fn normal_size(hwnd: HWND) -> Option<(i32, i32)> {
    let r = unsafe {
        if IsZoomed(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            let mut wp = WINDOWPLACEMENT {
                length: size_of::<WINDOWPLACEMENT>() as u32,
                ..Default::default()
            };
            GetWindowPlacement(hwnd, &mut wp).ok()?;
            wp.rcNormalPosition
        } else {
            window_rect(hwnd)?
        }
    };
    (r.right > r.left && r.bottom > r.top).then_some((r.right - r.left, r.bottom - r.top))
}

/// Whether `hwnd` still has the size this module last snapped it to. Only the size is
/// compared: the window may already be moving when the start of a drag is reported.
fn is_snapped(state: &State, hwnd: HWND) -> bool {
    let Some(s) = state.snapped.get(&(hwnd.0 as isize)) else {
        return false;
    };
    unsafe {
        if IsZoomed(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return false;
        }
    }
    frame_of(hwnd).is_some_and(|f| {
        let dw = (f.right - f.left) - (s.frame.right - s.frame.left);
        let dh = (f.bottom - f.top) - (s.frame.bottom - s.frame.top);
        dw.abs() <= SNAP_TOLERANCE && dh.abs() <= SNAP_TOLERANCE
    })
}

fn forget(state: &mut State, hwnd: HWND) {
    state.snapped.remove(&(hwnd.0 as isize));
    if state.snapped.is_empty() {
        if let Some(hook) = state.destroy_hook.take() {
            unsafe {
                let _ = UnhookWinEvent(hook);
            }
        }
    }
}

/// Snaps `hwnd` into `target`, remembering the size it had before. A window moving from
/// its zone to another (`in_zone`) keeps the size from before its first snap.
fn snap_remembering(state: &mut State, hwnd: HWND, target: RECT, in_zone: bool) {
    let key = hwnd.0 as isize;
    let before = if in_zone {
        state.snapped.get(&key).map(|s| s.size)
    } else {
        None
    }
    .or_else(|| normal_size(hwnd));
    snap(hwnd, target);
    match (before, frame_of(hwnd)) {
        (Some(size), Some(frame)) => {
            state.snapped.insert(key, Snapped { size, frame });
            if state.destroy_hook.is_none() {
                let hook = unsafe {
                    SetWinEventHook(
                        EVENT_OBJECT_DESTROY,
                        EVENT_OBJECT_DESTROY,
                        None,
                        Some(on_win_event),
                        0,
                        0,
                        WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                    )
                };
                state.destroy_hook = (!hook.is_invalid()).then_some(hook);
            }
        }
        _ => forget(state, hwnd),
    }
}

/// A snapped window was dropped outside any zone: it gets back its size from before the
/// snap, with the title bar still under the cursor. Nothing happens if it did not
/// actually move (a click on the title bar), or if it was maximized or arranged by
/// Windows Snap meanwhile.
fn restore_size(state: &mut State, hwnd: HWND) {
    let Some(s) = state.snapped.get(&(hwnd.0 as isize)) else {
        return;
    };
    let size = s.size;
    let (Some(window), Some(frame)) = (window_rect(hwnd), frame_of(hwnd)) else {
        forget(state, hwnd);
        return;
    };
    if zones::near(&frame, &s.frame, SNAP_TOLERANCE) {
        return; // still in its zone
    }
    forget(state, hwnd);
    unsafe {
        if IsZoomed(hwnd).as_bool() || IsIconic(hwnd).as_bool() || IsWindowArranged(hwnd).as_bool() {
            return;
        }
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let r = zones::restored_rect(window, size, pt.x);
        let _ = SetWindowPos(
            hwnd,
            None,
            r.left,
            r.top,
            r.right - r.left,
            r.bottom - r.top,
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        );
    }
}

// ---------------------------------------------------------------------------
// Dragging

unsafe extern "system" fn on_win_event(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if id_object != OBJID_WINDOW.0 {
        return;
    }
    let Some(state) = STATE.load(Ordering::Relaxed).as_mut() else {
        return;
    };
    match event {
        EVENT_OBJECT_DESTROY => {
            if id_child == CHILDID_SELF as i32 && state.snapped.contains_key(&(hwnd.0 as isize)) {
                forget(state, hwnd);
            }
        }
        EVENT_SYSTEM_MOVESIZESTART => start_drag(state, hwnd),
        EVENT_SYSTEM_MOVESIZEEND => {
            if state.drag.as_ref().is_some_and(|d| d.window == hwnd) {
                update_drag(state);
                let (target, was_snapped) = state
                    .drag
                    .as_ref()
                    .map(|d| (d.target, d.was_snapped))
                    .unwrap_or_default();
                // Everything is released before moving the window, so events that
                // arrive while it moves find no drag.
                end_drag(state);
                match target {
                    Some(target) => snap_remembering(state, hwnd, target, was_snapped),
                    None if was_snapped => restore_size(state, hwnd),
                    None => {}
                }
            }
        }
        EVENT_OBJECT_LOCATIONCHANGE => {
            if state.drag.as_ref().is_some_and(|d| d.window == hwnd) {
                update_drag(state);
            }
        }
        _ => {}
    }
}

unsafe extern "system" fn on_timer(_hwnd: HWND, _msg: u32, _id: usize, _time: u32) {
    if let Some(state) = STATE.load(Ordering::Relaxed).as_mut() {
        update_drag(state);
    }
}

fn start_drag(state: &mut State, hwnd: HWND) {
    end_drag(state);
    if !snappable(hwnd) {
        return;
    }
    unsafe {
        // A drag that starts outside the visible frame, or on its top edge, is a resize.
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let resizing = match frame_of(hwnd) {
            Some(f) if !IsZoomed(hwnd).as_bool() => {
                let band = scale(TOP_RESIZE_BAND, monitor_dpi(hwnd));
                pt.x < f.left || pt.x >= f.right || pt.y < f.top + band || pt.y >= f.bottom
            }
            _ => false,
        };
        if resizing {
            return;
        }
        let was_snapped = is_snapped(state, hwnd);
        if !was_snapped {
            forget(state, hwnd); // moved or resized some other way since
        }
        let mut pid = 0;
        let thread = GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let hook = SetWinEventHook(
            EVENT_OBJECT_LOCATIONCHANGE,
            EVENT_OBJECT_LOCATIONCHANGE,
            None,
            Some(on_win_event),
            pid,
            thread,
            WINEVENT_OUTOFCONTEXT,
        );
        let timer = SetTimer(None, 0, KEY_POLL_MS, Some(on_timer));
        state.drag = Some(Drag {
            window: hwnd,
            hook,
            timer,
            overlay: None,
            monitor: None,
            span_from: None,
            target: None,
            was_snapped,
        });
    }
    update_drag(state);
}

fn monitor_dpi(hwnd: HWND) -> u32 {
    unsafe {
        let (mut dx, mut dy) = (96, 96);
        let _ = GetDpiForMonitor(
            MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST),
            MDT_EFFECTIVE_DPI,
            &mut dx,
            &mut dy,
        );
        dx.max(96)
    }
}

fn end_drag(state: &mut State) {
    let Some(drag) = state.drag.take() else { return };
    unsafe {
        if !drag.hook.is_invalid() {
            let _ = UnhookWinEvent(drag.hook);
        }
        if drag.timer != 0 {
            let _ = KillTimer(None, drag.timer);
        }
    }
    // Dropping the overlay destroys its window.
}

/// Reads the keys and the cursor, and shows what a drop would do.
fn update_drag(state: &mut State) {
    let options = &state.options;
    let Some(drag) = state.drag.as_mut() else { return };
    if !key_down(VK_SHIFT) {
        drag.target = None;
        drag.span_from = None;
        if let Some(o) = &mut drag.overlay {
            o.hide();
        }
        return;
    }
    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    let handle = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) };
    if drag.monitor.as_ref().is_none_or(|(m, _)| m.handle != handle) {
        drag.monitor = monitor(handle).map(|m| {
            let z = options.zones_for(&m);
            (m, z)
        });
        drag.span_from = None;
    }
    let Some((m, rects)) = &drag.monitor else { return };
    let Some(zone) = zones::zone_at(rects, pt.x, pt.y) else {
        return;
    };
    let (target, lit) = if key_down(VK_CONTROL) {
        let from = *drag.span_from.get_or_insert(zone);
        match zones::span(rects, from, zone) {
            Some(s) => s,
            None => return,
        }
    } else {
        drag.span_from = None;
        (rects[zone], vec![zone])
    };
    drag.target = Some(target);
    if drag.overlay.is_none() {
        drag.overlay = Overlay::new();
    }
    if let Some(o) = &mut drag.overlay {
        o.show(m.work, m.dpi, rects, &lit);
    }
}

// ---------------------------------------------------------------------------
// Moving with the keyboard

/// A message-only window owning `Win+Ctrl+Alt+Left/Right`, or `None` if another
/// program holds them.
fn register_move_hotkeys() -> Option<HWND> {
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(keys_proc),
            hInstance: hinst.into(),
            lpszClassName: KEYS_CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            KEYS_CLASS,
            w!(""),
            WS_POPUP,
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(hinst.into()),
            None,
        )
        .ok()?;
        let mods = MOD_WIN | MOD_CONTROL | MOD_ALT | MOD_NOREPEAT;
        let prev = RegisterHotKey(Some(hwnd), HOTKEY_PREV, mods, VK_LEFT.0 as u32).is_ok();
        let next = RegisterHotKey(Some(hwnd), HOTKEY_NEXT, mods, VK_RIGHT.0 as u32).is_ok();
        if prev && next {
            return Some(hwnd);
        }
        let _ = UnregisterHotKey(Some(hwnd), HOTKEY_PREV);
        let _ = UnregisterHotKey(Some(hwnd), HOTKEY_NEXT);
        let _ = DestroyWindow(hwnd);
        crate::notify(
            "Window Layouts",
            "Win+Ctrl+Alt+Left/Right are taken by another program: moving windows between zones \
             with the keyboard is off.",
        );
        None
    }
}

/// Every monitor, left to right (then top to bottom).
fn monitors() -> Vec<Monitor> {
    unsafe extern "system" fn add(handle: HMONITOR, _dc: HDC, _rect: *mut RECT, data: LPARAM) -> BOOL {
        (*(data.0 as *mut Vec<HMONITOR>)).push(handle);
        true.into()
    }
    let mut handles: Vec<HMONITOR> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(add), LPARAM(&mut handles as *mut _ as isize));
    }
    let mut list: Vec<Monitor> = handles.into_iter().filter_map(monitor).collect();
    list.sort_by_key(|m| (m.work.left, m.work.top));
    list
}

/// Moves the active window to the next (or previous) zone of its monitor; past the last
/// (first) zone, to the first (last) zone of the next (previous) monitor.
fn move_active(forward: bool) {
    let Some(state) = (unsafe { STATE.load(Ordering::Relaxed).as_mut() }) else {
        return;
    };
    let hwnd = unsafe { GetForegroundWindow() };
    if !snappable(hwnd) {
        return;
    }
    let here = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let all = monitors();
    let Some(index) = all.iter().position(|m| m.handle == here) else {
        return;
    };
    let rects: Vec<Vec<RECT>> = all.iter().map(|m| state.options.zones_for(m)).collect();
    let current = if unsafe { IsZoomed(hwnd).as_bool() } {
        None
    } else {
        frame_of(hwnd).and_then(|f| zones::current_zone(&rects[index], f))
    };
    let counts: Vec<usize> = rects.iter().map(Vec::len).collect();
    if let Some((m, z)) = zones::walk(&counts, index, current, forward) {
        let in_zone = current.is_some() && is_snapped(state, hwnd);
        snap_remembering(state, hwnd, rects[m][z], in_zone);
    }
}

unsafe extern "system" fn keys_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_HOTKEY {
        match wp.0 as i32 {
            HOTKEY_PREV => move_active(false),
            HOTKEY_NEXT => move_active(true),
            _ => {}
        }
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(default: Template, custom: Option<Grid>) -> Options {
        Options {
            spacing: 0,
            default,
            custom,
            layouts: HashMap::new(),
            move_hotkeys: false,
        }
    }

    #[test]
    fn picks_the_monitor_layout_or_a_usable_default() {
        let mut o = options(Template::Grid, None);
        assert_eq!(o.template_for("a"), Template::Grid);
        o.layouts.insert("a".into(), Template::TwoRows);
        assert_eq!(o.template_for("a"), Template::TwoRows);
        // Custom without a custom layout falls back.
        o.layouts.insert("a".into(), Template::Custom);
        assert_eq!(o.template_for("a"), Template::Grid);
        let o = options(Template::Custom, None);
        assert_eq!(o.template_for("b"), Template::PriorityGrid);
        let o = options(Template::Custom, Some(Grid::new(&[1, 1, 1, 1], &[1])));
        assert_eq!(o.template_for("b"), Template::Custom);
    }

    #[test]
    fn zones_scale_spacing_with_the_monitor_dpi() {
        let mut o = options(Template::TwoColumns, None);
        o.spacing = 8;
        let m = Monitor {
            handle: HMONITOR::default(),
            work: RECT {
                left: 0,
                top: 0,
                right: 2000,
                bottom: 1000,
            },
            dpi: 192,
            key: "x".into(),
            name: "Display 1".into(),
        };
        let z = o.zones_for(&m);
        assert_eq!(z.len(), 2);
        assert_eq!(z[0].left, 16);
        assert_eq!(z[1].left - z[0].right, 16);
    }
}
