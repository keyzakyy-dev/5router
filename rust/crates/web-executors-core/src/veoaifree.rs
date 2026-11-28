//! Port of the pure half of `open-sse/executors/veoaifree-web.js`.
//!
//! veoaifree.com is a no-auth WordPress AJAX generator: `action=veo_video_generator`
//! with a CSRF `nonce` scraped from the landing page. The transport lives in
//! `crates/server/src/routes/chat/veoaifree_web.rs`; everything here is pure.
//!
//! | JS | Rust |
//! |---|---|
//! | `mapAspectRatio(size, prefix)` | [`map_aspect_ratio`] |
//! | `fetchNonce`'s regex | [`extract_nonce`] |
//! | `mergeSetCookies` | [`merge_set_cookies`] |
//! | the AJAX form body | [`ajax_form`] |
//! | the `"0"`/`error` check on a reply | [`reply_failed`] |
//! | the image reply's `,` split | [`image_parts`] |
//! | the poll reply's first URL | [`video_url`] |
//! | `downloadArtifact`'s MP4 checks | [`is_mp4`], [`artifact_too_large`] |
//!
//! # Security notes
//!
//! The artifact download follows a **provider**, not caller, supplied URL, so it
//! still needs SSRF filtering: a compromised or malicious reply could point at
//! an internal host. [`crate::veoaifree::is_mp4`] and the size cap live here so
//! the transport keeps only the network part.

/// `BASE_URL`.
pub const BASE_URL: &str = "https://veoaifree.com";
/// `AJAX_URL`.
pub const AJAX_URL: &str = "https://veoaifree.com/wp-admin/admin-ajax.php";
/// `USER_AGENT`.
pub const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
                              (KHTML, like Gecko) Chrome/149.0.0.0 Safari/537.36";
/// `POLL_INTERVAL_MS`.
pub const POLL_INTERVAL_MS: u64 = 20_000;
/// `MAX_POLLS` (10 minutes).
pub const MAX_POLLS: u32 = 30;
/// `FETCH_TIMEOUT_MS`.
pub const FETCH_TIMEOUT_MS: u64 = 30_000;
/// `ARTIFACT_MAX_BYTES`.
pub const ARTIFACT_MAX_BYTES: usize = 100 * 1024 * 1024;
/// `ARTIFACT_MAX_REDIRECTS`.
pub const ARTIFACT_MAX_REDIRECTS: u32 = 3;
/// `ARTIFACT_READY_MAX_ATTEMPTS`.
pub const ARTIFACT_READY_MAX_ATTEMPTS: u32 = 12;
/// `ARTIFACT_READY_RETRY_INTERVAL_MS`.
pub const ARTIFACT_READY_RETRY_INTERVAL_MS: u64 = 5_000;
/// `RETRYABLE_ARTIFACT_STATUSES`.
pub const RETRYABLE_ARTIFACT_STATUSES: [u16; 4] = [202, 404, 409, 425];

/// `mapAspectRatio(size, prefix)`.
pub fn map_aspect_ratio(size: Option<&str>, prefix: &str) -> String {
    let value = size.unwrap_or("").to_lowercase();
    if value.contains("9:16") || value.contains("portrait") {
        format!("{prefix}_PORTRAIT")
    } else if value.contains("1:1") || value.contains("square") {
        format!("{prefix}_SQUARE")
    } else {
        // The source's default is 16:9.
        format!("{prefix}_LANDSCAPE")
    }
}

/// `html.match(/nonce":"([a-f0-9]+)"/)`.
///
/// The pattern needs the **closing quote**, so a run of lowercase hex followed
/// by anything else is not a match — and `String.match` (no `/g`) scans forward
/// for the next complete match, so a failed occurrence does not end the search.
pub fn extract_nonce(html: &str) -> Option<String> {
    const MARKER: &str = "nonce\":\"";
    let mut search_from = 0usize;
    while let Some(offset) = html[search_from..].find(MARKER) {
        let start = search_from + offset + MARKER.len();
        let rest = &html[start..];
        let end = rest
            .find(|c: char| !(c.is_ascii_hexdigit() && !c.is_ascii_uppercase()))
            .unwrap_or(rest.len());
        // `[a-f0-9]+` needs at least one character, then a literal `"`.
        if end > 0 && rest[end..].starts_with('"') {
            return Some(rest[..end].to_string());
        }
        search_from = start;
    }
    None
}

/// `mergeSetCookies(context, response)` — the first `name=value` pair of each
/// `Set-Cookie` line, folded into a cookie header. The **last** value of a name
/// wins and the order is the source's `Map` insertion order.
pub fn merge_set_cookies(cookie_header: &str, set_cookies: &[String]) -> String {
    let mut jar: Vec<(String, String)> = Vec::new();
    for part in cookie_header.split(';') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let Some(eq) = part.find('=') else { continue };
        if eq == 0 {
            continue;
        }
        set_in_place(
            &mut jar,
            part[..eq].trim().to_string(),
            part[eq + 1..].to_string(),
        );
    }
    for set_cookie in set_cookies {
        let pair = set_cookie.split(';').next().unwrap_or("").trim();
        let Some(eq) = pair.find('=') else { continue };
        // `eq > 0 && pair.slice(eq + 1)` — an empty value is ignored.
        if eq == 0 || eq + 1 >= pair.len() {
            continue;
        }
        set_in_place(
            &mut jar,
            pair[..eq].trim().to_string(),
            pair[eq + 1..].to_string(),
        );
    }
    jar.iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect::<Vec<_>>()
        .join("; ")
}

fn set_in_place(jar: &mut Vec<(String, String)>, name: String, value: String) {
    match jar.iter_mut().find(|(existing, _)| *existing == name) {
        Some((_, slot)) => *slot = value,
        None => jar.push((name, value)),
    }
}

/// The `URLSearchParams` body of `postAjax(context, nonce, params)`.
///
/// `action` and `nonce` come first and a later param of the same name overwrites
/// them, exactly as the source's object spread does.
pub fn ajax_form(nonce: &str, params: &[(&str, &str)]) -> String {
    let mut pairs: Vec<(String, String)> = vec![
        ("action".into(), "veo_video_generator".into()),
        ("nonce".into(), nonce.into()),
    ];
    for (key, value) in params {
        match pairs.iter_mut().find(|(existing, _)| existing == key) {
            Some((_, slot)) => *slot = value.to_string(),
            None => pairs.push((key.to_string(), value.to_string())),
        }
    }
    pairs
        .iter()
        .map(|(key, value)| format!("{}={}", form_encode(key), form_encode(value)))
        .collect::<Vec<_>>()
        .join("&")
}

/// `URLSearchParams` encoding: spaces become `+`, everything outside the
/// unreserved set is percent-encoded.
fn form_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => {
                out.push(byte as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// `!trimmed || trimmed === "0" || trimmed.toLowerCase().includes("error")`.
pub fn reply_failed(reply: &str) -> bool {
    let trimmed = reply.trim();
    trimmed.is_empty() || trimmed == "0" || trimmed.to_lowercase().contains("error")
}

/// The image reply: `split(",")` → trim → drop empties, then a URL keeps `url`
/// and anything else is base64 PNG.
pub enum ImagePart {
    Url(String),
    B64(String),
}

pub fn image_parts(reply: &str) -> Vec<ImagePart> {
    reply
        .trim()
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(|part| {
            let lower = part.to_ascii_lowercase();
            if lower.starts_with("http://") || lower.starts_with("https://") {
                ImagePart::Url(part.to_string())
            } else {
                ImagePart::B64(part.to_string())
            }
        })
        .collect()
}

/// The poll reply's first `http(s)` part, splitting on `,` **and** newlines.
pub fn video_url(reply: &str) -> Option<String> {
    reply
        .split([',', '\n'])
        .map(str::trim)
        .find(|part| {
            let lower = part.to_ascii_lowercase();
            lower.starts_with("http://") || lower.starts_with("https://")
        })
        .map(str::to_string)
}

/// `buffer.length < 12 || buffer.toString("ascii", 4, 8) !== "ftyp"`.
pub fn is_mp4(buffer: &[u8]) -> bool {
    buffer.len() >= 12 && &buffer[4..8] == b"ftyp"
}

/// `buffer.byteLength > ARTIFACT_MAX_BYTES`.
pub fn artifact_too_large(buffer: &[u8]) -> bool {
    buffer.len() > ARTIFACT_MAX_BYTES
}

/// `artifact returned unsupported content type` — only these two pass.
pub fn artifact_content_type_allowed(content_type: &str) -> bool {
    let mime = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_lowercase();
    mime == "video/mp4" || mime == "application/octet-stream"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_aspect_ratio_takes_the_first_matching_word_and_defaults_landscape() {
        assert_eq!(
            map_aspect_ratio(Some("9:16"), "VIDEO_ASPECT_RATIO"),
            "VIDEO_ASPECT_RATIO_PORTRAIT"
        );
        assert_eq!(map_aspect_ratio(Some("Portrait"), "X"), "X_PORTRAIT");
        assert_eq!(map_aspect_ratio(Some("1024x1024 1:1"), "X"), "X_SQUARE");
        assert_eq!(map_aspect_ratio(Some("square"), "X"), "X_SQUARE");
        assert_eq!(map_aspect_ratio(Some("16:9"), "X"), "X_LANDSCAPE");
        assert_eq!(map_aspect_ratio(None, "X"), "X_LANDSCAPE");
        // `9:16` wins over `1:1` because the source tests the two in that order.
        assert_eq!(map_aspect_ratio(Some("9:16 1:1"), "X"), "X_PORTRAIT");
    }

    #[test]
    fn the_nonce_is_lowercase_hex_from_the_first_marker() {
        assert_eq!(
            extract_nonce(r#"<script>{"nonce":"1a2b3c"}</script>"#).as_deref(),
            Some("1a2b3c")
        );
        // An uppercase letter breaks `[a-f0-9]+`, and the pattern needs the
        // closing quote, so this is not a match at all — the source returns null.
        assert_eq!(extract_nonce(r#""nonce":"abcdEF""#), None);
        // `match` scans forward: a completed match later in the document wins.
        assert_eq!(
            extract_nonce(r#""nonce":"abcdEF" ... "nonce":"12""#).as_deref(),
            Some("12")
        );
        assert_eq!(extract_nonce(r#""nonce":"""#), None);
        assert_eq!(extract_nonce("no marker here"), None);
    }

    #[test]
    fn set_cookies_fold_into_the_header_with_the_last_value_winning() {
        let merged = merge_set_cookies(
            "a=1; b=2",
            &["c=3; Path=/; HttpOnly".to_string(), "a=9".to_string()],
        );
        assert_eq!(merged, "a=9; b=2; c=3");
        // A pair with an empty value is skipped, as `pair.slice(eq+1)` is falsy.
        assert_eq!(merge_set_cookies("a=1", &["b=".to_string()]), "a=1");
    }

    #[test]
    fn the_ajax_form_puts_action_and_nonce_first_and_encodes_like_urlsearchparams() {
        assert_eq!(
            ajax_form("n1", &[("prompt", "a cat & dog"), ("actionType", "full-video-generate")]),
            "action=veo_video_generator&nonce=n1&prompt=a+cat+%26+dog&actionType=full-video-generate"
        );
        // A later `nonce` overwrites the first, as the object spread does.
        assert_eq!(
            ajax_form("n1", &[("nonce", "n2")]),
            "action=veo_video_generator&nonce=n2"
        );
    }

    #[test]
    fn an_empty_zero_or_error_reply_is_a_failure() {
        assert!(reply_failed(""));
        assert!(reply_failed("   "));
        assert!(reply_failed("0"));
        assert!(reply_failed("0 "));
        assert!(reply_failed("{\"Error\":\"rate limited\"}"));
        assert!(!reply_failed("https://cdn/x.mp4"));
    }

    #[test]
    fn the_image_reply_splits_into_urls_and_base64_parts() {
        let parts = image_parts("https://a/x.png, , iVBORw0KGgo=");
        assert_eq!(parts.len(), 2);
        assert!(matches!(&parts[0], ImagePart::Url(u) if u == "https://a/x.png"));
        assert!(matches!(&parts[1], ImagePart::B64(b) if b == "iVBORw0KGgo="));
    }

    #[test]
    fn the_poll_reply_yields_the_first_url_across_commas_and_newlines() {
        assert_eq!(
            video_url("0\nhttps://cdn/a.mp4,https://cdn/b.mp4").as_deref(),
            Some("https://cdn/a.mp4")
        );
        assert_eq!(video_url("0"), None);
    }

    #[test]
    fn an_mp4_needs_the_ftyp_box_and_twelve_bytes() {
        assert!(is_mp4(b"\x00\x00\x00\x20ftypisom"));
        assert!(!is_mp4(b"\x00\x00\x00\x20ftyp"));
        assert!(!is_mp4(b"\x00\x00\x00\x20mtifisom"));
        assert!(!is_mp4(b""));
    }

    #[test]
    fn only_mp4_and_octet_stream_artifacts_are_accepted() {
        assert!(artifact_content_type_allowed("video/mp4"));
        assert!(artifact_content_type_allowed("video/mp4; charset=binary"));
        assert!(artifact_content_type_allowed("Application/Octet-Stream"));
        assert!(!artifact_content_type_allowed("text/html"));
        assert!(!artifact_content_type_allowed("image/png"));
    }

    #[test]
    fn the_retryable_statuses_are_the_source_set() {
        assert_eq!(RETRYABLE_ARTIFACT_STATUSES, [202, 404, 409, 425]);
    }
}
