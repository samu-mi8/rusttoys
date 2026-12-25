//! Image Resizer: "Resize pictures" in Explorer's context menu for pictures.
//!
//! While the module is enabled it registers a per-user verb for every file Windows
//! considers an image. Explorer starts one `rusttoys.exe --run image_resizer "<path>"`
//! per selected file; they all land in one small window where you pick a size (a preset
//! or a custom width × height or percent) and a format (the original's, JPEG, PNG, BMP,
//! WebP when an encoder is installed). The resizing uses WIC (the Windows Imaging
//! Component, part of Windows) on a worker thread: high-quality scaling, metadata (EXIF,
//! orientation) kept where the format allows it, JPEG quality from
//! `image_resizer.jpeg_quality`, every frame of animated GIFs that stay GIFs.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::OnceLock;

use windows::core::{w, Interface, GUID, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    GENERIC_READ, GENERIC_WRITE, HWND, LPARAM, LRESULT, POINT, RECT, VARIANT_TRUE, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, EndPaint,
    GetMonitorInfoW, InvalidateRect, MonitorFromPoint, SelectObject, SetBkMode, DT_CENTER, DT_END_ELLIPSIS,
    DT_LEFT, DT_RIGHT, DT_VCENTER, FW_NORMAL, FW_SEMIBOLD, HFONT, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    PAINTSTRUCT, SRCCOPY, TRANSPARENT,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatBmp, GUID_ContainerFormatGif, GUID_ContainerFormatJpeg,
    GUID_ContainerFormatPng, GUID_ContainerFormatTiff, GUID_ContainerFormatWebp,
    GUID_WICPixelFormat32bppBGRA, GUID_WICPixelFormat32bppPBGRA, GUID_WICPixelFormat8bppIndexed,
    IWICBitmapDecoder, IWICBitmapEncoder, IWICBitmapEncoderInfo, IWICBitmapFrameEncode, IWICBitmapSource,
    IWICImagingFactory, IWICMetadataBlockReader, IWICMetadataBlockWriter, IWICMetadataQueryReader,
    IWICPixelFormatInfo2, WICBitmapDitherTypeErrorDiffusion, WICBitmapDitherTypeNone,
    WICBitmapEncoderNoCache, WICBitmapInterpolationModeHighQualityCubic, WICBitmapPaletteTypeCustom,
    WICBitmapPaletteTypeMedianCut, WICComponentEnumerateDefault, WICDecodeMetadataCacheOnDemand, WICEncoder,
};
use windows::Win32::System::Com::StructuredStorage::{IPropertyBag2, PROPBAG2, PROPVARIANT};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{RegDeleteTreeW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ};
use windows::Win32::System::Variant::{VARIANT, VT_BOOL, VT_R4, VT_UI1, VT_UI2};
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_ESCAPE, VK_RETURN, VK_SHIFT, VK_TAB, VK_UP};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow, GetClientRect, GetCursorPos,
    GetWindowLongPtrW, IsIconic, LoadCursorW, PostMessageW, RegisterClassExW, SendMessageW, SetCursor,
    SetForegroundWindow, SetWindowLongPtrW, ShowWindow, CREATESTRUCTW, GWLP_USERDATA, HICON, ICON_BIG,
    ICON_SMALL, IDC_ARROW, IDC_HAND, IDC_IBEAM, SW_RESTORE, SW_SHOW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP,
    WM_CHAR, WM_CLOSE, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCCREATE, WM_NCDESTROY,
    WM_PAINT, WM_SETCURSOR, WM_SETICON, WNDCLASSEXW, WS_CAPTION, WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU,
};

use super::Module;
use crate::config::Config;
use crate::ui::{apply_window_theme, draw_text, fill, font, round_rect, text_width, theme};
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

const DEFAULT_QUALITY: usize = 90;

#[derive(Default)]
pub struct ImageResizer {
    presets: Vec<Preset>,
    /// JPEG quality, 1-100.
    quality: u8,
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
        cfg.set_default("image_resizer.jpeg_quality", DEFAULT_QUALITY);
    }
    fn options(&self) -> &'static [crate::modules::OptionSpec] {
        use crate::modules::OptionSpec as O;
        const OPTIONS: &[O] = &[
            O::text("presets", "Presets", "Name WxH or Name N%, separated by ;"),
            O::int(
                "jpeg_quality",
                "JPEG quality",
                "1-100, for JPEG (and WebP) copies",
                1,
                100,
                5,
            ),
        ];
        OPTIONS
    }
    fn enable(&mut self, cfg: &Config) {
        self.quality = cfg
            .usize("image_resizer.jpeg_quality", DEFAULT_QUALITY)
            .clamp(1, 100) as u8;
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
            None => Window::open(vec![path], self.presets.clone(), self.quality),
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
    /// Typed in the window: fit inside `w`×`h` as typed (no orientation swap); a missing
    /// side follows the aspect ratio.
    Custom {
        w: Option<u32>,
        h: Option<u32>,
    },
}

/// Largest side the window and the presets accept.
const MAX_SIDE: u32 = 30_000;

/// The "Custom" fields of the window: width, height, percent (digits or empty). A percent
/// wins over width and height.
fn custom_size(w: &str, h: &str, percent: &str) -> Result<Size, &'static str> {
    let side = |s: &str| -> Result<Option<u32>, &'static str> {
        match s.trim() {
            "" => Ok(None),
            s => s
                .parse()
                .ok()
                .filter(|v| (1..=MAX_SIDE).contains(v))
                .map(Some)
                .ok_or("Sizes: 1 to 30000"),
        }
    };
    if !percent.trim().is_empty() {
        return percent
            .trim()
            .parse()
            .ok()
            .filter(|p| (1..=1000).contains(p))
            .map(Size::Percent)
            .ok_or("Percent: 1 to 1000");
    }
    match (side(w)?, side(h)?) {
        (None, None) => Err("Type a size or a percent"),
        (w, h) => Ok(Size::Custom { w, h }),
    }
}

/// What a size adds to the copy's name: "photo (800x600).jpg", "photo (800w).jpg".
fn size_label(size: Size) -> String {
    match size {
        Size::Box(w, h)
        | Size::Custom {
            w: Some(w),
            h: Some(h),
        } => format!("{w}x{h}"),
        Size::Percent(p) => format!("{p}%"),
        Size::Custom { w: Some(w), h: None } => format!("{w}w"),
        Size::Custom { w: None, h: Some(h) } => format!("{h}h"),
        Size::Custom { w: None, h: None } => "copy".into(),
    }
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
            other => size_label(other),
        }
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
                if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE {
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

/// New size of a `w`×`h` image. A preset box keeps the aspect ratio and follows the
/// image's orientation (a portrait photo fits 1080×1920 for the 1920×1080 preset); a
/// custom size is taken as typed. Both only enlarge smaller images when asked to; a
/// percent is applied as given (above 100 is asking).
fn fit(w: u32, h: u32, size: Size, enlarge: bool) -> (u32, u32) {
    let (w, h) = (w.max(1), h.max(1));
    let s = match size {
        Size::Percent(p) => {
            return (
                ((w as u64 * p as u64 + 50) / 100).max(1) as u32,
                ((h as u64 * p as u64 + 50) / 100).max(1) as u32,
            )
        }
        Size::Box(bw, bh) => {
            let (bw, bh) = if (h > w) != (bh > bw) { (bh, bw) } else { (bw, bh) };
            (bw as f64 / w as f64).min(bh as f64 / h as f64)
        }
        Size::Custom {
            w: Some(bw),
            h: Some(bh),
        } => (bw as f64 / w as f64).min(bh as f64 / h as f64),
        Size::Custom { w: Some(bw), h: None } => bw as f64 / w as f64,
        Size::Custom { w: None, h: Some(bh) } => bh as f64 / h as f64,
        Size::Custom { w: None, h: None } => return (w, h),
    };
    if s >= 1.0 && !enlarge {
        return (w, h);
    }
    (
        ((w as f64 * s).round() as u32).clamp(1, MAX_SIDE),
        ((h as f64 * s).round() as u32).clamp(1, MAX_SIDE),
    )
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

/// The format of the copies, chosen in the window.
#[derive(Clone, Copy, Debug, PartialEq)]
enum OutFormat {
    Same,
    Jpeg,
    Png,
    /// Listed only when an encoder is installed (Windows has a WebP decoder, not always an
    /// encoder).
    Webp,
    Bmp,
}

impl OutFormat {
    fn name(self) -> &'static str {
        match self {
            OutFormat::Same => "Same",
            OutFormat::Jpeg => "JPEG",
            OutFormat::Png => "PNG",
            OutFormat::Webp => "WebP",
            OutFormat::Bmp => "BMP",
        }
    }

    /// Container and file extension; `None` for "the original's".
    fn target(self) -> Option<(GUID, &'static str)> {
        match self {
            OutFormat::Same => None,
            OutFormat::Jpeg => Some((GUID_ContainerFormatJpeg, "jpg")),
            OutFormat::Png => Some((GUID_ContainerFormatPng, "png")),
            OutFormat::Webp => Some((GUID_ContainerFormatWebp, "webp")),
            OutFormat::Bmp => Some((GUID_ContainerFormatBmp, "bmp")),
        }
    }
}

struct Job {
    paths: Vec<PathBuf>,
    size: Size,
    /// Goes into the copies' names: "photo (Medium).jpg".
    label: String,
    replace: bool,
    enlarge: bool,
    format: OutFormat,
    /// JPEG (and WebP) quality, 1-100.
    quality: u8,
    /// A WebP encoder is installed, so WebP pictures can stay WebP.
    webp: bool,
}

struct Outcome {
    done: usize,
    errors: Vec<String>,
    /// Where the copies went (the first file's folder), for the notification.
    folder: Option<PathBuf>,
}

/// Encoder and extension of the copy. "Same" keeps the source format when Windows can
/// write it; the rest (HEIC, RAW, WebP without an encoder...) becomes JPEG. A chosen
/// format equal to the source's keeps the original extension (`.jpeg` stays `.jpeg`).
fn encoder_for(container: GUID, src: &Path, out: OutFormat, webp: bool) -> (GUID, String) {
    let ext = src
        .extension()
        .map_or_else(String::new, |e| e.to_string_lossy().into_owned());
    if let Some((f, f_ext)) = out.target() {
        return (f, if f == container { ext } else { f_ext.into() });
    }
    let writable = [
        GUID_ContainerFormatJpeg,
        GUID_ContainerFormatPng,
        GUID_ContainerFormatBmp,
        GUID_ContainerFormatGif,
        GUID_ContainerFormatTiff,
    ];
    if writable.contains(&container) || webp && container == GUID_ContainerFormatWebp {
        return (container, ext);
    }
    (GUID_ContainerFormatJpeg, "jpg".into())
}

/// Whether an encoder for WebP is installed (WIC component enumeration, done once on a
/// short-lived thread of its own so the caller's COM state does not matter).
fn webp_encoder_available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        std::thread::spawn(|| unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let found = (|| -> windows::core::Result<bool> {
                let factory: IWICImagingFactory =
                    CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
                let list = factory
                    .CreateComponentEnumerator(WICEncoder.0 as u32, WICComponentEnumerateDefault.0 as u32)?;
                loop {
                    let mut item = [None];
                    let mut fetched = 0;
                    if list.Next(&mut item, Some(&mut fetched)).is_err() || fetched == 0 {
                        return Ok(false);
                    }
                    let Some(info) = item[0]
                        .take()
                        .and_then(|u| u.cast::<IWICBitmapEncoderInfo>().ok())
                    else {
                        continue;
                    };
                    if info.GetContainerFormat()? == GUID_ContainerFormatWebp {
                        return Ok(true);
                    }
                }
            })()
            .unwrap_or(false);
            CoUninitialize();
            found
        })
        .join()
        .unwrap_or(false)
    })
}

/// Sets the encoder's `ImageQuality` option (0.0-1.0) from a 1-100 quality.
unsafe fn set_quality(props: &IPropertyBag2, quality: u8) -> windows::core::Result<()> {
    let mut name = wide("ImageQuality");
    let option = PROPBAG2 {
        pstrName: PWSTR(name.as_mut_ptr()),
        ..Default::default()
    };
    let mut value = VARIANT::default();
    let inner = &mut *value.Anonymous.Anonymous;
    inner.vt = VT_R4;
    inner.Anonymous.fltVal = quality.clamp(1, 100) as f32 / 100.0;
    props.Write(1, &option, &value)
}

/// Whether pixels of this WIC format can be transparent.
unsafe fn has_alpha(factory: &IWICImagingFactory, format: &GUID) -> bool {
    factory
        .CreateComponentInfo(format)
        .and_then(|i| i.cast::<IWICPixelFormatInfo2>())
        .and_then(|i| i.SupportsTransparency())
        .is_ok_and(|b| b.as_bool())
}

/// Blends straight-alpha BGRA pixels onto white and makes them opaque.
fn flatten_pixels(px: &mut [u8]) {
    for p in px.as_chunks_mut::<4>().0 {
        let a = p[3] as u32;
        for c in &mut p[..3] {
            *c = ((*c as u32 * a + 255 * (255 - a) + 127) / 255) as u8;
        }
        p[3] = 255;
    }
}

/// `source` as opaque BGRA on a white background, for formats without transparency
/// (JPEG): otherwise transparent areas turn black.
unsafe fn flatten_on_white(
    factory: &IWICImagingFactory,
    source: &IWICBitmapSource,
) -> windows::core::Result<IWICBitmapSource> {
    let (w, h, mut px) = bgra_pixels(factory, source)?;
    flatten_pixels(&mut px);
    factory
        .CreateBitmapFromMemory(w, h, &GUID_WICPixelFormat32bppBGRA, w * 4, &px)?
        .cast()
}

/// The pixels of `source` as straight-alpha BGRA.
unsafe fn bgra_pixels(
    factory: &IWICImagingFactory,
    source: &IWICBitmapSource,
) -> windows::core::Result<(u32, u32, Vec<u8>)> {
    let converter = factory.CreateFormatConverter()?;
    converter.Initialize(
        source,
        &GUID_WICPixelFormat32bppBGRA,
        WICBitmapDitherTypeNone,
        None,
        0.0,
        WICBitmapPaletteTypeMedianCut,
    )?;
    let (mut w, mut h) = (0, 0);
    converter.GetSize(&mut w, &mut h)?;
    let mut px = vec![0u8; w as usize * h as usize * 4];
    converter.CopyPixels(std::ptr::null(), w * 4, &mut px)?;
    Ok((w, h, px))
}

// -- Animated GIFs ------------------------------------------------------------

/// The full picture of an animated GIF as its frames are drawn: frames may cover only a
/// part of it and leave the rest from the frames before.
struct Canvas {
    w: u32,
    h: u32,
    /// Straight-alpha BGRA, transparent at first.
    px: Vec<u8>,
}

impl Canvas {
    fn new(w: u32, h: u32) -> Self {
        Self {
            w,
            h,
            px: vec![0; w as usize * h as usize * 4],
        }
    }

    /// Draws a `w`×`h` BGRA frame at (`left`, `top`); its transparent pixels show what is
    /// below. Parts outside the canvas are cut off.
    fn draw(&mut self, src: &[u8], w: u32, h: u32, left: u32, top: u32) {
        for y in 0..h.min(self.h.saturating_sub(top)) {
            for x in 0..w.min(self.w.saturating_sub(left)) {
                let s = ((y * w + x) * 4) as usize;
                if src[s + 3] == 0 {
                    continue;
                }
                let d = (((top + y) * self.w + left + x) * 4) as usize;
                self.px[d..d + 4].copy_from_slice(&src[s..s + 4]);
            }
        }
    }

    /// Disposal "restore to background": the frame's area becomes transparent.
    fn clear(&mut self, left: u32, top: u32, w: u32, h: u32) {
        for y in top..(top + h).min(self.h) {
            let row = (y * self.w) as usize * 4;
            let (from, to) = (left.min(self.w) as usize * 4, (left + w).min(self.w) as usize * 4);
            self.px[row + from..row + to].fill(0);
        }
    }

    fn has_transparency(&self) -> bool {
        self.px.as_chunks::<4>().0.iter().any(|p| p[3] == 0)
    }
}

fn pv_u8(v: u8) -> PROPVARIANT {
    let mut pv = PROPVARIANT::default();
    unsafe {
        let inner = &mut *pv.Anonymous.Anonymous;
        inner.vt = VT_UI1;
        inner.Anonymous.bVal = v;
    }
    pv
}

fn pv_u16(v: u16) -> PROPVARIANT {
    let mut pv = PROPVARIANT::default();
    unsafe {
        let inner = &mut *pv.Anonymous.Anonymous;
        inner.vt = VT_UI2;
        inner.Anonymous.uiVal = v;
    }
    pv
}

fn pv_true() -> PROPVARIANT {
    let mut pv = PROPVARIANT::default();
    unsafe {
        let inner = &mut *pv.Anonymous.Anonymous;
        inner.vt = VT_BOOL;
        inner.Anonymous.boolVal = VARIANT_TRUE;
    }
    pv
}

unsafe fn read_meta(reader: &IWICMetadataQueryReader, name: PCWSTR) -> Option<PROPVARIANT> {
    let mut pv = PROPVARIANT::default();
    reader.GetMetadataByName(name, &mut pv).ok()?;
    (!pv.is_empty()).then_some(pv)
}

unsafe fn read_u16(reader: &IWICMetadataQueryReader, name: PCWSTR) -> Option<u16> {
    u16::try_from(&read_meta(reader, name)?).ok()
}

/// Encodes one GIF frame from `source` (any pixel format) with a palette of its own. A
/// transparent frame gets a transparent palette entry and "restore to background"
/// disposal, so what it leaves transparent never shows the frame before.
unsafe fn write_gif_frame(
    factory: &IWICImagingFactory,
    encoder: &IWICBitmapEncoder,
    source: &IWICBitmapSource,
    delay: Option<u16>,
    transparent: bool,
) -> windows::core::Result<()> {
    let (mut w, mut h) = (0, 0);
    source.GetSize(&mut w, &mut h)?;
    let mut fe: Option<IWICBitmapFrameEncode> = None;
    let mut props: Option<IPropertyBag2> = None;
    encoder.CreateNewFrame(&mut fe, &mut props)?;
    let fe = fe.ok_or_else(windows::core::Error::empty)?;
    fe.Initialize(props.as_ref())?;
    fe.SetSize(w, h)?;
    let mut pf = GUID_WICPixelFormat8bppIndexed;
    fe.SetPixelFormat(&mut pf)?;
    let palette = factory.CreatePalette()?;
    palette.InitializeFromBitmap(source, 256, transparent)?;
    fe.SetPalette(&palette)?;
    let converter = factory.CreateFormatConverter()?;
    // No dithering: noise that changes from frame to frame shimmers.
    converter.Initialize(
        source,
        &pf,
        WICBitmapDitherTypeNone,
        &palette,
        50.0,
        WICBitmapPaletteTypeCustom,
    )?;
    if let Ok(meta) = fe.GetMetadataQueryWriter() {
        if let Some(d) = delay {
            let _ = meta.SetMetadataByName(w!("/grctlext/Delay"), &pv_u16(d));
        }
        let _ = meta.SetMetadataByName(w!("/grctlext/Disposal"), &pv_u8(if transparent { 2 } else { 1 }));
        if transparent {
            let mut colors = [0u32; 257];
            let mut n = 0;
            palette.GetColors(&mut colors, &mut n)?;
            if let Some(i) = colors[..n as usize].iter().position(|c| c >> 24 == 0) {
                let _ = meta.SetMetadataByName(w!("/grctlext/TransparencyFlag"), &pv_true());
                let _ = meta.SetMetadataByName(w!("/grctlext/TransparentColorIndex"), &pv_u8(i as u8));
            }
        }
    }
    fe.WriteSource(&converter, std::ptr::null())?;
    fe.Commit()
}

/// Resizes every frame of an animated GIF into `dst`. Frames are composed on the full
/// picture first (offsets, transparency, disposal), so each output frame is the whole
/// picture scaled the same way; frame delays and the loop count are kept.
unsafe fn write_animated_gif(
    factory: &IWICImagingFactory,
    decoder: &IWICBitmapDecoder,
    dst: &Path,
    job: &Job,
) -> windows::core::Result<()> {
    let count = decoder.GetFrameCount()?;
    let (mut fw, mut fh) = (0, 0);
    decoder.GetFrame(0)?.GetSize(&mut fw, &mut fh)?;
    let global = decoder.GetMetadataQueryReader().ok();
    let screen = |name, fallback: u32| {
        global
            .as_ref()
            .and_then(|r| read_u16(r, name))
            .filter(|&v| v > 0)
            .map_or(fallback, u32::from)
    };
    let (sw, sh) = (
        screen(w!("/logscrdesc/Width"), fw),
        screen(w!("/logscrdesc/Height"), fh),
    );
    let (nw, nh) = fit(sw, sh, job.size, job.enlarge);

    let stream = factory.CreateStream()?;
    stream.InitializeFromFilename(&HSTRING::from(dst.as_os_str()), GENERIC_WRITE.0)?;
    let encoder = factory.CreateEncoder(&GUID_ContainerFormatGif, std::ptr::null())?;
    encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
    if let (Some(reader), Ok(writer)) = (&global, encoder.GetMetadataQueryWriter()) {
        // The NETSCAPE2.0 extension: how many times the animation loops.
        for name in [w!("/appext/application"), w!("/appext/data")] {
            if let Some(v) = read_meta(reader, name) {
                let _ = writer.SetMetadataByName(name, &v);
            }
        }
    }

    let mut canvas = Canvas::new(sw, sh);
    for i in 0..count {
        let frame = decoder.GetFrame(i)?;
        let meta = frame.GetMetadataQueryReader().ok();
        let get = |name| meta.as_ref().and_then(|m| read_u16(m, name));
        let left = get(w!("/imgdesc/Left")).unwrap_or(0) as u32;
        let top = get(w!("/imgdesc/Top")).unwrap_or(0) as u32;
        let disposal = get(w!("/grctlext/Disposal")).unwrap_or(0);
        let (w, h, px) = bgra_pixels(factory, &frame.cast()?)?;
        let before = (disposal == 3).then(|| canvas.px.clone());
        canvas.draw(&px, w, h, left, top);

        let bitmap =
            factory.CreateBitmapFromMemory(sw, sh, &GUID_WICPixelFormat32bppBGRA, sw * 4, &canvas.px)?;
        // Scale premultiplied, or transparent pixels bleed dark fringes into the edges.
        let premultiplied = factory.CreateFormatConverter()?;
        premultiplied.Initialize(
            &bitmap,
            &GUID_WICPixelFormat32bppPBGRA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeMedianCut,
        )?;
        let scaler = factory.CreateBitmapScaler()?;
        scaler.Initialize(&premultiplied, nw, nh, WICBitmapInterpolationModeHighQualityCubic)?;
        write_gif_frame(
            factory,
            &encoder,
            &scaler.cast()?,
            get(w!("/grctlext/Delay")),
            canvas.has_transparency(),
        )?;

        match (disposal, before) {
            (2, _) => canvas.clear(left, top, w, h),
            (3, Some(before)) => canvas.px = before,
            _ => {}
        }
    }
    encoder.Commit()
}

/// The first frame of `decoder`, resized, into `dst` as `format`.
unsafe fn write_still(
    factory: &IWICImagingFactory,
    decoder: &IWICBitmapDecoder,
    dst: &Path,
    format: GUID,
    same_format: bool,
    job: &Job,
) -> windows::core::Result<()> {
    let frame = decoder.GetFrame(0)?;
    let (mut w, mut h) = (0, 0);
    frame.GetSize(&mut w, &mut h)?;
    let (nw, nh) = fit(w, h, job.size, job.enlarge);
    let scaler = factory.CreateBitmapScaler()?;
    scaler.Initialize(&frame, nw, nh, WICBitmapInterpolationModeHighQualityCubic)?;

    let stream = factory.CreateStream()?;
    stream.InitializeFromFilename(&HSTRING::from(dst.as_os_str()), GENERIC_WRITE.0)?;
    let encoder = factory.CreateEncoder(&format, std::ptr::null())?;
    encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
    let mut fe: Option<IWICBitmapFrameEncode> = None;
    let mut props: Option<IPropertyBag2> = None;
    encoder.CreateNewFrame(&mut fe, &mut props)?;
    let fe = fe.ok_or_else(windows::core::Error::empty)?;
    if format == GUID_ContainerFormatJpeg || format == GUID_ContainerFormatWebp {
        if let Some(p) = props.as_ref() {
            let _ = set_quality(p, job.quality);
        }
    }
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
            let input: IWICBitmapSource = if has_alpha(factory, &source_format) && !has_alpha(factory, &pf) {
                flatten_on_white(factory, &scaler.cast()?)?
            } else {
                scaler.cast()?
            };
            converter.Initialize(
                &input,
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
    encoder.Commit()
}

unsafe fn resize_one(factory: &IWICImagingFactory, src: &Path, job: &Job) -> windows::core::Result<PathBuf> {
    let decoder = factory.CreateDecoderFromFilename(
        &HSTRING::from(src.as_os_str()),
        None,
        GENERIC_READ,
        WICDecodeMetadataCacheOnDemand,
    )?;
    let container = decoder.GetContainerFormat()?;
    let (format, ext) = encoder_for(container, src, job.format, job.webp);
    let same_format = format == container;
    // Replacing: write next to the original, swap once the decoder lets go of it.
    let dst = if job.replace && same_format {
        src.with_extension(format!("{ext}.rusttoys-tmp"))
    } else {
        output_path(src, &job.label, &ext)
    };
    let animated = format == GUID_ContainerFormatGif && same_format && decoder.GetFrameCount()? > 1;
    let result = if animated {
        write_animated_gif(factory, &decoder, &dst, job)
    } else {
        write_still(factory, &decoder, &dst, format, same_format, job)
    };
    // The decoder holds the file open: release it before swapping the result in.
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
    /// The "Custom" row, outside its fields.
    Custom,
    /// A "Custom" field: 0 width, 1 height, 2 percent.
    Field(usize),
    /// A format chip.
    Format(usize),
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
    /// A preset, or `presets.len()` for "Custom".
    selected: usize,
    /// The "Custom" fields: width, height, percent (digits).
    custom: [String; 3],
    /// The "Custom" field being typed into.
    focus: Option<usize>,
    formats: Vec<OutFormat>,
    format: usize,
    quality: u8,
    webp: bool,
    /// Why "Resize" did not start (a bad custom size).
    error: Option<&'static str>,
    replace: bool,
    enlarge: bool,
    working: bool,
    progress: usize,
    hover: Hit,
}

/// Digits a "Custom" field takes (30000 and 1000% fit).
const FIELD_LEN: usize = 5;
/// The "Custom" fields, as (left, right) in 96-DPI pixels from the window's left edge.
const FIELDS: [(i32, i32); 3] = [(186, 246), (266, 326), (358, 402)];
const FIELD_H: i32 = 26;
const CHIP_W: i32 = 60;
const CHIP_GAP: i32 = 6;
/// Where the format chips start, after the "Format" label.
const CHIPS_LEFT: i32 = MARGIN + 60;

static WINDOW: AtomicPtr<Window> = AtomicPtr::new(std::ptr::null_mut());

const STYLE: WINDOW_STYLE = WINDOW_STYLE(WS_OVERLAPPED.0 | WS_CAPTION.0 | WS_SYSMENU.0 | WS_MINIMIZEBOX.0);

impl Window {
    fn open(paths: Vec<PathBuf>, presets: Vec<Preset>, quality: u8) {
        let webp = webp_encoder_available();
        let mut formats = vec![OutFormat::Same, OutFormat::Jpeg, OutFormat::Png];
        if webp {
            formats.push(OutFormat::Webp);
        }
        formats.push(OutFormat::Bmp);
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
                custom: Default::default(),
                focus: None,
                formats,
                format: 0,
                quality,
                webp,
                error: None,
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

    /// Rows: the presets, "Custom", a gap, the formats, two options.
    fn client_height(&self) -> i32 {
        self.below_rows() + 3 * OPT_H + FOOTER
    }

    /// Where the rows under the presets and "Custom" start, in 96-DPI pixels.
    fn below_rows(&self) -> i32 {
        HEADER + (self.presets.len() as i32 + 1) * ROW_H + 8
    }

    fn custom_index(&self) -> usize {
        self.presets.len()
    }

    fn custom_selected(&self) -> bool {
        self.selected == self.custom_index()
    }

    fn field_rect(&self, i: usize) -> RECT {
        let row = self.preset_rect(self.custom_index());
        let mid = (row.top + row.bottom) / 2;
        let (l, r) = FIELDS[i];
        RECT {
            left: self.s(l),
            top: mid - self.s(FIELD_H) / 2,
            right: self.s(r),
            bottom: mid + self.s(FIELD_H) / 2,
        }
    }

    fn chip_rect(&self, i: usize) -> RECT {
        let top = self.s(self.below_rows());
        let mid = top + self.s(OPT_H) / 2;
        let left = self.s(CHIPS_LEFT + i as i32 * (CHIP_W + CHIP_GAP));
        RECT {
            left,
            top: mid - self.s(FIELD_H) / 2,
            right: left + self.s(CHIP_W),
            bottom: mid + self.s(FIELD_H) / 2,
        }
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
        let top = self.s(self.below_rows() + (i + 1) * OPT_H);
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
        if let Some(i) = (0..FIELDS.len()).find(|&i| inside(self.field_rect(i))) {
            return Hit::Field(i);
        }
        if let Some(i) = (0..self.presets.len()).find(|&i| inside(self.preset_rect(i))) {
            return Hit::Preset(i);
        }
        if inside(self.preset_rect(self.custom_index())) {
            return Hit::Custom;
        }
        if let Some(i) = (0..self.formats.len()).find(|&i| inside(self.chip_rect(i))) {
            return Hit::Format(i);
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
            Hit::Preset(i) => self.select(i),
            Hit::Custom => {
                self.selected = self.custom_index();
                self.focus = Some(self.focus.unwrap_or(0));
            }
            Hit::Field(i) => {
                self.selected = self.custom_index();
                self.focus = Some(i);
            }
            Hit::Format(i) => self.format = i,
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

    /// Selects a row (a preset or "Custom"); "Custom" takes the typing.
    fn select(&mut self, i: usize) {
        self.selected = i;
        self.focus = self.custom_selected().then_some(0);
        self.error = None;
    }

    /// A `WM_CHAR` code unit: digits and Backspace edit the "Custom" fields (a digit typed
    /// elsewhere starts a custom width). Returns whether something changed.
    fn type_char(&mut self, c: u16) -> bool {
        let field = match self.focus {
            Some(f) if self.custom_selected() => f,
            _ if (b'0' as u16..=b'9' as u16).contains(&c) => {
                self.select(self.custom_index());
                0
            }
            _ => return false,
        };
        self.focus = Some(field);
        self.error = None;
        match c {
            0x08 => {
                self.custom[field].pop();
            }
            c if (b'0' as u16..=b'9' as u16).contains(&c) => {
                if self.custom[field].len() >= FIELD_LEN {
                    return false;
                }
                self.custom[field].push(c as u8 as char);
                // A percent and a width/height exclude each other.
                if field == 2 {
                    self.custom[0].clear();
                    self.custom[1].clear();
                } else {
                    self.custom[2].clear();
                }
            }
            _ => return false,
        }
        true
    }

    fn start(&mut self) {
        if self.working || self.paths.is_empty() {
            return;
        }
        let (size, label) = if self.custom_selected() {
            match custom_size(&self.custom[0], &self.custom[1], &self.custom[2]) {
                Ok(size) => (size, size_label(size)),
                Err(e) => {
                    self.error = Some(e);
                    self.refresh();
                    return;
                }
            }
        } else {
            let p = &self.presets[self.selected];
            (p.size, p.name.clone())
        };
        self.working = true;
        self.progress = 0;
        self.hover = Hit::None;
        self.error = None;
        let job = Job {
            paths: self.paths.clone(),
            size,
            label,
            replace: self.replace,
            enlarge: self.enlarge,
            format: self.formats[self.format],
            quality: self.quality,
            webp: self.webp,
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
            let custom = self.custom_index();
            for i in 0..=custom {
                let r = self.preset_rect(i);
                let hovered = if i == custom {
                    matches!(self.hover, Hit::Custom | Hit::Field(_))
                } else {
                    self.hover == Hit::Preset(i)
                };
                if hovered {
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
                    right: if i == custom {
                        self.field_rect(0).left - self.s(8)
                    } else {
                        r.right - self.s(12)
                    },
                    bottom: r.bottom,
                };
                let name = self.presets.get(i).map_or("Custom", |p| p.name.as_str());
                draw_text(
                    dc,
                    f.body,
                    dim(t.text),
                    name,
                    text,
                    DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
                );
                if let Some(p) = self.presets.get(i) {
                    draw_text(dc, f.body, t.subtle, &p.detail(), text, DT_RIGHT | DT_VCENTER);
                }
            }

            // "Custom": width × height or percent.
            for (k, placeholder) in ["width", "height", ""].into_iter().enumerate() {
                let r = self.field_rect(k);
                let focused = !self.working && self.custom_selected() && self.focus == Some(k);
                let border = if focused { t.accent } else { t.card_border };
                round_rect(dc, r, self.s(4), t.card, Some(border));
                let inner = RECT {
                    left: r.left + self.s(6),
                    right: r.right - self.s(6),
                    ..r
                };
                let value = &self.custom[k];
                if value.is_empty() {
                    draw_text(dc, f.small, t.subtle, placeholder, inner, DT_LEFT | DT_VCENTER);
                } else {
                    draw_text(dc, f.body, dim(t.text), value, inner, DT_LEFT | DT_VCENTER);
                }
                if focused {
                    let x = inner.left
                        + if value.is_empty() {
                            0
                        } else {
                            text_width(dc, f.body, value)
                        };
                    let caret = RECT {
                        left: x,
                        top: r.top + self.s(5),
                        right: x + self.s(1).max(1),
                        bottom: r.bottom - self.s(5),
                    };
                    fill(dc, caret, t.text);
                }
            }
            let row = self.preset_rect(custom);
            let between = |l: i32, r: i32| RECT {
                left: self.s(l),
                top: row.top,
                right: self.s(r),
                bottom: row.bottom,
            };
            draw_text(
                dc,
                f.body,
                t.subtle,
                "×",
                between(FIELDS[0].1, FIELDS[1].0),
                DT_CENTER | DT_VCENTER,
            );
            draw_text(
                dc,
                f.small,
                t.subtle,
                "or",
                between(FIELDS[1].1, FIELDS[2].0),
                DT_CENTER | DT_VCENTER,
            );
            draw_text(
                dc,
                f.body,
                t.subtle,
                "%",
                between(FIELDS[2].1, WIDTH - MARGIN),
                DT_CENTER | DT_VCENTER,
            );

            // Output format.
            let label = RECT {
                left: m,
                top: self.s(self.below_rows()),
                right: self.s(CHIPS_LEFT),
                bottom: self.s(self.below_rows() + OPT_H),
            };
            draw_text(dc, f.body, dim(t.text), "Format", label, DT_LEFT | DT_VCENTER);
            for (i, format) in self.formats.iter().enumerate() {
                let r = self.chip_rect(i);
                let (bg, fg) = if i == self.format {
                    (dim(t.accent), t.accent_text)
                } else if self.hover == Hit::Format(i) {
                    (t.chip_hover, t.text)
                } else {
                    (t.chip, dim(t.text))
                };
                round_rect(dc, r, self.s(5), bg, None);
                draw_text(dc, f.small, fg, format.name(), r, DT_CENTER | DT_VCENTER);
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
                if let Some(error) = self.error {
                    let r = RECT {
                        left: m,
                        top: cancel.top,
                        right: cancel.left - self.s(8),
                        bottom: cancel.bottom,
                    };
                    draw_text(
                        dc,
                        f.small,
                        t.danger,
                        error,
                        r,
                        DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
                    );
                }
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
                let cursor = match self.hover {
                    Hit::None => IDC_ARROW,
                    Hit::Field(_) => IDC_IBEAM,
                    _ => IDC_HAND,
                };
                SetCursor(LoadCursorW(None, cursor).ok());
                return Some(LRESULT(1));
            },
            WM_LBUTTONUP => self.click(point()),
            WM_KEYDOWN if !self.working => {
                let n = self.presets.len() + 1; // and "Custom"
                match wp.0 as u16 {
                    k if k == VK_ESCAPE.0 => unsafe {
                        let _ = DestroyWindow(self.hwnd);
                        return Some(LRESULT(0));
                    },
                    k if k == VK_RETURN.0 => self.start(),
                    k if k == VK_DOWN.0 => self.select((self.selected + 1) % n),
                    k if k == VK_UP.0 => self.select((self.selected + n - 1) % n),
                    k if k == VK_TAB.0 && self.custom_selected() => {
                        let step = if crate::keys::is_down(VK_SHIFT.0) { 2 } else { 1 };
                        self.focus = Some((self.focus.unwrap_or(0) + step) % FIELDS.len());
                    }
                    _ => return None,
                }
                self.refresh();
            }
            WM_CHAR if !self.working => {
                if self.type_char(wp.0 as u16) {
                    self.refresh();
                }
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

    #[test]
    fn custom_sizes() {
        let c = |w: Option<u32>, h: Option<u32>| Size::Custom { w, h };
        // Width only, height only: the other side follows the ratio.
        assert_eq!(fit(4000, 3000, c(Some(1000), None), false), (1000, 750));
        assert_eq!(fit(4000, 3000, c(None, Some(600)), false), (800, 600));
        // Both: fit inside the box as typed; no swap for portrait pictures.
        assert_eq!(fit(4000, 3000, c(Some(800), Some(800)), false), (800, 600));
        assert_eq!(fit(3000, 4000, c(Some(800), Some(600)), false), (450, 600));
        assert_eq!(
            fit(3000, 4000, Size::Box(800, 600), false),
            (600, 800),
            "presets swap"
        );
        // No upscaling unless asked; a percent is always applied.
        assert_eq!(fit(640, 480, c(Some(1280), None), false), (640, 480));
        assert_eq!(fit(640, 480, c(Some(1280), None), true), (1280, 960));
        assert_eq!(fit(640, 480, Size::Percent(200), false), (1280, 960));
        assert_eq!(fit(640, 480, c(None, None), true), (640, 480));
        assert_eq!(fit(10_000, 1, c(Some(10), None), false), (10, 1), "never 0");
    }

    #[test]
    fn custom_fields() {
        let c = |w: Option<u32>, h: Option<u32>| Ok(Size::Custom { w, h });
        assert_eq!(custom_size("800", "", ""), c(Some(800), None));
        assert_eq!(custom_size(" ", "600", ""), c(None, Some(600)));
        assert_eq!(custom_size("800", "600", ""), c(Some(800), Some(600)));
        assert_eq!(
            custom_size("800", "600", "50"),
            Ok(Size::Percent(50)),
            "percent wins"
        );
        assert_eq!(custom_size("", "", ""), Err("Type a size or a percent"));
        assert_eq!(custom_size("0", "", ""), Err("Sizes: 1 to 30000"));
        assert_eq!(custom_size("40000", "", ""), Err("Sizes: 1 to 30000"));
        assert_eq!(custom_size("", "", "1001"), Err("Percent: 1 to 1000"));
        assert_eq!(
            size_label(Size::Custom {
                w: Some(800),
                h: None
            }),
            "800w"
        );
        assert_eq!(
            size_label(Size::Custom {
                w: None,
                h: Some(600)
            }),
            "600h"
        );
        assert_eq!(
            size_label(Size::Custom {
                w: Some(8),
                h: Some(6)
            }),
            "8x6"
        );
        assert_eq!(size_label(Size::Percent(25)), "25%");
    }

    #[test]
    fn output_formats() {
        let jpg = Path::new(r"C:\a\photo.jpeg");
        let heic = Path::new(r"C:\a\photo.heic");
        let png = GUID_ContainerFormatPng;
        let jpeg = GUID_ContainerFormatJpeg;
        let webp = GUID_ContainerFormatWebp;
        assert_eq!(
            encoder_for(jpeg, jpg, OutFormat::Same, false),
            (jpeg, "jpeg".into())
        );
        assert_eq!(
            encoder_for(jpeg, jpg, OutFormat::Jpeg, false),
            (jpeg, "jpeg".into())
        );
        assert_eq!(encoder_for(jpeg, jpg, OutFormat::Png, false), (png, "png".into()));
        assert_eq!(
            encoder_for(GUID::zeroed(), heic, OutFormat::Same, false),
            (jpeg, "jpg".into()),
            "formats Windows cannot write become JPEG"
        );
        assert_eq!(encoder_for(webp, heic, OutFormat::Same, false).0, jpeg);
        assert_eq!(encoder_for(webp, heic, OutFormat::Same, true).0, webp);
        assert_eq!(
            encoder_for(png, jpg, OutFormat::Bmp, false),
            (GUID_ContainerFormatBmp, "bmp".into())
        );
        // Enumerating encoders works and is cached; whether WebP is there depends on the PC.
        assert_eq!(webp_encoder_available(), webp_encoder_available());
    }

    #[test]
    fn flattening_blends_onto_white() {
        let mut px = vec![0, 0, 0, 0, 10, 20, 30, 255, 0, 0, 255, 128];
        flatten_pixels(&mut px);
        assert_eq!(px, vec![255, 255, 255, 255, 10, 20, 30, 255, 127, 127, 255, 255]);
    }

    #[test]
    fn canvas_composes_frames() {
        let mut c = Canvas::new(4, 2);
        assert!(c.has_transparency());
        let red = [0, 0, 255, 255];
        c.draw(&red.repeat(8), 4, 2, 0, 0);
        assert!(!c.has_transparency());
        // A 2x1 frame at (3, 1) is cut at the edge; its transparent pixel keeps what is below.
        c.draw(&[255, 0, 0, 255, 9, 9, 9, 0], 2, 1, 3, 1);
        assert_eq!(&c.px[(4 + 3) * 4..(4 + 3) * 4 + 4], &[255, 0, 0, 255]);
        c.draw(&[0, 255, 0, 0], 1, 1, 0, 0);
        assert_eq!(&c.px[..4], &red, "transparent pixels do not paint");
        c.clear(1, 0, 2, 5);
        assert_eq!(&c.px[4..12], &[0; 8]);
        assert_eq!(&c.px[(4 + 1) * 4..(4 + 3) * 4], &[0; 8]);
        assert_eq!(&c.px[..4], &red);
        assert!(c.has_transparency());
    }

    fn test_job(size: Size, label: &str, format: OutFormat) -> Job {
        Job {
            paths: Vec::new(),
            size,
            label: label.into(),
            replace: false,
            enlarge: false,
            format,
            quality: 90,
            webp: false,
        }
    }

    unsafe fn test_factory() -> IWICImagingFactory {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).unwrap()
    }

    fn test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rusttoys-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    unsafe fn decode(factory: &IWICImagingFactory, path: &Path) -> IWICBitmapDecoder {
        factory
            .CreateDecoderFromFilename(
                &HSTRING::from(path.as_os_str()),
                None,
                GENERIC_READ,
                WICDecodeMetadataCacheOnDemand,
            )
            .unwrap()
    }

    /// A PNG with a transparent left half, resized and converted to JPEG at two qualities.
    #[test]
    fn converts_png_to_jpeg_with_quality() {
        let dir = test_dir("resize-jpeg");
        let src = dir.join("alpha.png");
        unsafe {
            let factory = test_factory();
            let (w, h) = (400u32, 300u32);
            let pixels: Vec<u8> = (0..w * h)
                .flat_map(|i| {
                    let (x, y) = (i % w, i / w);
                    let a = if x < w / 2 { 0 } else { 255 };
                    [
                        (x * 7 % 256) as u8,
                        (y * 13 % 256) as u8,
                        ((x ^ y) % 256) as u8,
                        a,
                    ]
                })
                .collect();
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
            let (mut fe, mut props) = (None, None);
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

            let mut job = test_job(Size::Percent(50), "Half", OutFormat::Jpeg);
            job.quality = 95;
            let high = resize_one(&factory, &src, &job).unwrap();
            job.quality = 20;
            let low = resize_one(&factory, &src, &job).unwrap();
            assert_eq!(high.file_name().unwrap(), "alpha (Half).jpg");
            assert_eq!(low.file_name().unwrap(), "alpha (Half) (2).jpg");
            let size = |p: &Path| std::fs::metadata(p).unwrap().len();
            assert!(
                size(&low) * 2 < size(&high),
                "quality 20 ({}) must be much smaller than 95 ({})",
                size(&low),
                size(&high)
            );

            let decoder = decode(&factory, &high);
            assert_eq!(decoder.GetContainerFormat().unwrap(), GUID_ContainerFormatJpeg);
            let frame = decoder.GetFrame(0).unwrap();
            let (ow, oh, px) = bgra_pixels(&factory, &frame.cast().unwrap()).unwrap();
            assert_eq!((ow, oh), (200, 150));
            // The transparent half is white, not black.
            let at = |x: u32, y: u32| &px[((y * ow + x) * 4) as usize..((y * ow + x) * 4 + 3) as usize];
            assert!(at(20, 75).iter().all(|&c| c > 240), "{:?}", at(20, 75));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Reads `/appext/application` as bytes, to check the loop extension.
    unsafe fn read_bytes(reader: &IWICMetadataQueryReader, name: PCWSTR) -> Option<Vec<u8>> {
        let pv = read_meta(reader, name)?;
        let inner = &*pv.Anonymous.Anonymous;
        let ca = inner.Anonymous.caub;
        Some(std::slice::from_raw_parts(ca.pElems, ca.cElems as usize).to_vec())
    }

    /// A VT_UI1 | VT_VECTOR PROPVARIANT (owned by COM memory, freed by its Drop).
    fn pv_bytes(bytes: &[u8]) -> PROPVARIANT {
        use windows::Win32::System::Com::CoTaskMemAlloc;
        use windows::Win32::System::Variant::VT_VECTOR;
        let mut pv = PROPVARIANT::default();
        unsafe {
            let mem = CoTaskMemAlloc(bytes.len()) as *mut u8;
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), mem, bytes.len());
            let inner = &mut *pv.Anonymous.Anonymous;
            inner.vt = VT_UI1 | VT_VECTOR;
            inner.Anonymous.caub.cElems = bytes.len() as u32;
            inner.Anonymous.caub.pElems = mem;
        }
        pv
    }

    /// A 3-frame looping GIF (the first frame half transparent) keeps its frames, delays
    /// and loop when resized.
    #[test]
    fn keeps_every_frame_of_an_animated_gif() {
        let dir = test_dir("resize-gif");
        let src = dir.join("anim.gif");
        let (w, h) = (60u32, 40u32);
        unsafe {
            let factory = test_factory();
            let stream = factory.CreateStream().unwrap();
            stream
                .InitializeFromFilename(&HSTRING::from(src.as_os_str()), GENERIC_WRITE.0)
                .unwrap();
            let encoder = factory
                .CreateEncoder(&GUID_ContainerFormatGif, std::ptr::null())
                .unwrap();
            encoder.Initialize(&stream, WICBitmapEncoderNoCache).unwrap();
            let meta = encoder.GetMetadataQueryWriter().unwrap();
            meta.SetMetadataByName(w!("/appext/application"), &pv_bytes(b"NETSCAPE2.0"))
                .unwrap();
            meta.SetMetadataByName(w!("/appext/data"), &pv_bytes(&[3, 1, 0, 0, 0]))
                .unwrap();
            for (i, color) in [[0u8, 0, 255], [0, 255, 0], [255, 0, 0]].iter().enumerate() {
                let pixels: Vec<u8> = (0..w * h)
                    .flat_map(|p| {
                        let a = if i == 0 && p % w < w / 2 { 0 } else { 255 };
                        [color[0], color[1], color[2], a]
                    })
                    .collect();
                let bitmap = factory
                    .CreateBitmapFromMemory(w, h, &GUID_WICPixelFormat32bppBGRA, w * 4, &pixels)
                    .unwrap();
                write_gif_frame(
                    &factory,
                    &encoder,
                    &bitmap.cast().unwrap(),
                    Some(10 * (i as u16 + 1)),
                    i == 0,
                )
                .unwrap();
            }
            encoder.Commit().unwrap();
            drop((meta, encoder, stream));
            assert_eq!(decode(&factory, &src).GetFrameCount().unwrap(), 3);

            let out = resize_one(
                &factory,
                &src,
                &test_job(Size::Percent(50), "Half", OutFormat::Same),
            )
            .unwrap();
            assert_eq!(out.file_name().unwrap(), "anim (Half).gif");
            let decoder = decode(&factory, &out);
            assert_eq!(decoder.GetFrameCount().unwrap(), 3, "every frame is kept");
            let global = decoder.GetMetadataQueryReader().unwrap();
            assert_eq!(
                read_bytes(&global, w!("/appext/application")).as_deref(),
                Some(&b"NETSCAPE2.0"[..]),
                "the loop extension is kept"
            );
            let mut delays = Vec::new();
            for i in 0..3 {
                let frame = decoder.GetFrame(i).unwrap();
                let (mut fw, mut fh) = (0, 0);
                frame.GetSize(&mut fw, &mut fh).unwrap();
                assert_eq!((fw, fh), (30, 20));
                let meta = frame.GetMetadataQueryReader().unwrap();
                delays.push(read_u16(&meta, w!("/grctlext/Delay")).unwrap());
                if i == 0 {
                    // The transparent half stays transparent; the other half is red (BGRA).
                    let (_, _, px) = bgra_pixels(&factory, &frame.cast().unwrap()).unwrap();
                    let at =
                        |x: u32, y: u32| &px[((y * fw + x) * 4) as usize..((y * fw + x) * 4 + 4) as usize];
                    assert_eq!(at(3, 10)[3], 0, "{:?}", at(3, 10));
                    assert_eq!(at(25, 10), &[0, 0, 255, 255]);
                }
            }
            assert_eq!(delays, vec![10, 20, 30]);

            // Converting an animated GIF to another format keeps the first frame.
            let png = resize_one(
                &factory,
                &src,
                &test_job(Size::Percent(50), "Half", OutFormat::Png),
            )
            .unwrap();
            assert_eq!(decode(&factory, &png).GetFrameCount().unwrap(), 1);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Writes a real PNG with WIC, then resizes it end to end.
    #[test]
    fn resizes_a_png_end_to_end() {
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

            let job = test_job(Size::Percent(50), "Half", OutFormat::Same);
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
