//! Peek: `Ctrl+Space` on a file in File Explorer (or on the desktop) previews it in a
//! window of its own, without opening an app.
//!
//! The hotkey must not take `Ctrl+Space` away from every other program (input methods,
//! editors' autocompletion), so the module registers it itself and only while File
//! Explorer or the desktop is the foreground window: a WinEvent hook on
//! `EVENT_SYSTEM_FOREGROUND`, alive while the module is enabled, registers and
//! unregisters it as the foreground window changes. The host just hands the combination
//! over (`Module::owns_hotkey`).
//!
//! Pictures are decoded with WIC on a worker thread, text is read and decoded on one;
//! everything else goes to the shell preview handler registered for the file type (as in
//! Explorer's preview pane, out of process), or shows the icon or thumbnail with details.

mod formats;
mod load;
mod shell;
mod viewer;

use std::path::PathBuf;
use std::sync::atomic::{AtomicPtr, Ordering};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, FindWindowW, GetForegroundWindow, RegisterClassExW,
    EVENT_SYSTEM_FOREGROUND, HWND_MESSAGE, WINDOW_EX_STYLE, WINEVENT_OUTOFCONTEXT, WM_HOTKEY, WNDCLASSEXW,
    WS_POPUP,
};

use super::Module;
use crate::config::Config;
use crate::hotkey::Hotkey;
use shell::{explorer_kind, Selection, Target};

const KEYS_CLASS: PCWSTR = w!("RustToysPeekKeys");
const HOTKEY_ID: i32 = 1;

#[derive(Default)]
pub struct Peek {
    state: Option<Box<State>>,
}

struct State {
    /// Message-only window that owns the hotkey.
    keys: HWND,
    hook: Option<HWINEVENTHOOK>,
    /// The combination from the Settings, `None` while released.
    hotkey: Option<Hotkey>,
    registered: bool,
    /// "Taken by another program" was already reported since the module was enabled.
    warned: bool,
}

static STATE: AtomicPtr<State> = AtomicPtr::new(std::ptr::null_mut());

impl Module for Peek {
    fn id(&self) -> &'static str {
        "peek"
    }
    fn name(&self) -> &'static str {
        "Peek"
    }
    fn description(&self) -> &'static str {
        "In File Explorer, preview the selected file without opening it: pictures, text, PDFs, documents"
    }
    fn glyph(&self) -> char {
        '\u{E7B3}' // RedEye
    }
    fn default_hotkey(&self) -> Option<&'static str> {
        Some("Ctrl+Space")
    }
    fn owns_hotkey(&self) -> bool {
        true
    }
    fn default_options(&self, cfg: &mut Config) {
        cfg.set_default("peek.width", viewer::DEFAULT_WIDTH);
        cfg.set_default("peek.height", viewer::DEFAULT_HEIGHT);
    }
    fn enable(&mut self, cfg: &Config) {
        viewer::set_size(
            cfg.usize("peek.width", viewer::DEFAULT_WIDTH as usize) as i32,
            cfg.usize("peek.height", viewer::DEFAULT_HEIGHT as usize) as i32,
        );
        let Some(keys) = keys_window() else { return };
        let mut state = Box::new(State {
            keys,
            hook: None,
            hotkey: None,
            registered: false,
            warned: false,
        });
        unsafe {
            let hook = SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                None,
                Some(on_foreground),
                0,
                0,
                WINEVENT_OUTOFCONTEXT,
            );
            state.hook = (!hook.is_invalid()).then_some(hook);
        }
        STATE.store(&mut *state, Ordering::Relaxed);
        self.state = Some(state);
    }
    fn disable(&mut self) {
        viewer::close();
        STATE.store(std::ptr::null_mut(), Ordering::Relaxed);
        if let Some(mut state) = self.state.take() {
            state.hotkey = None;
            update_registration(&mut state);
            unsafe {
                if let Some(hook) = state.hook.take() {
                    let _ = UnhookWinEvent(hook);
                }
                let _ = DestroyWindow(state.keys);
            }
        }
    }
    fn set_own_hotkey(&mut self, hotkey: Option<Hotkey>) {
        if let Some(state) = &mut self.state {
            if state.hotkey != hotkey {
                state.hotkey = hotkey;
                if state.registered {
                    // Re-register with the new combination.
                    unsafe {
                        let _ = UnregisterHotKey(Some(state.keys), HOTKEY_ID);
                    }
                    state.registered = false;
                }
            }
            update_registration(state);
        }
    }
    /// `--run peek`: previews the selection of the front File Explorer window.
    fn activate(&mut self) {
        let fg = unsafe { GetForegroundWindow() };
        let target = explorer_kind(fg).or_else(|| {
            let top = unsafe { FindWindowW(w!("CabinetWClass"), PCWSTR::null()) }.ok()?;
            explorer_kind(top)
        });
        match target {
            Some(t) => preview_selection(t),
            None => crate::notify(
                "Peek",
                "Select a file in File Explorer and press the Peek hotkey.",
            ),
        }
    }
    /// `--run peek <path>`: previews that file or folder.
    fn activate_with(&mut self, arg: &str) {
        let path = PathBuf::from(arg.trim().trim_matches('"'));
        if path.exists() {
            viewer::show(path);
        } else {
            crate::notify("Peek", &format!("\"{}\" does not exist.", path.display()));
        }
    }
}

/// Registers the hotkey while File Explorer or the desktop is in front, releases it
/// otherwise.
fn update_registration(state: &mut State) {
    let wanted = state
        .hotkey
        .filter(|_| explorer_kind(unsafe { GetForegroundWindow() }).is_some());
    match (wanted, state.registered) {
        (Some(hk), false) => unsafe {
            state.registered = RegisterHotKey(Some(state.keys), HOTKEY_ID, hk.mods, hk.vk).is_ok();
            if !state.registered && !state.warned {
                state.warned = true;
                crate::notify(
                    "Peek",
                    "Its hotkey is taken by another program while File Explorer is in front. \
                     Pick another one in the RustToys Settings.",
                );
            }
        },
        (None, true) => unsafe {
            let _ = UnregisterHotKey(Some(state.keys), HOTKEY_ID);
            state.registered = false;
        },
        _ => {}
    }
}

unsafe extern "system" fn on_foreground(
    _hook: HWINEVENTHOOK,
    _event: u32,
    _hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if let Some(state) = STATE.load(Ordering::Relaxed).as_mut() {
        update_registration(state);
    }
}

fn preview_selection(target: Target) {
    match shell::selected(target) {
        Selection::Path(path) => {
            let anchor = match target {
                Target::Folder(h) => Some(h),
                Target::Desktop => None,
            };
            viewer::toggle(path, anchor);
        }
        Selection::Nothing => {}
        Selection::NotAFile => crate::notify("Peek", "Peek previews files and folders on disk only."),
    }
}

fn keys_window() -> Option<HWND> {
    unsafe {
        let hinst = GetModuleHandleW(None).ok()?;
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(keys_proc),
            hInstance: hinst.into(),
            lpszClassName: KEYS_CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            KEYS_CLASS,
            w!(""),
            WS_POPUP,
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(hinst.into()),
            None,
        )
        .ok()
    }
}

unsafe extern "system" fn keys_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_HOTKEY && wp.0 as i32 == HOTKEY_ID {
        // Read the foreground again: the hotkey is meant for the window in front now.
        if let Some(target) = explorer_kind(GetForegroundWindow()) {
            preview_selection(target);
        }
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}
