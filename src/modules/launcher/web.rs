//! Web search from the launcher: `? query` opens the default browser on
//! `launcher.search_url`.

pub const DEFAULT_SEARCH_URL: &str = "https://duckduckgo.com/?q={query}";

/// Percent-encodes `s` for a URL: unreserved characters (`A-Z a-z 0-9 - _ . ~`) stay,
/// everything else, spaces included, becomes `%XX` for each of its UTF-8 bytes.
pub fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The address that searches for `query`: `template` with `{query}` replaced by the
/// encoded query, or with it appended when the template has no placeholder.
pub fn search_url(template: &str, query: &str) -> String {
    let q = encode(query.trim());
    if template.contains("{query}") {
        template.replace("{query}", &q)
    } else {
        format!("{template}{q}")
    }
}

/// The host name of a URL, to tell the user which engine will search.
pub fn host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let host = &rest[..end];
    host.strip_prefix("www.").unwrap_or(host)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_queries() {
        assert_eq!(encode("rust lang"), "rust%20lang");
        assert_eq!(encode("a&b=c?d/e#f+g"), "a%26b%3Dc%3Fd%2Fe%23f%2Bg");
        assert_eq!(encode("perché"), "perch%C3%A9");
        assert_eq!(encode("😀"), "%F0%9F%98%80");
        assert_eq!(encode("A-z_0.9~"), "A-z_0.9~");
        assert_eq!(encode("100%"), "100%25");
    }

    #[test]
    fn builds_search_urls() {
        assert_eq!(
            search_url(DEFAULT_SEARCH_URL, " caffè latte "),
            "https://duckduckgo.com/?q=caff%C3%A8%20latte"
        );
        assert_eq!(
            search_url("https://www.google.com/search?q=", "c++"),
            "https://www.google.com/search?q=c%2B%2B"
        );
        assert_eq!(
            search_url("https://example.com/s?a={query}&b={query}", "x y"),
            "https://example.com/s?a=x%20y&b=x%20y"
        );
    }

    #[test]
    fn host_names() {
        assert_eq!(host(DEFAULT_SEARCH_URL), "duckduckgo.com");
        assert_eq!(host("https://www.google.com/search?q="), "google.com");
        assert_eq!(host("bing.com?q="), "bing.com");
    }
}
