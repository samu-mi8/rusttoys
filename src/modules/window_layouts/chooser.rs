//! The layout chooser opened by the module hotkey: a thumbnail of every template for the
//! monitor under the cursor; clicking one makes it that monitor's layout. `Esc`, a right
//! click or clicking elsewhere closes it.

use std::sync::atomic::{AtomicPtr, Ordering};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DWM_WINDOW_CORNER_PREFERENCE,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, EndPaint,
    InvalidateRect, SelectObject, SetBkMode, DT_CENTER, DT_LEFT, DT_VCENTER, FW_NORMAL, FW_SEMIBOLD, HDC,
    HFONT, PAINTSTRUCT, SRCCOPY, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, LoadCursorW, RegisterClassExW, SetForegroundWindow,
    SetWindowPos, CS_DROPSHADOW, HWND_TOPMOST, IDC_ARROW, SWP_SHOWWINDOW, WM_ACTIVATE, WM_DPICHANGED,
    WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCDESTROY, WM_PAINT, WM_RBUTTONUP, WNDCLASSEXW,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use super::zones::{self, Grid, Template};
use super::Monitor;
use crate::ui::{contains, draw_text, fill, font, round_rect};
use crate::util::scale;

const CLASS: PCWSTR = w!("RustToysLayoutChooser");

// Layout, in 96-DPI pixels.
const MARGIN: i32 = 20;
const HEADER: i32 = 58;
const THUMB_W: i32 = 150;
const PAD: i32 = 10;
const LABEL_H: i32 = 30;
const GAP: i32 = 12;
const ZONE_GAP: i32 = 3;

pub fn register_class() {
    unsafe {
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_DROPSHADOW,
            lpfnWndProc: Some(chooser_proc),
            hInstance: GetModuleHandleW(None).unwrap_or_default().into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
    }
}

struct Chooser {
    hwnd: HWND,
    monitor: Monitor,
    choices: Vec<(Template, Grid)>,
    current: Template,
    hover: Option<usize>,
    /// Card rectangles, in client coordinates.
    cards: Vec<RECT>,
    size: (i32, i32),
    dpi: u32,
    title_font: HFONT,
    font: HFONT,
    activated: bool,
}

static CHOOSER: AtomicPtr<Chooser> = AtomicPtr::new(std::ptr::null_mut());

pub fn is_open() -> bool {
    !CHOOSER.load(Ordering::Relaxed).is_null()
}

/// Card positions for `count` cards with thumbnails `thumb_h` tall, at most `per_row`
/// per row, and the size of the whole window (all in physical pixels for `dpi`).
fn layout_cards(count: usize, per_row: usize, thumb_h: i32, dpi: u32) -> (Vec<RECT>, (i32, i32)) {
    let s = |v| scale(v, dpi);
    let per_row = per_row.clamp(1, count.max(1));
    let rows = count.div_ceil(per_row);
    let card_w = s(THUMB_W) + 2 * s(PAD);
    let card_h = thumb_h + s(PAD) + s(LABEL_H);
    let cards = (0..count)
        .map(|i| {
            let (col, row) = ((i % per_row) as i32, (i / per_row) as i32);
            let x = s(MARGIN) + col * (card_w + s(GAP));
            let y = s(HEADER) + row * (card_h + s(GAP));
            RECT {
                left: x,
                top: y,
                right: x + card_w,
                bottom: y + card_h,
            }
        })
        .collect();
    let width = 2 * s(MARGIN) + per_row as i32 * card_w + (per_row as i32 - 1) * s(GAP);
    let height = s(HEADER) + rows as i32 * card_h + (rows as i32 - 1) * s(GAP) + s(MARGIN);
    (cards, (width, height))
}

/// Opens the chooser centred on `monitor`.
pub fn open(monitor: Monitor, choices: Vec<(Template, Grid)>, current: Template) {
    if is_open() || choices.is_empty() {
        return;
    }
    let dpi = monitor.dpi;
    let work = monitor.work;
    let (ww, wh) = (work.right - work.left, work.bottom - work.top);
    // Thumbnails keep the monitor's shape.
    let thumb_h = if ww > 0 {
        (scale(THUMB_W, dpi) as i64 * wh as i64 / ww as i64) as i32
    } else {
        scale(THUMB_W, dpi) * 9 / 16
    }
    .clamp(scale(50, dpi), scale(130, dpi));
    // As many cards per row as fit in 90% of the work area.
    let mut per_row = choices.len();
    let (mut cards, mut size) = layout_cards(choices.len(), per_row, thumb_h, dpi);
    while per_row > 1 && size.0 > ww * 9 / 10 {
        per_row -= 1;
        (cards, size) = layout_cards(choices.len(), per_row, thumb_h, dpi);
    }
    let x = work.left + (ww - size.0) / 2;
    let y = work.top + (wh - size.1) / 2;
    let chooser = Box::into_raw(Box::new(Chooser {
        hwnd: HWND::default(),
        monitor,
        choices,
        current,
        hover: None,
        cards,
        size,
        dpi,
        title_font: font(16, FW_SEMIBOLD.0, w!("Segoe UI"), dpi),
        font: font(13, FW_NORMAL.0, w!("Segoe UI"), dpi),
        activated: false,
    }));
    CHOOSER.store(chooser, Ordering::Relaxed);
    unsafe {
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            CLASS,
            w!("RustToys Window Layouts"),
            WS_POPUP,
            x,
            y,
            size.0,
            size.1,
            None,
            None,
            Some(GetModuleHandleW(None).unwrap_or_default().into()),
            None,
        ) else {
            free(CHOOSER.swap(std::ptr::null_mut(), Ordering::Relaxed));
            return;
        };
        (*chooser).hwnd = hwnd;
        let pref = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &pref as *const _ as *const _,
            size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        );
        crate::ui::apply_window_theme(hwnd);
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, size.0, size.1, SWP_SHOWWINDOW);
        let _ = SetForegroundWindow(hwnd);
    }
}

pub fn close() {
    if let Some(c) = unsafe { CHOOSER.load(Ordering::Relaxed).as_ref() } {
        unsafe {
            let _ = DestroyWindow(c.hwnd); // WM_NCDESTROY frees the rest
        }
    }
}

fn free(ptr: *mut Chooser) {
    if ptr.is_null() {
        return;
    }
    unsafe {
        let c = Box::from_raw(ptr);
        let _ = DeleteObject(c.title_font.into());
        let _ = DeleteObject(c.font.into());
    }
}

impl Chooser {
    fn s(&self, v: i32) -> i32 {
        scale(v, self.dpi)
    }

    fn card_at(&self, x: i32, y: i32) -> Option<usize> {
        self.cards.iter().position(|r| contains(r, x, y))
    }

    fn paint(&self, dc: HDC) {
        let t = crate::ui::theme();
        let (w, h) = self.size;
        unsafe {
            let mem = CreateCompatibleDC(Some(dc));
            let bmp = CreateCompatibleBitmap(dc, w, h);
            let old = SelectObject(mem, bmp.into());
            SetBkMode(mem, TRANSPARENT);
            fill(
                mem,
                RECT {
                    left: 0,
                    top: 0,
                    right: w,
                    bottom: h,
                },
                t.bg,
            );
            let m = self.s(MARGIN);
            let title = format!("Window layout for {}", self.monitor.name);
            let line = |top: i32, bottom: i32| RECT {
                left: m,
                top,
                right: w - m,
                bottom,
            };
            draw_text(
                mem,
                self.title_font,
                t.text,
                &title,
                line(self.s(12), self.s(36)),
                DT_LEFT | DT_VCENTER,
            );
            draw_text(
                mem,
                self.font,
                t.subtle,
                "Drag a window with Shift held to snap it  ·  Ctrl+Shift spans zones",
                line(self.s(34), self.s(52)),
                DT_LEFT | DT_VCENTER,
            );
            for (i, (template, grid)) in self.choices.iter().enumerate() {
                let card = self.cards[i];
                let current = *template == self.current;
                let bg = if self.hover == Some(i) {
                    t.chip_hover
                } else {
                    t.card
                };
                round_rect(mem, card, self.s(6), bg, current.then_some(t.accent));
                if current {
                    // A 2 px accent outline.
                    let inner = RECT {
                        left: card.left + 1,
                        top: card.top + 1,
                        right: card.right - 1,
                        bottom: card.bottom - 1,
                    };
                    round_rect(mem, inner, self.s(6), bg, Some(t.accent));
                }
                let p = self.s(PAD);
                let thumb = RECT {
                    left: card.left + p,
                    top: card.top + p,
                    right: card.right - p,
                    bottom: card.bottom - self.s(LABEL_H),
                };
                fill(mem, thumb, t.chip);
                let zone_color = if current { t.accent } else { t.subtle };
                for z in zones::zones(grid, thumb, self.s(ZONE_GAP)) {
                    fill(mem, z, zone_color);
                }
                let label = RECT {
                    top: thumb.bottom,
                    ..card
                };
                draw_text(
                    mem,
                    self.font,
                    t.text,
                    template.label(),
                    label,
                    DT_CENTER | DT_VCENTER,
                );
            }
            let _ = BitBlt(dc, 0, 0, w, h, Some(mem), 0, 0, SRCCOPY);
            SelectObject(mem, old);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(mem);
        }
    }
}

unsafe extern "system" fn chooser_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(c) = CHOOSER.load(Ordering::Relaxed).as_mut() else {
        return DefWindowProcW(hwnd, msg, wp, lp);
    };
    let (x, y) = ((lp.0 & 0xFFFF) as i16 as i32, (lp.0 >> 16 & 0xFFFF) as i16 as i32);
    match msg {
        WM_ERASEBKGND => return LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            c.paint(dc);
            let _ = EndPaint(hwnd, &ps);
        }
        WM_MOUSEMOVE => {
            let hover = c.card_at(x, y);
            if hover != c.hover {
                c.hover = hover;
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
        WM_LBUTTONUP => {
            if let Some(i) = c.card_at(x, y) {
                let template = c.choices[i].0;
                let key = c.monitor.key.clone();
                close();
                super::pick(&key, template);
            }
        }
        WM_RBUTTONUP => close(),
        WM_KEYDOWN if wp.0 as u16 == VK_ESCAPE.0 => close(),
        WM_ACTIVATE if wp.0 & 0xFFFF != 0 => c.activated = true,
        WM_ACTIVATE if c.activated => close(),
        // Sized for its monitor's DPI when opened: keep it as it is.
        WM_DPICHANGED => {}
        WM_NCDESTROY => {
            free(CHOOSER.swap(std::ptr::null_mut(), Ordering::Relaxed));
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
    fn cards_wrap_into_rows() {
        let (cards, size) = layout_cards(6, 6, 90, 96);
        assert_eq!(cards.len(), 6);
        assert_eq!(cards[0].left, MARGIN);
        assert_eq!(cards[1].left - cards[0].right, GAP);
        assert_eq!(size.0, cards[5].right + MARGIN);
        assert_eq!(size.1, cards[0].bottom + MARGIN);

        let (cards, size) = layout_cards(5, 3, 90, 96);
        assert_eq!(cards[3].left, cards[0].left, "second row starts on the left");
        assert_eq!(cards[3].top - cards[0].bottom, GAP);
        assert_eq!(size.0, cards[2].right + MARGIN);
        assert_eq!(size.1, cards[4].bottom + MARGIN);

        let (cards, _) = layout_cards(2, 2, 90, 192);
        assert_eq!(cards[0].right - cards[0].left, 2 * (THUMB_W + 2 * PAD), "scaled");
    }
}
