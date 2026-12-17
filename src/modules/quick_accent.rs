//! Quick Accent: hold a letter and tap `Space` to pick an accented version of it.
//!
//! Hold `e`, tap `Space`: a strip `è é ê ë …` appears next to the text caret. More taps
//! of `Space` (or the arrow keys, `Shift+Space` backwards) move the choice; releasing the
//! letter replaces it with the chosen character. `Esc` keeps the plain letter.
//!
//! The strip only opens when the letter has been held for a moment
//! (`quick_accent.delay_ms`), so fast typing ("la casa") never triggers it. While the
//! module is on, a held letter does not auto-repeat.
//!
//! Everything runs on the module's keyboard-hook thread, the strip window included.

use std::sync::Mutex;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, EndPaint,
    InvalidateRect, MonitorFromPoint, SelectObject, SetBkMode, DT_CENTER, DT_VCENTER, FW_NORMAL,
    MONITOR_DEFAULTTONEAREST, PAINTSTRUCT, SRCCOPY, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetForegroundWindow, PostMessageW, RegisterClassExW,
    SetWindowPos, ShowWindow, CS_DROPSHADOW, HWND_TOPMOST, SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE, WM_APP,
    WM_ERASEBKGND, WM_PAINT, WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use super::clipboard_history::caret_or_cursor;
use super::Module;
use crate::config::Config;
use crate::keys::{self, HookThread, KeyEvent};
use crate::ui::{draw_text, font, round_rect, ACCENT, ACCENT_TEXT, BG, TEXT};
use crate::util::{rgb, scale};

const CLASS: PCWSTR = w!("RustToysQuickAccent");
const WM_SHOW: u32 = WM_APP + 1;
const WM_HIDE: u32 = WM_APP + 2;
// Layout, in 96-DPI pixels.
const CELL_W: i32 = 40;
const CELL_H: i32 = 48;
const PAD: i32 = 6;

/// The accented versions of a lowercase letter, most common (in Western European
/// languages) first.
fn variants(letter: char) -> &'static str {
    match letter {
        'a' => "àáâäãåæā",
        'c' => "çćč",
        'd' => "ďð",
        'e' => "èéêëēėęě",
        'g' => "ğ",
        'i' => "ìíîïīį",
        'l' => "łľ",
        'n' => "ñńň",
        'o' => "òóôöõøōœ",
        'r' => "ř",
        's' => "ßšśş",
        't' => "ťþ",
        'u' => "ùúûüūůű",
        'y' => "ýÿ",
        'z' => "žźż",
        _ => "",
    }
}

/// The choices for a letter key, upper or lower case.
fn choices(vk: u16, upper: bool) -> Vec<char> {
    if !(0x41..=0x5A).contains(&vk) {
        return Vec::new();
    }
    let letter = (vk as u8).to_ascii_lowercase() as char;
    variants(letter)
        .chars()
        .map(|c| match (upper, c) {
            (false, c) => c,
            (true, 'ß') => 'ẞ',
            (true, c) => c.to_uppercase().next().unwrap_or(c),
        })
        .collect()
}

/// Modifier state when a key event arrives.
#[derive(Clone, Copy, Default)]
struct Mods {
    shift: bool,
    caps: bool,
    /// Ctrl, Alt or Win: the letter is part of a shortcut.
    command: bool,
}

#[derive(Debug, PartialEq)]
enum Effect {
    None,
    /// Open the strip with these choices and this one selected.
    Show(Vec<char>, usize),
    Select(usize),
    Hide,
    /// Replace the letter just typed with this character.
    Commit(char),
}

#[derive(Clone, Copy)]
struct Held {
    vk: u16,
    upper: bool,
    since: u32,
}

/// What Quick Accent does with each key, without any Windows calls: easy to test.
#[derive(Default)]
struct Machine {
    delay_ms: u32,
    held: Option<Held>,
    open: bool,
    index: usize,
    count: usize,
    /// `Esc` was pressed: releasing the letter keeps it as it is.
    cancelled: bool,
    /// We swallowed a `Space` press, so its release goes too.
    space_down: bool,
}

impl Machine {
    fn reset(&mut self) -> Effect {
        let was_open = self.open;
        self.held = None;
        self.open = false;
        self.cancelled = false;
        if was_open {
            Effect::Hide
        } else {
            Effect::None
        }
    }

    /// `(swallow, effect)` for one key event.
    fn step(&mut self, e: KeyEvent, mods: Mods) -> (bool, Effect) {
        let is_letter = !choices(e.vk, false).is_empty();
        match (e.vk, e.down) {
            (vk, true) if is_letter => {
                if self.held.is_some_and(|h| h.vk == vk) {
                    return (true, Effect::None); // auto-repeat of the held letter
                }
                let effect = self.reset();
                if !mods.command {
                    self.held = Some(Held {
                        vk,
                        upper: mods.shift != mods.caps,
                        since: e.time,
                    });
                }
                (false, effect)
            }
            (vk, false) if self.held.is_some_and(|h| h.vk == vk) => {
                let effect = if self.open && !self.cancelled {
                    let held = self.held.unwrap();
                    let chosen = choices(held.vk, held.upper)[self.index];
                    self.open = false; // the commit hides the strip
                    Effect::Commit(chosen)
                } else {
                    Effect::None
                };
                let hide = self.reset();
                (false, if effect == Effect::None { hide } else { effect })
            }
            (keys::VK_SPACE, true) => {
                let Some(held) = self.held.filter(|_| !self.cancelled) else {
                    return (false, Effect::None);
                };
                if !self.open && e.time.wrapping_sub(held.since) < self.delay_ms {
                    return (false, Effect::None); // typing fast, not choosing
                }
                self.space_down = true;
                if self.open {
                    (true, self.advance(if mods.shift { -1 } else { 1 }))
                } else {
                    let list = choices(held.vk, held.upper);
                    self.open = true;
                    self.index = 0;
                    self.count = list.len();
                    (true, Effect::Show(list, 0))
                }
            }
            (keys::VK_SPACE, false) if self.space_down => {
                self.space_down = false;
                (true, Effect::None)
            }
            (keys::VK_LEFT, true) if self.open => (true, self.advance(-1)),
            (keys::VK_RIGHT, true) if self.open => (true, self.advance(1)),
            (keys::VK_ESCAPE, true) if self.open => {
                self.open = false;
                self.cancelled = true;
                (true, Effect::Hide)
            }
            // Modifiers and releases change nothing.
            (0x10 | 0x14 | 0xA0 | 0xA1, _) | (_, false) => (false, Effect::None),
            // Any other key: the user moved on.
            _ => (false, self.reset()),
        }
    }

    fn advance(&mut self, by: i32) -> Effect {
        let n = self.count.max(1) as i32;
        self.index = (self.index as i32 + by).rem_euclid(n) as usize;
        Effect::Select(self.index)
    }
}

struct State {
    machine: Machine,
    popup: HWND,
    shown: Vec<char>,
    index: usize,
    dpi: u32,
}

// SAFETY: the window handle is only used on the hook thread that created it.
unsafe impl Send for State {}

static STATE: Mutex<Option<State>> = Mutex::new(None);

#[derive(Default)]
pub struct QuickAccent {
    hook: Option<HookThread>,
}

impl Module for QuickAccent {
    fn id(&self) -> &'static str {
        "quick_accent"
    }
    fn name(&self) -> &'static str {
        "Quick Accent"
    }
    fn description(&self) -> &'static str {
        "Hold a letter and tap Space to type à é ñ ö ß and other accented letters"
    }
    fn glyph(&self) -> char {
        '\u{E8D2}' // Font
    }
    fn default_enabled(&self) -> bool {
        false // changes how held letters behave: opt in
    }
    fn default_options(&self, cfg: &mut Config) {
        cfg.set_default("quick_accent.delay_ms", 250);
    }
    fn enable(&mut self, cfg: &Config) {
        let delay_ms = cfg.usize("quick_accent.delay_ms", 250).min(2000) as u32;
        self.hook = HookThread::start(on_key, move || setup(delay_ms), teardown);
    }
    fn disable(&mut self) {
        self.hook = None;
    }
}

fn setup(delay_ms: u32) {
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_DROPSHADOW,
            lpfnWndProc: Some(popup_proc),
            hInstance: hinst.into(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let popup = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            CLASS,
            w!("RustToys Quick Accent"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .unwrap_or_default();
        *STATE.lock().unwrap() = Some(State {
            machine: Machine {
                delay_ms,
                ..Default::default()
            },
            popup,
            shown: Vec::new(),
            index: 0,
            dpi: 96,
        });
    }
}

fn teardown() {
    if let Some(s) = STATE.lock().unwrap().take() {
        unsafe {
            let _ = DestroyWindow(s.popup);
        }
    }
}

fn on_key(e: KeyEvent) -> bool {
    let Ok(mut guard) = STATE.try_lock() else {
        return false;
    };
    let Some(s) = guard.as_mut() else { return false };
    let mods = Mods {
        shift: keys::is_down(keys::VK_SHIFT),
        caps: unsafe { GetKeyState(keys::VK_CAPITAL as i32) } & 1 != 0,
        command: [keys::VK_CONTROL, keys::VK_MENU, keys::VK_LWIN, keys::VK_RWIN]
            .iter()
            .any(|&k| keys::is_down(k)),
    };
    let (swallow, effect) = s.machine.step(e, mods);
    // The window is updated through posted messages: nothing slow runs inside the hook.
    let post = |msg| unsafe {
        let _ = PostMessageW(Some(s.popup), msg, WPARAM(0), LPARAM(0));
    };
    match effect {
        Effect::None => {}
        Effect::Show(list, index) => {
            s.shown = list;
            s.index = index;
            post(WM_SHOW);
        }
        Effect::Select(index) => {
            s.index = index;
            unsafe {
                let _ = InvalidateRect(Some(s.popup), None, false);
            }
        }
        Effect::Hide => post(WM_HIDE),
        Effect::Commit(c) => {
            post(WM_HIDE);
            let mut inputs = keys::tap(keys::VK_BACK).to_vec();
            inputs.extend(keys::text(&c.to_string()));
            keys::send(&inputs);
        }
    }
    swallow
}

unsafe extern "system" fn popup_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_SHOW => {
            let mut guard = STATE.lock().unwrap();
            let Some(s) = guard.as_mut() else {
                return LRESULT(0);
            };
            let (caret, line_h) = caret_or_cursor(GetForegroundWindow());
            let monitor = MonitorFromPoint(caret, MONITOR_DEFAULTTONEAREST);
            let (mut dx, mut dy) = (96, 96);
            let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
            s.dpi = dx.max(96);
            let w = scale(CELL_W, s.dpi) * s.shown.len() as i32 + scale(PAD, s.dpi) * 2;
            let h = scale(CELL_H, s.dpi) + scale(PAD, s.dpi) * 2;
            // Above the caret line, so the strip never covers what is being typed.
            let gap = scale(6, s.dpi);
            let y = caret.y - line_h.max(scale(16, s.dpi)) - gap - h;
            let pos = POINT {
                x: caret.x - w / 2,
                y: if y < 0 { caret.y + gap } else { y },
            };
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                pos.x,
                pos.y,
                w,
                h,
                SWP_SHOWWINDOW | SWP_NOACTIVATE,
            );
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
        WM_HIDE => {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            if let Some(s) = STATE.lock().unwrap().as_ref() {
                paint(s, dc);
            }
            let _ = EndPaint(hwnd, &ps);
        }
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}

unsafe fn paint(s: &State, dc: windows::Win32::Graphics::Gdi::HDC) {
    let d = |v| scale(v, s.dpi);
    let (cw, ch, pad) = (d(CELL_W), d(CELL_H), d(PAD));
    let w = cw * s.shown.len() as i32 + pad * 2;
    let h = ch + pad * 2;
    let mem = CreateCompatibleDC(Some(dc));
    let bmp = CreateCompatibleBitmap(dc, w, h);
    let old = SelectObject(mem, bmp.into());
    let full = RECT {
        left: 0,
        top: 0,
        right: w,
        bottom: h,
    };
    crate::ui::fill(mem, full, rgb(0, 0, 0));
    round_rect(mem, full, d(8), BG, Some(rgb(0x45, 0x45, 0x45)));
    SetBkMode(mem, TRANSPARENT);
    let glyphs = font(24, FW_NORMAL.0, w!("Segoe UI"), s.dpi);
    for (i, c) in s.shown.iter().enumerate() {
        let r = RECT {
            left: pad + cw * i as i32,
            top: pad,
            right: pad + cw * (i as i32 + 1),
            bottom: pad + ch,
        };
        let color = if i == s.index {
            round_rect(mem, r, d(6), ACCENT, None);
            ACCENT_TEXT
        } else {
            TEXT
        };
        draw_text(mem, glyphs, color, &c.to_string(), r, DT_CENTER | DT_VCENTER);
    }
    let _ = DeleteObject(glyphs.into());
    let _ = BitBlt(dc, 0, 0, w, h, Some(mem), 0, 0, SRCCOPY);
    SelectObject(mem, old);
    let _ = DeleteObject(bmp.into());
    let _ = DeleteDC(mem);
}

#[cfg(test)]
mod tests {
    use super::*;

    const E: u16 = 0x45;

    fn ev(vk: u16, down: bool, time: u32) -> KeyEvent {
        KeyEvent {
            vk,
            scan: 0,
            down,
            time,
        }
    }

    fn machine() -> Machine {
        Machine {
            delay_ms: 250,
            ..Default::default()
        }
    }

    #[test]
    fn upper_case_choices() {
        assert_eq!(choices(E, false)[1], 'é');
        assert_eq!(choices(E, true)[1], 'É');
        assert_eq!(choices(0x53, true)[0], 'ẞ');
        assert!(choices(0x42, false).is_empty(), "b has no accents");
        assert!(choices(0x31, false).is_empty(), "digits neither");
    }

    #[test]
    fn hold_space_space_release_commits_the_second_choice() {
        let mut m = machine();
        let no = Mods::default();
        assert_eq!(
            m.step(ev(E, true, 0), no),
            (false, Effect::None),
            "the letter is typed"
        );
        assert_eq!(
            m.step(ev(E, true, 100), no),
            (true, Effect::None),
            "repeats are swallowed"
        );
        assert_eq!(
            m.step(ev(keys::VK_SPACE, true, 400), no),
            (true, Effect::Show(choices(E, false), 0))
        );
        assert_eq!(m.step(ev(keys::VK_SPACE, false, 450), no), (true, Effect::None));
        assert_eq!(
            m.step(ev(keys::VK_SPACE, true, 500), no),
            (true, Effect::Select(1))
        );
        assert_eq!(m.step(ev(keys::VK_SPACE, false, 550), no), (true, Effect::None));
        assert_eq!(m.step(ev(E, false, 600), no), (false, Effect::Commit('é')));
        assert!(!m.open && m.held.is_none());
    }

    #[test]
    fn fast_typing_is_left_alone() {
        let mut m = machine();
        let no = Mods::default();
        m.step(ev(0x41, true, 0), no);
        // "a " typed quickly, the letter still down when Space goes down.
        assert_eq!(m.step(ev(keys::VK_SPACE, true, 80), no), (false, Effect::None));
        assert_eq!(m.step(ev(keys::VK_SPACE, false, 120), no), (false, Effect::None));
        assert_eq!(m.step(ev(0x41, false, 140), no), (false, Effect::None));
    }

    #[test]
    fn escape_and_shortcuts() {
        let mut m = machine();
        let no = Mods::default();
        m.step(ev(E, true, 0), no);
        m.step(ev(keys::VK_SPACE, true, 300), no);
        assert_eq!(
            m.step(ev(keys::VK_LEFT, true, 350), no),
            (true, Effect::Select(7)),
            "wraps"
        );
        assert_eq!(m.step(ev(keys::VK_ESCAPE, true, 400), no), (true, Effect::Hide));
        assert_eq!(
            m.step(ev(E, false, 500), no),
            (false, Effect::None),
            "keeps the plain e"
        );

        // Ctrl+E then Space is a shortcut, not an accent.
        let ctrl = Mods {
            command: true,
            ..Default::default()
        };
        m.step(ev(E, true, 1000), ctrl);
        assert_eq!(
            m.step(ev(keys::VK_SPACE, true, 1400), ctrl),
            (false, Effect::None)
        );
    }

    #[test]
    fn shift_or_caps_lock_give_capitals() {
        let mut m = machine();
        m.step(
            ev(E, true, 0),
            Mods {
                caps: true,
                ..Default::default()
            },
        );
        let (_, shown) = m.step(ev(keys::VK_SPACE, true, 300), Mods::default());
        assert_eq!(shown, Effect::Show(choices(E, true), 0));
    }
}
