//! Emits the provider tables as JSON for `tests/compat/providers-crosscheck.mjs`.

use provider_registry::{
    provider_media_json, provider_models_json, provider_oauth_json, providers_json,
};
use serde_json::{json, Map, Value};

fn main() {
    let mut out = Map::new();
    out.insert("PROVIDERS".into(), providers_json());
    out.insert("PROVIDER_MODELS".into(), provider_models_json());
    out.insert("PROVIDER_OAUTH".into(), provider_oauth_json());
    out.insert("PROVIDER_MEDIA".into(), provider_media_json());
    out.insert(
        "counts".into(),
        json!({
            "providers": provider_registry::ids().len(),
        }),
    );
    println!("{}", serde_json::to_string(&Value::Object(out)).unwrap());
}
