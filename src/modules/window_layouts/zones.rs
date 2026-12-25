//! Zone geometry, free of any Win32 call so that it can be unit-tested.
//!
//! Every layout is a grid: column weights times row weights, zones numbered row by row.
//! The built-in templates are fixed grids; a custom layout is written in `config.ini` as
//! percentages (`cols 30 40 30`, `rows 60 40`, or both for a grid).

use windows::Win32::Foundation::RECT;

/// A layout as relative column widths and row heights (any positive numbers).
#[derive(Clone, Debug, PartialEq)]
pub struct Grid {
    pub cols: Vec<u32>,
    pub rows: Vec<u32>,
}

impl Grid {
    pub fn new(cols: &[u32], rows: &[u32]) -> Self {
        Self {
            cols: cols.to_vec(),
            rows: rows.to_vec(),
        }
    }
}

/// The built-in layouts, plus the one written in `config.ini`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Template {
    TwoColumns,
    ThreeColumns,
    TwoRows,
    Grid,
    PriorityGrid,
    Custom,
}

impl Template {
    pub const ALL: [Template; 6] = [
        Template::TwoColumns,
        Template::ThreeColumns,
        Template::TwoRows,
        Template::Grid,
        Template::PriorityGrid,
        Template::Custom,
    ];

    /// Name used in `config.ini`.
    pub fn id(self) -> &'static str {
        match self {
            Template::TwoColumns => "two_columns",
            Template::ThreeColumns => "three_columns",
            Template::TwoRows => "two_rows",
            Template::Grid => "grid",
            Template::PriorityGrid => "priority_grid",
            Template::Custom => "custom",
        }
    }

    /// Name shown in the chooser.
    pub fn label(self) -> &'static str {
        match self {
            Template::TwoColumns => "2 columns",
            Template::ThreeColumns => "3 columns",
            Template::TwoRows => "2 rows",
            Template::Grid => "2 × 2 grid",
            Template::PriorityGrid => "Priority grid",
            Template::Custom => "Custom",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        let id = id.trim().to_ascii_lowercase();
        Self::ALL.into_iter().find(|t| t.id() == id)
    }

    /// The template's grid; `custom` is the layout from `config.ini`, if any.
    pub fn grid(self, custom: Option<&Grid>) -> Option<Grid> {
        Some(match self {
            Template::TwoColumns => Grid::new(&[1, 1], &[1]),
            Template::ThreeColumns => Grid::new(&[1, 1, 1], &[1]),
            Template::TwoRows => Grid::new(&[1], &[1, 1]),
            Template::Grid => Grid::new(&[1, 1], &[1, 1]),
            // A wide centre column for the main window, two narrow ones beside it.
            Template::PriorityGrid => Grid::new(&[1, 2, 1], &[1]),
            Template::Custom => custom?.clone(),
        })
    }
}

/// Reads a custom layout: `cols 30 40 30`, `rows 60 40` or `cols 50 50 rows 70 30`.
/// Numbers are relative sizes (percentages by convention, they need not add up to 100).
pub fn parse_custom(s: &str) -> Result<Grid, String> {
    let mut cols = Vec::new();
    let mut rows = Vec::new();
    // Which list the numbers go to: `Some(false)` columns, `Some(true)` rows.
    let mut into_rows = None;
    for word in s
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|w| !w.is_empty())
    {
        match word.to_ascii_lowercase().as_str() {
            "cols" | "columns" => into_rows = Some(false),
            "rows" => into_rows = Some(true),
            n => {
                let value: u32 = n
                    .trim_end_matches('%')
                    .parse()
                    .map_err(|_| format!("\"{word}\" is not a number"))?;
                if value == 0 || value > 10_000 {
                    return Err(format!("{value} is not a valid size"));
                }
                match into_rows {
                    Some(false) => cols.push(value),
                    Some(true) => rows.push(value),
                    None => return Err("start with \"cols\" or \"rows\"".into()),
                }
            }
        }
    }
    if cols.is_empty() && rows.is_empty() {
        return Err("no sizes".into());
    }
    if cols.len() > 12 || rows.len() > 12 {
        return Err("at most 12 columns and 12 rows".into());
    }
    if cols.is_empty() {
        cols.push(1);
    }
    if rows.is_empty() {
        rows.push(1);
    }
    Ok(Grid { cols, rows })
}

/// Splits `start..end` into one segment per weight, with `gap` pixels before, between
/// and after the segments. Edges are rounded from the cumulative weights, so the
/// segments always end exactly at `end - gap` and never overlap.
fn split(start: i32, end: i32, weights: &[u32], gap: i32) -> Vec<(i32, i32)> {
    let n = weights.len() as i64;
    let total: i64 = weights.iter().map(|&w| w as i64).sum();
    let length = (end - start) as i64;
    // No room for the gaps: drop them rather than produce empty zones.
    let gap = if length - gap as i64 * (n + 1) >= n {
        gap as i64
    } else {
        0
    };
    let room = length - gap * (n + 1);
    let mut out = Vec::with_capacity(weights.len());
    let mut acc = 0i64;
    for (i, &w) in weights.iter().enumerate() {
        let a = start as i64 + gap * (i as i64 + 1) + room * acc / total;
        acc += w as i64;
        let b = start as i64 + gap * (i as i64 + 1) + room * acc / total;
        out.push((a as i32, b as i32));
    }
    out
}

/// The zones of `grid` laid out in `area` (a monitor's work area), row by row, with
/// `spacing` pixels around and between them.
pub fn zones(grid: &Grid, area: RECT, spacing: i32) -> Vec<RECT> {
    if grid.cols.is_empty() || grid.rows.is_empty() {
        return Vec::new();
    }
    let xs = split(area.left, area.right, &grid.cols, spacing.max(0));
    let ys = split(area.top, area.bottom, &grid.rows, spacing.max(0));
    ys.iter()
        .flat_map(|&(top, bottom)| {
            xs.iter().map(move |&(left, right)| RECT {
                left,
                top,
                right,
                bottom,
            })
        })
        .collect()
}

fn contains(r: &RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

/// Squared distance from a point to a rectangle (0 inside).
fn distance2(r: &RECT, x: i32, y: i32) -> i64 {
    let dx = (r.left - x).max(0).max(x - (r.right - 1)) as i64;
    let dy = (r.top - y).max(0).max(y - (r.bottom - 1)) as i64;
    dx * dx + dy * dy
}

/// The zone under a point; in the spacing between zones, the nearest one.
pub fn zone_at(zones: &[RECT], x: i32, y: i32) -> Option<usize> {
    zones.iter().position(|z| contains(z, x, y)).or_else(|| {
        zones
            .iter()
            .enumerate()
            .min_by_key(|(_, z)| distance2(z, x, y))
            .map(|(i, _)| i)
    })
}

fn union(a: RECT, b: RECT) -> RECT {
    RECT {
        left: a.left.min(b.left),
        top: a.top.min(b.top),
        right: a.right.max(b.right),
        bottom: a.bottom.max(b.bottom),
    }
}

fn overlap(a: &RECT, b: &RECT) -> i64 {
    let w = (a.right.min(b.right) - a.left.max(b.left)).max(0) as i64;
    let h = (a.bottom.min(b.bottom) - a.top.max(b.top)).max(0) as i64;
    w * h
}

fn area(r: &RECT) -> i64 {
    ((r.right - r.left).max(0) as i64) * ((r.bottom - r.top).max(0) as i64)
}

/// Spanning from zone `a` to zone `b`: the smallest rectangle covering both and every
/// zone it cuts through, and the zones it covers (for highlighting).
pub fn span(zones: &[RECT], a: usize, b: usize) -> Option<(RECT, Vec<usize>)> {
    let mut r = union(*zones.get(a)?, *zones.get(b)?);
    loop {
        let covered: Vec<usize> = (0..zones.len()).filter(|&i| overlap(&zones[i], &r) > 0).collect();
        let grown = covered.iter().fold(r, |acc, &i| union(acc, zones[i]));
        if grown == r {
            return Some((r, covered));
        }
        r = grown;
    }
}

/// The window rectangle that puts a window's *visible* frame exactly on `target`.
///
/// Since Windows 10, `GetWindowRect` includes invisible resize borders (about 7 px on
/// the left, right and bottom) that DWM does not draw; `frame` is the visible part
/// (`DWMWA_EXTENDED_FRAME_BOUNDS`). The difference is added back around the target.
pub fn compensate(target: RECT, window: RECT, frame: RECT) -> RECT {
    RECT {
        left: target.left - (frame.left - window.left),
        top: target.top - (frame.top - window.top),
        right: target.right + (window.right - frame.right),
        bottom: target.bottom + (window.bottom - frame.bottom),
    }
}

/// The zone a window is in now: the one its frame overlaps best, if the overlap is more
/// than half of their union (so a window that spans or floats belongs to no zone).
pub fn current_zone(zones: &[RECT], frame: RECT) -> Option<usize> {
    zones
        .iter()
        .enumerate()
        .map(|(i, z)| {
            let o = overlap(z, &frame);
            (i, o, area(z) + area(&frame) - o)
        })
        .filter(|&(_, o, u)| u > 0 && o * 2 > u)
        .max_by_key(|&(_, o, _)| o)
        .map(|(i, _, _)| i)
}

/// The zone to move a window to with the keyboard: the next or previous one, wrapping
/// around; a window in no zone goes to the first (or, backwards, the last).
pub fn step(count: usize, current: Option<usize>, forward: bool) -> Option<usize> {
    if count == 0 {
        return None;
    }
    Some(match (current, forward) {
        (Some(i), true) => (i + 1) % count,
        (Some(i), false) => (i + count - 1) % count,
        (None, true) => 0,
        (None, false) => count - 1,
    })
}

/// Keyboard moves across monitors. `counts[m]` is the number of zones of monitor `m`
/// (monitors in left-to-right order); the window is on `monitor`, in zone `current`
/// (`None`: in no zone). Returns the monitor and zone to move to: the next (previous)
/// zone of the same monitor; past its last (first) zone, the first (last) zone of the
/// next (previous) monitor that has zones, wrapping around. A window in no zone goes to
/// the first (last) zone of its own monitor. With one monitor this wraps like [`step`].
pub fn walk(
    counts: &[usize],
    monitor: usize,
    current: Option<usize>,
    forward: bool,
) -> Option<(usize, usize)> {
    let n = counts.len();
    let here = *counts.get(monitor)?;
    match current {
        None if here > 0 => return step(here, None, forward).map(|z| (monitor, z)),
        Some(i) if forward && i + 1 < here => return Some((monitor, i + 1)),
        Some(i) if !forward && i > 0 && i <= here => return Some((monitor, i - 1)),
        _ => {}
    }
    (1..=n).find_map(|k| {
        let m = if forward {
            (monitor + k) % n
        } else {
            (monitor + n - k) % n
        };
        let c = counts[m];
        (c > 0).then(|| (m, if forward { 0 } else { c - 1 }))
    })
}

/// Whether two rectangles match within `tolerance` pixels on every side.
pub fn near(a: &RECT, b: &RECT, tolerance: i32) -> bool {
    (a.left - b.left).abs() <= tolerance
        && (a.top - b.top).abs() <= tolerance
        && (a.right - b.right).abs() <= tolerance
        && (a.bottom - b.bottom).abs() <= tolerance
}

/// Where a window dragged out of a zone goes when it gets back its size from before the
/// snap (`size`, the whole window rectangle): same top, and the cursor (at `cursor_x`)
/// keeps its relative place across the width, so the title bar stays under it.
pub fn restored_rect(window: RECT, size: (i32, i32), cursor_x: i32) -> RECT {
    let width = (window.right - window.left).max(1) as i64;
    let into = (cursor_x - window.left).clamp(0, width as i32) as i64;
    let left = cursor_x - (into * size.0 as i64 / width) as i32;
    RECT {
        left,
        top: window.top,
        right: left + size.0,
        bottom: window.top + size.1,
    }
}

/// A stable name for a monitor, used as a `config.ini` key.
///
/// `interface` is the monitor's device interface name, such as
/// `\\?\DISPLAY#GSM5B7F#5&2a9b1c3&0&UID4352#{e6f07b5f-...}`: the model (`GSM5B7F`) plus the
/// connection (`UID4352`) tell two identical monitors apart and survive restarts and
/// changes of the primary monitor, unlike `\\.\DISPLAY1`, used as a fallback.
pub fn monitor_key(interface: &str, device: &str) -> String {
    let parts: Vec<&str> = interface.split('#').collect();
    let raw = if parts.len() >= 3 && !parts[1].is_empty() {
        let instance = parts[2];
        // Keep only the UID part of the instance when there is one.
        let instance = instance
            .rsplit('&')
            .find(|p| p.to_ascii_lowercase().starts_with("uid"))
            .unwrap_or(instance);
        format!("{}_{}", parts[1], instance)
    } else {
        device.trim_start_matches(['\\', '.']).to_string()
    };
    let mut key: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    if key.is_empty() {
        key.push_str("monitor");
    }
    key
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT {
            left,
            top,
            right,
            bottom,
        }
    }

    fn tuple(r: RECT) -> (i32, i32, i32, i32) {
        (r.left, r.top, r.right, r.bottom)
    }

    #[test]
    fn templates_have_the_expected_zones() {
        let area = rect(0, 0, 1200, 800);
        let count = |t: Template| zones(&t.grid(None).unwrap(), area, 0).len();
        assert_eq!(count(Template::TwoColumns), 2);
        assert_eq!(count(Template::ThreeColumns), 3);
        assert_eq!(count(Template::TwoRows), 2);
        assert_eq!(count(Template::Grid), 4);
        assert_eq!(count(Template::PriorityGrid), 3);
        assert!(Template::Custom.grid(None).is_none());

        let p = zones(&Template::PriorityGrid.grid(None).unwrap(), area, 0);
        assert_eq!(tuple(p[0]), (0, 0, 300, 800));
        assert_eq!(tuple(p[1]), (300, 0, 900, 800), "wide centre column");
        assert_eq!(tuple(p[2]), (900, 0, 1200, 800));

        let g = zones(&Template::Grid.grid(None).unwrap(), area, 0);
        assert_eq!(tuple(g[1]), (600, 0, 1200, 400), "numbered row by row");
        assert_eq!(tuple(g[2]), (0, 400, 600, 800));
    }

    #[test]
    fn template_ids_round_trip() {
        for t in Template::ALL {
            assert_eq!(Template::from_id(t.id()), Some(t));
        }
        assert_eq!(Template::from_id(" Grid "), Some(Template::Grid));
        assert_eq!(Template::from_id("nope"), None);
    }

    #[test]
    fn spacing_goes_around_and_between_zones() {
        let area = rect(100, 50, 1100, 650); // 1000 x 600, offset
        let z = zones(&Template::TwoColumns.grid(None).unwrap(), area, 10);
        // 1000 - 3 * 10 = 970 split in two: 485 each.
        assert_eq!(tuple(z[0]), (110, 60, 595, 640));
        assert_eq!(tuple(z[1]), (605, 60, 1090, 640));
        assert_eq!(z[1].left - z[0].right, 10);
    }

    #[test]
    fn rounding_never_leaves_holes_or_overlaps() {
        let area = rect(0, 0, 1001, 997);
        let grid = parse_custom("cols 33 33 34 rows 1 1 1").unwrap();
        let z = zones(&grid, area, 7);
        assert_eq!(z.len(), 9);
        for row in z.chunks(3) {
            assert_eq!(row[0].left, 7);
            assert_eq!(row[2].right, 1001 - 7);
            assert_eq!(row[1].left - row[0].right, 7);
            assert_eq!(row[2].left - row[1].right, 7);
        }
        assert_eq!(z[8].bottom, 997 - 7);
    }

    #[test]
    fn spacing_is_dropped_when_there_is_no_room() {
        let z = zones(&Grid::new(&[1, 1, 1], &[1]), rect(0, 0, 10, 10), 8);
        assert_eq!(z.len(), 3);
        assert!(z.iter().all(|r| r.right > r.left && r.bottom > r.top));
        assert_eq!((z[0].left, z[2].right), (0, 10));
    }

    #[test]
    fn parses_custom_layouts() {
        assert_eq!(
            parse_custom("cols 30 40 30").unwrap(),
            Grid::new(&[30, 40, 30], &[1])
        );
        assert_eq!(parse_custom("rows 60% 40%").unwrap(), Grid::new(&[1], &[60, 40]));
        assert_eq!(
            parse_custom("Cols 50, 50 rows 70 30").unwrap(),
            Grid::new(&[50, 50], &[70, 30])
        );
        assert!(parse_custom("30 40").is_err());
        assert!(parse_custom("cols 30 x").is_err());
        assert!(parse_custom("cols 0 10").is_err());
        assert!(parse_custom("").is_err());
        let z = zones(&parse_custom("cols 30 40 30").unwrap(), rect(0, 0, 1000, 100), 0);
        assert_eq!(
            z.iter().map(|r| r.right - r.left).collect::<Vec<_>>(),
            [300, 400, 300]
        );
    }

    #[test]
    fn hit_testing_picks_the_zone_or_the_nearest() {
        let z = zones(&Template::Grid.grid(None).unwrap(), rect(0, 0, 1000, 1000), 20);
        assert_eq!(zone_at(&z, 100, 100), Some(0));
        assert_eq!(zone_at(&z, 900, 100), Some(1));
        assert_eq!(zone_at(&z, 100, 900), Some(2));
        assert_eq!(zone_at(&z, 900, 900), Some(3));
        // In the gap between columns, closer to the right one.
        assert_eq!(zone_at(&z, 505, 100), Some(1));
        assert_eq!(zone_at(&z, 495, 100), Some(0));
        // Outside the work area (in the outer spacing).
        assert_eq!(zone_at(&z, 2, 2), Some(0));
        assert_eq!(zone_at(&[], 2, 2), None);
    }

    #[test]
    fn spanning_covers_every_zone_in_between() {
        let area = rect(0, 0, 900, 600);
        let z = zones(&parse_custom("cols 1 1 1 rows 1 1").unwrap(), area, 0);
        let (r, covered) = span(&z, 0, 5).unwrap();
        assert_eq!(tuple(r), (0, 0, 900, 600));
        assert_eq!(covered, [0, 1, 2, 3, 4, 5]);
        let (r, covered) = span(&z, 4, 0).unwrap();
        assert_eq!(tuple(r), (0, 0, 600, 600));
        assert_eq!(covered, [0, 1, 3, 4]);
        let (r, covered) = span(&z, 2, 2).unwrap();
        assert_eq!(tuple(r), tuple(z[2]));
        assert_eq!(covered, [2]);
        assert!(span(&z, 0, 9).is_none());

        // Spacing between spanned zones is filled.
        let z = zones(
            &Template::ThreeColumns.grid(None).unwrap(),
            rect(0, 0, 940, 100),
            10,
        );
        let (r, covered) = span(&z, 0, 1).unwrap();
        assert_eq!((r.left, r.right), (z[0].left, z[1].right));
        assert_eq!(covered, [0, 1]);
    }

    #[test]
    fn compensates_invisible_frame_borders() {
        // Window rect 7 px wider on left/right/bottom than its visible frame.
        let window = rect(93, 200, 907, 607);
        let frame = rect(100, 200, 900, 600);
        let target = rect(0, 0, 960, 1040);
        assert_eq!(tuple(compensate(target, window, frame)), (-7, 0, 967, 1047));
        // No invisible borders: unchanged.
        assert_eq!(tuple(compensate(target, frame, frame)), tuple(target));
    }

    #[test]
    fn finds_the_current_zone_and_steps() {
        let z = zones(
            &Template::ThreeColumns.grid(None).unwrap(),
            rect(0, 0, 900, 600),
            0,
        );
        assert_eq!(current_zone(&z, rect(302, 1, 598, 600)), Some(1));
        assert_eq!(current_zone(&z, rect(0, 0, 600, 600)), None, "spanning two zones");
        assert_eq!(
            current_zone(&z, rect(400, 200, 500, 300)),
            None,
            "small floating window"
        );
        assert_eq!(step(3, Some(1), true), Some(2));
        assert_eq!(step(3, Some(2), true), Some(0));
        assert_eq!(step(3, Some(0), false), Some(2));
        assert_eq!(step(3, None, true), Some(0));
        assert_eq!(step(3, None, false), Some(2));
        assert_eq!(step(0, None, true), None);
    }

    #[test]
    fn keyboard_moves_walk_across_monitors() {
        let counts = [3, 2];
        // Within a monitor.
        assert_eq!(walk(&counts, 0, Some(1), true), Some((0, 2)));
        assert_eq!(walk(&counts, 1, Some(1), false), Some((1, 0)));
        // Past the last zone: the first of the next monitor, and around.
        assert_eq!(walk(&counts, 0, Some(2), true), Some((1, 0)));
        assert_eq!(walk(&counts, 1, Some(1), true), Some((0, 0)));
        // Before the first zone: the last of the previous monitor, and around.
        assert_eq!(walk(&counts, 1, Some(0), false), Some((0, 2)));
        assert_eq!(walk(&counts, 0, Some(0), false), Some((1, 1)));
        // In no zone: its own monitor's first or last zone.
        assert_eq!(walk(&counts, 1, None, true), Some((1, 0)));
        assert_eq!(walk(&counts, 1, None, false), Some((1, 1)));
        // One monitor wraps around like `step`.
        assert_eq!(walk(&[3], 0, Some(2), true), Some((0, 0)));
        assert_eq!(walk(&[3], 0, Some(0), false), Some((0, 2)));
        // Monitors without zones are skipped.
        assert_eq!(walk(&[2, 0, 4], 0, Some(1), true), Some((2, 0)));
        assert_eq!(walk(&[2, 0, 4], 2, Some(0), false), Some((0, 1)));
        assert_eq!(walk(&[0, 2], 0, None, true), Some((1, 0)));
        assert_eq!(walk(&[0, 0], 0, None, true), None);
        assert_eq!(walk(&[], 0, None, true), None);
        assert_eq!(walk(&[2], 3, None, true), None, "unknown monitor");
    }

    #[test]
    fn restoring_keeps_the_title_bar_under_the_cursor() {
        // An 800 px wide snapped window, grabbed at a quarter of its width.
        let window = rect(100, 50, 900, 1050);
        let r = restored_rect(window, (400, 300), 300);
        assert_eq!(tuple(r), (200, 50, 600, 350));
        assert_eq!(300 - r.left, (r.right - r.left) / 4, "still a quarter in");
        // A cursor outside the window is treated as on its edge.
        assert_eq!(tuple(restored_rect(window, (400, 300), 50)), (50, 50, 450, 350));
        assert!(near(&rect(0, 0, 10, 10), &rect(2, -2, 8, 12), 2));
        assert!(!near(&rect(0, 0, 10, 10), &rect(3, 0, 10, 10), 2));
    }

    #[test]
    fn monitor_keys_are_stable_and_ini_safe() {
        let id = r"\\?\DISPLAY#GSM5B7F#5&2a9b1c3&0&UID4352#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}";
        assert_eq!(monitor_key(id, r"\\.\DISPLAY1"), "gsm5b7f_uid4352");
        assert_eq!(monitor_key("", r"\\.\DISPLAY2"), "display2");
        assert_eq!(monitor_key(r"\\?\DISPLAY#DEL40F2#4&abc#{x}", ""), "del40f2_4_abc");
        assert_eq!(monitor_key("", ""), "monitor");
    }
}
