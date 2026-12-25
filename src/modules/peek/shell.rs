//! The shell side of Peek: which file is selected in File Explorer or on the desktop,
//! and hosting the registered preview handler of a file (the same COM objects Explorer's
//! preview pane uses).

use std::path::{Path, PathBuf};

use windows::core::{implement, Interface, GUID, HSTRING, PWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, RECT, S_FALSE, WPARAM};
use windows::Win32::System::Com::{
    CLSIDFromString, CoCreateInstance, CoTaskMemFree, IDispatch, IServiceProvider, CLSCTX_ALL,
    CLSCTX_LOCAL_SERVER, STGM_READ, STGM_SHARE_DENY_NONE,
};
use windows::Win32::System::Ole::IObjectWithSite;
use windows::Win32::System::Variant::{VARIANT, VT_I4};
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_ESCAPE, VK_LEFT, VK_RETURN, VK_RIGHT};
use windows::Win32::UI::Shell::PropertiesSystem::{IInitializeWithFile, IInitializeWithStream};
use windows::Win32::UI::Shell::{
    AssocQueryStringW, IFolderView2, IInitializeWithItem, IPreviewHandler, IPreviewHandlerFrame,
    IPreviewHandlerFrame_Impl, IPreviewHandlerVisuals, IShellBrowser, IShellItem, IShellWindows,
    IWebBrowserApp, SHCreateItemFromParsingName, SHCreateStreamOnFileEx, SID_STopLevelBrowser, ShellWindows,
    ASSOCF_NONE, ASSOCSTR_SHELLEXTENSION, CSIDL_DESKTOP, PREVIEWHANDLERFRAMEINFO, SIGDN_FILESYSPATH,
    SWC_DESKTOP, SWFO_NEEDDISPATCH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateAcceleratorTableW, DestroyAcceleratorTable, GetAncestor, GetClassNameW, IsWindowVisible,
    PostMessageW, ACCEL, FVIRTKEY, GA_ROOT, HACCEL, MSG, WM_KEYDOWN, WM_SYSKEYDOWN,
};

use crate::util::wide;

/// Whether `hwnd` (or its top-level window) is a File Explorer window or the desktop,
/// the windows whose selection Peek previews.
pub fn explorer_kind(hwnd: HWND) -> Option<Target> {
    if hwnd.is_invalid() {
        return None;
    }
    let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
    let root = if root.is_invalid() { hwnd } else { root };
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(root, &mut buf) } as usize;
    match String::from_utf16_lossy(&buf[..n]).as_str() {
        "CabinetWClass" | "ExploreWClass" => Some(Target::Folder(root)),
        "Progman" | "WorkerW" => Some(Target::Desktop),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Target {
    /// A File Explorer window (top-level handle).
    Folder(HWND),
    Desktop,
}

fn variant_i4(v: i32) -> VARIANT {
    let mut var = VARIANT::default();
    unsafe {
        let inner = &mut *var.Anonymous.Anonymous;
        inner.vt = VT_I4;
        inner.Anonymous.lVal = v;
    }
    var
}

/// The shell browser behind a dispatch object of `IShellWindows`.
unsafe fn browser_of(disp: &IDispatch) -> Option<IShellBrowser> {
    let sp: IServiceProvider = disp.cast().ok()?;
    sp.QueryService::<IShellBrowser>(&SID_STopLevelBrowser).ok()
}

/// The shell browser of an Explorer window. Windows 11 puts several tabs in one
/// top-level window, each with its own browser: the visible one is the active tab.
unsafe fn browser_for(target: Target) -> Option<IShellBrowser> {
    let windows: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_ALL).ok()?;
    match target {
        Target::Desktop => {
            let loc = variant_i4(CSIDL_DESKTOP as i32);
            let root = VARIANT::default();
            let mut hwnd = 0;
            let disp = windows
                .FindWindowSW(&loc, &root, SWC_DESKTOP, &mut hwnd, SWFO_NEEDDISPATCH)
                .ok()?;
            browser_of(&disp)
        }
        Target::Folder(top) => {
            let mut fallback = None;
            for i in 0..windows.Count().ok()? {
                let Ok(disp) = windows.Item(&variant_i4(i)) else {
                    continue;
                };
                let Ok(app) = disp.cast::<IWebBrowserApp>() else {
                    continue;
                };
                let Ok(h) = app.HWND() else { continue };
                if h.0 != top.0 as isize {
                    continue;
                }
                let Some(browser) = browser_of(&disp) else {
                    continue;
                };
                let tab_visible = browser
                    .GetWindow()
                    .is_ok_and(|tab| IsWindowVisible(tab).as_bool());
                if tab_visible {
                    return Some(browser);
                }
                fallback.get_or_insert(browser);
            }
            fallback
        }
    }
}

unsafe fn item_path(item: &IShellItem) -> Option<PathBuf> {
    let p: PWSTR = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
    let s = p.to_string().ok();
    CoTaskMemFree(Some(p.0 as *const _));
    s.map(PathBuf::from)
}

/// What the selection of an Explorer window is.
pub enum Selection {
    Path(PathBuf),
    /// Nothing selected.
    Nothing,
    /// A selected item that is not a file on disk (This PC, a library, inside a zip...).
    NotAFile,
}

/// The focused item of the window if it is selected, otherwise the first selected one.
pub fn selected(target: Target) -> Selection {
    unsafe {
        let Some(browser) = browser_for(target) else {
            return Selection::Nothing;
        };
        let Ok(view) = browser.QueryActiveShellView() else {
            return Selection::Nothing;
        };
        let Ok(fv) = view.cast::<IFolderView2>() else {
            return Selection::Nothing;
        };
        let item: Option<IShellItem> = (|| {
            let focused = fv.GetFocusedItem().ok()?;
            // The first selected item from `focused` on is `focused` itself only if it is
            // selected.
            if focused >= 0 && fv.GetSelectedItem(focused).ok()? == focused {
                return fv.GetItem::<IShellItem>(focused).ok();
            }
            None
        })()
        .or_else(|| {
            let array = fv.GetSelection(false).ok()?;
            (array.GetCount().ok()? > 0).then(|| array.GetItemAt(0).ok())?
        });
        match item {
            None => Selection::Nothing,
            Some(item) => match item_path(&item) {
                Some(p) => Selection::Path(p),
                None => Selection::NotAFile,
            },
        }
    }
}

// ---------------------------------------------------------------------------
// Preview handlers

/// "IPreviewHandler" shell extension key of the file's type.
const PREVIEW_HANDLER_KEY: &str = "{8895b1c6-b41f-4c1c-a562-0d564250836f}";

/// CLSID of the preview handler registered for the file's extension, if any.
pub fn handler_clsid(path: &Path) -> Option<GUID> {
    let ext = format!(".{}", path.extension()?.to_string_lossy());
    let mut buf = [0u16; 64];
    let mut len = buf.len() as u32;
    unsafe {
        AssocQueryStringW(
            ASSOCF_NONE,
            ASSOCSTR_SHELLEXTENSION,
            &HSTRING::from(ext),
            &HSTRING::from(PREVIEW_HANDLER_KEY),
            Some(PWSTR(buf.as_mut_ptr())),
            &mut len,
        )
        .ok()
        .ok()?;
        let text = &buf[..(len as usize).saturating_sub(1).min(buf.len())];
        let text = wide(&String::from_utf16_lossy(text));
        CLSIDFromString(windows::core::PCWSTR(text.as_ptr())).ok()
    }
}

/// `WM_APP` message the frame posts to the viewer when a key it handles was pressed
/// inside the preview: wParam = virtual key.
pub const WM_APP_FRAME_KEY: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 10;

/// Keys the viewer keeps even when the preview has the focus.
const FRAME_KEYS: [u16; 4] = [VK_ESCAPE.0, VK_LEFT.0, VK_RIGHT.0, VK_RETURN.0];

/// The `IPreviewHandlerFrame` handed to the handler as its site: it tells the handler
/// which keys belong to the viewer (Esc, Left, Right, Enter) and forwards them.
#[implement(IPreviewHandlerFrame)]
struct Frame {
    hwnd: isize,
    accel: HACCEL,
}

impl IPreviewHandlerFrame_Impl for Frame_Impl {
    fn GetWindowContext(&self) -> windows::core::Result<PREVIEWHANDLERFRAMEINFO> {
        Ok(PREVIEWHANDLERFRAMEINFO {
            haccel: self.accel,
            cAccelEntries: FRAME_KEYS.len() as u32,
        })
    }

    fn TranslateAccelerator(&self, pmsg: *const MSG) -> windows::core::Result<()> {
        let Some(msg) = (unsafe { pmsg.as_ref() }) else {
            return Err(windows::core::Error::from_hresult(S_FALSE));
        };
        let vk = msg.wParam.0 as u16;
        if (msg.message == WM_KEYDOWN || msg.message == WM_SYSKEYDOWN) && FRAME_KEYS.contains(&vk) {
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(self.hwnd as *mut _)),
                    WM_APP_FRAME_KEY,
                    WPARAM(vk as usize),
                    LPARAM(0),
                );
            }
            return Ok(());
        }
        Err(windows::core::Error::from_hresult(S_FALSE))
    }
}

/// A running preview handler, drawing into a rectangle of the viewer window. Unloaded
/// and released on drop.
pub struct Handler {
    handler: IPreviewHandler,
    site: Option<IObjectWithSite>,
    accel: HACCEL,
}

impl Handler {
    /// Starts the handler `clsid` for `path` inside `hwnd` at `rect` (client
    /// coordinates). Out of process (the handler runs in `prevhost.exe` or its own
    /// server, as for Explorer), so a crashing handler cannot take RustToys down.
    pub fn start(
        clsid: &GUID,
        path: &Path,
        hwnd: HWND,
        rect: RECT,
        bg: COLORREF,
        text: COLORREF,
    ) -> Option<Self> {
        unsafe {
            let handler: IPreviewHandler = CoCreateInstance(clsid, None, CLSCTX_LOCAL_SERVER).ok()?;
            let file = HSTRING::from(path.as_os_str());
            let mode = (STGM_READ | STGM_SHARE_DENY_NONE).0;
            let initialized = handler
                .cast::<IInitializeWithFile>()
                .is_ok_and(|i| i.Initialize(&file, mode).is_ok())
                || handler.cast::<IInitializeWithItem>().is_ok_and(|i| {
                    SHCreateItemFromParsingName::<_, _, IShellItem>(&file, None)
                        .is_ok_and(|item| i.Initialize(&item, mode).is_ok())
                })
                || handler.cast::<IInitializeWithStream>().is_ok_and(|i| {
                    SHCreateStreamOnFileEx(&file, mode, 0, false, None)
                        .is_ok_and(|s| i.Initialize(&s, mode).is_ok())
                });
            if !initialized {
                return None;
            }

            let accels: Vec<ACCEL> = FRAME_KEYS
                .iter()
                .enumerate()
                .map(|(i, &key)| ACCEL {
                    fVirt: FVIRTKEY,
                    key,
                    cmd: 100 + i as u16,
                })
                .collect();
            let accel = CreateAcceleratorTableW(&accels).unwrap_or_default();
            let site = handler.cast::<IObjectWithSite>().ok();
            if let Some(site) = &site {
                let frame: IPreviewHandlerFrame = Frame {
                    hwnd: hwnd.0 as isize,
                    accel,
                }
                .into();
                let _ = site.SetSite(&frame);
            }
            let me = Self { handler, site, accel };
            if let Ok(v) = me.handler.cast::<IPreviewHandlerVisuals>() {
                let _ = v.SetBackgroundColor(bg);
                let _ = v.SetTextColor(text);
            }
            if me.handler.SetWindow(hwnd, &rect).is_err() || me.handler.DoPreview().is_err() {
                return None; // drop unloads
            }
            Some(me)
        }
    }

    pub fn set_rect(&self, rect: RECT) {
        unsafe {
            let _ = self.handler.SetRect(&rect);
        }
    }
}

impl Drop for Handler {
    fn drop(&mut self) {
        unsafe {
            let _ = self.handler.Unload();
            if let Some(site) = &self.site {
                let _ = site.SetSite(None::<&windows::core::IUnknown>);
            }
            if !self.accel.is_invalid() {
                let _ = DestroyAcceleratorTable(self.accel);
            }
        }
    }
}
