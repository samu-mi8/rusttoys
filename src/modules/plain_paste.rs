//! Paste As Plain Text: the hotkey replaces the clipboard with its plain text (no fonts,
//! colours, links or tables) and pastes it into the active window.
//!
//! The paste is sent only once the hotkey's modifiers are released, otherwise the
//! target app would see Win+Ctrl+Alt+V instead of Ctrl+V. A 15 ms timer polls for
//! that and lives at most two seconds.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VIRTUAL_KEY,
    VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

use super::Module;
use crate::config::Config;
use crate::util::{clipboard_text, set_clipboard_text};

const WAIT: Duration = Duration::from_secs(2);

static TIMER: AtomicUsize = AtomicUsize::new(0);
static STARTED: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);

#[derive(Default)]
pub struct PlainPaste;

impl Module for PlainPaste {
    fn id(&self) -> &'static str {
        "plain_paste"
    }
    fn name(&self) -> &'static str {
        "Paste As Plain Text"
    }
    fn description(&self) -> &'static str {
        "Pastes the clipboard as plain text, without formatting"
    }
    fn glyph(&self) -> char {
        '\u{E77F}' // Paste
    }
    fn default_hotkey(&self) -> Option<&'static str> {
        Some("Win+Ctrl+Alt+V")
    }
    fn enable(&mut self, _cfg: &Config) {}
    fn disable(&mut self) {
        stop();
    }
    fn activate(&mut self) {
        let Some(text) = clipboard_text(HWND::default()) else {
            return;
        };
        // Re-setting the text drops every other clipboard format (HTML, RTF, images).
        if set_clipboard_text(HWND::default(), &text) {
            paste_when_released();
        }
    }
}

/// Sends `Ctrl+V` to the foreground window as soon as no modifier is held down (giving
/// up after two seconds). Also used by Clipboard History.
pub fn paste_when_released() {
    if TIMER.load(Ordering::Relaxed) != 0 {
        return;
    }
    *STARTED.lock().unwrap() = Some(Instant::now());
    let id = unsafe { SetTimer(None, 0, 15, Some(tick)) };
    TIMER.store(id, Ordering::Relaxed);
}

fn stop() {
    let id = TIMER.swap(0, Ordering::Relaxed);
    if id != 0 {
        unsafe {
            let _ = KillTimer(None, id);
        }
    }
}

fn any_modifier_down() -> bool {
    [VK_LWIN, VK_RWIN, VK_CONTROL, VK_MENU, VK_SHIFT]
        .iter()
        .any(|k| unsafe { GetAsyncKeyState(k.0 as i32) } < 0)
}

unsafe extern "system" fn tick(_hwnd: HWND, _msg: u32, _id: usize, _time: u32) {
    let expired = STARTED.lock().unwrap().is_none_or(|t| t.elapsed() > WAIT);
    if any_modifier_down() && !expired {
        return;
    }
    stop();
    if !expired {
        send_ctrl_v();
    }
}

fn send_ctrl_v() {
    let key = |vk: VIRTUAL_KEY, up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                dwFlags: if up { KEYEVENTF_KEYUP } else { Default::default() },
                ..Default::default()
            },
        },
    };
    let v = VIRTUAL_KEY(b'V' as u16);
    let inputs = [
        key(VK_CONTROL, false),
        key(v, false),
        key(v, true),
        key(VK_CONTROL, true),
    ];
    unsafe {
        SendInput(&inputs, size_of::<INPUT>() as i32);
    }
}
