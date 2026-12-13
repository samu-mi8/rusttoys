//! Settings file: `%APPDATA%\Cassetta\config.ini`.
//!
//! A tiny INI dialect (`[section]` + `key = value`, `#`/`;` comments) keeps us free of
//! serialization dependencies. Unknown keys are ignored.

use std::collections::HashMap;
use std::path::PathBuf;

const DEFAULT_CONFIG: &str = "\
# Cassetta configuration. Changes apply after \"Ricarica impostazioni\" in the tray menu.

[launcher]
# Modifiers: Ctrl, Alt, Shift, Win. Keys: A-Z, 0-9, F1-F24, Space, Enter, Tab, Esc, Backquote.
hotkey = Alt+Space
# Maximum number of visible result rows.
max_rows = 8
";

pub struct Config {
    pub launcher_hotkey: String,
    pub launcher_max_rows: usize,
}

impl Default for Config {
    fn default() -> Self {
        Self { launcher_hotkey: "Alt+Space".into(), launcher_max_rows: 8 }
    }
}

/// `%APPDATA%\Cassetta`, created on first use.
pub fn dir() -> PathBuf {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| ".".into());
    let d = base.join("Cassetta");
    let _ = std::fs::create_dir_all(&d);
    d
}

pub fn path() -> PathBuf {
    dir().join("config.ini")
}

pub fn load() -> Config {
    let p = path();
    let text = match std::fs::read_to_string(&p) {
        Ok(t) => t,
        Err(_) => {
            let _ = std::fs::write(&p, DEFAULT_CONFIG);
            DEFAULT_CONFIG.to_string()
        }
    };
    let map = parse_ini(&text);
    let mut c = Config::default();
    if let Some(v) = map.get("launcher.hotkey") {
        c.launcher_hotkey = v.clone();
    }
    if let Some(n) = map.get("launcher.max_rows").and_then(|v| v.parse::<usize>().ok()) {
        c.launcher_max_rows = n.clamp(1, 20);
    }
    c
}

/// Flattens an INI document into `section.key -> value`.
fn parse_ini(text: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let mut section = String::new();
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
            let key = k.trim().to_ascii_lowercase();
            let full = if section.is_empty() { key } else { format!("{section}.{key}") };
            out.insert(full, v.trim().to_string());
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
}
