//! The launcher: a borderless search box summoned by a global hotkey.
//!
//! Rendering is plain GDI into an off-screen bitmap, repainted only on input: no timers,
//! no animation loop, so a hidden launcher costs nothing but its memory.

mod calc;
mod files;
mod index;
pub(crate) mod matcher;
mod units;
mod web;
pub(crate) mod windows;

use std::collections::HashMap;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use ::windows::core::{w, Interface, PCWSTR};
use ::windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use ::windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DWM_WINDOW_CORNER_PREFERENCE,
};
use ::windows::Win32::Graphics::Gdi::{
    AlphaBlend, BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW,
    CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW, EndPaint, FillRect, GetMonitorInfoW, GetObjectW,
    GetTextExtentPoint32W, InvalidateRect, MonitorFromPoint, RoundRect, SelectObject, SetBkMode,
    SetTextColor, AC_SRC_ALPHA, AC_SRC_OVER, BITMAP, BLENDFUNCTION, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS,
    DEFAULT_CHARSET, DRAW_TEXT_FORMAT, DT_BOTTOM, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_RIGHT,
    DT_SINGLELINE, DT_TOP, DT_VCENTER, FW_NORMAL, FW_SEMIBOLD, HBITMAP, HDC, HFONT, MONITORINFO,
    MONITOR_DEFAULTTONEAREST, OUT_DEFAULT_PRECIS, PAINTSTRUCT, SRCCOPY, TRANSPARENT,
};
use ::windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_NORMAL, FILE_FLAGS_AND_ATTRIBUTES};
use ::windows::Win32::System::LibraryLoader::GetModuleHandleW;
use ::windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use ::windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, SetFocus, VIRTUAL_KEY, VK_CONTROL, VK_DOWN, VK_ESCAPE, VK_NEXT, VK_PRIOR, VK_RETURN,
    VK_SHIFT, VK_UP,
};
use ::windows::Win32::UI::Shell::{
    ILCreateFromPathW, ILFree, IShellItem, IShellItemImageFactory, SHCreateItemFromParsingName,
    SHGetFileInfoW, SHOpenFolderAndSelectItems, ShellExecuteW, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON,
    SHGFI_USEFILEATTRIBUTES, SIIGBF_ICONONLY,
};
use ::windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow, DrawIconEx, GetClientRect, GetCursorPos,
    GetForegroundWindow, GetWindowLongPtrW, IsWindowVisible, KillTimer, LoadCursorW, PostMessageW,
    RegisterClassExW, SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    CREATESTRUCTW, CS_DROPSHADOW, DI_NORMAL, GWLP_USERDATA, HICON, HWND_TOPMOST, IDC_ARROW, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOZORDER, SWP_SHOWWINDOW, SW_HIDE, SW_SHOWNORMAL, WM_ACTIVATE, WM_APP, WM_CHAR, WM_CLOSE,
    WM_DPICHANGED, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCCREATE,
    WM_PAINT, WM_TIMER, WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::util::{clipboard_text, scale, set_clipboard_text, utf16, wide};
use index::{AppEntry, Usage};
use windows::OpenWindow;

const CLASS: PCWSTR = w!("RustToysLauncher");
const WM_APP_INDEXED: u32 = WM_APP + 10;
const WM_APP_FILES: u32 = WM_APP + 11;
/// One-shot timer: a file search starts once typing pauses for `FILE_DEBOUNCE_MS`.
const TIMER_FILES: usize = 1;
const FILE_DEBOUNCE_MS: u32 = 150;
/// Indexing Options in Control Panel.
const INDEXING_OPTIONS: &str = "shell:::{87D66A43-7B11-4A28-9811-C86EE395ACF7}";
/// The catalogue is rebuilt in the background when the launcher opens after this long.
const REINDEX_AFTER: Duration = Duration::from_secs(600);
const MAX_RESULTS: usize = 50;

// Layout, in 96-DPI pixels.
const WIDTH: i32 = 680;
const INPUT_H: i32 = 60;
const ROW_H: i32 = 52;
const PAD: i32 = 8;
const ICON: i32 = 32;

// Segoe Fluent Icons glyphs.
const GLYPH_SEARCH: char = '\u{E721}';
const GLYPH_CALC: char = '\u{E8EF}';
const GLYPH_SHELL: char = '\u{E756}';
const GLYPH_APP: char = '\u{ECAA}';
const GLYPH_WINDOW: char = '\u{E8A7}';
const GLYPH_WEB: char = '\u{E774}'; // Globe
const GLYPH_FILE: char = '\u{E8A5}'; // Document
const GLYPH_INFO: char = '\u{E946}';

#[derive(Clone)]
enum Action {
    /// An indexed file or folder: `Enter` opens it, `Ctrl+Enter` shows it in its folder.
    File(String),
    /// Anything the shell can open (a Control Panel page, a program name).
    Open(String),
    /// An informational row.
    Nothing,
    /// Index into `Launcher::apps`.
    App(usize),
    /// Index into `Launcher::windows`.
    Window(usize),
    Copy(String),
    Shell(String),
    /// A web address, opened in the default browser.
    Url(String),
}

struct Item {
    title: String,
    subtitle: String,
    action: Action,
    glyph: char,
}

struct Fonts {
    query: HFONT,
    title: HFONT,
    subtitle: HFONT,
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
            query: f(21, FW_NORMAL.0, w!("Segoe UI")),
            title: f(15, FW_SEMIBOLD.0, w!("Segoe UI")),
            subtitle: f(12, FW_NORMAL.0, w!("Segoe UI")),
            glyph: f(20, FW_NORMAL.0, w!("Segoe Fluent Icons")),
        }
    }

    fn delete(&self) {
        unsafe {
            for f in [self.query, self.title, self.subtitle, self.glyph] {
                let _ = DeleteObject(f.into());
            }
        }
    }
}

pub struct Launcher {
    hwnd: HWND,
    max_rows: usize,
    /// `launcher.search_url`, with `{query}` where the search goes.
    search_url: String,
    apps: Vec<AppEntry>,
    /// Open windows, snapshotted each time the launcher is shown.
    windows: Vec<OpenWindow>,
    indexed_at: Option<Instant>,
    indexing: bool,
    usage: Usage,
    query: String,
    pending_surrogate: Option<u16>,
    items: Vec<Item>,
    selected: usize,
    scroll: usize,
    /// Cursor position (screen coordinates) at the last accepted mouse move.
    last_mouse: POINT,
    dpi: u32,
    fonts: Fonts,
    /// Icons by app id; `None` remembers a failed lookup.
    icons: HashMap<String, Option<HBITMAP>>,
    /// File icons by extension (or by path for `.exe`, `.lnk`, folders…).
    file_icons: HashMap<String, Option<HICON>>,
    /// The file search worker, started by the first `/` query.
    file_worker: Option<Sender<(u64, String)>>,
    /// Bumped for every new file query; replies for older ones are dropped.
    file_generation: u64,
    /// The file query waiting for the debounce timer or for its reply.
    file_pending: String,
    /// The last reply: its query and what the index answered.
    file_results: Option<(String, files::Outcome)>,
}

impl Launcher {
    pub fn new(max_rows: usize, search_url: String) -> Box<Self> {
        unsafe {
            let hinst = GetModuleHandleW(None).expect("module handle");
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

            let mut me = Box::new(Self {
                hwnd: HWND::default(),
                max_rows,
                search_url,
                apps: Vec::new(),
                windows: Vec::new(),
                indexed_at: None,
                indexing: false,
                usage: Usage::load(),
                query: String::new(),
                pending_surrogate: None,
                items: Vec::new(),
                selected: 0,
                scroll: 0,
                last_mouse: POINT::default(),
                dpi: 96,
                fonts: Fonts::new(96),
                icons: HashMap::new(),
                file_icons: HashMap::new(),
                file_worker: None,
                file_generation: 0,
                file_pending: String::new(),
                file_results: None,
            });
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                CLASS,
                w!("RustToys Launcher"),
                WS_POPUP,
                0,
                0,
                WIDTH,
                INPUT_H,
                None,
                None,
                Some(hinst.into()),
                Some(&mut *me as *mut Self as *const _),
            )
            .expect("launcher window");
            me.hwnd = hwnd;

            // Windows 11 look: rounded corners and a dark frame. Ignored on Windows 10.
            let corners = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &corners as *const _ as *const _,
                size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
            );
            crate::ui::apply_window_theme(hwnd);

            me.start_indexing();
            me
        }
    }

    pub fn toggle(&mut self) {
        let shown = unsafe { IsWindowVisible(self.hwnd).as_bool() && GetForegroundWindow() == self.hwnd };
        if shown {
            self.hide();
        } else {
            self.show();
        }
    }

    pub fn show(&mut self) {
        if !self.indexing && self.indexed_at.is_none_or(|t| t.elapsed() > REINDEX_AFTER) {
            self.start_indexing();
        }
        unsafe {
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

            self.windows = windows::enumerate();
            self.query.clear();
            self.pending_surrogate = None;
            self.refresh(false);

            let work = mi.rcWork;
            let w = scale(WIDTH, self.dpi);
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
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    pub fn hide(&self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    fn start_indexing(&mut self) {
        self.indexing = true;
        // HWND is not Send; pass it as an integer to the worker.
        let hwnd = self.hwnd.0 as isize;
        std::thread::spawn(move || {
            let apps = Box::new(index::enumerate());
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(hwnd as *mut _)),
                    WM_APP_INDEXED,
                    WPARAM(0),
                    LPARAM(Box::into_raw(apps) as isize),
                );
            }
        });
    }

    fn on_indexed(&mut self, apps: Vec<AppEntry>) {
        self.apps = apps;
        self.indexed_at = Some(Instant::now());
        self.indexing = false;
        if unsafe { IsWindowVisible(self.hwnd).as_bool() } {
            self.refresh(true);
        }
    }

    fn set_dpi(&mut self, dpi: u32) {
        if dpi == self.dpi {
            return;
        }
        self.dpi = dpi;
        self.fonts.delete();
        self.fonts = Fonts::new(dpi);
        for bmp in self.icons.drain().filter_map(|(_, b)| b) {
            unsafe {
                let _ = DeleteObject(bmp.into());
            }
        }
    }

    fn s(&self, v: i32) -> i32 {
        scale(v, self.dpi)
    }

    fn visible_rows(&self) -> usize {
        self.items.len().min(self.max_rows)
    }

    fn height(&self) -> i32 {
        let rows = self.visible_rows() as i32;
        let list = if rows > 0 { rows * ROW_H + 2 * PAD } else { 0 };
        self.s(INPUT_H + list)
    }

    /// Recomputes the result list for the current query and resizes the window.
    fn refresh(&mut self, resize: bool) {
        if files::parse(&self.query).is_none() && !self.file_pending.is_empty() {
            self.cancel_file_search(); // left file search before its reply came
        }
        self.items.clear();
        let q = self.query.trim();
        if let Some(fq) = files::parse(q) {
            let fq = fq.to_string();
            self.file_rows(&fq);
        } else if let Some(cmd) = q.strip_prefix('>') {
            let cmd = cmd.trim();
            if !cmd.is_empty() {
                self.items.push(Item {
                    title: cmd.to_string(),
                    subtitle: "Run in Command Prompt · Ctrl+Shift+Enter as administrator".into(),
                    action: Action::Shell(cmd.to_string()),
                    glyph: GLYPH_SHELL,
                });
            }
        } else if let Some(search) = q.strip_prefix('?') {
            let search = search.trim();
            if !search.is_empty() {
                self.items.push(Item {
                    title: format!("Search the web for \u{201C}{search}\u{201D}"),
                    subtitle: format!("Web search · {}", web::host(&self.search_url)),
                    action: Action::Url(web::search_url(&self.search_url, search)),
                    glyph: GLYPH_WEB,
                });
            }
        } else if let Some(rest) = q.strip_prefix('<') {
            // Window switcher: every open window, front to back, filtered by the query.
            let nq = matcher::normalize(rest.trim());
            for i in 0..self.windows.len() {
                if nq.is_empty() || self.windows[i].score(&nq) > 0 {
                    let item = self.window_item(i);
                    self.items.push(item);
                }
            }
        } else if q.is_empty() {
            // Most used apps, so the empty launcher is already useful.
            let mut ranked: Vec<(u32, usize)> = self
                .apps
                .iter()
                .enumerate()
                .map(|(i, a)| (self.usage.get(&a.id), i))
                .filter(|(n, _)| *n > 0)
                .collect();
            ranked.sort_by_key(|r| std::cmp::Reverse(r.0));
            ranked.truncate(self.max_rows);
            for (_, i) in ranked {
                let item = self.app_item(i);
                self.items.push(item);
            }
        } else {
            if let Some(v) = calc::eval(q) {
                let result = calc::format(v, q.contains(','));
                self.items.push(Item {
                    title: format!("= {result}"),
                    subtitle: "Calculator · Enter copies the result".into(),
                    action: Action::Copy(result),
                    glyph: GLYPH_CALC,
                });
            } else if let Some((v, unit)) = units::convert(q) {
                let result = calc::format(v, q.contains(','));
                self.items.push(Item {
                    title: format!("= {result} {unit}"),
                    subtitle: "Unit conversion · Enter copies the result".into(),
                    action: Action::Copy(result),
                    glyph: GLYPH_CALC,
                });
            }
            let nq = matcher::normalize(q);
            let apps = self.apps.iter().enumerate().filter_map(|(i, a)| {
                let s = matcher::score(&nq, &a.norm, &a.initials);
                (s > 0).then(|| (s + self.usage.get(&a.id).min(30) * 8, Action::App(i)))
            });
            // Open windows rank a little below apps that match as well.
            let windows = self.windows.iter().enumerate().filter_map(|(i, w)| {
                let s = w.score(&nq);
                (s > 0).then(|| (s.saturating_sub(30), Action::Window(i)))
            });
            let mut scored: Vec<(u32, Action)> = apps.chain(windows).collect();
            // Stable sort: equal scores keep apps first, in catalogue order.
            scored.sort_by_key(|(s, _)| std::cmp::Reverse(*s));
            scored.truncate(MAX_RESULTS);
            for (_, action) in scored {
                let item = match action {
                    Action::App(i) => self.app_item(i),
                    Action::Window(i) => self.window_item(i),
                    _ => continue,
                };
                self.items.push(item);
            }
        }
        self.selected = 0;
        self.scroll = 0;
        unsafe {
            if resize {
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
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    /// Rows for a `/` file search: the answer for `fq` if there is one, otherwise the
    /// previous answer (or a "searching" row) while the new search is scheduled.
    fn file_rows(&mut self, fq: &str) {
        if fq.is_empty() {
            self.cancel_file_search();
            self.items.push(Item {
                title: "Search files and folders by name".into(),
                subtitle:
                    "Windows Search index · Enter opens · Ctrl+Enter shows in folder · Ctrl+C copies the path"
                        .into(),
                action: Action::Nothing,
                glyph: GLYPH_FILE,
            });
            return;
        }
        let results = self.file_results.take();
        match &results {
            Some((q, outcome)) if q == fq => {
                self.cancel_file_search();
                match outcome {
                    files::Outcome::Hits(hits) if hits.is_empty() => self.items.push(Item {
                        title: format!("No indexed files match \u{201C}{fq}\u{201D}"),
                        subtitle: "Only indexed locations are searched · Enter opens Indexing Options".into(),
                        action: Action::Open(INDEXING_OPTIONS.into()),
                        glyph: GLYPH_INFO,
                    }),
                    files::Outcome::Hits(hits) => self.items.extend(hits.iter().map(file_item)),
                    files::Outcome::Unavailable => self.items.push(Item {
                        title: "Windows Search is not available".into(),
                        subtitle: "The Windows Search service (WSearch) is stopped or disabled · Enter opens Services"
                            .into(),
                        action: Action::Open("services.msc".into()),
                        glyph: GLYPH_INFO,
                    }),
                }
            }
            previous => {
                if self.file_pending != fq {
                    self.file_pending = fq.to_string();
                    self.file_generation += 1;
                    unsafe {
                        SetTimer(Some(self.hwnd), TIMER_FILES, FILE_DEBOUNCE_MS, None);
                    }
                }
                // The last answer stays up while typing, so the list does not flicker.
                match previous {
                    Some((_, files::Outcome::Hits(hits))) if !hits.is_empty() => {
                        self.items.extend(hits.iter().map(file_item))
                    }
                    _ => self.items.push(Item {
                        title: format!("Searching files for \u{201C}{fq}\u{201D}\u{2026}"),
                        subtitle: "Windows Search index".into(),
                        action: Action::Nothing,
                        glyph: GLYPH_FILE,
                    }),
                }
            }
        }
        self.file_results = results;
    }

    /// Forgets the file query in flight: its timer stops and its reply will be ignored.
    fn cancel_file_search(&mut self) {
        self.file_generation += 1;
        self.file_pending.clear();
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_FILES);
        }
    }

    /// The debounce timer fired: hand the pending query to the worker.
    fn start_file_search(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_FILES);
        }
        if self.file_pending.is_empty() {
            return;
        }
        let hwnd = self.hwnd;
        let worker = self
            .file_worker
            .get_or_insert_with(|| files::start_worker(hwnd, WM_APP_FILES));
        if worker
            .send((self.file_generation, self.file_pending.clone()))
            .is_err()
        {
            // The worker is gone; start a new one for this query.
            let worker = files::start_worker(hwnd, WM_APP_FILES);
            let _ = worker.send((self.file_generation, self.file_pending.clone()));
            self.file_worker = Some(worker);
        }
    }

    fn on_files(&mut self, reply: files::Reply) {
        if reply.generation != self.file_generation {
            return; // stale: the query changed since
        }
        self.file_pending.clear();
        self.file_results = Some((reply.query, reply.outcome));
        if unsafe { IsWindowVisible(self.hwnd).as_bool() } {
            self.refresh(true);
        }
    }

    fn file_icon_for(&mut self, path: &str) -> Option<HICON> {
        let (key, by_type) = file_icon_key(path);
        if let Some(i) = self.file_icons.get(&key) {
            return *i;
        }
        let icon = unsafe { file_icon(path, by_type) };
        self.file_icons.insert(key, icon);
        icon
    }

    fn selected_file(&self) -> Option<String> {
        match self.items.get(self.selected).map(|i| &i.action) {
            Some(Action::File(path)) => Some(path.clone()),
            _ => None,
        }
    }

    fn app_item(&self, i: usize) -> Item {
        Item {
            title: self.apps[i].name.clone(),
            subtitle: "App".into(),
            action: Action::App(i),
            glyph: GLYPH_APP,
        }
    }

    fn window_item(&self, i: usize) -> Item {
        let w = &self.windows[i];
        Item {
            title: w.title.clone(),
            subtitle: if w.process.is_empty() {
                "Open window".into()
            } else {
                format!("Open window · {}", w.process)
            },
            action: Action::Window(i),
            glyph: GLYPH_WINDOW,
        }
    }

    fn move_selection(&mut self, delta: isize) {
        if self.items.is_empty() {
            return;
        }
        let last = self.items.len() as isize - 1;
        self.selected = (self.selected as isize + delta).clamp(0, last) as usize;
        let rows = self.visible_rows();
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + rows {
            self.scroll = self.selected + 1 - rows;
        }
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn row_at(&self, y: i32) -> Option<usize> {
        let top = self.s(INPUT_H + PAD);
        if y < top {
            return None;
        }
        let row = ((y - top) / self.s(ROW_H)) as usize;
        let idx = self.scroll + row;
        (row < self.visible_rows() && idx < self.items.len()).then_some(idx)
    }

    fn activate(&mut self, idx: usize, elevated: bool) {
        let Some(action) = self.items.get(idx).map(|i| i.action.clone()) else {
            return;
        };
        if matches!(action, Action::Nothing) {
            return;
        }
        let verb = if elevated { w!("runas") } else { w!("open") };
        self.hide();
        unsafe {
            match action {
                Action::App(i) => {
                    let id = self.apps[i].id.clone();
                    let target = wide(&format!("shell:AppsFolder\\{id}"));
                    ShellExecuteW(None, verb, PCWSTR(target.as_ptr()), None, None, SW_SHOWNORMAL);
                    self.usage.bump(&id);
                }
                Action::Window(i) => self.windows[i].focus(),
                Action::Copy(text) => {
                    set_clipboard_text(self.hwnd, &text);
                }
                Action::Shell(cmd) => {
                    let args = wide(&format!("/k {cmd}"));
                    ShellExecuteW(
                        None,
                        verb,
                        w!("cmd.exe"),
                        PCWSTR(args.as_ptr()),
                        None,
                        SW_SHOWNORMAL,
                    );
                }
                Action::Url(url) => {
                    let url = wide(&url);
                    ShellExecuteW(None, w!("open"), PCWSTR(url.as_ptr()), None, None, SW_SHOWNORMAL);
                }
                Action::File(path) => {
                    let path = wide(&path);
                    ShellExecuteW(None, verb, PCWSTR(path.as_ptr()), None, None, SW_SHOWNORMAL);
                }
                Action::Open(target) => {
                    let target = wide(&target);
                    ShellExecuteW(
                        None,
                        w!("open"),
                        PCWSTR(target.as_ptr()),
                        None,
                        None,
                        SW_SHOWNORMAL,
                    );
                }
                Action::Nothing => {}
            }
        }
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
                    .find(|(_, c)| c.is_whitespace() || *c == '\\' || *c == '/')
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
        self.refresh(true);
    }

    fn key_down(&mut self, vk: VIRTUAL_KEY) {
        let down = |k: VIRTUAL_KEY| unsafe { GetKeyState(k.0 as i32) < 0 };
        let (ctrl, shift) = (down(VK_CONTROL), down(VK_SHIFT));
        let page = self.visible_rows().max(1) as isize;
        match vk {
            VK_ESCAPE if self.query.is_empty() => self.hide(),
            VK_ESCAPE => {
                self.query.clear();
                self.refresh(true);
            }
            VK_DOWN => self.move_selection(1),
            VK_UP => self.move_selection(-1),
            VK_NEXT => self.move_selection(page),
            VK_PRIOR => self.move_selection(-page),
            VK_RETURN if ctrl && !shift && self.selected_file().is_some() => {
                // Ctrl+Enter on a file: open its folder with the file selected.
                if let Some(path) = self.selected_file() {
                    self.hide();
                    unsafe { reveal(&path) };
                }
            }
            VK_RETURN => self.activate(self.selected, ctrl && shift),
            VIRTUAL_KEY(0x43) if ctrl => {
                // Ctrl+C on a file copies its path.
                if let Some(path) = self.selected_file() {
                    set_clipboard_text(self.hwnd, &path);
                    self.hide();
                }
            }
            VIRTUAL_KEY(0x56) if ctrl => {
                // Ctrl+V: paste the first line of the clipboard.
                if let Some(text) = clipboard_text(self.hwnd) {
                    self.query.push_str(text.lines().next().unwrap_or(""));
                    self.refresh(true);
                }
            }
            _ => {}
        }
    }

    fn icon_for(&mut self, id: &str) -> Option<HBITMAP> {
        if let Some(b) = self.icons.get(id) {
            return *b;
        }
        let bmp = unsafe { load_icon(id, self.s(ICON)) };
        self.icons.insert(id.to_string(), bmp);
        bmp
    }

    fn paint(&mut self) {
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
            let t = crate::ui::theme();
            fill(dc, rc, t.bg);
            SetBkMode(dc, TRANSPARENT);

            // Search box.
            let input_h = self.s(INPUT_H);
            draw_text(
                dc,
                self.fonts.glyph,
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
            let text_left = self.s(58);
            let text_right = w - self.s(20);
            let caret_x = if self.query.is_empty() {
                draw_text(
                    dc,
                    self.fonts.query,
                    t.subtle,
                    "Search apps and windows, / files, calculate 2+2, run > command",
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
                let width = text_width(dc, self.fonts.query, &self.query);
                // Keep the end of a long query (where the caret is) in view.
                let align = if width > text_right - text_left {
                    DT_RIGHT
                } else {
                    DT_LEFT
                };
                draw_text(
                    dc,
                    self.fonts.query,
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

            // Results.
            if !self.items.is_empty() {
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
            let row_h = self.s(ROW_H);
            let list_top = input_h + self.s(PAD);
            let end = (self.scroll + self.visible_rows()).min(self.items.len());
            for (slot, idx) in (self.scroll..end).enumerate() {
                let top = list_top + slot as i32 * row_h;
                let row = RECT {
                    left: self.s(PAD),
                    top,
                    right: w - self.s(PAD),
                    bottom: top + row_h,
                };
                if idx == self.selected {
                    round_rect(dc, row, self.s(6), t.selected);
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
                    );
                }
                let icon_x = row.left + self.s(14);
                let icon_y = top + (row_h - self.s(ICON)) / 2;
                let file_icon = match &self.items[idx].action {
                    Action::File(path) => {
                        let path = path.clone();
                        self.file_icon_for(&path)
                    }
                    _ => None,
                };
                if let Some(icon) = file_icon {
                    let size = self.s(ICON);
                    let _ = DrawIconEx(dc, icon_x, icon_y, icon, size, size, 0, None, DI_NORMAL);
                }
                let app_id = match self.items[idx].action {
                    Action::App(i) => Some(format!("shell:AppsFolder\\{}", self.apps[i].id)),
                    Action::Window(i) if !self.windows[i].image.is_empty() => {
                        Some(self.windows[i].image.clone())
                    }
                    _ => None,
                };
                match app_id.and_then(|id| self.icon_for(&id)) {
                    _ if file_icon.is_some() => {}
                    Some(icon) => draw_bitmap(dc, icon, icon_x, icon_y, self.s(ICON)),
                    None => draw_text(
                        dc,
                        self.fonts.glyph,
                        t.text,
                        &self.items[idx].glyph.to_string(),
                        RECT {
                            left: icon_x,
                            top: icon_y,
                            right: icon_x + self.s(ICON),
                            bottom: icon_y + self.s(ICON),
                        },
                        DT_CENTER | DT_VCENTER,
                    ),
                }
                let item = &self.items[idx];
                let tl = icon_x + self.s(ICON) + self.s(14);
                let split = top + row_h * 11 / 20;
                draw_text(
                    dc,
                    self.fonts.title,
                    t.text,
                    &item.title,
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
                    self.fonts.subtitle,
                    t.subtle,
                    &item.subtitle,
                    RECT {
                        left: tl,
                        top: split + self.s(1),
                        right: row.right - self.s(12),
                        bottom: top + row_h,
                    },
                    DT_LEFT | DT_TOP | DT_END_ELLIPSIS,
                );
            }

            // Scroll indicator when not every result fits.
            let rows = self.visible_rows();
            if self.items.len() > rows && rows > 0 {
                let track = rows as i32 * row_h;
                let thumb = (track * rows as i32 / self.items.len() as i32).max(self.s(16));
                let max_scroll = (self.items.len() - rows) as i32;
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
                );
            }

            let _ = BitBlt(hdc, 0, 0, w, h, Some(dc), 0, 0, SRCCOPY);
            SelectObject(dc, old);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(dc);
            let _ = EndPaint(self.hwnd, &ps);
        }
    }

    fn handle(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_PAINT => self.paint(),
            WM_ERASEBKGND => return Some(LRESULT(1)),
            WM_ACTIVATE if wp.0 & 0xFFFF == 0 => self.hide(), // WA_INACTIVE: clicked elsewhere
            WM_CLOSE => self.hide(),
            WM_KEYDOWN => self.key_down(VIRTUAL_KEY(wp.0 as u16)),
            WM_CHAR => self.type_char(wp.0 as u16),
            WM_MOUSEMOVE => {
                // Windows also sends WM_MOUSEMOVE when the window appears or resizes under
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
                        unsafe {
                            let _ = InvalidateRect(Some(self.hwnd), None, false);
                        }
                    }
                }
            }
            WM_LBUTTONUP => {
                if let Some(i) = self.row_at((lp.0 >> 16 & 0xFFFF) as i16 as i32) {
                    self.activate(i, false);
                }
            }
            WM_MOUSEWHEEL => {
                let delta = (wp.0 >> 16 & 0xFFFF) as i16 as isize;
                self.move_selection(-delta / 120 * 3);
            }
            WM_DPICHANGED => {
                self.set_dpi((wp.0 & 0xFFFF) as u32);
                self.refresh(true);
            }
            WM_APP_INDEXED => self.on_indexed(*unsafe { Box::from_raw(lp.0 as *mut Vec<AppEntry>) }),
            WM_APP_FILES => self.on_files(*unsafe { Box::from_raw(lp.0 as *mut files::Reply) }),
            WM_TIMER if wp.0 == TIMER_FILES => self.start_file_search(),
            _ => return None,
        }
        Some(LRESULT(0))
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lp.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
    }
    let me = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Launcher;
    if !me.is_null() {
        (*me).hwnd = hwnd;
        if let Some(r) = (*me).handle(msg, wp, lp) {
            return r;
        }
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

/// A result row for an indexed file: its name, then folder, date and size.
fn file_item(hit: &files::FileHit) -> Item {
    let mut subtitle = files::shorten(files::parent(&hit.path), files::FOLDER_CHARS);
    let modified = files::format_modified(hit.modified);
    if !modified.is_empty() {
        subtitle.push_str(" \u{B7} ");
        subtitle.push_str(&modified);
    }
    if let Some(size) = hit.size {
        subtitle.push_str(" \u{B7} ");
        subtitle.push_str(&files::format_size(size));
    }
    Item {
        title: hit.name.clone(),
        subtitle,
        action: Action::File(hit.path.clone()),
        glyph: GLYPH_FILE,
    }
}

/// Cache key for a file's icon and whether the type alone decides it. Programs,
/// shortcuts, icons and extensionless items (folders) have icons of their own; every
/// other file looks like the rest of its type, looked up without touching the disk.
fn file_icon_key(path: &str) -> (String, bool) {
    let name = path.rsplit('\\').next().unwrap_or(path);
    let ext = match name.rfind('.') {
        Some(i) if i > 0 => name[i + 1..].to_ascii_lowercase(),
        _ => String::new(),
    };
    match ext.as_str() {
        "" | "exe" | "lnk" | "ico" | "url" | "msc" | "cpl" | "scr" | "appref-ms" => {
            (path.to_lowercase(), false)
        }
        _ => (format!(".{ext}"), true),
    }
}

unsafe fn file_icon(path: &str, by_type: bool) -> Option<HICON> {
    let w = wide(path);
    let mut info = SHFILEINFOW::default();
    let (attributes, mut flags) = (FILE_FLAGS_AND_ATTRIBUTES::default(), SHGFI_ICON | SHGFI_LARGEICON);
    let attributes = if by_type {
        flags |= SHGFI_USEFILEATTRIBUTES;
        FILE_ATTRIBUTE_NORMAL
    } else {
        attributes
    };
    let ok = SHGetFileInfoW(
        PCWSTR(w.as_ptr()),
        attributes,
        Some(&mut info),
        size_of::<SHFILEINFOW>() as u32,
        flags,
    );
    (ok != 0 && !info.hIcon.is_invalid()).then_some(info.hIcon)
}

/// Opens the folder holding `path` in Explorer with the item selected.
unsafe fn reveal(path: &str) {
    let w = wide(path);
    let pidl = ILCreateFromPathW(PCWSTR(w.as_ptr()));
    if pidl.is_null() {
        // Not resolvable as a shell item (gone since it was indexed): open what is left.
        let folder = wide(files::parent(path));
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(folder.as_ptr()),
            None,
            None,
            SW_SHOWNORMAL,
        );
        return;
    }
    // With no child items, the folder pidl is the item itself, selected in its parent.
    let _ = SHOpenFolderAndSelectItems(pidl, None, 0);
    ILFree(Some(pidl));
}

/// Icon of a shell item: `shell:AppsFolder\<app id>` or the path of an executable.
pub(crate) unsafe fn load_icon(parsing_name: &str, size: i32) -> Option<HBITMAP> {
    let path = wide(parsing_name);
    let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(path.as_ptr()), None).ok()?;
    let factory: IShellItemImageFactory = item.cast().ok()?;
    factory
        .GetImage(SIZE { cx: size, cy: size }, SIIGBF_ICONONLY)
        .ok()
}

unsafe fn fill(dc: HDC, r: RECT, color: COLORREF) {
    let brush = CreateSolidBrush(color);
    FillRect(dc, &r, brush);
    let _ = DeleteObject(brush.into());
}

unsafe fn round_rect(dc: HDC, r: RECT, radius: i32, color: COLORREF) {
    use ::windows::Win32::Graphics::Gdi::{CreatePen, PS_SOLID};
    let brush = CreateSolidBrush(color);
    let pen = CreatePen(PS_SOLID, 1, color);
    let ob = SelectObject(dc, brush.into());
    let op = SelectObject(dc, pen.into());
    let _ = RoundRect(dc, r.left, r.top, r.right, r.bottom, radius * 2, radius * 2);
    SelectObject(dc, ob);
    SelectObject(dc, op);
    let _ = DeleteObject(brush.into());
    let _ = DeleteObject(pen.into());
}

unsafe fn draw_text(dc: HDC, font: HFONT, color: COLORREF, s: &str, mut r: RECT, fmt: DRAW_TEXT_FORMAT) {
    // See ui::draw_text: DrawTextW must not get an empty (dangling) slice.
    if s.is_empty() {
        return;
    }
    SelectObject(dc, font.into());
    SetTextColor(dc, color);
    let mut t = utf16(s);
    DrawTextW(dc, &mut t, &mut r, fmt | DT_SINGLELINE | DT_NOPREFIX);
}

unsafe fn text_width(dc: HDC, font: HFONT, s: &str) -> i32 {
    SelectObject(dc, font.into());
    let t = utf16(s);
    let mut size = SIZE::default();
    let _ = GetTextExtentPoint32W(dc, &t, &mut size);
    size.cx
}

pub(crate) unsafe fn draw_bitmap(dc: HDC, bmp: HBITMAP, x: i32, y: i32, size: i32) {
    let src = CreateCompatibleDC(Some(dc));
    let old = SelectObject(src, bmp.into());
    let mut info = BITMAP::default();
    GetObjectW(
        bmp.into(),
        size_of::<BITMAP>() as i32,
        Some(&mut info as *mut _ as *mut _),
    );
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    let _ = AlphaBlend(
        dc,
        x,
        y,
        size,
        size,
        src,
        0,
        0,
        info.bmWidth,
        info.bmHeight.abs(),
        blend,
    );
    SelectObject(src, old);
    let _ = DeleteDC(src);
}

impl Drop for Launcher {
    fn drop(&mut self) {
        unsafe {
            // Detach first so no message reaches a half-dropped launcher.
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.hwnd);
        }
        self.fonts.delete();
        for bmp in self.icons.drain().filter_map(|(_, b)| b) {
            unsafe {
                let _ = DeleteObject(bmp.into());
            }
        }
        for icon in self.file_icons.drain().filter_map(|(_, i)| i) {
            unsafe {
                let _ = DestroyIcon(icon);
            }
        }
    }
}

/// The launcher as a RustToys module: the window and the app catalogue exist only
/// while the module is enabled.
#[derive(Default)]
pub struct LauncherModule {
    launcher: Option<Box<Launcher>>,
}

impl crate::modules::Module for LauncherModule {
    fn id(&self) -> &'static str {
        "launcher"
    }
    fn name(&self) -> &'static str {
        "Launcher"
    }
    fn description(&self) -> &'static str {
        "Open apps, switch to an open window (also with <), find files with /, calculate, run commands with >, search the web with ?"
    }
    fn glyph(&self) -> char {
        GLYPH_SEARCH
    }
    fn default_hotkey(&self) -> Option<&'static str> {
        Some("Alt+Space")
    }
    fn default_options(&self, cfg: &mut crate::config::Config) {
        cfg.set_default("launcher.max_rows", 8);
        cfg.set_default("launcher.search_url", web::DEFAULT_SEARCH_URL);
    }
    fn options(&self) -> &'static [crate::modules::OptionSpec] {
        use crate::modules::OptionSpec as O;
        const OPTIONS: &[O] = &[
            O::int(
                "max_rows",
                "Rows shown",
                "How many results the list shows at most",
                1,
                20,
                1,
            ),
            O::text(
                "search_url",
                "Web search address",
                "For \"? query\": {query} marks where the search goes",
            ),
        ];
        OPTIONS
    }
    fn enable(&mut self, cfg: &crate::config::Config) {
        let rows = cfg.usize("launcher.max_rows", 8).clamp(1, 20);
        let mut search_url = cfg.str("launcher.search_url", web::DEFAULT_SEARCH_URL);
        if search_url.trim().is_empty() {
            search_url = web::DEFAULT_SEARCH_URL.to_string();
        }
        self.launcher = Some(Launcher::new(rows, search_url));
    }
    fn disable(&mut self) {
        self.launcher = None;
    }
    fn activate(&mut self) {
        if let Some(l) = &mut self.launcher {
            l.toggle();
        }
    }
    fn in_tray(&self) -> bool {
        true
    }
}
