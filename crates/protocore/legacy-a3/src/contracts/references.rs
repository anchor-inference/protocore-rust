// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! RFC-3986-grade evidence-ref canonicalization.

use std::sync::LazyLock;

use regex::Regex;

/// A percent escape, stated once so both sides compile the same text.
pub const PERCENT_ESCAPE_PATTERN: &str = r"%([0-9A-Fa-f]{2})";

static PERCENT_ESCAPE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(PERCENT_ESCAPE_PATTERN).expect("percent escape"));

/// The quote characters a ref may be wrapped in, one layer deep.
pub const QUOTE_CHARS: &[char] = &['"', '\'', '`'];

/// The octets RFC 3986 calls unreserved, which are the only ones a percent
/// escape is decoded back to.
pub const UNRESERVED: &str = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-._~";

pub fn is_unreserved(ch: char) -> bool {
    UNRESERVED.contains(ch)
}

pub fn strip_enclosing_quotes(s: &str) -> &str {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return s;
    };
    let Some(last) = s.chars().next_back() else {
        return s;
    };
    if s.len() >= 2 && first == last && QUOTE_CHARS.contains(&first) {
        return &s[first.len_utf8()..s.len() - last.len_utf8()];
    }
    s
}

pub fn decode_unreserved_escape(hex: &str, whole: &str) -> String {
    let Ok(byte) = u8::from_str_radix(hex, 16) else {
        return whole.to_string();
    };
    let c = char::from(byte);
    if is_unreserved(c) {
        c.to_string()
    } else {
        whole.to_string()
    }
}

pub fn percent_decode_unreserved(s: &str) -> String {
    PERCENT_ESCAPE_RE
        .replace_all(s, |caps: &regex::Captures| {
            decode_unreserved_escape(&caps[1], &caps[0])
        })
        .into_owned()
}

pub fn remove_dot_segments(path: &str) -> String {
    if path.is_empty() {
        return path.to_string();
    }
    let leading_slash = path.starts_with('/');
    let trailing_slash = path.ends_with('/') && path.len() > 1;
    let mut out: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            out.pop();
            continue;
        }
        out.push(seg);
    }
    let mut rebuilt = out.join("/");
    if leading_slash {
        rebuilt = format!("/{rebuilt}");
    }
    if trailing_slash && rebuilt != "/" && !rebuilt.is_empty() {
        rebuilt.push('/');
    }
    rebuilt
}

pub fn strip_final_extension(path: &str) -> String {
    if path.is_empty() || path.ends_with('/') {
        return path.to_string();
    }
    let slash = path.rfind('/');
    let (head, last) = match slash {
        Some(i) => (&path[..=i], &path[i + 1..]),
        None => ("", path),
    };
    match last.rfind('.') {
        Some(dot) if dot > 0 => format!("{}{}", head, &last[..dot]),
        _ => path.to_string(),
    }
}

/// Strip a trailing URI fragment or `:line` / `:line:col` suffix.
///
/// A `#` immediately preceded by `&` is left intact (numeric character
/// reference, not a fragment opener). Line/col is the whole trailing
/// `:digits` or `:digits:digits` suffix, not only the last colon.
pub fn strip_sublocator(s: &str) -> String {
    if let Some(hash) = s.rfind('#') {
        let preceded_by_amp = hash > 0 && s.as_bytes()[hash - 1] == b'&';
        if !preceded_by_amp {
            return s[..hash].to_string();
        }
    }
    static LINE_COL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r":\d+(?::\d+)?$").expect("line-col"));
    if let Some(m) = LINE_COL.find(s) {
        return s[..m.start()].to_string();
    }
    s.to_string()
}

/// RFC-3986-grade canonical projection of an evidence ref, for comparison.
pub fn normalize_ref(s: &str, strip_extension: bool, casefold: bool) -> String {
    let mut out = s.trim().to_string();
    if out.is_empty() {
        return String::new();
    }
    out = strip_enclosing_quotes(&out).trim().to_string();
    out = percent_decode_unreserved(&out);
    static SLASHES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"/{2,}").expect("slashes"));
    out = SLASHES.replace_all(&out, "/").into_owned();
    out = remove_dot_segments(&out);
    if out.len() > 1 && out.ends_with('/') {
        out.pop();
    }
    out = strip_sublocator(&out);
    if strip_extension {
        out = strip_final_extension(&out);
    }
    if casefold {
        out = out.to_lowercase();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_whitespace_and_quotes() {
        assert_eq!(normalize_ref("  /docs/x.md  ", false, false), "/docs/x.md");
        assert_eq!(normalize_ref("\"/docs/x.md\"", false, false), "/docs/x.md");
        assert_eq!(normalize_ref("'/docs/x.md'", false, false), "/docs/x.md");
        assert_eq!(normalize_ref("`/docs/x.md`", false, false), "/docs/x.md");
    }

    #[test]
    fn percent_unreserved_only() {
        assert_eq!(
            normalize_ref("/docs/a%2Db.md", false, false),
            "/docs/a-b.md"
        );
        let out = normalize_ref("/docs/a%2Fb.md", false, false);
        assert_eq!(out.matches('/').count(), 2);
        assert!(out.contains("%2F") || out.contains("%2f"));
    }

    #[test]
    fn entity_hash_is_not_a_fragment() {
        let out = normalize_ref("/docs/a&#47;b.md", false, false);
        assert!(out.contains("&#47;"), "{out}");
        assert!(!out.ends_with('&'));
    }

    #[test]
    fn trailing_fragment_stripped() {
        assert_eq!(
            normalize_ref("/docs/a.md#row=5", false, false),
            "/docs/a.md"
        );
        assert_eq!(normalize_ref("/docs/a.md:12", false, false), "/docs/a.md");
        assert_eq!(
            normalize_ref("/docs/a.md:12:30", false, false),
            "/docs/a.md"
        );
        assert_eq!(
            normalize_ref("/docs/a&amp;b.md:12:30", false, false),
            "/docs/a&amp;b.md"
        );
    }

    #[test]
    fn idempotent() {
        let once = normalize_ref("/docs/./a%2Db.md/", false, false);
        assert_eq!(normalize_ref(&once, false, false), once);
    }
}
