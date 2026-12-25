//! "Real window" crops: instead of a copy, the window itself is moved into a small
//! RustToys window (the host) that shows only the selected part, and stays fully usable.
//!
//! The approach is the one of PowerToys' Crop And Lock "Reparent" mode: the target becomes
//! a `WS_CHILD` of the host with `SetParent`, positioned at a negative offset so the host's
//! client area (which clips its children) shows exactly the selected part.
//!
//! Moving another program's window is intrusive, so getting it back matters more than
//! anything else here. Before the first change, the window's style, extended style,
//! placement and rectangle are recorded in [`HOSTS`]; every way out puts them back:
//!
//! - closing the host (`WM_CLOSE`), and its `WM_DESTROY` in any case: it arrives before
//!   the children are destroyed, so the window is out of the host before the host goes;
//! - the module switched off, and RustToys exiting normally (both call `disable`, which
//!   closes every host);
//! - a panic: a hook restores every window before the process aborts.
//!
//! If the target closes on its own, or moves itself out of the host, the host notices
//! within a second and closes without touching it. What cannot be covered: RustToys
//! killed from Task Manager while a window is inside a host (Windows destroys the host's
//! children with it).

use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Mutex, Once, TryLockError};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{BeginPaint, ClientToScreen, EndPaint, PAINTSTRUCT};
use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::UI::HiDpi::AdjustWindowRectExForDpi;
use windows::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, SetFocus, UnregisterHotKey};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetAncestor, GetClientRect, GetWindow, GetWindowLongPtrW,
    GetWindowPlacement, GetWindowRect, GetWindowThreadProcessId, IsHungAppWindow, IsWindow, KillTimer,
    LoadCursorW, RegisterClassExW, SetForegroundWindow, SetParent, SetTimer, SetWindowLongPtrW,
    SetWindowPlacement, SetWindowPos, ShowWindow, GA_PARENT, GWL_EXSTYLE, GWL_STYLE, GW_OWNER, HWND_MESSAGE,
    IDC_ARROW, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SW_SHOWMAXIMIZED,
    SW_SHOWNOACTIVATE, SW_SHOWNORMAL, WINDOWPLACEMENT, WINDOW_EX_STYLE, WINDOW_STYLE, WM_ACTIVATE, WM_CLOSE,
    WM_DESTROY, WM_DPICHANGED, WM_ERASEBKGND, WM_HOTKEY, WM_NCDESTROY, WM_PAINT, WM_TIMER, WNDCLASSEXW,
    WS_CAPTION, WS_CHILD, WS_CLIPCHILDREN, WS_EX_TOPMOST, WS_MINIMIZEBOX, WS_OVERLAPPED, WS_POPUP,
    WS_SYSMENU,
};

use super::{class_of, crop_title, croppable, dpi_at, is_own, toggle_selector, ALIVE_TIMER};
use crate::ui::{apply_window_theme, fill, theme};

/// Avoids every default of the other modules (and Windows' own `Win+Alt+letter` ones).
pub const DEFAULT_HOTKEY: &str = "Win+Alt+Shift+T";

const HOST_CLASS: PCWSTR = w!("RustToysCropHost");
const KEYS_CLASS: PCWSTR = w!("RustToysCropKeys");
const HOTKEY_ID: i32 = 1;

/// No resize border: the window inside does not follow the host's size.
const HOST_STYLE: WINDOW_STYLE =
    WINDOW_STYLE(WS_OVERLAPPED.0 | WS_CAPTION.0 | WS_SYSMENU.0 | WS_MINIMIZEBOX.0 | WS_CLIPCHILDREN.0);
const HOST_EX_STYLE: WINDOW_EX_STYLE = WS_EX_TOPMOST;

/// How a window was before it moved into a host.
#[derive(Clone, Copy)]
struct Saved {
    style: isize,
    ex_style: isize,
    placement: WINDOWPLACEMENT,
    rect: RECT,
}

struct Hosted {
    host: isize,
    target: isize,
    saved: Saved,
}

/// Every window currently inside a host. Entries are taken out *before* restoring (the
/// lock is never held across calls that send messages to another process).
static HOSTS: Mutex<Vec<Hosted>> = Mutex::new(Vec::new());
/// Message-only window owning the second hotkey, 0 when there is none.
static KEYS: AtomicIsize = AtomicIsize::new(0);
/// The registered second hotkey, to register again only when it changes.
static KEY_TEXT: Mutex<String> = Mutex::new(String::new());
static PANIC_HOOK: Once = Once::new();

pub fn register_classes() {
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        for (class, proc) in [
            (HOST_CLASS, host_proc as super::WndProc),
            (KEYS_CLASS, keys_proc as super::WndProc),
        ] {
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(proc),
                hInstance: hinst.into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: class,
                ..Default::default()
            };
            RegisterClassExW(&wc);
        }
    }
}

/// A panic aborts the process (release build): first, every window goes back.
pub fn install_panic_restore() {
    PANIC_HOOK.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let taken = match HOSTS.try_lock() {
                Ok(mut list) => std::mem::take(&mut *list),
                Err(TryLockError::Poisoned(p)) => std::mem::take(&mut *p.into_inner()),
                Err(TryLockError::WouldBlock) => Vec::new(),
            };
            for h in taken {
                restore(&h);
            }
            previous(info);
        }));
    });
}

// ---------------------------------------------------------------------------
// The second hotkey

/// Registers `text` as the hotkey for real-window crops (empty: none).
pub fn set_hotkey(text: &str) {
    let text = text.trim();
    let mut current = KEY_TEXT.lock().unwrap();
    // Unchanged (also when it could not be registered: no repeated notifications).
    if *current == text {
        return;
    }
    let keys = HWND(KEYS.load(Ordering::Relaxed) as *mut _);
    unsafe {
        if !keys.is_invalid() {
            let _ = UnregisterHotKey(Some(keys), HOTKEY_ID);
            let _ = DestroyWindow(keys);
            KEYS.store(0, Ordering::Relaxed);
        }
    }
    current.clear();
    if text.is_empty() {
        return;
    }
    *current = text.to_string();
    let Some(hk) = crate::hotkey::parse(text) else {
        crate::notify(
            "Crop And Lock",
            &format!("The real-window hotkey \"{text}\" cannot be read: pick another in the Settings."),
        );
        return;
    };
    unsafe {
        let Ok(hwnd) = CreateWindowExW(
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
            Some(GetModuleHandleW(None).unwrap_or_default().into()),
            None,
        ) else {
            return;
        };
        if RegisterHotKey(Some(hwnd), HOTKEY_ID, hk.mods, hk.vk).is_err() {
            let _ = DestroyWindow(hwnd);
            crate::notify(
                "Crop And Lock",
                &format!(
                    "{text} is taken by another program: real-window crops still work with Tab in \
                     the selector."
                ),
            );
            return;
        }
        KEYS.store(hwnd.0 as isize, Ordering::Relaxed);
    }
}

unsafe extern "system" fn keys_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_HOTKEY && wp.0 == HOTKEY_ID as usize {
        toggle_selector(true);
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

// ---------------------------------------------------------------------------
// Which windows can move

/// Why `target` cannot be moved into a host, or `None` if it can.
pub fn refusal(target: HWND) -> Option<&'static str> {
    if target.is_invalid() || is_own(target) {
        return Some("RustToys' own windows cannot be cropped.");
    }
    if !croppable(target) {
        return Some("Click the window to crop first, then press the hotkey.");
    }
    if ["ApplicationFrameWindow", "Windows.UI.Core.CoreWindow"].contains(&class_of(target).as_str()) {
        return Some(
            "Store (UWP) apps are drawn by a separate frame process and break when moved into \
             another window. Use the live copy (Tab in the selector) instead.",
        );
    }
    unsafe {
        let style = GetWindowLongPtrW(target, GWL_STYLE);
        let owned = GetWindow(target, GW_OWNER).is_ok_and(|o| !o.is_invalid());
        if owned || style & WS_CHILD.0 as isize != 0 {
            return Some(
                "This is a dialog or a tool window of another window: only main windows can be \
                 moved into a crop. Use the live copy instead.",
            );
        }
        if IsHungAppWindow(target).as_bool() {
            return Some("This window is not responding.");
        }
    }
    if !crate::util::is_elevated() && process_elevated(target) != Some(false) {
        return Some(
            "This window runs as administrator: Windows does not let a normal program move it \
             (UIPI). Start RustToys as administrator, or use the live copy.",
        );
    }
    None
}

/// Whether the process of `hwnd` runs elevated; `None` when it cannot be inspected
/// (protected and elevated processes usually cannot).
fn process_elevated(hwnd: HWND) -> Option<bool> {
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut token = HANDLE::default();
        let opened = OpenProcessToken(process, TOKEN_QUERY, &mut token).is_ok();
        let _ = CloseHandle(process);
        if !opened {
            return None;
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
        ok.then_some(elevation.TokenIsElevated != 0)
    }
}

// ---------------------------------------------------------------------------
// Geometry (pure, unit-tested). Everything is in physical pixels: RustToys is
// per-monitor DPI aware, so screen coordinates of every window, whatever its own DPI
// awareness, come in physical pixels.

/// Where the target goes inside the host's client area (child coordinates) so that the
/// crop's top-left corner lands on the host's client origin: the target's window origin
/// relative to the crop, on screen.
fn child_position(window: RECT, crop: RECT) -> POINT {
    POINT {
        x: window.left - crop.left,
        y: window.top - crop.top,
    }
}

/// The move still needed once the target is a child. Its frame may change when it stops
/// being a top-level window (the non-client area can be laid out again), so the client
/// origin is measured again: the crop corner, kept relative to the client area as
/// measured before (`client_before`), must sit on the host's client origin.
fn correction(client_before: POINT, crop_corner: POINT, client_now: POINT, host_origin: POINT) -> POINT {
    let (kx, ky) = (crop_corner.x - client_before.x, crop_corner.y - client_before.y);
    POINT {
        x: host_origin.x - (client_now.x + kx),
        y: host_origin.y - (client_now.y + ky),
    }
}

/// The host's outer rectangle for a client area of `size` at `pos`, with the frame of
/// the current DPI (`frame`: `AdjustWindowRectExForDpi` of an empty rectangle).
///
/// When the host moves to a monitor with another scale, its frame follows the new DPI
/// but the client area keeps its size in physical pixels: the window inside, no longer
/// top-level, is not rescaled by Windows and keeps drawing at its old size.
fn outer_for_client(pos: POINT, size: (i32, i32), frame: RECT) -> RECT {
    RECT {
        left: pos.x,
        top: pos.y,
        right: pos.x + size.0 + (frame.right - frame.left),
        bottom: pos.y + size.1 + (frame.bottom - frame.top),
    }
}

/// The style a window gets as a child (see `SetParent`: `WS_POPUP` off, `WS_CHILD` on,
/// before changing the parent).
fn child_style(style: isize) -> isize {
    (style & !(WS_POPUP.0 as isize)) | WS_CHILD.0 as isize
}

// ---------------------------------------------------------------------------
// Moving a window in and out

/// Moves `target` into a new host that shows `crop` (screen coordinates, physical
/// pixels), exactly where that part is now.
pub fn open(target: HWND, crop: RECT) {
    if let Some(why) = refusal(target) {
        crate::notify("Crop And Lock: real window", why);
        return;
    }
    unsafe {
        let mut placement = WINDOWPLACEMENT {
            length: size_of::<WINDOWPLACEMENT>() as u32,
            ..Default::default()
        };
        let mut rect = RECT::default();
        if GetWindowPlacement(target, &mut placement).is_err() || GetWindowRect(target, &mut rect).is_err() {
            return;
        }
        let saved = Saved {
            style: GetWindowLongPtrW(target, GWL_STYLE),
            ex_style: GetWindowLongPtrW(target, GWL_EXSTYLE),
            placement,
            rect,
        };
        let mut client_before = POINT::default();
        let _ = ClientToScreen(target, &mut client_before);

        let mut outer = crop;
        let _ = AdjustWindowRectExForDpi(&mut outer, HOST_STYLE, false, HOST_EX_STYLE, dpi_at(crop));
        let title = crop_title(target);
        let Ok(host) = CreateWindowExW(
            HOST_EX_STYLE,
            HOST_CLASS,
            PCWSTR(title.as_ptr()),
            HOST_STYLE,
            outer.left,
            outer.top,
            outer.right - outer.left,
            outer.bottom - outer.top,
            None,
            None,
            Some(GetModuleHandleW(None).unwrap_or_default().into()),
            None,
        ) else {
            return;
        };
        apply_window_theme(host);
        let _ = ShowWindow(host, SW_SHOWNOACTIVATE);

        // Recorded before the first change, so every way out can undo it.
        HOSTS.lock().unwrap().push(Hosted {
            host: host.0 as isize,
            target: target.0 as isize,
            saved,
        });
        SetWindowLongPtrW(target, GWL_STYLE, child_style(saved.style));
        if SetParent(target, Some(host)).is_err() {
            // Still a top-level window: only the style changed.
            take(host);
            SetWindowLongPtrW(target, GWL_STYLE, saved.style);
            let _ = DestroyWindow(host);
            crate::notify(
                "Crop And Lock: real window",
                "Windows did not let RustToys move this window. Use the live copy instead.",
            );
            return;
        }
        let pos = child_position(rect, crop);
        let flags = SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
        let _ = SetWindowPos(target, None, pos.x, pos.y, 0, 0, flags | SWP_FRAMECHANGED);
        let mut client_now = POINT::default();
        let mut host_origin = POINT::default();
        let _ = ClientToScreen(target, &mut client_now);
        let _ = ClientToScreen(host, &mut host_origin);
        let corner = POINT {
            x: crop.left,
            y: crop.top,
        };
        let fix = correction(client_before, corner, client_now, host_origin);
        if fix.x != 0 || fix.y != 0 {
            let _ = SetWindowPos(target, None, pos.x + fix.x, pos.y + fix.y, 0, 0, flags);
        }
        SetTimer(Some(host), ALIVE_TIMER, 1000, None);
        let _ = SetForegroundWindow(host); // WM_ACTIVATE hands the focus to the target
    }
}

/// The window inside `host`, if it still has one.
fn target_of(host: HWND) -> Option<HWND> {
    let list = HOSTS.lock().unwrap();
    list.iter()
        .find(|h| h.host == host.0 as isize)
        .map(|h| HWND(h.target as *mut _))
}

/// Takes `host`'s entry out of the list (the window is no longer ours to restore).
fn take(host: HWND) -> Option<Hosted> {
    let mut list = HOSTS.lock().unwrap();
    let i = list.iter().position(|h| h.host == host.0 as isize)?;
    Some(list.remove(i))
}

/// Puts the window of `host` back as it was (if it is still inside), then forgets it.
fn close(host: HWND) {
    if let Some(h) = take(host) {
        restore(&h);
    }
}

/// Puts a window back: parent (the desktop), styles, placement and rectangle. A window
/// that is gone, or that is no longer inside its host, is left alone.
fn restore(h: &Hosted) {
    let target = HWND(h.target as *mut _);
    let host = HWND(h.host as *mut _);
    unsafe {
        if !IsWindow(Some(target)).as_bool() || GetAncestor(target, GA_PARENT) != host {
            return;
        }
        let s = &h.saved;
        let _ = SetParent(target, None);
        SetWindowLongPtrW(target, GWL_STYLE, s.style);
        SetWindowLongPtrW(target, GWL_EXSTYLE, s.ex_style);
        let mut placement = s.placement;
        let maximized = placement.showCmd == SW_SHOWMAXIMIZED.0 as u32;
        if !maximized {
            placement.showCmd = SW_SHOWNORMAL.0 as u32;
        }
        let _ = SetWindowPlacement(target, &placement);
        let flags = SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED;
        let r = s.rect;
        if maximized {
            let _ = SetWindowPos(target, None, 0, 0, 0, 0, flags | SWP_NOMOVE | SWP_NOSIZE);
        } else {
            let _ = SetWindowPos(
                target,
                None,
                r.left,
                r.top,
                r.right - r.left,
                r.bottom - r.top,
                flags,
            );
        }
    }
}

/// Closes every host, each window going back first. Called when the module is switched
/// off and when RustToys exits.
pub fn close_all() {
    let hosts: Vec<isize> = HOSTS.lock().unwrap().iter().map(|h| h.host).collect();
    for h in hosts {
        unsafe {
            let _ = DestroyWindow(HWND(h as *mut _)); // WM_DESTROY restores
        }
    }
    // Belt and braces: anything a failed DestroyWindow left behind.
    let left = std::mem::take(&mut *HOSTS.lock().unwrap());
    for h in left {
        restore(&h);
    }
}

unsafe extern "system" fn host_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => return LRESULT(1),
        WM_PAINT => {
            // Only visible where the window inside does not reach.
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            fill(dc, ps.rcPaint, theme().bg);
            let _ = EndPaint(hwnd, &ps);
        }
        WM_ACTIVATE if wp.0 & 0xFFFF != 0 => {
            if let Some(target) = target_of(hwnd) {
                let _ = SetFocus(Some(target));
            }
        }
        WM_CLOSE => {
            let target = target_of(hwnd);
            close(hwnd);
            let _ = DestroyWindow(hwnd);
            if let Some(t) = target.filter(|t| IsWindow(Some(*t)).as_bool()) {
                let _ = SetForegroundWindow(t);
            }
        }
        // Before the children are destroyed: the window must be out by then.
        WM_DESTROY => close(hwnd),
        WM_NCDESTROY => {
            let _ = KillTimer(Some(hwnd), ALIVE_TIMER);
            close(hwnd);
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        WM_TIMER if wp.0 == ALIVE_TIMER => {
            let gone = match target_of(hwnd) {
                None => true,
                // Closed, or moved out of the host by its own program: not ours any more.
                Some(t) => !IsWindow(Some(t)).as_bool() || GetAncestor(t, GA_PARENT) != hwnd,
            };
            if gone {
                take(hwnd);
                let _ = DestroyWindow(hwnd);
            }
        }
        WM_DPICHANGED => {
            // Keep the client area's physical size, with the frame of the new DPI.
            let suggested = &*(lp.0 as *const RECT);
            let mut client = RECT::default();
            let _ = GetClientRect(hwnd, &mut client);
            let mut frame = RECT::default();
            let dpi = (wp.0 & 0xFFFF) as u32;
            let _ = AdjustWindowRectExForDpi(&mut frame, HOST_STYLE, false, HOST_EX_STYLE, dpi);
            let pos = POINT {
                x: suggested.left,
                y: suggested.top,
            };
            let r = outer_for_client(pos, (client.right, client.bottom), frame);
            let _ = SetWindowPos(
                hwnd,
                None,
                r.left,
                r.top,
                r.right - r.left,
                r.bottom - r.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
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

    #[test]
    fn the_crop_corner_lands_on_the_host_origin() {
        // A window at (100, 50) (with 8 px invisible borders); the crop starts 300 px
        // right and 200 px down of its corner.
        let window = rect(100, 50, 900, 650);
        let crop = rect(400, 250, 600, 400);
        let p = child_position(window, crop);
        assert_eq!((p.x, p.y), (-300, -200));
        // Back on screen, with the host's client origin at the crop corner, the window's
        // corner is where it was.
        assert_eq!((crop.left + p.x, crop.top + p.y), (window.left, window.top));
    }

    #[test]
    fn no_correction_when_the_frame_does_not_change() {
        let client_before = POINT { x: 108, y: 81 };
        let corner = POINT { x: 400, y: 250 };
        // The host's client origin is the crop corner, and the client area moved with
        // the window by exactly the child offset.
        let host_origin = corner;
        let client_now = client_before;
        let fix = correction(client_before, corner, client_now, host_origin);
        assert_eq!((fix.x, fix.y), (0, 0));
    }

    #[test]
    fn corrects_a_frame_that_shrinks_as_a_child() {
        // As a child, the title bar is 31 px shorter and the borders 7 px thinner: the
        // client area moved up-left, so the window must move down-right by as much.
        let client_before = POINT { x: 108, y: 81 };
        let corner = POINT { x: 400, y: 250 };
        let client_now = POINT {
            x: client_before.x - 7,
            y: client_before.y - 31,
        };
        let fix = correction(client_before, corner, client_now, corner);
        assert_eq!((fix.x, fix.y), (7, 31));
    }

    #[test]
    fn correction_is_independent_of_where_the_host_is() {
        let client_before = POINT { x: 10, y: 20 };
        let corner = POINT { x: 60, y: 90 };
        // Host 1000 px to the right of the crop (e.g. clamped to a monitor), window
        // placed for it: nothing more to do.
        let host_origin = POINT { x: 1060, y: 90 };
        let client_now = POINT { x: 1010, y: 20 };
        let fix = correction(client_before, corner, client_now, host_origin);
        assert_eq!((fix.x, fix.y), (0, 0));
    }

    #[test]
    fn keeps_the_physical_client_size_across_dpi() {
        // Frames of the same style at 100% and 150%.
        let frame_96 = rect(-8, -31, 8, 8);
        let frame_144 = rect(-11, -45, 11, 11);
        let size = (200, 150);
        let pos = POINT { x: 1920, y: 100 };
        let a = outer_for_client(pos, size, frame_96);
        assert_eq!((a.right - a.left, a.bottom - a.top), (216, 189));
        let b = outer_for_client(pos, size, frame_144);
        assert_eq!((b.right - b.left, b.bottom - b.top), (222, 206));
        // Whatever the frame, what is left for the client area is the same.
        assert_eq!(
            (b.right - b.left) - (frame_144.right - frame_144.left),
            (a.right - a.left) - (frame_96.right - frame_96.left)
        );
        assert_eq!((b.left, b.top), (1920, 100));
    }

    #[test]
    fn child_style_drops_popup_and_adds_child() {
        let overlapped = 0x14CF_0000_isize; // WS_OVERLAPPEDWINDOW | WS_VISIBLE | WS_CLIPSIBLINGS
        let s = child_style(overlapped);
        assert_ne!(s & WS_CHILD.0 as isize, 0);
        assert_eq!(s & !(WS_CHILD.0 as isize), overlapped);
        let popup = (WS_POPUP.0 | WS_CAPTION.0) as isize;
        let s = child_style(popup);
        assert_eq!(s & WS_POPUP.0 as isize, 0);
        assert_ne!(s & WS_CAPTION.0 as isize, 0);
    }
}
