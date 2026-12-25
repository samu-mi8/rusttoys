//! Quick Accent: hold a letter and tap `Space` to pick an accented version of it.
//!
//! Hold `e`, tap `Space`: a strip `è é ê ë … €` appears next to the text caret. More taps
//! of `Space` (or the arrow keys, `Shift+Space` backwards) move the choice; releasing the
//! letter replaces it with the chosen character. `Esc` keeps the plain letter.
//!
//! Punctuation keys offer symbols (`-` gives `– —`, `'` gives `« »`). They are found by
//! the character they type on the foreground window's layout, not by their position, so
//! `$` (`Shift+4`) or `?` work on US and Italian keyboards alike.
//!
//! `quick_accent.activation` picks what opens the strip: `Space` (the default), the
//! `Left`/`Right` arrows (`Right` starts on the first choice, `Left` on the last; `Space`
//! then types a normal space), or both.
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
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetForegroundWindow, GetWindowThreadProcessId,
    PostMessageW, RegisterClassExW, SetWindowPos, ShowWindow, CS_DROPSHADOW, HWND_TOPMOST, SWP_NOACTIVATE,
    SWP_SHOWWINDOW, SW_HIDE, WM_APP, WM_ERASEBKGND, WM_PAINT, WNDCLASSEXW, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use super::clipboard_history::caret_or_cursor;
use super::text_snippets::key_text;
use super::Module;
use crate::config::Config;
use crate::keys::{self, HookThread, KeyEvent};
use crate::ui::{draw_text, font, round_rect, theme};
use crate::util::{rgb, scale};

const CLASS: PCWSTR = w!("RustToysQuickAccent");
const WM_SHOW: u32 = WM_APP + 1;
const WM_HIDE: u32 = WM_APP + 2;
// Layout, in 96-DPI pixels.
const CELL_W: i32 = 40;
const CELL_H: i32 = 48;
const PAD: i32 = 6;

/// What a key offers: `(accented letters, symbols)`. Letters are listed most common (in
/// Western European languages) first and reordered by [`language_order`]; symbols always
/// come after them.
///
/// `key` is the lowercase letter of a letter key, or the character a symbol key types
/// with the current Shift state on the foreground layout (`$` is `Shift+4` on both the
/// US and the Italian layout, `?` is `Shift+/` on US and `Shift+'` on Italian).
fn variants(key: char) -> (&'static str, &'static str) {
    match key {
        'a' => ("àáâäãåæā", ""),
        'c' => ("çćč", "©"),
        'd' => ("ďð", ""),
        'e' => ("èéêëēėęě", "€"),
        'g' => ("ğ", ""),
        'i' => ("ìíîïīį", ""),
        'l' => ("łľ", ""),
        'n' => ("ñńň", ""),
        'o' => ("òóôöõøōœ", "°º"),
        'r' => ("ř", "®"),
        's' => ("ßšśş", ""),
        't' => ("ťþ", "™"),
        'u' => ("ùúûüūůű", ""),
        'x' => ("", "×"),
        'y' => ("ýÿ", ""),
        'z' => ("žźż", ""),
        // En dash, em dash, minus sign, non-breaking hyphen.
        '-' => ("", "–—−\u{2011}"),
        '\'' | '"' => ("", "«»“”‘’„"),
        '4' | '$' => ("", "€£¥¢"),
        '.' => ("", "…·•"),
        '?' => ("", "¿"),
        '!' => ("", "¡"),
        '/' => ("", "÷"),
        '<' => ("", "≤≥←→"),
        '>' => ("", "≥≤→←"),
        '=' => ("", "≠≈±"),
        _ => ("", ""),
    }
}

/// The letters a language uses most, in the order they come first in the strip.
/// Unknown languages (and `all`) keep the default order.
fn language_order(lang: &str) -> &'static str {
    match lang {
        "it" => "àèéìòùíóú",
        "fr" => "éèêëàâæçîïôœùûüÿ",
        "de" => "äöüß",
        "es" => "áéíóúñü",
        "pt" => "ãáâàçéêíõóôú",
        _ => "",
    }
}

fn is_letter_key(vk: u16) -> bool {
    (0x41..=0x5A).contains(&vk)
}

/// Keys whose character is looked up on the keyboard layout: digits and the OEM
/// punctuation keys (`VK_OEM_1`..`VK_OEM_3`, `VK_OEM_4`..`VK_OEM_8`, `VK_OEM_102`).
fn is_symbol_key(vk: u16) -> bool {
    matches!(vk, 0x30..=0x39 | 0xBA..=0xC0 | 0xDB..=0xDF | 0xE2)
}

/// The choices for a key, upper or lower case, with the letters `order` names first.
fn choices(key: char, upper: bool, order: &str) -> Vec<char> {
    let (letters, symbols) = variants(key);
    let first = order.chars().filter(|&c| letters.contains(c));
    let rest = letters.chars().filter(|&c| !order.contains(c));
    first
        .chain(rest)
        .chain(symbols.chars())
        .map(|c| match (upper, c) {
            (false, c) => c,
            (true, 'ß') => 'ẞ',
            (true, c) => c.to_uppercase().next().unwrap_or(c),
        })
        .collect()
}

/// What opens the strip while a letter is held (`quick_accent.activation`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum Activation {
    /// `Space` opens and moves; the arrows only move an open strip.
    #[default]
    Space,
    /// `Left`/`Right` open and move; `Space` types a space.
    LeftRight,
    /// Either.
    Both,
}

impl Activation {
    pub(crate) fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "left_right" | "arrows" => Self::LeftRight,
            "both" => Self::Both,
            _ => Self::Space,
        }
    }

    pub(crate) fn space(self) -> bool {
        self != Self::LeftRight
    }

    pub(crate) fn arrows(self) -> bool {
        self != Self::Space
    }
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
    /// The letter or symbol the key stands for (see [`variants`]).
    key: char,
    upper: bool,
    /// Shift was down when the key went down (`$`, `?`, capitals): it does not make
    /// `Space` go backwards then.
    shifted: bool,
    since: u32,
}

/// What Quick Accent does with each key, without any Windows calls: easy to test.
#[derive(Default)]
struct Machine {
    delay_ms: u32,
    activation: Activation,
    /// Letters to put first, from [`language_order`].
    order: &'static str,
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

    /// `(swallow, effect)` for one key event. `key` is what a key going down stands for
    /// (its letter, or the symbol it types), `None` for keys Quick Accent ignores.
    fn step(&mut self, e: KeyEvent, key: Option<char>, mods: Mods) -> (bool, Effect) {
        if e.down && self.held.is_some_and(|h| h.vk == e.vk) {
            return (true, Effect::None); // auto-repeat of the held key
        }
        let trigger = key.filter(|&c| variants(c) != ("", ""));
        match (e.vk, e.down) {
            (vk, true) if trigger.is_some() => {
                let effect = self.reset();
                if !mods.command {
                    self.held = Some(Held {
                        vk,
                        key: trigger.unwrap(),
                        // Symbols already are what Shift made of the key.
                        upper: is_letter_key(vk) && mods.shift != mods.caps,
                        shifted: mods.shift,
                        since: e.time,
                    });
                }
                (false, effect)
            }
            (vk, false) if self.held.is_some_and(|h| h.vk == vk) => {
                let effect = if self.open && !self.cancelled {
                    let held = self.held.unwrap();
                    let chosen = choices(held.key, held.upper, self.order)[self.index];
                    self.open = false; // the commit hides the strip
                    Effect::Commit(chosen)
                } else {
                    Effect::None
                };
                let hide = self.reset();
                (false, if effect == Effect::None { hide } else { effect })
            }
            (keys::VK_SPACE, true) if self.activation.space() && self.choosing() => {
                let (swallow, effect) = if self.open {
                    let back = mods.shift && !self.held.is_some_and(|h| h.shifted);
                    (true, self.advance(if back { -1 } else { 1 }))
                } else {
                    self.open_strip(e, false)
                };
                // The release of a swallowed press goes too.
                self.space_down = swallow;
                (swallow, effect)
            }
            (keys::VK_SPACE, false) if self.space_down => {
                self.space_down = false;
                (true, Effect::None)
            }
            (keys::VK_LEFT, true) if self.open => (true, self.advance(-1)),
            (keys::VK_RIGHT, true) if self.open => (true, self.advance(1)),
            (keys::VK_LEFT | keys::VK_RIGHT, true) if self.activation.arrows() && self.choosing() => {
                self.open_strip(e, e.vk == keys::VK_LEFT)
            }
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

    /// A key is held and `Esc` has not been pressed: an activation key may choose.
    fn choosing(&self) -> bool {
        self.held.is_some() && !self.cancelled
    }

    /// Opens the strip for the held key, on its last choice if `last` (`Left`). Before
    /// `delay_ms` the activation key is just typing: it goes through and ends the hold.
    fn open_strip(&mut self, e: KeyEvent, last: bool) -> (bool, Effect) {
        let Some(held) = self.held else {
            return (false, Effect::None);
        };
        if e.time.wrapping_sub(held.since) < self.delay_ms {
            return (false, self.reset()); // typing fast, not choosing
        }
        let list = choices(held.key, held.upper, self.order);
        self.open = true;
        self.count = list.len();
        self.index = if last { self.count.saturating_sub(1) } else { 0 };
        (true, Effect::Show(list, self.index))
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
        "Hold a letter and tap Space (or an arrow) to type à é ñ ö ß, or a symbol key for – « € …"
    }
    fn glyph(&self) -> char {
        '\u{E8D2}' // Font
    }
    fn default_enabled(&self) -> bool {
        false // changes how held letters behave: opt in
    }
    fn default_options(&self, cfg: &mut Config) {
        cfg.set_default("quick_accent.delay_ms", 250);
        cfg.set_default("quick_accent.language", "it");
        cfg.set_default("quick_accent.activation", "space");
    }
    fn options(&self) -> &'static [crate::modules::OptionSpec] {
        use crate::modules::OptionSpec as O;
        const OPTIONS: &[O] = &[
            O::int(
                "delay_ms",
                "Delay",
                "Milliseconds a letter is held before the strip can open",
                0,
                2000,
                50,
            ),
            O::choice(
                "language",
                "Language",
                "Its accented letters come first in the strip",
                &[
                    ("it", "Italian"),
                    ("fr", "French"),
                    ("de", "German"),
                    ("es", "Spanish"),
                    ("pt", "Portuguese"),
                    ("all", "All (default order)"),
                ],
            ),
            O::choice(
                "activation",
                "Activation key",
                "What opens the strip while a letter is held",
                &[
                    ("space", "Space"),
                    ("left_right", "Left / Right arrows"),
                    ("both", "Space or arrows"),
                ],
            ),
        ];
        OPTIONS
    }
    fn enable(&mut self, cfg: &Config) {
        let delay_ms = cfg.usize("quick_accent.delay_ms", 250).min(2000) as u32;
        let order = language_order(&cfg.str("quick_accent.language", "it").to_ascii_lowercase());
        let activation = Activation::parse(&cfg.str("quick_accent.activation", "space"));
        self.hook = HookThread::start(on_key, move || setup(delay_ms, activation, order), teardown);
    }
    fn disable(&mut self) {
        self.hook = None;
    }
}

fn setup(delay_ms: u32, activation: Activation, order: &'static str) {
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
                activation,
                order,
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
    let key = if !e.down || mods.command {
        None
    } else if is_letter_key(e.vk) {
        Some((e.vk as u8).to_ascii_lowercase() as char)
    } else if is_symbol_key(e.vk) {
        // What the key types on the foreground window's layout; dead keys (US
        // International quotes) type nothing yet and are left alone.
        let thread = unsafe { GetWindowThreadProcessId(GetForegroundWindow(), None) };
        let text = key_text(e, thread);
        let mut chars = text.chars();
        chars.next().filter(|_| chars.next().is_none())
    } else {
        None
    };
    let (swallow, effect) = s.machine.step(e, key, mods);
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
    let t = theme();
    crate::ui::fill(mem, full, rgb(0, 0, 0));
    round_rect(mem, full, d(8), t.bg, Some(t.border));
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
            round_rect(mem, r, d(6), t.accent, None);
            t.accent_text
        } else {
            t.text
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

    /// A step for a letter key or a key that types nothing special.
    fn step(m: &mut Machine, e: KeyEvent, mods: Mods) -> (bool, Effect) {
        let key = (e.down && is_letter_key(e.vk)).then(|| (e.vk as u8).to_ascii_lowercase() as char);
        m.step(e, key, mods)
    }

    #[test]
    fn upper_case_choices() {
        assert_eq!(choices('e', false, "")[1], 'é');
        assert_eq!(choices('e', true, "")[1], 'É');
        assert_eq!(choices('s', true, "")[0], 'ẞ');
        assert!(choices('b', false, "").is_empty(), "b has no accents");
        assert!(choices('1', false, "").is_empty(), "1 neither");
        assert_eq!(
            choices('e', true, "").last(),
            Some(&'€'),
            "symbols stay as they are"
        );
    }

    #[test]
    fn symbols_follow_the_letters() {
        assert_eq!(choices('e', false, ""), "èéêëēėęě€".chars().collect::<Vec<_>>());
        assert_eq!(choices('o', false, "")[8..], ['°', 'º']);
        assert_eq!(choices('x', false, ""), ['×']);
        assert_eq!(choices('$', false, ""), choices('4', false, ""));
        assert_eq!(choices('-', false, "")[..2], ['–', '—']);
        assert_eq!(choices('"', false, "")[0], '«');
        assert_eq!(choices('>', false, "")[0], '≥');
    }

    #[test]
    fn language_puts_its_letters_first() {
        let first = |key, lang| choices(key, false, language_order(lang))[0];
        assert_eq!(first('a', "it"), 'à');
        assert_eq!(first('a', "de"), 'ä');
        assert_eq!(first('a', "es"), 'á');
        assert_eq!(first('a', "pt"), 'ã');
        assert_eq!(first('e', "fr"), 'é');
        assert_eq!(first('e', "it"), 'è');
        assert_eq!(first('o', "es"), 'ó');
        assert_eq!(first('s', "de"), 'ß');
        assert_eq!(
            choices('a', false, language_order("pt")),
            "ãáâàäåæā".chars().collect::<Vec<_>>(),
            "the rest keeps its order"
        );
        assert_eq!(
            choices('e', false, language_order("all")),
            choices('e', false, ""),
            "all keeps the default order"
        );
        for lang in ["it", "fr", "de", "es", "pt", "all"] {
            for key in "acdegilnorstuxyz".chars() {
                let mut got = choices(key, false, language_order(lang));
                let mut all = choices(key, false, "");
                got.sort();
                all.sort();
                assert_eq!(got, all, "{lang} only reorders {key}");
            }
        }
    }

    #[test]
    fn symbol_key_with_shift_held() {
        // Shift+4 is `$` on US and Italian layouts; Shift stays down while choosing.
        let mut m = machine();
        let shift = Mods {
            shift: true,
            ..Default::default()
        };
        assert_eq!(m.step(ev(0x34, true, 0), Some('$'), shift), (false, Effect::None));
        assert_eq!(
            m.step(ev(0x34, true, 50), Some('$'), shift),
            (true, Effect::None),
            "repeats are swallowed"
        );
        assert_eq!(
            m.step(ev(keys::VK_SPACE, true, 400), None, shift),
            (true, Effect::Show("€£¥¢".chars().collect(), 0))
        );
        assert_eq!(
            m.step(ev(keys::VK_SPACE, true, 500), None, shift),
            (true, Effect::Select(1)),
            "Shift held for the key does not go backwards"
        );
        assert_eq!(m.step(ev(0x10, false, 550), None, Mods::default()).0, false);
        assert_eq!(
            m.step(ev(0x34, false, 600), None, Mods::default()),
            (false, Effect::Commit('£'))
        );
    }

    #[test]
    fn keys_without_symbols_are_ignored() {
        let mut m = machine();
        let no = Mods::default();
        m.step(ev(0x31, true, 0), Some('1'), no);
        assert!(m.held.is_none());
        assert_eq!(
            m.step(ev(keys::VK_SPACE, true, 400), None, no),
            (false, Effect::None)
        );
    }

    #[test]
    fn hold_space_space_release_commits_the_second_choice() {
        let mut m = machine();
        let no = Mods::default();
        assert_eq!(
            step(&mut m, ev(E, true, 0), no),
            (false, Effect::None),
            "the letter is typed"
        );
        assert_eq!(
            step(&mut m, ev(E, true, 100), no),
            (true, Effect::None),
            "repeats are swallowed"
        );
        assert_eq!(
            step(&mut m, ev(keys::VK_SPACE, true, 400), no),
            (true, Effect::Show(choices('e', false, ""), 0))
        );
        assert_eq!(
            step(&mut m, ev(keys::VK_SPACE, false, 450), no),
            (true, Effect::None)
        );
        assert_eq!(
            step(&mut m, ev(keys::VK_SPACE, true, 500), no),
            (true, Effect::Select(1))
        );
        assert_eq!(
            step(&mut m, ev(keys::VK_SPACE, false, 550), no),
            (true, Effect::None)
        );
        assert_eq!(step(&mut m, ev(E, false, 600), no), (false, Effect::Commit('é')));
        assert!(!m.open && m.held.is_none());
    }

    #[test]
    fn fast_typing_is_left_alone() {
        let mut m = machine();
        let no = Mods::default();
        step(&mut m, ev(0x41, true, 0), no);
        // "a " typed quickly, the letter still down when Space goes down.
        assert_eq!(
            step(&mut m, ev(keys::VK_SPACE, true, 80), no),
            (false, Effect::None)
        );
        assert_eq!(
            step(&mut m, ev(keys::VK_SPACE, false, 120), no),
            (false, Effect::None)
        );
        assert_eq!(step(&mut m, ev(0x41, false, 140), no), (false, Effect::None));
    }

    #[test]
    fn escape_and_shortcuts() {
        let mut m = machine();
        let no = Mods::default();
        step(&mut m, ev(E, true, 0), no);
        step(&mut m, ev(keys::VK_SPACE, true, 300), no);
        assert_eq!(
            step(&mut m, ev(keys::VK_LEFT, true, 350), no),
            (true, Effect::Select(8)),
            "wraps"
        );
        assert_eq!(
            step(&mut m, ev(keys::VK_ESCAPE, true, 400), no),
            (true, Effect::Hide)
        );
        assert_eq!(
            step(&mut m, ev(E, false, 500), no),
            (false, Effect::None),
            "keeps the plain e"
        );

        // Ctrl+E then Space is a shortcut, not an accent.
        let ctrl = Mods {
            command: true,
            ..Default::default()
        };
        step(&mut m, ev(E, true, 1000), ctrl);
        assert_eq!(
            step(&mut m, ev(keys::VK_SPACE, true, 1400), ctrl),
            (false, Effect::None)
        );
    }

    fn machine_with(activation: Activation) -> Machine {
        Machine {
            activation,
            ..machine()
        }
    }

    #[test]
    fn activation_option_values() {
        assert_eq!(Activation::parse("space"), Activation::Space);
        assert_eq!(Activation::parse("Left_Right"), Activation::LeftRight);
        assert_eq!(Activation::parse(" both "), Activation::Both);
        assert_eq!(Activation::parse("nonsense"), Activation::Space, "falls back");
        assert_eq!(Activation::default(), Activation::Space);
    }

    #[test]
    fn space_mode_arrows_do_not_open() {
        let mut m = machine_with(Activation::Space);
        let no = Mods::default();
        step(&mut m, ev(E, true, 0), no);
        assert_eq!(
            step(&mut m, ev(keys::VK_RIGHT, true, 400), no),
            (false, Effect::None),
            "the arrow moves the caret"
        );
        assert!(m.held.is_none(), "and ends the hold");
        assert_eq!(step(&mut m, ev(E, false, 500), no), (false, Effect::None));
    }

    #[test]
    fn left_right_mode_opens_with_the_arrows() {
        let mut m = machine_with(Activation::LeftRight);
        let no = Mods::default();
        let all = choices('e', false, "");
        let last = all.len() - 1;
        step(&mut m, ev(E, true, 0), no);
        assert_eq!(
            step(&mut m, ev(keys::VK_RIGHT, true, 400), no),
            (true, Effect::Show(all.clone(), 0)),
            "Right starts on the first choice"
        );
        assert_eq!(
            step(&mut m, ev(keys::VK_RIGHT, false, 420), no),
            (false, Effect::None)
        );
        assert_eq!(
            step(&mut m, ev(keys::VK_RIGHT, true, 450), no),
            (true, Effect::Select(1))
        );
        assert_eq!(
            step(&mut m, ev(keys::VK_LEFT, true, 500), no),
            (true, Effect::Select(0))
        );
        assert_eq!(step(&mut m, ev(E, false, 600), no), (false, Effect::Commit('è')));

        // Left opens on the last choice.
        step(&mut m, ev(E, true, 1000), no);
        assert_eq!(
            step(&mut m, ev(keys::VK_LEFT, true, 1400), no),
            (true, Effect::Show(all.clone(), last))
        );
        assert_eq!(step(&mut m, ev(E, false, 1500), no), (false, Effect::Commit('€')));
    }

    #[test]
    fn left_right_mode_space_types_a_space() {
        let mut m = machine_with(Activation::LeftRight);
        let no = Mods::default();
        step(&mut m, ev(E, true, 0), no);
        assert_eq!(
            step(&mut m, ev(keys::VK_SPACE, true, 400), no),
            (false, Effect::None),
            "a held letter and Space: just a space"
        );
        assert_eq!(
            step(&mut m, ev(keys::VK_SPACE, false, 450), no),
            (false, Effect::None)
        );
        assert_eq!(
            step(&mut m, ev(E, false, 500), no),
            (false, Effect::None),
            "nothing replaced"
        );

        // With the strip open, Space closes it and is typed: the letter stays.
        step(&mut m, ev(E, true, 1000), no);
        step(&mut m, ev(keys::VK_RIGHT, true, 1400), no);
        assert_eq!(
            step(&mut m, ev(keys::VK_SPACE, true, 1450), no),
            (false, Effect::Hide)
        );
        assert_eq!(step(&mut m, ev(E, false, 1500), no), (false, Effect::None));
    }

    #[test]
    fn left_right_mode_respects_the_delay() {
        let mut m = machine_with(Activation::LeftRight);
        let no = Mods::default();
        step(&mut m, ev(E, true, 0), no);
        assert_eq!(
            step(&mut m, ev(E, true, 30), no),
            (true, Effect::None),
            "no auto-repeat"
        );
        assert_eq!(
            step(&mut m, ev(keys::VK_LEFT, true, 100), no),
            (false, Effect::None),
            "an arrow right after the letter moves the caret"
        );
        assert!(m.held.is_none());
        assert_eq!(
            step(&mut m, ev(keys::VK_LEFT, true, 400), no),
            (false, Effect::None),
            "and the hold is over"
        );
        assert_eq!(step(&mut m, ev(E, false, 500), no), (false, Effect::None));
    }

    #[test]
    fn both_mode_takes_either_key() {
        let no = Mods::default();
        let mut m = machine_with(Activation::Both);
        step(&mut m, ev(E, true, 0), no);
        assert_eq!(
            step(&mut m, ev(keys::VK_SPACE, true, 400), no),
            (true, Effect::Show(choices('e', false, ""), 0))
        );
        assert_eq!(
            step(&mut m, ev(keys::VK_RIGHT, true, 450), no),
            (true, Effect::Select(1))
        );
        assert_eq!(
            step(&mut m, ev(keys::VK_SPACE, false, 460), no),
            (true, Effect::None),
            "the swallowed Space's release goes too"
        );
        assert_eq!(
            step(&mut m, ev(keys::VK_SPACE, true, 500), no),
            (true, Effect::Select(2))
        );
        assert_eq!(step(&mut m, ev(E, false, 600), no), (false, Effect::Commit('ê')));

        step(&mut m, ev(E, true, 1000), no);
        assert_eq!(
            step(&mut m, ev(keys::VK_LEFT, true, 1400), no).0,
            true,
            "or an arrow"
        );
        assert!(m.open);

        // Fast typing stays fast in this mode too.
        let mut m = machine_with(Activation::Both);
        step(&mut m, ev(E, true, 0), no);
        assert_eq!(
            step(&mut m, ev(keys::VK_SPACE, true, 60), no),
            (false, Effect::None)
        );
        assert_eq!(step(&mut m, ev(E, false, 90), no), (false, Effect::None));
    }

    #[test]
    fn escape_then_arrow_keeps_the_letter() {
        let mut m = machine_with(Activation::LeftRight);
        let no = Mods::default();
        step(&mut m, ev(E, true, 0), no);
        step(&mut m, ev(keys::VK_RIGHT, true, 400), no);
        assert_eq!(
            step(&mut m, ev(keys::VK_ESCAPE, true, 450), no),
            (true, Effect::Hide)
        );
        assert_eq!(
            step(&mut m, ev(keys::VK_RIGHT, true, 500), no),
            (false, Effect::None),
            "cancelled: the arrow is an arrow again"
        );
        assert_eq!(step(&mut m, ev(E, false, 600), no), (false, Effect::None));
    }

    #[test]
    fn shift_or_caps_lock_give_capitals() {
        let mut m = machine();
        step(
            &mut m,
            ev(E, true, 0),
            Mods {
                caps: true,
                ..Default::default()
            },
        );
        let (_, shown) = step(&mut m, ev(keys::VK_SPACE, true, 300), Mods::default());
        assert_eq!(shown, Effect::Show(choices('e', true, ""), 0));
    }
}
