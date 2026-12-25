//! Settings file: `%APPDATA%\RustToys\config.ini`.
//!
//! A tiny INI dialect (`[section]` + `key = value`, `#`/`;` comments) keeps us free of
//! serialization dependencies. Values are stored flat as `section.key`; modules read them
//! with a default, so a missing file simply means "all defaults".

use std::collections::BTreeMap;
use std::path::PathBuf;

const HEADER: &str = "\
# RustToys configuration. Written by the Settings window; you can also edit it by hand
# and pick \"Reload settings\" from the tray menu.
# Hotkeys: Ctrl / Alt / Shift / Win + A-Z, 0-9, F1-F24, Space, Enter, Tab, Esc, Backquote.
";

#[derive(Default)]
pub struct Config {
    values: BTreeMap<String, String>,
}

/// `%APPDATA%\RustToys`, created on first use.
pub fn dir() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| ".".into());
    let d = base.join("RustToys");
    let _ = std::fs::create_dir_all(&d);
    d
}

pub fn path() -> PathBuf {
    dir().join("config.ini")
}

impl Config {
    pub fn load() -> Self {
        let text = std::fs::read_to_string(path()).unwrap_or_default();
        Self {
            values: parse_ini(&text),
        }
    }

    pub fn str(&self, key: &str, default: &str) -> String {
        self.values
            .get(key)
            .cloned()
            .unwrap_or_else(|| default.to_string())
    }

    pub fn bool(&self, key: &str, default: bool) -> bool {
        match self.values.get(key).map(|v| v.to_ascii_lowercase()) {
            Some(v) if ["true", "1", "yes", "on", "si", "sì"].contains(&v.as_str()) => true,
            Some(v) if ["false", "0", "no", "off"].contains(&v.as_str()) => false,
            _ => default,
        }
    }

    pub fn usize(&self, key: &str, default: usize) -> usize {
        self.values
            .get(key)
            .and_then(|v| v.parse().ok())
            .unwrap_or(default)
    }

    /// Every `key -> value` of a section (keys without the `section.` prefix).
    pub fn section(&self, section: &str) -> Vec<(String, String)> {
        let prefix = format!("{section}.");
        self.values
            .iter()
            .filter_map(|(k, v)| Some((k.strip_prefix(&prefix)?.to_string(), v.clone())))
            .collect()
    }

    /// Replaces every key of a section, except the ones in `keep`, with `entries` (keys
    /// without the `section.` prefix): the editors of lists stored as keys (Text Snippets)
    /// use it, so deleted entries go away. Other sections are untouched; entries named in
    /// `keep` are skipped.
    pub fn replace_section(&mut self, section: &str, keep: &[&str], entries: &[(String, String)]) {
        let prefix = format!("{section}.");
        self.values
            .retain(|k, _| k.strip_prefix(&prefix).is_none_or(|rest| keep.contains(&rest)));
        for (key, value) in entries {
            if !keep.contains(&key.as_str()) {
                self.values.insert(format!("{prefix}{key}"), value.clone());
            }
        }
    }

    pub fn has(&self, key: &str) -> bool {
        self.values.contains_key(key)
    }

    pub fn set(&mut self, key: &str, value: impl ToString) {
        self.values.insert(key.to_string(), value.to_string());
    }

    /// Sets `key` only if the file does not have it yet, so defaults become visible
    /// (and editable) in the file without overriding the user's values.
    pub fn set_default(&mut self, key: &str, value: impl ToString) {
        self.values
            .entry(key.to_string())
            .or_insert_with(|| value.to_string());
    }

    pub fn save(&self) {
        let _ = std::fs::write(path(), self.to_ini());
    }

    fn to_ini(&self) -> String {
        let mut out = String::from(HEADER);
        let mut section = None;
        for (full, value) in &self.values {
            let (sec, key) = full.split_once('.').unwrap_or(("general", full));
            if section != Some(sec) {
                out.push_str(&format!("\n[{sec}]\n"));
                section = Some(sec);
            }
            out.push_str(&format!("{key} = {value}\n"));
        }
        out
    }
}

/// Flattens an INI document into `section.key -> value`.
fn parse_ini(text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut section = String::from("general");
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = name.trim().to_ascii_lowercase();
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            out.insert(
                format!("{section}.{}", k.trim().to_ascii_lowercase()),
                v.trim().to_string(),
            );
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sections_and_comments() {
        let m = parse_ini("# c\n[Launcher]\nHotkey = Ctrl+Space\n; x\nmax_rows=5\n");
        assert_eq!(m["launcher.hotkey"], "Ctrl+Space");
        assert_eq!(m["launcher.max_rows"], "5");
    }

    #[test]
    fn round_trips() {
        let mut c = Config::default();
        c.set("launcher.enabled", true);
        c.set("awake.keep_display", false);
        c.set_default("launcher.enabled", false); // must not override
        let back = Config {
            values: parse_ini(&c.to_ini()),
        };
        assert!(back.bool("launcher.enabled", false));
        assert!(!back.bool("awake.keep_display", true));
        assert_eq!(back.usize("launcher.max_rows", 8), 8);
    }

    #[test]
    fn replaces_a_section_but_the_kept_keys() {
        let mut c = Config {
            values: parse_ini(
                "[text_snippets]\nenabled = true\nprefix = ;\nmail = a\nsig = b\n\
                 [text_snippets.code.exe]\nlog = c\n[text_snippets_other]\nx = 1\n[zoom]\nlevel = 2\n",
            ),
        };
        c.replace_section(
            "text_snippets",
            &["enabled", "prefix"],
            &[
                ("mail".into(), "new".into()),
                ("code.exe.dbg".into(), "d".into()),
                ("prefix".into(), "ignored".into()),
            ],
        );
        let back = Config {
            values: parse_ini(&c.to_ini()),
        };
        assert_eq!(
            back.section("text_snippets"),
            vec![
                ("code.exe.dbg".to_string(), "d".to_string()),
                ("enabled".to_string(), "true".to_string()),
                ("mail".to_string(), "new".to_string()),
                ("prefix".to_string(), ";".to_string()),
            ]
        );
        assert_eq!(back.str("text_snippets_other.x", ""), "1");
        assert_eq!(back.str("zoom.level", ""), "2");
    }
}
