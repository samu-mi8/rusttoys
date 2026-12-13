//! File Locksmith: "who is using this file?" from Explorer's context menu.
//!
//! While the module is enabled it registers a per-user context menu entry for files and
//! folders that runs `rusttoys.exe --run file_locksmith "<path>"`. The window lists the
//! processes holding the file (or anything inside the folder) and can end them.
//!
//! The lookup uses the Restart Manager, the API installers use to say "close these
//! apps", plus a scan for programs started from inside a folder. It runs on a worker
//! thread; the window exists only while open.

use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicPtr, Ordering};

use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, FILETIME, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_CAPTION_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, EndPaint,
    GetMonitorInfoW, InvalidateRect, MonitorFromPoint, SelectObject, SetBkMode, DT_CENTER, DT_END_ELLIPSIS,
    DT_LEFT, DT_PATH_ELLIPSIS, DT_VCENTER, FW_NORMAL, FW_SEMIBOLD, HDC, HFONT, MONITORINFO,
    MONITOR_DEFAULTTONEAREST, PAINTSTRUCT, SRCCOPY, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::ProcessStatus::EnumProcesses;
use windows::Win32::System::Registry::{RegDeleteTreeW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ};
use windows::Win32::System::RestartManager::{
    RmEndSession, RmGetList, RmRegisterResources, RmStartSession, CCH_RM_SESSION_KEY, RM_PROCESS_INFO,
};
use windows::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, QueryFullProcessImageNameW, TerminateProcess, WaitForSingleObject,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
};
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_ESCAPE, VK_F5};
use windows::Win32::UI::Shell::ExtractIconExW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow, DrawIconEx, GetClientRect, GetCursorPos,
    GetWindowLongPtrW, IsIconic, LoadCursorW, PostMessageW, RegisterClassExW, SendMessageW, SetCursor,
    SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow, CREATESTRUCTW, DI_NORMAL,
    GWLP_USERDATA, HICON, ICON_BIG, ICON_SMALL, IDC_ARROW, IDC_HAND, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOZORDER, SW_RESTORE, SW_SHOW, WHEEL_DELTA, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CLOSE,
    WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCCREATE, WM_NCDESTROY,
    WM_PAINT, WM_SETCURSOR, WM_SETICON, WNDCLASSEXW, WS_CAPTION, WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU,
};

use super::Module;
use crate::config::Config;
use crate::ui::{
    draw_text, fill, font, round_rect, ACCENT, ACCENT_TEXT, BG, CARD, CHIP, DANGER, SUBTLE, TEXT,
};
use crate::util::{app_icon, rgb, scale, wide};

const CLASS: PCWSTR = w!("RustToysLocksmith");
const VERB: &str = "RustToys.FileLocksmith";
/// Scan results: wParam = generation, lParam = `Box<Vec<Holder>>`.
const WM_APP_RESULT: u32 = WM_APP + 1;
/// Upper bound on files registered for a folder, to keep huge trees responsive.
const MAX_FILES: usize = 20_000;

// Layout, in 96-DPI pixels.
const WIDTH: i32 = 620;
const MARGIN: i32 = 20;
const HEADER: i32 = 104;
const ROW_H: i32 = 52;
const MAX_ROWS: i32 = 7;
const FOOTER: i32 = 60;
const BUTTON_H: i32 = 32;

#[derive(Default)]
pub struct FileLocksmith;

impl Module for FileLocksmith {
    fn id(&self) -> &'static str {
        "file_locksmith"
    }
    fn name(&self) -> &'static str {
        "File Locksmith"
    }
    fn description(&self) -> &'static str {
        "Tasto destro su un file o una cartella: chi lo sta usando, e chiudilo"
    }
    fn glyph(&self) -> char {
        '\u{E72E}' // Lock
    }
    fn enable(&mut self, _cfg: &Config) {
        set_context_menu(true);
    }
    fn disable(&mut self) {
        set_context_menu(false);
        close();
    }
    fn activate(&mut self) {
        crate::notify(
            "File Locksmith",
            "Fai clic destro su un file o una cartella in Esplora file e scegli \"Chi lo sta usando?\" \
             (in Windows 11 sta sotto \"Mostra altre opzioni\").",
        );
    }
    fn activate_with(&mut self, arg: &str) {
        let path = PathBuf::from(arg.trim().trim_matches('"'));
        if !path.exists() {
            crate::notify("File Locksmith", &format!("\"{}\" non esiste.", path.display()));
            return;
        }
        match unsafe { WINDOW.load(Ordering::Relaxed).as_mut() } {
            // Explorer starts one process per selected item: gather them in one window.
            Some(win) => {
                if !win.paths.contains(&path) {
                    win.paths.push(path);
                }
                win.rescan();
                win.bring_to_front();
            }
            None => Window::open(vec![path]),
        }
    }
}

// ---------------------------------------------------------------------------
// Explorer integration

fn set_context_menu(on: bool) {
    let Ok(exe) = std::env::current_exe() else { return };
    let exe = exe.display().to_string();
    for (class, label) in [
        ("*", "Chi sta usando questo file?"),
        ("Directory", "Chi sta usando questa cartella?"),
    ] {
        let key = format!("Software\\Classes\\{class}\\shell\\{VERB}");
        unsafe {
            if !on {
                let _ = RegDeleteTreeW(HKEY_CURRENT_USER, &windows::core::HSTRING::from(key));
                continue;
            }
            let set = |sub: &str, name: Option<&str>, value: &str| {
                let sub = wide(sub);
                let name = name.map(wide);
                let value = wide(value);
                let _ = RegSetKeyValueW(
                    HKEY_CURRENT_USER,
                    PCWSTR(sub.as_ptr()),
                    name.as_ref().map_or(PCWSTR::null(), |n| PCWSTR(n.as_ptr())),
                    REG_SZ.0,
                    Some(value.as_ptr() as *const _),
                    (value.len() * 2) as u32,
                );
            };
            set(&key, None, label);
            set(&key, Some("Icon"), &format!("\"{exe}\",0"));
            set(
                &format!("{key}\\command"),
                None,
                &format!("\"{exe}\" --run file_locksmith \"%1\""),
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Finding the processes

/// A process using one of the paths.
#[derive(Clone, Debug, PartialEq)]
struct Holder {
    pid: u32,
    /// Process creation time, to make sure a PID was not reused before ending it.
    started: u64,
    name: String,
    image: String,
}

fn filetime(ft: FILETIME) -> u64 {
    (ft.dwHighDateTime as u64) << 32 | ft.dwLowDateTime as u64
}

fn from_utf16(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

fn wide_path(p: &Path) -> Vec<u16> {
    p.as_os_str().encode_wide().chain(Some(0)).collect()
}

/// Every file to register: the paths themselves, and the contents of folders.
fn collect_files(paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut stack: Vec<PathBuf> = Vec::new();
    for p in paths {
        if p.is_dir() {
            stack.push(p.clone());
        } else {
            files.push(p.clone());
        }
    }
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in entries.flatten() {
            if files.len() >= MAX_FILES {
                return files;
            }
            // Do not follow junctions and symlinks (loops, other drives).
            match e.file_type() {
                Ok(t) if t.is_dir() => stack.push(e.path()),
                Ok(t) if t.is_file() => files.push(e.path()),
                _ => {}
            }
        }
    }
    files
}

/// Image path and creation time of a running process, when we may query it.
fn process_info(pid: u32) -> Option<(String, u64)> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let image = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len)
            .ok()
            .map(|_| String::from_utf16_lossy(&buf[..len as usize]));
        let (mut created, mut a, mut b, mut c) = Default::default();
        let started = GetProcessTimes(h, &mut created, &mut a, &mut b, &mut c)
            .ok()
            .map(|_| filetime(created));
        let _ = CloseHandle(h);
        Some((image?, started.unwrap_or(0)))
    }
}

/// Processes with open handles on `files`, through the Restart Manager.
fn restart_manager(files: &[PathBuf]) -> Vec<Holder> {
    let mut out = Vec::new();
    unsafe {
        let mut session = 0u32;
        let mut key = [0u16; CCH_RM_SESSION_KEY as usize + 1];
        if RmStartSession(&mut session, None, PWSTR(key.as_mut_ptr())).is_err() {
            return out;
        }
        for chunk in files.chunks(1000) {
            let wides: Vec<Vec<u16>> = chunk.iter().map(|p| wide_path(p)).collect();
            let ptrs: Vec<PCWSTR> = wides.iter().map(|w| PCWSTR(w.as_ptr())).collect();
            let _ = RmRegisterResources(session, Some(&ptrs), None, None);
        }
        let mut infos: Vec<RM_PROCESS_INFO> = Vec::new();
        loop {
            let (mut needed, mut count, mut reasons) = (0u32, infos.len() as u32, 0u32);
            let ptr = if infos.is_empty() {
                None
            } else {
                Some(infos.as_mut_ptr())
            };
            let err = RmGetList(session, &mut needed, &mut count, ptr, &mut reasons);
            if err.0 == 234 {
                // ERROR_MORE_DATA: grow and retry (the list can change in between).
                infos.resize(needed as usize + 4, RM_PROCESS_INFO::default());
                continue;
            }
            if err.is_ok() {
                infos.truncate(count as usize);
            } else {
                infos.clear();
            }
            break;
        }
        let _ = RmEndSession(session);
        for info in infos {
            let pid = info.Process.dwProcessId;
            let (image, _) = process_info(pid).unwrap_or_default();
            out.push(Holder {
                pid,
                started: filetime(info.Process.ProcessStartTime),
                name: from_utf16(&info.strAppName),
                image,
            });
        }
    }
    out
}

/// Processes whose executable lives inside one of the folders (or is the file itself).
fn started_from(paths: &[PathBuf]) -> Vec<Holder> {
    let roots: Vec<String> = paths
        .iter()
        .map(|p| p.display().to_string().to_lowercase())
        .collect();
    let mut pids = vec![0u32; 4096];
    let mut used = 0u32;
    unsafe {
        if EnumProcesses(pids.as_mut_ptr(), (pids.len() * 4) as u32, &mut used).is_err() {
            return Vec::new();
        }
    }
    pids.truncate(used as usize / 4);
    pids.into_iter()
        .filter(|&pid| pid != 0)
        .filter_map(|pid| {
            let (image, started) = process_info(pid)?;
            let lower = image.to_lowercase();
            let inside = roots.iter().any(|r| {
                lower == *r
                    || lower
                        .strip_prefix(r.as_str())
                        .is_some_and(|rest| rest.starts_with('\\'))
            });
            inside.then(|| Holder {
                pid,
                started,
                name: Path::new(&image)
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                image,
            })
        })
        .collect()
}

fn find_holders(paths: &[PathBuf]) -> Vec<Holder> {
    let files = collect_files(paths);
    let mut all = restart_manager(&files);
    for h in started_from(paths) {
        if !all.iter().any(|a| a.pid == h.pid) {
            all.push(h);
        }
    }
    all.sort_by_key(|h| h.name.to_lowercase());
    all
}

/// Ends a process, after checking its PID still belongs to the same process.
fn end_process(h: &Holder) -> Result<(), String> {
    unsafe {
        let handle = OpenProcess(
            PROCESS_TERMINATE | PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
            false,
            h.pid,
        )
        .map_err(|_| {
            format!(
                "Non posso chiudere {}: appartiene a un altro utente o a un amministratore. \
                         Avvia RustToys come amministratore.",
                h.name
            )
        })?;
        let (mut created, mut a, mut b, mut c) = Default::default();
        let same = h.started == 0
            || GetProcessTimes(handle, &mut created, &mut a, &mut b, &mut c).is_err()
            || filetime(created) == h.started;
        let result = if !same {
            Ok(()) // already gone; the PID now belongs to something else
        } else {
            TerminateProcess(handle, 1).map_err(|e| format!("Non posso chiudere {}: {}", h.name, e.message()))
        };
        if result.is_ok() {
            let _ = WaitForSingleObject(handle, 2000);
        }
        let _ = CloseHandle(handle);
        result
    }
}

// ---------------------------------------------------------------------------
// Window

static WINDOW: AtomicPtr<Window> = AtomicPtr::new(std::ptr::null_mut());

#[derive(Clone, Copy, PartialEq)]
enum Hit {
    None,
    End(usize),
    EndAll,
    Refresh,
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
        let f = |px: i32, weight: u32, face: PCWSTR| font(px, weight, face, dpi);
        Self {
            title: f(20, FW_SEMIBOLD.0, w!("Segoe UI")),
            name: f(14, FW_SEMIBOLD.0, w!("Segoe UI")),
            body: f(13, FW_NORMAL.0, w!("Segoe UI")),
            small: f(12, FW_NORMAL.0, w!("Segoe UI")),
            glyph: f(18, FW_NORMAL.0, w!("Segoe Fluent Icons")),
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

struct Window {
    hwnd: HWND,
    dpi: u32,
    fonts: Fonts,
    app_icons: [HICON; 2],
    paths: Vec<PathBuf>,
    holders: Vec<Holder>,
    /// Icon of each holder's executable (may be null).
    icons: Vec<HICON>,
    scanning: bool,
    /// Bumped by every scan, so a late result from an older one is ignored.
    generation: usize,
    scroll: usize,
    hover: Hit,
}

const STYLE: WINDOW_STYLE = WINDOW_STYLE(WS_OVERLAPPED.0 | WS_CAPTION.0 | WS_SYSMENU.0 | WS_MINIMIZEBOX.0);

impl Window {
    fn open(paths: Vec<PathBuf>) {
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

            let me = Box::into_raw(Box::new(Window {
                hwnd: HWND::default(),
                dpi,
                fonts: Fonts::new(dpi),
                app_icons: [app_icon(scale(32, dpi)), app_icon(scale(16, dpi))],
                paths,
                holders: Vec::new(),
                icons: Vec::new(),
                scanning: true,
                generation: 0,
                scroll: 0,
                hover: Hit::None,
            }));
            let (w, h) = (*me).window_size();
            let work = mi.rcWork;
            let x = work.left + (work.right - work.left - w) / 2;
            let y = work.top + ((work.bottom - work.top - h) / 3).max(0);
            let Ok(hwnd) = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                CLASS,
                w!("File Locksmith"),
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
            WINDOW.store(me, Ordering::Relaxed);
            let win = &mut *me;
            win.hwnd = hwnd;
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
                Some(LPARAM(win.app_icons[0].0 as isize)),
            );
            SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_SMALL as usize)),
                Some(LPARAM(win.app_icons[1].0 as isize)),
            );
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
            win.rescan();
        }
    }

    fn s(&self, v: i32) -> i32 {
        scale(v, self.dpi)
    }

    fn visible_rows(&self) -> i32 {
        (self.holders.len() as i32).clamp(1, MAX_ROWS)
    }

    fn window_size(&self) -> (i32, i32) {
        let mut r = RECT {
            left: 0,
            top: 0,
            right: self.s(WIDTH),
            bottom: self.s(HEADER + self.visible_rows() * ROW_H + FOOTER),
        };
        unsafe {
            let _ = AdjustWindowRectExForDpi(&mut r, STYLE, false, WINDOW_EX_STYLE(0), self.dpi);
        }
        (r.right - r.left, r.bottom - r.top)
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

    fn rescan(&mut self) {
        self.scanning = true;
        self.generation += 1;
        let (generation, paths, hwnd) = (self.generation, self.paths.clone(), self.hwnd.0 as isize);
        std::thread::spawn(move || {
            let found = Box::into_raw(Box::new(find_holders(&paths)));
            unsafe {
                let posted = PostMessageW(
                    Some(HWND(hwnd as *mut _)),
                    WM_APP_RESULT,
                    WPARAM(generation),
                    LPARAM(found as isize),
                );
                if posted.is_err() {
                    drop(Box::from_raw(found)); // the window is gone
                }
            }
        });
        self.refresh();
    }

    fn set_holders(&mut self, holders: Vec<Holder>) {
        self.free_icons();
        self.icons = holders
            .iter()
            .map(|h| unsafe {
                let mut icon = HICON::default();
                if !h.image.is_empty() {
                    ExtractIconExW(
                        &windows::core::HSTRING::from(h.image.as_str()),
                        0,
                        Some(&mut icon),
                        None,
                        1,
                    );
                }
                icon
            })
            .collect();
        self.holders = holders;
        self.scanning = false;
        self.scroll = self
            .scroll
            .min(self.holders.len().saturating_sub(MAX_ROWS as usize));
        let (w, h) = self.window_size();
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                None,
                0,
                0,
                w,
                h,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        self.refresh();
    }

    fn free_icons(&mut self) {
        for icon in self.icons.drain(..) {
            if !icon.is_invalid() {
                unsafe {
                    let _ = DestroyIcon(icon);
                }
            }
        }
    }

    // Geometry ------------------------------------------------------------

    fn client(&self) -> RECT {
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut rc);
        }
        rc
    }

    fn row_rect(&self, visible_index: i32) -> RECT {
        let rc = self.client();
        let top = self.s(HEADER) + visible_index * self.s(ROW_H);
        RECT {
            left: self.s(MARGIN),
            top,
            right: rc.right - self.s(MARGIN),
            bottom: top + self.s(ROW_H) - self.s(4),
        }
    }

    fn end_button(&self, row: RECT) -> RECT {
        let h = self.s(BUTTON_H - 4);
        let top = row.top + (row.bottom - row.top - h) / 2;
        RECT {
            left: row.right - self.s(12) - self.s(84),
            top,
            right: row.right - self.s(12),
            bottom: top + h,
        }
    }

    fn footer_buttons(&self) -> (RECT, RECT) {
        let rc = self.client();
        let top = rc.bottom - self.s(FOOTER) + (self.s(FOOTER) - self.s(BUTTON_H)) / 2;
        let bottom = top + self.s(BUTTON_H);
        let refresh = RECT {
            left: self.s(MARGIN),
            top,
            right: self.s(MARGIN) + self.s(110),
            bottom,
        };
        let end_all = RECT {
            left: rc.right - self.s(MARGIN) - self.s(150),
            top,
            right: rc.right - self.s(MARGIN),
            bottom,
        };
        (refresh, end_all)
    }

    fn hit(&self, pt: POINT) -> Hit {
        let inside = |r: RECT| crate::ui::contains(&r, pt.x, pt.y);
        let (refresh, end_all) = self.footer_buttons();
        if inside(refresh) {
            return Hit::Refresh;
        }
        if self.scanning {
            return Hit::None;
        }
        if self.holders.len() > 1 && inside(end_all) {
            return Hit::EndAll;
        }
        for v in 0..self.visible_rows() {
            let i = self.scroll + v as usize;
            if i < self.holders.len() && inside(self.end_button(self.row_rect(v))) {
                return Hit::End(i);
            }
        }
        Hit::None
    }

    fn click(&mut self, pt: POINT) {
        let targets: Vec<Holder> = match self.hit(pt) {
            Hit::Refresh => return self.rescan(),
            Hit::End(i) => vec![self.holders[i].clone()],
            Hit::EndAll => self.holders.clone(),
            Hit::None => return,
        };
        let errors: Vec<String> = targets.iter().filter_map(|h| end_process(h).err()).collect();
        if let Some(first) = errors.first() {
            let more = if errors.len() > 1 {
                format!(" (e altri {})", errors.len() - 1)
            } else {
                String::new()
            };
            crate::notify("File Locksmith", &format!("{first}{more}"));
        }
        self.rescan();
    }

    // Painting ------------------------------------------------------------

    fn title(&self) -> (String, String) {
        match self.paths.as_slice() {
            [one] => (
                one.file_name()
                    .map_or_else(|| one.display().to_string(), |n| n.to_string_lossy().into_owned()),
                one.display().to_string(),
            ),
            many => (
                format!("{} elementi", many.len()),
                many.iter()
                    .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                    .collect::<Vec<_>>()
                    .join(", "),
            ),
        }
    }

    fn button(&self, dc: HDC, r: RECT, label: &str, hovered: bool, danger: bool) {
        let (bg, fg) = match (hovered, danger) {
            (true, true) => (DANGER, rgb(0x2A, 0x05, 0x0A)),
            (true, false) => (ACCENT, ACCENT_TEXT),
            (false, _) => (CHIP, TEXT),
        };
        round_rect(dc, r, self.s(5), bg, None);
        draw_text(dc, self.fonts.body, fg, label, r, DT_CENTER | DT_VCENTER);
    }

    fn paint(&self) {
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(self.hwnd, &mut ps);
            let rc = self.client();
            let dc = CreateCompatibleDC(Some(hdc));
            let bmp = CreateCompatibleBitmap(hdc, rc.right, rc.bottom);
            let old = SelectObject(dc, bmp.into());
            fill(dc, rc, BG);
            SetBkMode(dc, TRANSPARENT);
            let m = self.s(MARGIN);

            // Header: what we are looking at, and the verdict.
            let (name, detail) = self.title();
            draw_text(
                dc,
                self.fonts.title,
                TEXT,
                &name,
                RECT {
                    left: m,
                    top: self.s(12),
                    right: rc.right - m,
                    bottom: self.s(42),
                },
                DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
            );
            draw_text(
                dc,
                self.fonts.small,
                SUBTLE,
                &detail,
                RECT {
                    left: m,
                    top: self.s(42),
                    right: rc.right - m,
                    bottom: self.s(60),
                },
                DT_LEFT | DT_VCENTER | DT_PATH_ELLIPSIS,
            );
            let (verdict, color) = match (self.scanning, self.holders.len()) {
                (true, _) => ("Cerco chi lo sta usando…".to_string(), SUBTLE),
                (false, 0) => (
                    "Nessun processo lo sta usando: puoi spostarlo, rinominarlo o eliminarlo.".into(),
                    ACCENT,
                ),
                (false, 1) => ("1 processo lo sta usando".into(), DANGER),
                (false, n) => (format!("{n} processi lo stanno usando"), DANGER),
            };
            draw_text(
                dc,
                self.fonts.body,
                color,
                &verdict,
                RECT {
                    left: m,
                    top: self.s(66),
                    right: rc.right - m,
                    bottom: self.s(92),
                },
                DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
            );

            // Rows.
            if !self.scanning && self.holders.is_empty() {
                let r = self.row_rect(0);
                round_rect(dc, r, self.s(8), CARD, None);
                draw_text(
                    dc,
                    self.fonts.glyph,
                    ACCENT,
                    "\u{E73E}",
                    r,
                    DT_CENTER | DT_VCENTER,
                );
            }
            for v in 0..self.visible_rows() {
                let i = self.scroll + v as usize;
                let Some(h) = self.holders.get(i) else { break };
                let r = self.row_rect(v);
                round_rect(dc, r, self.s(8), CARD, None);
                let icon_size = self.s(24);
                let icon_x = r.left + self.s(14);
                let icon_y = r.top + (r.bottom - r.top - icon_size) / 2;
                match self.icons.get(i) {
                    Some(icon) if !icon.is_invalid() => {
                        let _ = DrawIconEx(
                            dc, icon_x, icon_y, *icon, icon_size, icon_size, 0, None, DI_NORMAL,
                        );
                    }
                    _ => draw_text(
                        dc,
                        self.fonts.glyph,
                        SUBTLE,
                        "\u{E7C4}", // generic app
                        RECT {
                            left: icon_x,
                            top: icon_y,
                            right: icon_x + icon_size,
                            bottom: icon_y + icon_size,
                        },
                        DT_CENTER | DT_VCENTER,
                    ),
                }
                let button = self.end_button(r);
                let text_left = icon_x + icon_size + self.s(12);
                let text_right = button.left - self.s(12);
                let mid = r.top + (r.bottom - r.top) / 2;
                draw_text(
                    dc,
                    self.fonts.name,
                    TEXT,
                    &h.name,
                    RECT {
                        left: text_left,
                        top: r.top + self.s(4),
                        right: text_right,
                        bottom: mid + self.s(2),
                    },
                    DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
                );
                let sub = if h.image.is_empty() {
                    format!("PID {}", h.pid)
                } else {
                    format!("PID {}  ·  {}", h.pid, h.image)
                };
                draw_text(
                    dc,
                    self.fonts.small,
                    SUBTLE,
                    &sub,
                    RECT {
                        left: text_left,
                        top: mid,
                        right: text_right,
                        bottom: r.bottom - self.s(4),
                    },
                    DT_LEFT | DT_VCENTER | DT_PATH_ELLIPSIS,
                );
                self.button(dc, button, "Termina", self.hover == Hit::End(i), true);
            }
            if self.holders.len() > MAX_ROWS as usize {
                let shown = format!(
                    "{}–{} di {}",
                    self.scroll + 1,
                    self.scroll + MAX_ROWS as usize,
                    self.holders.len()
                );
                let (refresh, end_all) = self.footer_buttons();
                draw_text(
                    dc,
                    self.fonts.small,
                    SUBTLE,
                    &shown,
                    RECT {
                        left: refresh.right,
                        top: refresh.top,
                        right: end_all.left,
                        bottom: refresh.bottom,
                    },
                    DT_CENTER | DT_VCENTER,
                );
            }

            // Footer.
            let (refresh, end_all) = self.footer_buttons();
            self.button(dc, refresh, "Aggiorna", self.hover == Hit::Refresh, false);
            if !self.scanning && self.holders.len() > 1 {
                self.button(dc, end_all, "Termina tutti", self.hover == Hit::EndAll, true);
            }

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
            WM_APP_RESULT => {
                let found = unsafe { Box::from_raw(lp.0 as *mut Vec<Holder>) };
                if wp.0 == self.generation {
                    self.set_holders(*found);
                }
            }
            WM_MOUSEMOVE => {
                let hit = self.hit(point());
                if hit != self.hover {
                    self.hover = hit;
                    self.refresh();
                }
            }
            WM_MOUSEWHEEL => {
                let delta = (wp.0 >> 16) as i16 as i32 / WHEEL_DELTA as i32;
                let max = self.holders.len().saturating_sub(MAX_ROWS as usize) as i32;
                self.scroll = (self.scroll as i32 - delta).clamp(0, max) as usize;
                self.refresh();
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
            WM_KEYDOWN if wp.0 == VK_ESCAPE.0 as usize => unsafe {
                let _ = DestroyWindow(self.hwnd);
            },
            WM_KEYDOWN if wp.0 == VK_F5.0 as usize => self.rescan(),
            WM_CLOSE => unsafe {
                let _ = DestroyWindow(self.hwnd);
            },
            _ => return None,
        }
        Some(LRESULT(0))
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        self.free_icons();
        self.fonts.delete();
        for icon in self.app_icons {
            unsafe {
                let _ = DestroyIcon(icon);
            }
        }
    }
}

fn close() {
    if let Some(win) = unsafe { WINDOW.load(Ordering::Relaxed).as_ref() } {
        unsafe {
            let _ = DestroyWindow(win.hwnd); // WM_NCDESTROY frees the rest
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lp.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
    }
    let me = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Window;
    if msg == WM_NCDESTROY {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        if !me.is_null() {
            WINDOW.store(std::ptr::null_mut(), Ordering::Relaxed);
            drop(Box::from_raw(me));
        }
    } else if let Some(win) = me.as_mut() {
        win.hwnd = hwnd;
        if let Some(r) = win.handle(msg, wp, lp) {
            return r;
        }
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_process_holding_a_file() {
        let path = std::env::temp_dir().join(format!("rusttoys-locksmith-{}.tmp", std::process::id()));
        let file = std::fs::File::create(&path).unwrap();
        let found = find_holders(std::slice::from_ref(&path));
        assert!(found.iter().any(|h| h.pid == std::process::id()), "{found:?}");
        drop(file);
        let found = find_holders(std::slice::from_ref(&path));
        assert!(!found.iter().any(|h| h.pid == std::process::id()), "{found:?}");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn folder_scan_finds_files_inside() {
        let dir = std::env::temp_dir().join(format!("rusttoys-locksmith-dir-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub").join("a.txt"), "x").unwrap();
        let files = collect_files(std::slice::from_ref(&dir));
        assert_eq!(files, vec![dir.join("sub").join("a.txt")]);
        let _ = std::fs::remove_dir_all(dir);
    }
}
