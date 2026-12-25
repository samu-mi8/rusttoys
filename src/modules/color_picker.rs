//! Color Picker: the hotkey shows a magnifier that follows the cursor; a click copies
//! the colour under it (HEX by default, or RGB, HSL, HSV, CSS) to the clipboard.
//!
//! Low-level mouse and keyboard hooks exist only while picking, so the click and Esc
//! never reach the window underneath. Arrow keys nudge the cursor by one pixel.
//!
//! The last colours picked are kept in memory (forgotten when the module is switched
//! off) and shown as a strip of swatches: `Tab` walks through them, digits copy one.

use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::Mutex;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreateSolidBrush, DeleteDC,
    DeleteObject, DrawTextW, EndPaint, FillRect, GetDC, GetMonitorInfoW, GetPixel, MonitorFromPoint,
    ReleaseDC, SelectObject, SetBkMode, SetStretchBltMode, SetTextColor, StretchBlt, CLEARTYPE_QUALITY,
    CLIP_DEFAULT_PRECIS, COLORONCOLOR, DEFAULT_CHARSET, DRAW_TEXT_FORMAT, DT_LEFT, DT_NOPREFIX,
    DT_SINGLELINE, DT_VCENTER, FW_NORMAL, FW_SEMIBOLD, HDC, HFONT, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    OUT_DEFAULT_PRECIS, PAINTSTRUCT, SRCCOPY, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_DOWN, VK_ESCAPE, VK_LEFT, VK_RETURN, VK_RIGHT, VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, KillTimer,
    RegisterClassExW, SetCursorPos, SetLayeredWindowAttributes, SetTimer, SetWindowPos, SetWindowsHookExW,
    UnhookWindowsHookEx, HHOOK, HWND_TOPMOST, KBDLLHOOKSTRUCT, LWA_ALPHA, MSLLHOOKSTRUCT, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOZORDER, SWP_SHOWWINDOW, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_ERASEBKGND, WM_KEYDOWN,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCDESTROY, WM_PAINT, WM_RBUTTONDOWN, WM_RBUTTONUP,
    WM_SYSKEYDOWN, WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP,
};

use super::Module;
use crate::config::Config;
use crate::ui::text_width;
use crate::util::{rgb, scale, set_clipboard_text, utf16};

const CLASS: PCWSTR = w!("RustToysColorPicker");
/// Side of the sampled square, in screen pixels (odd, so there is a centre pixel).
const SAMPLE: i32 = 11;
const ZOOM: i32 = 12;
const PAD: i32 = 8;
const INFO_H: i32 = 48;
const OFFSET: i32 = 24;
/// Extra height for the history strip, when there is one.
const HISTORY_H: i32 = 14;
/// How many picked colours are remembered.
const HISTORY_MAX: usize = 10;

#[derive(PartialEq)]
enum Phase {
    Picking,
    /// A button went down; swallow its matching button-up before unhooking.
    WaitingUp {
        cancel: bool,
    },
    /// Colour copied; the magnifier shows a confirmation, then closes.
    Copied,
}

/// How a colour is copied (`color_picker.format`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Format {
    /// `#12ABFF`
    #[default]
    Hex,
    /// `18, 171, 255`
    Rgb,
    /// `hsl(201, 100%, 54%)`
    Hsl,
    /// `hsv(201, 93%, 100%)`
    Hsv,
    /// `rgb(18, 171, 255)`
    Css,
}

impl Format {
    fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "rgb" => Self::Rgb,
            "hsl" => Self::Hsl,
            "hsv" => Self::Hsv,
            "css" => Self::Css,
            _ => Self::Hex,
        }
    }

    pub fn apply(self, c: COLORREF) -> String {
        match self {
            Self::Hex => format_hex(c),
            Self::Rgb => {
                let (r, g, b) = channels(c);
                format!("{r}, {g}, {b}")
            }
            Self::Hsl => {
                let (h, s, l) = to_hsl(c);
                format!("hsl({h}, {s}%, {l}%)")
            }
            Self::Hsv => {
                let (h, s, v) = to_hsv(c);
                format!("hsv({h}, {s}%, {v}%)")
            }
            Self::Css => format_rgb(c),
        }
    }
}

struct Picker {
    hwnd: HWND,
    mouse_hook: Option<HHOOK>,
    key_hook: Option<HHOOK>,
    phase: Phase,
    cursor: POINT,
    color: COLORREF,
    format: Format,
    /// Colours picked before, newest first (a copy of [`HISTORY`]).
    history: Vec<COLORREF>,
    /// The history swatch chosen with `Tab`, shown and copied instead of the live colour.
    chosen: Option<usize>,
    dpi: u32,
    big: HFONT,
    small: HFONT,
}

impl Picker {
    /// The colour the magnifier shows and would copy.
    fn current(&self) -> COLORREF {
        self.chosen
            .and_then(|i| self.history.get(i).copied())
            .unwrap_or(self.color)
    }
}

/// The picker owns itself while active (hooks have no user data); dropped on
/// WM_NCDESTROY of its magnifier window.
static PICKER: AtomicPtr<Picker> = AtomicPtr::new(std::ptr::null_mut());

/// Colours picked while the module is on, newest first; in memory only.
static HISTORY: Mutex<Vec<COLORREF>> = Mutex::new(Vec::new());

/// Puts `c` at the front of `history`, without duplicates, keeping at most `HISTORY_MAX`.
fn remember(history: &mut Vec<COLORREF>, c: COLORREF) {
    history.retain(|&h| h != c);
    history.insert(0, c);
    history.truncate(HISTORY_MAX);
}

#[derive(Default)]
pub struct ColorPicker {
    format: Format,
}

impl Module for ColorPicker {
    fn id(&self) -> &'static str {
        "color_picker"
    }
    fn name(&self) -> &'static str {
        "Color Picker"
    }
    fn description(&self) -> &'static str {
        "Picks the colour of any pixel and copies it (HEX, RGB, HSL, HSV or CSS)"
    }
    fn glyph(&self) -> char {
        '\u{E790}' // Color
    }
    fn default_hotkey(&self) -> Option<&'static str> {
        Some("Win+Shift+C")
    }
    fn default_options(&self, cfg: &mut Config) {
        cfg.set_default("color_picker.format", "hex");
    }
    fn options(&self) -> &'static [crate::modules::OptionSpec] {
        use crate::modules::OptionSpec as O;
        const OPTIONS: &[O] = &[O::choice(
            "format",
            "Copied format",
            "What a click copies",
            &[
                ("hex", "HEX  #12ABFF"),
                ("rgb", "RGB  18, 171, 255"),
                ("css", "CSS  rgb(18, 171, 255)"),
                ("hsl", "HSL  hsl(201, 100%, 54%)"),
                ("hsv", "HSV  hsv(201, 93%, 100%)"),
            ],
        )];
        OPTIONS
    }
    /// Only the format changes: keep the colour history.
    fn reconfigure(&mut self, cfg: &Config) {
        self.format = Format::parse(&cfg.str("color_picker.format", "hex"));
    }
    fn enable(&mut self, cfg: &Config) {
        self.format = Format::parse(&cfg.str("color_picker.format", "hex"));
        unsafe {
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(magnifier_proc),
                hInstance: hinst.into(),
                lpszClassName: CLASS,
                ..Default::default()
            };
            RegisterClassExW(&wc);
        }
    }
    fn disable(&mut self) {
        finish();
        *HISTORY.lock().unwrap() = Vec::new();
    }
    /// A second press while picking cancels.
    fn activate(&mut self) {
        if PICKER.load(Ordering::Relaxed).is_null() {
            start(self.format);
        } else {
            finish();
        }
    }
    fn in_tray(&self) -> bool {
        true
    }
}

fn start(format: Format) {
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let mut cursor = POINT::default();
        let _ = GetCursorPos(&mut cursor);
        let picker = Box::into_raw(Box::new(Picker {
            hwnd: HWND::default(),
            mouse_hook: None,
            key_hook: None,
            phase: Phase::Picking,
            cursor,
            color: sample(cursor),
            format,
            history: HISTORY.lock().unwrap().clone(),
            chosen: None,
            dpi: 96,
            big: HFONT::default(),
            small: HFONT::default(),
        }));
        PICKER.store(picker, Ordering::Relaxed);
        let p = &mut *picker;

        // Layered (even if opaque) so screen captures without CAPTUREBLT skip it: the
        // magnifier never samples itself.
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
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
            PICKER.store(std::ptr::null_mut(), Ordering::Relaxed);
            drop(Box::from_raw(picker));
            return;
        };
        p.hwnd = hwnd;
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
        p.dpi = GetDpiForWindow(hwnd).max(96);
        let font = |px: i32, weight: u32| {
            CreateFontW(
                -scale(px, p.dpi),
                0,
                0,
                0,
                weight as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                0,
                w!("Segoe UI"),
            )
        };
        p.big = font(15, FW_SEMIBOLD.0);
        p.small = font(12, FW_NORMAL.0);

        p.mouse_hook = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), Some(hinst.into()), 0).ok();
        p.key_hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(key_proc), Some(hinst.into()), 0).ok();
        move_to(p, cursor);
    }
}

/// Removes the hooks and closes the magnifier; safe to call at any point.
fn finish() {
    let ptr = PICKER.load(Ordering::Relaxed);
    if ptr.is_null() {
        return;
    }
    unsafe {
        let p = &mut *ptr;
        unhook(p);
        // WM_NCDESTROY frees the picker.
        let _ = DestroyWindow(p.hwnd);
    }
}

fn unhook(p: &mut Picker) {
    unsafe {
        if let Some(h) = p.mouse_hook.take() {
            let _ = UnhookWindowsHookEx(h);
        }
        if let Some(h) = p.key_hook.take() {
            let _ = UnhookWindowsHookEx(h);
        }
    }
}

/// Colour of one screen pixel.
fn sample(pt: POINT) -> COLORREF {
    unsafe {
        let screen = GetDC(None);
        let dc = CreateCompatibleDC(Some(screen));
        let bmp = CreateCompatibleBitmap(screen, 1, 1);
        let old = SelectObject(dc, bmp.into());
        let _ = BitBlt(dc, 0, 0, 1, 1, Some(screen), pt.x, pt.y, SRCCOPY);
        let c = GetPixel(dc, 0, 0);
        SelectObject(dc, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(dc);
        ReleaseDC(None, screen);
        c
    }
}

fn channels(c: COLORREF) -> (u8, u8, u8) {
    (c.0 as u8, (c.0 >> 8) as u8, (c.0 >> 16) as u8)
}

pub fn format_hex(c: COLORREF) -> String {
    let (r, g, b) = channels(c);
    format!("#{r:02X}{g:02X}{b:02X}")
}

pub fn format_rgb(c: COLORREF) -> String {
    let (r, g, b) = channels(c);
    format!("rgb({r}, {g}, {b})")
}

/// `(hue in degrees, chroma in [0, 1], max, min)` of a colour, channels in [0, 1].
fn hue(c: COLORREF) -> (f64, f64, f64, f64) {
    let (r, g, b) = channels(c);
    let (r, g, b) = (r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    let h = if d == 0.0 {
        0.0
    } else if max == r {
        60.0 * ((g - b) / d).rem_euclid(6.0)
    } else if max == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    (h, d, max, min)
}

/// Rounded hue (0-359) and a fraction as a rounded percentage.
fn degrees_percent(h: f64, a: f64, b: f64) -> (u32, u32, u32) {
    let h = h.round() as u32 % 360;
    (h, (a * 100.0).round() as u32, (b * 100.0).round() as u32)
}

/// `(hue 0-359, saturation %, lightness %)`.
fn to_hsl(c: COLORREF) -> (u32, u32, u32) {
    let (h, d, max, min) = hue(c);
    let l = (max + min) / 2.0;
    let s = if d == 0.0 {
        0.0
    } else {
        d / (1.0 - (2.0 * l - 1.0).abs())
    };
    degrees_percent(h, s, l)
}

/// `(hue 0-359, saturation %, value %)`.
fn to_hsv(c: COLORREF) -> (u32, u32, u32) {
    let (h, d, max, _) = hue(c);
    let s = if max == 0.0 { 0.0 } else { d / max };
    degrees_percent(h, s, max)
}

fn size(p: &Picker) -> (i32, i32) {
    let w = SAMPLE * ZOOM + 2 * PAD;
    let history = if p.history.is_empty() { 0 } else { HISTORY_H };
    (scale(w, p.dpi), scale(w + INFO_H + history, p.dpi))
}

/// Updates the sample and moves the magnifier next to `pt`, flipping at screen edges.
fn move_to(p: &mut Picker, pt: POINT) {
    p.cursor = pt;
    p.color = sample(pt);
    p.chosen = None;
    unsafe {
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let _ = GetMonitorInfoW(MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST), &mut mi);
        let (w, h) = size(p);
        let off = scale(OFFSET, p.dpi);
        let mut x = pt.x + off;
        let mut y = pt.y + off;
        if x + w > mi.rcMonitor.right {
            x = pt.x - off - w;
        }
        if y + h > mi.rcMonitor.bottom {
            y = pt.y - off - h;
        }
        let _ = SetWindowPos(
            p.hwnd,
            Some(HWND_TOPMOST),
            x,
            y,
            w,
            h,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        paint_now(p);
    }
}

/// Copies the current colour and moves it to the front of the history.
fn copy(p: &mut Picker) {
    let c = p.current();
    set_clipboard_text(p.hwnd, &p.format.apply(c));
    let mut history = HISTORY.lock().unwrap();
    remember(&mut history, c);
    p.history = history.clone();
    p.chosen = None;
    p.color = c;
}

/// The next choice when walking through `n` history swatches with `Tab`: the cursor's
/// colour (`None`), then each swatch, then the cursor again.
fn step_choice(chosen: Option<usize>, n: usize, back: bool) -> Option<usize> {
    let pos = chosen.map_or(0, |i| i + 1);
    let next = (if back { pos + n } else { pos + 1 }) % (n + 1);
    next.checked_sub(1)
}

/// Chooses a history swatch (`None`: back to the colour under the cursor) and repaints.
fn choose(p: &mut Picker, chosen: Option<usize>) {
    p.chosen = chosen.filter(|&i| i < p.history.len());
    paint_now(p);
}

/// Shows "copied" briefly, then closes.
fn confirm(p: &mut Picker) {
    p.phase = Phase::Copied;
    unhook(p);
    // The first pick adds the history strip: make room for it.
    let (w, h) = size(p);
    unsafe {
        let _ = SetWindowPos(
            p.hwnd,
            None,
            0,
            0,
            w,
            h,
            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
    paint_now(p);
    unsafe {
        SetTimer(Some(p.hwnd), 1, 900, None);
    }
}

unsafe extern "system" fn mouse_proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(p) = PICKER.load(Ordering::Relaxed).as_mut() else {
        return CallNextHookEx(None, code, wp, lp);
    };
    if code < 0 {
        return CallNextHookEx(None, code, wp, lp);
    }
    let info = &*(lp.0 as *const MSLLHOOKSTRUCT);
    match (wp.0 as u32, &p.phase) {
        (WM_MOUSEMOVE, Phase::Picking) => move_to(p, info.pt),
        (WM_LBUTTONDOWN, Phase::Picking) => {
            p.cursor = info.pt;
            p.color = sample(info.pt);
            copy(p);
            p.phase = Phase::WaitingUp { cancel: false };
            return LRESULT(1);
        }
        (WM_RBUTTONDOWN, Phase::Picking) => {
            p.phase = Phase::WaitingUp { cancel: true };
            return LRESULT(1);
        }
        (WM_LBUTTONUP | WM_RBUTTONUP, Phase::WaitingUp { cancel }) => {
            if *cancel {
                finish();
            } else {
                confirm(p);
            }
            return LRESULT(1);
        }
        _ => {}
    }
    CallNextHookEx(None, code, wp, lp)
}

unsafe extern "system" fn key_proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(p) = PICKER.load(Ordering::Relaxed).as_mut() else {
        return CallNextHookEx(None, code, wp, lp);
    };
    let msg = wp.0 as u32;
    if code < 0 || p.phase != Phase::Picking || (msg != WM_KEYDOWN && msg != WM_SYSKEYDOWN) {
        return CallNextHookEx(None, code, wp, lp);
    }
    let vk = (*(lp.0 as *const KBDLLHOOKSTRUCT)).vkCode as u16;
    let nudge = |dx: i32, dy: i32, p: &mut Picker| {
        let pt = POINT {
            x: p.cursor.x + dx,
            y: p.cursor.y + dy,
        };
        let _ = SetCursorPos(pt.x, pt.y);
        move_to(p, pt);
    };
    match vk {
        v if v == VK_ESCAPE.0 => finish(),
        v if v == VK_RETURN.0 || v == VK_SPACE.0 => {
            copy(p);
            confirm(p);
        }
        // Tab or H: walk through the history (Shift: backwards), then back to the cursor.
        v if v == VK_TAB.0 || v == 0x48 => {
            let back = crate::keys::is_down(crate::keys::VK_SHIFT);
            choose(p, step_choice(p.chosen, p.history.len(), back));
        }
        // 1-9 and 0 copy the history swatch with that number.
        0x30..=0x39 => {
            let i = (vk as usize + 9 - 0x30) % 10;
            if i < p.history.len() {
                p.chosen = Some(i);
                copy(p);
                confirm(p);
            }
        }
        v if v == VK_LEFT.0 => nudge(-1, 0, p),
        v if v == VK_RIGHT.0 => nudge(1, 0, p),
        v if v == VK_UP.0 => nudge(0, -1, p),
        v if v == VK_DOWN.0 => nudge(0, 1, p),
        _ => return CallNextHookEx(None, code, wp, lp),
    }
    LRESULT(1)
}

fn paint_now(p: &Picker) {
    unsafe {
        let dc = GetDC(Some(p.hwnd));
        draw(p, dc);
        ReleaseDC(Some(p.hwnd), dc);
    }
}

fn draw(p: &Picker, target: HDC) {
    unsafe {
        let (w, h) = size(p);
        let s = |v: i32| scale(v, p.dpi);
        let dc = CreateCompatibleDC(Some(target));
        let bmp = CreateCompatibleBitmap(target, w, h);
        let old = SelectObject(dc, bmp.into());
        let t = crate::ui::theme();
        fill(
            dc,
            RECT {
                left: 0,
                top: 0,
                right: w,
                bottom: h,
            },
            t.bg,
        );

        // Zoomed pixels around the cursor.
        let zoom = s(SAMPLE * ZOOM);
        let screen = GetDC(None);
        SetStretchBltMode(dc, COLORONCOLOR);
        let half = SAMPLE / 2;
        let _ = StretchBlt(
            dc,
            s(PAD),
            s(PAD),
            zoom,
            zoom,
            Some(screen),
            p.cursor.x - half,
            p.cursor.y - half,
            SAMPLE,
            SAMPLE,
            SRCCOPY,
        );
        ReleaseDC(None, screen);

        // Centre pixel outline: dark outside, light inside, readable on any colour.
        let cell = zoom / SAMPLE;
        let cx = s(PAD) + half * cell;
        let cy = s(PAD) + half * cell;
        outline(
            dc,
            RECT {
                left: cx - 1,
                top: cy - 1,
                right: cx + cell + 1,
                bottom: cy + cell + 1,
            },
            rgb(0, 0, 0),
        );
        outline(
            dc,
            RECT {
                left: cx,
                top: cy,
                right: cx + cell,
                bottom: cy + cell,
            },
            rgb(255, 255, 255),
        );

        // Swatch and values.
        let top = s(PAD) + zoom + s(PAD);
        let sw = s(28);
        let color = p.current();
        fill(
            dc,
            RECT {
                left: s(PAD),
                top,
                right: s(PAD) + sw,
                bottom: top + sw,
            },
            color,
        );
        let tl = s(PAD) + sw + s(10);
        // The copy format first, then HEX (or CSS when the format is HEX).
        let other = if p.format == Format::Hex {
            Format::Css
        } else {
            Format::Hex
        };
        let (line1, line2, color2) = match (&p.phase, p.chosen) {
            (Phase::Copied, _) => (p.format.apply(color), "Copied!".to_string(), t.accent),
            (_, Some(i)) => (
                p.format.apply(color),
                format!("History {}", (i + 1) % 10),
                t.accent,
            ),
            _ => (p.format.apply(color), other.apply(color), t.subtle),
        };
        // Long formats (HSL, CSS) fall back to the small font to fit.
        let line1_font = if text_width(dc, p.big, &line1) > w - s(PAD) - tl {
            p.small
        } else {
            p.big
        };
        text(
            dc,
            line1_font,
            t.text,
            &line1,
            RECT {
                left: tl,
                top: top - s(2),
                right: w - s(PAD),
                bottom: top + s(16),
            },
        );
        text(
            dc,
            p.small,
            color2,
            &line2,
            RECT {
                left: tl,
                top: top + s(16),
                right: w - s(PAD),
                bottom: top + s(32),
            },
        );

        // History: one swatch per colour picked, newest on the left; the chosen one
        // outlined.
        let strip = top + sw + s(8);
        let cell = zoom / HISTORY_MAX as i32;
        for (i, &c) in p.history.iter().enumerate() {
            let left = s(PAD) + i as i32 * cell;
            let r = RECT {
                left,
                top: strip,
                right: left + cell - s(2),
                bottom: strip + s(HISTORY_H - 2),
            };
            fill(dc, r, c);
            if p.chosen == Some(i) {
                // Light inside, dark outside: visible on any colour.
                outline(
                    dc,
                    RECT {
                        left: r.left - 2,
                        top: r.top - 2,
                        right: r.right + 2,
                        bottom: r.bottom + 2,
                    },
                    rgb(0, 0, 0),
                );
                outline(
                    dc,
                    RECT {
                        left: r.left - 1,
                        top: r.top - 1,
                        right: r.right + 1,
                        bottom: r.bottom + 1,
                    },
                    rgb(255, 255, 255),
                );
            }
        }

        let _ = BitBlt(target, 0, 0, w, h, Some(dc), 0, 0, SRCCOPY);
        SelectObject(dc, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(dc);
    }
}

unsafe fn fill(dc: HDC, r: RECT, c: COLORREF) {
    let b = CreateSolidBrush(c);
    FillRect(dc, &r, b);
    let _ = DeleteObject(b.into());
}

unsafe fn outline(dc: HDC, r: RECT, c: COLORREF) {
    fill(
        dc,
        RECT {
            bottom: r.top + 1,
            ..r
        },
        c,
    );
    fill(
        dc,
        RECT {
            top: r.bottom - 1,
            ..r
        },
        c,
    );
    fill(
        dc,
        RECT {
            right: r.left + 1,
            ..r
        },
        c,
    );
    fill(
        dc,
        RECT {
            left: r.right - 1,
            ..r
        },
        c,
    );
}

unsafe fn text(dc: HDC, font: HFONT, color: COLORREF, s: &str, mut r: RECT) {
    // See ui::draw_text: DrawTextW must not get an empty (dangling) slice.
    if s.is_empty() {
        return;
    }
    SelectObject(dc, font.into());
    SetTextColor(dc, color);
    SetBkMode(dc, TRANSPARENT);
    let mut t = utf16(s);
    let fmt: DRAW_TEXT_FORMAT = DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX;
    DrawTextW(dc, &mut t, &mut r, fmt);
}

unsafe extern "system" fn magnifier_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            if let Some(p) = PICKER.load(Ordering::Relaxed).as_ref() {
                draw(p, dc);
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_TIMER => {
            let _ = KillTimer(Some(hwnd), wp.0);
            finish();
            LRESULT(0)
        }
        WM_NCDESTROY => {
            let ptr = PICKER.swap(std::ptr::null_mut(), Ordering::Relaxed);
            if !ptr.is_null() {
                let mut p = Box::from_raw(ptr);
                unhook(&mut p);
                let _ = DeleteObject(p.big.into());
                let _ = DeleteObject(p.small.into());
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
    fn formats_colours() {
        let c = rgb(0x12, 0xAB, 0xFF);
        assert_eq!(format_hex(c), "#12ABFF");
        assert_eq!(format_rgb(c), "rgb(18, 171, 255)");
        assert_eq!(Format::Hex.apply(c), "#12ABFF");
        assert_eq!(Format::Rgb.apply(c), "18, 171, 255");
        assert_eq!(Format::Css.apply(c), "rgb(18, 171, 255)");
        assert_eq!(Format::Hsl.apply(c), "hsl(201, 100%, 54%)");
        assert_eq!(Format::Hsv.apply(c), "hsv(201, 93%, 100%)");
    }

    #[test]
    fn parses_formats() {
        assert_eq!(Format::parse("HSL"), Format::Hsl);
        assert_eq!(Format::parse(" css "), Format::Css);
        assert_eq!(Format::parse("rgb"), Format::Rgb);
        assert_eq!(Format::parse("hsv"), Format::Hsv);
        assert_eq!(Format::parse("nonsense"), Format::Hex);
    }

    #[test]
    fn hsl_and_hsv() {
        let cases = [
            ((0, 0, 0), (0, 0, 0), (0, 0, 0)),
            ((255, 255, 255), (0, 0, 100), (0, 0, 100)),
            ((128, 128, 128), (0, 0, 50), (0, 0, 50)),
            ((255, 0, 0), (0, 100, 50), (0, 100, 100)),
            ((0, 255, 0), (120, 100, 50), (120, 100, 100)),
            ((0, 0, 255), (240, 100, 50), (240, 100, 100)),
            ((255, 255, 0), (60, 100, 50), (60, 100, 100)),
            ((255, 0, 128), (330, 100, 50), (330, 100, 100)),
            ((128, 64, 64), (0, 33, 38), (0, 50, 50)),
            ((0x33, 0x66, 0x99), (210, 50, 40), (210, 67, 60)),
        ];
        for ((r, g, b), hsl, hsv) in cases {
            let c = rgb(r, g, b);
            assert_eq!(to_hsl(c), hsl, "hsl of {r},{g},{b}");
            assert_eq!(to_hsv(c), hsv, "hsv of {r},{g},{b}");
        }
        // A hue that rounds up to 360 is 0.
        assert_eq!(to_hsl(rgb(255, 0, 1)).0, 0);
    }

    #[test]
    fn history_is_newest_first_without_duplicates() {
        let mut h = Vec::new();
        for i in 0..12u8 {
            remember(&mut h, rgb(i, 0, 0));
        }
        assert_eq!(h.len(), HISTORY_MAX);
        assert_eq!(h[0], rgb(11, 0, 0));
        remember(&mut h, rgb(5, 0, 0));
        assert_eq!(h[0], rgb(5, 0, 0));
        assert_eq!(h.iter().filter(|&&c| c == rgb(5, 0, 0)).count(), 1);
        assert_eq!(h.len(), HISTORY_MAX);
    }

    #[test]
    fn tab_walks_the_history_and_back() {
        assert_eq!(step_choice(None, 3, false), Some(0));
        assert_eq!(step_choice(Some(0), 3, false), Some(1));
        assert_eq!(step_choice(Some(2), 3, false), None, "back to the cursor");
        assert_eq!(step_choice(None, 3, true), Some(2));
        assert_eq!(step_choice(Some(0), 3, true), None);
        assert_eq!(step_choice(None, 0, false), None, "no history");
    }
}
