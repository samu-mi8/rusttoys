//! Module options the Settings window can edit.
//!
//! A module lists its options declaratively through [`Module::options`]; the Settings
//! window draws a row for each one under the module's card, validates what the user
//! enters and writes it to `config.ini` as `<module id>.<key>`. Defaults stay in
//! `Module::default_options`, which writes them to the file at start-up, so the file
//! format and keys do not change.
//!
//! ```ignore
//! const OPTIONS: &[OptionSpec] = &[
//!     OptionSpec::int("max_rows", "Rows shown", "Results listed at most", 1, 20, 1),
//!     OptionSpec::bool("keep_display", "Keep the screen on", "Not only the PC"),
//! ];
//! fn options(&self) -> &'static [OptionSpec] {
//!     OPTIONS
//! }
//! ```
//!
//! [`Module::options`]: crate::modules::Module::options

/// What kind of value an option holds, and how it is edited.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum OptionKind {
    /// A switch, stored as `true` / `false`.
    Bool,
    /// A whole number, edited with a -/+ stepper (or typed), kept within `min..=max`.
    Int { min: i64, max: i64, step: i64 },
    /// A decimal number, edited with a -/+ stepper (or typed), kept within `min..=max`.
    Float { min: f64, max: f64, step: f64 },
    /// One of a few values: `(stored value, label shown)`.
    Choice(&'static [(&'static str, &'static str)]),
    /// A colour, stored as `#RRGGBB`.
    Color,
    /// A single line of text.
    Text,
    /// A button (its label) that opens an editor window for a value too rich for a row,
    /// such as the Keyboard Manager rules (`settings_editors.rs`). The key names the
    /// editor; it need not be a config key.
    Button(&'static str),
}

/// One option of a module, as the Settings window shows it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OptionSpec {
    /// Key inside the module's section (`max_rows` for `launcher.max_rows`).
    pub key: &'static str,
    pub label: &'static str,
    /// A short line under the label.
    pub help: &'static str,
    pub kind: OptionKind,
}

impl OptionSpec {
    pub const fn new(key: &'static str, label: &'static str, help: &'static str, kind: OptionKind) -> Self {
        Self {
            key,
            label,
            help,
            kind,
        }
    }

    pub const fn bool(key: &'static str, label: &'static str, help: &'static str) -> Self {
        Self::new(key, label, help, OptionKind::Bool)
    }

    pub const fn int(
        key: &'static str,
        label: &'static str,
        help: &'static str,
        min: i64,
        max: i64,
        step: i64,
    ) -> Self {
        Self::new(key, label, help, OptionKind::Int { min, max, step })
    }

    pub const fn float(
        key: &'static str,
        label: &'static str,
        help: &'static str,
        min: f64,
        max: f64,
        step: f64,
    ) -> Self {
        Self::new(key, label, help, OptionKind::Float { min, max, step })
    }

    pub const fn choice(
        key: &'static str,
        label: &'static str,
        help: &'static str,
        choices: &'static [(&'static str, &'static str)],
    ) -> Self {
        Self::new(key, label, help, OptionKind::Choice(choices))
    }

    pub const fn color(key: &'static str, label: &'static str, help: &'static str) -> Self {
        Self::new(key, label, help, OptionKind::Color)
    }

    pub const fn text(key: &'static str, label: &'static str, help: &'static str) -> Self {
        Self::new(key, label, help, OptionKind::Text)
    }

    pub const fn button(
        key: &'static str,
        label: &'static str,
        help: &'static str,
        button: &'static str,
    ) -> Self {
        Self::new(key, label, help, OptionKind::Button(button))
    }
}

/// The same words `Config::bool` understands.
pub fn parse_bool(s: &str) -> Option<bool> {
    match s.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" | "si" | "sì" => Some(true),
        "false" | "0" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// `#RRGGBB`, `RRGGBB` or `#RGB` -> `0xRRGGBB`.
pub fn parse_color(s: &str) -> Option<u32> {
    let hex = s.trim();
    let hex = hex.strip_prefix('#').unwrap_or(hex);
    if !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    match hex.len() {
        6 => u32::from_str_radix(hex, 16).ok(),
        3 => {
            let v = u32::from_str_radix(hex, 16).ok()?;
            let (r, g, b) = (v >> 8 & 0xF, v >> 4 & 0xF, v & 0xF);
            Some((r * 0x11) << 16 | (g * 0x11) << 8 | (b * 0x11))
        }
        _ => None,
    }
}

pub fn format_color(rgb: u32) -> String {
    format!("#{:06X}", rgb & 0xFF_FFFF)
}

/// A decimal number, accepting a comma as the decimal separator.
fn parse_float(s: &str) -> Option<f64> {
    s.trim()
        .replace(',', ".")
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
}

/// Decimals needed to show multiples of `step` (at least one, as in `2.0`).
fn decimals(step: f64) -> usize {
    let text = format!("{step}");
    text.split_once('.').map_or(1, |(_, d)| d.len().max(1))
}

/// `v` with as many decimals as `step` needs, trailing zeros dropped (`2.50` -> `2.5`,
/// but `2.0` stays).
pub fn format_float(v: f64, step: f64) -> String {
    let mut s = format!("{v:.*}", decimals(step));
    while s.ends_with('0') && !s.ends_with(".0") {
        s.pop();
    }
    s
}

impl OptionKind {
    /// Validates what the user typed and returns the value to store: numbers clamped to
    /// their range, colours as `#RRGGBB`, choices as their stored value.
    pub fn normalize(&self, input: &str) -> Result<String, &'static str> {
        let text = input.trim();
        match *self {
            OptionKind::Bool => parse_bool(text).map(|b| b.to_string()).ok_or("Use true or false"),
            OptionKind::Int { min, max, .. } => text
                .parse::<i64>()
                .map(|v| v.clamp(min, max).to_string())
                .map_err(|_| "Enter a whole number"),
            OptionKind::Float { min, max, step } => parse_float(text)
                .map(|v| format_float(v.clamp(min, max), step))
                .ok_or("Enter a number"),
            OptionKind::Choice(choices) => choices
                .iter()
                .find(|(v, l)| v.eq_ignore_ascii_case(text) || l.eq_ignore_ascii_case(text))
                .map(|(v, _)| v.to_string())
                .ok_or("Not one of the choices"),
            OptionKind::Color => parse_color(text).map(format_color).ok_or("Use #RRGGBB"),
            OptionKind::Text if input.contains(['\r', '\n']) => Err("One line only"),
            OptionKind::Text => Ok(text.to_string()),
            // Its editor validates and stores the value itself.
            OptionKind::Button(_) => Ok(input.to_string()),
        }
    }

    /// The value after one -/+ click or wheel notch (`dir` < 0 goes down): numbers move
    /// by their step within their range, choices cycle, switches flip. `None` for kinds
    /// that do not step.
    pub fn step(&self, current: &str, dir: i32) -> Option<String> {
        let dir = dir.signum();
        match *self {
            OptionKind::Bool => Some((!parse_bool(current).unwrap_or(false)).to_string()),
            OptionKind::Int { min, max, step } => {
                let v = current.trim().parse::<i64>().unwrap_or(min).clamp(min, max);
                Some(
                    v.saturating_add(step.saturating_mul(dir as i64))
                        .clamp(min, max)
                        .to_string(),
                )
            }
            OptionKind::Float { min, max, step } => {
                let v = parse_float(current).unwrap_or(min).clamp(min, max);
                // Rounded to the shown precision, so repeated steps do not drift.
                let next = (v + step * dir as f64).clamp(min, max);
                Some(format_float(next, step))
            }
            OptionKind::Choice(choices) if !choices.is_empty() => {
                let n = choices.len() as i32;
                let next = match choices
                    .iter()
                    .position(|(v, _)| v.eq_ignore_ascii_case(current.trim()))
                {
                    Some(i) => (i as i32 + dir).rem_euclid(n),
                    None if dir < 0 => n - 1,
                    None => 0,
                };
                Some(choices[next as usize].0.to_string())
            }
            _ => None,
        }
    }

    /// How a stored value is shown: choices by their label, numbers tidied up.
    pub fn display(&self, value: &str) -> String {
        match *self {
            OptionKind::Bool => match parse_bool(value) {
                Some(true) => "On".into(),
                _ => "Off".into(),
            },
            OptionKind::Int { .. } => value.trim().to_string(),
            OptionKind::Float { step, .. } => {
                parse_float(value).map_or_else(|| value.trim().to_string(), |v| format_float(v, step))
            }
            OptionKind::Choice(choices) => choices
                .iter()
                .find(|(v, _)| v.eq_ignore_ascii_case(value.trim()))
                .map_or_else(|| value.trim().to_string(), |(_, l)| l.to_string()),
            OptionKind::Color => parse_color(value).map_or_else(|| value.trim().to_string(), format_color),
            OptionKind::Text | OptionKind::Button(_) => value.to_string(),
        }
    }

    /// The text the field starts with when the user clicks it to type.
    pub fn edit_text(&self, value: &str) -> String {
        match self {
            OptionKind::Choice(_) | OptionKind::Bool => value.trim().to_string(),
            _ => self.display(value),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INT: OptionKind = OptionKind::Int {
        min: 1,
        max: 20,
        step: 1,
    };
    const FLOAT: OptionKind = OptionKind::Float {
        min: 1.25,
        max: 8.0,
        step: 0.25,
    };
    const CHOICE: OptionKind = OptionKind::Choice(&[("hex", "HEX"), ("rgb", "RGB"), ("hsl", "HSL")]);

    #[test]
    fn ints_are_parsed_and_clamped() {
        assert_eq!(INT.normalize(" 5 "), Ok("5".into()));
        assert_eq!(INT.normalize("+7"), Ok("7".into()));
        assert_eq!(INT.normalize("0"), Ok("1".into()));
        assert_eq!(INT.normalize("999"), Ok("20".into()));
        assert_eq!(INT.normalize("-3"), Ok("1".into()));
        assert!(INT.normalize("5.5").is_err());
        assert!(INT.normalize("abc").is_err());
        assert!(INT.normalize("").is_err());
    }

    #[test]
    fn floats_accept_a_comma_and_clamp() {
        assert_eq!(FLOAT.normalize("2"), Ok("2.0".into()));
        assert_eq!(FLOAT.normalize("2,5"), Ok("2.5".into()));
        assert_eq!(FLOAT.normalize("3.75"), Ok("3.75".into()));
        assert_eq!(FLOAT.normalize("100"), Ok("8.0".into()));
        assert_eq!(FLOAT.normalize("0.1"), Ok("1.25".into()));
        assert!(FLOAT.normalize("x").is_err());
        assert!(FLOAT.normalize("inf").is_err());
        assert!(FLOAT.normalize("NaN").is_err());
    }

    #[test]
    fn floats_format_with_the_step_precision() {
        assert_eq!(format_float(2.0, 0.5), "2.0");
        assert_eq!(format_float(2.25, 0.25), "2.25");
        assert_eq!(format_float(2.5, 0.25), "2.5");
        assert_eq!(format_float(0.1 + 0.2, 0.05), "0.3");
        assert_eq!(format_float(1.0, 1.0), "1.0");
    }

    #[test]
    fn steppers_move_within_range() {
        assert_eq!(INT.step("5", 1), Some("6".into()));
        assert_eq!(INT.step("5", -1), Some("4".into()));
        assert_eq!(INT.step("20", 1), Some("20".into()));
        assert_eq!(INT.step("1", -1), Some("1".into()));
        assert_eq!(INT.step("junk", 1), Some("2".into()));
        assert_eq!(INT.step("50", -1), Some("19".into()));
        assert_eq!(FLOAT.step("2.0", 1), Some("2.25".into()));
        assert_eq!(FLOAT.step("2.0", -1), Some("1.75".into()));
        assert_eq!(FLOAT.step("1.25", -1), Some("1.25".into()));
        assert_eq!(FLOAT.step("7.9", 1), Some("8.0".into()));
        let step = OptionKind::Float {
            min: 0.05,
            max: 2.0,
            step: 0.05,
        };
        let mut v = "0.05".to_string();
        for _ in 0..5 {
            v = step.step(&v, 1).unwrap();
        }
        assert_eq!(v, "0.3");
        assert_eq!(OptionKind::Text.step("a", 1), None);
        assert_eq!(OptionKind::Color.step("#000000", 1), None);
    }

    #[test]
    fn choices_cycle_and_match_labels() {
        assert_eq!(CHOICE.step("hex", 1), Some("rgb".into()));
        assert_eq!(CHOICE.step("hsl", 1), Some("hex".into()));
        assert_eq!(CHOICE.step("hex", -1), Some("hsl".into()));
        assert_eq!(CHOICE.step("HEX", 1), Some("rgb".into()));
        assert_eq!(CHOICE.step("unknown", 1), Some("hex".into()));
        assert_eq!(CHOICE.step("unknown", -1), Some("hsl".into()));
        assert_eq!(CHOICE.normalize("RGB"), Ok("rgb".into()));
        assert_eq!(CHOICE.normalize("hsl"), Ok("hsl".into()));
        assert!(CHOICE.normalize("cmyk").is_err());
        assert_eq!(CHOICE.display("rgb"), "RGB");
        assert_eq!(CHOICE.display("odd"), "odd");
        assert_eq!(OptionKind::Choice(&[]).step("x", 1), None);
    }

    #[test]
    fn colors_are_normalized() {
        assert_eq!(parse_color("#FFD60A"), Some(0xFFD60A));
        assert_eq!(parse_color("3ba0ff"), Some(0x3BA0FF));
        assert_eq!(parse_color("#fa0"), Some(0xFFAA00));
        assert_eq!(parse_color("#12345"), None);
        assert_eq!(parse_color("#GGGGGG"), None);
        assert_eq!(parse_color("#+12345"), None);
        assert_eq!(OptionKind::Color.normalize(" 3ba0ff "), Ok("#3BA0FF".into()));
        assert!(OptionKind::Color.normalize("blue").is_err());
        assert_eq!(OptionKind::Color.display("#ffd60a"), "#FFD60A");
    }

    #[test]
    fn bools_and_text() {
        assert_eq!(OptionKind::Bool.step("true", 1), Some("false".into()));
        assert_eq!(OptionKind::Bool.step("off", 1), Some("true".into()));
        assert_eq!(OptionKind::Bool.normalize("Yes"), Ok("true".into()));
        assert!(OptionKind::Bool.normalize("maybe").is_err());
        assert_eq!(OptionKind::Bool.display("1"), "On");
        assert_eq!(OptionKind::Text.normalize("  ;  "), Ok(";".into()));
        assert_eq!(OptionKind::Text.normalize(""), Ok("".into()));
        assert!(OptionKind::Text.normalize("a\nb").is_err());
        assert_eq!(FLOAT.edit_text("2"), "2.0");
        assert_eq!(CHOICE.edit_text(" rgb "), "rgb");
    }

    /// Every declared option has a sane spec and a default (from `default_options`)
    /// that the Settings window would store unchanged.
    #[test]
    fn module_options_match_their_defaults() {
        let mut cfg = crate::config::Config::default();
        for m in crate::modules::all() {
            m.default_options(&mut cfg);
            let mut keys = std::collections::HashSet::new();
            for spec in m.options() {
                let full = format!("{}.{}", m.id(), spec.key);
                assert!(keys.insert(spec.key), "{full} declared twice");
                assert!(!spec.label.is_empty(), "{full} has no label");
                if let OptionKind::Button(label) = spec.kind {
                    // An editor's button: no value of its own to check.
                    assert!(!label.is_empty(), "{full}");
                    continue;
                }
                match spec.kind {
                    OptionKind::Int { min, max, step } => assert!(min <= max && step > 0, "{full}"),
                    OptionKind::Float { min, max, step } => assert!(min <= max && step > 0.0, "{full}"),
                    OptionKind::Choice(c) => assert!(!c.is_empty(), "{full}"),
                    _ => {}
                }
                assert!(cfg.has(&full), "{full} has no default in default_options");
                let value = cfg.str(&full, "");
                assert_eq!(spec.kind.normalize(&value), Ok(value.clone()), "{full}");
            }
        }
    }

    #[test]
    fn decimals_follow_the_step() {
        assert_eq!(decimals(0.5), 1);
        assert_eq!(decimals(0.25), 2);
        assert_eq!(decimals(0.05), 2);
        assert_eq!(decimals(1.0), 1);
    }
}
