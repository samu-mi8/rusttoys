//! Unit conversion for the launcher's calculator: `10 km in mi`, `100 f to c`,
//! `2 GB in MB`. Length, mass, temperature, volume and data sizes; no currencies.
//!
//! The value may be a calculation (`2+3 km to mi`) and use `,` as decimal separator.

use super::calc;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Length,
    Mass,
    Temperature,
    Volume,
    Data,
}

struct Unit {
    /// What the result is labelled with.
    symbol: &'static str,
    /// Lowercase names it is typed as.
    names: &'static [&'static str],
    kind: Kind,
    /// `base = value * factor + offset`, the base being m, kg, K, l or bytes.
    factor: f64,
    offset: f64,
}

const fn unit(symbol: &'static str, names: &'static [&'static str], kind: Kind, factor: f64) -> Unit {
    Unit {
        symbol,
        names,
        kind,
        factor,
        offset: 0.0,
    }
}

use Kind::{Data, Length, Mass, Temperature, Volume};

const UNITS: &[Unit] = &[
    // Length, in metres.
    unit("m", &["m", "meter", "meters", "metre", "metres"], Length, 1.0),
    unit(
        "km",
        &["km", "kilometer", "kilometers", "kilometre", "kilometres"],
        Length,
        1e3,
    ),
    unit(
        "cm",
        &["cm", "centimeter", "centimeters", "centimetre", "centimetres"],
        Length,
        1e-2,
    ),
    unit(
        "mm",
        &["mm", "millimeter", "millimeters", "millimetre", "millimetres"],
        Length,
        1e-3,
    ),
    unit(
        "µm",
        &["µm", "um", "micrometer", "micrometers", "micron", "microns"],
        Length,
        1e-6,
    ),
    unit("nm", &["nm", "nanometer", "nanometers"], Length, 1e-9),
    unit("mi", &["mi", "mile", "miles"], Length, 1609.344),
    unit("yd", &["yd", "yard", "yards"], Length, 0.9144),
    unit("ft", &["ft", "foot", "feet"], Length, 0.3048),
    unit("in", &["in", "inch", "inches"], Length, 0.0254),
    unit("nmi", &["nmi"], Length, 1852.0),
    // Mass, in kilograms.
    unit("kg", &["kg", "kilogram", "kilograms", "kilo", "kilos"], Mass, 1.0),
    unit("g", &["g", "gram", "grams", "gramme", "grammes"], Mass, 1e-3),
    unit("mg", &["mg", "milligram", "milligrams"], Mass, 1e-6),
    unit("µg", &["µg", "ug", "microgram", "micrograms"], Mass, 1e-9),
    unit("t", &["t", "tonne", "tonnes"], Mass, 1e3),
    unit("lb", &["lb", "lbs", "pound", "pounds"], Mass, 0.453_592_37),
    unit("oz", &["oz", "ounce", "ounces"], Mass, 0.028_349_523_125),
    unit("st", &["st", "stone", "stones"], Mass, 6.350_293_18),
    // Temperature, in kelvin.
    Unit {
        symbol: "°C",
        names: &["c", "celsius"],
        kind: Temperature,
        factor: 1.0,
        offset: 273.15,
    },
    Unit {
        symbol: "°F",
        names: &["f", "fahrenheit"],
        kind: Temperature,
        factor: 5.0 / 9.0,
        offset: 273.15 - 32.0 * 5.0 / 9.0,
    },
    unit("K", &["k", "kelvin"], Temperature, 1.0),
    // Volume, in litres (US customary units).
    unit("l", &["l", "liter", "liters", "litre", "litres"], Volume, 1.0),
    unit(
        "ml",
        &["ml", "milliliter", "milliliters", "millilitre", "millilitres"],
        Volume,
        1e-3,
    ),
    unit("cl", &["cl"], Volume, 1e-2),
    unit("dl", &["dl"], Volume, 1e-1),
    unit("m³", &["m3"], Volume, 1e3),
    unit("cm³", &["cm3", "cc"], Volume, 1e-3),
    unit("gal", &["gal", "gallon", "gallons"], Volume, 3.785_411_784),
    unit("qt", &["qt", "quart", "quarts"], Volume, 0.946_352_946),
    unit("pt", &["pt", "pint", "pints"], Volume, 0.473_176_473),
    unit("cup", &["cup", "cups"], Volume, 0.236_588_236_5),
    unit("fl oz", &["floz"], Volume, 0.029_573_529_562_5),
    unit("tbsp", &["tbsp"], Volume, 0.014_786_764_781_25),
    unit("tsp", &["tsp"], Volume, 0.004_928_921_593_75),
    // Data, in bytes: KB, MB... are decimal (as drive makers count), KiB, MiB... binary.
    unit("B", &["b", "byte", "bytes"], Data, 1.0),
    unit("KB", &["kb"], Data, 1e3),
    unit("MB", &["mb"], Data, 1e6),
    unit("GB", &["gb"], Data, 1e9),
    unit("TB", &["tb"], Data, 1e12),
    unit("PB", &["pb"], Data, 1e15),
    unit("KiB", &["kib"], Data, 1024.0),
    unit("MiB", &["mib"], Data, 1_048_576.0),
    unit("GiB", &["gib"], Data, 1_073_741_824.0),
    unit("TiB", &["tib"], Data, 1_099_511_627_776.0),
    unit("bit", &["bit", "bits"], Data, 0.125),
    unit("kbit", &["kbit"], Data, 125.0),
    unit("Mbit", &["mbit"], Data, 125_000.0),
    unit("Gbit", &["gbit"], Data, 125_000_000.0),
];

/// The unit typed as `name` (lowercase; a leading `°` and `³` are accepted).
fn find(name: &str) -> Option<&'static Unit> {
    let name = name.trim();
    let name = name.strip_prefix('°').unwrap_or(name).replace('³', "3");
    if name.is_empty() {
        return None;
    }
    UNITS.iter().find(|u| u.names.contains(&name.as_str()))
}

/// A number (`1,5` or `1.5`) or a calculation.
fn value(s: &str) -> Option<f64> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    // `calc::eval` leaves bare numbers alone (they are not calculations).
    let plain = s.replace(',', ".");
    if plain
        .chars()
        .all(|c| c.is_ascii_digit() || c == '.' || c == '-' || c == '+')
    {
        if let Ok(v) = plain.parse::<f64>() {
            return Some(v);
        }
    }
    calc::eval(s)
}

/// Converts `<value> <unit> in|to <unit>`: the result and the unit's symbol.
pub fn convert(input: &str) -> Option<(f64, &'static str)> {
    let q = input.trim().to_lowercase();
    // The last " in " or " to ": "10 in in cm" converts inches.
    let (at, sep) = [" in ", " to "]
        .iter()
        .filter_map(|sep| q.rfind(sep).map(|i| (i, sep.len())))
        .max_by_key(|&(i, _)| i)?;
    let to = find(&q[at + sep..])?;
    let left = q[..at].trim();
    // The shortest ending of the left side that is a unit with a value before it:
    // "10 km" tries "m" (value "10 k": no), then "km".
    let (amount, from) = left
        .char_indices()
        .rev()
        .find_map(|(i, _)| Some((value(&left[..i])?, find(&left[i..])?)))?;
    if from.kind != to.kind {
        return None;
    }
    let base = amount * from.factor + from.offset;
    let result = (base - to.offset) / to.factor;
    result.is_finite().then(|| (significant(result, 6), to.symbol))
}

/// `v` rounded to `digits` significant digits, so conversions read `6.21371`, not
/// `6.2137119224`.
fn significant(v: f64, digits: i32) -> f64 {
    if v == 0.0 {
        return 0.0;
    }
    let scale = 10f64.powi(digits - 1 - v.abs().log10().floor() as i32);
    if !scale.is_finite() || scale == 0.0 {
        return v;
    }
    (v * scale).round() / scale
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conv(s: &str) -> Option<(f64, &'static str)> {
        convert(s)
    }

    #[test]
    fn lengths() {
        assert_eq!(conv("10 km in mi"), Some((6.21371, "mi")));
        assert_eq!(conv("10km to mi"), Some((6.21371, "mi")));
        assert_eq!(conv("1 mi in km"), Some((1.60934, "km")));
        assert_eq!(conv("6 ft to cm"), Some((182.88, "cm")));
        assert_eq!(
            conv("10 in in cm"),
            Some((25.4, "cm")),
            "inches, then the keyword"
        );
        assert_eq!(conv("2,54 cm to in"), Some((1.0, "in")), "decimal comma");
        assert_eq!(conv("1 m in mm"), Some((1000.0, "mm")));
    }

    #[test]
    fn masses_and_volumes() {
        assert_eq!(conv("1 kg in lb"), Some((2.20462, "lb")));
        assert_eq!(conv("16 oz to lb"), Some((1.0, "lb")));
        assert_eq!(conv("1,5 kg in g"), Some((1500.0, "g")));
        assert_eq!(conv("1 gal in l"), Some((3.78541, "l")));
        assert_eq!(conv("500 ml to cups"), Some((2.11338, "cup")));
        assert_eq!(conv("1 m3 in l"), Some((1000.0, "l")));
    }

    #[test]
    fn temperatures() {
        assert_eq!(conv("100 f to c"), Some((37.7778, "°C")));
        assert_eq!(conv("100 c to f"), Some((212.0, "°F")));
        assert_eq!(conv("-40 °C in °F"), Some((-40.0, "°F")));
        assert_eq!(conv("0 k to c"), Some((-273.15, "°C")));
        assert_eq!(conv("20 celsius in kelvin"), Some((293.15, "K")));
    }

    #[test]
    fn data_sizes() {
        assert_eq!(conv("2 GB in MB"), Some((2000.0, "MB")));
        assert_eq!(conv("1 GiB to MiB"), Some((1024.0, "MiB")));
        assert_eq!(conv("1 GB in GiB"), Some((0.931323, "GiB")));
        assert_eq!(conv("100 mbit to mb"), Some((12.5, "MB")));
        assert_eq!(conv("1 byte in bits"), Some((8.0, "bit")));
    }

    #[test]
    fn values_can_be_calculations() {
        assert_eq!(conv("2+3 km in m"), Some((5000.0, "m")));
        assert_eq!(conv("(1+1)*1,5 kg to g"), Some((3000.0, "g")));
    }

    #[test]
    fn not_a_conversion() {
        assert_eq!(conv("10 km in kg"), None, "different kinds");
        assert_eq!(conv("photos in google"), None);
        assert_eq!(conv("notes to m"), None);
        assert_eq!(conv("km in mi"), None, "no value");
        assert_eq!(conv("10 km in"), None);
        assert_eq!(conv("10 parsecs in km"), None);
        assert_eq!(conv("10 km mi"), None);
    }
}
