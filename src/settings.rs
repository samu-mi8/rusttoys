//! The Settings window: lists every module, switches it on and off, and records new
//! hotkeys (click the hotkey, press the combination).
//!
//! Like the rest of RustToys it is drawn with GDI and exists only while open: closing
//! it frees its window, fonts and icons.

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_CAPTION_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreatePen, CreateSolidBrush,
    DeleteDC, DeleteObject, DrawTextW, Ellipse, EndPaint, FillRect, GetMonitorInfoW, GetStockObject,
    GetTextExtentPoint32W, InvalidateRect, MonitorFromPoint, RoundRect, SelectObject, SetBkMode,
    SetTextColor, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DRAW_TEXT_FORMAT, DT_CENTER,
    DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, FW_NORMAL, FW_SEMIBOLD, HDC,
    HFONT, MONITORINFO, MONITOR_DEFAULTTONEAREST, NULL_PEN, OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID,
    SRCCOPY, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, SetFocus, VK_CONTROL, VK_ESCAPE, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow, GetClientRect, GetCursorPos,
    GetWindowLongPtrW, IsIconic, LoadCursorW, PostMessageW, RegisterClassExW, SendMessageW, SetCursor,
    SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow, CREATESTRUCTW, GWLP_USERDATA, HICON,
    HWND_TOP, ICON_BIG, ICON_SMALL, IDC_ARROW, IDC_HAND, SWP_NOACTIVATE, SWP_NOZORDER, SW_RESTORE, SW_SHOW,
    WINDOW_EX_STYLE, WM_ACTIVATE, WM_CHAR, WM_CLOSE, WM_DPICHANGED, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_NCCREATE, WM_NCDESTROY, WM_PAINT, WM_SETCURSOR, WM_SETICON, WM_SYSCHAR, WM_SYSKEYDOWN,
    WNDCLASSEXW, WS_CAPTION, WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU,
};

use crate::util::{app_icon, private_memory_mb, rgb, scale, utf16, wide};
use crate::{autostart, config, hotkey, Host, HotkeyStatus, WM_APP_SETTINGS_CLOSED};

const CLASS: PCWSTR = w!("RustToysSettings");

// Layout, in 96-DPI pixels.
const WIDTH: i32 = 760;
const MARGIN: i32 = 24;
const HEADER: i32 = 112;
const CARD_H: i32 = 76;
const GAP: i32 = 8;
const FOOTER: i32 = 56;
const TOGGLE_W: i32 = 44;
const TOGGLE_H: i32 = 22;
const CHIP_H: i32 = 30;

const BG: COLORREF = rgb(0x20, 0x20, 0x20);
const CARD: COLORREF = rgb(0x2B, 0x2B, 0x2B);
const CHIP: COLORREF = rgb(0x3A, 0x3A, 0x3A);
const TEXT: COLORREF = rgb(0xF2, 0xF2, 0xF2);
const SUBTLE: COLORREF = rgb(0x9E, 0x9E, 0x9E);
const ACCENT: COLORREF = rgb(0x60, 0xCD, 0xFF);
const ACCENT_TEXT: COLORREF = rgb(0x00, 0x1A, 0x28);
const DANGER: COLORREF = rgb(0xFF, 0x99, 0xA4);

#[derive(Clone, Copy, PartialEq)]
enum Hit {
    None,
    Toggle(usize),
    Chip(usize),
    Autostart,
    ConfigLink,
}

struct CardLayout {
    card: RECT,
    chip: Option<RECT>,
    toggle: RECT,
}

struct Fonts {
    title: HFONT,
    name: HFONT,
    body: HFONT,
    small: HFONT,
    glyph: HFONT,
}

impl Fonts {
    fn new(dpi: u32) -> Self {
        let f = |px: i32, weight: u32, face: PCWSTR| unsafe {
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
        };
        Self {
            title: f(28, FW_SEMIBOLD.0, w!("Segoe UI")),
            name: f(15, FW_SEMIBOLD.0, w!("Segoe UI")),
            body: f(13, FW_NORMAL.0, w!("Segoe UI")),
            small: f(12, FW_NORMAL.0, w!("Segoe UI")),
            glyph: f(22, FW_NORMAL.0, w!("Segoe Fluent Icons")),
        }
    }

    fn delete(&self) {
        for f in [self.title, self.name, self.body, self.small, self.glyph] {
            unsafe {
                let _ = DeleteObject(f.into());
            }
        }
    }
}

pub struct Settings {
    hwnd: HWND,
    host: *mut Host,
    dpi: u32,
    fonts: Fonts,
    icons: [HICON; 2],
    /// Module whose hotkey is being recorded.
    capture: Option<usize>,
    hover: Hit,
}

impl Settings {
    pub fn open(host: *mut Host) -> Option<Box<Self>> {
        unsafe {
            let hinst = GetModuleHandleW(None).ok()?;
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(wndproc),
                hInstance: hinst.into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: CLASS,
                ..Default::default()
            };
            RegisterClassExW(&wc);

            // Open on the monitor under the cursor, sized for its DPI.
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let _ = GetMonitorInfoW(mon, &mut mi);
            let (mut dpi, mut _dy) = (96, 96);
            let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dpi, &mut _dy);

            let mut me = Box::new(Self {
                hwnd: HWND::default(),
                host,
                dpi,
                fonts: Fonts::new(dpi),
                icons: [app_icon(scale(32, dpi)), app_icon(scale(16, dpi))],
                capture: None,
                hover: Hit::None,
            });
            let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
            let (w, h) = me.window_size(style);
            let work = mi.rcWork;
            let x = work.left + (work.right - work.left - w) / 2;
            let y = work.top + ((work.bottom - work.top - h) / 2).max(0);
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                CLASS,
                w!("RustToys"),
                style,
                x,
                y,
                w,
                h,
                None,
                None,
                Some(hinst.into()),
                Some(&mut *me as *mut Self as *const _),
            )
            .ok()?;
            me.hwnd = hwnd;
            let dark: i32 = 1;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                &dark as *const _ as *const _,
                4,
            );
            let caption = BG;
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_CAPTION_COLOR, &caption as *const _ as *const _, 4);
            SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_BIG as usize)),
                Some(LPARAM(me.icons[0].0 as isize)),
            );
            SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_SMALL as usize)),
                Some(LPARAM(me.icons[1].0 as isize)),
            );
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
            Some(me)
        }
    }

    pub fn bring_to_front(&self) {
        unsafe {
            if IsIconic(self.hwnd).as_bool() {
                let _ = ShowWindow(self.hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(self.hwnd);
        }
    }

    /// Repaint after the host changed something (tray toggle, reload...).
    pub fn refresh(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn host(&self) -> &Host {
        unsafe { &*self.host }
    }

    /// The host outlives this window (it drops the Settings box), and both run on the
    /// UI thread, so the raw pointer is valid whenever a message is handled.
    fn host_mut(&mut self) -> &mut Host {
        unsafe { &mut *self.host }
    }

    fn s(&self, v: i32) -> i32 {
        scale(v, self.dpi)
    }

    fn client_height(&self) -> i32 {
        let n = self.host().slots.len() as i32;
        HEADER + n * (CARD_H + GAP) - GAP + FOOTER
    }

    fn window_size(&self, style: windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE) -> (i32, i32) {
        let mut r = RECT {
            left: 0,
            top: 0,
            right: self.s(WIDTH),
            bottom: self.s(self.client_height()),
        };
        unsafe {
            let _ = AdjustWindowRectExForDpi(&mut r, style, false, WINDOW_EX_STYLE(0), self.dpi);
        }
        (r.right - r.left, r.bottom - r.top)
    }

    fn chip_text(&self, i: usize) -> Option<String> {
        let slot = &self.host().slots[i];
        let hk = slot.hotkey.as_ref()?;
        Some(if self.capture == Some(i) {
            "Premi la combinazione…".into()
        } else {
            hk.replace('+', " + ")
        })
    }

    fn layout(&self, dc: HDC) -> (Vec<CardLayout>, RECT, RECT) {
        let w = self.s(WIDTH);
        let m = self.s(MARGIN);
        let mut cards = Vec::new();
        for i in 0..self.host().slots.len() {
            let top = self.s(HEADER + i as i32 * (CARD_H + GAP));
            let card = RECT {
                left: m,
                top,
                right: w - m,
                bottom: top + self.s(CARD_H),
            };
            let mid = (card.top + card.bottom) / 2;
            let toggle = RECT {
                left: card.right - self.s(20 + TOGGLE_W),
                top: mid - self.s(TOGGLE_H) / 2,
                right: card.right - self.s(20),
                bottom: mid + self.s(TOGGLE_H) / 2,
            };
            let chip = self.chip_text(i).map(|t| {
                let tw = text_width(dc, self.fonts.body, &t);
                let right = toggle.left - self.s(20);
                RECT {
                    left: right - tw - self.s(24),
                    top: mid - self.s(CHIP_H) / 2,
                    right,
                    bottom: mid + self.s(CHIP_H) / 2,
                }
            });
            cards.push(CardLayout { card, chip, toggle });
        }
        let auto = RECT {
            left: w - m - self.s(TOGGLE_W),
            top: self.s(34),
            right: w - m,
            bottom: self.s(34 + TOGGLE_H),
        };
        let h = self.s(self.client_height());
        let link = RECT {
            left: m,
            top: h - self.s(40),
            right: m + self.s(130),
            bottom: h - self.s(16),
        };
        (cards, auto, link)
    }

    fn hit(&self, pt: POINT) -> Hit {
        unsafe {
            let dc = windows::Win32::Graphics::Gdi::GetDC(Some(self.hwnd));
            let (cards, auto, link) = self.layout(dc);
            windows::Win32::Graphics::Gdi::ReleaseDC(Some(self.hwnd), dc);
            let inside = |r: &RECT| pt.x >= r.left && pt.x < r.right && pt.y >= r.top && pt.y < r.bottom;
            for (i, c) in cards.iter().enumerate() {
                if inside(&c.toggle) {
                    return Hit::Toggle(i);
                }
                if c.chip.as_ref().is_some_and(inside) {
                    return Hit::Chip(i);
                }
            }
            if inside(&auto) {
                return Hit::Autostart;
            }
            if inside(&link) {
                return Hit::ConfigLink;
            }
        }
        Hit::None
    }

    fn click(&mut self, pt: POINT) {
        let hit = self.hit(pt);
        if self.capture.is_some() {
            // Any click ends recording; a click on another chip starts a new one.
            self.capture = None;
            self.host_mut().resume_hotkeys();
            if !matches!(hit, Hit::Chip(_)) {
                return;
            }
        }
        match hit {
            Hit::Toggle(i) => {
                let on = !self.host().slots[i].enabled;
                self.host_mut().set_enabled(i, on);
            }
            Hit::Chip(i) => {
                self.capture = Some(i);
                self.host_mut().suspend_hotkeys();
                unsafe {
                    let _ = SetFocus(Some(self.hwnd));
                }
            }
            Hit::Autostart => autostart::set_enabled(!autostart::is_enabled()),
            Hit::ConfigLink => {
                let p = wide(&config::path().display().to_string());
                unsafe {
                    ShellExecuteW(
                        None,
                        w!("open"),
                        PCWSTR(p.as_ptr()),
                        None,
                        None,
                        windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
                    );
                }
            }
            Hit::None => {}
        }
        self.refresh();
    }

    /// While recording: Esc cancels, a non-modifier key with modifiers is saved.
    fn record_key(&mut self, vk: u32) {
        let Some(i) = self.capture else { return };
        let down = |k: u16| unsafe { GetKeyState(k as i32) < 0 };
        if vk == VK_ESCAPE.0 as u32 {
            self.capture = None;
            self.host_mut().resume_hotkeys();
            return;
        }
        let is_modifier = matches!(vk, 0x10..=0x12 | 0x5B | 0x5C | 0xA0..=0xA5);
        if is_modifier {
            return;
        }
        let text = hotkey::format(
            down(VK_LWIN.0) || down(VK_RWIN.0),
            down(VK_CONTROL.0),
            down(VK_MENU.0),
            down(VK_SHIFT.0),
            vk,
        );
        if let Some(text) = text {
            self.capture = None;
            self.host_mut().resume_hotkeys();
            self.host_mut().set_hotkey(i, text);
        }
    }

    fn paint(&self) {
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(self.hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(self.hwnd, &mut rc);
            let dc = CreateCompatibleDC(Some(hdc));
            let bmp = CreateCompatibleBitmap(hdc, rc.right, rc.bottom);
            let old = SelectObject(dc, bmp.into());
            fill(dc, rc, BG);
            SetBkMode(dc, TRANSPARENT);
            let (cards, auto, link) = self.layout(dc);
            let host = self.host();
            let m = self.s(MARGIN);

            // Header.
            draw_text(
                dc,
                self.fonts.title,
                TEXT,
                "RustToys",
                RECT {
                    left: m,
                    top: self.s(18),
                    right: rc.right,
                    bottom: self.s(60),
                },
                DT_LEFT | DT_VCENTER,
            );
            let on = host.slots.iter().filter(|s| s.enabled).count();
            let summary = format!(
                "{on} di {} moduli attivi  ·  {:.1} MB di memoria  ·  un solo processo",
                host.slots.len(),
                private_memory_mb()
            );
            draw_text(
                dc,
                self.fonts.body,
                SUBTLE,
                &summary,
                RECT {
                    left: m,
                    top: self.s(62),
                    right: rc.right - m,
                    bottom: self.s(84),
                },
                DT_LEFT | DT_VCENTER,
            );
            draw_text(
                dc,
                self.fonts.body,
                TEXT,
                "Avvia con Windows",
                RECT {
                    left: m,
                    top: auto.top - self.s(4),
                    right: auto.left - self.s(12),
                    bottom: auto.bottom + self.s(4),
                },
                DT_RIGHT | DT_VCENTER,
            );
            self.toggle(dc, auto, autostart::is_enabled(), self.hover == Hit::Autostart);

            // Module cards.
            for (i, (slot, l)) in host.slots.iter().zip(&cards).enumerate() {
                round_rect(dc, l.card, self.s(8), CARD, None);
                let gx = l.card.left + self.s(18);
                let glyph_color = if slot.enabled { ACCENT } else { SUBTLE };
                draw_text(
                    dc,
                    self.fonts.glyph,
                    glyph_color,
                    &slot.module.glyph().to_string(),
                    RECT {
                        left: gx,
                        top: l.card.top,
                        right: gx + self.s(34),
                        bottom: l.card.bottom,
                    },
                    DT_CENTER | DT_VCENTER,
                );
                let tl = gx + self.s(50);
                let tr = l.chip.map_or(l.toggle.left, |c| c.left) - self.s(16);
                draw_text(
                    dc,
                    self.fonts.name,
                    TEXT,
                    slot.module.name(),
                    RECT {
                        left: tl,
                        top: l.card.top + self.s(14),
                        right: tr,
                        bottom: l.card.top + self.s(38),
                    },
                    DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
                );
                let (desc, desc_color) = match slot.status {
                    HotkeyStatus::Busy => (
                        "Scorciatoia già usata da un altro programma: cliccala per cambiarla",
                        DANGER,
                    ),
                    HotkeyStatus::Invalid => (
                        "Scorciatoia non valida: cliccala per registrarne una nuova",
                        DANGER,
                    ),
                    _ => (slot.module.description(), SUBTLE),
                };
                draw_text(
                    dc,
                    self.fonts.small,
                    desc_color,
                    desc,
                    RECT {
                        left: tl,
                        top: l.card.top + self.s(40),
                        right: tr,
                        bottom: l.card.top + self.s(60),
                    },
                    DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
                );

                if let (Some(chip), Some(text)) = (l.chip, self.chip_text(i)) {
                    let recording = self.capture == Some(i);
                    let hovered = self.hover == Hit::Chip(i);
                    let bg = if hovered && !recording {
                        rgb(0x45, 0x45, 0x45)
                    } else {
                        CHIP
                    };
                    round_rect(dc, chip, self.s(6), bg, recording.then_some(ACCENT));
                    let color = match slot.status {
                        _ if recording => ACCENT,
                        HotkeyStatus::Busy | HotkeyStatus::Invalid => DANGER,
                        _ if !slot.enabled => SUBTLE,
                        _ => TEXT,
                    };
                    draw_text(dc, self.fonts.body, color, &text, chip, DT_CENTER | DT_VCENTER);
                }
                self.toggle(dc, l.toggle, slot.enabled, self.hover == Hit::Toggle(i));
            }

            // Footer.
            let link_color = if self.hover == Hit::ConfigLink {
                TEXT
            } else {
                ACCENT
            };
            draw_text(
                dc,
                self.fonts.body,
                link_color,
                "Apri config.ini",
                link,
                DT_LEFT | DT_VCENTER,
            );
            draw_text(
                dc,
                self.fonts.small,
                SUBTLE,
                concat!("v", env!("CARGO_PKG_VERSION"), "  ·  Rust + Win32"),
                RECT {
                    left: link.right,
                    top: link.top,
                    right: rc.right - m,
                    bottom: link.bottom,
                },
                DT_RIGHT | DT_VCENTER,
            );

            let _ = BitBlt(hdc, 0, 0, rc.right, rc.bottom, Some(dc), 0, 0, SRCCOPY);
            SelectObject(dc, old);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(dc);
            let _ = EndPaint(self.hwnd, &ps);
        }
    }

    /// A Windows 11-style switch.
    fn toggle(&self, dc: HDC, r: RECT, on: bool, hovered: bool) {
        let h = r.bottom - r.top;
        let knob = h - self.s(if hovered { 8 } else { 10 });
        let pad = (h - knob) / 2;
        unsafe {
            if on {
                round_rect(dc, r, h / 2, ACCENT, None);
            } else {
                round_rect(dc, r, h / 2, BG, Some(SUBTLE));
            }
            let x = if on { r.right - pad - knob } else { r.left + pad };
            let brush = CreateSolidBrush(if on { ACCENT_TEXT } else { SUBTLE });
            let ob = SelectObject(dc, brush.into());
            let op = SelectObject(dc, GetStockObject(NULL_PEN));
            let _ = Ellipse(dc, x, r.top + pad, x + knob + 1, r.top + pad + knob + 1);
            SelectObject(dc, ob);
            SelectObject(dc, op);
            let _ = DeleteObject(brush.into());
        }
    }

    fn handle(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        let point = || POINT {
            x: (lp.0 & 0xFFFF) as i16 as i32,
            y: (lp.0 >> 16 & 0xFFFF) as i16 as i32,
        };
        match msg {
            WM_PAINT => self.paint(),
            WM_ERASEBKGND => return Some(LRESULT(1)),
            WM_MOUSEMOVE => {
                let hit = self.hit(point());
                if hit != self.hover {
                    self.hover = hit;
                    self.refresh();
                }
            }
            WM_SETCURSOR if (lp.0 & 0xFFFF) as u32 == 1 => unsafe {
                // HTCLIENT: a hand over anything clickable.
                let cursor = if self.hover == Hit::None {
                    IDC_ARROW
                } else {
                    IDC_HAND
                };
                SetCursor(LoadCursorW(None, cursor).ok());
                return Some(LRESULT(1));
            },
            WM_LBUTTONUP => self.click(point()),
            WM_KEYDOWN | WM_SYSKEYDOWN if self.capture.is_some() => {
                self.record_key(wp.0 as u32);
                self.refresh();
            }
            // Swallow the characters (and the Alt menu beep) produced while recording.
            WM_CHAR | WM_SYSCHAR if self.capture.is_some() => {}
            WM_ACTIVATE if wp.0 & 0xFFFF == 0 && self.capture.is_some() => {
                self.capture = None;
                self.host_mut().resume_hotkeys();
            }
            WM_DPICHANGED => unsafe {
                self.dpi = (wp.0 & 0xFFFF) as u32;
                self.fonts.delete();
                self.fonts = Fonts::new(self.dpi);
                let r = &*(lp.0 as *const RECT);
                let _ = SetWindowPos(
                    self.hwnd,
                    Some(HWND_TOP),
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                self.refresh();
            },
            WM_CLOSE => unsafe {
                let _ = DestroyWindow(self.hwnd);
            },
            _ => return None,
        }
        Some(LRESULT(0))
    }
}

impl Drop for Settings {
    fn drop(&mut self) {
        unsafe {
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.hwnd);
            for icon in self.icons {
                let _ = DestroyIcon(icon);
            }
        }
        // Hotkeys suspended for recording were already resumed by WM_ACTIVATE, which
        // closing the window sends before it is destroyed.
        self.fonts.delete();
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lp.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
    }
    let me = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Settings;
    if msg == WM_NCDESTROY {
        if let Some(s) = me.as_ref() {
            // The host owns the Settings box: let it drop it outside this callback.
            let _ = PostMessageW(Some((*s.host).hwnd), WM_APP_SETTINGS_CLOSED, WPARAM(0), LPARAM(0));
        }
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
    } else if let Some(s) = me.as_mut() {
        s.hwnd = hwnd;
        if let Some(r) = s.handle(msg, wp, lp) {
            return r;
        }
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

unsafe fn fill(dc: HDC, r: RECT, c: COLORREF) {
    let b = CreateSolidBrush(c);
    FillRect(dc, &r, b);
    let _ = DeleteObject(b.into());
}

/// Filled rounded rectangle, optionally with a 1 px border of another colour.
unsafe fn round_rect(dc: HDC, r: RECT, radius: i32, fill_color: COLORREF, border: Option<COLORREF>) {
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

unsafe fn draw_text(dc: HDC, font: HFONT, color: COLORREF, s: &str, mut r: RECT, fmt: DRAW_TEXT_FORMAT) {
    SelectObject(dc, font.into());
    SetTextColor(dc, color);
    let mut t = utf16(s);
    DrawTextW(dc, &mut t, &mut r, fmt | DT_SINGLELINE | DT_NOPREFIX);
}

fn text_width(dc: HDC, font: HFONT, s: &str) -> i32 {
    unsafe {
        SelectObject(dc, font.into());
        let t = utf16(s);
        let mut size = windows::Win32::Foundation::SIZE::default();
        let _ = GetTextExtentPoint32W(dc, &t, &mut size);
        size.cx
    }
}
