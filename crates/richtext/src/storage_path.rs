//! Paths of files in an agent's storage folder, and the app URLs that name them. Every caller
//! (the model, the APIs and the Markdown renderer) checks a path with these rules, so a URL
//! that renders is one the server would serve.

use std::fmt::Write;

/// Where an agent's files are served: `<prefix><agent id>/<path>`.
pub const URL_PREFIX: &str = "/api/v1/storage/";

pub const MAX_PATH_BYTES: usize = 512;
pub const MAX_SEGMENT_BYTES: usize = 128;
pub const MAX_DEPTH: usize = 16;

/// The path itself when it is a clean relative one, or why it isn't. Nothing is repaired: a
/// path has one spelling, so it can't name a file two ways.
pub fn normalize(path: &str) -> Result<&str, &'static str> {
    if path.is_empty() {
        return Err("can't be blank");
    }
    if path.len() > MAX_PATH_BYTES {
        return Err("is too long (maximum is 512 bytes)");
    }
    if path.chars().any(|c| c.is_control()) {
        return Err("can't contain control characters");
    }
    if path.contains(['\\', '#', '?']) {
        return Err("can't contain \\, # or ?");
    }
    let mut depth = 0;
    for segment in path.split('/') {
        depth += 1;
        match segment {
            "" => return Err("must be relative, without empty segments"),
            "." | ".." => return Err("can't contain . or .. segments"),
            _ if segment.len() > MAX_SEGMENT_BYTES => {
                return Err("has a segment that is too long (maximum is 128 bytes)");
            }
            _ => {}
        }
    }
    if depth > MAX_DEPTH {
        return Err("is too deep (maximum is 16 segments)");
    }
    Ok(path)
}

/// The URL of a file, with everything but unreserved characters escaped in each segment.
pub fn file_url(agent_id: i64, path: &str) -> String {
    let mut url = format!("{URL_PREFIX}{agent_id}/");
    for byte in path.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => {
                url.push(char::from(byte));
            }
            _ => write!(url, "%{byte:02X}").expect("writing to a String"),
        }
    }
    url
}

/// The agent and path a relative storage URL names. The path is checked after decoding, because a
/// browser reads `%2e%2e` as `..`.
pub fn parse_url(url: &str) -> Option<(i64, String)> {
    let (agent, path) = url.strip_prefix(URL_PREFIX)?.split_once('/')?;
    if agent.starts_with('0') || !agent.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let agent = agent.parse().ok()?;
    if path.contains(|c: char| c.is_whitespace() || matches!(c, '?' | '#' | '\\')) {
        return None;
    }
    let path = decode(path)?;
    normalize(&path).ok()?;
    Some((agent, path))
}

/// The last segment of a path.
pub fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn decode(text: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.bytes();
    while let Some(byte) = rest.next() {
        if byte != b'%' {
            bytes.push(byte);
            continue;
        }
        let high = char::from(rest.next()?).to_digit(16)?;
        let low = char::from(rest.next()?).to_digit(16)?;
        bytes.push((high * 16 + low) as u8);
    }
    String::from_utf8(bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_relative_paths_are_kept_as_written() {
        for path in [
            "a",
            "chart.png",
            "reports/2026/q4 summary.md",
            "données/été.csv",
            "100%_done.txt",
            ".hidden",
            "...",
            "a..b/c",
        ] {
            assert_eq!(normalize(path), Ok(path));
        }
        let longest = vec!["s".repeat(31); 16].join("/");
        assert_eq!(longest.len(), 511);
        assert_eq!(normalize(&longest), Ok(longest.as_str()));
        assert!(normalize(&"s".repeat(MAX_SEGMENT_BYTES)).is_ok());
    }

    #[test]
    fn everything_else_is_refused() {
        let deep = vec!["d"; MAX_DEPTH + 1].join("/");
        let long_segment = "s".repeat(MAX_SEGMENT_BYTES + 1);
        let long = vec!["s".repeat(120); 5].join("/");
        for path in [
            "",
            "/",
            "/a",
            "a/",
            "a//b",
            ".",
            "..",
            "./a",
            "a/./b",
            "../a",
            "a/../b",
            "a/..",
            "a\\b",
            "..\\a",
            "a\0b",
            "a\nb",
            "a\u{7f}",
            "a#b",
            "a?b",
            &deep,
            &long_segment,
            &long,
        ] {
            assert!(normalize(path).is_err(), "{path:?}");
        }
    }

    #[test]
    fn urls_round_trip() {
        for path in [
            "chart.png",
            "a b/100% \"x\" <y>&'z.md",
            "été/@[jo].csv",
            "a+b=c;d,e",
        ] {
            let url = file_url(12, path);
            assert!(
                !url.contains([' ', '"', '<', '>', '&', '\'', '@', '[']),
                "{url}"
            );
            assert_eq!(parse_url(&url), Some((12, path.to_owned())));
        }
        assert_eq!(file_url(3, "a b/c.png"), "/api/v1/storage/3/a%20b/c.png");
    }

    #[test]
    fn only_clean_relative_storage_urls_parse() {
        for url in [
            "https://example.com/api/v1/storage/1/a.png",
            "//example.com/api/v1/storage/1/a.png",
            "api/v1/storage/1/a.png",
            "/api/v1/storage/a.png",
            "/api/v1/storage/1",
            "/api/v1/storage/1/",
            "/api/v1/storage//a.png",
            "/api/v1/storage/0/a.png",
            "/api/v1/storage/01/a.png",
            "/api/v1/storage/-1/a.png",
            "/api/v1/storage/+1/a.png",
            "/api/v1/storage/99999999999999999999/a.png",
            "/api/v1/storage/1/../2/a.png",
            "/api/v1/storage/1/%2e%2e/a.png",
            "/api/v1/storage/1/%2E./a.png",
            "/api/v1/storage/1/a%2f..%2fb.png",
            "/api/v1/storage/1/a\\b.png",
            "/api/v1/storage/1/a%5cb.png",
            "/api/v1/storage/1/a%00.png",
            "/api/v1/storage/1/a%0a.png",
            "/api/v1/storage/1/a b.png",
            "/api/v1/storage/1/a.png?download=1",
            "/api/v1/storage/1/a.png#x",
            "/api/v1/storage/1/a%3fb",
            "/api/v1/storage/1/a%",
            "/api/v1/storage/1/a%zz",
            "/api/v1/storage/1/%ff",
            "/api/v1/storage_preview/1/a.png",
            "/API/v1/storage/1/a.png",
        ] {
            assert_eq!(parse_url(url), None, "{url}");
        }
    }
}
