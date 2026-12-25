//! Mouse Jump: crossing big or many monitors with the mouse takes a long drag. The hotkey
//! shows a small picture of the whole desktop under the cursor; click a spot on it and the
//! cursor jumps there (`Ctrl+click` also brings the window under that spot to the front).
//! Hovering names the window under the pointer, with its icon. `Esc`, a right click or
//! clicking elsewhere closes it.
//!
//! # Live preview
//!
//! The desktop itself (wallpaper, icons) cannot be shown live: DWM thumbnails need a
//! top-level source window, and the shell draws the wallpaper in ways that differ between
//! Windows builds. So the picture is layered: a screenshot taken when the hotkey is
//! pressed is the background, and every visible top-level window gets a DWM thumbnail of
//! its own at its scaled position, registered back to front so later (front) windows are
//! drawn over earlier ones. The compositor keeps them live (videos play, text appears)
//! without RustToys copying a pixel or running a timer. Because the screenshot is under
//! each window's thumbnail at the same spot, the picture looks like a snapshot that moves.
//! With `mouse_jump.live = false`, or for windows past the thumbnail limit, the screenshot
//! alone is shown.
//!
//! The thumbnails, the screenshot and the label are freed when the picture closes.

use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};

use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DwmRegisterThumbnail, DwmUnregisterThumbnail, DwmUpdateThumbnailProperties,
    DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY,
    DWM_TNP_RECTDESTINATION, DWM_TNP_SOURCECLIENTAREAONLY, DWM_TNP_VISIBLE,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, EndPaint,
    EnumDisplayMonitors, GetDC, GetMonitorInfoW, InvalidateRect, MonitorFromPoint, ReleaseDC, SelectObject,
    SetBkMode, SetBrushOrgEx, SetStretchBltMode, StretchBlt, DT_END_ELLIPSIS, DT_LEFT, DT_VCENTER, FW_NORMAL,
    HALFTONE, HBITMAP, HDC, HFONT, HGDIOBJ, HMONITOR, MONITORINFO, MONITOR_DEFAULTTONEAREST, PAINTSTRUCT,
    SRCCOPY, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_ESCAPE};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, EnumWindows, GetClassNameW, GetClientRect, GetCursorPos,
    GetSystemMetrics, GetWindow, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, IsIconic,
    IsWindow, IsWindowVisible, LoadCursorW, RegisterClassExW, SetCursorPos, SetForegroundWindow,
    SetWindowPos, ShowWindow, CS_DROPSHADOW, GWL_EXSTYLE, GW_OWNER, HTTRANSPARENT, HWND_TOPMOST, IDC_CROSS,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SWP_NOACTIVATE,
    SWP_SHOWWINDOW, SW_HIDE, SW_RESTORE, WM_ACTIVATE, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_NCDESTROY, WM_NCHITTEST, WM_PAINT, WM_RBUTTONUP, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use super::launcher::windows::describe_one;
use super::launcher::{draw_bitmap, load_icon};
use super::Module;
use crate::config::Config;
use crate::ui::{draw_text, fill, font, text_width, theme, ScreenShot};
use crate::util::scale;

const CLASS: PCWSTR = w!("RustToysMouseJump");
const LABEL_CLASS: PCWSTR = w!("RustToysMouseJumpLabel");
/// Largest share of the current monitor's work area the picture may take, in percent.
const SIZE_PERCENT: i32 = 50;
/// Monitor outlines, in physical pixels of the picture.
const BORDER: i32 = 2;
/// At most this many windows (the frontmost) get a live thumbnail.
const MAX_THUMBS: usize = 48;
/// Gap between the pointer and the label, at 96 DPI.
const LABEL_OFFSET: i32 = 18;
/// Widest label, at 96 DPI; longer titles end with an ellipsis.
const LABEL_MAX: i32 = 420;
const ICON: i32 = 16;
const PAD: i32 = 8;
// From UI_Controls and System_SystemServices, features this crate does not otherwise need.
const WM_MOUSELEAVE: u32 = 0x02A3;
/// `wParam` flag of mouse messages: `Ctrl` is down.
const MK_CONTROL: usize = 0x0008;

/// `mouse_jump.live`, read when the module is enabled.
static LIVE: AtomicBool = AtomicBool::new(true);

#[derive(Default)]
pub struct MouseJump;

impl Module for MouseJump {
    fn id(&self) -> &'static str {
        "mouse_jump"
    }
    fn name(&self) -> &'static str {
        "Mouse Jump"
    }
    fn description(&self) -> &'static str {
        "Shows a small picture of all your monitors: click a spot and the cursor jumps there"
    }
    fn glyph(&self) -> char {
        '\u{E962}' // Touch pointer
    }
    fn default_hotkey(&self) -> Option<&'static str> {
        Some("Win+Shift+D")
    }
    fn default_options(&self, cfg: &mut Config) {
        cfg.set_default("mouse_jump.live", true);
    }
    fn options(&self) -> &'static [crate::modules::OptionSpec] {
        use crate::modules::OptionSpec as O;
        const OPTIONS: &[O] = &[O::bool(
            "live",
            "Live preview",
            "Windows stay live in the picture (DWM thumbnails); off shows a still screenshot",
        )];
        OPTIONS
    }
    fn enable(&mut self, cfg: &Config) {
        LIVE.store(cfg.bool("mouse_jump.live", true), Ordering::Relaxed);
        unsafe {
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                style: CS_DROPSHADOW,
                lpfnWndProc: Some(jump_proc),
                hInstance: hinst.into(),
                hCursor: LoadCursorW(None, IDC_CROSS).unwrap_or_default(),
                lpszClassName: CLASS,
                ..Default::default()
            };
            RegisterClassExW(&wc);
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(label_proc),
                hInstance: hinst.into(),
                lpszClassName: LABEL_CLASS,
                ..Default::default()
            };
            RegisterClassExW(&wc);
        }
    }
    fn disable(&mut self) {
        close();
    }
    /// A second press closes the picture.
    fn activate(&mut self) {
        if JUMP.load(Ordering::Relaxed).is_null() {
            open();
        } else {
            close();
        }
    }
    fn in_tray(&self) -> bool {
        true
    }
}

/// The largest `size` that fits in `max` keeping the aspect ratio of `size`.
fn fit(size: (i32, i32), max: (i32, i32)) -> (i32, i32) {
    if size.0 <= 0 || size.1 <= 0 {
        return (0, 0);
    }
    let s = (max.0 as f64 / size.0 as f64).min(max.1 as f64 / size.1 as f64);
    (
        ((size.0 as f64 * s).round() as i32).max(1),
        ((size.1 as f64 * s).round() as i32).max(1),
    )
}

/// The desktop point that a point of the picture shows.
fn to_desktop(p: POINT, picture: (i32, i32), desktop: RECT) -> POINT {
    let (dw, dh) = (desktop.right - desktop.left, desktop.bottom - desktop.top);
    let px = p.x.clamp(0, picture.0 - 1) as i64;
    let py = p.y.clamp(0, picture.1 - 1) as i64;
    POINT {
        // Pixel centres: the middle of picture pixel i covers desktop pixel (i + 0.5) * scale.
        x: desktop.left + ((2 * px + 1) * dw as i64 / (2 * picture.0 as i64)) as i32,
        y: desktop.top + ((2 * py + 1) * dh as i64 / (2 * picture.1 as i64)) as i32,
    }
}

/// `r` (desktop coordinates) in picture coordinates.
fn to_picture(r: RECT, picture: (i32, i32), desktop: RECT) -> RECT {
    let (dw, dh) = (
        (desktop.right - desktop.left) as i64,
        (desktop.bottom - desktop.top) as i64,
    );
    let x = |v: i32| ((v - desktop.left) as i64 * picture.0 as i64 / dw) as i32;
    let y = |v: i32| ((v - desktop.top) as i64 * picture.1 as i64 / dh) as i32;
    RECT {
        left: x(r.left),
        top: y(r.top),
        right: x(r.right),
        bottom: y(r.bottom),
    }
}

/// A top-level window shown in the picture.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Shown {
    hwnd: isize,
    /// The whole window (what a DWM thumbnail shows), on screen.
    rect: RECT,
    /// The visible frame, without the invisible resize borders: what hovering hits.
    frame: RECT,
}

/// The frontmost window whose frame contains `p` (`windows` is front to back).
fn window_at(windows: &[Shown], p: POINT) -> Option<&Shown> {
    windows
        .iter()
        .find(|w| p.x >= w.frame.left && p.x < w.frame.right && p.y >= w.frame.top && p.y < w.frame.bottom)
}

/// Where a `size` label goes for a pointer at `cursor`: below and right of it, flipped
/// to the other side near an edge, and kept inside `bounds` (all in screen pixels).
fn label_pos(cursor: POINT, size: (i32, i32), bounds: RECT, offset: i32) -> POINT {
    let mut x = cursor.x + offset;
    let mut y = cursor.y + offset;
    if x + size.0 > bounds.right {
        x = cursor.x - offset - size.0;
    }
    if y + size.1 > bounds.bottom {
        y = cursor.y - offset - size.1;
    }
    POINT {
        x: x.clamp(bounds.left, (bounds.right - size.0).max(bounds.left)),
        y: y.clamp(bounds.top, (bounds.bottom - size.1).max(bounds.top)),
    }
}

/// The hover label: a small window above the picture (DWM thumbnails cover anything
/// the picture window itself paints).
struct Label {
    hwnd: HWND,
    font: HFONT,
    dpi: u32,
    /// The window the label describes, and what it shows.
    target: Option<isize>,
    title: String,
    icon: Option<HBITMAP>,
    size: (i32, i32),
}

impl Label {
    fn s(&self, v: i32) -> i32 {
        scale(v, self.dpi)
    }

    fn free_icon(&mut self) {
        if let Some(b) = self.icon.take() {
            unsafe {
                let _ = DeleteObject(b.into());
            }
        }
    }

    /// Describes `target` (or hides for `None`), then places the label by `cursor`.
    fn show(&mut self, target: Option<(isize, String, String)>, cursor: POINT, bounds: RECT) {
        let Some((hwnd, title, image)) = target else {
            self.target = None;
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
            return;
        };
        if self.target != Some(hwnd) {
            self.target = Some(hwnd);
            self.free_icon();
            if !image.is_empty() {
                self.icon = unsafe { load_icon(&image, self.s(ICON)) };
            }
            self.title = title;
            unsafe {
                let dc = GetDC(Some(self.hwnd));
                let tw = text_width(dc, self.font, &self.title);
                ReleaseDC(Some(self.hwnd), dc);
                let w = (self.s(PAD) * 3 + self.s(ICON) + tw).min(self.s(LABEL_MAX));
                self.size = (w, self.s(ICON) + self.s(PAD) * 2);
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            }
        }
        let p = label_pos(cursor, self.size, bounds, self.s(LABEL_OFFSET));
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                p.x,
                p.y,
                self.size.0,
                self.size.1,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
    }

    fn paint(&self, dc: HDC) {
        let t = theme();
        unsafe {
            let mut rc = RECT::default();
            let _ = GetClientRect(self.hwnd, &mut rc);
            fill(dc, rc, t.border);
            let inner = RECT {
                left: rc.left + 1,
                top: rc.top + 1,
                right: rc.right - 1,
                bottom: rc.bottom - 1,
            };
            fill(dc, inner, t.bg);
            let (pad, icon) = (self.s(PAD), self.s(ICON));
            if let Some(b) = self.icon {
                draw_bitmap(dc, b, pad, (rc.bottom - icon) / 2, icon);
            }
            SetBkMode(dc, TRANSPARENT);
            let text = RECT {
                left: pad * 2 + icon,
                right: rc.right - pad,
                ..rc
            };
            draw_text(
                dc,
                self.font,
                t.text,
                &self.title,
                text,
                DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
            );
        }
    }
}

struct Jump {
    hwnd: HWND,
    desktop: RECT,
    size: (i32, i32),
    /// Top-left of the picture on screen.
    origin: POINT,
    /// The desktop already scaled down to the picture, with monitor outlines.
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    /// Top-level windows, front to back.
    windows: Vec<Shown>,
    thumbs: Vec<isize>,
    label: Option<Label>,
    /// The window last under the pointer, and how the label names it.
    hit: Option<isize>,
    named: Option<(isize, String, String)>,
    tracking: bool,
    activated: bool,
}

static JUMP: AtomicPtr<Jump> = AtomicPtr::new(std::ptr::null_mut());

fn monitors() -> Vec<RECT> {
    unsafe extern "system" fn each(_: HMONITOR, _: HDC, r: *mut RECT, out: LPARAM) -> BOOL {
        (*(out.0 as *mut Vec<RECT>)).push(*r);
        true.into()
    }
    let mut out: Vec<RECT> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(each), LPARAM(&mut out as *mut _ as isize));
    }
    out
}

fn intersects(a: RECT, b: RECT) -> bool {
    a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom
}

/// Visible top-level windows on `desktop`, front to back: not minimized, not cloaked
/// (other virtual desktops, suspended apps), not click-through overlays, not the shell's
/// desktop and not RustToys' own.
fn visible_windows(desktop: RECT) -> Vec<Shown> {
    struct Walk {
        own_pid: u32,
        desktop: RECT,
        found: Vec<Shown>,
    }
    unsafe extern "system" fn visit(hwnd: HWND, lp: LPARAM) -> BOOL {
        let walk = &mut *(lp.0 as *mut Walk);
        if let Some(s) = shown(hwnd, walk.own_pid, walk.desktop) {
            walk.found.push(s);
        }
        BOOL(1)
    }
    unsafe fn shown(hwnd: HWND, own_pid: u32, desktop: RECT) -> Option<Shown> {
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return None;
        }
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        let click_through = WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0;
        if ex & click_through == click_through {
            return None;
        }
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut _ as *mut _, 4);
        if cloaked != 0 {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == own_pid {
            return None;
        }
        let mut class = [0u16; 64];
        let n = GetClassNameW(hwnd, &mut class) as usize;
        if ["Progman", "WorkerW"].contains(&String::from_utf16_lossy(&class[..n]).as_str()) {
            return None;
        }
        let mut rect = RECT::default();
        GetWindowRect(hwnd, &mut rect).ok()?;
        let mut frame = rect;
        let _ = DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut frame as *mut _ as *mut _,
            size_of::<RECT>() as u32,
        );
        if frame.right <= frame.left || frame.bottom <= frame.top || !intersects(frame, desktop) {
            return None;
        }
        Some(Shown {
            hwnd: hwnd.0 as isize,
            rect,
            frame,
        })
    }
    let mut walk = Walk {
        own_pid: std::process::id(),
        desktop,
        found: Vec::new(),
    };
    unsafe {
        let _ = EnumWindows(Some(visit), LPARAM(&mut walk as *mut Walk as isize));
    }
    walk.found
}

/// Live thumbnails of the frontmost `windows` on `dest`, registered back to front.
fn register_thumbnails(dest: HWND, windows: &[Shown], size: (i32, i32), desktop: RECT) -> Vec<isize> {
    let mut thumbs = Vec::new();
    for w in windows.iter().take(MAX_THUMBS).rev() {
        unsafe {
            let Ok(id) = DwmRegisterThumbnail(dest, HWND(w.hwnd as *mut _)) else {
                continue;
            };
            let props = DWM_THUMBNAIL_PROPERTIES {
                dwFlags: DWM_TNP_RECTDESTINATION
                    | DWM_TNP_OPACITY
                    | DWM_TNP_VISIBLE
                    | DWM_TNP_SOURCECLIENTAREAONLY,
                rcDestination: to_picture(w.rect, size, desktop),
                opacity: 255,
                fVisible: true.into(),
                fSourceClientAreaOnly: false.into(),
                ..Default::default()
            };
            let _ = DwmUpdateThumbnailProperties(id, &props);
            thumbs.push(id);
        }
    }
    thumbs
}

/// The window a user would name for `hwnd`: itself, or the first of its owners that
/// the launcher lists (a dialog names its app window). Handle, title and executable.
fn titled(hwnd: isize) -> Option<(isize, String, String)> {
    let mut h = HWND(hwnd as *mut _);
    for _ in 0..8 {
        if let Some(w) = describe_one(h) {
            return Some((w.hwnd, w.title, w.image));
        }
        h = unsafe { GetWindow(h, GW_OWNER) }.ok()?;
        if h.is_invalid() {
            return None;
        }
    }
    None
}

fn open() {
    unsafe {
        let desktop = RECT {
            left: GetSystemMetrics(SM_XVIRTUALSCREEN),
            top: GetSystemMetrics(SM_YVIRTUALSCREEN),
            right: GetSystemMetrics(SM_XVIRTUALSCREEN) + GetSystemMetrics(SM_CXVIRTUALSCREEN),
            bottom: GetSystemMetrics(SM_YVIRTUALSCREEN) + GetSystemMetrics(SM_CYVIRTUALSCREEN),
        };
        let Some(shot) = ScreenShot::take(desktop) else {
            return;
        };
        let mut cursor = POINT::default();
        let _ = GetCursorPos(&mut cursor);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let _ = GetMonitorInfoW(MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST), &mut info);
        let work = info.rcWork;
        let (ww, wh) = (work.right - work.left, work.bottom - work.top);
        let size = fit(
            (shot.width, shot.height),
            (ww * SIZE_PERCENT / 100, wh * SIZE_PERCENT / 100),
        );

        // Scale once, now: painting is then a plain copy.
        let screen = GetDC(None);
        let dc = CreateCompatibleDC(Some(screen));
        let bmp = CreateCompatibleBitmap(screen, size.0, size.1);
        ReleaseDC(None, screen);
        let old = SelectObject(dc, bmp.into());
        SetStretchBltMode(dc, HALFTONE);
        let _ = SetBrushOrgEx(dc, 0, 0, None);
        let _ = StretchBlt(
            dc,
            0,
            0,
            size.0,
            size.1,
            Some(shot.dc),
            0,
            0,
            shot.width,
            shot.height,
            SRCCOPY,
        );
        drop(shot);
        for m in monitors() {
            let r = to_picture(m, size, desktop);
            for edge in [
                RECT {
                    bottom: r.top + BORDER,
                    ..r
                },
                RECT {
                    top: r.bottom - BORDER,
                    ..r
                },
                RECT {
                    right: r.left + BORDER,
                    ..r
                },
                RECT {
                    left: r.right - BORDER,
                    ..r
                },
            ] {
                fill(dc, edge, theme().accent);
            }
        }

        // Centred on the cursor, kept inside the work area.
        let x = (cursor.x - size.0 / 2).clamp(work.left, (work.right - size.0).max(work.left));
        let y = (cursor.y - size.1 / 2).clamp(work.top, (work.bottom - size.1).max(work.top));
        let jump = Box::into_raw(Box::new(Jump {
            hwnd: HWND::default(),
            desktop,
            size,
            origin: POINT { x, y },
            dc,
            bmp,
            old,
            windows: visible_windows(desktop),
            thumbs: Vec::new(),
            label: None,
            hit: None,
            named: None,
            tracking: false,
            activated: false,
        }));
        JUMP.store(jump, Ordering::Relaxed);
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            CLASS,
            w!("RustToys Mouse Jump"),
            WS_POPUP,
            x,
            y,
            size.0,
            size.1,
            None,
            None,
            Some(hinst.into()),
            None,
        ) else {
            free(JUMP.swap(std::ptr::null_mut(), Ordering::Relaxed));
            return;
        };
        let j = &mut *jump;
        j.hwnd = hwnd;
        if LIVE.load(Ordering::Relaxed) {
            j.thumbs = register_thumbnails(hwnd, &j.windows, size, desktop);
        }
        // Owned by the picture, so it stays above it and goes with it.
        if let Ok(label) = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
            LABEL_CLASS,
            w!(""),
            WS_POPUP,
            0,
            0,
            0,
            0,
            Some(hwnd),
            None,
            Some(hinst.into()),
            None,
        ) {
            let dpi = GetDpiForWindow(hwnd).max(96);
            j.label = Some(Label {
                hwnd: label,
                font: font(13, FW_NORMAL.0, w!("Segoe UI"), dpi),
                dpi,
                target: None,
                title: String::new(),
                icon: None,
                size: (0, 0),
            });
        }
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, size.0, size.1, SWP_SHOWWINDOW);
        let _ = SetForegroundWindow(hwnd);
    }
}

fn close() {
    if let Some(j) = unsafe { JUMP.load(Ordering::Relaxed).as_ref() } {
        unsafe {
            let _ = DestroyWindow(j.hwnd); // WM_NCDESTROY frees the rest
        }
    }
}

fn free(ptr: *mut Jump) {
    if ptr.is_null() {
        return;
    }
    unsafe {
        let mut j = Box::from_raw(ptr);
        for id in j.thumbs.drain(..) {
            let _ = DwmUnregisterThumbnail(id);
        }
        if let Some(mut label) = j.label.take() {
            label.free_icon();
            if IsWindow(Some(label.hwnd)).as_bool() {
                let _ = DestroyWindow(label.hwnd);
            }
            let _ = DeleteObject(label.font.into());
        }
        SelectObject(j.dc, j.old);
        let _ = DeleteObject(j.bmp.into());
        let _ = DeleteDC(j.dc);
    }
}

impl Jump {
    /// Names the window under picture point `p` in the label, or hides it.
    fn hover(&mut self, p: POINT) {
        let target = to_desktop(p, self.size, self.desktop);
        let hit = window_at(&self.windows, target).map(|w| w.hwnd);
        // Describing a window opens its process: only when the pointer reaches another one.
        if hit != self.hit {
            self.hit = hit;
            self.named = hit.and_then(titled);
        }
        let named = self.named.clone();
        let cursor = POINT {
            x: self.origin.x + p.x,
            y: self.origin.y + p.y,
        };
        let bounds = RECT {
            left: self.origin.x,
            top: self.origin.y,
            right: self.origin.x + self.size.0,
            bottom: self.origin.y + self.size.1,
        };
        if let Some(label) = self.label.as_mut() {
            label.show(named, cursor, bounds);
        }
    }

    /// The window `Ctrl+click` brings forward for picture point `p`.
    fn window_for(&self, p: POINT) -> Option<HWND> {
        let target = to_desktop(p, self.size, self.desktop);
        let (hwnd, _, _) = window_at(&self.windows, target).and_then(|w| titled(w.hwnd))?;
        Some(HWND(hwnd as *mut _))
    }
}

unsafe extern "system" fn jump_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(j) = JUMP.load(Ordering::Relaxed).as_mut() else {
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
            let _ = BitBlt(dc, 0, 0, j.size.0, j.size.1, Some(j.dc), 0, 0, SRCCOPY);
            let _ = EndPaint(hwnd, &ps);
        }
        WM_MOUSEMOVE => {
            if !j.tracking {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                j.tracking = TrackMouseEvent(&mut tme).is_ok();
            }
            j.hover(point());
        }
        WM_MOUSELEAVE => {
            j.tracking = false;
            if let Some(label) = j.label.as_mut() {
                label.show(None, POINT::default(), RECT::default());
            }
        }
        WM_LBUTTONUP => {
            let p = point();
            let target = to_desktop(p, j.size, j.desktop);
            let activate = if wp.0 & MK_CONTROL != 0 {
                j.window_for(p)
            } else {
                None
            };
            close();
            let _ = SetCursorPos(target.x, target.y);
            if let Some(w) = activate {
                if IsIconic(w).as_bool() {
                    let _ = ShowWindow(w, SW_RESTORE);
                }
                let _ = SetForegroundWindow(w);
            }
        }
        WM_RBUTTONUP => close(),
        WM_KEYDOWN if wp.0 as u16 == VK_ESCAPE.0 => close(),
        WM_ACTIVATE if wp.0 & 0xFFFF != 0 => j.activated = true,
        WM_ACTIVATE if j.activated => close(),
        WM_NCDESTROY => {
            free(JUMP.swap(std::ptr::null_mut(), Ordering::Relaxed));
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}

unsafe extern "system" fn label_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        // Clicks and moves go to the picture underneath (same thread).
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            if let Some(label) = JUMP
                .load(Ordering::Relaxed)
                .as_ref()
                .and_then(|j| j.label.as_ref())
                .filter(|l| l.hwnd == hwnd)
            {
                label.paint(dc);
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn fits_the_desktop_in_half_a_monitor() {
        assert_eq!(fit((3840, 1080), (960, 520)), (960, 270));
        assert_eq!(fit((1920, 1080), (960, 520)), (924, 520));
    }

    #[test]
    fn maps_picture_points_to_the_desktop() {
        // Two 1920x1080 monitors, the second on the left of the primary.
        let desktop = rect(-1920, 0, 1920, 1080);
        let picture = (960, 270); // a quarter of the size
        let p = |x, y| to_desktop(POINT { x, y }, picture, desktop);
        assert_eq!(p(0, 0), POINT { x: -1918, y: 2 });
        assert_eq!(p(480, 135), POINT { x: 2, y: 542 });
        assert_eq!(p(959, 269), POINT { x: 1918, y: 1078 });
        assert_eq!(p(5000, -3), POINT { x: 1918, y: 2 }, "clamped");
        let r = to_picture(rect(0, 0, 1920, 1080), picture, desktop);
        assert_eq!((r.left, r.top, r.right, r.bottom), (480, 0, 960, 270));
    }

    /// Mixed scaling: a 3840x2160 monitor (150%) up and to the left of a 1920x1080 primary
    /// (100%). Per-monitor DPI awareness gives physical pixels everywhere, so the mapping is
    /// one linear scale over the virtual screen whatever each monitor's scale is.
    #[test]
    fn maps_mixed_dpi_monitors_with_negative_origins() {
        let big = rect(-3840, -1080, 0, 1080);
        let primary = rect(0, 0, 1920, 1080);
        let desktop = rect(-3840, -1080, 1920, 1080); // 5760x2160
        let picture = fit((5760, 2160), (1280, 700)); // (1280, 480)
        assert_eq!(picture, (1280, 480));
        let b = to_picture(big, picture, desktop);
        assert_eq!((b.left, b.top, b.right, b.bottom), (0, 0, 853, 480));
        let p = to_picture(primary, picture, desktop);
        assert_eq!((p.left, p.top, p.right, p.bottom), (853, 240, 1280, 480));
        // The centre of each monitor's picture maps back inside that monitor.
        let back = to_desktop(POINT { x: 426, y: 240 }, picture, desktop);
        assert!(ui_contains(big, back), "{back:?}");
        let back = to_desktop(POINT { x: 1066, y: 360 }, picture, desktop);
        assert!(ui_contains(primary, back), "{back:?}");
        // Round trip: a desktop point lands within one picture pixel (4.5 desktop px).
        for (x, y) in [(-3840, -1080), (-1, 0), (0, 0), (1919, 1079), (-2000, 500)] {
            let r = to_picture(rect(x, y, x + 1, y + 1), picture, desktop);
            let back = to_desktop(POINT { x: r.left, y: r.top }, picture, desktop);
            assert!(
                (back.x - x).abs() <= 5 && (back.y - y).abs() <= 5,
                "{x},{y} -> {back:?}"
            );
        }
    }

    fn ui_contains(r: RECT, p: POINT) -> bool {
        crate::ui::contains(&r, p.x, p.y)
    }

    #[test]
    fn thumbnail_rects_follow_windows_off_the_primary() {
        let desktop = rect(-1920, 0, 1920, 1080);
        let picture = (960, 270);
        // A window maximized on the left monitor, with its invisible 8 px borders.
        let r = to_picture(rect(-1928, -8, 8, 1040), picture, desktop);
        assert_eq!((r.left, r.top, r.right, r.bottom), (-2, -2, 482, 260));
    }

    #[test]
    fn hovering_finds_the_frontmost_window() {
        let back = Shown {
            hwnd: 1,
            rect: rect(-8, -8, 1928, 1048),
            frame: rect(0, 0, 1920, 1040),
        };
        let front = Shown {
            hwnd: 2,
            rect: rect(92, 92, 508, 408),
            frame: rect(100, 100, 500, 400),
        };
        let windows = [front, back]; // front to back
        let at = |x, y| window_at(&windows, POINT { x, y }).map(|w| w.hwnd);
        assert_eq!(at(200, 200), Some(2));
        assert_eq!(at(600, 200), Some(1));
        assert_eq!(at(95, 200), Some(1), "the invisible border does not count");
        assert_eq!(at(500, 200), Some(1), "right edge is exclusive");
        assert_eq!(at(-500, 200), None, "nothing there: the desktop");
    }

    #[test]
    fn label_stays_by_the_pointer_inside_the_picture() {
        let bounds = rect(100, 100, 1100, 600);
        let size = (300, 32);
        let pos = |x, y| label_pos(POINT { x, y }, size, bounds, 18);
        assert_eq!(pos(200, 200), POINT { x: 218, y: 218 }, "below right");
        assert_eq!(
            pos(1000, 200),
            POINT { x: 682, y: 218 },
            "flipped left at the right edge"
        );
        assert_eq!(
            pos(200, 590),
            POINT { x: 218, y: 540 },
            "flipped up at the bottom"
        );
        assert_eq!(pos(150, 590), POINT { x: 168, y: 540 });
        // Wider than the picture: pinned to its left edge.
        assert_eq!(
            label_pos(POINT { x: 500, y: 300 }, (2000, 32), bounds, 18),
            POINT { x: 100, y: 318 }
        );
        // The offset grows with the scale: 18 px at 100% is 27 at 150%.
        assert_eq!(
            label_pos(POINT { x: 200, y: 200 }, size, bounds, scale(18, 144)),
            POINT { x: 227, y: 227 }
        );
    }
}
