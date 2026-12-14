//! Find My Mouse: the hotkey dims the screen around the cursor with a shrinking
//! spotlight. The spotlight follows the cursor and fades out shortly after it stops.
//!
//! A click-through layered window with per-pixel alpha, redrawn by a 15 ms timer that
//! only exists while the spotlight is on screen. Each frame recomputes just the square
//! around the old and the new circle, with exact anti-aliasing only on the edge band.

use std::sync::atomic::{AtomicPtr, Ordering};
use std::time::{Duration, Instant};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetMonitorInfoW, MonitorFromPoint,
    SelectObject, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION,
    DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, KillTimer, RegisterClassExW, SetTimer,
    ShowWindow, UpdateLayeredWindow, SW_SHOWNOACTIVATE, ULW_ALPHA, WM_NCDESTROY, WM_TIMER, WNDCLASSEXW,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use super::Module;
use crate::config::Config;
use crate::util::scale;

const CLASS: PCWSTR = w!("RustToysFindMyMouse");
const SHRINK: Duration = Duration::from_millis(400);
/// How long the spotlight stays after the cursor stops moving.
const LINGER: Duration = Duration::from_millis(1100);
const FADE: Duration = Duration::from_millis(250);
/// Final spotlight radius at 96 DPI.
const RADIUS: i32 = 90;
/// Darkness outside the spotlight (0-255).
const DARK: u32 = 175;
/// Width of the white ring around the spotlight, in pixels.
const RING: f32 = 2.5;

struct Spot {
    hwnd: HWND,
    origin: POINT,
    width: i32,
    height: i32,
    dc: HDC,
    dib: HBITMAP,
    old: HGDIOBJ,
    pixels: *mut u32,
    dpi: u32,
    start: Instant,
    last_move: Instant,
    cursor: POINT,
    /// Area redrawn last frame, to restore before drawing the next circle.
    dirty: Option<RECT>,
}

static SPOT: AtomicPtr<Spot> = AtomicPtr::new(std::ptr::null_mut());

#[derive(Default)]
pub struct FindMyMouse;

impl Module for FindMyMouse {
    fn id(&self) -> &'static str {
        "find_my_mouse"
    }
    fn name(&self) -> &'static str {
        "Find My Mouse"
    }
    fn description(&self) -> &'static str {
        "Dims the screen and puts a spotlight on the cursor, to find it at once"
    }
    fn glyph(&self) -> char {
        '\u{E962}' // Mouse
    }
    fn default_hotkey(&self) -> Option<&'static str> {
        Some("Win+Shift+F")
    }
    fn enable(&mut self, _cfg: &Config) {
        unsafe {
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(spot_proc),
                hInstance: GetModuleHandleW(None).unwrap_or_default().into(),
                lpszClassName: CLASS,
                ..Default::default()
            };
            RegisterClassExW(&wc);
        }
    }
    fn disable(&mut self) {
        close();
    }
    /// A second press hides the spotlight at once.
    fn activate(&mut self) {
        if SPOT.load(Ordering::Relaxed).is_null() {
            open();
        } else {
            close();
        }
    }
}

fn open() {
    unsafe {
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
        let r = mi.rcMonitor;
        let (width, height) = (r.right - r.left, r.bottom - r.top);

        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let Ok(dib) = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
            return;
        };
        let dc = CreateCompatibleDC(None);
        let old = SelectObject(dc, dib.into());
        // Start fully transparent: the dark closes in from the screen edges.
        std::slice::from_raw_parts_mut(bits as *mut u32, (width * height) as usize).fill(0);

        let Ok(hwnd) = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            CLASS,
            w!(""),
            WS_POPUP,
            r.left,
            r.top,
            width,
            height,
            None,
            None,
            Some(GetModuleHandleW(None).unwrap_or_default().into()),
            None,
        ) else {
            SelectObject(dc, old);
            let _ = DeleteObject(dib.into());
            let _ = DeleteDC(dc);
            return;
        };
        let now = Instant::now();
        let spot = Box::into_raw(Box::new(Spot {
            hwnd,
            origin: POINT { x: r.left, y: r.top },
            width,
            height,
            dc,
            dib,
            old,
            pixels: bits as *mut u32,
            dpi,
            start: now,
            last_move: now,
            cursor: POINT {
                x: pt.x - r.left,
                y: pt.y - r.top,
            },
            dirty: Some(RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
            }),
        }));
        SPOT.store(spot, Ordering::Relaxed);
        frame(&mut *spot);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        SetTimer(Some(hwnd), 1, 15, None);
    }
}

fn close() {
    if let Some(s) = unsafe { SPOT.load(Ordering::Relaxed).as_ref() } {
        unsafe {
            let _ = DestroyWindow(s.hwnd); // WM_NCDESTROY frees the rest
        }
    }
}

fn ease_out(t: f32) -> f32 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3)
}

/// Advances the animation one step; returns false once it is over.
fn frame(s: &mut Spot) -> bool {
    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    let local = POINT {
        x: pt.x - s.origin.x,
        y: pt.y - s.origin.y,
    };
    if local.x < 0 || local.y < 0 || local.x >= s.width || local.y >= s.height {
        return false; // the cursor went to another monitor
    }
    if local != s.cursor {
        s.cursor = local;
        s.last_move = Instant::now();
    }

    let t = s.start.elapsed();
    let full = ((s.width as f32).hypot(s.height as f32)) as i32;
    let end = scale(RADIUS, s.dpi);
    let radius = full - ((full - end) as f32 * ease_out(t.as_secs_f32() / SHRINK.as_secs_f32())) as i32;

    let idle = s.last_move.elapsed();
    let alpha = if t > SHRINK && idle > LINGER {
        let p = (idle - LINGER).as_secs_f32() / FADE.as_secs_f32();
        if p >= 1.0 {
            return false;
        }
        (255.0 * (1.0 - p)) as u8
    } else {
        255
    };

    let pad = RING.ceil() as i32 + 2;
    let around = RECT {
        left: (s.cursor.x - radius - pad).max(0),
        top: (s.cursor.y - radius - pad).max(0),
        right: (s.cursor.x + radius + pad).min(s.width),
        bottom: (s.cursor.y + radius + pad).min(s.height),
    };
    let pixels = unsafe { std::slice::from_raw_parts_mut(s.pixels, (s.width * s.height) as usize) };
    if let Some(d) = s.dirty.take() {
        for y in d.top..d.bottom {
            let row = (y * s.width) as usize;
            pixels[row + d.left as usize..row + d.right as usize].fill(DARK << 24);
        }
    }
    draw_circle(pixels, s.width, s.cursor, radius as f32, around);
    s.dirty = Some(around);

    unsafe {
        let size = SIZE {
            cx: s.width,
            cy: s.height,
        };
        let src = POINT::default();
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: alpha,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let _ = UpdateLayeredWindow(
            s.hwnd,
            None,
            Some(&s.origin),
            Some(&size),
            Some(s.dc),
            Some(&src),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );
    }
    true
}

/// Punches an anti-aliased hole with a white ring into the dark layer, inside `area`.
fn draw_circle(pixels: &mut [u32], width: i32, c: POINT, r: f32, area: RECT) {
    let band = RING + 1.5;
    for y in area.top..area.bottom {
        let dy = (y - c.y) as f32 + 0.5;
        let row = (y * width) as usize;
        // Spans where the result is known without a square root.
        let inner = if r - band > dy.abs() {
            ((r - band).powi(2) - dy * dy).sqrt()
        } else {
            -1.0
        };
        let outer = if r + band > dy.abs() {
            ((r + band).powi(2) - dy * dy).sqrt()
        } else {
            -1.0
        };
        for x in area.left..area.right {
            let dx = (x - c.x) as f32 + 0.5;
            let i = row + x as usize;
            if dx.abs() < inner {
                pixels[i] = 0;
                continue;
            }
            if dx.abs() >= outer {
                continue; // stays dark
            }
            let d = (dx * dx + dy * dy).sqrt() - r;
            let dark = (d + 0.5).clamp(0.0, 1.0) * DARK as f32;
            let ring = (RING / 2.0 + 0.5 - (d - RING / 2.0).abs()).clamp(0.0, 1.0);
            let a = ring * 255.0 + (1.0 - ring) * dark;
            let white = (ring * 255.0) as u32;
            pixels[i] = (a as u32) << 24 | white << 16 | white << 8 | white;
        }
    }
}

unsafe extern "system" fn spot_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER => {
            if let Some(s) = SPOT.load(Ordering::Relaxed).as_mut() {
                if !frame(s) {
                    let _ = DestroyWindow(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_NCDESTROY => {
            let _ = KillTimer(Some(hwnd), 1);
            let ptr = SPOT.swap(std::ptr::null_mut(), Ordering::Relaxed);
            if !ptr.is_null() {
                let s = Box::from_raw(ptr);
                SelectObject(s.dc, s.old);
                let _ = DeleteObject(s.dib.into());
                let _ = DeleteDC(s.dc);
            }
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn circle_is_clear_inside_and_dark_outside() {
        let w = 64;
        let mut px = vec![DARK << 24; (w * w) as usize];
        let all = RECT {
            left: 0,
            top: 0,
            right: w,
            bottom: w,
        };
        draw_circle(&mut px, w, POINT { x: 32, y: 32 }, 20.0, all);
        assert_eq!(px[(32 * w + 32) as usize], 0, "centre is see-through");
        assert_eq!(px[0], DARK << 24, "corner stays dark");
        let ring = px[(32 * w + 52) as usize];
        assert!(ring >> 24 > DARK, "ring is brighter than the dark layer");
    }
}
