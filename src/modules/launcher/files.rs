//! File search through the Windows Search index: `/ report` in the launcher.
//!
//! The query text goes through `ISearchQueryHelper::GenerateSQLFromUserQuery`, which turns
//! what the user typed into Windows Search SQL (words matched as prefixes of the file
//! name); nothing typed is ever pasted into the SQL by hand. The SQL then runs on the Search
//! OLE DB provider (`Search.CollatorDSO`) through plain OLE DB: `IDataInitialize` →
//! `IDBInitialize` → `IDBCreateSession` → `ICommandText` → `IRowset`.
//!
//! Everything COM runs on one worker thread, started on the first file search and kept
//! (with its open OLE DB session) until the launcher goes away. It always runs the newest
//! query waiting for it and drops the ones typed in between.

use std::sync::mpsc::{Receiver, Sender};

use ::windows::core::{w, IUnknown, Interface, GUID, PCWSTR, PWSTR};
use ::windows::Win32::Foundation::{E_FAIL, FILETIME, HWND, LPARAM, SYSTEMTIME, WPARAM};
use ::windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
    CLSCTX_LOCAL_SERVER, COINIT_MULTITHREADED,
};
use ::windows::Win32::System::Search::{
    CSearchManager, IAccessor, ICommandText, IDBCreateCommand, IDBCreateSession, IDBInitialize,
    IDataInitialize, IRowset, ISearchManager, ISearchQueryHelper, DBACCESSOR_ROWDATA, DBBINDING,
    DBMEMOWNER_CLIENTOWNED, DBPARAMIO_NOTPARAM, DBPART_LENGTH, DBPART_STATUS, DBPART_VALUE, DBSTATUS_S_OK,
    DBSTATUS_S_TRUNCATED, DBTYPE_FILETIME, DBTYPE_UI8, DBTYPE_WSTR, DB_NULL_HCHAPTER, DB_S_ENDOFROWSET,
    HACCESSOR, MSDAINITIALIZE, SEARCH_ADVANCED_QUERY_SYNTAX, SEARCH_TERM_PREFIX_ALL,
};
use ::windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
use ::windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use super::matcher::normalize;
use crate::util::wide;

/// What starts a file search in the launcher: `/ report`.
pub const PREFIX: char = '/';
/// Rows asked of the index.
pub const MAX_HITS: usize = 20;
/// The folder shown under a file name is shortened to about this many characters.
pub const FOLDER_CHARS: usize = 64;

/// `DBGUID_DEFAULT` (oledb.h): the provider's own SQL dialect.
const DBGUID_DEFAULT: GUID = GUID::from_u128(0xc8b521fb_5cf3_11ce_ade5_00aa0044773d);
/// UTF-16 units kept of a path; longer paths are skipped rather than shown cut.
const PATH_CAP: usize = 1024;
const NAME_CAP: usize = 260;

#[derive(Clone, Debug, PartialEq)]
pub struct FileHit {
    pub path: String,
    pub name: String,
    /// Last change, as a FILETIME (UTC); 0 when unknown.
    pub modified: u64,
    /// Folders have no size.
    pub size: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Hits(Vec<FileHit>),
    /// The Windows Search service is stopped, disabled or missing.
    Unavailable,
}

/// The search text after the prefix, `None` when the query is not a file search.
pub fn parse(query: &str) -> Option<&str> {
    query.trim().strip_prefix(PREFIX).map(str::trim)
}

/// Name without its extension (`report.final.pdf` → `report.final`).
fn stem(name: &str) -> &str {
    match name.rfind('.') {
        Some(i) if i > 0 => &name[..i],
        _ => name,
    }
}

/// How well a file name matches the typed text: 0 exact, 1 prefix, 2 word prefix, 3 other.
fn tier(q: &str, name: &str) -> u8 {
    let name = normalize(name);
    let stem = stem(&name);
    if q.is_empty() {
        3
    } else if name == q || stem == q {
        0
    } else if name.starts_with(q) {
        1
    } else if name
        .split(|c: char| !c.is_alphanumeric())
        .any(|w| w.starts_with(q))
    {
        2
    } else {
        3
    }
}

/// The index's rows, best first: duplicates (same path, any case) dropped, then names that
/// match the typed text exactly, by prefix or by word prefix ahead of the rest, keeping the
/// index's own rank within each tier.
pub fn rank(query: &str, hits: Vec<FileHit>) -> Vec<FileHit> {
    let q = normalize(query.trim());
    let mut seen = std::collections::HashSet::new();
    let mut out: Vec<FileHit> = hits
        .into_iter()
        .filter(|h| !h.path.is_empty() && seen.insert(h.path.to_lowercase()))
        .collect();
    out.sort_by_cached_key(|h| tier(&q, &h.name));
    out.truncate(MAX_HITS);
    out
}

/// The file system path of a `System.ItemUrl` (`file:C:/Users/me/a b.txt`, not
/// percent-encoded; `file://server/share/x` for network shares). `System.ItemPathDisplay`
/// cannot be used to open files: it has localized folder names (`C:\Utenti` for `C:\Users`).
pub fn url_to_path(url: &str) -> Option<String> {
    let rest = url.strip_prefix("file:")?;
    let path = match rest.strip_prefix("//") {
        Some(unc) => format!("\\\\{unc}"),
        None => rest.to_string(),
    };
    let path = path.replace('/', "\\");
    (path.len() > 2).then_some(path)
}

/// The folder holding `path`, without the trailing separator (`C:\` stays as it is).
pub fn parent(path: &str) -> &str {
    match path.rfind('\\') {
        Some(i) if i == 2 && path.as_bytes().get(1) == Some(&b':') => &path[..3],
        Some(i) => &path[..i],
        None => "",
    }
}

/// `path` cut in the middle to about `max` characters, keeping its root (drive or
/// `\\server\share`) and as many of its last folders as fit:
/// `C:\Users\me\…\Projects\rusttoys`.
pub fn shorten(path: &str, max: usize) -> String {
    if path.chars().count() <= max {
        return path.to_string();
    }
    let parts: Vec<&str> = path.split('\\').collect();
    // A UNC path starts with two empty parts: keep `\\server\share`.
    let root_len = if path.starts_with("\\\\") {
        4.min(parts.len())
    } else {
        1
    };
    let root = parts[..root_len].join("\\");
    let mut tail: Vec<&str> = Vec::new();
    let mut len = root.chars().count() + 2; // `\…`
    for part in parts[root_len..].iter().rev() {
        let add = part.chars().count() + 1;
        if !tail.is_empty() && len + add > max {
            break;
        }
        len += add;
        tail.push(part);
    }
    tail.reverse();
    let short = format!("{root}\\\u{2026}\\{}", tail.join("\\"));
    if short.chars().count() < path.chars().count() {
        short
    } else {
        path.to_string()
    }
}

/// Explorer-style size: `512 B`, `1.5 KB`, `12 MB`, `3.2 GB`.
pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["KB", "MB", "GB", "TB", "PB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut v = bytes as f64 / 1024.0;
    let mut unit = 0;
    while v >= 1024.0 && unit < UNITS.len() - 1 {
        v /= 1024.0;
        unit += 1;
    }
    if v < 10.0 {
        format!("{:.1} {}", v, UNITS[unit])
    } else {
        format!("{:.0} {}", v, UNITS[unit])
    }
}

/// `2026-12-25 13:45` in local time, empty when unknown.
pub fn format_modified(filetime: u64) -> String {
    if filetime == 0 {
        return String::new();
    }
    let ft = FILETIME {
        dwLowDateTime: filetime as u32,
        dwHighDateTime: (filetime >> 32) as u32,
    };
    let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    unsafe {
        if FileTimeToSystemTime(&ft, &mut utc).is_err()
            || SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).is_err()
        {
            return String::new();
        }
    }
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        local.wYear, local.wMonth, local.wDay, local.wHour, local.wMinute
    )
}

/// One answer from the worker, boxed into a posted message's `LPARAM`.
pub struct Reply {
    pub generation: u64,
    pub query: String,
    pub outcome: Outcome,
}

/// Starts the worker; queries sent on the returned channel are answered with `msg`
/// posted to `hwnd`. The worker ends when the sender is dropped.
pub fn start_worker(hwnd: HWND, msg: u32) -> Sender<(u64, String)> {
    let (tx, rx) = std::sync::mpsc::channel();
    // HWND is not Send; pass it as an integer.
    let hwnd = hwnd.0 as isize;
    std::thread::spawn(move || worker(rx, hwnd, msg));
    tx
}

fn worker(rx: Receiver<(u64, String)>, hwnd: isize, msg: u32) {
    let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
    let mut conn: Option<Connection> = None;
    while let Ok(mut job) = rx.recv() {
        // Only the newest query matters; the ones typed in between are stale.
        while let Ok(newer) = rx.try_recv() {
            job = newer;
        }
        let outcome = search(&mut conn, &job.1);
        let reply = Box::into_raw(Box::new(Reply {
            generation: job.0,
            query: job.1,
            outcome,
        }));
        unsafe {
            if PostMessageW(Some(HWND(hwnd as *mut _)), msg, WPARAM(0), LPARAM(reply as isize)).is_err() {
                // The window is gone: nobody will free the reply.
                drop(Box::from_raw(reply));
            }
        }
    }
    drop(conn);
    if com {
        unsafe { CoUninitialize() };
    }
}

/// Runs one query, (re)connecting when needed. A query that fails on an open session is
/// retried once on a new one: the service may have restarted since.
fn search(conn: &mut Option<Connection>, text: &str) -> Outcome {
    for attempt in 0..2 {
        if conn.is_none() {
            match unsafe { Connection::open() } {
                Ok(c) => *conn = Some(c),
                Err(_) => return Outcome::Unavailable,
            }
        }
        match unsafe { conn.as_ref().unwrap().query(text) } {
            Ok(hits) => return Outcome::Hits(rank(text, hits)),
            // Even a fresh session fails it (odd syntax): no results, keep the session.
            Err(_) if attempt == 1 => return Outcome::Hits(Vec::new()),
            Err(_) => *conn = None,
        }
    }
    Outcome::Hits(Vec::new())
}

/// Takes ownership of a COM-allocated string.
unsafe fn take(p: PWSTR) -> String {
    let s = p.to_string().unwrap_or_default();
    CoTaskMemFree(Some(p.0 as *const _));
    s
}

struct Connection {
    helper: ISearchQueryHelper,
    session: IDBCreateCommand,
    // Kept so the data source stays initialized for the session's lifetime.
    _source: IDBInitialize,
}

/// One row as GetData fills it, laid out by the bindings in [`Connection::query`].
#[repr(C)]
struct RowBuf {
    path_status: u32,
    path_len: usize,
    path: [u16; PATH_CAP],
    name_status: u32,
    name_len: usize,
    name: [u16; NAME_CAP],
    date_status: u32,
    date: u64,
    size_status: u32,
    size: u64,
}

fn binding(
    ordinal: usize,
    value: usize,
    length: Option<usize>,
    status: usize,
    ty: i32,
    max: usize,
) -> DBBINDING {
    let mut part = DBPART_VALUE.0 | DBPART_STATUS.0;
    if length.is_some() {
        part |= DBPART_LENGTH.0;
    }
    DBBINDING {
        iOrdinal: ordinal,
        obValue: value,
        obLength: length.unwrap_or(0),
        obStatus: status,
        dwPart: part as u32,
        dwMemOwner: DBMEMOWNER_CLIENTOWNED.0 as u32,
        eParamIO: DBPARAMIO_NOTPARAM.0 as u32,
        cbMaxLen: max,
        wType: ty as u16,
        ..Default::default()
    }
}

/// UTF-16 text of a bound string column, `None` if missing or cut short.
fn column(status: u32, len_bytes: usize, buf: &[u16]) -> Option<String> {
    if status != DBSTATUS_S_OK.0 as u32 {
        return None;
    }
    let n = (len_bytes / 2).min(buf.len());
    let s = String::from_utf16_lossy(&buf[..n]);
    (!s.is_empty()).then_some(s)
}

impl Connection {
    unsafe fn open() -> ::windows::core::Result<Self> {
        // An out-of-process server: this is what fails when the service is off.
        let manager: ISearchManager = CoCreateInstance(&CSearchManager, None, CLSCTX_LOCAL_SERVER)?;
        let helper = manager.GetCatalog(w!("SystemIndex"))?.GetQueryHelper()?;
        helper.SetQuerySelectColumns(w!(
            "System.ItemUrl,System.ItemNameDisplay,System.DateModified,System.Size"
        ))?;
        // Words match file names (not contents), as prefixes: "rep" finds report.pdf.
        helper.SetQueryContentProperties(w!("System.FileName"))?;
        helper.SetQueryTermExpansion(SEARCH_TERM_PREFIX_ALL)?;
        helper.SetQuerySyntax(SEARCH_ADVANCED_QUERY_SYNTAX)?;
        // Files and folders only (no mail or other index items). A constant, not user text.
        helper.SetQueryWhereRestrictions(w!("AND SCOPE='file:'"))?;
        helper.SetQuerySorting(w!("System.Search.Rank DESC"))?;
        helper.SetQueryMaxResults(MAX_HITS as i32)?;

        let connection = wide(&take(helper.ConnectionString()?));
        let init: IDataInitialize = CoCreateInstance(&MSDAINITIALIZE, None, CLSCTX_INPROC_SERVER)?;
        let mut source: Option<IUnknown> = None;
        init.GetDataSource(
            None,
            CLSCTX_INPROC_SERVER.0,
            PCWSTR(connection.as_ptr()),
            &IDBInitialize::IID,
            &mut source,
        )?;
        let source: IDBInitialize = source.ok_or(::windows::core::Error::from(E_FAIL))?.cast()?;
        source.Initialize()?;
        let session: IDBCreateCommand = source
            .cast::<IDBCreateSession>()?
            .CreateSession(None, &IDBCreateCommand::IID)?
            .cast()?;
        Ok(Self {
            helper,
            session,
            _source: source,
        })
    }

    unsafe fn query(&self, text: &str) -> ::windows::core::Result<Vec<FileHit>> {
        let text = wide(text);
        let sql = wide(&take(
            self.helper.GenerateSQLFromUserQuery(PCWSTR(text.as_ptr()))?,
        ));
        let command: ICommandText = self.session.CreateCommand(None, &ICommandText::IID)?.cast()?;
        command.SetCommandText(&DBGUID_DEFAULT, PCWSTR(sql.as_ptr()))?;
        let mut rows: Option<IUnknown> = None;
        command.Execute(None, &IRowset::IID, None, None, Some(&mut rows))?;
        let Some(rows) = rows else {
            return Ok(Vec::new());
        };
        read(&rows.cast()?)
    }
}

unsafe fn read(rowset: &IRowset) -> ::windows::core::Result<Vec<FileHit>> {
    use std::mem::offset_of;
    let wstr = |n: usize| n * 2;
    let mut bindings = vec![
        binding(
            1,
            offset_of!(RowBuf, path),
            Some(offset_of!(RowBuf, path_len)),
            offset_of!(RowBuf, path_status),
            DBTYPE_WSTR.0,
            wstr(PATH_CAP),
        ),
        binding(
            2,
            offset_of!(RowBuf, name),
            Some(offset_of!(RowBuf, name_len)),
            offset_of!(RowBuf, name_status),
            DBTYPE_WSTR.0,
            wstr(NAME_CAP),
        ),
        binding(
            3,
            offset_of!(RowBuf, date),
            None,
            offset_of!(RowBuf, date_status),
            DBTYPE_FILETIME.0,
            8,
        ),
        binding(
            4,
            offset_of!(RowBuf, size),
            None,
            offset_of!(RowBuf, size_status),
            DBTYPE_UI8.0,
            8,
        ),
    ];
    let accessor: IAccessor = rowset.cast()?;
    let mut handle = HACCESSOR(0);
    let flags = DBACCESSOR_ROWDATA.0 as u32;
    let size = size_of::<RowBuf>();
    if accessor
        .CreateAccessor(flags, bindings.len(), bindings.as_ptr(), size, &mut handle, None)
        .is_err()
    {
        // A provider that cannot hand out the date or size as asked still gives names.
        bindings.truncate(2);
        accessor.CreateAccessor(flags, bindings.len(), bindings.as_ptr(), size, &mut handle, None)?;
    }

    let mut hits = Vec::new();
    let mut result = Ok(());
    while hits.len() < MAX_HITS {
        let mut handles = [0usize; MAX_HITS];
        let mut array = handles.as_mut_ptr();
        let mut got = 0usize;
        // Called through the vtable: the generated wrapper takes the row count from the
        // length of a slice of *pointers*, which does not fit how the array is passed.
        let hr = (Interface::vtable(rowset).GetNextRows)(
            rowset.as_raw(),
            DB_NULL_HCHAPTER as usize,
            0,
            MAX_HITS as isize,
            &mut got,
            &mut array,
        );
        if hr.is_err() {
            result = Err(hr.into());
            break;
        }
        for &row in &handles[..got.min(MAX_HITS)] {
            let mut buf: RowBuf = std::mem::zeroed();
            if rowset
                .GetData(row, handle, &mut buf as *mut RowBuf as *mut _)
                .is_err()
            {
                continue;
            }
            let url = column(buf.path_status, buf.path_len, &buf.path);
            let Some(path) = url.as_deref().and_then(url_to_path) else {
                continue;
            };
            let name = match column(buf.name_status, buf.name_len, &buf.name) {
                Some(n) => n,
                None if buf.name_status == DBSTATUS_S_TRUNCATED.0 as u32 => {
                    String::from_utf16_lossy(&buf.name)
                }
                None => path.rsplit('\\').next().unwrap_or(&path).to_string(),
            };
            let ok = |status: u32| bindings.len() > 2 && status == DBSTATUS_S_OK.0 as u32;
            hits.push(FileHit {
                path,
                name,
                modified: if ok(buf.date_status) { buf.date } else { 0 },
                size: ok(buf.size_status).then_some(buf.size),
            });
        }
        if got > 0 {
            let _ = rowset.ReleaseRows(
                got,
                handles.as_ptr(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
        }
        if hr == DB_S_ENDOFROWSET || got < MAX_HITS {
            break;
        }
    }
    let _ = accessor.ReleaseAccessor(handle, None);
    result.map(|_| hits)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(path: &str) -> FileHit {
        FileHit {
            path: path.into(),
            name: path.rsplit('\\').next().unwrap().into(),
            modified: 0,
            size: None,
        }
    }

    #[test]
    fn prefix() {
        assert_eq!(parse("/ report"), Some("report"));
        assert_eq!(parse("  /report q3  "), Some("report q3"));
        assert_eq!(parse("/"), Some(""));
        assert_eq!(parse("report"), None);
        assert_eq!(parse("> dir /s"), None);
        assert_eq!(parse("2/3"), None, "a division stays a calculation");
    }

    #[test]
    fn exact_and_prefix_names_come_first() {
        let hits = vec![
            hit(r"C:\a\annual report.docx"),
            hit(r"C:\a\misreported.txt"),
            hit(r"C:\a\report.pdf"),
            hit(r"C:\a\Reports 2026.xlsx"),
        ];
        let names: Vec<String> = rank("report", hits).into_iter().map(|h| h.name).collect();
        assert_eq!(
            names,
            [
                "report.pdf",
                "Reports 2026.xlsx",
                "annual report.docx",
                "misreported.txt"
            ]
        );
    }

    #[test]
    fn ranking_keeps_index_order_and_drops_duplicates() {
        let hits = vec![
            hit(r"C:\x\b.txt"),
            hit(r"C:\x\a.txt"),
            hit(r"c:\X\B.TXT"),
            hit(""),
        ];
        let paths: Vec<String> = rank("zzz", hits).into_iter().map(|h| h.path).collect();
        assert_eq!(paths, [r"C:\x\b.txt", r"C:\x\a.txt"]);
        let many = (0..30).map(|i| hit(&format!(r"C:\f{i}.txt"))).collect();
        assert_eq!(rank("f", many).len(), MAX_HITS);
    }

    #[test]
    fn accents_and_case_are_ignored() {
        let hits = vec![hit(r"C:\a\notes.txt"), hit(r"C:\a\Città.jpg")];
        assert_eq!(rank("citta", hits)[0].name, "Città.jpg");
    }

    #[test]
    fn item_urls_become_paths() {
        assert_eq!(
            url_to_path("file:C:/Users/me/OneDrive/#Backup/100% città {x}.txt").as_deref(),
            Some(r"C:\Users\me\OneDrive\#Backup\100% città {x}.txt")
        );
        assert_eq!(url_to_path("file:C:/").as_deref(), Some(r"C:\"));
        assert_eq!(
            url_to_path("file://nas/share/a.txt").as_deref(),
            Some(r"\\nas\share\a.txt")
        );
        assert_eq!(url_to_path("mapi://{S-1-5}/Inbox"), None);
        assert_eq!(url_to_path("file:"), None);
    }

    #[test]
    fn parent_folder() {
        assert_eq!(parent(r"C:\Users\me\report.pdf"), r"C:\Users\me");
        assert_eq!(parent(r"C:\report.pdf"), r"C:\");
        assert_eq!(parent(r"\\nas\share\x.txt"), r"\\nas\share");
        assert_eq!(parent("x.txt"), "");
    }

    #[test]
    fn long_paths_are_cut_in_the_middle() {
        let p = r"C:\Users\me\OneDrive\Documents\Work\Clients\Acme\2026\Reports";
        assert_eq!(shorten(p, 100), p, "short enough");
        let s = shorten(p, 30);
        assert_eq!(s, "C:\\\u{2026}\\Clients\\Acme\\2026\\Reports");
        assert!(s.chars().count() <= 30);
        assert_eq!(
            shorten(r"\\nas\share\very\deep\folder\tree\here", 28),
            "\\\\nas\\share\\\u{2026}\\tree\\here"
        );
        // A single long last folder is kept whole rather than dropped.
        let long = format!(r"C:\a\{}", "x".repeat(40));
        assert_eq!(shorten(&long, 20), long, "nothing to cut but the folder itself");
        let deeper = format!(r"C:\a\b\{}", "x".repeat(40));
        assert_eq!(shorten(&deeper, 20), format!("C:\\\u{2026}\\{}", "x".repeat(40)));
    }

    /// `cargo test live_index -- --ignored --nocapture` runs a real query.
    #[test]
    #[ignore = "queries the live Windows Search index"]
    fn live_index() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let mut conn = None;
        for q in [
            "cargo",
            "carg tom",
            "it's \"odd' ][",
            "100%",
            "città",
            "ClaudeCode",
        ] {
            let started = std::time::Instant::now();
            let outcome = search(&mut conn, q);
            let elapsed = started.elapsed();
            if let Outcome::Hits(hits) = &outcome {
                for h in hits {
                    println!("{q:?} -> {} | {}", h.path, h.name);
                    assert!(std::path::Path::new(&h.path).exists(), "{} opens", h.path);
                }
            }
            println!("{q:?} in {elapsed:?}");
            assert_ne!(outcome, Outcome::Unavailable);
        }
    }

    #[test]
    fn sizes() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(1023), "1023 B");
        assert_eq!(format_size(1536), "1.5 KB");
        assert_eq!(format_size(12 * 1024 * 1024), "12 MB");
        assert_eq!(format_size(3_435_973_837), "3.2 GB");
    }
}
