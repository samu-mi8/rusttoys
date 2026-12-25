//! Keyboard plumbing shared by the modules that watch typing (Keyboard Manager, Quick
//! Accent, Text Snippets): a low-level keyboard hook on a thread of its own, and helpers
//! to send keys and text.
//!
//! Each module gets its own hook thread, so a busy window on the UI thread can never
//! delay typing. Every event RustToys sends carries [`INJECTED`], and every hook started
//! here ignores such events: one module's output is never another module's input.
//!
//! Modules with per-app behaviour call [`watch_foreground`] from their hook thread: the
//! executable of the foreground window is then cached on that thread, refreshed by a
//! WinEvent hook when another window comes to the front, so the keyboard hook reads a
//! string instead of querying processes for every keystroke.

use std::cell::{Cell, RefCell};
use std::sync::mpsc;
use std::thread::JoinHandle;

use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    GetCurrentThreadId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT,
    KEYBD_EVENT_FLAGS, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC,
    VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetForegroundWindow, GetMessageW, GetWindowThreadProcessId,
    PostThreadMessageW, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, EVENT_SYSTEM_FOREGROUND,
    KBDLLHOOKSTRUCT, MSG, WH_KEYBOARD_LL, WINEVENT_OUTOFCONTEXT, WM_KEYDOWN, WM_KEYUP, WM_QUIT,
    WM_SYSKEYDOWN, WM_SYSKEYUP,
};

/// Marks the events RustToys injects ("RTKM").
pub const INJECTED: usize = 0x5254_4B4D;

pub const VK_BACK: u16 = 0x08;
pub const VK_TAB: u16 = 0x09;
pub const VK_RETURN: u16 = 0x0D;
pub const VK_SHIFT: u16 = 0x10;
pub const VK_CONTROL: u16 = 0x11;
pub const VK_MENU: u16 = 0x12;
pub const VK_CAPITAL: u16 = 0x14;
pub const VK_ESCAPE: u16 = 0x1B;
pub const VK_SPACE: u16 = 0x20;
pub const VK_LEFT: u16 = 0x25;
pub const VK_RIGHT: u16 = 0x27;
pub const VK_LWIN: u16 = 0x5B;
pub const VK_RWIN: u16 = 0x5C;

/// One key going down (or repeating) or up, as the hook sees it.
#[derive(Clone, Copy, Debug)]
pub struct KeyEvent {
    pub vk: u16,
    pub scan: u32,
    pub down: bool,
    /// Milliseconds, on the system tick clock.
    pub time: u32,
}

/// Decides what happens to a key event on the hook thread; `true` swallows it.
pub type KeyHandler = fn(KeyEvent) -> bool;

thread_local! {
    static HANDLER: Cell<Option<KeyHandler>> = const { Cell::new(None) };
}

/// A keyboard hook running on its own thread; dropping it removes the hook.
pub struct HookThread {
    thread: u32,
    handle: Option<JoinHandle<()>>,
}

impl HookThread {
    /// Starts a thread that runs `setup`, installs a low-level keyboard hook calling
    /// `handler` for every key that RustToys did not send, and pumps messages (so `setup`
    /// may create windows) until the hook is dropped; then it unhooks and runs `teardown`.
    pub fn start(
        handler: KeyHandler,
        setup: impl FnOnce() + Send + 'static,
        teardown: impl FnOnce() + Send + 'static,
    ) -> Option<Self> {
        let (tx, rx) = mpsc::channel();
        let handle = std::thread::spawn(move || unsafe {
            setup();
            HANDLER.with(|h| h.set(Some(handler)));
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            let Ok(hook) = SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), Some(hinst.into()), 0) else {
                let _ = tx.send(None);
                teardown();
                return;
            };
            let _ = tx.send(Some(GetCurrentThreadId()));
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            let _ = UnhookWindowsHookEx(hook);
            teardown();
        });
        match rx.recv() {
            Ok(Some(thread)) => Some(Self {
                thread,
                handle: Some(handle),
            }),
            _ => {
                let _ = handle.join();
                None
            }
        }
    }
}

impl Drop for HookThread {
    fn drop(&mut self) {
        unsafe {
            let _ = PostThreadMessageW(self.thread, WM_QUIT, WPARAM(0), LPARAM(0));
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

unsafe extern "system" fn hook_proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code >= 0 {
        let info = &*(lp.0 as *const KBDLLHOOKSTRUCT);
        let down = matches!(wp.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
        let up = matches!(wp.0 as u32, WM_KEYUP | WM_SYSKEYUP);
        if info.dwExtraInfo != INJECTED && (down || up) {
            let event = KeyEvent {
                vk: info.vkCode as u16,
                scan: info.scanCode,
                down,
                time: info.time,
            };
            if HANDLER.with(|h| h.get()).is_some_and(|handler| handler(event)) {
                return LRESULT(1);
            }
        }
    }
    CallNextHookEx(None, code, wp, lp)
}

/// Whether a key is physically down right now.
pub fn is_down(vk: u16) -> bool {
    unsafe { GetAsyncKeyState(vk as i32) < 0 }
}

fn is_extended(vk: u16) -> bool {
    matches!(
        vk,
        0x21..=0x28 | 0x2C | 0x2D | 0x2E | 0x5B | 0x5C | 0x5D | 0x6F | 0x90 | 0xA3 | 0xA5 | 0xA6..=0xB7
    )
}

/// A key press or release, marked as ours.
pub fn key(vk: u16, down: bool) -> INPUT {
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if !down {
        flags |= KEYEVENTF_KEYUP;
    }
    if is_extended(vk) {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } as u16,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: INJECTED,
            },
        },
    }
}

/// A press and release of `vk`.
pub fn tap(vk: u16) -> [INPUT; 2] {
    [key(vk, true), key(vk, false)]
}

fn unicode(unit: u16, down: bool) -> INPUT {
    let mut flags = KEYEVENTF_UNICODE;
    if !down {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(0),
                wScan: unit,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: INJECTED,
            },
        },
    }
}

/// The events that type `text` whatever the keyboard layout: characters as Unicode
/// input, `\n` as Enter and `\t` as Tab (which apps handle as keys, not characters).
pub fn text(text: &str) -> Vec<INPUT> {
    let mut out = Vec::new();
    for c in text.chars() {
        match c {
            '\r' => {}
            '\n' => out.extend(tap(VK_RETURN)),
            '\t' => out.extend(tap(VK_TAB)),
            c => {
                let mut buf = [0u16; 2];
                for &unit in c.encode_utf16(&mut buf).iter() {
                    out.push(unicode(unit, true));
                    out.push(unicode(unit, false));
                }
            }
        }
    }
    out
}

pub fn send(inputs: &[INPUT]) {
    if !inputs.is_empty() {
        unsafe {
            SendInput(inputs, size_of::<INPUT>() as i32);
        }
    }
}

// ---------------------------------------------------------------------------
// Foreground app, cached per hook thread

thread_local! {
    /// Lowercase file name of the foreground window's executable (`code.exe`).
    static FOREGROUND_EXE: RefCell<String> = const { RefCell::new(String::new()) };
    static FOREGROUND_HOOK: Cell<Option<HWINEVENTHOOK>> = const { Cell::new(None) };
}

/// How app names are compared: lowercase, `.exe` added when there is no extension
/// (`Code` -> `code.exe`).
pub fn normalize_app(name: &str) -> String {
    let n = name.trim().to_lowercase();
    if n.is_empty() || n.contains('.') {
        n
    } else {
        format!("{n}.exe")
    }
}

/// Lowercase file name of a path: `C:\Program Files\App\Code.exe` -> `code.exe`.
fn file_name_lower(path: &str) -> String {
    path.rsplit(['\\', '/']).next().unwrap_or("").to_lowercase()
}

/// The executable of the process that owns `hwnd`, as [`normalize_app`] spells it; empty
/// when it cannot be read (a protected process).
fn exe_of_window(hwnd: HWND) -> String {
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return String::new();
        }
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(process);
        if ok.is_err() {
            return String::new();
        }
        file_name_lower(&String::from_utf16_lossy(&buf[..len as usize]))
    }
}

unsafe extern "system" fn on_foreground(
    _hook: HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time: u32,
) {
    let exe = exe_of_window(hwnd);
    FOREGROUND_EXE.with(|f| *f.borrow_mut() = exe);
}

/// Starts caching the foreground executable on the calling thread, which must pump
/// messages (a [`HookThread`]: call it from `setup`). Idempotent.
pub fn watch_foreground() {
    if FOREGROUND_HOOK.with(|h| h.get()).is_some() {
        return;
    }
    unsafe {
        let exe = exe_of_window(GetForegroundWindow());
        FOREGROUND_EXE.with(|f| *f.borrow_mut() = exe);
        let hook = SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            None,
            Some(on_foreground),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        );
        if !hook.is_invalid() {
            FOREGROUND_HOOK.with(|h| h.set(Some(hook)));
        }
    }
}

/// Stops [`watch_foreground`] on the calling thread (call it from `teardown`).
pub fn unwatch_foreground() {
    if let Some(hook) = FOREGROUND_HOOK.with(|h| h.take()) {
        unsafe {
            let _ = UnhookWinEvent(hook);
        }
    }
    FOREGROUND_EXE.with(|f| f.borrow_mut().clear());
}

/// Runs `f` with the cached foreground executable (`code.exe`; empty if unknown or if
/// [`watch_foreground`] was not called on this thread). No system calls.
pub fn with_foreground_exe<R>(f: impl FnOnce(&str) -> R) -> R {
    FOREGROUND_EXE.with(|exe| f(&exe.borrow()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_names() {
        assert_eq!(normalize_app(" Code "), "code.exe");
        assert_eq!(normalize_app("DevEnv.EXE"), "devenv.exe");
        assert_eq!(normalize_app(""), "");
        assert_eq!(file_name_lower(r"C:\Program Files\App\Code.exe"), "code.exe");
        assert_eq!(file_name_lower("x.exe"), "x.exe");
        assert_eq!(with_foreground_exe(|e| e.to_string()), "", "not watching");
    }

    #[test]
    fn text_uses_keys_for_line_breaks() {
        let events = text("é\r\n😀");
        let described: Vec<(u16, u16, bool)> = events
            .iter()
            .map(|i| unsafe {
                let k = i.Anonymous.ki;
                (k.wVk.0, k.wScan, k.dwFlags.contains(KEYEVENTF_KEYUP))
            })
            .collect();
        let enter_scan = described[2].1;
        assert_eq!(
            described,
            vec![
                (0, 0xE9, false),
                (0, 0xE9, true),
                (VK_RETURN, enter_scan, false),
                (VK_RETURN, enter_scan, true),
                (0, 0xD83D, false),
                (0, 0xD83D, true),
                (0, 0xDE00, false),
                (0, 0xDE00, true),
            ]
        );
    }
}
