//! Port of `open-sse/utils/upstreamHeaders.js`.
//!
//! Forwards only the retry-signalling headers of an upstream response. Names are
//! lowercased and the output order follows the JS `forEach` order, so a
//! `Headers`-like source iterated in insertion order produces the same object.

const FORWARDED: [&str; 2] = ["retry-after", "x-should-retry"];
const FORWARDED_PREFIX: &str = "anthropic-ratelimit-";

/// `upstreamResponseHeaders(headers)` over an ordered `(name, value)` list.
pub fn upstream_response_headers<I, K, V>(headers: I) -> Vec<(String, String)>
where
    I: IntoIterator<Item = (K, V)>,
    K: AsRef<str>,
    V: AsRef<str>,
{
    let mut out = Vec::new();
    for (name, value) in headers {
        let key = name.as_ref().to_lowercase();
        if FORWARDED.contains(&key.as_str()) || key.starts_with(FORWARDED_PREFIX) {
            out.push((key, value.as_ref().to_string()));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_only_retry_headers_in_source_order() {
        let h = [
            ("Retry-After", "5"),
            ("anthropic-ratelimit-x", "9"),
            ("other", "n"),
            ("X-Should-Retry", "true"),
        ];
        assert_eq!(
            upstream_response_headers(h),
            vec![
                ("retry-after".to_string(), "5".to_string()),
                ("anthropic-ratelimit-x".to_string(), "9".to_string()),
                ("x-should-retry".to_string(), "true".to_string()),
            ]
        );
    }

    #[test]
    fn empty_in_empty_out() {
        let none: [(&str, &str); 0] = [];
        assert!(upstream_response_headers(none).is_empty());
    }
}
