//! Environment Variables: view and edit the user and system environment variables.
//!
//! The window lists the variables of `HKCU\Environment` (User) and of the machine-wide
//! `Session Manager\Environment` key (System), keeps each value's type (`REG_SZ` or
//! `REG_EXPAND_SZ`) and edits them in memory. PATH-like variables open in a list editor
//! (one entry per row, missing directories and duplicates marked). Saving writes only what
//! changed (see [`model::diff`]): User values directly, System values through an elevated
//! copy of `rusttoys.exe --env-save <file>` (one UAC prompt) unless RustToys already runs
//! elevated; then `WM_SETTINGCHANGE` "Environment" tells running programs. The app itself
//! is never elevated for this. Values of variables that look secret (see [`secrets`]) show
//! as dots until revealed, one row at a time or all with "Show secrets" (option
//! `env_vars.mask_secrets`). The window exists only while open: the module holds nothing
//! otherwise.

pub mod model;
mod secrets;
mod store;

pub use store::save_from_temp;

use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};

use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, EndPaint, GetDC,
    GetMonitorInfoW, InvalidateRect, MonitorFromPoint, ReleaseDC, SelectObject, SetBkMode, DT_CENTER,
    DT_END_ELLIPSIS, DT_LEFT, DT_PATH_ELLIPSIS, DT_RIGHT, DT_VCENTER, FW_NORMAL, FW_SEMIBOLD, HDC, HFONT,
    MONITORINFO, MONITOR_DEFAULTTONEAREST, PAINTSTRUCT, SRCCOPY, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, VIRTUAL_KEY, VK_CONTROL, VK_DELETE, VK_DOWN, VK_ESCAPE, VK_NEXT, VK_PRIOR, VK_RETURN,
    VK_SHIFT, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow, GetClientRect, GetCursorPos,
    GetWindowLongPtrW, IsIconic, LoadCursorW, MessageBoxW, PostMessageW, RegisterClassExW, SendMessageW,
    SetCursor, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow,
    CREATESTRUCTW, CS_DBLCLKS, GWLP_USERDATA, HICON, ICON_BIG, ICON_SMALL, IDC_ARROW, IDC_HAND, IDC_IBEAM,
    IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_YESNO, MINMAXINFO, SWP_NOACTIVATE, SWP_NOZORDER, SW_RESTORE,
    SW_SHOW, WHEEL_DELTA, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CHAR, WM_CLOSE, WM_DPICHANGED,
    WM_ERASEBKGND, WM_GETMINMAXINFO, WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL,
    WM_NCCREATE, WM_NCDESTROY, WM_PAINT, WM_SETCURSOR, WM_SETICON, WM_SIZE, WNDCLASSEXW, WS_OVERLAPPEDWINDOW,
};

use super::hosts_editor::{
    run_elevated_helper, view_start, warn_color, TextField, Tone, CANCELLED, LAUNCH_FAILED,
};
use super::Module;
use crate::config::Config;
use crate::ui::{draw_text, fill, font, round_rect, text_width};
use crate::util::{app_icon, clipboard_text, is_elevated, scale};
use model::{Change, Kind, Scope, Var};
use store::Snapshot;

const CLASS: PCWSTR = w!("RustToysEnvVars");
const TITLE: &str = "Environment Variables";
/// The elevated helper finished: wParam = its exit code, lParam = whether the User
/// changes were saved before it.
const WM_APP_SAVED: u32 = WM_APP + 1;
/// Command-line flag of the elevated helper, handled early in `main`.
pub const HELPER_FLAG: &str = "--env-save";

// Layout, in 96-DPI pixels.
const WIDTH: i32 = 900;
const HEIGHT: i32 = 640;
const MIN_WIDTH: i32 = 700;
const MIN_HEIGHT: i32 = 520;
const MARGIN: i32 = 20;
const TOOLBAR_TOP: i32 = 72;
const CONTROL_H: i32 = 32;
const COLUMNS_TOP: i32 = 114;
const LIST_TOP: i32 = 136;
const ROW_H: i32 = 46;
const PANEL_H: i32 = 118;
const FOOTER: i32 = 60;
const BUTTON_W: i32 = 100;
const NEW_W: i32 = 130;
const TAB_W: i32 = 96;
const NAME_COL: i32 = 240;
const ACTIONS_W: i32 = 132;
const SHOW_SECRETS_W: i32 = 120;
// The list editor.
const ENTRIES_TOP: i32 = 140;
const ENTRY_H: i32 = 30;
const SIDE_W: i32 = 150;
const TOOL_H: i32 = 26;

/// Segoe Fluent Icons: an open eye (the value is hidden: click to show it) and a crossed
/// one (the value is shown: click to hide it).
const GLYPH_SHOW: &str = "\u{E890}"; // View
const GLYPH_HIDE: &str = "\u{ED1A}"; // Hide

/// Option `env_vars.mask_secrets`: hide the values of variables that look secret.
static MASK_SECRETS: AtomicBool = AtomicBool::new(true);

#[derive(Default)]
pub struct EnvVars;

impl Module for EnvVars {
    fn id(&self) -> &'static str {
        "env_vars"
    }
    fn name(&self) -> &'static str {
        TITLE
    }
    fn description(&self) -> &'static str {
        "Edit user and system environment variables, with Path as a list; admin rights only to save system ones"
    }
    fn glyph(&self) -> char {
        '\u{E943}' // Code
    }
    fn default_options(&self, cfg: &mut Config) {
        cfg.set_default("env_vars.mask_secrets", true);
    }
    fn options(&self) -> &'static [crate::modules::OptionSpec] {
        use crate::modules::OptionSpec as O;
        const OPTIONS: &[O] = &[O::bool(
            "mask_secrets",
            "Hide secret values",
            "Values of variables such as API_KEY or GITHUB_TOKEN show as dots until revealed",
        )];
        OPTIONS
    }
    fn enable(&mut self, cfg: &Config) {
        MASK_SECRETS.store(cfg.bool("env_vars.mask_secrets", true), Ordering::Relaxed);
    }
    /// Keeps an open window (and its unsaved edits): only the masking changes.
    fn reconfigure(&mut self, cfg: &Config) {
        self.enable(cfg);
        if let Some(win) = unsafe { WINDOW.load(Ordering::Relaxed).as_mut() } {
            win.refilter();
        }
    }
    fn disable(&mut self) {
        close();
    }
    fn activate(&mut self) {
        match unsafe { WINDOW.load(Ordering::Relaxed).as_ref() } {
            Some(win) => win.bring_to_front(),
            None => Window::open(),
        }
    }
    fn in_tray(&self) -> bool {
        true
    }
    fn tray_action(&self) -> bool {
        true
    }
}

fn scope_index(scope: Scope) -> usize {
    match scope {
        Scope::User => 0,
        Scope::System => 1,
    }
}

fn scope_label(scope: Scope) -> &'static str {
    match scope {
        Scope::User => "User",
        Scope::System => "System",
    }
}

/// Footer message after a save. `helper` is `None` when no System change needed the
/// elevated helper, else its exit code (or [`CANCELLED`] / [`LAUNCH_FAILED`]).
fn save_message(user_saved: bool, helper: Option<u32>) -> (String, Tone) {
    let code = match helper {
        None | Some(store::EXIT_OK) => {
            return (
                "Saved. Programs started from now on get the new values.".into(),
                Tone::Ok,
            )
        }
        Some(c) => c,
    };
    let why = match code {
        CANCELLED => "administrator approval was declined".to_string(),
        LAUNCH_FAILED => "could not start the administrator helper".to_string(),
        store::EXIT_BAD_FILE => "the administrator helper refused the temporary file".to_string(),
        store::EXIT_WRITE => "the registry refused a change".to_string(),
        c => format!("the administrator helper failed (code {c})"),
    };
    let text = if user_saved {
        format!("User variables saved; system variables not saved: {why}.")
    } else {
        format!("System variables not saved: {why}.")
    };
    (
        text,
        if code == CANCELLED {
            Tone::Warn
        } else {
            Tone::Error
        },
    )
}

// ---------------------------------------------------------------------------
// State

/// One scope: what the registry held when read, and the edited copy.
struct ScopeState {
    loaded: Snapshot,
    vars: Vec<Var>,
    /// Why the key could not be read; saving that scope is off then.
    error: Option<String>,
}

impl ScopeState {
    fn load(scope: Scope) -> Self {
        match store::read(scope) {
            Ok(s) => Self {
                vars: s.vars.clone(),
                loaded: s,
                error: None,
            },
            Err(e) => Self {
                loaded: Snapshot::default(),
                vars: Vec::new(),
                error: Some(format!(
                    "Cannot read the {} variables: {e}",
                    scope_label(scope).to_lowercase()
                )),
            },
        }
    }

    fn changes(&self) -> Vec<Change> {
        if self.error.is_some() {
            Vec::new()
        } else {
            model::diff(&self.loaded.vars, &self.vars)
        }
    }

    /// New, or different from what was read.
    fn is_modified(&self, v: &Var) -> bool {
        self.loaded.vars.iter().find(|l| l.name == v.name) != Some(v)
    }
}

/// The PATH-like value being edited, one entry per row.
struct ListDraft {
    entries: Vec<String>,
    selected: Option<usize>,
    /// The selected entry's text; typing edits the entry live.
    field: TextField,
    scroll: usize,
    duplicate: Vec<bool>,
    missing: Vec<bool>,
}

fn dir_exists(path: &str) -> bool {
    Path::new(path).is_dir()
}

impl ListDraft {
    fn new(value: &str) -> Self {
        let mut d = Self {
            entries: model::split_list(value),
            selected: None,
            field: TextField::default(),
            scroll: 0,
            duplicate: Vec::new(),
            missing: Vec::new(),
        };
        d.recheck();
        if !d.entries.is_empty() {
            d.select(Some(0));
        }
        d
    }

    fn value(&self) -> String {
        model::join_list(&self.entries)
    }

    fn recheck(&mut self) {
        self.duplicate = model::duplicate_flags(&self.entries);
        self.missing = model::missing_flags(&self.entries, store::expand, dir_exists);
    }

    fn select(&mut self, i: Option<usize>) {
        self.selected = i.filter(|&i| i < self.entries.len());
        self.field = match self.selected {
            Some(i) => TextField::with(&self.entries[i]),
            None => TextField::default(),
        };
    }

    /// The field changed: copy it into the selected entry (or start one).
    fn edited(&mut self) {
        match self.selected {
            Some(i) => {
                self.entries[i] = self.field.text.clone();
                self.duplicate = model::duplicate_flags(&self.entries);
                // Only the edited entry can have changed existence.
                let one = model::missing_flags(&self.entries[i..=i], store::expand, dir_exists);
                self.missing[i] = one[0];
            }
            None if !self.field.text.is_empty() => {
                self.entries.push(self.field.text.clone());
                self.selected = Some(self.entries.len() - 1);
                self.recheck();
            }
            None => {}
        }
    }

    fn add(&mut self) {
        let at = self.selected.map_or(self.entries.len(), |i| i + 1);
        self.entries.insert(at, String::new());
        self.recheck();
        self.select(Some(at));
    }

    fn remove(&mut self) {
        let Some(i) = self.selected else { return };
        self.entries.remove(i);
        self.recheck();
        let next = if self.entries.is_empty() {
            None
        } else {
            Some(i.min(self.entries.len() - 1))
        };
        self.select(next);
    }

    fn move_by(&mut self, delta: isize) {
        let Some(i) = self.selected else { return };
        let j = i as isize + delta;
        if j < 0 || j as usize >= self.entries.len() {
            return;
        }
        self.entries.swap(i, j as usize);
        self.recheck();
        self.selected = Some(j as usize);
    }

    /// Keeps the entries whose flag is off; the selection follows its entry if kept.
    fn keep_unflagged(&mut self, flags: Vec<bool>) {
        let kept_before = |i: usize| flags[..i].iter().filter(|f| !**f).count();
        let selected = self.selected.map(|i| {
            if flags[i] {
                kept_before(i).saturating_sub(1)
            } else {
                kept_before(i)
            }
        });
        self.entries = model::remove_flagged(&self.entries, &flags);
        self.recheck();
        self.select(selected);
        if self.selected.is_none() && !self.entries.is_empty() {
            self.select(Some(0));
        }
    }

    fn remove_blank(&mut self) {
        let flags = self.entries.iter().map(|e| model::is_blank(e)).collect();
        self.keep_unflagged(flags);
    }
}

enum Body {
    Text(TextField),
    List(ListDraft),
}

/// The variable being edited or added.
struct Draft {
    /// Index in the current scope's variables; `None` for a new one.
    index: Option<usize>,
    name: TextField,
    kind: Kind,
    /// A new variable whose type the user has not chosen: it follows the value.
    kind_auto: bool,
    body: Body,
    error: Option<&'static str>,
    /// The eye of the value field was clicked: a secret value is shown while editing.
    revealed: bool,
}

const DOT: char = '\u{2022}';

/// What a hidden value field shows: one dot per character, the caret at the same place.
fn masked_field(field: &TextField) -> TextField {
    let mut shown = TextField::with(&DOT.to_string().repeat(field.text.chars().count()));
    shown.caret = field.text[..field.caret].chars().count() * DOT.len_utf8();
    shown
}

/// The caret in `field` for a caret placed at `caret` in its [`masked_field`].
fn unmask_caret(field: &TextField, caret: usize) -> usize {
    field
        .text
        .char_indices()
        .nth(caret / DOT.len_utf8())
        .map_or(field.text.len(), |(i, _)| i)
}

impl Draft {
    fn value(&self) -> String {
        match &self.body {
            Body::Text(f) => f.text.clone(),
            Body::List(l) => l.value(),
        }
    }

    fn value_changed(&mut self) {
        if self.kind_auto {
            self.kind = model::default_kind(&self.value());
        }
        self.error = None;
    }

    fn is_list(&self) -> bool {
        matches!(self.body, Body::List(_))
    }
}

// ---------------------------------------------------------------------------
// Window

static WINDOW: AtomicPtr<Window> = AtomicPtr::new(std::ptr::null_mut());

#[derive(Clone, Copy, Debug, PartialEq)]
enum Tool {
    Add,
    Remove,
    Up,
    Down,
    Duplicates,
    Missing,
    Blank,
}

const TOOLS: [(Tool, &str); 7] = [
    (Tool::Add, "Add entry"),
    (Tool::Remove, "Remove"),
    (Tool::Up, "Move up"),
    (Tool::Down, "Move down"),
    (Tool::Duplicates, "Remove duplicates"),
    (Tool::Missing, "Remove missing"),
    (Tool::Blank, "Remove empty"),
];

#[derive(Clone, Copy, Debug, PartialEq)]
enum Hit {
    None,
    Tab(Scope),
    Filter,
    New,
    ShowSecrets,
    Reveal(usize),
    Edit(usize),
    Delete(usize),
    Row(usize),
    Name,
    Value,
    RevealField,
    Kind,
    SwitchBody,
    Entry(usize),
    EntryField,
    Tool(Tool),
    Apply,
    Cancel,
    Revert,
    Save,
}

#[derive(Clone, Copy, PartialEq)]
enum Focus {
    Filter,
    Name,
    /// The value field, or the entry field of the list editor.
    Value,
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
            body: f(13, FW_NORMAL.0, w!("Segoe UI")),
            small: f(12, FW_NORMAL.0, w!("Segoe UI")),
            glyph: f(14, FW_NORMAL.0, w!("Segoe Fluent Icons")),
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

/// Where each part of a variable row goes.
struct Columns {
    dot: RECT,
    name: RECT,
    value: RECT,
    warn: RECT,
    eye: RECT,
    edit: RECT,
    delete: RECT,
}

/// The scalar edit panel: name and value fields, type checkbox, "Edit as list", Cancel,
/// Apply.
struct PanelRects {
    name: RECT,
    value: RECT,
    /// Show / hide button right of the value field, for a secret value.
    eye: Option<RECT>,
    kind: RECT,
    switch: RECT,
    cancel: RECT,
    apply: RECT,
}

/// The list editor, which takes the place of the variable list.
struct EditorRects {
    name: RECT,
    kind: RECT,
    switch: RECT,
    entries: RECT,
    tools: [RECT; 7],
    field: RECT,
    cancel: RECT,
    apply: RECT,
}

struct Window {
    hwnd: HWND,
    dpi: u32,
    fonts: Fonts,
    app_icons: [HICON; 2],
    scopes: [ScopeState; 2],
    tab: Scope,
    /// Indices of the current scope's variables matching the filter, sorted by name.
    rows: Vec<usize>,
    filter: TextField,
    draft: Option<Draft>,
    focus: Focus,
    selected: Option<usize>,
    scroll: usize,
    hover: Hit,
    dirty: bool,
    saving: bool,
    elevated: bool,
    /// Set after warning that the registry changed meanwhile: the next Save goes ahead.
    overwrite: bool,
    message: Option<(String, Tone)>,
    /// "Show secrets" in the list header: every value shown. Off on every open.
    show_secrets: bool,
    /// Secret values shown one at a time with their row's eye, by scope and lower-case
    /// name, until the window closes or "Show secrets" is switched off.
    revealed: HashSet<(usize, String)>,
}

const STYLE: WINDOW_STYLE = WS_OVERLAPPEDWINDOW;

impl Window {
    fn open() {
        unsafe {
            let Ok(hinst) = GetModuleHandleW(None) else { return };
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                style: CS_DBLCLKS,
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

            let me = Box::into_raw(Box::new(Window {
                hwnd: HWND::default(),
                dpi,
                fonts: Fonts::new(dpi),
                app_icons: [app_icon(scale(32, dpi)), app_icon(scale(16, dpi))],
                scopes: [ScopeState::load(Scope::User), ScopeState::load(Scope::System)],
                tab: Scope::User,
                rows: Vec::new(),
                filter: TextField::default(),
                draft: None,
                focus: Focus::Filter,
                selected: None,
                scroll: 0,
                hover: Hit::None,
                dirty: false,
                saving: false,
                elevated: is_elevated(),
                overwrite: false,
                message: None,
                show_secrets: false,
                revealed: HashSet::new(),
            }));
            let work = mi.rcWork;
            let (w, h) = (*me).outer_size(WIDTH, HEIGHT);
            let (w, h) = (w.min(work.right - work.left), h.min(work.bottom - work.top));
            let x = work.left + (work.right - work.left - w) / 2;
            let y = work.top + (work.bottom - work.top - h) / 2;
            let Ok(hwnd) = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                CLASS,
                &HSTRING::from(TITLE),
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
            crate::ui::apply_window_theme(hwnd);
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
            win.changed();
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
        }
    }

    fn s(&self, v: i32) -> i32 {
        scale(v, self.dpi)
    }

    fn outer_size(&self, w: i32, h: i32) -> (i32, i32) {
        let mut r = RECT {
            left: 0,
            top: 0,
            right: self.s(w),
            bottom: self.s(h),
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

    // State ---------------------------------------------------------------

    fn scope(&self) -> &ScopeState {
        &self.scopes[scope_index(self.tab)]
    }

    fn scope_mut(&mut self) -> &mut ScopeState {
        &mut self.scopes[scope_index(self.tab)]
    }

    fn scope_dirty(&self, scope: Scope) -> bool {
        !self.scopes[scope_index(scope)].changes().is_empty()
    }

    /// After every change to the variables: unsaved state, visible rows.
    fn changed(&mut self) {
        let dirty = self.scope_dirty(Scope::User) || self.scope_dirty(Scope::System);
        if dirty != self.dirty {
            self.dirty = dirty;
            let title = if dirty {
                format!("{TITLE} *")
            } else {
                TITLE.to_string()
            };
            unsafe {
                let _ = SetWindowTextW(self.hwnd, &HSTRING::from(title));
            }
        }
        self.message = None;
        self.overwrite = false;
        self.refilter();
    }

    // Secrets --------------------------------------------------------------

    /// Whether secret values are hidden at all: the option is on and "Show secrets" off.
    fn mask_on(&self) -> bool {
        MASK_SECRETS.load(Ordering::Relaxed) && !self.show_secrets
    }

    fn reveal_key(&self, name: &str) -> (usize, String) {
        (scope_index(self.tab), name.to_lowercase())
    }

    fn is_revealed(&self, name: &str) -> bool {
        self.revealed.contains(&self.reveal_key(name))
    }

    /// Whether a variable of the current tab gets an eye: a secret while masking is on.
    fn row_secret(&self, var: &Var) -> bool {
        self.mask_on() && secrets::is_secret(&var.name, &var.value)
    }

    /// Whether a variable of the current tab shows dots instead of its value.
    fn row_masked(&self, var: &Var) -> bool {
        self.row_secret(var) && !self.is_revealed(&var.name)
    }

    /// Whether the current tab has a secret: "Show secrets" is offered then.
    fn any_secret(&self) -> bool {
        MASK_SECRETS.load(Ordering::Relaxed)
            && self
                .scope()
                .vars
                .iter()
                .any(|v| secrets::is_secret(&v.name, &v.value))
    }

    /// Whether the draft's value field gets an eye: a secret, by its current name or value.
    fn draft_secret(&self, d: &Draft) -> bool {
        self.mask_on() && matches!(d.body, Body::Text(_)) && secrets::is_secret(&d.name.text, &d.value())
    }

    /// Whether the draft's value field shows dots.
    fn draft_masked(&self, d: &Draft) -> bool {
        !d.revealed && self.draft_secret(d)
    }

    fn toggle_show_secrets(&mut self) {
        self.show_secrets = !self.show_secrets;
        if !self.show_secrets {
            self.revealed.clear();
        }
        self.refilter();
    }

    fn toggle_reveal(&mut self, index: usize) {
        let Some(v) = self.scope().vars.get(index) else {
            return;
        };
        let key = self.reveal_key(&v.name);
        if !self.revealed.remove(&key) {
            self.revealed.insert(key);
        }
        self.refilter();
    }

    fn toggle_field_reveal(&mut self) {
        if let Some(d) = &mut self.draft {
            d.revealed = !d.revealed;
            self.refresh();
        }
    }

    /// Names always match the filter; values only where they are shown, so typing cannot
    /// probe a hidden value.
    fn refilter(&mut self) {
        let q = self.filter.text.trim().to_lowercase();
        let vars = &self.scope().vars;
        let mut rows: Vec<usize> = (0..vars.len())
            .filter(|&i| {
                q.is_empty()
                    || vars[i].name.to_lowercase().contains(&q)
                    || (!self.row_masked(&vars[i]) && vars[i].value.to_lowercase().contains(&q))
            })
            .collect();
        rows.sort_by_cached_key(|&i| vars[i].name.to_lowercase());
        self.rows = rows;
        self.clamp_scroll();
        self.refresh();
    }

    fn clamp_scroll(&mut self) {
        let max = self.rows.len().saturating_sub(self.visible_rows());
        self.scroll = self.scroll.min(max);
        let visible = self.visible_entries();
        if let Some(Body::List(l)) = self.draft.as_mut().map(|d| &mut d.body) {
            l.scroll = l.scroll.min(l.entries.len().saturating_sub(visible));
        }
    }

    fn ensure_visible(&mut self, index: usize) {
        if let Some(i) = self.rows.iter().position(|&r| r == index) {
            let n = self.visible_rows();
            if i < self.scroll {
                self.scroll = i;
            } else if i >= self.scroll + n {
                self.scroll = i + 1 - n;
            }
        }
    }

    fn ensure_entry_visible(&mut self) {
        let n = self.visible_entries();
        if let Some(Body::List(l)) = self.draft.as_mut().map(|d| &mut d.body) {
            if let Some(i) = l.selected {
                if i < l.scroll {
                    l.scroll = i;
                } else if i >= l.scroll + n {
                    l.scroll = i + 1 - n;
                }
            }
        }
    }

    fn move_selection(&mut self, delta: isize) {
        if let Some(Body::List(l)) = self.draft.as_mut().map(|d| &mut d.body) {
            if l.entries.is_empty() {
                return;
            }
            let last = l.entries.len() as isize - 1;
            let i = match l.selected {
                Some(i) => (i as isize + delta).clamp(0, last) as usize,
                None if delta < 0 => last as usize,
                None => 0,
            };
            l.select(Some(i));
            self.ensure_entry_visible();
            return self.refresh();
        }
        if self.rows.is_empty() {
            return;
        }
        let current = self.selected.and_then(|s| self.rows.iter().position(|&r| r == s));
        let i = match current {
            Some(i) => (i as isize + delta).clamp(0, self.rows.len() as isize - 1) as usize,
            None if delta < 0 => self.rows.len() - 1,
            None => 0,
        };
        self.selected = Some(self.rows[i]);
        self.ensure_visible(self.rows[i]);
        self.refresh();
    }

    fn switch_tab(&mut self, scope: Scope) {
        if scope == self.tab {
            return;
        }
        if self.draft.is_some() {
            self.message = Some(("Apply or cancel the edit first.".into(), Tone::Quiet));
            return self.refresh();
        }
        self.tab = scope;
        self.selected = None;
        self.scroll = 0;
        self.focus = Focus::Filter;
        self.refilter();
    }

    fn delete(&mut self, index: usize) {
        if self.draft.is_some() || index >= self.scope().vars.len() {
            return;
        }
        self.scope_mut().vars.remove(index);
        self.selected = self
            .selected
            .filter(|&s| s != index)
            .map(|s| if s > index { s - 1 } else { s });
        self.changed();
    }

    fn open_draft(&mut self, index: Option<usize>) {
        let var = index.and_then(|i| self.scope().vars.get(i)).cloned();
        let (name, kind, value) = match &var {
            Some(v) => (v.name.as_str(), v.kind, v.value.as_str()),
            None => ("", Kind::Sz, ""),
        };
        let revealed = var.as_ref().is_some_and(|v| self.is_revealed(&v.name));
        // A hidden value opens as text, masked: the list editor would show its entries.
        let hidden = self.mask_on() && !revealed && secrets::is_secret(name, value);
        let body = if var.is_some() && !hidden && model::is_path_like(name, value) {
            Body::List(ListDraft::new(value))
        } else {
            Body::Text(TextField::with(value))
        };
        self.draft = Some(Draft {
            index,
            name: TextField::with(name),
            kind,
            kind_auto: var.is_none(),
            body,
            error: None,
            revealed,
        });
        self.focus = if var.is_none() { Focus::Name } else { Focus::Value };
        if let Some(i) = index {
            self.selected = Some(i);
        }
        self.clamp_scroll();
        if let Some(i) = index {
            self.ensure_visible(i);
        }
        self.message = None;
        self.refresh();
    }

    fn close_draft(&mut self) {
        self.draft = None;
        self.focus = Focus::Filter;
        self.clamp_scroll();
        self.refresh();
    }

    /// Text field to list editor and back; both keep the value exactly.
    fn switch_body(&mut self) {
        if self.draft.as_ref().is_some_and(|d| self.draft_masked(d)) {
            return; // the list editor cannot hide entries: show the value first
        }
        let Some(d) = &mut self.draft else { return };
        let value = d.value();
        d.body = match d.body {
            Body::Text(_) => Body::List(ListDraft::new(&value)),
            Body::List(_) => Body::Text(TextField::with(&value)),
        };
        if self.focus == Focus::Value || self.focus == Focus::Filter {
            self.focus = Focus::Value;
        }
        self.clamp_scroll();
        self.refresh();
    }

    fn toggle_kind(&mut self) {
        if let Some(d) = &mut self.draft {
            d.kind = match d.kind {
                Kind::Sz => Kind::Expand,
                Kind::Expand => Kind::Sz,
            };
            d.kind_auto = false;
            self.refresh();
        }
    }

    fn tool(&mut self, tool: Tool) {
        let Some(d) = &mut self.draft else { return };
        let Body::List(l) = &mut d.body else { return };
        match tool {
            Tool::Add => l.add(),
            Tool::Remove => l.remove(),
            Tool::Up => l.move_by(-1),
            Tool::Down => l.move_by(1),
            Tool::Duplicates => {
                let flags = l.duplicate.clone();
                l.keep_unflagged(flags);
            }
            Tool::Missing => {
                let flags = l.missing.clone();
                l.keep_unflagged(flags);
            }
            Tool::Blank => l.remove_blank(),
        }
        d.value_changed();
        if tool == Tool::Add {
            self.focus = Focus::Value;
        }
        self.clamp_scroll();
        self.ensure_entry_visible();
        self.refresh();
    }

    fn apply_draft(&mut self) {
        let tab = self.tab;
        let scope = &self.scopes[scope_index(tab)];
        let Some(d) = &self.draft else { return };
        let name = d.name.text.trim().to_string();
        let taken = scope
            .vars
            .iter()
            .enumerate()
            .filter(|(i, _)| Some(*i) != d.index)
            .map(|(_, v)| v.name.as_str())
            .chain(scope.loaded.others.iter().map(String::as_str));
        if let Err(e) = model::check_name(&name, taken) {
            if let Some(d) = &mut self.draft {
                d.error = Some(e);
                self.focus = Focus::Name;
            }
            return self.refresh();
        }
        let var = Var {
            name,
            kind: d.kind,
            value: d.value(),
        };
        let index = d.index;
        let vars = &mut self.scopes[scope_index(tab)].vars;
        let index = match index {
            Some(i) => {
                vars[i] = var;
                i
            }
            None => {
                vars.push(var);
                // Show the new variable even if the filter would hide it.
                self.filter.clear();
                vars.len() - 1
            }
        };
        self.draft = None;
        self.focus = Focus::Filter;
        self.selected = Some(index);
        self.changed();
        self.ensure_visible(index);
    }

    /// Re-reads both scopes, dropping unsaved changes.
    fn revert(&mut self) {
        self.scopes = [ScopeState::load(Scope::User), ScopeState::load(Scope::System)];
        self.draft = None;
        self.focus = Focus::Filter;
        self.selected = None;
        self.changed();
        self.message = Some(("Reloaded from the registry.".into(), Tone::Quiet));
        self.refresh();
    }

    /// After a successful save of `scope`: what the registry holds now becomes both the
    /// reference and the edited copy, keeping the selection by name.
    fn reload_scope(&mut self, scope: Scope) {
        let selected = (scope == self.tab)
            .then(|| self.selected.and_then(|i| self.scope().vars.get(i)))
            .flatten()
            .map(|v| v.name.clone());
        let fresh = ScopeState::load(scope);
        if fresh.error.is_none() {
            self.scopes[scope_index(scope)] = fresh;
        } else {
            // Unreadable right after writing: assume what was written.
            let st = &mut self.scopes[scope_index(scope)];
            st.loaded.vars = st.vars.clone();
        }
        if let Some(name) = selected {
            self.selected = self.scope().vars.iter().position(|v| v.name == name);
        }
    }

    fn save(&mut self) {
        if self.saving || !self.dirty {
            return;
        }
        if self.draft.is_some() {
            self.message = Some(("Apply or cancel the edit first.".into(), Tone::Quiet));
            return self.refresh();
        }
        let user = self.scopes[0].changes();
        let system = self.scopes[1].changes();
        // Somebody else (an installer, the Windows dialog) changed the registry meanwhile?
        if !self.overwrite {
            for (scope, changes) in [(Scope::User, &user), (Scope::System, &system)] {
                if changes.is_empty() {
                    continue;
                }
                let st = &self.scopes[scope_index(scope)];
                if store::read(scope).is_ok_and(|now| now != st.loaded) {
                    self.overwrite = true;
                    self.message = Some((
                        format!(
                            "The {} variables changed in the registry since they were read: Save \
                             again to write your changes anyway, or Revert to load the new ones.",
                            scope_label(scope).to_lowercase()
                        ),
                        Tone::Warn,
                    ));
                    return self.refresh();
                }
            }
        }
        self.overwrite = false;
        let user_saved = !user.is_empty();
        if user_saved {
            if let Err(e) = store::write(Scope::User, &user) {
                // Some values may have been written: compare against what is there now.
                if let Ok(now) = store::read(Scope::User) {
                    self.scopes[0].loaded = now;
                }
                self.changed();
                self.message = Some((format!("User variables not saved: {e}"), Tone::Error));
                return self.refresh();
            }
            self.reload_scope(Scope::User);
        }
        if system.is_empty() {
            store::broadcast_async();
            self.changed();
            self.message = Some(save_message(true, None));
            return self.refresh();
        }
        if self.elevated {
            let result = store::write(Scope::System, &system);
            store::broadcast_async();
            match result {
                Ok(()) => {
                    self.reload_scope(Scope::System);
                    self.changed();
                    self.message = Some(save_message(user_saved, None));
                }
                Err(e) => {
                    if let Ok(now) = store::read(Scope::System) {
                        self.scopes[1].loaded = now;
                    }
                    self.changed();
                    let prefix = if user_saved {
                        "User variables saved; system variables not saved"
                    } else {
                        "System variables not saved"
                    };
                    self.message = Some((format!("{prefix}: {e}"), Tone::Error));
                }
            }
            return self.refresh();
        }
        let temp = match store::write_temp(&system) {
            Ok(p) => p,
            Err(e) => {
                if user_saved {
                    store::broadcast_async();
                }
                self.changed();
                self.message = Some((
                    format!("System variables not saved: cannot write a temporary file ({e})."),
                    Tone::Error,
                ));
                return self.refresh();
            }
        };
        self.changed();
        self.saving = true;
        let hwnd = self.hwnd.0 as isize;
        std::thread::spawn(move || {
            let code = run_elevated_helper(hwnd, HELPER_FLAG, &temp);
            let _ = std::fs::remove_file(&temp);
            // On success the helper broadcast already; otherwise the User part still
            // needs announcing.
            if code != store::EXIT_OK && user_saved {
                store::broadcast();
            }
            unsafe {
                // Fails harmlessly if the window was closed meanwhile.
                let _ = PostMessageW(
                    Some(HWND(hwnd as *mut _)),
                    WM_APP_SAVED,
                    WPARAM(code as usize),
                    LPARAM(user_saved as isize),
                );
            }
        });
        self.refresh();
    }

    fn saved(&mut self, code: u32, user_saved: bool) {
        self.saving = false;
        if code == store::EXIT_OK {
            self.reload_scope(Scope::System);
        } else if let Ok(now) = store::read(Scope::System) {
            // A partial write leaves some values changed: compare against them.
            self.scopes[1].loaded = now;
        }
        self.changed();
        self.message = Some(save_message(user_saved, Some(code)));
        self.refresh();
    }

    fn try_close(&mut self) {
        if self.saving {
            return;
        }
        if self.dirty || self.draft.is_some() {
            let answer = unsafe {
                MessageBoxW(
                    Some(self.hwnd),
                    &HSTRING::from("Discard the unsaved changes to the environment variables?"),
                    &HSTRING::from(TITLE),
                    MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
                )
            };
            if answer != IDYES {
                return;
            }
        }
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }

    // Geometry ------------------------------------------------------------

    fn client(&self) -> RECT {
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut rc);
        }
        rc
    }

    fn list_mode(&self) -> bool {
        self.draft.as_ref().is_some_and(Draft::is_list)
    }

    fn tab_rect(&self, scope: Scope) -> RECT {
        let top = self.s(TOOLBAR_TOP);
        let left = self.s(MARGIN) + scope_index(scope) as i32 * self.s(TAB_W);
        RECT {
            left,
            top,
            right: left + self.s(TAB_W),
            bottom: top + self.s(CONTROL_H),
        }
    }

    fn new_rect(&self) -> RECT {
        let rc = self.client();
        let top = self.s(TOOLBAR_TOP);
        RECT {
            left: rc.right - self.s(MARGIN) - self.s(NEW_W),
            top,
            right: rc.right - self.s(MARGIN),
            bottom: top + self.s(CONTROL_H),
        }
    }

    fn filter_rect(&self) -> RECT {
        let top = self.s(TOOLBAR_TOP);
        RECT {
            left: self.tab_rect(Scope::System).right + self.s(16),
            top,
            right: self.new_rect().left - self.s(10),
            bottom: top + self.s(CONTROL_H),
        }
    }

    /// "Show secrets", at the right end of the column headings.
    fn show_secrets_rect(&self) -> RECT {
        let right = self.client().right - self.s(MARGIN);
        RECT {
            left: right - self.s(SHOW_SECRETS_W),
            top: self.s(COLUMNS_TOP),
            right,
            bottom: self.s(LIST_TOP),
        }
    }

    fn footer_top(&self) -> i32 {
        self.client().bottom - self.s(FOOTER)
    }

    fn list_bottom(&self) -> i32 {
        let panel = if self.draft.is_some() { self.s(PANEL_H) } else { 0 };
        self.footer_top() - panel
    }

    fn visible_rows(&self) -> usize {
        ((self.list_bottom() - self.s(LIST_TOP)) / self.s(ROW_H)).max(1) as usize
    }

    fn row_rect(&self, v: usize) -> RECT {
        let top = self.s(LIST_TOP) + v as i32 * self.s(ROW_H);
        RECT {
            left: self.s(MARGIN),
            top,
            right: self.client().right - self.s(MARGIN),
            bottom: top + self.s(ROW_H) - self.s(2),
        }
    }

    fn columns(&self, row: RECT) -> Columns {
        let (top, bottom) = (row.top, row.bottom);
        let span = |left: i32, right: i32| RECT {
            left,
            top,
            right,
            bottom,
        };
        let name_left = row.left + self.s(22);
        let value_left = row.left + self.s(NAME_COL);
        let actions = row.right - self.s(ACTIONS_W);
        let button = self.s(32);
        let delete = row.right - self.s(4) - button;
        let edit = delete - button;
        let eye = edit - button;
        Columns {
            dot: span(row.left + self.s(6), name_left),
            name: span(name_left, value_left - self.s(12)),
            value: span(value_left, actions),
            warn: span(actions, eye),
            eye: span(eye, eye + button),
            edit: span(edit, edit + button),
            delete: span(delete, delete + button),
        }
    }

    fn panel_rects(&self) -> PanelRects {
        let rc = self.client();
        let m = self.s(MARGIN);
        let gap = self.s(10);
        let top = self.list_bottom() + self.s(30);
        let bottom = top + self.s(CONTROL_H);
        let width = rc.right - 2 * m;
        let name = RECT {
            left: m,
            top,
            right: m + self.s(NAME_COL - 20).min(width / 3),
            bottom,
        };
        let eye_w = self.s(CONTROL_H);
        let secret = self.draft.as_ref().is_some_and(|d| self.draft_secret(d));
        let value = RECT {
            left: name.right + gap,
            top,
            right: rc.right - m - if secret { eye_w + self.s(4) } else { 0 },
            bottom,
        };
        let eye = secret.then_some(RECT {
            left: rc.right - m - eye_w,
            top,
            right: rc.right - m,
            bottom,
        });
        let btop = bottom + self.s(10);
        let bbottom = btop + self.s(CONTROL_H - 4);
        let apply = RECT {
            left: rc.right - m - self.s(90),
            top: btop,
            right: rc.right - m,
            bottom: bbottom,
        };
        let cancel = RECT {
            left: apply.left - gap - self.s(90),
            right: apply.left - gap,
            ..apply
        };
        let kind = RECT {
            left: m,
            top: btop,
            right: m + self.s(190),
            bottom: bbottom,
        };
        let switch = RECT {
            left: kind.right + gap,
            top: btop,
            right: kind.right + gap + self.s(110),
            bottom: bbottom,
        };
        PanelRects {
            name,
            value,
            eye,
            kind,
            switch,
            cancel,
            apply,
        }
    }

    fn editor_rects(&self) -> EditorRects {
        let rc = self.client();
        let m = self.s(MARGIN);
        let gap = self.s(10);
        let top = self.s(TOOLBAR_TOP);
        let bottom = top + self.s(CONTROL_H);
        let name = RECT {
            left: m,
            top,
            right: m + self.s(NAME_COL + 20),
            bottom,
        };
        let kind = RECT {
            left: name.right + self.s(16),
            top,
            right: name.right + self.s(16 + 190),
            bottom,
        };
        let switch = RECT {
            left: rc.right - m - self.s(SIDE_W),
            top,
            right: rc.right - m,
            bottom,
        };
        let side_left = rc.right - m - self.s(SIDE_W);
        let footer = self.footer_top();
        let btop = footer - self.s(10 + CONTROL_H - 4);
        let apply = RECT {
            left: rc.right - m - self.s(90),
            top: btop,
            right: rc.right - m,
            bottom: btop + self.s(CONTROL_H - 4),
        };
        let cancel = RECT {
            left: apply.left - gap - self.s(90),
            right: apply.left - gap,
            ..apply
        };
        let field_top = btop - self.s(10 + CONTROL_H);
        let field = RECT {
            left: m,
            top: field_top,
            right: side_left - self.s(12),
            bottom: field_top + self.s(CONTROL_H),
        };
        let entries = RECT {
            left: m,
            top: self.s(ENTRIES_TOP),
            right: side_left - self.s(12),
            bottom: (field_top - self.s(26)).max(self.s(ENTRIES_TOP) + self.s(ENTRY_H)),
        };
        let mut tools = [RECT::default(); 7];
        let mut y = self.s(ENTRIES_TOP);
        for (i, r) in tools.iter_mut().enumerate() {
            if i == 4 {
                y += self.s(12); // the clean-up helpers, apart
            }
            *r = RECT {
                left: side_left,
                top: y,
                right: rc.right - m,
                bottom: y + self.s(TOOL_H),
            };
            y += self.s(TOOL_H + 4);
        }
        EditorRects {
            name,
            kind,
            switch,
            entries,
            tools,
            field,
            cancel,
            apply,
        }
    }

    fn visible_entries(&self) -> usize {
        if !self.list_mode() {
            return 1;
        }
        let r = self.editor_rects().entries;
        ((r.bottom - r.top) / self.s(ENTRY_H)).max(1) as usize
    }

    fn footer_rects(&self) -> (RECT, RECT, RECT) {
        let rc = self.client();
        let m = self.s(MARGIN);
        let top = self.footer_top() + (self.s(FOOTER) - self.s(CONTROL_H)) / 2;
        let bottom = top + self.s(CONTROL_H);
        let save = RECT {
            left: rc.right - m - self.s(BUTTON_W),
            top,
            right: rc.right - m,
            bottom,
        };
        let revert = RECT {
            left: save.left - self.s(10) - self.s(BUTTON_W),
            right: save.left - self.s(10),
            ..save
        };
        let status = RECT {
            left: m,
            top,
            right: revert.left - self.s(16),
            bottom,
        };
        (status, revert, save)
    }

    fn hit(&self, pt: POINT) -> Hit {
        let inside = |r: RECT| crate::ui::contains(&r, pt.x, pt.y);
        let (_, revert, save) = self.footer_rects();
        if inside(save) {
            return Hit::Save;
        }
        if inside(revert) {
            return Hit::Revert;
        }
        if self.list_mode() {
            let e = self.editor_rects();
            for (r, hit) in [
                (e.name, Hit::Name),
                (e.kind, Hit::Kind),
                (e.switch, Hit::SwitchBody),
                (e.field, Hit::EntryField),
                (e.cancel, Hit::Cancel),
                (e.apply, Hit::Apply),
            ] {
                if inside(r) {
                    return hit;
                }
            }
            if let Some(i) = e.tools.iter().position(|&r| inside(r)) {
                return Hit::Tool(TOOLS[i].0);
            }
            if inside(e.entries) {
                if let Some(Body::List(l)) = self.draft.as_ref().map(|d| &d.body) {
                    let v = ((pt.y - e.entries.top) / self.s(ENTRY_H)) as usize;
                    let i = l.scroll + v;
                    if v < self.visible_entries() && i < l.entries.len() {
                        return Hit::Entry(i);
                    }
                }
            }
            return Hit::None;
        }
        for scope in [Scope::User, Scope::System] {
            if inside(self.tab_rect(scope)) {
                return Hit::Tab(scope);
            }
        }
        if inside(self.new_rect()) {
            return Hit::New;
        }
        if inside(self.filter_rect()) {
            return Hit::Filter;
        }
        if self.any_secret() && inside(self.show_secrets_rect()) {
            return Hit::ShowSecrets;
        }
        if self.draft.is_some() {
            let p = self.panel_rects();
            if p.eye.is_some_and(inside) {
                return Hit::RevealField;
            }
            for (r, hit) in [
                (p.name, Hit::Name),
                (p.value, Hit::Value),
                (p.kind, Hit::Kind),
                (p.switch, Hit::SwitchBody),
                (p.cancel, Hit::Cancel),
                (p.apply, Hit::Apply),
            ] {
                if inside(r) {
                    return hit;
                }
            }
        }
        if pt.y < self.list_bottom() {
            for v in 0..self.visible_rows() {
                let Some(&index) = self.rows.get(self.scroll + v) else {
                    break;
                };
                let row = self.row_rect(v);
                if !inside(row) {
                    continue;
                }
                let c = self.columns(row);
                let secret = self.scope().vars.get(index).is_some_and(|v| self.row_secret(v));
                return if secret && inside(c.eye) {
                    Hit::Reveal(index)
                } else if inside(c.edit) {
                    Hit::Edit(index)
                } else if inside(c.delete) {
                    Hit::Delete(index)
                } else {
                    Hit::Row(index)
                };
            }
        }
        Hit::None
    }

    /// Caret position in `field` for a click at `x`, given the field's rectangle.
    fn caret_at(&self, field: &TextField, r: RECT, x: i32) -> usize {
        unsafe {
            let dc = GetDC(Some(self.hwnd));
            let inner_w = r.right - r.left - 2 * self.s(10);
            let start = view_start(dc, self.fonts.body, field, inner_w);
            let left = r.left + self.s(10);
            // Widths grow with the prefix: binary search the boundary nearest to `x`.
            let bounds: Vec<usize> = field.text[start..]
                .char_indices()
                .map(|(i, _)| start + i)
                .chain(std::iter::once(field.text.len()))
                .collect();
            let px = |i: usize| left + text_width(dc, self.fonts.body, &field.text[start..i]);
            let k = bounds.partition_point(|&i| px(i) < x);
            let best = match (k.checked_sub(1).map(|j| bounds[j]), bounds.get(k)) {
                (Some(a), Some(&b)) => {
                    if (x - px(a)).abs() <= (px(b) - x).abs() {
                        a
                    } else {
                        b
                    }
                }
                (Some(a), None) => a,
                (None, Some(&b)) => b,
                (None, None) => start,
            };
            ReleaseDC(Some(self.hwnd), dc);
            best
        }
    }

    fn name_rect(&self) -> RECT {
        if self.list_mode() {
            self.editor_rects().name
        } else {
            self.panel_rects().name
        }
    }

    fn value_rect(&self) -> RECT {
        if self.list_mode() {
            self.editor_rects().field
        } else {
            self.panel_rects().value
        }
    }

    fn click(&mut self, pt: POINT) {
        let hit = self.hit(pt);
        let busy = self.saving;
        match hit {
            Hit::Filter => {
                self.focus = Focus::Filter;
                self.filter.caret = self.caret_at(&self.filter, self.filter_rect(), pt.x);
                self.refresh();
            }
            Hit::Name => {
                let r = self.name_rect();
                let caret = self.draft.as_ref().map(|d| self.caret_at(&d.name, r, pt.x));
                if let (Some(c), Some(d)) = (caret, &mut self.draft) {
                    d.name.caret = c;
                }
                self.focus = Focus::Name;
                self.refresh();
            }
            Hit::Value | Hit::EntryField => {
                let r = self.value_rect();
                let masked = self.draft.as_ref().is_some_and(|d| self.draft_masked(d));
                let caret = self.draft.as_ref().map(|d| match &d.body {
                    Body::Text(f) if masked => unmask_caret(f, self.caret_at(&masked_field(f), r, pt.x)),
                    Body::Text(f) => self.caret_at(f, r, pt.x),
                    Body::List(l) => self.caret_at(&l.field, r, pt.x),
                });
                if let (Some(c), Some(d)) = (caret, &mut self.draft) {
                    match &mut d.body {
                        Body::Text(f) => f.caret = c,
                        Body::List(l) => l.field.caret = c,
                    }
                }
                self.focus = Focus::Value;
                self.refresh();
            }
            Hit::Row(index) => {
                self.selected = Some(index);
                self.refresh();
            }
            Hit::Entry(i) => {
                if let Some(Body::List(l)) = self.draft.as_mut().map(|d| &mut d.body) {
                    l.select(Some(i));
                }
                self.focus = Focus::Value;
                self.refresh();
            }
            Hit::Tab(scope) => self.switch_tab(scope),
            Hit::Cancel => self.close_draft(),
            Hit::Kind => self.toggle_kind(),
            Hit::SwitchBody => self.switch_body(),
            Hit::Tool(t) => self.tool(t),
            Hit::ShowSecrets => self.toggle_show_secrets(),
            Hit::Reveal(index) => self.toggle_reveal(index),
            Hit::RevealField => self.toggle_field_reveal(),
            _ if busy => {}
            Hit::New => self.open_draft(None),
            Hit::Edit(index) => self.open_draft(Some(index)),
            Hit::Delete(index) => self.delete(index),
            Hit::Apply => self.apply_draft(),
            Hit::Revert if self.dirty || self.overwrite => self.revert(),
            Hit::Save => self.save(),
            Hit::Revert | Hit::None => {}
        }
    }

    fn escape(&mut self) {
        if self.draft.is_some() {
            self.close_draft();
        } else if !self.filter.text.is_empty() {
            self.filter.clear();
            self.refilter();
        } else {
            self.try_close();
        }
    }

    fn key_down(&mut self, vk: VIRTUAL_KEY) {
        let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
        let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
        let list = self.list_mode();
        let page = if list {
            self.visible_entries()
        } else {
            self.visible_rows()
        } as isize;
        match vk {
            VK_ESCAPE => self.escape(),
            VK_RETURN if !self.saving => match self.focus {
                Focus::Name | Focus::Value => self.apply_draft(),
                Focus::Filter => {
                    if let (Some(i), None) = (self.selected, &self.draft) {
                        self.open_draft(Some(i));
                    }
                }
            },
            VK_TAB if ctrl => {
                let other = match self.tab {
                    Scope::User => Scope::System,
                    Scope::System => Scope::User,
                };
                self.switch_tab(other);
            }
            VK_TAB => {
                self.focus = match (self.focus, self.draft.is_some(), shift) {
                    (_, false, _) => Focus::Filter,
                    (Focus::Name, true, _) => Focus::Value,
                    (Focus::Value, true, _) if list => Focus::Name,
                    (Focus::Value, true, false) => Focus::Filter,
                    (Focus::Value, true, true) => Focus::Name,
                    (Focus::Filter, true, false) => Focus::Name,
                    (Focus::Filter, true, true) => Focus::Value,
                };
                self.refresh();
            }
            VK_UP if ctrl && list => self.tool(Tool::Up),
            VK_DOWN if ctrl && list => self.tool(Tool::Down),
            VK_UP => self.move_selection(-1),
            VK_DOWN => self.move_selection(1),
            VK_PRIOR => self.move_selection(-page),
            VK_NEXT => self.move_selection(page),
            v if ctrl && v.0 == b'S' as u16 => self.save(),
            v if ctrl && v.0 == b'N' as u16 && list => self.tool(Tool::Add),
            v if ctrl && v.0 == b'N' as u16 && !self.saving && self.draft.is_none() => self.open_draft(None),
            _ => {
                let focus = self.focus;
                let used = match (focus, &mut self.draft) {
                    (Focus::Filter, _) => self.filter.key(vk),
                    (Focus::Name, Some(d)) => d.name.key(vk),
                    (Focus::Value, Some(d)) => {
                        let used = match &mut d.body {
                            Body::Text(f) => f.key(vk),
                            Body::List(l) => {
                                let used = l.field.key(vk);
                                if used && vk == VK_DELETE {
                                    l.edited();
                                }
                                used
                            }
                        };
                        if used && vk == VK_DELETE {
                            d.value_changed();
                        }
                        used
                    }
                    _ => false,
                };
                if used {
                    if focus == Focus::Filter && vk == VK_DELETE {
                        self.refilter();
                    }
                    if focus == Focus::Name {
                        if let Some(d) = &mut self.draft {
                            d.error = None;
                        }
                    }
                    self.refresh();
                }
            }
        }
    }

    fn type_char(&mut self, unit: u16) {
        let pasted = if unit == 0x16 {
            clipboard_text(self.hwnd)
        } else {
            None
        };
        let edit = |f: &mut TextField| match &pasted {
            Some(text) => {
                f.insert(text);
                true
            }
            None => f.type_unit(unit),
        };
        match (self.focus, &mut self.draft) {
            (Focus::Filter, _) => {
                if edit(&mut self.filter) {
                    self.refilter();
                }
            }
            (Focus::Name, Some(d)) => {
                if edit(&mut d.name) {
                    d.error = None;
                    self.refresh();
                }
            }
            (Focus::Value, Some(d)) => {
                let changed = match &mut d.body {
                    Body::Text(f) => edit(f),
                    Body::List(l) => {
                        let changed = edit(&mut l.field);
                        if changed {
                            l.edited();
                        }
                        changed
                    }
                };
                if changed {
                    d.value_changed();
                    self.ensure_entry_visible();
                    self.refresh();
                }
            }
            _ => {}
        }
    }

    // Painting ------------------------------------------------------------

    fn button(&self, dc: HDC, r: RECT, label: &str, hovered: bool, primary: bool, enabled: bool) {
        let t = crate::ui::theme();
        let (bg, fg) = match (enabled, primary, hovered) {
            (false, _, _) => (t.card, t.subtle),
            (true, true, _) => (t.accent, t.accent_text),
            (true, false, true) => (t.chip_hover, t.text),
            (true, false, false) => (t.chip, t.text),
        };
        round_rect(dc, r, self.s(5), bg, None);
        draw_text(dc, self.fonts.body, fg, label, r, DT_CENTER | DT_VCENTER);
    }

    fn draw_field(&self, dc: HDC, r: RECT, field: &TextField, placeholder: &str, focused: bool) {
        let t = crate::ui::theme();
        round_rect(
            dc,
            r,
            self.s(5),
            t.chip,
            Some(if focused { t.accent } else { t.chip }),
        );
        let inner = RECT {
            left: r.left + self.s(10),
            right: r.right - self.s(10),
            ..r
        };
        let caret_x = if field.text.is_empty() {
            draw_text(
                dc,
                self.fonts.body,
                t.subtle,
                placeholder,
                inner,
                DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
            );
            inner.left
        } else {
            let start = view_start(dc, self.fonts.body, field, inner.right - inner.left);
            draw_text(
                dc,
                self.fonts.body,
                t.text,
                &field.text[start..],
                inner,
                DT_LEFT | DT_VCENTER,
            );
            inner.left + text_width(dc, self.fonts.body, &field.text[start..field.caret])
        };
        if focused {
            let mid = (r.top + r.bottom) / 2;
            fill(
                dc,
                RECT {
                    left: caret_x,
                    top: mid - self.s(8),
                    right: caret_x + self.s(1).max(1),
                    bottom: mid + self.s(8),
                },
                t.accent,
            );
        }
    }

    /// A checkbox and its label.
    fn draw_check(&self, dc: HDC, r: RECT, label: &str, on: bool, hovered: bool) {
        let t = crate::ui::theme();
        let mid = (r.top + r.bottom) / 2;
        let half = self.s(9);
        let b = RECT {
            left: r.left,
            top: mid - half,
            right: r.left + 2 * half,
            bottom: mid + half,
        };
        if on {
            round_rect(dc, b, self.s(4), t.accent, None);
            draw_text(
                dc,
                self.fonts.glyph,
                t.accent_text,
                "\u{E73E}", // CheckMark
                b,
                DT_CENTER | DT_VCENTER,
            );
        } else {
            round_rect(
                dc,
                b,
                self.s(4),
                t.chip,
                Some(if hovered { t.text } else { t.subtle }),
            );
        }
        draw_text(
            dc,
            self.fonts.body,
            t.text,
            label,
            RECT {
                left: b.right + self.s(8),
                ..r
            },
            DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
        );
    }

    /// A small rounded tag ("expand", "missing"), right after `left`; returns its right edge.
    fn draw_tag(
        &self,
        dc: HDC,
        left: i32,
        mid: i32,
        text: &str,
        color: windows::Win32::Foundation::COLORREF,
    ) -> i32 {
        let t = crate::ui::theme();
        let w = text_width(dc, self.fonts.small, text) + self.s(12);
        let r = RECT {
            left,
            top: mid - self.s(9),
            right: left + w,
            bottom: mid + self.s(9),
        };
        round_rect(dc, r, self.s(4), t.chip, None);
        draw_text(dc, self.fonts.small, color, text, r, DT_CENTER | DT_VCENTER);
        r.right
    }

    /// What is worth knowing about the variable under the mouse or selected.
    fn status(&self) -> (String, Tone) {
        if self.saving {
            return ("Saving: waiting for administrator approval…".into(), Tone::Quiet);
        }
        if let Some(m) = &self.message {
            return m.clone();
        }
        if let Some(e) = &self.scope().error {
            return (e.clone(), Tone::Error);
        }
        let focus = match self.hover {
            Hit::Row(i) | Hit::Edit(i) | Hit::Delete(i) => Some(i),
            _ => self.selected,
        };
        if self.draft.is_none() {
            if let Some(v) = focus.and_then(|i| self.scope().vars.get(i)) {
                if let Some(w) = model::warning(&v.name, &v.value) {
                    return (w.message().into(), Tone::Warn);
                }
            }
        }
        if self.tab == Scope::System && !self.elevated && self.scope_dirty(Scope::System) {
            return (
                "Saving system variables asks for administrator approval.".into(),
                Tone::Quiet,
            );
        }
        (String::new(), Tone::Quiet)
    }

    fn paint(&self) {
        let t = crate::ui::theme();
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(self.hwnd, &mut ps);
            let rc = self.client();
            let dc = CreateCompatibleDC(Some(hdc));
            let bmp = CreateCompatibleBitmap(hdc, rc.right, rc.bottom);
            let old = SelectObject(dc, bmp.into());
            fill(dc, rc, t.bg);
            SetBkMode(dc, TRANSPARENT);
            self.paint_header(dc, rc);
            if self.list_mode() {
                self.paint_list_editor(dc);
            } else {
                self.paint_toolbar(dc, rc);
                self.paint_rows(dc, rc);
                self.paint_panel(dc, rc);
            }
            self.paint_footer(dc);
            let _ = BitBlt(hdc, 0, 0, rc.right, rc.bottom, Some(dc), 0, 0, SRCCOPY);
            SelectObject(dc, old);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(dc);
            let _ = EndPaint(self.hwnd, &ps);
        }
    }

    fn paint_header(&self, dc: HDC, rc: RECT) {
        let t = crate::ui::theme();
        let m = self.s(MARGIN);
        let title = RECT {
            left: m,
            top: self.s(12),
            right: rc.right - m,
            bottom: self.s(42),
        };
        draw_text(dc, self.fonts.title, t.text, TITLE, title, DT_LEFT | DT_VCENTER);
        if self.dirty {
            draw_text(
                dc,
                self.fonts.body,
                warn_color(&t),
                "\u{25CF}  Unsaved changes",
                title,
                DT_RIGHT | DT_VCENTER,
            );
        }
        let line = RECT {
            left: m,
            top: self.s(42),
            right: rc.right - m,
            bottom: self.s(60),
        };
        let st = self.scope();
        let mut right = match st.vars.len() {
            1 => "1 variable".to_string(),
            n => format!("{n} variables"),
        };
        if self.tab == Scope::System && !self.elevated {
            right.push_str("  ·  admin rights to save");
        }
        let right_w = text_width(dc, self.fonts.small, &right);
        draw_text(
            dc,
            self.fonts.small,
            t.subtle,
            &right,
            line,
            DT_RIGHT | DT_VCENTER,
        );
        let left = match &self.draft {
            Some(d) if d.is_list() => format!(
                "Editing {} ({})  ·  {}",
                if d.name.text.is_empty() {
                    "new variable"
                } else {
                    &d.name.text
                },
                scope_label(self.tab),
                store::key_path(self.tab)
            ),
            _ => store::key_path(self.tab).to_string(),
        };
        draw_text(
            dc,
            self.fonts.small,
            t.subtle,
            &left,
            RECT {
                right: line.right - right_w - self.s(16),
                ..line
            },
            DT_LEFT | DT_VCENTER | DT_PATH_ELLIPSIS,
        );
    }

    fn paint_toolbar(&self, dc: HDC, rc: RECT) {
        let t = crate::ui::theme();
        let m = self.s(MARGIN);
        // Segmented User / System switch.
        let both = RECT {
            left: self.tab_rect(Scope::User).left,
            right: self.tab_rect(Scope::System).right,
            ..self.tab_rect(Scope::User)
        };
        round_rect(dc, both, self.s(5), t.chip, None);
        for scope in [Scope::User, Scope::System] {
            let r = self.tab_rect(scope);
            let label = if self.scope_dirty(scope) {
                format!("{} \u{2022}", scope_label(scope))
            } else {
                scope_label(scope).to_string()
            };
            let fg = if scope == self.tab {
                let pad = self.s(3);
                round_rect(
                    dc,
                    RECT {
                        left: r.left + pad,
                        top: r.top + pad,
                        right: r.right - pad,
                        bottom: r.bottom - pad,
                    },
                    self.s(4),
                    t.accent,
                    None,
                );
                t.accent_text
            } else if self.hover == Hit::Tab(scope) && self.draft.is_none() {
                t.text
            } else {
                t.subtle
            };
            draw_text(dc, self.fonts.body, fg, &label, r, DT_CENTER | DT_VCENTER);
        }
        self.draw_field(
            dc,
            self.filter_rect(),
            &self.filter,
            "Filter by name or value",
            self.focus == Focus::Filter,
        );
        self.button(
            dc,
            self.new_rect(),
            "New variable",
            self.hover == Hit::New,
            false,
            !self.saving && self.draft.is_none(),
        );
        let c = self.columns(RECT {
            left: m,
            top: self.s(COLUMNS_TOP),
            right: rc.right - m,
            bottom: self.s(LIST_TOP),
        });
        draw_text(
            dc,
            self.fonts.small,
            t.subtle,
            "Name",
            c.name,
            DT_LEFT | DT_VCENTER,
        );
        draw_text(
            dc,
            self.fonts.small,
            t.subtle,
            "Value",
            c.value,
            DT_LEFT | DT_VCENTER,
        );
        if self.any_secret() {
            self.draw_check(
                dc,
                self.show_secrets_rect(),
                "Show secrets",
                self.show_secrets,
                self.hover == Hit::ShowSecrets,
            );
        }
    }

    /// A glyph button: a rounded highlight under the mouse, then the glyph.
    fn icon_button(&self, dc: HDC, r: RECT, glyph: &str, hovered: bool) {
        let t = crate::ui::theme();
        if hovered {
            let pad = self.s(6);
            round_rect(
                dc,
                RECT {
                    left: r.left + pad,
                    top: r.top + pad,
                    right: r.right - pad,
                    bottom: r.bottom - pad,
                },
                self.s(4),
                t.chip_hover,
                None,
            );
        }
        let color = if hovered { t.text } else { t.subtle };
        draw_text(dc, self.fonts.glyph, color, glyph, r, DT_CENTER | DT_VCENTER);
    }

    fn paint_rows(&self, dc: HDC, rc: RECT) {
        let t = crate::ui::theme();
        let m = self.s(MARGIN);
        let st = self.scope();
        if self.rows.is_empty() {
            let text = if st.error.is_some() {
                "These variables could not be read."
            } else if st.vars.is_empty() {
                "No variables yet: \"New variable\" adds one."
            } else {
                "No variable matches the filter."
            };
            let r = self.row_rect(0);
            round_rect(dc, r, self.s(6), t.card, None);
            draw_text(
                dc,
                self.fonts.body,
                t.subtle,
                text,
                RECT {
                    left: r.left + self.s(16),
                    right: r.right - self.s(16),
                    ..r
                },
                DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
            );
        }
        let fmt = DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS;
        for v in 0..self.visible_rows() {
            let Some(&index) = self.rows.get(self.scroll + v) else {
                break;
            };
            let Some(var) = st.vars.get(index) else { continue };
            let r = self.row_rect(v);
            let editing = self.draft.as_ref().is_some_and(|d| d.index == Some(index));
            let bg = if self.selected == Some(index) || editing {
                t.selected
            } else {
                t.card
            };
            round_rect(dc, r, self.s(6), bg, if editing { Some(t.accent) } else { None });
            let c = self.columns(r);
            let line1 = RECT {
                top: r.top + self.s(4),
                bottom: r.top + self.s(24),
                ..r
            };
            let line2 = RECT {
                top: r.top + self.s(23),
                bottom: r.bottom - self.s(3),
                ..r
            };
            let mid2 = (line2.top + line2.bottom) / 2;
            if st.is_modified(var) {
                draw_text(
                    dc,
                    self.fonts.small,
                    t.accent,
                    "\u{25CF}",
                    RECT {
                        left: c.dot.left,
                        right: c.dot.right,
                        ..line1
                    },
                    DT_CENTER | DT_VCENTER,
                );
            }
            draw_text(
                dc,
                self.fonts.body,
                t.text,
                &var.name,
                RECT {
                    left: c.name.left,
                    right: c.name.right,
                    ..line1
                },
                fmt,
            );
            let secret = self.row_secret(var);
            let masked = secret && !self.is_revealed(&var.name);
            let mut tag_left = c.name.left;
            if var.kind == Kind::Expand {
                tag_left = self.draw_tag(dc, tag_left, mid2, "expand", t.subtle) + self.s(6);
            }
            if secret {
                self.draw_tag(dc, tag_left, mid2, "secret", t.subtle);
            }
            let hidden;
            let shown = if masked {
                hidden = secrets::masked(&var.value);
                &hidden
            } else {
                &var.value
            };
            draw_text(
                dc,
                self.fonts.body,
                t.text,
                shown,
                RECT {
                    left: c.value.left,
                    right: c.value.right,
                    ..line1
                },
                fmt,
            );
            // Nothing below a hidden value: the entry count and expansion would leak it.
            let path_like = !masked && model::is_path_like(&var.name, &var.value);
            let mut second = String::new();
            if path_like {
                let n = model::split_list(&var.value)
                    .iter()
                    .filter(|e| !model::is_blank(e))
                    .count();
                second = if n == 1 {
                    "1 entry".into()
                } else {
                    format!("{n} entries")
                };
            }
            if var.kind == Kind::Expand && !masked {
                let expanded = store::expand(&var.value);
                if expanded != var.value {
                    if !second.is_empty() {
                        second.push_str("  ·  ");
                    }
                    second.push_str(&expanded);
                }
            }
            draw_text(
                dc,
                self.fonts.small,
                t.subtle,
                &second,
                RECT {
                    left: c.value.left,
                    right: c.value.right,
                    ..line2
                },
                fmt,
            );
            if model::warning(&var.name, &var.value).is_some() {
                draw_text(
                    dc,
                    self.fonts.glyph,
                    warn_color(&t),
                    "\u{E7BA}", // Warning
                    c.warn,
                    DT_CENTER | DT_VCENTER,
                );
            }
            if secret {
                let glyph = if masked { GLYPH_SHOW } else { GLYPH_HIDE };
                self.icon_button(dc, c.eye, glyph, self.hover == Hit::Reveal(index));
            }
            for (rect, glyph, hit) in [
                (c.edit, "\u{E70F}", Hit::Edit(index)),     // Edit
                (c.delete, "\u{E74D}", Hit::Delete(index)), // Delete
            ] {
                let enabled = !self.saving && (self.draft.is_none() || matches!(hit, Hit::Edit(_)));
                let hovered = self.hover == hit && enabled;
                if hovered {
                    let pad = self.s(6);
                    round_rect(
                        dc,
                        RECT {
                            left: rect.left + pad,
                            top: rect.top + pad,
                            right: rect.right - pad,
                            bottom: rect.bottom - pad,
                        },
                        self.s(4),
                        t.chip_hover,
                        None,
                    );
                }
                let color = match (hovered, hit) {
                    (true, Hit::Delete(_)) => t.danger,
                    (true, _) => t.text,
                    _ => t.subtle,
                };
                draw_text(dc, self.fonts.glyph, color, glyph, rect, DT_CENTER | DT_VCENTER);
            }
        }
        if self.rows.len() > self.visible_rows() {
            let shown = format!(
                "{}–{} of {}",
                self.scroll + 1,
                (self.scroll + self.visible_rows()).min(self.rows.len()),
                self.rows.len()
            );
            let right = if self.any_secret() {
                self.show_secrets_rect().left - self.s(12)
            } else {
                rc.right - m
            };
            draw_text(
                dc,
                self.fonts.small,
                t.subtle,
                &shown,
                RECT {
                    left: m,
                    top: self.s(COLUMNS_TOP),
                    right,
                    bottom: self.s(LIST_TOP),
                },
                DT_RIGHT | DT_VCENTER,
            );
        }
    }

    /// The live check of a draft: what stops it, or what is worth knowing.
    fn draft_note(&self, d: &Draft) -> (String, Tone) {
        if let Some(e) = d.error {
            return (e.into(), Tone::Error);
        }
        let value = d.value();
        if let Some(w) = model::warning(&d.name.text, &value) {
            return (w.message().into(), Tone::Warn);
        }
        if self.draft_masked(d) {
            return (
                "Secret value hidden: the eye shows it. Enter applies, Esc cancels.".into(),
                Tone::Quiet,
            );
        }
        if let Body::List(l) = &d.body {
            let dup = l.duplicate.iter().filter(|f| **f).count();
            let missing = l.missing.iter().filter(|f| **f).count();
            let blank = l.entries.iter().filter(|e| model::is_blank(e)).count();
            let mut parts = Vec::new();
            if missing > 0 {
                parts.push(format!("{missing} missing"));
            }
            if dup > 0 {
                parts.push(format!("{dup} duplicate"));
            }
            if blank > 0 {
                parts.push(format!("{blank} empty"));
            }
            let n = l.entries.len();
            let head = if n == 1 {
                "1 entry".to_string()
            } else {
                format!("{n} entries")
            };
            return if parts.is_empty() {
                (format!("{head}. Ctrl+↑/↓ moves the selected entry."), Tone::Quiet)
            } else {
                (format!("{head}: {}.", parts.join(", ")), Tone::Warn)
            };
        }
        if d.kind == Kind::Expand && model::has_reference(&value) {
            let expanded = store::expand(&value);
            if expanded != value {
                return (format!("= {expanded}"), Tone::Quiet);
            }
        }
        (
            "Enter applies, Esc cancels. Nothing is written until you save.".into(),
            Tone::Quiet,
        )
    }

    fn paint_panel(&self, dc: HDC, rc: RECT) {
        let t = crate::ui::theme();
        let Some(d) = &self.draft else { return };
        let Body::Text(value) = &d.body else { return };
        let top = self.list_bottom();
        fill(
            dc,
            RECT {
                left: 0,
                top,
                right: rc.right,
                bottom: self.footer_top(),
            },
            t.card,
        );
        let p = self.panel_rects();
        let title = if d.index.is_some() {
            "Edit variable"
        } else {
            "New variable"
        };
        for (r, label) in [
            (p.name, format!("{title}  ·  Name")),
            (p.value, "Value".to_string()),
        ] {
            draw_text(
                dc,
                self.fonts.small,
                t.subtle,
                &label,
                RECT {
                    top: top + self.s(8),
                    bottom: r.top - self.s(2),
                    ..r
                },
                DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
            );
        }
        self.draw_field(dc, p.name, &d.name, "NAME", self.focus == Focus::Name);
        let masked = self.draft_masked(d);
        let hidden;
        let field = if masked {
            hidden = masked_field(value);
            &hidden
        } else {
            value
        };
        self.draw_field(
            dc,
            p.value,
            field,
            "Text, or %OTHER% to refer to another variable",
            self.focus == Focus::Value,
        );
        if let Some(eye) = p.eye {
            let glyph = if masked { GLYPH_SHOW } else { GLYPH_HIDE };
            self.icon_button(dc, eye, glyph, self.hover == Hit::RevealField);
        }
        self.draw_check(
            dc,
            p.kind,
            "Expand %references%",
            d.kind == Kind::Expand,
            self.hover == Hit::Kind,
        );
        self.button(
            dc,
            p.switch,
            "Edit as list",
            self.hover == Hit::SwitchBody,
            false,
            !masked,
        );
        let (note, tone) = self.draft_note(d);
        draw_text(
            dc,
            self.fonts.small,
            tone.color(&t),
            &note,
            RECT {
                left: p.switch.right + self.s(12),
                top: p.cancel.top,
                right: p.cancel.left - self.s(12),
                bottom: p.cancel.bottom,
            },
            DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
        );
        self.button(dc, p.cancel, "Cancel", self.hover == Hit::Cancel, false, true);
        let label = if d.index.is_some() { "Apply" } else { "Add" };
        self.button(dc, p.apply, label, self.hover == Hit::Apply, true, !self.saving);
    }

    fn paint_list_editor(&self, dc: HDC) {
        let t = crate::ui::theme();
        let Some(d) = &self.draft else { return };
        let Body::List(l) = &d.body else { return };
        let e = self.editor_rects();
        self.draw_field(dc, e.name, &d.name, "NAME", self.focus == Focus::Name);
        self.draw_check(
            dc,
            e.kind,
            "Expand %references%",
            d.kind == Kind::Expand,
            self.hover == Hit::Kind,
        );
        self.button(
            dc,
            e.switch,
            "Edit as text",
            self.hover == Hit::SwitchBody,
            false,
            true,
        );
        draw_text(
            dc,
            self.fonts.small,
            t.subtle,
            "Entries, in the order Windows searches them",
            RECT {
                left: e.entries.left,
                top: e.name.bottom + self.s(6),
                right: e.entries.right,
                bottom: e.entries.top - self.s(2),
            },
            DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
        );
        round_rect(dc, e.entries, self.s(6), t.card, None);
        if l.entries.is_empty() {
            draw_text(
                dc,
                self.fonts.body,
                t.subtle,
                "No entries: \"Add entry\" starts one.",
                RECT {
                    left: e.entries.left + self.s(14),
                    top: e.entries.top,
                    right: e.entries.right - self.s(14),
                    bottom: e.entries.top + self.s(ENTRY_H),
                },
                DT_LEFT | DT_VCENTER,
            );
        }
        let warn = warn_color(&t);
        let fmt = DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS;
        for v in 0..self.visible_entries() {
            let i = l.scroll + v;
            let Some(entry) = l.entries.get(i) else { break };
            let top = e.entries.top + v as i32 * self.s(ENTRY_H);
            let r = RECT {
                left: e.entries.left + self.s(2),
                top: top + self.s(1),
                right: e.entries.right - self.s(2),
                bottom: top + self.s(ENTRY_H) - self.s(1),
            };
            if l.selected == Some(i) {
                round_rect(dc, r, self.s(5), t.selected, None);
            } else if self.hover == Hit::Entry(i) {
                round_rect(dc, r, self.s(5), t.chip, None);
            }
            let mid = (r.top + r.bottom) / 2;
            draw_text(
                dc,
                self.fonts.small,
                t.subtle,
                &(i + 1).to_string(),
                RECT {
                    left: r.left,
                    right: r.left + self.s(30),
                    ..r
                },
                DT_RIGHT | DT_VCENTER,
            );
            // Tags on the right, the entry and its expansion in what is left.
            let blank = model::is_blank(entry);
            let mut tags: Vec<(&str, _)> = Vec::new();
            if l.missing.get(i) == Some(&true) {
                tags.push(("missing", warn));
            }
            if l.duplicate.get(i) == Some(&true) {
                tags.push(("duplicate", warn));
            }
            if blank {
                tags.push(("empty", t.subtle));
            }
            let mut right = r.right - self.s(8);
            for (text, color) in tags.iter().rev() {
                let w = text_width(dc, self.fonts.small, text) + self.s(12);
                right -= w;
                self.draw_tag(dc, right, mid, text, *color);
                right -= self.s(6);
            }
            let text_rect = RECT {
                left: r.left + self.s(40),
                right: right - self.s(4),
                ..r
            };
            let color = if l.missing.get(i) == Some(&true) {
                warn
            } else if l.duplicate.get(i) == Some(&true) {
                t.subtle
            } else {
                t.text
            };
            draw_text(dc, self.fonts.body, color, entry, text_rect, fmt);
            if entry.contains('%') {
                let expanded = store::expand(entry.trim());
                if expanded != entry.trim() {
                    let w = text_width(dc, self.fonts.body, entry) + self.s(14);
                    draw_text(
                        dc,
                        self.fonts.small,
                        t.subtle,
                        &format!("\u{2192} {expanded}"),
                        RECT {
                            left: (text_rect.left + w).min(text_rect.right),
                            ..text_rect
                        },
                        fmt,
                    );
                }
            }
        }
        if l.entries.len() > self.visible_entries() {
            let shown = format!(
                "{}–{} of {}",
                l.scroll + 1,
                (l.scroll + self.visible_entries()).min(l.entries.len()),
                l.entries.len()
            );
            draw_text(
                dc,
                self.fonts.small,
                t.subtle,
                &shown,
                RECT {
                    left: e.entries.left,
                    top: e.name.bottom + self.s(6),
                    right: e.entries.right,
                    bottom: e.entries.top - self.s(2),
                },
                DT_RIGHT | DT_VCENTER,
            );
        }
        let has = |flags: &[bool]| flags.iter().any(|f| *f);
        let any_blank = l.entries.iter().any(|e| model::is_blank(e));
        for (k, r) in e.tools.iter().enumerate() {
            let (tool, label) = TOOLS[k];
            let enabled = match tool {
                Tool::Add => true,
                Tool::Remove => l.selected.is_some(),
                Tool::Up => l.selected.is_some_and(|i| i > 0),
                Tool::Down => l.selected.is_some_and(|i| i + 1 < l.entries.len()),
                Tool::Duplicates => has(&l.duplicate),
                Tool::Missing => has(&l.missing),
                Tool::Blank => any_blank,
            };
            self.button(dc, *r, label, self.hover == Hit::Tool(tool), false, enabled);
        }
        draw_text(
            dc,
            self.fonts.small,
            t.subtle,
            "Selected entry",
            RECT {
                top: e.field.top - self.s(22),
                bottom: e.field.top - self.s(2),
                ..e.field
            },
            DT_LEFT | DT_VCENTER,
        );
        let placeholder = if l.selected.is_some() {
            "Empty entry"
        } else {
            "Type to add an entry"
        };
        self.draw_field(dc, e.field, &l.field, placeholder, self.focus == Focus::Value);
        let (note, tone) = self.draft_note(d);
        draw_text(
            dc,
            self.fonts.small,
            tone.color(&t),
            &note,
            RECT {
                left: e.field.left,
                top: e.cancel.top,
                right: e.cancel.left - self.s(12),
                bottom: e.cancel.bottom,
            },
            DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
        );
        self.button(dc, e.cancel, "Cancel", self.hover == Hit::Cancel, false, true);
        let label = if d.index.is_some() { "Apply" } else { "Add" };
        self.button(dc, e.apply, label, self.hover == Hit::Apply, true, !self.saving);
    }

    fn paint_footer(&self, dc: HDC) {
        let (status, revert, save) = self.footer_rects();
        let t = crate::ui::theme();
        let (text, tone) = self.status();
        draw_text(
            dc,
            self.fonts.small,
            tone.color(&t),
            &text,
            status,
            DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
        );
        let can_revert = (self.dirty || self.overwrite) && !self.saving;
        self.button(dc, revert, "Revert", self.hover == Hit::Revert, false, can_revert);
        let can_save = self.dirty && !self.saving && self.draft.is_none();
        let label = if self.saving { "Saving…" } else { "Save" };
        self.button(dc, save, label, self.hover == Hit::Save, can_save, can_save);
    }

    fn wheel(&mut self, delta: i32) {
        let entries = self.visible_entries();
        if let Some(Body::List(l)) = self.draft.as_mut().map(|d| &mut d.body) {
            let max = l.entries.len().saturating_sub(entries) as i32;
            l.scroll = (l.scroll as i32 - delta * 3).clamp(0, max) as usize;
        } else {
            let max = self.rows.len().saturating_sub(self.visible_rows()) as i32;
            self.scroll = (self.scroll as i32 - delta * 3).clamp(0, max) as usize;
        }
        // The row under the cursor changed.
        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
            let _ = windows::Win32::Graphics::Gdi::ScreenToClient(self.hwnd, &mut pt);
        }
        self.hover = self.hit(pt);
        self.refresh();
    }

    fn handle(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        let point = || POINT {
            x: (lp.0 & 0xFFFF) as i16 as i32,
            y: (lp.0 >> 16 & 0xFFFF) as i16 as i32,
        };
        match msg {
            WM_PAINT => self.paint(),
            WM_ERASEBKGND => return Some(LRESULT(1)),
            WM_SIZE => {
                self.clamp_scroll();
                self.refresh();
            }
            WM_GETMINMAXINFO => {
                let (w, h) = self.outer_size(MIN_WIDTH, MIN_HEIGHT);
                let info = unsafe { &mut *(lp.0 as *mut MINMAXINFO) };
                info.ptMinTrackSize = POINT { x: w, y: h };
            }
            WM_DPICHANGED => {
                self.dpi = (wp.0 & 0xFFFF) as u32;
                self.fonts = Fonts::new(self.dpi);
                let r = unsafe { &*(lp.0 as *const RECT) };
                unsafe {
                    let _ = SetWindowPos(
                        self.hwnd,
                        None,
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
                self.refresh();
            }
            WM_APP_SAVED => self.saved(wp.0 as u32, lp.0 != 0),
            WM_MOUSEMOVE => {
                let hit = self.hit(point());
                if hit != self.hover {
                    self.hover = hit;
                    self.refresh();
                }
            }
            WM_MOUSEWHEEL => self.wheel((wp.0 >> 16) as i16 as i32 / WHEEL_DELTA as i32),
            WM_SETCURSOR if (lp.0 & 0xFFFF) as u32 == 1 => unsafe {
                let cursor = match self.hover {
                    Hit::None | Hit::Row(_) | Hit::Entry(_) => IDC_ARROW,
                    Hit::Filter | Hit::Name | Hit::Value | Hit::EntryField => IDC_IBEAM,
                    _ => IDC_HAND,
                };
                SetCursor(LoadCursorW(None, cursor).ok());
                return Some(LRESULT(1));
            },
            WM_LBUTTONUP => self.click(point()),
            WM_LBUTTONDBLCLK => {
                if let (Hit::Row(index), false) = (self.hit(point()), self.saving) {
                    self.open_draft(Some(index));
                }
            }
            WM_KEYDOWN => self.key_down(VIRTUAL_KEY(wp.0 as u16)),
            WM_CHAR => self.type_char(wp.0 as u16),
            WM_CLOSE => self.try_close(),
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

    fn entries(d: &ListDraft) -> Vec<&str> {
        d.entries.iter().map(String::as_str).collect()
    }

    #[test]
    fn list_draft_edits_keep_untouched_entries() {
        let value = "C:\\A;;c:\\a\\;%NOPE_RUSTTOYS%\\x;C:\\B";
        let mut d = ListDraft::new(value);
        assert_eq!(d.value(), value, "opening changes nothing");
        assert_eq!(d.selected, Some(0));
        assert_eq!(d.duplicate, [false, false, true, false, false]);
        assert!(d.missing[3], "unexpanded reference");

        // Edit the selected entry through its field.
        d.select(Some(4));
        d.field.insert("\\sub");
        d.edited();
        assert_eq!(d.entries[4], "C:\\B\\sub");

        d.move_by(-1);
        assert_eq!(d.selected, Some(3));
        assert_eq!(
            entries(&d),
            ["C:\\A", "", "c:\\a\\", "C:\\B\\sub", "%NOPE_RUSTTOYS%\\x"]
        );
        d.move_by(5);
        assert_eq!(d.selected, Some(3), "out of range does nothing");

        d.select(Some(2));
        let flags = d.duplicate.clone();
        d.keep_unflagged(flags);
        assert_eq!(entries(&d), ["C:\\A", "", "C:\\B\\sub", "%NOPE_RUSTTOYS%\\x"]);
        assert_eq!(
            d.selected,
            Some(1),
            "selection moves to the entry before the removed one"
        );

        d.remove_blank();
        assert_eq!(entries(&d), ["C:\\A", "C:\\B\\sub", "%NOPE_RUSTTOYS%\\x"]);

        d.select(Some(0));
        d.add();
        assert_eq!(d.selected, Some(1));
        assert_eq!(d.entries[1], "");
        d.remove();
        assert_eq!(d.selected, Some(1));
        assert_eq!(d.value(), "C:\\A;C:\\B\\sub;%NOPE_RUSTTOYS%\\x");
    }

    #[test]
    fn typing_into_an_empty_list_starts_an_entry() {
        let mut d = ListDraft::new("");
        assert!(d.entries.is_empty() && d.selected.is_none());
        d.field.insert("C:\\x");
        d.edited();
        assert_eq!(entries(&d), ["C:\\x"]);
        assert_eq!(d.selected, Some(0));
        d.remove();
        assert!(d.entries.is_empty() && d.selected.is_none());
        assert_eq!(d.value(), "");
    }

    #[test]
    fn new_variables_follow_their_value_until_the_type_is_chosen() {
        let mut d = Draft {
            index: None,
            name: TextField::with("X"),
            kind: Kind::Sz,
            kind_auto: true,
            body: Body::Text(TextField::with("%USERPROFILE%\\x")),
            error: Some("old"),
            revealed: false,
        };
        d.value_changed();
        assert_eq!(d.kind, Kind::Expand);
        assert!(d.error.is_none());
        d.kind_auto = false;
        d.kind = Kind::Sz;
        d.value_changed();
        assert_eq!(d.kind, Kind::Sz, "chosen by the user");
    }

    #[test]
    fn masked_field_keeps_the_caret_and_hides_the_text() {
        let mut f = TextField::with("aé€😀z");
        f.caret = "aé€".len();
        let shown = masked_field(&f);
        assert_eq!(shown.text, DOT.to_string().repeat(5));
        assert_eq!(shown.caret, 3 * DOT.len_utf8());
        assert_eq!(unmask_caret(&f, shown.caret), f.caret);
        for (dots, byte) in [
            (0, 0),
            (1, 1),
            (4, "aé€😀".len()),
            (5, f.text.len()),
            (9, f.text.len()),
        ] {
            assert_eq!(unmask_caret(&f, dots * DOT.len_utf8()), byte);
        }
        assert_eq!(masked_field(&TextField::default()).text, "");
    }

    #[test]
    fn save_messages() {
        assert_eq!(save_message(true, None).1, Tone::Ok);
        assert_eq!(save_message(false, Some(store::EXIT_OK)).1, Tone::Ok);
        let (text, tone) = save_message(true, Some(CANCELLED));
        assert!(text.starts_with("User variables saved") && text.contains("declined"));
        assert_eq!(tone, Tone::Warn);
        assert!(save_message(false, Some(store::EXIT_WRITE))
            .0
            .starts_with("System variables not saved"));
        assert!(save_message(false, Some(77)).0.contains("77"));
        assert_eq!(save_message(false, Some(LAUNCH_FAILED)).1, Tone::Error);
    }
}
