//! Shared GDI drawing helpers and the RustToys palette.

use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, RECT, SIZE};
use windows::Win32::Graphics::Gdi::{
    CreateFontW, CreatePen, CreateSolidBrush, DeleteObject, DrawTextW, FillRect, GetTextExtentPoint32W,
    RoundRect, SelectObject, SetTextColor, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET,
    DRAW_TEXT_FORMAT, DT_NOPREFIX, DT_SINGLELINE, HDC, HFONT, OUT_DEFAULT_PRECIS, PS_SOLID,
};

use crate::util::{rgb, scale, utf16};

pub const BG: COLORREF = rgb(0x20, 0x20, 0x20);
pub const CARD: COLORREF = rgb(0x2B, 0x2B, 0x2B);
pub const CHIP: COLORREF = rgb(0x3A, 0x3A, 0x3A);
pub const CHIP_HOVER: COLORREF = rgb(0x45, 0x45, 0x45);
pub const TEXT: COLORREF = rgb(0xF2, 0xF2, 0xF2);
pub const SUBTLE: COLORREF = rgb(0x9E, 0x9E, 0x9E);
pub const ACCENT: COLORREF = rgb(0x60, 0xCD, 0xFF);
pub const ACCENT_TEXT: COLORREF = rgb(0x00, 0x1A, 0x28);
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
