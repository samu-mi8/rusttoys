//! Crop And Lock: keep an eye on part of a window. The hotkey freezes the active
//! window; drag over the part you care about and it becomes a small window of its own,
//! always on top, showing that part **live** (a progress bar, a chat, a video).
//!
//! The copy is a DWM thumbnail: the compositor draws it straight from the original
//! window, so no pixels are copied and nothing runs in RustToys to keep it updated.
//! Clicking the copy brings the original to the front. Each copy checks once a second
//! whether its original still exists, and closes when it is gone.
//!
//! A copy can be made see-through (`Ctrl+wheel` or its right-click menu, 100% down to
//! 30%, through a layered window) and click-through (`T` or the menu: clicks land on
//! whatever is below). A click-through window cannot be clicked back, so the module
//! hotkey (or its tray entry) first makes every copy clickable again.
//!
//! With the second hotkey (or `Tab` in the selector) the crop holds the **real** window
//! instead of a copy: see [`reparent`].

use std::sync::atomic::{AtomicPtr, AtomicU8, Ordering};
use std::sync::Mutex;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DwmRegisterThumbnail, DwmUnregisterThumbnail, DwmUpdateThumbnailProperties,
    DWMWA_EXTENDED_FRAME_BOUNDS, DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION,
    DWM_TNP_RECTSOURCE, DWM_TNP_SOURCECLIENTAREAONLY, DWM_TNP_VISIBLE,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, EndPaint,
    InvalidateRect, MonitorFromRect, SelectObject, SetBkMode, DT_CENTER, DT_VCENTER, FW_NORMAL, HDC, HFONT,
    MONITOR_DEFAULTTONEAREST, PAINTSTRUCT, SRCCOPY, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, VK_ESCAPE, VK_TAB};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClassNameW, GetClientRect, GetForegroundWindow,
    GetWindowLongPtrW, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow,
    KillTimer, LoadCursorW, RegisterClassExW, SetForegroundWindow, SetLayeredWindowAttributes, SetTimer,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, CREATESTRUCTW, GWLP_USERDATA, GWL_EXSTYLE, HWND_TOPMOST,
    IDC_CROSS, IDC_HAND, LWA_ALPHA, SWP_SHOWWINDOW, SW_RESTORE, SW_SHOWNORMAL, WINDOW_STYLE, WM_ACTIVATE,
    WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCCREATE,
    WM_NCDESTROY, WM_PAINT, WM_RBUTTONUP, WM_SIZE, WM_TIMER, WNDCLASSEXW, WS_CAPTION, WS_EX_LAYERED,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_MINIMIZEBOX, WS_OVERLAPPED, WS_POPUP, WS_SYSMENU,
    WS_THICKFRAME,
};

mod reparent;

/// Default of `crop_and_lock.reparent_hotkey` (the Shortcut Guide shows it too).
pub use reparent::DEFAULT_HOTKEY as DEFAULT_REPARENT_HOTKEY;

use super::Module;
use crate::tray::{show_menu, MenuEntry};
use crate::ui::{apply_window_theme, dim, draw_text, fill, font, round_rect, text_width, theme, ScreenShot};
use crate::util::{scale, utf16};

const SELECT_CLASS: PCWSTR = w!("RustToysCropSelect");
const CROP_CLASS: PCWSTR = w!("RustToysCrop");
const ALIVE_TIMER: usize = 1;
/// Smallest crop, in physical pixels.
const MIN_SIZE: i32 = 12;
/// Lowest opacity of a copy, in percent: below this it is easy to lose on screen.
const MIN_OPACITY: u8 = 30;
/// Opacity steps of `Ctrl+wheel` and of the menu, in percent.
const OPACITY_STEP: u8 = 10;

/// Opacity of new copies (`crop_and_lock.opacity`), in percent.
static DEFAULT_OPACITY: AtomicU8 = AtomicU8::new(100);
/// The module hotkey as configured, for the click-through notification.
static HOTKEY: Mutex<String> = Mutex::new(String::new());

/// The next opacity after one `Ctrl+wheel` notch: multiples of [`OPACITY_STEP`] within
/// [`MIN_OPACITY`]..=100 (an odd value from `config.ini` snaps to the next step).
fn step_opacity(current: u8, up: bool) -> u8 {
    let c = current.clamp(MIN_OPACITY, 100);
    let next = if up {
        (c / OPACITY_STEP + 1) * OPACITY_STEP
    } else {
        (c.div_ceil(OPACITY_STEP) - 1) * OPACITY_STEP
    };
    next.clamp(MIN_OPACITY, 100)
}

/// A percentage as the 0-255 alpha of a layered window.
fn alpha(percent: u8) -> u8 {
    ((percent.min(100) as u32 * 255 + 50) / 100) as u8
}

#[derive(Default)]
pub struct CropAndLock;

impl Module for CropAndLock {
    fn id(&self) -> &'static str {
        "crop_and_lock"
    }
    fn name(&self) -> &'static str {
        "Crop And Lock"
    }
    fn description(&self) -> &'static str {
        "Crops part of the active window into a live copy that stays on top"
    }
    fn glyph(&self) -> char {
        '\u{E7A8}' // Crop
    }
    fn default_hotkey(&self) -> Option<&'static str> {
        Some("Win+Alt+T")
    }
    fn default_options(&self, cfg: &mut crate::config::Config) {
        cfg.set_default("crop_and_lock.opacity", 100);
        cfg.set_default("crop_and_lock.reparent_hotkey", reparent::DEFAULT_HOTKEY);
    }
    fn options(&self) -> &'static [super::OptionSpec] {
        use super::OptionSpec as O;
        const OPTIONS: &[O] = &[
            O::int(
                "opacity",
                "Opacity of new copies",
                "Percent; Ctrl+wheel or right-click on a copy changes it",
                MIN_OPACITY as i64,
                100,
                10,
            ),
            O::text(
                "reparent_hotkey",
                "Hotkey for the real window",
                "Crops the real, usable window instead of a copy (empty: off; Tab also switches)",
            ),
        ];
        OPTIONS
    }
    fn enable(&mut self, cfg: &crate::config::Config) {
        register_classes();
        reparent::register_classes();
        reparent::install_panic_restore();
        self.reconfigure(cfg);
    }
    /// Keeps the open crops: only the defaults for new ones (and the second hotkey) change.
    fn reconfigure(&mut self, cfg: &crate::config::Config) {
        let opacity = cfg
            .usize("crop_and_lock.opacity", 100)
            .clamp(MIN_OPACITY as usize, 100);
        DEFAULT_OPACITY.store(opacity as u8, Ordering::Relaxed);
        *HOTKEY.lock().unwrap() = cfg.str("crop_and_lock.hotkey", "Win+Alt+T");
        reparent::set_hotkey(&cfg.str("crop_and_lock.reparent_hotkey", reparent::DEFAULT_HOTKEY));
    }
    fn disable(&mut self) {
        close_selector();
        let crops: Vec<isize> = CROPS.lock().unwrap().drain(..).collect();
        for hwnd in crops {
            unsafe {
                let _ = DestroyWindow(HWND(hwnd as *mut _));
            }
        }
        // Every real window goes back where it was before the module lets go.
        reparent::close_all();
        reparent::set_hotkey("");
    }
    fn activate(&mut self) {
        // A click-through copy cannot be clicked: the hotkey is the way back.
        let released = release_click_through();
        if released > 0 {
            let what = if released == 1 {
                "The copy is"
            } else {
                "The copies are"
            };
            crate::notify(
                "Crop And Lock",
                &format!("{what} clickable again. Press the hotkey again to crop something else."),
            );
            return;
        }
        toggle_selector(false);
    }
    fn in_tray(&self) -> bool {
        true
    }
}

fn register_classes() {
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        for (class, proc, cursor) in [
            (SELECT_CLASS, select_proc as WndProc, IDC_CROSS),
            (CROP_CLASS, crop_proc as WndProc, IDC_HAND),
        ] {
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(proc),
                hInstance: hinst.into(),
                hCursor: LoadCursorW(None, cursor).unwrap_or_default(),
                lpszClassName: class,
                ..Default::default()
            };
            RegisterClassExW(&wc);
        }
    }
}

type WndProc = unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT;

/// Open crop windows, closed when the module is switched off.
static CROPS: Mutex<Vec<isize>> = Mutex::new(Vec::new());

/// Skips the desktop, the taskbar, minimized windows and our own windows.
fn croppable(hwnd: HWND) -> bool {
    if hwnd.is_invalid() || unsafe { IsIconic(hwnd).as_bool() } || is_own(hwnd) {
        return false;
    }
    !["Progman", "WorkerW", "Shell_TrayWnd", "Shell_SecondaryTrayWnd"].contains(&class_of(hwnd).as_str())
}

/// Whether a window belongs to RustToys itself.
fn is_own(hwnd: HWND) -> bool {
    let mut pid = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        pid == GetCurrentProcessId()
    }
}

fn class_of(hwnd: HWND) -> String {
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) } as usize;
    String::from_utf16_lossy(&buf[..n])
}

/// The effective DPI of the monitor showing most of `r` (the window being cropped may be
/// DPI-unaware, and then `GetDpiForWindow` says 96 whatever the monitor).
fn dpi_at(r: RECT) -> u32 {
    let (mut x, mut y) = (96, 96);
    unsafe {
        let monitor = MonitorFromRect(&r, MONITOR_DEFAULTTONEAREST);
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y);
    }
    x.max(y).max(96)
}

/// The title of a crop window: the original's, marked as cropped. Null-terminated.
fn crop_title(target: HWND) -> Vec<u16> {
    let mut buf = [0u16; 256];
    let n = unsafe { GetWindowTextW(target, &mut buf) } as usize;
    let title = String::from_utf16_lossy(&buf[..n]);
    let title = if title.is_empty() {
        "Cropped window".to_string()
    } else {
        format!("{title} (cropped)")
    };
    let mut wide_title = utf16(&title);
    wide_title.push(0);
    wide_title
}

/// The visible frame of a window (without the invisible resize borders), on screen.
fn frame_of(hwnd: HWND) -> Option<RECT> {
    let mut r = RECT::default();
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut r as *mut _ as *mut _,
            size_of::<RECT>() as u32,
        )
        .ok()?;
    }
    (r.right > r.left && r.bottom > r.top).then_some(r)
}

/// `size` scaled to fit inside `area` keeping its aspect ratio, centred.
fn fit_centered(size: (i32, i32), area: RECT) -> RECT {
    let (aw, ah) = (area.right - area.left, area.bottom - area.top);
    if size.0 <= 0 || size.1 <= 0 || aw <= 0 || ah <= 0 {
        return area;
    }
    let s = (aw as f64 / size.0 as f64).min(ah as f64 / size.1 as f64);
    let (w, h) = (
        (size.0 as f64 * s).round() as i32,
        (size.1 as f64 * s).round() as i32,
    );
    let (x, y) = (area.left + (aw - w) / 2, area.top + (ah - h) / 2);
    RECT {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    }
}

// ---------------------------------------------------------------------------
// Choosing the part to keep

struct Selector {
    hwnd: HWND,
    target: HWND,
    /// The target's visible frame on screen: the selector covers exactly this.
    frame: RECT,
    shot: ScreenShot,
    anchor: Option<POINT>,
    current: POINT,
    font: HFONT,
    dpi: u32,
    activated: bool,
    /// Move the real window into the crop instead of showing a copy (`Tab` switches).
    reparent: bool,
}

static SELECTOR: AtomicPtr<Selector> = AtomicPtr::new(std::ptr::null_mut());

/// Opens the selector (`reparent`: for the real window), or closes it if it is open.
fn toggle_selector(reparent: bool) {
    if SELECTOR.load(Ordering::Relaxed).is_null() {
        open_selector(reparent);
    } else {
        close_selector();
    }
}

fn open_selector(reparent: bool) {
    let target = unsafe { GetForegroundWindow() };
    if !target.is_invalid() && is_own(target) {
        crate::notify("Crop And Lock", "RustToys' own windows cannot be cropped.");
        return;
    }
    if !croppable(target) {
        crate::notify(
            "Crop And Lock",
            "Click the window to crop first, then press the hotkey.",
        );
        return;
    }
    if reparent {
        if let Some(why) = reparent::refusal(target) {
            crate::notify("Crop And Lock: real window", why);
            return;
        }
    }
    let Some(frame) = frame_of(target) else { return };
    let Some(shot) = ScreenShot::take(frame) else {
        return;
    };
    unsafe {
        let sel = Box::into_raw(Box::new(Selector {
            hwnd: HWND::default(),
            target,
            frame,
            shot,
            anchor: None,
            current: POINT::default(),
            font: HFONT::default(),
            dpi: 96,
            activated: false,
            reparent,
        }));
        SELECTOR.store(sel, Ordering::Relaxed);
        let s = &mut *sel;
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            SELECT_CLASS,
            w!("RustToys Crop And Lock"),
            WS_POPUP,
            frame.left,
            frame.top,
            frame.right - frame.left,
            frame.bottom - frame.top,
            None,
            None,
            Some(GetModuleHandleW(None).unwrap_or_default().into()),
            None,
        ) else {
            drop(Box::from_raw(
                SELECTOR.swap(std::ptr::null_mut(), Ordering::Relaxed),
            ));
            return;
        };
        s.hwnd = hwnd;
        s.dpi = GetDpiForWindow(hwnd).max(96);
        s.font = font(14, FW_NORMAL.0, w!("Segoe UI"), s.dpi);
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            frame.left,
            frame.top,
            frame.right - frame.left,
            frame.bottom - frame.top,
            SWP_SHOWWINDOW,
        );
        let _ = SetForegroundWindow(hwnd);
    }
}

fn close_selector() {
    if let Some(s) = unsafe { SELECTOR.load(Ordering::Relaxed).as_ref() } {
        unsafe {
            let _ = DestroyWindow(s.hwnd); // WM_NCDESTROY frees the rest
        }
    }
}

impl Selector {
    fn s(&self, v: i32) -> i32 {
        scale(v, self.dpi)
    }

    fn selection(&self) -> Option<RECT> {
        let a = self.anchor?;
        let b = self.current;
        Some(RECT {
            left: a.x.min(b.x),
            top: a.y.min(b.y),
            right: a.x.max(b.x) + 1,
            bottom: a.y.max(b.y) + 1,
        })
    }

    fn hint(&self) -> &'static str {
        if self.reparent {
            "Drag over the part of the real window to use  ·  Tab: live copy instead  ·  Esc to cancel"
        } else {
            "Drag over the part to keep  ·  Tab: use the real window  ·  Esc to cancel"
        }
    }

    fn hint_rect(&self, dc: HDC) -> RECT {
        let tw = text_width(dc, self.font, self.hint());
        let (w, h) = (tw + self.s(28), self.s(34));
        let x = (self.shot.width - w) / 2;
        let y = self.s(16);
        RECT {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        }
    }

    fn paint(&self, dc: HDC, clip: RECT) {
        unsafe {
            let (cw, ch) = (clip.right - clip.left, clip.bottom - clip.top);
            if cw <= 0 || ch <= 0 {
                return;
            }
            let mem = CreateCompatibleDC(Some(dc));
            let bmp = CreateCompatibleBitmap(dc, cw, ch);
            let old = SelectObject(mem, bmp.into());
            let _ = BitBlt(
                mem,
                0,
                0,
                cw,
                ch,
                Some(self.shot.dc),
                clip.left,
                clip.top,
                SRCCOPY,
            );
            dim(
                mem,
                RECT {
                    left: 0,
                    top: 0,
                    right: cw,
                    bottom: ch,
                },
                130,
            );
            let shift = |r: RECT| RECT {
                left: r.left - clip.left,
                top: r.top - clip.top,
                right: r.right - clip.left,
                bottom: r.bottom - clip.top,
            };
            match self.selection() {
                Some(sel) => {
                    let r = shift(sel);
                    let _ = BitBlt(
                        mem,
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                        Some(self.shot.dc),
                        sel.left,
                        sel.top,
                        SRCCOPY,
                    );
                    let t = self.s(2);
                    for edge in [
                        RECT {
                            bottom: r.top + t,
                            ..r
                        },
                        RECT {
                            top: r.bottom - t,
                            ..r
                        },
                        RECT {
                            right: r.left + t,
                            ..r
                        },
                        RECT {
                            left: r.right - t,
                            ..r
                        },
                    ] {
                        fill(mem, edge, theme().accent);
                    }
                }
                None => {
                    SetBkMode(mem, TRANSPARENT);
                    let hint = shift(self.hint_rect(mem));
                    let t = theme();
                    round_rect(mem, hint, self.s(8), t.bg, Some(t.border));
                    draw_text(mem, self.font, t.text, self.hint(), hint, DT_CENTER | DT_VCENTER);
                }
            }
            let _ = BitBlt(dc, clip.left, clip.top, cw, ch, Some(mem), 0, 0, SRCCOPY);
            SelectObject(mem, old);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(mem);
        }
    }

    /// Repaints the union of the old and the new selection.
    fn invalidate(&self, before: Option<RECT>) {
        let m = self.s(4);
        for r in [before, self.selection()].into_iter().flatten() {
            let r = RECT {
                left: r.left - m,
                top: r.top - m,
                right: r.right + m,
                bottom: r.bottom + m,
            };
            unsafe {
                let _ = InvalidateRect(Some(self.hwnd), Some(&r), false);
            }
        }
    }

    /// Turns the selection into a crop window.
    fn finish(&self) {
        let Some(sel) = self.selection() else { return };
        if sel.right - sel.left >= MIN_SIZE && sel.bottom - sel.top >= MIN_SIZE {
            let screen = RECT {
                left: self.frame.left + sel.left,
                top: self.frame.top + sel.top,
                right: self.frame.left + sel.right,
                bottom: self.frame.top + sel.bottom,
            };
            if self.reparent {
                reparent::open(self.target, screen);
            } else {
                open_crop(self.target, screen);
            }
        }
    }

    /// `Tab`: live copy <-> real window. A window that cannot be moved stays a copy.
    fn switch_mode(&mut self) {
        if !self.reparent {
            if let Some(why) = reparent::refusal(self.target) {
                crate::notify("Crop And Lock: real window", why);
                return;
            }
        }
        self.reparent = !self.reparent;
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }
}

unsafe extern "system" fn select_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(s) = SELECTOR.load(Ordering::Relaxed).as_mut() else {
        return DefWindowProcW(hwnd, msg, wp, lp);
    };
    let point = || POINT {
        x: (lp.0 & 0xFFFF) as i16 as i32,
        y: (lp.0 >> 16 & 0xFFFF) as i16 as i32,
    };
    match msg {
        WM_ERASEBKGND => return LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            s.paint(dc, ps.rcPaint);
            let _ = EndPaint(hwnd, &ps);
        }
        WM_LBUTTONDOWN => {
            s.anchor = Some(point());
            s.current = point();
            SetCapture(hwnd);
            let _ = InvalidateRect(Some(hwnd), None, false); // hides the hint
        }
        WM_MOUSEMOVE if s.anchor.is_some() => {
            let before = s.selection();
            s.current = point();
            s.invalidate(before);
        }
        WM_LBUTTONUP if s.anchor.is_some() => {
            let _ = ReleaseCapture();
            s.current = point();
            s.finish();
            close_selector();
        }
        WM_RBUTTONUP => close_selector(),
        WM_KEYDOWN if wp.0 as u16 == VK_ESCAPE.0 => close_selector(),
        WM_KEYDOWN if wp.0 as u16 == VK_TAB.0 && s.anchor.is_none() => s.switch_mode(),
        WM_ACTIVATE if wp.0 & 0xFFFF != 0 => s.activated = true,
        // Clicked into another window; a crop window we just opened does not count.
        WM_ACTIVATE if s.activated && s.anchor.is_none() => close_selector(),
        WM_NCDESTROY => {
            let ptr = SELECTOR.swap(std::ptr::null_mut(), Ordering::Relaxed);
            if !ptr.is_null() {
                let s = Box::from_raw(ptr);
                let _ = DeleteObject(s.font.into());
            }
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}

// ---------------------------------------------------------------------------
// The live copy

struct Crop {
    target: HWND,
    thumb: isize,
    /// The cropped part, in the target's window coordinates.
    source: RECT,
    /// Percent, [`MIN_OPACITY`]..=100.
    opacity: u8,
    click_through: bool,
}

const CMD_CLICK_THROUGH: usize = 1;
const CMD_CLOSE: usize = 2;
/// `+ percent`.
const CMD_OPACITY: usize = 1000;

/// Applies `percent` to a copy (the whole window: frame, background and thumbnail).
fn set_opacity(hwnd: HWND, crop: &mut Crop, percent: u8) {
    crop.opacity = percent.clamp(MIN_OPACITY, 100);
    unsafe {
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha(crop.opacity), LWA_ALPHA);
    }
}

/// Makes a copy click-through (clicks reach the window below) or clickable again.
fn set_click_through(hwnd: HWND, crop: &mut Crop, on: bool) {
    crop.click_through = on;
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let ex = if on {
            ex | WS_EX_TRANSPARENT.0 as isize
        } else {
            ex & !(WS_EX_TRANSPARENT.0 as isize)
        };
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex | WS_EX_LAYERED.0 as isize);
    }
    if on {
        let hotkey = HOTKEY.lock().unwrap().clone();
        crate::notify(
            "Crop And Lock: click-through",
            &format!(
                "Clicks now go through the copy. To click it again press {hotkey} \
                 (or pick Crop And Lock in the tray menu)."
            ),
        );
    }
}

/// Makes every click-through copy clickable again; returns how many there were.
fn release_click_through() -> usize {
    let crops: Vec<isize> = CROPS.lock().unwrap().clone();
    let mut released = 0;
    for h in crops {
        let hwnd = HWND(h as *mut _);
        let crop = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut Crop;
        if let Some(c) = unsafe { crop.as_mut() } {
            if c.click_through {
                set_click_through(hwnd, c, false);
                released += 1;
            }
        }
    }
    released
}

/// The right-click menu of a copy: opacity steps, click-through, close.
fn crop_menu(hwnd: HWND, crop: &mut Crop) {
    let mut entries: Vec<MenuEntry> = (MIN_OPACITY..=100)
        .rev()
        .step_by(OPACITY_STEP as usize)
        .map(|p| {
            MenuEntry::item(
                CMD_OPACITY + p as usize,
                &format!("Opacity {p}%"),
                p == crop.opacity,
            )
        })
        .collect();
    entries.extend([
        MenuEntry::Separator,
        MenuEntry::item(CMD_CLICK_THROUGH, "Click-through\tT", crop.click_through),
        MenuEntry::item(CMD_CLOSE, "Close", false),
    ]);
    match show_menu(hwnd, &entries) {
        CMD_CLICK_THROUGH => set_click_through(hwnd, crop, !crop.click_through),
        CMD_CLOSE => unsafe {
            let _ = DestroyWindow(hwnd);
        },
        c if c > CMD_OPACITY => set_opacity(hwnd, crop, (c - CMD_OPACITY) as u8),
        _ => {}
    }
}

/// `MK_CONTROL` in the key state word of `WM_MOUSEWHEEL`.
const MK_CONTROL_FLAG: usize = 0x0008;

const CROP_STYLE: WINDOW_STYLE =
    WINDOW_STYLE(WS_OVERLAPPED.0 | WS_CAPTION.0 | WS_SYSMENU.0 | WS_THICKFRAME.0 | WS_MINIMIZEBOX.0);

/// Opens a crop window showing `screen` (a part of `target`, in screen coordinates)
/// exactly where it is now.
fn open_crop(target: HWND, screen: RECT) {
    unsafe {
        let mut wr = RECT::default();
        if GetWindowRect(target, &mut wr).is_err() {
            return;
        }
        // DWM thumbnails take the source in the window's own coordinates.
        let source = RECT {
            left: screen.left - wr.left,
            top: screen.top - wr.top,
            right: screen.right - wr.left,
            bottom: screen.bottom - wr.top,
        };
        let wide_title = crop_title(target);
        let crop = Box::into_raw(Box::new(Crop {
            target,
            thumb: 0,
            source,
            opacity: 100,
            click_through: false,
        }));
        let dpi = dpi_at(screen);
        let mut outer = screen;
        let _ = AdjustWindowRectExForDpi(&mut outer, CROP_STYLE, false, WS_EX_TOPMOST, dpi);
        // Layered from the start, so opacity changes need no style change.
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_LAYERED,
            CROP_CLASS,
            PCWSTR(wide_title.as_ptr()),
            CROP_STYLE,
            outer.left,
            outer.top,
            outer.right - outer.left,
            outer.bottom - outer.top,
            None,
            None,
            Some(GetModuleHandleW(None).unwrap_or_default().into()),
            Some(crop as *const _),
        ) else {
            drop(Box::from_raw(crop));
            return;
        };
        apply_window_theme(hwnd);
        // A layered window stays invisible until its attributes are set.
        set_opacity(hwnd, &mut *crop, DEFAULT_OPACITY.load(Ordering::Relaxed));
        match DwmRegisterThumbnail(hwnd, target) {
            Ok(thumb) => (*crop).thumb = thumb,
            Err(_) => {
                let _ = DestroyWindow(hwnd);
                crate::notify("Crop And Lock", "Windows would not share this window's picture.");
                return;
            }
        }
        update_thumbnail(hwnd, &*crop);
        SetTimer(Some(hwnd), ALIVE_TIMER, 1000, None);
        CROPS.lock().unwrap().push(hwnd.0 as isize);
        let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        let _ = SetForegroundWindow(hwnd);
    }
}

fn update_thumbnail(hwnd: HWND, crop: &Crop) {
    let mut client = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut client);
    }
    let size = (
        crop.source.right - crop.source.left,
        crop.source.bottom - crop.source.top,
    );
    let props = DWM_THUMBNAIL_PROPERTIES {
        dwFlags: DWM_TNP_RECTDESTINATION
            | DWM_TNP_RECTSOURCE
            | DWM_TNP_OPACITY
            | DWM_TNP_VISIBLE
            | DWM_TNP_SOURCECLIENTAREAONLY,
        rcDestination: fit_centered(size, client),
        rcSource: crop.source,
        opacity: 255,
        fVisible: true.into(),
        fSourceClientAreaOnly: false.into(),
    };
    unsafe {
        let _ = DwmUpdateThumbnailProperties(crop.thumb, &props);
    }
}

unsafe extern "system" fn crop_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lp.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
    }
    let crop = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Crop;
    if msg == WM_NCDESTROY {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        CROPS.lock().unwrap().retain(|&h| h != hwnd.0 as isize);
        if !crop.is_null() {
            let c = Box::from_raw(crop);
            let _ = KillTimer(Some(hwnd), ALIVE_TIMER);
            if c.thumb != 0 {
                let _ = DwmUnregisterThumbnail(c.thumb);
            }
        }
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    let Some(c) = crop.as_mut() else {
        return DefWindowProcW(hwnd, msg, wp, lp);
    };
    match msg {
        WM_ERASEBKGND => return LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            fill(dc, ps.rcPaint, theme().bg); // the thumbnail is drawn above by DWM
            let _ = EndPaint(hwnd, &ps);
        }
        // Ctrl+wheel: more or less see-through.
        WM_MOUSEWHEEL if wp.0 & MK_CONTROL_FLAG != 0 => {
            let delta = (wp.0 >> 16 & 0xFFFF) as i16;
            if delta != 0 {
                set_opacity(hwnd, c, step_opacity(c.opacity, delta > 0));
            }
        }
        WM_KEYDOWN if wp.0 == b'T' as usize => set_click_through(hwnd, c, !c.click_through),
        WM_RBUTTONUP => crop_menu(hwnd, c),
        WM_SIZE => {
            if c.thumb != 0 {
                update_thumbnail(hwnd, c);
            }
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
        WM_LBUTTONUP => {
            if IsIconic(c.target).as_bool() {
                let _ = ShowWindow(c.target, SW_RESTORE);
            }
            let _ = SetForegroundWindow(c.target);
        }
        WM_TIMER if wp.0 == ALIVE_TIMER => {
            if !IsWindow(Some(c.target)).as_bool() {
                let _ = DestroyWindow(hwnd);
            }
        }
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;
    use windows::Win32::Graphics::Dwm::DwmFlush;
    use windows::Win32::Graphics::Gdi::{ClientToScreen, GetDC, GetPixel, ReleaseDC, UpdateWindow};
    use windows::Win32::UI::HiDpi::{
        SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, PeekMessageW, TranslateMessage, MSG, PM_REMOVE, SW_SHOWNOACTIVATE, WS_EX_NOACTIVATE,
    };

    static SOURCE_COLOR: AtomicU32 = AtomicU32::new(0x0000FF); // COLORREF red

    unsafe extern "system" fn source_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        if msg == WM_PAINT {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let mut r = RECT::default();
            let _ = GetClientRect(hwnd, &mut r);
            fill(dc, r, COLORREF(SOURCE_COLOR.load(Ordering::Relaxed)));
            let _ = EndPaint(hwnd, &ps);
            return LRESULT(0);
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }

    fn pump(ms: u64) {
        let until = std::time::Instant::now() + std::time::Duration::from_millis(ms);
        while std::time::Instant::now() < until {
            unsafe {
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                let _ = DwmFlush();
            }
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
    }

    /// The colour on screen at the centre of a window's client area.
    fn centre_pixel(hwnd: HWND) -> u32 {
        unsafe {
            let mut r = RECT::default();
            let _ = GetClientRect(hwnd, &mut r);
            let mut p = POINT {
                x: r.right / 2,
                y: r.bottom / 2,
            };
            let _ = ClientToScreen(hwnd, &mut p);
            let dc = GetDC(None);
            let c = GetPixel(dc, p.x, p.y).0;
            ReleaseDC(None, dc);
            c
        }
    }

    /// Opens real windows on screen for about two seconds: run it on purpose,
    /// with `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn crop_is_live_and_follows_its_window() {
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            register_classes();
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(source_proc),
                hInstance: GetModuleHandleW(None).unwrap_or_default().into(),
                lpszClassName: w!("RustToysCropTestSource"),
                ..Default::default()
            };
            RegisterClassExW(&wc);
            let source = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                w!("RustToysCropTestSource"),
                w!("source"),
                WS_POPUP,
                120,
                120,
                240,
                160,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            let _ = ShowWindow(source, SW_SHOWNOACTIVATE);
            pump(300);

            // The left half of the source, as a crop.
            open_crop(
                source,
                RECT {
                    left: 120,
                    top: 120,
                    right: 240,
                    bottom: 280,
                },
            );
            let crop = HWND(*CROPS.lock().unwrap().last().expect("crop window") as *mut _);
            pump(400);
            assert_eq!(centre_pixel(crop), 0x0000FF, "shows the source");

            SOURCE_COLOR.store(0x00FF00, Ordering::Relaxed);
            let _ = InvalidateRect(Some(source), None, true);
            let _ = UpdateWindow(source);
            pump(400);
            assert_eq!(centre_pixel(crop), 0x00FF00, "follows it live");

            let _ = DestroyWindow(source);
            pump(1300);
            assert!(!IsWindow(Some(crop)).as_bool(), "closes when the source is gone");
        }
    }

    #[test]
    fn opacity_steps_stay_in_range() {
        assert_eq!(step_opacity(100, false), 90);
        assert_eq!(step_opacity(100, true), 100);
        assert_eq!(step_opacity(40, false), 30);
        assert_eq!(step_opacity(30, false), 30);
        assert_eq!(step_opacity(30, true), 40);
        // Odd values (hand-edited config.ini) snap to the next step.
        assert_eq!(step_opacity(35, true), 40);
        assert_eq!(step_opacity(35, false), 30);
        assert_eq!(step_opacity(0, true), 40);
        assert_eq!(step_opacity(255, false), 90);
        // 100 -> 30 takes seven notches.
        let mut p = 100;
        for _ in 0..7 {
            p = step_opacity(p, false);
        }
        assert_eq!(p, 30);
    }

    #[test]
    fn opacity_to_alpha() {
        assert_eq!(alpha(100), 255);
        assert_eq!(alpha(30), 77);
        assert_eq!(alpha(50), 128);
        assert_eq!(alpha(200), 255);
    }

    #[test]
    fn fits_keeping_the_aspect_ratio() {
        let area = RECT {
            left: 0,
            top: 0,
            right: 400,
            bottom: 400,
        };
        let r = fit_centered((200, 100), area);
        assert_eq!((r.left, r.top, r.right, r.bottom), (0, 100, 400, 300));
        let r = fit_centered((100, 200), area);
        assert_eq!((r.left, r.top, r.right, r.bottom), (100, 0, 300, 400));
    }
}
