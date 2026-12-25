//! Mouse Jump: crossing big or many monitors with the mouse takes a long drag. The hotkey
//! shows a small picture of the whole desktop under the cursor; click a spot on it and the
//! cursor jumps there. `Esc`, a right click or clicking elsewhere closes it.
//!
//! The picture is taken when the hotkey is pressed and freed when it closes.

use std::sync::atomic::{AtomicPtr, Ordering};

use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, EndPaint,
    EnumDisplayMonitors, GetDC, GetMonitorInfoW, MonitorFromPoint, ReleaseDC, SelectObject, SetBrushOrgEx,
    SetStretchBltMode, StretchBlt, HALFTONE, HBITMAP, HDC, HGDIOBJ, HMONITOR, MONITORINFO,
    MONITOR_DEFAULTTONEAREST, PAINTSTRUCT, SRCCOPY,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, GetSystemMetrics, LoadCursorW,
    RegisterClassExW, SetCursorPos, SetForegroundWindow, SetWindowPos, CS_DROPSHADOW, HWND_TOPMOST,
    IDC_CROSS, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SWP_SHOWWINDOW,
    WM_ACTIVATE, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONUP, WM_NCDESTROY, WM_PAINT, WM_RBUTTONUP, WNDCLASSEXW,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use super::Module;
use crate::config::Config;
use crate::ui::{fill, theme, ScreenShot};

const CLASS: PCWSTR = w!("RustToysMouseJump");
/// Largest share of the current monitor's work area the picture may take, in percent.
const SIZE_PERCENT: i32 = 50;
/// Monitor outlines, in physical pixels of the picture.
const BORDER: i32 = 2;

#[derive(Default)]
pub struct MouseJump;

impl Module for MouseJump {
    fn id(&self) -> &'static str {
        "mouse_jump"
    }
    fn name(&self) -> &'static str {
        "Mouse Jump"
    }
    fn description(&self) -> &'static str {
        "Shows a small picture of all your monitors: click a spot and the cursor jumps there"
    }
    fn glyph(&self) -> char {
        '\u{E962}' // Touch pointer
    }
    fn default_hotkey(&self) -> Option<&'static str> {
        Some("Win+Shift+D")
    }
    fn enable(&mut self, _cfg: &Config) {
        unsafe {
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                style: CS_DROPSHADOW,
                lpfnWndProc: Some(jump_proc),
                hInstance: GetModuleHandleW(None).unwrap_or_default().into(),
                hCursor: LoadCursorW(None, IDC_CROSS).unwrap_or_default(),
                lpszClassName: CLASS,
                ..Default::default()
            };
            RegisterClassExW(&wc);
        }
    }
    fn disable(&mut self) {
        close();
    }
    /// A second press closes the picture.
    fn activate(&mut self) {
        if JUMP.load(Ordering::Relaxed).is_null() {
            open();
        } else {
            close();
        }
    }
    fn in_tray(&self) -> bool {
        true
    }
}

/// The largest `size` that fits in `max` keeping the aspect ratio of `size`.
fn fit(size: (i32, i32), max: (i32, i32)) -> (i32, i32) {
    if size.0 <= 0 || size.1 <= 0 {
        return (0, 0);
    }
    let s = (max.0 as f64 / size.0 as f64).min(max.1 as f64 / size.1 as f64);
    (
        ((size.0 as f64 * s).round() as i32).max(1),
        ((size.1 as f64 * s).round() as i32).max(1),
    )
}

/// The desktop point that a point of the picture shows.
fn to_desktop(p: POINT, picture: (i32, i32), desktop: RECT) -> POINT {
    let (dw, dh) = (desktop.right - desktop.left, desktop.bottom - desktop.top);
    let px = p.x.clamp(0, picture.0 - 1) as i64;
    let py = p.y.clamp(0, picture.1 - 1) as i64;
    POINT {
        // Pixel centres: the middle of picture pixel i covers desktop pixel (i + 0.5) * scale.
        x: desktop.left + ((2 * px + 1) * dw as i64 / (2 * picture.0 as i64)) as i32,
        y: desktop.top + ((2 * py + 1) * dh as i64 / (2 * picture.1 as i64)) as i32,
    }
}

/// `r` (desktop coordinates) in picture coordinates.
fn to_picture(r: RECT, picture: (i32, i32), desktop: RECT) -> RECT {
    let (dw, dh) = (
        (desktop.right - desktop.left) as i64,
        (desktop.bottom - desktop.top) as i64,
    );
    let x = |v: i32| ((v - desktop.left) as i64 * picture.0 as i64 / dw) as i32;
    let y = |v: i32| ((v - desktop.top) as i64 * picture.1 as i64 / dh) as i32;
    RECT {
        left: x(r.left),
        top: y(r.top),
        right: x(r.right),
        bottom: y(r.bottom),
    }
}

struct Jump {
    hwnd: HWND,
    desktop: RECT,
    size: (i32, i32),
    /// The desktop already scaled down to the picture, with monitor outlines.
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    activated: bool,
}

static JUMP: AtomicPtr<Jump> = AtomicPtr::new(std::ptr::null_mut());

fn monitors() -> Vec<RECT> {
    unsafe extern "system" fn each(_: HMONITOR, _: HDC, r: *mut RECT, out: LPARAM) -> BOOL {
        (*(out.0 as *mut Vec<RECT>)).push(*r);
        true.into()
    }
    let mut out: Vec<RECT> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(each), LPARAM(&mut out as *mut _ as isize));
    }
    out
}

fn open() {
    unsafe {
        let desktop = RECT {
            left: GetSystemMetrics(SM_XVIRTUALSCREEN),
            top: GetSystemMetrics(SM_YVIRTUALSCREEN),
            right: GetSystemMetrics(SM_XVIRTUALSCREEN) + GetSystemMetrics(SM_CXVIRTUALSCREEN),
            bottom: GetSystemMetrics(SM_YVIRTUALSCREEN) + GetSystemMetrics(SM_CYVIRTUALSCREEN),
        };
        let Some(shot) = ScreenShot::take(desktop) else {
            return;
        };
        let mut cursor = POINT::default();
        let _ = GetCursorPos(&mut cursor);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let _ = GetMonitorInfoW(MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST), &mut info);
        let work = info.rcWork;
        let (ww, wh) = (work.right - work.left, work.bottom - work.top);
        let size = fit(
            (shot.width, shot.height),
            (ww * SIZE_PERCENT / 100, wh * SIZE_PERCENT / 100),
        );

        // Scale once, now: painting is then a plain copy.
        let screen = GetDC(None);
        let dc = CreateCompatibleDC(Some(screen));
        let bmp = CreateCompatibleBitmap(screen, size.0, size.1);
        ReleaseDC(None, screen);
        let old = SelectObject(dc, bmp.into());
        SetStretchBltMode(dc, HALFTONE);
        let _ = SetBrushOrgEx(dc, 0, 0, None);
        let _ = StretchBlt(
            dc,
            0,
            0,
            size.0,
            size.1,
            Some(shot.dc),
            0,
            0,
            shot.width,
            shot.height,
            SRCCOPY,
        );
        drop(shot);
        for m in monitors() {
            let r = to_picture(m, size, desktop);
            for edge in [
                RECT {
                    bottom: r.top + BORDER,
                    ..r
                },
                RECT {
                    top: r.bottom - BORDER,
                    ..r
                },
                RECT {
                    right: r.left + BORDER,
                    ..r
                },
                RECT {
                    left: r.right - BORDER,
                    ..r
                },
            ] {
                fill(dc, edge, theme().accent);
            }
        }

        // Centred on the cursor, kept inside the work area.
        let x = (cursor.x - size.0 / 2).clamp(work.left, (work.right - size.0).max(work.left));
        let y = (cursor.y - size.1 / 2).clamp(work.top, (work.bottom - size.1).max(work.top));
        let jump = Box::into_raw(Box::new(Jump {
            hwnd: HWND::default(),
            desktop,
            size,
            dc,
            bmp,
            old,
            activated: false,
        }));
        JUMP.store(jump, Ordering::Relaxed);
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            CLASS,
            w!("RustToys Mouse Jump"),
            WS_POPUP,
            x,
            y,
            size.0,
            size.1,
            None,
            None,
            Some(GetModuleHandleW(None).unwrap_or_default().into()),
            None,
        ) else {
            free(JUMP.swap(std::ptr::null_mut(), Ordering::Relaxed));
            return;
        };
        (*jump).hwnd = hwnd;
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, size.0, size.1, SWP_SHOWWINDOW);
        let _ = SetForegroundWindow(hwnd);
    }
}

fn close() {
    if let Some(j) = unsafe { JUMP.load(Ordering::Relaxed).as_ref() } {
        unsafe {
            let _ = DestroyWindow(j.hwnd); // WM_NCDESTROY frees the rest
        }
    }
}

fn free(ptr: *mut Jump) {
    if ptr.is_null() {
        return;
    }
    unsafe {
        let j = Box::from_raw(ptr);
        SelectObject(j.dc, j.old);
        let _ = DeleteObject(j.bmp.into());
        let _ = DeleteDC(j.dc);
    }
}

unsafe extern "system" fn jump_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(j) = JUMP.load(Ordering::Relaxed).as_mut() else {
        return DefWindowProcW(hwnd, msg, wp, lp);
    };
    match msg {
        WM_ERASEBKGND => return LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let _ = BitBlt(dc, 0, 0, j.size.0, j.size.1, Some(j.dc), 0, 0, SRCCOPY);
            let _ = EndPaint(hwnd, &ps);
        }
        WM_LBUTTONUP => {
            let p = POINT {
                x: (lp.0 & 0xFFFF) as i16 as i32,
                y: (lp.0 >> 16 & 0xFFFF) as i16 as i32,
            };
            let target = to_desktop(p, j.size, j.desktop);
            close();
            let _ = SetCursorPos(target.x, target.y);
        }
        WM_RBUTTONUP => close(),
        WM_KEYDOWN if wp.0 as u16 == VK_ESCAPE.0 => close(),
        WM_ACTIVATE if wp.0 & 0xFFFF != 0 => j.activated = true,
        WM_ACTIVATE if j.activated => close(),
        WM_NCDESTROY => {
            free(JUMP.swap(std::ptr::null_mut(), Ordering::Relaxed));
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fits_the_desktop_in_half_a_monitor() {
        assert_eq!(fit((3840, 1080), (960, 520)), (960, 270));
        assert_eq!(fit((1920, 1080), (960, 520)), (924, 520));
    }

    #[test]
    fn maps_picture_points_to_the_desktop() {
        // Two 1920x1080 monitors, the second on the left of the primary.
        let desktop = RECT {
            left: -1920,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let picture = (960, 270); // a quarter of the size
        let p = |x, y| to_desktop(POINT { x, y }, picture, desktop);
        assert_eq!(p(0, 0), POINT { x: -1918, y: 2 });
        assert_eq!(p(480, 135), POINT { x: 2, y: 542 });
        assert_eq!(p(959, 269), POINT { x: 1918, y: 1078 });
        assert_eq!(p(5000, -3), POINT { x: 1918, y: 2 }, "clamped");
        let primary = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let r = to_picture(primary, picture, desktop);
        assert_eq!((r.left, r.top, r.right, r.bottom), (480, 0, 960, 270));
    }
}
