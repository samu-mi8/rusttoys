//! Always On Top: the hotkey pins the foreground window above all others and marks it
//! with a coloured border; pressing it again unpins.
//!
//! The border is a click-through layered window that follows its target through a
//! WinEvent hook. The hook exists only while at least one window is pinned, so the
//! module costs nothing when unused.

use std::sync::atomic::{AtomicPtr, Ordering};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreatePen, CreateSolidBrush, DeleteObject, EndPaint, FillRect, GetStockObject, RoundRect,
    SelectObject, NULL_BRUSH, PAINTSTRUCT, PS_INSIDEFRAME,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClassNameW, GetClientRect, GetForegroundWindow,
    GetWindowThreadProcessId, IsIconic, IsWindowVisible, RegisterClassExW, SetLayeredWindowAttributes,
    SetWindowPos, ShowWindow, EVENT_OBJECT_DESTROY, EVENT_OBJECT_LOCATIONCHANGE, HWND_NOTOPMOST,
    HWND_TOPMOST, LWA_COLORKEY, OBJID_WINDOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW,
    SW_HIDE, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_ERASEBKGND, WM_PAINT, WNDCLASSEXW,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use super::Module;
use crate::config::Config;
use crate::util::rgb;

const BORDER_CLASS: PCWSTR = w!("RustToysPinBorder");
/// Painted where the border is see-through (colour-keyed away).
const KEY: COLORREF = rgb(255, 0, 255);
const BORDER: COLORREF = rgb(0x60, 0xCD, 0xFF);
const THICKNESS: i32 = 3;
/// Windows 11 rounds top-level windows with an 8 px radius.
const RADIUS: i32 = 8;
const EVENT_OBJECT_SHOW: u32 = 0x8002;
const EVENT_OBJECT_HIDE: u32 = 0x8003;

struct Pin {
    target: HWND,
    border: HWND,
}

#[derive(Default)]
struct State {
    pins: Vec<Pin>,
    hook: Option<HWINEVENTHOOK>,
}

/// The WinEvent callback has no user data, so it finds the state through this pointer
/// (set while the module is enabled; all access happens on the UI thread).
static STATE: AtomicPtr<State> = AtomicPtr::new(std::ptr::null_mut());

#[derive(Default)]
pub struct AlwaysOnTop {
    state: Option<Box<State>>,
}

impl Module for AlwaysOnTop {
    fn id(&self) -> &'static str {
        "always_on_top"
    }
    fn name(&self) -> &'static str {
        "Always On Top"
    }
    fn description(&self) -> &'static str {
        "Tiene la finestra attiva sopra a tutte le altre, con un bordo colorato"
    }
    fn glyph(&self) -> char {
        '\u{E718}' // Pin
    }
    fn default_hotkey(&self) -> Option<&'static str> {
        Some("Win+Ctrl+T")
    }
    fn enable(&mut self, _cfg: &Config) {
        unsafe {
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(border_proc),
                hInstance: hinst.into(),
                lpszClassName: BORDER_CLASS,
                ..Default::default()
            };
            RegisterClassExW(&wc);
        }
        let mut state = Box::<State>::default();
        STATE.store(&mut *state, Ordering::Relaxed);
        self.state = Some(state);
    }
    fn disable(&mut self) {
        if let Some(state) = &mut self.state {
            for pin in state.pins.drain(..) {
                unpin(&pin);
            }
            update_hook(state);
        }
        STATE.store(std::ptr::null_mut(), Ordering::Relaxed);
        self.state = None;
    }
    fn activate(&mut self) {
        let Some(state) = &mut self.state else { return };
        let target = unsafe { GetForegroundWindow() };
        if !is_pinnable(target) {
            return;
        }
        if let Some(i) = state.pins.iter().position(|p| p.target == target) {
            let pin = state.pins.remove(i);
            unpin(&pin);
        } else {
            unsafe {
                let _ = SetWindowPos(
                    target,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
            let border = create_border();
            let pin = Pin { target, border };
            place_border(&pin);
            state.pins.push(pin);
        }
        update_hook(state);
    }
}

/// Skips the desktop, the taskbar and our own windows.
fn is_pinnable(hwnd: HWND) -> bool {
    if hwnd.is_invalid() {
        return false;
    }
    unsafe {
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

fn unpin(pin: &Pin) {
    unsafe {
        let _ = SetWindowPos(
            pin.target,
            Some(HWND_NOTOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
        let _ = DestroyWindow(pin.border);
    }
}

fn update_hook(state: &mut State) {
    unsafe {
        match (&state.hook, state.pins.is_empty()) {
            (None, false) => {
                let hook = SetWinEventHook(
                    EVENT_OBJECT_DESTROY,
                    EVENT_OBJECT_LOCATIONCHANGE,
                    None,
                    Some(on_win_event),
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                );
                state.hook = (!hook.is_invalid()).then_some(hook);
            }
            (Some(hook), true) => {
                let _ = UnhookWinEvent(*hook);
                state.hook = None;
            }
            _ => {}
        }
    }
}

unsafe extern "system" fn on_win_event(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if id_object != OBJID_WINDOW.0 {
        return;
    }
    let Some(state) = STATE.load(Ordering::Relaxed).as_mut() else {
        return;
    };
    let Some(i) = state.pins.iter().position(|p| p.target == hwnd) else {
        return;
    };
    match event {
        EVENT_OBJECT_DESTROY => {
            let pin = state.pins.remove(i);
            let _ = DestroyWindow(pin.border);
            update_hook(state);
        }
        EVENT_OBJECT_SHOW | EVENT_OBJECT_HIDE | EVENT_OBJECT_LOCATIONCHANGE => place_border(&state.pins[i]),
        _ => {}
    }
}

fn create_border() -> HWND {
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
            BORDER_CLASS,
            w!(""),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .unwrap_or_default();
        let _ = SetLayeredWindowAttributes(hwnd, KEY, 0, LWA_COLORKEY);
        hwnd
    }
}

/// Moves the border around the target's visible frame, or hides it.
fn place_border(pin: &Pin) {
    unsafe {
        if IsIconic(pin.target).as_bool() || !IsWindowVisible(pin.target).as_bool() {
            let _ = ShowWindow(pin.border, SW_HIDE);
            return;
        }
        let mut r = RECT::default();
        if DwmGetWindowAttribute(
            pin.target,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut r as *mut _ as *mut _,
            size_of::<RECT>() as u32,
        )
        .is_err()
        {
            return;
        }
        let t = thickness(pin.target);
        let _ = SetWindowPos(
            pin.border,
            Some(HWND_TOPMOST),
            r.left - t,
            r.top - t,
            r.right - r.left + 2 * t,
            r.bottom - r.top + 2 * t,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
    }
}

fn thickness(hwnd: HWND) -> i32 {
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
    crate::util::scale(THICKNESS, dpi)
}

unsafe extern "system" fn border_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            let key = CreateSolidBrush(KEY);
            FillRect(dc, &rc, key);
            let _ = DeleteObject(key.into());

            let t = thickness(hwnd);
            let pen = CreatePen(PS_INSIDEFRAME, t, BORDER);
            let old_pen = SelectObject(dc, pen.into());
            let old_brush = SelectObject(dc, GetStockObject(NULL_BRUSH));
            let d = 2 * (crate::util::scale(RADIUS, GetDpiForWindow(hwnd).max(96)) + t);
            let _ = RoundRect(dc, rc.left, rc.top, rc.right, rc.bottom, d, d);
            SelectObject(dc, old_pen);
            SelectObject(dc, old_brush);
            let _ = DeleteObject(pen.into());
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
