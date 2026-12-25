//! Power Menu: one hotkey for lock, sleep, hibernate, sign out, restart, shut down and
//! turning the screen off.
//!
//! A small popup centred on the monitor of the active window, driven by the keyboard:
//! every action has a letter, or move with the arrow keys and press `Enter`. Restart, shut
//! down and sign out ask for a second press inside the popup before they run. `Esc` or
//! clicking elsewhere closes it.
//!
//! The chosen action runs only once every key and mouse button is released: otherwise
//! the release of `Enter` would wake the screen that was just turned off, or reach the
//! lock screen. A 15 ms timer waits for that and lives at most a few seconds. The window
//! exists only while the popup is open.

use std::sync::atomic::{AtomicPtr, Ordering};
use std::time::{Duration, Instant};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, COLORREF, HANDLE, HWND, LPARAM, LRESULT, LUID, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    DWM_WINDOW_CORNER_PREFERENCE,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, EndPaint,
    GetMonitorInfoW, InvalidateRect, MonitorFromPoint, MonitorFromWindow, SelectObject, SetBkMode, DT_CENTER,
    DT_END_ELLIPSIS, DT_LEFT, DT_VCENTER, FW_NORMAL, FW_SEMIBOLD, HFONT, HMONITOR, MONITORINFO,
    MONITOR_DEFAULTTONEAREST, PAINTSTRUCT, SRCCOPY, TRANSPARENT,
};
use windows::Win32::Security::{
    AdjustTokenPrivileges, LookupPrivilegeValueW, LUID_AND_ATTRIBUTES, SE_PRIVILEGE_ENABLED,
    SE_SHUTDOWN_NAME, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::{GetPwrCapabilities, SetSuspendState, SYSTEM_POWER_CAPABILITIES};
use windows::Win32::System::Shutdown::{
    ExitWindowsEx, LockWorkStation, EWX_LOGOFF, EWX_POWEROFF, EWX_REBOOT, EXIT_WINDOWS_FLAGS,
    SHTDN_REASON_FLAG_PLANNED, SHTDN_REASON_MAJOR_OTHER, SHTDN_REASON_MINOR_OTHER,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SetFocus, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_RETURN, VK_RIGHT, VK_SPACE,
    VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetCursorPos, GetForegroundWindow,
    KillTimer, LoadCursorW, RegisterClassExW, SetForegroundWindow, SetTimer, SetWindowPos, ShowWindow,
    CS_DROPSHADOW, HWND_TOPMOST, IDC_ARROW, SC_MONITORPOWER, SWP_SHOWWINDOW, SW_HIDE, WM_ACTIVATE,
    WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCDESTROY, WM_PAINT, WM_RBUTTONUP,
    WM_SYSCOMMAND, WM_TIMER, WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use super::Module;
use crate::config::Config;
use crate::ui::{draw_text, fill, font, round_rect, ACCENT, BG, CHIP, DANGER, SUBTLE, TEXT};
use crate::util::{rgb, scale};

const CLASS: PCWSTR = w!("RustToysPowerMenu");
const RUN_TIMER: usize = 1;
/// The action waits at least this long, so the popup is gone from the screen.
const MIN_WAIT: Duration = Duration::from_millis(100);
/// ...and at most this long for keys to be released (a key reported as stuck).
const MAX_WAIT: Duration = Duration::from_secs(3);

// Layout, in 96-DPI pixels.
const WIDTH: i32 = 340;
const HEADER_H: i32 = 46;
const ROW_H: i32 = 40;
const PAD: i32 = 6;
const HINT_H: i32 = 34;

const SELECTED: COLORREF = rgb(0x34, 0x34, 0x34);
const ARMED: COLORREF = rgb(0x4A, 0x24, 0x29);
const LINE: COLORREF = rgb(0x38, 0x38, 0x38);

#[derive(Default)]
pub struct PowerMenu;

impl Module for PowerMenu {
    fn id(&self) -> &'static str {
        "power_menu"
    }
    fn name(&self) -> &'static str {
        "Power Menu"
    }
    fn description(&self) -> &'static str {
        "Lock, sleep, restart, shut down or turn the screen off from one keyboard-first menu"
    }
    fn glyph(&self) -> char {
        '\u{E7E8}' // Power button
    }
    fn default_hotkey(&self) -> Option<&'static str> {
        Some("Win+Ctrl+Alt+P")
    }
    fn enable(&mut self, _cfg: &Config) {
        unsafe {
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                style: CS_DROPSHADOW,
                lpfnWndProc: Some(popup_proc),
                hInstance: GetModuleHandleW(None).unwrap_or_default().into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: CLASS,
                ..Default::default()
            };
            RegisterClassExW(&wc);
        }
    }
    /// Closes the popup and cancels an action still waiting for keys to be released.
    fn disable(&mut self) {
        close();
    }
    /// A second press closes the popup; an action already chosen is left to run.
    fn activate(&mut self) {
        match unsafe { POPUP.load(Ordering::Relaxed).as_ref() } {
            None => open(),
            Some(p) if p.pending.is_some() => {}
            Some(_) => close(),
        }
    }
    fn in_tray(&self) -> bool {
        true
    }
}

// ---------------------------------------------------------------------------
// Actions and the keyboard logic of the menu (no Win32: unit tested)

#[derive(Clone, Copy, Debug, PartialEq)]
enum Action {
    Lock,
    ScreenOff,
    Sleep,
    Hibernate,
    SignOut,
    Restart,
    ShutDown,
}

impl Action {
    const ALL: [Action; 7] = [
        Action::Lock,
        Action::ScreenOff,
        Action::Sleep,
        Action::Hibernate,
        Action::SignOut,
        Action::Restart,
        Action::ShutDown,
    ];

    fn label(self) -> &'static str {
        match self {
            Action::Lock => "Lock",
            Action::ScreenOff => "Screen off",
            Action::Sleep => "Sleep",
            Action::Hibernate => "Hibernate",
            Action::SignOut => "Sign out",
            Action::Restart => "Restart",
            Action::ShutDown => "Shut down",
        }
    }

    /// The accelerator, as in the Win+X menu where one exists.
    fn key(self) -> char {
        match self {
            Action::Lock => 'L',
            Action::ScreenOff => 'O',
            Action::Sleep => 'S',
            Action::Hibernate => 'H',
            Action::SignOut => 'I',
            Action::Restart => 'R',
            Action::ShutDown => 'U',
        }
    }

    fn glyph(self) -> char {
        match self {
            Action::Lock => '\u{E72E}',      // Lock
            Action::ScreenOff => '\u{E7F4}', // TV monitor
            Action::Sleep => '\u{E708}',     // Quiet hours (moon)
            Action::Hibernate => '\u{E823}', // Recent
            Action::SignOut => '\u{E748}',   // Switch user
            Action::Restart => '\u{E72C}',   // Refresh
            Action::ShutDown => '\u{E7E8}',  // Power button
        }
    }

    /// Ends the session: unsaved work could be lost, so it asks for a second press.
    fn needs_confirmation(self) -> bool {
        matches!(self, Action::SignOut | Action::Restart | Action::ShutDown)
    }

    fn question(self) -> &'static str {
        match self {
            Action::SignOut => "Sign out now?",
            Action::Restart => "Restart now?",
            Action::ShutDown => "Shut down now?",
            _ => self.label(),
        }
    }
}

/// The actions this PC offers, in menu order.
fn available(sleep: bool, hibernate: bool) -> Vec<Action> {
    Action::ALL
        .into_iter()
        .filter(|a| match a {
            Action::Sleep => sleep,
            Action::Hibernate => hibernate,
            _ => true,
        })
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Input {
    Up,
    Down,
    Home,
    End,
    Enter,
    Esc,
    Letter(char),
}

#[derive(Debug, PartialEq)]
enum Outcome {
    Nothing,
    Repaint,
    Close,
    Run(Action),
}

struct Menu {
    items: Vec<Action>,
    selected: usize,
    /// The selected action asked for confirmation; choosing it again runs it.
    armed: bool,
}

impl Menu {
    fn new(items: Vec<Action>) -> Self {
        Self {
            items,
            selected: 0,
            armed: false,
        }
    }

    fn select(&mut self, idx: usize) -> Outcome {
        if idx == self.selected || idx >= self.items.len() {
            return Outcome::Nothing;
        }
        self.selected = idx;
        self.armed = false;
        Outcome::Repaint
    }

    /// `Enter`, the action's letter or a click on row `idx`.
    fn choose(&mut self, idx: usize) -> Outcome {
        let Some(&action) = self.items.get(idx) else {
            return Outcome::Nothing;
        };
        self.select(idx);
        if !action.needs_confirmation() || self.armed {
            Outcome::Run(action)
        } else {
            self.armed = true;
            Outcome::Repaint
        }
    }

    fn input(&mut self, input: Input) -> Outcome {
        let n = self.items.len();
        if n == 0 {
            return Outcome::Close;
        }
        match input {
            Input::Up => self.select((self.selected + n - 1) % n),
            Input::Down => self.select((self.selected + 1) % n),
            Input::Home => self.select(0),
            Input::End => self.select(n - 1),
            Input::Enter => self.choose(self.selected),
            Input::Esc if self.armed => {
                self.armed = false;
                Outcome::Repaint
            }
            Input::Esc => Outcome::Close,
            Input::Letter(c) => match self.items.iter().position(|a| a.key() == c.to_ascii_uppercase()) {
                Some(idx) => self.choose(idx),
                None => Outcome::Nothing,
            },
        }
    }

    fn hint(&self) -> String {
        match self.items.get(self.selected) {
            Some(a) if self.armed => format!(
                "{} or Enter again to {}  ·  Esc cancels",
                a.key(),
                a.label().to_lowercase()
            ),
            _ => "Arrows and Enter, or a letter  ·  Esc closes".into(),
        }
    }
}

/// Whether a chosen action may run, `elapsed` after it was chosen.
fn may_run(elapsed: Duration, input_held: bool) -> bool {
    elapsed >= MAX_WAIT || (elapsed >= MIN_WAIT && !input_held)
}

// ---------------------------------------------------------------------------
// Running the actions

struct Power {
    sleep: bool,
    /// Modern Standby PC: no S3 sleep, the screen going off is how it goes to standby.
    standby_by_screen_off: bool,
    hibernate: bool,
}

fn power() -> Power {
    let mut caps = SYSTEM_POWER_CAPABILITIES::default();
    if !unsafe { GetPwrCapabilities(&mut caps) } {
        // Unknown: offer sleep, which the system refuses itself if it cannot.
        return Power {
            sleep: true,
            standby_by_screen_off: false,
            hibernate: false,
        };
    }
    let s3 = caps.SystemS1 || caps.SystemS2 || caps.SystemS3;
    Power {
        sleep: s3 || caps.AoAc,
        standby_by_screen_off: !s3 && caps.AoAc,
        hibernate: caps.SystemS4 && caps.HiberFilePresent,
    }
}

/// Enables `SeShutdownPrivilege` in our token: `ExitWindowsEx` and `SetSuspendState`
/// need it. Every interactive user holds it, disabled by default.
fn enable_shutdown_privilege() {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &mut token,
        )
        .is_err()
        {
            return;
        }
        let mut luid = LUID::default();
        if LookupPrivilegeValueW(None, SE_SHUTDOWN_NAME, &mut luid).is_ok() {
            let tp = TOKEN_PRIVILEGES {
                PrivilegeCount: 1,
                Privileges: [LUID_AND_ATTRIBUTES {
                    Luid: luid,
                    Attributes: SE_PRIVILEGE_ENABLED,
                }],
            };
            let _ = AdjustTokenPrivileges(token, false, Some(&tp), 0, None, None);
        }
        let _ = CloseHandle(token);
    }
}

fn exit_windows(flags: EXIT_WINDOWS_FLAGS) -> windows::core::Result<()> {
    enable_shutdown_privilege();
    // No EWX_FORCE: apps with unsaved work may still ask to save it.
    unsafe {
        ExitWindowsEx(
            flags,
            SHTDN_REASON_MAJOR_OTHER | SHTDN_REASON_MINOR_OTHER | SHTDN_REASON_FLAG_PLANNED,
        )
    }
}

fn suspend(hibernate: bool) -> windows::core::Result<()> {
    enable_shutdown_privilege();
    // Returns once the PC has woken up again.
    if unsafe { SetSuspendState(hibernate, false, false) } {
        Ok(())
    } else {
        Err(windows::core::Error::from_thread())
    }
}

/// Runs everything but turning the screen off, which needs a window (see `on_timer`).
fn run(action: Action) {
    let result = match action {
        Action::Lock => unsafe { LockWorkStation() },
        Action::ScreenOff => Ok(()),
        Action::Sleep => suspend(false),
        Action::Hibernate => suspend(true),
        Action::SignOut => exit_windows(EWX_LOGOFF),
        Action::Restart => exit_windows(EWX_REBOOT),
        Action::ShutDown => exit_windows(EWX_POWEROFF),
    };
    if let Err(e) = result {
        crate::notify(
            "Power Menu",
            &format!("{} did not work: {}", action.label(), e.message()),
        );
    }
}

// ---------------------------------------------------------------------------
// Popup

struct Fonts {
    title: HFONT,
    body: HFONT,
    small: HFONT,
    glyph: HFONT,
}

impl Fonts {
    fn new(dpi: u32) -> Self {
        Self {
            title: font(15, FW_SEMIBOLD.0, w!("Segoe UI"), dpi),
            body: font(14, FW_NORMAL.0, w!("Segoe UI"), dpi),
            small: font(12, FW_NORMAL.0, w!("Segoe UI"), dpi),
            glyph: font(16, FW_NORMAL.0, w!("Segoe Fluent Icons"), dpi),
        }
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        for f in [self.title, self.body, self.small, self.glyph] {
            unsafe {
                let _ = DeleteObject(f.into());
            }
        }
    }
}

struct Popup {
    hwnd: HWND,
    menu: Menu,
    standby_by_screen_off: bool,
    dpi: u32,
    fonts: Fonts,
    /// Set by the first activation: losing it afterwards closes the popup.
    activated: bool,
    last_mouse: POINT,
    /// Chosen action waiting for keys to be released, while the popup is hidden.
    pending: Option<(Action, Instant)>,
}

static POPUP: AtomicPtr<Popup> = AtomicPtr::new(std::ptr::null_mut());

/// The monitor of the active window, or the one under the mouse.
fn active_monitor() -> HMONITOR {
    unsafe {
        let fg = GetForegroundWindow();
        if !fg.is_invalid() {
            return MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST);
        }
        let mut cursor = POINT::default();
        let _ = GetCursorPos(&mut cursor);
        MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST)
    }
}

fn open() {
    unsafe {
        let mon = active_monitor();
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let _ = GetMonitorInfoW(mon, &mut mi);
        let (mut dpi, mut _dy) = (96, 96);
        let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dpi, &mut _dy);

        let power = power();
        let menu = Menu::new(available(power.sleep, power.hibernate));
        let (w, h) = (
            scale(WIDTH, dpi),
            scale(HEADER_H + menu.items.len() as i32 * ROW_H + 2 * PAD + HINT_H, dpi),
        );
        let work = mi.rcWork;
        let x = work.left + (work.right - work.left - w) / 2;
        let y = work.top + (work.bottom - work.top - h) / 2;
        let mut last_mouse = POINT::default();
        let _ = GetCursorPos(&mut last_mouse);

        let popup = Box::into_raw(Box::new(Popup {
            hwnd: HWND::default(),
            menu,
            standby_by_screen_off: power.standby_by_screen_off,
            dpi,
            fonts: Fonts::new(dpi),
            activated: false,
            last_mouse,
            pending: None,
        }));
        POPUP.store(popup, Ordering::Relaxed);
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            CLASS,
            w!("RustToys Power Menu"),
            WS_POPUP,
            x,
            y,
            w,
            h,
            None,
            None,
            Some(GetModuleHandleW(None).unwrap_or_default().into()),
            None,
        ) else {
            free(POPUP.swap(std::ptr::null_mut(), Ordering::Relaxed));
            return;
        };
        (*popup).hwnd = hwnd;
        let corners = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corners as *const _ as *const _,
            size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        );
        let dark: i32 = 1;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const _ as *const _,
            4,
        );
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_SHOWWINDOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
    }
}

fn close() {
    if let Some(p) = unsafe { POPUP.load(Ordering::Relaxed).as_ref() } {
        unsafe {
            let _ = DestroyWindow(p.hwnd); // WM_NCDESTROY frees the rest
        }
    }
}

fn free(ptr: *mut Popup) {
    if !ptr.is_null() {
        drop(unsafe { Box::from_raw(ptr) });
    }
}

fn any_input_held() -> bool {
    // Every virtual key, mouse buttons included.
    (0x01..=0xFE).any(|vk| unsafe { GetAsyncKeyState(vk) } < 0)
}

impl Popup {
    fn s(&self, v: i32) -> i32 {
        scale(v, self.dpi)
    }

    fn repaint(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn row_at(&self, y: i32) -> Option<usize> {
        let top = self.s(HEADER_H + PAD);
        if y < top {
            return None;
        }
        let row = ((y - top) / self.s(ROW_H)) as usize;
        (row < self.menu.items.len()).then_some(row)
    }

    /// Hides the popup and runs `action` once the keys are released (`on_timer`).
    fn start(&mut self, action: Action) {
        self.pending = Some((action, Instant::now()));
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
            SetTimer(Some(self.hwnd), RUN_TIMER, 15, None);
        }
    }

    /// Applies an outcome. May destroy the window: `self` must not be used afterwards.
    fn apply(&mut self, outcome: Outcome) {
        match outcome {
            Outcome::Nothing => {}
            Outcome::Repaint => self.repaint(),
            Outcome::Close => close(),
            Outcome::Run(action) => self.start(action),
        }
    }

    /// Destroys the window: `self` must not be used afterwards.
    fn on_timer(&mut self) {
        let Some((action, chosen)) = self.pending else {
            return;
        };
        if !may_run(chosen.elapsed(), any_input_held()) {
            return;
        }
        let hwnd = self.hwnd;
        let screen_off =
            action == Action::ScreenOff || (action == Action::Sleep && self.standby_by_screen_off);
        unsafe {
            let _ = KillTimer(Some(hwnd), RUN_TIMER);
            if screen_off {
                // 2 = power off. Handled by DefWindowProc for any top-level window.
                DefWindowProcW(hwnd, WM_SYSCOMMAND, WPARAM(SC_MONITORPOWER as usize), LPARAM(2));
            }
            let _ = DestroyWindow(hwnd); // frees `self`
        }
        if !screen_off {
            run(action);
        }
    }

    fn paint(&self) {
        let fonts = &self.fonts;
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(self.hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(self.hwnd, &mut rc);
            let (w, h) = (rc.right, rc.bottom);
            let dc = CreateCompatibleDC(Some(hdc));
            let bmp = CreateCompatibleBitmap(hdc, w, h);
            let old = SelectObject(dc, bmp.into());
            fill(dc, rc, BG);
            SetBkMode(dc, TRANSPARENT);

            // Header.
            let header_h = self.s(HEADER_H);
            draw_text(
                dc,
                fonts.glyph,
                ACCENT,
                &'\u{E7E8}'.to_string(),
                RECT {
                    left: self.s(14),
                    top: 0,
                    right: self.s(40),
                    bottom: header_h,
                },
                DT_CENTER | DT_VCENTER,
            );
            draw_text(
                dc,
                fonts.title,
                TEXT,
                "Power",
                RECT {
                    left: self.s(48),
                    top: 0,
                    right: w - self.s(16),
                    bottom: header_h,
                },
                DT_LEFT | DT_VCENTER,
            );
            fill(
                dc,
                RECT {
                    left: 0,
                    top: header_h - 1,
                    right: w,
                    bottom: header_h,
                },
                LINE,
            );

            // Actions.
            let row_h = self.s(ROW_H);
            let list_top = header_h + self.s(PAD);
            for (i, &action) in self.menu.items.iter().enumerate() {
                let top = list_top + i as i32 * row_h;
                let row = RECT {
                    left: self.s(PAD),
                    top,
                    right: w - self.s(PAD),
                    bottom: top + row_h,
                };
                let selected = i == self.menu.selected;
                let armed = selected && self.menu.armed;
                if armed {
                    round_rect(dc, row, self.s(6), ARMED, Some(DANGER));
                } else if selected {
                    round_rect(dc, row, self.s(6), SELECTED, None);
                    let mid = top + row_h / 2;
                    round_rect(
                        dc,
                        RECT {
                            left: row.left,
                            top: mid - self.s(9),
                            right: row.left + self.s(3),
                            bottom: mid + self.s(9),
                        },
                        self.s(1),
                        ACCENT,
                        None,
                    );
                }
                let fg = if armed { DANGER } else { TEXT };
                draw_text(
                    dc,
                    fonts.glyph,
                    if armed { DANGER } else { SUBTLE },
                    &action.glyph().to_string(),
                    RECT {
                        left: row.left + self.s(10),
                        top,
                        right: row.left + self.s(38),
                        bottom: top + row_h,
                    },
                    DT_CENTER | DT_VCENTER,
                );
                let label = if armed { action.question() } else { action.label() };
                let chip_w = self.s(24);
                let chip = RECT {
                    left: row.right - self.s(10) - chip_w,
                    top: top + (row_h - self.s(22)) / 2,
                    right: row.right - self.s(10),
                    bottom: top + (row_h + self.s(22)) / 2,
                };
                draw_text(
                    dc,
                    fonts.body,
                    fg,
                    label,
                    RECT {
                        left: row.left + self.s(46),
                        top,
                        right: chip.left - self.s(8),
                        bottom: top + row_h,
                    },
                    DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
                );
                round_rect(dc, chip, self.s(4), CHIP, None);
                draw_text(
                    dc,
                    fonts.small,
                    fg,
                    &action.key().to_string(),
                    chip,
                    DT_CENTER | DT_VCENTER,
                );
            }

            // Hint.
            let hint_top = h - self.s(HINT_H);
            fill(
                dc,
                RECT {
                    left: 0,
                    top: hint_top,
                    right: w,
                    bottom: hint_top + 1,
                },
                LINE,
            );
            draw_text(
                dc,
                fonts.small,
                if self.menu.armed { DANGER } else { SUBTLE },
                &self.menu.hint(),
                RECT {
                    left: self.s(16),
                    top: hint_top,
                    right: w - self.s(16),
                    bottom: h,
                },
                DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
            );

            let _ = BitBlt(hdc, 0, 0, w, h, Some(dc), 0, 0, SRCCOPY);
            SelectObject(dc, old);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(dc);
            let _ = EndPaint(self.hwnd, &ps);
        }
    }
}

/// The menu input for a key press, ignoring auto-repeat so holding a letter cannot
/// confirm an action by itself.
fn key_input(vk: u16, repeat: bool) -> Option<Input> {
    if repeat {
        return None;
    }
    Some(match vk {
        v if v == VK_UP.0 || v == VK_LEFT.0 => Input::Up,
        v if v == VK_DOWN.0 || v == VK_RIGHT.0 || v == VK_TAB.0 => Input::Down,
        v if v == VK_HOME.0 => Input::Home,
        v if v == VK_END.0 => Input::End,
        v if v == VK_RETURN.0 || v == VK_SPACE.0 => Input::Enter,
        v if v == VK_ESCAPE.0 => Input::Esc,
        v @ 0x41..=0x5A => Input::Letter(v as u8 as char),
        _ => return None,
    })
}

unsafe extern "system" fn popup_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(p) = POPUP.load(Ordering::Relaxed).as_mut() else {
        return DefWindowProcW(hwnd, msg, wp, lp);
    };
    if p.hwnd != hwnd && msg != WM_NCDESTROY {
        // Messages sent during CreateWindowExW, before `hwnd` is stored.
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    match msg {
        WM_ERASEBKGND => return LRESULT(1),
        WM_PAINT => p.paint(),
        WM_KEYDOWN if p.pending.is_none() => {
            let repeat = lp.0 & (1 << 30) != 0;
            if let Some(input) = key_input(wp.0 as u16, repeat) {
                let outcome = p.menu.input(input);
                p.apply(outcome);
            }
        }
        WM_MOUSEMOVE if p.pending.is_none() => {
            // Only a real move (not the one Windows sends when the popup appears under a
            // still cursor) takes over the keyboard selection.
            let mut screen = POINT::default();
            let _ = GetCursorPos(&mut screen);
            if screen != p.last_mouse {
                p.last_mouse = screen;
                if let Some(i) = p.row_at((lp.0 >> 16 & 0xFFFF) as i16 as i32) {
                    let outcome = p.menu.select(i);
                    p.apply(outcome);
                }
            }
        }
        WM_LBUTTONUP if p.pending.is_none() => {
            if let Some(i) = p.row_at((lp.0 >> 16 & 0xFFFF) as i16 as i32) {
                let outcome = p.menu.choose(i);
                p.apply(outcome);
            }
        }
        WM_RBUTTONUP if p.pending.is_none() => close(),
        WM_TIMER if wp.0 == RUN_TIMER => p.on_timer(),
        WM_ACTIVATE if wp.0 & 0xFFFF != 0 => p.activated = true,
        // Hiding the popup to run an action also deactivates it: not a reason to close.
        WM_ACTIVATE if p.activated && p.pending.is_none() => close(),
        WM_NCDESTROY => {
            free(POPUP.swap(std::ptr::null_mut(), Ordering::Relaxed));
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn menu() -> Menu {
        Menu::new(available(true, false))
    }

    #[test]
    fn lists_only_what_the_pc_can_do() {
        let all = available(true, true);
        assert_eq!(all, Action::ALL);
        let none = available(false, false);
        assert!(!none.contains(&Action::Sleep) && !none.contains(&Action::Hibernate));
        assert_eq!(none.len(), 5);
    }

    #[test]
    fn accelerators_are_unique_letters() {
        let mut keys: Vec<char> = Action::ALL.iter().map(|a| a.key()).collect();
        assert!(keys.iter().all(char::is_ascii_uppercase));
        keys.sort();
        keys.dedup();
        assert_eq!(keys.len(), Action::ALL.len());
    }

    #[test]
    fn harmless_actions_run_at_once() {
        let mut m = menu();
        assert_eq!(m.input(Input::Letter('l')), Outcome::Run(Action::Lock));
        assert_eq!(m.input(Input::Letter('S')), Outcome::Run(Action::Sleep));
        let mut m = menu();
        assert_eq!(m.input(Input::Enter), Outcome::Run(Action::Lock));
    }

    #[test]
    fn session_enders_need_a_second_press() {
        let mut m = menu();
        assert_eq!(m.input(Input::Letter('R')), Outcome::Repaint);
        assert!(m.armed);
        assert_eq!(m.items[m.selected], Action::Restart);
        assert_eq!(m.input(Input::Letter('r')), Outcome::Run(Action::Restart));

        let mut m = menu();
        m.input(Input::Letter('U'));
        assert_eq!(m.input(Input::Enter), Outcome::Run(Action::ShutDown));

        // Enter on a selected session ender arms it first.
        let mut m = menu();
        m.input(Input::End);
        assert_eq!(m.input(Input::Enter), Outcome::Repaint);
        assert_eq!(m.input(Input::Enter), Outcome::Run(Action::ShutDown));
    }

    #[test]
    fn another_key_disarms() {
        let mut m = menu();
        m.input(Input::Letter('I'));
        assert!(m.armed);
        // A different session ender arms itself instead of confirming the first.
        assert_eq!(m.input(Input::Letter('R')), Outcome::Repaint);
        assert_eq!(m.items[m.selected], Action::Restart);
        assert!(m.armed);
        m.input(Input::Up);
        assert!(!m.armed);
        assert_eq!(m.input(Input::Enter), Outcome::Repaint, "sign out asks again");
    }

    #[test]
    fn esc_cancels_then_closes() {
        let mut m = menu();
        m.input(Input::Letter('U'));
        assert_eq!(m.input(Input::Esc), Outcome::Repaint);
        assert!(!m.armed);
        assert_eq!(m.input(Input::Esc), Outcome::Close);
    }

    #[test]
    fn arrows_wrap_around() {
        let mut m = menu();
        m.input(Input::Up);
        assert_eq!(m.selected, m.items.len() - 1);
        m.input(Input::Down);
        assert_eq!(m.selected, 0);
        assert_eq!(m.input(Input::Letter('H')), Outcome::Nothing, "no hibernate here");
        assert_eq!(m.input(Input::Letter('Z')), Outcome::Nothing);
    }

    #[test]
    fn keys_map_to_inputs() {
        assert_eq!(key_input(VK_DOWN.0, false), Some(Input::Down));
        assert_eq!(key_input(VK_RETURN.0, false), Some(Input::Enter));
        assert_eq!(key_input(b'R' as u16, false), Some(Input::Letter('R')));
        assert_eq!(key_input(b'R' as u16, true), None, "auto-repeat never confirms");
        assert_eq!(key_input(b'1' as u16, false), None);
    }

    #[test]
    fn waits_for_release_within_limits() {
        let ms = Duration::from_millis;
        assert!(!may_run(ms(20), false), "popup still on screen");
        assert!(may_run(ms(150), false));
        assert!(!may_run(ms(150), true));
        assert!(may_run(MAX_WAIT, true), "a stuck key does not block forever");
    }

    #[test]
    fn hint_explains_the_confirmation() {
        let mut m = menu();
        assert!(m.hint().contains("Esc closes"));
        m.input(Input::Letter('R'));
        assert_eq!(m.hint(), "R or Enter again to restart  ·  Esc cancels");
    }
}
