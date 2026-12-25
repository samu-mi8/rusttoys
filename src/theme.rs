//! The colour theme: dark or light like Windows (or forced by `general.theme`), with the
//! system accent colour.
//!
//! [`theme()`] is the accessor every UI calls when it paints: it copies a small `Theme`
//! out of a static, so it costs next to nothing and can be called from any thread. The
//! host refreshes the static when Windows reports a theme or accent change
//! (`WM_SETTINGCHANGE` "ImmersiveColorSet", `WM_DWMCOLORIZATIONCOLORCHANGED`) or when the
//! preference changes, then calls [`broadcast`] so open windows repaint.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
use std::sync::RwLock;

use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmGetColorizationColor, DwmSetWindowAttribute, DWMWA_CAPTION_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
};
use windows::Win32::Graphics::Gdi::{RedrawWindow, RDW_ALLCHILDREN, RDW_FRAME, RDW_INVALIDATE};
use windows::Win32::System::Registry::{
    RegGetValueW, HKEY_CURRENT_USER, REG_ROUTINE_FLAGS, RRF_RT_REG_BINARY, RRF_RT_REG_DWORD,
};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindowLongW, GetWindowThreadProcessId, GWL_STYLE, WS_CAPTION,
};

use crate::util::rgb;

/// `general.theme` in `config.ini`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Preference {
    /// Follow "Choose your app mode" in the Windows settings.
    System,
    Dark,
    Light,
}

impl Preference {
    /// Reads a config value; unknown values give `None` (the caller falls back to System).
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "system" | "auto" | "windows" => Some(Self::System),
            "dark" => Some(Self::Dark),
            "light" => Some(Self::Light),
            _ => None,
        }
    }

    /// The value written to `config.ini`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }

    /// The label shown in the Settings window.
    pub fn label(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::Dark => "Dark",
            Self::Light => "Light",
        }
    }

    /// The next choice when the Settings chip is clicked.
    pub fn next(self) -> Self {
        match self {
            Self::System => Self::Light,
            Self::Light => Self::Dark,
            Self::Dark => Self::System,
        }
    }

    fn to_u8(self) -> u8 {
        self as u8
    }

    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Dark,
            2 => Self::Light,
            _ => Self::System,
        }
    }

    /// Whether the UI is dark, given whether Windows apps currently use the light theme.
    pub fn is_dark(self, system_light: bool) -> bool {
        match self {
            Self::System => !system_light,
            Self::Dark => true,
            Self::Light => false,
        }
    }
}

/// The palette every RustToys UI paints with. `Copy`: take one per paint with
/// `let t = theme();` and use `t.bg`, `t.text`...
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Theme {
    pub dark: bool,
    /// Window background.
    pub bg: COLORREF,
    /// Cards and rows drawn on `bg`.
    pub card: COLORREF,
    /// Outline for cards (same as `card` in dark mode, a light grey in light mode).
    pub card_border: COLORREF,
    /// Buttons and hotkey chips.
    pub chip: COLORREF,
    pub chip_hover: COLORREF,
    pub text: COLORREF,
    /// Secondary and disabled text, outlines of unchecked controls.
    pub subtle: COLORREF,
    /// System accent, adjusted to be readable as text on `bg`.
    pub accent: COLORREF,
    /// Text and marks drawn on an `accent` fill.
    pub accent_text: COLORREF,
    /// Errors ("hotkey taken"), destructive actions.
    pub danger: COLORREF,
    /// Text on a `danger` fill.
    pub danger_text: COLORREF,
    /// Selected row of a list (launcher, clipboard history).
    pub selected: COLORREF,
    /// Hairline separators.
    pub line: COLORREF,
    /// Outline of popups and floating labels drawn over arbitrary screen content.
    pub border: COLORREF,
}

/// Windows' default accent (blue), used when the system reports none.
const DEFAULT_ACCENT: COLORREF = rgb(0x00, 0x78, 0xD4);

impl Theme {
    /// The neutral colours of a mode, with an accent already made readable.
    const fn base(dark: bool, accent: COLORREF, accent_text: COLORREF) -> Self {
        if dark {
            Self {
                dark,
                bg: rgb(0x20, 0x20, 0x20),
                card: rgb(0x2B, 0x2B, 0x2B),
                card_border: rgb(0x2B, 0x2B, 0x2B),
                chip: rgb(0x3A, 0x3A, 0x3A),
                chip_hover: rgb(0x45, 0x45, 0x45),
                text: rgb(0xF2, 0xF2, 0xF2),
                subtle: rgb(0x9E, 0x9E, 0x9E),
                accent,
                accent_text,
                danger: rgb(0xFF, 0x99, 0xA4),
                danger_text: rgb(0x2A, 0x05, 0x0A),
                selected: rgb(0x34, 0x34, 0x34),
                line: rgb(0x38, 0x38, 0x38),
                border: rgb(0x45, 0x45, 0x45),
            }
        } else {
            Self {
                dark,
                bg: rgb(0xF3, 0xF3, 0xF3),
                card: rgb(0xFF, 0xFF, 0xFF),
                card_border: rgb(0xE0, 0xE0, 0xE0),
                chip: rgb(0xE6, 0xE6, 0xE6),
                chip_hover: rgb(0xD9, 0xD9, 0xD9),
                text: rgb(0x1B, 0x1B, 0x1B),
                subtle: rgb(0x5C, 0x5C, 0x5C),
                accent,
                accent_text,
                danger: rgb(0xC4, 0x2B, 0x1C),
                danger_text: rgb(0xFF, 0xFF, 0xFF),
                selected: rgb(0xE0, 0xE0, 0xE0),
                line: rgb(0xD6, 0xD6, 0xD6),
                border: rgb(0xBD, 0xBD, 0xBD),
            }
        }
    }

    /// The palette for a mode and a system accent. `accent` is the colour Windows itself
    /// would use in that mode (the palette's Light2 in dark mode, Dark1 in light mode);
    /// it is lightened or darkened further if needed so it reads as text on `bg`.
    pub fn new(dark: bool, accent: COLORREF) -> Self {
        let bg = Self::base(dark, accent, accent).bg;
        let accent = ensure_contrast(accent, bg, 4.5, dark);
        Self::base(dark, accent, text_on(accent))
    }
}

/// Dark palette with Windows' default accent: what RustToys looked like before themes.
const INITIAL: Theme = Theme::base(true, rgb(0x60, 0xCD, 0xFF), rgb(0x00, 0x00, 0x00));

static CURRENT: RwLock<Theme> = RwLock::new(INITIAL);
static PREFERENCE: AtomicU8 = AtomicU8::new(0);
static SYSTEM_LIGHT: AtomicBool = AtomicBool::new(false);
/// System accents (`0x00BBGGRR`) for dark and light mode.
static ACCENT_DARK: AtomicU32 = AtomicU32::new(0x00FF_CD60);
static ACCENT_LIGHT: AtomicU32 = AtomicU32::new(0x00B8_5F00);

/// The current palette. Cheap (a copy under an uncontended read lock), callable from
/// any thread: call it at the start of every paint rather than caching it.
pub fn theme() -> Theme {
    *CURRENT.read().unwrap_or_else(|e| e.into_inner())
}

pub fn preference() -> Preference {
    Preference::from_u8(PREFERENCE.load(Ordering::Relaxed))
}

/// Sets `general.theme`. Returns whether the palette changed (then call [`broadcast`]).
pub fn set_preference(p: Preference) -> bool {
    PREFERENCE.store(p.to_u8(), Ordering::Relaxed);
    recompute()
}

/// Re-reads the Windows app mode and accent colour. Returns whether the palette changed.
pub fn refresh() -> bool {
    SYSTEM_LIGHT.store(read_apps_use_light_theme(), Ordering::Relaxed);
    let (dark, light) = read_accents();
    ACCENT_DARK.store(dark.0, Ordering::Relaxed);
    ACCENT_LIGHT.store(light.0, Ordering::Relaxed);
    recompute()
}

fn recompute() -> bool {
    let dark = preference().is_dark(SYSTEM_LIGHT.load(Ordering::Relaxed));
    let accent = if dark { &ACCENT_DARK } else { &ACCENT_LIGHT };
    let next = Theme::new(dark, COLORREF(accent.load(Ordering::Relaxed)));
    let mut current = CURRENT.write().unwrap_or_else(|e| e.into_inner());
    let changed = *current != next;
    *current = next;
    changed
}

/// Gives a window's frame the current mode: dark or light title bar (and Windows 11
/// border), caption the colour of `bg`. Call it once after creating any RustToys window
/// with a frame; [`broadcast`] calls it again on theme changes.
pub fn apply_to_window(hwnd: HWND) {
    let t = theme();
    let dark: i32 = t.dark as i32;
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const _ as *const _,
            size_of::<i32>() as u32,
        );
        if GetWindowLongW(hwnd, GWL_STYLE) as u32 & WS_CAPTION.0 == WS_CAPTION.0 {
            let caption = t.bg;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_CAPTION_COLOR,
                &caption as *const _ as *const _,
                size_of::<COLORREF>() as u32,
            );
        }
    }
}

/// Re-themes the frame of every RustToys window of this process (except the hidden host)
/// and has it repaint. Windows that paint on demand pick up the new palette by
/// themselves; layered snapshots (Quick Accent, Screen Ruler...) on their next update.
pub fn broadcast() {
    unsafe extern "system" fn each(hwnd: HWND, pid: LPARAM) -> BOOL {
        let mut owner = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut owner));
        if owner as isize == pid.0 {
            let mut buf = [0u16; 64];
            let n = GetClassNameW(hwnd, &mut buf) as usize;
            let class = String::from_utf16_lossy(&buf[..n]);
            if class.starts_with("RustToys") && class != "RustToysHost" {
                apply_to_window(hwnd);
                let _ = RedrawWindow(
                    Some(hwnd),
                    None,
                    None,
                    RDW_INVALIDATE | RDW_FRAME | RDW_ALLCHILDREN,
                );
            }
        }
        true.into()
    }
    unsafe {
        let pid = GetCurrentProcessId();
        let _ = EnumWindows(Some(each), LPARAM(pid as isize));
    }
}

// --- Colour maths (pure, unit-tested) ---

/// A registry `AccentColor` (`0xAABBGGRR`) as a GDI colour.
pub fn abgr_to_colorref(v: u32) -> COLORREF {
    COLORREF(v & 0x00FF_FFFF)
}

/// A `DwmGetColorizationColor` value (`0xAARRGGBB`) as a GDI colour.
pub fn argb_to_colorref(v: u32) -> COLORREF {
    let (r, g, b) = ((v >> 16) as u8, (v >> 8) as u8, v as u8);
    rgb(r, g, b)
}

fn channels(c: COLORREF) -> (u8, u8, u8) {
    (c.0 as u8, (c.0 >> 8) as u8, (c.0 >> 16) as u8)
}

/// WCAG relative luminance, 0 (black) to 1 (white).
pub fn luminance(c: COLORREF) -> f32 {
    let lin = |v: u8| {
        let v = v as f32 / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    let (r, g, b) = channels(c);
    0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
}

/// WCAG contrast ratio, 1 (same) to 21 (black on white).
pub fn contrast(a: COLORREF, b: COLORREF) -> f32 {
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

/// `a` moved towards `b` by `t` (0..=1).
pub fn mix(a: COLORREF, b: COLORREF, t: f32) -> COLORREF {
    let (ar, ag, ab) = channels(a);
    let (br, bg, bb) = channels(b);
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    rgb(m(ar, br), m(ag, bg), m(ab, bb))
}

/// Black or white, whichever reads better on `fill`.
pub fn text_on(fill: COLORREF) -> COLORREF {
    let (black, white) = (rgb(0, 0, 0), rgb(0xFF, 0xFF, 0xFF));
    if contrast(black, fill) >= contrast(white, fill) {
        black
    } else {
        white
    }
}

/// `c`, lightened (on a dark `bg`) or darkened (on a light one) just enough to reach
/// `ratio` against `bg`.
pub fn ensure_contrast(c: COLORREF, bg: COLORREF, ratio: f32, lighten: bool) -> COLORREF {
    let target = if lighten {
        rgb(0xFF, 0xFF, 0xFF)
    } else {
        rgb(0, 0, 0)
    };
    (0..=20)
        .map(|i| mix(c, target, i as f32 / 20.0))
        .find(|&m| contrast(m, bg) >= ratio)
        .unwrap_or(target)
}

/// The accents Windows uses for dark and light mode from an `AccentPalette` value
/// (8 colours of 4 bytes, `R G B A`, from lightest to darkest: Light3, Light2, Light1,
/// Accent, Dark1, Dark2, Dark3, unused).
pub fn accents_from_palette(bytes: &[u8]) -> Option<(COLORREF, COLORREF)> {
    if bytes.len() < 32 {
        return None;
    }
    let at = |i: usize| rgb(bytes[i * 4], bytes[i * 4 + 1], bytes[i * 4 + 2]);
    Some((at(1), at(4)))
}

// --- Reading Windows settings ---

fn reg_dword(key: PCWSTR, value: PCWSTR) -> Option<u32> {
    let mut data = 0u32;
    let mut size = size_of::<u32>() as u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key,
            value,
            RRF_RT_REG_DWORD,
            None,
            Some(&mut data as *mut _ as *mut _),
            Some(&mut size),
        )
    };
    r.is_ok().then_some(data)
}

fn reg_binary(key: PCWSTR, value: PCWSTR, flags: REG_ROUTINE_FLAGS) -> Option<Vec<u8>> {
    let mut buf = vec![0u8; 64];
    let mut size = buf.len() as u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key,
            value,
            flags,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut size),
        )
    };
    r.is_ok().then(|| {
        buf.truncate(size as usize);
        buf
    })
}

/// "Choose your app mode". Missing (very old Windows 10): dark, RustToys' original look.
fn read_apps_use_light_theme() -> bool {
    reg_dword(
        w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
        w!("AppsUseLightTheme"),
    )
    .is_some_and(|v| v != 0)
}

/// Accents for dark and light mode: the shades Windows computed (`AccentPalette`),
/// otherwise the plain accent colour (`DWM\AccentColor`, then the DWM colorization
/// colour), otherwise Windows' default blue. [`Theme::new`] fixes up the contrast.
fn read_accents() -> (COLORREF, COLORREF) {
    if let Some(pair) = reg_binary(
        w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Accent"),
        w!("AccentPalette"),
        RRF_RT_REG_BINARY,
    )
    .and_then(|b| accents_from_palette(&b))
    {
        return pair;
    }
    let base = reg_dword(w!("Software\\Microsoft\\Windows\\DWM"), w!("AccentColor"))
        .map(abgr_to_colorref)
        .or_else(|| unsafe {
            let (mut color, mut opaque) = (0u32, BOOL(0));
            DwmGetColorizationColor(&mut color, &mut opaque)
                .ok()
                .map(|_| argb_to_colorref(color))
        })
        .unwrap_or(DEFAULT_ACCENT);
    (base, base)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_registry_colours() {
        // AccentColor 0xFFD47800 is ABGR for #0078D4.
        assert_eq!(abgr_to_colorref(0xFFD4_7800), rgb(0x00, 0x78, 0xD4));
        // DwmGetColorizationColor 0xC40078D4 is ARGB for #0078D4.
        assert_eq!(argb_to_colorref(0xC400_78D4), rgb(0x00, 0x78, 0xD4));
    }

    #[test]
    fn reads_accent_palette() {
        let mut bytes = Vec::new();
        for i in 0..8u8 {
            bytes.extend_from_slice(&[i, 10 + i, 20 + i, 0xFF]);
        }
        let (dark, light) = accents_from_palette(&bytes).unwrap();
        assert_eq!(dark, rgb(1, 11, 21));
        assert_eq!(light, rgb(4, 14, 24));
        assert!(accents_from_palette(&bytes[..31]).is_none());
    }

    #[test]
    fn contrast_ratios() {
        let (black, white) = (rgb(0, 0, 0), rgb(255, 255, 255));
        assert!((contrast(black, white) - 21.0).abs() < 0.01);
        assert!((contrast(white, white) - 1.0).abs() < 0.001);
    }

    #[test]
    fn picks_readable_text_on_accent() {
        assert_eq!(text_on(rgb(0x60, 0xCD, 0xFF)), rgb(0, 0, 0));
        assert_eq!(text_on(rgb(0x00, 0x5F, 0xB8)), rgb(255, 255, 255));
        assert_eq!(text_on(rgb(0xFF, 0xD6, 0x0A)), rgb(0, 0, 0));
        // Whatever the fill, the choice reaches at least the WCAG AA ratio.
        for v in (0..=255u32).step_by(15) {
            for c in [
                rgb(v as u8, 0, 0),
                rgb(0, v as u8, 0),
                rgb(v as u8, v as u8, 0x80),
            ] {
                assert!(contrast(text_on(c), c) >= 4.5, "{:06X}", c.0);
            }
        }
    }

    #[test]
    fn accent_is_readable_in_both_modes() {
        let accents = [
            DEFAULT_ACCENT,
            rgb(0xFF, 0xD6, 0x0A), // yellow: too light for the light theme
            rgb(0x10, 0x10, 0x60), // navy: too dark for the dark theme
            rgb(0xE7, 0x48, 0x56),
            rgb(0x00, 0xCC, 0x6A),
            rgb(0x59, 0x59, 0x59), // a grey accent's Light2
            rgb(0x00, 0x00, 0x00), // AccentColor of a black accent
            rgb(0xFF, 0xFF, 0xFF),
        ];
        for a in accents {
            for dark in [true, false] {
                let t = Theme::new(dark, a);
                assert!(contrast(t.accent, t.bg) >= 4.5, "{:06X} dark={dark}", a.0);
                assert!(contrast(t.accent_text, t.accent) >= 4.5);
            }
        }
        // An accent that is already readable is kept as it is.
        assert_eq!(
            Theme::new(true, rgb(0x4C, 0xC2, 0xFF)).accent,
            rgb(0x4C, 0xC2, 0xFF)
        );
        assert_eq!(
            Theme::new(false, rgb(0x00, 0x5F, 0xB8)).accent,
            rgb(0x00, 0x5F, 0xB8)
        );
    }

    #[test]
    fn palettes_have_readable_text() {
        for dark in [true, false] {
            let t = Theme::new(dark, DEFAULT_ACCENT);
            for surface in [t.bg, t.card, t.chip, t.chip_hover, t.selected] {
                assert!(contrast(t.text, surface) >= 7.0, "dark={dark}");
                // Secondary text; on chips it only marks disabled hotkeys.
                assert!(
                    contrast(t.subtle, surface) >= 3.0,
                    "dark={dark} {:06X}",
                    surface.0
                );
            }
            for surface in [t.bg, t.card, t.selected] {
                assert!(
                    contrast(t.subtle, surface) >= 4.5,
                    "dark={dark} {:06X}",
                    surface.0
                );
            }
            for surface in [t.bg, t.card, t.chip] {
                assert!(contrast(t.danger, surface) >= 4.5, "dark={dark}");
            }
            assert!(contrast(t.danger_text, t.danger) >= 4.5);
        }
    }

    #[test]
    fn parses_preference() {
        assert_eq!(Preference::parse("System"), Some(Preference::System));
        assert_eq!(Preference::parse(" dark "), Some(Preference::Dark));
        assert_eq!(Preference::parse("LIGHT"), Some(Preference::Light));
        assert_eq!(Preference::parse("blue"), None);
        for p in [Preference::System, Preference::Dark, Preference::Light] {
            assert_eq!(Preference::parse(p.as_str()), Some(p));
            assert_eq!(Preference::from_u8(p.to_u8()), p);
        }
        assert_eq!(Preference::System.next().next().next(), Preference::System);
        assert!(Preference::System.is_dark(false));
        assert!(!Preference::System.is_dark(true));
        assert!(Preference::Dark.is_dark(true));
        assert!(!Preference::Light.is_dark(false));
    }
}
