//! The pure parts of Peek: which viewer a file gets, text sniffing and decoding, the
//! order of files in a folder, sizes and fitting a picture into the window.

use std::cmp::Ordering;

/// How a file is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Decoded with WIC.
    Image,
    /// Shown as text in a monospace font.
    Text,
    /// A shell preview handler if one is registered, otherwise the icon and file details.
    Other,
}

/// Extensions WIC can decode with the codecs that ship with Windows (WebP, HEIC and AVIF
/// need the free extensions from the Store; without them decoding fails and the file is
/// shown like any other).
const IMAGE_EXTS: &[&str] = &[
    "jpg", "jpeg", "jpe", "jfif", "png", "gif", "bmp", "dib", "tif", "tiff", "ico", "webp", "heic", "heif",
    "avif", "jxr", "wdp", "dds",
];

/// Extensions shown as text without looking at the content first.
const TEXT_EXTS: &[&str] = &[
    // Plain text, documentation, data.
    "txt",
    "text",
    "md",
    "markdown",
    "rst",
    "adoc",
    "log",
    "csv",
    "tsv",
    "nfo",
    "srt",
    "vtt",
    "tex",
    "bib",
    // Configuration.
    "ini",
    "cfg",
    "conf",
    "config",
    "toml",
    "yaml",
    "yml",
    "json",
    "jsonc",
    "json5",
    "xml",
    "xaml",
    "plist",
    "properties",
    "env",
    "editorconfig",
    "gitignore",
    "gitattributes",
    "gitmodules",
    "npmrc",
    "reg",
    "inf",
    "manifest",
    "lock",
    "sln",
    "csproj",
    "vbproj",
    "vcxproj",
    "props",
    "targets",
    "gradle",
    "cmake",
    "mk",
    // Code.
    "rs",
    "c",
    "h",
    "cpp",
    "cc",
    "cxx",
    "hpp",
    "hh",
    "hxx",
    "cs",
    "java",
    "kt",
    "kts",
    "go",
    "py",
    "pyw",
    "pyi",
    "rb",
    "php",
    "pl",
    "pm",
    "lua",
    "sh",
    "bash",
    "zsh",
    "fish",
    "ps1",
    "psm1",
    "psd1",
    "bat",
    "cmd",
    "vbs",
    "js",
    "mjs",
    "cjs",
    "ts",
    "mts",
    "cts",
    "tsx",
    "jsx",
    "css",
    "scss",
    "sass",
    "less",
    "html",
    "htm",
    "vue",
    "svelte",
    "sql",
    "swift",
    "dart",
    "r",
    "m",
    "mm",
    "scala",
    "clj",
    "ex",
    "exs",
    "erl",
    "hs",
    "ml",
    "fs",
    "fsx",
    "vb",
    "asm",
    "s",
    "diff",
    "patch",
    "gd",
    "tscn",
    "tres",
    "glsl",
    "hlsl",
    "wgsl",
    "zig",
    "nim",
    "v",
    "sv",
    "vhd",
    "proto",
    "graphql",
    "gql",
    "tf",
    "hcl",
    "dockerfile",
    "makefile",
];

/// The text viewer reads at most this much of a file.
pub const TEXT_LIMIT: usize = 512 * 1024;
/// Files without a known extension and without a preview handler are sniffed and shown
/// as text if they look like text and are at most this big.
pub const SNIFF_TEXT_MAX_FILE: u64 = 4 * 1024 * 1024;

/// Lower-case extension of a file name, without the dot (`""` if none).
pub fn extension(name: &str) -> String {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => ext.to_ascii_lowercase(),
        // ".gitignore": the whole name is the "extension".
        Some((_, ext)) => ext.to_ascii_lowercase(),
        None => String::new(),
    }
}

/// Which viewer a file gets, from its name alone.
pub fn classify(name: &str) -> Kind {
    let ext = extension(name);
    if IMAGE_EXTS.contains(&ext.as_str()) {
        Kind::Image
    } else if TEXT_EXTS.contains(&ext.as_str())
        || [
            "makefile",
            "dockerfile",
            "license",
            "readme",
            "changelog",
            "authors",
        ]
        .contains(&name.to_ascii_lowercase().as_str())
    {
        Kind::Text
    } else {
        Kind::Other
    }
}

// ---------------------------------------------------------------------------
// Text

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    Utf8Bom,
    Utf8,
    Utf16Le,
    Utf16Be,
    /// The system ANSI code page (Windows-1252 in Western Europe).
    Ansi,
}

impl Encoding {
    pub fn label(self) -> &'static str {
        match self {
            Self::Utf8Bom => "UTF-8 with BOM",
            Self::Utf8 => "UTF-8",
            Self::Utf16Le => "UTF-16 LE",
            Self::Utf16Be => "UTF-16 BE",
            Self::Ansi => "ANSI",
        }
    }
}

/// UTF-16 without a byte order mark: most code units of plain text have a zero high
/// byte, so one byte in two is NUL, always at the same parity.
fn utf16_without_bom(bytes: &[u8]) -> Option<Encoding> {
    let n = bytes.len().min(4096) & !1;
    if n < 4 {
        return None;
    }
    let (mut even, mut odd) = (0, 0);
    for (i, &b) in bytes[..n].iter().enumerate() {
        if b == 0 {
            if i % 2 == 0 {
                even += 1;
            } else {
                odd += 1;
            }
        }
    }
    let half = n / 2;
    if odd * 10 >= half * 4 && even * 10 < half {
        Some(Encoding::Utf16Le)
    } else if even * 10 >= half * 4 && odd * 10 < half {
        Some(Encoding::Utf16Be)
    } else {
        None
    }
}

/// The encoding of the start of a file. `truncated`: `bytes` stops before the end of the
/// file, so a UTF-8 sequence cut in two at the end does not count against UTF-8.
pub fn detect_encoding(bytes: &[u8], truncated: bool) -> Encoding {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return Encoding::Utf8Bom;
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        return Encoding::Utf16Le;
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        return Encoding::Utf16Be;
    }
    if let Some(e) = utf16_without_bom(bytes) {
        return e;
    }
    match std::str::from_utf8(bytes) {
        Ok(_) => Encoding::Utf8,
        // Only an incomplete sequence in the last 3 bytes of a truncated read.
        Err(e) if truncated && e.error_len().is_none() && e.valid_up_to() + 3 >= bytes.len() => {
            Encoding::Utf8
        }
        Err(_) => Encoding::Ansi,
    }
}

/// Whether the start of a file is binary: a NUL byte (outside UTF-16) or many control
/// characters other than tab, line breaks, form feed and escape.
pub fn looks_binary(head: &[u8]) -> bool {
    if matches!(detect_encoding(head, true), Encoding::Utf16Le | Encoding::Utf16Be) {
        return false;
    }
    if head.contains(&0) {
        return true;
    }
    let control = head
        .iter()
        .filter(|&&b| b < 0x20 && !matches!(b, b'\t' | b'\n' | b'\r' | 0x0C | 0x1B))
        .count();
    control * 20 > head.len() // more than 5%
}

fn decode_utf16(bytes: &[u8], big_endian: bool) -> String {
    let units = bytes.as_chunks::<2>().0.iter().map(|c| {
        if big_endian {
            u16::from_be_bytes([c[0], c[1]])
        } else {
            u16::from_le_bytes([c[0], c[1]])
        }
    });
    char::decode_utf16(units)
        .map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}

/// Bytes in the system ANSI code page to text.
fn decode_ansi(bytes: &[u8]) -> String {
    use windows::Win32::Globalization::{MultiByteToWideChar, CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS};
    if bytes.is_empty() {
        return String::new();
    }
    let mut out = vec![0u16; bytes.len()];
    let n = unsafe { MultiByteToWideChar(CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), bytes, Some(&mut out)) };
    if n <= 0 {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    String::from_utf16_lossy(&out[..n as usize])
}

/// Decodes text in `enc`, dropping any byte order mark.
pub fn decode(bytes: &[u8], enc: Encoding) -> String {
    match enc {
        Encoding::Utf8Bom => String::from_utf8_lossy(&bytes[3.min(bytes.len())..]).into_owned(),
        Encoding::Utf8 => String::from_utf8_lossy(bytes).into_owned(),
        Encoding::Utf16Le | Encoding::Utf16Be => {
            let be = enc == Encoding::Utf16Be;
            let bom = if be { [0xFE, 0xFF] } else { [0xFF, 0xFE] };
            let body = bytes.strip_prefix(&bom).unwrap_or(bytes);
            decode_utf16(body, be)
        }
        Encoding::Ansi => decode_ansi(bytes),
    }
}

/// Text split into lines (`\n`, `\r\n` or a lone `\r`), tabs expanded to `tab` columns,
/// other control characters shown as spaces. UTF-16, ready for `ExtTextOutW`.
pub fn to_lines(text: &str, tab: usize) -> Vec<Vec<u16>> {
    let mut lines = Vec::new();
    let mut line: Vec<u16> = Vec::new();
    let mut col = 0;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' | '\n' => {
                if c == '\r' && chars.peek() == Some(&'\n') {
                    chars.next();
                }
                lines.push(std::mem::take(&mut line));
                col = 0;
            }
            '\t' => {
                let n = tab - col % tab;
                line.extend(std::iter::repeat_n(b' ' as u16, n));
                col += n;
            }
            c if (c as u32) < 0x20 || c == '\u{7F}' => {
                line.push(b' ' as u16);
                col += 1;
            }
            c => {
                let mut buf = [0u16; 2];
                line.extend_from_slice(c.encode_utf16(&mut buf));
                col += 1;
            }
        }
    }
    if !line.is_empty() || lines.is_empty() {
        lines.push(line);
    }
    lines
}

// ---------------------------------------------------------------------------
// Order of files

/// Compares file names roughly like Explorer: case-insensitive, runs of digits by their
/// value (`file2` before `file10`).
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut x, mut y) = (a.chars().peekable(), b.chars().peekable());
    // Same numbers written with more or fewer leading zeros only decide at the end.
    let mut zeros = Ordering::Equal;
    loop {
        match (x.peek().copied(), y.peek().copied()) {
            (None, None) => break,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(cx), Some(cy)) if cx.is_ascii_digit() && cy.is_ascii_digit() => {
                let take = |it: &mut std::iter::Peekable<std::str::Chars>| {
                    let mut s = String::new();
                    while let Some(&c) = it.peek().filter(|c| c.is_ascii_digit()) {
                        s.push(c);
                        it.next();
                    }
                    s
                };
                let (dx, dy) = (take(&mut x), take(&mut y));
                let (tx, ty) = (dx.trim_start_matches('0'), dy.trim_start_matches('0'));
                let ord = tx.len().cmp(&ty.len()).then_with(|| tx.cmp(ty));
                if ord != Ordering::Equal {
                    return ord;
                }
                // Same value: fewer leading zeros first ("1" before "01").
                zeros = zeros.then(dx.len().cmp(&dy.len()));
            }
            (Some(cx), Some(cy)) => {
                let ord = cx.to_lowercase().cmp(cy.to_lowercase());
                if ord != Ordering::Equal {
                    return ord;
                }
                x.next();
                y.next();
            }
        }
    }
    // Equal ignoring case and zeros: a stable, deterministic order anyway.
    zeros.then_with(|| a.cmp(b))
}

/// Folder entries in the order the viewer walks them: folders first, then files, each
/// group in natural order.
pub fn sort_entries(entries: &mut [(bool, String)]) {
    entries.sort_by(|(da, na), (db, nb)| db.cmp(da).then_with(|| natural_cmp(na, nb)));
}

// ---------------------------------------------------------------------------
// Sizes and geometry

/// `1536` -> `"1.5 KB"`, like Explorer's status bar (powers of 1024).
pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["KB", "MB", "GB", "TB", "PB"];
    if bytes < 1024 {
        return if bytes == 1 {
            "1 byte".into()
        } else {
            format!("{bytes} bytes")
        };
    }
    let mut v = bytes as f64 / 1024.0;
    let mut unit = 0;
    while v >= 1024.0 && unit < UNITS.len() - 1 {
        v /= 1024.0;
        unit += 1;
    }
    if v < 10.0 {
        format!("{:.1} {}", (v * 10.0).floor() / 10.0, UNITS[unit])
    } else {
        format!("{} {}", v.floor() as u64, UNITS[unit])
    }
}

/// Where a `w`×`h` picture goes in a box: as large as fits keeping the aspect ratio,
/// never enlarged beyond its own size unless `upscale`, centred. `(x, y, w, h)`
/// relative to the box.
pub fn fit(w: u32, h: u32, box_w: i32, box_h: i32, upscale: bool) -> (i32, i32, i32, i32) {
    if w == 0 || h == 0 || box_w <= 0 || box_h <= 0 {
        return (0, 0, 0, 0);
    }
    let mut s = (box_w as f64 / w as f64).min(box_h as f64 / h as f64);
    if !upscale {
        s = s.min(1.0);
    }
    let fw = ((w as f64 * s).round() as i32).clamp(1, box_w);
    let fh = ((h as f64 * s).round() as i32).clamp(1, box_h);
    ((box_w - fw) / 2, (box_h - fh) / 2, fw, fh)
}

/// The rotation (clockwise, in quarter turns) and horizontal flip that display a picture
/// stored with EXIF orientation `o` upright, rotating first. 1 and unknown values: none.
pub fn orientation_transform(o: u16) -> (u8, bool) {
    match o {
        2 => (0, true),
        3 => (2, false),
        4 => (2, true),
        5 => (1, true),
        6 => (1, false),
        7 => (3, true),
        8 => (3, false),
        _ => (0, false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_by_extension() {
        assert_eq!(classify("Photo.JPG"), Kind::Image);
        assert_eq!(classify("icon.ico"), Kind::Image);
        assert_eq!(classify("main.rs"), Kind::Text);
        assert_eq!(classify("notes.txt"), Kind::Text);
        assert_eq!(classify(".gitignore"), Kind::Text);
        assert_eq!(classify("Makefile"), Kind::Text);
        assert_eq!(classify("report.pdf"), Kind::Other);
        assert_eq!(classify("movie.mp4"), Kind::Other);
        assert_eq!(classify("noext"), Kind::Other);
        assert_eq!(extension("archive.tar.GZ"), "gz");
        assert_eq!(extension("noext"), "");
    }

    #[test]
    fn detects_encodings() {
        assert_eq!(detect_encoding(b"\xEF\xBB\xBFhi", false), Encoding::Utf8Bom);
        assert_eq!(detect_encoding(b"\xFF\xFEh\0i\0", false), Encoding::Utf16Le);
        assert_eq!(detect_encoding(b"\xFE\xFF\0h\0i", false), Encoding::Utf16Be);
        assert_eq!(detect_encoding("caffè".as_bytes(), false), Encoding::Utf8);
        assert_eq!(detect_encoding(b"plain ascii", false), Encoding::Utf8);
        // "caffè" in Windows-1252: not valid UTF-8.
        assert_eq!(detect_encoding(b"caff\xE8 latte", false), Encoding::Ansi);
        // A UTF-8 sequence cut by the read limit is still UTF-8...
        let cut = &"abcè".as_bytes()[..4];
        assert_eq!(detect_encoding(cut, true), Encoding::Utf8);
        // ...but not when the file really ends there.
        assert_eq!(detect_encoding(cut, false), Encoding::Ansi);
        // UTF-16 without a BOM.
        let le: Vec<u8> = "hello world".encode_utf16().flat_map(u16::to_le_bytes).collect();
        let be: Vec<u8> = "hello world".encode_utf16().flat_map(u16::to_be_bytes).collect();
        assert_eq!(detect_encoding(&le, false), Encoding::Utf16Le);
        assert_eq!(detect_encoding(&be, false), Encoding::Utf16Be);
    }

    #[test]
    fn decodes_text() {
        assert_eq!(decode(b"\xEF\xBB\xBFhi", Encoding::Utf8Bom), "hi");
        assert_eq!(decode(b"\xFF\xFEh\0i\0", Encoding::Utf16Le), "hi");
        assert_eq!(decode(b"\xFE\xFF\0h\0i", Encoding::Utf16Be), "hi");
        assert_eq!(decode(b"\0h\0i", Encoding::Utf16Be), "hi");
        assert_eq!(decode(b"plain", Encoding::Ansi), "plain");
    }

    #[test]
    fn sniffs_binary() {
        assert!(!looks_binary(b"fn main() {\n\tprintln!(\"hi\");\r\n}\n"));
        assert!(!looks_binary("città, naïve, 日本".as_bytes()));
        assert!(looks_binary(b"MZ\x90\0\x03\0\0\0"));
        assert!(looks_binary(b"\x01\x02\x03\x04\x05\x06abc"));
        let utf16: Vec<u8> = "\u{FEFF}text".encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert!(!looks_binary(&utf16));
        assert!(!looks_binary(b""));
    }

    #[test]
    fn splits_lines() {
        let l = to_lines("a\r\nb\rc\nd", 4);
        assert_eq!(l.len(), 4);
        assert_eq!(String::from_utf16_lossy(&l[3]), "d");
        let l = to_lines("x\ty\n", 4);
        assert_eq!(l.len(), 1);
        assert_eq!(String::from_utf16_lossy(&l[0]), "x   y");
        assert_eq!(to_lines("", 4).len(), 1);
        assert_eq!(String::from_utf16_lossy(&to_lines("a\u{1}b", 4)[0]), "a b");
    }

    #[test]
    fn natural_order() {
        let mut names = vec![
            "file10.txt",
            "File2.txt",
            "file1.txt",
            "file01.txt",
            "a",
            "B",
            "file1b.txt",
        ];
        names.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(
            names,
            vec![
                "a",
                "B",
                "file1.txt",
                "file01.txt",
                "file1b.txt",
                "File2.txt",
                "file10.txt"
            ]
        );
        assert_eq!(
            natural_cmp("x99999999999999999999", "x100000000000000000000"),
            Ordering::Less
        );
        assert_eq!(natural_cmp("same", "same"), Ordering::Equal);
    }

    #[test]
    fn folders_come_first() {
        let mut e = vec![
            (false, "b.txt".to_string()),
            (true, "Zeta".to_string()),
            (false, "a10.txt".to_string()),
            (true, "alpha".to_string()),
            (false, "a9.txt".to_string()),
        ];
        sort_entries(&mut e);
        let names: Vec<&str> = e.iter().map(|(_, n)| n.as_str()).collect();
        assert_eq!(names, vec!["alpha", "Zeta", "a9.txt", "a10.txt", "b.txt"]);
    }

    #[test]
    fn formats_sizes() {
        assert_eq!(format_size(0), "0 bytes");
        assert_eq!(format_size(1), "1 byte");
        assert_eq!(format_size(1023), "1023 bytes");
        assert_eq!(format_size(1536), "1.5 KB");
        assert_eq!(format_size(10 * 1024 * 1024 + 1), "10 MB");
        assert_eq!(format_size(3 * 1024 * 1024 * 1024), "3.0 GB");
    }

    #[test]
    fn fits_into_the_window() {
        // Bigger than the box: shrunk, centred.
        assert_eq!(fit(4000, 3000, 800, 800, false), (0, 100, 800, 600));
        assert_eq!(fit(1000, 2000, 800, 600, false), (250, 0, 300, 600));
        // Smaller: native size unless enlarging.
        assert_eq!(fit(100, 50, 800, 600, false), (350, 275, 100, 50));
        assert_eq!(fit(100, 50, 800, 600, true), (0, 100, 800, 400));
        // Degenerate input.
        assert_eq!(fit(0, 10, 800, 600, false), (0, 0, 0, 0));
        assert_eq!(fit(10, 10, 0, 600, false), (0, 0, 0, 0));
        // A sliver never vanishes.
        assert_eq!(fit(10000, 1, 100, 100, false).3, 1);
    }

    #[test]
    fn exif_orientations() {
        assert_eq!(orientation_transform(1), (0, false));
        assert_eq!(orientation_transform(0), (0, false));
        assert_eq!(orientation_transform(6), (1, false));
        assert_eq!(orientation_transform(8), (3, false));
        assert_eq!(orientation_transform(3), (2, false));
        // 5-8 swap width and height (an odd number of quarter turns), 1-4 do not.
        for o in 1..=8 {
            assert_eq!(orientation_transform(o).0 % 2 == 1, o >= 5);
        }
    }
}
