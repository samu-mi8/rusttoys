//! Screen Ruler: measures things on screen, in physical pixels.
//!
//! The hotkey freezes every monitor. Hovering shows the span of similar colour around
//! the cursor (where the nearest edges are, left/right and up/down) as width × height;
//! dragging measures a rectangle instead. A click, or releasing the drag, copies the
//! measurement. Arrow keys move the cursor by one pixel; `Esc` or a right click cancels.
//!
//! The frozen screenshot exists only while the ruler is open.

use std::sync::atomic::{AtomicPtr, Ordering};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, EndPaint, GetDC,
    InvalidateRect, ReleaseDC, SelectObject, SetBkMode, DT_CENTER, DT_VCENTER, FW_SEMIBOLD, HDC, HFONT,
    PAINTSTRUCT, SRCCOPY, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, VK_DOWN, VK_ESCAPE, VK_LEFT, VK_RETURN, VK_RIGHT, VK_SPACE, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, GetSystemMetrics, LoadCursorW,
    RegisterClassExW, SetCursorPos, SetForegroundWindow, SetWindowPos, HWND_TOPMOST, IDC_CROSS,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SWP_SHOWWINDOW,
    WM_ACTIVATE, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCDESTROY,
    WM_PAINT, WM_RBUTTONUP, WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use super::Module;
use crate::config::Config;
use crate::ui::{draw_text, fill, font, round_rect, text_width, theme, ScreenShot};
use crate::util::{scale, set_clipboard_text};

const CLASS: PCWSTR = w!("RustToysScreenRuler");
/// Length of the ticks at the ends of a measurement, at 96 DPI.
const TICK: i32 = 6;
/// Moving this far with the button down turns a click into a drag.
const DRAG: i32 = 3;

#[derive(Default)]
pub struct ScreenRuler {
    tolerance: u8,
}

impl Module for ScreenRuler {
    fn id(&self) -> &'static str {
        "screen_ruler"
    }
    fn name(&self) -> &'static str {
        "Screen Ruler"
    }
    fn description(&self) -> &'static str {
        "Measures on screen in pixels: hover to find the edges, drag for a box, click copies"
    }
    fn glyph(&self) -> char {
        '\u{ECC6}' // Ruler
    }
    fn default_hotkey(&self) -> Option<&'static str> {
        Some("Win+Alt+M")
    }
    fn default_options(&self, cfg: &mut Config) {
        cfg.set_default("screen_ruler.tolerance", 30);
    }
    fn options(&self) -> &'static [crate::modules::OptionSpec] {
        use crate::modules::OptionSpec as O;
        const OPTIONS: &[O] = &[O::int(
            "tolerance",
            "Edge tolerance",
            "0-255: how different a colour must be to count as an edge",
            0,
            255,
            5,
        )];
        OPTIONS
    }
    fn enable(&mut self, cfg: &Config) {
        self.tolerance = cfg.usize("screen_ruler.tolerance", 30).min(255) as u8;
        unsafe {
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(ruler_proc),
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
    /// A second press closes the ruler.
    fn activate(&mut self) {
        if RULER.load(Ordering::Relaxed).is_null() {
            open(self.tolerance);
        } else {
            close();
        }
    }
    fn in_tray(&self) -> bool {
        true
    }
}

/// Bounds of the run of pixels similar to the one at `(x, y)`, along its row and column:
/// `(left, right, top, bottom)`, inclusive.
fn span(px: &[u32], w: i32, h: i32, x: i32, y: i32, tolerance: u8) -> (i32, i32, i32, i32) {
    let at = |x: i32, y: i32| px[(y * w + x) as usize];
    let start = at(x, y);
    let similar = |p: u32| {
        (0..3).all(|i| {
            let (a, b) = ((p >> (i * 8)) & 0xFF, (start >> (i * 8)) & 0xFF);
            a.abs_diff(b) <= tolerance as u32
        })
    };
    let (mut l, mut r, mut t, mut b) = (x, x, y, y);
    while l > 0 && similar(at(l - 1, y)) {
        l -= 1;
    }
    while r < w - 1 && similar(at(r + 1, y)) {
        r += 1;
    }
    while t > 0 && similar(at(x, t - 1)) {
        t -= 1;
    }
    while b < h - 1 && similar(at(x, b + 1)) {
        b += 1;
    }
    (l, r, t, b)
}

struct Ruler {
    hwnd: HWND,
    shot: ScreenShot,
    tolerance: u8,
    cursor: POINT,
    /// Where the left button went down.
    anchor: Option<POINT>,
    dragging: bool,
    font: HFONT,
    dpi: u32,
    activated: bool,
    /// Areas painted for the last measurement, to repaint when it changes.
    drawn: Vec<RECT>,
}

static RULER: AtomicPtr<Ruler> = AtomicPtr::new(std::ptr::null_mut());

/// One thing drawn over the frozen screen.
enum Shape {
    Line(RECT),
    Label(RECT, String),
}

fn open(tolerance: u8) {
    unsafe {
        let origin = POINT {
            x: GetSystemMetrics(SM_XVIRTUALSCREEN),
            y: GetSystemMetrics(SM_YVIRTUALSCREEN),
        };
        let (w, h) = (
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        );
        let Some(shot) = ScreenShot::take(RECT {
            left: origin.x,
            top: origin.y,
            right: origin.x + w,
            bottom: origin.y + h,
        }) else {
            return;
        };
        let mut cursor = POINT::default();
        let _ = GetCursorPos(&mut cursor);
        let ruler = Box::into_raw(Box::new(Ruler {
            hwnd: HWND::default(),
            shot,
            tolerance,
            cursor: POINT {
                x: cursor.x - origin.x,
                y: cursor.y - origin.y,
            },
            anchor: None,
            dragging: false,
            font: HFONT::default(),
            dpi: 96,
            activated: false,
            drawn: Vec::new(),
        }));
        RULER.store(ruler, Ordering::Relaxed);
        let r = &mut *ruler;
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            CLASS,
            w!("RustToys Screen Ruler"),
            WS_POPUP,
            origin.x,
            origin.y,
            w,
            h,
            None,
            None,
            Some(GetModuleHandleW(None).unwrap_or_default().into()),
            None,
        ) else {
            drop(Box::from_raw(RULER.swap(std::ptr::null_mut(), Ordering::Relaxed)));
            return;
        };
        r.hwnd = hwnd;
        r.dpi = GetDpiForWindow(hwnd).max(96);
        r.font = font(13, FW_SEMIBOLD.0, w!("Segoe UI"), r.dpi);
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), origin.x, origin.y, w, h, SWP_SHOWWINDOW);
        let _ = SetForegroundWindow(hwnd);
        r.update(); // remember what the first paint covers
    }
}

fn close() {
    if let Some(r) = unsafe { RULER.load(Ordering::Relaxed).as_ref() } {
        unsafe {
            let _ = DestroyWindow(r.hwnd); // WM_NCDESTROY frees the rest
        }
    }
}

impl Ruler {
    fn s(&self, v: i32) -> i32 {
        scale(v, self.dpi)
    }

    /// The measurement under the cursor: `(width, height)` and the shapes that show it.
    fn measure(&self) -> ((i32, i32), Vec<Shape>) {
        let c = self.cursor;
        let mut shapes = Vec::new();
        let t = self.s(TICK);
        let size = match self.anchor.filter(|_| self.dragging) {
            Some(a) => {
                let (l, r) = (a.x.min(c.x), a.x.max(c.x));
                let (top, b) = (a.y.min(c.y), a.y.max(c.y));
                for edge in [
                    RECT {
                        left: l,
                        top,
                        right: r + 1,
                        bottom: top + 1,
                    },
                    RECT {
                        left: l,
                        top: b,
                        right: r + 1,
                        bottom: b + 1,
                    },
                    RECT {
                        left: l,
                        top,
                        right: l + 1,
                        bottom: b + 1,
                    },
                    RECT {
                        left: r,
                        top,
                        right: r + 1,
                        bottom: b + 1,
                    },
                ] {
                    shapes.push(Shape::Line(edge));
                }
                (r - l + 1, b - top + 1)
            }
            None => {
                let (l, r, top, b) = span(
                    self.shot.pixels(),
                    self.shot.width,
                    self.shot.height,
                    c.x.clamp(0, self.shot.width - 1),
                    c.y.clamp(0, self.shot.height - 1),
                    self.tolerance,
                );
                // A horizontal and a vertical line, with ticks at their ends.
                shapes.push(Shape::Line(RECT {
                    left: l,
                    top: c.y,
                    right: r + 1,
                    bottom: c.y + 1,
                }));
                shapes.push(Shape::Line(RECT {
                    left: c.x,
                    top,
                    right: c.x + 1,
                    bottom: b + 1,
                }));
                for x in [l, r] {
                    shapes.push(Shape::Line(RECT {
                        left: x,
                        top: c.y - t,
                        right: x + 1,
                        bottom: c.y + t + 1,
                    }));
                }
                for y in [top, b] {
                    shapes.push(Shape::Line(RECT {
                        left: c.x - t,
                        top: y,
                        right: c.x + t + 1,
                        bottom: y + 1,
                    }));
                }
                (r - l + 1, b - top + 1)
            }
        };
        let text = format!("{} × {}", size.0, size.1);
        let label = unsafe {
            let dc = GetDC(Some(self.hwnd));
            let tw = text_width(dc, self.font, &text);
            ReleaseDC(Some(self.hwnd), dc);
            let (lw, lh) = (tw + self.s(16), self.s(26));
            let gap = self.s(18);
            // Below-right of the cursor, flipped when it would leave the screen.
            let x = if c.x + gap + lw < self.shot.width {
                c.x + gap
            } else {
                c.x - gap - lw
            };
            let y = if c.y + gap + lh < self.shot.height {
                c.y + gap
            } else {
                c.y - gap - lh
            };
            RECT {
                left: x,
                top: y,
                right: x + lw,
                bottom: y + lh,
            }
        };
        shapes.push(Shape::Label(label, text));
        (size, shapes)
    }

    /// Repaints what the last measurement covered and what the new one covers.
    fn update(&mut self) {
        let (_, shapes) = self.measure();
        let m = self.s(2);
        let now: Vec<RECT> = shapes
            .iter()
            .map(|s| match s {
                Shape::Line(r) | Shape::Label(r, _) => RECT {
                    left: r.left - m,
                    top: r.top - m,
                    right: r.right + m,
                    bottom: r.bottom + m,
                },
            })
            .collect();
        for r in self.drawn.iter().chain(now.iter()) {
            unsafe {
                let _ = InvalidateRect(Some(self.hwnd), Some(r), false);
            }
        }
        self.drawn = now;
    }

    fn paint(&self, dc: HDC, clip: RECT) {
        unsafe {
            let (cw, ch) = (clip.right - clip.left, clip.bottom - clip.top);
            if cw <= 0 || ch <= 0 {
                return;
            }
            let mem = CreateCompatibleDC(Some(dc));
            let bmp = CreateCompatibleBitmap(dc, cw, ch);
            let old = SelectObject(mem, bmp.into());
            let _ = BitBlt(
                mem,
                0,
                0,
                cw,
                ch,
                Some(self.shot.dc),
                clip.left,
                clip.top,
                SRCCOPY,
            );
            SetBkMode(mem, TRANSPARENT);
            let shift = |r: &RECT| RECT {
                left: r.left - clip.left,
                top: r.top - clip.top,
                right: r.right - clip.left,
                bottom: r.bottom - clip.top,
            };
            let (_, shapes) = self.measure();
            let t = theme();
            for shape in &shapes {
                match shape {
                    Shape::Line(r) => fill(mem, shift(r), t.accent),
                    Shape::Label(r, text) => {
                        let r = shift(r);
                        round_rect(mem, r, self.s(5), t.bg, Some(t.border));
                        draw_text(mem, self.font, t.text, text, r, DT_CENTER | DT_VCENTER);
                    }
                }
            }
            let _ = BitBlt(dc, clip.left, clip.top, cw, ch, Some(mem), 0, 0, SRCCOPY);
            SelectObject(mem, old);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(mem);
        }
    }

    /// Copies the current measurement and closes.
    fn copy(&self) {
        let ((w, h), _) = self.measure();
        let text = format!("{w} × {h}");
        set_clipboard_text(self.hwnd, &text);
        crate::notify("Screen Ruler", &format!("Copied {text} px"));
        close();
    }

    fn nudge(&mut self, dx: i32, dy: i32) {
        unsafe {
            let mut p = POINT::default();
            let _ = GetCursorPos(&mut p);
            let _ = SetCursorPos(p.x + dx, p.y + dy); // the WM_MOUSEMOVE that follows updates
        }
    }
}

unsafe extern "system" fn ruler_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(r) = RULER.load(Ordering::Relaxed).as_mut() else {
        return DefWindowProcW(hwnd, msg, wp, lp);
    };
    let point = || POINT {
        x: (lp.0 & 0xFFFF) as i16 as i32,
        y: (lp.0 >> 16 & 0xFFFF) as i16 as i32,
    };
    match msg {
        WM_ERASEBKGND => return LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            r.paint(dc, ps.rcPaint);
            let _ = EndPaint(hwnd, &ps);
        }
        WM_MOUSEMOVE => {
            let p = point();
            if p != r.cursor {
                r.cursor = p;
                if let Some(a) = r.anchor {
                    r.dragging |= (p.x - a.x).abs() > DRAG || (p.y - a.y).abs() > DRAG;
                }
                r.update();
            }
        }
        WM_LBUTTONDOWN => {
            r.anchor = Some(point());
            r.dragging = false;
            SetCapture(hwnd);
        }
        WM_LBUTTONUP if r.anchor.is_some() => {
            let _ = ReleaseCapture();
            r.cursor = point();
            r.copy();
        }
        WM_RBUTTONUP => close(),
        WM_KEYDOWN => match wp.0 as u16 {
            k if k == VK_ESCAPE.0 => close(),
            k if k == VK_RETURN.0 || k == VK_SPACE.0 => r.copy(),
            k if k == VK_LEFT.0 => r.nudge(-1, 0),
            k if k == VK_RIGHT.0 => r.nudge(1, 0),
            k if k == VK_UP.0 => r.nudge(0, -1),
            k if k == VK_DOWN.0 => r.nudge(0, 1),
            _ => {}
        },
        WM_ACTIVATE if wp.0 & 0xFFFF != 0 => {
            r.activated = true;
            r.update();
        }
        WM_ACTIVATE if r.activated => close(), // clicked into another window
        WM_NCDESTROY => {
            let ptr = RULER.swap(std::ptr::null_mut(), Ordering::Relaxed);
            if !ptr.is_null() {
                let r = Box::from_raw(ptr);
                let _ = DeleteObject(r.font.into());
            }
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
    fn span_stops_at_edges() {
        // 10x6 white canvas with a 4x2 grey box at (3..7, 2..4).
        let (w, h) = (10, 6);
        let mut px = vec![0x00FF_FFFFu32; (w * h) as usize];
        for y in 2..4 {
            for x in 3..7 {
                px[(y * w + x) as usize] = 0x0080_8080;
            }
        }
        assert_eq!(span(&px, w, h, 4, 2, 10), (3, 6, 2, 3), "inside the box");
        assert_eq!(
            span(&px, w, h, 0, 0, 10),
            (0, 9, 0, 5),
            "row 0 and column 0 are all white"
        );
        assert_eq!(span(&px, w, h, 4, 0, 10), (0, 9, 0, 1), "stops above the box");
        // A big tolerance swallows the box.
        assert_eq!(span(&px, w, h, 4, 0, 200), (0, 9, 0, 5));
    }
}
