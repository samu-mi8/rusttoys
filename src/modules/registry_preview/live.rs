//! Read-only access to the real registry for the comparison: `RegOpenKeyExW` with
//! `KEY_READ | KEY_WOW64_64KEY` (the 64-bit view, the one `reg.exe import` writes to),
//! `RegQueryInfoKeyW` and `RegQueryValueExW`. Nothing here writes.

use windows::core::PCWSTR;
use windows::Win32::Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS};
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryInfoKeyW, RegQueryValueExW, HKEY, HKEY_CLASSES_ROOT,
    HKEY_CURRENT_CONFIG, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, HKEY_USERS, KEY_READ, KEY_WOW64_64KEY,
    REG_VALUE_TYPE,
};

use super::diff::{Live, LiveKey};
use super::parse::{KeyPath, RegData, Root};
use crate::util::wide;

pub fn hkey(root: Root) -> HKEY {
    match root {
        Root::ClassesRoot => HKEY_CLASSES_ROOT,
        Root::CurrentUser => HKEY_CURRENT_USER,
        Root::LocalMachine => HKEY_LOCAL_MACHINE,
        Root::Users => HKEY_USERS,
        Root::CurrentConfig => HKEY_CURRENT_CONFIG,
    }
}

/// An open key, closed on drop.
struct Key(HKEY);

impl Key {
    fn open(path: &KeyPath) -> Option<Key> {
        let sub = wide(&path.path);
        let mut h = HKEY::default();
        let r = unsafe {
            RegOpenKeyExW(
                hkey(path.root),
                PCWSTR(sub.as_ptr()),
                Some(0),
                KEY_READ | KEY_WOW64_64KEY,
                &mut h,
            )
        };
        (r == ERROR_SUCCESS).then_some(Key(h))
    }

    fn counts(&self) -> (u32, u32) {
        let (mut subkeys, mut values) = (0u32, 0u32);
        unsafe {
            let _ = RegQueryInfoKeyW(
                self.0,
                None,
                None,
                None,
                Some(&mut subkeys),
                None,
                None,
                Some(&mut values),
                None,
                None,
                None,
                None,
            );
        }
        (subkeys, values)
    }

    fn value(&self, name: &str) -> Option<RegData> {
        let name = wide(name);
        let mut kind = REG_VALUE_TYPE(0);
        let mut size = 0u32;
        unsafe {
            if RegQueryValueExW(
                self.0,
                PCWSTR(name.as_ptr()),
                None,
                Some(&mut kind),
                None,
                Some(&mut size),
            ) != ERROR_SUCCESS
            {
                return None;
            }
            // The value can grow between the two calls: retry a few times.
            for _ in 0..4 {
                let mut buf = vec![0u8; size as usize];
                let mut got = size;
                let r = RegQueryValueExW(
                    self.0,
                    PCWSTR(name.as_ptr()),
                    None,
                    Some(&mut kind),
                    (!buf.is_empty()).then_some(buf.as_mut_ptr()),
                    Some(&mut got),
                );
                if r == ERROR_SUCCESS {
                    buf.truncate(got as usize);
                    return Some(RegData {
                        kind: kind.0,
                        bytes: buf,
                    });
                }
                if r != ERROR_MORE_DATA {
                    return None;
                }
                size = got.max(size.saturating_mul(2)).max(16);
            }
        }
        None
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

/// The registry of this machine, read-only.
pub struct System;

impl Live for System {
    fn key(&self, path: &KeyPath, names: &[&str]) -> Option<LiveKey> {
        let key = Key::open(path)?;
        let (subkeys, values) = key.counts();
        Some(LiveKey {
            subkeys,
            values,
            data: names.iter().map(|n| key.value(n)).collect(),
        })
    }
}

/// Whether a key exists (read-only).
pub fn exists(path: &KeyPath) -> bool {
    Key::open(path).is_some()
}

/// `path` if it exists, otherwise its closest existing parent (for "Open in Regedit").
pub fn nearest_existing(path: &KeyPath) -> KeyPath {
    let mut p = path.clone();
    loop {
        if exists(&p) {
            return p;
        }
        match p.parent() {
            Some(parent) => p = parent,
            None => return p,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::parse::{sz_text, REG_SZ};
    use super::*;

    // These only read keys every Windows installation has.

    #[test]
    fn reads_existing_keys_and_values() {
        let path = KeyPath::parse("HKLM\\SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion").unwrap();
        let k = System
            .key(
                &path,
                &["ProductName", "SystemRoot", "Definitely Not A Value 7f3a"],
            )
            .expect("CurrentVersion exists");
        assert!(k.values > 0 && k.subkeys > 0);
        let name = k.data[0].as_ref().expect("ProductName");
        assert_eq!(name.kind, REG_SZ);
        assert!(sz_text(&name.bytes).contains("Windows"));
        assert!(k.data[1].is_some());
        assert!(k.data[2].is_none());
    }

    #[test]
    fn missing_keys_are_none() {
        let path = KeyPath::parse("HKCU\\Software\\RustToys Registry Preview Test 9c41\\Nope").unwrap();
        assert!(System.key(&path, &[""]).is_none());
        assert!(!exists(&path));
        assert_eq!(nearest_existing(&path).display(), "HKEY_CURRENT_USER\\Software");
        // Every root opens.
        for root in ["HKCR", "HKCU", "HKLM", "HKU", "HKCC"] {
            assert!(exists(&KeyPath::parse(root).unwrap()), "{root}");
        }
    }

    #[test]
    fn reads_the_default_value_of_a_class() {
        // `.txt` has a default value ("txtfile") on every installation.
        let k = System
            .key(&KeyPath::parse("HKCR\\.txt").unwrap(), &[""])
            .expect(".txt");
        assert!(k.data[0].is_some());
    }
}
