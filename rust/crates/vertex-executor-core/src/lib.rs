//! `open-sse/executors/vertex.js` — the pure half: credential-shape parsing,
//! URL, and headers.
//!
//! | JS | Rust |
//! |---|---|
//! | `parseVertexSaJson` | [`parse_service_account`] |
//! | `parseVertexAdcJson` | [`parse_adc`] |
//! | `buildUrl` | [`build_url`] |
//! | `buildHeaders` | [`build_headers`] |
//! | `transformRequest` (inherited identity) | [`transform_request`] |
//!
//! # Four credential shapes, four URL rules
//!
//! Vertex behaves differently per credential, and getting the branch wrong is a
//! billed failure (`RESOURCE_PROJECT_INVALID` for a service account on the
//! projectless endpoint, or a partner call with no project in the path):
//!
//! | credential | path | location |
//! |---|---|---|
//! | SA JSON | `projects/{id}/locations/{loc}/publishers/google/models/{m}` | `location` or model's `defaultLocation` or `us-central1` |
//! | ADC (`authorized_user`) | same project-scoped path | same |
//! | pre-set `accessToken` | same project-scoped path | same |
//! | raw API key | `projects/{id}/…` when a project is configured, else projectless | `location` or `global` |
//!
//! `vertex-partner` always needs a project in the path and uses the global
//! OpenAI-compatible endpoint.
//!
//! # What is not here
//!
//! The transport and the I/O — token minting (`refreshVertexToken` /
//! `refreshGoogleToken`) and `resolveProjectId`. `routes/chat` owns all three:
//! `attempt_vertex` calls `services::token_refresh` for the mint/exchange and
//! `resolve_vertex_project_id` for the 404 probe.

use serde_json::Value;

/// Which Vertex entry this is; the two behave differently.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VertexProvider {
    /// Gemini models on the regional/global endpoint.
    Vertex,
    /// Partner models (Llama, Mistral, GLM, DeepSeek, Qwen) on the global
    /// OpenAI-compatible endpoint.
    Partner,
}

impl VertexProvider {
    pub fn from_id(provider: &str) -> VertexProvider {
        if provider == "vertex-partner" {
            VertexProvider::Partner
        } else {
            VertexProvider::Vertex
        }
    }
}

/// `parseVertexSaJson(apiKey)` — a service-account JSON with all four fields.
pub fn parse_service_account(api_key: Option<&str>) -> Option<Value> {
    let parsed: Value = serde_json::from_str(api_key?).ok()?;
    let object = parsed.as_object()?;
    let has = |key: &str| {
        object
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|text| !text.is_empty())
    };
    (object.get("type").and_then(Value::as_str) == Some("service_account")
        && has("client_email")
        && has("private_key")
        && has("project_id"))
    .then_some(parsed)
}

/// `parseVertexAdcJson(apiKey)` — the `gcloud auth application-default login`
/// shape.
pub fn parse_adc(api_key: Option<&str>) -> Option<Value> {
    let parsed: Value = serde_json::from_str(api_key?).ok()?;
    let object = parsed.as_object()?;
    let has = |key: &str| {
        object
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|text| !text.is_empty())
    };
    (object.get("type").and_then(Value::as_str) == Some("authorized_user")
        && has("client_id")
        && has("client_secret")
        && has("refresh_token"))
    .then_some(parsed)
}

/// The credential facts `buildUrl` branches on, resolved by the caller so this
/// crate stays free of the credentials object's full shape.
#[derive(Debug, Clone, Default)]
pub struct UrlInput<'a> {
    /// `parse_service_account`'s `project_id`.
    pub sa_project_id: Option<&'a str>,
    /// `parse_adc`'s `quota_project_id`.
    pub adc_quota_project_id: Option<&'a str>,
    /// Whether a service-account JSON parsed (its mere presence forces OAuth).
    pub has_service_account: bool,
    /// Whether an ADC JSON parsed.
    pub has_adc: bool,
    /// `credentials.accessToken` is set.
    pub has_access_token: bool,
    /// A raw key (only used when no OAuth shape matched).
    pub raw_key: Option<&'a str>,
    pub project_id: Option<&'a str>,
    pub location: Option<&'a str>,
    /// `getModelMeta(provider, model)?.defaultLocation`.
    pub model_default_location: Option<&'a str>,
}

/// `buildUrl(model, stream, 0, credentials)`.
pub fn build_url(
    provider: VertexProvider,
    model: &str,
    stream: bool,
    input: &UrlInput<'_>,
) -> Result<String, String> {
    let uses_oauth = input.has_service_account || input.has_adc || input.has_access_token;
    let raw_key = if uses_oauth { None } else { input.raw_key };
    let project_id = input
        .sa_project_id
        .or(input.adc_quota_project_id)
        .or(input.project_id);

    if provider == VertexProvider::Partner {
        // Partner models require project_id in the path regardless of auth method.
        let Some(project_id) = project_id else {
            return Err("Vertex partner models require a project_id. Add it in \
                        providerSpecificData or use Service Account JSON."
                .to_string());
        };
        let url = format!(
            "https://aiplatform.googleapis.com/v1/projects/{project_id}/locations/global/endpoints/openapi/chat/completions"
        );
        return Ok(match raw_key {
            Some(key) => format!("{url}?key={key}"),
            None => url,
        });
    }

    let action = if stream {
        "streamGenerateContent"
    } else {
        "generateContent"
    };

    if uses_oauth {
        // A project-scoped path is required, or Vertex answers
        // RESOURCE_PROJECT_INVALID.
        let Some(project_id) = project_id else {
            return Err(
                "Vertex OAuth/ADC requires a project_id. Add quota_project_id to \
                        your ADC JSON or set providerSpecificData.projectId."
                    .to_string(),
            );
        };
        // Global-only models must not fall back to a regional location.
        let location = input
            .location
            .or(input.model_default_location)
            .unwrap_or("us-central1");
        let mut url = format!(
            "https://aiplatform.googleapis.com/v1/projects/{project_id}/locations/{location}/publishers/google/models/{model}:{action}"
        );
        if stream {
            url.push_str("?alt=sse");
        }
        return Ok(url);
    }

    // Raw API keys: an explicit project honours its location (`global` by
    // default); the projectless endpoint stays for connections without one.
    let location = input.location.unwrap_or("global");
    let mut url = match project_id {
        Some(project_id) => format!(
            "https://aiplatform.googleapis.com/v1/projects/{project_id}/locations/{location}/publishers/google/models/{model}:{action}"
        ),
        None => format!(
            "https://aiplatform.googleapis.com/v1/publishers/google/models/{model}:{action}"
        ),
    };
    if stream {
        url.push_str("?alt=sse");
    }
    if let Some(key) = raw_key {
        url.push_str(if stream { "&key=" } else { "?key=" });
        url.push_str(key);
    }
    Ok(url)
}

/// `buildHeaders(credentials, stream)` — a Bearer only for the OAuth flows; a
/// raw key travels in the query string.
pub fn build_headers(stream: bool, access_token: Option<&str>) -> Vec<(String, String)> {
    let mut headers = vec![("Content-Type".to_string(), "application/json".to_string())];
    if let Some(token) = access_token {
        headers.push(("Authorization".to_string(), format!("Bearer {token}")));
    }
    if stream {
        headers.push(("Accept".to_string(), "text/event-stream".to_string()));
    }
    headers
}

/// `transformRequest` is inherited identity for Vertex: the body is already the
/// provider's wire shape.
pub fn transform_request(body: &Value) -> Value {
    body.clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sa_json() -> String {
        json!({
            "type": "service_account",
            "client_email": "a@b.iam.gserviceaccount.com",
            "private_key": "key",
            "project_id": "sa-project"
        })
        .to_string()
    }

    fn adc_json() -> String {
        json!({
            "type": "authorized_user",
            "client_id": "id",
            "client_secret": "secret",
            "refresh_token": "refresh",
            "quota_project_id": "adc-project"
        })
        .to_string()
    }

    #[test]
    fn a_service_account_needs_all_four_fields() {
        assert!(parse_service_account(Some(&sa_json())).is_some());
        let missing = json!({ "type": "service_account", "client_email": "a" }).to_string();
        assert!(parse_service_account(Some(&missing)).is_none());
        assert!(parse_service_account(Some("not json")).is_none());
        assert!(parse_service_account(None).is_none());
        // An ADC JSON is not a service account.
        assert!(parse_service_account(Some(&adc_json())).is_none());
    }

    #[test]
    fn an_adc_json_needs_the_authorized_user_shape() {
        assert!(parse_adc(Some(&adc_json())).is_some());
        let missing = json!({
            "type": "authorized_user", "client_id": "id", "client_secret": "s"
        })
        .to_string();
        assert!(parse_adc(Some(&missing)).is_none());
        assert!(parse_adc(Some(&sa_json())).is_none());
    }

    #[test]
    fn a_service_account_takes_the_project_scoped_path() {
        let input = UrlInput {
            sa_project_id: Some("sa-project"),
            has_service_account: true,
            ..Default::default()
        };
        let url = build_url(VertexProvider::Vertex, "gemini-2.5-pro", true, &input).unwrap();
        assert_eq!(
            url,
            "https://aiplatform.googleapis.com/v1/projects/sa-project/locations/us-central1/publishers/google/models/gemini-2.5-pro:streamGenerateContent?alt=sse"
        );
    }

    #[test]
    fn the_model_default_location_beats_the_regional_fallback() {
        // Global-only models (e.g. Argon) must not fall back to a region.
        let input = UrlInput {
            has_service_account: true,
            sa_project_id: Some("p"),
            model_default_location: Some("global"),
            ..Default::default()
        };
        let url = build_url(VertexProvider::Vertex, "gemini-4-argon", false, &input).unwrap();
        assert!(url.contains("/locations/global/"), "{url}");
    }

    #[test]
    fn an_explicit_location_wins_over_the_model_default() {
        let input = UrlInput {
            has_service_account: true,
            sa_project_id: Some("p"),
            location: Some("europe-west4"),
            model_default_location: Some("global"),
            ..Default::default()
        };
        let url = build_url(VertexProvider::Vertex, "m", false, &input).unwrap();
        assert!(url.contains("/locations/europe-west4/"), "{url}");
    }

    #[test]
    fn oauth_without_a_project_is_refused() {
        let input = UrlInput {
            has_access_token: true,
            ..Default::default()
        };
        let err = build_url(VertexProvider::Vertex, "m", false, &input).unwrap_err();
        assert!(err.contains("requires a project_id"), "{err}");
    }

    #[test]
    fn a_raw_key_goes_in_the_query_string() {
        let input = UrlInput {
            raw_key: Some("AIzaKEY"),
            ..Default::default()
        };
        // Projectless, as the source keeps for connections without a project.
        let url = build_url(VertexProvider::Vertex, "gemini-2.5-flash", true, &input).unwrap();
        assert_eq!(
            url,
            "https://aiplatform.googleapis.com/v1/publishers/google/models/gemini-2.5-flash:streamGenerateContent?alt=sse&key=AIzaKEY"
        );
        // Non-streaming uses `?key=` because there is no `?alt=sse` yet.
        let url = build_url(VertexProvider::Vertex, "m", false, &input).unwrap();
        assert!(url.ends_with(":generateContent?key=AIzaKEY"), "{url}");

        // With a project, the raw-key location defaults to `global`.
        let input = UrlInput {
            raw_key: Some("k"),
            project_id: Some("proj"),
            ..Default::default()
        };
        let url = build_url(VertexProvider::Vertex, "m", false, &input).unwrap();
        assert!(url.contains("/projects/proj/locations/global/"), "{url}");
    }

    #[test]
    fn a_raw_key_with_an_access_token_is_not_a_raw_key() {
        // `usesOAuth` wins, so the key must not leak into the URL.
        let input = UrlInput {
            raw_key: Some("AIzaKEY"),
            has_access_token: true,
            project_id: Some("p"),
            ..Default::default()
        };
        let url = build_url(VertexProvider::Vertex, "m", false, &input).unwrap();
        assert!(!url.contains("key="), "{url}");
    }

    #[test]
    fn partner_always_needs_a_project_in_the_path() {
        let input = UrlInput {
            raw_key: Some("k"),
            ..Default::default()
        };
        let err = build_url(VertexProvider::Partner, "llama-4", false, &input).unwrap_err();
        assert!(err.contains("require a project_id"), "{err}");

        let input = UrlInput {
            raw_key: Some("k"),
            project_id: Some("proj"),
            ..Default::default()
        };
        let url = build_url(VertexProvider::Partner, "llama-4", true, &input).unwrap();
        assert_eq!(
            url,
            "https://aiplatform.googleapis.com/v1/projects/proj/locations/global/endpoints/openapi/chat/completions?key=k"
        );
        // No key: no query string, and streaming does not change the path.
        let input = UrlInput {
            has_access_token: true,
            project_id: Some("proj"),
            ..Default::default()
        };
        let url = build_url(VertexProvider::Partner, "llama-4", true, &input).unwrap();
        assert!(!url.contains('?'), "{url}");
    }

    #[test]
    fn headers_carry_a_bearer_only_for_oauth() {
        let oauth = build_headers(true, Some("tok"));
        assert!(oauth
            .iter()
            .any(|(n, v)| n == "Authorization" && v == "Bearer tok"));
        assert!(oauth
            .iter()
            .any(|(n, v)| n == "Accept" && v == "text/event-stream"));
        let raw = build_headers(false, None);
        assert!(!raw.iter().any(|(n, _)| n == "Authorization"));
        assert!(!raw.iter().any(|(n, _)| n == "Accept"));
    }

    #[test]
    fn the_body_is_untouched() {
        let body = json!({ "contents": [{ "role": "user", "parts": [] }] });
        assert_eq!(transform_request(&body), body);
    }
}
