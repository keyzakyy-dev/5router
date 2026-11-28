//! Pure half of `open-sse/executors/uc-web.js`.
//!
//! | JS | Rust |
//! |---|---|
//! | `UC_IMAGE_MODELS` / `UC_VIDEO_MODELS` | [`image_model`], [`video_model`], [`image_models`], [`video_models`] |
//! | `UC_ASPECT_SIZES` + `aspectFor` | [`aspect_for`] |
//! | `parseCookieJar` | [`utils_core::web_identity::cookie_jar`] |
//! | `decodeJwt` | [`utils_core::web_identity::decode_jwt_payload`] |
//! | `buildCookieHeader` | [`build_cookie_header`] |
//! | `withRotatedClient` | [`with_rotated_client`] |
//! | the `/v2/image-gen` body | [`image_body`] |
//! | the `/image_to_video` body | [`video_body`] |
//! | `resolveImageBytes` (the `data:`/plain-base64 shapes) | [`decode_image_ref`] |
//!
//! # What is *not* here
//!
//! The Clerk token mint, the signed-URL upload and the result polling are all
//! `fetch` round trips, so they live in the server transport. What lives here are
//! the decisions those hops make: which model id is valid, which aspect a size
//! maps to, which fields the upstream body carries.
//!
//! # Security
//!
//! The `__client` cookie is the durable credential and the minted `__session` JWT
//! is short-lived (60 s). Neither is logged; [`with_rotated_client`] exists so the
//! rotated cookie can be persisted back to the connection instead of letting
//! Clerk's rotation chain drift away from the stored value.

use serde_json::{json, Value};
use utils_core::web_identity::{cookie_jar, decode_jwt_payload};

/// `UC_ORIGIN`.
pub const UC_ORIGIN: &str = "https://uncensored.com";
/// `UC_CLERK_FAPI`.
pub const UC_CLERK_FAPI: &str = "https://clerk.uncensored.com";
/// `UC_CLERK_JS_VERSION`.
pub const UC_CLERK_JS_VERSION: &str = "5.127.1";
/// `UC_IMAGE_URL`.
pub const UC_IMAGE_URL: &str = "https://internal.chatuncensored.ai/v2/image-gen";
/// `UC_VIDEO_URL`.
pub const UC_VIDEO_URL: &str = "https://internal.chatuncensored.ai/image_to_video";
/// `UC_SIGNED_URL`.
pub const UC_SIGNED_URL: &str = "https://internal-6.pubyar.com/generate-signed-url";
/// `POLL_INTERVAL_MS`.
pub const POLL_INTERVAL_MS: u64 = 5_000;
/// `POLL_TIMEOUT_MS`.
pub const POLL_TIMEOUT_MS: u64 = 300_000;
/// `UC_IMAGE_MODE`.
pub const UC_IMAGE_MODE: &str = "dev";
/// `UC_MODERATION_MODE`.
pub const UC_MODERATION_MODE: &str = "SUPER_LIGHT";
/// `UC_COUNTRY`.
pub const UC_COUNTRY: &str = "US";
/// `UC_DEFAULT_IMAGE_MODEL`.
pub const UC_DEFAULT_IMAGE_MODEL: &str = "seedream-v4.5";
/// `UC_DEFAULT_VIDEO_MODEL`.
pub const UC_DEFAULT_VIDEO_MODEL: &str = "default";
/// The User-Agent `resolveImageBytes` sends for a remote input image.
pub const IMAGE_FETCH_USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) \
     AppleWebKit/537.36 (KHTML, like Gecko) Chrome/155.0.0.0 Safari/537.36";

/// `UC_ASPECT_SIZES` — ratio to the pixel size `/v2/image-gen` accepts.
const ASPECT_SIZES: [(&str, (&str, &str)); 10] = [
    ("1:1", ("1024", "1024")),
    ("16:9", ("1024", "576")),
    ("9:16", ("576", "1024")),
    ("4:3", ("1024", "768")),
    ("3:4", ("768", "1024")),
    ("3:2", ("1152", "768")),
    ("2:3", ("768", "1152")),
    ("4:5", ("896", "1120")),
    ("5:4", ("1120", "896")),
    ("21:9", ("1344", "576")),
];

/// One image model's accepted controls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageModelSpec {
    pub name: &'static str,
    /// The `model_version` sent upstream when it differs from the registry id.
    pub upstream: Option<&'static str>,
    /// Accepted ratios; empty means any ratio.
    pub aspects: &'static [&'static str],
    /// Accepted resolutions, when the model takes one.
    pub resolutions: &'static [&'static str],
    /// Accepted quality tiers, when the model takes one.
    pub qualities: &'static [&'static str],
}

const fn image(
    name: &'static str,
    upstream: Option<&'static str>,
    aspects: &'static [&'static str],
    resolutions: &'static [&'static str],
) -> ImageModelSpec {
    ImageModelSpec {
        name,
        upstream,
        aspects,
        resolutions,
        qualities: &[],
    }
}

/// `UC_IMAGE_MODELS` — the text-to-image catalog.
const IMAGE_MODELS: [(&str, ImageModelSpec); 25] = [
    (
        "seedream-v4.5",
        image(
            "Seedream v4.5",
            None,
            &["1:1", "16:9", "9:16", "4:3", "3:4"],
            &[],
        ),
    ),
    (
        "seedream-v5",
        image(
            "Seedream v5",
            None,
            &["1:1", "16:9", "9:16", "4:3", "3:4", "3:2", "2:3"],
            &[],
        ),
    ),
    (
        "seedream-v5-flash",
        image(
            "Seedream v5 Flash",
            None,
            &[
                "1:1", "16:9", "9:16", "4:3", "3:4", "3:2", "2:3", "4:5", "5:4", "21:9",
            ],
            &["1k", "1.5k", "2k"],
        ),
    ),
    (
        "nano-banana-pro-ultra",
        image(
            "Nano Banana Pro Ultra",
            None,
            &[
                "1:1", "3:2", "2:3", "3:4", "4:3", "4:5", "5:4", "9:16", "16:9", "21:9",
            ],
            &["4k", "8k"],
        ),
    ),
    (
        "nano-banana-pro",
        image(
            "Nano Banana Pro",
            None,
            &[
                "1:1", "2:3", "3:2", "3:4", "4:3", "4:5", "5:4", "9:16", "16:9", "21:9",
            ],
            &["1k", "2k", "4k"],
        ),
    ),
    (
        "nano-banana",
        image(
            "Nano Banana",
            None,
            &[
                "1:1", "9:16", "16:9", "3:4", "4:3", "3:2", "2:3", "5:4", "4:5", "21:9",
            ],
            &[],
        ),
    ),
    (
        "nano-banana-2",
        image(
            "Nano Banana 2",
            None,
            &[
                "1:1", "3:2", "2:3", "3:4", "4:3", "4:5", "5:4", "9:16", "16:9", "21:9",
            ],
            &["1k", "2k", "4k"],
        ),
    ),
    (
        "gpt-image",
        ImageModelSpec {
            name: "GPT Image 1.5",
            upstream: None,
            aspects: &["1:1", "2:3", "3:2"],
            resolutions: &[],
            qualities: &["medium", "high"],
        },
    ),
    (
        "gpt-image-2",
        image(
            "GPT Image 2",
            None,
            &[
                "1:1", "3:2", "2:3", "3:4", "4:3", "4:5", "5:4", "9:16", "16:9", "21:9",
            ],
            &[],
        ),
    ),
    (
        "gpt-image-2.5-flare",
        image(
            "GPT Image 2.5 Flare",
            None,
            &[
                "1:1", "3:2", "2:3", "3:4", "4:3", "4:5", "5:4", "9:16", "16:9", "21:9", "2:1",
                "1:2", "3:1", "1:3", "9:21",
            ],
            &[],
        ),
    ),
    (
        "gpt-image-2.5-sunburst",
        image(
            "GPT Image 2.5 Sunburst",
            None,
            &[
                "1:1", "3:2", "2:3", "3:4", "4:3", "4:5", "5:4", "9:16", "16:9", "21:9", "2:1",
                "1:2", "3:1", "1:3", "9:21",
            ],
            &[],
        ),
    ),
    (
        "wan-2.6",
        image("Wan 2.6", None, &["1:1", "4:3", "3:4", "3:2", "2:3"], &[]),
    ),
    (
        "wan-2.6-image",
        image(
            "Wan 2.6",
            Some("wan-2.6"),
            &["1:1", "4:3", "3:4", "3:2", "2:3"],
            &[],
        ),
    ),
    (
        "wan-2.7-text-to-image",
        image(
            "Wan 2.7",
            None,
            &["1:1", "16:9", "9:16", "4:3", "3:4", "3:2", "2:3"],
            &[],
        ),
    ),
    (
        "wan-2.7-text-to-image-pro",
        image(
            "Wan 2.7 Pro",
            None,
            &["1:1", "16:9", "9:16", "4:3", "3:4", "3:2", "2:3"],
            &[],
        ),
    ),
    (
        "prefect-pony-xl",
        image(
            "Prefect Pony XL",
            None,
            &["1:1", "16:9", "9:16", "4:3", "3:4", "3:2", "2:3"],
            &[],
        ),
    ),
    ("1.0", image("Flux.1", None, &[], &[])),
    ("1.1", image("Flux.1.1", None, &[], &[])),
    ("1.2", image("Wan 2.6 (Flux tier)", None, &[], &[])),
    ("2.0", image("Flux.2", None, &[], &[])),
    ("flux-2-max", image("Flux 2 Max", None, &[], &[])),
    ("SDXL", image("SDXL uncensored", None, &[], &[])),
    ("realism", image("Realism", None, &[], &[])),
    ("realism-2", image("Realism 2", None, &[], &[])),
    ("z-image-turbo", image("Z Image Turbo", None, &[], &[])),
];

/// One video model's accepted controls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoModelSpec {
    pub name: &'static str,
    pub text_to_video: bool,
    pub image_to_video: bool,
    pub audio: bool,
    pub aspects: &'static [&'static str],
    pub resolutions: &'static [&'static str],
    pub seconds: &'static [u32],
}

const fn video(
    name: &'static str,
    text_to_video: bool,
    image_to_video: bool,
    audio: bool,
    aspects: &'static [&'static str],
    resolutions: &'static [&'static str],
    seconds: &'static [u32],
) -> VideoModelSpec {
    VideoModelSpec {
        name,
        text_to_video,
        image_to_video,
        audio,
        aspects,
        resolutions,
        seconds,
    }
}

const BASIC_ASPECTS: &[&str] = &["auto", "16:9", "9:16", "1:1"];
const BASIC_RESOLUTIONS: &[&str] = &["480p", "720p"];
const BASIC_SECONDS: &[u32] = &[5, 8];

/// `UC_VIDEO_MODELS`.
const VIDEO_MODELS: [(&str, VideoModelSpec); 31] = [
    (
        "default",
        video(
            "Standard",
            true,
            true,
            false,
            BASIC_ASPECTS,
            BASIC_RESOLUTIONS,
            BASIC_SECONDS,
        ),
    ),
    (
        "turbo",
        video(
            "Turbo",
            true,
            true,
            false,
            BASIC_ASPECTS,
            BASIC_RESOLUTIONS,
            BASIC_SECONDS,
        ),
    ),
    (
        "wan-2.2-uncensored-v2",
        video(
            "Wan Ultra Uncensored v2",
            true,
            true,
            false,
            BASIC_ASPECTS,
            BASIC_RESOLUTIONS,
            BASIC_SECONDS,
        ),
    ),
    (
        "wan-2.2-uncensored",
        video(
            "Wan Ultra Uncensored",
            true,
            true,
            false,
            BASIC_ASPECTS,
            BASIC_RESOLUTIONS,
            BASIC_SECONDS,
        ),
    ),
    (
        "wan-2.6",
        video(
            "Wan v2.6",
            true,
            true,
            false,
            BASIC_ASPECTS,
            &[],
            BASIC_SECONDS,
        ),
    ),
    (
        "wan-2.6-ultra",
        video("Wan 2.6 Ultra Uncensored", true, true, false, &[], &[], &[]),
    ),
    (
        "wan-2.7",
        video("Wan 2.7", true, true, false, &[], &[], &[]),
    ),
    (
        "wan-2.7-pro",
        video("Wan 2.7 Pro", true, true, false, &[], &[], &[]),
    ),
    (
        "wan-2.7-uncensored",
        video("Wan 2.7 Uncensored", true, true, false, &[], &[], &[]),
    ),
    (
        "wan-2.7-uncensored-v2",
        video("Wan 2.7 Uncensored v2", true, true, false, &[], &[], &[]),
    ),
    ("wan-3.0", video("Wan 3.0", true, true, true, &[], &[], &[])),
    (
        "wan-3.0-uncensored",
        video("Wan 3.0 Uncensored", true, true, true, &[], &[], &[]),
    ),
    (
        "wan-3.0-uncensored-pro",
        video("Wan 3.0 Uncensored Pro", true, true, true, &[], &[], &[]),
    ),
    (
        "sora-2",
        video("Sora 2", true, true, false, &[], &[], &[4, 8, 12]),
    ),
    (
        "sora-2-pro",
        video("Sora 2 Pro", true, true, false, &[], &[], &[4, 8, 12]),
    ),
    (
        "grok-imagine-video",
        video("Grok Imagine Video", true, true, false, &[], &[], &[]),
    ),
    (
        "bytedance-seedance-2.0",
        video("Seedance 2.0", true, true, false, &[], &[], &[]),
    ),
    (
        "seedance-2.0-fast",
        video("Seedance 2.0 Fast", true, true, false, &[], &[], &[]),
    ),
    (
        "seedance-2.0-uncensored",
        video("Seedance 2.0 Uncensored", true, true, true, &[], &[], &[]),
    ),
    (
        "seedance-2.0-fast-uncensored",
        video(
            "Seedance 2.0 Fast Uncensored",
            true,
            true,
            true,
            &[],
            &[],
            &[],
        ),
    ),
    (
        "seedance-2.0-mini-uncensored",
        video(
            "Seedance 2.0 Mini Uncensored",
            true,
            true,
            true,
            &[],
            &[],
            &[],
        ),
    ),
    (
        "seedance-2.0-mini-turbo",
        video(
            "Seedance 2.0 Mini Turbo Uncensored",
            true,
            true,
            true,
            &[],
            &[],
            &[],
        ),
    ),
    (
        "seedance-v1.5-pro-uncensored",
        video(
            "Seedance v1.5 Pro Uncensored",
            true,
            true,
            true,
            &[],
            &[],
            &[],
        ),
    ),
    (
        "seedance-2.5-uncensored",
        video("Seedance 2.5 Uncensored", true, true, true, &[], &[], &[]),
    ),
    (
        "seedance-2.5",
        video("Seedance 2.5", true, true, true, &[], &[], &[]),
    ),
    (
        "vidu-q3-uncensored",
        video("Vidu Q3 Uncensored", true, true, false, &[], &[], &[]),
    ),
    (
        "av-gen-v2",
        video("AV-Gen v2 with audio", true, true, true, &[], &[], &[]),
    ),
    (
        "cosmos-predict",
        video("Cosmos Predict 2.5", true, true, false, &[], &[], &[]),
    ),
    (
        "minimax-h3",
        video("MiniMax H3", true, true, false, &[], &[], &[]),
    ),
    (
        "happyhorse-1.0",
        video("Happy Horse 1.0", true, true, false, &[], &[], &[]),
    ),
    (
        "wan/v2.2-a14b",
        video("Wan v2.2-a14b", true, true, false, &[], &[], &[]),
    ),
];

/// `UC_IMAGE_MODELS[id]`.
pub fn image_model(id: &str) -> Option<&'static ImageModelSpec> {
    IMAGE_MODELS
        .iter()
        .find(|(key, _)| *key == id)
        .map(|(_, spec)| spec)
}

/// `UC_VIDEO_MODELS[id]`.
pub fn video_model(id: &str) -> Option<&'static VideoModelSpec> {
    VIDEO_MODELS
        .iter()
        .find(|(key, _)| *key == id)
        .map(|(_, spec)| spec)
}

/// `listUcImageModels()` — `{id, name, aspects, …}` per model, in table order.
pub fn image_models() -> Vec<Value> {
    IMAGE_MODELS
        .iter()
        .map(|(id, spec)| {
            let mut entry = json!({"id": id, "name": spec.name, "aspects": spec.aspects});
            if let Some(upstream) = spec.upstream {
                entry["upstream"] = json!(upstream);
            }
            if !spec.resolutions.is_empty() {
                entry["resolutions"] = json!(spec.resolutions);
            }
            if !spec.qualities.is_empty() {
                entry["qualities"] = json!(spec.qualities);
            }
            entry
        })
        .collect()
}

/// `listUcVideoModels()`.
pub fn video_models() -> Vec<Value> {
    VIDEO_MODELS
        .iter()
        .map(|(id, spec)| {
            // The source object literal only carries the keys its spec
            // declares; `{ id, ...spec }` therefore omits an unset field
            // rather than emitting an empty array.
            let mut entry = json!({
                "id": id,
                "name": spec.name,
                "t2v": spec.text_to_video,
                "i2v": spec.image_to_video,
            });
            if spec.audio {
                entry["audio"] = json!(true);
            }
            if !spec.aspects.is_empty() {
                entry["aspects"] = json!(spec.aspects);
            }
            if !spec.resolutions.is_empty() {
                entry["resolutions"] = json!(spec.resolutions);
            }
            if !spec.seconds.is_empty() {
                entry["seconds"] = json!(spec.seconds);
            }
            entry
        })
        .collect()
}

/// `buildCookieHeader(jar)` — pairs back into a header.
pub fn build_cookie_header(jar: &[(String, String)]) -> String {
    jar.iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect::<Vec<_>>()
        .join("; ")
}

/// `withRotatedClient(cookieHeader, rotatedClient)` — the new header, or an
/// empty string when nothing changed.
///
/// Clerk rotates `__client` on every call; carrying the new value forward keeps
/// the rotation chain aligned with the stored cookie.
pub fn with_rotated_client(cookie_header: &str, rotated_client: &str) -> String {
    if rotated_client.is_empty() {
        return String::new();
    }
    let mut jar = cookie_jar(Some(cookie_header));
    if jar
        .iter()
        .any(|(name, value)| name == "__client" && value == rotated_client)
    {
        return String::new();
    }
    match jar.iter_mut().find(|(name, _)| name == "__client") {
        Some((_, slot)) => *slot = rotated_client.to_string(),
        None => jar.push(("__client".into(), rotated_client.to_string())),
    }
    build_cookie_header(&jar)
}

/// The ratio and pixel size `aspectFor` settles on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Aspect {
    pub ratio: String,
    pub width: String,
    pub height: String,
}

fn sizes_for(ratio: &str) -> Option<(&'static str, &'static str)> {
    ASPECT_SIZES
        .iter()
        .find(|(key, _)| *key == ratio)
        .map(|(_, sizes)| *sizes)
}

fn aspect_of(ratio: &str) -> Aspect {
    let (width, height) = sizes_for(ratio).unwrap_or(("1024", "1024"));
    Aspect {
        ratio: ratio.to_string(),
        width: width.to_string(),
        height: height.to_string(),
    }
}

/// `aspectFor(size, allowedAspects)`.
///
/// Order: an exact ratio, then a `WxH` size matched to the closest allowed
/// ratio, then the model's first allowed ratio (or `1:1`).
pub fn aspect_for(size: Option<&str>, allowed: &[&str]) -> Aspect {
    let raw = size.unwrap_or("").trim();
    let allowed: Option<&[&str]> = if allowed.is_empty() {
        None
    } else {
        Some(allowed)
    };
    let pick = |candidate: &str| -> Option<Aspect> {
        sizes_for(candidate)?;
        if allowed.is_some_and(|list| !list.contains(&candidate)) {
            return None;
        }
        Some(aspect_of(candidate))
    };

    if let Some(direct) = pick(raw) {
        return direct;
    }
    if raw.contains('x') {
        let mut parts = raw.split('x');
        let width = parts.next().and_then(|w| w.parse::<f64>().ok());
        let height = parts.next().and_then(|h| h.parse::<f64>().ok());
        if let (Some(width), Some(height)) = (width, height) {
            if width > 0.0 && height > 0.0 {
                let mut best: Option<&str> = None;
                let mut best_delta = f64::INFINITY;
                for (ratio, (w, h)) in ASPECT_SIZES {
                    if allowed.is_some_and(|list| !list.contains(&ratio)) {
                        continue;
                    }
                    let delta = (w.parse::<f64>().unwrap_or(1.0) / h.parse::<f64>().unwrap_or(1.0)
                        - width / height)
                        .abs();
                    if delta < best_delta {
                        best_delta = delta;
                        best = Some(ratio);
                    }
                }
                if let Some(best) = best {
                    return aspect_of(best);
                }
            }
        }
    }
    let fallback = allowed
        .and_then(|list| list.first().copied())
        .unwrap_or("1:1");
    aspect_of(fallback)
}

/// The `/v2/image-gen` body.
///
/// `model` is the registry id; the upstream `model_version` is used when the
/// catalog names one. `resolution` is only sent when the model takes one, and an
/// unrecognized value falls back to the model's first.
pub fn image_body(
    prompt: &str,
    model: &str,
    size: Option<&str>,
    resolution: Option<&str>,
) -> Value {
    let spec = image_model(model).unwrap_or(&IMAGE_MODELS[0].1);
    let aspect = aspect_for(size, spec.aspects);
    let mut body = json!({
        "prompt": prompt,
        "mode": UC_IMAGE_MODE,
        "model_version": spec.upstream.unwrap_or(model_for_body(model)),
        "m_n_user": true,
        "moderationMode": UC_MODERATION_MODE,
        "country": UC_COUNTRY,
        "vdiscount": false,
        "aspect_ratio": aspect.ratio,
        "imageWidth": aspect.width,
        "imageHeight": aspect.height,
    });
    if let Some(resolutions) = Some(spec.resolutions).filter(|list| !list.is_empty()) {
        let wanted = resolution.unwrap_or("").to_lowercase();
        let chosen = if resolutions.contains(&wanted.as_str()) {
            wanted
        } else {
            resolutions[0].to_string()
        };
        body["resolution"] = json!(chosen);
    }
    body
}

/// The model id the body must carry when no `upstream` alias is declared.
fn model_for_body(model: &str) -> &str {
    model
}

/// The `/image_to_video` body.
///
/// `seconds` defaults to the model's first accepted value (or 5); the frame
/// counts derive from it at 16 fps. `pro_mode` and `turbo` are the two switches
/// the catalog drives by name.
pub fn video_body(
    prompt: &str,
    model: &str,
    duration: Option<f64>,
    resolution: Option<&str>,
    blob_name: Option<&str>,
) -> Value {
    let spec = video_model(model);
    let seconds = duration.filter(|value| *value > 0.0).unwrap_or_else(|| {
        spec.and_then(|spec| spec.seconds.first().copied())
            .map(f64::from)
            .unwrap_or(5.0)
    });
    let video_resolution = match spec.filter(|spec| !spec.resolutions.is_empty()) {
        Some(spec) => {
            let wanted = resolution.unwrap_or("");
            if spec.resolutions.contains(&wanted) {
                wanted.to_string()
            } else {
                spec.resolutions[0].to_string()
            }
        }
        None => "480p".to_string(),
    };
    let aspect = spec
        .filter(|spec| spec.aspects.contains(&"auto"))
        .map(|_| "auto")
        .unwrap_or("9:16");

    json!({
        "prompt": prompt,
        "media_blob_name": blob_name,
        "num_frames": (seconds * 16.0).round() as i64 + 1,
        "frames_per_second": 16,
        "num_inference_steps": 30,
        "guide_scale": 5,
        "shift": 5,
        "aspect_ratio": aspect,
        "pro_mode": model == "wan-3.0-uncensored-pro",
        "turbo": model == "turbo",
        "resolution": video_resolution,
        "sora_resolution": video_resolution,
        "end_frame_blob_name": Value::Null,
        "model": model,
        "seconds": seconds,
        "video_to_video_duration": seconds,
        "vdiscount": false,
    })
}

/// The Clerk headers the session lookup sends.
pub fn clerk_headers(jar: &[(String, String)]) -> Vec<(&'static str, String)> {
    vec![
        ("Cookie", build_cookie_header(jar)),
        ("Origin", UC_ORIGIN.to_string()),
        ("Referer", format!("{UC_ORIGIN}/")),
        ("Accept", "application/json".to_string()),
    ]
}

/// `authHeaders(jwt)`.
pub fn auth_headers(jwt: &str) -> Vec<(&'static str, String)> {
    vec![
        ("Authorization", format!("Bearer {jwt}")),
        ("Origin", UC_ORIGIN.to_string()),
        ("Referer", format!("{UC_ORIGIN}/")),
        ("Content-Type", "application/json".to_string()),
    ]
}

/// `decodeJwt(clientJwt)?.sid` — the legacy session claim.
pub fn legacy_sid(client_jwt: &str) -> Option<String> {
    decode_jwt_payload(Some(client_jwt))
        .and_then(|payload| {
            payload
                .get("sid")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .filter(|sid| !sid.is_empty())
}

/// `decodeJwt(jwt)?.uid` — the account id carried by the minted token.
pub fn uid_from_jwt(jwt: &str) -> String {
    decode_jwt_payload(Some(jwt))
        .and_then(|payload| {
            payload
                .get("uid")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_default()
}

/// `readSetCookie(res, name)` — the value of one `Set-Cookie` line.
pub fn set_cookie_value(lines: &[String], name: &str) -> String {
    for line in lines {
        let pair = line.split(';').next().unwrap_or("");
        if let Some(eq) = pair.find('=') {
            if eq > 0 && pair[..eq].trim() == name {
                return pair[eq + 1..].trim().to_string();
            }
        }
    }
    String::new()
}

/// The `sid` a `/v1/client` body declares: the active session, else the first.
pub fn active_session_id(body: &Value) -> String {
    let payload = body
        .get("response")
        .or_else(|| body.get("client"))
        .unwrap_or(body);
    let Some(sessions) = payload.get("sessions").and_then(Value::as_array) else {
        return String::new();
    };
    let active = sessions
        .iter()
        .find(|session| session.get("status").and_then(Value::as_str) == Some("active"))
        .or_else(|| sessions.first());
    active
        .and_then(|session| session.get("id").and_then(Value::as_str))
        .unwrap_or("")
        .to_string()
}

/// An input image, already decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageBytes {
    /// The decoded bytes of a `data:` URI or a bare base64 string.
    Bytes(Vec<u8>),
    /// A URL the caller fetches.
    Remote(String),
}

/// `resolveImageBytes` for the shapes that need no network.
pub fn decode_image_ref(reference: &str) -> Option<ImageBytes> {
    let trimmed = reference;
    if let Some(rest) = trimmed.strip_prefix("data:") {
        // `^data:[^;]*;base64,(.*)$`
        let (meta, payload) = rest.split_once(',')?;
        if meta.contains(";base64") {
            return Some(ImageBytes::Bytes(decode_base64(payload)?));
        }
        return None;
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        return Some(ImageBytes::Remote(trimmed.to_string()));
    }
    Some(ImageBytes::Bytes(decode_base64(trimmed)?))
}

/// Node's `Buffer.from(x, "base64")` — lenient about padding and whitespace.
fn decode_base64(value: &str) -> Option<Vec<u8>> {
    let cleaned: String = value.chars().filter(|c| !c.is_whitespace()).collect();
    let standard: String = cleaned
        .chars()
        .map(|c| match c {
            '-' => '+',
            '_' => '/',
            other => other,
        })
        .collect();
    let trimmed = standard.trim_end_matches('=');
    let padding = (4 - trimmed.len() % 4) % 4;
    let padded = format!("{trimmed}{}", "=".repeat(padding));
    Some(utils_core::base64_node::decode(&padded))
}

/// The status a thrown UC error maps to, matching the source's `error.status`.
pub fn status_for_error(message: &str) -> u16 {
    if message.contains("__client cookie") || message.contains("Clerk session not found") {
        return 401;
    }
    if message.contains("Could not derive the account uid") {
        return 401;
    }
    if message.contains("Unknown UC ") {
        return 400;
    }
    502
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_catalog_id_resolves() {
        assert!(image_model("seedream-v4.5").is_some());
        assert!(image_model("SDXL").is_some());
        assert!(image_model("nope").is_none());
        assert!(video_model("default").is_some());
        assert!(video_model("wan/v2.2-a14b").is_some());
        assert!(video_model("sora-2-pro").is_some());
    }

    #[test]
    fn the_image_catalog_lists_every_entry_in_order() {
        let models = image_models();
        assert_eq!(models.len(), IMAGE_MODELS.len());
        assert_eq!(models[0]["id"], "seedream-v4.5");
        // An alias model carries its upstream name.
        let alias = models
            .iter()
            .find(|entry| entry["id"] == "wan-2.6-image")
            .expect("alias");
        assert_eq!(alias["upstream"], "wan-2.6");
    }

    #[test]
    fn the_video_catalog_reports_its_switches() {
        let models = video_models();
        assert_eq!(models.len(), VIDEO_MODELS.len());
        let sora = models
            .iter()
            .find(|entry| entry["id"] == "sora-2")
            .expect("sora");
        assert_eq!(sora["seconds"], json!([4, 8, 12]));
        let audio = models
            .iter()
            .find(|entry| entry["id"] == "seedance-2.5")
            .expect("seedance");
        assert_eq!(audio["t2v"], true);
        assert_eq!(audio["i2v"], true);
    }

    #[test]
    fn an_exact_ratio_is_taken_as_given() {
        let aspect = aspect_for(Some("16:9"), &["1:1", "16:9"]);
        assert_eq!(aspect.ratio, "16:9");
        assert_eq!(aspect.width, "1024");
        assert_eq!(aspect.height, "576");
    }

    #[test]
    fn an_ratio_the_model_rejects_falls_back_to_its_first() {
        let aspect = aspect_for(Some("21:9"), &["1:1", "16:9"]);
        assert_eq!(aspect.ratio, "1:1");
    }

    #[test]
    fn a_pixel_size_maps_to_the_closest_ratio() {
        // 1000x1000 is square-ish and only 1:1 is allowed.
        assert_eq!(aspect_for(Some("1000x1000"), &["1:1", "16:9"]).ratio, "1:1");
        // 1900x1000 is near 16:9.
        assert_eq!(
            aspect_for(Some("1900x1000"), &["1:1", "16:9"]).ratio,
            "16:9"
        );
    }

    #[test]
    fn a_model_with_no_ratio_list_accepts_any_known_ratio() {
        assert_eq!(aspect_for(Some("21:9"), &[]).ratio, "21:9");
        // An unknown ratio still lands on 1:1.
        assert_eq!(aspect_for(Some("7:5"), &[]).ratio, "1:1");
        assert_eq!(aspect_for(None, &[]).ratio, "1:1");
    }

    #[test]
    fn the_image_body_carries_the_source_fields() {
        let body = image_body("a cat", "seedream-v4.5", Some("16:9"), None);
        assert_eq!(body["prompt"], "a cat");
        assert_eq!(body["mode"], "dev");
        assert_eq!(body["model_version"], "seedream-v4.5");
        assert_eq!(body["m_n_user"], true);
        assert_eq!(body["moderationMode"], "SUPER_LIGHT");
        assert_eq!(body["country"], "US");
        assert_eq!(body["aspect_ratio"], "16:9");
        assert_eq!(body["imageWidth"], "1024");
        // No resolution field on a model that takes none.
        assert!(body.get("resolution").is_none());
    }

    #[test]
    fn an_alias_model_sends_its_upstream_name() {
        let body = image_body("x", "wan-2.6-image", None, None);
        assert_eq!(body["model_version"], "wan-2.6");
    }

    #[test]
    fn a_resolution_is_only_sent_when_the_model_takes_one() {
        let body = image_body("x", "seedream-v5-flash", None, Some("2K"));
        assert_eq!(body["resolution"], "2k");
        let unknown = image_body("x", "seedream-v5-flash", None, Some("9k"));
        assert_eq!(unknown["resolution"], "1k");
    }

    #[test]
    fn the_video_body_derives_frames_from_the_seconds() {
        let body = video_body("a dog", "default", Some(8.0), None, None);
        assert_eq!(body["seconds"], 8.0);
        assert_eq!(body["num_frames"], 129);
        assert_eq!(body["frames_per_second"], 16);
        assert_eq!(body["aspect_ratio"], "auto");
        assert_eq!(body["resolution"], "480p");
        assert_eq!(body["media_blob_name"], Value::Null);
    }

    #[test]
    fn a_video_model_without_an_aspect_list_forces_9_16() {
        let body = video_body("x", "sora-2", Some(4.0), None, None);
        assert_eq!(body["aspect_ratio"], "9:16");
        assert_eq!(body["seconds"], 4.0);
        assert_eq!(body["num_frames"], 65);
    }

    #[test]
    fn the_two_name_switches_are_set_by_model_id() {
        assert_eq!(video_body("x", "turbo", None, None, None)["turbo"], true);
        assert_eq!(video_body("x", "default", None, None, None)["turbo"], false);
        assert_eq!(
            video_body("x", "wan-3.0-uncensored-pro", None, None, None)["pro_mode"],
            true
        );
    }

    #[test]
    fn an_image_to_video_call_carries_the_blob_name() {
        let body = video_body("x", "default", None, None, Some("blob-1"));
        assert_eq!(body["media_blob_name"], "blob-1");
    }

    #[test]
    fn the_rotated_client_replaces_the_stored_value_once() {
        let header = "__client=old; other=1";
        let next = with_rotated_client(header, "new");
        assert_eq!(next, "__client=new; other=1");
        // Already current: nothing to persist.
        assert_eq!(with_rotated_client(next.as_str(), "new"), "");
        assert_eq!(with_rotated_client(header, ""), "");
    }

    #[test]
    fn a_missing_client_cookie_is_appended_by_rotation() {
        let next = with_rotated_client("other=1", "new");
        assert_eq!(next, "other=1; __client=new");
    }

    #[test]
    fn set_cookie_lines_are_scanned_for_one_name() {
        let lines = vec![
            "a=1; Path=/".to_string(),
            "__client=rotated-value; HttpOnly; Path=/".to_string(),
        ];
        assert_eq!(set_cookie_value(&lines, "__client"), "rotated-value");
        assert_eq!(set_cookie_value(&lines, "missing"), "");
        assert_eq!(set_cookie_value(&[], "__client"), "");
    }

    #[test]
    fn the_active_session_wins_over_the_first() {
        let body = json!({
            "response": {"sessions": [
                {"id": "first", "status": "ended"},
                {"id": "second", "status": "active"},
            ]},
        });
        assert_eq!(active_session_id(&body), "second");
        let no_active = json!({"client": {"sessions": [{"id": "only"}]}});
        assert_eq!(active_session_id(&no_active), "only");
        assert_eq!(active_session_id(&json!({})), "");
    }

    #[test]
    fn a_legacy_client_jwt_exposes_its_sid() {
        // {"sid":"sess_1"} in base64url.
        let token = "x.eyJzaWQiOiJzZXNzXzEifQ.sig";
        assert_eq!(legacy_sid(token).as_deref(), Some("sess_1"));
        assert_eq!(legacy_sid("x.eyJpZCI6MX0.sig"), None);
        assert_eq!(legacy_sid("not a jwt"), None);
    }

    #[test]
    fn the_minted_jwt_exposes_its_uid() {
        let token = "x.eyJ1aWQiOiJ1c2VyXzEifQ.sig";
        assert_eq!(uid_from_jwt(token), "user_1");
        assert_eq!(uid_from_jwt("nope"), "");
    }

    #[test]
    fn image_references_decode_for_all_three_shapes() {
        match decode_image_ref("data:image/png;base64,aGk=").expect("data uri") {
            ImageBytes::Bytes(bytes) => assert_eq!(bytes, b"hi"),
            other => panic!("unexpected: {other:?}"),
        }
        match decode_image_ref("https://example.com/a.png").expect("remote") {
            ImageBytes::Remote(url) => assert_eq!(url, "https://example.com/a.png"),
            other => panic!("unexpected: {other:?}"),
        }
        match decode_image_ref("aGk=").expect("bare") {
            ImageBytes::Bytes(bytes) => assert_eq!(bytes, b"hi"),
            other => panic!("unexpected: {other:?}"),
        }
        // A non-base64 data URI is not decodable.
        assert!(decode_image_ref("data:image/png,raw").is_none());
    }

    #[test]
    fn errors_map_to_the_source_statuses() {
        assert_eq!(
            status_for_error("UC credential missing the __client cookie"),
            401
        );
        assert_eq!(status_for_error("UC Clerk session not found"), 401);
        assert_eq!(status_for_error("Could not derive the account uid"), 401);
        assert_eq!(status_for_error("Unknown UC image model \"x\""), 400);
        assert_eq!(status_for_error("UC image request failed (HTTP 500)"), 502);
    }

    #[test]
    fn the_header_builders_carry_the_origin() {
        let jar = vec![("__client".to_string(), "v".to_string())];
        let headers = clerk_headers(&jar);
        assert!(headers.iter().any(|(name, _)| *name == "Cookie"));
        assert!(headers
            .iter()
            .any(|(_, value)| value == "https://uncensored.com/"));
        let auth = auth_headers("jwt");
        assert_eq!(auth[0].1, "Bearer jwt");
    }
}
