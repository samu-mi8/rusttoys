//! Mouse Highlighter: while switched on with its hotkey, every click shows a coloured
//! circle under the cursor (yellow for the left button, blue for the right) that follows
//! the mouse while the button is held and fades out on release. Handy for
//! presentations, screen recordings and remote support.
//!
//! The low-level mouse hook exists only while highlighting is on, and the fade timer only
//! while a circle is fading: off, the module holds nothing.

use std::sync::atomic::{AtomicPtr, Ordering};
use std::time::{Duration, Instant};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, MonitorFromPoint, SelectObject,
    AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, HBITMAP,
    HDC, HGDIOBJ, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, KillTimer,
    RegisterClassExW, SetTimer, SetWindowsHookExW, ShowWindow, UnhookWindowsHookEx, UpdateLayeredWindow,
    HHOOK, MSLLHOOKSTRUCT, SW_HIDE, SW_SHOWNOACTIVATE, ULW_ALPHA, WH_MOUSE_LL, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use super::Module;
use crate::config::Config;
use crate::util::scale;

const CLASS: PCWSTR = w!("RustToysMouseHighlighter");
const FADE_TIMER: usize = 1;
const FADE: Duration = Duration::from_millis(350);

#[derive(Clone, Copy)]
struct Options {
    radius: i32,
    left: (u8, u8, u8),
    right: (u8, u8, u8),
    /// 0-255.
    opacity: u8,
}

#[derive(Default)]
pub struct MouseHighlighter {
    options: Option<Options>,
}

impl Module for MouseHighlighter {
    fn id(&self) -> &'static str {
        "mouse_highlighter"
    }
    fn name(&self) -> &'static str {
        "Mouse Highlighter"
    }
    fn description(&self) -> &'static str {
        "Shows clicks as a coloured circle; the hotkey turns it on and off"
    }
    fn glyph(&self) -> char {
        '\u{E7C9}' // TouchPointer
    }
    fn default_hotkey(&self) -> Option<&'static str> {
        Some("Win+Shift+H")
    }
    fn default_options(&self, cfg: &mut Config) {
        cfg.set_default("mouse_highlighter.radius", 22);
        cfg.set_default("mouse_highlighter.left_color", "#FFD60A");
        cfg.set_default("mouse_highlighter.right_color", "#3BA0FF");
        cfg.set_default("mouse_highlighter.opacity", 60);
    }
    fn options(&self) -> &'static [crate::modules::OptionSpec] {
        use crate::modules::OptionSpec as O;
        const OPTIONS: &[O] = &[
            O::int(
                "radius",
                "Radius",
                "Size of the circle, in pixels at 100%",
                6,
                120,
                2,
            ),
            O::color("left_color", "Left click colour", "#RRGGBB"),
            O::color("right_color", "Right click colour", "#RRGGBB"),
            O::int("opacity", "Opacity", "Percent, 10-100", 10, 100, 5),
        ];
        OPTIONS
    }
    fn enable(&mut self, cfg: &Config) {
        let color = |key: &str, default| {
            parse_hex(&cfg.str(&format!("mouse_highlighter.{key}"), "")).unwrap_or(default)
        };
        self.options = Some(Options {
            radius: cfg.usize("mouse_highlighter.radius", 22).clamp(6, 120) as i32,
            left: color("left_color", (0xFF, 0xD6, 0x0A)),
            right: color("right_color", (0x3B, 0xA0, 0xFF)),
            opacity: (cfg.usize("mouse_highlighter.opacity", 60).clamp(10, 100) * 255 / 100) as u8,
        });
        unsafe {
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(wndproc),
                hInstance: GetModuleHandleW(None).unwrap_or_default().into(),
                lpszClassName: CLASS,
                ..Default::default()
            };
            RegisterClassExW(&wc);
        }
    }
    fn disable(&mut self) {
        stop();
        self.options = None;
    }
    fn activate(&mut self) {
        if STATE.load(Ordering::Relaxed).is_null() {
            if let Some(o) = self.options {
                start(o);
            }
        } else {
            stop();
        }
    }
}

/// `#RRGGBB` or `RRGGBB`.
fn parse_hex(s: &str) -> Option<(u8, u8, u8)> {
    let h = s.trim().trim_start_matches('#');
    if h.len() != 6 || !h.is_ascii() {
        return None;
    }
    let byte = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).ok();
    Some((byte(0)?, byte(2)?, byte(4)?))
}

struct Highlight {
    options: Options,
    hook: HHOOK,
    hwnd: HWND,
    dc: HDC,
    dib: HBITMAP,
    old: HGDIOBJ,
    pixels: *mut u32,
    /// Side of the square bitmap, in pixels.
    size: i32,
    /// DPI and colour the bitmap was drawn for.
    drawn: Option<(u32, (u8, u8, u8))>,
    pos: POINT,
    held: bool,
    fade_from: Option<Instant>,
}

/// The hook callback has no user data, so it finds the state through this pointer
/// (set while highlighting is on; all access happens on the UI thread).
static STATE: AtomicPtr<Highlight> = AtomicPtr::new(std::ptr::null_mut());

fn start(options: Options) {
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            CLASS,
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
        ) else {
            return;
        };
        let Ok(hook) = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook), Some(hinst.into()), 0) else {
            let _ = DestroyWindow(hwnd);
            return;
        };
        let state = Box::into_raw(Box::new(Highlight {
            options,
            hook,
            hwnd,
            dc: CreateCompatibleDC(None),
            dib: HBITMAP::default(),
            old: HGDIOBJ::default(),
            pixels: std::ptr::null_mut(),
            size: 0,
            drawn: None,
            pos: POINT::default(),
            held: false,
            fade_from: None,
        }));
        STATE.store(state, Ordering::Relaxed);
        // A white blip under the cursor says "highlighting is on".
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        (*state).press(pt, (0xFF, 0xFF, 0xFF));
        (*state).release();
    }
}

fn stop() {
    let ptr = STATE.swap(std::ptr::null_mut(), Ordering::Relaxed);
    if ptr.is_null() {
        return;
    }
    unsafe {
        let s = Box::from_raw(ptr);
        let _ = UnhookWindowsHookEx(s.hook);
        let _ = KillTimer(Some(s.hwnd), FADE_TIMER);
        let _ = DestroyWindow(s.hwnd);
        if !s.dib.is_invalid() {
            SelectObject(s.dc, s.old);
            let _ = DeleteObject(s.dib.into());
        }
        let _ = DeleteDC(s.dc);
    }
}

impl Highlight {
    /// Draws the circle for the monitor under `pt` (only when DPI or colour changed).
    fn prepare(&mut self, pt: POINT, color: (u8, u8, u8)) -> bool {
        let dpi = unsafe {
            let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
            let (mut dx, mut dy) = (96, 96);
            let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
            dx
        };
        if self.drawn == Some((dpi, color)) {
            return true;
        }
        let radius = scale(self.options.radius, dpi);
        let size = 2 * radius + 4;
        if size != self.size {
            unsafe {
                if !self.dib.is_invalid() {
                    SelectObject(self.dc, self.old);
                    let _ = DeleteObject(self.dib.into());
                    self.dib = HBITMAP::default();
                }
                let info = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: size,
                        biHeight: -size,
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB.0,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let mut bits = std::ptr::null_mut();
                let Ok(dib) = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
                    return false;
                };
                self.old = SelectObject(self.dc, dib.into());
                self.dib = dib;
                self.pixels = bits as *mut u32;
                self.size = size;
            }
        }
        let pixels = unsafe { std::slice::from_raw_parts_mut(self.pixels, (size * size) as usize) };
        draw_disc(pixels, size, radius as f32, color, self.options.opacity);
        self.drawn = Some((dpi, color));
        true
    }

    fn press(&mut self, pt: POINT, color: (u8, u8, u8)) {
        if !self.prepare(pt, color) {
            return;
        }
        unsafe {
            let _ = KillTimer(Some(self.hwnd), FADE_TIMER);
        }
        self.fade_from = None;
        self.held = true;
        self.pos = pt;
        self.update(255);
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
        }
    }

    fn release(&mut self) {
        if !self.held {
            return;
        }
        self.held = false;
        self.fade_from = Some(Instant::now());
        unsafe {
            SetTimer(Some(self.hwnd), FADE_TIMER, 15, None);
        }
    }

    fn fade_step(&mut self) {
        let Some(t) = self.fade_from else { return };
        let p = t.elapsed().as_secs_f32() / FADE.as_secs_f32();
        if p >= 1.0 {
            self.fade_from = None;
            unsafe {
                let _ = KillTimer(Some(self.hwnd), FADE_TIMER);
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
        } else {
            self.update((255.0 * (1.0 - p)) as u8);
        }
    }

    /// Moves the window onto `self.pos` with the given overall alpha.
    fn update(&self, alpha: u8) {
        let half = self.size / 2;
        let dst = POINT {
            x: self.pos.x - half,
            y: self.pos.y - half,
        };
        let size = SIZE {
            cx: self.size,
            cy: self.size,
        };
        let src = POINT::default();
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: alpha,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        unsafe {
            let _ = UpdateLayeredWindow(
                self.hwnd,
                None,
                Some(&dst),
                Some(&size),
                Some(self.dc),
                Some(&src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
        }
    }
}

/// An anti-aliased disc in premultiplied BGRA, centred in a `size`×`size` bitmap.
fn draw_disc(pixels: &mut [u32], size: i32, radius: f32, (r, g, b): (u8, u8, u8), opacity: u8) {
    let c = size as f32 / 2.0;
    for y in 0..size {
        for x in 0..size {
            let d = ((x as f32 + 0.5 - c).hypot(y as f32 + 0.5 - c)) - radius;
            let cover = (0.5 - d).clamp(0.0, 1.0);
            let a = cover * opacity as f32 / 255.0;
            let pm = |v: u8| (v as f32 * a) as u32;
            pixels[(y * size + x) as usize] = ((a * 255.0) as u32) << 24 | pm(r) << 16 | pm(g) << 8 | pm(b);
        }
    }
}

unsafe extern "system" fn mouse_hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code >= 0 {
        if let Some(s) = STATE.load(Ordering::Relaxed).as_mut() {
            let pt = (*(lp.0 as *const MSLLHOOKSTRUCT)).pt;
            match wp.0 as u32 {
                WM_LBUTTONDOWN => s.press(pt, s.options.left),
                WM_RBUTTONDOWN => s.press(pt, s.options.right),
                WM_LBUTTONUP | WM_RBUTTONUP => s.release(),
                WM_MOUSEMOVE if s.held => {
                    s.pos = pt;
                    s.update(255);
                }
                _ => {}
            }
        }
    }
    CallNextHookEx(None, code, wp, lp)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_TIMER && wp.0 == FADE_TIMER {
        if let Some(s) = STATE.load(Ordering::Relaxed).as_mut() {
            s.fade_step();
        }
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hex_colours() {
        assert_eq!(parse_hex("#FFD60A"), Some((0xFF, 0xD6, 0x0A)));
        assert_eq!(parse_hex("3ba0ff"), Some((0x3B, 0xA0, 0xFF)));
        assert_eq!(parse_hex("#FFF"), None);
        assert_eq!(parse_hex("#GGGGGG"), None);
    }

    #[test]
    fn disc_is_solid_inside_and_clear_outside() {
        let size = 40;
        let mut px = vec![0u32; (size * size) as usize];
        draw_disc(&mut px, size, 18.0, (255, 0, 0), 255);
        assert_eq!(px[(20 * size + 20) as usize], 0xFFFF_0000, "centre is opaque red");
        assert_eq!(px[0], 0, "corner is transparent");
    }
}
