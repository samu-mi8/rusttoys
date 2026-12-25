//! The About window: version, build date, links, and what the process costs right now.
//!
//! Process figures come from Windows (`GetProcessMemoryInfo`, `GetGuiResources`,
//! `GetProcessHandleCount`, `GetProcessTimes`, a Toolhelp thread snapshot); the Rust heap
//! from the counting allocator in `heap.rs`. They refresh once a second, with one timer
//! that exists only while the window is open.
//!
//! # Per-module figures
//!
//! Every module lives in the same process and shares one heap, so exact per-module
//! memory is not measurable cheaply: attributing each allocation would need a "current
//! module" tag set around every entry point, but most module code is reached directly by
//! Windows (window procedures, hook callbacks, worker threads), never through the host,
//! and memory allocated by one callback is often freed by another. What *is* measurable is
//! what a module keeps when it is switched on: the host calls [`measure_enable`] around
//! `Module::enable`, which records the change in Rust heap, GDI and USER objects and
//! kernel handles. Later allocations only show in the process totals.

use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::Mutex;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, FILETIME, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, DrawTextW,
    EndPaint, GetMonitorInfoW, InvalidateRect, MonitorFromPoint, SelectObject, SetBkMode, SetTextColor,
    DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_VCENTER, DT_WORDBREAK, FW_NORMAL, FW_SEMIBOLD, HFONT, MONITORINFO,
    MONITOR_DEFAULTTONEAREST, PAINTSTRUCT, SRCCOPY, TRANSPARENT,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
};
use windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetGuiResources, GetProcessHandleCount, GetProcessTimes,
    GR_GDIOBJECTS, GR_USEROBJECTS,
};
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow, GetClientRect, GetCursorPos,
    GetWindowLongPtrW, IsIconic, IsWindow, KillTimer, LoadCursorW, RegisterClassExW, SendMessageW, SetCursor,
    SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow, CREATESTRUCTW, GWLP_USERDATA,
    HICON, HWND_TOP, ICON_BIG, ICON_SMALL, IDC_ARROW, IDC_HAND, SWP_NOACTIVATE, SWP_NOZORDER, SW_RESTORE,
    SW_SHOW, SW_SHOWNORMAL, WHEEL_DELTA, WINDOW_EX_STYLE, WM_CLOSE, WM_DESTROY, WM_DPICHANGED, WM_ERASEBKGND,
    WM_KEYDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCCREATE, WM_NCDESTROY, WM_PAINT, WM_SETCURSOR,
    WM_SETICON, WM_TIMER, WNDCLASSEXW, WS_CAPTION, WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU,
};

use crate::config::Config;
use crate::modules::Module;
use crate::ui::{apply_window_theme, draw_text, fill, font, round_rect, theme};
use crate::util::{app_icon, scale, utf16, wide};
use crate::{heap, Host};

/// Build date (UTC), set by `build.rs`.
pub const BUILD_DATE: &str = match option_env!("RUSTTOYS_BUILD_DATE") {
    Some(d) => d,
    None => "unknown",
};
pub const REPO_URL: &str = "https://github.com/samu-mi8/rusttoys";

const CLASS: PCWSTR = w!("RustToysAbout");
const TIMER_ID: usize = 1;

// Layout, in 96-DPI pixels.
const WIDTH: i32 = 580;
const MARGIN: i32 = 24;
const ROW: i32 = 22;
const PAD: i32 = 14;
const PROCESS_ROWS: i32 = 6;
const CARD1_TOP: i32 = 140;
const CARD1_H: i32 = PAD * 2 + PROCESS_ROWS * ROW;
const SECTION2_TOP: i32 = CARD1_TOP + CARD1_H + 20;
const CARD2_TOP: i32 = SECTION2_TOP + 24;
const NOTE_H: i32 = 66;

/// The open window, if any (one at a time).
static OPEN: AtomicIsize = AtomicIsize::new(0);

// --- Per-module measurements ---

/// What a module kept when it was switched on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Delta {
    pub heap: isize,
    pub gdi: i32,
    pub user: i32,
    pub handles: i32,
}

static MEASURED: Mutex<Vec<(&'static str, Delta)>> = Mutex::new(Vec::new());

#[derive(Clone, Copy)]
struct Counters {
    heap: usize,
    gdi: u32,
    user: u32,
    handles: u32,
}

impl Counters {
    fn now() -> Self {
        unsafe {
            let p = GetCurrentProcess();
            let mut handles = 0;
            let _ = GetProcessHandleCount(p, &mut handles);
            Self {
                heap: heap::live(),
                gdi: GetGuiResources(p, GR_GDIOBJECTS),
                user: GetGuiResources(p, GR_USEROBJECTS),
                handles,
            }
        }
    }

    fn since(&self, before: &Counters) -> Delta {
        Delta {
            heap: self.heap as isize - before.heap as isize,
            gdi: self.gdi as i32 - before.gdi as i32,
            user: self.user as i32 - before.user as i32,
            handles: self.handles as i32 - before.handles as i32,
        }
    }
}

/// Switches a module on and records what it kept (see the module docs).
pub fn measure_enable(module: &mut dyn Module, cfg: &Config) {
    let before = Counters::now();
    module.enable(cfg);
    let delta = Counters::now().since(&before);
    let id = module.id();
    let mut m = MEASURED.lock().unwrap_or_else(|e| e.into_inner());
    match m.iter_mut().find(|(i, _)| *i == id) {
        Some(entry) => entry.1 = delta,
        None => m.push((id, delta)),
    }
}

fn measured(id: &str) -> Option<Delta> {
    let m = MEASURED.lock().unwrap_or_else(|e| e.into_inner());
    m.iter().find(|(i, _)| *i == id).map(|(_, d)| *d)
}

// --- Process figures ---

#[derive(Clone, Copy, Default)]
struct Sample {
    private: usize,
    working_set: usize,
    peak_working_set: usize,
    heap: heap::Stats,
    handles: u32,
    gdi: u32,
    user: u32,
    threads: u32,
    uptime_secs: u64,
    /// Kernel + user time, in 100 ns units.
    cpu: u64,
}

fn filetime(t: FILETIME) -> u64 {
    (t.dwHighDateTime as u64) << 32 | t.dwLowDateTime as u64
}

fn thread_count() -> u32 {
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) else {
            return 0;
        };
        let pid = GetCurrentProcessId();
        let mut e = THREADENTRY32 {
            dwSize: size_of::<THREADENTRY32>() as u32,
            ..Default::default()
        };
        let mut n = 0;
        let mut ok = Thread32First(snap, &mut e).is_ok();
        while ok {
            if e.th32OwnerProcessID == pid {
                n += 1;
            }
            ok = Thread32Next(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
        n
    }
}

fn sample() -> Sample {
    let c = Counters::now();
    let mut s = Sample {
        heap: heap::stats(),
        handles: c.handles,
        gdi: c.gdi,
        user: c.user,
        threads: thread_count(),
        ..Default::default()
    };
    unsafe {
        let p = GetCurrentProcess();
        let mut m = PROCESS_MEMORY_COUNTERS_EX {
            cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            ..Default::default()
        };
        if GetProcessMemoryInfo(p, &mut m as *mut _ as *mut PROCESS_MEMORY_COUNTERS, m.cb).is_ok() {
            s.private = m.PrivateUsage;
            s.working_set = m.WorkingSetSize;
            s.peak_working_set = m.PeakWorkingSetSize;
        }
        let [mut created, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
        if GetProcessTimes(p, &mut created, &mut exited, &mut kernel, &mut user).is_ok() {
            let now = filetime(GetSystemTimeAsFileTime());
            s.uptime_secs = now.saturating_sub(filetime(created)) / 10_000_000;
            s.cpu = filetime(kernel) + filetime(user);
        }
    }
    s
}

// --- Formatting (pure, unit-tested) ---

/// `512 B`, `12.3 KB`, `8.4 MB`, `1.20 GB` (binary units, as Task Manager).
pub fn fmt_bytes(n: usize) -> String {
    const K: f64 = 1024.0;
    let v = n as f64;
    if v < K {
        format!("{n} B")
    } else if v < K * K {
        format!("{:.1} KB", v / K)
    } else if v < K * K * K {
        format!("{:.1} MB", v / (K * K))
    } else {
        format!("{:.2} GB", v / (K * K * K))
    }
}

/// `+12.3 KB`, `−2.0 KB`, `0`.
pub fn fmt_delta_bytes(n: isize) -> String {
    match n {
        0 => "0".into(),
        n if n > 0 => format!("+{}", fmt_bytes(n as usize)),
        n => format!("\u{2212}{}", fmt_bytes(n.unsigned_abs())),
    }
}

/// `+3`, `−1`, `0`.
pub fn fmt_delta(n: i32) -> String {
    match n {
        n if n > 0 => format!("+{n}"),
        n if n < 0 => format!("\u{2212}{}", n.unsigned_abs()),
        _ => "0".into(),
    }
}

/// `45 s`, `12 min 03 s`, `3 h 05 min`, `2 d 04 h`.
pub fn fmt_duration(secs: u64) -> String {
    let (d, h, m, s) = (secs / 86_400, secs / 3600 % 24, secs / 60 % 60, secs % 60);
    if d > 0 {
        format!("{d} d {h:02} h")
    } else if h > 0 {
        format!("{h} h {m:02} min")
    } else if m > 0 {
        format!("{m} min {s:02} s")
    } else {
        format!("{s} s")
    }
}

/// CPU time from 100 ns units: `0.42 s`, `12.3 s`, `4 min 05 s`.
pub fn fmt_cpu(units: u64) -> String {
    let secs = units as f64 / 1e7;
    if secs < 10.0 {
        format!("{secs:.2} s")
    } else if secs < 60.0 {
        format!("{secs:.1} s")
    } else {
        fmt_duration(secs as u64)
    }
}

// --- The window ---

#[derive(Clone, Copy, PartialEq)]
enum Hit {
    None,
    Repo,
    Folder,
}

struct Fonts {
    title: HFONT,
    body: HFONT,
    small: HFONT,
    section: HFONT,
}

impl Fonts {
    fn new(dpi: u32) -> Self {
        Self {
            title: font(26, FW_SEMIBOLD.0, w!("Segoe UI"), dpi),
            body: font(13, FW_NORMAL.0, w!("Segoe UI"), dpi),
            small: font(12, FW_NORMAL.0, w!("Segoe UI"), dpi),
            section: font(13, FW_SEMIBOLD.0, w!("Segoe UI"), dpi),
        }
    }

    fn delete(&self) {
        for f in [self.title, self.body, self.small, self.section] {
            unsafe {
                let _ = DeleteObject(f.into());
            }
        }
    }
}

struct About {
    hwnd: HWND,
    host: *const Host,
    dpi: u32,
    fonts: Fonts,
    icons: [HICON; 2],
    os: String,
    sample: Sample,
    hover: Hit,
    links: [RECT; 2],
    /// How far the content is scrolled, in physical pixels.
    scroll: i32,
}

/// Opens the About window, or brings it to the front if it is already open.
pub fn open(host: *const Host) {
    unsafe {
        let existing = HWND(OPEN.load(Ordering::Relaxed) as *mut _);
        if !existing.is_invalid() && IsWindow(Some(existing)).as_bool() {
            if IsIconic(existing).as_bool() {
                let _ = ShowWindow(existing, SW_RESTORE);
            }
            let _ = SetForegroundWindow(existing);
            return;
        }
        let Ok(hinst) = GetModuleHandleW(None) else { return };
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);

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

        let me = Box::new(About {
            hwnd: HWND::default(),
            host,
            dpi,
            fonts: Fonts::new(dpi),
            icons: [app_icon(scale(32, dpi)), app_icon(scale(16, dpi))],
            os: crate::crash::os_version(),
            sample: sample(),
            hover: Hit::None,
            links: [RECT::default(); 2],
            scroll: 0,
        });
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
        let (w, h) = me.window_size(style);
        let work = mi.rcWork;
        let h = h.min((work.bottom - work.top) * 9 / 10);
        let x = work.left + (work.right - work.left - w) / 2;
        let y = work.top + ((work.bottom - work.top - h) / 2).max(0);
        let raw = Box::into_raw(me);
        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLASS,
            w!("About RustToys"),
            style,
            x,
            y,
            w,
            h,
            None,
            None,
            Some(hinst.into()),
            Some(raw as *const _),
        ) else {
            // WM_NCDESTROY has not run: the box is still ours.
            drop(Box::from_raw(raw));
            return;
        };
        OPEN.store(hwnd.0 as isize, Ordering::Relaxed);
        apply_window_theme(hwnd);
        let icons = (*raw).icons;
        SendMessageW(
            hwnd,
            WM_SETICON,
            Some(WPARAM(ICON_BIG as usize)),
            Some(LPARAM(icons[0].0 as isize)),
        );
        SendMessageW(
            hwnd,
            WM_SETICON,
            Some(WPARAM(ICON_SMALL as usize)),
            Some(LPARAM(icons[1].0 as isize)),
        );
        let _ = SetTimer(Some(hwnd), TIMER_ID, 1000, None);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }
}

impl About {
    fn s(&self, v: i32) -> i32 {
        scale(v, self.dpi)
    }

    /// A content position (96-DPI) on screen, after scrolling.
    fn y(&self, v: i32) -> i32 {
        self.s(v) - self.scroll
    }

    fn host(&self) -> &Host {
        unsafe { &*self.host }
    }

    fn card2_h(&self) -> i32 {
        PAD * 2 + (self.host().slots.len() as i32 + 1) * ROW
    }

    /// Height of the whole content, in 96-DPI pixels.
    fn content_h(&self) -> i32 {
        CARD2_TOP + self.card2_h() + 12 + NOTE_H
    }

    fn window_size(&self, style: windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE) -> (i32, i32) {
        let mut r = RECT {
            left: 0,
            top: 0,
            right: self.s(WIDTH),
            bottom: self.s(self.content_h()),
        };
        unsafe {
            let _ = AdjustWindowRectExForDpi(&mut r, style, false, WINDOW_EX_STYLE(0), self.dpi);
        }
        (r.right - r.left, r.bottom - r.top)
    }

    fn max_scroll(&self) -> i32 {
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut rc);
        }
        (self.s(self.content_h()) - rc.bottom).max(0)
    }

    fn refresh(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn hit(&self, pt: POINT) -> Hit {
        let inside = |r: &RECT| crate::ui::contains(r, pt.x, pt.y);
        if inside(&self.links[0]) {
            Hit::Repo
        } else if inside(&self.links[1]) {
            Hit::Folder
        } else {
            Hit::None
        }
    }

    fn click(&self, pt: POINT) {
        let target = match self.hit(pt) {
            Hit::Repo => REPO_URL.to_string(),
            Hit::Folder => crate::config::dir().display().to_string(),
            Hit::None => return,
        };
        let t = wide(&target);
        unsafe {
            ShellExecuteW(None, w!("open"), PCWSTR(t.as_ptr()), None, None, SW_SHOWNORMAL);
        }
    }

    fn paint(&mut self) {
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

            let m = self.s(MARGIN);
            let right = rc.right - m;
            let row = |top: i32, bottom: i32| RECT {
                left: m,
                top: self.y(top),
                right,
                bottom: self.y(bottom),
            };

            // Header.
            draw_text(
                dc,
                self.fonts.title,
                t.text,
                "RustToys",
                row(14, 52),
                DT_LEFT | DT_VCENTER,
            );
            let version = format!(
                "Version {}  ·  built {}  ·  {}",
                env!("CARGO_PKG_VERSION"),
                BUILD_DATE,
                self.os
            );
            draw_text(
                dc,
                self.fonts.body,
                t.subtle,
                &version,
                row(52, 74),
                DT_LEFT | DT_VCENTER,
            );

            // Links.
            let link_row = row(80, 102);
            let mut x = m;
            let mut links = [RECT::default(); 2];
            for (i, (label, hit)) in [
                ("GitHub repository", Hit::Repo),
                ("Open data folder", Hit::Folder),
            ]
            .into_iter()
            .enumerate()
            {
                let w = crate::ui::text_width(dc, self.fonts.body, label);
                let r = RECT {
                    left: x,
                    right: x + w,
                    ..link_row
                };
                let color = if self.hover == hit { t.text } else { t.accent };
                draw_text(dc, self.fonts.body, color, label, r, DT_LEFT | DT_VCENTER);
                links[i] = r;
                x += w + self.s(24);
            }
            let crash = if crate::crash::enabled() {
                "Crash log on (crash.log)"
            } else {
                "Crash log off"
            };
            draw_text(
                dc,
                self.fonts.small,
                t.subtle,
                crash,
                link_row,
                DT_RIGHT | DT_VCENTER,
            );

            // Process figures.
            draw_text(
                dc,
                self.fonts.section,
                t.text,
                "Process",
                row(CARD1_TOP - 24, CARD1_TOP - 4),
                DT_LEFT | DT_VCENTER,
            );
            let card1 = row(CARD1_TOP, CARD1_TOP + CARD1_H);
            round_rect(dc, card1, self.s(8), t.card, Some(t.card_border));
            let s = self.sample;
            let left_col = [
                ("Private bytes", fmt_bytes(s.private)),
                ("Working set", fmt_bytes(s.working_set)),
                ("Peak working set", fmt_bytes(s.peak_working_set)),
                ("Rust heap", fmt_bytes(s.heap.live)),
                ("Rust heap peak", fmt_bytes(s.heap.peak)),
                ("Allocations made", s.heap.allocs.to_string()),
            ];
            let right_col = [
                ("Handles", s.handles.to_string()),
                ("GDI objects", s.gdi.to_string()),
                ("USER objects", s.user.to_string()),
                ("Threads", s.threads.to_string()),
                ("Uptime", fmt_duration(s.uptime_secs)),
                ("CPU time", fmt_cpu(s.cpu)),
            ];
            let inner_l = card1.left + self.s(16);
            let inner_r = card1.right - self.s(16);
            let mid = (inner_l + inner_r) / 2;
            let gap = self.s(16);
            for (col, (l, r)) in [
                (left_col, (inner_l, mid - gap)),
                (right_col, (mid + gap, inner_r)),
            ] {
                for (i, (label, value)) in col.iter().enumerate() {
                    let top = CARD1_TOP + PAD + i as i32 * ROW;
                    let cell = RECT {
                        left: l,
                        top: self.y(top),
                        right: r,
                        bottom: self.y(top + ROW),
                    };
                    draw_text(dc, self.fonts.body, t.subtle, label, cell, DT_LEFT | DT_VCENTER);
                    draw_text(dc, self.fonts.body, t.text, value, cell, DT_RIGHT | DT_VCENTER);
                }
            }

            // Modules.
            draw_text(
                dc,
                self.fonts.section,
                t.text,
                "Modules  ·  kept when switched on",
                row(SECTION2_TOP, SECTION2_TOP + 20),
                DT_LEFT | DT_VCENTER,
            );
            let card2 = row(CARD2_TOP, CARD2_TOP + self.card2_h());
            round_rect(dc, card2, self.s(8), t.card, Some(t.card_border));
            let l = card2.left + self.s(16);
            // Column edges, relative to `l`, in 96-DPI pixels.
            let cols = [
                (0, 190),
                (190, 240),
                (240, 330),
                (330, 375),
                (375, 430),
                (430, 500),
            ];
            let cell = |c: usize, top: i32| RECT {
                left: l + self.s(cols[c].0),
                top: self.y(top),
                right: (l + self.s(cols[c].1)).min(card2.right - self.s(16)),
                bottom: self.y(top + ROW),
            };
            let head_top = CARD2_TOP + PAD;
            for (c, title) in ["Module", "State", "Heap", "GDI", "USER", "Handles"]
                .iter()
                .enumerate()
            {
                let align = if c < 2 { DT_LEFT } else { DT_RIGHT };
                draw_text(
                    dc,
                    self.fonts.small,
                    t.subtle,
                    title,
                    cell(c, head_top),
                    align | DT_VCENTER,
                );
            }
            for (i, slot) in self.host().slots.iter().enumerate() {
                let top = head_top + (i as i32 + 1) * ROW;
                let module = slot.module.name();
                draw_text(
                    dc,
                    self.fonts.body,
                    t.text,
                    module,
                    cell(0, top),
                    DT_LEFT | DT_VCENTER,
                );
                let (state, color) = if slot.enabled {
                    ("on", t.accent)
                } else {
                    ("off", t.subtle)
                };
                draw_text(
                    dc,
                    self.fonts.body,
                    color,
                    state,
                    cell(1, top),
                    DT_LEFT | DT_VCENTER,
                );
                let values = match measured(slot.module.id()).filter(|_| slot.enabled) {
                    Some(d) => [
                        fmt_delta_bytes(d.heap),
                        fmt_delta(d.gdi),
                        fmt_delta(d.user),
                        fmt_delta(d.handles),
                    ],
                    None => std::array::from_fn(|_| "\u{2014}".to_string()),
                };
                for (c, v) in values.iter().enumerate() {
                    draw_text(
                        dc,
                        self.fonts.body,
                        t.text,
                        v,
                        cell(c + 2, top),
                        DT_RIGHT | DT_VCENTER,
                    );
                }
            }

            // How to read the module figures.
            let note_top = CARD2_TOP + self.card2_h() + 12;
            let mut note = row(note_top, note_top + NOTE_H);
            let mut text = utf16(
                "Per module: Rust heap, GDI and USER objects and handles the module kept when it was \
                 switched on. What it allocates later, in its windows, hooks and threads, counts only \
                 in the process figures: modules share one heap, and tagging every allocation would \
                 cost more than it tells.",
            );
            SelectObject(dc, self.fonts.small.into());
            SetTextColor(dc, t.subtle);
            DrawTextW(dc, &mut text, &mut note, DT_LEFT | DT_WORDBREAK | DT_NOPREFIX);
            self.links = links;

            let _ = BitBlt(hdc, 0, 0, rc.right, rc.bottom, Some(dc), 0, 0, SRCCOPY);
            SelectObject(dc, old);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(dc);
            let _ = EndPaint(self.hwnd, &ps);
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
            WM_TIMER if wp.0 == TIMER_ID => {
                self.sample = sample();
                self.refresh();
            }
            WM_MOUSEMOVE => {
                let hit = self.hit(point());
                if hit != self.hover {
                    self.hover = hit;
                    self.refresh();
                }
            }
            WM_SETCURSOR if (lp.0 & 0xFFFF) as u32 == 1 => unsafe {
                let cursor = if self.hover == Hit::None {
                    IDC_ARROW
                } else {
                    IDC_HAND
                };
                SetCursor(LoadCursorW(None, cursor).ok());
                return Some(LRESULT(1));
            },
            WM_LBUTTONUP => self.click(point()),
            WM_MOUSEWHEEL => {
                let notches = (wp.0 >> 16 & 0xFFFF) as i16 as i32 / WHEEL_DELTA as i32;
                let next = (self.scroll - notches * self.s(ROW * 3)).clamp(0, self.max_scroll());
                if next != self.scroll {
                    self.scroll = next;
                    self.hover = Hit::None;
                    self.refresh();
                }
            }
            WM_KEYDOWN if wp.0 == VK_ESCAPE.0 as usize => unsafe {
                let _ = DestroyWindow(self.hwnd);
            },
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
            WM_CLOSE => unsafe {
                let _ = DestroyWindow(self.hwnd);
            },
            WM_DESTROY => unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_ID);
                OPEN.store(0, Ordering::Relaxed);
            },
            _ => return None,
        }
        Some(LRESULT(0))
    }
}

impl Drop for About {
    fn drop(&mut self) {
        self.fonts.delete();
        for icon in self.icons {
            unsafe {
                let _ = DestroyIcon(icon);
            }
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lp.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
    }
    let me = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut About;
    if msg == WM_NCDESTROY {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        if !me.is_null() {
            // The window owns its state: freed with it.
            drop(Box::from_raw(me));
        }
    } else if let Some(a) = me.as_mut() {
        a.hwnd = hwnd;
        if let Some(r) = a.handle(msg, wp, lp) {
            return r;
        }
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_bytes() {
        assert_eq!(fmt_bytes(0), "0 B");
        assert_eq!(fmt_bytes(1023), "1023 B");
        assert_eq!(fmt_bytes(1536), "1.5 KB");
        assert_eq!(fmt_bytes(8 * 1024 * 1024 + 400 * 1024), "8.4 MB");
        assert_eq!(fmt_bytes(3 << 30), "3.00 GB");
        assert_eq!(fmt_delta_bytes(0), "0");
        assert_eq!(fmt_delta_bytes(2048), "+2.0 KB");
        assert_eq!(fmt_delta_bytes(-512), "\u{2212}512 B");
        assert_eq!(fmt_delta(3), "+3");
        assert_eq!(fmt_delta(-1), "\u{2212}1");
        assert_eq!(fmt_delta(0), "0");
    }

    #[test]
    fn formats_durations() {
        assert_eq!(fmt_duration(0), "0 s");
        assert_eq!(fmt_duration(45), "45 s");
        assert_eq!(fmt_duration(12 * 60 + 3), "12 min 03 s");
        assert_eq!(fmt_duration(3 * 3600 + 5 * 60 + 59), "3 h 05 min");
        assert_eq!(fmt_duration(2 * 86_400 + 4 * 3600), "2 d 04 h");
        assert_eq!(fmt_cpu(4_200_000), "0.42 s");
        assert_eq!(fmt_cpu(123_000_000), "12.3 s");
        assert_eq!(fmt_cpu(2_450_000_000), "4 min 05 s");
    }

    #[test]
    fn deltas_between_counters() {
        let before = Counters {
            heap: 1000,
            gdi: 10,
            user: 5,
            handles: 100,
        };
        let after = Counters {
            heap: 400,
            gdi: 13,
            user: 5,
            handles: 101,
        };
        assert_eq!(
            after.since(&before),
            Delta {
                heap: -600,
                gdi: 3,
                user: 0,
                handles: 1
            }
        );
    }

    #[test]
    fn samples_this_process() {
        let s = sample();
        assert!(s.private > 0 && s.working_set > 0);
        assert!(s.threads >= 1);
        assert!(s.handles > 0);
        assert!(s.heap.allocs > 0);
    }

    #[test]
    fn build_date_is_set() {
        assert_eq!(BUILD_DATE.len(), 10, "{BUILD_DATE}");
        assert_eq!(&BUILD_DATE[4..5], "-");
    }
}
