//! Image Resizer: "Resize pictures" in Explorer's context menu for pictures.
//!
//! While the module is enabled it registers a per-user verb for every file Windows
//! considers an image. Explorer starts one `rusttoys.exe --run image_resizer "<path>"`
//! per selected file; they all land in one small window where you pick a size. The
//! resizing uses WIC (the Windows Imaging Component, part of Windows) on a worker thread:
//! high-quality scaling, same format as the original, metadata (EXIF, orientation) kept
//! where the format allows it.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicPtr, Ordering};

use windows::core::{w, Interface, GUID, HSTRING, PCWSTR};
use windows::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, EndPaint,
    GetMonitorInfoW, InvalidateRect, MonitorFromPoint, SelectObject, SetBkMode, DT_CENTER, DT_END_ELLIPSIS,
    DT_LEFT, DT_RIGHT, DT_VCENTER, FW_NORMAL, FW_SEMIBOLD, HFONT, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    PAINTSTRUCT, SRCCOPY, TRANSPARENT,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatBmp, GUID_ContainerFormatGif, GUID_ContainerFormatJpeg,
    GUID_ContainerFormatPng, GUID_ContainerFormatTiff, GUID_WICPixelFormat8bppIndexed, IWICBitmapFrameEncode,
    IWICBitmapSource, IWICImagingFactory, IWICMetadataBlockReader, IWICMetadataBlockWriter,
    WICBitmapDitherTypeErrorDiffusion, WICBitmapDitherTypeNone, WICBitmapEncoderNoCache,
    WICBitmapInterpolationModeHighQualityCubic, WICBitmapPaletteTypeCustom, WICBitmapPaletteTypeMedianCut,
    WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::StructuredStorage::IPropertyBag2;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{RegDeleteTreeW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ};
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_ESCAPE, VK_RETURN, VK_UP};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow, GetClientRect, GetCursorPos,
    GetWindowLongPtrW, IsIconic, LoadCursorW, PostMessageW, RegisterClassExW, SendMessageW, SetCursor,
    SetForegroundWindow, SetWindowLongPtrW, ShowWindow, CREATESTRUCTW, GWLP_USERDATA, HICON, ICON_BIG,
    ICON_SMALL, IDC_ARROW, IDC_HAND, SW_RESTORE, SW_SHOW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CLOSE,
    WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCCREATE, WM_NCDESTROY, WM_PAINT, WM_SETCURSOR,
    WM_SETICON, WNDCLASSEXW, WS_CAPTION, WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU,
};

use super::Module;
use crate::config::Config;
use crate::ui::{apply_window_theme, draw_text, fill, font, round_rect, theme};
use crate::util::{app_icon, scale, wide};

const CLASS: PCWSTR = w!("RustToysImageResizer");
const VERB: &str = "RustToys.ImageResizer";
/// Progress from the worker: wParam = files done.
const WM_APP_PROGRESS: u32 = WM_APP + 1;
/// The worker finished: lParam = `Box<Outcome>`.
const WM_APP_DONE: u32 = WM_APP + 2;

const DEFAULT_PRESETS: &str = "Small 854x480; Medium 1366x768; Large 1920x1080; Phone 320x568; Half 50%";

// Layout, in 96-DPI pixels.
const WIDTH: i32 = 440;
const MARGIN: i32 = 20;
const HEADER: i32 = 84;
const ROW_H: i32 = 40;
const OPT_H: i32 = 36;
const FOOTER: i32 = 68;
const BUTTON_H: i32 = 32;

#[derive(Default)]
pub struct ImageResizer {
    presets: Vec<Preset>,
}

impl Module for ImageResizer {
    fn id(&self) -> &'static str {
        "image_resizer"
    }
    fn name(&self) -> &'static str {
        "Image Resizer"
    }
    fn description(&self) -> &'static str {
        "Right-click one or more pictures: resize them in one click, metadata included"
    }
    fn glyph(&self) -> char {
        '\u{EB9F}' // Photo
    }
    fn default_options(&self, cfg: &mut Config) {
        cfg.set_default("image_resizer.presets", DEFAULT_PRESETS);
    }
    fn options(&self) -> &'static [crate::modules::OptionSpec] {
        use crate::modules::OptionSpec as O;
        const OPTIONS: &[O] = &[O::text(
            "presets",
            "Presets",
            "Name WxH or Name N%, separated by ;",
        )];
        OPTIONS
    }
    fn enable(&mut self, cfg: &Config) {
        self.presets = parse_presets(&cfg.str("image_resizer.presets", DEFAULT_PRESETS));
        if self.presets.is_empty() {
            self.presets = parse_presets(DEFAULT_PRESETS);
        }
        set_context_menu(true);
    }
    fn disable(&mut self) {
        set_context_menu(false);
        close();
    }
    fn activate(&mut self) {
        crate::notify(
            "Image Resizer",
            "Select some pictures in File Explorer, right-click and choose \"Resize pictures\" \
             (on Windows 11 it is under \"Show more options\").",
        );
    }
    fn activate_with(&mut self, arg: &str) {
        let path = PathBuf::from(arg.trim().trim_matches('"'));
        if !path.is_file() {
            crate::notify("Image Resizer", &format!("\"{}\" is not a file.", path.display()));
            return;
        }
        match unsafe { WINDOW.load(Ordering::Relaxed).as_mut() } {
            // Explorer starts one process per selected file: gather them in one window.
            Some(win) if !win.working => {
                if !win.paths.contains(&path) {
                    win.paths.push(path);
                }
                win.refresh();
                win.bring_to_front();
            }
            Some(_) => crate::notify("Image Resizer", "Wait for the resize in progress to finish."),
            None => Window::open(vec![path], self.presets.clone()),
        }
    }
}

// ---------------------------------------------------------------------------
// Presets and geometry

#[derive(Clone, Copy, Debug, PartialEq)]
enum Size {
    /// Fit inside this box (either orientation).
    Box(u32, u32),
    Percent(u32),
}

#[derive(Clone, Debug, PartialEq)]
struct Preset {
    name: String,
    size: Size,
}

impl Preset {
    fn detail(&self) -> String {
        match self.size {
            Size::Box(w, h) => format!("{w} × {h}"),
            Size::Percent(p) => format!("{p}%"),
        }
    }

    /// Goes into the new file name: "photo (Medium).jpg".
    fn label(&self) -> &str {
        &self.name
    }
}

/// `"Small 854x480; Half 50%"`: a name, then `WxH` or `N%`. Bad entries are skipped.
fn parse_presets(s: &str) -> Vec<Preset> {
    s.split(';')
        .filter_map(|item| {
            let item = item.trim();
            let (name, spec) = item.rsplit_once(char::is_whitespace)?;
            let spec = spec.to_ascii_lowercase();
            let size = if let Some(p) = spec.strip_suffix('%') {
                Size::Percent(p.parse().ok().filter(|p| (1..=1000).contains(p))?)
            } else {
                let (w, h) = spec.split_once(['x', '×'])?;
                let (w, h): (u32, u32) = (w.parse().ok()?, h.parse().ok()?);
                if w == 0 || h == 0 || w > 30_000 || h > 30_000 {
                    return None;
                }
                Size::Box(w, h)
            };
            let name = name.trim();
            (!name.is_empty()).then(|| Preset {
                name: name.to_string(),
                size,
            })
        })
        .collect()
}

/// New size of a `w`×`h` image. A box keeps the aspect ratio and follows the image's
/// orientation (a portrait photo fits 1080×1920 for the 1920×1080 preset); it only
/// enlarges smaller images when asked to.
fn fit(w: u32, h: u32, size: Size, enlarge: bool) -> (u32, u32) {
    match size {
        Size::Percent(p) => (
            ((w as u64 * p as u64 + 50) / 100).max(1) as u32,
            ((h as u64 * p as u64 + 50) / 100).max(1) as u32,
        ),
        Size::Box(bw, bh) => {
            let (bw, bh) = if (h > w) != (bh > bw) { (bh, bw) } else { (bw, bh) };
            let s = (bw as f64 / w as f64).min(bh as f64 / h as f64);
            if s >= 1.0 && !enlarge {
                return (w, h);
            }
            (
                ((w as f64 * s).round() as u32).max(1),
                ((h as f64 * s).round() as u32).max(1),
            )
        }
    }
}

/// `C:\photo.jpg` + "Medium" -> `C:\photo (Medium).jpg`, or `... (Medium) (2).jpg` if taken.
fn output_path(src: &Path, label: &str, ext: &str) -> PathBuf {
    let dir = src.parent().unwrap_or(Path::new("."));
    let stem = src
        .file_stem()
        .map_or_else(String::new, |s| s.to_string_lossy().into_owned());
    let mut n = 1;
    loop {
        let suffix = if n == 1 { String::new() } else { format!(" ({n})") };
        let p = dir.join(format!("{stem} ({label}){suffix}.{ext}"));
        if !p.exists() {
            return p;
        }
        n += 1;
    }
}

// ---------------------------------------------------------------------------
// Resizing with WIC (worker thread)

struct Job {
    paths: Vec<PathBuf>,
    preset: Preset,
    replace: bool,
    enlarge: bool,
}

struct Outcome {
    done: usize,
    errors: Vec<String>,
    /// Where the copies went (the first file's folder), for the notification.
    folder: Option<PathBuf>,
}

/// Encoder for the source format; formats Windows cannot write (HEIC, WebP, RAW...)
/// become JPEG.
fn encoder_for(container: GUID, src: &Path) -> (GUID, String) {
    let ext = src
        .extension()
        .map_or_else(String::new, |e| e.to_string_lossy().into_owned());
    for f in [
        GUID_ContainerFormatJpeg,
        GUID_ContainerFormatPng,
        GUID_ContainerFormatBmp,
        GUID_ContainerFormatGif,
        GUID_ContainerFormatTiff,
    ] {
        if container == f {
            return (f, ext);
        }
    }
    (GUID_ContainerFormatJpeg, "jpg".into())
}

unsafe fn resize_one(factory: &IWICImagingFactory, src: &Path, job: &Job) -> windows::core::Result<PathBuf> {
    let decoder = factory.CreateDecoderFromFilename(
        &HSTRING::from(src.as_os_str()),
        None,
        GENERIC_READ,
        WICDecodeMetadataCacheOnDemand,
    )?;
    let container = decoder.GetContainerFormat()?;
    let frame = decoder.GetFrame(0)?;
    let (mut w, mut h) = (0, 0);
    frame.GetSize(&mut w, &mut h)?;
    let (nw, nh) = fit(w, h, job.preset.size, job.enlarge);

    let scaler = factory.CreateBitmapScaler()?;
    scaler.Initialize(&frame, nw, nh, WICBitmapInterpolationModeHighQualityCubic)?;

    let (format, ext) = encoder_for(container, src);
    let same_format = format == container;
    // Replacing: write next to the original, swap once the decoder lets go of it.
    let dst = if job.replace && same_format {
        src.with_extension(format!("{ext}.rusttoys-tmp"))
    } else {
        output_path(src, job.preset.label(), &ext)
    };

    let result = (|| -> windows::core::Result<()> {
        let stream = factory.CreateStream()?;
        stream.InitializeFromFilename(&HSTRING::from(dst.as_os_str()), GENERIC_WRITE.0)?;
        let encoder = factory.CreateEncoder(&format, std::ptr::null())?;
        encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let mut fe: Option<IWICBitmapFrameEncode> = None;
        let mut props: Option<IPropertyBag2> = None;
        encoder.CreateNewFrame(&mut fe, &mut props)?;
        let fe = fe.ok_or_else(windows::core::Error::empty)?;
        fe.Initialize(props.as_ref())?;
        if same_format {
            // EXIF, orientation, colour profile... Not every format can take them.
            if let (Ok(writer), Ok(reader)) = (
                fe.cast::<IWICMetadataBlockWriter>(),
                frame.cast::<IWICMetadataBlockReader>(),
            ) {
                let _ = writer.InitializeFromBlockReader(&reader);
            }
        }
        fe.SetSize(nw, nh)?;
        let (mut dx, mut dy) = (96.0, 96.0);
        if frame.GetResolution(&mut dx, &mut dy).is_ok() && dx > 0.0 && dy > 0.0 {
            let _ = fe.SetResolution(dx, dy);
        }
        let source_format = scaler.GetPixelFormat()?;
        let mut pf = source_format;
        fe.SetPixelFormat(&mut pf)?;
        let source: IWICBitmapSource = if pf == source_format {
            scaler.cast()?
        } else {
            // The encoder wants another pixel format (no alpha in JPEG, a palette in GIF).
            let converter = factory.CreateFormatConverter()?;
            if pf == GUID_WICPixelFormat8bppIndexed {
                let palette = factory.CreatePalette()?;
                palette.InitializeFromBitmap(&scaler, 256, true)?;
                fe.SetPalette(&palette)?;
                converter.Initialize(
                    &scaler,
                    &pf,
                    WICBitmapDitherTypeErrorDiffusion,
                    &palette,
                    0.0,
                    WICBitmapPaletteTypeCustom,
                )?;
            } else {
                converter.Initialize(
                    &scaler,
                    &pf,
                    WICBitmapDitherTypeNone,
                    None,
                    0.0,
                    WICBitmapPaletteTypeMedianCut,
                )?;
            }
            converter.cast()?
        };
        fe.WriteSource(&source, std::ptr::null())?;
        fe.Commit()?;
        encoder.Commit()?;
        Ok(())
    })();
    // The scaler holds the frame, which holds the file open: release all three before
    // swapping the result in.
    drop(scaler);
    drop(frame);
    drop(decoder);
    if let Err(e) = result {
        let _ = std::fs::remove_file(&dst);
        return Err(e);
    }
    if job.replace && same_format {
        std::fs::rename(&dst, src).map_err(|e| {
            let _ = std::fs::remove_file(&dst);
            windows::core::Error::new(windows::core::HRESULT(0x8000_4005u32 as i32), e.to_string())
        })?;
        return Ok(src.to_path_buf());
    }
    Ok(dst)
}

fn run(job: Job, hwnd: isize) {
    let hwnd = HWND(hwnd as *mut _);
    let mut outcome = Outcome {
        done: 0,
        errors: Vec::new(),
        folder: job.paths.first().and_then(|p| p.parent()).map(Path::to_path_buf),
    };
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        match CoCreateInstance::<_, IWICImagingFactory>(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
        {
            Ok(factory) => {
                for (i, path) in job.paths.iter().enumerate() {
                    match resize_one(&factory, path, &job) {
                        Ok(_) => outcome.done += 1,
                        Err(e) => {
                            let name = path
                                .file_name()
                                .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                            let msg = e.message();
                            outcome.errors.push(if msg.is_empty() {
                                format!("{name}: unsupported format or damaged file")
                            } else {
                                format!("{name}: {msg}")
                            });
                        }
                    }
                    let _ = PostMessageW(Some(hwnd), WM_APP_PROGRESS, WPARAM(i + 1), LPARAM(0));
                }
            }
            Err(e) => outcome
                .errors
                .push(format!("WIC is not available: {}", e.message())),
        }
        CoUninitialize();
        let payload = Box::into_raw(Box::new(outcome));
        if PostMessageW(Some(hwnd), WM_APP_DONE, WPARAM(0), LPARAM(payload as isize)).is_err() {
            drop(Box::from_raw(payload)); // the window is gone
        }
    }
}

// ---------------------------------------------------------------------------
// Explorer integration

fn set_context_menu(on: bool) {
    let Ok(exe) = std::env::current_exe() else { return };
    let exe = exe.display().to_string();
    let key = format!("Software\\Classes\\SystemFileAssociations\\image\\shell\\{VERB}");
    unsafe {
        if !on {
            let _ = RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(key));
            return;
        }
        let set = |sub: &str, name: Option<&str>, value: &str| {
            let sub = wide(sub);
            let name = name.map(wide);
            let value = wide(value);
            let _ = RegSetKeyValueW(
                HKEY_CURRENT_USER,
                PCWSTR(sub.as_ptr()),
                name.as_ref().map_or(PCWSTR::null(), |n| PCWSTR(n.as_ptr())),
                REG_SZ.0,
                Some(value.as_ptr() as *const _),
                (value.len() * 2) as u32,
            );
        };
        set(&key, None, "Resize pictures");
        set(&key, Some("Icon"), &format!("\"{exe}\",0"));
        // Without this Explorer hides the entry when more than 15 files are selected.
        set(&key, Some("MultiSelectModel"), "Player");
        set(
            &format!("{key}\\command"),
            None,
            &format!("\"{exe}\" --run image_resizer \"%1\""),
        );
    }
}

// ---------------------------------------------------------------------------
// Window

#[derive(Clone, Copy, PartialEq)]
enum Hit {
    None,
    Preset(usize),
    Replace,
    Enlarge,
    Cancel,
    Resize,
}

struct Fonts {
    title: HFONT,
    body: HFONT,
    small: HFONT,
    glyph: HFONT,
}

impl Fonts {
    fn new(dpi: u32) -> Self {
        let f = |px: i32, weight: u32, face: PCWSTR| font(px, weight, face, dpi);
        Self {
            title: f(20, FW_SEMIBOLD.0, w!("Segoe UI")),
            body: f(14, FW_NORMAL.0, w!("Segoe UI")),
            small: f(12, FW_NORMAL.0, w!("Segoe UI")),
            glyph: f(12, FW_NORMAL.0, w!("Segoe Fluent Icons")),
        }
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        for f in [self.title, self.body, self.small, self.glyph] {
            unsafe {
                let _ = DeleteObject(f.into());
            }
        }
    }
}

struct Window {
    hwnd: HWND,
    dpi: u32,
    fonts: Fonts,
    app_icons: [HICON; 2],
    paths: Vec<PathBuf>,
    presets: Vec<Preset>,
    selected: usize,
    replace: bool,
    enlarge: bool,
    working: bool,
    progress: usize,
    hover: Hit,
}

static WINDOW: AtomicPtr<Window> = AtomicPtr::new(std::ptr::null_mut());

const STYLE: WINDOW_STYLE = WINDOW_STYLE(WS_OVERLAPPED.0 | WS_CAPTION.0 | WS_SYSMENU.0 | WS_MINIMIZEBOX.0);

impl Window {
    fn open(paths: Vec<PathBuf>, presets: Vec<Preset>) {
        unsafe {
            let Ok(hinst) = GetModuleHandleW(None) else { return };
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(wndproc),
                hInstance: hinst.into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: CLASS,
                ..Default::default()
            };
            RegisterClassExW(&wc);

            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let _ = GetMonitorInfoW(mon, &mut mi);
            let (mut dpi, mut _dy) = (96, 96);
            let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dpi, &mut _dy);

            // "Medium" is the usual choice.
            let selected = presets
                .iter()
                .position(|p| p.name.eq_ignore_ascii_case("medium"))
                .unwrap_or(0);
            let me = Box::into_raw(Box::new(Window {
                hwnd: HWND::default(),
                dpi,
                fonts: Fonts::new(dpi),
                app_icons: [app_icon(scale(32, dpi)), app_icon(scale(16, dpi))],
                paths,
                presets,
                selected,
                replace: false,
                enlarge: false,
                working: false,
                progress: 0,
                hover: Hit::None,
            }));
            let (w, h) = (*me).window_size();
            let work = mi.rcWork;
            let x = work.left + (work.right - work.left - w) / 2;
            let y = work.top + ((work.bottom - work.top - h) / 3).max(0);
            let Ok(hwnd) = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                CLASS,
                w!("Image Resizer"),
                STYLE,
                x,
                y,
                w,
                h,
                None,
                None,
                Some(hinst.into()),
                Some(me as *const _),
            ) else {
                drop(Box::from_raw(me));
                return;
            };
            WINDOW.store(me, Ordering::Relaxed);
            let win = &mut *me;
            win.hwnd = hwnd;
            apply_window_theme(hwnd);
            SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_BIG as usize)),
                Some(LPARAM(win.app_icons[0].0 as isize)),
            );
            SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_SMALL as usize)),
                Some(LPARAM(win.app_icons[1].0 as isize)),
            );
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
        }
    }

    fn s(&self, v: i32) -> i32 {
        scale(v, self.dpi)
    }

    fn client_height(&self) -> i32 {
        HEADER + self.presets.len() as i32 * ROW_H + 8 + 2 * OPT_H + FOOTER
    }

    fn window_size(&self) -> (i32, i32) {
        let mut r = RECT {
            left: 0,
            top: 0,
            right: self.s(WIDTH),
            bottom: self.s(self.client_height()),
        };
        unsafe {
            let _ = AdjustWindowRectExForDpi(&mut r, STYLE, false, WINDOW_EX_STYLE(0), self.dpi);
        }
        (r.right - r.left, r.bottom - r.top)
    }

    fn refresh(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn bring_to_front(&self) {
        unsafe {
            if IsIconic(self.hwnd).as_bool() {
                let _ = ShowWindow(self.hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(self.hwnd);
        }
    }

    fn preset_rect(&self, i: usize) -> RECT {
        let top = self.s(HEADER + i as i32 * ROW_H);
        RECT {
            left: self.s(MARGIN - 8),
            top,
            right: self.s(WIDTH - MARGIN + 8),
            bottom: top + self.s(ROW_H),
        }
    }

    fn option_rect(&self, i: i32) -> RECT {
        let top = self.s(HEADER + self.presets.len() as i32 * ROW_H + 8 + i * OPT_H);
        RECT {
            left: self.s(MARGIN - 8),
            top,
            right: self.s(WIDTH - MARGIN + 8),
            bottom: top + self.s(OPT_H),
        }
    }

    fn buttons(&self) -> (RECT, RECT) {
        let h = self.s(self.client_height());
        let bottom = h - self.s(20);
        let top = bottom - self.s(BUTTON_H);
        let right = self.s(WIDTH - MARGIN);
        let resize = RECT {
            left: right - self.s(140),
            top,
            right,
            bottom,
        };
        let cancel = RECT {
            left: resize.left - self.s(8 + 100),
            top,
            right: resize.left - self.s(8),
            bottom,
        };
        (cancel, resize)
    }

    fn hit(&self, pt: POINT) -> Hit {
        if self.working {
            return Hit::None;
        }
        let inside = |r: RECT| pt.x >= r.left && pt.x < r.right && pt.y >= r.top && pt.y < r.bottom;
        if let Some(i) = (0..self.presets.len()).find(|&i| inside(self.preset_rect(i))) {
            return Hit::Preset(i);
        }
        if inside(self.option_rect(0)) {
            return Hit::Replace;
        }
        if inside(self.option_rect(1)) {
            return Hit::Enlarge;
        }
        let (cancel, resize) = self.buttons();
        if inside(cancel) {
            return Hit::Cancel;
        }
        if inside(resize) {
            return Hit::Resize;
        }
        Hit::None
    }

    fn click(&mut self, pt: POINT) {
        match self.hit(pt) {
            Hit::Preset(i) => self.selected = i,
            Hit::Replace => self.replace = !self.replace,
            Hit::Enlarge => self.enlarge = !self.enlarge,
            Hit::Cancel => unsafe {
                let _ = DestroyWindow(self.hwnd);
                return;
            },
            Hit::Resize => self.start(),
            Hit::None => return,
        }
        self.refresh();
    }

    fn start(&mut self) {
        if self.working || self.paths.is_empty() {
            return;
        }
        self.working = true;
        self.progress = 0;
        self.hover = Hit::None;
        let job = Job {
            paths: self.paths.clone(),
            preset: self.presets[self.selected].clone(),
            replace: self.replace,
            enlarge: self.enlarge,
        };
        let hwnd = self.hwnd.0 as isize;
        std::thread::spawn(move || run(job, hwnd));
        self.refresh();
    }

    fn finish(&mut self, outcome: Outcome) {
        let n = outcome.done;
        let what = if n == 1 {
            "1 picture resized".to_string()
        } else {
            format!("{n} pictures resized")
        };
        let place = if self.replace {
            " (originals replaced)".to_string()
        } else {
            outcome
                .folder
                .map(|f| format!(" in {}", f.display()))
                .unwrap_or_default()
        };
        match outcome.errors.first() {
            None => crate::notify("Image Resizer", &format!("{what}{place}.")),
            Some(first) => {
                let more = match outcome.errors.len() {
                    1 => String::new(),
                    k => format!(" (and {} more errors)", k - 1),
                };
                crate::notify("Image Resizer", &format!("{what}. {first}{more}"));
            }
        }
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }

    fn title(&self) -> (String, String) {
        let name = |p: &PathBuf| {
            p.file_name()
                .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
        };
        match self.paths.as_slice() {
            [one] => (
                name(one),
                one.parent().map_or_else(String::new, |p| p.display().to_string()),
            ),
            many => (
                format!("{} pictures", many.len()),
                many.iter().map(name).collect::<Vec<_>>().join(", "),
            ),
        }
    }

    fn paint(&self) {
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(self.hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(self.hwnd, &mut rc);
            let dc = CreateCompatibleDC(Some(hdc));
            let bmp = CreateCompatibleBitmap(hdc, rc.right, rc.bottom);
            let old = SelectObject(dc, bmp.into());
            let t = theme();
            fill(dc, rc, t.bg);
            SetBkMode(dc, TRANSPARENT);
            let m = self.s(MARGIN);
            let f = &self.fonts;

            let (name, detail) = self.title();
            draw_text(
                dc,
                f.title,
                t.text,
                &name,
                RECT {
                    left: m,
                    top: self.s(16),
                    right: rc.right - m,
                    bottom: self.s(46),
                },
                DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
            );
            draw_text(
                dc,
                f.small,
                t.subtle,
                &detail,
                RECT {
                    left: m,
                    top: self.s(48),
                    right: rc.right - m,
                    bottom: self.s(68),
                },
                DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
            );

            let dim = |c| if self.working { t.subtle } else { c };
            for (i, p) in self.presets.iter().enumerate() {
                let r = self.preset_rect(i);
                if self.hover == Hit::Preset(i) {
                    round_rect(dc, r, self.s(6), t.card, None);
                }
                let mid = (r.top + r.bottom) / 2;
                let d = self.s(18);
                let radio = RECT {
                    left: m,
                    top: mid - d / 2,
                    right: m + d,
                    bottom: mid + d / 2,
                };
                if i == self.selected {
                    round_rect(dc, radio, d / 2, dim(t.accent), None);
                    let k = self.s(4);
                    let dot = RECT {
                        left: radio.left + d / 2 - k,
                        top: mid - k,
                        right: radio.left + d / 2 + k,
                        bottom: mid + k,
                    };
                    round_rect(dc, dot, k, t.accent_text, None);
                } else {
                    round_rect(dc, radio, d / 2, t.bg, Some(t.subtle));
                }
                let text = RECT {
                    left: radio.right + self.s(12),
                    top: r.top,
                    right: r.right - self.s(12),
                    bottom: r.bottom,
                };
                draw_text(
                    dc,
                    f.body,
                    dim(t.text),
                    &p.name,
                    text,
                    DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
                );
                draw_text(dc, f.body, t.subtle, &p.detail(), text, DT_RIGHT | DT_VCENTER);
            }

            for (i, (label, on)) in [
                ("Replace the originals", self.replace),
                ("Also enlarge smaller pictures", self.enlarge),
            ]
            .into_iter()
            .enumerate()
            {
                let r = self.option_rect(i as i32);
                let hovered = self.hover == if i == 0 { Hit::Replace } else { Hit::Enlarge };
                if hovered {
                    round_rect(dc, r, self.s(6), t.card, None);
                }
                let mid = (r.top + r.bottom) / 2;
                let d = self.s(18);
                let bx = RECT {
                    left: m,
                    top: mid - d / 2,
                    right: m + d,
                    bottom: mid + d / 2,
                };
                if on {
                    round_rect(dc, bx, self.s(4), dim(t.accent), None);
                    draw_text(dc, f.glyph, t.accent_text, "\u{E73E}", bx, DT_CENTER | DT_VCENTER);
                } else {
                    round_rect(dc, bx, self.s(4), t.bg, Some(t.subtle));
                }
                draw_text(
                    dc,
                    f.body,
                    dim(t.text),
                    label,
                    RECT {
                        left: bx.right + self.s(12),
                        top: r.top,
                        right: r.right,
                        bottom: r.bottom,
                    },
                    DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
                );
            }

            let (cancel, resize) = self.buttons();
            if self.working {
                let text = format!("Resizing… {} of {}", self.progress, self.paths.len());
                draw_text(
                    dc,
                    f.body,
                    t.accent,
                    &text,
                    RECT {
                        left: m,
                        top: resize.top,
                        right: resize.right,
                        bottom: resize.bottom,
                    },
                    DT_RIGHT | DT_VCENTER,
                );
            } else {
                let bg = if self.hover == Hit::Cancel {
                    t.chip_hover
                } else {
                    t.chip
                };
                round_rect(dc, cancel, self.s(5), bg, None);
                draw_text(dc, f.body, t.text, "Cancel", cancel, DT_CENTER | DT_VCENTER);
                round_rect(dc, resize, self.s(5), t.accent, None);
                draw_text(
                    dc,
                    f.body,
                    t.accent_text,
                    "Resize",
                    resize,
                    DT_CENTER | DT_VCENTER,
                );
            }

            let _ = BitBlt(hdc, 0, 0, rc.right, rc.bottom, Some(dc), 0, 0, SRCCOPY);
            SelectObject(dc, old);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(dc);
            let _ = EndPaint(self.hwnd, &ps);
        }
    }

    fn handle(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        let point = || POINT {
            x: (lp.0 & 0xFFFF) as i16 as i32,
            y: (lp.0 >> 16 & 0xFFFF) as i16 as i32,
        };
        match msg {
            WM_PAINT => self.paint(),
            WM_ERASEBKGND => return Some(LRESULT(1)),
            WM_APP_PROGRESS => {
                self.progress = wp.0;
                self.refresh();
            }
            WM_APP_DONE => {
                let outcome = unsafe { Box::from_raw(lp.0 as *mut Outcome) };
                self.finish(*outcome);
            }
            WM_MOUSEMOVE => {
                let hit = self.hit(point());
                if hit != self.hover {
                    self.hover = hit;
                    self.refresh();
                }
            }
            WM_SETCURSOR if (lp.0 & 0xFFFF) as u32 == 1 => unsafe {
                let cursor = if self.hover == Hit::None {
                    IDC_ARROW
                } else {
                    IDC_HAND
                };
                SetCursor(LoadCursorW(None, cursor).ok());
                return Some(LRESULT(1));
            },
            WM_LBUTTONUP => self.click(point()),
            WM_KEYDOWN if !self.working => {
                let n = self.presets.len();
                match wp.0 as u16 {
                    k if k == VK_ESCAPE.0 => unsafe {
                        let _ = DestroyWindow(self.hwnd);
                        return Some(LRESULT(0));
                    },
                    k if k == VK_RETURN.0 => self.start(),
                    k if k == VK_DOWN.0 => self.selected = (self.selected + 1) % n,
                    k if k == VK_UP.0 => self.selected = (self.selected + n - 1) % n,
                    _ => return None,
                }
                self.refresh();
            }
            // Closing while working would lose the result: let the worker finish.
            WM_CLOSE if self.working => {}
            WM_CLOSE => unsafe {
                let _ = DestroyWindow(self.hwnd);
            },
            _ => return None,
        }
        Some(LRESULT(0))
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        for icon in self.app_icons {
            unsafe {
                let _ = DestroyIcon(icon);
            }
        }
    }
}

fn close() {
    if let Some(win) = unsafe { WINDOW.load(Ordering::Relaxed).as_ref() } {
        unsafe {
            let _ = DestroyWindow(win.hwnd); // WM_NCDESTROY frees the rest
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lp.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
    }
    let me = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Window;
    if msg == WM_NCDESTROY {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        if !me.is_null() {
            WINDOW.store(std::ptr::null_mut(), Ordering::Relaxed);
            drop(Box::from_raw(me));
        }
    } else if let Some(win) = me.as_mut() {
        win.hwnd = hwnd;
        if let Some(r) = win.handle(msg, wp, lp) {
            return r;
        }
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_presets() {
        let p = parse_presets("Small 854x480; Half 50% ; Full HD 1920×1080; broken; Zero 0x5");
        assert_eq!(
            p,
            vec![
                Preset {
                    name: "Small".into(),
                    size: Size::Box(854, 480)
                },
                Preset {
                    name: "Half".into(),
                    size: Size::Percent(50)
                },
                Preset {
                    name: "Full HD".into(),
                    size: Size::Box(1920, 1080)
                },
            ]
        );
        assert_eq!(parse_presets(DEFAULT_PRESETS).len(), 5);
    }

    #[test]
    fn fits_inside_the_box() {
        let hd = Size::Box(1920, 1080);
        assert_eq!(fit(4000, 3000, hd, false), (1440, 1080));
        // Portrait photos follow their orientation.
        assert_eq!(fit(3000, 4000, hd, false), (1080, 1440));
        // Smaller images stay as they are unless enlarging is on.
        assert_eq!(fit(800, 600, hd, false), (800, 600));
        assert_eq!(fit(800, 600, hd, true), (1440, 1080));
        assert_eq!(fit(1001, 3, Size::Percent(50), false), (501, 2));
    }

    #[test]
    fn output_names_do_not_overwrite() {
        let dir = std::env::temp_dir().join(format!("rusttoys-resizer-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("photo.jpg");
        let first = output_path(&src, "Medium", "jpg");
        assert_eq!(first.file_name().unwrap(), "photo (Medium).jpg");
        std::fs::write(&first, b"x").unwrap();
        assert_eq!(
            output_path(&src, "Medium", "jpg").file_name().unwrap(),
            "photo (Medium) (2).jpg"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Writes a real PNG with WIC, then resizes it end to end.
    #[test]
    fn resizes_a_png_end_to_end() {
        use windows::Win32::Graphics::Imaging::GUID_WICPixelFormat32bppBGRA;
        let dir = std::env::temp_dir().join(format!("rusttoys-resize-e2e-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("test.png");
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let factory: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).unwrap();
            let (w, h) = (400u32, 300u32);
            let pixels: Vec<u8> = (0..w * h).flat_map(|i| [(i % 251) as u8, 80, 160, 255]).collect();
            let bitmap = factory
                .CreateBitmapFromMemory(w, h, &GUID_WICPixelFormat32bppBGRA, w * 4, &pixels)
                .unwrap();
            let stream = factory.CreateStream().unwrap();
            stream
                .InitializeFromFilename(&HSTRING::from(src.as_os_str()), GENERIC_WRITE.0)
                .unwrap();
            let encoder = factory
                .CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())
                .unwrap();
            encoder.Initialize(&stream, WICBitmapEncoderNoCache).unwrap();
            let mut fe = None;
            let mut props = None;
            encoder.CreateNewFrame(&mut fe, &mut props).unwrap();
            let fe: IWICBitmapFrameEncode = fe.unwrap();
            fe.Initialize(props.as_ref()).unwrap();
            fe.SetSize(w, h).unwrap();
            let mut pf = GUID_WICPixelFormat32bppBGRA;
            fe.SetPixelFormat(&mut pf).unwrap();
            fe.WriteSource(&bitmap, std::ptr::null()).unwrap();
            fe.Commit().unwrap();
            encoder.Commit().unwrap();
            drop((fe, encoder, stream));

            let job = Job {
                paths: vec![src.clone()],
                preset: Preset {
                    name: "Half".into(),
                    size: Size::Percent(50),
                },
                replace: false,
                enlarge: false,
            };
            let out = resize_one(&factory, &src, &job).unwrap();
            assert_eq!(out.file_name().unwrap(), "test (Half).png");
            let decoder = factory
                .CreateDecoderFromFilename(
                    &HSTRING::from(out.as_os_str()),
                    None,
                    GENERIC_READ,
                    WICDecodeMetadataCacheOnDemand,
                )
                .unwrap();
            let (mut ow, mut oh) = (0, 0);
            decoder.GetFrame(0).unwrap().GetSize(&mut ow, &mut oh).unwrap();
            assert_eq!((ow, oh), (200, 150));
            drop(decoder);

            // Replacing the original swaps the file in place.
            let job = Job { replace: true, ..job };
            assert_eq!(resize_one(&factory, &src, &job).unwrap(), src);
            let decoder = factory
                .CreateDecoderFromFilename(
                    &HSTRING::from(src.as_os_str()),
                    None,
                    GENERIC_READ,
                    WICDecodeMetadataCacheOnDemand,
                )
                .unwrap();
            decoder.GetFrame(0).unwrap().GetSize(&mut ow, &mut oh).unwrap();
            assert_eq!((ow, oh), (200, 150));
            assert!(!src.with_extension("png.rusttoys-tmp").exists());
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
