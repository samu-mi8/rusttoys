//! Optional crash log: `%APPDATA%\RustToys\crash.log`.
//!
//! Two kinds of crash end the process, and each gets an entry:
//!
//! - a Rust **panic**: the release build aborts on panic, but the panic hook runs first;
//! - a Windows **exception** nobody handles (an access violation inside FFI, a stack
//!   overflow): caught by `SetUnhandledExceptionFilter`.
//!
//! Each entry has the time, version, Windows build, thread, what happened and where, and
//! the call stack as `module+offset` frames from `RtlCaptureStackBackTrace`. The release
//! build is stripped, so frames are not symbolised here; to read them, build the same
//! commit with `CARGO_PROFILE_RELEASE_STRIP=none` and run
//! `addr2line -f -C -e rusttoys.exe 0x<0x140000000 + offset>` (the code layout does not
//! depend on stripping).
//!
//! The exception filter runs on a thread in an unknown state, so it allocates nothing: the
//! paths and the Windows version are formatted at start-up, the entry is formatted into a
//! stack buffer and written with `CreateFileW`/`WriteFile`. The log is rotated to
//! `crash.old.log` before it would pass 256 KB. Nothing is written unless a crash happens;
//! `general.crash_log = false` turns it off. On the next start, a new entry since the last
//! one seen (`general.crash_seen`) shows a notification.

use std::fmt::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::OnceLock;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HMODULE, SYSTEMTIME};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, GetFileSizeEx, MoveFileExW, WriteFile, FILE_APPEND_DATA, FILE_ATTRIBUTE_NORMAL,
    FILE_SHARE_READ, MOVEFILE_REPLACE_EXISTING, OPEN_ALWAYS,
};
use windows::Win32::System::Diagnostics::Debug::{
    RtlCaptureStackBackTrace, SetUnhandledExceptionFilter, EXCEPTION_POINTERS, LPTOP_LEVEL_EXCEPTION_FILTER,
};
use windows::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleExW};
use windows::Win32::System::Registry::{
    RegGetValueW, HKEY_LOCAL_MACHINE, REG_ROUTINE_FLAGS, RRF_RT_REG_DWORD, RRF_RT_REG_SZ,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::GetCurrentThreadId;

use crate::config::Config;

/// The log is moved to `crash.old.log` before it would grow past this.
pub const MAX_LOG_BYTES: u64 = 256 * 1024;
/// Every entry starts with this, then the time, then [`HEADER_END`].
const HEADER_START: &str = "==== RustToys crash ";
const HEADER_END: &str = " ====";
const MAX_FRAMES: usize = 48;
const EXCEPTION_CONTINUE_SEARCH: i32 = 0;
const GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT: u32 = 2;
const GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS: u32 = 4;

static ENABLED: AtomicBool = AtomicBool::new(true);
/// Set while an entry is being written: a crash inside the crash handler is not logged.
static WRITING: AtomicBool = AtomicBool::new(false);
static PREVIOUS_FILTER: AtomicUsize = AtomicUsize::new(0);
static PATHS: OnceLock<Paths> = OnceLock::new();

/// Everything the exception filter needs, prepared at start-up.
struct Paths {
    /// Null-terminated UTF-16 paths.
    log: Vec<u16>,
    old: Vec<u16>,
    os: String,
}

/// `%APPDATA%\RustToys\crash.log`.
pub fn log_path() -> PathBuf {
    crate::config::dir().join("crash.log")
}

fn wide_path(p: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    p.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
}

/// Installs the panic hook and the unhandled-exception filter. Call once, early.
pub fn install() {
    let log = log_path();
    let paths = Paths {
        log: wide_path(&log),
        old: wide_path(&log.with_file_name("crash.old.log")),
        os: os_version(),
    };
    if PATHS.set(paths).is_err() {
        return;
    }
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log_panic(info);
        previous(info);
    }));
    unsafe {
        let prev: LPTOP_LEVEL_EXCEPTION_FILTER = SetUnhandledExceptionFilter(Some(on_exception));
        PREVIOUS_FILTER.store(prev.map_or(0, |f| f as usize), Ordering::Relaxed);
    }
}

/// Whether crashes are being logged (`general.crash_log`).
pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// Reads `general.crash_log` (adding it with its default) and, if a crash was logged
/// since the last start, shows a notification and remembers it as seen.
pub fn configure(cfg: &mut Config) {
    cfg.set_default("general.crash_log", true);
    let on = cfg.bool("general.crash_log", true);
    ENABLED.store(on, Ordering::Relaxed);
    if !on {
        return;
    }
    let Ok(bytes) = std::fs::read(log_path()) else {
        return;
    };
    let text = String::from_utf8_lossy(&bytes);
    if let Some(id) = last_entry_id(&text) {
        if cfg.str("general.crash_seen", "") != id {
            cfg.set("general.crash_seen", id);
            crate::notify(
                "RustToys closed unexpectedly last time",
                "Details in crash.log, in %APPDATA%\\RustToys.",
            );
        }
    }
}

// --- Writing an entry ---

fn log_panic(info: &std::panic::PanicHookInfo) {
    let Some(paths) = PATHS.get() else { return };
    if !ENABLED.load(Ordering::Relaxed) || WRITING.swap(true, Ordering::SeqCst) {
        return;
    }
    let mut frames = [std::ptr::null_mut(); MAX_FRAMES];
    let n = unsafe { RtlCaptureStackBackTrace(1, &mut frames, None) } as usize;
    let payload = info.payload();
    let message = payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("(no message)");
    let thread = std::thread::current();
    let mut out = String::with_capacity(4096);
    let _ = write_header(&mut out, &now(), &paths.os);
    let _ = writeln!(
        out,
        "thread: {} (id {})",
        thread.name().unwrap_or("unnamed"),
        unsafe { GetCurrentThreadId() }
    );
    let _ = out.write_str("panic: ");
    let _ = write_indented(&mut out, message);
    let _ = out.write_char('\n');
    if let Some(l) = info.location() {
        let _ = writeln!(out, "at: {}:{}:{}", l.file(), l.line(), l.column());
    }
    let _ = write_stack(&mut out, &frames[..n.min(MAX_FRAMES)]);
    append(&paths.log, &paths.old, out.as_bytes(), MAX_LOG_BYTES);
    WRITING.store(false, Ordering::SeqCst);
}

unsafe extern "system" fn on_exception(info: *const EXCEPTION_POINTERS) -> i32 {
    if let Some(paths) = PATHS.get() {
        if ENABLED.load(Ordering::Relaxed) && !WRITING.swap(true, Ordering::SeqCst) && !info.is_null() {
            let mut buf = FixedBuf::<6144>::new();
            let rec = (*info).ExceptionRecord;
            let _ = write_header(&mut buf, &now(), &paths.os);
            let _ = writeln!(buf, "thread: id {}", GetCurrentThreadId());
            if let Some(rec) = rec.as_ref() {
                let code = rec.ExceptionCode.0 as u32;
                let _ = write!(buf, "exception: 0x{code:08X} ({})", exception_name(code));
                let params = &rec.ExceptionInformation[..(rec.NumberParameters as usize).min(15)];
                if matches!(code, 0xC000_0005 | 0xC000_0006) && params.len() >= 2 {
                    let op = match params[0] {
                        0 => "read",
                        1 => "write",
                        8 => "execute",
                        _ => "access",
                    };
                    let _ = write!(buf, ", {op} of 0x{:016X}", params[1]);
                }
                let _ = buf.write_str("\nat: ");
                let _ = write_frame_addr(&mut buf, rec.ExceptionAddress as usize);
                let _ = buf.write_char('\n');
            }
            let mut frames = [std::ptr::null_mut(); MAX_FRAMES];
            let n = RtlCaptureStackBackTrace(0, &mut frames, None) as usize;
            let _ = write_stack(&mut buf, &frames[..n.min(MAX_FRAMES)]);
            append(&paths.log, &paths.old, buf.as_bytes(), MAX_LOG_BYTES);
            WRITING.store(false, Ordering::SeqCst);
        }
    }
    let prev = PREVIOUS_FILTER.load(Ordering::Relaxed);
    if prev != 0 {
        let prev: unsafe extern "system" fn(*const EXCEPTION_POINTERS) -> i32 = std::mem::transmute(prev);
        return prev(info);
    }
    EXCEPTION_CONTINUE_SEARCH
}

/// Appends `bytes` to the null-terminated UTF-16 path `log`, first moving the log to
/// `old` if it would grow past `cap` bytes. Allocation-free.
fn append(log: &[u16], old: &[u16], bytes: &[u8], cap: u64) -> bool {
    unsafe {
        let open = || {
            CreateFileW(
                PCWSTR(log.as_ptr()),
                FILE_APPEND_DATA.0,
                FILE_SHARE_READ,
                None,
                OPEN_ALWAYS,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        };
        let Ok(mut h) = open() else { return false };
        let mut size = 0i64;
        if GetFileSizeEx(h, &mut size).is_ok() && size > 0 && size as u64 + bytes.len() as u64 > cap {
            let _ = CloseHandle(h);
            let _ = MoveFileExW(
                PCWSTR(log.as_ptr()),
                PCWSTR(old.as_ptr()),
                MOVEFILE_REPLACE_EXISTING,
            );
            match open() {
                Ok(fresh) => h = fresh,
                Err(_) => return false,
            }
        }
        let ok = WriteFile(h, Some(bytes), None, None).is_ok();
        let _ = CloseHandle(h);
        ok
    }
}

// --- Formatting (allocation-free, unit-tested) ---

/// Local time, to the millisecond.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stamp {
    pub year: u16,
    pub month: u16,
    pub day: u16,
    pub hour: u16,
    pub minute: u16,
    pub second: u16,
    pub millis: u16,
}

impl From<SYSTEMTIME> for Stamp {
    fn from(t: SYSTEMTIME) -> Self {
        Self {
            year: t.wYear,
            month: t.wMonth,
            day: t.wDay,
            hour: t.wHour,
            minute: t.wMinute,
            second: t.wSecond,
            millis: t.wMilliseconds,
        }
    }
}

impl fmt::Display for Stamp {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(
            f,
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
            self.year, self.month, self.day, self.hour, self.minute, self.second, self.millis
        )
    }
}

fn now() -> Stamp {
    unsafe { GetLocalTime() }.into()
}

/// The first lines of an entry: the header [`last_entry_id`] finds, version and Windows.
fn write_header(w: &mut impl Write, at: &Stamp, os: &str) -> fmt::Result {
    writeln!(w, "{HEADER_START}{at}{HEADER_END}")?;
    writeln!(
        w,
        "version: {} (built {})",
        env!("CARGO_PKG_VERSION"),
        crate::about::BUILD_DATE
    )?;
    writeln!(w, "os: {os}")
}

/// Text on several lines, the following ones indented so they stay inside the entry.
fn write_indented(w: &mut impl Write, s: &str) -> fmt::Result {
    for (i, line) in s.lines().enumerate() {
        if i > 0 {
            w.write_str("\n  ")?;
        }
        w.write_str(line)?;
    }
    Ok(())
}

fn write_stack(w: &mut impl Write, frames: &[*mut core::ffi::c_void]) -> fmt::Result {
    w.write_str("stack:\n")?;
    for &f in frames {
        w.write_str("  ")?;
        write_frame_addr(w, f as usize)?;
        w.write_char('\n')?;
    }
    w.write_char('\n')
}

/// `module.dll+0x1234` for an address inside a loaded module, otherwise the address.
fn write_frame_addr(w: &mut impl Write, addr: usize) -> fmt::Result {
    let mut module = HMODULE::default();
    let found = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(addr as *const u16),
            &mut module,
        )
        .is_ok()
    };
    if !found {
        return write_frame(w, addr, None);
    }
    let mut name = [0u16; 260];
    let len = unsafe { GetModuleFileNameW(Some(module), &mut name) } as usize;
    let mut utf8 = [0u8; 780];
    let full = utf16_to_utf8(&name[..len.min(name.len())], &mut utf8);
    let file = full.rsplit('\\').next().unwrap_or(full);
    write_frame(w, addr, Some((file, module.0 as usize)))
}

fn write_frame(w: &mut impl Write, addr: usize, module: Option<(&str, usize)>) -> fmt::Result {
    match module {
        Some((name, base)) if addr >= base => write!(w, "{name}+0x{:X}", addr - base),
        _ => write!(w, "0x{addr:016X}"),
    }
}

/// Decodes UTF-16 into `dst` without allocating; stops when `dst` is full.
fn utf16_to_utf8<'a>(src: &[u16], dst: &'a mut [u8]) -> &'a str {
    let mut n = 0;
    for c in char::decode_utf16(src.iter().copied()) {
        let c = c.unwrap_or(char::REPLACEMENT_CHARACTER);
        if n + c.len_utf8() > dst.len() {
            break;
        }
        n += c.encode_utf8(&mut dst[n..]).len();
    }
    std::str::from_utf8(&dst[..n]).unwrap_or("")
}

/// A human name for the common exception codes.
fn exception_name(code: u32) -> &'static str {
    match code {
        0xC000_0005 => "access violation",
        0xC000_0006 => "in-page error",
        0xC000_001D => "illegal instruction",
        0xC000_0025 => "noncontinuable exception",
        0xC000_008C => "array bounds exceeded",
        0xC000_0094 => "integer divide by zero",
        0xC000_0095 => "integer overflow",
        0xC000_00FD => "stack overflow",
        0xC000_0374 => "heap corruption",
        0xC000_0409 => "stack buffer overrun / fail fast",
        0x8000_0003 => "breakpoint",
        0xE06D_7363 => "C++ exception",
        _ => "unknown",
    }
}

/// The time stamp of the last entry of a log, which identifies it.
pub fn last_entry_id(log: &str) -> Option<&str> {
    log.lines()
        .rev()
        .find_map(|l| l.strip_prefix(HEADER_START)?.strip_suffix(HEADER_END))
}

/// A `fmt::Write` into a fixed buffer that silently drops what does not fit.
struct FixedBuf<const N: usize> {
    buf: [u8; N],
    len: usize,
}

impl<const N: usize> FixedBuf<N> {
    fn new() -> Self {
        Self { buf: [0; N], len: 0 }
    }

    fn as_bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }
}

impl<const N: usize> Write for FixedBuf<N> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let room = N - self.len;
        // Cut on a character boundary so the file stays valid UTF-8.
        let mut take = s.len().min(room);
        while !s.is_char_boundary(take) {
            take -= 1;
        }
        self.buf[self.len..self.len + take].copy_from_slice(&s.as_bytes()[..take]);
        self.len += take;
        Ok(())
    }
}

// --- Windows version ---

fn reg_string(value: PCWSTR) -> Option<String> {
    let mut buf = [0u16; 128];
    let mut size = (buf.len() * 2) as u32;
    unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion"),
            value,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut size),
        )
        .ok()
        .ok()?;
    }
    let n = (size as usize / 2).min(buf.len());
    let s = String::from_utf16_lossy(&buf[..n]);
    Some(s.trim_end_matches('\0').to_string())
}

fn reg_dword(value: PCWSTR, flags: REG_ROUTINE_FLAGS) -> Option<u32> {
    let mut data = 0u32;
    let mut size = 4u32;
    unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion"),
            value,
            flags,
            None,
            Some(&mut data as *mut _ as *mut _),
            Some(&mut size),
        )
        .ok()
        .ok()?;
    }
    Some(data)
}

/// `Windows 10.0.26100.2605 (24H2)`, from the registry (`GetVersionEx` lies to
/// unmanifested programs).
pub fn os_version() -> String {
    let major = reg_dword(w!("CurrentMajorVersionNumber"), RRF_RT_REG_DWORD).unwrap_or(10);
    let minor = reg_dword(w!("CurrentMinorVersionNumber"), RRF_RT_REG_DWORD).unwrap_or(0);
    let build = reg_string(w!("CurrentBuild")).unwrap_or_else(|| "?".into());
    let ubr = reg_dword(w!("UBR"), RRF_RT_REG_DWORD).unwrap_or(0);
    let mut s = format!("Windows {major}.{minor}.{build}.{ubr}");
    if let Some(v) = reg_string(w!("DisplayVersion")).filter(|v| !v.is_empty()) {
        s.push_str(&format!(" ({v})"));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rusttoys-crash-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn stamp(second: u16) -> Stamp {
        Stamp {
            year: 2026,
            month: 12,
            day: 25,
            hour: 9,
            minute: 5,
            second,
            millis: 7,
        }
    }

    #[test]
    fn header_round_trips_through_last_entry_id() {
        let mut log = String::new();
        write_header(&mut log, &stamp(1), "Windows 10.0.26100.1 (24H2)").unwrap();
        log.push_str("panic: boom\n\n");
        assert!(log.starts_with("==== RustToys crash 2026-12-25 09:05:01.007 ====\n"));
        assert!(log.contains(concat!("version: ", env!("CARGO_PKG_VERSION"))));
        assert!(log.contains("os: Windows 10.0.26100.1 (24H2)\n"));
        assert_eq!(last_entry_id(&log), Some("2026-12-25 09:05:01.007"));
        write_header(&mut log, &stamp(2), "x").unwrap();
        assert_eq!(last_entry_id(&log), Some("2026-12-25 09:05:02.007"));
        assert_eq!(last_entry_id("nothing here\n"), None);
        assert_eq!(last_entry_id(""), None);
    }

    #[test]
    fn multi_line_messages_stay_indented() {
        let mut s = String::new();
        write_indented(&mut s, "first\nsecond\n==== RustToys crash fake ====").unwrap();
        assert_eq!(s, "first\n  second\n  ==== RustToys crash fake ====");
        // An indented line is not taken for a header.
        assert_eq!(last_entry_id(&s), None);
    }

    #[test]
    fn frames_are_module_plus_offset() {
        let mut s = String::new();
        write_frame(&mut s, 0x1_4000_1234, Some(("rusttoys.exe", 0x1_4000_0000))).unwrap();
        s.push(' ');
        write_frame(&mut s, 0xABC, None).unwrap();
        assert_eq!(s, "rusttoys.exe+0x1234 0x0000000000000ABC");
        // A real address of this test binary resolves to its module.
        let mut real = String::new();
        write_frame_addr(&mut real, frames_are_module_plus_offset as fn() as usize).unwrap();
        assert!(real.contains(".exe+0x"), "{real}");
    }

    #[test]
    fn fixed_buffer_truncates_on_char_boundaries() {
        let mut b = FixedBuf::<5>::new();
        write!(b, "ab").unwrap();
        write!(b, "èè").unwrap(); // 4 bytes, only one 'è' fits
        assert_eq!(b.as_bytes(), "abè".as_bytes());
        write!(b, "zzz").unwrap();
        assert_eq!(b.as_bytes(), "abèz".as_bytes());
    }

    #[test]
    fn utf16_decoding_without_allocation() {
        let src: Vec<u16> = "C:\\Programmi\\Città\\rusttoys.exe".encode_utf16().collect();
        let mut dst = [0u8; 64];
        assert_eq!(
            utf16_to_utf8(&src, &mut dst),
            "C:\\Programmi\\Città\\rusttoys.exe"
        );
        let mut small = [0u8; 4];
        assert_eq!(utf16_to_utf8(&src, &mut small), "C:\\P");
    }

    #[test]
    fn names_exceptions() {
        assert_eq!(exception_name(0xC000_0005), "access violation");
        assert_eq!(exception_name(0xC000_00FD), "stack overflow");
        assert_eq!(exception_name(0x1234_5678), "unknown");
    }

    #[test]
    fn appends_and_rotates() {
        let d = temp_dir("rotate");
        let (log, old) = (d.join("crash.log"), d.join("crash.old.log"));
        let (wl, wo) = (wide_path(&log), wide_path(&old));
        assert!(append(&wl, &wo, b"first\n", 32));
        assert!(append(&wl, &wo, b"second\n", 32));
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "first\nsecond\n");
        assert!(!old.exists());
        // 13 + 20 > 32: the log moves to crash.old.log and starts over.
        assert!(append(&wl, &wo, b"third entry, long..\n", 32));
        assert_eq!(std::fs::read_to_string(&old).unwrap(), "first\nsecond\n");
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "third entry, long..\n");
        // An entry bigger than the cap still goes into an empty log.
        assert!(append(&wl, &wo, &[b'x'; 40], 32));
        assert_eq!(std::fs::read_to_string(&old).unwrap(), "third entry, long..\n");
        assert_eq!(std::fs::read(&log).unwrap().len(), 40);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn full_entry_in_a_fixed_buffer() {
        let mut b = FixedBuf::<6144>::new();
        write_header(&mut b, &stamp(3), "Windows 10.0.1.2").unwrap();
        let frames = [
            frames_are_module_plus_offset as fn() as *mut core::ffi::c_void,
            0x10 as *mut _,
        ];
        write_stack(&mut b, &frames).unwrap();
        let text = std::str::from_utf8(b.as_bytes()).unwrap();
        assert_eq!(last_entry_id(text), Some("2026-12-25 09:05:03.007"));
        assert!(text.contains("stack:\n  "));
        assert!(text.contains("  0x0000000000000010\n"));
        assert!(text.ends_with("\n\n"));
    }

    #[test]
    fn reads_the_windows_version() {
        assert!(os_version().starts_with("Windows "));
    }
}
