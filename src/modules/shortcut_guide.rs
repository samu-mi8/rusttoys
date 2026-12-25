//! Shortcut Guide: hold the Windows key for a moment and an overlay lists the RustToys
//! hotkeys and the most useful Windows shortcuts.
//!
//! Detection is a low-level keyboard hook on a thread of its own ([`HookThread`]) that
//! exists only while the module is on. It only looks at `LWin`/`RWin`: a press starts a
//! one-shot timer (`shortcut_guide.delay_ms`, 900 ms); any other key, or the release,
//! cancels it. When the timer fires with `Win` still held alone, the overlay appears on
//! the monitor of the foreground window. Releasing `Win`, pressing any other key or
//! clicking hides it. Keys are never swallowed, so `Win+E` pressed while the guide is up
//! still opens Explorer; the one exception is the release of `Win` that closes the guide,
//! which is replayed after a dummy key so that the Start menu does not open as well.
//!
//! The RustToys part is built live, at every show, from the host's module list: the host
//! answers [`crate::WM_APP_SHORTCUT_GUIDE`] by calling [`show`] with its slots, so the
//! guide always shows the enabled modules and the hotkeys currently in `config.ini`.
//!
//! The overlay is one layered window with per-pixel alpha (created hidden when the module is
//! switched on, on the UI thread). Its picture is drawn once per show into a DIB, handed
//! to `UpdateLayeredWindow` and freed at once: nothing is kept or redrawn while it is up.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::Mutex;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GdiFlush, GetMonitorInfoW,
    MonitorFromWindow, SelectObject, SetBkMode, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_RIGHT, DT_VCENTER,
    FW_NORMAL, FW_SEMIBOLD, HDC, HFONT, MONITORINFO, MONITOR_DEFAULTTONEAREST, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetForegroundWindow, KillTimer, PostMessageW,
    RegisterClassExW, SetForegroundWindow, SetTimer, SetWindowPos, ShowWindow, UpdateLayeredWindow,
    HWND_TOPMOST, MA_NOACTIVATE, SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE, ULW_ALPHA, WM_ACTIVATE, WM_APP,
    WM_KEYDOWN, WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_MOUSEACTIVATE, WM_RBUTTONDOWN, WM_SYSKEYDOWN, WNDCLASSEXW,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use super::quick_accent::Activation;
use super::Module;
use crate::config::Config;
use crate::keys::{self, HookThread, KeyEvent, VK_LWIN, VK_RWIN};
use crate::ui::{draw_text, fill, font, round_rect, text_width, theme};
use crate::util::scale;

const ID: &str = "shortcut_guide";
const CLASS: PCWSTR = w!("RustToysShortcutGuide");
const WM_HIDE: u32 = WM_APP + 1;
const DEFAULT_DELAY_MS: usize = 900;
/// An unassigned virtual key, sent between `Win` down and up so the shell does not take
/// the release for a "Win tapped alone" and open the Start menu.
const VK_DUMMY: u16 = 0xFF;
/// Darkness of the monitor around the panel (0-255).
const DIM_ALPHA: u32 = 120;
/// Opacity of the panel: a hint of the desktop shows through.
const PANEL_ALPHA: u32 = 242;

// Layout, in 96-DPI pixels.
const MARGIN: i32 = 28;
const TITLE_H: i32 = 52;
const GAP: i32 = 14;
const CARD_PAD: i32 = 12;
const HEAD_H: i32 = 30;
const ROW_H: i32 = 30;
const CAP_H: i32 = 22;
const CAP_PAD: i32 = 7;
const CAP_GAP: i32 = 4;
const GLYPH_W: i32 = 26;
const LABEL_GAP: i32 = 16;
const COL_MIN: i32 = 280;
const COL_MAX: i32 = 440;
const RADIUS: i32 = 10;
/// Smallest share of the monitor's DPI the content may shrink to before it is clipped.
const SCALES: [u32; 6] = [100, 90, 80, 72, 64, 56];

// ---------------------------------------------------------------------------
// Module

#[derive(Default)]
pub struct ShortcutGuide {
    hook: Option<HookThread>,
}

/// Options other modules own that the usage hints mention, read when switched on.
#[derive(Clone, Debug, PartialEq)]
struct Hints {
    snippet_prefix: String,
    zone_move_hotkeys: bool,
    /// `quick_accent.activation`: which key opens the accent strip.
    accent_activation: Activation,
    /// `crop_and_lock.reparent_hotkey` (empty: off).
    reparent_hotkey: String,
}

impl Default for Hints {
    fn default() -> Self {
        Self {
            snippet_prefix: ";".into(),
            zone_move_hotkeys: true,
            accent_activation: Activation::Space,
            reparent_hotkey: crate::modules::crop_and_lock::DEFAULT_REPARENT_HOTKEY.into(),
        }
    }
}

static HINTS: Mutex<Option<Hints>> = Mutex::new(None);
/// The overlay window (0 while the module is off).
static OVERLAY: AtomicIsize = AtomicIsize::new(0);

impl Module for ShortcutGuide {
    fn id(&self) -> &'static str {
        ID
    }
    fn name(&self) -> &'static str {
        "Shortcut Guide"
    }
    fn description(&self) -> &'static str {
        "Hold the Windows key to see the RustToys hotkeys and the most useful Windows shortcuts"
    }
    fn glyph(&self) -> char {
        '\u{E765}' // Keyboard
    }
    fn default_options(&self, cfg: &mut Config) {
        cfg.set_default("shortcut_guide.delay_ms", DEFAULT_DELAY_MS);
    }
    fn options(&self) -> &'static [crate::modules::OptionSpec] {
        use crate::modules::OptionSpec as O;
        const OPTIONS: &[O] = &[O::int(
            "delay_ms",
            "Delay",
            "Milliseconds the Windows key is held before the guide shows",
            200,
            5000,
            100,
        )];
        OPTIONS
    }
    fn enable(&mut self, cfg: &Config) {
        let delay = cfg
            .usize("shortcut_guide.delay_ms", DEFAULT_DELAY_MS)
            .clamp(200, 5000) as u32;
        *HINTS.lock().unwrap() = Some(Hints {
            snippet_prefix: cfg.str("text_snippets.prefix", ";"),
            zone_move_hotkeys: cfg.bool("window_layouts.move_hotkeys", true),
            accent_activation: Activation::parse(&cfg.str("quick_accent.activation", "space")),
            reparent_hotkey: cfg.str(
                "crop_and_lock.reparent_hotkey",
                crate::modules::crop_and_lock::DEFAULT_REPARENT_HOTKEY,
            ),
        });
        create_overlay();
        self.hook = HookThread::start(on_key, move || setup(delay), teardown);
    }
    fn disable(&mut self) {
        self.hook = None;
        let hwnd = OVERLAY.swap(0, Ordering::Relaxed);
        if hwnd != 0 {
            unsafe {
                let _ = DestroyWindow(HWND(hwnd as *mut _));
            }
        }
    }
    /// `--run shortcut_guide` or the tray: the guide stays up until a key or a click.
    fn activate(&mut self) {
        request_show(true);
    }
    fn in_tray(&self) -> bool {
        true
    }
    fn tray_action(&self) -> bool {
        true
    }
}

/// Asks the host for its module list; it answers by calling [`show`] on the UI thread.
/// Callable from any thread.
fn request_show(sticky: bool) {
    let host = crate::HOST_HWND.load(Ordering::Relaxed);
    if host != 0 {
        unsafe {
            let _ = PostMessageW(
                Some(HWND(host as *mut _)),
                crate::WM_APP_SHORTCUT_GUIDE,
                WPARAM(sticky as usize),
                LPARAM(0),
            );
        }
    }
}

/// Hides the overlay. Callable from any thread: the message is queued behind a show
/// request still waiting on the UI thread, so a quick release never leaves it up.
fn request_hide() {
    let hwnd = OVERLAY.load(Ordering::Relaxed);
    if hwnd != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_HIDE, WPARAM(0), LPARAM(0));
        }
    }
}

// ---------------------------------------------------------------------------
// The Win-hold state machine (no Win32: unit tested)

#[derive(Clone, Copy, Debug, PartialEq)]
enum Effect {
    None,
    /// (Re)start the one-shot delay timer.
    StartTimer,
    CancelTimer,
    Show,
    Hide,
    /// Hide, and replace this `Win` release by dummy key + release (no Start menu).
    HideMasked,
}

#[derive(Default)]
struct WinHold {
    /// The Windows key held down alone so far, if any.
    held: Option<u16>,
    /// Another key went down while `held`: the user is typing a shortcut.
    other: bool,
    timer: bool,
    shown: bool,
}

fn is_win(vk: u16) -> bool {
    vk == VK_LWIN || vk == VK_RWIN
}

impl WinHold {
    /// One key event. `is_down` tells whether a key was down before this event (the
    /// asynchronous key state, which the hook sees before it is updated): it tells an
    /// auto-repeat from a new press, and notices a release the hook never saw (`Win+L`
    /// goes to the secure desktop, whose keys hooks do not get).
    fn key(&mut self, vk: u16, down: bool, is_down: impl Fn(u16) -> bool) -> Effect {
        if down && self.held.is_some_and(|h| !is_down(h)) {
            self.held = None;
            self.other = false;
        }
        if !down {
            if self.held != Some(vk) {
                return Effect::None;
            }
            self.held = None;
            self.other = false;
            return if self.shown {
                self.shown = false;
                Effect::HideMasked
            } else {
                self.cancel()
            };
        }
        if is_win(vk) && self.held == Some(vk) {
            return Effect::None; // auto-repeat
        }
        if is_win(vk) && self.held.is_none() {
            self.held = Some(vk);
            self.other = false;
            if self.shown {
                // Still up from a release the hook missed: this press closes it.
                self.shown = false;
                self.timer = false;
                return Effect::Hide;
            }
            self.timer = true;
            return Effect::StartTimer;
        }
        // Any other key (or the other Windows key): a shortcut, not a look at the guide.
        if self.held.is_some() {
            self.other = true;
        }
        if self.shown {
            self.shown = false;
            self.timer = false;
            Effect::Hide
        } else {
            self.cancel()
        }
    }

    fn cancel(&mut self) -> Effect {
        if std::mem::take(&mut self.timer) {
            Effect::CancelTimer
        } else {
            Effect::None
        }
    }

    /// The delay is over.
    fn elapsed(&mut self) -> Effect {
        if !std::mem::take(&mut self.timer) || self.held.is_none() || self.other {
            return Effect::None;
        }
        self.shown = true;
        Effect::Show
    }
}

// ---------------------------------------------------------------------------
// Hook thread

struct HookState {
    machine: WinHold,
    delay: u32,
    timer: usize,
}

static HOOK: Mutex<Option<HookState>> = Mutex::new(None);

fn setup(delay: u32) {
    *HOOK.lock().unwrap() = Some(HookState {
        machine: WinHold::default(),
        delay,
        timer: 0,
    });
}

fn teardown() {
    if let Some(s) = HOOK.lock().unwrap().take() {
        kill_timer(s.timer);
    }
}

fn kill_timer(id: usize) {
    if id != 0 {
        unsafe {
            let _ = KillTimer(None, id);
        }
    }
}

fn on_key(e: KeyEvent) -> bool {
    let Ok(mut guard) = HOOK.try_lock() else {
        return false;
    };
    let Some(s) = guard.as_mut() else { return false };
    match s.machine.key(e.vk, e.down, keys::is_down) {
        Effect::None | Effect::Show => {}
        Effect::StartTimer => {
            kill_timer(s.timer);
            // A thread timer: it fires through the hook thread's message loop.
            s.timer = unsafe { SetTimer(None, 0, s.delay, Some(on_timer)) };
        }
        Effect::CancelTimer => kill_timer(std::mem::take(&mut s.timer)),
        Effect::Hide => request_hide(),
        Effect::HideMasked => {
            request_hide();
            keys::send(&[
                keys::key(VK_DUMMY, true),
                keys::key(VK_DUMMY, false),
                keys::key(e.vk, false),
            ]);
            return true;
        }
    }
    false
}

unsafe extern "system" fn on_timer(_hwnd: HWND, _msg: u32, id: usize, _time: u32) {
    kill_timer(id);
    let mut guard = HOOK.lock().unwrap();
    let Some(s) = guard.as_mut() else { return };
    if s.timer == id {
        s.timer = 0;
    }
    if s.machine.elapsed() == Effect::Show {
        request_show(false);
    }
}

// ---------------------------------------------------------------------------
// Content (pure)

/// One enabled module, as the host knows it when the guide opens.
#[derive(Clone, Debug, PartialEq)]
pub struct ModuleInfo {
    pub id: &'static str,
    pub name: &'static str,
    pub glyph: char,
    /// The hotkey in `config.ini`, `None` for modules without one.
    pub hotkey: Option<String>,
    /// Registered fine (not taken by another program, not invalid).
    pub active: bool,
}

#[derive(Clone, Debug, PartialEq)]
enum Key {
    /// Drawn as a keycap.
    Cap(String),
    /// Plain words between keycaps ("hold a letter", "drag").
    Word(String),
}

#[derive(Clone, Debug, PartialEq)]
struct Row {
    glyph: Option<char>,
    label: String,
    keys: Vec<Key>,
    /// The hotkey is not working (taken or invalid).
    warn: bool,
}

#[derive(Clone, Debug, PartialEq)]
struct Section {
    title: &'static str,
    glyph: char,
    rows: Vec<Row>,
}

/// Keycaps for a hotkey written as in `config.ini` (`Win+Shift+Backquote`).
fn caps(hotkey: &str) -> Vec<Key> {
    hotkey
        .split('+')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| {
            Key::Cap(match p.to_ascii_lowercase().as_str() {
                "backquote" => "`".into(),
                "control" => "Ctrl".into(),
                "escape" => "Esc".into(),
                "return" => "Enter".into(),
                "super" => "Win".into(),
                _ if p.chars().count() == 1 => p.to_uppercase(),
                _ => p.to_string(),
            })
        })
        .collect()
}

fn word(s: &str) -> Key {
    Key::Word(s.into())
}

/// A section of Windows shortcuts: title, glyph, and `(label, keys)` rows.
type WindowsSection = (&'static str, char, &'static [(&'static str, &'static str)]);

/// The Windows shortcuts worth knowing, by section.
const WINDOWS: [WindowsSection; 4] = [
    (
        "Windows",
        '\u{E80F}', // Home
        &[
            ("Start menu", "Win"),
            ("File Explorer", "Win+E"),
            ("Search", "Win+S"),
            ("Run", "Win+R"),
            ("Settings", "Win+I"),
            ("Quick Link menu", "Win+X"),
            ("Quick settings", "Win+A"),
            ("Notifications", "Win+N"),
            ("Lock the PC", "Win+L"),
            ("Task Manager", "Ctrl+Shift+Esc"),
        ],
    ),
    (
        "Windows and apps",
        '\u{E8A7}', // Open in new window
        &[
            ("Switch apps", "Alt+Tab"),
            ("Task view", "Win+Tab"),
            ("Show the desktop", "Win+D"),
            ("Open taskbar app 1-9", "Win+1…9"),
            ("Maximize", "Win+↑"),
            ("Minimize or restore", "Win+↓"),
            ("Snap left or right", "Win+← →"),
            ("Snap layouts", "Win+Z"),
            ("Move to the other monitor", "Win+Shift+← →"),
            ("Minimize the others", "Win+Home"),
            ("Close the window", "Alt+F4"),
        ],
    ),
    (
        "Virtual desktops",
        '\u{E7C4}', // Task view
        &[
            ("New desktop", "Win+Ctrl+D"),
            ("Previous or next desktop", "Win+Ctrl+← →"),
            ("Close this desktop", "Win+Ctrl+F4"),
        ],
    ),
    (
        "Text and capture",
        '\u{E8C8}', // Copy
        &[
            ("Clipboard history", "Win+V"),
            ("Emoji and symbols", "Win+."),
            ("Screenshot of an area", "Win+Shift+S"),
            ("Screenshot to a file", "Win+PrtScn"),
            ("Voice typing", "Win+H"),
            ("Switch input language", "Win+Space"),
        ],
    ),
];

/// Every section of the guide: RustToys first (left), then Windows.
fn sections(modules: &[ModuleInfo], hints: &Hints) -> Vec<Section> {
    let mut rows: Vec<Row> = modules
        .iter()
        .filter(|m| m.id != ID)
        .filter_map(|m| {
            let hotkey = m.hotkey.as_deref().filter(|h| !h.trim().is_empty())?;
            Some(Row {
                glyph: Some(m.glyph),
                label: if m.active {
                    m.name.to_string()
                } else {
                    format!("{} (not active)", m.name)
                },
                keys: caps(hotkey),
                warn: !m.active,
            })
        })
        .collect();
    let hint = |m: &ModuleInfo, label: &str, keys: Vec<Key>| Row {
        glyph: Some(m.glyph),
        label: label.to_string(),
        keys,
        warn: false,
    };
    for m in modules {
        match m.id {
            "quick_accent" => {
                let mut keys = vec![word("hold a letter")];
                let a = hints.accent_activation;
                if a.space() {
                    keys.push(Key::Cap("Space".into()));
                }
                if a.space() && a.arrows() {
                    keys.push(word("or"));
                }
                if a.arrows() {
                    keys.push(Key::Cap("← →".into()));
                }
                rows.push(hint(m, "Accented letters", keys));
            }
            "crop_and_lock" if !hints.reparent_hotkey.trim().is_empty() => {
                rows.push(hint(m, "Crop the real window", caps(&hints.reparent_hotkey)));
            }
            "launcher" => rows.push(hint(
                m,
                "Launcher: files, web, run, windows",
                ["/", "?", ">", "<"]
                    .iter()
                    .map(|p| Key::Cap(p.to_string()))
                    .collect(),
            )),
            "text_snippets" => rows.push(hint(
                m,
                "Expand a snippet",
                vec![
                    word("type"),
                    Key::Cap(format!("{}abbreviation", hints.snippet_prefix)),
                ],
            )),
            "window_layouts" => {
                rows.push(hint(
                    m,
                    "Snap into a zone",
                    vec![Key::Cap("Shift".into()), word("+ drag")],
                ));
                rows.push(hint(
                    m,
                    "Span zones",
                    vec![Key::Cap("Ctrl".into()), Key::Cap("Shift".into()), word("+ drag")],
                ));
                if hints.zone_move_hotkeys {
                    rows.push(hint(m, "Previous or next zone", caps("Win+Ctrl+Alt+← →")));
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    if !rows.is_empty() {
        out.push(Section {
            title: "RustToys",
            glyph: '\u{E90F}', // Repair (the RustToys wrench)
            rows,
        });
    }
    for (title, glyph, list) in WINDOWS {
        out.push(Section {
            title,
            glyph,
            rows: list
                .iter()
                .map(|(label, keys)| Row {
                    glyph: None,
                    label: label.to_string(),
                    keys: caps(keys),
                    warn: false,
                })
                .collect(),
        });
    }
    out
}

// ---------------------------------------------------------------------------
// Column layout (pure)

/// Heights of the parts of a card, in pixels.
#[derive(Clone, Copy, Debug)]
struct Metrics {
    pad: i32,
    head: i32,
    row: i32,
    gap: i32,
}

impl Metrics {
    fn card_h(&self, rows: usize) -> i32 {
        self.pad * 2 + self.head + rows as i32 * self.row
    }
}

/// A card: rows `first..first + rows` of a section, in a column at height `y`. A section
/// too long for one column continues in a card at the top of the next one.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Card {
    section: usize,
    first: usize,
    rows: usize,
    col: usize,
    y: i32,
    h: i32,
}

fn columns(cards: &[Card]) -> usize {
    cards.last().map_or(0, |c| c.col + 1)
}

/// Fills columns `col_h` tall top to bottom, left to right, in section order. A section
/// splits only where at least two of its rows fit (one at the top of a column); `None`
/// if not even a card with one row fits in a column.
fn flow(rows: &[usize], m: &Metrics, col_h: i32) -> Option<Vec<Card>> {
    let mut cards = Vec::new();
    let (mut col, mut y) = (0, 0);
    for (section, &n) in rows.iter().enumerate() {
        let mut first = 0;
        while first < n {
            let left = n - first;
            let space = col_h - y;
            let fit = if space >= m.card_h(1) {
                ((space - m.card_h(0)) / m.row) as usize
            } else {
                0
            };
            let take = if fit >= left {
                left
            } else if fit >= 2 || (y == 0 && fit >= 1) {
                fit
            } else {
                0
            };
            if take == 0 {
                if y == 0 {
                    return None;
                }
                col += 1;
                y = 0;
                continue;
            }
            let h = m.card_h(take);
            cards.push(Card {
                section,
                first,
                rows: take,
                col,
                y,
                h,
            });
            first += take;
            y += h + m.gap;
            if first < n {
                col += 1;
                y = 0;
            }
        }
    }
    Some(cards)
}

/// The balanced layout: the shortest columns (at most `max_h` tall, at most `max_cols`
/// of them) that hold every section. `None` if they do not fit at all.
fn layout(rows: &[usize], m: &Metrics, max_cols: usize, max_h: i32) -> Option<Vec<Card>> {
    let fits = |h: i32| flow(rows, m, h).filter(|c| columns(c) <= max_cols);
    let mut best = fits(max_h)?;
    let (mut lo, mut hi) = (m.card_h(1), max_h);
    // Shortest height that fits; the greedy flow is close enough to monotonic, and any
    // answer it gives is checked.
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        match fits(mid) {
            Some(cards) => {
                best = cards;
                hi = mid;
            }
            None => lo = mid + 1,
        }
    }
    Some(best)
}

/// Height actually used by the cards.
fn content_height(cards: &[Card]) -> i32 {
    cards.iter().map(|c| c.y + c.h).max().unwrap_or(0)
}

/// How many pixels a rounded corner of radius `r` cuts from row `y` (0 = the edge row).
fn corner_inset(y: i32, r: i32) -> i32 {
    if y >= r || r <= 0 {
        return 0;
    }
    let dy = (r - y) as f32 - 0.5;
    let dx = ((r * r) as f32 - dy * dy).max(0.0).sqrt();
    (r as f32 - dx).round() as i32
}

// ---------------------------------------------------------------------------
// Overlay (UI thread)

thread_local! {
    /// Shown by `--run` or the tray: active, closes on a key, a click or losing focus.
    static STICKY: Cell<bool> = const { Cell::new(false) };
    static ACTIVATED: Cell<bool> = const { Cell::new(false) };
}

/// Set while the overlay is on screen.
static VISIBLE: AtomicBool = AtomicBool::new(false);

fn create_overlay() {
    if OVERLAY.load(Ordering::Relaxed) != 0 {
        return;
    }
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(overlay_proc),
            hInstance: hinst.into(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            CLASS,
            w!("RustToys Shortcut Guide"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinst.into()),
            None,
        );
        if let Ok(hwnd) = hwnd {
            OVERLAY.store(hwnd.0 as isize, Ordering::Relaxed);
        }
    }
}

/// The host's answer to [`crate::WM_APP_SHORTCUT_GUIDE`]: shows the guide for the
/// enabled modules in `slots`. `sticky`: stays up until a key or a click (`--run`, tray)
/// rather than until `Win` is released. Runs on the UI thread.
pub fn show(slots: &[crate::Slot], sticky: bool) {
    let modules: Vec<ModuleInfo> = slots
        .iter()
        .filter(|s| s.enabled)
        .map(|s| ModuleInfo {
            id: s.module.id(),
            name: s.module.name(),
            glyph: s.module.glyph(),
            hotkey: s.hotkey.clone(),
            active: s.status == crate::HotkeyStatus::Ok,
        })
        .collect();
    show_modules(&modules, sticky);
}

fn show_modules(modules: &[ModuleInfo], sticky: bool) {
    let hwnd = OVERLAY.load(Ordering::Relaxed);
    if hwnd == 0 {
        return;
    }
    let hwnd = HWND(hwnd as *mut _);
    let Some(hints) = HINTS.lock().unwrap().clone() else {
        return;
    };
    let content = sections(modules, &hints);
    unsafe {
        let mon = MonitorFromWindow(GetForegroundWindow(), MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(mon, &mut mi).as_bool() {
            return;
        }
        let (mut dpi, mut _dy) = (96, 96);
        let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dpi, &mut _dy);
        let r = mi.rcMonitor;
        if !render(hwnd, &content, r, dpi.max(96), sticky) {
            return;
        }
        STICKY.with(|s| s.set(sticky));
        ACTIVATED.with(|a| a.set(false));
        VISIBLE.store(true, Ordering::Relaxed);
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            r.left,
            r.top,
            r.right - r.left,
            r.bottom - r.top,
            SWP_SHOWWINDOW | SWP_NOACTIVATE,
        );
        if sticky {
            let _ = SetForegroundWindow(hwnd);
        }
    }
}

fn hide(hwnd: HWND) {
    if VISIBLE.swap(false, Ordering::Relaxed) {
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }
}

unsafe extern "system" fn overlay_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_HIDE => hide(hwnd),
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN => hide(hwnd),
        WM_KEYDOWN | WM_SYSKEYDOWN => hide(hwnd),
        WM_ACTIVATE if wp.0 & 0xFFFF != 0 => ACTIVATED.with(|a| a.set(true)),
        WM_ACTIVATE if ACTIVATED.with(|a| a.get()) => hide(hwnd),
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}

struct Fonts {
    title: HFONT,
    head: HFONT,
    body: HFONT,
    cap: HFONT,
    small: HFONT,
    glyph: HFONT,
}

impl Fonts {
    fn new(dpi: u32) -> Self {
        Self {
            title: font(20, FW_SEMIBOLD.0, w!("Segoe UI"), dpi),
            head: font(14, FW_SEMIBOLD.0, w!("Segoe UI"), dpi),
            body: font(13, FW_NORMAL.0, w!("Segoe UI"), dpi),
            cap: font(12, FW_SEMIBOLD.0, w!("Segoe UI"), dpi),
            small: font(12, FW_NORMAL.0, w!("Segoe UI"), dpi),
            glyph: font(15, FW_NORMAL.0, w!("Segoe Fluent Icons"), dpi),
        }
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        for f in [self.title, self.head, self.body, self.cap, self.small, self.glyph] {
            unsafe {
                let _ = DeleteObject(f.into());
            }
        }
    }
}

fn keys_width(dc: HDC, f: &Fonts, keys: &[Key], dpi: u32) -> i32 {
    let d = |v| scale(v, dpi);
    let mut w = 0;
    for (i, k) in keys.iter().enumerate() {
        if i > 0 {
            w += d(CAP_GAP);
        }
        w += match k {
            Key::Cap(s) => (text_width(dc, f.cap, s) + d(CAP_PAD) * 2).max(d(CAP_H)),
            Key::Word(s) => text_width(dc, f.small, s) + d(CAP_GAP),
        };
    }
    w
}

/// Column width that fits the widest row, within the limits.
fn column_width(dc: HDC, f: &Fonts, content: &[Section], dpi: u32) -> i32 {
    let d = |v| scale(v, dpi);
    let widest = content
        .iter()
        .flat_map(|s| &s.rows)
        .map(|r| {
            let glyph = if r.glyph.is_some() { d(GLYPH_W) } else { 0 };
            glyph + text_width(dc, f.body, &r.label) + d(LABEL_GAP) + keys_width(dc, f, &r.keys, dpi)
        })
        .max()
        .unwrap_or(0);
    (widest + d(CARD_PAD) * 2).clamp(d(COL_MIN), d(COL_MAX))
}

/// Draws the guide for monitor `mon` into the layered window. Returns false if nothing
/// could be drawn.
unsafe fn render(hwnd: HWND, content: &[Section], mon: RECT, dpi: u32, sticky: bool) -> bool {
    let (width, height) = (mon.right - mon.left, mon.bottom - mon.top);
    if width <= 0 || height <= 0 {
        return false;
    }
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits = std::ptr::null_mut();
    let Ok(dib) = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
        return false;
    };
    let dc = CreateCompatibleDC(None);
    let old = SelectObject(dc, dib.into());
    let rows: Vec<usize> = content.iter().map(|s| s.rows.len()).collect();

    // The largest scale at which everything fits on the monitor.
    let mut chosen = None;
    for pct in SCALES {
        let eff = (dpi * pct / 100).max(48);
        let d = |v| scale(v, eff);
        let f = Fonts::new(eff);
        let col_w = column_width(dc, &f, content, eff);
        let m = Metrics {
            pad: d(CARD_PAD),
            head: d(HEAD_H),
            row: d(ROW_H),
            gap: d(GAP),
        };
        let avail_w = width - scale(MARGIN * 2, dpi) - d(MARGIN) * 2;
        let avail_h = height - scale(MARGIN * 2, dpi) - d(MARGIN) * 2 - d(TITLE_H);
        let max_cols = ((avail_w + m.gap) / (col_w + m.gap)).clamp(1, 6) as usize;
        let last = pct == SCALES[SCALES.len() - 1];
        let cards = layout(&rows, &m, max_cols, avail_h.max(m.card_h(1))).or_else(|| {
            // Too much even at the smallest scale: draw what fits, columns clipped.
            last.then(|| flow(&rows, &m, avail_h.max(m.card_h(1))).unwrap_or_default())
        });
        if let Some(cards) = cards {
            chosen = Some((eff, f, col_w, m, cards));
            break;
        }
    }
    let Some((eff, f, col_w, m, cards)) = chosen else {
        SelectObject(dc, old);
        let _ = DeleteObject(dib.into());
        let _ = DeleteDC(dc);
        return false;
    };
    let d = |v| scale(v, eff);
    let t = theme();

    // The panel, centred on the monitor.
    let cols = columns(&cards).max(1) as i32;
    let panel_w = (cols * col_w + (cols - 1) * m.gap + d(MARGIN) * 2).min(width);
    let panel_h = (d(TITLE_H) + content_height(&cards) + d(MARGIN) * 2).min(height);
    let panel = RECT {
        left: (width - panel_w) / 2,
        top: (height - panel_h) / 2,
        right: (width - panel_w) / 2 + panel_w,
        bottom: (height - panel_h) / 2 + panel_h,
    };
    fill(dc, panel, t.bg);
    SetBkMode(dc, TRANSPARENT);

    // Title line.
    let title = RECT {
        left: panel.left + d(MARGIN),
        top: panel.top + d(MARGIN) - d(8),
        right: panel.right - d(MARGIN),
        bottom: panel.top + d(MARGIN) - d(8) + d(TITLE_H) - d(12),
    };
    draw_text(
        dc,
        f.glyph,
        t.accent,
        "\u{E765}",
        RECT {
            right: title.left + d(GLYPH_W),
            ..title
        },
        DT_LEFT | DT_VCENTER,
    );
    draw_text(
        dc,
        f.title,
        t.text,
        "Shortcut Guide",
        RECT {
            left: title.left + d(GLYPH_W) + d(4),
            ..title
        },
        DT_LEFT | DT_VCENTER,
    );
    let close_hint = if sticky {
        "Press any key or click to close"
    } else {
        "Release Win or press any key to close"
    };
    draw_text(dc, f.small, t.subtle, close_hint, title, DT_RIGHT | DT_VCENTER);

    // Cards.
    let origin = POINT {
        x: panel.left + d(MARGIN),
        y: panel.top + d(MARGIN) + d(TITLE_H) - d(8),
    };
    for c in &cards {
        let s = &content[c.section];
        let x = origin.x + c.col as i32 * (col_w + m.gap);
        let card = RECT {
            left: x,
            top: origin.y + c.y,
            right: x + col_w,
            bottom: origin.y + c.y + c.h,
        };
        if card.top >= panel.bottom || card.left >= panel.right {
            continue;
        }
        round_rect(dc, card, d(8), t.card, Some(t.card_border));
        let inner_l = card.left + m.pad;
        let inner_r = card.right - m.pad;
        let head = RECT {
            left: inner_l,
            top: card.top + m.pad,
            right: inner_r,
            bottom: card.top + m.pad + m.head,
        };
        draw_text(
            dc,
            f.glyph,
            t.accent,
            &s.glyph.to_string(),
            RECT {
                right: inner_l + d(GLYPH_W),
                ..head
            },
            DT_LEFT | DT_VCENTER,
        );
        let title = if c.first > 0 {
            format!("{} (continued)", s.title)
        } else {
            s.title.to_string()
        };
        draw_text(
            dc,
            f.head,
            t.text,
            &title,
            RECT {
                left: inner_l + d(GLYPH_W),
                ..head
            },
            DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
        );
        for (i, row) in s.rows[c.first..c.first + c.rows].iter().enumerate() {
            let top = head.bottom + i as i32 * m.row;
            let line = RECT {
                left: inner_l,
                top,
                right: inner_r,
                bottom: top + m.row,
            };
            if i > 0 {
                fill(
                    dc,
                    RECT {
                        bottom: top + 1,
                        ..line
                    },
                    t.line,
                );
            }
            draw_row(dc, &f, row, line, eff);
        }
    }

    finish_alpha(bits as *mut u32, width, height, panel, d(RADIUS));
    let size = SIZE {
        cx: width,
        cy: height,
    };
    let src = POINT::default();
    let dst = POINT {
        x: mon.left,
        y: mon.top,
    };
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    let ok = UpdateLayeredWindow(
        hwnd,
        None,
        Some(&dst),
        Some(&size),
        Some(dc),
        Some(&src),
        COLORREF(0),
        Some(&blend),
        ULW_ALPHA,
    )
    .is_ok();
    drop(f);
    SelectObject(dc, old);
    let _ = DeleteObject(dib.into());
    let _ = DeleteDC(dc);
    ok
}

unsafe fn draw_row(dc: HDC, f: &Fonts, row: &Row, r: RECT, dpi: u32) {
    let d = |v| scale(v, dpi);
    let t = theme();
    let keys_w = keys_width(dc, f, &row.keys, dpi);
    let mut label = RECT {
        right: r.right - keys_w - d(LABEL_GAP),
        ..r
    };
    if let Some(g) = row.glyph {
        draw_text(
            dc,
            f.glyph,
            if row.warn { t.danger } else { t.subtle },
            &g.to_string(),
            RECT {
                right: label.left + d(GLYPH_W),
                ..label
            },
            DT_LEFT | DT_VCENTER,
        );
        label.left += d(GLYPH_W);
    }
    draw_text(
        dc,
        f.body,
        if row.warn { t.danger } else { t.text },
        &row.label,
        label,
        DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
    );
    // Keycaps, right-aligned.
    let mut x = r.right - keys_w;
    let cap_top = r.top + (r.bottom - r.top - d(CAP_H)) / 2;
    for (i, k) in row.keys.iter().enumerate() {
        if i > 0 {
            x += d(CAP_GAP);
        }
        match k {
            Key::Cap(s) => {
                let w = (text_width(dc, f.cap, s) + d(CAP_PAD) * 2).max(d(CAP_H));
                let cap = RECT {
                    left: x,
                    top: cap_top,
                    right: x + w,
                    bottom: cap_top + d(CAP_H),
                };
                round_rect(dc, cap, d(4), t.chip, Some(t.border));
                draw_text(
                    dc,
                    f.cap,
                    if row.warn { t.danger } else { t.text },
                    s,
                    cap,
                    DT_CENTER | DT_VCENTER,
                );
                x += w;
            }
            Key::Word(s) => {
                let w = text_width(dc, f.small, s) + d(CAP_GAP);
                draw_text(
                    dc,
                    f.small,
                    t.subtle,
                    s,
                    RECT {
                        left: x,
                        right: x + w,
                        ..r
                    },
                    DT_CENTER | DT_VCENTER,
                );
                x += w;
            }
        }
    }
}

/// Gives the drawn pixels their alpha (GDI leaves it at 0): the panel, with rounded
/// corners, almost opaque; the rest of the monitor a translucent black.
unsafe fn finish_alpha(bits: *mut u32, width: i32, height: i32, panel: RECT, radius: i32) {
    let _ = GdiFlush();
    let px = std::slice::from_raw_parts_mut(bits, (width * height) as usize);
    let dim = DIM_ALPHA << 24;
    let a = PANEL_ALPHA;
    for y in 0..height {
        let row = &mut px[(y * width) as usize..((y + 1) * width) as usize];
        if y < panel.top || y >= panel.bottom {
            row.fill(dim);
            continue;
        }
        let from_edge = (y - panel.top).min(panel.bottom - 1 - y);
        let inset = corner_inset(from_edge, radius);
        let (l, r) = (
            (panel.left + inset).clamp(0, width),
            (panel.right - inset).clamp(0, width),
        );
        row[..l as usize].fill(dim);
        row[r as usize..].fill(dim);
        for p in &mut row[l as usize..r as usize] {
            let c = *p;
            let pre = |shift: u32| ((c >> shift & 0xFF) * a / 255) << shift;
            *p = a << 24 | pre(16) | pre(8) | pre(0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const E: u16 = 0x45;

    /// A key state where only `down` keys are held.
    fn state(down: &[u16]) -> impl Fn(u16) -> bool + '_ {
        move |vk| down.contains(&vk)
    }

    #[test]
    fn holding_win_shows_and_releasing_hides_without_start_menu() {
        let mut m = WinHold::default();
        assert_eq!(m.key(VK_LWIN, true, state(&[])), Effect::StartTimer);
        assert_eq!(
            m.key(VK_LWIN, true, state(&[VK_LWIN])),
            Effect::None,
            "auto-repeat"
        );
        assert_eq!(m.elapsed(), Effect::Show);
        assert_eq!(m.key(VK_LWIN, false, state(&[VK_LWIN])), Effect::HideMasked);
        assert_eq!(m.elapsed(), Effect::None, "no timer left");
    }

    #[test]
    fn a_quick_tap_opens_nothing() {
        let mut m = WinHold::default();
        assert_eq!(m.key(VK_RWIN, true, state(&[])), Effect::StartTimer);
        assert_eq!(m.key(VK_RWIN, false, state(&[VK_RWIN])), Effect::CancelTimer);
        assert_eq!(m.elapsed(), Effect::None, "a late timer is ignored");
    }

    #[test]
    fn win_shortcuts_cancel_or_hide_but_pass_through() {
        let mut m = WinHold::default();
        m.key(VK_LWIN, true, state(&[]));
        assert_eq!(m.key(E, true, state(&[VK_LWIN])), Effect::CancelTimer);
        assert_eq!(m.elapsed(), Effect::None);
        assert_eq!(m.key(E, false, state(&[VK_LWIN, E])), Effect::None);
        assert_eq!(m.key(VK_LWIN, false, state(&[VK_LWIN])), Effect::None);

        // Shown, then Win+E: hides; the release is left alone (E already kept Start shut).
        m.key(VK_LWIN, true, state(&[]));
        assert_eq!(m.elapsed(), Effect::Show);
        assert_eq!(m.key(E, true, state(&[VK_LWIN])), Effect::Hide);
        assert_eq!(m.key(E, true, state(&[VK_LWIN, E])), Effect::None);
        assert_eq!(m.key(VK_LWIN, false, state(&[VK_LWIN])), Effect::None);

        // Win+Shift held long: still a shortcut being typed.
        m.key(VK_LWIN, true, state(&[]));
        assert_eq!(m.key(0xA0, true, state(&[VK_LWIN])), Effect::CancelTimer);
        assert_eq!(m.elapsed(), Effect::None);
    }

    #[test]
    fn the_other_windows_key_counts_as_another_key() {
        let mut m = WinHold::default();
        m.key(VK_LWIN, true, state(&[]));
        assert_eq!(m.key(VK_RWIN, true, state(&[VK_LWIN])), Effect::CancelTimer);
        assert_eq!(m.elapsed(), Effect::None);
    }

    #[test]
    fn a_missed_release_does_not_get_stuck() {
        let mut m = WinHold::default();
        m.key(VK_LWIN, true, state(&[]));
        m.key(b'L' as u16, true, state(&[VK_LWIN])); // Win+L: the lock screen eats the release
                                                     // Back at the desktop: a fresh press is a new hold, not an auto-repeat.
        assert_eq!(m.key(VK_LWIN, true, state(&[])), Effect::StartTimer);
        assert_eq!(m.elapsed(), Effect::Show);
        // Released unseen again while shown: the next press closes the guide.
        assert_eq!(m.key(VK_LWIN, true, state(&[])), Effect::Hide);
    }

    #[test]
    fn other_keys_hide_a_guide_opened_from_the_tray() {
        let mut m = WinHold {
            shown: true,
            ..Default::default()
        };
        assert_eq!(m.key(keys::VK_ESCAPE, true, state(&[])), Effect::Hide);
        assert_eq!(m.key(keys::VK_ESCAPE, false, state(&[])), Effect::None);
    }

    #[test]
    fn hotkeys_become_keycaps() {
        let cap = |s: &str| Key::Cap(s.into());
        assert_eq!(
            caps("Win+Shift+Backquote"),
            vec![cap("Win"), cap("Shift"), cap("`")]
        );
        assert_eq!(caps("alt + space"), vec![cap("alt"), cap("space")]);
        assert_eq!(caps("Win+e"), vec![cap("Win"), cap("E")]);
        assert_eq!(caps("Win+Ctrl+← →").len(), 3);
    }

    fn info(id: &'static str, hotkey: Option<&str>, active: bool) -> ModuleInfo {
        ModuleInfo {
            id,
            name: id,
            glyph: 'x',
            hotkey: hotkey.map(String::from),
            active,
        }
    }

    #[test]
    fn rusttoys_section_lists_live_hotkeys_and_hints() {
        let hints = Hints {
            snippet_prefix: "//".into(),
            zone_move_hotkeys: false,
            ..Hints::default()
        };
        let modules = [
            info("launcher", Some("Ctrl+Alt+K"), true),
            info("color_picker", Some("Win+Shift+C"), false),
            info("awake", None, true),
            info("text_snippets", None, true),
            info("window_layouts", Some("Win+Shift+Q"), true),
        ];
        let s = sections(&modules, &hints);
        assert_eq!(s[0].title, "RustToys");
        let labels: Vec<&str> = s[0].rows.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "launcher",
                "color_picker (not active)",
                "window_layouts",
                "Launcher: files, web, run, windows",
                "Expand a snippet",
                "Snap into a zone",
                "Span zones"
            ]
        );
        assert_eq!(s[0].rows[0].keys, caps("Ctrl+Alt+K"), "the configured hotkey");
        assert!(s[0].rows[1].warn);
        assert_eq!(s[0].rows[3].keys.len(), 4, "one keycap per prefix");
        assert_eq!(s[0].rows[4].keys[1], Key::Cap("//abbreviation".into()));
        assert_eq!(s.len(), 1 + WINDOWS.len());

        let with_move = Hints {
            zone_move_hotkeys: true,
            ..hints.clone()
        };
        assert_eq!(sections(&modules, &with_move)[0].rows.len(), 8);
        assert_eq!(
            sections(&[], &with_move)[0].title,
            "Windows",
            "no RustToys card without rows"
        );
    }

    #[test]
    fn hints_follow_the_other_modules_options() {
        let cap = |s: &str| Key::Cap(s.into());
        let accent = |activation| {
            let hints = Hints {
                accent_activation: activation,
                ..Hints::default()
            };
            sections(&[info("quick_accent", None, true)], &hints)[0].rows[0]
                .keys
                .clone()
        };
        assert_eq!(accent(Activation::Space)[1..], [cap("Space")]);
        assert_eq!(accent(Activation::LeftRight)[1..], [cap("← →")]);
        assert_eq!(
            accent(Activation::Both)[1..],
            [cap("Space"), word("or"), cap("← →")]
        );

        let crop = [info("crop_and_lock", Some("Win+Alt+T"), true)];
        let rows = &sections(&crop, &Hints::default())[0].rows;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].keys, caps("Win+Alt+Shift+T"));
        let off = Hints {
            reparent_hotkey: String::new(),
            ..Hints::default()
        };
        assert_eq!(
            sections(&crop, &off)[0].rows.len(),
            1,
            "no row when the hotkey is off"
        );
    }

    const M: Metrics = Metrics {
        pad: 10,
        head: 30,
        row: 30,
        gap: 10,
    };

    #[test]
    fn flow_fills_columns_in_order() {
        // card_h(3) = 140, card_h(2) = 110.
        let cards = flow(&[3, 2, 3], &M, 300).unwrap();
        assert_eq!(
            cards.iter().map(|c| (c.section, c.col, c.y)).collect::<Vec<_>>(),
            [(0, 0, 0), (1, 0, 150), (2, 1, 0)]
        );
        assert_eq!(columns(&cards), 2);
        assert_eq!(content_height(&cards), 260);
    }

    #[test]
    fn long_sections_continue_in_the_next_column() {
        // 200 px hold a header and 5 rows.
        let cards = flow(&[12], &M, 200).unwrap();
        assert_eq!(
            cards.iter().map(|c| (c.first, c.rows, c.col)).collect::<Vec<_>>(),
            [(0, 5, 0), (5, 5, 1), (10, 2, 2)]
        );
        // One row of space left at the bottom: the next section starts a new column.
        let cards = flow(&[3, 4], &M, 230).unwrap();
        assert_eq!((cards[1].col, cards[1].y, cards[1].rows), (1, 0, 4));
        // Too short for even one row.
        assert_eq!(flow(&[1], &M, 60), None);
    }

    #[test]
    fn layout_balances_and_respects_the_limits() {
        // Two equal sections, two columns: each in its own, as short as possible.
        let cards = layout(&[4, 4], &M, 2, 1000).unwrap();
        assert_eq!(columns(&cards), 2);
        assert_eq!(content_height(&cards), M.card_h(4));
        // One column: stacked.
        let cards = layout(&[4, 4], &M, 1, 1000).unwrap();
        assert_eq!(columns(&cards), 1);
        assert_eq!(content_height(&cards), M.card_h(4) * 2 + M.gap);
        // Does not fit: two columns of at most 200 px hold 10 rows, not 20.
        assert_eq!(layout(&[20], &M, 2, 200), None);
        // A long section splits evenly over the columns.
        let cards = layout(&[20], &M, 4, 2000).unwrap();
        assert_eq!(columns(&cards), 4);
        assert!(cards.iter().all(|c| c.rows == 5));
    }

    #[test]
    fn the_real_guide_fits_a_small_laptop_screen() {
        // 1366x768 at 100%: about 1250 x 600 px for the cards, four columns of 280 px.
        let hints = Hints::default();
        let modules: Vec<ModuleInfo> = (0..18).map(|_| info("m", Some("Win+Shift+X"), true)).collect();
        let rows: Vec<usize> = sections(&modules, &hints).iter().map(|s| s.rows.len()).collect();
        let m = Metrics {
            pad: CARD_PAD,
            head: HEAD_H,
            row: ROW_H,
            gap: GAP,
        };
        let cards = layout(&rows, &m, 4, 600).expect("fits");
        assert!(content_height(&cards) <= 600);
        assert!(columns(&cards) <= 4);
    }

    #[test]
    fn rounded_corners() {
        assert_eq!(corner_inset(0, 10), 7); // 10 - sqrt(10² - 9.5²)
        assert!(corner_inset(3, 10) < corner_inset(1, 10));
        assert_eq!(corner_inset(9, 10), 0);
        assert_eq!(corner_inset(10, 10), 0);
        assert_eq!(corner_inset(0, 0), 0);
    }
}
