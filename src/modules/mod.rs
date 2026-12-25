//! Every utility is a module of the one host process.
//!
//! A module only holds resources (windows, hooks, threads) while it is enabled: a
//! disabled module costs a few bytes for its struct and nothing else.

pub mod always_on_top;
pub mod awake;
pub mod clipboard_history;
pub mod color_picker;
pub mod crop_and_lock;
pub mod env_vars;
pub mod file_locksmith;
pub mod find_my_mouse;
pub mod hosts_editor;
pub mod image_resizer;
pub mod keyboard_manager;
pub mod launcher;
pub mod mouse_highlighter;
pub mod mouse_jump;
pub mod new_plus;
pub mod peek;
pub mod plain_paste;
pub mod power_menu;
pub mod quick_accent;
pub mod registry_preview;
pub mod screen_ruler;
pub mod shortcut_guide;
pub mod text_extractor;
pub mod text_snippets;
pub mod window_layouts;
pub mod window_walker;
pub mod workspaces;
pub mod zoom;

use crate::config::Config;
pub use crate::options::OptionSpec;

pub trait Module {
    /// Stable id, used as the section name in `config.ini`.
    fn id(&self) -> &'static str;
    fn name(&self) -> &'static str;
    fn description(&self) -> &'static str;
    /// Segoe Fluent Icons glyph shown in the Settings window.
    fn glyph(&self) -> char;
    /// `None` for modules without a hotkey.
    fn default_hotkey(&self) -> Option<&'static str> {
        None
    }
    fn default_enabled(&self) -> bool {
        true
    }
    /// Writes the module's own options (beyond `enabled`/`hotkey`) into `cfg` if missing.
    fn default_options(&self, _cfg: &mut Config) {}
    /// Options the Settings window lets the user edit, in the order shown (see
    /// `options.rs`). Keys are relative to the module's section; defaults still come from
    /// `default_options`.
    fn options(&self) -> &'static [OptionSpec] {
        &[]
    }
    /// Applies options changed in the Settings window while the module is enabled. The
    /// default restarts the module; override it to keep state such as a history.
    fn reconfigure(&mut self, cfg: &Config) {
        self.disable();
        self.enable(cfg);
    }
    /// Acquires the module's resources. Called at start-up and when switched on.
    fn enable(&mut self, cfg: &Config);
    /// Releases every resource. Called when switched off and at exit.
    fn disable(&mut self);
    /// The hotkey (or a tray click) was used.
    fn activate(&mut self) {}
    /// `rusttoys.exe --run <id> <arg>`: activation with an argument (a path, for example).
    fn activate_with(&mut self, _arg: &str) {
        self.activate();
    }
    /// Modules whose hotkey only applies in some places (Peek: while File Explorer is in
    /// front) register it themselves: the host then calls `set_own_hotkey` instead of
    /// registering the combination globally.
    fn owns_hotkey(&self) -> bool {
        false
    }
    /// For modules that own their hotkey: the combination to use, or `None` to release
    /// it (module turned off, Settings recording a new combination).
    fn set_own_hotkey(&mut self, _hotkey: Option<crate::hotkey::Hotkey>) {}
    /// Whether the tray menu offers this module as a one-click action.
    fn in_tray(&self) -> bool {
        false
    }
    /// Whether the tray entry of a module without a hotkey runs `activate` (opens its
    /// window) instead of switching the module on and off.
    fn tray_action(&self) -> bool {
        false
    }
}

/// All modules, in the order the Settings window lists them.
pub fn all() -> Vec<Box<dyn Module>> {
    vec![
        Box::new(launcher::LauncherModule::default()),
        Box::new(window_walker::WindowWalker::default()),
        Box::new(always_on_top::AlwaysOnTop::default()),
        Box::new(window_layouts::WindowLayouts::default()),
        Box::new(color_picker::ColorPicker::default()),
        Box::new(text_extractor::TextExtractor),
        Box::new(screen_ruler::ScreenRuler::default()),
        Box::new(crop_and_lock::CropAndLock),
        Box::new(plain_paste::PlainPaste),
        Box::new(clipboard_history::ClipboardHistory::default()),
        Box::new(text_snippets::TextSnippets::default()),
        Box::new(quick_accent::QuickAccent::default()),
        Box::new(find_my_mouse::FindMyMouse),
        Box::new(mouse_highlighter::MouseHighlighter::default()),
        Box::new(mouse_jump::MouseJump),
        Box::new(zoom::Zoom::default()),
        Box::new(workspaces::Workspaces::default()),
        Box::new(keyboard_manager::KeyboardManager::default()),
        Box::new(file_locksmith::FileLocksmith),
        Box::new(image_resizer::ImageResizer::default()),
        Box::new(new_plus::NewPlus::default()),
        Box::new(peek::Peek::default()),
        Box::new(power_menu::PowerMenu),
        Box::new(hosts_editor::HostsEditor),
        Box::new(env_vars::EnvVars),
        Box::new(registry_preview::RegistryPreview),
        Box::new(shortcut_guide::ShortcutGuide::default()),
        Box::new(awake::Awake),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hotkey;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_WIN, VK_LEFT, VK_RIGHT,
    };

    /// No two default hotkeys collide, counting the ones modules register themselves
    /// (Crop And Lock's reparent hotkey, the Window Layouts zone keys; Peek's
    /// `Ctrl+Space` is its `default_hotkey`).
    #[test]
    fn default_hotkeys_are_unique() {
        let mut all: Vec<(String, hotkey::Hotkey)> = all()
            .iter()
            .filter_map(|m| m.default_hotkey().map(|h| (m.id().to_string(), h)))
            .chain([(
                "crop_and_lock.reparent_hotkey".to_string(),
                crop_and_lock::DEFAULT_REPARENT_HOTKEY,
            )])
            .map(|(who, h)| {
                let parsed = hotkey::parse(h).unwrap_or_else(|| panic!("{who}: bad hotkey {h}"));
                (who, parsed)
            })
            .collect();
        let zone_mods = MOD_WIN | MOD_CONTROL | MOD_ALT | MOD_NOREPEAT;
        for (side, vk) in [("left", VK_LEFT), ("right", VK_RIGHT)] {
            all.push((
                format!("window_layouts move {side}"),
                hotkey::Hotkey {
                    mods: zone_mods,
                    vk: vk.0 as u32,
                },
            ));
        }
        for (i, (a, ha)) in all.iter().enumerate() {
            for (b, hb) in &all[i + 1..] {
                assert_ne!(ha, hb, "{a} and {b} share a default hotkey");
            }
        }
    }
}
