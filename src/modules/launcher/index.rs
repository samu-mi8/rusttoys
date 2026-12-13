//! The app catalogue and per-app launch counts.
//!
//! Apps come from the shell's `AppsFolder`, the same list the Start menu shows: classic
//! desktop shortcuts and packaged (Store) apps alike, each with a parsing name that
//! `shell:AppsFolder\<name>` can launch.

use std::collections::HashMap;
use std::path::PathBuf;

use windows::core::PWSTR;
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::Shell::{
    BHID_EnumItems, FOLDERID_AppsFolder, IEnumShellItems, IShellItem, SHGetKnownFolderItem, KF_FLAG_DEFAULT,
    SIGDN, SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING,
};

use super::matcher::{initials, normalize};

pub struct AppEntry {
    pub name: String,
    /// Shell parsing name inside AppsFolder (an AUMID or a path-like id).
    pub id: String,
    pub norm: String,
    pub initials: String,
}

/// Enumerates the installed apps. Blocking (tens of milliseconds): call off the UI thread.
pub fn enumerate() -> Vec<AppEntry> {
    unsafe {
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let apps = enumerate_inner().unwrap_or_default();
        if com {
            CoUninitialize();
        }
        apps
    }
}

unsafe fn enumerate_inner() -> windows::core::Result<Vec<AppEntry>> {
    let folder: IShellItem = SHGetKnownFolderItem(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None)?;
    let items: IEnumShellItems = folder.BindToHandler(None, &BHID_EnumItems)?;
    let mut out: Vec<AppEntry> = Vec::with_capacity(512);
    let mut seen = std::collections::HashSet::new();
    loop {
        let mut batch: [Option<IShellItem>; 16] = Default::default();
        let mut fetched = 0u32;
        let _ = items.Next(&mut batch, Some(&mut fetched));
        if fetched == 0 {
            break;
        }
        for item in batch.iter().take(fetched as usize).flatten() {
            let (Some(name), Some(id)) = (
                display_name(item, SIGDN_NORMALDISPLAY),
                display_name(item, SIGDN_PARENTRELATIVEPARSING),
            ) else {
                continue;
            };
            let norm = normalize(&name);
            if is_noise(&norm) || !seen.insert(id.clone()) {
                continue;
            }
            let initials = initials(&norm);
            out.push(AppEntry {
                name,
                id,
                norm,
                initials,
            });
        }
    }
    out.sort_by(|a, b| a.norm.cmp(&b.norm));
    Ok(out)
}

unsafe fn display_name(item: &IShellItem, kind: SIGDN) -> Option<String> {
    let p: PWSTR = item.GetDisplayName(kind).ok()?;
    let s = p.to_string().ok();
    CoTaskMemFree(Some(p.0 as _));
    s.filter(|s| !s.is_empty())
}

/// Start-menu clutter that nobody wants to launch from a search box.
fn is_noise(norm: &str) -> bool {
    ["uninstall", "disinstall", "readme", "release notes"]
        .iter()
        .any(|w| norm.contains(w))
}

/// Launch counts, persisted as `count<TAB>id` lines.
#[derive(Default)]
pub struct Usage {
    counts: HashMap<String, u32>,
}

impl Usage {
    fn path() -> PathBuf {
        crate::config::dir().join("usage.tsv")
    }

    pub fn load() -> Self {
        let counts = std::fs::read_to_string(Self::path())
            .unwrap_or_default()
            .lines()
            .filter_map(|l| {
                let (n, id) = l.split_once('\t')?;
                Some((id.to_string(), n.parse().ok()?))
            })
            .collect();
        Self { counts }
    }

    pub fn get(&self, id: &str) -> u32 {
        self.counts.get(id).copied().unwrap_or(0)
    }

    pub fn bump(&mut self, id: &str) {
        *self.counts.entry(id.to_string()).or_default() += 1;
        let text: String = self.counts.iter().map(|(id, n)| format!("{n}\t{id}\n")).collect();
        let _ = std::fs::write(Self::path(), text);
    }
}
