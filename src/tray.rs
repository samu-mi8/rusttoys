//! Notification-area icon and its context menu.

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_WARNING, NIM_ADD,
    NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, LoadIconW, SetForegroundWindow,
    TrackPopupMenu, IDI_APPLICATION, MF_CHECKED, MF_SEPARATOR, MF_STRING, TPM_NONOTIFY,
    TPM_RETURNCMD, TPM_RIGHTBUTTON,
};

pub const CMD_OPEN_LAUNCHER: usize = 1;
pub const CMD_AUTOSTART: usize = 2;
pub const CMD_OPEN_CONFIG: usize = 3;
pub const CMD_RELOAD: usize = 4;
pub const CMD_EXIT: usize = 9;

pub struct Tray {
    data: NOTIFYICONDATAW,
}

impl Tray {
    pub fn new(hwnd: HWND, callback_msg: u32) -> Self {
        let mut data = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: callback_msg,
            hIcon: unsafe { LoadIconW(None, IDI_APPLICATION).unwrap_or_default() },
            ..Default::default()
        };
        copy_truncated(&mut data.szTip, "Cassetta");
        let tray = Self { data };
        tray.add();
        tray
    }

    /// Also called after Explorer restarts (`TaskbarCreated`), which drops every icon.
    pub fn add(&self) {
        unsafe {
            let _ = Shell_NotifyIconW(NIM_ADD, &self.data);
        }
    }

    /// Shows a notification balloon (a toast on Windows 10/11) from the tray icon.
    pub fn notify(&self, title: &str, text: &str) {
        let mut data = self.data;
        data.uFlags = NIF_INFO;
        data.dwInfoFlags = NIIF_WARNING;
        copy_truncated(&mut data.szInfoTitle, title);
        copy_truncated(&mut data.szInfo, text);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &data);
        }
    }

    pub fn remove(&self) {
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &self.data);
        }
    }
}

/// Copies `s` into a fixed UTF-16 buffer, always leaving a terminating zero.
fn copy_truncated(dst: &mut [u16], s: &str) {
    let src: Vec<u16> = s.encode_utf16().take(dst.len() - 1).collect();
    dst[..src.len()].copy_from_slice(&src);
    dst[src.len()] = 0;
}

/// Shows the context menu at the cursor and returns the chosen command (0 if none).
pub fn show_menu(hwnd: HWND, autostart: bool) -> usize {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return 0 };
        let item = |id: usize, text: PCWSTR, checked: bool| {
            let flags = if checked { MF_STRING | MF_CHECKED } else { MF_STRING };
            let _ = AppendMenuW(menu, flags, id, text);
        };
        item(CMD_OPEN_LAUNCHER, w!("Apri launcher"), false);
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        item(CMD_AUTOSTART, w!("Avvia con Windows"), autostart);
        item(CMD_OPEN_CONFIG, w!("Apri cartella impostazioni"), false);
        item(CMD_RELOAD, w!("Ricarica impostazioni"), false);
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        item(CMD_EXIT, w!("Esci"), false);

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        // Required so the menu closes when the user clicks elsewhere.
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY,
            pt.x,
            pt.y,
            None,
            hwnd,
            None,
        );
        let _ = DestroyMenu(menu);
        cmd.0 as usize
    }
}
