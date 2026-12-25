//! Mouse Highlighter: while switched on with its hotkey, every click shows a coloured
//! circle under the cursor (yellow for the left button, blue for the right) that follows
//! the mouse while the button is held and fades out on release. Handy for
//! presentations, screen recordings and remote support.
//!
//! Optionally a spotlight stays on the cursor the whole time highlighting is on: a soft
//! `ring` (a small layered window prepared once per DPI and only moved) or `dim` (the
//! whole desktop darkened except a circle around the cursor, one layered window spanning
//! the virtual screen where each move redraws and presents only the squares around the
//! old and the new hole).
//!
//! The low-level mouse hook exists only while highlighting is on, and the fade timer only
//! while a circle is fading. Cursor moves for the spotlight are coalesced into one posted
//! message, so a burst of hook events costs one redraw and nothing runs while the mouse
//! is still. Off, the module holds nothing.

use std::sync::atomic::{AtomicPtr, Ordering};
use std::time::{Duration, Instant};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, MonitorFromPoint, SelectObject,
    AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, HBITMAP,
    HDC, HGDIOBJ, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, GetSystemMetrics,
    KillTimer, PostMessageW, RegisterClassExW, SetTimer, SetWindowPos, SetWindowsHookExW, ShowWindow,
    UnhookWindowsHookEx, UpdateLayeredWindow, UpdateLayeredWindowIndirect, HHOOK, HWND_TOPMOST,
    MSLLHOOKSTRUCT, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SW_HIDE, SW_SHOWNOACTIVATE,
    ULW_ALPHA, UPDATELAYEREDWINDOWINFO, WH_MOUSE_LL, WM_APP, WM_DISPLAYCHANGE, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use super::Module;
use crate::config::Config;
use crate::util::scale;

const CLASS: PCWSTR = w!("RustToysMouseHighlighter");
const FADE_TIMER: usize = 1;
const FADE: Duration = Duration::from_millis(350);
/// Posted by the hook to the spotlight window: "the cursor moved, follow it".
const WM_SPOT_MOVE: u32 = WM_APP + 1;
/// Soft edge of the dimmed spotlight's hole, in pixels at 96 DPI.
const FEATHER: i32 = 6;

/// The always-on spotlight around the cursor.
#[derive(Clone, Copy, Debug, PartialEq)]
enum SpotMode {
    Off,
    Ring,
    Dim,
}

impl SpotMode {
    fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "ring" => SpotMode::Ring,
            "dim" => SpotMode::Dim,
            _ => SpotMode::Off,
        }
    }
}

#[derive(Clone, Copy)]
struct Options {
    radius: i32,
    left: (u8, u8, u8),
    right: (u8, u8, u8),
    /// 0-255.
    opacity: u8,
    spotlight: SpotMode,
    /// At 96 DPI.
    spot_radius: i32,
    /// 0-255.
    spot_opacity: u8,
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
        cfg.set_default("mouse_highlighter.spotlight", "off");
        cfg.set_default("mouse_highlighter.spotlight_radius", 80);
        cfg.set_default("mouse_highlighter.spotlight_opacity", 45);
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
            O::choice(
                "spotlight",
                "Spotlight",
                "Always on the cursor while highlighting is on",
                &[("off", "Off"), ("ring", "Ring"), ("dim", "Dim the screen")],
            ),
            O::int(
                "spotlight_radius",
                "Spotlight radius",
                "In pixels at 100%",
                20,
                400,
                10,
            ),
            O::int(
                "spotlight_opacity",
                "Spotlight opacity",
                "Percent: the ring, or how dark the screen gets",
                10,
                90,
                5,
            ),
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
            spotlight: SpotMode::parse(&cfg.str("mouse_highlighter.spotlight", "off")),
            spot_radius: cfg.usize("mouse_highlighter.spotlight_radius", 80).clamp(20, 400) as i32,
            spot_opacity: (cfg.usize("mouse_highlighter.spotlight_opacity", 45).clamp(10, 90) * 255 / 100)
                as u8,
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

/// A 32-bit top-down DIB selected into a memory DC, for `UpdateLayeredWindow`.
struct Surface {
    dc: HDC,
    dib: HBITMAP,
    old: HGDIOBJ,
    pixels: *mut u32,
    width: i32,
    height: i32,
}

impl Surface {
    fn new(width: i32, height: i32) -> Option<Self> {
        if width <= 0 || height <= 0 {
            return None;
        }
        unsafe {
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
            let dib = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
            let dc = CreateCompatibleDC(None);
            let old = SelectObject(dc, dib.into());
            Some(Self {
                dc,
                dib,
                old,
                pixels: bits as *mut u32,
                width,
                height,
            })
        }
    }

    fn pixels(&mut self) -> &mut [u32] {
        unsafe { std::slice::from_raw_parts_mut(self.pixels, (self.width * self.height) as usize) }
    }

    /// Puts the whole surface on `hwnd` at `dst` (`dirty`: only that part changed).
    fn present(&self, hwnd: HWND, dst: POINT, alpha: u8, dirty: Option<&RECT>) {
        let size = SIZE {
            cx: self.width,
            cy: self.height,
        };
        let src = POINT::default();
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: alpha,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        unsafe {
            match dirty {
                Some(d) => {
                    let info = UPDATELAYEREDWINDOWINFO {
                        cbSize: size_of::<UPDATELAYEREDWINDOWINFO>() as u32,
                        hdcDst: HDC::default(),
                        pptDst: &dst,
                        psize: &size,
                        hdcSrc: self.dc,
                        pptSrc: &src,
                        crKey: COLORREF(0),
                        pblend: &blend,
                        dwFlags: ULW_ALPHA,
                        prcDirty: d,
                    };
                    let _ = UpdateLayeredWindowIndirect(hwnd, &info);
                }
                None => {
                    let _ = UpdateLayeredWindow(
                        hwnd,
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
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.dib.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

fn dpi_at(pt: POINT) -> u32 {
    unsafe {
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let (mut dx, mut dy) = (96, 96);
        let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        dx
    }
}

fn virtual_screen() -> RECT {
    unsafe {
        let (x, y) = (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
        );
        RECT {
            left: x,
            top: y,
            right: x + GetSystemMetrics(SM_CXVIRTUALSCREEN),
            bottom: y + GetSystemMetrics(SM_CYVIRTUALSCREEN),
        }
    }
}

fn create_overlay() -> Option<HWND> {
    unsafe {
        CreateWindowExW(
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
            Some(GetModuleHandleW(None).unwrap_or_default().into()),
            None,
        )
        .ok()
    }
}

struct Highlight {
    options: Options,
    hook: HHOOK,
    hwnd: HWND,
    surface: Option<Surface>,
    /// DPI and colour the circle was drawn for.
    drawn: Option<(u32, (u8, u8, u8))>,
    pos: POINT,
    held: bool,
    fade_from: Option<Instant>,
    spot: Option<Spotlight>,
}

/// The hook callback has no user data, so it finds the state through this pointer
/// (set while highlighting is on; all access happens on the UI thread).
static STATE: AtomicPtr<Highlight> = AtomicPtr::new(std::ptr::null_mut());

fn start(options: Options) {
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let Some(hwnd) = create_overlay() else {
            return;
        };
        let Ok(hook) = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook), Some(hinst.into()), 0) else {
            let _ = DestroyWindow(hwnd);
            return;
        };
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let spot = Spotlight::open(&options, pt);
        let state = Box::into_raw(Box::new(Highlight {
            options,
            hook,
            hwnd,
            surface: None,
            drawn: None,
            pos: POINT::default(),
            held: false,
            fade_from: None,
            spot,
        }));
        STATE.store(state, Ordering::Relaxed);
        // A white blip under the cursor says "highlighting is on".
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
        // The surfaces and the spotlight are freed as `s` drops.
    }
}

impl Highlight {
    /// Draws the circle for the monitor under `pt` (only when DPI or colour changed).
    fn prepare(&mut self, pt: POINT, color: (u8, u8, u8)) -> bool {
        let dpi = dpi_at(pt);
        if self.drawn == Some((dpi, color)) {
            return true;
        }
        let radius = scale(self.options.radius, dpi);
        let size = 2 * radius + 4;
        if self.surface.as_ref().map(|s| s.width) != Some(size) {
            self.surface = Surface::new(size, size);
        }
        let Some(surface) = self.surface.as_mut() else {
            return false;
        };
        draw_disc(surface.pixels(), size, radius as f32, color, self.options.opacity);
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
            // Shown and raised above the spotlight, which is topmost too.
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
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
        let Some(surface) = self.surface.as_ref() else {
            return;
        };
        let half = surface.width / 2;
        let dst = POINT {
            x: self.pos.x - half,
            y: self.pos.y - half,
        };
        surface.present(self.hwnd, dst, alpha, None);
    }
}

// ---------------------------------------------------------------------------
// The always-on spotlight

struct Spotlight {
    mode: SpotMode,
    radius: i32,
    color: (u8, u8, u8),
    opacity: u8,
    hwnd: HWND,
    surface: Option<Surface>,
    /// Screen position of the surface's top-left pixel (dim: the virtual screen's).
    origin: POINT,
    /// Ring: DPI the bitmap was drawn for.
    dpi: u32,
    /// Dim: the area holding the hole, in surface coordinates, to restore on the next move.
    hole: Option<RECT>,
    /// Latest cursor position from the hook.
    pos: POINT,
    /// A `WM_SPOT_MOVE` is already queued.
    pending: bool,
}

impl Spotlight {
    fn open(options: &Options, pt: POINT) -> Option<Self> {
        if options.spotlight == SpotMode::Off {
            return None;
        }
        let hwnd = create_overlay()?;
        let mut spot = Spotlight {
            mode: options.spotlight,
            radius: options.spot_radius,
            color: options.left,
            opacity: options.spot_opacity,
            hwnd,
            surface: None,
            origin: POINT::default(),
            dpi: 0,
            hole: None,
            pos: pt,
            pending: false,
        };
        if spot.mode == SpotMode::Dim {
            spot.rebuild_dim();
        }
        spot.follow();
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        Some(spot)
    }

    /// Called from the hook: remembers the position and queues one redraw.
    fn queue(&mut self, pt: POINT) {
        self.pos = pt;
        if !self.pending {
            self.pending = true;
            unsafe {
                if PostMessageW(Some(self.hwnd), WM_SPOT_MOVE, WPARAM(0), LPARAM(0)).is_err() {
                    self.pending = false;
                }
            }
        }
    }

    fn follow(&mut self) {
        self.pending = false;
        match self.mode {
            SpotMode::Ring => self.follow_ring(),
            SpotMode::Dim => self.follow_dim(),
            SpotMode::Off => {}
        }
    }

    fn follow_ring(&mut self) {
        let dpi = dpi_at(self.pos);
        let redraw = dpi != self.dpi || self.surface.is_none();
        if redraw {
            let radius = scale(self.radius, dpi);
            let width = ring_width(radius);
            let size = ring_size(radius, width);
            self.surface = Surface::new(size, size);
            let Some(surface) = self.surface.as_mut() else {
                return;
            };
            draw_ring(
                surface.pixels(),
                size,
                radius as f32,
                width as f32,
                self.color,
                self.opacity,
            );
            self.dpi = dpi;
        }
        let Some(surface) = self.surface.as_ref() else {
            return;
        };
        let dst = centered(self.pos, surface.width);
        if redraw {
            surface.present(self.hwnd, dst, 255, None);
        } else {
            // Position only: the bitmap is already on the window.
            unsafe {
                let _ = SetWindowPos(
                    self.hwnd,
                    None,
                    dst.x,
                    dst.y,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
    }

    /// A dark surface covering the virtual screen (again after a display change).
    fn rebuild_dim(&mut self) {
        let vs = virtual_screen();
        self.origin = POINT {
            x: vs.left,
            y: vs.top,
        };
        self.surface = Surface::new(vs.right - vs.left, vs.bottom - vs.top);
        self.hole = None;
        let dark = (self.opacity as u32) << 24;
        if let Some(surface) = self.surface.as_mut() {
            surface.pixels().fill(dark);
            surface.present(self.hwnd, self.origin, 255, None);
        }
    }

    fn follow_dim(&mut self) {
        let dark = (self.opacity as u32) << 24;
        let dpi = dpi_at(self.pos);
        let radius = scale(self.radius, dpi);
        let feather = scale(FEATHER, dpi).max(1);
        let Some(surface) = self.surface.as_mut() else {
            return;
        };
        let (width, height) = (surface.width, surface.height);
        let local = POINT {
            x: self.pos.x - self.origin.x,
            y: self.pos.y - self.origin.y,
        };
        let area = hole_rect(local, radius + feather + 1, (width, height));
        let pixels = surface.pixels();
        let mut dirty = None;
        if let Some(old) = self.hole.take() {
            for y in old.top..old.bottom {
                let row = (y * width) as usize;
                pixels[row + old.left as usize..row + old.right as usize].fill(dark);
            }
            dirty = Some(old);
        }
        if let Some(a) = area {
            draw_hole(
                pixels,
                width,
                local,
                radius as f32,
                feather as f32,
                a,
                self.opacity,
            );
            dirty = Some(union(dirty, a));
        }
        self.hole = area;
        self.dpi = dpi;
        if let Some(d) = dirty {
            surface.present(self.hwnd, self.origin, 255, Some(&d));
        }
    }
}

impl Drop for Spotlight {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// Width of the ring's soft band for a ring of `radius` pixels.
fn ring_width(radius: i32) -> i32 {
    (radius / 5).max(3)
}

/// Side of the square bitmap holding a ring, with room for its soft falloff.
fn ring_size(radius: i32, width: i32) -> i32 {
    2 * (radius + 2 * width) + 2
}

/// Top-left corner that centres a `size`×`size` square on `p`.
fn centered(p: POINT, size: i32) -> POINT {
    POINT {
        x: p.x - size / 2,
        y: p.y - size / 2,
    }
}

/// The square of half-side `extent` around `c`, clipped to a `size` surface; `None`
/// when nothing of it is on the surface (the cursor is past its edge).
fn hole_rect(c: POINT, extent: i32, size: (i32, i32)) -> Option<RECT> {
    let r = RECT {
        left: (c.x - extent).max(0),
        top: (c.y - extent).max(0),
        right: (c.x + extent + 1).min(size.0),
        bottom: (c.y + extent + 1).min(size.1),
    };
    (r.left < r.right && r.top < r.bottom).then_some(r)
}

fn union(a: Option<RECT>, b: RECT) -> RECT {
    match a {
        None => b,
        Some(a) => RECT {
            left: a.left.min(b.left),
            top: a.top.min(b.top),
            right: a.right.max(b.right),
            bottom: a.bottom.max(b.bottom),
        },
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

/// A soft halo: strongest on the circle of `radius`, fading over about `width` pixels on
/// both sides, in premultiplied BGRA centred in a `size`×`size` bitmap.
fn draw_ring(pixels: &mut [u32], size: i32, radius: f32, width: f32, (r, g, b): (u8, u8, u8), opacity: u8) {
    let c = size as f32 / 2.0;
    let sigma = width / 2.0;
    for y in 0..size {
        for x in 0..size {
            let d = (x as f32 + 0.5 - c).hypot(y as f32 + 0.5 - c) - radius;
            let k = (-(d / sigma).powi(2) / 2.0).exp();
            let a = if k < 0.01 { 0.0 } else { k * opacity as f32 / 255.0 };
            let pm = |v: u8| (v as f32 * a) as u32;
            pixels[(y * size + x) as usize] = ((a * 255.0) as u32) << 24 | pm(r) << 16 | pm(g) << 8 | pm(b);
        }
    }
}

/// Punches a hole with a soft edge of `feather` pixels into a black layer of alpha
/// `dark`, inside `area` (surface `width` pixels wide).
fn draw_hole(pixels: &mut [u32], width: i32, c: POINT, r: f32, feather: f32, area: RECT, dark: u8) {
    let dark = dark as f32;
    for y in area.top..area.bottom {
        let dy = (y - c.y) as f32 + 0.5;
        let row = (y * width) as usize;
        for x in area.left..area.right {
            let dx = (x - c.x) as f32 + 0.5;
            let d = (dx * dx + dy * dy).sqrt() - r;
            // 0 inside, 1 outside, a linear ramp `feather` pixels wide on the circle.
            let t = (d / feather + 0.5).clamp(0.0, 1.0);
            pixels[row + x as usize] = ((t * dark) as u32) << 24;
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
                WM_MOUSEMOVE => {
                    if s.held {
                        s.pos = pt;
                        s.update(255);
                    }
                    if let Some(spot) = s.spot.as_mut() {
                        spot.queue(pt);
                    }
                }
                _ => {}
            }
        }
    }
    CallNextHookEx(None, code, wp, lp)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER if wp.0 == FADE_TIMER => {
            if let Some(s) = STATE.load(Ordering::Relaxed).as_mut() {
                s.fade_step();
            }
            LRESULT(0)
        }
        WM_SPOT_MOVE => {
            if let Some(spot) = STATE
                .load(Ordering::Relaxed)
                .as_mut()
                .and_then(|s| s.spot.as_mut())
            {
                spot.follow();
            }
            LRESULT(0)
        }
        WM_DISPLAYCHANGE => {
            if let Some(spot) = STATE
                .load(Ordering::Relaxed)
                .as_mut()
                .and_then(|s| s.spot.as_mut())
            {
                if spot.hwnd == hwnd && spot.mode == SpotMode::Dim {
                    spot.rebuild_dim();
                    spot.follow();
                }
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
    fn parses_hex_colours() {
        assert_eq!(parse_hex("#FFD60A"), Some((0xFF, 0xD6, 0x0A)));
        assert_eq!(parse_hex("3ba0ff"), Some((0x3B, 0xA0, 0xFF)));
        assert_eq!(parse_hex("#FFF"), None);
        assert_eq!(parse_hex("#GGGGGG"), None);
    }

    #[test]
    fn parses_spotlight_modes() {
        assert_eq!(SpotMode::parse("ring"), SpotMode::Ring);
        assert_eq!(SpotMode::parse(" DIM "), SpotMode::Dim);
        assert_eq!(SpotMode::parse("off"), SpotMode::Off);
        assert_eq!(SpotMode::parse("junk"), SpotMode::Off);
    }

    #[test]
    fn disc_is_solid_inside_and_clear_outside() {
        let size = 40;
        let mut px = vec![0u32; (size * size) as usize];
        draw_disc(&mut px, size, 18.0, (255, 0, 0), 255);
        assert_eq!(px[(20 * size + 20) as usize], 0xFFFF_0000, "centre is opaque red");
        assert_eq!(px[0], 0, "corner is transparent");
    }

    #[test]
    fn ring_is_strongest_on_its_circle() {
        let (radius, width) = (40, ring_width(40));
        let size = ring_size(radius, width);
        let mut px = vec![0u32; (size * size) as usize];
        draw_ring(&mut px, size, radius as f32, width as f32, (255, 255, 255), 200);
        let c = size / 2;
        let alpha = |x: i32, y: i32| px[(y * size + x) as usize] >> 24;
        assert_eq!(alpha(c, c), 0, "the centre stays clear");
        assert_eq!(alpha(0, 0), 0, "the corner stays clear");
        assert!(alpha(c + radius, c) > 150, "on the circle");
        assert!(alpha(c + radius, c) > alpha(c + radius - width, c));
        assert!(alpha(c + radius, c) > alpha(c + radius + width, c));
        assert_eq!(alpha(size - 1, c), 0, "the bitmap has room for the falloff");
        assert_eq!(
            centered(POINT { x: 100, y: 50 }, size),
            POINT {
                x: 100 - c,
                y: 50 - c
            }
        );
    }

    #[test]
    fn hole_rect_is_clamped_to_the_surface() {
        let size = (1000, 600);
        let r = hole_rect(POINT { x: 500, y: 300 }, 50, size).unwrap();
        assert_eq!((r.left, r.top, r.right, r.bottom), (450, 250, 551, 351));
        // Near the top-left corner (for example a monitor at a negative origin, mapped to
        // surface coordinates): clipped, never negative.
        let r = hole_rect(POINT { x: 10, y: -20 }, 50, size).unwrap();
        assert_eq!((r.left, r.top, r.right, r.bottom), (0, 0, 61, 31));
        let r = hole_rect(POINT { x: 990, y: 590 }, 50, size).unwrap();
        assert_eq!((r.right, r.bottom), (1000, 600));
        assert_eq!(
            hole_rect(POINT { x: -100, y: 300 }, 50, size),
            None,
            "off the surface"
        );
        assert_eq!(hole_rect(POINT { x: 500, y: 700 }, 50, size), None);
    }

    #[test]
    fn union_covers_both_rects() {
        let a = RECT {
            left: 0,
            top: 10,
            right: 20,
            bottom: 30,
        };
        let b = RECT {
            left: 15,
            top: 0,
            right: 40,
            bottom: 25,
        };
        let u = union(Some(a), b);
        assert_eq!((u.left, u.top, u.right, u.bottom), (0, 0, 40, 30));
        assert_eq!(union(None, b), b);
    }

    #[test]
    fn hole_is_clear_inside_and_dark_outside() {
        let w = 80;
        let mut px = vec![150u32 << 24; (w * w) as usize];
        let c = POINT { x: 40, y: 40 };
        let area = hole_rect(c, 30, (w, w)).unwrap();
        draw_hole(&mut px, w, c, 20.0, 4.0, area, 150);
        assert_eq!(px[(40 * w + 40) as usize], 0, "centre is see-through");
        assert_eq!(
            px[(40 * w + 69) as usize],
            150 << 24,
            "outside the edge stays dark"
        );
        assert_eq!(px[0], 150 << 24, "outside the area is untouched");
        let edge = px[(40 * w + 60) as usize] >> 24;
        assert!(edge > 0 && edge < 150, "the edge is soft");
    }
}
