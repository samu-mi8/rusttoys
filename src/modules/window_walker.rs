//! Window Walker: an Alt+Tab replacement with search.
//!
//! The hotkey opens a list of the open windows, front to back (the same snapshot the
//! launcher's window switcher uses): type to filter, `Enter` switches, `Ctrl+W` or `Del`
//! closes the selected window. Nothing is watched while the list is hidden: the popup is
//! created the first time it is shown and the snapshot is taken again each time it opens.

use std::collections::HashMap;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DWM_WINDOW_CORNER_PREFERENCE,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, EndPaint,
    GetMonitorInfoW, InvalidateRect, MonitorFromPoint, SelectObject, SetBkMode, DT_BOTTOM, DT_CENTER,
    DT_END_ELLIPSIS, DT_LEFT, DT_RIGHT, DT_TOP, DT_VCENTER, FW_NORMAL, FW_SEMIBOLD, HBITMAP, HDC, HFONT,
    MONITORINFO, MONITOR_DEFAULTTONEAREST, PAINTSTRUCT, SRCCOPY, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, SetFocus, VIRTUAL_KEY, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_NEXT,
    VK_PRIOR, VK_RETURN, VK_SHIFT, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetCursorPos, GetForegroundWindow,
    GetWindowLongPtrW, IsIconic, IsWindowVisible, KillTimer, LoadCursorW, PostMessageW, RegisterClassExW,
    SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow, CS_DROPSHADOW, GWLP_USERDATA,
    HWND_TOPMOST, IDC_ARROW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, SWP_SHOWWINDOW, SW_HIDE, WM_ACTIVATE,
    WM_CHAR, WM_CLOSE, WM_DPICHANGED, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONUP, WM_MBUTTONUP, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_PAINT, WM_TIMER, WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use super::launcher::matcher::normalize;
use super::launcher::windows::{enumerate, OpenWindow};
use super::launcher::{draw_bitmap, load_icon};
use super::Module;
use crate::config::Config;
use crate::ui::{draw_text, fill, font, round_rect, text_width};
use crate::util::scale;

const CLASS: PCWSTR = w!("RustToysWindowWalker");
/// After a window is asked to close, the list is taken again once it had time to go
/// (or to refuse, with a "save changes?" prompt).
const REFRESH_TIMER: usize = 1;
const REFRESH_MS: u32 = 300;

// Layout, in 96-DPI pixels (the launcher's, plus a hint line).
const WIDTH: i32 = 680;
const INPUT_H: i32 = 60;
const ROW_H: i32 = 52;
const PAD: i32 = 8;
const ICON: i32 = 32;
const HINT_H: i32 = 30;

// Segoe Fluent Icons glyphs.
const GLYPH_SEARCH: char = '\u{E721}';
const GLYPH_WINDOW: char = '\u{E8A7}';
const GLYPH_TASK_VIEW: char = '\u{E7C4}';

#[derive(Default)]
pub struct WindowWalker {
    state: Option<Box<State>>,
}

impl Module for WindowWalker {
    fn id(&self) -> &'static str {
        "window_walker"
    }
    fn name(&self) -> &'static str {
        "Window Walker"
    }
    fn description(&self) -> &'static str {
        "Alt+Tab with search: type to find an open window, Enter switches, Ctrl+W closes it"
    }
    fn glyph(&self) -> char {
        GLYPH_TASK_VIEW
    }
    fn default_hotkey(&self) -> Option<&'static str> {
        Some("Win+Ctrl+W")
    }
    fn default_options(&self, cfg: &mut Config) {
        cfg.set_default("window_walker.max_rows", 8);
    }
    fn options(&self) -> &'static [crate::modules::OptionSpec] {
        use crate::modules::OptionSpec as O;
        const OPTIONS: &[O] = &[O::int(
            "max_rows",
            "Rows shown",
            "How many windows the list shows at once",
            1,
            20,
            1,
        )];
        OPTIONS
    }
    fn enable(&mut self, cfg: &Config) {
        let rows = cfg.usize("window_walker.max_rows", 8).clamp(1, 20);
        self.state = Some(State::new(rows));
    }
    fn disable(&mut self) {
        self.state = None; // Drop destroys the popup and frees the icons
    }
    fn activate(&mut self) {
        if let Some(s) = &mut self.state {
            s.toggle();
        }
    }
    fn in_tray(&self) -> bool {
        true
    }
}

// ---------------------------------------------------------------------------
// Pure helpers

/// Indices of the windows that match, given each window's score (0 = no match): best
/// first, and front to back among equal scores. An empty query keeps every window in
/// Z-order.
fn rank(scores: &[u32], query_empty: bool) -> Vec<usize> {
    if query_empty {
        return (0..scores.len()).collect();
    }
    let mut hits: Vec<usize> = (0..scores.len()).filter(|&i| scores[i] > 0).collect();
    // Stable sort: ties keep their Z-order.
    hits.sort_by_key(|&i| std::cmp::Reverse(scores[i]));
    hits
}

/// Row selected when the list opens or the query changes. Like Alt+Tab, with no query
/// the first row is the window you are leaving, so the second one is preselected and
/// `Enter` goes back to the previous window.
fn default_selection(query_empty: bool, first_is_active: bool, len: usize) -> usize {
    if query_empty && first_is_active && len > 1 {
        1
    } else {
        0
    }
}

/// Second line of a row: program name, and whether the window is minimized.
fn subtitle(process: &str, minimized: bool) -> String {
    match (process.is_empty(), minimized) {
        (true, false) => "Window".into(),
        (true, true) => "Minimized".into(),
        (false, false) => process.to_string(),
        (false, true) => format!("{process}  ·  minimized"),
    }
}

// ---------------------------------------------------------------------------
// Popup

struct Entry {
    win: OpenWindow,
    minimized: bool,
}

struct Fonts {
    query: HFONT,
    title: HFONT,
    subtitle: HFONT,
    glyph: HFONT,
}

impl Fonts {
    fn new(dpi: u32) -> Self {
        Self {
            query: font(21, FW_NORMAL.0, w!("Segoe UI"), dpi),
            title: font(15, FW_SEMIBOLD.0, w!("Segoe UI"), dpi),
            subtitle: font(12, FW_NORMAL.0, w!("Segoe UI"), dpi),
            glyph: font(20, FW_NORMAL.0, w!("Segoe Fluent Icons"), dpi),
        }
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        for f in [self.query, self.title, self.subtitle, self.glyph] {
            unsafe {
                let _ = DeleteObject(f.into());
            }
        }
    }
}

struct State {
    /// Created the first time the list is shown.
    hwnd: HWND,
    max_rows: usize,
    /// Open windows, front to back, snapshotted when the list opens.
    windows: Vec<Entry>,
    /// Window that was active when the list opened.
    active: isize,
    query: String,
    pending_surrogate: Option<u16>,
    /// Indices into `windows` that match the query, best first.
    visible: Vec<usize>,
    selected: usize,
    scroll: usize,
    /// Cursor position (screen coordinates) at the last accepted mouse move.
    last_mouse: POINT,
    dpi: u32,
    fonts: Option<Fonts>,
    /// Icons by executable path; `None` remembers a failed lookup.
    icons: HashMap<String, Option<HBITMAP>>,
}

impl State {
    fn new(max_rows: usize) -> Box<Self> {
        Box::new(Self {
            hwnd: HWND::default(),
            max_rows,
            windows: Vec::new(),
            active: 0,
            query: String::new(),
            pending_surrogate: None,
            visible: Vec::new(),
            selected: 0,
            scroll: 0,
            last_mouse: POINT::default(),
            dpi: 96,
            fonts: None,
            icons: HashMap::new(),
        })
    }

    fn ensure_window(&mut self) -> bool {
        if !self.hwnd.is_invalid() {
            return true;
        }
        unsafe {
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                style: CS_DROPSHADOW,
                lpfnWndProc: Some(wndproc),
                hInstance: hinst.into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: CLASS,
                ..Default::default()
            };
            RegisterClassExW(&wc);
            let Ok(hwnd) = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                CLASS,
                w!("Window Walker"),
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
                return false;
            };
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, self as *mut Self as isize);
            self.hwnd = hwnd;

            // Windows 11 look: rounded corners and a dark frame. Ignored on Windows 10.
            let corners = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &corners as *const _ as *const _,
                size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
            );
            crate::ui::apply_window_theme(hwnd);
        }
        true
    }

    fn is_open(&self) -> bool {
        !self.hwnd.is_invalid() && unsafe { IsWindowVisible(self.hwnd).as_bool() }
    }

    fn toggle(&mut self) {
        let shown = self.is_open() && unsafe { GetForegroundWindow() } == self.hwnd;
        if shown {
            self.hide();
        } else {
            self.show();
        }
    }

    fn s(&self, v: i32) -> i32 {
        scale(v, self.dpi)
    }

    fn rows(&self) -> usize {
        self.visible.len().clamp(1, self.max_rows)
    }

    fn height(&self) -> i32 {
        self.s(INPUT_H + self.rows() as i32 * ROW_H + 2 * PAD + HINT_H)
    }

    fn set_dpi(&mut self, dpi: u32) {
        if self.fonts.is_some() && dpi == self.dpi {
            return;
        }
        self.dpi = dpi;
        self.fonts = Some(Fonts::new(dpi));
        self.free_icons();
    }

    fn free_icons(&mut self) {
        for bmp in self.icons.drain().filter_map(|(_, b)| b) {
            unsafe {
                let _ = DeleteObject(bmp.into());
            }
        }
    }

    fn show(&mut self) {
        if !self.ensure_window() {
            return;
        }
        unsafe {
            self.active = GetForegroundWindow().0 as isize;
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            self.last_mouse = pt;
            let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let _ = GetMonitorInfoW(mon, &mut mi);
            let (mut dx, mut dy) = (96, 96);
            let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
            self.set_dpi(dx);

            self.snapshot();
            self.query.clear();
            self.pending_surrogate = None;
            self.filter();
            self.select_default();

            let work = mi.rcWork;
            let w = self.s(WIDTH);
            let x = work.left + (work.right - work.left - w) / 2;
            let y = work.top + (work.bottom - work.top) / 5;
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                x,
                y,
                w,
                self.height(),
                SWP_SHOWWINDOW,
            );
            let _ = SetForegroundWindow(self.hwnd);
            let _ = SetFocus(Some(self.hwnd));
            self.repaint();
        }
    }

    fn hide(&self) {
        if !self.hwnd.is_invalid() {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), REFRESH_TIMER);
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
        }
    }

    fn repaint(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn snapshot(&mut self) {
        self.windows = enumerate()
            .into_iter()
            .map(|win| Entry {
                minimized: unsafe { IsIconic(HWND(win.hwnd as *mut _)).as_bool() },
                win,
            })
            .collect();
    }

    /// Recomputes the visible windows for the query and resizes the popup. The caller
    /// picks the selection.
    fn filter(&mut self) {
        let q = normalize(self.query.trim());
        let scores: Vec<u32> = if q.is_empty() {
            vec![1; self.windows.len()]
        } else {
            self.windows.iter().map(|e| e.win.score(&q)).collect()
        };
        self.visible = rank(&scores, q.is_empty());
        if self.is_open() {
            unsafe {
                let _ = SetWindowPos(
                    self.hwnd,
                    None,
                    0,
                    0,
                    self.s(WIDTH),
                    self.height(),
                    SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
        self.repaint();
    }

    fn select_default(&mut self) {
        let first_is_active = self
            .visible
            .first()
            .is_some_and(|&i| self.windows[i].win.hwnd == self.active);
        let idx = default_selection(self.query.trim().is_empty(), first_is_active, self.visible.len());
        self.scroll = 0;
        self.select(idx);
    }

    /// Selects row `idx` (clamped) and scrolls it into view.
    fn select(&mut self, idx: usize) {
        self.selected = idx.min(self.visible.len().saturating_sub(1));
        let rows = self.rows();
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + rows {
            self.scroll = self.selected + 1 - rows;
        }
        // A shorter list may leave the scroll past its end.
        self.scroll = self.scroll.min(self.visible.len().saturating_sub(rows));
        self.repaint();
    }

    fn move_selection(&mut self, delta: isize) {
        if self.visible.is_empty() {
            return;
        }
        let last = self.visible.len() as isize - 1;
        self.select((self.selected as isize + delta).clamp(0, last) as usize);
    }

    /// Wraps around, like Alt+Tab.
    fn cycle(&mut self, forward: bool) {
        let n = self.visible.len();
        if n == 0 {
            return;
        }
        self.select(if forward {
            (self.selected + 1) % n
        } else {
            (self.selected + n - 1) % n
        });
    }

    fn row_at(&self, y: i32) -> Option<usize> {
        let top = self.s(INPUT_H + PAD);
        if y < top {
            return None;
        }
        let row = ((y - top) / self.s(ROW_H)) as usize;
        let idx = self.scroll + row;
        (row < self.rows() && idx < self.visible.len()).then_some(idx)
    }

    fn switch_to(&mut self, idx: usize) {
        let Some(&i) = self.visible.get(idx) else {
            return;
        };
        self.hide();
        self.windows[i].win.focus();
    }

    /// Asks the window to close (as its X button would) and drops it from the list at
    /// once; the list is taken again shortly after, in case the window refused.
    fn close_window(&mut self, idx: usize) {
        let Some(&i) = self.visible.get(idx) else {
            return;
        };
        let target = HWND(self.windows[i].win.hwnd as *mut _);
        // Fails for windows of elevated programs (UIPI): leave the list as it is.
        if unsafe { PostMessageW(Some(target), WM_CLOSE, WPARAM(0), LPARAM(0)) }.is_err() {
            return;
        }
        self.windows.remove(i);
        self.filter();
        self.select(idx);
        unsafe {
            SetTimer(Some(self.hwnd), REFRESH_TIMER, REFRESH_MS, None);
        }
    }

    /// Takes the list again, keeping the query and the selected window if it is still there.
    fn refresh(&mut self) {
        let keep = self.visible.get(self.selected).map(|&i| self.windows[i].win.hwnd);
        let old = self.selected;
        self.snapshot();
        self.filter();
        let idx = keep
            .and_then(|h| self.visible.iter().position(|&i| self.windows[i].win.hwnd == h))
            .unwrap_or(old);
        self.select(idx);
    }

    fn type_char(&mut self, unit: u16) {
        match unit {
            0x08 => {
                self.query.pop();
            }
            // Ctrl+Backspace: delete the last word.
            0x7F => {
                let trimmed = self.query.trim_end().len();
                self.query.truncate(trimmed);
                let cut = self
                    .query
                    .char_indices()
                    .rev()
                    .find(|(_, c)| c.is_whitespace())
                    .map_or(0, |(i, c)| i + c.len_utf8());
                self.query.truncate(cut);
            }
            u if u < 0x20 => return,
            0xD800..=0xDBFF => {
                self.pending_surrogate = Some(unit);
                return;
            }
            0xDC00..=0xDFFF => match self.pending_surrogate.take() {
                Some(high) => self.query.push_str(&String::from_utf16_lossy(&[high, unit])),
                None => return,
            },
            u => {
                if let Some(c) = char::from_u32(u as u32) {
                    self.query.push(c);
                }
            }
        }
        self.filter();
        self.select_default();
    }

    fn key_down(&mut self, vk: VIRTUAL_KEY) {
        let down = |k: VIRTUAL_KEY| unsafe { GetKeyState(k.0 as i32) < 0 };
        let (ctrl, shift) = (down(VK_CONTROL), down(VK_SHIFT));
        let page = self.rows() as isize;
        match vk {
            VK_ESCAPE => self.hide(),
            VK_DOWN => self.move_selection(1),
            VK_UP => self.move_selection(-1),
            VK_TAB => self.cycle(!shift),
            VK_NEXT => self.move_selection(page),
            VK_PRIOR => self.move_selection(-page),
            VK_HOME => self.select(0),
            VK_END => self.select(self.visible.len()),
            VK_RETURN => self.switch_to(self.selected),
            VK_DELETE => self.close_window(self.selected),
            VIRTUAL_KEY(0x57) if ctrl => self.close_window(self.selected), // Ctrl+W
            _ => {}
        }
    }

    fn icon_for(&mut self, path: &str) -> Option<HBITMAP> {
        if let Some(b) = self.icons.get(path) {
            return *b;
        }
        let bmp = unsafe { load_icon(path, self.s(ICON)) };
        self.icons.insert(path.to_string(), bmp);
        bmp
    }

    fn paint(&mut self) {
        let t = crate::ui::theme();
        if self.fonts.is_none() {
            return;
        }
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(self.hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(self.hwnd, &mut rc);
            let (w, h) = (rc.right, rc.bottom);

            // Double buffering: draw everything off-screen, then blit once.
            let dc = CreateCompatibleDC(Some(hdc));
            let bmp = CreateCompatibleBitmap(hdc, w, h);
            let old = SelectObject(dc, bmp.into());
            fill(dc, rc, t.bg);
            SetBkMode(dc, TRANSPARENT);
            self.paint_search(dc, w);
            self.paint_rows(dc, w);
            self.paint_hints(dc, w, h);

            let _ = BitBlt(hdc, 0, 0, w, h, Some(dc), 0, 0, SRCCOPY);
            SelectObject(dc, old);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(dc);
            let _ = EndPaint(self.hwnd, &ps);
        }
    }

    fn paint_search(&self, dc: HDC, w: i32) {
        let t = crate::ui::theme();
        let Some(fonts) = &self.fonts else { return };
        let input_h = self.s(INPUT_H);
        draw_text(
            dc,
            fonts.glyph,
            t.subtle,
            &GLYPH_SEARCH.to_string(),
            RECT {
                left: self.s(18),
                top: 0,
                right: self.s(50),
                bottom: input_h,
            },
            DT_CENTER | DT_VCENTER,
        );
        let count = format!("{} of {}", self.visible.len(), self.windows.len());
        let count_w = text_width(dc, fonts.subtitle, &count);
        let text_left = self.s(58);
        let text_right = w - self.s(20) - count_w - self.s(12);
        draw_text(
            dc,
            fonts.subtitle,
            t.subtle,
            &count,
            RECT {
                left: text_right,
                top: 0,
                right: w - self.s(20),
                bottom: input_h,
            },
            DT_RIGHT | DT_VCENTER,
        );
        let caret_x = if self.query.is_empty() {
            draw_text(
                dc,
                fonts.query,
                t.subtle,
                "Search open windows",
                RECT {
                    left: text_left,
                    top: 0,
                    right: text_right,
                    bottom: input_h,
                },
                DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
            );
            text_left
        } else {
            let width = text_width(dc, fonts.query, &self.query);
            // Keep the end of a long query (where the caret is) in view.
            let align = if width > text_right - text_left {
                DT_RIGHT
            } else {
                DT_LEFT
            };
            draw_text(
                dc,
                fonts.query,
                t.text,
                &self.query,
                RECT {
                    left: text_left,
                    top: 0,
                    right: text_right,
                    bottom: input_h,
                },
                align | DT_VCENTER,
            );
            (text_left + width).min(text_right)
        };
        let half = self.s(12);
        fill(
            dc,
            RECT {
                left: caret_x + 1,
                top: input_h / 2 - half,
                right: caret_x + 1 + self.s(2).max(1),
                bottom: input_h / 2 + half,
            },
            t.accent,
        );
        fill(
            dc,
            RECT {
                left: 0,
                top: input_h - 1,
                right: w,
                bottom: input_h,
            },
            t.line,
        );
    }

    fn paint_rows(&mut self, dc: HDC, w: i32) {
        let t = crate::ui::theme();
        let row_h = self.s(ROW_H);
        let list_top = self.s(INPUT_H + PAD);
        let icon = self.s(ICON);
        if self.visible.is_empty() {
            let Some(fonts) = &self.fonts else { return };
            let text = if self.windows.is_empty() {
                "No open windows"
            } else {
                "No open window matches this search"
            };
            draw_text(
                dc,
                fonts.title,
                t.subtle,
                text,
                RECT {
                    left: self.s(PAD + 14),
                    top: list_top,
                    right: w - self.s(PAD + 14),
                    bottom: list_top + row_h,
                },
                DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
            );
            return;
        }
        let end = (self.scroll + self.rows()).min(self.visible.len());
        for (slot, idx) in (self.scroll..end).enumerate() {
            let top = list_top + slot as i32 * row_h;
            let row = RECT {
                left: self.s(PAD),
                top,
                right: w - self.s(PAD),
                bottom: top + row_h,
            };
            if idx == self.selected {
                round_rect(dc, row, self.s(6), t.selected, None);
                let mid = top + row_h / 2;
                round_rect(
                    dc,
                    RECT {
                        left: row.left,
                        top: mid - self.s(9),
                        right: row.left + self.s(3),
                        bottom: mid + self.s(9),
                    },
                    self.s(2),
                    t.accent,
                    None,
                );
            }
            let i = self.visible[idx];
            let icon_x = row.left + self.s(14);
            let icon_y = top + (row_h - icon) / 2;
            let image = self.windows[i].win.image.clone();
            let bitmap = if image.is_empty() {
                None
            } else {
                self.icon_for(&image)
            };
            let Some(fonts) = &self.fonts else { return };
            match bitmap {
                Some(b) => unsafe { draw_bitmap(dc, b, icon_x, icon_y, icon) },
                None => draw_text(
                    dc,
                    fonts.glyph,
                    t.text,
                    &GLYPH_WINDOW.to_string(),
                    RECT {
                        left: icon_x,
                        top: icon_y,
                        right: icon_x + icon,
                        bottom: icon_y + icon,
                    },
                    DT_CENTER | DT_VCENTER,
                ),
            }
            let e = &self.windows[i];
            let tl = icon_x + icon + self.s(14);
            let split = top + row_h * 11 / 20;
            draw_text(
                dc,
                fonts.title,
                t.text,
                &e.win.title,
                RECT {
                    left: tl,
                    top,
                    right: row.right - self.s(12),
                    bottom: split,
                },
                DT_LEFT | DT_BOTTOM | DT_END_ELLIPSIS,
            );
            draw_text(
                dc,
                fonts.subtitle,
                t.subtle,
                &subtitle(&e.win.process, e.minimized),
                RECT {
                    left: tl,
                    top: split + self.s(1),
                    right: row.right - self.s(12),
                    bottom: top + row_h,
                },
                DT_LEFT | DT_TOP | DT_END_ELLIPSIS,
            );
        }

        // Scroll indicator when not every window fits.
        let rows = self.rows();
        if self.visible.len() > rows {
            let track = rows as i32 * row_h;
            let thumb = (track * rows as i32 / self.visible.len() as i32).max(self.s(16));
            let max_scroll = (self.visible.len() - rows) as i32;
            let y = list_top + (track - thumb) * self.scroll as i32 / max_scroll;
            round_rect(
                dc,
                RECT {
                    left: w - self.s(5),
                    top: y,
                    right: w - self.s(2),
                    bottom: y + thumb,
                },
                self.s(2),
                t.line,
                None,
            );
        }
    }

    fn paint_hints(&self, dc: HDC, w: i32, h: i32) {
        let t = crate::ui::theme();
        let Some(fonts) = &self.fonts else { return };
        let hint_top = h - self.s(HINT_H);
        fill(
            dc,
            RECT {
                left: 0,
                top: hint_top,
                right: w,
                bottom: hint_top + 1,
            },
            t.line,
        );
        draw_text(
            dc,
            fonts.subtitle,
            t.subtle,
            "Enter switches  ·  Ctrl+W or Del closes the window  ·  Esc hides",
            RECT {
                left: self.s(20),
                top: hint_top,
                right: w - self.s(20),
                bottom: h,
            },
            DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
        );
    }

    fn handle(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_PAINT => self.paint(),
            WM_ERASEBKGND => return Some(LRESULT(1)),
            WM_ACTIVATE if wp.0 & 0xFFFF == 0 => self.hide(), // WA_INACTIVE: clicked elsewhere
            WM_CLOSE => self.hide(),
            WM_KEYDOWN => self.key_down(VIRTUAL_KEY(wp.0 as u16)),
            WM_CHAR => self.type_char(wp.0 as u16),
            WM_TIMER if wp.0 == REFRESH_TIMER => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), REFRESH_TIMER);
                }
                if self.is_open() {
                    self.refresh();
                }
            }
            WM_MOUSEMOVE => {
                // Windows also sends WM_MOUSEMOVE when the popup appears or resizes under
                // a still cursor; only a real move should steal the keyboard selection.
                let mut screen = POINT::default();
                unsafe {
                    let _ = GetCursorPos(&mut screen);
                }
                if screen != self.last_mouse {
                    self.last_mouse = screen;
                    let y = (lp.0 >> 16 & 0xFFFF) as i16 as i32;
                    if let Some(i) = self.row_at(y).filter(|&i| i != self.selected) {
                        self.selected = i;
                        self.repaint();
                    }
                }
            }
            WM_LBUTTONUP => {
                if let Some(i) = self.row_at((lp.0 >> 16 & 0xFFFF) as i16 as i32) {
                    self.switch_to(i);
                }
            }
            WM_MBUTTONUP => {
                // Middle click closes, as on a browser tab.
                if let Some(i) = self.row_at((lp.0 >> 16 & 0xFFFF) as i16 as i32) {
                    self.close_window(i);
                }
            }
            WM_MOUSEWHEEL => {
                let delta = (wp.0 >> 16 & 0xFFFF) as i16 as isize;
                self.move_selection(-delta / 120 * 3);
            }
            WM_DPICHANGED => {
                self.set_dpi((wp.0 & 0xFFFF) as u32);
                self.filter();
                self.select(self.selected);
            }
            _ => return None,
        }
        Some(LRESULT(0))
    }
}

impl Drop for State {
    fn drop(&mut self) {
        if !self.hwnd.is_invalid() {
            unsafe {
                // Detach first so no message reaches a half-dropped state.
                SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(self.hwnd);
            }
        }
        self.free_icons();
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut State;
    if let Some(s) = state.as_mut() {
        if let Some(r) = s.handle(msg, wp, lp) {
            return r;
        }
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_query_keeps_z_order() {
        assert_eq!(rank(&[1, 1, 1], true), [0, 1, 2]);
        assert_eq!(rank(&[], true), Vec::<usize>::new());
    }

    #[test]
    fn matches_rank_best_first_then_front_to_back() {
        assert_eq!(rank(&[0, 450, 900, 450, 0], false), [2, 1, 3]);
        assert_eq!(rank(&[0, 0], false), Vec::<usize>::new());
    }

    #[test]
    fn previous_window_is_preselected_like_alt_tab() {
        assert_eq!(default_selection(true, true, 5), 1);
        assert_eq!(default_selection(true, true, 1), 0);
        assert_eq!(default_selection(true, false, 5), 0, "active window not listed");
        assert_eq!(
            default_selection(false, true, 5),
            0,
            "searching picks the best match"
        );
        assert_eq!(default_selection(true, true, 0), 0);
    }

    #[test]
    fn subtitles_read_naturally() {
        assert_eq!(subtitle("chrome", false), "chrome");
        assert_eq!(subtitle("chrome", true), "chrome  ·  minimized");
        assert_eq!(subtitle("", false), "Window");
        assert_eq!(subtitle("", true), "Minimized");
    }
}
