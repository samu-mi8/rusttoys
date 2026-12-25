//! A pure parser for `.reg` files: the format regedit exports and `reg.exe import` reads.
//!
//! Two dialects: "Windows Registry Editor Version 5.00" (normally UTF-16 LE with a BOM)
//! and the older "REGEDIT4" (ANSI). Both have the same syntax:
//!
//! ```text
//! [HKEY_CURRENT_USER\Software\Example]      a key (created if missing)
//! [-HKEY_CURRENT_USER\Software\Old]         deletes a key and all its subkeys
//! "Name"="text with \"quotes\" and \\"      REG_SZ
//! @="default value"                         the key's default (unnamed) value
//! "Count"=dword:0000002a                    REG_DWORD
//! "Blob"=hex:01,02,03                       REG_BINARY
//! "Path"=hex(2):25,00,00,00                 any type by number: hex(2) REG_EXPAND_SZ,
//!                                           hex(7) REG_MULTI_SZ, hex(b) REG_QWORD...
//! "Gone"=-                                  deletes a value
//! ; a comment
//! ```
//!
//! Long hex data continues on the next line after a trailing `\`. Root keys can be
//! written in full or as HKLM, HKCU, HKCR, HKU, HKCC. Bad lines are reported with their
//! line number and skipped; nothing here panics, whatever the input.

pub const REG_NONE: u32 = 0;
pub const REG_SZ: u32 = 1;
pub const REG_EXPAND_SZ: u32 = 2;
pub const REG_BINARY: u32 = 3;
pub const REG_DWORD: u32 = 4;
pub const REG_DWORD_BIG_ENDIAN: u32 = 5;
pub const REG_LINK: u32 = 6;
pub const REG_MULTI_SZ: u32 = 7;
pub const REG_QWORD: u32 = 11;

/// At most this many problems are kept (a binary file fed in by mistake would produce
/// one per line); [`RegFile::error_count`] still counts them all.
const MAX_ERRORS: usize = 500;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Root {
    /// HKEY_CLASSES_ROOT
    Classes,
    CurrentUser,
    LocalMachine,
    Users,
    CurrentConfig,
}

impl Root {
    /// A root key's full name or its usual abbreviation, in any case.
    pub fn parse(s: &str) -> Option<Root> {
        match s.to_ascii_uppercase().as_str() {
            "HKEY_CLASSES_ROOT" | "HKCR" => Some(Root::Classes),
            "HKEY_CURRENT_USER" | "HKCU" => Some(Root::CurrentUser),
            "HKEY_LOCAL_MACHINE" | "HKLM" => Some(Root::LocalMachine),
            "HKEY_USERS" | "HKU" => Some(Root::Users),
            "HKEY_CURRENT_CONFIG" | "HKCC" => Some(Root::CurrentConfig),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Root::Classes => "HKEY_CLASSES_ROOT",
            Root::CurrentUser => "HKEY_CURRENT_USER",
            Root::LocalMachine => "HKEY_LOCAL_MACHINE",
            Root::Users => "HKEY_USERS",
            Root::CurrentConfig => "HKEY_CURRENT_CONFIG",
        }
    }

    /// Whether writing under this root needs administrator rights. `HKEY_CLASSES_ROOT`
    /// writes go to `HKLM\Software\Classes`, `HKEY_CURRENT_CONFIG` is part of HKLM, and
    /// `HKEY_USERS` holds other users' hives.
    pub fn needs_admin(self) -> bool {
        self != Root::CurrentUser
    }
}

/// A key: its root and the path below it (components separated by `\`, no empty ones).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyPath {
    pub root: Root,
    pub path: String,
}

impl KeyPath {
    /// `HKEY_CURRENT_USER\Software\Example` (or `HKCU\...`). `None` for an unknown root.
    pub fn parse(s: &str) -> Option<KeyPath> {
        let mut parts = s.split('\\').filter(|p| !p.is_empty());
        let root = Root::parse(parts.next()?.trim())?;
        Some(KeyPath {
            root,
            path: parts.collect::<Vec<_>>().join("\\"),
        })
    }

    /// The full name, as regedit shows it.
    pub fn display(&self) -> String {
        if self.path.is_empty() {
            self.root.name().to_string()
        } else {
            format!("{}\\{}", self.root.name(), self.path)
        }
    }

    pub fn components(&self) -> impl Iterator<Item = &str> {
        self.path.split('\\').filter(|c| !c.is_empty())
    }

    /// The path folded for comparisons: registry names ignore case.
    pub fn folded(&self) -> String {
        self.path.to_lowercase()
    }

    pub fn same(&self, other: &KeyPath) -> bool {
        self.root == other.root && self.folded() == other.folded()
    }

    /// Whether `other` is this key or one of its subkeys.
    pub fn contains(&self, other: &KeyPath) -> bool {
        if self.root != other.root {
            return false;
        }
        let (a, b) = (self.folded(), other.folded());
        a.is_empty() || a == b || (b.len() > a.len() && b.starts_with(&a) && b[a.len()..].starts_with('\\'))
    }

    pub fn parent(&self) -> Option<KeyPath> {
        if self.path.is_empty() {
            return None;
        }
        Some(KeyPath {
            root: self.root,
            path: self.path.rsplit_once('\\').map_or("", |(p, _)| p).to_string(),
        })
    }

    pub fn child(&self, name: &str) -> KeyPath {
        KeyPath {
            root: self.root,
            path: if self.path.is_empty() {
                name.to_string()
            } else {
                format!("{}\\{}", self.path, name)
            },
        }
    }
}

/// A value's type and raw bytes, exactly as the registry stores them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegData {
    pub kind: u32,
    pub bytes: Vec<u8>,
}

impl RegData {
    /// A string value (`REG_SZ`, `REG_EXPAND_SZ`) with its terminating NUL, as regedit
    /// writes it.
    pub fn string(kind: u32, text: &str) -> RegData {
        let bytes = text
            .encode_utf16()
            .chain(std::iter::once(0))
            .flat_map(u16::to_le_bytes)
            .collect();
        RegData { kind, bytes }
    }

    pub fn dword(v: u32) -> RegData {
        RegData {
            kind: REG_DWORD,
            bytes: v.to_le_bytes().to_vec(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// "Windows Registry Editor Version 5.00"
    V5,
    /// "REGEDIT4"
    Regedit4,
}

impl Format {
    pub fn label(self) -> &'static str {
        match self {
            Format::V5 => "Version 5.00",
            Format::Regedit4 => "REGEDIT4",
        }
    }
}

/// One `"name"=data` line. `name` is empty for the default value (`@`); `data` is `None`
/// for a deletion (`"name"=-`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValueLine {
    pub line: usize,
    pub name: String,
    pub data: Option<RegData>,
}

/// A `[key]` or `[-key]` line and the values under it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyBlock {
    pub line: usize,
    pub path: KeyPath,
    pub delete: bool,
    pub values: Vec<ValueLine>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseError {
    /// 1-based.
    pub line: usize,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegFile {
    pub format: Format,
    pub blocks: Vec<KeyBlock>,
    /// The first [`MAX_ERRORS`] problems; the lines they are on were skipped.
    pub errors: Vec<ParseError>,
    pub error_count: usize,
}

impl RegFile {
    fn error(&mut self, line: usize, message: impl Into<String>) {
        self.error_count += 1;
        if self.errors.len() < MAX_ERRORS {
            self.errors.push(ParseError {
                line,
                message: message.into(),
            });
        }
    }
}

// ---------------------------------------------------------------------------
// Text decoding

/// The file's text: UTF-16 (BOM or the typical `W\0i\0` pattern), UTF-8 (BOM or valid),
/// otherwise ANSI through `ansi` (the system code page in the app, Windows-1252 in tests).
pub fn decode_text_with(bytes: &[u8], ansi: impl Fn(&[u8]) -> String) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return utf16(rest, false);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return utf16(rest, true);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    if bytes.len() >= 4 && bytes[0] != 0 && bytes[1] == 0 && bytes[3] == 0 {
        return utf16(bytes, false);
    }
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(_) => ansi(bytes),
    }
}

/// [`decode_text_with`] with Windows-1252 for ANSI files.
#[cfg(test)]
pub fn decode_text(bytes: &[u8]) -> String {
    decode_text_with(bytes, |b| b.iter().map(|&c| cp1252(c)).collect())
}

fn utf16(bytes: &[u8], big_endian: bool) -> String {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| {
            if big_endian {
                u16::from_be_bytes([c[0], c[1]])
            } else {
                u16::from_le_bytes([c[0], c[1]])
            }
        })
        .collect();
    String::from_utf16_lossy(&units)
}

/// Windows-1252: Latin-1 plus typographic characters in 0x80..0x9F.
pub fn cp1252(b: u8) -> char {
    const HIGH: [u16; 32] = [
        0x20AC, 0x0081, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021, 0x02C6, 0x2030, 0x0160, 0x2039,
        0x0152, 0x008D, 0x017D, 0x008F, 0x0090, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022, 0x2013, 0x2014,
        0x02DC, 0x2122, 0x0161, 0x203A, 0x0153, 0x009D, 0x017E, 0x0178,
    ];
    match b {
        0x80..=0x9F => char::from_u32(HIGH[(b - 0x80) as usize] as u32).unwrap_or('\u{FFFD}'),
        _ => b as char,
    }
}

// ---------------------------------------------------------------------------
// Parsing

pub const HEADER_V5: &str = "Windows Registry Editor Version 5.00";
pub const HEADER_V4: &str = "REGEDIT4";

/// Parses raw file bytes. See [`parse_text`]. (The app decodes with the system code
/// page instead, through [`decode_text_with`].)
#[cfg(test)]
pub fn parse_bytes(bytes: &[u8]) -> Result<RegFile, ParseError> {
    parse_text(&decode_text(bytes))
}

/// Parses the text of a `.reg` file. `Err` only when it is not one at all (wrong first
/// line); problems further down are collected in [`RegFile::errors`].
pub fn parse_text(text: &str) -> Result<RegFile, ParseError> {
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let lines: Vec<&str> = text
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();

    let mut i = 0;
    while i < lines.len() && lines[i].trim().is_empty() {
        i += 1;
    }
    let header = lines.get(i).map_or("", |l| l.trim());
    let format = if header.eq_ignore_ascii_case(HEADER_V5) {
        Format::V5
    } else if header.eq_ignore_ascii_case(HEADER_V4) {
        Format::Regedit4
    } else {
        return Err(ParseError {
            line: (i + 1).min(lines.len().max(1)),
            message: format!(
                "Not a registry file: the first line must be \"{HEADER_V5}\" or \"{HEADER_V4}\"."
            ),
        });
    };

    let mut file = RegFile {
        format,
        blocks: Vec::new(),
        errors: Vec::new(),
        error_count: 0,
    };
    // Index of the block values go to; `None` before the first key or after a bad one.
    let mut current: Option<usize> = None;
    // The last key line could not be read: its values are skipped without more errors.
    let mut skipping = false;
    i += 1;
    while i < lines.len() {
        let start = i + 1;
        let first = lines[i].trim();
        i += 1;
        if first.is_empty() || first.starts_with(';') {
            continue;
        }
        if first.starts_with('[') {
            match parse_key_line(first) {
                Ok((path, delete)) => {
                    file.blocks.push(KeyBlock {
                        line: start,
                        path,
                        delete,
                        values: Vec::new(),
                    });
                    current = Some(file.blocks.len() - 1);
                    skipping = false;
                }
                Err(message) => {
                    file.error(start, message);
                    current = None;
                    skipping = true;
                }
            }
            continue;
        }

        // A value, possibly continued on the next lines with a trailing backslash.
        let mut logical = first.to_string();
        while logical.ends_with('\\') {
            logical.pop();
            match lines.get(i).map(|l| l.trim()) {
                // A key line ends the data even after a dangling backslash.
                Some(next) if !next.starts_with('[') => {
                    logical.push_str(next);
                    i += 1;
                }
                _ => break,
            }
        }

        match current {
            None if skipping => {}
            None => file.error(start, "Value outside of any [key]: skipped."),
            Some(b) if file.blocks[b].delete => {
                file.error(start, "Values under a key being deleted are ignored.")
            }
            Some(b) => match parse_value(&logical) {
                Ok((name, data)) => file.blocks[b].values.push(ValueLine {
                    line: start,
                    name,
                    data,
                }),
                Err(message) => file.error(start, message),
            },
        }
    }
    Ok(file)
}

/// `[HKEY_...\path]` or `[-HKEY_...\path]`; anything after the `]` must be a comment.
fn parse_key_line(line: &str) -> Result<(KeyPath, bool), String> {
    let Some(close) = line.rfind(']') else {
        return Err("Key line without a closing \"]\".".into());
    };
    let after = line[close + 1..].trim();
    if !after.is_empty() && !after.starts_with(';') {
        return Err("Unexpected text after the key's \"]\".".into());
    }
    let inner = &line[1..close];
    let (inner, delete) = match inner.strip_prefix('-') {
        Some(rest) => (rest, true),
        None => (inner, false),
    };
    if inner.trim().is_empty() {
        return Err("Empty key name.".into());
    }
    match KeyPath::parse(inner) {
        Some(path) => Ok((path, delete)),
        None => {
            let root = inner.split('\\').find(|p| !p.is_empty()).unwrap_or("").trim();
            Err(format!("Unknown root key \"{root}\": its values are skipped."))
        }
    }
}

/// `"name"=data` or `@=data`.
fn parse_value(line: &str) -> Result<(String, Option<RegData>), String> {
    let (name, rest) = if let Some(rest) = line.strip_prefix('@') {
        (String::new(), rest)
    } else if line.starts_with('"') {
        quoted(line)?
    } else {
        return Err("Expected a value name in quotes, or @ for the default value.".into());
    };
    let Some(data) = rest.trim_start().strip_prefix('=') else {
        return Err("Expected \"=\" after the value name.".into());
    };
    Ok((name, parse_data(data)?))
}

/// The `"..."` string `s` starts with, unescaped (`\\` and `\"`), and what follows it.
fn quoted(s: &str) -> Result<(String, &str), String> {
    let mut out = String::new();
    let mut chars = s.char_indices().skip(1);
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => return Ok((out, &s[i + 1..])),
            '\\' => match chars.next() {
                Some((_, '\\')) => out.push('\\'),
                Some((_, '"')) => out.push('"'),
                // Unknown escapes are kept as they are, as regedit does.
                Some((_, other)) => {
                    out.push('\\');
                    out.push(other);
                }
                None => break,
            },
            c => out.push(c),
        }
    }
    Err("Missing closing quote.".into())
}

/// Whether what follows some data is nothing or a comment.
fn only_comment(rest: &str) -> bool {
    let rest = rest.trim();
    rest.is_empty() || rest.starts_with(';')
}

fn strip_comment(s: &str) -> &str {
    s.split(';').next().unwrap_or("")
}

/// The data after `=`. `None` is a deletion (`-`).
fn parse_data(s: &str) -> Result<Option<RegData>, String> {
    let s = s.trim_start();
    if let Some(rest) = s.strip_prefix('-') {
        if only_comment(rest) {
            return Ok(None);
        }
        return Err("Unexpected text after \"-\".".into());
    }
    if s.starts_with('"') {
        let (text, rest) = quoted(s)?;
        if !only_comment(rest) {
            return Err("Unexpected text after the closing quote.".into());
        }
        return Ok(Some(RegData::string(REG_SZ, &text)));
    }
    // ASCII lowercase keeps byte offsets, so slicing `s` after a matched prefix is safe.
    let lower = s.to_ascii_lowercase();
    if lower.starts_with("dword:") {
        let digits = strip_comment(&s[6..]).trim();
        if digits.is_empty() || digits.len() > 8 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!(
                "Invalid dword \"{digits}\": expected 1 to 8 hexadecimal digits."
            ));
        }
        let v = u32::from_str_radix(digits, 16).map_err(|_| format!("Invalid dword \"{digits}\"."))?;
        return Ok(Some(RegData::dword(v)));
    }
    if lower.starts_with("hex") {
        let rest = &s[3..];
        let (kind, bytes) = if let Some(bytes) = rest.strip_prefix(':') {
            (REG_BINARY, bytes)
        } else if let Some(inner) = rest.strip_prefix('(') {
            let Some(close) = inner.find(')') else {
                return Err("Missing \")\" after hex(.".into());
            };
            let digits = inner[..close].trim();
            if digits.is_empty() || digits.len() > 8 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(format!("Invalid value type \"hex({digits})\"."));
            }
            let kind = u32::from_str_radix(digits, 16).map_err(|_| format!("Invalid type \"{digits}\"."))?;
            let Some(bytes) = inner[close + 1..].strip_prefix(':') else {
                return Err(format!("Expected \":\" after \"hex({digits})\"."));
            };
            (kind, bytes)
        } else {
            return Err("Expected \"hex:\" or \"hex(type):\".".into());
        };
        return Ok(Some(RegData {
            kind,
            bytes: parse_hex_bytes(strip_comment(bytes))?,
        }));
    }
    Err("Unrecognised value data: expected \"text\", dword:, hex:, hex(type): or -.".into())
}

/// `01,02, ff` (a trailing comma is fine; nothing at all is an empty value).
fn parse_hex_bytes(s: &str) -> Result<Vec<u8>, String> {
    let s = s.trim();
    if s.is_empty() {
        return Ok(Vec::new());
    }
    let s = s.strip_suffix(',').unwrap_or(s);
    s.split(',')
        .map(|item| {
            let item = item.trim();
            if item.is_empty() || item.len() > 2 || !item.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(format!("Invalid hex byte \"{item}\"."));
            }
            u8::from_str_radix(item, 16).map_err(|_| format!("Invalid hex byte \"{item}\"."))
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Decoding data for display and comparison

fn units(bytes: &[u8]) -> Vec<u16> {
    bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect()
}

/// The text of a string value, without its terminating NUL(s).
pub fn sz_text(bytes: &[u8]) -> String {
    let mut u = units(bytes);
    while u.last() == Some(&0) {
        u.pop();
    }
    String::from_utf16_lossy(&u)
}

/// The strings of a `REG_MULTI_SZ`, without the empty one that ends the list.
pub fn multi_sz(bytes: &[u8]) -> Vec<String> {
    let mut u = units(bytes);
    while u.last() == Some(&0) {
        u.pop();
    }
    if u.is_empty() {
        return Vec::new();
    }
    u.split(|&c| c == 0).map(String::from_utf16_lossy).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sz_hex(text: &str) -> String {
        RegData::string(REG_SZ, text)
            .bytes
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<Vec<_>>()
            .join(",")
    }

    fn parse(text: &str) -> RegFile {
        parse_text(text).expect("a registry file")
    }

    fn utf16le_bom(text: &str) -> Vec<u8> {
        let mut out = vec![0xFF, 0xFE];
        out.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        out
    }

    const SAMPLE: &str = "Windows Registry Editor Version 5.00\r\n\
\r\n\
; exported by regedit\r\n\
[HKEY_CURRENT_USER\\Software\\RustToys Test]\r\n\
@=\"default\"\r\n\
\"Name\"=\"C:\\\\Program Files\\\\App \\\"quoted\\\"\"\r\n\
\"Count\"=dword:0000002a\r\n\
\"Blob\"=hex:de,ad,be,ef\r\n\
\"Path\"=hex(2):25,00,54,00,4d,00,50,00,25,00,00,00\r\n\
\"List\"=hex(7):61,00,00,00,62,00,63,00,00,00,00,00\r\n\
\"Big\"=hex(b):01,00,00,00,00,00,00,00\r\n\
\"Old\"=-\r\n\
\r\n\
[-HKEY_LOCAL_MACHINE\\SOFTWARE\\Obsolete]\r\n\
\r\n\
[HKCR\\.rtt]\r\n\
@=\"rtt_file\"\r\n";

    #[test]
    fn parses_a_regedit_export() {
        let f = parse(SAMPLE);
        assert_eq!(f.format, Format::V5);
        assert!(f.errors.is_empty(), "{:?}", f.errors);
        assert_eq!(f.blocks.len(), 3);

        let b = &f.blocks[0];
        assert_eq!(b.line, 4);
        assert_eq!(b.path.root, Root::CurrentUser);
        assert_eq!(b.path.path, "Software\\RustToys Test");
        assert!(!b.delete);
        let names: Vec<&str> = b.values.iter().map(|v| v.name.as_str()).collect();
        assert_eq!(names, ["", "Name", "Count", "Blob", "Path", "List", "Big", "Old"]);
        assert_eq!(b.values[0].data, Some(RegData::string(REG_SZ, "default")));
        assert_eq!(
            b.values[1].data,
            Some(RegData::string(REG_SZ, "C:\\Program Files\\App \"quoted\""))
        );
        assert_eq!(b.values[2].data, Some(RegData::dword(42)));
        assert_eq!(
            b.values[3].data,
            Some(RegData {
                kind: REG_BINARY,
                bytes: vec![0xde, 0xad, 0xbe, 0xef]
            })
        );
        let path = b.values[4].data.as_ref().unwrap();
        assert_eq!(path.kind, REG_EXPAND_SZ);
        assert_eq!(sz_text(&path.bytes), "%TMP%");
        let list = b.values[5].data.as_ref().unwrap();
        assert_eq!(list.kind, REG_MULTI_SZ);
        assert_eq!(multi_sz(&list.bytes), ["a", "bc"]);
        let big = b.values[6].data.as_ref().unwrap();
        assert_eq!(big.kind, REG_QWORD);
        assert_eq!(big.bytes, 1u64.to_le_bytes());
        assert_eq!(b.values[7].data, None);
        assert_eq!(b.values[7].line, 12);

        assert!(f.blocks[1].delete);
        assert_eq!(f.blocks[1].path.root, Root::LocalMachine);
        assert_eq!(
            f.blocks[1].path.display(),
            "HKEY_LOCAL_MACHINE\\SOFTWARE\\Obsolete"
        );
        assert_eq!(f.blocks[2].path.root, Root::Classes);
    }

    #[test]
    fn reads_utf16_with_bom_and_regedit4_ansi() {
        let f = parse_bytes(&utf16le_bom(SAMPLE)).unwrap();
        assert_eq!(f.blocks.len(), 3);
        assert!(f.errors.is_empty());

        // REGEDIT4 in Windows-1252: "café" with é = 0xE9, and a euro sign (0x80).
        let mut ansi = b"REGEDIT4\r\n\r\n[HKEY_CURRENT_USER\\Software\\T]\r\n\"N\"=\"caf".to_vec();
        ansi.extend([0xE9, 0x20, 0x80]);
        ansi.extend(b"\"\r\n");
        let f = parse_bytes(&ansi).unwrap();
        assert_eq!(f.format, Format::Regedit4);
        assert_eq!(
            f.blocks[0].values[0].data,
            Some(RegData::string(REG_SZ, "café €"))
        );

        // UTF-8 with a BOM, and UTF-16 without one.
        let mut utf8 = vec![0xEF, 0xBB, 0xBF];
        utf8.extend(SAMPLE.as_bytes());
        assert_eq!(parse_bytes(&utf8).unwrap().blocks.len(), 3);
        let bare: Vec<u8> = SAMPLE.encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(parse_bytes(&bare).unwrap().blocks.len(), 3);
        // Big-endian UTF-16 with a BOM.
        let mut be = vec![0xFE, 0xFF];
        be.extend(SAMPLE.encode_utf16().flat_map(u16::to_be_bytes));
        assert_eq!(parse_bytes(&be).unwrap().blocks.len(), 3);
    }

    #[test]
    fn ansi_fallback_is_pluggable() {
        let text = decode_text_with(&[b'R', 0xFF, b'X'], |_| "custom".into());
        assert_eq!(text, "custom");
        assert_eq!(cp1252(0x41), 'A');
        assert_eq!(cp1252(0x93), '\u{201C}');
        assert_eq!(cp1252(0xFF), 'ÿ');
    }

    #[test]
    fn rejects_files_without_the_header() {
        let e = parse_text("hello\n[HKEY_CURRENT_USER\\X]").unwrap_err();
        assert_eq!(e.line, 1);
        assert!(e.message.contains("Not a registry file"));
        assert_eq!(parse_text("").unwrap_err().line, 1);
        assert_eq!(parse_text("\n\n  \nnope").unwrap_err().line, 4);
        // Leading blank lines and odd case are tolerated.
        assert!(parse_text("\r\n  regedit4  \r\n").is_ok());
    }

    #[test]
    fn joins_continued_hex_lines() {
        let text = "Windows Registry Editor Version 5.00\n\
[HKEY_CURRENT_USER\\T]\n\
\"Long\"=hex:00,01,02,\\\n  03,04,\\\n  05\n\
\"After\"=dword:1\n";
        let f = parse(text);
        assert!(f.errors.is_empty(), "{:?}", f.errors);
        let v = &f.blocks[0].values;
        assert_eq!(v[0].line, 3);
        assert_eq!(v[0].data.as_ref().unwrap().bytes, [0, 1, 2, 3, 4, 5]);
        assert_eq!(v[1].line, 6);
        assert_eq!(v[1].data, Some(RegData::dword(1)));

        // A dangling backslash before a key line or the end of the file.
        let text =
            "REGEDIT4\n[HKEY_CURRENT_USER\\T]\n\"A\"=hex:01,\\\n[HKEY_CURRENT_USER\\U]\n\"B\"=hex:02,\\";
        let f = parse(text);
        assert!(f.errors.is_empty(), "{:?}", f.errors);
        assert_eq!(f.blocks.len(), 2);
        assert_eq!(f.blocks[0].values[0].data.as_ref().unwrap().bytes, [1]);
        assert_eq!(f.blocks[1].values[0].data.as_ref().unwrap().bytes, [2]);
    }

    #[test]
    fn root_aliases_and_paths() {
        for (alias, root) in [
            ("HKLM", Root::LocalMachine),
            ("hkcu", Root::CurrentUser),
            ("HKCR", Root::Classes),
            ("HKU", Root::Users),
            ("HKCC", Root::CurrentConfig),
            ("HKEY_USERS", Root::Users),
            ("hkey_current_config", Root::CurrentConfig),
        ] {
            let f = parse(&format!("REGEDIT4\n[{alias}\\A\\B]\n"));
            assert_eq!(f.blocks[0].path.root, root, "{alias}");
            assert_eq!(f.blocks[0].path.path, "A\\B");
        }
        let p = KeyPath::parse("HKCU\\\\Software\\Foo\\").unwrap();
        assert_eq!(p.path, "Software\\Foo");
        assert_eq!(p.display(), "HKEY_CURRENT_USER\\Software\\Foo");
        assert_eq!(p.parent().unwrap().display(), "HKEY_CURRENT_USER\\Software");
        assert_eq!(
            p.parent().unwrap().parent().unwrap().display(),
            "HKEY_CURRENT_USER"
        );
        assert!(p.parent().unwrap().parent().unwrap().parent().is_none());
        assert_eq!(p.child("Bar").path, "Software\\Foo\\Bar");
        let root = KeyPath::parse("HKLM").unwrap();
        assert_eq!(root.path, "");
        assert_eq!(root.child("X").path, "X");
        assert!(KeyPath::parse("HKEY_NOPE\\X").is_none());

        let a = KeyPath::parse("HKCU\\Software\\Foo").unwrap();
        assert!(a.contains(&KeyPath::parse("HKEY_CURRENT_USER\\software\\FOO\\x").unwrap()));
        assert!(a.contains(&a));
        assert!(!a.contains(&KeyPath::parse("HKCU\\Software\\Foobar").unwrap()));
        assert!(!a.contains(&KeyPath::parse("HKLM\\Software\\Foo").unwrap()));
        assert!(!a.contains(&KeyPath::parse("HKCU\\Software").unwrap()));
        assert!(KeyPath::parse("HKCU").unwrap().contains(&a));
        assert!(a.same(&KeyPath::parse("hkcu\\SOFTWARE\\foo").unwrap()));
    }

    #[test]
    fn string_escapes_and_names() {
        let text = format!(
            "REGEDIT4\n[HKCU\\T]\n\"a=b\"=\"x=y\"\n\"q\\\"\"=\"\\\\\\\\server\\\\share\"\n\"odd\"=\"keep \\t as is\"\n\"e\"=\"\"\n\"h\"=hex(1):{}\n\"spaced\" = \"v\" ; note\n",
            sz_hex("hi")
        );
        let f = parse(&text);
        assert!(f.errors.is_empty(), "{:?}", f.errors);
        let v = &f.blocks[0].values;
        assert_eq!(v[0].name, "a=b");
        assert_eq!(v[0].data, Some(RegData::string(REG_SZ, "x=y")));
        assert_eq!(v[1].name, "q\"");
        assert_eq!(v[1].data, Some(RegData::string(REG_SZ, "\\\\server\\share")));
        assert_eq!(v[2].data, Some(RegData::string(REG_SZ, "keep \\t as is")));
        assert_eq!(v[3].data, Some(RegData::string(REG_SZ, "")));
        assert_eq!(v[4].data, Some(RegData::string(REG_SZ, "hi")));
        assert_eq!(v[5].name, "spaced");
    }

    #[test]
    fn dword_and_hex_forms() {
        let text = "REGEDIT4\n[HKCU\\T]\n\"a\"=DWORD:FFFFFFFF\n\"b\"=dword:0\n\"c\"=hex:\n\"d\"=hex(0):\n\"e\"=HEX(B):ff,ff,ff,ff,ff,ff,ff,ff ; max\n\"f\"=hex( 4 ):01,00,00,00\n\"g\"=hex:1, 2 ,a,\n";
        let f = parse(text);
        assert!(f.errors.is_empty(), "{:?}", f.errors);
        let v = &f.blocks[0].values;
        assert_eq!(v[0].data, Some(RegData::dword(u32::MAX)));
        assert_eq!(v[1].data, Some(RegData::dword(0)));
        assert_eq!(
            v[2].data,
            Some(RegData {
                kind: REG_BINARY,
                bytes: vec![]
            })
        );
        assert_eq!(
            v[3].data,
            Some(RegData {
                kind: REG_NONE,
                bytes: vec![]
            })
        );
        assert_eq!(v[4].data.as_ref().unwrap().kind, REG_QWORD);
        assert_eq!(v[4].data.as_ref().unwrap().bytes, [0xff; 8]);
        assert_eq!(v[5].data, Some(RegData::dword(1)));
        assert_eq!(v[6].data.as_ref().unwrap().bytes, [1, 2, 10]);
    }

    #[test]
    fn reports_errors_with_line_numbers() {
        let text = "Windows Registry Editor Version 5.00\n\
\"orphan\"=\"x\"\n\
[HKEY_NOWHERE\\X]\n\
\"skipped\"=\"silently\"\n\
[HKCU\\Good]\n\
\"a\"=dword:123456789\n\
\"b\"=dword:xyz\n\
\"c\"=hex:1,,2\n\
\"d\"=hex:100\n\
\"e\"=hex(zz):00\n\
\"f\"=\"unterminated\n\
\"g\"=\"x\" trailing\n\
\"h\"=sz:abc\n\
noquote=1\n\
\"i\"\n\
\"j\"=- extra\n\
\"ok\"=dword:1\n\
[HKCU\\Broken\n\
[]\n\
[-HKCU\\Gone]\n\
\"under\"=\"deleted\"\n\
[HKCU\\X] junk\n\
\"k\"=hex(4)01\n";
        let f = parse(text);
        let lines: Vec<usize> = f.errors.iter().map(|e| e.line).collect();
        assert_eq!(
            lines,
            [2, 3, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 18, 19, 21, 22]
        );
        assert_eq!(f.error_count, lines.len());
        // The good value survives; the value after the bad key line is skipped silently.
        let good = f.blocks.iter().find(|b| b.path.path == "Good").unwrap();
        assert_eq!(good.values.len(), 1);
        assert_eq!(good.values[0].name, "ok");
        assert!(f.errors[1].message.contains("HKEY_NOWHERE"));
        assert!(f.blocks.iter().any(|b| b.delete && b.path.path == "Gone"));
    }

    #[test]
    fn caps_the_error_list() {
        let mut text = String::from("REGEDIT4\n");
        for _ in 0..(MAX_ERRORS + 50) {
            text.push_str("garbage\n");
        }
        let f = parse(&text);
        assert_eq!(f.errors.len(), MAX_ERRORS);
        assert_eq!(f.error_count, MAX_ERRORS + 50);
    }

    #[test]
    fn decodes_strings_and_lists() {
        assert_eq!(sz_text(&RegData::string(REG_SZ, "abc").bytes), "abc");
        // Without a terminator, with an odd byte, or with several NULs.
        assert_eq!(sz_text(&[0x61, 0, 0x62]), "a");
        assert_eq!(sz_text(&[0x61, 0, 0, 0, 0, 0]), "a");
        assert_eq!(sz_text(&[]), "");
        assert!(multi_sz(&[0, 0]).is_empty());
        assert!(multi_sz(&[]).is_empty());
        assert_eq!(
            multi_sz(&[0x61, 0, 0, 0, 0, 0, 0x62, 0, 0, 0, 0, 0]),
            ["a", "", "b"]
        );
        assert_eq!(multi_sz(&[0x61, 0]), ["a"]);
    }

    /// A tiny deterministic generator for the fuzz-ish tests.
    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            self.0 >> 33
        }
    }

    #[test]
    fn never_panics_on_truncations_and_garbage() {
        let utf16 = utf16le_bom(SAMPLE);
        // Every truncation of the text and of the UTF-16 bytes.
        for n in 0..=SAMPLE.len() {
            if SAMPLE.is_char_boundary(n) {
                let _ = parse_text(&SAMPLE[..n]);
            }
        }
        for n in 0..=utf16.len() {
            let _ = parse_bytes(&utf16[..n]);
        }
        // Random byte flips, insertions of syntax characters and random slices.
        let mut rng = Lcg(0x5EED);
        let specials = b"[]\\\"@=-;:(),\r\n\0\xFF\xFE";
        for _ in 0..3000 {
            let mut bytes = SAMPLE.as_bytes().to_vec();
            for _ in 0..(1 + rng.next() % 8) {
                let at = (rng.next() as usize) % bytes.len();
                match rng.next() % 3 {
                    0 => bytes[at] = rng.next() as u8,
                    1 => bytes.insert(at, specials[(rng.next() as usize) % specials.len()]),
                    _ => {
                        bytes.remove(at);
                    }
                }
            }
            let start = (rng.next() as usize) % (bytes.len() / 4 + 1);
            let end = start + (rng.next() as usize) % (bytes.len() - start + 1);
            let _ = parse_bytes(&bytes);
            let _ = parse_bytes(&bytes[start..end]);
            // Keep the header so the body parser sees the damage.
            let mut with_header = b"REGEDIT4\n".to_vec();
            with_header.extend_from_slice(&bytes[start..end]);
            let _ = parse_bytes(&with_header);
        }
        // Pure noise.
        for len in [1usize, 2, 3, 7, 64, 1024] {
            let noise: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
            let _ = parse_bytes(&noise);
            let mut with_header = HEADER_V5.as_bytes().to_vec();
            with_header.push(b'\n');
            with_header.extend(&noise);
            let _ = parse_bytes(&with_header);
        }
    }
}
