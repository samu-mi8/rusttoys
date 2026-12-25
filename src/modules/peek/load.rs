//! Work done off the UI thread: decoding pictures with WIC, reading text, extracting the
//! shell icon or thumbnail, counting what is in a folder. Every job runs on a short-lived
//! thread and posts one or more [`Loaded`] results to the viewer window.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use windows::core::{w, HSTRING};
use windows::Win32::Foundation::{GENERIC_READ, HWND, LPARAM, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    DeleteObject, GetDC, GetDIBits, GetObjectW, ReleaseDC, BITMAP, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    DIB_RGB_COLORS,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatIco, GUID_WICPixelFormat32bppPBGRA, IWICBitmapSource,
    IWICImagingFactory, WICBitmapDitherTypeNone, WICBitmapInterpolationModeFant,
    WICBitmapPaletteTypeMedianCut, WICBitmapTransformFlipHorizontal, WICBitmapTransformOptions,
    WICBitmapTransformRotate0, WICBitmapTransformRotate180, WICBitmapTransformRotate270,
    WICBitmapTransformRotate90, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PropVariantToUInt16, PROPVARIANT};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
    COINIT_MULTITHREADED,
};
use windows::Win32::UI::Shell::{
    IShellItem, IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF, SIIGBF_ICONONLY,
};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use super::formats::{self, decode, detect_encoding, looks_binary, to_lines, Encoding};

/// Result of a job: lParam = `Box<Loaded>`.
pub const WM_APP_LOADED: u32 = WM_APP + 1;

/// A picture in memory: premultiplied BGRA, top-down rows of `w * 4` bytes.
pub struct Pixels {
    pub w: u32,
    pub h: u32,
    pub data: Vec<u8>,
}

pub struct TextDoc {
    pub lines: Vec<Vec<u16>>,
    /// Only the first [`formats::TEXT_LIMIT`] bytes were read.
    pub truncated: bool,
    pub encoding: Encoding,
}

pub enum Result {
    Image(Pixels),
    /// WIC could not decode the file: the viewer falls back to the other viewers.
    ImageFailed,
    Text(TextDoc),
    /// The shell icon or thumbnail (`None`: none could be extracted).
    Icon(Option<Pixels>),
    /// What a folder holds. `capped`: the count stopped at [`FOLDER_CAP`] entries.
    FolderStats {
        files: u64,
        folders: u64,
        bytes: u64,
        capped: bool,
    },
}

pub struct Loaded {
    /// Which load this belongs to: results of a file the user already left are dropped.
    pub generation: u64,
    pub result: Result,
}

/// Folders are counted up to this many entries (files and subfolders, recursively).
pub const FOLDER_CAP: u64 = 200_000;

pub enum Job {
    /// Decode a picture no larger than `max_side` pixels on its longest side.
    Image {
        max_side: u32,
    },
    Text,
    /// No preview handler: text if the file looks like text, otherwise the icon.
    Fallback {
        icon_px: i32,
    },
    /// The icon only (a picture WIC could not decode).
    Icon {
        icon_px: i32,
    },
    /// Folder icon, then its contents counted.
    Folder {
        icon_px: i32,
    },
}

/// Runs `job` for `path` on a new thread. `current` is the viewer's generation counter:
/// a folder count stops early once the viewer has moved on.
pub fn spawn(job: Job, path: PathBuf, hwnd: HWND, generation: u64, current: Arc<AtomicU64>) {
    let hwnd = hwnd.0 as isize;
    std::thread::spawn(move || {
        let post = |result: Result| post(hwnd, generation, result);
        match job {
            Job::Image { max_side } => {
                let _com = Com::init(false);
                post(match decode_image(&path, max_side) {
                    Some(p) => Result::Image(p),
                    None => Result::ImageFailed,
                });
            }
            Job::Text => post(match read_text(&path) {
                Some(doc) => Result::Text(doc),
                None => {
                    let _com = Com::init(true);
                    Result::Icon(shell_image(&path, 256, false))
                }
            }),
            Job::Fallback { icon_px } => {
                let small = std::fs::metadata(&path).is_ok_and(|m| m.len() <= formats::SNIFF_TEXT_MAX_FILE);
                if let Some(doc) = small.then(|| read_text(&path)).flatten() {
                    post(Result::Text(doc));
                } else {
                    let _com = Com::init(true);
                    post(Result::Icon(shell_image(&path, icon_px, false)));
                }
            }
            Job::Icon { icon_px } => {
                let _com = Com::init(true);
                post(Result::Icon(shell_image(&path, icon_px, true)));
            }
            Job::Folder { icon_px } => {
                {
                    let _com = Com::init(true);
                    post(Result::Icon(shell_image(&path, icon_px, true)));
                }
                let (files, folders, bytes, capped) = count_folder(&path, &current, generation);
                if current.load(Ordering::Relaxed) == generation {
                    post(Result::FolderStats {
                        files,
                        folders,
                        bytes,
                        capped,
                    });
                }
            }
        }
    });
}

fn post(hwnd: isize, generation: u64, result: Result) {
    let payload = Box::into_raw(Box::new(Loaded { generation, result }));
    unsafe {
        if PostMessageW(
            Some(HWND(hwnd as *mut _)),
            WM_APP_LOADED,
            WPARAM(0),
            LPARAM(payload as isize),
        )
        .is_err()
        {
            drop(Box::from_raw(payload)); // the viewer is gone
        }
    }
}

/// COM for the current thread, uninitialized on drop.
struct Com(bool);

impl Com {
    /// Shell APIs want an STA; WIC is happy in the MTA.
    fn init(sta: bool) -> Self {
        let mode = if sta {
            COINIT_APARTMENTTHREADED
        } else {
            COINIT_MULTITHREADED
        };
        Self(unsafe { CoInitializeEx(None, mode).is_ok() })
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

// ---------------------------------------------------------------------------
// Pictures

/// EXIF orientation of a frame (1 if unknown).
unsafe fn orientation(frame: &windows::Win32::Graphics::Imaging::IWICBitmapFrameDecode) -> u16 {
    let Ok(reader) = frame.GetMetadataQueryReader() else {
        return 1;
    };
    for name in [
        w!("System.Photo.Orientation"),
        w!("/app1/ifd/{ushort=274}"),
        w!("/ifd/{ushort=274}"),
    ] {
        let mut v = PROPVARIANT::default();
        if reader.GetMetadataByName(name, &mut v).is_ok() {
            let o = PropVariantToUInt16(&v).unwrap_or(1);
            let _ = PropVariantClear(&mut v);
            if (1..=8).contains(&o) {
                return o;
            }
        }
    }
    1
}

/// The first frame of a picture, upright, shrunk to `max_side`, as premultiplied BGRA.
fn decode_image(path: &Path, max_side: u32) -> Option<Pixels> {
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let decoder = factory
            .CreateDecoderFromFilename(
                &HSTRING::from(path.as_os_str()),
                None,
                GENERIC_READ,
                WICDecodeMetadataCacheOnDemand,
            )
            .ok()?;
        // Icons hold one picture per size: show the largest. Other formats: the first
        // frame (first page of a TIFF, first frame of a GIF).
        let mut index = 0;
        if decoder
            .GetContainerFormat()
            .is_ok_and(|f| f == GUID_ContainerFormatIco)
        {
            let mut best = 0u64;
            for i in 0..decoder.GetFrameCount().unwrap_or(1) {
                let (mut fw, mut fh) = (0u32, 0u32);
                if decoder
                    .GetFrame(i)
                    .is_ok_and(|f| f.GetSize(&mut fw, &mut fh).is_ok())
                    && fw as u64 * fh as u64 > best
                {
                    best = fw as u64 * fh as u64;
                    index = i;
                }
            }
        }
        let frame = decoder.GetFrame(index).ok()?;
        let (mut w, mut h) = (0u32, 0u32);
        frame.GetSize(&mut w, &mut h).ok()?;
        if w == 0 || h == 0 {
            return None;
        }
        let mut source: IWICBitmapSource = frame.clone().into();

        // Shrink before rotating: less work, same result.
        let (quarter_turns, flip) = formats::orientation_transform(orientation(&frame));
        let (tw, th) = if quarter_turns % 2 == 1 { (h, w) } else { (w, h) };
        let (_, _, fw, fh) = formats::fit(tw, th, max_side as i32, max_side as i32, false);
        let (sw, sh) = if quarter_turns % 2 == 1 {
            (fh as u32, fw as u32)
        } else {
            (fw as u32, fh as u32)
        };
        if (sw, sh) != (w, h) {
            let scaler = factory.CreateBitmapScaler().ok()?;
            scaler
                .Initialize(&source, sw, sh, WICBitmapInterpolationModeFant)
                .ok()?;
            source = scaler.into();
        }
        // Rotation and flip as two steps, so their order is not left to interpretation.
        let rotation: WICBitmapTransformOptions = match quarter_turns {
            1 => WICBitmapTransformRotate90,
            2 => WICBitmapTransformRotate180,
            3 => WICBitmapTransformRotate270,
            _ => WICBitmapTransformRotate0,
        };
        for step in [
            rotation,
            if flip {
                WICBitmapTransformFlipHorizontal
            } else {
                WICBitmapTransformRotate0
            },
        ] {
            if step != WICBitmapTransformRotate0 {
                let rotator = factory.CreateBitmapFlipRotator().ok()?;
                rotator.Initialize(&source, step).ok()?;
                source = rotator.into();
            }
        }

        let converter = factory.CreateFormatConverter().ok()?;
        converter
            .Initialize(
                &source,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeMedianCut,
            )
            .ok()?;
        let (mut ow, mut oh) = (0u32, 0u32);
        converter.GetSize(&mut ow, &mut oh).ok()?;
        let stride = ow * 4;
        let mut data = vec![0u8; (stride * oh) as usize];
        converter.CopyPixels(std::ptr::null(), stride, &mut data).ok()?;
        Some(Pixels { w: ow, h: oh, data })
    }
}

/// The shell's picture for a file: its thumbnail (a frame of a video, the first page of
/// a document) or, with `icon_only` or when there is none, its icon.
fn shell_image(path: &Path, px: i32, icon_only: bool) -> Option<Pixels> {
    unsafe {
        let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None).ok()?;
        let factory: IShellItemImageFactory = windows::core::Interface::cast(&item).ok()?;
        let flags = if icon_only { SIIGBF_ICONONLY } else { SIIGBF(0) };
        let bmp = factory.GetImage(SIZE { cx: px, cy: px }, flags).ok()?;
        let pixels = bitmap_pixels(bmp);
        let _ = DeleteObject(bmp.into());
        pixels
    }
}

/// Copies a 32-bit shell bitmap into premultiplied top-down BGRA. Thumbnails without an
/// alpha channel (all zero) become opaque.
unsafe fn bitmap_pixels(bmp: windows::Win32::Graphics::Gdi::HBITMAP) -> Option<Pixels> {
    let mut info = BITMAP::default();
    if GetObjectW(
        bmp.into(),
        size_of::<BITMAP>() as i32,
        Some(&mut info as *mut _ as *mut _),
    ) == 0
    {
        return None;
    }
    let (w, h) = (info.bmWidth, info.bmHeight.abs());
    if w <= 0 || h <= 0 {
        return None;
    }
    let mut bi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut data = vec![0u8; (w * h * 4) as usize];
    let dc = GetDC(None);
    let rows = GetDIBits(
        dc,
        bmp,
        0,
        h as u32,
        Some(data.as_mut_ptr() as *mut _),
        &mut bi,
        DIB_RGB_COLORS,
    );
    ReleaseDC(None, dc);
    if rows == 0 {
        return None;
    }
    if info.bmBitsPixel != 32 || data.as_chunks::<4>().0.iter().all(|p| p[3] == 0) {
        for p in data.as_chunks_mut::<4>().0 {
            p[3] = 255;
        }
    }
    Some(Pixels {
        w: w as u32,
        h: h as u32,
        data,
    })
}

// ---------------------------------------------------------------------------
// Text

/// Reads and decodes the start of a file as text; `None` if it looks binary.
pub fn read_text(path: &Path) -> Option<TextDoc> {
    let file = std::fs::File::open(path).ok()?;
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let mut bytes = Vec::with_capacity((len as usize).min(formats::TEXT_LIMIT));
    file.take(formats::TEXT_LIMIT as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    if looks_binary(&bytes[..bytes.len().min(8192)]) {
        return None;
    }
    let truncated = (bytes.len() as u64) < len;
    let encoding = detect_encoding(&bytes, truncated);
    let text = decode(&bytes, encoding);
    Some(TextDoc {
        lines: to_lines(&text, 4),
        truncated,
        encoding,
    })
}

// ---------------------------------------------------------------------------
// Folders

/// Files, subfolders and total size under `root`, stopping at [`FOLDER_CAP`] entries or
/// when the viewer moves on. Links and junctions are not followed.
fn count_folder(root: &Path, current: &AtomicU64, generation: u64) -> (u64, u64, u64, bool) {
    let (mut files, mut folders, mut bytes) = (0u64, 0u64, 0u64);
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if files + folders >= FOLDER_CAP {
                return (files, folders, bytes, true);
            }
            if (files + folders) % 1024 == 0 && current.load(Ordering::Relaxed) != generation {
                return (files, folders, bytes, true);
            }
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_dir() {
                folders += 1;
                stack.push(entry.path());
            } else {
                files += 1;
                if let Ok(m) = entry.metadata() {
                    bytes += m.len();
                }
            }
        }
    }
    (files, folders, bytes, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_text_files_and_rejects_binary() {
        let dir = std::env::temp_dir().join(format!("rusttoys-peek-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let text = dir.join("a.txt");
        std::fs::write(&text, "\u{FEFF}one\r\ntwo\n").unwrap();
        let doc = read_text(&text).unwrap();
        assert_eq!(doc.encoding, Encoding::Utf8Bom);
        assert!(!doc.truncated);
        assert_eq!(doc.lines.len(), 2);
        assert_eq!(String::from_utf16_lossy(&doc.lines[0]), "one");

        let bin = dir.join("sub").join("b.bin");
        std::fs::write(&bin, [0x4D, 0x5A, 0, 0, 1, 2, 3]).unwrap();
        assert!(read_text(&bin).is_none());

        let current = AtomicU64::new(7);
        let (files, folders, bytes, capped) = count_folder(&dir, &current, 7);
        assert_eq!((files, folders, capped), (2, 1, false));
        assert_eq!(bytes, std::fs::metadata(&text).unwrap().len() + 7);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Writes a PNG with WIC, then decodes it shrunk to fit 100 pixels.
    #[test]
    fn decodes_and_shrinks_a_png() {
        use windows::Win32::Foundation::GENERIC_WRITE;
        use windows::Win32::Graphics::Imaging::{
            GUID_ContainerFormatPng, GUID_WICPixelFormat32bppBGRA, IWICBitmapFrameEncode,
            WICBitmapEncoderNoCache,
        };
        let dir = std::env::temp_dir().join(format!("rusttoys-peek-png-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("test.png");
        let _com = Com::init(false);
        unsafe {
            let factory: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).unwrap();
            let (w, h) = (400u32, 300u32);
            let pixels: Vec<u8> = (0..w * h).flat_map(|_| [10u8, 20, 30, 128]).collect();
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
        }
        let pix = decode_image(&src, 100).unwrap();
        assert_eq!((pix.w, pix.h), (100, 75));
        assert_eq!(pix.data.len(), 100 * 75 * 4);
        // Premultiplied: the colour channels never exceed alpha.
        let p = &pix.data[(37 * 100 + 50) * 4..][..4];
        assert!((126..=130).contains(&p[3]), "{p:?}");
        assert!(p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3]);
        // Small pictures keep their size.
        let pix = decode_image(&src, 1000).unwrap();
        assert_eq!((pix.w, pix.h), (400, 300));
        assert!(decode_image(&dir.join("missing.png"), 100).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
