//! New+: "New from template" in Explorer's context menu.
//!
//! Templates are the files and folders of one folder (`new_plus.templates`, by default
//! `%APPDATA%\RustToys\Templates`). While the module is enabled it registers a per-user
//! verb on the background of folders and on folders themselves; the verb runs
//! `rusttoys.exe --run new_plus "<folder>"`, which opens a small picker at the cursor. The
//! chosen template is copied into the folder on a worker thread with a free name
//! ("Notes (2).txt"), and Explorer is asked to select the copy and start renaming it.
//!
//! Why one verb and a picker rather than a cascading submenu with one entry per
//! template: a static cascade (`SubCommands`/`ExtendedSubCommandsKey`) needs a registry key
//! per template, rebuilt whenever the templates folder changes, which means watching the
//! folder all the time; a dynamic cascade needs a COM shell extension (`IExplorerCommand`),
//! a DLL loaded into every Explorer process. One fixed verb never goes stale, costs nothing
//! while idle, and the picker can show icons and filter by typing.
//!
//! `{date}`, `{time}` and `{user}` in names are replaced when copying ("Meeting {date}.md"
//! becomes "Meeting 2026-12-25.md"), and inside small text files too when
//! `new_plus.replace_in_files` is on.

use std::cmp::Ordering as CmpOrdering;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicPtr, Ordering};

use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DWM_WINDOW_CORNER_PREFERENCE,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, EndPaint,
    GetMonitorInfoW, InvalidateRect, MonitorFromPoint, SelectObject, SetBkMode, DT_CENTER, DT_END_ELLIPSIS,
    DT_LEFT, DT_PATH_ELLIPSIS, DT_RIGHT, DT_VCENTER, FW_NORMAL, HDC, HFONT, MONITORINFO,
    MONITOR_DEFAULTTONEAREST, PAINTSTRUCT, SRCCOPY, TRANSPARENT,
};
use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{RegDeleteTreeW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, SetFocus, VK_CONTROL, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_NEXT, VK_PRIOR, VK_RETURN,
    VK_UP,
};
use windows::Win32::UI::Shell::{
    ILCreateFromPathW, ILFree, SHChangeNotify, SHGetFileInfoW, SHOpenFolderAndSelectItems, ShellExecuteW,
    OFASI_EDIT, SHCNE_CREATE, SHCNE_MKDIR, SHCNF_FLUSH, SHCNF_PATHW, SHFILEINFOW, SHGFI_ICON,
    SHGFI_LARGEICON, SHGFI_SMALLICON,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow, DrawIconEx,
    GetClientRect, GetCursorPos, GetWindowLongPtrW, LoadCursorW, RegisterClassExW, SetForegroundWindow,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, ASFW_ANY, CREATESTRUCTW, CS_DROPSHADOW, DI_NORMAL,
    GWLP_USERDATA, HICON, IDC_ARROW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, SW_SHOW, SW_SHOWNORMAL,
    WHEEL_DELTA, WM_ACTIVATE, WM_CHAR, WM_CLOSE, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_NCCREATE, WM_NCDESTROY, WM_PAINT, WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_POPUP,
};

use super::Module;
use crate::config::Config;
use crate::ui::{apply_window_theme, draw_text, fill, font, round_rect, theme};
use crate::util::{scale, wide};

const TITLE: &str = "New+";
const CLASS: PCWSTR = w!("RustToysNewPlus");
const VERB: &str = "RustToys.NewPlus";
const DEFAULT_TEMPLATES: &str = "%APPDATA%\\RustToys\\Templates";
/// Text files up to this size get their variables replaced (with `replace_in_files`).
const MAX_REPLACE_BYTES: u64 = 1024 * 1024;

// Picker layout, in 96-DPI pixels.
const WIDTH: i32 = 340;
const PAD: i32 = 6;
const HEAD_H: i32 = 50;
const ROW_H: i32 = 32;
const HINT_H: i32 = 26;
const MAX_ROWS: usize = 10;

#[derive(Default)]
pub struct NewPlus {
    templates: PathBuf,
    replace_in_files: bool,
}

impl NewPlus {
    fn read(&mut self, cfg: &Config) {
        self.templates = templates_dir(&cfg.str("new_plus.templates", DEFAULT_TEMPLATES));
        self.replace_in_files = cfg.bool("new_plus.replace_in_files", false);
    }
}

impl Module for NewPlus {
    fn id(&self) -> &'static str {
        "new_plus"
    }
    fn name(&self) -> &'static str {
        TITLE
    }
    fn description(&self) -> &'static str {
        "Right-click in a folder: \"New from template\" creates a file or folder from your templates"
    }
    fn glyph(&self) -> char {
        '\u{E8F4}' // NewFolder
    }
    fn default_options(&self, cfg: &mut Config) {
        cfg.set_default("new_plus.templates", DEFAULT_TEMPLATES);
        cfg.set_default("new_plus.replace_in_files", false);
    }
    fn options(&self) -> &'static [crate::modules::OptionSpec] {
        use crate::modules::OptionSpec as O;
        const OPTIONS: &[O] = &[
            O::text(
                "templates",
                "Templates folder",
                "Its files and folders are the templates; %APPDATA% and the like work",
            ),
            O::bool(
                "replace_in_files",
                "Replace variables inside files",
                "{date} {time} {user} in text files under 1 MB, not only in names",
            ),
        ];
        OPTIONS
    }
    fn reconfigure(&mut self, cfg: &Config) {
        // The context menu entry does not depend on the options: keep it.
        self.read(cfg);
        ensure_templates(&self.templates);
    }
    fn enable(&mut self, cfg: &Config) {
        self.read(cfg);
        ensure_templates(&self.templates);
        set_context_menu(true);
    }
    fn disable(&mut self) {
        set_context_menu(false);
        close();
    }
    /// The tray entry opens the templates folder.
    fn activate(&mut self) {
        ensure_templates(&self.templates);
        open_folder(&self.templates);
    }
    fn activate_with(&mut self, arg: &str) {
        let target = target_dir(arg);
        if !target.is_dir() {
            crate::notify(
                TITLE,
                &format!("New files cannot be created in \"{}\".", target.display()),
            );
            return;
        }
        ensure_templates(&self.templates);
        Picker::open(target, self.templates.clone(), self.replace_in_files);
    }
    fn in_tray(&self) -> bool {
        true
    }
    fn tray_action(&self) -> bool {
        true
    }
}

// ---------------------------------------------------------------------------
// Explorer integration

/// The context menu entries: `(class, placeholder)`. On a folder's background `%V` is the
/// folder shown; on a folder `%1` is the folder clicked.
const MENU_CLASSES: [(&str, &str); 2] = [("Directory\\Background", "%V"), ("Directory", "%1")];

fn set_context_menu(on: bool) {
    let Ok(exe) = std::env::current_exe() else { return };
    let exe = exe.display().to_string();
    for (class, placeholder) in MENU_CLASSES {
        let key = format!("Software\\Classes\\{class}\\shell\\{VERB}");
        unsafe {
            if !on {
                let _ = RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(key));
                continue;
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
            set(&key, None, "New from template");
            set(&key, Some("Icon"), &format!("\"{exe}\",0"));
            set(&key, Some("MultiSelectModel"), "Single");
            set(
                &format!("{key}\\command"),
                None,
                &format!("\"{exe}\" --run new_plus \"{placeholder}\""),
            );
        }
    }
}

/// The folder from `--run new_plus "<folder>"`. A drive root arrives as `C:"` (the
/// command line `"C:\"` reads as an escaped quote): put the backslash back, or `C:` would
/// mean the current directory of drive C.
fn target_dir(arg: &str) -> PathBuf {
    let mut s = arg.trim().trim_matches('"').trim().to_string();
    if s.ends_with(':') {
        s.push('\\');
    }
    PathBuf::from(s)
}

fn open_folder(path: &Path) {
    unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            &HSTRING::from(path.as_os_str()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

fn wide_path(p: &Path) -> Vec<u16> {
    p.as_os_str().encode_wide().chain(Some(0)).collect()
}

/// Tells Explorer about the new item, then has it selected with its name in edit mode,
/// as after Explorer's own "New". Runs on the worker thread.
fn reveal(path: &Path, is_dir: bool) {
    let p = wide_path(path);
    unsafe {
        let event = if is_dir { SHCNE_MKDIR } else { SHCNE_CREATE };
        SHChangeNotify(
            event,
            SHCNF_PATHW | SHCNF_FLUSH,
            Some(p.as_ptr() as *const _),
            None,
        );
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let pidl = ILCreateFromPathW(PCWSTR(p.as_ptr()));
        if !pidl.is_null() {
            let _ = AllowSetForegroundWindow(ASFW_ANY);
            let _ = SHOpenFolderAndSelectItems(pidl, None, OFASI_EDIT);
            ILFree(Some(pidl));
        }
        if com {
            CoUninitialize();
        }
    }
}

// ---------------------------------------------------------------------------
// Templates folder

/// `%NAME%` replaced by `lookup(NAME)`; unknown names and lone `%` stay as they are.
fn expand_env(s: &str, lookup: impl Fn(&str) -> Option<String>) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('%') {
            Some(end) if end > 0 => match lookup(&after[..end]) {
                Some(value) => {
                    out.push_str(&value);
                    rest = &after[end + 1..];
                }
                None => {
                    out.push('%');
                    rest = after;
                }
            },
            _ => {
                out.push('%');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// The templates folder from the option (empty: the default).
fn templates_dir(option: &str) -> PathBuf {
    let raw = match option.trim() {
        "" => DEFAULT_TEMPLATES,
        s => s,
    };
    PathBuf::from(expand_env(raw, |name| std::env::var(name).ok()))
}

/// Creates the templates folder if it does not exist yet, with a few examples: they only
/// go into a folder made here, so nothing of the user's is ever touched, and deleting
/// them is respected (the folder exists from then on).
fn ensure_templates(dir: &Path) {
    if dir.exists() {
        return;
    }
    if let Err(e) = seed_examples(dir) {
        crate::notify(
            TITLE,
            &format!("Cannot create the templates folder \"{}\": {e}", dir.display()),
        );
    }
}

fn seed_examples(dir: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    std::fs::write(dir.join("Notes.txt"), "")?;
    std::fs::write(
        dir.join("README.md"),
        "# Title\n\nCreated on {date} by {user}.\n\n\
         <!-- {date}, {time} and {user} are filled in when\n     \
         new_plus.replace_in_files = true -->\n",
    )?;
    std::fs::write(
        dir.join("Meeting {date}.md"),
        "# Meeting {date}\n\n## Attendees\n\n## Notes\n\n## Actions\n",
    )?;
    let project = dir.join("Project");
    std::fs::create_dir_all(project.join("src"))?;
    std::fs::write(project.join(".gitignore"), "/target\n*.log\n")?;
    Ok(())
}

#[derive(Clone, Debug, PartialEq)]
struct Template {
    name: String,
    path: PathBuf,
    is_dir: bool,
}

/// Natural order, ignoring case: "File 2" before "File 10".
fn natural_cmp(a: &str, b: &str) -> CmpOrdering {
    let (a_low, b_low) = (a.to_lowercase(), b.to_lowercase());
    let (mut x, mut y) = (a_low.chars().peekable(), b_low.chars().peekable());
    loop {
        match (x.peek().copied(), y.peek().copied()) {
            (None, None) => return a.cmp(b),
            (None, Some(_)) => return CmpOrdering::Less,
            (Some(_), None) => return CmpOrdering::Greater,
            (Some(c), Some(d)) if c.is_ascii_digit() && d.is_ascii_digit() => {
                let take = |it: &mut std::iter::Peekable<std::str::Chars>| {
                    let mut digits = String::new();
                    while let Some(c) = it.peek().copied().filter(char::is_ascii_digit) {
                        digits.push(c);
                        it.next();
                    }
                    digits
                };
                let (m, n) = (take(&mut x), take(&mut y));
                let (m, n) = (m.trim_start_matches('0'), n.trim_start_matches('0'));
                let ord = m.len().cmp(&n.len()).then_with(|| m.cmp(n));
                if ord != CmpOrdering::Equal {
                    return ord;
                }
            }
            (Some(c), Some(d)) => {
                if c != d {
                    return c.cmp(&d);
                }
                x.next();
                y.next();
            }
        }
    }
}

/// The templates: folders first, then files, each in natural order. Hidden and system
/// items (`desktop.ini`), Office lock files (`~$x.docx`) and links are left out.
fn list_templates(dir: &Path) -> Vec<Template> {
    const HIDDEN: u32 = 0x2;
    const SYSTEM: u32 = 0x4;
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<Template> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let meta = e.metadata().ok()?;
            let kind = e.file_type().ok()?;
            if kind.is_symlink()
                || meta.file_attributes() & (HIDDEN | SYSTEM) != 0
                || name.starts_with("~$")
                || name.eq_ignore_ascii_case("desktop.ini")
                || name.eq_ignore_ascii_case("thumbs.db")
            {
                return None;
            }
            Some(Template {
                name,
                path: e.path(),
                is_dir: kind.is_dir(),
            })
        })
        .collect();
    out.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| natural_cmp(&a.name, &b.name))
    });
    out
}

// ---------------------------------------------------------------------------
// Variables and names

/// Values for `{date}`, `{time}` and `{user}`.
#[derive(Clone, Debug)]
struct Vars {
    /// `2026-12-25`
    date: String,
    /// `14:30`; names get `14-30` (`:` is not allowed in names).
    time: String,
    user: String,
}

impl Vars {
    fn now() -> Self {
        let t = unsafe { GetLocalTime() };
        Self {
            date: format!("{:04}-{:02}-{:02}", t.wYear, t.wMonth, t.wDay),
            time: format!("{:02}:{:02}", t.wHour, t.wMinute),
            user: std::env::var("USERNAME").unwrap_or_default(),
        }
    }
}

/// Replaces `{date}`, `{time}` and `{user}` (any case); other braces stay as they are.
/// In a file name the time uses `-` instead of `:`.
fn expand_vars(text: &str, vars: &Vars, in_name: bool) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let after = &rest[start..];
        let value = after.find('}').and_then(|end| {
            let value = match after[1..end].to_ascii_lowercase().as_str() {
                "date" => vars.date.clone(),
                "time" if in_name => vars.time.replace(':', "-"),
                "time" => vars.time.clone(),
                "user" => vars.user.clone(),
                _ => return None,
            };
            Some((value, end + 1))
        });
        match value {
            Some((value, len)) => {
                out.push_str(&value);
                rest = &after[len..];
            }
            None => {
                out.push('{');
                rest = &after[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// The `n`-th candidate name, as Explorer numbers copies: `Notes.txt`, `Notes (2).txt`,
/// `Notes (3).txt`... Folders and names without an extension (`.gitignore`) get the
/// number at the end.
fn numbered(name: &str, n: u32, is_dir: bool) -> String {
    if n <= 1 {
        return name.to_string();
    }
    match name.rfind('.').filter(|&i| i > 0 && !is_dir) {
        Some(i) => format!("{} ({n}){}", &name[..i], &name[i..]),
        None => format!("{name} ({n})"),
    }
}

/// Creates `name` in `dir` with `make`, numbering the name until it is free. `make` must
/// fail with `AlreadyExists` when the path is taken, so two copies at once cannot pick the
/// same name.
fn create_unique<T>(
    dir: &Path,
    name: &str,
    is_dir: bool,
    mut make: impl FnMut(&Path) -> io::Result<T>,
) -> io::Result<(PathBuf, T)> {
    for n in 1..=10_000 {
        let path = dir.join(numbered(name, n, is_dir));
        if std::fs::symlink_metadata(&path).is_ok() {
            continue;
        }
        match make(&path) {
            Ok(v) => return Ok((path, v)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, "no free name"))
}

// ---------------------------------------------------------------------------
// Copying

#[derive(Clone, Copy, Debug, PartialEq)]
enum Encoding {
    Utf8,
    Utf8Bom,
    Utf16Le,
    Utf16Be,
}

fn decode_text(bytes: &[u8]) -> Option<(String, Encoding)> {
    let utf16 = |body: &[u8], le: bool| {
        let (pairs, odd) = body.as_chunks::<2>();
        if !odd.is_empty() {
            return None;
        }
        let units: Vec<u16> = pairs
            .iter()
            .map(|&c| {
                if le {
                    u16::from_le_bytes(c)
                } else {
                    u16::from_be_bytes(c)
                }
            })
            .collect();
        String::from_utf16(&units).ok()
    };
    if let Some(body) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return Some((String::from_utf8(body.to_vec()).ok()?, Encoding::Utf8Bom));
    }
    if let Some(body) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return Some((utf16(body, true)?, Encoding::Utf16Le));
    }
    if let Some(body) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return Some((utf16(body, false)?, Encoding::Utf16Be));
    }
    // Without a BOM only UTF-8 counts as text, and a NUL byte means binary.
    if bytes.contains(&0) {
        return None;
    }
    Some((String::from_utf8(bytes.to_vec()).ok()?, Encoding::Utf8))
}

fn encode_text(text: &str, enc: Encoding) -> Vec<u8> {
    match enc {
        Encoding::Utf8 => text.as_bytes().to_vec(),
        Encoding::Utf8Bom => [&[0xEF, 0xBB, 0xBF][..], text.as_bytes()].concat(),
        Encoding::Utf16Le => [0xFF, 0xFE]
            .into_iter()
            .chain(text.encode_utf16().flat_map(u16::to_le_bytes))
            .collect(),
        Encoding::Utf16Be => [0xFE, 0xFF]
            .into_iter()
            .chain(text.encode_utf16().flat_map(u16::to_be_bytes))
            .collect(),
    }
}

/// The file contents with the variables replaced, or `None` when it is not text or has
/// nothing to replace (then it is copied byte for byte).
fn replace_in_text(bytes: &[u8], vars: &Vars) -> Option<Vec<u8>> {
    let (text, enc) = decode_text(bytes)?;
    let expanded = expand_vars(&text, vars, false);
    (expanded != text).then(|| encode_text(&expanded, enc))
}

/// Writes the contents of `src` into the new file `dst`. The copy is a new file: its
/// times are now, and attributes such as read-only are not carried over.
fn fill_file(src: &Path, mut dst: File, replace: Option<&Vars>) -> io::Result<()> {
    let mut input = File::open(src)?;
    if let Some(vars) = replace {
        if input.metadata()?.len() <= MAX_REPLACE_BYTES {
            let mut bytes = Vec::new();
            input.read_to_end(&mut bytes)?;
            let out = replace_in_text(&bytes, vars).unwrap_or(bytes);
            return dst.write_all(&out);
        }
    }
    io::copy(&mut input, &mut dst).map(|_| ())
}

fn new_file(path: &Path) -> io::Result<File> {
    OpenOptions::new().write(true).create_new(true).open(path)
}

fn new_dir(path: &Path) -> io::Result<()> {
    std::fs::create_dir(path)
}

/// Copies the contents of folder `src` into the (new, empty) folder `dst`, expanding
/// variables in names. Links and junctions are skipped, never followed.
fn copy_dir(src: &Path, dst: &Path, vars: &Vars, replace: bool) -> io::Result<()> {
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            continue;
        }
        let name = expand_vars(&entry.file_name().to_string_lossy(), vars, true);
        if kind.is_dir() {
            let (path, ()) = create_unique(dst, &name, true, new_dir)?;
            copy_dir(&entry.path(), &path, vars, replace)?;
        } else {
            let (_, file) = create_unique(dst, &name, false, new_file)?;
            // On failure the caller removes the whole new folder.
            fill_file(&entry.path(), file, replace.then_some(vars))?;
        }
    }
    Ok(())
}

/// Copies a template into `target` under a free name; returns the new path. On failure
/// whatever was created is removed again (it is all new, nothing pre-existing).
fn create_from_template(
    template: &Template,
    target: &Path,
    vars: &Vars,
    replace: bool,
) -> io::Result<PathBuf> {
    let name = expand_vars(&template.name, vars, true);
    if template.is_dir {
        let (path, ()) = create_unique(target, &name, true, new_dir)?;
        if let Err(e) = copy_dir(&template.path, &path, vars, replace) {
            let _ = std::fs::remove_dir_all(&path);
            return Err(e);
        }
        Ok(path)
    } else {
        let (path, file) = create_unique(target, &name, false, new_file)?;
        if let Err(e) = fill_file(&template.path, file, replace.then_some(vars)) {
            let _ = std::fs::remove_file(&path);
            return Err(e);
        }
        Ok(path)
    }
}

/// Copies on a worker thread (a template folder can be big), then reveals the result.
fn spawn_copy(template: Template, target: PathBuf, replace: bool) {
    let vars = Vars::now();
    std::thread::spawn(
        move || match create_from_template(&template, &target, &vars, replace) {
            Ok(path) => reveal(&path, template.is_dir),
            Err(e) => crate::notify(TITLE, &format!("Could not create \"{}\": {e}", template.name)),
        },
    );
}

// ---------------------------------------------------------------------------
// Picker

static PICKER: AtomicPtr<Picker> = AtomicPtr::new(std::ptr::null_mut());

struct Fonts {
    name: HFONT,
    small: HFONT,
    glyph: HFONT,
}

impl Fonts {
    fn new(dpi: u32) -> Self {
        Self {
            name: font(14, FW_NORMAL.0, w!("Segoe UI"), dpi),
            small: font(12, FW_NORMAL.0, w!("Segoe UI"), dpi),
            glyph: font(14, FW_NORMAL.0, w!("Segoe Fluent Icons"), dpi),
        }
    }

    fn delete(&self) {
        for f in [self.name, self.small, self.glyph] {
            unsafe {
                let _ = DeleteObject(f.into());
            }
        }
    }
}

struct Picker {
    hwnd: HWND,
    dpi: u32,
    fonts: Fonts,
    target: PathBuf,
    templates_dir: PathBuf,
    replace: bool,
    templates: Vec<Template>,
    /// Shell icon of each template (may be null).
    icons: Vec<HICON>,
    query: String,
    pending_surrogate: Option<u16>,
    /// Indexes into `templates` matching the query, in display order.
    visible: Vec<usize>,
    selected: usize,
    scroll: usize,
    /// Set once the popup was activated: losing activation afterwards closes it.
    activated: bool,
    closing: bool,
}

impl Picker {
    fn open(target: PathBuf, templates_dir: PathBuf, replace: bool) {
        close();
        unsafe {
            let Ok(hinst) = GetModuleHandleW(None) else { return };
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                style: CS_DROPSHADOW,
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

            let templates = list_templates(&templates_dir);
            let large = scale(16, dpi) > 20;
            let icons = templates.iter().map(|t| shell_icon(&t.path, large)).collect();
            let mut picker = Picker {
                hwnd: HWND::default(),
                dpi,
                fonts: Fonts::new(dpi),
                target,
                templates_dir,
                replace,
                templates,
                icons,
                query: String::new(),
                pending_surrogate: None,
                visible: Vec::new(),
                selected: 0,
                scroll: 0,
                activated: false,
                closing: false,
            };
            picker.visible = (0..picker.templates.len()).collect();
            let (w, h) = (picker.s(WIDTH), picker.height());
            // At the cursor, kept inside the work area.
            let work = mi.rcWork;
            let x = pt.x.min(work.right - w).max(work.left);
            let y = pt.y.min(work.bottom - h).max(work.top);
            let me = Box::into_raw(Box::new(picker));
            let Ok(hwnd) = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                CLASS,
                w!("New from template"),
                WS_POPUP,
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
            PICKER.store(me, Ordering::Relaxed);
            (*me).hwnd = hwnd;
            let corners = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &corners as *const _ as *const _,
                size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
            );
            apply_window_theme(hwnd);
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
            let _ = SetFocus(Some(hwnd));
        }
    }

    fn s(&self, v: i32) -> i32 {
        scale(v, self.dpi)
    }

    fn rows(&self) -> usize {
        self.visible.len().clamp(1, MAX_ROWS)
    }

    fn height(&self) -> i32 {
        self.s(HEAD_H + 2 * PAD + self.rows() as i32 * ROW_H + HINT_H)
    }

    fn refresh(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn client(&self) -> RECT {
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut rc);
        }
        rc
    }

    /// Recomputes the matches: names starting with the query first, then names containing
    /// it, each keeping the folder order.
    fn filter(&mut self) {
        let q = self.query.trim().to_lowercase();
        let mut matches: Vec<(bool, usize)> = self
            .templates
            .iter()
            .enumerate()
            .filter_map(|(i, t)| {
                let name = t.name.to_lowercase();
                name.contains(&q).then(|| (!name.starts_with(&q), i))
            })
            .collect();
        matches.sort_by_key(|&(later, i)| (later, i));
        self.visible = matches.into_iter().map(|(_, i)| i).collect();
        self.selected = 0;
        self.scroll = 0;
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                None,
                0,
                0,
                self.s(WIDTH),
                self.height(),
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        self.refresh();
    }

    fn select(&mut self, idx: usize) {
        self.selected = idx.min(self.visible.len().saturating_sub(1));
        let rows = self.rows();
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + rows {
            self.scroll = self.selected + 1 - rows;
        }
        self.refresh();
    }

    fn move_selection(&mut self, delta: isize) {
        if self.visible.is_empty() {
            return;
        }
        let last = self.visible.len() as isize - 1;
        self.select((self.selected as isize + delta).clamp(0, last) as usize);
    }

    fn type_char(&mut self, unit: u16) {
        match unit {
            0x08 => {
                self.query.pop();
            }
            u if u < 0x20 || u == 0x7F => return,
            0xD800..=0xDBFF => {
                self.pending_surrogate = Some(unit);
                return;
            }
            0xDC00..=0xDFFF => match self.pending_surrogate.take() {
                Some(high) => self.query.push_str(&String::from_utf16_lossy(&[high, unit])),
                None => return,
            },
            u => {
                if let Some(c) = char::from_u32(u as u32) {
                    self.query.push(c);
                }
            }
        }
        self.filter();
    }

    fn list_top(&self) -> i32 {
        self.s(HEAD_H + PAD)
    }

    fn row_rect(&self, row: usize) -> RECT {
        let rc = self.client();
        let top = self.list_top() + row as i32 * self.s(ROW_H);
        RECT {
            left: self.s(PAD),
            top,
            right: rc.right - self.s(PAD),
            bottom: top + self.s(ROW_H),
        }
    }

    fn row_at(&self, y: i32) -> Option<usize> {
        let top = self.list_top();
        if y < top {
            return None;
        }
        let row = ((y - top) / self.s(ROW_H)) as usize;
        let idx = self.scroll + row;
        (row < self.rows() && idx < self.visible.len()).then_some(idx)
    }

    /// Closes the popup. Nothing may touch `self` afterwards: `WM_NCDESTROY` frees it.
    fn destroy(&mut self) {
        if self.closing {
            return;
        }
        self.closing = true;
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }

    /// Creates the selected template and closes; with no templates, opens their folder.
    fn create(&mut self, idx: usize) {
        match self.visible.get(idx).map(|&i| self.templates[i].clone()) {
            Some(template) => spawn_copy(template, self.target.clone(), self.replace),
            None if self.templates.is_empty() => open_folder(&self.templates_dir),
            None => return,
        }
        self.destroy();
    }

    fn paint(&self) {
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(self.hwnd, &mut ps);
            let rc = self.client();
            let dc = CreateCompatibleDC(Some(hdc));
            let bmp = CreateCompatibleBitmap(hdc, rc.right, rc.bottom);
            let old = SelectObject(dc, bmp.into());
            self.draw(dc, rc);
            let _ = BitBlt(hdc, 0, 0, rc.right, rc.bottom, Some(dc), 0, 0, SRCCOPY);
            SelectObject(dc, old);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(dc);
            let _ = EndPaint(self.hwnd, &ps);
        }
    }

    fn draw(&self, dc: HDC, rc: RECT) {
        let t = theme();
        fill(dc, rc, t.border);
        fill(
            dc,
            RECT {
                left: 1,
                top: 1,
                right: rc.right - 1,
                bottom: rc.bottom - 1,
            },
            t.bg,
        );
        unsafe {
            SetBkMode(dc, TRANSPARENT);
        }
        let m = self.s(12);

        // Header: the filter, and where the item goes.
        let glyph = RECT {
            left: m,
            top: self.s(6),
            right: m + self.s(18),
            bottom: self.s(28),
        };
        draw_text(
            dc,
            self.fonts.glyph,
            t.subtle,
            "\u{E721}",
            glyph,
            DT_CENTER | DT_VCENTER,
        );
        let field = RECT {
            left: glyph.right + self.s(8),
            top: glyph.top,
            right: rc.right - m,
            bottom: glyph.bottom,
        };
        if self.query.is_empty() {
            draw_text(
                dc,
                self.fonts.name,
                t.subtle,
                "Type to filter templates",
                field,
                DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
            );
        } else {
            draw_text(
                dc,
                self.fonts.name,
                t.text,
                &self.query,
                field,
                DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
            );
        }
        draw_text(
            dc,
            self.fonts.small,
            t.subtle,
            &format!("New in {}", self.target.display()),
            RECT {
                left: m,
                top: self.s(28),
                right: rc.right - m,
                bottom: self.s(HEAD_H - 4),
            },
            DT_LEFT | DT_VCENTER | DT_PATH_ELLIPSIS,
        );
        fill(
            dc,
            RECT {
                left: 1,
                top: self.s(HEAD_H),
                right: rc.right - 1,
                bottom: self.s(HEAD_H) + 1,
            },
            t.line,
        );

        // Rows.
        if self.visible.is_empty() {
            let text = if self.templates.is_empty() {
                "No templates yet: Enter opens the folder"
            } else {
                "No template matches"
            };
            let mut r = self.row_rect(0);
            r.left += self.s(8);
            draw_text(
                dc,
                self.fonts.name,
                t.subtle,
                text,
                r,
                DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
            );
        }
        for row in 0..self.rows() {
            let idx = self.scroll + row;
            let Some(&i) = self.visible.get(idx) else { break };
            let template = &self.templates[i];
            let r = self.row_rect(row);
            if idx == self.selected {
                round_rect(dc, r, self.s(4), t.selected, None);
            }
            let icon_size = self.s(16);
            let icon_x = r.left + self.s(8);
            let icon_y = r.top + (r.bottom - r.top - icon_size) / 2;
            match self.icons.get(i) {
                Some(icon) if !icon.is_invalid() => unsafe {
                    let _ = DrawIconEx(
                        dc, icon_x, icon_y, *icon, icon_size, icon_size, 0, None, DI_NORMAL,
                    );
                },
                _ => draw_text(
                    dc,
                    self.fonts.glyph,
                    t.subtle,
                    if template.is_dir { "\u{E8B7}" } else { "\u{E7C3}" }, // Folder / Page
                    RECT {
                        left: icon_x,
                        top: icon_y,
                        right: icon_x + icon_size,
                        bottom: icon_y + icon_size,
                    },
                    DT_CENTER | DT_VCENTER,
                ),
            }
            let mut text_right = r.right - self.s(8);
            if template.is_dir {
                let tag = RECT {
                    left: text_right - self.s(50),
                    top: r.top + self.s(7),
                    right: text_right,
                    bottom: r.bottom - self.s(7),
                };
                round_rect(dc, tag, self.s(4), t.chip, None);
                draw_text(
                    dc,
                    self.fonts.small,
                    t.subtle,
                    "folder",
                    tag,
                    DT_CENTER | DT_VCENTER,
                );
                text_right = tag.left - self.s(8);
            }
            draw_text(
                dc,
                self.fonts.name,
                t.text,
                &template.name,
                RECT {
                    left: icon_x + icon_size + self.s(10),
                    top: r.top,
                    right: text_right,
                    bottom: r.bottom,
                },
                DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
            );
        }

        // Hint.
        let hint = RECT {
            left: m,
            top: rc.bottom - self.s(HINT_H),
            right: rc.right - m,
            bottom: rc.bottom - self.s(2),
        };
        draw_text(
            dc,
            self.fonts.small,
            t.subtle,
            "Enter create · Esc close",
            hint,
            DT_LEFT | DT_VCENTER,
        );
        draw_text(
            dc,
            self.fonts.small,
            t.subtle,
            "Ctrl+O templates folder",
            hint,
            DT_RIGHT | DT_VCENTER,
        );
    }

    fn handle(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        let y = (lp.0 >> 16 & 0xFFFF) as i16 as i32;
        match msg {
            WM_PAINT => self.paint(),
            WM_ERASEBKGND => return Some(LRESULT(1)),
            WM_ACTIVATE if wp.0 & 0xFFFF != 0 => self.activated = true,
            // Clicked elsewhere: close, like a menu.
            WM_ACTIVATE if self.activated => self.destroy(),
            WM_KEYDOWN => {
                let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
                let page = self.rows().max(1) as isize;
                match wp.0 as u16 {
                    k if k == VK_ESCAPE.0 => self.destroy(),
                    k if k == VK_RETURN.0 => self.create(self.selected),
                    k if k == VK_UP.0 => self.move_selection(-1),
                    k if k == VK_DOWN.0 => self.move_selection(1),
                    k if k == VK_PRIOR.0 => self.move_selection(-page),
                    k if k == VK_NEXT.0 => self.move_selection(page),
                    k if k == VK_HOME.0 && ctrl => self.select(0),
                    k if k == VK_END.0 && ctrl => self.select(usize::MAX),
                    k if k == u16::from(b'O') && ctrl => {
                        open_folder(&self.templates_dir);
                        self.destroy();
                    }
                    _ => return None,
                }
            }
            WM_CHAR => self.type_char(wp.0 as u16),
            WM_MOUSEMOVE => {
                if let Some(idx) = self.row_at(y) {
                    if idx != self.selected {
                        self.selected = idx;
                        self.refresh();
                    }
                }
            }
            WM_LBUTTONUP => {
                if let Some(idx) = self.row_at(y) {
                    self.create(idx);
                } else if self.visible.is_empty() && self.templates.is_empty() {
                    self.create(0);
                }
            }
            WM_MOUSEWHEEL => {
                let delta = (wp.0 >> 16) as i16 as i32 / WHEEL_DELTA as i32;
                let max = self.visible.len().saturating_sub(self.rows()) as i32;
                self.scroll = (self.scroll as i32 - delta).clamp(0, max) as usize;
                self.refresh();
            }
            WM_CLOSE => self.destroy(),
            _ => return None,
        }
        Some(LRESULT(0))
    }
}

/// The shell icon of a file or folder (null if none).
fn shell_icon(path: &Path, large: bool) -> HICON {
    let p = wide_path(path);
    let mut info = SHFILEINFOW::default();
    let size = if large { SHGFI_LARGEICON } else { SHGFI_SMALLICON };
    unsafe {
        SHGetFileInfoW(
            PCWSTR(p.as_ptr()),
            FILE_FLAGS_AND_ATTRIBUTES(0),
            Some(&mut info),
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | size,
        );
    }
    info.hIcon
}

impl Drop for Picker {
    fn drop(&mut self) {
        for icon in self.icons.drain(..) {
            if !icon.is_invalid() {
                unsafe {
                    let _ = DestroyIcon(icon);
                }
            }
        }
        self.fonts.delete();
    }
}

fn close() {
    if let Some(p) = unsafe { PICKER.load(Ordering::Relaxed).as_mut() } {
        p.destroy();
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lp.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
    }
    let me = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Picker;
    if msg == WM_NCDESTROY {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        if !me.is_null() {
            let _ = PICKER.compare_exchange(me, std::ptr::null_mut(), Ordering::Relaxed, Ordering::Relaxed);
            drop(Box::from_raw(me));
        }
    } else if let Some(p) = me.as_mut() {
        p.hwnd = hwnd;
        if let Some(r) = p.handle(msg, wp, lp) {
            return r;
        }
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars() -> Vars {
        Vars {
            date: "2026-12-25".into(),
            time: "14:30".into(),
            user: "sam".into(),
        }
    }

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rusttoys-newplus-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn copies_are_numbered_like_explorer() {
        assert_eq!(numbered("Notes.txt", 1, false), "Notes.txt");
        assert_eq!(numbered("Notes.txt", 2, false), "Notes (2).txt");
        assert_eq!(numbered("archive.tar.gz", 3, false), "archive.tar (3).gz");
        assert_eq!(numbered(".gitignore", 2, false), ".gitignore (2)");
        assert_eq!(numbered("Makefile", 2, false), "Makefile (2)");
        assert_eq!(numbered("Project", 2, true), "Project (2)");
        assert_eq!(numbered("v1.2", 2, true), "v1.2 (2)");
    }

    #[test]
    fn unique_names_skip_taken_ones() {
        let dir = temp("unique");
        std::fs::write(dir.join("Notes.txt"), "a").unwrap();
        std::fs::write(dir.join("Notes (2).txt"), "b").unwrap();
        let (path, _) = create_unique(&dir, "Notes.txt", false, new_file).unwrap();
        assert_eq!(path, dir.join("Notes (3).txt"));
        // A folder with the file's name counts as taken too.
        std::fs::create_dir(dir.join("Report.md")).unwrap();
        let (path, _) = create_unique(&dir, "Report.md", false, new_file).unwrap();
        assert_eq!(path, dir.join("Report (2).md"));
        let (path, ()) = create_unique(&dir, "Notes.txt", true, new_dir).unwrap();
        assert_eq!(path, dir.join("Notes.txt (2)"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn variables_are_expanded() {
        let v = vars();
        assert_eq!(
            expand_vars("Meeting {date}.md", &v, true),
            "Meeting 2026-12-25.md"
        );
        assert_eq!(expand_vars("{time} {TIME}", &v, true), "14-30 14-30");
        assert_eq!(expand_vars("at {time}", &v, false), "at 14:30");
        assert_eq!(expand_vars("by {User}", &v, false), "by sam");
        assert_eq!(expand_vars("{other} {date", &v, false), "{other} {date");
        assert_eq!(expand_vars("{{date}}", &v, false), "{2026-12-25}");
        assert_eq!(expand_vars("fn main() {}", &v, false), "fn main() {}");
        assert_eq!(expand_vars("è {user} ü", &v, false), "è sam ü");
    }

    #[test]
    fn environment_variables_in_the_folder() {
        let lookup =
            |n: &str| (n.eq_ignore_ascii_case("APPDATA")).then(|| "C:\\Users\\x\\AppData".to_string());
        assert_eq!(
            expand_env("%APPDATA%\\RustToys\\Templates", lookup),
            "C:\\Users\\x\\AppData\\RustToys\\Templates"
        );
        assert_eq!(expand_env("%NOPE%\\a", lookup), "%NOPE%\\a");
        assert_eq!(
            expand_env("50% off %APPDATA%", lookup),
            "50% off C:\\Users\\x\\AppData"
        );
        assert_eq!(expand_env("D:\\Templates", lookup), "D:\\Templates");
        assert_eq!(expand_env("%%", lookup), "%%");
    }

    #[test]
    fn target_from_the_command_line() {
        assert_eq!(target_dir("\"C:\\Users\\x\""), PathBuf::from("C:\\Users\\x"));
        assert_eq!(target_dir("C:\""), PathBuf::from("C:\\"));
        assert_eq!(target_dir(" D: "), PathBuf::from("D:\\"));
        assert_eq!(target_dir("C:\\"), PathBuf::from("C:\\"));
    }

    #[test]
    fn natural_order() {
        let mut names = vec!["file10.txt", "File2.txt", "file1.txt", "a", "B"];
        names.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(names, ["a", "B", "file1.txt", "File2.txt", "file10.txt"]);
        assert_eq!(natural_cmp("x007", "x7"), natural_cmp("x7", "x007").reverse());
        assert_eq!(
            natural_cmp("x99999999999999999999", "x100000000000000000000"),
            CmpOrdering::Less
        );
    }

    #[test]
    fn templates_list_folders_first_in_natural_order() {
        let dir = temp("list");
        for f in ["b.txt", "a10.txt", "a2.txt", "desktop.ini", "~$doc.docx"] {
            std::fs::write(dir.join(f), "").unwrap();
        }
        std::fs::create_dir(dir.join("Zeta")).unwrap();
        std::fs::create_dir(dir.join("alpha")).unwrap();
        let names: Vec<(String, bool)> = list_templates(&dir)
            .into_iter()
            .map(|t| (t.name, t.is_dir))
            .collect();
        assert_eq!(
            names,
            [
                ("alpha".to_string(), true),
                ("Zeta".to_string(), true),
                ("a2.txt".to_string(), false),
                ("a10.txt".to_string(), false),
                ("b.txt".to_string(), false),
            ]
        );
        assert!(list_templates(&dir.join("missing")).is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn folders_are_copied_recursively() {
        let root = temp("copy");
        let templates = root.join("templates");
        let target = root.join("target");
        std::fs::create_dir_all(&target).unwrap();
        seed_examples(&templates).unwrap();
        let list = list_templates(&templates);
        let project = list.iter().find(|t| t.name == "Project").unwrap();
        assert!(project.is_dir);

        let first = create_from_template(project, &target, &vars(), false).unwrap();
        assert_eq!(first, target.join("Project"));
        assert!(first.join("src").is_dir());
        assert_eq!(
            std::fs::read_to_string(first.join(".gitignore")).unwrap(),
            "/target\n*.log\n"
        );
        let second = create_from_template(project, &target, &vars(), false).unwrap();
        assert_eq!(second, target.join("Project (2)"));
        assert!(second.join("src").is_dir());

        // Names expand; contents only when asked.
        let meeting = list.iter().find(|t| t.name == "Meeting {date}.md").unwrap();
        let plain = create_from_template(meeting, &target, &vars(), false).unwrap();
        assert_eq!(plain, target.join("Meeting 2026-12-25.md"));
        assert!(std::fs::read_to_string(&plain).unwrap().contains("{date}"));
        let replaced = create_from_template(meeting, &target, &vars(), true).unwrap();
        assert_eq!(replaced, target.join("Meeting 2026-12-25 (2).md"));
        assert!(std::fs::read_to_string(&replaced)
            .unwrap()
            .starts_with("# Meeting 2026-12-25\n"));

        // The copy is a new file: written now, not with the template's time.
        let notes = list.iter().find(|t| t.name == "Notes.txt").unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(86_400 * 30);
        File::options()
            .write(true)
            .open(&notes.path)
            .unwrap()
            .set_modified(old)
            .unwrap();
        let copy = create_from_template(notes, &target, &vars(), false).unwrap();
        let modified = std::fs::metadata(copy).unwrap().modified().unwrap();
        assert!(modified > old + std::time::Duration::from_secs(86_400));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn text_encodings_survive_replacement() {
        let v = vars();
        for enc in [
            Encoding::Utf8,
            Encoding::Utf8Bom,
            Encoding::Utf16Le,
            Encoding::Utf16Be,
        ] {
            let bytes = encode_text("Hi {user}, è", enc);
            let out = replace_in_text(&bytes, &v).unwrap();
            assert_eq!(decode_text(&out), Some(("Hi sam, è".to_string(), enc)), "{enc:?}");
        }
        assert_eq!(replace_in_text(b"nothing here", &v), None);
        assert_eq!(replace_in_text(b"{date}\0binary", &v), None);
        assert_eq!(replace_in_text(&[0xC3, 0x28, b'{'], &v), None); // invalid UTF-8
    }
}
