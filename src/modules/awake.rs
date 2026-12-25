//! Awake: keeps the PC from sleeping while the module is on.
//!
//! One `SetThreadExecutionState` call on the UI thread; the request lasts until it is
//! cleared or the process exits, so there is no timer or background thread.

use windows::Win32::System::Power::{
    SetThreadExecutionState, ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED,
};

use super::Module;
use crate::config::Config;

#[derive(Default)]
pub struct Awake;

impl Module for Awake {
    fn id(&self) -> &'static str {
        "awake"
    }
    fn name(&self) -> &'static str {
        "Awake"
    }
    fn description(&self) -> &'static str {
        "Keeps the PC from going to sleep while switched on"
    }
    fn glyph(&self) -> char {
        '\u{E706}' // Brightness
    }
    fn default_enabled(&self) -> bool {
        false
    }
    fn default_options(&self, cfg: &mut Config) {
        cfg.set_default("awake.keep_display", false);
    }
    fn options(&self) -> &'static [crate::modules::OptionSpec] {
        use crate::modules::OptionSpec as O;
        const OPTIONS: &[O] = &[O::bool(
            "keep_display",
            "Keep the screen on",
            "Not only the PC: the display stays on too",
        )];
        OPTIONS
    }
    fn enable(&mut self, cfg: &Config) {
        let mut flags = ES_CONTINUOUS | ES_SYSTEM_REQUIRED;
        if cfg.bool("awake.keep_display", false) {
            flags |= ES_DISPLAY_REQUIRED;
        }
        unsafe {
            SetThreadExecutionState(flags);
        }
    }
    fn disable(&mut self) {
        unsafe {
            SetThreadExecutionState(ES_CONTINUOUS);
        }
    }
    fn in_tray(&self) -> bool {
        true
    }
}
