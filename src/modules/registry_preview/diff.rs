//! What a parsed `.reg` file would do, compared with the registry as it is now.
//!
//! [`plan`] folds the file's blocks into one entry per key, in file order, the way an
//! import applies them: a later `"name"=...` replaces an earlier one, `[-key]` wipes the
//! key and its subkeys (and whatever the file set in them before), a key created after
//! such a deletion starts empty. [`compare`] then reads the live registry through the
//! [`Live`] trait (the real, read-only implementation is in `live.rs`; the tests use a
//! fake) and marks every key and value. Everything here is pure.

use std::collections::HashMap;

use super::parse::{
    multi_sz, sz_text, KeyPath, RegData, RegFile, Root, ValueLine, REG_BINARY, REG_DWORD,
    REG_DWORD_BIG_ENDIAN, REG_EXPAND_SZ, REG_LINK, REG_MULTI_SZ, REG_NONE, REG_QWORD, REG_SZ,
};

/// One key of the file, after folding all its blocks together.
#[derive(Clone, Debug, PartialEq)]
pub struct KeyPlan {
    pub path: KeyPath,
    /// Line of the key's first block.
    pub line: usize,
    /// `[-key]`: the key and its subkeys are deleted.
    pub delete: bool,
    /// A `[key]` block comes (after the deletion, if any): the key exists afterwards.
    pub create: bool,
    /// A deletion of this key or of a parent came first: the key starts empty, whatever
    /// the registry holds now.
    pub wiped: bool,
    /// Last operation per value name, in the order the names first appear.
    pub values: Vec<ValueLine>,
}

/// Folds the file's blocks into one [`KeyPlan`] per key.
pub fn plan(file: &RegFile) -> Vec<KeyPlan> {
    let mut plans: Vec<Option<KeyPlan>> = Vec::new();
    let mut index: HashMap<(Root, String), usize> = HashMap::new();
    let mut deleted: Vec<KeyPath> = Vec::new();
    for block in &file.blocks {
        let id = (block.path.root, block.path.folded());
        let i = *index.entry(id).or_insert_with(|| {
            plans.push(Some(KeyPlan {
                path: block.path.clone(),
                line: block.line,
                delete: false,
                create: false,
                wiped: false,
                values: Vec::new(),
            }));
            plans.len() - 1
        });
        if block.delete {
            // Subkeys the file touched before are gone with it.
            for slot in plans.iter_mut() {
                if slot
                    .as_ref()
                    .is_some_and(|p| block.path.contains(&p.path) && !block.path.same(&p.path))
                {
                    let p = slot.take().unwrap_or_else(|| unreachable!());
                    index.remove(&(p.path.root, p.path.folded()));
                }
            }
            if let Some(p) = plans[i].as_mut() {
                p.delete = true;
                p.create = false;
                p.values.clear();
            }
            deleted.push(block.path.clone());
        } else if let Some(p) = plans[i].as_mut() {
            p.create = true;
            if deleted.iter().any(|d| d.contains(&p.path)) {
                p.wiped = true;
            }
            for v in &block.values {
                let folded = v.name.to_lowercase();
                match p.values.iter_mut().find(|e| e.name.to_lowercase() == folded) {
                    Some(existing) => {
                        existing.data = v.data.clone();
                        existing.line = v.line;
                    }
                    None => p.values.push(v.clone()),
                }
            }
        }
    }
    plans.into_iter().flatten().collect()
}

/// A key as it is in the registry now.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LiveKey {
    pub subkeys: u32,
    pub values: u32,
    /// The values asked for, in the same order (`None`: not there).
    pub data: Vec<Option<RegData>>,
}

/// Read-only access to the registry.
pub trait Live {
    /// The key at `path` with the values called `names` (`""` is the default value), or
    /// `None` when the key does not exist.
    fn key(&self, path: &KeyPath, names: &[&str]) -> Option<LiveKey>;
}

#[derive(Clone, Debug, PartialEq)]
pub enum KeyStatus {
    /// Created by the import.
    New,
    /// Already there; values may change.
    Existing,
    /// Deleted with its subkeys; the counts are what it holds now.
    Delete { subkeys: u32, values: u32 },
    /// To be deleted, but it does not exist.
    DeleteAbsent,
    /// Exists, deleted and then created again with only the file's values.
    Replace { subkeys: u32, values: u32 },
}

#[derive(Clone, Debug, PartialEq)]
pub enum ValueStatus {
    New,
    /// The current data.
    Changed(RegData),
    Same,
    /// Removed; the current data.
    Delete(RegData),
    /// To be removed, but not there.
    DeleteAbsent,
}

impl ValueStatus {
    pub fn is_change(&self) -> bool {
        matches!(
            self,
            ValueStatus::New | ValueStatus::Changed(_) | ValueStatus::Delete(_)
        )
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct KeyResult {
    pub status: KeyStatus,
    /// Parallel to [`KeyPlan::values`].
    pub values: Vec<ValueStatus>,
}

impl KeyResult {
    /// Whether importing changes anything in this key.
    pub fn has_changes(&self) -> bool {
        matches!(
            self.status,
            KeyStatus::New | KeyStatus::Delete { .. } | KeyStatus::Replace { .. }
        ) || self.values.iter().any(ValueStatus::is_change)
    }
}

/// Whether two values hold the same thing. Strings compare as text (with or without
/// their terminating NUL), lists as lists, anything else byte for byte.
pub fn same_data(a: &RegData, b: &RegData) -> bool {
    if a.kind != b.kind {
        return false;
    }
    match a.kind {
        REG_SZ | REG_EXPAND_SZ => sz_text(&a.bytes) == sz_text(&b.bytes),
        REG_MULTI_SZ => multi_sz(&a.bytes) == multi_sz(&b.bytes),
        _ => a.bytes == b.bytes,
    }
}

pub fn compare(plans: &[KeyPlan], live: &dyn Live) -> Vec<KeyResult> {
    plans
        .iter()
        .map(|p| {
            let names: Vec<&str> = p.values.iter().map(|v| v.name.as_str()).collect();
            // A key wiped by a parent's deletion is compared with nothing; a key deleted
            // itself still needs to know whether it exists now.
            let now = if p.wiped && !p.delete {
                None
            } else {
                live.key(&p.path, &names)
            };
            let (status, baseline) = match (&now, p.delete, p.create) {
                (Some(k), true, false) => (
                    KeyStatus::Delete {
                        subkeys: k.subkeys,
                        values: k.values,
                    },
                    None,
                ),
                (None, true, false) => (KeyStatus::DeleteAbsent, None),
                (Some(k), true, true) => (
                    KeyStatus::Replace {
                        subkeys: k.subkeys,
                        values: k.values,
                    },
                    None,
                ),
                (Some(k), false, _) => (KeyStatus::Existing, Some(k)),
                (None, _, _) => (KeyStatus::New, None),
            };
            let values = p
                .values
                .iter()
                .enumerate()
                .map(|(i, v)| {
                    let old = baseline.and_then(|k| k.data.get(i).cloned().flatten());
                    match (&v.data, old) {
                        (Some(_), None) => ValueStatus::New,
                        (Some(new), Some(old)) if same_data(new, &old) => ValueStatus::Same,
                        (Some(_), Some(old)) => ValueStatus::Changed(old),
                        (None, Some(old)) => ValueStatus::Delete(old),
                        (None, None) => ValueStatus::DeleteAbsent,
                    }
                })
                .collect();
            KeyResult { status, values }
        })
        .collect()
}

/// The counts for the summary bar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub keys: usize,
    pub values: usize,
    /// New values and new keys.
    pub new: usize,
    pub changed: usize,
    /// Values removed, and existing keys deleted (or replaced).
    pub deleted: usize,
}

impl Summary {
    pub fn text(&self) -> String {
        let plural = |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
        format!(
            "{}, {}: {} new, {} changed, {} deleted",
            plural(self.keys, "key", "keys"),
            plural(self.values, "value", "values"),
            self.new,
            self.changed,
            self.deleted
        )
    }

    pub fn has_changes(&self) -> bool {
        self.new + self.changed + self.deleted > 0
    }
}

pub fn summarize(plans: &[KeyPlan], results: &[KeyResult]) -> Summary {
    let mut s = Summary {
        keys: plans.len(),
        values: plans.iter().map(|p| p.values.len()).sum(),
        ..Default::default()
    };
    for r in results {
        match r.status {
            KeyStatus::New => s.new += 1,
            KeyStatus::Delete { .. } | KeyStatus::Replace { .. } => s.deleted += 1,
            KeyStatus::Existing | KeyStatus::DeleteAbsent => {}
        }
        for v in &r.values {
            match v {
                ValueStatus::New => s.new += 1,
                ValueStatus::Changed(_) => s.changed += 1,
                ValueStatus::Delete(_) => s.deleted += 1,
                ValueStatus::Same | ValueStatus::DeleteAbsent => {}
            }
        }
    }
    s
}

// ---------------------------------------------------------------------------
// Readable values

pub fn type_name(kind: u32) -> String {
    match kind {
        REG_NONE => "REG_NONE".into(),
        REG_SZ => "REG_SZ".into(),
        REG_EXPAND_SZ => "REG_EXPAND_SZ".into(),
        REG_BINARY => "REG_BINARY".into(),
        REG_DWORD => "REG_DWORD".into(),
        REG_DWORD_BIG_ENDIAN => "REG_DWORD_BIG_ENDIAN".into(),
        REG_LINK => "REG_LINK".into(),
        REG_MULTI_SZ => "REG_MULTI_SZ".into(),
        8 => "REG_RESOURCE_LIST".into(),
        9 => "REG_FULL_RESOURCE_DESCRIPTOR".into(),
        10 => "REG_RESOURCE_REQUIREMENTS_LIST".into(),
        REG_QWORD => "REG_QWORD".into(),
        other => format!("type 0x{other:x}"),
    }
}

/// Binary data shown as at most this many lines of 16 bytes.
const DUMP_LINES: usize = 6;

/// The data as lines of readable text: strings in quotes (a list one per line), numbers
/// in hex and decimal, anything else as a hex dump.
pub fn describe(data: &RegData) -> Vec<String> {
    let b = &data.bytes;
    match data.kind {
        REG_SZ | REG_EXPAND_SZ | REG_LINK => {
            let text = sz_text(b);
            let mut lines: Vec<String> = text
                .split('\n')
                .map(|l| l.trim_end_matches('\r').to_string())
                .collect();
            if let Some(first) = lines.first_mut() {
                first.insert(0, '"');
            }
            if let Some(last) = lines.last_mut() {
                last.push('"');
            }
            lines
        }
        REG_MULTI_SZ => {
            let items = multi_sz(b);
            if items.is_empty() {
                vec!["(empty list)".into()]
            } else {
                items.into_iter().map(|s| format!("\"{s}\"")).collect()
            }
        }
        REG_DWORD if b.len() == 4 => {
            let v = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            vec![format!("0x{v:08x} ({v})")]
        }
        REG_DWORD_BIG_ENDIAN if b.len() == 4 => {
            let v = u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
            vec![format!("0x{v:08x} ({v})")]
        }
        REG_QWORD if b.len() == 8 => {
            let mut a = [0u8; 8];
            a.copy_from_slice(b);
            let v = u64::from_le_bytes(a);
            vec![format!("0x{v:016x} ({v})")]
        }
        _ => hex_dump(b),
    }
}

fn hex_dump(b: &[u8]) -> Vec<String> {
    if b.is_empty() {
        return vec!["(zero-length binary value)".into()];
    }
    let mut lines: Vec<String> = b
        .chunks(16)
        .take(DUMP_LINES)
        .map(|c| c.iter().map(|x| format!("{x:02x}")).collect::<Vec<_>>().join(" "))
        .collect();
    if b.len() > 16 * DUMP_LINES {
        lines.push(format!("… {} bytes in total", b.len()));
    }
    lines
}

// ---------------------------------------------------------------------------
// The key tree

/// One row of the tree of keys on the left.
#[derive(Clone, Debug, PartialEq)]
pub struct TreeRow {
    /// One name, or several joined by `\` when a parent only leads to one child.
    pub label: String,
    pub path: KeyPath,
    pub depth: usize,
    /// The file's key at this row; `None` for a parent shown only to group its subkeys.
    pub plan: Option<usize>,
    /// Importing changes this key.
    pub changed: bool,
    /// Importing changes this key or one below it.
    pub subtree_changed: bool,
}

struct Node {
    name: String,
    path: KeyPath,
    children: Vec<usize>,
    plan: Option<usize>,
}

/// The file's keys as a tree, roots in a fixed order and children by name. A parent
/// that is not in the file and leads to a single child is merged into it.
pub fn build_tree(plans: &[KeyPlan], changed: &[bool]) -> Vec<TreeRow> {
    let mut nodes: Vec<Node> = Vec::new();
    let mut roots: Vec<(Root, usize)> = Vec::new();
    let mut lookup: HashMap<(usize, String), usize> = HashMap::new();
    for (pi, p) in plans.iter().enumerate() {
        let mut at = match roots.iter().find(|(r, _)| *r == p.path.root) {
            Some(&(_, n)) => n,
            None => {
                nodes.push(Node {
                    name: p.path.root.name().to_string(),
                    path: KeyPath {
                        root: p.path.root,
                        path: String::new(),
                    },
                    children: Vec::new(),
                    plan: None,
                });
                roots.push((p.path.root, nodes.len() - 1));
                nodes.len() - 1
            }
        };
        for comp in p.path.components() {
            let key = (at, comp.to_lowercase());
            at = match lookup.get(&key) {
                Some(&n) => n,
                None => {
                    let path = nodes[at].path.child(comp);
                    nodes.push(Node {
                        name: comp.to_string(),
                        path,
                        children: Vec::new(),
                        plan: None,
                    });
                    let n = nodes.len() - 1;
                    nodes[at].children.push(n);
                    lookup.insert(key, n);
                    n
                }
            };
        }
        nodes[at].plan = Some(pi);
    }
    for n in 0..nodes.len() {
        let mut kids = std::mem::take(&mut nodes[n].children);
        kids.sort_by_cached_key(|&k| nodes[k].name.to_lowercase());
        nodes[n].children = kids;
    }
    roots.sort_by_key(|(r, _)| *r);

    let own = |n: &Node| n.plan.is_some_and(|p| changed.get(p).copied().unwrap_or(false));
    // Subtree flags, children before parents (children always have larger indices).
    let mut sub = vec![false; nodes.len()];
    for n in (0..nodes.len()).rev() {
        sub[n] = own(&nodes[n]) || nodes[n].children.iter().any(|&c| sub[c]);
    }

    let mut rows = Vec::new();
    // Explicit stack: (node, depth), children pushed in reverse to come out in order.
    let mut stack: Vec<(usize, usize)> = roots.iter().rev().map(|&(_, n)| (n, 0)).collect();
    while let Some((mut n, depth)) = stack.pop() {
        let mut label = nodes[n].name.clone();
        while nodes[n].plan.is_none() && nodes[n].children.len() == 1 {
            n = nodes[n].children[0];
            label.push('\\');
            label.push_str(&nodes[n].name);
        }
        rows.push(TreeRow {
            label,
            path: nodes[n].path.clone(),
            depth,
            plan: nodes[n].plan,
            changed: own(&nodes[n]),
            subtree_changed: sub[n],
        });
        for &c in nodes[n].children.iter().rev() {
            stack.push((c, depth + 1));
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::super::parse::{parse_text, REG_BINARY};
    use super::*;

    /// A registry in memory.
    #[derive(Default)]
    struct Fake {
        keys: HashMap<String, (u32, HashMap<String, RegData>)>,
    }

    impl Fake {
        fn with(mut self, key: &str, subkeys: u32, values: &[(&str, RegData)]) -> Self {
            let p = KeyPath::parse(key).unwrap();
            let map = values
                .iter()
                .map(|(n, d)| (n.to_lowercase(), d.clone()))
                .collect();
            self.keys.insert(p.display().to_lowercase(), (subkeys, map));
            self
        }
    }

    impl Live for Fake {
        fn key(&self, path: &KeyPath, names: &[&str]) -> Option<LiveKey> {
            let (subkeys, values) = self.keys.get(&path.display().to_lowercase())?;
            Some(LiveKey {
                subkeys: *subkeys,
                values: values.len() as u32,
                data: names
                    .iter()
                    .map(|n| values.get(&n.to_lowercase()).cloned())
                    .collect(),
            })
        }
    }

    fn sz(s: &str) -> RegData {
        RegData::string(REG_SZ, s)
    }

    fn run(text: &str, live: &Fake) -> (Vec<KeyPlan>, Vec<KeyResult>) {
        let file = parse_text(text).unwrap();
        assert!(file.errors.is_empty(), "{:?}", file.errors);
        let plans = plan(&file);
        let results = compare(&plans, live);
        (plans, results)
    }

    #[test]
    fn marks_values_new_changed_same_and_deleted() {
        let live = Fake::default().with(
            "HKCU\\Software\\App",
            2,
            &[
                ("Same", sz("x")),
                ("Changed", RegData::dword(1)),
                ("Gone", sz("bye")),
                ("", sz("old default")),
                ("TypeChange", sz("1")),
            ],
        );
        let text = "REGEDIT4\n[HKEY_CURRENT_USER\\Software\\App]\n\"Same\"=\"x\"\n\"Changed\"=dword:2\n\"New\"=\"n\"\n\"Gone\"=-\n\"Absent\"=-\n@=\"new default\"\n\"TypeChange\"=dword:1\n";
        let (plans, results) = run(text, &live);
        assert_eq!(plans.len(), 1);
        let r = &results[0];
        assert_eq!(r.status, KeyStatus::Existing);
        assert_eq!(
            r.values,
            vec![
                ValueStatus::Same,
                ValueStatus::Changed(RegData::dword(1)),
                ValueStatus::New,
                ValueStatus::Delete(sz("bye")),
                ValueStatus::DeleteAbsent,
                ValueStatus::Changed(sz("old default")),
                ValueStatus::Changed(sz("1")),
            ]
        );
        assert!(r.has_changes());
        let s = summarize(&plans, &results);
        assert_eq!(
            s,
            Summary {
                keys: 1,
                values: 7,
                new: 1,
                changed: 3,
                deleted: 1
            }
        );
        assert_eq!(s.text(), "1 key, 7 values: 1 new, 3 changed, 1 deleted");
    }

    #[test]
    fn marks_keys() {
        let live = Fake::default()
            .with("HKLM\\SOFTWARE\\Old", 3, &[("a", sz("1")), ("b", sz("2"))])
            .with("HKLM\\SOFTWARE\\Redo", 1, &[("keep", sz("k"))])
            .with("HKCU\\Same", 0, &[("v", sz("v"))]);
        let text = "REGEDIT4\n\
[-HKLM\\SOFTWARE\\Old]\n\
[-HKLM\\SOFTWARE\\NeverThere]\n\
[HKCU\\Brand\\New]\n\"v\"=\"v\"\n\
[-HKLM\\SOFTWARE\\Redo]\n[HKLM\\SOFTWARE\\Redo]\n\"keep\"=\"k\"\n\
[HKCU\\Same]\n\"v\"=\"v\"\n";
        let (plans, results) = run(text, &live);
        let status: Vec<&KeyStatus> = results.iter().map(|r| &r.status).collect();
        assert_eq!(
            status,
            [
                &KeyStatus::Delete {
                    subkeys: 3,
                    values: 2
                },
                &KeyStatus::DeleteAbsent,
                &KeyStatus::New,
                &KeyStatus::Replace {
                    subkeys: 1,
                    values: 1
                },
                &KeyStatus::Existing,
            ]
        );
        // After a replace the old values do not count: "keep" is new again.
        assert_eq!(results[3].values, [ValueStatus::New]);
        assert_eq!(results[2].values, [ValueStatus::New]);
        assert!(!results[1].has_changes());
        assert!(!results[4].has_changes());
        let s = summarize(&plans, &results);
        assert_eq!((s.new, s.changed, s.deleted), (3, 0, 2));
        assert!(s.has_changes());
        assert_eq!(s.text(), "5 keys, 3 values: 3 new, 0 changed, 2 deleted");
    }

    #[test]
    fn folds_repeated_blocks_and_parent_deletions() {
        let live = Fake::default()
            .with("HKCU\\A", 1, &[])
            .with("HKCU\\A\\B", 0, &[("x", sz("live"))]);
        let text = "REGEDIT4\n\
[HKCU\\A\\B]\n\"x\"=\"1\"\n\"y\"=\"1\"\n\
[hkcu\\a\\b]\n\"X\"=\"2\"\n\
[HKCU\\Other]\n\"o\"=\"o\"\n\
[HKCU\\Other]\n\"o\"=-\n";
        let (plans, results) = run(text, &live);
        assert_eq!(plans.len(), 2);
        // The later "X" replaced "x" (names ignore case), keeping its place.
        assert_eq!(plans[0].values.len(), 2);
        assert_eq!(plans[0].values[0].data, Some(sz("2")));
        assert_eq!(plans[0].values[0].line, 6);
        assert_eq!(results[0].values[0], ValueStatus::Changed(sz("live")));
        assert_eq!(plans[1].values[0].data, None);
        assert_eq!(results[1].status, KeyStatus::New);
        assert_eq!(results[1].values, [ValueStatus::DeleteAbsent]);

        // Deleting a parent drops what the file set below it before, and keys created
        // below it afterwards start empty even though they exist now.
        let text = "REGEDIT4\n\
[HKCU\\A\\B]\n\"x\"=\"1\"\n\
[-HKCU\\A]\n\
[HKCU\\A\\B]\n\"x\"=\"live\"\n";
        let (plans, results) = run(text, &live);
        assert_eq!(plans.len(), 2);
        assert!(plans[0].delete && !plans[0].create);
        assert_eq!(plans[1].path.path, "A\\B");
        assert!(plans[1].wiped && plans[1].create && !plans[1].delete);
        assert_eq!(
            results[0].status,
            KeyStatus::Delete {
                subkeys: 1,
                values: 0
            }
        );
        assert_eq!(results[1].status, KeyStatus::New);
        assert_eq!(results[1].values, [ValueStatus::New]);

        // Values set and then the key deleted: nothing left to set.
        let text = "REGEDIT4\n[HKCU\\A]\n\"v\"=\"1\"\n[-HKCU\\A]\n";
        let (plans, _) = run(text, &live);
        assert_eq!(plans.len(), 1);
        assert!(plans[0].values.is_empty() && plans[0].delete && !plans[0].create);
    }

    #[test]
    fn compares_strings_loosely_and_the_rest_exactly() {
        // Without the terminating NUL, as some programs write them.
        let bare = RegData {
            kind: REG_SZ,
            bytes: vec![b'a', 0],
        };
        assert!(same_data(&bare, &sz("a")));
        assert!(!same_data(&sz("a"), &RegData::string(REG_EXPAND_SZ, "a")));
        let list = |b: &[u8]| RegData {
            kind: REG_MULTI_SZ,
            bytes: b.to_vec(),
        };
        assert!(same_data(&list(&[b'a', 0, 0, 0]), &list(&[b'a', 0, 0, 0, 0, 0])));
        assert!(!same_data(&list(&[b'a', 0]), &list(&[b'b', 0])));
        let bin = |b: &[u8]| RegData {
            kind: REG_BINARY,
            bytes: b.to_vec(),
        };
        assert!(same_data(&bin(&[1, 2]), &bin(&[1, 2])));
        assert!(!same_data(&bin(&[1, 2]), &bin(&[1, 2, 0])));
    }

    #[test]
    fn describes_values_readably() {
        assert_eq!(describe(&sz("hello")), ["\"hello\""]);
        assert_eq!(describe(&sz("two\r\nlines")), ["\"two", "lines\""]);
        assert_eq!(describe(&RegData::dword(42)), ["0x0000002a (42)"]);
        assert_eq!(
            describe(&RegData {
                kind: REG_QWORD,
                bytes: 300u64.to_le_bytes().to_vec()
            }),
            ["0x000000000000012c (300)"]
        );
        assert_eq!(
            describe(&RegData {
                kind: REG_DWORD_BIG_ENDIAN,
                bytes: vec![0, 0, 1, 0]
            }),
            ["0x00000100 (256)"]
        );
        let list = RegData {
            kind: REG_MULTI_SZ,
            bytes: "a\0bc\0\0".encode_utf16().flat_map(u16::to_le_bytes).collect(),
        };
        assert_eq!(describe(&list), ["\"a\"", "\"bc\""]);
        assert_eq!(
            describe(&RegData {
                kind: REG_MULTI_SZ,
                bytes: vec![0, 0]
            }),
            ["(empty list)"]
        );
        // A DWORD of the wrong size falls back to hex.
        assert_eq!(
            describe(&RegData {
                kind: REG_DWORD,
                bytes: vec![1, 2]
            }),
            ["01 02"]
        );
        let big = RegData {
            kind: REG_BINARY,
            bytes: (0..200u8).collect(),
        };
        let lines = describe(&big);
        assert_eq!(lines.len(), DUMP_LINES + 1);
        assert!(lines[0].starts_with("00 01 02"));
        assert_eq!(lines.last().unwrap(), "… 200 bytes in total");
        assert_eq!(
            describe(&RegData {
                kind: REG_NONE,
                bytes: vec![]
            }),
            ["(zero-length binary value)"]
        );
        assert_eq!(type_name(REG_EXPAND_SZ), "REG_EXPAND_SZ");
        assert_eq!(type_name(0x1234), "type 0x1234");
    }

    #[test]
    fn builds_a_compact_tree() {
        let text = "REGEDIT4\n\
[HKEY_LOCAL_MACHINE\\SOFTWARE\\Vendor\\App]\n\
[HKEY_CURRENT_USER\\Software\\Vendor\\App\\Settings]\n\
[HKEY_CURRENT_USER\\Software\\Vendor\\App]\n\
[HKEY_CURRENT_USER\\Software\\Vendor\\Zeta]\n\
[HKEY_CURRENT_USER\\Software\\Vendor\\alpha]\n";
        let file = parse_text(text).unwrap();
        let plans = plan(&file);
        let changed = [false, true, false, false, false];
        let rows = build_tree(&plans, &changed);
        let view: Vec<(usize, &str, Option<usize>)> =
            rows.iter().map(|r| (r.depth, r.label.as_str(), r.plan)).collect();
        assert_eq!(
            view,
            [
                (0, "HKEY_CURRENT_USER\\Software\\Vendor", None),
                (1, "alpha", Some(4)),
                (1, "App", Some(2)),
                (2, "Settings", Some(1)),
                (1, "Zeta", Some(3)),
                (0, "HKEY_LOCAL_MACHINE\\SOFTWARE\\Vendor\\App", Some(0)),
            ]
        );
        assert_eq!(rows[0].path.display(), "HKEY_CURRENT_USER\\Software\\Vendor");
        assert_eq!(
            rows[3].path.display(),
            "HKEY_CURRENT_USER\\Software\\Vendor\\App\\Settings"
        );
        let sub: Vec<bool> = rows.iter().map(|r| r.subtree_changed).collect();
        assert_eq!(sub, [true, false, true, true, false, false]);
        assert!(rows[3].changed && !rows[2].changed);
        assert!(build_tree(&[], &[]).is_empty());
    }
}
