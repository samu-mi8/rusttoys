//! Zoom: the hotkey magnifies the screen around the cursor (ZoomIt-like, for
//! presentations). The mouse wheel or `+`/`-` change the level, the view follows the
//! cursor, `Esc` or the hotkey again restore the normal view.
//!
//! Why the Magnification API (`MagSetFullscreenTransform`) and not a window of our own:
//! the full-screen magnifier is applied by the compositor (DWM) to what is already on
//! screen, so the zoomed view stays **live** (videos play, typing shows up), the cursor
//! is magnified with it, clicks keep working, and RustToys draws nothing: no window, no
//! screenshot, no timer. A GDI fallback (stretching a frozen screenshot into a topmost
//! window) would cost a full-screen bitmap and a repaint on every mouse move, and would
//! freeze the screen, so it is not implemented: if the API refuses (for example while the
//! Windows Magnifier owns the full-screen transform) the user gets a notification.
//!
//! The view is aimed proportionally: the source rectangle slides across the cursor's
//! monitor so that the cursor appears exactly where it really is. Every point of the
//! monitor can be reached and a click lands where the user sees the pointer, without
//! clamping tricks. The transform is updated from the mouse hook's move events.
//!
//! While zoomed, two low-level hooks (mouse for the wheel and movement, keyboard for
//! `+`/`-`/`Esc`) run on the UI thread; they and the magnifier are released as soon as
//! the zoom ends. Off, the module holds nothing.
//!
//! Limitations: the full-screen transform applies to the whole virtual desktop, so on
//! several monitors every monitor is magnified; the offset is computed for the monitor
//! under the cursor (as documented for `MagSetFullscreenTransform`, offsets are relative
//! to the primary monitor in unmagnified physical pixels, which is what a per-monitor
//! DPI aware process gets from its hooks), and the other monitors show neighbouring
//! areas. Pen and touch input are not remapped (that needs `MagSetInputTransform`, which
//! requires UIAccess).

use std::sync::atomic::{AtomicPtr, AtomicU32, Ordering};

use windows::Win32::Foundation::{LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_ADD, VK_ESCAPE, VK_OEM_MINUS, VK_OEM_PLUS, VK_SUBTRACT,
};
use windows::Win32::UI::Magnification::{MagInitialize, MagSetFullscreenTransform, MagUninitialize};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetCursorPos, SetWindowsHookExW, UnhookWindowsHookEx, HHOOK, KBDLLHOOKSTRUCT,
    MSLLHOOKSTRUCT, WHEEL_DELTA, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_KEYDOWN, WM_MOUSEMOVE, WM_MOUSEWHEEL,
    WM_SYSKEYDOWN,
};

use super::Module;
use crate::config::Config;

const MIN_LEVEL: f32 = 1.25;
const MAX_LEVEL: f32 = 8.0;
const DEFAULT_LEVEL: f32 = 2.0;
const DEFAULT_STEP: f32 = 0.5;

/// Level of the last zoom in this session (`f32` bits, 0 = none yet), so the next zoom
/// starts where the user left it. Reset to `zoom.level` when the module is enabled.
static LAST_LEVEL: AtomicU32 = AtomicU32::new(0);

pub struct Zoom {
    step: f32,
}

impl Default for Zoom {
    fn default() -> Self {
        Self { step: DEFAULT_STEP }
    }
}

impl Module for Zoom {
    fn id(&self) -> &'static str {
        "zoom"
    }
    fn name(&self) -> &'static str {
        "Zoom"
    }
    fn description(&self) -> &'static str {
        "Magnifies the screen around the cursor; wheel or +/- change the level"
    }
    fn glyph(&self) -> char {
        '\u{E71E}' // Zoom
    }
    fn default_hotkey(&self) -> Option<&'static str> {
        Some("Win+Shift+Z")
    }
    fn default_options(&self, cfg: &mut Config) {
        cfg.set_default("zoom.level", "2.0");
        cfg.set_default("zoom.step", "0.5");
    }
    fn options(&self) -> &'static [crate::modules::OptionSpec] {
        use crate::modules::OptionSpec as O;
        const OPTIONS: &[O] = &[
            O::float(
                "level",
                "Starting level",
                "Magnification of the first zoom, 1.25-8",
                1.25,
                8.0,
                0.25,
            ),
            O::float(
                "step",
                "Step",
                "Change per wheel notch or +/- press",
                0.05,
                2.0,
                0.05,
            ),
        ];
        OPTIONS
    }
    fn enable(&mut self, cfg: &Config) {
        let level = parse_f32(&cfg.str("zoom.level", ""), DEFAULT_LEVEL, MIN_LEVEL, MAX_LEVEL);
        self.step = parse_f32(&cfg.str("zoom.step", ""), DEFAULT_STEP, 0.05, 2.0);
        LAST_LEVEL.store(level.to_bits(), Ordering::Relaxed);
    }
    fn disable(&mut self) {
        stop();
    }
    /// A second press while zoomed restores the normal view.
    fn activate(&mut self) {
        if LIVE.load(Ordering::Relaxed).is_null() {
            let level = match f32::from_bits(LAST_LEVEL.load(Ordering::Relaxed)) {
                l if l >= MIN_LEVEL => l,
                _ => DEFAULT_LEVEL,
            };
            start(level, self.step);
        } else {
            stop();
        }
    }
}

/// A number from the config, clamped to `min..=max`; `default` if missing or invalid.
fn parse_f32(s: &str, default: f32, min: f32, max: f32) -> f32 {
    match s.trim().replace(',', ".").parse::<f32>() {
        Ok(v) if v.is_finite() => v.clamp(min, max),
        _ => default,
    }
}

/// The level one step up (`dir > 0`) or down, clamped, rounded to hundredths so
/// repeated steps do not drift.
fn step_level(level: f32, step: f32, dir: i32) -> f32 {
    let next = (level + step * dir.signum() as f32).clamp(MIN_LEVEL, MAX_LEVEL);
    (next * 100.0).round() / 100.0
}

/// Start of the magnified source span on one axis of the monitor `lo..hi`.
///
/// Proportional aiming: the span (`(hi - lo) / level` long) slides so that the cursor
/// keeps its on-screen position, i.e. `lo + (cursor - start) * level == cursor`. The
/// result is clamped so the span never leaves the monitor.
fn source_start(cursor: i32, lo: i32, hi: i32, level: f32) -> f32 {
    let span = (hi - lo) as f32 / level;
    let rel = (cursor.clamp(lo, hi) - lo) as f32;
    (lo as f32 + rel - rel / level).clamp(lo as f32, hi as f32 - span)
}

/// `MagSetFullscreenTransform` offset on one axis.
///
/// The transform shows unmagnified point `offset + d / level` at physical screen point
/// `d` (both relative to the primary monitor's origin), so for the monitor edge `lo` to
/// show `source_start` the offset is `source_start - lo / level`. For the primary
/// monitor (`lo == 0`) that is just the source start.
fn axis_offset(cursor: i32, lo: i32, hi: i32, level: f32) -> i32 {
    (source_start(cursor, lo, hi, level) - lo as f32 / level).round() as i32
}

/// Offsets that magnify `monitor` around `cursor`.
fn transform_offset(cursor: POINT, monitor: RECT, level: f32) -> (i32, i32) {
    (
        axis_offset(cursor.x, monitor.left, monitor.right, level),
        axis_offset(cursor.y, monitor.top, monitor.bottom, level),
    )
}

struct Live {
    level: f32,
    step: f32,
    cursor: POINT,
    /// Offset last sent, to skip redundant calls on tiny mouse moves.
    applied: Option<(i32, i32)>,
    /// Wheel movement not yet turned into steps (precision touchpads send small deltas).
    wheel: i32,
    mouse_hook: Option<HHOOK>,
    key_hook: Option<HHOOK>,
}

/// The hooks have no user data, so they find the zoom through this pointer (set while
/// zoomed; all access happens on the UI thread).
static LIVE: AtomicPtr<Live> = AtomicPtr::new(std::ptr::null_mut());

fn start(level: f32, step: f32) {
    unsafe {
        if !MagInitialize().as_bool() {
            crate::notify("Zoom", "Windows refused to start the magnifier.");
            return;
        }
        let mut cursor = POINT::default();
        let _ = GetCursorPos(&mut cursor);
        let live = Box::into_raw(Box::new(Live {
            level,
            step,
            cursor,
            applied: None,
            wheel: 0,
            mouse_hook: None,
            key_hook: None,
        }));
        LIVE.store(live, Ordering::Relaxed);
        let z = &mut *live;
        if !z.apply() {
            // Typically the Windows Magnifier already owns the full-screen transform.
            stop();
            crate::notify(
                "Zoom",
                "Full-screen magnification is not available (is the Windows Magnifier running?).",
            );
            return;
        }
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        z.mouse_hook = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook), Some(hinst.into()), 0).ok();
        z.key_hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(key_hook), Some(hinst.into()), 0).ok();
    }
}

/// Restores the normal view and releases hooks and magnifier; safe to call at any point.
fn stop() {
    let ptr = LIVE.swap(std::ptr::null_mut(), Ordering::Relaxed);
    if ptr.is_null() {
        return;
    }
    unsafe {
        let z = Box::from_raw(ptr);
        if let Some(h) = z.mouse_hook {
            let _ = UnhookWindowsHookEx(h);
        }
        if let Some(h) = z.key_hook {
            let _ = UnhookWindowsHookEx(h);
        }
        let _ = MagSetFullscreenTransform(1.0, 0, 0);
        let _ = MagUninitialize();
        LAST_LEVEL.store(z.level.to_bits(), Ordering::Relaxed);
    }
}

impl Live {
    /// Sends the transform for the current cursor and level (only if it changed).
    fn apply(&mut self) -> bool {
        let monitor = unsafe {
            let mut mi = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let _ = GetMonitorInfoW(MonitorFromPoint(self.cursor, MONITOR_DEFAULTTONEAREST), &mut mi);
            mi.rcMonitor
        };
        let offset = transform_offset(self.cursor, monitor, self.level);
        if self.applied == Some(offset) {
            return true;
        }
        let ok = unsafe { MagSetFullscreenTransform(self.level, offset.0, offset.1).as_bool() };
        if ok {
            self.applied = Some(offset);
        }
        ok
    }

    fn zoom(&mut self, dir: i32) {
        let level = step_level(self.level, self.step, dir);
        if level != self.level {
            self.level = level;
            self.applied = None;
            self.apply();
        }
    }
}

unsafe extern "system" fn mouse_hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code >= 0 {
        if let Some(z) = LIVE.load(Ordering::Relaxed).as_mut() {
            let info = &*(lp.0 as *const MSLLHOOKSTRUCT);
            match wp.0 as u32 {
                WM_MOUSEMOVE => {
                    z.cursor = info.pt;
                    z.apply();
                }
                WM_MOUSEWHEEL => {
                    z.cursor = info.pt;
                    z.wheel += (info.mouseData >> 16) as u16 as i16 as i32;
                    let notch = WHEEL_DELTA as i32;
                    while z.wheel.abs() >= notch {
                        let dir = z.wheel.signum();
                        z.wheel -= dir * notch;
                        z.zoom(dir);
                    }
                    // Swallowed: the wheel zooms instead of scrolling the window below.
                    return LRESULT(1);
                }
                _ => {}
            }
        }
    }
    CallNextHookEx(None, code, wp, lp)
}

unsafe extern "system" fn key_hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let msg = wp.0 as u32;
    if code >= 0 && (msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN) {
        let vk = (*(lp.0 as *const KBDLLHOOKSTRUCT)).vkCode as u16;
        if vk == VK_ESCAPE.0 && !LIVE.load(Ordering::Relaxed).is_null() {
            stop();
            return LRESULT(1);
        }
        if let Some(z) = LIVE.load(Ordering::Relaxed).as_mut() {
            match vk {
                v if v == VK_OEM_PLUS.0 || v == VK_ADD.0 => z.zoom(1),
                v if v == VK_OEM_MINUS.0 || v == VK_SUBTRACT.0 => z.zoom(-1),
                _ => return CallNextHookEx(None, code, wp, lp),
            }
            return LRESULT(1);
        }
    }
    CallNextHookEx(None, code, wp, lp)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PRIMARY: RECT = RECT {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1080,
    };

    /// Where the transform shows unmagnified point `p` on one axis.
    fn shown_at(p: i32, offset: i32, level: f32) -> f32 {
        (p - offset) as f32 * level
    }

    #[test]
    fn corners_and_centre_of_the_primary_monitor() {
        assert_eq!(transform_offset(POINT { x: 0, y: 0 }, PRIMARY, 2.0), (0, 0));
        assert_eq!(
            transform_offset(POINT { x: 1920, y: 1080 }, PRIMARY, 2.0),
            (960, 540)
        );
        assert_eq!(
            transform_offset(POINT { x: 960, y: 540 }, PRIMARY, 2.0),
            (480, 270)
        );
        assert_eq!(
            transform_offset(POINT { x: 960, y: 540 }, PRIMARY, 4.0),
            (720, 405)
        );
    }

    #[test]
    fn cursor_stays_where_it_is_on_screen() {
        for level in [1.25, 2.0, 3.5, 8.0] {
            for x in [0, 1, 333, 960, 1500, 1919] {
                let off = axis_offset(x, 0, 1920, level);
                let d = shown_at(x, off, level);
                assert!((d - x as f32).abs() <= level, "level {level} x {x}: shown at {d}");
            }
        }
    }

    #[test]
    fn view_never_leaves_the_monitor() {
        for level in [1.25, 2.0, 8.0] {
            for x in [-500, -1, 0, 1919, 1920, 5000] {
                let start = source_start(x, 0, 1920, level);
                assert!(start >= 0.0, "level {level} x {x}");
                assert!(start + 1920.0 / level <= 1920.0 + 0.01, "level {level} x {x}");
            }
        }
    }

    #[test]
    fn secondary_monitors_are_offset_by_their_origin() {
        // A monitor left of the primary one: its left edge (-1920) must show the source start.
        let left = RECT {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1080,
        };
        let cursor = POINT { x: -1000, y: 200 };
        let (ox, oy) = transform_offset(cursor, left, 2.0);
        let start = source_start(cursor.x, left.left, left.right, 2.0);
        assert!((ox as f32 + left.left as f32 / 2.0 - start).abs() <= 0.5);
        assert_eq!(oy, axis_offset(200, 0, 1080, 2.0));
        // And the cursor still appears where it physically is.
        assert!((shown_at(cursor.x, ox, 2.0) - cursor.x as f32).abs() <= 2.0);

        // A monitor right of the primary one, at another height.
        let right = RECT {
            left: 1920,
            top: -300,
            right: 4480,
            bottom: 1140,
        };
        let cursor = POINT { x: 3000, y: 100 };
        let (ox, oy) = transform_offset(cursor, right, 3.0);
        assert!((shown_at(cursor.x, ox, 3.0) - 3000.0).abs() <= 3.0);
        assert!((shown_at(cursor.y, oy, 3.0) - 100.0).abs() <= 3.0);
    }

    #[test]
    fn levels_step_and_clamp() {
        assert_eq!(step_level(2.0, 0.5, 1), 2.5);
        assert_eq!(step_level(2.0, 0.5, -1), 1.5);
        assert_eq!(step_level(1.5, 0.5, -1), MIN_LEVEL);
        assert_eq!(step_level(7.8, 0.5, 1), MAX_LEVEL);
        let mut l = 2.0;
        for _ in 0..10 {
            l = step_level(l, 0.1, 1);
        }
        assert_eq!(l, 3.0, "no floating-point drift");
    }

    #[test]
    fn parses_config_numbers() {
        assert_eq!(parse_f32("3", 2.0, MIN_LEVEL, MAX_LEVEL), 3.0);
        assert_eq!(parse_f32(" 2,5 ", 2.0, MIN_LEVEL, MAX_LEVEL), 2.5);
        assert_eq!(parse_f32("20", 2.0, MIN_LEVEL, MAX_LEVEL), MAX_LEVEL);
        assert_eq!(parse_f32("1", 2.0, MIN_LEVEL, MAX_LEVEL), MIN_LEVEL);
        assert_eq!(parse_f32("abc", 2.0, MIN_LEVEL, MAX_LEVEL), 2.0);
        assert_eq!(parse_f32("NaN", 2.0, MIN_LEVEL, MAX_LEVEL), 2.0);
    }
}
