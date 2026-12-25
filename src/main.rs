//! RustToys: a lightweight suite of Windows utilities.
//!
//! One native process hosts every module. The host owns a hidden window that receives
//! global hotkeys, tray events and single-instance requests, then hands them to modules.
//! When nothing is on screen the process sleeps in `GetMessageW`: zero CPU.

#![windows_subsystem = "windows"]
// False positive in clippy 1.99: `thread_local!` statics already initialised with
// `const { ... }` (keys.rs, shortcut_guide.rs) are reported as missing `const`.
#![allow(clippy::missing_const_for_thread_local)]

mod about;
mod autostart;
mod config;
mod crash;
mod heap;
mod hotkey;
mod keys;
mod modules;
mod options;
mod settings;
mod settings_editors;
mod theme;
mod tray;
mod ui;
mod util;

use std::sync::atomic::{AtomicIsize, Ordering};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, FindWindowW,
    GetMessageW, GetWindowLongPtrW, PostMessageW, PostQuitMessage, RegisterClassExW, RegisterWindowMessageW,
    SendMessageW, SetWindowLongPtrW, TranslateMessage, ASFW_ANY, CREATESTRUCTW, GWLP_USERDATA, MSG,
    WINDOW_STYLE, WM_APP, WM_CONTEXTMENU, WM_COPYDATA, WM_DESTROY, WM_HOTKEY, WM_LBUTTONUP, WM_NCCREATE,
    WM_RBUTTONUP, WM_SETTINGCHANGE, WNDCLASSEXW, WS_EX_TOOLWINDOW,
};

use config::Config;
use modules::Module;
use tray::MenuEntry;

const HOST_CLASS: PCWSTR = w!("RustToysHost");
const WM_APP_TRAY: u32 = WM_APP + 1;
/// Sent by a second instance: "the user started me again, show the Settings".
const WM_APP_ACTIVATE: u32 = WM_APP + 2;
/// `lParam` is a `Box<(String, String)>`: title and text of a notification.
const WM_APP_NOTIFY: u32 = WM_APP + 3;
pub const WM_APP_SETTINGS_CLOSED: u32 = WM_APP + 4;
/// `lParam` is a `Box<(String, String)>`: a `config.ini` key and its new value.
const WM_APP_SET_OPTION: u32 = WM_APP + 16;
/// Posted by the Shortcut Guide (from any thread) to open the guide; the host answers by
/// calling `shortcut_guide::show` with its slots, so the guide lists the enabled modules
/// and their configured hotkeys. `wParam` 1: stay up until a key or click (`--run`, tray).
pub const WM_APP_SHORTCUT_GUIDE: u32 = WM_APP + 0x53;

/// Sent to top-level windows when the accent (DWM colorization) colour changes.
const WM_DWMCOLORIZATIONCOLORCHANGED: u32 = 0x0320;

/// `COPYDATASTRUCT::dwData` tag for "activate this module".
const COPYDATA_RUN: usize = 0x5255_4E31; // "RUN1"

const CMD_SETTINGS: usize = 1;
const CMD_AUTOSTART: usize = 2;
const CMD_RELOAD: usize = 3;
const CMD_ABOUT: usize = 4;
const CMD_EXIT: usize = 9;
const CMD_ACTIVATE: usize = 100; // + module index
const CMD_TOGGLE: usize = 200; // + module index

static HOST_HWND: AtomicIsize = AtomicIsize::new(0);

/// Shows a tray notification. Callable from any thread.
pub fn notify(title: &str, text: &str) {
    let hwnd = HOST_HWND.load(Ordering::Relaxed);
    if hwnd == 0 {
        return;
    }
    let payload = Box::new((title.to_string(), text.to_string()));
    unsafe {
        let _ = PostMessageW(
            Some(HWND(hwnd as *mut _)),
            WM_APP_NOTIFY,
            WPARAM(0),
            LPARAM(Box::into_raw(payload) as isize),
        );
    }
}

/// Stores an option a module changed from its own UI (`section.key`) in `config.ini`.
/// Callable from any thread.
pub fn set_option(key: &str, value: &str) {
    let hwnd = HOST_HWND.load(Ordering::Relaxed);
    if hwnd == 0 {
        return;
    }
    let payload = Box::new((key.to_string(), value.to_string()));
    unsafe {
        let _ = PostMessageW(
            Some(HWND(hwnd as *mut _)),
            WM_APP_SET_OPTION,
            WPARAM(0),
            LPARAM(Box::into_raw(payload) as isize),
        );
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum HotkeyStatus {
    /// Module off, or no hotkey.
    Off,
    Ok,
    /// Another program registered the same combination.
    Busy,
    Invalid,
}

pub struct Slot {
    pub module: Box<dyn Module>,
    pub enabled: bool,
    pub hotkey: Option<String>,
    pub status: HotkeyStatus,
}

pub struct Host {
    pub hwnd: HWND,
    pub slots: Vec<Slot>,
    cfg: Config,
    tray: Option<tray::Tray>,
    settings: Option<Box<settings::Settings>>,
    taskbar_created: u32,
    hotkeys_suspended: bool,
}

impl Host {
    /// Reads the configuration, starts the enabled modules, registers their hotkeys.
    fn start_modules(&mut self) {
        self.cfg = Config::load();
        crash::configure(&mut self.cfg);
        // The theme comes first: modules may create their windows when enabled.
        let pref = theme::Preference::parse(&self.cfg.str("general.theme", "system"))
            .unwrap_or(theme::Preference::System);
        self.cfg.set("general.theme", pref.as_str());
        if theme::set_preference(pref) {
            theme::broadcast();
        }
        for module in modules::all() {
            let id = module.id();
            module.default_options(&mut self.cfg);
            let enabled = self.cfg.bool(&format!("{id}.enabled"), module.default_enabled());
            self.cfg.set(&format!("{id}.enabled"), enabled);
            let hotkey = module
                .default_hotkey()
                .map(|d| self.cfg.str(&format!("{id}.hotkey"), d));
            if let Some(h) = &hotkey {
                self.cfg.set(&format!("{id}.hotkey"), h);
            }
            self.slots.push(Slot {
                module,
                enabled,
                hotkey,
                status: HotkeyStatus::Off,
            });
        }
        self.cfg.save();
        for i in 0..self.slots.len() {
            if self.slots[i].enabled {
                about::measure_enable(&mut *self.slots[i].module, &self.cfg);
            }
            self.register(i);
        }
        self.report_hotkey_problems();
    }

    fn stop_modules(&mut self) {
        for i in 0..self.slots.len() {
            self.unregister(i);
            if self.slots[i].enabled {
                self.slots[i].module.disable();
            }
        }
        self.slots.clear();
    }

    /// "Reload settings": the file may have been edited by hand.
    fn reload(&mut self) {
        self.stop_modules();
        self.start_modules();
        self.refresh_settings();
    }

    fn unregister(&mut self, i: usize) {
        unsafe {
            let _ = UnregisterHotKey(Some(self.hwnd), i as i32 + 1);
        }
        if self.slots[i].module.owns_hotkey() {
            self.slots[i].module.set_own_hotkey(None);
        }
    }

    fn register(&mut self, i: usize) {
        self.unregister(i);
        if self.slots[i].module.owns_hotkey() {
            self.hand_over_hotkey(i);
            return;
        }
        let slot = &mut self.slots[i];
        slot.status = match (&slot.hotkey, slot.enabled, self.hotkeys_suspended) {
            (Some(text), true, false) => match hotkey::parse(text) {
                Some(hk) => unsafe {
                    if RegisterHotKey(Some(self.hwnd), i as i32 + 1, hk.mods, hk.vk).is_ok() {
                        HotkeyStatus::Ok
                    } else {
                        HotkeyStatus::Busy
                    }
                },
                None => HotkeyStatus::Invalid,
            },
            // While the Settings window records a new combination, keep the old one
            // registered as "fine" so the list does not flash red.
            (Some(_), true, true) => slot.status,
            _ => HotkeyStatus::Off,
        };
    }

    /// `register` for a module that registers its hotkey itself, only where it applies
    /// (`Module::owns_hotkey`): it gets the combination, or `None` to release it.
    fn hand_over_hotkey(&mut self, i: usize) {
        let suspended = self.hotkeys_suspended;
        let slot = &mut self.slots[i];
        let parsed = slot.hotkey.as_deref().map(hotkey::parse);
        let active = slot.enabled && !suspended;
        slot.module.set_own_hotkey(match parsed {
            Some(Some(hk)) if active => Some(hk),
            _ => None,
        });
        slot.status = match (parsed, slot.enabled, suspended) {
            (Some(Some(_)), true, false) => HotkeyStatus::Ok,
            (Some(None), true, false) => HotkeyStatus::Invalid,
            (Some(_), true, true) => slot.status,
            _ => HotkeyStatus::Off,
        };
    }

    fn report_hotkey_problems(&self) {
        let problems: Vec<String> = self
            .slots
            .iter()
            .filter(|s| matches!(s.status, HotkeyStatus::Busy | HotkeyStatus::Invalid))
            .map(|s| format!("{} ({})", s.module.name(), s.hotkey.as_deref().unwrap_or("")))
            .collect();
        if !problems.is_empty() {
            notify(
                "Some hotkeys are not active",
                &format!(
                    "{}: already taken by another program. Pick other ones in the RustToys Settings.",
                    problems.join(", ")
                ),
            );
        }
    }

    pub fn set_enabled(&mut self, i: usize, on: bool) {
        if self.slots[i].enabled == on {
            return;
        }
        if on {
            about::measure_enable(&mut *self.slots[i].module, &self.cfg);
        } else {
            self.slots[i].module.disable();
        }
        self.slots[i].enabled = on;
        let id = self.slots[i].module.id();
        self.cfg.set(&format!("{id}.enabled"), on);
        self.cfg.save();
        self.register(i);
        self.refresh_settings();
    }

    pub fn set_hotkey(&mut self, i: usize, text: String) {
        let id = self.slots[i].module.id();
        self.cfg.set(&format!("{id}.hotkey"), &text);
        self.cfg.save();
        self.slots[i].hotkey = Some(text);
        self.register(i);
        self.refresh_settings();
    }

    /// The stored value of one of module `i`'s options (`key` without the section).
    pub fn option_value(&self, i: usize, key: &str) -> String {
        let id = self.slots[i].module.id();
        self.cfg.str(&format!("{id}.{key}"), "")
    }

    /// An option changed in the Settings window: saved, then applied to the module if it
    /// is on.
    pub fn set_option_value(&mut self, i: usize, key: &str, value: &str) {
        let id = self.slots[i].module.id();
        let full = format!("{id}.{key}");
        if self.cfg.has(&full) && self.cfg.str(&full, "") == value {
            return;
        }
        self.cfg.set(&full, value);
        self.cfg.save();
        if self.slots[i].enabled {
            self.slots[i].module.reconfigure(&self.cfg);
        }
        self.refresh_settings();
    }

    /// Every key of module `i`'s section (without the section), for editors of lists
    /// stored as keys.
    pub fn section_entries(&self, i: usize) -> Vec<(String, String)> {
        self.cfg.section(self.slots[i].module.id())
    }

    /// Replaces the keys of module `i`'s section, except `keep`, with `entries` (see
    /// `Config::replace_section`); saved, then applied to the module if it is on.
    pub fn replace_section_entries(&mut self, i: usize, keep: &[&str], entries: &[(String, String)]) {
        let id = self.slots[i].module.id();
        let before = self.cfg.section(id);
        self.cfg.replace_section(id, keep, entries);
        if self.cfg.section(id) == before {
            return;
        }
        self.cfg.save();
        if self.slots[i].enabled {
            self.slots[i].module.reconfigure(&self.cfg);
        }
        self.refresh_settings();
    }

    /// Stops module `i` for a moment (`paused`) and starts it again, if it is on: an
    /// editor recording a key does it so the module's own keyboard hook does not change
    /// the keys it records.
    pub fn pause_module(&mut self, i: usize, paused: bool) {
        if !self.slots[i].enabled {
            return;
        }
        if paused {
            self.slots[i].module.disable();
        } else {
            self.slots[i].module.enable(&self.cfg);
        }
    }

    /// `general.theme`, from the Settings window.
    pub fn set_theme(&mut self, pref: theme::Preference) {
        self.cfg.set("general.theme", pref.as_str());
        self.cfg.save();
        if theme::set_preference(pref) {
            theme::broadcast();
        }
        self.refresh_settings();
    }

    /// Frees every hotkey while the Settings window records a new combination, so the
    /// user can press the current one too.
    pub fn suspend_hotkeys(&mut self) {
        self.hotkeys_suspended = true;
        for i in 0..self.slots.len() {
            self.unregister(i);
        }
    }

    pub fn resume_hotkeys(&mut self) {
        self.hotkeys_suspended = false;
        for i in 0..self.slots.len() {
            self.register(i);
        }
        self.refresh_settings();
    }

    /// Activates a module by id, as its hotkey would. Unknown or disabled: a notification.
    fn run_module(&mut self, id: &str, arg: Option<&str>) {
        if id == "about" {
            return about::open(self);
        }
        match self.slots.iter_mut().find(|s| s.module.id() == id) {
            Some(slot) if slot.enabled => match arg {
                Some(arg) => slot.module.activate_with(arg),
                None => slot.module.activate(),
            },
            Some(slot) => notify("RustToys", &format!("{} is turned off.", slot.module.name())),
            None => notify("RustToys", &format!("Unknown module: \"{id}\".")),
        }
    }

    fn refresh_settings(&self) {
        if let Some(s) = &self.settings {
            s.refresh();
        }
    }

    fn open_settings(&mut self) {
        match &self.settings {
            Some(s) => s.bring_to_front(),
            None => {
                let host: *mut Host = self;
                self.settings = settings::Settings::open(host);
            }
        }
    }

    fn handle(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_HOTKEY => {
                let i = wp.0.wrapping_sub(1);
                if let Some(slot) = self.slots.get_mut(i).filter(|s| s.enabled) {
                    slot.module.activate();
                }
            }
            WM_APP_ACTIVATE => self.open_settings(),
            WM_COPYDATA => {
                // `rusttoys.exe --run <module> [arg]` from a second instance: "module\0arg".
                let data = unsafe { &*(lp.0 as *const COPYDATASTRUCT) };
                if data.dwData == COPYDATA_RUN && !data.lpData.is_null() {
                    let bytes =
                        unsafe { std::slice::from_raw_parts(data.lpData as *const u8, data.cbData as usize) };
                    let text = String::from_utf8_lossy(bytes);
                    let mut parts = text.splitn(2, '\0');
                    let id = parts.next().unwrap_or_default();
                    self.run_module(id, parts.next());
                }
                return Some(LRESULT(1));
            }
            WM_APP_NOTIFY => {
                let payload = unsafe { Box::from_raw(lp.0 as *mut (String, String)) };
                if let Some(t) = &self.tray {
                    t.notify(&payload.0, &payload.1);
                }
            }
            WM_APP_SETTINGS_CLOSED => self.settings = None,
            WM_APP_SHORTCUT_GUIDE => modules::shortcut_guide::show(&self.slots, wp.0 != 0),
            // Light/dark mode or accent colour changed in the Windows settings.
            WM_SETTINGCHANGE if is_immersive_color_set(lp) => {
                if theme::refresh() {
                    theme::broadcast();
                }
                return None;
            }
            WM_DWMCOLORIZATIONCOLORCHANGED => {
                if theme::refresh() {
                    theme::broadcast();
                }
                return None;
            }
            WM_APP_SET_OPTION => {
                let payload = unsafe { Box::from_raw(lp.0 as *mut (String, String)) };
                self.cfg.set(&payload.0, &payload.1);
                self.cfg.save();
            }
            WM_APP_TRAY => match lp.0 as u32 {
                WM_LBUTTONUP => self.open_settings(),
                WM_RBUTTONUP | WM_CONTEXTMENU => self.on_menu(),
                _ => {}
            },
            WM_DESTROY => {
                self.settings = None;
                self.stop_modules();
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
        let mut entries = vec![
            MenuEntry::item(CMD_SETTINGS, "Settings", false),
            MenuEntry::Separator,
        ];
        for (i, slot) in self.slots.iter().enumerate().filter(|(_, s)| s.module.in_tray()) {
            entries.push(match &slot.hotkey {
                // Modules with a hotkey are actions; the others are on/off modes.
                Some(hk) if slot.enabled => MenuEntry::item(
                    CMD_ACTIVATE + i,
                    &format!("{}\t{}", slot.module.name(), hk),
                    false,
                ),
                Some(_) => continue,
                None if slot.module.tray_action() && slot.enabled => {
                    MenuEntry::item(CMD_ACTIVATE + i, slot.module.name(), false)
                }
                None if slot.module.tray_action() => continue,
                None => MenuEntry::item(CMD_TOGGLE + i, slot.module.name(), slot.enabled),
            });
        }
        entries.extend([
            MenuEntry::Separator,
            MenuEntry::item(CMD_AUTOSTART, "Start with Windows", autostart::is_enabled()),
            MenuEntry::item(CMD_RELOAD, "Reload settings", false),
            MenuEntry::item(CMD_ABOUT, "About RustToys", false),
            MenuEntry::Separator,
            MenuEntry::item(CMD_EXIT, "Exit", false),
        ]);
        match tray::show_menu(self.hwnd, &entries) {
            CMD_SETTINGS => self.open_settings(),
            CMD_AUTOSTART => {
                autostart::set_enabled(!autostart::is_enabled());
                self.refresh_settings();
            }
            CMD_RELOAD => self.reload(),
            CMD_ABOUT => about::open(self),
            CMD_EXIT => unsafe {
                let _ = DestroyWindow(self.hwnd);
            },
            c if (CMD_ACTIVATE..CMD_TOGGLE).contains(&c) => {
                if let Some(slot) = self.slots.get_mut(c - CMD_ACTIVATE) {
                    slot.module.activate();
                }
            }
            c if c >= CMD_TOGGLE && c - CMD_TOGGLE < self.slots.len() => {
                let i = c - CMD_TOGGLE;
                self.set_enabled(i, !self.slots[i].enabled);
            }
            _ => {}
        }
    }
}

/// Whether a `WM_SETTINGCHANGE` is about the colour settings ("ImmersiveColorSet").
fn is_immersive_color_set(lp: LPARAM) -> bool {
    if lp.0 == 0 {
        return false;
    }
    let name = unsafe { PCWSTR(lp.0 as *const u16).to_string() };
    name.is_ok_and(|n| n == "ImmersiveColorSet")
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

        // `--run <module> [arg]` activates a module (for Stream Deck, AutoHotkey, shortcuts,
        // Explorer's context menu...).
        let args: Vec<String> = std::env::args().collect();

        // `--hosts-save <file>`: the elevated helper of the Hosts File Editor. It does its
        // one job and exits, before the single-instance logic and without any window.
        if let [_, flag, file] = args.as_slice() {
            if flag == "--hosts-save" {
                std::process::exit(modules::hosts_editor::save_from_temp(file));
            }
        }

        // `--env-save <file>`: the elevated helper of the Environment Variables editor,
        // which applies a System diff. Same rules as `--hosts-save`.
        if let [_, flag, file] = args.as_slice() {
            if flag == modules::env_vars::HELPER_FLAG {
                std::process::exit(modules::env_vars::save_from_temp(file));
            }
        }

        let run = match args.get(1).map(String::as_str) {
            Some("--run") => args.get(2).cloned(),
            _ => None,
        };
        let run_arg = run.as_ref().and(args.get(3).cloned());

        // Single instance: launching again opens the Settings (or runs the module) in the
        // running one.
        let _mutex = CreateMutexW(None, true, w!("Local\\RustToysSingleInstance"));
        if GetLastError() == ERROR_ALREADY_EXISTS {
            if let Ok(existing) = FindWindowW(HOST_CLASS, PCWSTR::null()) {
                let _ = AllowSetForegroundWindow(ASFW_ANY);
                match &run {
                    Some(id) => {
                        let payload = match &run_arg {
                            Some(arg) => format!("{id}\0{arg}"),
                            None => id.clone(),
                        };
                        let data = COPYDATASTRUCT {
                            dwData: COPYDATA_RUN,
                            cbData: payload.len() as u32,
                            lpData: payload.as_ptr() as *mut _,
                        };
                        SendMessageW(
                            existing,
                            WM_COPYDATA,
                            None,
                            Some(LPARAM(&data as *const _ as isize)),
                        );
                    }
                    None => {
                        let _ = PostMessageW(Some(existing), WM_APP_ACTIVATE, WPARAM(0), LPARAM(0));
                    }
                }
            }
            return;
        }

        crash::install();

        // The shell APIs (icons, ShellExecute) expect an STA on the UI thread.
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        theme::refresh();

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
            slots: Vec::new(),
            cfg: Config::default(),
            tray: None,
            settings: None,
            taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
            hotkeys_suspended: false,
        });
        // A hidden top-level window (not message-only): it must receive the
        // TaskbarCreated broadcast and be findable by a second instance.
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            HOST_CLASS,
            w!("RustToys"),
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
        HOST_HWND.store(hwnd.0 as isize, Ordering::Relaxed);
        host.tray = Some(tray::Tray::new(hwnd, WM_APP_TRAY));
        host.start_modules();

        if let Some(id) = &run {
            host.run_module(id, run_arg.as_deref());
        } else if !config::path().with_file_name("seen").exists() {
            // First run: show what RustToys is and what it can do.
            let _ = std::fs::write(config::path().with_file_name("seen"), "");
            host.open_settings();
        }

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
