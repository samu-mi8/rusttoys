//! Screen Ruler: measures things on screen, in physical pixels or in DIPs.
//!
//! The hotkey freezes every monitor. Hovering shows the span of similar colour around
//! the cursor (where the nearest edges are, left/right and up/down) as width × height;
//! dragging measures a rectangle instead. `S` (or holding `Ctrl`) switches to spacing:
//! the distance from the object under the cursor to the next edge on each side. `U`
//! toggles pixels and DIPs (pixels at 96 DPI, using the scale of the monitor under the
//! cursor). A click, or releasing the drag, copies the measurement. `P` pins it: a small
//! always-on-top, click-through copy of the guides stays on screen after the ruler
//! closes, until `Esc` is pressed with the mouse over it or the hotkey is pressed again.
//! Arrow keys move the cursor by one pixel; `Esc` or a right click cancels.
//!
//! The frozen screenshot exists only while the ruler is open; pinned guides are small
//! windows, plus a keyboard hook (watching for `Esc` over a guide) only while any exists.
//!
//! The guides use the theme's accent colour, the labels its background and text.

use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::Mutex;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, EndPaint, GetDC,
    GetMonitorInfoW, InvalidateRect, MonitorFromPoint, ReleaseDC, SelectObject, SetBkMode, DT_CENTER,
    DT_VCENTER, FW_NORMAL, FW_SEMIBOLD, HDC, HFONT, MONITORINFO, MONITOR_DEFAULTTONEAREST, PAINTSTRUCT,
    SRCCOPY, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, VK_CONTROL, VK_DOWN, VK_ESCAPE, VK_LEFT, VK_RETURN, VK_RIGHT,
    VK_SPACE, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, GetSystemMetrics, GetWindowLongPtrW,
    LoadCursorW, PostMessageW, RegisterClassExW, SetCursorPos, SetForegroundWindow,
    SetLayeredWindowAttributes, SetWindowLongPtrW, SetWindowPos, ShowWindow, GWLP_USERDATA, HWND_TOPMOST,
    IDC_CROSS, LWA_COLORKEY, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    SWP_SHOWWINDOW, SW_SHOWNOACTIVATE, WM_ACTIVATE, WM_APP, WM_ERASEBKGND, WM_KEYDOWN, WM_KEYUP,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCDESTROY, WM_PAINT, WM_RBUTTONUP, WNDCLASSEXW,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use super::Module;
use crate::config::Config;
use crate::keys::{HookThread, KeyEvent};
use crate::ui::{draw_text, fill, font, round_rect, text_width, theme, ScreenShot};
use crate::util::{rgb, scale, set_clipboard_text};

const CLASS: PCWSTR = w!("RustToysScreenRuler");
const PIN_CLASS: PCWSTR = w!("RustToysScreenRulerPin");
/// Length of the ticks at the ends of a measurement, at 96 DPI.
const TICK: i32 = 6;
/// Moving this far with the button down turns a click into a drag.
const DRAG: i32 = 3;
/// Transparent colour of the pinned guides' windows (never drawn otherwise).
const PIN_KEY: COLORREF = rgb(255, 0, 254);
/// Posted to a pinned guide by the keyboard hook: remove every pin.
const WM_APP_UNPIN: u32 = WM_APP + 1;
const HINT: &str = "S  spacing   ·   U  px / dip   ·   P  pin   ·   Esc  close";

/// `screen_ruler.units`, changed with `U` (and saved).
static DIP: AtomicBool = AtomicBool::new(false);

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
        cfg.set_default("screen_ruler.units", Units::Px.id());
    }
    fn options(&self) -> &'static [crate::modules::OptionSpec] {
        use crate::modules::OptionSpec as O;
        const OPTIONS: &[O] = &[
            O::int(
                "tolerance",
                "Edge tolerance",
                "0-255: how different a colour must be to count as an edge",
                0,
                255,
                5,
            ),
            O::choice(
                "units",
                "Units",
                "Physical pixels, or device-independent pixels on scaled monitors",
                &[("px", "Pixels"), ("dip", "DIPs")],
            ),
        ];
        OPTIONS
    }
    fn enable(&mut self, cfg: &Config) {
        self.tolerance = cfg.usize("screen_ruler.tolerance", 30).min(255) as u8;
        DIP.store(
            Units::parse(&cfg.str("screen_ruler.units", "px")) == Units::Dip,
            Ordering::Relaxed,
        );
        unsafe {
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(ruler_proc),
                hInstance: hinst.into(),
                hCursor: LoadCursorW(None, IDC_CROSS).unwrap_or_default(),
                lpszClassName: CLASS,
                ..Default::default()
            };
            RegisterClassExW(&wc);
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(pin_proc),
                hInstance: hinst.into(),
                lpszClassName: PIN_CLASS,
                ..Default::default()
            };
            RegisterClassExW(&wc);
        }
    }
    fn disable(&mut self) {
        close();
        remove_pins();
    }
    /// A second press closes the ruler; with the ruler closed and guides pinned, the
    /// hotkey removes the guides.
    fn activate(&mut self) {
        if !RULER.load(Ordering::Relaxed).is_null() {
            close();
        } else if has_pins() {
            remove_pins();
        } else {
            open(self.tolerance);
        }
    }
    fn in_tray(&self) -> bool {
        true
    }
}

// ---------------------------------------------------------------------------
// Measuring (pure, unit-tested)

/// Whether two `0x00RRGGBB` pixels differ by at most `tolerance` in every channel.
fn similar(a: u32, b: u32, tolerance: u8) -> bool {
    (0..3).all(|i| ((a >> (i * 8)) & 0xFF).abs_diff((b >> (i * 8)) & 0xFF) <= tolerance as u32)
}

/// From `(x, y)`, steps by `(dx, dy)` while the pixels stay similar to the one at
/// `(x, y)`; returns the last similar pixel.
#[allow(clippy::too_many_arguments)]
fn walk(px: &[u32], w: i32, h: i32, x: i32, y: i32, dx: i32, dy: i32, tolerance: u8) -> (i32, i32) {
    let at = |x: i32, y: i32| px[(y * w + x) as usize];
    let start = at(x, y);
    let (mut x, mut y) = (x, y);
    loop {
        let (nx, ny) = (x + dx, y + dy);
        if nx < 0 || ny < 0 || nx >= w || ny >= h || !similar(at(nx, ny), start, tolerance) {
            return (x, y);
        }
        (x, y) = (nx, ny);
    }
}

/// Bounds of the run of pixels similar to the one at `(x, y)`, along its row and column:
/// `(left, right, top, bottom)`, inclusive.
fn span(px: &[u32], w: i32, h: i32, x: i32, y: i32, tolerance: u8) -> (i32, i32, i32, i32) {
    (
        walk(px, w, h, x, y, -1, 0, tolerance).0,
        walk(px, w, h, x, y, 1, 0, tolerance).0,
        walk(px, w, h, x, y, 0, -1, tolerance).1,
        walk(px, w, h, x, y, 0, 1, tolerance).1,
    )
}

/// Spacing around the object under a point: the object's run (as [`span`]) and, on each
/// side, the run of the gap that follows it up to the next edge (inclusive pixel
/// coordinates, `None` when the object touches the side of the screen).
#[derive(Debug, PartialEq)]
struct Gaps {
    object: (i32, i32, i32, i32),
    left: Option<(i32, i32)>,
    right: Option<(i32, i32)>,
    up: Option<(i32, i32)>,
    down: Option<(i32, i32)>,
}

fn gaps(px: &[u32], w: i32, h: i32, x: i32, y: i32, tolerance: u8) -> Gaps {
    let (l, r, t, b) = span(px, w, h, x, y, tolerance);
    Gaps {
        object: (l, r, t, b),
        left: (l > 0).then(|| (walk(px, w, h, l - 1, y, -1, 0, tolerance).0, l - 1)),
        right: (r < w - 1).then(|| (r + 1, walk(px, w, h, r + 1, y, 1, 0, tolerance).0)),
        up: (t > 0).then(|| (walk(px, w, h, x, t - 1, 0, -1, tolerance).1, t - 1)),
        down: (b < h - 1).then(|| (b + 1, walk(px, w, h, x, b + 1, 0, 1, tolerance).1)),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Units {
    Px,
    /// Device-independent pixels: physical pixels × 96 / the monitor's DPI.
    Dip,
}

impl Units {
    fn parse(s: &str) -> Self {
        if s.trim().eq_ignore_ascii_case("dip") {
            Units::Dip
        } else {
            Units::Px
        }
    }
    fn id(self) -> &'static str {
        match self {
            Units::Px => "px",
            Units::Dip => "dip",
        }
    }
    fn current() -> Self {
        if DIP.load(Ordering::Relaxed) {
            Units::Dip
        } else {
            Units::Px
        }
    }
}

/// A length of `px` physical pixels on a monitor at `dpi`: `"120"`, or in DIPs with at
/// most one decimal (`"25.6"`, `"96"`).
fn length_text(px: i32, dpi: u32, units: Units) -> String {
    match units {
        Units::Px => px.to_string(),
        Units::Dip => {
            let s = format!("{:.1}", px as f64 * 96.0 / dpi.max(1) as f64);
            s.strip_suffix(".0").map(str::to_string).unwrap_or(s)
        }
    }
}

/// The Windows scale of a DPI, in percent (120 → 125).
fn scale_percent(dpi: u32) -> u32 {
    (dpi * 100 + 48) / 96
}

/// `"120 × 32"`: what is copied.
fn size_text(w: i32, h: i32, dpi: u32, units: Units) -> String {
    format!("{} × {}", length_text(w, dpi, units), length_text(h, dpi, units))
}

/// `"120 × 32 px"` or `"96 × 25.6 dip @125%"`: what the label shows.
fn size_label(w: i32, h: i32, dpi: u32, units: Units) -> String {
    match units {
        Units::Px => format!("{} px", size_text(w, h, dpi, units)),
        Units::Dip => format!("{} dip @{}%", size_text(w, h, dpi, units), scale_percent(dpi)),
    }
}

/// The smallest rectangle covering all of `rects`, grown by `margin`.
fn bounds(rects: &[RECT], margin: i32) -> Option<RECT> {
    let first = *rects.first()?;
    let r = rects.iter().fold(first, |a, r| RECT {
        left: a.left.min(r.left),
        top: a.top.min(r.top),
        right: a.right.max(r.right),
        bottom: a.bottom.max(r.bottom),
    });
    Some(RECT {
        left: r.left - margin,
        top: r.top - margin,
        right: r.right + margin,
        bottom: r.bottom + margin,
    })
}

fn offset(r: &RECT, dx: i32, dy: i32) -> RECT {
    RECT {
        left: r.left + dx,
        top: r.top + dy,
        right: r.right + dx,
        bottom: r.bottom + dy,
    }
}

// ---------------------------------------------------------------------------
// The ruler

struct Ruler {
    hwnd: HWND,
    shot: ScreenShot,
    /// Screen position of the window's (and the screenshot's) top-left corner.
    origin: POINT,
    tolerance: u8,
    cursor: POINT,
    /// Where the left button went down.
    anchor: Option<POINT>,
    dragging: bool,
    /// `S`: spacing mode (also while `Ctrl` is held).
    spacing: bool,
    font: HFONT,
    hint_font: HFONT,
    /// The key hint at the top of the monitor the ruler opened on.
    hint: RECT,
    dpi: u32,
    activated: bool,
    /// Areas painted for the last measurement, to repaint when it changes.
    drawn: Vec<RECT>,
}

static RULER: AtomicPtr<Ruler> = AtomicPtr::new(std::ptr::null_mut());

/// One thing drawn over the frozen screen (or in a pinned guide).
#[derive(Clone)]
enum Shape {
    Line(RECT),
    Label(RECT, String),
}

impl Shape {
    fn rect(&self) -> RECT {
        match self {
            Shape::Line(r) | Shape::Label(r, _) => *r,
        }
    }
}

/// What the cursor measures now.
struct Measurement {
    shapes: Vec<Shape>,
    /// Copied to the clipboard (`120 × 32`, `left 12, right 40, ...`).
    copy: String,
    units: Units,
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
            origin,
            tolerance,
            cursor: POINT {
                x: cursor.x - origin.x,
                y: cursor.y - origin.y,
            },
            anchor: None,
            dragging: false,
            spacing: false,
            font: HFONT::default(),
            hint_font: HFONT::default(),
            hint: RECT::default(),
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
        r.hint_font = font(12, FW_NORMAL.0, w!("Segoe UI"), r.dpi);
        r.hint = r.hint_rect(cursor);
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

    /// Top centre of the work area of the monitor at `screen` (a screen point), in window
    /// coordinates.
    fn hint_rect(&self, screen: POINT) -> RECT {
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let work = unsafe {
            let _ = GetMonitorInfoW(MonitorFromPoint(screen, MONITOR_DEFAULTTONEAREST), &mut info);
            offset(&info.rcWork, -self.origin.x, -self.origin.y)
        };
        let tw = unsafe {
            let dc = GetDC(Some(self.hwnd));
            let tw = text_width(dc, self.hint_font, HINT);
            ReleaseDC(Some(self.hwnd), dc);
            tw
        };
        let (w, h) = (tw + self.s(24), self.s(26));
        let left = (work.left + work.right - w) / 2;
        let top = work.top + self.s(16);
        RECT {
            left,
            top,
            right: left + w,
            bottom: top + h,
        }
    }

    /// The DPI of the monitor under the cursor.
    fn monitor_dpi(&self) -> u32 {
        let p = POINT {
            x: self.cursor.x + self.origin.x,
            y: self.cursor.y + self.origin.y,
        };
        let (mut dx, mut dy) = (96, 96);
        unsafe {
            let _ = GetDpiForMonitor(
                MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST),
                MDT_EFFECTIVE_DPI,
                &mut dx,
                &mut dy,
            );
        }
        dx.max(96)
    }

    fn spacing_active(&self) -> bool {
        self.spacing || unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0
    }

    fn text_size(&self, text: &str) -> (i32, i32) {
        let tw = unsafe {
            let dc = GetDC(Some(self.hwnd));
            let tw = text_width(dc, self.font, text);
            ReleaseDC(Some(self.hwnd), dc);
            tw
        };
        (tw + self.s(16), self.s(26))
    }

    /// The main label: below-right of the cursor, flipped when it would leave the screen.
    fn cursor_label(&self, text: String) -> Shape {
        let c = self.cursor;
        let (lw, lh) = self.text_size(&text);
        let gap = self.s(18);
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
        Shape::Label(
            RECT {
                left: x,
                top: y,
                right: x + lw,
                bottom: y + lh,
            },
            text,
        )
    }

    /// A small label centred on `(x, y)`, kept on screen.
    fn label_at(&self, text: String, x: i32, y: i32) -> Shape {
        let (lw, lh) = self.text_size(&text);
        let left = (x - lw / 2).clamp(0, (self.shot.width - lw).max(0));
        let top = (y - lh / 2).clamp(0, (self.shot.height - lh).max(0));
        Shape::Label(
            RECT {
                left,
                top,
                right: left + lw,
                bottom: top + lh,
            },
            text,
        )
    }

    /// A horizontal guide over `x0..=x1` on row `y` (or vertical, over rows `y0..=y1` of
    /// column `x`), with ticks at both ends.
    fn guide(&self, shapes: &mut Vec<Shape>, horizontal: bool, a: i32, b: i32, at: i32) {
        let t = self.s(TICK);
        let line = |a0: i32, a1: i32, b0: i32, b1: i32| {
            Shape::Line(if horizontal {
                RECT {
                    left: a0,
                    right: a1,
                    top: b0,
                    bottom: b1,
                }
            } else {
                RECT {
                    left: b0,
                    right: b1,
                    top: a0,
                    bottom: a1,
                }
            })
        };
        shapes.push(line(a, b + 1, at, at + 1));
        for end in [a, b] {
            shapes.push(line(end, end + 1, at - t, at + t + 1));
        }
    }

    /// The measurement under the cursor and the shapes that show it.
    fn measure(&self) -> Measurement {
        let c = self.cursor;
        let units = Units::current();
        let dpi = self.monitor_dpi();
        let mut shapes = Vec::new();
        if let Some(a) = self.anchor.filter(|_| self.dragging) {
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
            let (w, h) = (r - l + 1, b - top + 1);
            shapes.push(self.cursor_label(size_label(w, h, dpi, units)));
            return Measurement {
                shapes,
                copy: size_text(w, h, dpi, units),
                units,
            };
        }

        let (pw, ph) = (self.shot.width, self.shot.height);
        let (x, y) = (c.x.clamp(0, pw - 1), c.y.clamp(0, ph - 1));
        let px = self.shot.pixels();
        if self.spacing_active() {
            let g = gaps(px, pw, ph, x, y, self.tolerance);
            let (l, r, top, b) = g.object;
            let mut parts = Vec::new();
            let above = self.s(16);
            for (name, run, horizontal) in [
                ("left", g.left, true),
                ("right", g.right, true),
                ("top", g.up, false),
                ("bottom", g.down, false),
            ] {
                let Some((a, z)) = run else { continue };
                let at = if horizontal { y } else { x };
                self.guide(&mut shapes, horizontal, a, z, at);
                let text = length_text(z - a + 1, dpi, units);
                let mid = (a + z) / 2;
                shapes.push(if horizontal {
                    self.label_at(text.clone(), mid, y - above)
                } else {
                    self.label_at(text.clone(), x + above + self.s(8), mid)
                });
                parts.push(format!("{name} {text}"));
            }
            // The object itself, as a faint reference: its size in the main label.
            shapes.push(self.cursor_label(format!(
                "spacing  ·  {}",
                size_label(r - l + 1, b - top + 1, dpi, units)
            )));
            let copy = if parts.is_empty() {
                "no edges around".to_string()
            } else {
                parts.join(", ")
            };
            return Measurement { shapes, copy, units };
        }

        let (l, r, top, b) = span(px, pw, ph, x, y, self.tolerance);
        // A horizontal and a vertical line, with ticks at their ends.
        self.guide(&mut shapes, true, l, r, c.y);
        self.guide(&mut shapes, false, top, b, c.x);
        let (w, h) = (r - l + 1, b - top + 1);
        shapes.push(self.cursor_label(size_label(w, h, dpi, units)));
        Measurement {
            shapes,
            copy: size_text(w, h, dpi, units),
            units,
        }
    }

    /// Repaints what the last measurement covered and what the new one covers.
    fn update(&mut self) {
        let m = self.s(2);
        let now: Vec<RECT> = self
            .measure()
            .shapes
            .iter()
            .map(|s| {
                let r = s.rect();
                RECT {
                    left: r.left - m,
                    top: r.top - m,
                    right: r.right + m,
                    bottom: r.bottom + m,
                }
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
            let t = theme();
            let hint = offset(&self.hint, -clip.left, -clip.top);
            round_rect(mem, hint, self.s(13), t.bg, Some(t.border));
            draw_text(mem, self.hint_font, t.subtle, HINT, hint, DT_CENTER | DT_VCENTER);
            draw_shapes(
                mem,
                &self.measure().shapes,
                -clip.left,
                -clip.top,
                self.font,
                self.dpi,
            );
            let _ = BitBlt(dc, clip.left, clip.top, cw, ch, Some(mem), 0, 0, SRCCOPY);
            SelectObject(mem, old);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(mem);
        }
    }

    /// Copies the current measurement and closes.
    fn copy(&self) {
        let m = self.measure();
        set_clipboard_text(self.hwnd, &m.copy);
        crate::notify("Screen Ruler", &format!("Copied {} {}", m.copy, m.units.id()));
        close();
    }

    /// Leaves the current measurement on screen as a pinned guide.
    fn pin(&self) {
        let shapes = self.measure().shapes;
        let origin = self.origin;
        add_pin(shapes, origin, self.dpi);
    }

    fn nudge(&mut self, dx: i32, dy: i32) {
        unsafe {
            let mut p = POINT::default();
            let _ = GetCursorPos(&mut p);
            let _ = SetCursorPos(p.x + dx, p.y + dy); // the WM_MOUSEMOVE that follows updates
        }
    }
}

/// Draws guides and labels, moved by `(dx, dy)`.
fn draw_shapes(dc: HDC, shapes: &[Shape], dx: i32, dy: i32, font: HFONT, dpi: u32) {
    let t = theme();
    for shape in shapes {
        match shape {
            Shape::Line(r) => fill(dc, offset(r, dx, dy), t.accent),
            Shape::Label(r, text) => {
                let r = offset(r, dx, dy);
                round_rect(dc, r, scale(5, dpi), t.bg, Some(t.border));
                draw_text(dc, font, t.text, text, r, DT_CENTER | DT_VCENTER);
            }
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
            k if k == VK_CONTROL.0 => r.update(),
            k if k == b'S' as u16 => {
                r.spacing = !r.spacing;
                r.update();
            }
            k if k == b'U' as u16 => {
                let units = match Units::current() {
                    Units::Px => Units::Dip,
                    Units::Dip => Units::Px,
                };
                DIP.store(units == Units::Dip, Ordering::Relaxed);
                crate::set_option("screen_ruler.units", units.id());
                r.update();
            }
            k if k == b'P' as u16 && lp.0 & (1 << 30) == 0 => r.pin(),
            _ => {}
        },
        WM_KEYUP if wp.0 as u16 == VK_CONTROL.0 => r.update(),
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
                let _ = DeleteObject(r.hint_font.into());
            }
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}

// ---------------------------------------------------------------------------
// Pinned guides

/// A pinned guide: the shapes of a measurement, in its own window's coordinates.
struct Pin {
    shapes: Vec<Shape>,
    font: HFONT,
    dpi: u32,
}

/// Every pinned guide window and its screen rectangle (read by the keyboard hook).
static PINS: Mutex<Vec<(isize, RECT)>> = Mutex::new(Vec::new());
/// Watches for `Esc` over a guide; exists only while there are guides.
static PIN_HOOK: Mutex<Option<HookThread>> = Mutex::new(None);

fn pins() -> std::sync::MutexGuard<'static, Vec<(isize, RECT)>> {
    PINS.lock().unwrap_or_else(|e| e.into_inner())
}

fn has_pins() -> bool {
    !pins().is_empty()
}

/// `shapes` are in ruler coordinates, whose top-left corner is the screen point `origin`.
fn add_pin(shapes: Vec<Shape>, origin: POINT, dpi: u32) {
    let rects: Vec<RECT> = shapes.iter().map(Shape::rect).collect();
    let Some(area) = bounds(&rects, scale(2, dpi)) else {
        return;
    };
    let screen = offset(&area, origin.x, origin.y);
    let pin = Box::new(Pin {
        shapes: shapes
            .into_iter()
            .map(|s| match s {
                Shape::Line(r) => Shape::Line(offset(&r, -area.left, -area.top)),
                Shape::Label(r, t) => Shape::Label(offset(&r, -area.left, -area.top), t),
            })
            .collect(),
        font: font(13, FW_SEMIBOLD.0, w!("Segoe UI"), dpi),
        dpi,
    });
    unsafe {
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            PIN_CLASS,
            w!("RustToys Screen Ruler guide"),
            WS_POPUP,
            screen.left,
            screen.top,
            screen.right - screen.left,
            screen.bottom - screen.top,
            None,
            None,
            Some(GetModuleHandleW(None).unwrap_or_default().into()),
            None,
        ) else {
            let _ = DeleteObject(pin.font.into());
            return;
        };
        let _ = SetLayeredWindowAttributes(hwnd, PIN_KEY, 0, LWA_COLORKEY);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(pin) as isize);
        pins().push((hwnd.0 as isize, screen));
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    let mut hook = PIN_HOOK.lock().unwrap_or_else(|e| e.into_inner());
    if hook.is_none() {
        *hook = HookThread::start(on_pin_key, || {}, || {});
    }
}

/// Removes every pinned guide.
fn remove_pins() {
    // The hook goes first, without holding `PINS`, which its handler locks.
    let hook = PIN_HOOK.lock().unwrap_or_else(|e| e.into_inner()).take();
    drop(hook);
    let list = std::mem::take(&mut *pins());
    for (hwnd, _) in list {
        unsafe {
            let _ = DestroyWindow(HWND(hwnd as *mut _));
        }
    }
}

/// On the hook thread: `Esc` with the mouse over a guide removes the guides (and is not
/// passed on); anywhere else it is left alone.
fn on_pin_key(ev: KeyEvent) -> bool {
    if ev.vk != VK_ESCAPE.0 || !ev.down {
        return false;
    }
    let mut p = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut p);
    }
    let target = pins()
        .iter()
        .find(|(_, r)| crate::ui::contains(r, p.x, p.y))
        .map(|&(h, _)| h);
    match target {
        Some(hwnd) => unsafe {
            let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_APP_UNPIN, WPARAM(0), LPARAM(0));
            true
        },
        None => false,
    }
}

unsafe extern "system" fn pin_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let pin = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Pin;
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            fill(dc, ps.rcPaint, PIN_KEY);
            if let Some(p) = pin.as_ref() {
                SetBkMode(dc, TRANSPARENT);
                draw_shapes(dc, &p.shapes, 0, 0, p.font, p.dpi);
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_APP_UNPIN => {
            remove_pins(); // destroys this window too
            LRESULT(0)
        }
        WM_NCDESTROY => {
            if !pin.is_null() {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let p = Box::from_raw(pin);
                let _ = DeleteObject(p.font.into());
            }
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 10x6 white canvas with a 4x2 grey box at (3..7, 2..4).
    fn canvas() -> (Vec<u32>, i32, i32) {
        let (w, h) = (10, 6);
        let mut px = vec![0x00FF_FFFFu32; (w * h) as usize];
        for y in 2..4 {
            for x in 3..7 {
                px[(y * w + x) as usize] = 0x0080_8080;
            }
        }
        (px, w, h)
    }

    #[test]
    fn span_stops_at_edges() {
        let (px, w, h) = canvas();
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

    #[test]
    fn gaps_reach_the_next_edges() {
        // 20x10 white, a grey box (5..9, 3..6) and black bars at x = 14 and y = 8.
        let (w, h) = (20, 10);
        let mut px = vec![0x00FF_FFFFu32; (w * h) as usize];
        for y in 0..h {
            px[(y * w + 14) as usize] = 0;
        }
        for x in 0..w {
            px[(8 * w + x) as usize] = 0;
        }
        for y in 3..6 {
            for x in 5..9 {
                px[(y * w + x) as usize] = 0x0080_8080;
            }
        }
        let g = gaps(&px, w, h, 6, 4, 10);
        assert_eq!(g.object, (5, 8, 3, 5));
        assert_eq!(g.left, Some((0, 4)), "white up to the screen edge");
        assert_eq!(g.right, Some((9, 13)), "stops before the bar at x = 14");
        assert_eq!(g.up, Some((0, 2)));
        assert_eq!(g.down, Some((6, 7)), "stops before the bar at y = 8");

        // The object touches the screen edges: no gap there.
        let g = gaps(&px, w, h, 0, 0, 10);
        assert_eq!(g.object, (0, 13, 0, 7));
        assert_eq!((g.left, g.up), (None, None));
        assert_eq!(g.right, Some((14, 14)), "the one-pixel bar");
    }

    #[test]
    fn lengths_in_pixels_and_dips() {
        assert_eq!(length_text(120, 120, Units::Px), "120");
        assert_eq!(length_text(120, 120, Units::Dip), "96");
        assert_eq!(length_text(32, 120, Units::Dip), "25.6");
        assert_eq!(length_text(100, 144, Units::Dip), "66.7");
        assert_eq!(length_text(7, 96, Units::Dip), "7");
        assert_eq!(scale_percent(96), 100);
        assert_eq!(scale_percent(120), 125);
        assert_eq!(scale_percent(144), 150);
        assert_eq!(scale_percent(168), 175);
        assert_eq!(size_label(120, 32, 120, Units::Px), "120 × 32 px");
        assert_eq!(size_label(120, 32, 120, Units::Dip), "96 × 25.6 dip @125%");
        assert_eq!(size_text(120, 32, 120, Units::Dip), "96 × 25.6");
        assert_eq!(Units::parse(" DIP "), Units::Dip);
        assert_eq!(Units::parse("whatever"), Units::Px);
    }

    #[test]
    fn bounds_cover_every_shape() {
        let r = |l, t, r, b| RECT {
            left: l,
            top: t,
            right: r,
            bottom: b,
        };
        let b = bounds(&[r(10, 10, 20, 11), r(15, 0, 16, 30)], 2).unwrap();
        assert_eq!((b.left, b.top, b.right, b.bottom), (8, -2, 22, 32));
        assert!(bounds(&[], 2).is_none());
    }
}
