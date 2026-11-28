//! `open-sse/executors/veoaifree-web.js` — the free WordPress AJAX media
//! generator. No credential, no browser: plain HTTP with a scraped CSRF nonce.
//!
//! Flow, in the source's order:
//!
//! 1. `GET /` → scrape `"nonce":"<hex>"`.
//! 2. `POST wp-admin/admin-ajax.php` with `action=veo_video_generator`.
//!    * image: `actionType=banan-image-generator`, one reply of comma-separated
//!      URLs / base64 parts.
//!    * video: `actionType=full-video-generate` → `sceneData`, then
//!      `actionType=final-video-results` every [`POLL_INTERVAL_MS`] for at most
//!      [`MAX_POLLS`], then the mp4 artifact.
//! 3. Artifact download: manual redirects (max
//!    [`ARTIFACT_MAX_REDIRECTS`]), retried while the CDN answers 202/404/409/425,
//!    each hop **SSRF-checked**, must be `video/mp4`/octet-stream, ≤ 100 MB, and
//!    carry an `ftyp` box.
//!
//! # Security notes
//!
//! * The artifact URL comes from the provider's reply, not from the caller — but
//!   it is still untrusted input: every hop goes through
//!   `ssrf_guard_core::assert_public_url` and must be HTTPS, so a hijacked reply
//!   cannot make this server fetch an internal address.
//! * Redirects are followed manually for exactly that reason: an automatic
//!   follow would skip the check on the destination.
//! * Content type, size and the `ftyp` box are all verified before the bytes are
//!   accepted, so a redirect to an HTML error page cannot become a "video".

use std::time::Duration;

use web_executors_core::veoaifree as veo;

use crate::routes::video_executor::LaneError;

/// The URL a run actually calls: the test override when installed.
fn resolve(url: &str) -> String {
    #[cfg(any(test, feature = "test-hooks"))]
    if let Some(overridden) = crate::test_hooks::chat_host_url(url) {
        return overridden;
    }
    url.to_string()
}

/// The cookie jar a run carries — the source's `buildContext().cookieHeader`.
#[derive(Default)]
struct Session {
    cookie_header: String,
}

impl Session {
    /// `sessionFetch(context, url, init)`.
    async fn fetch(
        &mut self,
        client: &reqwest::Client,
        method: reqwest::Method,
        url: &str,
        headers: &[(&str, String)],
        body: Option<String>,
    ) -> Result<reqwest::Response, String> {
        let url = resolve(url);
        let mut request = client
            .request(method, &url)
            .timeout(Duration::from_millis(veo::FETCH_TIMEOUT_MS))
            .header(reqwest::header::USER_AGENT, veo::USER_AGENT)
            .header(reqwest::header::REFERER, format!("{}/", veo::BASE_URL));
        if !self.cookie_header.is_empty() {
            request = request.header(reqwest::header::COOKIE, self.cookie_header.clone());
        }
        for (name, value) in headers {
            request = request.header(*name, value);
        }
        if let Some(body) = body {
            request = request.body(body);
        }
        let response = request.send().await.map_err(|e| e.to_string())?;
        // `mergeSetCookies` — a rotating cookie must reach the next hop.
        let set_cookies: Vec<String> = response
            .headers()
            .get_all(reqwest::header::SET_COOKIE)
            .iter()
            .filter_map(|value| value.to_str().ok().map(str::to_string))
            .collect();
        if !set_cookies.is_empty() {
            self.cookie_header = veo::merge_set_cookies(&self.cookie_header, &set_cookies);
        }
        Ok(response)
    }

    /// `fetchNonce(context)`.
    async fn nonce(&mut self, client: &reqwest::Client) -> Result<String, String> {
        let response = self
            .fetch(client, reqwest::Method::GET, veo::BASE_URL, &[], None)
            .await?;
        let html = response.text().await.unwrap_or_default();
        veo::extract_nonce(&html).ok_or_else(|| {
            "failed to extract CSRF nonce from veoaifree.com (site layout changed or rate \
             limited)"
                .to_string()
        })
    }

    /// `postAjax(context, nonce, params)`.
    async fn post_ajax(
        &mut self,
        client: &reqwest::Client,
        nonce: &str,
        params: &[(&str, &str)],
    ) -> Result<String, String> {
        let response = self
            .fetch(
                client,
                reqwest::Method::POST,
                veo::AJAX_URL,
                &[
                    (
                        "Content-Type",
                        "application/x-www-form-urlencoded".to_string(),
                    ),
                    ("Origin", veo::BASE_URL.to_string()),
                ],
                Some(veo::ajax_form(nonce, params)),
            )
            .await?;
        Ok(response.text().await.unwrap_or_default())
    }
}

/// A wait between polls.
///
/// The real cadence is 20 s per video poll and 5 s per artifact retry, which a
/// wire test cannot spend; a test build collapses it. Never a default feature,
/// so a production build always waits the source's intervals.
async fn pause(ms: u64) {
    #[cfg(any(test, feature = "test-hooks"))]
    let ms = {
        let _ = ms;
        1
    };
    tokio::time::sleep(Duration::from_millis(ms)).await;
}

/// `assertPublicHost(hostname)` + the HTTPS requirement, per redirect hop.
///
/// Test builds only: a loopback URL is allowed so a wire test can serve the
/// artifact locally. The seam is `test-hooks`, never a default feature, so a
/// production build always applies both checks.
pub(crate) fn assert_downloadable(url: &str) -> Result<(), String> {
    #[cfg(any(test, feature = "test-hooks"))]
    if url.to_ascii_lowercase().starts_with("http://127.0.0.1")
        || url.to_ascii_lowercase().starts_with("http://localhost")
    {
        return Ok(());
    }
    if !url.to_ascii_lowercase().starts_with("https://") {
        return Err("artifact URL must use HTTPS".into());
    }
    ssrf_guard_core::assert_public_url(url)
        .map_err(|_| "artifact host is a blocked address".to_string())
}

/// A client that never follows a redirect — the artifact hop reads `Location`
/// itself so every destination is SSRF-checked first.
fn no_follow_client() -> reqwest::Client {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap_or_else(|_| reqwest::Client::new())
        })
        .clone()
}

/// `downloadArtifact(context, artifactUrl)`.
async fn download_artifact(cookie_header: &str, url: &str) -> Result<Vec<u8>, DownloadError> {
    let no_follow_client = no_follow_client();
    let mut current = url.to_string();
    for _ in 0..=veo::ARTIFACT_MAX_REDIRECTS {
        assert_downloadable(&current).map_err(DownloadError::Fatal)?;
        // A redirect must not be followed automatically: the destination is
        // untrusted and has to pass `assert_downloadable` first.
        let mut request = no_follow_client
            .get(resolve(&current))
            .timeout(Duration::from_millis(veo::FETCH_TIMEOUT_MS))
            .header(reqwest::header::USER_AGENT, veo::USER_AGENT)
            .header(reqwest::header::REFERER, format!("{}/", veo::BASE_URL));
        if !cookie_header.is_empty() {
            request = request.header(reqwest::header::COOKIE, cookie_header);
        }
        let response = request
            .send()
            .await
            .map_err(|e| DownloadError::Fatal(e.to_string()))?;
        let status = response.status();
        if status.is_redirection() {
            let Some(location) = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
            else {
                return Err(DownloadError::Fatal(
                    "artifact redirect is missing a destination".into(),
                ));
            };
            current = resolve_location(&current, location)
                .ok_or_else(|| DownloadError::Fatal("artifact redirect is invalid".into()))?;
            continue;
        }
        if veo::RETRYABLE_ARTIFACT_STATUSES.contains(&status.as_u16()) {
            return Err(DownloadError::NotReady);
        }
        if !status.is_success() {
            return Err(DownloadError::Fatal(format!(
                "artifact download failed (HTTP {})",
                status.as_u16()
            )));
        }
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_string();
        if !veo::artifact_content_type_allowed(&content_type) {
            let mime = content_type
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_lowercase();
            return Err(DownloadError::Fatal(format!(
                "artifact returned unsupported content type ({mime})"
            )));
        }
        let bytes = response
            .bytes()
            .await
            .map_err(|e| DownloadError::Fatal(e.to_string()))?;
        if veo::artifact_too_large(&bytes) {
            return Err(DownloadError::Fatal("artifact exceeds 100MB limit".into()));
        }
        if !veo::is_mp4(&bytes) {
            return Err(DownloadError::Fatal(
                "artifact is not a valid MP4 file".into(),
            ));
        }
        return Ok(bytes.to_vec());
    }
    Err(DownloadError::Fatal(
        "artifact exceeded the redirect limit".into(),
    ))
}

enum DownloadError {
    /// The CDN says the file is not there *yet* — retry after an interval.
    NotReady,
    Fatal(String),
}

/// `new URL(location, url).toString()` for the shapes a CDN redirect uses.
fn resolve_location(base: &str, location: &str) -> Option<String> {
    let location = location.trim();
    if location.to_ascii_lowercase().starts_with("http://")
        || location.to_ascii_lowercase().starts_with("https://")
    {
        return Some(location.to_string());
    }
    // Protocol-relative.
    if let Some(rest) = location.strip_prefix("//") {
        return Some(format!("https://{rest}"));
    }
    let scheme_end = base.find("://")? + 3;
    let host_end = base[scheme_end..]
        .find('/')
        .map(|i| scheme_end + i)
        .unwrap_or(base.len());
    if location.starts_with('/') {
        return Some(format!("{}{}", &base[..host_end], location));
    }
    // Relative to the base's directory.
    let dir_end = base
        .rfind('/')
        .filter(|&i| i >= host_end)
        .unwrap_or(host_end);
    Some(format!("{}/{}", &base[..dir_end], location))
}

/// `downloadArtifactWithRetry`.
async fn download_with_retry(session: &Session, url: &str) -> Result<Vec<u8>, String> {
    let mut last: Option<String> = None;
    for _ in 0..veo::ARTIFACT_READY_MAX_ATTEMPTS {
        match download_artifact(&session.cookie_header, url).await {
            Ok(bytes) => return Ok(bytes),
            Err(DownloadError::Fatal(message)) => return Err(message),
            Err(DownloadError::NotReady) => {
                last = Some("artifact not available yet".into());
                pause(veo::ARTIFACT_READY_RETRY_INTERVAL_MS).await;
            }
        }
    }
    Err(last.unwrap_or_else(|| "artifact did not become available in time".into()))
}

/// `generateMedia({kind:"image"})` for the image route: a URL part stays a URL.
///
/// The source's adapter forwards `{url}` untouched, so the server never fetches
/// a provider-supplied image — the response carries the link instead.
pub async fn generate_image_items(
    client: &reqwest::Client,
    prompt: &str,
    size: Option<&str>,
) -> Result<Vec<crate::routes::media_v1::MediaItem>, LaneError> {
    if prompt.trim().is_empty() {
        return Err(LaneError::client("prompt is required"));
    }
    let mut session = Session::default();
    let nonce = session.nonce(client).await.map_err(LaneError::upstream)?;
    let reply = session
        .post_ajax(
            client,
            &nonce,
            &[
                ("promptIMG", prompt),
                ("totalVariationsIMG", "1"),
                (
                    "aspectRatioIMG",
                    &veo::map_aspect_ratio(size, "IMAGE_ASPECT_RATIO"),
                ),
                ("actionType", "banan-image-generator"),
            ],
        )
        .await
        .map_err(LaneError::upstream)?;
    let trimmed = reply.trim();
    if veo::reply_failed(trimmed) {
        return Err(LaneError::upstream(format!(
            "veoaifree image generation failed: {}",
            head(trimmed, 120)
        )));
    }
    let items: Vec<crate::routes::media_v1::MediaItem> = veo::image_parts(trimmed)
        .into_iter()
        .map(|part| match part {
            veo::ImagePart::Url(url) => crate::routes::media_v1::MediaItem::Url(url),
            veo::ImagePart::B64(data) => {
                crate::routes::media_v1::MediaItem::B64(data, "image/png".to_string())
            }
        })
        .collect();
    if items.is_empty() {
        return Err(LaneError::upstream(
            "veoaifree image generation returned no media",
        ));
    }
    Ok(items)
}

/// `generateMedia({prompt, kind, size, credentials})`.
///
/// `kind` is `"image"` or `"video"`; the caller validates it.
pub async fn generate_media(
    client: &reqwest::Client,
    prompt: &str,
    kind: &str,
    size: Option<&str>,
) -> Result<Vec<(String, String)>, LaneError> {
    if prompt.trim().is_empty() {
        return Err(LaneError::client("prompt is required"));
    }
    let mut session = Session::default();
    let nonce = session.nonce(client).await.map_err(LaneError::upstream)?;

    // The image route has its own entry point (it keeps a URL as a URL); a
    // caller here asking for an image gets the same bytes inlined.
    if kind == "image" {
        let items = generate_image_items(client, prompt, size).await?;
        return Ok(items
            .into_iter()
            .map(|item| match item {
                crate::routes::media_v1::MediaItem::B64(b64, mime) => (b64, mime),
                crate::routes::media_v1::MediaItem::Url(url) => (url, String::new()),
            })
            .collect());
    }

    let submitted = session
        .post_ajax(
            client,
            &nonce,
            &[
                ("prompt", prompt),
                ("totalVariations", "1"),
                (
                    "aspectRatio",
                    &veo::map_aspect_ratio(size, "VIDEO_ASPECT_RATIO"),
                ),
                ("actionType", "full-video-generate"),
            ],
        )
        .await
        .map_err(LaneError::upstream)?;
    let scene_data = submitted.trim().to_string();
    if veo::reply_failed(&scene_data) {
        return Err(LaneError::upstream(format!(
            "veoaifree video submit failed: {}",
            head(&scene_data, 120)
        )));
    }

    for _ in 0..veo::MAX_POLLS {
        pause(veo::POLL_INTERVAL_MS).await;
        let polled = session
            .post_ajax(
                client,
                &nonce,
                &[
                    ("sceneData", &scene_data),
                    ("actionType", "final-video-results"),
                ],
            )
            .await
            .map_err(LaneError::upstream)?;
        let trimmed = polled.trim();
        if veo::reply_failed(trimmed) {
            continue;
        }
        let Some(url) = veo::video_url(trimmed) else {
            continue;
        };
        let bytes = download_with_retry(&session, &url)
            .await
            .map_err(LaneError::upstream)?;
        return Ok(vec![(b64_encode(&bytes), "video/mp4".to_string())]);
    }
    Err(LaneError::upstream(
        "veoaifree video generation timed out after 10 minutes",
    ))
}

fn b64_encode(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// `trimmed.slice(0, 120)` on characters, so a multi-byte reply cannot panic.
fn head(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_location_resolves_absolute_protocol_relative_and_relative() {
        assert_eq!(
            resolve_location("https://cdn/x/a.mp4", "https://cdn2/b.mp4").as_deref(),
            Some("https://cdn2/b.mp4")
        );
        assert_eq!(
            resolve_location("https://cdn/x/a.mp4", "//cdn2/b.mp4").as_deref(),
            Some("https://cdn2/b.mp4")
        );
        assert_eq!(
            resolve_location("https://cdn/x/a.mp4", "/y/b.mp4").as_deref(),
            Some("https://cdn/y/b.mp4")
        );
        assert_eq!(
            resolve_location("https://cdn/x/a.mp4", "b.mp4").as_deref(),
            Some("https://cdn/x/b.mp4")
        );
    }

    #[test]
    fn a_plain_http_redirect_destination_is_refused() {
        assert!(assert_downloadable("http://cdn/x.mp4").is_err());
    }

    #[test]
    fn a_loopback_artifact_host_is_refused() {
        for url in [
            "https://127.0.0.1/x.mp4",
            "https://localhost/x.mp4",
            "https://169.254.169.254/latest/meta-data",
            "https://[::1]/x.mp4",
        ] {
            assert!(assert_downloadable(url).is_err(), "{url}");
        }
    }

    #[test]
    fn a_public_host_passes_the_literal_check() {
        assert!(assert_downloadable("https://cdn.example.com/x.mp4").is_ok());
    }

    #[test]
    fn the_reply_head_is_cut_on_characters() {
        assert_eq!(head("abcdef", 3), "abc");
        assert_eq!(head("日本語テキスト", 2), "日本");
        assert_eq!(head("abc", 100), "abc");
    }
}
