//! Optional persistence: `%APPDATA%\RustToys\clipboard.bin`.
//!
//! The file is a DPAPI blob (`CryptProtectData`, current-user scope): only the same
//! Windows account on the same machine can decrypt it, and DPAPI's integrity check makes
//! any change to the file fail decryption. Inside is a small binary list of texts:
//!
//! ```text
//! "RTCH" version:u8 count:u32  { flags:u8 copied:u64 len:u32 utf8[len] } * count
//! ```
//!
//! All integers little-endian; `flags` bit 0 = pinned; `copied` = Unix seconds. Images
//! are never written.

use std::path::{Path, PathBuf};

use windows::core::w;
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};

const MAGIC: &[u8; 4] = b"RTCH";
const VERSION: u8 = 1;
const MAX_COUNT: usize = 10_000;
/// Extra DPAPI input: not a secret (it is in the executable), but another program cannot
/// unprotect the blob with a blind `CryptUnprotectData` call without knowing it.
const ENTROPY: &[u8] = b"RustToys.ClipboardHistory.v1";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Saved {
    pub text: String,
    pub pinned: bool,
    /// Unix seconds.
    pub copied: u64,
}

pub fn path() -> PathBuf {
    crate::config::dir().join("clipboard.bin")
}

pub fn encode(items: &[Saved]) -> Vec<u8> {
    let mut out = Vec::with_capacity(9 + items.iter().map(|s| 13 + s.text.len()).sum::<usize>());
    out.extend_from_slice(MAGIC);
    out.push(VERSION);
    out.extend_from_slice(&(items.len() as u32).to_le_bytes());
    for s in items {
        out.push(s.pinned as u8);
        out.extend_from_slice(&s.copied.to_le_bytes());
        out.extend_from_slice(&(s.text.len() as u32).to_le_bytes());
        out.extend_from_slice(s.text.as_bytes());
    }
    out
}

/// `None` for anything that is not exactly a well-formed list (wrong magic or version,
/// truncated, bad UTF-8, absurd sizes, trailing bytes).
pub fn decode(b: &[u8], max_text: usize) -> Option<Vec<Saved>> {
    let mut r = Reader { b, at: 0 };
    if r.take(4)? != MAGIC || r.take(1)?[0] != VERSION {
        return None;
    }
    let count = r.u32()? as usize;
    if count > MAX_COUNT {
        return None;
    }
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let flags = r.take(1)?[0];
        let copied = u64::from_le_bytes(r.take(8)?.try_into().ok()?);
        let len = r.u32()? as usize;
        if flags > 1 || len > max_text {
            return None;
        }
        let text = std::str::from_utf8(r.take(len)?).ok()?.to_string();
        out.push(Saved {
            text,
            pinned: flags & 1 != 0,
            copied,
        });
    }
    (r.at == b.len()).then_some(out)
}

struct Reader<'a> {
    b: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let s = self.b.get(self.at..self.at.checked_add(n)?)?;
        self.at += n;
        Some(s)
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
}

/// Overwrites a buffer that held clipboard text (best effort: the optimizer may not
/// remove volatile writes).
pub fn wipe(buf: &mut [u8]) {
    for b in buf.iter_mut() {
        unsafe { std::ptr::write_volatile(b, 0) };
    }
}

fn blob(data: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB {
        cbData: data.len() as u32,
        pbData: data.as_ptr() as *mut u8,
    }
}

/// Copies and frees a blob DPAPI allocated, wiping it first when it held plain text.
unsafe fn take_blob(out: CRYPT_INTEGER_BLOB, secret: bool) -> Vec<u8> {
    if out.pbData.is_null() {
        return Vec::new();
    }
    let slice = std::slice::from_raw_parts_mut(out.pbData, out.cbData as usize);
    let v = slice.to_vec();
    if secret {
        wipe(slice);
    }
    let _ = LocalFree(Some(HLOCAL(out.pbData as *mut _)));
    v
}

pub fn protect(plain: &[u8]) -> Option<Vec<u8>> {
    unsafe {
        let input = blob(plain);
        let entropy = blob(ENTROPY);
        let mut out = CRYPT_INTEGER_BLOB::default();
        CryptProtectData(
            &input,
            w!("RustToys clipboard history"),
            Some(&entropy),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out,
        )
        .ok()?;
        Some(take_blob(out, false))
    }
}

pub fn unprotect(sealed: &[u8]) -> Option<Vec<u8>> {
    unsafe {
        let input = blob(sealed);
        let entropy = blob(ENTROPY);
        let mut out = CRYPT_INTEGER_BLOB::default();
        CryptUnprotectData(
            &input,
            None,
            Some(&entropy),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out,
        )
        .ok()?;
        Some(take_blob(out, true))
    }
}

pub enum Loaded {
    Missing,
    /// Unreadable, not ours, tampered with, or from another Windows account.
    Corrupt,
    Items(Vec<Saved>),
}

pub fn load(path: &Path, max_text: usize) -> Loaded {
    let Ok(sealed) = std::fs::read(path) else {
        return if path.exists() {
            Loaded::Corrupt
        } else {
            Loaded::Missing
        };
    };
    let Some(mut plain) = unprotect(&sealed) else {
        return Loaded::Corrupt;
    };
    let items = decode(&plain, max_text);
    wipe(&mut plain);
    items.map_or(Loaded::Corrupt, Loaded::Items)
}

/// Encrypts and writes `items` (through a temporary file, so a crash never leaves half a
/// file); with nothing to keep, removes the file instead.
pub fn save(path: &Path, items: &[Saved]) -> std::io::Result<()> {
    if items.is_empty() {
        remove(path);
        return Ok(());
    }
    let mut plain = encode(items);
    let sealed = protect(&plain);
    wipe(&mut plain);
    let sealed = sealed.ok_or_else(std::io::Error::last_os_error)?;
    let tmp = path.with_extension("bin.tmp");
    std::fs::write(&tmp, &sealed)?;
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

pub fn remove(path: &Path) {
    let _ = std::fs::remove_file(path);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items() -> Vec<Saved> {
        vec![
            Saved {
                text: "pinned ✓ àè\r\nline".into(),
                pinned: true,
                copied: 1_766_000_000,
            },
            Saved {
                text: "recent".into(),
                pinned: false,
                copied: 0,
            },
        ]
    }

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rusttoys-test-{name}-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&d);
        d
    }

    #[test]
    fn round_trips() {
        let v = items();
        assert_eq!(decode(&encode(&v), 1 << 20), Some(v));
        assert_eq!(decode(&encode(&[]), 1 << 20), Some(vec![]));
    }

    #[test]
    fn rejects_corrupted_data() {
        let good = encode(&items());
        for cut in 0..good.len() {
            assert!(decode(&good[..cut], 1 << 20).is_none(), "truncated at {cut}");
        }
        let mut extra = good.clone();
        extra.push(0);
        assert!(decode(&extra, 1 << 20).is_none(), "trailing bytes");
        let mut magic = good.clone();
        magic[0] = b'X';
        assert!(decode(&magic, 1 << 20).is_none());
        let mut version = good.clone();
        version[4] = 99;
        assert!(decode(&version, 1 << 20).is_none());
        let mut flags = good.clone();
        flags[9] = 7;
        assert!(decode(&flags, 1 << 20).is_none());
        let mut count = good.clone();
        count[5..9].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(decode(&count, 1 << 20).is_none());
        assert!(decode(&good, 3).is_none(), "text longer than the cap");
        let mut utf8 = encode(&[Saved {
            text: "ab".into(),
            pinned: false,
            copied: 0,
        }]);
        let n = utf8.len();
        utf8[n - 1] = 0xFF;
        assert!(decode(&utf8, 1 << 20).is_none(), "invalid UTF-8");
    }

    #[test]
    fn dpapi_round_trip_and_tamper_check() {
        let sealed = protect(b"secret").unwrap();
        assert!(!sealed.windows(6).any(|w| w == b"secret"), "not stored in clear");
        assert_eq!(unprotect(&sealed).unwrap(), b"secret");
        let mut bad = sealed.clone();
        let mid = bad.len() / 2;
        bad[mid] ^= 0x55;
        assert!(unprotect(&bad).is_none());
    }

    #[test]
    fn file_save_load_and_corruption() {
        let dir = temp_dir("clipstore");
        let file = dir.join("clipboard.bin");
        assert!(matches!(load(&file, 1 << 20), Loaded::Missing));
        save(&file, &items()).unwrap();
        match load(&file, 1 << 20) {
            Loaded::Items(v) => assert_eq!(v, items()),
            _ => panic!("saved file not readable"),
        }
        std::fs::write(&file, b"garbage").unwrap();
        assert!(matches!(load(&file, 1 << 20), Loaded::Corrupt));
        save(&file, &[]).unwrap();
        assert!(!file.exists(), "an empty list removes the file");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
