//! `open-sse/handlers/videoProviders/{index,openrouter,vertex}.js`.
//!
//! Default (no adapter) = xAI shape: raw body forwarded to `{baseUrl}/{action}`,
//! polled at `{baseUrl}/{id}`, upstream JSON passed through verbatim. A provider
//! only needs an adapter when its wire format differs, which today is
//! `openrouter` (collection root, no `/generations`) and `vertex` (Veo
//! `predictLongRunning` / `fetchPredictOperation`, both directions translated).
//!
//! # Security notes
//!
//! * Vertex mints its own bearer from the service-account key; a raw API key is
//!   refused rather than sent upstream.
//! * The job id carries the Vertex operation name, so it is decoded only when it
//!   re-encodes byte-for-byte AND matches an anchored, single-segment-per-field
//!   resource path. That stops a crafted id from rewriting the request URL.
//! * A model id is accepted only as a plain path segment (`[A-Za-z0-9._-]+`).

use axum::http::{header, HeaderValue};
use serde_json::{json, Map, Value};

/// One upstream request, as `adapter.buildRequest(...)` returns it.
pub struct Plan {
    pub method: &'static str,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
}

/// `open-sse/handlers/videoProviders/vertex.js` DEFAULT_LOCATION.
const VERTEX_DEFAULT_LOCATION: &str = "us-central1";

pub fn is_adapter(provider: &str) -> bool {
    matches!(provider, "openrouter" | "vertex")
}

/// `getVideoAdapter(provider)?.buildRequest(...)`.
///
/// `Err` is the source's `{ error }` plan error, which the caller wraps as
/// `[{provider}] {error}` with a 400.
#[allow(clippy::too_many_arguments)]
pub async fn build(
    state: &std::sync::Arc<crate::state::AppState>,
    provider: &str,
    config: &Value,
    action: Option<&str>,
    request_id: Option<&str>,
    raw_body: &[u8],
    content_type: Option<&str>,
    creds: Option<&Value>,
) -> Result<Plan, String> {
    match provider {
        "openrouter" => openrouter(config, action, request_id, raw_body, content_type, creds),
        "vertex" => {
            vertex(
                state,
                config,
                action,
                request_id,
                raw_body,
                content_type,
                creds,
            )
            .await
        }
        other => Err(format!("no video adapter for '{other}'")),
    }
}

fn base_of(config: &Value) -> String {
    config
        .get("baseUrl")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim_end_matches('/')
        .to_string()
}

fn token_of(creds: Option<&Value>) -> Option<String> {
    let c = creds?;
    ["accessToken", "apiKey"]
        .iter()
        .find_map(|key| c.get(*key).and_then(Value::as_str))
        .filter(|t| !t.is_empty())
        .map(str::to_string)
}

/// `openrouter.js` — same async shape as xAI, creation POSTs to the collection
/// root and the registry headers ride along.
///
/// ponytail: generations only — OpenRouter has no edits/extensions endpoint.
fn openrouter(
    config: &Value,
    action: Option<&str>,
    request_id: Option<&str>,
    raw_body: &[u8],
    content_type: Option<&str>,
    creds: Option<&Value>,
) -> Result<Plan, String> {
    let base = base_of(config);
    let mut headers = vec![("Accept".into(), "application/json".into())];
    if let Some(extra) = config.get("headers").and_then(Value::as_object) {
        for (name, value) in extra {
            if let Some(value) = value.as_str() {
                headers.push((name.clone(), value.to_string()));
            }
        }
    }
    if let Some(token) = token_of(creds) {
        headers.push(("Authorization".into(), format!("Bearer {token}")));
    }

    if let Some(id) = request_id {
        return Ok(Plan {
            method: "GET",
            url: format!("{base}/{}", encode_uri_component(id)),
            headers,
            body: None,
        });
    }
    if action != Some("generations") {
        return Err(format!(
            "OpenRouter video supports 'generations' only (got '{}')",
            action.unwrap_or("null")
        ));
    }
    if content_type.is_some_and(|ct| !ct.contains("application/json")) {
        return Err("OpenRouter video requires an application/json body".into());
    }
    headers.push(("Content-Type".into(), "application/json".into()));
    Ok(Plan {
        method: "POST",
        url: base,
        headers,
        body: Some(raw_body.to_vec()),
    })
}

/// `Buffer.from(name, "utf8").toString("base64url")`.
fn encode_job_id(name: &str) -> String {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(name.as_bytes())
}

/// `decodeJobId(id)` — strict round-trip plus an anchored resource-path check.
fn decode_job_id(id: &str) -> Option<String> {
    if id.is_empty()
        || id.len() > 1024
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return None;
    }
    use base64::Engine;
    let decoded = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(id)
        .ok()?;
    let name = String::from_utf8(decoded).ok()?;
    // Re-encode must be byte-for-byte identical (Node's decoder silently drops
    // invalid characters, so a lossy decode must not be accepted).
    if encode_job_id(&name) != id {
        return None;
    }
    is_operation_name(&name).then_some(name)
}

/// `^projects/[^/]+/locations/[^/]+/publishers/[^/]+/models/[^/]+/operations/[^/]+$`
fn is_operation_name(name: &str) -> bool {
    let parts: Vec<&str> = name.split('/').collect();
    parts.len() == 10
        && parts[0] == "projects"
        && parts[2] == "locations"
        && parts[4] == "publishers"
        && parts[6] == "models"
        && parts[8] == "operations"
        && [1, 3, 5, 7, 9].iter().all(|i| !parts[*i].is_empty())
        && !name.contains("..")
}

fn model_path_of(operation_name: &str) -> &str {
    operation_name
        .find("/operations/")
        .map(|i| &operation_name[..i])
        .unwrap_or("")
}

/// `resolveAuth(credentials, log)`.
async fn vertex_auth(
    state: &std::sync::Arc<crate::state::AppState>,
    creds: Option<&Value>,
) -> Result<(String, String, String), String> {
    let psd = creds
        .and_then(|c| c.get("providerSpecificData"))
        .cloned()
        .unwrap_or_else(|| json!({}));
    let api_key = creds.and_then(|c| c.get("apiKey")).and_then(Value::as_str);
    let sa = vertex_executor_core::parse_service_account(api_key);
    let project_id = sa
        .as_ref()
        .and_then(|s| s.get("project_id"))
        .and_then(Value::as_str)
        .or_else(|| {
            creds
                .and_then(|c| c.get("projectId"))
                .and_then(Value::as_str)
        })
        .or_else(|| psd.get("projectId").and_then(Value::as_str))
        .filter(|p| !p.is_empty())
        .map(str::to_string);
    let location = psd
        .get("location")
        .and_then(Value::as_str)
        .filter(|l| !l.is_empty())
        .unwrap_or(VERTEX_DEFAULT_LOCATION)
        .to_string();

    let Some(project_id) = project_id else {
        return Err(
            "Vertex video requires a project_id — use Service Account JSON or set providerSpecificData.projectId"
                .into(),
        );
    };

    let mut token = creds
        .and_then(|c| c.get("accessToken"))
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
        .map(str::to_string);
    if let Some(sa) = sa {
        let minted = crate::services::token_refresh::refresh_token_by_provider(
            state,
            "vertex",
            &json!({ "apiKey": sa.to_string() }),
        )
        .await
        .map_err(|_| {
            "Vertex video: failed to mint access token from service account JSON".to_string()
        })?;
        match minted.get("accessToken").and_then(Value::as_str) {
            Some(t) if !t.is_empty() => token = Some(t.to_string()),
            _ => {
                return Err(
                    "Vertex video: failed to mint access token from service account JSON".into(),
                )
            }
        }
    }
    let Some(token) = token else {
        return Err(
            "Vertex video requires Service Account JSON or an OAuth access token (raw API keys are not supported)"
                .into(),
        );
    };
    Ok((token, project_id, location))
}

/// `toVertexBody(body)` — OpenAI-ish body → `predictLongRunning`.
fn to_vertex_body(body: &Value) -> Value {
    let mut instance = Map::new();
    if let Some(prompt) = body.get("prompt") {
        instance.insert("prompt".into(), prompt.clone());
    }
    let image = body.get("image").or_else(|| body.get("image_url"));
    match image {
        Some(Value::Object(_)) => {
            instance.insert("image".into(), image.cloned().unwrap());
        }
        Some(Value::String(text)) if !text.is_empty() => {
            let parsed = text
                .strip_prefix("data:")
                .and_then(|rest| rest.split_once(";base64,"))
                .map(|(mime, data)| json!({ "bytesBase64Encoded": data, "mimeType": mime }))
                .unwrap_or_else(|| json!({ "gcsUri": text }));
            instance.insert("image".into(), parsed);
        }
        _ => {}
    }
    if body.get("video").is_some_and(Value::is_object) {
        instance.insert("video".into(), body["video"].clone());
    }

    let mut parameters = Map::new();
    let put = |params: &mut Map<String, Value>, key: &str, value: Value| {
        params.insert(key.to_string(), value);
    };
    if body.get("n").is_some_and(|v| !v.is_null()) {
        put(&mut parameters, "sampleCount", number_of(&body["n"]));
    }
    if body.get("duration").is_some_and(|v| !v.is_null()) {
        put(
            &mut parameters,
            "durationSeconds",
            number_of(&body["duration"]),
        );
    }
    for (from, to) in [
        ("aspect_ratio", "aspectRatio"),
        ("resolution", "resolution"),
        ("seed", "seed"),
        ("negative_prompt", "negativePrompt"),
        ("storage_uri", "storageUri"),
    ] {
        if let Some(value) = body.get(from) {
            put(&mut parameters, to, value.clone());
        }
    }
    if body.get("generate_audio").is_some_and(|v| !v.is_null()) {
        put(
            &mut parameters,
            "generateAudio",
            json!(db_repos::js_truthy(&body["generate_audio"])),
        );
    }

    let mut out = Map::new();
    out.insert("instances".into(), json!([Value::Object(instance)]));
    if !parameters.is_empty() {
        out.insert("parameters".into(), Value::Object(parameters));
    }
    Value::Object(out)
}

/// `Number(v)` for the two fields the source coerces; `NaN` is not reachable
/// through `serde_json`, so a non-number simply passes through.
fn number_of(value: &Value) -> Value {
    match value {
        Value::String(s) => s
            .trim()
            .parse::<f64>()
            .ok()
            .and_then(serde_json::Number::from_f64)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        other => other.clone(),
    }
}

/// `fromVertexOperation(json)` — Vertex operation → the async-job shape clients
/// already poll for.
pub fn from_vertex_operation(json: &Value) -> Value {
    let Some(name) = json
        .get("name")
        .and_then(Value::as_str)
        .filter(|n| !n.is_empty())
    else {
        return json.clone();
    };
    let id = encode_job_id(name);
    if let Some(error) = json.get("error").filter(|e| !e.is_null()) {
        return json!({"id": id, "request_id": id, "status": "failed", "error": error});
    }
    if !db_repos::js_truthy(json.get("done").unwrap_or(&Value::Null)) {
        return json!({"id": id, "request_id": id, "status": "pending"});
    }
    let samples = json
        .pointer("/response/videos")
        .or_else(|| json.pointer("/response/generateVideoResponse/generatedSamples"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let videos: Vec<Value> = samples
        .iter()
        .map(|s| {
            let at = |path: &str| s.pointer(path).cloned().unwrap_or(Value::Null);
            json!({
                "url": if !at("/gcsUri").is_null() { at("/gcsUri") } else if !at("/video/uri").is_null() { at("/video/uri") } else { at("/uri") },
                "b64_json": if !at("/bytesBase64Encoded").is_null() { at("/bytesBase64Encoded") } else { at("/video/bytesBase64Encoded") },
                "mime_type": if !at("/mimeType").is_null() { at("/mimeType") } else if !at("/video/mimeType").is_null() { at("/video/mimeType") } else { json!("video/mp4") },
            })
        })
        .collect();
    json!({
        "id": id,
        "request_id": id,
        "status": "completed",
        "video": videos.first().cloned().unwrap_or(Value::Null),
        "videos": videos,
    })
}

async fn vertex(
    state: &std::sync::Arc<crate::state::AppState>,
    config: &Value,
    action: Option<&str>,
    request_id: Option<&str>,
    raw_body: &[u8],
    content_type: Option<&str>,
    creds: Option<&Value>,
) -> Result<Plan, String> {
    if content_type.is_some_and(|ct| !ct.contains("application/json")) {
        return Err("Vertex video requires an application/json body".into());
    }
    let (token, project_id, location) = vertex_auth(state, creds).await?;
    let base = config
        .get("baseUrl")
        .and_then(Value::as_str)
        .filter(|b| !b.is_empty())
        .unwrap_or("https://aiplatform.googleapis.com")
        .trim_end_matches('/')
        .to_string();
    let headers = vec![
        ("Accept".into(), "application/json".into()),
        ("Content-Type".into(), "application/json".into()),
        ("Authorization".into(), format!("Bearer {token}")),
    ];

    if let Some(id) = request_id {
        let Some(operation_name) = decode_job_id(id) else {
            return Err("Invalid Vertex video job id".into());
        };
        let body = json!({ "operationName": operation_name });
        return Ok(Plan {
            method: "POST",
            url: format!(
                "{base}/v1/{}:fetchPredictOperation",
                model_path_of(&operation_name)
            ),
            headers,
            body: Some(body.to_string().into_bytes()),
        });
    }

    if action != Some("generations") {
        return Err(format!(
            "Vertex video supports 'generations' only (got '{}')",
            action.unwrap_or("null")
        ));
    }

    let Ok(body) = serde_json::from_slice::<Value>(raw_body) else {
        return Err("Invalid JSON body".into());
    };
    let Some(model) = body.get("model").and_then(Value::as_str) else {
        return Err("Vertex video requires a model (e.g. vertex/veo-3.1-generate-preview)".into());
    };
    if !is_plain_segment(model) {
        return Err("Invalid Vertex video model id".into());
    }
    let has_image = body.get("image").is_some() || body.get("image_url").is_some();
    if !body.get("prompt").is_some_and(db_repos::js_truthy) && !has_image {
        return Err("Vertex video requires a prompt or an image".into());
    }
    Ok(Plan {
        method: "POST",
        url: format!(
            "{base}/v1/projects/{project_id}/locations/{location}/publishers/google/models/{model}:predictLongRunning"
        ),
        headers,
        body: Some(to_vertex_body(&body).to_string().into_bytes()),
    })
}

/// `^[A-Za-z0-9._-]+$`
fn is_plain_segment(model: &str) -> bool {
    !model.is_empty()
        && model
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-')
}

/// `adapter.transformResponse(json)` — only Vertex maps a native shape.
pub fn transform_response(provider: &str, body: &[u8]) -> Option<Vec<u8>> {
    if provider != "vertex" {
        return None;
    }
    // Non-JSON or unexpected shape: the caller falls back to the raw upstream body.
    let parsed: Value = serde_json::from_slice(body).ok()?;
    Some(from_vertex_operation(&parsed).to_string().into_bytes())
}

/// `encodeURIComponent` for a path segment.
pub fn encode_uri_component(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for byte in segment.as_bytes() {
        match byte {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'!'
            | b'~'
            | b'*'
            | b'\''
            | b'('
            | b')' => out.push(*byte as char),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/// Build a header map from a plan's pairs, skipping any pair the HTTP layer
/// would reject.
pub fn header_map(headers: &[(String, String)]) -> axum::http::HeaderMap {
    let mut map = axum::http::HeaderMap::new();
    for (name, value) in headers {
        if let (Ok(name), Ok(value)) = (
            name.parse::<header::HeaderName>(),
            HeaderValue::from_str(value),
        ) {
            map.insert(name, value);
        }
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn operation_names_round_trip_through_the_job_id() {
        let name =
            "projects/p/locations/us-central1/publishers/google/models/veo-3/operations/abc123";
        let id = encode_job_id(name);
        assert_eq!(decode_job_id(&id).as_deref(), Some(name));
    }

    #[test]
    fn crafted_job_ids_are_refused() {
        // Not a resource path at all.
        assert_eq!(decode_job_id(&encode_job_id("evil.example.com/x")), None);
        // Path traversal, a host-changing shape, and a trailing segment.
        for bad in [
            "projects/p/locations/l/publishers/pub/models/../operations/op",
            "projects/p/locations/l/publishers/pub/models/m/operations/op/extra",
            "https://projects/p/locations/l/publishers/pub/models/m/operations/op",
        ] {
            assert_eq!(decode_job_id(&encode_job_id(bad)), None, "{bad}");
        }
        // Invalid characters and over-long ids.
        assert_eq!(decode_job_id("not base64!"), None);
        assert_eq!(decode_job_id(&"A".repeat(1025)), None);
    }

    #[test]
    fn a_pending_operation_is_reported_as_pending() {
        let out = from_vertex_operation(&json!({
            "name": "projects/p/locations/l/publishers/google/models/m/operations/op"
        }));
        assert_eq!(out["status"], "pending");
        assert_eq!(out["id"], out["request_id"]);
        assert!(out.get("video").is_none());
    }

    #[test]
    fn a_completed_operation_becomes_the_async_job_shape() {
        let out = from_vertex_operation(&json!({
            "name": "projects/p/locations/l/publishers/google/models/m/operations/op",
            "done": true,
            "response": { "generateVideoResponse": { "generatedSamples": [
                {"video": {"uri": "gs://b/v.mp4", "mimeType": "video/webm"}}
            ]}}
        }));
        assert_eq!(out["status"], "completed");
        assert_eq!(out["video"]["url"], "gs://b/v.mp4");
        assert_eq!(out["video"]["mime_type"], "video/webm");
        assert_eq!(out["videos"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn the_vertex_body_maps_images_and_parameters() {
        let body = to_vertex_body(&json!({
            "prompt": "a cat",
            "image": "data:image/png;base64,AAA",
            "n": 2,
            "duration": 8,
            "aspect_ratio": "16:9",
            "generate_audio": true,
        }));
        assert_eq!(body["instances"][0]["prompt"], "a cat");
        assert_eq!(body["instances"][0]["image"]["bytesBase64Encoded"], "AAA");
        assert_eq!(body["instances"][0]["image"]["mimeType"], "image/png");
        assert_eq!(body["parameters"]["sampleCount"], 2);
        assert_eq!(body["parameters"]["durationSeconds"], 8);
        assert_eq!(body["parameters"]["aspectRatio"], "16:9");
        assert_eq!(body["parameters"]["generateAudio"], true);

        let gcs = to_vertex_body(&json!({"image": "gs://b/x.png"}));
        assert_eq!(gcs["instances"][0]["image"]["gcsUri"], "gs://b/x.png");
        // No parameters at all when the body had none.
        assert!(gcs.get("parameters").is_none());
    }
}
