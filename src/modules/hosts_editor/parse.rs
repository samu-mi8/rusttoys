//! The hosts file as a list of lines: a parser and serializer that keep every byte of the
//! lines nobody edits.
//!
//! Each line is either an entry (`address host [host...] [# comment]`, possibly commented
//! out with `#` to disable it) or anything else (comments, blank lines, text Windows
//! ignores), kept verbatim. An entry remembers its original text split into indentation,
//! disable marker and body, so toggling only adds or removes the marker, and an untouched
//! file serializes to exactly the bytes it was read from: line endings (CRLF, LF or mixed),
//! tabs, alignment, a UTF-8 BOM and a missing final newline included.
//!
//! A commented-out line counts as a disabled entry only when it reads as one: a valid IP
//! address followed by valid host names, so prose comments stay comments. The examples of
//! the stock Windows hosts file (`rhino.acme.com`, `x.acme.com`, and the two `localhost`
//! lines under "localhost name resolution is handled within DNS itself.") are documentation,
//! not entries someone switched off, so they stay comments too.

use std::collections::HashMap;
use std::net::IpAddr;

/// Windows resolves at most this many names per line; more are worth a warning.
pub const MAX_HOSTS_PER_LINE: usize = 9;

/// The comment line that precedes the stock `localhost` examples.
const STOCK_LOCALHOST_INTRO: &str = "localhost name resolution is handled within DNS itself.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    Utf8,
    /// Not valid UTF-8 (a file saved in an ANSI code page): one char per byte, so every
    /// byte survives a round trip.
    Latin1,
}

/// One `address host...` mapping.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Entry {
    pub enabled: bool,
    pub address: String,
    pub hosts: Vec<String>,
    /// Text after `#`, trimmed; empty for none.
    pub comment: String,
}

impl Entry {
    fn same_content(&self, other: &Entry) -> bool {
        self.address == other.address && self.hosts == other.hosts && self.comment == other.comment
    }

    /// Whether this entry, once written, reads back as an entry (as opposed to text that
    /// Windows and this parser would ignore).
    pub fn well_formed(&self) -> Result<(), &'static str> {
        let bad = |s: &str| s.is_empty() || s.contains(|c: char| c == '#' || c.is_whitespace());
        if self.address.is_empty() {
            Err("Type an address")
        } else if bad(&self.address) {
            Err("The address cannot contain spaces or #")
        } else if self.hosts.is_empty() {
            Err("Type at least one host name")
        } else if self.hosts.iter().any(|h| bad(h)) {
            Err("Host names cannot contain #")
        } else if self.comment.contains(['\r', '\n']) {
            Err("The comment must be on one line")
        } else {
            Ok(())
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Kind {
    /// Kept verbatim.
    Other(String),
    Entry {
        entry: Entry,
        /// Whitespace before the marker or the address.
        indent: String,
        /// `#` run plus following whitespace that disables the entry; `"# "` for entries
        /// that were enabled when read (used if they get disabled).
        marker: String,
        /// Everything from the address to the end of the line.
        body: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Line {
    kind: Kind,
    /// `"\r\n"`, `"\n"`, or `""` for a last line without a terminator.
    eol: &'static str,
}

impl Line {
    fn text(&self) -> String {
        match &self.kind {
            Kind::Other(raw) => raw.clone(),
            Kind::Entry {
                entry,
                indent,
                marker,
                body,
            } => {
                let marker = if entry.enabled { "" } else { marker.as_str() };
                format!("{indent}{marker}{body}")
            }
        }
    }
}

/// Problems worth a warning; none of them stops saving.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    InvalidAddress,
    InvalidHost(String),
    /// The name is mapped by another enabled entry of the same address family.
    Duplicate(String),
    TooManyHosts,
}

impl Problem {
    pub fn message(&self) -> String {
        match self {
            Problem::InvalidAddress => "Not a valid IPv4 or IPv6 address: Windows ignores this line".into(),
            Problem::InvalidHost(h) => format!("\"{h}\" is not a valid host name"),
            Problem::Duplicate(h) => format!("\"{h}\" is also mapped by another enabled entry"),
            Problem::TooManyHosts => {
                format!("More than {MAX_HOSTS_PER_LINE} names on one line: Windows may ignore the rest")
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostsFile {
    bom: bool,
    encoding: Encoding,
    /// Line ending for new lines: whichever the file uses most (CRLF when empty).
    newline: &'static str,
    lines: Vec<Line>,
}

impl Default for HostsFile {
    fn default() -> Self {
        Self::parse("")
    }
}

impl HostsFile {
    /// Reads a file's bytes: optional UTF-8 BOM, then UTF-8 or (failing that) one char
    /// per byte.
    pub fn from_bytes(bytes: &[u8]) -> Self {
        let (bom, rest) = match bytes.strip_prefix(b"\xEF\xBB\xBF") {
            Some(rest) => (true, rest),
            None => (false, bytes),
        };
        let (encoding, mut file) = match std::str::from_utf8(rest) {
            Ok(text) => (Encoding::Utf8, Self::parse(text)),
            Err(_) => {
                let text: String = rest.iter().map(|&b| b as char).collect();
                (Encoding::Latin1, Self::parse(&text))
            }
        };
        file.bom = bom;
        file.encoding = encoding;
        file
    }

    pub fn parse(text: &str) -> Self {
        let (mut crlf, mut lf) = (0usize, 0usize);
        let mut lines = Vec::new();
        let mut prev: Option<&str> = None;
        let mut prev_stock = false;
        let mut rest = text;
        while !rest.is_empty() {
            let (raw, eol, next) = match rest.find('\n') {
                Some(i) => match rest[..i].strip_suffix('\r') {
                    Some(raw) => {
                        crlf += 1;
                        (raw, "\r\n", &rest[i + 1..])
                    }
                    None => {
                        lf += 1;
                        (&rest[..i], "\n", &rest[i + 1..])
                    }
                },
                None => (rest, "", ""),
            };
            let (kind, stock) = classify(raw, prev, prev_stock);
            lines.push(Line { kind, eol });
            prev = Some(raw);
            prev_stock = stock;
            rest = next;
        }
        Self {
            bom: false,
            encoding: Encoding::Utf8,
            newline: if lf > crlf { "\n" } else { "\r\n" },
            lines,
        }
    }

    pub fn to_text(&self) -> String {
        let mut out = String::new();
        for line in &self.lines {
            out.push_str(&line.text());
            out.push_str(line.eol);
        }
        out
    }

    /// The file's bytes, in the encoding it was read with. Characters a Latin-1 file
    /// cannot hold become `?`.
    pub fn to_bytes(&self) -> Vec<u8> {
        let text = self.to_text();
        let mut out = Vec::with_capacity(text.len() + 3);
        if self.bom {
            out.extend_from_slice(b"\xEF\xBB\xBF");
        }
        match self.encoding {
            Encoding::Utf8 => out.extend_from_slice(text.as_bytes()),
            Encoding::Latin1 => out.extend(text.chars().map(|c| u8::try_from(c as u32).unwrap_or(b'?'))),
        }
        out
    }

    pub fn encoding(&self) -> Encoding {
        self.encoding
    }

    /// Every entry with its line index, in file order.
    pub fn entries(&self) -> impl Iterator<Item = (usize, &Entry)> {
        self.lines.iter().enumerate().filter_map(|(i, l)| match &l.kind {
            Kind::Entry { entry, .. } => Some((i, entry)),
            Kind::Other(_) => None,
        })
    }

    pub fn entry(&self, line: usize) -> Option<&Entry> {
        match &self.lines.get(line)?.kind {
            Kind::Entry { entry, .. } => Some(entry),
            Kind::Other(_) => None,
        }
    }

    /// Replaces the entry on `line`. Switching it on or off only removes or adds the
    /// `#` marker; other changes rewrite the line, keeping its separators.
    pub fn set_entry(&mut self, line: usize, new: Entry) {
        let Some(Line {
            kind: Kind::Entry { entry, body, .. },
            ..
        }) = self.lines.get_mut(line)
        else {
            return;
        };
        if !entry.same_content(&new) {
            *body = render(&new, Some(body));
        }
        *entry = new;
    }

    pub fn set_enabled(&mut self, line: usize, enabled: bool) {
        if let Some(mut e) = self.entry(line).cloned() {
            e.enabled = enabled;
            self.set_entry(line, e);
        }
    }

    /// Appends an entry at the end of the file and returns its line index.
    pub fn add(&mut self, entry: Entry) -> usize {
        if let Some(last) = self.lines.last_mut() {
            if last.eol.is_empty() {
                last.eol = self.newline;
            }
        }
        let body = render(&entry, None);
        self.lines.push(Line {
            kind: Kind::Entry {
                entry,
                indent: String::new(),
                marker: "# ".into(),
                body,
            },
            eol: self.newline,
        });
        self.lines.len() - 1
    }

    /// Removes the line; later line indices move up by one.
    pub fn remove(&mut self, line: usize) {
        if line < self.lines.len() {
            self.lines.remove(line);
        }
    }

    /// Warnings for every entry that has some, by line index.
    pub fn problems(&self) -> HashMap<usize, Vec<Problem>> {
        let mut owners: HashMap<(bool, String), Vec<usize>> = HashMap::new();
        for (line, e) in self.entries().filter(|(_, e)| e.enabled) {
            if let Some(ip) = parse_address(&e.address) {
                for h in &e.hosts {
                    owners
                        .entry((ip.is_ipv4(), h.to_ascii_lowercase()))
                        .or_default()
                        .push(line);
                }
            }
        }
        let mut out = HashMap::new();
        for (line, e) in self.entries() {
            let mut list = own_problems(e);
            if e.enabled {
                if let Some(ip) = parse_address(&e.address) {
                    for h in &e.hosts {
                        let key = (ip.is_ipv4(), h.to_ascii_lowercase());
                        if owners.get(&key).is_some_and(|l| l.len() > 1) {
                            push_unique(&mut list, Problem::Duplicate(h.clone()));
                        }
                    }
                }
            }
            if !list.is_empty() {
                out.insert(line, list);
            }
        }
        out
    }

    /// Warnings `entry` would have if it replaced `line` (or was added, for `None`).
    pub fn problems_for(&self, entry: &Entry, line: Option<usize>) -> Vec<Problem> {
        let mut list = own_problems(entry);
        if let (true, Some(ip)) = (entry.enabled, parse_address(&entry.address)) {
            for h in &entry.hosts {
                let taken = self.entries().any(|(l, other)| {
                    Some(l) != line
                        && other.enabled
                        && parse_address(&other.address).is_some_and(|o| o.is_ipv4() == ip.is_ipv4())
                        && other.hosts.iter().any(|oh| oh.eq_ignore_ascii_case(h))
                });
                let twice = entry.hosts.iter().filter(|x| x.eq_ignore_ascii_case(h)).count() > 1;
                if taken || twice {
                    push_unique(&mut list, Problem::Duplicate(h.clone()));
                }
            }
        }
        list
    }
}

fn push_unique(list: &mut Vec<Problem>, p: Problem) {
    if !list.contains(&p) {
        list.push(p);
    }
}

/// Problems an entry has on its own, regardless of the others.
fn own_problems(e: &Entry) -> Vec<Problem> {
    let mut list = Vec::new();
    if parse_address(&e.address).is_none() {
        list.push(Problem::InvalidAddress);
    }
    for h in e.hosts.iter().filter(|h| !valid_host(h)) {
        push_unique(&mut list, Problem::InvalidHost(h.clone()));
    }
    if e.hosts.len() > MAX_HOSTS_PER_LINE {
        list.push(Problem::TooManyHosts);
    }
    list
}

/// IPv4 or IPv6 address, the latter optionally with a `%zone`.
pub fn parse_address(s: &str) -> Option<IpAddr> {
    if let Ok(ip) = s.parse() {
        return Some(ip);
    }
    let (addr, zone) = s.split_once('%')?;
    let ip: std::net::Ipv6Addr = addr.parse().ok()?;
    (!zone.is_empty() && zone.chars().all(|c| c.is_ascii_alphanumeric())).then_some(IpAddr::V6(ip))
}

/// A DNS-style name: dot-separated labels of letters, digits, `-` and `_`, none empty or
/// longer than 63, none starting or ending with `-`.
pub fn valid_host(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 253
        && s.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        })
}

fn is_blank(c: char) -> bool {
    c == ' ' || c == '\t'
}

/// Splits `body` (text from the address on) into an entry. `None` without at least an
/// address and one name.
fn parse_body(body: &str) -> Option<Entry> {
    let (content, comment) = match body.split_once('#') {
        Some((content, comment)) => (content, comment.trim()),
        None => (body, ""),
    };
    let mut tokens = content.split(is_blank).filter(|t| !t.is_empty());
    let address = tokens.next()?.to_string();
    let hosts: Vec<String> = tokens.map(str::to_string).collect();
    if hosts.is_empty() {
        return None;
    }
    Some(Entry {
        enabled: true,
        address,
        hosts,
        comment: comment.to_string(),
    })
}

/// Whether a commented-out entry is one of the examples of the stock Windows file.
/// `prev` is the previous line, `prev_stock` whether it was a stock example itself.
fn is_stock_example(e: &Entry, prev: Option<&str>, prev_stock: bool) -> bool {
    let host = |h: &str| e.hosts.len() == 1 && e.hosts[0] == h;
    match e.address.as_str() {
        "102.54.94.97" => host("rhino.acme.com"),
        "38.25.63.10" => host("x.acme.com"),
        "127.0.0.1" | "::1" if host("localhost") && e.comment.is_empty() => {
            // Only right under the stock explanation, or under the other stock line.
            let prev = prev.unwrap_or("").trim_start_matches(is_blank);
            let intro = prev.starts_with('#') && prev.trim_start_matches('#').trim() == STOCK_LOCALHOST_INTRO;
            intro || prev_stock
        }
        _ => false,
    }
}

/// Classifies one line; the flag tells whether it is a stock example (a comment).
fn classify(raw: &str, prev: Option<&str>, prev_stock: bool) -> (Kind, bool) {
    let rest = raw.trim_start_matches(is_blank);
    let indent = &raw[..raw.len() - rest.len()];
    if let Some(after_hashes) = rest.strip_prefix('#') {
        let after_hashes = after_hashes.trim_start_matches('#');
        let body = after_hashes.trim_start_matches(is_blank);
        let marker = &rest[..rest.len() - body.len()];
        return match parse_body(body) {
            Some(e) if is_stock_example(&e, prev, prev_stock) => (Kind::Other(raw.into()), true),
            Some(mut e) if parse_address(&e.address).is_some() && e.hosts.iter().all(|h| valid_host(h)) => {
                e.enabled = false;
                let kind = Kind::Entry {
                    entry: e,
                    indent: indent.into(),
                    marker: marker.into(),
                    body: body.into(),
                };
                (kind, false)
            }
            _ => (Kind::Other(raw.into()), false),
        };
    }
    let kind = match parse_body(rest) {
        Some(e) => Kind::Entry {
            entry: e,
            indent: indent.into(),
            marker: "# ".into(),
            body: rest.into(),
        },
        None => Kind::Other(raw.into()),
    };
    (kind, false)
}

/// The body for `e`, reusing the separators of the line it replaces: the gap between
/// address and names, and the gap before the comment.
fn render(e: &Entry, old: Option<&str>) -> String {
    let (mut sep, mut gap) = (" ".to_string(), " ".to_string());
    if let Some(old) = old {
        let (content, has_comment) = match old.split_once('#') {
            Some((content, _)) => (content, true),
            None => (old, false),
        };
        if let Some(i) = content.find(is_blank) {
            let after = &content[i..];
            let ws = &after[..after.len() - after.trim_start_matches(is_blank).len()];
            if !ws.is_empty() && !after.trim().is_empty() {
                sep = ws.to_string();
            }
        }
        if has_comment {
            let trimmed = content.trim_end_matches(is_blank);
            let ws = &content[trimmed.len()..];
            if !ws.is_empty() {
                gap = ws.to_string();
            }
        }
    }
    let mut s = format!("{}{}{}", e.address, sep, e.hosts.join(" "));
    if !e.comment.is_empty() {
        s.push_str(&gap);
        s.push_str("# ");
        s.push_str(&e.comment);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The hosts file Windows 10 and 11 ship with.
    const STOCK: &str = "# Copyright (c) 1993-2009 Microsoft Corp.\r\n\
#\r\n\
# This is a sample HOSTS file used by Microsoft TCP/IP for Windows.\r\n\
#\r\n\
# This file contains the mappings of IP addresses to host names. Each\r\n\
# entry should be kept on an individual line. The IP address should\r\n\
# be placed in the first column followed by the corresponding host name.\r\n\
# The IP address and the host name should be separated by at least one\r\n\
# space.\r\n\
#\r\n\
# Additionally, comments (such as these) may be inserted on individual\r\n\
# lines or following the machine name denoted by a '#' symbol.\r\n\
#\r\n\
# For example:\r\n\
#\r\n\
#      102.54.94.97     rhino.acme.com          # source server\r\n\
#       38.25.63.10     x.acme.com              # x client host\r\n\
\r\n\
# localhost name resolution is handled within DNS itself.\r\n\
#\t127.0.0.1       localhost\r\n\
#\t::1             localhost\r\n";

    fn round_trip(text: &str) -> HostsFile {
        let f = HostsFile::parse(text);
        assert_eq!(f.to_text(), text);
        assert_eq!(HostsFile::from_bytes(text.as_bytes()).to_bytes(), text.as_bytes());
        f
    }

    fn entries(f: &HostsFile) -> Vec<Entry> {
        f.entries().map(|(_, e)| e.clone()).collect()
    }

    fn entry(enabled: bool, address: &str, hosts: &[&str], comment: &str) -> Entry {
        Entry {
            enabled,
            address: address.into(),
            hosts: hosts.iter().map(|h| h.to_string()).collect(),
            comment: comment.into(),
        }
    }

    #[test]
    fn stock_file_round_trips_and_has_no_entries() {
        let f = round_trip(STOCK);
        assert!(entries(&f).is_empty(), "{:?}", entries(&f));
        assert_eq!(f.newline, "\r\n");
        // Without the final newline too.
        let f = round_trip(STOCK.trim_end());
        assert!(entries(&f).is_empty());
    }

    #[test]
    fn stock_file_with_user_entries() {
        let text = format!("{STOCK}127.0.0.1\tdev.local\r\n# 10.0.0.5 nas # at home\r\n");
        let f = round_trip(&text);
        assert_eq!(
            entries(&f),
            [
                entry(true, "127.0.0.1", &["dev.local"], ""),
                entry(false, "10.0.0.5", &["nas"], "at home"),
            ]
        );
    }

    #[test]
    fn localhost_lines_count_as_entries_away_from_the_stock_block() {
        let f = round_trip("# my overrides\n# 127.0.0.1 localhost\n#::1 localhost\n");
        assert_eq!(
            entries(&f),
            [
                entry(false, "127.0.0.1", &["localhost"], ""),
                entry(false, "::1", &["localhost"], ""),
            ]
        );
    }

    #[test]
    fn line_endings_lf_crlf_mixed_and_missing() {
        round_trip("");
        round_trip("\n");
        round_trip("\r\n\r\n");
        let f = round_trip("1.1.1.1 a\n2.2.2.2 b\r\n3.3.3.3 c\n4.4.4.4 d");
        assert_eq!(f.newline, "\n", "the most used ending wins");
        assert_eq!(entries(&f).len(), 4);
        assert_eq!(HostsFile::parse("a\nb\r\n").newline, "\r\n", "ties go to CRLF");
        round_trip("1.1.1.1 a\r\r\n"); // a stray CR stays part of the line
        round_trip("   \t \n\t\n");
    }

    #[test]
    fn tabs_ipv6_many_hosts_and_comments() {
        let text = "\t127.0.0.1\t\tlocalhost  loopback\t# me\n\
                    ::1             localhost ip6-localhost ip6-loopback\n\
                    fe80::1%lo0 link.local\n\
                    0.0.0.0 ads.example.com#tracker\n";
        let f = round_trip(text);
        assert_eq!(
            entries(&f),
            [
                entry(true, "127.0.0.1", &["localhost", "loopback"], "me"),
                entry(true, "::1", &["localhost", "ip6-localhost", "ip6-loopback"], ""),
                entry(true, "fe80::1%lo0", &["link.local"], ""),
                entry(true, "0.0.0.0", &["ads.example.com"], "tracker"),
            ]
        );
        assert!(f.problems().is_empty(), "{:?}", f.problems());
    }

    #[test]
    fn unknown_lines_are_kept_verbatim() {
        let text = "127.0.0.1\nnot an entry ### really\n  # just a comment\n#\n# 1.2.3.4\n# 999.1.1.1 bad\n";
        let f = round_trip(text);
        // Only "not an entry ### really" reads as an (invalid) active entry.
        assert_eq!(entries(&f), [entry(true, "not", &["an", "entry"], "## really")]);
        assert_eq!(f.problems()[&1], [Problem::InvalidAddress]);
    }

    #[test]
    fn prose_comments_are_not_entries() {
        let f = round_trip("# This is a sample HOSTS file\n# 2024 notes: see wiki\n");
        assert!(entries(&f).is_empty());
    }

    #[test]
    fn disabled_markers() {
        let f = round_trip("#127.0.0.1 a\n## 127.0.0.1 b\n  #\t127.0.0.1 c\n");
        assert_eq!(entries(&f).iter().filter(|e| !e.enabled).count(), 3);
    }

    #[test]
    fn utf8_bom_is_kept() {
        let bytes = b"\xEF\xBB\xBF127.0.0.1 caf\xC3\xA9.example # caff\xC3\xA8\r\n";
        let f = HostsFile::from_bytes(bytes);
        assert_eq!(f.to_bytes(), bytes);
        assert_eq!(entries(&f)[0].address, "127.0.0.1");
        assert_eq!(entries(&f)[0].comment, "caffè");
    }

    #[test]
    fn ansi_files_survive_byte_for_byte() {
        let bytes = b"# Caf\xE9 \x80 notes\r\n127.0.0.1 a\r\n";
        let mut f = HostsFile::from_bytes(bytes);
        assert_eq!(f.encoding(), Encoding::Latin1);
        assert_eq!(f.to_bytes(), bytes);
        f.set_enabled(1, false);
        f.set_enabled(1, true);
        assert_eq!(f.to_bytes(), bytes);
    }

    #[test]
    fn toggling_only_adds_or_removes_the_marker() {
        let text = format!("{STOCK}  127.0.0.1\t\tdev.local   api.local\t# local\r\n#\t10.0.0.5  nas\r\n");
        let mut f = round_trip(&text);
        let lines: Vec<usize> = f.entries().map(|(l, _)| l).collect();
        f.set_enabled(lines[0], false);
        assert!(f
            .to_text()
            .contains("\r\n  # 127.0.0.1\t\tdev.local   api.local\t# local\r\n"));
        f.set_enabled(lines[1], true);
        assert!(f.to_text().ends_with("\r\n10.0.0.5  nas\r\n"));
        f.set_enabled(lines[0], true);
        f.set_enabled(lines[1], false);
        assert_eq!(f.to_text(), text);
    }

    #[test]
    fn editing_keeps_separators_and_other_lines() {
        let text = "# head\n10.0.0.1\t\told.local\t# was\n# tail\n";
        let mut f = round_trip(text);
        f.set_entry(1, entry(true, "10.0.0.2", &["new.local", "alias"], "now"));
        assert_eq!(
            f.to_text(),
            "# head\n10.0.0.2\t\tnew.local alias\t# now\n# tail\n"
        );
        f.set_entry(1, entry(false, "10.0.0.2", &["new.local"], ""));
        assert_eq!(f.to_text(), "# head\n# 10.0.0.2\t\tnew.local\n# tail\n");
        // An unchanged entry leaves the line alone.
        let mut g = round_trip(text);
        let same = g.entry(1).unwrap().clone();
        g.set_entry(1, same);
        assert_eq!(g.to_text(), text);
    }

    #[test]
    fn adding_and_removing() {
        let mut f = round_trip("1.1.1.1 a\r\n2.2.2.2 b");
        let line = f.add(entry(true, "3.3.3.3", &["c"], "new"));
        assert_eq!(line, 2);
        assert_eq!(f.to_text(), "1.1.1.1 a\r\n2.2.2.2 b\r\n3.3.3.3 c # new\r\n");
        let line = f.add(entry(false, "::1", &["d"], ""));
        assert_eq!(f.to_text().lines().last(), Some("# ::1 d"));
        let reread = HostsFile::parse(&f.to_text());
        assert_eq!(entries(&reread), entries(&f));
        f.remove(line);
        f.remove(0);
        assert_eq!(f.to_text(), "2.2.2.2 b\r\n3.3.3.3 c # new\r\n");
        let mut empty = HostsFile::default();
        empty.add(entry(true, "127.0.0.1", &["x"], ""));
        assert_eq!(empty.to_text(), "127.0.0.1 x\r\n");
    }

    #[test]
    fn duplicates_per_address_family_among_enabled_entries() {
        let f = round_trip("127.0.0.1 a b\n::1 a\n10.0.0.1 A\n# 10.0.0.2 b\n0.0.0.0 c c\n");
        let p = f.problems();
        assert_eq!(p[&0], [Problem::Duplicate("a".into())]);
        assert!(!p.contains_key(&1), "IPv6 and IPv4 for one name is fine");
        assert_eq!(p[&2], [Problem::Duplicate("A".into())]);
        assert!(!p.contains_key(&3), "disabled entries never clash");
        assert_eq!(p[&4], [Problem::Duplicate("c".into())]);

        let draft = entry(true, "1.2.3.4", &["b"], "");
        assert_eq!(f.problems_for(&draft, None), [Problem::Duplicate("b".into())]);
        assert!(f.problems_for(&draft, Some(0)).is_empty(), "replacing the owner");
        let off = entry(false, "1.2.3.4", &["b"], "");
        assert!(f.problems_for(&off, None).is_empty());
    }

    #[test]
    fn invalid_addresses_and_names() {
        let f = round_trip("300.1.1.1 ok.example\n127.0.0.1 bad..name -dash\n");
        let p = f.problems();
        assert_eq!(p[&0], [Problem::InvalidAddress]);
        assert_eq!(
            p[&1],
            [
                Problem::InvalidHost("bad..name".into()),
                Problem::InvalidHost("-dash".into())
            ]
        );
        let many: Vec<String> = (0..10).map(|i| format!("h{i}")).collect();
        let line = many.join(" ");
        let f = HostsFile::parse(&format!("127.0.0.1 {line}\n"));
        assert_eq!(f.problems()[&0], [Problem::TooManyHosts]);
    }

    #[test]
    fn address_and_name_rules() {
        for ok in [
            "127.0.0.1",
            "0.0.0.0",
            "::1",
            "2001:db8::1",
            "fe80::1%12",
            "::ffff:1.2.3.4",
        ] {
            assert!(parse_address(ok).is_some(), "{ok}");
        }
        for bad in ["", "1.2.3", "localhost", "fe80::1%", "1.2.3.4%1", "[::1]"] {
            assert!(parse_address(bad).is_none(), "{bad}");
        }
        for ok in ["localhost", "a.b-c.example", "_srv.x", "xn--caf-dma.example"] {
            assert!(valid_host(ok), "{ok}");
        }
        for bad in ["", "a..b", ".a", "a.", "-a", "a-", "caf\u{e9}", "a/b"] {
            assert!(!valid_host(bad), "{bad}");
        }
    }

    #[test]
    fn well_formed_entries() {
        assert!(entry(true, "1.1.1.1", &["a"], "x").well_formed().is_ok());
        assert!(entry(true, "", &["a"], "").well_formed().is_err());
        assert!(entry(true, "1.1.1.1", &[], "").well_formed().is_err());
        assert!(entry(true, "1.1.1.1#", &["a"], "").well_formed().is_err());
        assert!(entry(true, "1.1.1.1", &["a#b"], "").well_formed().is_err());
        assert!(entry(true, "1.1.1.1", &["a"], "two\nlines")
            .well_formed()
            .is_err());
    }

    /// Read-only check against this machine's real hosts file.
    #[test]
    fn real_hosts_file_round_trips() {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        let path = std::path::Path::new(&root).join("System32\\drivers\\etc\\hosts");
        if let Ok(bytes) = std::fs::read(path) {
            assert_eq!(HostsFile::from_bytes(&bytes).to_bytes(), bytes);
        }
    }
}
