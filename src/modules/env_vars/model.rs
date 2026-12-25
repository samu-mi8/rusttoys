//! Pure logic of the Environment Variables editor, kept free of Win32 so it can be tested
//! on in-memory data: value types, PATH-like lists, the diff that a save applies and its
//! text form for the elevated helper.

/// Which set of variables: `HKCU\Environment` or the machine-wide one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    User,
    System,
}

/// The registry type of a value: `REG_SZ`, or `REG_EXPAND_SZ` whose `%NAME%` references
/// are expanded when the environment is built.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Sz,
    Expand,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Kind::Sz => "sz",
            Kind::Expand => "expand",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        match s {
            "sz" => Some(Kind::Sz),
            "expand" => Some(Kind::Expand),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Var {
    pub name: String,
    pub kind: Kind,
    pub value: String,
}

#[cfg(test)]
impl Var {
    pub fn new(name: &str, kind: Kind, value: &str) -> Self {
        Self {
            name: name.to_string(),
            kind,
            value: value.to_string(),
        }
    }
}

/// Longest value (UTF-16 units) Windows puts in an environment block.
pub const MAX_VALUE: usize = 32767;
/// Longest `Path` some older programs read without truncating it.
pub const MAX_LEGACY_PATH: usize = 2047;
/// Longest variable name the editor accepts.
pub const MAX_NAME: usize = 255;

// ---------------------------------------------------------------------------
// Types

fn is_reference_char(c: char) -> bool {
    !c.is_whitespace() && !matches!(c, '%' | ';' | '\\' | '/' | '=' | '"')
}

/// Whether `value` contains a `%NAME%` reference.
pub fn has_reference(value: &str) -> bool {
    let mut rest = value;
    while let Some(start) = rest.find('%') {
        let after = &rest[start + 1..];
        match after.find('%') {
            Some(end) if end > 0 && after[..end].chars().all(is_reference_char) => return true,
            // `%` then something that is no name: the second `%` may open a reference.
            Some(end) => rest = &after[end..],
            None => return false,
        }
    }
    false
}

/// The type a new variable gets: expandable when its value refers to another variable.
pub fn default_kind(value: &str) -> Kind {
    if has_reference(value) {
        Kind::Expand
    } else {
        Kind::Sz
    }
}

// ---------------------------------------------------------------------------
// PATH-like lists

/// Splits a `;`-separated list. A `;` inside double quotes belongs to the entry (Windows
/// accepts `"C:\a;b"` in `Path`). Every entry keeps its exact spelling, empty ones
/// included, so [`join_list`] gives back the same text.
pub fn split_list(value: &str) -> Vec<String> {
    if value.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for c in value.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                current.push(c);
            }
            ';' if !quoted => out.push(std::mem::take(&mut current)),
            _ => current.push(c),
        }
    }
    out.push(current);
    out
}

pub fn join_list(entries: &[String]) -> String {
    entries.join(";")
}

fn unquote(entry: &str) -> &str {
    let t = entry.trim();
    t.strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(t)
        .trim()
}

pub fn is_blank(entry: &str) -> bool {
    unquote(entry).is_empty()
}

/// What two entries must share to be the same directory: case, quotes, surrounding spaces,
/// `/` against `\` and trailing separators do not count.
pub fn entry_key(entry: &str) -> String {
    unquote(entry)
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_lowercase()
}

/// Whether an entry is written like a directory (`C:\x`, `\\server\x`, `%VAR%\x`), as
/// opposed to an extension list such as `PATHEXT`'s `.COM`.
pub fn looks_like_path(entry: &str) -> bool {
    let t = unquote(entry);
    let b = t.as_bytes();
    t.starts_with('%') || t.contains('\\') || (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':')
}

/// `true` for each entry that repeats an earlier one (the first stays unflagged).
pub fn duplicate_flags(entries: &[String]) -> Vec<bool> {
    let mut seen = std::collections::HashSet::new();
    entries
        .iter()
        .map(|e| !is_blank(e) && !seen.insert(entry_key(e)))
        .collect()
}

/// `true` for each path entry whose directory does not exist once `expand`ed. Entries that
/// are not paths, blank ones and network paths (slow to check) are never flagged; an
/// entry with a reference left unexpanded is.
pub fn missing_flags(
    entries: &[String],
    expand: impl Fn(&str) -> String,
    exists: impl Fn(&str) -> bool,
) -> Vec<bool> {
    entries
        .iter()
        .map(|e| {
            if is_blank(e) || !looks_like_path(e) {
                return false;
            }
            let path = expand(unquote(e));
            if path.starts_with("\\\\") {
                return false;
            }
            has_reference(&path) || !exists(&path)
        })
        .collect()
}

/// The entries whose flag is `false`, in order.
pub fn remove_flagged(entries: &[String], flags: &[bool]) -> Vec<String> {
    entries
        .iter()
        .zip(flags.iter().chain(std::iter::repeat(&false)))
        .filter(|(_, &f)| !f)
        .map(|(e, _)| e.clone())
        .collect()
}

/// Variables that are lists by name, whatever their value.
pub fn is_list_name(name: &str) -> bool {
    ["path", "pathext", "psmodulepath"]
        .iter()
        .any(|n| name.trim().eq_ignore_ascii_case(n))
}

/// Whether a variable is edited as a list: by name, or a value of two or more `;`-separated
/// entries that all look like paths.
pub fn is_path_like(name: &str, value: &str) -> bool {
    if is_list_name(name) {
        return true;
    }
    if !value.contains(';') {
        return false;
    }
    let entries = split_list(value);
    let paths: Vec<&String> = entries.iter().filter(|e| !is_blank(e)).collect();
    paths.len() >= 2 && paths.iter().all(|e| looks_like_path(e))
}

// ---------------------------------------------------------------------------
// Checks

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Warning {
    TooLong,
    LegacyPath,
}

impl Warning {
    pub fn message(self) -> &'static str {
        match self {
            Warning::TooLong => "Longer than 32,767 characters: Windows will not pass it to programs.",
            Warning::LegacyPath => {
                "Path is longer than 2,047 characters: some older programs may cut it short."
            }
        }
    }
}

pub fn warning(name: &str, value: &str) -> Option<Warning> {
    let len = value.encode_utf16().count();
    if len > MAX_VALUE {
        Some(Warning::TooLong)
    } else if name.trim().eq_ignore_ascii_case("path") && len > MAX_LEGACY_PATH {
        Some(Warning::LegacyPath)
    } else {
        None
    }
}

/// A name the registry and the environment both accept.
pub fn valid_name(name: &str) -> bool {
    !name.trim().is_empty()
        && name.chars().count() <= MAX_NAME
        && !name.contains('=')
        && !name.chars().any(char::is_control)
}

/// Checks the name of a variable being added or renamed against the others of its scope.
pub fn check_name<'a>(name: &str, mut taken: impl Iterator<Item = &'a str>) -> Result<(), &'static str> {
    if name.trim().is_empty() {
        return Err("Enter a name.");
    }
    if name != name.trim() {
        return Err("A name cannot start or end with a space.");
    }
    if name.contains('=') {
        return Err("A name cannot contain \"=\".");
    }
    if !valid_name(name) {
        return Err("A name must be 1-255 characters, without control characters.");
    }
    if taken.any(|t| t.eq_ignore_ascii_case(name)) {
        return Err("A variable with this name already exists.");
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Diff

/// One registry operation of a save.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    Set(Var),
    Delete(String),
}

/// The operations that turn `before` into `after`: deletions first (a variable renamed,
/// even only in case, is deleted and set again), then new and changed variables in the
/// order of `after`. Untouched variables are not written.
pub fn diff(before: &[Var], after: &[Var]) -> Vec<Change> {
    let mut out: Vec<Change> = before
        .iter()
        .filter(|b| !after.iter().any(|a| a.name == b.name))
        .map(|b| Change::Delete(b.name.clone()))
        .collect();
    for a in after {
        if before.iter().find(|b| b.name == a.name) != Some(a) {
            out.push(Change::Set(a.clone()));
        }
    }
    out
}

const HEADER: &str = "RUSTTOYS-ENV-DIFF 1";
/// More operations than any real save: the helper refuses such a file.
const MAX_CHANGES: usize = 10_000;

fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            _ => out.push(c),
        }
    }
    out
}

fn unescape(s: &str) -> Option<String> {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => out.push(match chars.next()? {
                '\\' => '\\',
                't' => '\t',
                'n' => '\n',
                'r' => '\r',
                _ => return None,
            }),
            '\t' | '\n' | '\r' | '\0' => return None,
            _ => out.push(c),
        }
    }
    Some(out)
}

/// The text form handed to the elevated helper: a header, then one line per operation
/// (`set <TAB> sz|expand <TAB> name <TAB> value` or `del <TAB> name`), escaped.
pub fn serialize(changes: &[Change]) -> String {
    let mut out = String::from(HEADER);
    out.push('\n');
    for c in changes {
        match c {
            Change::Set(v) => {
                out.push_str(&format!(
                    "set\t{}\t{}\t{}\n",
                    v.kind.as_str(),
                    escape(&v.name),
                    escape(&v.value)
                ));
            }
            Change::Delete(name) => out.push_str(&format!("del\t{}\n", escape(name))),
        }
    }
    out
}

/// Reads [`serialize`]'s output back. Anything else (another header, an unknown
/// operation, a bad name or escape) refuses the whole file.
pub fn deserialize(text: &str) -> Option<Vec<Change>> {
    let mut lines = text.split('\n');
    if lines.next()? != HEADER {
        return None;
    }
    let mut out = Vec::new();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let parts: Vec<&str> = line.split('\t').collect();
        let change = match parts.as_slice() {
            ["set", kind, name, value] => Change::Set(Var {
                name: unescape(name)?,
                kind: Kind::parse(kind)?,
                value: unescape(value)?,
            }),
            ["del", name] => Change::Delete(unescape(name)?),
            _ => return None,
        };
        let name = match &change {
            Change::Set(v) => &v.name,
            Change::Delete(n) => n,
        };
        if !valid_name(name) {
            return None;
        }
        out.push(change);
        if out.len() > MAX_CHANGES {
            return None;
        }
    }
    Some(out)
}

/// Where a save writes: the registry, or a map in the tests.
pub trait Store {
    fn set(&mut self, var: &Var) -> Result<(), String>;
    /// Deleting a value that does not exist is not an error.
    fn delete(&mut self, name: &str) -> Result<(), String>;
}

/// Applies `changes` in order, stopping at the first failure.
pub fn apply(changes: &[Change], store: &mut impl Store) -> Result<(), String> {
    for c in changes {
        match c {
            Change::Set(v) => store.set(v)?,
            Change::Delete(name) => store.delete(name)?,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn references_choose_the_type() {
        assert!(has_reference("%USERPROFILE%\\bin"));
        assert!(has_reference("%ProgramFiles(x86)%\\x"));
        assert!(has_reference("50% then %TEMP%"));
        assert!(!has_reference("100%"));
        assert!(!has_reference("50% or 60%"));
        assert!(!has_reference("%%"));
        assert!(!has_reference("C:\\tools"));
        assert_eq!(default_kind("%SystemRoot%\\system32"), Kind::Expand);
        assert_eq!(default_kind("C:\\Windows"), Kind::Sz);
    }

    #[test]
    fn split_and_join_keep_the_spelling() {
        for value in [
            "",
            "C:\\a",
            "C:\\a;;c:\\B\\",
            ";",
            "a;",
            " C:\\x ; %HOME%\\bin;\"C:\\with;semicolon\";d",
        ] {
            assert_eq!(join_list(&split_list(value)), value, "{value:?}");
        }
        assert_eq!(split_list("a;;b"), list(&["a", "", "b"]));
        assert_eq!(split_list("\"x;y\";z"), list(&["\"x;y\"", "z"]));
        assert!(split_list("").is_empty());
    }

    #[test]
    fn duplicates_ignore_case_quotes_and_trailing_separators() {
        let e = list(&[
            "C:\\Tools",
            "c:\\tools\\",
            "\"C:\\TOOLS\"",
            "C:/tools/",
            "",
            "",
            "C:\\Other",
        ]);
        assert_eq!(
            duplicate_flags(&e),
            [false, true, true, true, false, false, false]
        );
        assert_eq!(
            remove_flagged(&e, &duplicate_flags(&e)),
            list(&["C:\\Tools", "", "", "C:\\Other"])
        );
        let blank: Vec<bool> = e.iter().map(|x| is_blank(x)).collect();
        assert_eq!(remove_flagged(&e, &blank).len(), 5);
    }

    #[test]
    fn missing_uses_the_injected_checks() {
        let e = list(&[
            "C:\\here",
            "%HOME%\\bin",
            "C:\\gone\\",
            "%UNDEFINED%\\x",
            ".EXE",
            "\\\\server\\share",
            "",
            "\"C:\\here\"",
        ]);
        let expand = |s: &str| s.replace("%HOME%", "C:\\Users\\me");
        let exists = |p: &str| p == "C:\\here" || p == "C:\\Users\\me\\bin";
        assert_eq!(
            missing_flags(&e, expand, exists),
            [false, false, true, true, false, false, false, false]
        );
        let flags = missing_flags(&e, expand, exists);
        assert_eq!(remove_flagged(&e, &flags).len(), 6);
    }

    #[test]
    fn path_like_detection() {
        assert!(is_path_like("Path", ""));
        assert!(is_path_like("PATHEXT", ".COM;.EXE"));
        assert!(is_path_like("psmodulepath", "x"));
        assert!(is_path_like("INCLUDE", "C:\\a;%SDK%\\include;"));
        assert!(!is_path_like("INCLUDE", "C:\\a"));
        assert!(!is_path_like("LIST", "a;b;c"));
        assert!(!is_path_like("MIXED", "C:\\a;b"));
        assert!(looks_like_path("\\\\srv\\x") && looks_like_path("D:") && !looks_like_path(".COM"));
    }

    #[test]
    fn warnings_for_long_values() {
        assert_eq!(warning("X", &"a".repeat(MAX_VALUE)), None);
        assert_eq!(warning("X", &"a".repeat(MAX_VALUE + 1)), Some(Warning::TooLong));
        assert_eq!(warning("path", &"a".repeat(2048)), Some(Warning::LegacyPath));
        assert_eq!(warning("Path", &"a".repeat(2047)), None);
        assert_eq!(warning("OTHER", &"a".repeat(5000)), None);
    }

    #[test]
    fn names_are_checked() {
        let taken = ["Path", "TEMP"];
        assert!(check_name("NEW", taken.iter().copied()).is_ok());
        assert!(check_name("temp", taken.iter().copied()).is_err());
        assert!(check_name("", taken.iter().copied()).is_err());
        assert!(check_name(" X", taken.iter().copied()).is_err());
        assert!(check_name("A=B", taken.iter().copied()).is_err());
        assert!(check_name(&"n".repeat(256), taken.iter().copied()).is_err());
        assert!(valid_name("ProgramFiles(x86)"));
        assert!(!valid_name("a\tb"));
    }

    #[test]
    fn diff_writes_only_what_changed() {
        let before = vec![
            Var::new("Path", Kind::Expand, "C:\\a"),
            Var::new("TEMP", Kind::Expand, "%USERPROFILE%\\Temp"),
            Var::new("OLD", Kind::Sz, "x"),
            Var::new("case", Kind::Sz, "y"),
        ];
        let after = vec![
            Var::new("Path", Kind::Expand, "C:\\a;C:\\b"),
            Var::new("TEMP", Kind::Expand, "%USERPROFILE%\\Temp"),
            Var::new("CASE", Kind::Sz, "y"),
            Var::new("NEW", Kind::Sz, "z"),
        ];
        assert_eq!(
            diff(&before, &after),
            [
                Change::Delete("OLD".into()),
                Change::Delete("case".into()),
                Change::Set(Var::new("Path", Kind::Expand, "C:\\a;C:\\b")),
                Change::Set(Var::new("CASE", Kind::Sz, "y")),
                Change::Set(Var::new("NEW", Kind::Sz, "z")),
            ]
        );
        // Only the type changed.
        let retyped = vec![Var::new("OLD", Kind::Expand, "x")];
        assert_eq!(diff(&before[2..3], &retyped), [Change::Set(retyped[0].clone())]);
        assert!(diff(&before, &before).is_empty());
    }

    #[test]
    fn serialization_round_trips() {
        let changes = vec![
            Change::Set(Var::new("Path", Kind::Expand, "%A%;C:\\b\\;\"q;r\"")),
            Change::Set(Var::new("ODD", Kind::Sz, "tab\there\nnew\\line\r")),
            Change::Set(Var::new("EMPTY", Kind::Sz, "")),
            Change::Delete("gone".into()),
            Change::Set(Var::new("Ünïcode", Kind::Sz, "😀 €")),
        ];
        let text = serialize(&changes);
        assert_eq!(deserialize(&text), Some(changes));
        assert_eq!(deserialize(&serialize(&[])), Some(vec![]));
    }

    #[test]
    fn deserialize_refuses_anything_else() {
        for bad in [
            "",
            "hosts file\n",
            "RUSTTOYS-ENV-DIFF 2\n",
            "RUSTTOYS-ENV-DIFF 1\nput\tsz\tA\tb\n",
            "RUSTTOYS-ENV-DIFF 1\nset\tdword\tA\t1\n",
            "RUSTTOYS-ENV-DIFF 1\nset\tsz\tA\n",
            "RUSTTOYS-ENV-DIFF 1\nset\tsz\tA=B\tc\n",
            "RUSTTOYS-ENV-DIFF 1\nset\tsz\t\tc\n",
            "RUSTTOYS-ENV-DIFF 1\nset\tsz\tA\tbad\\escape\n",
            "RUSTTOYS-ENV-DIFF 1\ndel\tA\textra\n",
            "RUSTTOYS-ENV-DIFF 1\nset\tsz\tA\tnul\0\n",
        ] {
            assert_eq!(deserialize(bad), None, "{bad:?}");
        }
    }

    #[derive(Default)]
    struct MapStore {
        vars: Vec<Var>,
        fail_on: Option<String>,
    }

    impl Store for MapStore {
        fn set(&mut self, var: &Var) -> Result<(), String> {
            if self.fail_on.as_deref() == Some(&var.name) {
                return Err("denied".into());
            }
            match self
                .vars
                .iter_mut()
                .find(|v| v.name.eq_ignore_ascii_case(&var.name))
            {
                Some(v) => *v = var.clone(),
                None => self.vars.push(var.clone()),
            }
            Ok(())
        }
        fn delete(&mut self, name: &str) -> Result<(), String> {
            self.vars.retain(|v| !v.name.eq_ignore_ascii_case(name));
            Ok(())
        }
    }

    #[test]
    fn applying_the_diff_reaches_the_new_state() {
        let before = vec![
            Var::new("A", Kind::Sz, "1"),
            Var::new("b", Kind::Sz, "2"),
            Var::new("C", Kind::Sz, "3"),
        ];
        let after = vec![
            Var::new("A", Kind::Expand, "%X%"),
            Var::new("B", Kind::Sz, "2"),
            Var::new("D", Kind::Sz, "4"),
        ];
        let mut store = MapStore {
            vars: before.clone(),
            ..Default::default()
        };
        let changes = deserialize(&serialize(&diff(&before, &after))).unwrap();
        apply(&changes, &mut store).unwrap();
        let mut got = store.vars.clone();
        let mut want = after.clone();
        got.sort_by(|x, y| x.name.cmp(&y.name));
        want.sort_by(|x, y| x.name.cmp(&y.name));
        assert_eq!(got, want);

        let mut failing = MapStore {
            vars: before.clone(),
            fail_on: Some("D".into()),
        };
        assert!(apply(&diff(&before, &after), &mut failing).is_err());
    }
}
