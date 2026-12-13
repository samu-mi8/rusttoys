//! Cassetta: a lightweight suite of Windows utilities.
//!
//! One native process hosts every module. The host owns a hidden window that receives
//! global hotkeys, tray events and single-instance requests, then hands them to modules.
//! When nothing is on screen the process sleeps in `GetMessageW`: zero CPU.

#![windows_subsystem = "windows"]

mod autostart;
mod config;
mod hotkey;
mod launcher;
mod tray;
mod util;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    FindWindowW, GetMessageW, GetWindowLongPtrW, PostMessageW, PostQuitMessage,
    RegisterClassExW, RegisterWindowMessageW, SetWindowLongPtrW, TranslateMessage,
    ASFW_ANY, CREATESTRUCTW, GWLP_USERDATA, MSG, SW_SHOWNORMAL, WINDOW_STYLE,
    WM_APP, WM_CONTEXTMENU, WM_DESTROY, WM_HOTKEY, WM_LBUTTONUP, WM_NCCREATE, WM_RBUTTONUP,
    WNDCLASSEXW, WS_EX_TOOLWINDOW,
};

use launcher::Launcher;
use util::wide;

const HOST_CLASS: PCWSTR = w!("CassettaHost");
const WM_APP_TRAY: u32 = WM_APP + 1;
/// Sent by a second instance: "the user started me again, show the launcher".
const WM_APP_ACTIVATE: u32 = WM_APP + 2;
const HOTKEY_LAUNCHER: i32 = 1;

struct Host {
    hwnd: HWND,
    tray: Option<tray::Tray>,
    launcher: Box<Launcher>,
    taskbar_created: u32,
}

impl Host {
    fn apply_config(&mut self) {
        let cfg = config::load();
        self.launcher.set_max_rows(cfg.launcher_max_rows);
        unsafe {
            let _ = UnregisterHotKey(Some(self.hwnd), HOTKEY_LAUNCHER);
            let problem = match hotkey::parse(&cfg.launcher_hotkey) {
                Some(hk) => RegisterHotKey(Some(self.hwnd), HOTKEY_LAUNCHER, hk.mods, hk.vk)
                    .is_err()
                    .then_some("è già usata da un altro programma"),
                None => Some("non è valida"),
            };
            if let (Some(problem), Some(tray)) = (problem, &self.tray) {
                tray.notify(
                    "Scorciatoia del launcher non attiva",
                    &format!(
                        "\"{}\" {problem}. Cambiala in config.ini e scegli \"Ricarica impostazioni\".                          Intanto il launcher si apre dall'icona nel tray.",
                        cfg.launcher_hotkey
                    ),
                );
            }
        }
    }

    fn handle(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_HOTKEY if wp.0 as i32 == HOTKEY_LAUNCHER => self.launcher.toggle(),
            WM_APP_ACTIVATE => self.launcher.show(),
            WM_APP_TRAY => match lp.0 as u32 {
                WM_LBUTTONUP => self.launcher.show(),
                WM_RBUTTONUP | WM_CONTEXTMENU => self.on_menu(),
                _ => {}
            },
            WM_DESTROY => {
                if let Some(t) = &self.tray {
                    t.remove();
                }
                unsafe { PostQuitMessage(0) };
            }
            m if m == self.taskbar_created && m != 0 => {
                if let Some(t) = &self.tray {
                    t.add();
                }
            }
            _ => return None,
        }
        Some(LRESULT(0))
    }

    fn on_menu(&mut self) {
        match tray::show_menu(self.hwnd, autostart::is_enabled()) {
            tray::CMD_OPEN_LAUNCHER => self.launcher.show(),
            tray::CMD_AUTOSTART => autostart::set_enabled(!autostart::is_enabled()),
            tray::CMD_OPEN_CONFIG => {
                let dir = wide(&config::dir().display().to_string());
                unsafe {
                    ShellExecuteW(None, w!("open"), PCWSTR(dir.as_ptr()), None, None, SW_SHOWNORMAL);
                }
            }
            tray::CMD_RELOAD => self.apply_config(),
            tray::CMD_EXIT => unsafe {
                let _ = DestroyWindow(self.hwnd);
            },
            _ => {}
        }
    }
}

unsafe extern "system" fn host_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lp.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
    }
    let host = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Host;
    if !host.is_null() && !(*host).hwnd.is_invalid() {
        if let Some(r) = (*host).handle(msg, wp, lp) {
            return r;
        }
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

fn main() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);

        // Single instance: a second launch just opens the running launcher.
        let _mutex = CreateMutexW(None, true, w!("Local\\CassettaSingleInstance"));
        if GetLastError() == ERROR_ALREADY_EXISTS {
            if let Ok(existing) = FindWindowW(HOST_CLASS, PCWSTR::null()) {
                let _ = AllowSetForegroundWindow(ASFW_ANY);
                let _ = PostMessageW(Some(existing), WM_APP_ACTIVATE, WPARAM(0), LPARAM(0));
            }
            return;
        }

        // The shell APIs (icons, ShellExecute) expect an STA on the UI thread.
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);

        let hinst = GetModuleHandleW(None).expect("module handle");
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(host_proc),
            hInstance: hinst.into(),
            lpszClassName: HOST_CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);

        let mut host = Box::new(Host {
            hwnd: HWND::default(),
            tray: None,
            launcher: Launcher::new(config::Config::default().launcher_max_rows),
            taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
        });
        // A hidden top-level window (not message-only): it must receive the
        // TaskbarCreated broadcast and be findable by a second instance.
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            HOST_CLASS,
            w!("Cassetta"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinst.into()),
            Some(&mut *host as *mut Host as *const _),
        )
        .expect("host window");
        host.hwnd = hwnd;
        host.tray = Some(tray::Tray::new(hwnd, WM_APP_TRAY));
        host.apply_config();

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
