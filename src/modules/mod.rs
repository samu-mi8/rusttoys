//! Every utility is a module of the one host process.
//!
//! A module only holds resources (windows, hooks, threads) while it is enabled: a
//! disabled module costs a few bytes for its struct and nothing else.

pub mod always_on_top;
pub mod awake;
pub mod color_picker;
pub mod launcher;
pub mod text_extractor;

use crate::config::Config;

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
    /// Acquires the module's resources. Called at start-up and when switched on.
    fn enable(&mut self, cfg: &Config);
    /// Releases every resource. Called when switched off and at exit.
    fn disable(&mut self);
    /// The hotkey (or a tray click) was used.
    fn activate(&mut self) {}
    /// Whether the tray menu offers this module as a one-click action.
    fn in_tray(&self) -> bool {
        false
    }
}

/// All modules, in the order the Settings window lists them.
pub fn all() -> Vec<Box<dyn Module>> {
    vec![
        Box::new(launcher::LauncherModule::default()),
        Box::new(always_on_top::AlwaysOnTop::default()),
        Box::new(color_picker::ColorPicker::default()),
        Box::new(text_extractor::TextExtractor),
        Box::new(awake::Awake),
    ]
}
