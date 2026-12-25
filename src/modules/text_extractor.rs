//! Text Extractor: freeze the screen, drag a rectangle, get its text in the clipboard.
//!
//! Recognition uses the OCR engine built into Windows (`Windows.Media.Ocr`) on a worker
//! thread, in the language of `text_extractor.language` (`auto`: the user's profile
//! languages). `L` cycles the installed OCR languages while selecting. Lines are kept as
//! recognised or, with `text_extractor.lines = join`, merged into paragraphs. The frozen
//! screenshot and its buffers exist only while the overlay is open.

use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::Mutex;

use windows::core::{w, HSTRING, PCWSTR};
use windows::Globalization::Language;
use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::DataWriter;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    AlphaBlend, BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateDIBSection,
    CreateFontW, CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW, EndPaint, FillRect, GetDC,
    InvalidateRect, ReleaseDC, RoundRect, SelectObject, SetBkMode, SetBrushOrgEx, SetStretchBltMode,
    SetTextColor, StretchBlt, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, CAPTUREBLT,
    CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DIB_RGB_COLORS, DT_CENTER, DT_NOPREFIX,
    DT_SINGLELINE, DT_VCENTER, FW_NORMAL, HALFTONE, HBITMAP, HDC, HFONT, HGDIOBJ, OUT_DEFAULT_PRECIS,
    PAINTSTRUCT, SRCCOPY, TRANSPARENT,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, VK_ESCAPE};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetSystemMetrics, LoadCursorW, RegisterClassExW,
    SetForegroundWindow, SetWindowPos, HWND_TOPMOST, IDC_CROSS, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SWP_SHOWWINDOW, WM_ACTIVATE, WM_ERASEBKGND, WM_KEYDOWN,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCDESTROY, WM_PAINT, WM_RBUTTONUP, WNDCLASSEXW,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use super::Module;
use crate::config::Config;
use crate::util::{rgb, scale, utf16};

const CLASS: PCWSTR = w!("RustToysTextExtractor");
/// How dark the frozen screen gets outside the selection (0-255).
const DIM_ALPHA: u8 = 130;
/// Small selections are upscaled before OCR: tiny glyphs recognise badly.
const UPSCALE_BELOW: i32 = 120;

struct Overlay {
    hwnd: HWND,
    /// The frozen screen, and a dimmed copy of it.
    shot_dc: HDC,
    shot_bmp: HBITMAP,
    shot_old: HGDIOBJ,
    dim_dc: HDC,
    dim_bmp: HBITMAP,
    dim_old: HGDIOBJ,
    anchor: Option<POINT>,
    /// Set once the overlay got focus. Launched from a background process (`--run`),
    /// Windows may refuse it focus: it must not then close on the first "deactivate".
    activated: bool,
    current: POINT,
    hint_font: HFONT,
    dpi: u32,
    /// Installed OCR languages (`tag`, display name), read when the overlay opens.
    langs: Vec<(String, String)>,
}

static OVERLAY: AtomicPtr<Overlay> = AtomicPtr::new(std::ptr::null_mut());

struct Options {
    /// BCP-47 tag of the OCR language; `None` for the user's profile languages.
    language: Option<String>,
    /// Merge lines into paragraphs instead of keeping the recognised line breaks.
    join: bool,
}

/// Read by the UI thread and the OCR worker. `L` in the overlay changes `language` for
/// the rest of the session (until the module is switched off or settings are reloaded).
static OPTIONS: Mutex<Options> = Mutex::new(Options {
    language: None,
    join: false,
});

fn options() -> std::sync::MutexGuard<'static, Options> {
    OPTIONS.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Default)]
pub struct TextExtractor;

/// `text_extractor.language`: `auto` (or empty) means the user's profile languages.
fn parse_language(value: &str) -> Option<String> {
    let v = value.trim();
    (!v.is_empty() && !v.eq_ignore_ascii_case("auto")).then(|| v.to_string())
}

/// Whether Windows has an OCR engine for `tag`. `Err` if the tag is not a language.
fn language_supported(tag: &str) -> windows::core::Result<bool> {
    let tag = HSTRING::from(tag);
    if !Language::IsWellFormed(&tag)? {
        return Err(windows::core::Error::empty());
    }
    OcrEngine::IsLanguageSupported(&Language::CreateLanguage(&tag)?)
}

/// The OCR languages installed on this PC, as (`tag`, display name).
fn installed_languages() -> Vec<(String, String)> {
    let Ok(list) = OcrEngine::AvailableRecognizerLanguages() else {
        return Vec::new();
    };
    list.into_iter()
        .filter_map(|l| {
            let tag = l.LanguageTag().ok()?.to_string();
            let name = l
                .DisplayName()
                .map(|n| n.to_string())
                .unwrap_or_else(|_| tag.clone());
            Some((tag, name))
        })
        .collect()
}

const ADD_LANGUAGE_HELP: &str =
    "Add one in Windows Settings > Time & language > Language & region (with \"Optical character recognition\").";

impl Module for TextExtractor {
    fn id(&self) -> &'static str {
        "text_extractor"
    }
    fn name(&self) -> &'static str {
        "Text Extractor"
    }
    fn description(&self) -> &'static str {
        "Select an area of the screen and copy the text in it (OCR)"
    }
    fn glyph(&self) -> char {
        '\u{E8D2}' // Font
    }
    fn default_hotkey(&self) -> Option<&'static str> {
        Some("Win+Shift+T")
    }
    fn default_options(&self, cfg: &mut Config) {
        cfg.set_default("text_extractor.language", "auto");
        cfg.set_default("text_extractor.lines", "keep");
    }
    fn options(&self) -> &'static [crate::modules::OptionSpec] {
        use crate::modules::OptionSpec as O;
        const OPTIONS: &[O] = &[
            O::text(
                "language",
                "OCR language",
                "auto (your profile languages) or a language tag such as it-IT or en-US",
            ),
            O::choice(
                "lines",
                "Line breaks",
                "Keep the lines as on screen, or join them into paragraphs",
                &[("keep", "Keep"), ("join", "Join")],
            ),
        ];
        OPTIONS
    }
    fn enable(&mut self, cfg: &Config) {
        let mut language = parse_language(&cfg.str("text_extractor.language", "auto"));
        if let Some(tag) = &language {
            let problem = match language_supported(tag) {
                Ok(true) => None,
                Ok(false) => Some(format!("OCR for \"{tag}\" is not installed. {ADD_LANGUAGE_HELP}")),
                Err(_) => Some(format!("\"{tag}\" is not a language tag (try it-IT or en-US).")),
            };
            if let Some(problem) = problem {
                crate::notify(
                    "Text Extractor",
                    &format!("{problem} Using your profile languages for now."),
                );
                language = None;
            }
        }
        let lines = cfg.str("text_extractor.lines", "keep");
        *options() = Options {
            language,
            join: lines.trim().eq_ignore_ascii_case("join"),
        };
        unsafe {
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(overlay_proc),
                hInstance: hinst.into(),
                hCursor: LoadCursorW(None, IDC_CROSS).unwrap_or_default(),
                lpszClassName: CLASS,
                ..Default::default()
            };
            RegisterClassExW(&wc);
        }
    }
    fn disable(&mut self) {
        close();
    }
    /// A second press while selecting cancels.
    fn activate(&mut self) {
        if OVERLAY.load(Ordering::Relaxed).is_null() {
            open();
        } else {
            close();
        }
    }
    fn in_tray(&self) -> bool {
        true
    }
}

fn open() {
    unsafe {
        let (x, y) = (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
        );
        let (w, h) = (
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        );

        // Freeze every monitor at once.
        let screen = GetDC(None);
        let shot_dc = CreateCompatibleDC(Some(screen));
        let shot_bmp = CreateCompatibleBitmap(screen, w, h);
        let shot_old = SelectObject(shot_dc, shot_bmp.into());
        let _ = BitBlt(shot_dc, 0, 0, w, h, Some(screen), x, y, SRCCOPY | CAPTUREBLT);

        let dim_dc = CreateCompatibleDC(Some(screen));
        let dim_bmp = CreateCompatibleBitmap(screen, w, h);
        let dim_old = SelectObject(dim_dc, dim_bmp.into());
        let _ = BitBlt(dim_dc, 0, 0, w, h, Some(shot_dc), 0, 0, SRCCOPY);
        // Darken: blend a stretched 1x1 black bitmap at constant alpha.
        let black_dc = CreateCompatibleDC(Some(screen));
        let black = CreateCompatibleBitmap(screen, 1, 1);
        let black_old = SelectObject(black_dc, black.into());
        fill(
            black_dc,
            RECT {
                left: 0,
                top: 0,
                right: 1,
                bottom: 1,
            },
            rgb(0, 0, 0),
        );
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: DIM_ALPHA,
            AlphaFormat: 0,
        };
        let _ = AlphaBlend(dim_dc, 0, 0, w, h, black_dc, 0, 0, 1, 1, blend);
        SelectObject(black_dc, black_old);
        let _ = DeleteObject(black.into());
        let _ = DeleteDC(black_dc);
        ReleaseDC(None, screen);

        let overlay = Box::into_raw(Box::new(Overlay {
            hwnd: HWND::default(),
            shot_dc,
            shot_bmp,
            shot_old,
            dim_dc,
            dim_bmp,
            dim_old,
            anchor: None,
            activated: false,
            current: POINT::default(),
            hint_font: HFONT::default(),
            dpi: 96,
            langs: installed_languages(),
        }));
        OVERLAY.store(overlay, Ordering::Relaxed);
        let o = &mut *overlay;

        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            CLASS,
            w!("RustToys Text Extractor"),
            WS_POPUP,
            x,
            y,
            w,
            h,
            None,
            None,
            Some(hinst.into()),
            None,
        ) else {
            free(overlay);
            return;
        };
        o.hwnd = hwnd;
        o.dpi = GetDpiForWindow(hwnd).max(96);
        o.hint_font = CreateFontW(
            -scale(15, o.dpi),
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            0,
            w!("Segoe UI"),
        );
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_SHOWWINDOW);
        let _ = SetForegroundWindow(hwnd);
    }
}

fn close() {
    let ptr = OVERLAY.load(Ordering::Relaxed);
    if let Some(o) = unsafe { ptr.as_ref() } {
        unsafe {
            let _ = DestroyWindow(o.hwnd); // WM_NCDESTROY frees everything
        }
    }
}

fn free(ptr: *mut Overlay) {
    if ptr.is_null() {
        return;
    }
    unsafe {
        let o = Box::from_raw(ptr);
        SelectObject(o.shot_dc, o.shot_old);
        SelectObject(o.dim_dc, o.dim_old);
        let _ = DeleteObject(o.shot_bmp.into());
        let _ = DeleteObject(o.dim_bmp.into());
        let _ = DeleteDC(o.shot_dc);
        let _ = DeleteDC(o.dim_dc);
        let _ = DeleteObject(o.hint_font.into());
    }
}

fn selection(o: &Overlay) -> Option<RECT> {
    let a = o.anchor?;
    let b = o.current;
    Some(RECT {
        left: a.x.min(b.x),
        top: a.y.min(b.y),
        right: a.x.max(b.x) + 1,
        bottom: a.y.max(b.y) + 1,
    })
}

fn paint(o: &Overlay, dc: HDC, clip: RECT) {
    unsafe {
        let (cw, ch) = (clip.right - clip.left, clip.bottom - clip.top);
        // Compose only the dirty part off-screen, then blit it: no flicker.
        let buf_dc = CreateCompatibleDC(Some(dc));
        let buf = CreateCompatibleBitmap(dc, cw, ch);
        let old = SelectObject(buf_dc, buf.into());
        let _ = BitBlt(buf_dc, 0, 0, cw, ch, Some(o.dim_dc), clip.left, clip.top, SRCCOPY);
        let off = |r: RECT| RECT {
            left: r.left - clip.left,
            top: r.top - clip.top,
            right: r.right - clip.left,
            bottom: r.bottom - clip.top,
        };

        if let Some(sel) = selection(o) {
            let s = off(sel);
            let _ = BitBlt(
                buf_dc,
                s.left,
                s.top,
                s.right - s.left,
                s.bottom - s.top,
                Some(o.shot_dc),
                sel.left,
                sel.top,
                SRCCOPY,
            );
            let t = scale(2, o.dpi);
            for edge in [
                RECT {
                    bottom: s.top + t,
                    top: s.top - t,
                    ..s
                },
                RECT {
                    top: s.bottom - t,
                    bottom: s.bottom + t,
                    ..s
                },
                RECT {
                    right: s.left + t,
                    left: s.left - t,
                    ..s
                },
                RECT {
                    left: s.right - t,
                    right: s.right + t,
                    ..s
                },
            ] {
                fill(buf_dc, edge, crate::ui::theme().accent);
            }
        } else {
            // Hint pill, top centre of the primary-relative virtual screen.
            let hint = hint_rect(o);
            let h = off(hint);
            let t = crate::ui::theme();
            let brush = CreateSolidBrush(t.bg);
            let pen = windows::Win32::Graphics::Gdi::CreatePen(
                windows::Win32::Graphics::Gdi::PS_SOLID,
                1,
                t.border,
            );
            let ob = SelectObject(buf_dc, brush.into());
            let op = SelectObject(buf_dc, pen.into());
            let r = scale(18, o.dpi);
            let _ = RoundRect(buf_dc, h.left, h.top, h.right, h.bottom, r, r);
            SelectObject(buf_dc, ob);
            SelectObject(buf_dc, op);
            let _ = DeleteObject(brush.into());
            let _ = DeleteObject(pen.into());
            SelectObject(buf_dc, o.hint_font.into());
            SetTextColor(buf_dc, t.text);
            SetBkMode(buf_dc, TRANSPARENT);
            let mut t = utf16(&hint_text(o));
            let mut hr = h;
            DrawTextW(
                buf_dc,
                &mut t,
                &mut hr,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
        }

        let _ = BitBlt(dc, clip.left, clip.top, cw, ch, Some(buf_dc), 0, 0, SRCCOPY);
        SelectObject(buf_dc, old);
        let _ = DeleteObject(buf.into());
        let _ = DeleteDC(buf_dc);
    }
}

fn hint_rect(o: &Overlay) -> RECT {
    // Centre on the primary monitor, which starts at virtual (0,0) minus the origin.
    let (vx, vy) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
        )
    };
    let primary_w = unsafe { GetSystemMetrics(windows::Win32::UI::WindowsAndMessaging::SM_CXSCREEN) };
    let w = unsafe {
        let dc = GetDC(Some(o.hwnd));
        let tw = crate::ui::text_width(dc, o.hint_font, &hint_text(o));
        ReleaseDC(Some(o.hwnd), dc);
        tw + scale(40, o.dpi)
    }
    .max(scale(300, o.dpi));
    let left = -vx + (primary_w - w) / 2;
    let top = -vy + scale(32, o.dpi);
    RECT {
        left,
        top,
        right: left + w,
        bottom: top + scale(40, o.dpi),
    }
}

/// The hint pill: what to do, and the OCR language (`L` changes it when there is a choice).
fn hint_text(o: &Overlay) -> String {
    let language = options().language.clone();
    let name = match &language {
        None => "auto".to_string(),
        Some(tag) => o
            .langs
            .iter()
            .find(|(t, _)| t.eq_ignore_ascii_case(tag))
            .map(|(_, n)| n.clone())
            .unwrap_or_else(|| tag.clone()),
    };
    if o.langs.len() > 1 || language.is_some() {
        format!("Drag over the text to copy  ·  L  language: {name}  ·  Esc to cancel")
    } else {
        "Drag over the text to copy  ·  Esc to cancel".to_string()
    }
}

/// `L`: auto → each installed OCR language → auto.
fn cycle_language(o: &Overlay) {
    let mut opts = options();
    let tags: Vec<&str> = o.langs.iter().map(|(t, _)| t.as_str()).collect();
    opts.language = next_language(&tags, opts.language.as_deref()).map(str::to_string);
}

/// The language after `current` in the cycle `auto, tags[0], tags[1], ..., auto`.
fn next_language<'a>(tags: &[&'a str], current: Option<&str>) -> Option<&'a str> {
    let i = match current {
        None => 0,
        Some(c) => tags
            .iter()
            .position(|t| t.eq_ignore_ascii_case(c))
            .map_or(0, |i| i + 1),
    };
    tags.get(i).copied()
}

/// Copies the selected pixels (upscaled if small) as tightly packed BGRA rows.
fn grab(o: &Overlay, sel: RECT) -> (Vec<u8>, i32, i32) {
    let (w, h) = (sel.right - sel.left, sel.bottom - sel.top);
    let k = if h < UPSCALE_BELOW {
        3
    } else if h < 2 * UPSCALE_BELOW {
        2
    } else {
        1
    };
    let (tw, th) = (w * k, h * k);
    unsafe {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: tw,
                biHeight: -th, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let Ok(dib) = CreateDIBSection(Some(o.shot_dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
            return (Vec::new(), 0, 0);
        };
        let dc = CreateCompatibleDC(Some(o.shot_dc));
        let old = SelectObject(dc, dib.into());
        SetStretchBltMode(dc, HALFTONE);
        let _ = SetBrushOrgEx(dc, 0, 0, None);
        let _ = StretchBlt(
            dc,
            0,
            0,
            tw,
            th,
            Some(o.shot_dc),
            sel.left,
            sel.top,
            w,
            h,
            SRCCOPY,
        );
        let len = (tw * th * 4) as usize;
        let mut pixels = std::slice::from_raw_parts(bits as *const u8, len).to_vec();
        for px in pixels.as_chunks_mut::<4>().0 {
            px[3] = 255; // GDI leaves alpha at 0
        }
        SelectObject(dc, old);
        let _ = DeleteDC(dc);
        let _ = DeleteObject(dib.into());
        (pixels, tw, th)
    }
}

fn recognize(pixels: &[u8], w: i32, h: i32) -> windows::core::Result<String> {
    let writer = DataWriter::new()?;
    writer.WriteBytes(pixels)?;
    let buffer = writer.DetachBuffer()?;
    let bitmap = SoftwareBitmap::CreateCopyWithAlphaFromBuffer(
        &buffer,
        BitmapPixelFormat::Bgra8,
        w,
        h,
        BitmapAlphaMode::Premultiplied,
    )?;
    let (language, join) = {
        let o = options();
        (o.language.clone(), o.join)
    };
    let engine = match &language {
        Some(tag) => OcrEngine::TryCreateFromLanguage(&Language::CreateLanguage(&HSTRING::from(tag))?),
        None => OcrEngine::TryCreateFromUserProfileLanguages(),
    }
    .map_err(|_| {
        let what = match &language {
            Some(tag) => format!("no OCR engine for \"{tag}\""),
            None => "none of your Windows languages has OCR installed".to_string(),
        };
        windows::core::Error::new(
            windows::Win32::Foundation::E_FAIL,
            format!("{what}. {ADD_LANGUAGE_HELP}"),
        )
    })?;
    let result = engine.RecognizeAsync(&bitmap)?.join()?;
    let mut lines = Vec::new();
    for line in result.Lines()? {
        let text = line.Text()?.to_string();
        // The line's vertical extent, from its words: used to find paragraph breaks.
        let (mut top, mut bottom) = (f32::MAX, f32::MIN);
        for word in line.Words()? {
            let r = word.BoundingRect()?;
            top = top.min(r.Y);
            bottom = bottom.max(r.Y + r.Height);
        }
        if top > bottom {
            (top, bottom) = (0.0, 0.0);
        }
        lines.push(TextLine { text, top, bottom });
    }
    Ok(if join {
        join_lines(&lines)
    } else {
        lines
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>()
            .join("\r\n")
    })
}

/// Runs OCR off the UI thread, then fills the clipboard and reports back.
fn extract(pixels: Vec<u8>, w: i32, h: i32) {
    std::thread::spawn(move || unsafe {
        let com = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        match recognize(&pixels, w, h) {
            Ok(text) if !text.trim().is_empty() => {
                if crate::util::set_clipboard_text(HWND::default(), &text) {
                    let preview: String = text.chars().take(80).collect();
                    crate::notify("Text copied", &preview);
                }
            }
            Ok(_) => crate::notify("Text Extractor", "No text recognised in the selected area."),
            Err(e) => crate::notify(
                "Text Extractor",
                &format!("OCR is not available: {}", e.message()),
            ),
        }
        if com {
            CoUninitialize();
        }
    });
}

unsafe extern "system" fn overlay_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(o) = OVERLAY.load(Ordering::Relaxed).as_mut() else {
        return DefWindowProcW(hwnd, msg, wp, lp);
    };
    let point = || POINT {
        x: (lp.0 & 0xFFFF) as i16 as i32,
        y: (lp.0 >> 16 & 0xFFFF) as i16 as i32,
    };
    // Repaints the union of the old and new selection (plus border).
    let invalidate_sel = |o: &Overlay, before: Option<RECT>| {
        let m = scale(4, o.dpi);
        for r in [before, selection(o)].into_iter().flatten() {
            let r = RECT {
                left: r.left - m,
                top: r.top - m,
                right: r.right + m,
                bottom: r.bottom + m,
            };
            let _ = InvalidateRect(Some(hwnd), Some(&r), false);
        }
    };
    match msg {
        WM_ERASEBKGND => return LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            paint(o, dc, ps.rcPaint);
            let _ = EndPaint(hwnd, &ps);
        }
        WM_LBUTTONDOWN => {
            o.anchor = Some(point());
            o.current = point();
            SetCapture(hwnd);
            let _ = InvalidateRect(Some(hwnd), Some(&hint_rect(o)), false);
            invalidate_sel(o, None);
        }
        WM_MOUSEMOVE if o.anchor.is_some() => {
            let before = selection(o);
            o.current = point();
            invalidate_sel(o, before);
        }
        WM_LBUTTONUP if o.anchor.is_some() => {
            let _ = ReleaseCapture();
            o.current = point();
            let sel = selection(o).unwrap_or_default();
            if sel.right - sel.left >= 6 && sel.bottom - sel.top >= 6 {
                let (pixels, w, h) = grab(o, sel);
                close();
                if w > 0 {
                    extract(pixels, w, h);
                }
            } else {
                let before = selection(o);
                o.anchor = None;
                invalidate_sel(o, before);
                let _ = InvalidateRect(Some(hwnd), Some(&hint_rect(o)), false);
            }
        }
        WM_RBUTTONUP => close(),
        WM_KEYDOWN if wp.0 as u16 == VK_ESCAPE.0 => close(),
        WM_KEYDOWN if wp.0 == b'L' as usize && !o.langs.is_empty() => {
            let _ = InvalidateRect(Some(hwnd), Some(&hint_rect(o)), false);
            cycle_language(o);
            let _ = InvalidateRect(Some(hwnd), Some(&hint_rect(o)), false);
        }
        WM_ACTIVATE if wp.0 & 0xFFFF != 0 => o.activated = true,
        WM_ACTIVATE if o.activated => close(), // clicked into another window
        WM_NCDESTROY => {
            free(OVERLAY.swap(std::ptr::null_mut(), Ordering::Relaxed));
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}

unsafe fn fill(dc: HDC, r: RECT, c: COLORREF) {
    let b = CreateSolidBrush(c);
    FillRect(dc, &r, b);
    let _ = DeleteObject(b.into());
}

// ---------------------------------------------------------------------------
// Joining lines (pure, unit-tested)

/// A recognised line and its vertical extent in the image (0, 0 when unknown).
struct TextLine {
    text: String,
    top: f32,
    bottom: f32,
}

/// A vertical gap wider than this share of the typical line height starts a paragraph.
const PARAGRAPH_GAP: f32 = 0.8;

/// Merges lines into paragraphs (`\r\n` between paragraphs). A new paragraph starts where
/// the gap to the previous line is clearly wider than usual, or where the text goes back
/// up (a new column). Within a paragraph lines are joined with a space, or with nothing
/// after a hyphenated word (see [`join_pair`]).
fn join_lines(lines: &[TextLine]) -> String {
    let mut heights: Vec<f32> = lines
        .iter()
        .map(|l| l.bottom - l.top)
        .filter(|&h| h > 0.0)
        .collect();
    heights.sort_by(f32::total_cmp);
    let typical = heights.get(heights.len() / 2).copied().unwrap_or(0.0);

    let mut out = String::new();
    let mut prev: Option<&TextLine> = None;
    for line in lines {
        let text = line.text.trim();
        if text.is_empty() {
            continue;
        }
        match prev {
            None => out.push_str(text),
            Some(p) => {
                let gap = line.top - p.bottom;
                let new_paragraph = typical > 0.0 && (gap > typical * PARAGRAPH_GAP || line.bottom <= p.top);
                if new_paragraph {
                    out.push_str("\r\n");
                    out.push_str(text);
                } else {
                    join_pair(&mut out, text);
                }
            }
        }
        prev = Some(line);
    }
    out
}

/// Appends `next` to the paragraph in `out`: `exam-` + `ple` → `example` when the next
/// line starts lowercase (a word split at the end of the line); `Jean-` + `Paul` keeps the
/// hyphen without a space; Chinese and Japanese join without a space; anything else gets
/// one space.
fn join_pair(out: &mut String, next: &str) {
    let first = next.chars().next().unwrap_or(' ');
    let mut tail = out.chars().rev();
    let last = tail.next().unwrap_or(' ');
    let before = tail.next().unwrap_or(' ');
    let hyphen = matches!(last, '-' | '\u{00AD}' | '\u{2010}');
    if hyphen && before.is_alphabetic() {
        if first.is_lowercase() {
            out.pop(); // dehyphenate
        } else if last == '\u{00AD}' {
            out.pop(); // a soft hyphen is never shown
        }
    } else if !(is_cjk(last) && is_cjk(first)) {
        out.push(' ');
    }
    out.push_str(next);
}

/// Scripts written without spaces between words (Han, kana, CJK punctuation).
fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x3000..=0x30FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0xFF00..=0xFFEF)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(text: &str, top: f32) -> TextLine {
        TextLine {
            text: text.into(),
            top,
            bottom: top + 10.0,
        }
    }

    #[test]
    fn joins_lines_of_a_paragraph() {
        let l = [line("The quick brown", 0.0), line("fox jumps.", 13.0)];
        assert_eq!(join_lines(&l), "The quick brown fox jumps.");
    }

    #[test]
    fn dehyphenates_words_split_across_lines() {
        let l = [line("an exam-", 0.0), line("ple of it", 13.0)];
        assert_eq!(join_lines(&l), "an example of it");
        // Capital after the hyphen: a compound name, the hyphen stays.
        let l = [line("Jean-", 0.0), line("Paul Sartre", 13.0)];
        assert_eq!(join_lines(&l), "Jean-Paul Sartre");
        // A dash on its own is not a split word.
        let l = [line("this -", 0.0), line("that", 13.0)];
        assert_eq!(join_lines(&l), "this - that");
        // Soft hyphen disappears either way.
        let l = [line("Bei\u{00AD}", 0.0), line("Spiel", 13.0)];
        assert_eq!(join_lines(&l), "BeiSpiel");
        // Accented lowercase letters count too.
        let l = [line("perché la cit-", 0.0), line("tà è bella", 13.0)];
        assert_eq!(join_lines(&l), "perché la città è bella");
    }

    #[test]
    fn wide_gaps_and_columns_start_paragraphs() {
        let l = [
            line("First paragraph", 0.0),
            line("goes on.", 13.0),
            line("Second one.", 40.0),
            // Back to the top: the next column.
            line("Column two", 0.0),
        ];
        assert_eq!(
            join_lines(&l),
            "First paragraph goes on.\r\nSecond one.\r\nColumn two"
        );
    }

    #[test]
    fn without_geometry_everything_is_one_paragraph() {
        let l = [
            TextLine {
                text: "a".into(),
                top: 0.0,
                bottom: 0.0,
            },
            TextLine {
                text: " b ".into(),
                top: 0.0,
                bottom: 0.0,
            },
            TextLine {
                text: "".into(),
                top: 0.0,
                bottom: 0.0,
            },
        ];
        assert_eq!(join_lines(&l), "a b");
        assert_eq!(join_lines(&[]), "");
    }

    #[test]
    fn cjk_joins_without_spaces() {
        let l = [line("日本語の", 0.0), line("テキスト", 13.0)];
        assert_eq!(join_lines(&l), "日本語のテキスト");
    }

    #[test]
    fn language_option_and_cycle() {
        assert_eq!(parse_language("auto"), None);
        assert_eq!(parse_language(" AUTO "), None);
        assert_eq!(parse_language(""), None);
        assert_eq!(parse_language(" it-IT "), Some("it-IT".into()));
        let tags = ["en-US", "it-IT"];
        assert_eq!(next_language(&tags, None), Some("en-US"));
        assert_eq!(next_language(&tags, Some("en-us")), Some("it-IT"));
        assert_eq!(next_language(&tags, Some("it-IT")), None, "back to auto");
        assert_eq!(next_language(&tags, Some("fr-FR")), Some("en-US"));
        assert_eq!(next_language(&[], None), None);
    }
}
