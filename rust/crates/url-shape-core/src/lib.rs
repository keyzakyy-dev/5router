//! Trailing-slash normalisation and the repeated-slash redirect the Node front
//! door performs **before** any routing — ported from Next's own two helpers.
//!
//! Measured against `next start` (see ADR-166) and against the exact source:
//!
//! | Source | Behaviour |
//! |---|---|
//! | `shared/lib/router/utils/parse-relative-url.js` | `?`/`#` removed, `//` left alone, `.`/`..`/`%2e` resolved |
//! | `shared/lib/router/utils/normalize-repeated-slashes.js` | `\` → `/`, `//+` → `/`, query re-attached verbatim |
//! | `lib/load-custom-routes.js` (`trailingSlash: false`) | redirect `/:path+/` → `/:path+`, 308, `priority: true` |
//! | `server/base-server.js` | `res.redirect(cleanUrl, 308)` + `Refresh: 0;url=…`, body = destination |
//!
//! # Why this is safe next to the auth guard
//!
//! Neither helper looks at the session. The repeated-slash branch rewrites only
//! the **path**; the query is re-attached verbatim, so an API key travelling in
//! `?key=` is never copied into a new place. The trailing-slash branch can only
//! ever strip one `/`, so `//api/keys` is *not* a trailing-slash path — it goes
//! to the repeated-slash branch, where Next answers `308 /api/keys` with the
//! query untouched.
//!
//! # Where it sits relative to `auth_core::decide`
//!
//! Both Next steps happen before middleware, and this port keeps that: a
//! trailing-slash 308 is emitted **before** the auth decision. That is not a
//! leak — the redirect target is the request's own path minus one `/`, so a
//! caller learns nothing it did not already send — and it is what the
//! dashboard's client router relies on when it resolves a link with a trailing
//! slash.

/// `parseUrl` → `parse-relative-url` → `new URL(path, base)`: dot segments are
/// resolved, `%2e` counts as a dot segment.
///
/// Returns the normalised pathname only (the caller keeps its own query).
pub fn normalize_dot_segments(path: &str) -> String {
    // RFC 3986 §5.2.4, as the WHATWG parser applies it. Segments are kept as
    // written otherwise, so `%2F` inside a segment stays encoded.
    // WHATWG "path state", which is what `new URL()` runs and therefore what
    // `parseRelativeUrl` produces. An empty segment from `//` is a real segment
    // and survives; only `.` / `..` are special. `..` pops the last segment
    // (empty or not) and, when it is the final segment, leaves a trailing `/`.
    let segments: Vec<&str> = path.split('/').skip(1).collect();
    let last = segments.len().saturating_sub(1);
    let mut out: Vec<&str> = Vec::new();
    for (i, segment) in segments.iter().enumerate() {
        let terminated = i < last; // there is a `/` after this segment
        match dot_kind(segment) {
            Dot::Current => {
                if !terminated {
                    out.push("");
                }
            }
            Dot::Parent => {
                out.pop();
                if !terminated {
                    out.push("");
                }
            }
            Dot::None => out.push(segment),
        }
    }
    format!("/{}", out.join("/"))
}

/// How the WHATWG parser classifies one path segment.
enum Dot {
    None,
    Current,
    Parent,
}

/// `.`/`..` in their plain and percent-encoded spellings.
fn dot_kind(segment: &str) -> Dot {
    match segment.to_ascii_lowercase().as_str() {
        "." | "%2e" => Dot::Current,
        ".." | ".%2e" | "%2e." | "%2e%2e" => Dot::Parent,
        _ => Dot::None,
    }
}

/// `normalizeRepeatedSlashes(url)` — byte for byte.
///
/// `\` (and `\\`) become `/`, every run of `/` collapses to one, and the query
/// is re-attached exactly as it arrived (no re-encoding) because the source
/// splits on `?` and joins the remaining parts back with `?`.
pub fn normalize_repeated_slashes(url: &str) -> String {
    let mut parts = url.split('?');
    let path = parts.next().unwrap_or("");
    let query: Vec<&str> = parts.collect();
    let collapsed = collapse(path);
    if query.is_empty() {
        collapsed
    } else {
        format!("{collapsed}?{}", query.join("?"))
    }
}

fn collapse(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    let mut last_slash = false;
    for ch in path.chars() {
        let ch = if ch == '\\' { '/' } else { ch };
        if ch == '/' {
            if last_slash {
                continue;
            }
            last_slash = true;
        } else {
            last_slash = false;
        }
        out.push(ch);
    }
    out
}

/// Does the request path match Next's `source: '/:path+/'` rule?
///
/// `:path+` is a path-to-regexp value segment, which is **one-or-more
/// characters** — so `/a/` and `/a//` match, while `/` and `//` do not. (A bare
/// `//` is handled earlier by the repeated-slash branch and answers `308 /`.)
pub fn has_trailing_slash(path: &str) -> bool {
    path.len() > 2 && path.ends_with('/')
}

/// `destination: '/:path+'` — drop exactly one trailing slash.
pub fn strip_one_trailing_slash(path: &str) -> String {
    match path.strip_suffix('/') {
        Some(rest) if !rest.is_empty() => rest.to_string(),
        _ => path.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Values produced by Next's own `parseRelativeUrl` (run under Node) for the
    /// same inputs — see `tests/compat/next-trailing-slash-crosscheck.mjs`.
    #[test]
    fn dot_segments_match_next() {
        for (input, want) in [
            ("/a/./b/", "/a/b/"),
            ("/a/%2e/b/", "/a/b/"),
            ("/a/../b/", "/b/"),
            ("/a/%2e%2e/b/", "/b/"),
            ("/a//b/", "/a//b/"),
            ("//a/", "//a/"),
            ("/a/b//", "/a/b//"),
            ("/a/b/c/", "/a/b/c/"),
            ("/a", "/a"),
            ("/", "/"),
            ("/a/", "/a/"),
            ("/a/%2F", "/a/%2F"),
            ("/a%2F", "/a%2F"),
        ] {
            assert_eq!(normalize_dot_segments(input), want, "{input}");
        }
    }

    #[test]
    fn repeated_slashes_collapse_and_backslashes_flip() {
        assert_eq!(normalize_repeated_slashes("/a//b//"), "/a/b/");
        assert_eq!(normalize_repeated_slashes("//a/"), "/a/");
        assert_eq!(normalize_repeated_slashes("///a/"), "/a/");
        assert_eq!(normalize_repeated_slashes("/a\\"), "/a/");
        assert_eq!(normalize_repeated_slashes("/a\\\\"), "/a/");
        assert_eq!(normalize_repeated_slashes("/\\a/"), "/a/");
        // The query is re-attached verbatim, `?` in it included.
        assert_eq!(
            normalize_repeated_slashes("/a//b/?q=1&r=2"),
            "/a/b/?q=1&r=2"
        );
        assert_eq!(normalize_repeated_slashes("/a//?q=/x/"), "/a/?q=/x/");
        assert_eq!(normalize_repeated_slashes("/a//?q=1?z=2"), "/a/?q=1?z=2");
    }

    #[test]
    fn trailing_slash_rule_takes_exactly_one() {
        assert!(has_trailing_slash("/a/"));
        assert!(has_trailing_slash("/a//"));
        assert!(!has_trailing_slash("/"));
        assert!(!has_trailing_slash("/a"));
        assert_eq!(strip_one_trailing_slash("/a/"), "/a");
        assert_eq!(strip_one_trailing_slash("/a//"), "/a/");
        assert_eq!(strip_one_trailing_slash("/"), "/");
    }
}
