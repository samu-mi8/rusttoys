//! The Peek window: one file at a time, picture, text, preview handler or icon.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, AtomicPtr, AtomicU64, Ordering};
use std::sync::Arc;

use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{
    COLORREF, FILETIME, HWND, LPARAM, LRESULT, POINT, RECT, SYSTEMTIME, WPARAM,
};
use windows::Win32::Globalization::{GetDateFormatEx, GetTimeFormatEx, DATE_SHORTDATE, TIME_NOSECONDS};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject,
    EndPaint, GetMonitorInfoW, GetTextExtentPoint32W, InvalidateRect, MonitorFromPoint, MonitorFromWindow,
    SelectObject, SetBkMode, SetBrushOrgEx, SetStretchBltMode, SetTextColor, StretchBlt, TextOutW,
    UpdateWindow, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT,
    DT_VCENTER, FW_NORMAL, FW_SEMIBOLD, HALFTONE, HBITMAP, HDC, HFONT, HGDIOBJ, MONITORINFO,
    MONITOR_DEFAULTTONEAREST, PAINTSTRUCT, SRCCOPY, TRANSPARENT,
};
use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
use windows::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SetFocus, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SPACE,
    VK_UP,
};
use windows::Win32::UI::Shell::{SHGetFileInfoW, ShellExecuteW, SHFILEINFOW, SHGFI_TYPENAME};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow, GetClientRect, GetCursorPos,
    GetWindowLongPtrW, GetWindowRect, IsIconic, LoadCursorW, RegisterClassExW, SendMessageW,
    SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow, CREATESTRUCTW,
    GWLP_USERDATA, HICON, ICON_BIG, ICON_SMALL, IDC_ARROW, MINMAXINFO, SWP_NOACTIVATE, SWP_NOZORDER,
    SW_RESTORE, SW_SHOW, SW_SHOWNORMAL, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE, WM_DESTROY, WM_DPICHANGED,
    WM_ERASEBKGND, WM_EXITSIZEMOVE, WM_GETMINMAXINFO, WM_KEYDOWN, WM_MOUSEWHEEL, WM_NCCREATE, WM_NCDESTROY,
    WM_PAINT, WM_SETICON, WM_SIZE, WNDCLASSEXW, WS_CLIPCHILDREN, WS_OVERLAPPEDWINDOW,
};

use super::formats::{self, classify, format_size, Kind};
use super::load::{self, Job, Loaded, Pixels, TextDoc, WM_APP_LOADED};
use super::shell::{handler_clsid, Handler, WM_APP_FRAME_KEY};
use crate::ui::{apply_window_theme, draw_text, fill, font, theme};
use crate::util::{app_icon, scale, utf16, wide};

const CLASS: PCWSTR = w!("RustToysPeek");
/// Clip children: a preview handler draws in a child window (of another process) that
/// our own painting must not cover.
const STYLE: WINDOW_STYLE = WINDOW_STYLE(WS_OVERLAPPEDWINDOW.0 | WS_CLIPCHILDREN.0);

/// Client size in 96-DPI pixels, remembered in `peek.width` / `peek.height`.
pub const DEFAULT_WIDTH: i32 = 960;
pub const DEFAULT_HEIGHT: i32 = 640;
static WIDTH: AtomicI32 = AtomicI32::new(DEFAULT_WIDTH);
static HEIGHT: AtomicI32 = AtomicI32::new(DEFAULT_HEIGHT);

const MIN_WIDTH: i32 = 360;
const MIN_HEIGHT: i32 = 240;
/// Space around pictures and the info page.
const MARGIN: i32 = 16;
/// Bottom bar of the text viewer.
const STATUS_H: i32 = 28;
/// Longest text line drawn, in UTF-16 units (minified files have megabyte-long lines).
const MAX_DRAWN_LINE: usize = 2000;

/// Remembered window size (from the configuration).
pub fn set_size(width: i32, height: i32) {
    WIDTH.store(width.clamp(MIN_WIDTH, 8000), Ordering::Relaxed);
    HEIGHT.store(height.clamp(MIN_HEIGHT, 8000), Ordering::Relaxed);
}

static VIEWER: AtomicPtr<Viewer> = AtomicPtr::new(std::ptr::null_mut());

/// Shows `path`. If the viewer already shows it, closes it instead (the hotkey toggles).
/// `anchor`: the window the request came from, to open on its monitor.
pub fn toggle(path: PathBuf, anchor: Option<HWND>) {
    match unsafe { VIEWER.load(Ordering::Relaxed).as_mut() } {
        Some(v) if v.starting => {}
        Some(v) if same_path(&v.path, &path) => close(),
        Some(v) => {
            v.load(path);
            v.bring_to_front();
        }
        None => Viewer::open(path, anchor),
    }
}

/// Shows `path`, opening the viewer if needed.
pub fn show(path: PathBuf) {
    match unsafe { VIEWER.load(Ordering::Relaxed).as_mut() } {
        Some(v) if v.starting => {}
        Some(v) => {
            v.load(path);
            v.bring_to_front();
        }
        None => Viewer::open(path, None),
    }
}

pub fn close() {
    if let Some(v) = unsafe { VIEWER.load(Ordering::Relaxed).as_mut() } {
        v.close();
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    a.as_os_str()
        .to_string_lossy()
        .eq_ignore_ascii_case(&b.as_os_str().to_string_lossy())
}

// ---------------------------------------------------------------------------
// File details

struct Meta {
    name: String,
    is_dir: bool,
    bytes: u64,
    modified: String,
    type_name: String,
}

impl Meta {
    fn read(path: &Path) -> Self {
        let name = path.file_name().map_or_else(
            || path.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        );
        let md = std::fs::metadata(path).ok();
        let modified = md
            .as_ref()
            .and_then(|m| m.modified().ok())
            .map(format_time)
            .unwrap_or_default();
        Self {
            name,
            is_dir: md.as_ref().is_some_and(|m| m.is_dir()),
            bytes: md.as_ref().map_or(0, |m| m.len()),
            modified,
            type_name: type_name(path),
        }
    }

    fn title(&self) -> String {
        let mut parts = vec![self.name.clone()];
        if !self.is_dir {
            parts.push(format_size(self.bytes));
        }
        if !self.modified.is_empty() {
            parts.push(self.modified.clone());
        }
        parts.join("  —  ")
    }
}

/// "JPEG image", "Text Document"... as Explorer's Type column.
fn type_name(path: &Path) -> String {
    let mut info = SHFILEINFOW::default();
    let ok = unsafe {
        SHGetFileInfoW(
            &HSTRING::from(path.as_os_str()),
            FILE_FLAGS_AND_ATTRIBUTES(0),
            Some(&mut info),
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_TYPENAME,
        )
    } != 0;
    if !ok {
        return String::new();
    }
    let n = info
        .szTypeName
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(info.szTypeName.len());
    String::from_utf16_lossy(&info.szTypeName[..n])
}

/// A file time as short date and time in the user's format and time zone.
fn format_time(t: std::time::SystemTime) -> String {
    let Ok(since) = t.duration_since(std::time::UNIX_EPOCH) else {
        return String::new();
    };
    let ticks = since.as_nanos() as u64 / 100 + 116_444_736_000_000_000;
    let ft = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    unsafe {
        let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
        if FileTimeToSystemTime(&ft, &mut utc).is_err()
            || SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).is_err()
        {
            return String::new();
        }
        let mut buf = [0u16; 128];
        let n = GetDateFormatEx(
            PCWSTR::null(),
            DATE_SHORTDATE,
            Some(&local),
            PCWSTR::null(),
            Some(&mut buf),
            PCWSTR::null(),
        );
        let date = String::from_utf16_lossy(&buf[..(n.max(1) - 1) as usize]);
        let n = GetTimeFormatEx(
            PCWSTR::null(),
            TIME_NOSECONDS,
            Some(&local),
            PCWSTR::null(),
            Some(&mut buf),
        );
        let time = String::from_utf16_lossy(&buf[..(n.max(1) - 1) as usize]);
        format!("{date} {time}")
    }
}

/// The files of `path`'s folder in viewing order (folders first, natural sort), without
/// hidden and system items (unless `path` is one), and where `path` is among them.
fn siblings(path: &Path) -> (Vec<PathBuf>, Option<usize>) {
    use std::os::windows::fs::MetadataExt;
    const HIDDEN_OR_SYSTEM: u32 = 0x2 | 0x4;
    let Some(dir) = path.parent() else {
        return (Vec::new(), None);
    };
    let current = path.file_name().map(|n| n.to_string_lossy().to_lowercase());
    let mut entries: Vec<(bool, String)> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| {
                    let name = e.file_name().to_string_lossy().into_owned();
                    let md = e.metadata().ok()?;
                    let is_current = current.as_deref() == Some(name.to_lowercase().as_str());
                    if md.file_attributes() & HIDDEN_OR_SYSTEM != 0 && !is_current {
                        return None;
                    }
                    Some((md.is_dir(), name))
                })
                .collect()
        })
        .unwrap_or_default();
    formats::sort_entries(&mut entries);
    let index = entries
        .iter()
        .position(|(_, n)| current.as_deref() == Some(n.to_lowercase().as_str()));
    (entries.into_iter().map(|(_, n)| dir.join(n)).collect(), index)
}

// ---------------------------------------------------------------------------
// Pictures on screen

/// A picture composited over the background colour, in a memory DC ready to blit.
struct Composite {
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    w: i32,
    h: i32,
    bg: COLORREF,
}

impl Composite {
    fn new(pix: &Pixels, bg: COLORREF) -> Option<Self> {
        let (w, h) = (pix.w as i32, pix.h as i32);
        unsafe {
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let bmp = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
            let out = std::slice::from_raw_parts_mut(bits as *mut u8, (w * h * 4) as usize);
            let back = [(bg.0 >> 16) as u8, (bg.0 >> 8) as u8, bg.0 as u8]; // B, G, R
            for (o, p) in out
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(pix.data.as_chunks::<4>().0)
            {
                let rest = 255 - p[3] as u32;
                for c in 0..3 {
                    o[c] = (p[c] as u32 + (back[c] as u32 * rest + 127) / 255).min(255) as u8;
                }
                o[3] = 255;
            }
            let dc = CreateCompatibleDC(None);
            let old = SelectObject(dc, bmp.into());
            Some(Self {
                dc,
                bmp,
                old,
                w,
                h,
                bg,
            })
        }
    }

    /// Draws into `r` of `dc`, scaled with GDI's halftone filter when needed.
    fn draw(&self, dc: HDC, r: RECT) {
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        unsafe {
            if (w, h) == (self.w, self.h) {
                let _ = BitBlt(dc, r.left, r.top, w, h, Some(self.dc), 0, 0, SRCCOPY);
            } else {
                SetStretchBltMode(dc, HALFTONE);
                let _ = SetBrushOrgEx(dc, 0, 0, None);
                let _ = StretchBlt(
                    dc,
                    r.left,
                    r.top,
                    w,
                    h,
                    Some(self.dc),
                    0,
                    0,
                    self.w,
                    self.h,
                    SRCCOPY,
                );
            }
        }
    }
}

impl Drop for Composite {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bmp.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

/// A picture to show: its pixels are kept only while they have transparency (the
/// composite must be redone when the theme's background changes).
struct Picture {
    w: u32,
    h: u32,
    pixels: Option<Pixels>,
    composite: Option<Composite>,
}

impl Picture {
    fn new(pix: Pixels) -> Self {
        let mut p = Self {
            w: pix.w,
            h: pix.h,
            pixels: Some(pix),
            composite: None,
        };
        p.prepare(theme().bg);
        p
    }

    fn prepare(&mut self, bg: COLORREF) {
        if self.composite.as_ref().is_some_and(|c| c.bg == bg) {
            return;
        }
        let Some(pix) = &self.pixels else { return };
        self.composite = Composite::new(pix, bg);
        if pix.data.as_chunks::<4>().0.iter().all(|p| p[3] == 255) {
            self.pixels = None; // opaque: the composite never changes
        }
    }

    fn draw(&mut self, dc: HDC, r: RECT) {
        self.prepare(theme().bg);
        if let Some(c) = &self.composite {
            c.draw(dc, r);
        }
    }
}

// ---------------------------------------------------------------------------
// Window

enum Content {
    Loading,
    Image(Picture),
    Text {
        doc: TextDoc,
        top: usize,
    },
    Handler(Handler),
    Info {
        icon: Option<Picture>,
        /// Folders: (files, folders, bytes, capped) once counted.
        stats: Option<(u64, u64, u64, bool)>,
    },
}

struct Fonts {
    title: HFONT,
    body: HFONT,
    small: HFONT,
    mono: HFONT,
}

impl Fonts {
    fn new(dpi: u32) -> Self {
        Self {
            title: font(20, FW_SEMIBOLD.0, w!("Segoe UI"), dpi),
            body: font(14, FW_NORMAL.0, w!("Segoe UI"), dpi),
            small: font(12, FW_NORMAL.0, w!("Segoe UI"), dpi),
            mono: font(14, FW_NORMAL.0, w!("Consolas"), dpi),
        }
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        for f in [self.title, self.body, self.small, self.mono] {
            unsafe {
                let _ = DeleteObject(f.into());
            }
        }
    }
}

struct Viewer {
    hwnd: HWND,
    dpi: u32,
    fonts: Fonts,
    app_icons: [HICON; 2],
    path: PathBuf,
    meta: Meta,
    content: Content,
    /// Bumped on every load; workers tag their results with it.
    generation: Arc<AtomicU64>,
    /// The folder's files, read on the first arrow key.
    siblings: Option<(Vec<PathBuf>, Option<usize>)>,
    /// Largest picture side worth decoding: the monitor's.
    max_side: u32,
    /// A preview handler is starting. The call goes to another process and COM keeps
    /// dispatching messages meanwhile: input and closing wait until it returns.
    starting: bool,
    close_pending: bool,
}

impl Viewer {
    fn open(path: PathBuf, anchor: Option<HWND>) {
        unsafe {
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

            let mon = match anchor {
                Some(h) => MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST),
                None => {
                    let mut pt = POINT::default();
                    let _ = GetCursorPos(&mut pt);
                    MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST)
                }
            };
            let mut mi = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let _ = GetMonitorInfoW(mon, &mut mi);
            let (mut dpi, mut _dy) = (96, 96);
            let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dpi, &mut _dy);
            let screen = mi.rcMonitor;
            let max_side = ((screen.right - screen.left).max(screen.bottom - screen.top) as u32).max(1024);

            let me = Box::into_raw(Box::new(Viewer {
                hwnd: HWND::default(),
                dpi,
                fonts: Fonts::new(dpi),
                app_icons: [app_icon(scale(32, dpi)), app_icon(scale(16, dpi))],
                meta: Meta::read(&path),
                path: path.clone(),
                content: Content::Loading,
                generation: Arc::new(AtomicU64::new(0)),
                siblings: None,
                max_side,
                starting: false,
                close_pending: false,
            }));

            // Remembered size, kept inside the work area, centred on it.
            let work = mi.rcWork;
            let mut r = RECT {
                left: 0,
                top: 0,
                right: scale(WIDTH.load(Ordering::Relaxed), dpi),
                bottom: scale(HEIGHT.load(Ordering::Relaxed), dpi),
            };
            let _ = AdjustWindowRectExForDpi(&mut r, STYLE, false, WINDOW_EX_STYLE(0), dpi);
            let w = (r.right - r.left).min(work.right - work.left);
            let h = (r.bottom - r.top).min(work.bottom - work.top);
            let x = work.left + (work.right - work.left - w) / 2;
            let y = work.top + (work.bottom - work.top - h) / 2;
            let Ok(hwnd) = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                CLASS,
                w!("Peek"),
                STYLE,
                x,
                y,
                w,
                h,
                None,
                None,
                Some(hinst.into()),
                Some(me as *const _),
            ) else {
                drop(Box::from_raw(me));
                return;
            };
            VIEWER.store(me, Ordering::Relaxed);
            let v = &mut *me;
            v.hwnd = hwnd;
            apply_window_theme(hwnd);
            for (which, icon) in [(ICON_BIG, v.app_icons[0]), (ICON_SMALL, v.app_icons[1])] {
                SendMessageW(
                    hwnd,
                    WM_SETICON,
                    Some(WPARAM(which as usize)),
                    Some(LPARAM(icon.0 as isize)),
                );
            }
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
            v.load(path);
        }
    }

    fn s(&self, v: i32) -> i32 {
        scale(v, self.dpi)
    }

    fn client(&self) -> RECT {
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut rc);
        }
        rc
    }

    fn refresh(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn bring_to_front(&self) {
        unsafe {
            if IsIconic(self.hwnd).as_bool() {
                let _ = ShowWindow(self.hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(self.hwnd);
        }
    }

    /// Destroys the window (WM_DESTROY unloads, WM_NCDESTROY frees), or once a starting
    /// preview handler returns.
    fn close(&mut self) {
        if self.starting {
            self.close_pending = true;
        } else {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }

    fn icon_px(&self) -> i32 {
        self.s(256).min(768)
    }

    /// Switches to `path`: releases what the previous file used, then starts loading.
    fn load(&mut self, path: PathBuf) {
        self.content = Content::Loading; // unloads a preview handler, frees pictures
        let generation = self.generation.fetch_add(1, Ordering::Relaxed) + 1;
        if !self
            .siblings
            .as_ref()
            .is_some_and(|_| path.parent() == self.path.parent())
        {
            self.siblings = None;
        }
        self.meta = Meta::read(&path);
        self.path = path;
        unsafe {
            let _ = SetWindowTextW(self.hwnd, &HSTRING::from(self.meta.title()));
        }
        self.refresh();
        let job = if self.meta.is_dir {
            Some(Job::Folder {
                icon_px: self.icon_px(),
            })
        } else {
            match classify(&self.meta.name) {
                Kind::Image => Some(Job::Image {
                    max_side: self.max_side,
                }),
                Kind::Text => Some(Job::Text),
                Kind::Other => None,
            }
        };
        match job {
            Some(job) => self.spawn(job, generation),
            None => self.start_other(true),
        }
    }

    fn spawn(&self, job: Job, generation: u64) {
        load::spawn(
            job,
            self.path.clone(),
            self.hwnd,
            generation,
            self.generation.clone(),
        );
    }

    /// Preview handler if one is registered and starts; otherwise text (if `sniff` and
    /// the file looks like text) or the icon page.
    fn start_other(&mut self, sniff: bool) {
        let generation = self.generation.load(Ordering::Relaxed);
        if let Some(clsid) = handler_clsid(&self.path) {
            // Starting a handler takes a moment (another process): show the title and
            // the empty page first.
            unsafe {
                let _ = UpdateWindow(self.hwnd);
            }
            let t = theme();
            self.starting = true;
            let handler = Handler::start(&clsid, &self.path, self.hwnd, self.client(), t.bg, t.text);
            self.starting = false;
            if self.close_pending {
                drop(handler);
                self.close();
                return;
            }
            if let Some(h) = handler {
                if self.generation.load(Ordering::Relaxed) == generation {
                    self.content = Content::Handler(h);
                    unsafe {
                        // Keys stay with the viewer until the preview is clicked.
                        let _ = SetFocus(Some(self.hwnd));
                    }
                }
                return;
            }
        }
        let icon_px = self.icon_px();
        let job = if sniff {
            Job::Fallback { icon_px }
        } else {
            Job::Icon { icon_px }
        };
        self.spawn(job, generation);
    }

    fn on_loaded(&mut self, loaded: Loaded) {
        if loaded.generation != self.generation.load(Ordering::Relaxed) {
            return; // a file the user already left
        }
        match loaded.result {
            load::Result::Image(pix) => self.content = Content::Image(Picture::new(pix)),
            load::Result::ImageFailed => self.start_other(false),
            load::Result::Text(doc) => self.content = Content::Text { doc, top: 0 },
            load::Result::Icon(pix) => {
                let stats = match &self.content {
                    Content::Info { stats, .. } => *stats,
                    _ => None,
                };
                self.content = Content::Info {
                    icon: pix.map(Picture::new),
                    stats,
                };
            }
            load::Result::FolderStats {
                files,
                folders,
                bytes,
                capped,
            } => {
                if let Content::Info { stats, .. } = &mut self.content {
                    *stats = Some((files, folders, bytes, capped));
                }
            }
        }
        self.refresh();
    }

    /// Previous (`-1`) or next (`1`) file of the folder. Stops at either end.
    fn step(&mut self, delta: isize) {
        if self.siblings.is_none() {
            self.siblings = Some(siblings(&self.path));
        }
        let Some((list, Some(i))) = &self.siblings else {
            return;
        };
        let j = *i as isize + delta;
        if j < 0 || j as usize >= list.len() {
            return;
        }
        let next = list[j as usize].clone();
        if let Some((_, idx)) = &mut self.siblings {
            *idx = Some(j as usize);
        }
        self.load(next);
    }

    fn open_with_default_app(&mut self) {
        let file = wide(&self.path.to_string_lossy());
        let dir = self.path.parent().map(|d| wide(&d.to_string_lossy()));
        unsafe {
            ShellExecuteW(
                Some(self.hwnd),
                PCWSTR::null(),
                PCWSTR(file.as_ptr()),
                PCWSTR::null(),
                dir.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr())),
                SW_SHOWNORMAL,
            );
        }
        self.close();
    }

    /// Lines of text that fit, and the text area.
    fn text_layout(&self) -> (RECT, i32, usize) {
        let rc = self.client();
        let area = RECT {
            left: rc.left,
            top: rc.top + self.s(8),
            right: rc.right,
            bottom: rc.bottom - self.s(STATUS_H),
        };
        let line_h = self.s(18);
        let rows = ((area.bottom - area.top) / line_h).max(1) as usize;
        (area, line_h, rows)
    }

    fn scroll_text(&mut self, delta: isize) {
        let (_, _, rows) = self.text_layout();
        if let Content::Text { doc, top } = &mut self.content {
            let max = doc.lines.len().saturating_sub(rows) as isize;
            let next = (*top as isize + delta).clamp(0, max.max(0)) as usize;
            if next != *top {
                *top = next;
                self.refresh();
            }
        }
    }

    fn key(&mut self, vk: u16) -> bool {
        let (_, _, rows) = self.text_layout();
        match vk {
            k if k == VK_ESCAPE.0 || k == VK_SPACE.0 => self.close(),
            k if k == VK_LEFT.0 || k == VK_UP.0 => self.step(-1),
            k if k == VK_RIGHT.0 || k == VK_DOWN.0 => self.step(1),
            k if k == VK_RETURN.0 => self.open_with_default_app(),
            k if k == VK_PRIOR.0 => self.scroll_text(-(rows as isize - 1).max(1)),
            k if k == VK_NEXT.0 => self.scroll_text((rows as isize - 1).max(1)),
            k if k == VK_HOME.0 => self.scroll_text(isize::MIN / 2),
            k if k == VK_END.0 => self.scroll_text(isize::MAX / 2),
            _ => return false,
        }
        true
    }

    fn save_size(&self) {
        let mut r = RECT::default();
        unsafe {
            if IsIconic(self.hwnd).as_bool() || GetWindowRect(self.hwnd, &mut r).is_err() {
                return;
            }
        }
        let rc = self.client();
        let dips = |v: i32| (v as i64 * 96 / self.dpi.max(1) as i64) as i32;
        let (w, h) = (dips(rc.right - rc.left), dips(rc.bottom - rc.top));
        if w < MIN_WIDTH / 2 || h < MIN_HEIGHT / 2 {
            return;
        }
        if (w, h) != (WIDTH.load(Ordering::Relaxed), HEIGHT.load(Ordering::Relaxed)) {
            set_size(w, h);
            crate::set_option("peek.width", &w.to_string());
            crate::set_option("peek.height", &h.to_string());
        }
    }

    // --- Painting ---

    fn paint(&mut self) {
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(self.hwnd, &mut ps);
            let rc = self.client();
            let dc = CreateCompatibleDC(Some(hdc));
            let bmp = CreateCompatibleBitmap(hdc, rc.right.max(1), rc.bottom.max(1));
            let old = SelectObject(dc, bmp.into());
            let t = theme();
            fill(dc, rc, t.bg);
            SetBkMode(dc, TRANSPARENT);
            let m = self.s(MARGIN);
            match &mut self.content {
                Content::Loading | Content::Handler(_) => {}
                Content::Image(pic) => {
                    let (x, y, w, h) = formats::fit(pic.w, pic.h, rc.right - 2 * m, rc.bottom - 2 * m, false);
                    pic.draw(
                        dc,
                        RECT {
                            left: m + x,
                            top: m + y,
                            right: m + x + w,
                            bottom: m + y + h,
                        },
                    );
                }
                Content::Text { .. } => self.paint_text(dc, rc),
                Content::Info { .. } => self.paint_info(dc, rc),
            }
            let _ = BitBlt(hdc, 0, 0, rc.right, rc.bottom, Some(dc), 0, 0, SRCCOPY);
            SelectObject(dc, old);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(dc);
            let _ = EndPaint(self.hwnd, &ps);
        }
    }

    unsafe fn paint_text(&self, dc: HDC, rc: RECT) {
        let Content::Text { doc, top } = &self.content else {
            return;
        };
        let t = theme();
        let (area, line_h, rows) = self.text_layout();
        SelectObject(dc, self.fonts.mono.into());
        let digits = doc.lines.len().to_string();
        let mut size = Default::default();
        let _ = GetTextExtentPoint32W(dc, &utf16(&digits), &mut size);
        let gutter = size.cx + self.s(24);
        for (row, line) in doc.lines.iter().skip(*top).take(rows).enumerate() {
            let y = area.top + row as i32 * line_h;
            let n = utf16(&(top + row + 1).to_string());
            let _ = GetTextExtentPoint32W(dc, &n, &mut size);
            SetTextColor(dc, t.subtle);
            let _ = TextOutW(dc, gutter - self.s(12) - size.cx, y, &n);
            SetTextColor(dc, t.text);
            let _ = TextOutW(dc, gutter, y, &line[..line.len().min(MAX_DRAWN_LINE)]);
        }
        // Status bar: encoding, lines, truncation, position.
        let bar = RECT {
            left: rc.left,
            top: rc.bottom - self.s(STATUS_H),
            right: rc.right,
            bottom: rc.bottom,
        };
        fill(dc, bar, t.card);
        fill(
            dc,
            RECT {
                bottom: bar.top + 1,
                ..bar
            },
            t.line,
        );
        let mut status = format!("{}  ·  {} lines", doc.encoding.label(), doc.lines.len());
        if doc.truncated {
            status.push_str(&format!(
                "  ·  first {} only",
                format_size(formats::TEXT_LIMIT as u64)
            ));
        }
        let inner = RECT {
            left: bar.left + self.s(12),
            right: bar.right - self.s(12),
            ..bar
        };
        draw_text(
            dc,
            self.fonts.small,
            t.subtle,
            &status,
            inner,
            DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
        );
        if doc.lines.len() > rows {
            let pos = format!("{}–{}", top + 1, (top + rows).min(doc.lines.len()));
            draw_text(
                dc,
                self.fonts.small,
                t.subtle,
                &pos,
                inner,
                windows::Win32::Graphics::Gdi::DT_RIGHT | DT_VCENTER,
            );
        }
    }

    unsafe fn paint_info(&mut self, dc: HDC, rc: RECT) {
        let t = theme();
        let (title_h, line_h) = (self.s(30), self.s(22));
        let detail_lines = 3;
        let text_h = title_h + detail_lines * line_h;
        let m = self.s(MARGIN);
        let icon_box = self.icon_px().min(rc.bottom - 2 * m - text_h - self.s(16)).max(0);
        let block_h = icon_box + self.s(16) + text_h;
        let mut y = ((rc.bottom - block_h) / 2).max(m);
        let meta = &self.meta;
        let mut lines: Vec<String> = Vec::new();
        if !meta.type_name.is_empty() {
            lines.push(meta.type_name.clone());
        }
        let Content::Info { icon, stats } = &mut self.content else {
            return;
        };
        if meta.is_dir {
            lines.push(match stats {
                None => "Counting…".into(),
                Some((files, folders, bytes, capped)) => {
                    let plus = if *capped { "+" } else { "" };
                    let item = |n: u64, one: &str, many: &str| {
                        format!("{n}{plus} {}", if n == 1 { one } else { many })
                    };
                    format!(
                        "{}, {}  ·  {}{}",
                        item(*files, "file", "files"),
                        item(*folders, "folder", "folders"),
                        format_size(*bytes),
                        plus
                    )
                }
            });
        } else {
            lines.push(format!(
                "{} ({} bytes)",
                format_size(meta.bytes),
                group_digits(meta.bytes)
            ));
        }
        if !meta.modified.is_empty() {
            lines.push(format!("Modified {}", meta.modified));
        }
        if let Some(pic) = icon {
            let (x, iy, w, h) = formats::fit(pic.w, pic.h, rc.right - 2 * m, icon_box, false);
            pic.draw(
                dc,
                RECT {
                    left: m + x,
                    top: y + iy,
                    right: m + x + w,
                    bottom: y + iy + h,
                },
            );
        }
        y += icon_box + self.s(16);
        let row = |top: i32, h: i32| RECT {
            left: m,
            top,
            right: rc.right - m,
            bottom: top + h,
        };
        draw_text(
            dc,
            self.fonts.title,
            t.text,
            &meta.name,
            row(y, title_h),
            DT_CENTER | DT_VCENTER | DT_END_ELLIPSIS,
        );
        y += title_h;
        for l in lines {
            draw_text(
                dc,
                self.fonts.body,
                t.subtle,
                &l,
                row(y, line_h),
                DT_CENTER | DT_VCENTER | DT_END_ELLIPSIS,
            );
            y += line_h;
        }
    }

    fn handle(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        if self.starting {
            match msg {
                WM_KEYDOWN | WM_APP_FRAME_KEY | WM_MOUSEWHEEL => return Some(LRESULT(0)),
                WM_CLOSE => {
                    self.close_pending = true;
                    return Some(LRESULT(0));
                }
                // Only results of earlier files can arrive now: drop them.
                WM_APP_LOADED => {
                    drop(unsafe { Box::from_raw(lp.0 as *mut Loaded) });
                    return Some(LRESULT(0));
                }
                _ => {}
            }
        }
        match msg {
            WM_PAINT => self.paint(),
            WM_ERASEBKGND => return Some(LRESULT(1)),
            WM_APP_LOADED => {
                let loaded = unsafe { Box::from_raw(lp.0 as *mut Loaded) };
                self.on_loaded(*loaded);
            }
            WM_KEYDOWN => {
                if !self.key(wp.0 as u16) {
                    return None;
                }
            }
            WM_APP_FRAME_KEY => {
                self.key(wp.0 as u16);
            }
            WM_MOUSEWHEEL => {
                let delta = (wp.0 >> 16) as u16 as i16 as isize;
                self.scroll_text(-delta * 3 / 120);
            }
            WM_SIZE => {
                if let Content::Handler(h) = &self.content {
                    h.set_rect(self.client());
                }
                self.refresh();
            }
            WM_EXITSIZEMOVE => self.save_size(),
            WM_GETMINMAXINFO => {
                let mmi = unsafe { &mut *(lp.0 as *mut MINMAXINFO) };
                let dpi = if self.hwnd.is_invalid() {
                    self.dpi
                } else {
                    unsafe { GetDpiForWindow(self.hwnd) }.max(96)
                };
                mmi.ptMinTrackSize.x = scale(MIN_WIDTH, dpi);
                mmi.ptMinTrackSize.y = scale(MIN_HEIGHT, dpi);
            }
            WM_DPICHANGED => {
                self.dpi = ((wp.0 >> 16) & 0xFFFF) as u32;
                self.fonts = Fonts::new(self.dpi);
                let r = unsafe { &*(lp.0 as *const RECT) };
                unsafe {
                    let _ = SetWindowPos(
                        self.hwnd,
                        None,
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
                self.refresh();
            }
            WM_CLOSE => self.close(),
            WM_DESTROY => {
                self.save_size();
                // Stop pending workers and unload the handler while its window still exists.
                self.generation.fetch_add(1, Ordering::Relaxed);
                self.content = Content::Loading;
                return None;
            }
            _ => return None,
        }
        Some(LRESULT(0))
    }
}

/// `1234567` -> `"1,234,567"`.
fn group_digits(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

impl Drop for Viewer {
    fn drop(&mut self) {
        for icon in self.app_icons {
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
    let me = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Viewer;
    if msg == WM_NCDESTROY {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        if !me.is_null() {
            VIEWER.store(std::ptr::null_mut(), Ordering::Relaxed);
            drop(Box::from_raw(me));
        }
    } else if let Some(v) = me.as_mut() {
        v.hwnd = hwnd;
        if let Some(r) = v.handle(msg, wp, lp) {
            return r;
        }
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_digits() {
        assert_eq!(group_digits(0), "0");
        assert_eq!(group_digits(999), "999");
        assert_eq!(group_digits(1000), "1,000");
        assert_eq!(group_digits(1234567), "1,234,567");
    }

    #[test]
    fn walks_a_folder_in_order() {
        let dir = std::env::temp_dir().join(format!("rusttoys-peek-sib-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        for n in ["b10.txt", "b9.txt", "A.txt"] {
            std::fs::write(dir.join(n), "x").unwrap();
        }
        let (list, i) = siblings(&dir.join("b9.txt"));
        let names: Vec<String> = list
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["sub", "A.txt", "b9.txt", "b10.txt"]);
        assert_eq!(i, Some(2));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
