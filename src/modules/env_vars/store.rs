//! Reading and writing the two `Environment` registry keys, the `WM_SETTINGCHANGE`
//! broadcast, and the elevated `--env-save` helper that applies a System diff.

use std::path::{Path, PathBuf};

use windows::core::{w, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS, LPARAM, WIN32_ERROR, WPARAM,
};
use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegEnumValueW, RegOpenKeyExW, RegQueryInfoKeyW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_EXPAND_SZ, REG_SAM_FLAGS,
    REG_SZ,
};
use windows::Win32::UI::WindowsAndMessaging::{
    SendMessageTimeoutW, HWND_BROADCAST, SMTO_ABORTIFHUNG, WM_SETTINGCHANGE,
};

use super::model::{self, Change, Kind, Scope, Var};

const USER_KEY: PCWSTR = w!("Environment");
const SYSTEM_KEY: PCWSTR = w!("SYSTEM\\CurrentControlSet\\Control\\Session Manager\\Environment");

pub fn key_path(scope: Scope) -> &'static str {
    match scope {
        Scope::User => "HKEY_CURRENT_USER\\Environment",
        Scope::System => {
            "HKEY_LOCAL_MACHINE\\SYSTEM\\CurrentControlSet\\Control\\Session Manager\\Environment"
        }
    }
}

/// The variables of one scope as stored.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    /// `REG_SZ` and `REG_EXPAND_SZ` values, in registry order.
    pub vars: Vec<Var>,
    /// Names of values of other types: not shown, never written, and not usable as names.
    pub others: Vec<String>,
}

/// An open registry key, closed on drop.
struct Key(HKEY);

impl Key {
    fn open(scope: Scope, access: REG_SAM_FLAGS) -> Result<Self, WIN32_ERROR> {
        let (root, sub) = match scope {
            Scope::User => (HKEY_CURRENT_USER, USER_KEY),
            Scope::System => (HKEY_LOCAL_MACHINE, SYSTEM_KEY),
        };
        let mut key = HKEY::default();
        let err = unsafe { RegOpenKeyExW(root, sub, Some(0), access, &mut key) };
        if err == ERROR_SUCCESS {
            Ok(Key(key))
        } else {
            Err(err)
        }
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

fn describe(err: WIN32_ERROR) -> String {
    windows::core::Error::from_hresult(err.to_hresult())
        .message()
        .trim()
        .to_string()
}

/// UTF-16 registry data (bytes) to a string, without the terminating NULs.
fn from_reg_bytes(data: &[u8]) -> String {
    let mut units: Vec<u16> = data
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    while units.last() == Some(&0) {
        units.pop();
    }
    String::from_utf16_lossy(&units)
}

/// Reads every value of the scope's key. A missing key reads as empty.
pub fn read(scope: Scope) -> Result<Snapshot, String> {
    let key = match Key::open(scope, KEY_QUERY_VALUE) {
        Ok(k) => k,
        Err(e) if e == ERROR_FILE_NOT_FOUND => return Ok(Snapshot::default()),
        Err(e) => return Err(describe(e)),
    };
    let mut snap = Snapshot::default();
    let (mut max_name, mut max_data) = (0u32, 0u32);
    unsafe {
        let err = RegQueryInfoKeyW(
            key.0,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Some(&mut max_name),
            Some(&mut max_data),
            None,
            None,
        );
        if err != ERROR_SUCCESS {
            return Err(describe(err));
        }
    }
    let mut name = vec![0u16; max_name as usize + 1];
    let mut data = vec![0u8; max_data as usize + 2];
    let mut index = 0;
    loop {
        let mut name_len = name.len() as u32;
        let mut data_len = data.len() as u32;
        let mut kind = 0u32;
        let err = unsafe {
            RegEnumValueW(
                key.0,
                index,
                Some(PWSTR(name.as_mut_ptr())),
                &mut name_len,
                None,
                Some(&mut kind),
                Some(data.as_mut_ptr()),
                Some(&mut data_len),
            )
        };
        if err == ERROR_NO_MORE_ITEMS {
            break;
        }
        if err == ERROR_MORE_DATA {
            // A value grew since RegQueryInfoKeyW: make room and read it again.
            name.resize(name.len().max(name_len as usize + 1).max(name.len() * 2), 0);
            data.resize(data.len().max(data_len as usize + 2).max(data.len() * 2), 0);
            continue;
        }
        if err != ERROR_SUCCESS {
            return Err(describe(err));
        }
        let value_name = String::from_utf16_lossy(&name[..name_len as usize]);
        let kind = match kind {
            k if k == REG_SZ.0 => Some(Kind::Sz),
            k if k == REG_EXPAND_SZ.0 => Some(Kind::Expand),
            _ => None,
        };
        match kind {
            // The unnamed (default) value is no variable.
            Some(kind) if !value_name.is_empty() => snap.vars.push(Var {
                name: value_name,
                kind,
                value: from_reg_bytes(&data[..data_len as usize]),
            }),
            _ => snap.others.push(value_name),
        }
        index += 1;
    }
    Ok(snap)
}

/// Writes into one scope's key.
pub struct Registry(Key);

impl Registry {
    pub fn open(scope: Scope) -> Result<Self, String> {
        Key::open(scope, KEY_SET_VALUE).map(Registry).map_err(describe)
    }
}

impl model::Store for Registry {
    fn set(&mut self, var: &Var) -> Result<(), String> {
        let units: Vec<u16> = var.value.encode_utf16().chain(std::iter::once(0)).collect();
        let bytes: Vec<u8> = units.iter().flat_map(|u| u.to_le_bytes()).collect();
        let kind = match var.kind {
            Kind::Sz => REG_SZ,
            Kind::Expand => REG_EXPAND_SZ,
        };
        let err =
            unsafe { RegSetValueExW(self.0 .0, &HSTRING::from(&var.name), Some(0), kind, Some(&bytes)) };
        if err == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(format!("{}: {}", var.name, describe(err)))
        }
    }

    fn delete(&mut self, name: &str) -> Result<(), String> {
        let err = unsafe { RegDeleteValueW(self.0 .0, &HSTRING::from(name)) };
        if err == ERROR_SUCCESS || err == ERROR_FILE_NOT_FOUND {
            Ok(())
        } else {
            Err(format!("{name}: {}", describe(err)))
        }
    }
}

/// Opens the scope's key and applies `changes`.
pub fn write(scope: Scope, changes: &[Change]) -> Result<(), String> {
    if changes.is_empty() {
        return Ok(());
    }
    let mut reg = Registry::open(scope)?;
    model::apply(changes, &mut reg)
}

/// Tells running programs (Explorer first) that the environment changed, so programs
/// started afterwards get the new values. Blocks up to 5 s per hung window: call it from a
/// worker thread.
pub fn broadcast() {
    unsafe {
        let _ = SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            WPARAM(0),
            LPARAM(w!("Environment").as_ptr() as isize),
            SMTO_ABORTIFHUNG,
            5000,
            None,
        );
    }
}

/// Broadcasts on a short-lived worker thread.
pub fn broadcast_async() {
    std::thread::spawn(broadcast);
}

/// `%NAME%` references expanded with RustToys' own environment (as of its start).
pub fn expand(value: &str) -> String {
    if !value.contains('%') {
        return value.to_string();
    }
    let src = HSTRING::from(value);
    unsafe {
        let needed = ExpandEnvironmentStringsW(&src, None);
        if needed == 0 {
            return value.to_string();
        }
        let mut buf = vec![0u16; needed as usize];
        let n = ExpandEnvironmentStringsW(&src, Some(&mut buf));
        if n == 0 || n as usize > buf.len() {
            return value.to_string();
        }
        String::from_utf16_lossy(&buf[..n as usize - 1])
    }
}

// ---------------------------------------------------------------------------
// The elevated helper

pub const TEMP_PREFIX: &str = "rusttoys-env-";
const MAX_SIZE: u64 = 16 << 20;

// Exit codes of `--env-save`.
pub const EXIT_OK: u32 = 0;
pub const EXIT_BAD_FILE: u32 = 2;
pub const EXIT_WRITE: u32 = 4;

/// Writes the serialized System diff to a new temp file for the helper.
pub fn write_temp(changes: &[Change]) -> std::io::Result<PathBuf> {
    use std::io::Write;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let path = std::env::temp_dir().join(format!("{TEMP_PREFIX}{}-{stamp}.tmp", std::process::id()));
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)?;
    f.write_all(model::serialize(changes).as_bytes())?;
    Ok(path)
}

/// The diff in a temp file written by the editor: named as the editor names them, a plain
/// file (not a link), not huge, UTF-8 in the diff format.
pub fn read_temp(path: &Path) -> Option<Vec<Change>> {
    let name = path.file_name()?.to_str()?;
    if !path.is_absolute() || !name.starts_with(TEMP_PREFIX) || !name.ends_with(".tmp") {
        return None;
    }
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_SIZE {
        return None;
    }
    let text = String::from_utf8(std::fs::read(path).ok()?).ok()?;
    model::deserialize(&text)
}

/// `rusttoys.exe --env-save <file>`: started elevated by the editor, before any of the
/// app's start-up. Applies only the System diff in the file, broadcasts the change, and
/// exits with a code the editor reports.
pub fn save_from_temp(arg: &str) -> i32 {
    let Some(changes) = read_temp(Path::new(arg)) else {
        return EXIT_BAD_FILE as i32;
    };
    match write(Scope::System, &changes) {
        Ok(()) => {
            if !changes.is_empty() {
                broadcast();
            }
            EXIT_OK as i32
        }
        Err(_) => EXIT_WRITE as i32,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_strings_lose_their_terminators() {
        let bytes: Vec<u8> = "a€"
            .encode_utf16()
            .chain([0, 0])
            .flat_map(|u| u.to_le_bytes())
            .collect();
        assert_eq!(from_reg_bytes(&bytes), "a€");
        assert_eq!(from_reg_bytes(&[]), "");
        // An odd trailing byte is ignored.
        assert_eq!(from_reg_bytes(&[b'x', 0, 7]), "x");
    }

    #[test]
    fn helper_accepts_only_editor_temp_files() {
        let changes = vec![
            Change::Set(Var::new("X", Kind::Sz, "1")),
            Change::Delete("Y".into()),
        ];
        let path = write_temp(&changes).unwrap();
        assert_eq!(read_temp(&path), Some(changes));
        let _ = std::fs::remove_file(&path);
        assert_eq!(read_temp(&path), None, "missing");

        let dir = std::env::temp_dir().join(format!("rusttoys-env-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let good = model::serialize(&[]);
        for name in ["env.tmp", "rusttoys-env-x.txt", "rusttoys-hosts-1.tmp"] {
            let p = dir.join(name);
            std::fs::write(&p, &good).unwrap();
            assert_eq!(read_temp(&p), None, "{name}");
        }
        let garbage = dir.join(format!("{TEMP_PREFIX}bad.tmp"));
        std::fs::write(&garbage, b"127.0.0.1 localhost\r\n").unwrap();
        assert_eq!(read_temp(&garbage), None);
        let latin1 = dir.join(format!("{TEMP_PREFIX}latin1.tmp"));
        std::fs::write(&latin1, b"RUSTTOYS-ENV-DIFF 1\nset\tsz\tA\t\xE9\n").unwrap();
        assert_eq!(read_temp(&latin1), None, "not UTF-8");
        assert_eq!(read_temp(Path::new("rusttoys-env-1.tmp")), None, "relative");
        let folder = dir.join(format!("{TEMP_PREFIX}dir.tmp"));
        std::fs::create_dir_all(&folder).unwrap();
        assert_eq!(read_temp(&folder), None);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn expansion_uses_the_process_environment() {
        let root = std::env::var("SystemRoot").unwrap_or_default();
        assert_eq!(expand("%SystemRoot%\\x"), format!("{root}\\x"));
        assert_eq!(expand("plain"), "plain");
        assert_eq!(
            expand("%RUSTTOYS_SURELY_UNDEFINED%"),
            "%RUSTTOYS_SURELY_UNDEFINED%"
        );
    }
}
