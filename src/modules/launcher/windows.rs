//! Open top-level windows, to switch to them from the launcher.
//!
//! A snapshot is taken each time the launcher opens (EnumWindows takes a few
//! milliseconds); nothing is kept or watched in between.

use std::collections::HashMap;

use windows::core::{BOOL, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindow, GetWindowLongPtrW, GetWindowTextLengthW, GetWindowTextW,
    GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, SetForegroundWindow, ShowWindow,
    GWL_EXSTYLE, GW_OWNER, SW_RESTORE, WS_EX_TOOLWINDOW,
};

use super::matcher;

pub struct OpenWindow {
    pub hwnd: isize,
    pub title: String,
    /// Executable name without extension, e.g. "chrome".
    pub process: String,
    /// Full path of the executable (for its icon); empty if not readable.
    pub image: String,
    pub norm_title: String,
    pub norm_process: String,
    pub initials: String,
}

impl OpenWindow {
    /// Match score for a normalized query; 0 means no match.
    pub fn score(&self, q: &str) -> u32 {
        let by_title = matcher::score(q, &self.norm_title, &self.initials);
        // Typing the program name finds its windows too, just below title matches.
        let by_process = matcher::score(q, &self.norm_process, "").saturating_sub(50);
        by_title.max(by_process)
    }

    /// Brings the window to the front, restoring it if minimized.
    pub fn focus(&self) {
        let hwnd = HWND(self.hwnd as *mut _);
        unsafe {
            if !IsWindow(Some(hwnd)).as_bool() {
                return;
            }
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(hwnd);
        }
    }
}

struct Walk {
    own_pid: u32,
    images: HashMap<u32, String>,
    found: Vec<OpenWindow>,
}

/// Windows a user would Alt+Tab to, front to back.
pub fn enumerate() -> Vec<OpenWindow> {
    let mut walk = Walk {
        own_pid: std::process::id(),
        images: HashMap::new(),
        found: Vec::new(),
    };
    unsafe {
        let _ = EnumWindows(Some(visit), LPARAM(&mut walk as *mut Walk as isize));
    }
    walk.found
}

/// One window as `enumerate` would list it, or `None` if `enumerate` would skip it.
pub fn describe_one(hwnd: HWND) -> Option<OpenWindow> {
    let mut walk = Walk {
        own_pid: std::process::id(),
        images: HashMap::new(),
        found: Vec::new(),
    };
    unsafe { describe(hwnd, &mut walk) }
}

unsafe extern "system" fn visit(hwnd: HWND, lp: LPARAM) -> BOOL {
    let walk = &mut *(lp.0 as *mut Walk);
    if let Some(w) = describe(hwnd, walk) {
        walk.found.push(w);
    }
    BOOL(1)
}

unsafe fn describe(hwnd: HWND, walk: &mut Walk) -> Option<OpenWindow> {
    if !IsWindowVisible(hwnd).as_bool() || GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.is_invalid()) {
        return None;
    }
    if GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0 {
        return None;
    }
    // Suspended Store apps and windows on other virtual desktops are "cloaked".
    let mut cloaked = 0u32;
    let _ = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut _ as *mut _, 4);
    if cloaked != 0 {
        return None;
    }
    let len = GetWindowTextLengthW(hwnd);
    if len == 0 {
        return None;
    }
    let mut class = [0u16; 64];
    let n = GetClassNameW(hwnd, &mut class) as usize;
    if String::from_utf16_lossy(&class[..n]) == "Progman" {
        return None; // the desktop
    }
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid == walk.own_pid {
        return None;
    }
    let mut buf = vec![0u16; len as usize + 1];
    let n = GetWindowTextW(hwnd, &mut buf) as usize;
    let title = String::from_utf16_lossy(&buf[..n]);

    let image = walk.images.entry(pid).or_insert_with(|| image_path(pid)).clone();
    let process = std::path::Path::new(&image)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let norm_title = matcher::normalize(&title);
    Some(OpenWindow {
        hwnd: hwnd.0 as isize,
        initials: matcher::initials(&norm_title),
        norm_process: matcher::normalize(&process),
        norm_title,
        title,
        process,
        image,
    })
}

fn image_path(pid: u32) -> String {
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(h);
        if ok {
            String::from_utf16_lossy(&buf[..len as usize])
        } else {
            String::new()
        }
    }
}
