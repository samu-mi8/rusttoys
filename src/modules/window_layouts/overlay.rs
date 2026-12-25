//! The translucent zones shown over a monitor while a window is dragged with `Shift`.
//!
//! A click-through layered window covering the monitor's work area: the spacing between
//! zones is colour-keyed away (fully clear), the zones are drawn with GDI and the whole
//! window is blended at a constant opacity, so the dragged window stays visible through
//! them. It exists only for the duration of a drag.

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, EndPaint,
    InvalidateRect, SelectObject, SetBkMode, DT_CENTER, DT_VCENTER, FW_SEMIBOLD, HDC, HFONT, PAINTSTRUCT,
    SRCCOPY, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowLongPtrW, RegisterClassExW,
    SetLayeredWindowAttributes, SetWindowLongPtrW, SetWindowPos, ShowWindow, GWLP_USERDATA, HWND_TOPMOST,
    LWA_ALPHA, LWA_COLORKEY, SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE, WM_DPICHANGED, WM_ERASEBKGND,
    WM_NCDESTROY, WM_PAINT, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::ui::{draw_text, fill, font};
use crate::util::{rgb, scale};

const CLASS: PCWSTR = w!("RustToysZones");
/// Painted where the overlay is see-through (colour-keyed away).
const KEY: COLORREF = rgb(255, 0, 255);
/// Opacity of the whole overlay, 0-255.
const OPACITY: u8 = 190;
/// Zone borders, at 96 DPI.
const BORDER: i32 = 2;

pub fn register_class() {
    unsafe {
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(overlay_proc),
            hInstance: GetModuleHandleW(None).unwrap_or_default().into(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
    }
}

pub struct Overlay {
    hwnd: HWND,
    /// The work area covered, in screen coordinates.
    area: RECT,
    dpi: u32,
    /// Zones in screen coordinates.
    zones: Vec<RECT>,
    highlight: Vec<usize>,
    font: HFONT,
    visible: bool,
}

impl Overlay {
    /// Creates the (hidden) overlay window.
    pub fn new() -> Option<Box<Self>> {
        unsafe {
            let hwnd = CreateWindowExW(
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
                Some(GetModuleHandleW(None).unwrap_or_default().into()),
                None,
            )
            .ok()?;
            let _ = SetLayeredWindowAttributes(hwnd, KEY, OPACITY, LWA_COLORKEY | LWA_ALPHA);
            let mut overlay = Box::new(Self {
                hwnd,
                area: RECT::default(),
                dpi: 96,
                zones: Vec::new(),
                highlight: Vec::new(),
                font: HFONT::default(),
                visible: false,
            });
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, &mut *overlay as *mut Self as isize);
            Some(overlay)
        }
    }

    /// Shows `zones` over `area` (a monitor's work area) with `highlight` lit, repainting
    /// only what changed.
    pub fn show(&mut self, area: RECT, dpi: u32, zones: &[RECT], highlight: &[usize]) {
        let moved = area != self.area || dpi != self.dpi || zones != self.zones.as_slice();
        if moved {
            self.area = area;
            self.zones = zones.to_vec();
            self.highlight = highlight.to_vec();
            if dpi != self.dpi || self.font.is_invalid() {
                self.dpi = dpi;
                if !self.font.is_invalid() {
                    unsafe {
                        let _ = DeleteObject(self.font.into());
                    }
                }
                self.font = font(40, FW_SEMIBOLD.0, w!("Segoe UI"), dpi);
            }
            unsafe {
                let _ = SetWindowPos(
                    self.hwnd,
                    Some(HWND_TOPMOST),
                    area.left,
                    area.top,
                    area.right - area.left,
                    area.bottom - area.top,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            }
        } else {
            // Only the zones whose state changed.
            let changed: Vec<usize> = (0..self.zones.len())
                .filter(|i| self.highlight.contains(i) != highlight.contains(i))
                .collect();
            self.highlight = highlight.to_vec();
            for i in changed {
                let r = self.local(self.zones[i]);
                unsafe {
                    let _ = InvalidateRect(Some(self.hwnd), Some(&r), false);
                }
            }
            if !self.visible {
                unsafe {
                    let _ = SetWindowPos(
                        self.hwnd,
                        Some(HWND_TOPMOST),
                        area.left,
                        area.top,
                        area.right - area.left,
                        area.bottom - area.top,
                        SWP_NOACTIVATE | SWP_SHOWWINDOW,
                    );
                }
            }
        }
        self.visible = true;
    }

    pub fn hide(&mut self) {
        if self.visible {
            self.visible = false;
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
        }
    }

    /// `r` (screen coordinates) relative to the window.
    fn local(&self, r: RECT) -> RECT {
        RECT {
            left: r.left - self.area.left,
            top: r.top - self.area.top,
            right: r.right - self.area.left,
            bottom: r.bottom - self.area.top,
        }
    }

    fn paint(&self, dc: HDC, clip: RECT) {
        let t = crate::ui::theme();
        // The colour key must never be a colour the zones are drawn with.
        let accent = if t.accent == KEY {
            rgb(254, 0, 255)
        } else {
            t.accent
        };
        let lit_fill = crate::theme::mix(t.card, accent, 0.4);
        let (cw, ch) = (clip.right - clip.left, clip.bottom - clip.top);
        if cw <= 0 || ch <= 0 {
            return;
        }
        unsafe {
            // Only the invalid part is drawn, into a bitmap of its size.
            let mem = CreateCompatibleDC(Some(dc));
            let bmp = CreateCompatibleBitmap(dc, cw, ch);
            let old = SelectObject(mem, bmp.into());
            SetBkMode(mem, TRANSPARENT);
            fill(
                mem,
                RECT {
                    left: 0,
                    top: 0,
                    right: cw,
                    bottom: ch,
                },
                KEY,
            );
            let bw = scale(BORDER, self.dpi);
            for (i, z) in self.zones.iter().enumerate() {
                let l = self.local(*z);
                let r = RECT {
                    left: l.left - clip.left,
                    top: l.top - clip.top,
                    right: l.right - clip.left,
                    bottom: l.bottom - clip.top,
                };
                if r.right <= 0 || r.bottom <= 0 || r.left >= cw || r.top >= ch {
                    continue;
                }
                let lit = self.highlight.contains(&i);
                // Zones follow the theme; the highlighted ones take the accent.\n                fill(mem, r, if lit { accent } else { t.subtle });
                let inner = RECT {
                    left: r.left + bw,
                    top: r.top + bw,
                    right: r.right - bw,
                    bottom: r.bottom - bw,
                };
                fill(mem, inner, if lit { lit_fill } else { t.card });
                draw_text(
                    mem,
                    self.font,
                    t.text,
                    &(i + 1).to_string(),
                    r,
                    DT_CENTER | DT_VCENTER,
                );
            }
            let _ = BitBlt(dc, clip.left, clip.top, cw, ch, Some(mem), 0, 0, SRCCOPY);
            SelectObject(mem, old);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(mem);
        }
    }
}

impl Drop for Overlay {
    fn drop(&mut self) {
        unsafe {
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.hwnd);
            if !self.font.is_invalid() {
                let _ = DeleteObject(self.font.into());
            }
        }
    }
}

unsafe extern "system" fn overlay_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let overlay = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Overlay;
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            if let Some(o) = overlay.as_ref() {
                o.paint(dc, ps.rcPaint);
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        // The overlay is placed in physical pixels by `show`: never resized for a new DPI.
        WM_DPICHANGED => LRESULT(0),
        WM_NCDESTROY => {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
