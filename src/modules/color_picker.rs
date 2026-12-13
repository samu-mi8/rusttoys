//! Color Picker: the hotkey shows a magnifier that follows the cursor; a click copies
//! the colour under it (HEX by default) to the clipboard.
//!
//! Low-level mouse and keyboard hooks exist only while picking, so the click and Esc
//! never reach the window underneath. Arrow keys nudge the cursor by one pixel.

use std::sync::atomic::{AtomicPtr, Ordering};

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
    VK_DOWN, VK_ESCAPE, VK_LEFT, VK_RETURN, VK_RIGHT, VK_SPACE, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, KillTimer,
    RegisterClassExW, SetCursorPos, SetLayeredWindowAttributes, SetTimer, SetWindowPos, SetWindowsHookExW,
    UnhookWindowsHookEx, HHOOK, HWND_TOPMOST, KBDLLHOOKSTRUCT, LWA_ALPHA, MSLLHOOKSTRUCT, SWP_NOACTIVATE,
    SWP_SHOWWINDOW, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_NCDESTROY, WM_PAINT, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSKEYDOWN, WM_TIMER, WNDCLASSEXW,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use super::Module;
use crate::config::Config;
use crate::util::{rgb, scale, set_clipboard_text, utf16};

const CLASS: PCWSTR = w!("RustToysColorPicker");
/// Side of the sampled square, in screen pixels (odd, so there is a centre pixel).
const SAMPLE: i32 = 11;
const ZOOM: i32 = 12;
const PAD: i32 = 8;
const INFO_H: i32 = 48;
const OFFSET: i32 = 24;
const BG: COLORREF = rgb(0x20, 0x20, 0x20);
const TEXT: COLORREF = rgb(0xF2, 0xF2, 0xF2);
const SUBTLE: COLORREF = rgb(0x9E, 0x9E, 0x9E);
const ACCENT: COLORREF = rgb(0x60, 0xCD, 0xFF);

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

struct Picker {
    hwnd: HWND,
    mouse_hook: Option<HHOOK>,
    key_hook: Option<HHOOK>,
    phase: Phase,
    cursor: POINT,
    color: COLORREF,
    rgb_format: bool,
    dpi: u32,
    big: HFONT,
    small: HFONT,
}

/// The picker owns itself while active (hooks have no user data); dropped on
/// WM_NCDESTROY of its magnifier window.
static PICKER: AtomicPtr<Picker> = AtomicPtr::new(std::ptr::null_mut());

#[derive(Default)]
pub struct ColorPicker {
    rgb_format: bool,
}

impl Module for ColorPicker {
    fn id(&self) -> &'static str {
        "color_picker"
    }
    fn name(&self) -> &'static str {
        "Color Picker"
    }
    fn description(&self) -> &'static str {
        "Prende il colore di qualsiasi pixel e lo copia (HEX o RGB)"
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
    fn enable(&mut self, cfg: &Config) {
        self.rgb_format = cfg.str("color_picker.format", "hex").eq_ignore_ascii_case("rgb");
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
    }
    /// A second press while picking cancels.
    fn activate(&mut self) {
        if PICKER.load(Ordering::Relaxed).is_null() {
            start(self.rgb_format);
        } else {
            finish();
        }
    }
    fn in_tray(&self) -> bool {
        true
    }
}

fn start(rgb_format: bool) {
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
            rgb_format,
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

fn size(p: &Picker) -> (i32, i32) {
    let w = SAMPLE * ZOOM + 2 * PAD;
    (scale(w, p.dpi), scale(w + INFO_H, p.dpi))
}

/// Updates the sample and moves the magnifier next to `pt`, flipping at screen edges.
fn move_to(p: &mut Picker, pt: POINT) {
    p.cursor = pt;
    p.color = sample(pt);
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

fn copy(p: &mut Picker) {
    let text = if p.rgb_format {
        format_rgb(p.color)
    } else {
        format_hex(p.color)
    };
    set_clipboard_text(p.hwnd, &text);
}

/// Shows "copied" briefly, then closes.
fn confirm(p: &mut Picker) {
    p.phase = Phase::Copied;
    unhook(p);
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
        fill(
            dc,
            RECT {
                left: 0,
                top: 0,
                right: w,
                bottom: h,
            },
            BG,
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
        fill(
            dc,
            RECT {
                left: s(PAD),
                top,
                right: s(PAD) + sw,
                bottom: top + sw,
            },
            p.color,
        );
        let tl = s(PAD) + sw + s(10);
        let (line1, line2, color2) = match p.phase {
            Phase::Copied => (
                if p.rgb_format {
                    format_rgb(p.color)
                } else {
                    format_hex(p.color)
                },
                "Copiato!".to_string(),
                ACCENT,
            ),
            _ => (format_hex(p.color), format_rgb(p.color), SUBTLE),
        };
        text(
            dc,
            p.big,
            TEXT,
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
    }
}
