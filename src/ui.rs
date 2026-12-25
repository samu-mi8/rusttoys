//! Shared GDI drawing helpers and the RustToys palette.
//!
//! # Colours: use the theme
//!
//! The palette follows the Windows light/dark mode and accent colour (see `theme.rs`).
//! Take it once per paint and read its fields:
//!
//! ```ignore
//! let t = ui::theme();
//! fill(dc, rc, t.bg);
//! draw_text(dc, font, t.text, "Hello", r, DT_LEFT);
//! ```
//!
//! Migration from the old constants is mechanical: `BG` -> `t.bg`, `CARD` -> `t.card`,
//! `CHIP` -> `t.chip`, `CHIP_HOVER` -> `t.chip_hover`, `TEXT` -> `t.text`, `SUBTLE` ->
//! `t.subtle`, `ACCENT` -> `t.accent`, `ACCENT_TEXT` -> `t.accent_text`, `DANGER` ->
//! `t.danger`. Extra roles: `t.selected` (list selection), `t.line` (separators),
//! `t.border` (popup outlines), `t.card_border`, `t.danger_text`. For a window with a
//! frame, replace the `DWMWA_USE_IMMERSIVE_DARK_MODE` / `DWMWA_CAPTION_COLOR` calls with
//! `ui::apply_window_theme(hwnd)`; the host re-applies it and repaints every open
//! RustToys window when the theme changes. The constants below are the old dark palette,
//! kept (deprecated) only so unmigrated code still builds.

pub use crate::theme::{apply_to_window as apply_window_theme, theme};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, RECT, SIZE};
use windows::Win32::Graphics::Gdi::{
    AlphaBlend, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateDIBSection, CreateFontW, CreatePen,
    CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW, FillRect, GdiFlush, GetDC, GetTextExtentPoint32W,
    ReleaseDC, RoundRect, SelectObject, SetPixel, SetTextColor, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, BLENDFUNCTION, CAPTUREBLT, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET,
    DIB_RGB_COLORS, DRAW_TEXT_FORMAT, DT_NOPREFIX, DT_SINGLELINE, HBITMAP, HDC, HFONT, HGDIOBJ,
    OUT_DEFAULT_PRECIS, PS_SOLID, SRCCOPY,
};

use crate::util::{rgb, scale, utf16};

#[deprecated(note = "use `ui::theme().bg`")]
#[allow(dead_code)]
pub const BG: COLORREF = rgb(0x20, 0x20, 0x20);
#[deprecated(note = "use `ui::theme().card`")]
#[allow(dead_code)]
pub const CARD: COLORREF = rgb(0x2B, 0x2B, 0x2B);
#[deprecated(note = "use `ui::theme().chip`")]
#[allow(dead_code)]
pub const CHIP: COLORREF = rgb(0x3A, 0x3A, 0x3A);
#[deprecated(note = "use `ui::theme().chip_hover`")]
#[allow(dead_code)]
pub const CHIP_HOVER: COLORREF = rgb(0x45, 0x45, 0x45);
#[deprecated(note = "use `ui::theme().text`")]
#[allow(dead_code)]
pub const TEXT: COLORREF = rgb(0xF2, 0xF2, 0xF2);
#[deprecated(note = "use `ui::theme().subtle`")]
#[allow(dead_code)]
pub const SUBTLE: COLORREF = rgb(0x9E, 0x9E, 0x9E);
#[deprecated(note = "use `ui::theme().accent`")]
#[allow(dead_code)]
pub const ACCENT: COLORREF = rgb(0x60, 0xCD, 0xFF);
#[deprecated(note = "use `ui::theme().accent_text`")]
#[allow(dead_code)]
pub const ACCENT_TEXT: COLORREF = rgb(0x00, 0x1A, 0x28);
#[deprecated(note = "use `ui::theme().danger`")]
#[allow(dead_code)]
pub const DANGER: COLORREF = rgb(0xFF, 0x99, 0xA4);

/// A font `px` pixels tall at 96 DPI, scaled to `dpi`.
pub fn font(px: i32, weight: u32, face: PCWSTR, dpi: u32) -> HFONT {
    unsafe {
        CreateFontW(
            -scale(px, dpi),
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
            face,
        )
    }
}

pub fn fill(dc: HDC, r: RECT, c: COLORREF) {
    unsafe {
        let b = CreateSolidBrush(c);
        FillRect(dc, &r, b);
        let _ = DeleteObject(b.into());
    }
}

/// Filled rounded rectangle, optionally with a 1 px border of another colour.
pub fn round_rect(dc: HDC, r: RECT, radius: i32, fill_color: COLORREF, border: Option<COLORREF>) {
    unsafe {
        let brush = CreateSolidBrush(fill_color);
        let pen = CreatePen(PS_SOLID, 1, border.unwrap_or(fill_color));
        let ob = SelectObject(dc, brush.into());
        let op = SelectObject(dc, pen.into());
        let _ = RoundRect(dc, r.left, r.top, r.right, r.bottom, radius * 2, radius * 2);
        SelectObject(dc, ob);
        SelectObject(dc, op);
        let _ = DeleteObject(brush.into());
        let _ = DeleteObject(pen.into());
    }
}

/// Single-line text (the DC must already be in TRANSPARENT background mode).
pub fn draw_text(dc: HDC, font: HFONT, color: COLORREF, s: &str, mut r: RECT, fmt: DRAW_TEXT_FORMAT) {
    unsafe {
        SelectObject(dc, font.into());
        SetTextColor(dc, color);
        let mut t = utf16(s);
        DrawTextW(dc, &mut t, &mut r, fmt | DT_SINGLELINE | DT_NOPREFIX);
    }
}

pub fn text_width(dc: HDC, font: HFONT, s: &str) -> i32 {
    unsafe {
        SelectObject(dc, font.into());
        let t = utf16(s);
        let mut size = SIZE::default();
        let _ = GetTextExtentPoint32W(dc, &t, &mut size);
        size.cx
    }
}

pub fn contains(r: &RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

/// A frozen copy of part of the screen, in a 32-bit top-down DIB whose pixels can be
/// read directly (`0x00RRGGBB`). Freed on drop.
pub struct ScreenShot {
    pub dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u32,
    pub width: i32,
    pub height: i32,
}

impl ScreenShot {
    /// Copies the screen rectangle `r` (virtual-screen coordinates).
    pub fn take(r: RECT) -> Option<Self> {
        let (width, height) = (r.right - r.left, r.bottom - r.top);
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
            let bmp = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
            let dc = CreateCompatibleDC(None);
            let old = SelectObject(dc, bmp.into());
            let screen = GetDC(None);
            let _ = BitBlt(
                dc,
                0,
                0,
                width,
                height,
                Some(screen),
                r.left,
                r.top,
                SRCCOPY | CAPTUREBLT,
            );
            ReleaseDC(None, screen);
            let _ = GdiFlush();
            Some(Self {
                dc,
                bmp,
                old,
                bits: bits as *mut u32,
                width,
                height,
            })
        }
    }

    pub fn pixels(&self) -> &[u32] {
        unsafe { std::slice::from_raw_parts(self.bits, (self.width * self.height) as usize) }
    }
}

impl Drop for ScreenShot {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bmp.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

/// Darkens `r` of `dc` by blending black at `alpha` (0-255).
pub fn dim(dc: HDC, r: RECT, alpha: u8) {
    unsafe {
        let black_dc = CreateCompatibleDC(Some(dc));
        let black = CreateCompatibleBitmap(dc, 1, 1);
        let old = SelectObject(black_dc, black.into());
        SetPixel(black_dc, 0, 0, COLORREF(0));
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: alpha,
            AlphaFormat: 0,
        };
        let _ = AlphaBlend(
            dc,
            r.left,
            r.top,
            r.right - r.left,
            r.bottom - r.top,
            black_dc,
            0,
            0,
            1,
            1,
            blend,
        );
        SelectObject(black_dc, old);
        let _ = DeleteObject(black.into());
        let _ = DeleteDC(black_dc);
    }
}
