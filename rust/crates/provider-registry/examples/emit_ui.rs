//! `emit_ui` — dumps the UI-facing provider tables and the classification
//! results for `tests/compat/provider-ui-crosscheck.mjs`.

use serde_json::{json, Map, Value};

fn table(rows: &'static [(&'static str, &'static str)]) -> Value {
    let mut out = Map::new();
    for (k, text) in rows {
        out.insert(
            (*k).to_string(),
            serde_json::from_str(text).expect("generated UI JSON is valid"),
        );
    }
    Value::Object(out)
}

fn main() {
    let mut normalize = Map::new();
    let mut by_alias = Map::new();
    let mut resolve = Map::new();
    let mut uses_aws = Map::new();
    let mut optional_key = Map::new();
    let mut apikey_mode = Map::new();

    let ids: Vec<&str> = provider_registry::ui_tables::AI_PROVIDERS
        .iter()
        .map(|(k, _)| *k)
        .collect();
    for id in ids {
        normalize.insert(
            id.to_string(),
            json!(provider_registry::ui::normalize_provider_id(id)),
        );
        by_alias.insert(
            id.to_string(),
            provider_registry::ui::provider_by_alias(id).unwrap_or(Value::Null),
        );
        resolve.insert(
            id.to_string(),
            json!(provider_registry::ui::resolve_provider_id(id)),
        );
        uses_aws.insert(
            id.to_string(),
            json!(provider_registry::ui::uses_aws_credential_form(id)),
        );
        optional_key.insert(
            id.to_string(),
            provider_registry::ui::api_key_optional_with(id)
                .map(Value::String)
                .unwrap_or(Value::Null),
        );
        apikey_mode.insert(
            id.to_string(),
            json!(provider_registry::ui::supports_apikey_mode(id)),
        );
        if let Some(name) = provider_registry::ui::provider_name(id) {
            normalize.insert(
                name.clone(),
                json!(provider_registry::ui::normalize_provider_id(&name)),
            );
        }
    }

    let out = json!({
        "AI_PROVIDERS": table(provider_registry::ui_tables::AI_PROVIDERS),
        "FREE_PROVIDERS": provider_registry::ui_tables::FREE_PROVIDERS,
        "FREE_TIER_PROVIDERS": provider_registry::ui_tables::FREE_TIER_PROVIDERS,
        "OAUTH_PROVIDERS": provider_registry::ui_tables::OAUTH_PROVIDERS,
        "APIKEY_PROVIDERS": provider_registry::ui_tables::APIKEY_PROVIDERS,
        "WEB_COOKIE_PROVIDERS": provider_registry::ui_tables::WEB_COOKIE_PROVIDERS,
        "USAGE_SUPPORTED_PROVIDERS": provider_registry::ui_tables::USAGE_SUPPORTED_PROVIDERS,
        "USAGE_APIKEY_PROVIDERS": provider_registry::ui_tables::USAGE_APIKEY_PROVIDERS,
        "normalize": normalize,
        "by_alias": by_alias,
        "resolve": resolve,
        "uses_aws": uses_aws,
        "optional_key": optional_key,
        "apikey_mode": apikey_mode,
    });
    print!("{}", serde_json::to_string(&out).expect("serializable"));
}
