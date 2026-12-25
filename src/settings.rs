//! The Settings window: lists every module, switches it on and off, records new
//! hotkeys (click the hotkey, press the combination) and edits each module's options
//! (the chevron on a card opens them in rows beneath it).
//!
//! Like the rest of RustToys it is drawn with GDI and exists only while open: closing
//! it frees its window, fonts and icons.

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateSolidBrush, DeleteDC, DeleteObject,
    Ellipse, EndPaint, GetDC, GetMonitorInfoW, GetStockObject, IntersectClipRect, InvalidateRect,
    MonitorFromPoint, ReleaseDC, RestoreDC, SaveDC, ScreenToClient, SelectObject, SetBkMode, DT_CENTER,
    DT_END_ELLIPSIS, DT_LEFT, DT_RIGHT, DT_VCENTER, FW_NORMAL, FW_SEMIBOLD, HDC, HFONT, MONITORINFO,
    MONITOR_DEFAULTTONEAREST, NULL_PEN, PAINTSTRUCT, SRCCOPY, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, SetFocus, VK_BACK, VK_CONTROL, VK_DELETE, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_LWIN,
    VK_MENU, VK_RETURN, VK_RIGHT, VK_RWIN, VK_SHIFT, VK_TAB,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow, GetClientRect, GetCursorPos,
    GetWindowLongPtrW, IsIconic, IsWindow, LoadCursorW, PostMessageW, RegisterClassExW, SendMessageW,
    SetCursor, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow, CREATESTRUCTW,
    GWLP_USERDATA, HICON, HWND_TOP, ICON_BIG, ICON_SMALL, IDC_ARROW, IDC_HAND, IDC_IBEAM, SWP_NOACTIVATE,
    SWP_NOZORDER, SW_RESTORE, SW_SHOW, WHEEL_DELTA, WINDOW_EX_STYLE, WM_ACTIVATE, WM_CHAR, WM_CLOSE,
    WM_DPICHANGED, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCCREATE,
    WM_NCDESTROY, WM_PAINT, WM_RBUTTONUP, WM_SETCURSOR, WM_SETICON, WM_SYSCHAR, WM_SYSKEYDOWN, WNDCLASSEXW,
    WS_CAPTION, WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU,
};

use crate::options::{parse_bool, parse_color, OptionKind, OptionSpec};
use crate::settings_editors::{self, Editor, WM_APP_EDITOR_CLOSED};
use crate::ui::{apply_window_theme, draw_text, fill, font, round_rect, text_width, theme};
use crate::util::{app_icon, clipboard_text, private_memory_mb, scale, set_clipboard_text, wide};
use crate::{autostart, config, hotkey, Host, HotkeyStatus, WM_APP_SETTINGS_CLOSED};

const CLASS: PCWSTR = w!("RustToysSettings");

// Layout, in 96-DPI pixels.
const WIDTH: i32 = 760;
const MARGIN: i32 = 24;
const HEADER: i32 = 112;
const CARD_H: i32 = 64;
const GAP: i32 = 8;
const FOOTER: i32 = 56;
const TOGGLE_W: i32 = 44;
const TOGGLE_H: i32 = 22;
const CHIP_H: i32 = 30;
/// The options chevron at the right end of a card.
const CHEVRON: i32 = 28;
/// One option row under an expanded card.
const ROW_H: i32 = 50;
/// Space below the last option row.
const ROWS_PAD: i32 = 6;
/// Stepper buttons and colour swatches.
const BTN: i32 = 28;
const FIELD_H: i32 = 28;
const VALUE_W: i32 = 72;
const HEX_W: i32 = 96;
const TEXT_W: i32 = 300;
/// Longest text a field accepts, in characters.
const MAX_FIELD: usize = 2000;

const GLYPH_CHEVRON_DOWN: char = '\u{E70D}';
const GLYPH_CHEVRON_UP: char = '\u{E70E}';
const GLYPH_CHEVRON_RIGHT: char = '\u{E76C}';
const GLYPH_ADD: char = '\u{E710}';
const GLYPH_REMOVE: char = '\u{E738}';

/// The pieces of an option row that react to the mouse.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Part {
    Toggle,
    Minus,
    Plus,
    Field,
    Choice,
    Swatch,
    /// Opens an editor window (`settings_editors.rs`).
    Button,
}

#[derive(Clone, Copy, PartialEq)]
enum Hit {
    None,
    Toggle(usize),
    Chip(usize),
    /// The header of a card with options: opens or closes them.
    Expand(usize),
    /// Module, option, part.
    Opt(usize, usize, Part),
    Autostart,
    Theme,
    ConfigLink,
}

struct RowLayout {
    row: RECT,
    parts: Vec<(Part, RECT)>,
}

struct CardLayout {
    card: RECT,
    /// The top part of the card, with the name, hotkey and switch.
    head: RECT,
    chip: Option<RECT>,
    toggle: RECT,
    /// Only for modules with options.
    chevron: Option<RECT>,
    /// Only while the options are open.
    rows: Vec<RowLayout>,
}

/// The text field being edited.
struct Edit {
    slot: usize,
    opt: usize,
    text: Vec<char>,
    /// In characters.
    caret: usize,
    /// Everything is selected: typing replaces it (as when the field was just clicked).
    all: bool,
    /// Why the last Enter was refused.
    error: Option<&'static str>,
    /// First half of a UTF-16 surrogate pair typed with `WM_CHAR`.
    high: Option<u16>,
}

impl Edit {
    fn text(&self) -> String {
        self.text.iter().collect()
    }

    fn insert(&mut self, s: &str) {
        if self.all {
            self.text.clear();
            self.caret = 0;
            self.all = false;
        }
        for c in s.chars().filter(|c| !c.is_control()) {
            if self.text.len() >= MAX_FIELD {
                break;
            }
            self.text.insert(self.caret, c);
            self.caret += 1;
        }
        self.error = None;
    }
}

struct Fonts {
    title: HFONT,
    name: HFONT,
    body: HFONT,
    small: HFONT,
    glyph: HFONT,
    icon: HFONT,
}

impl Fonts {
    fn new(dpi: u32) -> Self {
        let f = |px: i32, weight: u32, face: PCWSTR| font(px, weight, face, dpi);
        Self {
            title: f(28, FW_SEMIBOLD.0, w!("Segoe UI")),
            name: f(15, FW_SEMIBOLD.0, w!("Segoe UI")),
            body: f(13, FW_NORMAL.0, w!("Segoe UI")),
            small: f(12, FW_NORMAL.0, w!("Segoe UI")),
            glyph: f(22, FW_NORMAL.0, w!("Segoe Fluent Icons")),
            icon: f(12, FW_NORMAL.0, w!("Segoe Fluent Icons")),
        }
    }

    fn delete(&self) {
        for f in [
            self.title, self.name, self.body, self.small, self.glyph, self.icon,
        ] {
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
    /// How far the module list is scrolled, in physical pixels.
    scroll: i32,
    /// Modules whose options are open.
    expanded: Vec<bool>,
    edit: Option<Edit>,
    /// Option row (module, option) last clicked: only this one takes wheel notches, so
    /// scrolling the list never changes a value the cursor happens to pass over.
    focus: Option<(usize, usize)>,
    /// The editor window opened by an option's button, if any (it closes with this one).
    editor: Option<Box<Editor>>,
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
                scroll: 0,
                expanded: vec![false; (*host).slots.len()],
                edit: None,
                focus: None,
                editor: None,
            });
            let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
            let work = mi.rcWork;
            let (w, h) = me.window_size(style);
            // Many modules: keep the window on screen and scroll the list instead.
            let h = h.min((work.bottom - work.top) * 9 / 10);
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
            apply_window_theme(hwnd);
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
        HEADER + self.cards_height() + FOOTER
    }

    /// The options module `i` declares.
    fn specs(&self, i: usize) -> &'static [OptionSpec] {
        self.host().slots.get(i).map_or(&[], |s| s.module.options())
    }

    fn is_expanded(&self, i: usize) -> bool {
        self.expanded.get(i).copied().unwrap_or(false) && !self.specs(i).is_empty()
    }

    /// Height of card `i`, with its options when open, in 96-DPI pixels.
    fn card_height(&self, i: usize) -> i32 {
        if self.is_expanded(i) {
            CARD_H + self.specs(i).len() as i32 * ROW_H + ROWS_PAD
        } else {
            CARD_H
        }
    }

    /// Height of all module cards, in 96-DPI pixels.
    fn cards_height(&self) -> i32 {
        let n = self.host().slots.len();
        ((0..n).map(|i| self.card_height(i) + GAP).sum::<i32>() - GAP).max(0)
    }

    /// Current client height, in physical pixels.
    fn view_height(&self) -> i32 {
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut rc);
        }
        rc.bottom
    }

    /// The part of the window where cards scroll, in physical pixels.
    fn cards_area(&self) -> (i32, i32) {
        (self.s(HEADER), self.view_height() - self.s(FOOTER))
    }

    fn max_scroll(&self) -> i32 {
        let (top, bottom) = self.cards_area();
        (self.s(self.cards_height()) - (bottom - top)).max(0)
    }

    fn cursor(&self) -> POINT {
        unsafe {
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let _ = ScreenToClient(self.hwnd, &mut pt);
            pt
        }
    }

    fn scroll_by(&mut self, delta: i32) {
        let next = (self.scroll + delta).clamp(0, self.max_scroll());
        if next != self.scroll {
            self.scroll = next;
            self.hover = self.hit(self.cursor());
            self.refresh();
        }
    }

    /// Scrolls so that card `i` (with its open options) is in view, as far as it fits.
    fn ensure_visible(&mut self, i: usize) {
        let top96 = HEADER + (0..i).map(|k| self.card_height(k) + GAP).sum::<i32>();
        let top = self.s(top96) - self.scroll;
        let bottom = top + self.s(self.card_height(i));
        let (area_top, area_bottom) = self.cards_area();
        let over = bottom + self.s(GAP) - area_bottom;
        if over > 0 {
            self.scroll_by(over.min((top - area_top).max(0)));
        }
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
            "Press the combination…".into()
        } else {
            hk.replace('+', " + ")
        })
    }

    /// The controls of an option row whose right edge is `right`, centred on `mid`.
    fn row_parts(&self, dc: HDC, spec: &OptionSpec, right: i32, mid: i32) -> Vec<(Part, RECT)> {
        let rect = |left: i32, w: i32, h: i32| RECT {
            left,
            top: mid - h / 2,
            right: left + w,
            bottom: mid - h / 2 + h,
        };
        let (btn, field_h) = (self.s(BTN), self.s(FIELD_H));
        match spec.kind {
            OptionKind::Bool => {
                let w = self.s(TOGGLE_W);
                vec![(Part::Toggle, rect(right - w, w, self.s(TOGGLE_H)))]
            }
            OptionKind::Int { .. } | OptionKind::Float { .. } => {
                let plus = rect(right - btn, btn, btn);
                let vw = self.s(VALUE_W);
                let field = rect(plus.left - self.s(4) - vw, vw, field_h);
                let minus = rect(field.left - self.s(4) - btn, btn, btn);
                vec![(Part::Minus, minus), (Part::Field, field), (Part::Plus, plus)]
            }
            OptionKind::Choice(choices) => {
                let widest = choices
                    .iter()
                    .map(|(_, label)| text_width(dc, self.fonts.body, label))
                    .max()
                    .unwrap_or(0);
                let w = widest + self.s(44);
                vec![(Part::Choice, rect(right - w, w, self.s(CHIP_H)))]
            }
            OptionKind::Color => {
                let hw = self.s(HEX_W);
                let field = rect(right - hw, hw, field_h);
                let swatch = rect(field.left - self.s(8) - btn, btn, btn);
                vec![(Part::Swatch, swatch), (Part::Field, field)]
            }
            OptionKind::Text => {
                let tw = self.s(TEXT_W);
                vec![(Part::Field, rect(right - tw, tw, field_h))]
            }
            OptionKind::Button(label) => {
                let w = text_width(dc, self.fonts.body, label) + self.s(32);
                vec![(Part::Button, rect(right - w, w, self.s(CHIP_H)))]
            }
        }
    }

    fn layout(&self, dc: HDC) -> (Vec<CardLayout>, RECT, RECT, RECT) {
        let w = self.s(WIDTH);
        let m = self.s(MARGIN);
        let mut cards = Vec::new();
        let mut y = HEADER;
        for i in 0..self.host().slots.len() {
            let height = self.card_height(i);
            let top = self.s(y) - self.scroll;
            y += height + GAP;
            let card = RECT {
                left: m,
                top,
                right: w - m,
                bottom: top + self.s(height),
            };
            let head = RECT {
                bottom: top + self.s(CARD_H),
                ..card
            };
            let mid = (head.top + head.bottom) / 2;
            let specs = self.specs(i);
            let chevron = (!specs.is_empty()).then(|| RECT {
                left: card.right - self.s(14 + CHEVRON),
                top: mid - self.s(CHEVRON) / 2,
                right: card.right - self.s(14),
                bottom: mid + self.s(CHEVRON) / 2,
            });
            // Switches and option controls end here on every card, chevron or not.
            let controls_right = card.right - self.s(14 + CHEVRON + 12);
            let toggle = RECT {
                left: controls_right - self.s(TOGGLE_W),
                top: mid - self.s(TOGGLE_H) / 2,
                right: controls_right,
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
            let mut rows = Vec::new();
            if self.is_expanded(i) {
                for (j, spec) in specs.iter().enumerate() {
                    let rt = head.bottom + self.s(j as i32 * ROW_H);
                    let row = RECT {
                        top: rt,
                        bottom: rt + self.s(ROW_H),
                        ..card
                    };
                    let parts = self.row_parts(dc, spec, controls_right, (row.top + row.bottom) / 2);
                    rows.push(RowLayout { row, parts });
                }
            }
            cards.push(CardLayout {
                card,
                head,
                chip,
                toggle,
                chevron,
                rows,
            });
        }
        let auto = RECT {
            left: w - m - self.s(TOGGLE_W),
            top: self.s(34),
            right: w - m,
            bottom: self.s(34 + TOGGLE_H),
        };
        let theme_w = text_width(dc, self.fonts.body, crate::theme::preference().label()) + self.s(24);
        let theme_chip = RECT {
            left: w - m - theme_w,
            top: self.s(66),
            right: w - m,
            bottom: self.s(92),
        };
        let h = self.view_height();
        let link = RECT {
            left: m,
            top: h - self.s(40),
            right: m + self.s(130),
            bottom: h - self.s(16),
        };
        (cards, auto, theme_chip, link)
    }

    fn with_layout<R>(&self, f: impl FnOnce(HDC, &[CardLayout], RECT, RECT, RECT) -> R) -> R {
        unsafe {
            let dc = GetDC(Some(self.hwnd));
            let (cards, auto, theme_chip, link) = self.layout(dc);
            let r = f(dc, &cards, auto, theme_chip, link);
            ReleaseDC(Some(self.hwnd), dc);
            r
        }
    }

    fn hit(&self, pt: POINT) -> Hit {
        let (area_top, area_bottom) = self.cards_area();
        let in_cards = pt.y >= area_top && pt.y < area_bottom;
        self.with_layout(|_, cards, auto, theme_chip, link| {
            let inside = |r: &RECT| pt.x >= r.left && pt.x < r.right && pt.y >= r.top && pt.y < r.bottom;
            for (i, c) in cards.iter().enumerate().filter(|_| in_cards) {
                if inside(&c.toggle) {
                    return Hit::Toggle(i);
                }
                if c.chip.as_ref().is_some_and(inside) {
                    return Hit::Chip(i);
                }
                for (j, row) in c.rows.iter().enumerate() {
                    if let Some((part, _)) = row.parts.iter().find(|(_, r)| inside(r)) {
                        return Hit::Opt(i, j, *part);
                    }
                }
                if c.chevron.is_some() && inside(&c.head) {
                    return Hit::Expand(i);
                }
            }
            if inside(&auto) {
                return Hit::Autostart;
            }
            if inside(&theme_chip) {
                return Hit::Theme;
            }
            if inside(&link) {
                return Hit::ConfigLink;
            }
            Hit::None
        })
    }

    /// Where the text of an edited field starts, left of its box, so the caret stays
    /// visible: 0 until the caret passes the right edge.
    fn field_offset(&self, caret_x: i32, inner_width: i32) -> i32 {
        (caret_x - inner_width + self.s(2)).max(0)
    }

    fn field_inner(&self, r: RECT) -> RECT {
        RECT {
            left: r.left + self.s(8),
            right: r.right - self.s(8),
            ..r
        }
    }

    /// The character position under `x` in the field being edited.
    fn caret_at(&self, x: i32) -> Option<usize> {
        let e = self.edit.as_ref()?;
        self.with_layout(|dc, cards, _, _, _| {
            let row = cards.get(e.slot)?.rows.get(e.opt)?;
            let (_, r) = row.parts.iter().find(|(p, _)| *p == Part::Field)?;
            let inner = self.field_inner(*r);
            let width = |n: usize| text_width(dc, self.fonts.body, &e.text[..n].iter().collect::<String>());
            let offset = self.field_offset(width(e.caret), inner.right - inner.left);
            let target = x - inner.left + offset;
            (0..=e.text.len()).min_by_key(|&n| (width(n) - target).abs())
        })
    }

    fn set_option(&mut self, i: usize, j: usize, value: &str) {
        if let Some(spec) = self.specs(i).get(j) {
            self.host_mut().set_option_value(i, spec.key, value);
        }
    }

    /// A -/+ click, a wheel notch or a click on a choice or switch.
    fn step_option(&mut self, i: usize, j: usize, dir: i32) {
        let Some(spec) = self.specs(i).get(j).copied() else {
            return;
        };
        let value = self.host().option_value(i, spec.key);
        if let Some(next) = spec.kind.step(&value, dir) {
            self.set_option(i, j, &next);
        }
    }

    fn start_edit(&mut self, i: usize, j: usize) {
        let Some(spec) = self.specs(i).get(j).copied() else {
            return;
        };
        let value = self.host().option_value(i, spec.key);
        let text: Vec<char> = spec.kind.edit_text(&value).chars().collect();
        self.edit = Some(Edit {
            slot: i,
            opt: j,
            caret: text.len(),
            text,
            all: true,
            error: None,
            high: None,
        });
        unsafe {
            let _ = SetFocus(Some(self.hwnd));
        }
    }

    /// Saves the field being edited. `false`, with the reason shown under the label, if
    /// its text is not a valid value.
    fn commit_edit(&mut self) -> bool {
        let Some(mut e) = self.edit.take() else {
            return true;
        };
        let Some(spec) = self.specs(e.slot).get(e.opt).copied() else {
            return true;
        };
        match spec.kind.normalize(&e.text()) {
            Ok(value) => {
                self.set_option(e.slot, e.opt, &value);
                true
            }
            Err(reason) => {
                e.error = Some(reason);
                self.edit = Some(e);
                false
            }
        }
    }

    /// Focus moved elsewhere: keep a valid edit, drop an invalid one.
    fn end_edit(&mut self) {
        if !self.commit_edit() {
            self.edit = None;
        }
    }

    fn edit_key(&mut self, vk: u32) {
        let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) < 0 };
        let vk = vk as u16;
        if vk == VK_RETURN.0 || vk == VK_TAB.0 {
            self.commit_edit();
            return;
        }
        if vk == VK_ESCAPE.0 {
            self.edit = None;
            return;
        }
        let hwnd = self.hwnd;
        let Some(e) = self.edit.as_mut() else { return };
        let len = e.text.len();
        match vk {
            v if v == VK_LEFT.0 => {
                e.caret = if e.all { 0 } else { e.caret.saturating_sub(1) };
                e.all = false;
            }
            v if v == VK_RIGHT.0 => {
                e.caret = if e.all { len } else { (e.caret + 1).min(len) };
                e.all = false;
            }
            v if v == VK_HOME.0 => {
                e.caret = 0;
                e.all = false;
            }
            v if v == VK_END.0 => {
                e.caret = len;
                e.all = false;
            }
            v if v == VK_BACK.0 || v == VK_DELETE.0 => {
                if e.all {
                    e.text.clear();
                    e.caret = 0;
                    e.all = false;
                } else if v == VK_BACK.0 && e.caret > 0 {
                    // Ctrl+Backspace deletes back to the start of the word.
                    let mut from = e.caret - 1;
                    if ctrl {
                        while from > 0 && e.text[from - 1].is_whitespace() {
                            from -= 1;
                        }
                        while from > 0 && !e.text[from - 1].is_whitespace() {
                            from -= 1;
                        }
                    }
                    e.text.drain(from..e.caret);
                    e.caret = from;
                } else if v == VK_DELETE.0 && e.caret < len {
                    e.text.remove(e.caret);
                }
                e.error = None;
            }
            0x41 if ctrl => e.all = true, // Ctrl+A
            0x43 if ctrl => {
                // Ctrl+C copies the whole field.
                set_clipboard_text(hwnd, &e.text());
            }
            0x56 if ctrl => {
                // Ctrl+V pastes the first line of the clipboard.
                if let Some(text) = clipboard_text(hwnd) {
                    let line = text.lines().next().unwrap_or_default().to_string();
                    e.insert(&line);
                }
            }
            _ => {}
        }
    }

    fn edit_char(&mut self, unit: u16) {
        let Some(e) = self.edit.as_mut() else { return };
        let c = match unit {
            0xD800..=0xDBFF => {
                e.high = Some(unit);
                return;
            }
            0xDC00..=0xDFFF => match e.high.take() {
                Some(high) => char::decode_utf16([high, unit]).next().and_then(Result::ok),
                None => None,
            },
            _ => char::from_u32(unit as u32),
        };
        // Control characters (Enter, Tab, Esc, Backspace, Ctrl+letter) come as keys.
        if let Some(c) = c.filter(|c| !c.is_control()) {
            e.insert(&c.to_string());
        }
    }

    fn toggle_expanded(&mut self, i: usize) {
        let n = self.host().slots.len();
        if self.expanded.len() < n {
            self.expanded.resize(n, false);
        }
        let Some(open) = self.expanded.get_mut(i) else {
            return;
        };
        *open = !*open;
        let open = *open;
        if self.edit.as_ref().is_some_and(|e| e.slot == i) {
            self.edit = None;
        }
        if self.focus.is_some_and(|(s, _)| s == i) {
            self.focus = None;
        }
        self.scroll = self.scroll.min(self.max_scroll());
        if open {
            self.ensure_visible(i);
        }
        self.hover = self.hit(self.cursor());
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
        if let Some(e) = &self.edit {
            if hit == Hit::Opt(e.slot, e.opt, Part::Field) {
                // A click inside the field being edited moves the caret.
                if let Some(caret) = self.caret_at(pt.x) {
                    if let Some(e) = self.edit.as_mut() {
                        e.caret = caret;
                        e.all = false;
                    }
                }
                self.refresh();
                return;
            }
            self.end_edit();
        }
        self.focus = match hit {
            Hit::Opt(i, j, _) => Some((i, j)),
            _ => None,
        };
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
            Hit::Expand(i) => self.toggle_expanded(i),
            Hit::Opt(i, j, part) => match part {
                Part::Toggle | Part::Plus | Part::Choice => self.step_option(i, j, 1),
                Part::Minus => self.step_option(i, j, -1),
                Part::Field | Part::Swatch => self.start_edit(i, j),
                Part::Button => self.open_editor(i, j),
            },
            Hit::Autostart => autostart::set_enabled(!autostart::is_enabled()),
            Hit::Theme => {
                let next = crate::theme::preference().next();
                self.host_mut().set_theme(next);
            }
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

    /// The editor behind an option's button. One editor at a time: another one with
    /// unsaved changes comes to the front instead of being replaced.
    fn open_editor(&mut self, i: usize, j: usize) {
        let Some(spec) = self.specs(i).get(j).copied() else {
            return;
        };
        if let Some(e) = &self.editor {
            if e.is_for(i, spec.key) || e.is_dirty() {
                e.bring_to_front();
                return;
            }
        }
        self.editor = None;
        self.editor = Editor::open(self.host, self.hwnd, i, spec.key);
    }

    /// A right click on a choice goes back one.
    fn right_click(&mut self, pt: POINT) {
        if let Hit::Opt(i, j, Part::Choice) = self.hit(pt) {
            if self.edit.is_some() {
                self.end_edit();
            }
            self.focus = Some((i, j));
            self.step_option(i, j, -1);
            self.refresh();
        }
    }

    /// The wheel over a number or a choice changes it once that row was clicked (it has
    /// the focus); anywhere else, or before a click, it scrolls the list.
    fn wheel(&mut self, notches: i32, screen: POINT) {
        let mut pt = screen;
        unsafe {
            let _ = ScreenToClient(self.hwnd, &mut pt);
        }
        if let Hit::Opt(i, j, part) = self.hit(pt) {
            let steps = self.focus == Some((i, j))
                && matches!(part, Part::Minus | Part::Plus | Part::Field | Part::Choice)
                && matches!(
                    self.specs(i).get(j).map(|s| s.kind),
                    Some(OptionKind::Int { .. } | OptionKind::Float { .. } | OptionKind::Choice(_))
                );
            let editing = self.edit.as_ref().is_some_and(|e| e.slot == i && e.opt == j);
            if steps && !editing {
                if self.edit.is_some() {
                    self.end_edit();
                }
                // Choices cycle forward on wheel down, like a list; numbers grow on wheel up.
                let dir = match part {
                    Part::Choice => -notches.signum(),
                    _ => notches.signum(),
                };
                for _ in 0..notches.unsigned_abs().max(1) {
                    self.step_option(i, j, dir);
                }
                self.refresh();
                return;
            }
        }
        self.scroll_by(-notches * self.s(CARD_H + GAP));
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
            let t = theme();
            fill(dc, rc, t.bg);
            SetBkMode(dc, TRANSPARENT);
            let (cards, auto, theme_chip, link) = self.layout(dc);
            let host = self.host();
            let m = self.s(MARGIN);
            let (area_top, area_bottom) = self.cards_area();

            // Module cards.
            for (i, (slot, l)) in host.slots.iter().zip(&cards).enumerate() {
                if l.card.bottom < area_top || l.card.top > area_bottom {
                    continue;
                }
                round_rect(dc, l.card, self.s(8), t.card, Some(t.card_border));
                let gx = l.card.left + self.s(18);
                let glyph_color = if slot.enabled { t.accent } else { t.subtle };
                draw_text(
                    dc,
                    self.fonts.glyph,
                    glyph_color,
                    &slot.module.glyph().to_string(),
                    RECT {
                        left: gx,
                        right: gx + self.s(34),
                        ..l.head
                    },
                    DT_CENTER | DT_VCENTER,
                );
                let tl = gx + self.s(50);
                let tr = l.chip.map_or(l.toggle.left, |c| c.left) - self.s(16);
                draw_text(
                    dc,
                    self.fonts.name,
                    t.text,
                    slot.module.name(),
                    RECT {
                        left: tl,
                        top: l.head.top + self.s(10),
                        right: tr,
                        bottom: l.head.top + self.s(33),
                    },
                    DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
                );
                let (desc, desc_color) = match slot.status {
                    HotkeyStatus::Busy => (
                        "Hotkey taken by another program: click it to pick another one",
                        t.danger,
                    ),
                    HotkeyStatus::Invalid => ("Invalid hotkey: click it to record a new one", t.danger),
                    _ => (slot.module.description(), t.subtle),
                };
                draw_text(
                    dc,
                    self.fonts.small,
                    desc_color,
                    desc,
                    RECT {
                        left: tl,
                        top: l.head.top + self.s(33),
                        right: tr,
                        bottom: l.head.top + self.s(54),
                    },
                    DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
                );

                if let (Some(chip), Some(text)) = (l.chip, self.chip_text(i)) {
                    let recording = self.capture == Some(i);
                    let hovered = self.hover == Hit::Chip(i);
                    let bg = if hovered && !recording {
                        t.chip_hover
                    } else {
                        t.chip
                    };
                    round_rect(dc, chip, self.s(6), bg, recording.then_some(t.accent));
                    let color = match slot.status {
                        _ if recording => t.accent,
                        HotkeyStatus::Busy | HotkeyStatus::Invalid => t.danger,
                        _ if !slot.enabled => t.subtle,
                        _ => t.text,
                    };
                    draw_text(dc, self.fonts.body, color, &text, chip, DT_CENTER | DT_VCENTER);
                }
                self.toggle(dc, l.toggle, slot.enabled, self.hover == Hit::Toggle(i));

                if let Some(chevron) = l.chevron {
                    let open = self.is_expanded(i);
                    let hovered = self.hover == Hit::Expand(i);
                    if hovered {
                        round_rect(dc, chevron, self.s(4), t.chip_hover, None);
                    }
                    let glyph = if open {
                        GLYPH_CHEVRON_UP
                    } else {
                        GLYPH_CHEVRON_DOWN
                    };
                    draw_text(
                        dc,
                        self.fonts.icon,
                        if hovered { t.text } else { t.subtle },
                        &glyph.to_string(),
                        chevron,
                        DT_CENTER | DT_VCENTER,
                    );
                }

                if !l.rows.is_empty() {
                    fill(
                        dc,
                        RECT {
                            left: l.card.left + self.s(18),
                            top: l.head.bottom,
                            right: l.card.right - self.s(18),
                            bottom: l.head.bottom + 1,
                        },
                        t.line,
                    );
                }
                let specs = slot.module.options();
                for (j, (row, spec)) in l.rows.iter().zip(specs).enumerate() {
                    self.paint_row(dc, i, j, spec, row, tl);
                }
            }

            // Header, drawn over the cards scrolled beneath it.
            fill(
                dc,
                RECT {
                    left: 0,
                    top: 0,
                    right: rc.right,
                    bottom: self.s(HEADER),
                },
                t.bg,
            );
            draw_text(
                dc,
                self.fonts.title,
                t.text,
                "RustToys",
                RECT {
                    left: m,
                    top: self.s(18),
                    right: rc.right,
                    bottom: self.s(60),
                },
                DT_LEFT | DT_VCENTER,
            );
            let theme_label_left = theme_chip.left - self.s(12) - text_width(dc, self.fonts.body, "Theme");
            let on = host.slots.iter().filter(|s| s.enabled).count();
            let summary = format!(
                "{on} of {} modules on  ·  {:.1} MB of memory  ·  one process",
                host.slots.len(),
                private_memory_mb()
            );
            draw_text(
                dc,
                self.fonts.body,
                t.subtle,
                &summary,
                RECT {
                    left: m,
                    top: self.s(62),
                    right: theme_label_left - self.s(12),
                    bottom: self.s(84),
                },
                DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
            );
            draw_text(
                dc,
                self.fonts.body,
                t.text,
                "Start with Windows",
                RECT {
                    left: m,
                    top: auto.top - self.s(4),
                    right: auto.left - self.s(12),
                    bottom: auto.bottom + self.s(4),
                },
                DT_RIGHT | DT_VCENTER,
            );
            self.toggle(dc, auto, autostart::is_enabled(), self.hover == Hit::Autostart);
            draw_text(
                dc,
                self.fonts.body,
                t.text,
                "Theme",
                RECT {
                    left: theme_label_left,
                    top: theme_chip.top,
                    right: theme_chip.left - self.s(12),
                    bottom: theme_chip.bottom,
                },
                DT_RIGHT | DT_VCENTER,
            );
            let theme_bg = if self.hover == Hit::Theme {
                t.chip_hover
            } else {
                t.chip
            };
            round_rect(dc, theme_chip, self.s(6), theme_bg, None);
            draw_text(
                dc,
                self.fonts.body,
                t.text,
                crate::theme::preference().label(),
                theme_chip,
                DT_CENTER | DT_VCENTER,
            );

            // Footer, also over the cards.
            fill(
                dc,
                RECT {
                    left: 0,
                    top: area_bottom,
                    right: rc.right,
                    bottom: rc.bottom,
                },
                t.bg,
            );
            let max = self.max_scroll();
            if max > 0 {
                // A thin scroll indicator to the right of the cards.
                let track = area_bottom - area_top;
                let content = track + max;
                let thumb_h = (track * track / content).max(self.s(24));
                let thumb_top = area_top + (track - thumb_h) * self.scroll / max;
                round_rect(
                    dc,
                    RECT {
                        left: rc.right - self.s(MARGIN) + self.s(8),
                        top: thumb_top,
                        right: rc.right - self.s(MARGIN) + self.s(12),
                        bottom: thumb_top + thumb_h,
                    },
                    self.s(2),
                    t.chip_hover,
                    None,
                );
            }
            let link_color = if self.hover == Hit::ConfigLink {
                t.text
            } else {
                t.accent
            };
            draw_text(
                dc,
                self.fonts.body,
                link_color,
                "Open config.ini",
                link,
                DT_LEFT | DT_VCENTER,
            );
            draw_text(
                dc,
                self.fonts.small,
                t.subtle,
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

    /// One option row: label and help on the left (`left` is where text starts), the
    /// control on the right.
    fn paint_row(&self, dc: HDC, i: usize, j: usize, spec: &OptionSpec, row: &RowLayout, left: i32) {
        let t = theme();
        let value = self.host().option_value(i, spec.key);
        let edit = self.edit.as_ref().filter(|e| e.slot == i && e.opt == j);
        let text_right = row
            .parts
            .iter()
            .map(|(_, r)| r.left)
            .min()
            .unwrap_or(row.row.right)
            - self.s(16);
        draw_text(
            dc,
            self.fonts.body,
            t.text,
            spec.label,
            RECT {
                left,
                top: row.row.top + self.s(7),
                right: text_right,
                bottom: row.row.top + self.s(27),
            },
            DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
        );
        let (help, help_color) = match edit.and_then(|e| e.error) {
            Some(error) => (error.to_string(), t.danger),
            // An editor's row says how many rules or snippets there are.
            None => match spec.kind {
                OptionKind::Button(_) => (
                    settings_editors::summary(self.host(), i, spec.key).unwrap_or_else(|| spec.help.into()),
                    t.subtle,
                ),
                _ => (spec.help.to_string(), t.subtle),
            },
        };
        draw_text(
            dc,
            self.fonts.small,
            help_color,
            &help,
            RECT {
                left,
                top: row.row.top + self.s(27),
                right: text_right,
                bottom: row.row.top + self.s(45),
            },
            DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
        );
        // The row that takes wheel notches shows it with accent borders on its controls.
        let focus_border = (self.focus == Some((i, j))).then_some(t.accent);
        for &(part, r) in &row.parts {
            let hovered = self.hover == Hit::Opt(i, j, part);
            match part {
                Part::Toggle => self.toggle(dc, r, parse_bool(&value).unwrap_or(false), hovered),
                Part::Minus | Part::Plus => {
                    round_rect(
                        dc,
                        r,
                        self.s(4),
                        if hovered { t.chip_hover } else { t.chip },
                        focus_border,
                    );
                    let glyph = if part == Part::Plus {
                        GLYPH_ADD
                    } else {
                        GLYPH_REMOVE
                    };
                    draw_text(
                        dc,
                        self.fonts.icon,
                        t.text,
                        &glyph.to_string(),
                        r,
                        DT_CENTER | DT_VCENTER,
                    );
                }
                Part::Choice => {
                    round_rect(
                        dc,
                        r,
                        self.s(6),
                        if hovered { t.chip_hover } else { t.chip },
                        focus_border,
                    );
                    let chevron_left = r.right - self.s(26);
                    draw_text(
                        dc,
                        self.fonts.body,
                        t.text,
                        &spec.kind.display(&value),
                        RECT {
                            left: r.left + self.s(12),
                            right: chevron_left,
                            ..r
                        },
                        DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
                    );
                    draw_text(
                        dc,
                        self.fonts.icon,
                        t.subtle,
                        &GLYPH_CHEVRON_RIGHT.to_string(),
                        RECT {
                            left: chevron_left,
                            right: r.right - self.s(8),
                            ..r
                        },
                        DT_CENTER | DT_VCENTER,
                    );
                }
                Part::Swatch => {
                    let color = edit
                        .and_then(|e| parse_color(&e.text()))
                        .or_else(|| parse_color(&value));
                    match color {
                        // The chosen colour itself, not a theme colour.
                        Some(rgb) => {
                            let bgr = COLORREF((rgb & 0xFF) << 16 | (rgb & 0xFF00) | (rgb >> 16 & 0xFF));
                            round_rect(dc, r, self.s(4), bgr, Some(t.border));
                        }
                        None => round_rect(dc, r, self.s(4), t.chip, Some(t.danger)),
                    }
                }
                Part::Field => {
                    let numeric = matches!(spec.kind, OptionKind::Int { .. } | OptionKind::Float { .. });
                    self.field(dc, r, &spec.kind.display(&value), edit, hovered, numeric);
                }
                Part::Button => {
                    let label = match spec.kind {
                        OptionKind::Button(label) => label,
                        _ => "",
                    };
                    round_rect(
                        dc,
                        r,
                        self.s(6),
                        if hovered { t.chip_hover } else { t.chip },
                        None,
                    );
                    draw_text(dc, self.fonts.body, t.text, label, r, DT_CENTER | DT_VCENTER);
                }
            }
        }
    }

    /// A text box: the stored value, or the text being typed with its caret.
    fn field(&self, dc: HDC, r: RECT, text: &str, edit: Option<&Edit>, hovered: bool, center: bool) {
        let t = theme();
        let border = match (edit, hovered) {
            (Some(e), _) if e.error.is_some() => t.danger,
            (Some(_), _) => t.accent,
            (None, true) => t.subtle,
            (None, false) => t.card_border,
        };
        round_rect(dc, r, self.s(4), t.bg, Some(border));
        let inner = self.field_inner(r);
        let Some(e) = edit else {
            let align = if center { DT_CENTER } else { DT_LEFT };
            draw_text(
                dc,
                self.fonts.body,
                t.text,
                text,
                inner,
                align | DT_VCENTER | DT_END_ELLIPSIS,
            );
            return;
        };
        let typed = e.text();
        let full = text_width(dc, self.fonts.body, &typed);
        let before: String = e.text[..e.caret].iter().collect();
        let caret_x = text_width(dc, self.fonts.body, &before);
        let x0 = inner.left - self.field_offset(caret_x, inner.right - inner.left);
        let band = RECT {
            top: r.top + self.s(5),
            bottom: r.bottom - self.s(5),
            ..r
        };
        unsafe {
            let saved = SaveDC(dc);
            IntersectClipRect(dc, inner.left - 1, r.top, inner.right + 1, r.bottom);
            let color = if e.all && !e.text.is_empty() {
                fill(
                    dc,
                    RECT {
                        left: x0,
                        right: x0 + full,
                        ..band
                    },
                    t.accent,
                );
                t.accent_text
            } else {
                t.text
            };
            draw_text(
                dc,
                self.fonts.body,
                color,
                &typed,
                RECT {
                    left: x0,
                    right: x0 + full + self.s(4),
                    ..r
                },
                DT_LEFT | DT_VCENTER,
            );
            if !e.all || e.text.is_empty() {
                let x = x0 + caret_x;
                fill(
                    dc,
                    RECT {
                        left: x,
                        right: x + self.s(1).max(1),
                        ..band
                    },
                    t.text,
                );
            }
            let _ = RestoreDC(dc, saved);
        }
    }

    /// A Windows 11-style switch.
    fn toggle(&self, dc: HDC, r: RECT, on: bool, hovered: bool) {
        let t = theme();
        let h = r.bottom - r.top;
        let knob = h - self.s(if hovered { 8 } else { 10 });
        let pad = (h - knob) / 2;
        unsafe {
            if on {
                round_rect(dc, r, h / 2, t.accent, None);
            } else {
                round_rect(dc, r, h / 2, t.bg, Some(t.subtle));
            }
            let x = if on { r.right - pad - knob } else { r.left + pad };
            let brush = CreateSolidBrush(if on { t.accent_text } else { t.subtle });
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
                // HTCLIENT: an I-beam over text fields, a hand over anything clickable.
                let cursor = match self.hover {
                    Hit::None => IDC_ARROW,
                    Hit::Opt(_, _, Part::Field) => IDC_IBEAM,
                    _ => IDC_HAND,
                };
                SetCursor(LoadCursorW(None, cursor).ok());
                return Some(LRESULT(1));
            },
            WM_LBUTTONUP => self.click(point()),
            WM_RBUTTONUP => self.right_click(point()),
            WM_MOUSEWHEEL => {
                let notches = (wp.0 >> 16 & 0xFFFF) as i16 as i32 / WHEEL_DELTA as i32;
                // The wheel reports screen coordinates.
                self.wheel(notches, point());
            }
            WM_KEYDOWN | WM_SYSKEYDOWN if self.capture.is_some() => {
                self.record_key(wp.0 as u32);
                self.refresh();
            }
            // Swallow the characters (and the Alt menu beep) produced while recording.
            WM_CHAR | WM_SYSCHAR if self.capture.is_some() => {}
            WM_KEYDOWN if self.edit.is_some() => {
                self.edit_key(wp.0 as u32);
                self.refresh();
            }
            WM_CHAR if self.edit.is_some() => {
                self.edit_char(wp.0 as u16);
                self.refresh();
            }
            WM_ACTIVATE if wp.0 & 0xFFFF == 0 => {
                if self.capture.is_some() {
                    self.capture = None;
                    self.host_mut().resume_hotkeys();
                }
                if self.edit.is_some() {
                    self.end_edit();
                    self.refresh();
                }
                if self.focus.take().is_some() {
                    self.refresh();
                }
                return None;
            }
            WM_DPICHANGED => unsafe {
                self.dpi = (wp.0 & 0xFFFF) as u32;
                self.scroll = 0;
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
            WM_APP_EDITOR_CLOSED => {
                // Only if it is still the current editor (a replaced one is gone already).
                if self.editor.as_ref().is_some_and(|e| e.hwnd().0 as usize == wp.0) {
                    self.editor = None;
                }
            }
            WM_CLOSE => unsafe {
                // An editor with unsaved changes asks first; "Cancel" there keeps both open.
                if let Some(e) = self.editor.as_ref().filter(|e| e.is_dirty()) {
                    let editor = e.hwnd();
                    SendMessageW(editor, WM_CLOSE, None, None);
                    if IsWindow(Some(editor)).as_bool() {
                        return Some(LRESULT(0));
                    }
                }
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
