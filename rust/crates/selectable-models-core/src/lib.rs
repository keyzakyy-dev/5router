//! Port of `src/shared/utils/selectableModels.js`.
//!
//! "The models a user can currently route to", grouped by provider, ordered,
//! and filtered — the shared resolver behind the Combo picker's memo and the
//! CLI-tool cards' "+ Add All Active Models".
//!
//! # What the caller supplies
//!
//! Everything except the registry comes from the caller, because the source
//! reads it from `/api/*` in the browser: `connections`, `allConnections`,
//! `providerNodes`, `customModels`, `modelAliases`, `disabledModels`,
//! `liveModels`. The registry (`PROVIDERS`, `PROVIDER_MODELS`, the category
//! lists, the alias table) is read from the ported `provider-registry` /
//! `provider-models-core`, exactly as the JS reads it from bundled constants.
//!
//! # Semantics reproduced on purpose
//!
//! * **`getModelKind` has no default here.** The source imports the one from
//!   `constants/models.js` (`kind || type || null`) — *not*
//!   `providerCustomModels.modelType`, which defaults to `"llm"`. An entry with
//!   neither field is untyped: the LLM filter keeps it, the typed filter drops
//!   it.
//! * **Provider order** is `[...oauth, ...free, ...freeTier, ...apikey]` by
//!   first index; anything absent from that list sorts as `999`, and JS
//!   `Array.sort` is stable, so ties keep insertion order.
//! * **`ALL_PROVIDERS` is not `AI_PROVIDERS`.** It omits the seven web-cookie
//!   providers, so one of those reaches the `{ name: id, color: "#666" }`
//!   fallback while `getProviderAlias` (which reads the full map) still knows its
//!   alias.
//! * **Deactivated providers** are dropped even if a connection row is present;
//!   `getDeactivatedProviderIds` lives in `utils-core` and is reused, not
//!   re-derived.
//! * **Privacy of order:** groups keep the first-seen provider order before the
//!   filter passes run, and deleted groups leave no hole (JSON objects are
//!   insertion-ordered, and so is the `Map` here).
//!
//! # Deliberate deviations
//!
//! * `modelAliases` / `disabledModels` values are read as arrays only. JS
//!   spreads `Object.entries`/sets, so a non-array `disabledModels[alias]` would
//!   spread a string into characters; no caller produces that (the route serves
//!   arrays), and accepting it would hide a malformed API response instead of
//!   surfacing it.
//! * Entries that are not objects are skipped rather than made to throw. The
//!   source would throw on `m.id` for `null`; every caller passes API-shaped
//!   arrays.

use serde_json::{json, Map, Value};

use provider_registry::{ui, ui_tables};

/// `PROVIDER_ORDER` — OAuth, then Free, then Free Tier, then API Key.
pub fn provider_order() -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for list in [
        ui_tables::OAUTH_PROVIDERS,
        ui_tables::FREE_PROVIDERS,
        ui_tables::FREE_TIER_PROVIDERS,
        ui_tables::APIKEY_PROVIDERS,
    ] {
        for id in list {
            out.push((*id).to_string());
        }
    }
    out
}

/// `NO_AUTH_PROVIDER_IDS` — `AI_PROVIDERS` entries with `noAuth` but not
/// `hidden`, in `AI_PROVIDERS` insertion order.
pub fn no_auth_provider_ids() -> Vec<String> {
    ui_tables::AI_PROVIDERS
        .iter()
        .filter_map(|(id, text)| {
            let entry: Value = serde_json::from_str(text).ok()?;
            let no_auth = entry.get("noAuth").is_some_and(js_truthy);
            let hidden = entry.get("hidden").is_some_and(js_truthy);
            (no_auth && !hidden).then(|| (*id).to_string())
        })
        .collect()
}

/// `LIVE_CATALOG_PROVIDERS` — providers with per-account live catalogs.
pub const LIVE_CATALOG_PROVIDERS: &[&str] = &[
    "cursor",
    "cline",
    "clinepass",
    "zed",
    "claude",
    "commandcode",
];

/// JS truthiness for `if (x)` / `a || b`.
fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `getModelKind(m)` from `constants/models.js`: `m?.kind || m?.type || null`.
fn model_kind(m: &Value) -> Option<Value> {
    for key in ["kind", "type"] {
        if let Some(v) = m.get(key) {
            if js_truthy(v) {
                return Some(v.clone());
            }
        }
    }
    None
}

fn kind_is(m: &Value, want: &str) -> bool {
    model_kind(m).as_ref().and_then(Value::as_str) == Some(want)
}

fn is_llm(m: &Value) -> bool {
    model_kind(m).is_none() || kind_is(m, "llm")
}

/// `getModelsByProviderId(providerId)` — `PROVIDER_MODELS[alias || id] || []`.
fn models_by_provider_id(provider_id: &str) -> Vec<Value> {
    let alias = provider_models_core::provider_id_to_alias(provider_id);
    let table = provider_models_core::provider_models(&alias);
    table.as_array().cloned().unwrap_or_default()
}

/// `liveModelCaps(model)` — a caps object, or `None` (JS `undefined`) when the
/// live row carries no capability field at all.
///
/// Keys whose JS value is `undefined` are omitted: `JSON.stringify` drops them,
/// and `toEqual` treats them as absent, so this is the observable behaviour.
pub fn live_model_caps(model: Option<&Value>) -> Option<Value> {
    let model = model?;
    let is_vl = model.get("isVL");
    let is_reasoning = model.get("isReasoning");
    let context_length = model.get("contextLength");
    let max_tokens = model.get("maxTokens");
    let levels = model.get("thinking_levels").and_then(Value::as_array);
    let has_levels = levels.is_some_and(|l| !l.is_empty());
    if is_vl.is_none()
        && is_reasoning.is_none()
        && context_length.is_none()
        && max_tokens.is_none()
        && !has_levels
    {
        return None;
    }
    let mut out = Map::new();
    out.insert(
        "vision".into(),
        json!(is_vl.is_some_and(|v| *v == Value::Bool(true))),
    );
    out.insert(
        "reasoning".into(),
        json!(is_reasoning.is_some_and(|v| *v == Value::Bool(true))),
    );
    if let Some(v) = context_length {
        out.insert("contextWindow".into(), v.clone());
    }
    if let Some(v) = max_tokens {
        out.insert("maxOutput".into(), v.clone());
    }
    if has_levels {
        out.insert(
            "thinking_levels".into(),
            Value::Array(levels.unwrap().clone()),
        );
    }
    Some(Value::Object(out))
}

/// The `buildModelGroups` input, defaulted the way the JS destructuring does.
#[derive(Default, Clone, Debug)]
pub struct BuildInput {
    pub connections: Vec<Value>,
    pub all_connections: Option<Vec<Value>>,
    pub kind_filter: Option<String>,
    pub model_aliases: Map<String, Value>,
    pub provider_nodes: Vec<Value>,
    pub custom_models: Vec<Value>,
    pub disabled_models: Map<String, Value>,
    pub live_models: Map<String, Value>,
    /// `providers` — defaults to `ALL_PROVIDERS` when absent.
    pub providers: Option<Map<String, Value>>,
}

fn as_array(v: Option<&Value>) -> Vec<Value> {
    match v {
        Some(Value::Array(items)) => items.clone(),
        _ => Vec::new(),
    }
}

fn str_field(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(String::from)
}

/// `ALL_PROVIDERS` — the four category maps, in JS spread order.
fn all_providers() -> Map<String, Value> {
    let mut out = Map::new();
    for list in [
        ui_tables::OAUTH_PROVIDERS,
        ui_tables::FREE_PROVIDERS,
        ui_tables::FREE_TIER_PROVIDERS,
        ui_tables::APIKEY_PROVIDERS,
    ] {
        for id in list {
            if let Some(entry) = ui::ai_provider(id) {
                out.insert((*id).to_string(), entry);
            }
        }
    }
    out
}

/// `providerInfo.serviceKinds || ["llm"]` contains `kind`.
fn service_kind_supports(provider_info: &Value, kind: &str) -> bool {
    match provider_info.get("serviceKinds").and_then(Value::as_array) {
        Some(list) => list.iter().any(|k| k.as_str() == Some(kind)),
        None => kind == "llm",
    }
}

/// One model row, keys inserted in the source's order.
///
/// `kind` is the source's `kind: getModelKind(m)` — a **present** key holding
/// `null` when the model is untyped (`JSON.stringify` keeps `null`, drops only
/// `undefined`). `caps` is `caps: liveModelCaps(m)`, which is `undefined` and so
/// absent when the row carries no capability field.
#[allow(clippy::too_many_arguments)]
fn row(
    id: &Value,
    name: Option<&Value>,
    value: &str,
    kind: KindField<'_>,
    caps: Option<&Value>,
    is_custom: bool,
    is_placeholder: bool,
) -> Value {
    let mut m = Map::new();
    m.insert("id".into(), id.clone());
    if let Some(n) = name {
        m.insert("name".into(), n.clone());
    }
    m.insert("value".into(), Value::String(value.to_string()));
    match kind {
        KindField::Absent => {}
        KindField::Value(k) => {
            m.insert("kind".into(), k.clone());
        }
    }
    if let Some(c) = caps {
        m.insert("caps".into(), c.clone());
    }
    if is_custom {
        m.insert("isCustom".into(), Value::Bool(true));
    }
    if is_placeholder {
        m.insert("isPlaceholder".into(), Value::Bool(true));
    }
    Value::Object(m)
}

/// Whether a row carries a `kind` key, and with what value.
#[derive(Clone, Copy)]
enum KindField<'a> {
    /// The source has no `kind` property on this row shape.
    Absent,
    /// `kind: getModelKind(m)` — `Value::Null` when untyped.
    Value(&'a Value),
}

/// Group with the source's key order: `name`, `alias`, `color`, `models` (plus
/// `isCustom`/`hasModels` for compatible nodes).
fn group(name: &Value, alias: &str, color: Option<&Value>, models: Vec<Value>) -> Value {
    let mut g = Map::new();
    g.insert("name".into(), name.clone());
    g.insert("alias".into(), Value::String(alias.to_string()));
    g.insert(
        "color".into(),
        color
            .cloned()
            .unwrap_or_else(|| Value::String("#666".into())),
    );
    g.insert("models".into(), Value::Array(models));
    Value::Object(g)
}

fn dedupe_by_value(rows: Vec<Value>, seen: &mut Vec<String>) -> Vec<Value> {
    rows.into_iter()
        .filter(|r| {
            let v = r
                .get("value")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if seen.contains(&v) {
                false
            } else {
                seen.push(v);
                true
            }
        })
        .collect()
}

/// `buildModelGroups(input)` — the grouped, ordered, filtered model list.
///
/// Returns a `Map` so provider order survives into JSON.
pub fn build_model_groups(input: &BuildInput) -> Map<String, Value> {
    let kind_filter = input.kind_filter.as_deref().filter(|k| !k.is_empty());
    let order = provider_order();
    let no_auth_all = no_auth_provider_ids();

    let filtered_active = &input.connections;
    let effective: Vec<Value> = input
        .all_connections
        .clone()
        .unwrap_or_else(|| input.connections.clone());
    let provider_nodes = &input.provider_nodes;
    let custom_models = &input.custom_models;
    let all_providers_map = input.providers.clone().unwrap_or_else(all_providers);

    let deactivated = utils_core::connection_status::get_deactivated_provider_ids(Some(
        &Value::Array(effective.clone()),
    ));

    let provider_as_model_kinds = ["webSearch", "webFetch"];
    let typed_kinds = [
        "image",
        "tts",
        "stt",
        "embedding",
        "imageToText",
        "systemone",
    ];
    let allow_provider_fallback_kinds = ["tts", "image", "webFetch"];
    let is_typed = |k: &str| typed_kinds.contains(&k);

    let filter_by_kind = |models: Vec<Value>| -> Vec<Value> {
        match kind_filter {
            None => models
                .into_iter()
                .filter(|m| {
                    js_truthy(m.get("isPlaceholder").unwrap_or(&Value::Null))
                        || js_truthy(m.get("isCustom").unwrap_or(&Value::Null))
                        || is_llm(m)
                })
                .collect(),
            Some(k) if !is_typed(k) => models,
            Some(k) => models
                .into_iter()
                .filter(|m| {
                    js_truthy(m.get("isPlaceholder").unwrap_or(&Value::Null)) || kind_is(m, k)
                })
                .collect(),
        }
    };

    let active_connection_ids: Vec<String> = filtered_active
        .iter()
        .filter_map(|p| str_field(p, "provider"))
        .collect();

    // No-auth providers, kind-filtered when one is active.
    let no_auth_ids: Vec<String> = no_auth_all
        .into_iter()
        .filter(|id| match kind_filter {
            None => true,
            Some(k) => ui::ai_provider(id).is_some_and(|v| service_kind_supports(&v, k)),
        })
        .filter(|id| !deactivated.contains(id))
        .collect();

    let existing_node_ids: Vec<String> = provider_nodes
        .iter()
        .filter_map(|n| str_field(n, "id"))
        .collect();

    let compatible_node_ids: Vec<String> = if kind_filter.is_some() {
        Vec::new()
    } else {
        custom_models
            .iter()
            .filter_map(|m| str_field(m, "providerAlias"))
            .filter(|alias| {
                (ui::is_openai_compatible(alias) || ui::is_anthropic_compatible(alias))
                    && existing_node_ids.contains(alias)
                    && !deactivated.contains(alias)
            })
            .collect()
    };

    // Set insertion order: connections, then no-auth, then compatible nodes.
    let mut provider_ids_to_show: Vec<String> = Vec::new();
    for id in active_connection_ids
        .iter()
        .chain(no_auth_ids.iter())
        .chain(compatible_node_ids.iter())
    {
        if deactivated.contains(id) {
            continue;
        }
        if !provider_ids_to_show.contains(id) {
            provider_ids_to_show.push(id.clone());
        }
    }

    // Stable sort by PROVIDER_ORDER index, unknown → 999.
    provider_ids_to_show.sort_by_key(|id| {
        order
            .iter()
            .position(|p| p == id)
            .map(|i| i as i64)
            .unwrap_or(999)
    });

    let mut groups = Map::new();

    for provider_id in &provider_ids_to_show {
        let alias = ui::provider_alias(provider_id);
        let provider_info = all_providers_map
            .get(provider_id)
            .cloned()
            .unwrap_or_else(|| json!({ "name": provider_id, "color": "#666" }));
        let is_custom_provider =
            ui::is_openai_compatible(provider_id) || ui::is_anthropic_compatible(provider_id);
        let display_name = provider_info
            .get("name")
            .cloned()
            .unwrap_or_else(|| Value::String(provider_id.clone()));
        let color = provider_info.get("color");

        // Provider-as-model kinds: one entry per provider.
        if let Some(k) = kind_filter {
            if provider_as_model_kinds.contains(&k) {
                let models = vec![row(
                    &Value::String(provider_id.clone()),
                    Some(&display_name),
                    provider_id,
                    KindField::Absent,
                    None,
                    false,
                    false,
                )];
                groups.insert(
                    provider_id.clone(),
                    group(&display_name, &alias, color, models),
                );
                continue;
            }
        }

        let passthrough = provider_info
            .get("passthroughModels")
            .is_some_and(js_truthy);

        if passthrough {
            let alias_prefix = format!("{alias}/");
            let alias_models: Vec<Value> = input
                .model_aliases
                .iter()
                .filter(|(_, full)| full.as_str().is_some_and(|f| f.starts_with(&alias_prefix)))
                .map(|(alias_name, full)| {
                    let full = full.as_str().unwrap_or("").to_string();
                    row(
                        &Value::String(full.replacen(&alias_prefix, "", 1)),
                        Some(&Value::String(alias_name.clone())),
                        &full,
                        KindField::Absent,
                        None,
                        false,
                        false,
                    )
                })
                .collect();

            let registered: Vec<Value> = custom_models
                .iter()
                .filter(|m| str_field(m, "providerAlias").as_deref() == Some(alias.as_str()))
                .map(|m| {
                    let id = m.get("id").cloned().unwrap_or(Value::Null);
                    let name = m
                        .get("name")
                        .filter(|v| js_truthy(v))
                        .cloned()
                        .unwrap_or_else(|| id.clone());
                    let value = format!("{alias}/{}", id.as_str().unwrap_or(""));
                    let kind = model_kind(m).unwrap_or(Value::Null);
                    row(
                        &id,
                        Some(&name),
                        &value,
                        KindField::Value(&kind),
                        None,
                        true,
                        false,
                    )
                })
                .collect();

            let combined: Vec<Value> = match kind_filter {
                Some(k) if is_typed(k) => {
                    let registered_typed: Vec<Value> = registered
                        .iter()
                        .filter(|m| kind_is(m, k))
                        .cloned()
                        .collect();
                    let hardcoded: Vec<Value> = models_by_provider_id(provider_id)
                        .iter()
                        .filter(|m| kind_is(m, k))
                        .map(|m| {
                            let id = m.get("id").cloned().unwrap_or(Value::Null);
                            let value = format!("{alias}/{}", id.as_str().unwrap_or(""));
                            let kind = model_kind(m).unwrap_or(Value::Null);
                            row(
                                &id,
                                m.get("name"),
                                &value,
                                KindField::Value(&kind),
                                None,
                                false,
                                false,
                            )
                        })
                        .filter(|m| {
                            let v = m.get("value").cloned().unwrap_or(Value::Null);
                            !registered_typed.iter().any(|r| r.get("value") == Some(&v))
                        })
                        .collect();
                    let mut combined: Vec<Value> = registered_typed;
                    combined.extend(hardcoded);
                    if combined.is_empty()
                        && allow_provider_fallback_kinds.contains(&k)
                        && service_kind_supports(&provider_info, k)
                    {
                        combined.push(row(
                            &Value::String(provider_id.clone()),
                            Some(&display_name),
                            &alias,
                            KindField::Absent,
                            None,
                            false,
                            false,
                        ));
                    }
                    combined
                }
                _ => {
                    let live_rows = as_array(input.live_models.get(provider_id));
                    let registered_llms: Vec<Value> =
                        registered.iter().filter(|m| is_llm(m)).cloned().collect();
                    let mut seen: Vec<String> = alias_models
                        .iter()
                        .chain(registered_llms.iter())
                        .filter_map(|m| str_field(m, "value"))
                        .collect();
                    let source = if live_rows.is_empty() {
                        models_by_provider_id(provider_id)
                    } else {
                        live_rows
                    };
                    let hardcoded: Vec<Value> = source
                        .iter()
                        .filter(|m| is_llm(m))
                        .map(|m| {
                            let id = m.get("id").cloned().unwrap_or(Value::Null);
                            let value = format!("{alias}/{}", id.as_str().unwrap_or(""));
                            let kind = model_kind(m).unwrap_or(Value::Null);
                            row(
                                &id,
                                m.get("name"),
                                &value,
                                KindField::Value(&kind),
                                live_model_caps(Some(m)).as_ref(),
                                false,
                                false,
                            )
                        })
                        .filter(|m| {
                            let v = str_field(m, "value").unwrap_or_default();
                            if seen.contains(&v) {
                                false
                            } else {
                                seen.push(v);
                                true
                            }
                        })
                        .collect();
                    let registered_values: Vec<Value> = registered_llms
                        .iter()
                        .filter_map(|m| m.get("value").cloned())
                        .collect();
                    let mut combined = registered_llms;
                    combined.extend(
                        alias_models
                            .iter()
                            .filter(|m| {
                                !registered_values.contains(m.get("value").unwrap_or(&Value::Null))
                            })
                            .cloned(),
                    );
                    combined.extend(hardcoded);
                    combined
                }
            };

            if !combined.is_empty() {
                let matched_node_name = provider_nodes
                    .iter()
                    .find(|n| str_field(n, "id").as_deref() == Some(provider_id.as_str()))
                    .and_then(|n| n.get("name").cloned())
                    .filter(js_truthy);
                let name = matched_node_name.unwrap_or_else(|| display_name.clone());
                groups.insert(provider_id.clone(), group(&name, &alias, color, combined));
            }
        } else if is_custom_provider {
            // Compatible providers are LLM-only.
            if kind_filter.is_some_and(is_typed) {
                continue;
            }
            let connection = filtered_active
                .iter()
                .find(|p| str_field(p, "provider").as_deref() == Some(provider_id.as_str()))
                .or_else(|| {
                    effective
                        .iter()
                        .find(|p| str_field(p, "provider").as_deref() == Some(provider_id.as_str()))
                });
            let matched_node = provider_nodes
                .iter()
                .find(|n| str_field(n, "id").as_deref() == Some(provider_id.as_str()));
            let name = matched_node
                .and_then(|n| n.get("name").cloned())
                .filter(js_truthy)
                .or_else(|| {
                    connection
                        .and_then(|c| c.get("name").cloned())
                        .filter(js_truthy)
                })
                .unwrap_or_else(|| display_name.clone());
            let node_prefix = connection
                .and_then(|c| c.get("providerSpecificData"))
                .and_then(|d| d.get("prefix").cloned())
                .filter(js_truthy)
                .or_else(|| {
                    matched_node
                        .and_then(|n| n.get("prefix").cloned())
                        .filter(js_truthy)
                })
                .and_then(|v| v.as_str().map(String::from))
                .unwrap_or_else(|| provider_id.clone());

            let raw_prefix = format!("{provider_id}/");
            let node_models: Vec<Value> = input
                .model_aliases
                .iter()
                .filter(|(_, full)| full.as_str().is_some_and(|f| f.starts_with(&raw_prefix)))
                .map(|(alias_name, full)| {
                    let full = full.as_str().unwrap_or("");
                    let id = full.replacen(&raw_prefix, "", 1);
                    row(
                        &Value::String(id.clone()),
                        Some(&Value::String(alias_name.clone())),
                        &format!("{node_prefix}/{id}"),
                        KindField::Absent,
                        None,
                        false,
                        false,
                    )
                })
                .collect();

            let registered: Vec<Value> = custom_models
                .iter()
                .filter(|m| str_field(m, "providerAlias").as_deref() == Some(provider_id.as_str()))
                .map(|m| {
                    let id = m.get("id").cloned().unwrap_or(Value::Null);
                    let row_name = m
                        .get("name")
                        .filter(|v| js_truthy(v))
                        .cloned()
                        .unwrap_or_else(|| id.clone());
                    row(
                        &id,
                        Some(&row_name),
                        &format!("{node_prefix}/{}", id.as_str().unwrap_or("")),
                        KindField::Absent,
                        None,
                        true,
                        false,
                    )
                })
                .collect();
            let mut seen: Vec<String> = node_models
                .iter()
                .filter_map(|m| str_field(m, "value"))
                .collect();
            let mut merged = node_models;
            merged.extend(registered.into_iter().filter(|m| {
                let v = str_field(m, "value").unwrap_or_default();
                if seen.contains(&v) {
                    false
                } else {
                    seen.push(v);
                    true
                }
            }));

            let has_models = !merged.is_empty();
            let models_to_show = if has_models {
                merged
            } else {
                vec![row(
                    &Value::String(format!("__placeholder__{provider_id}")),
                    Some(&Value::String(format!("{node_prefix}/model-id"))),
                    &format!("{node_prefix}/model-id"),
                    KindField::Absent,
                    None,
                    false,
                    true,
                )]
            };

            let mut g = group(&name, &node_prefix, color, models_to_show);
            if let Some(obj) = g.as_object_mut() {
                obj.insert("isCustom".into(), Value::Bool(true));
                obj.insert("hasModels".into(), Value::Bool(has_models));
            }
            groups.insert(provider_id.clone(), g);
        } else {
            let live_rows = as_array(input.live_models.get(provider_id));
            let hardcoded_source = if live_rows.is_empty() {
                models_by_provider_id(provider_id)
            } else {
                live_rows
            };
            let hardcoded_ids: Vec<String> = hardcoded_source
                .iter()
                .filter_map(|m| m.get("id").and_then(Value::as_str).map(String::from))
                .collect();
            let has_hardcoded = !hardcoded_source.is_empty();

            let alias_prefix = format!("{alias}/");
            let custom_alias_models: Vec<Value> = input
                .model_aliases
                .iter()
                .filter(|(alias_name, full)| {
                    let Some(full) = full.as_str() else {
                        return false;
                    };
                    if !full.starts_with(&alias_prefix) {
                        return false;
                    }
                    let model_id = full.replacen(&alias_prefix, "", 1);
                    let name_ok = if has_hardcoded {
                        alias_name.as_str() == model_id
                    } else {
                        true
                    };
                    name_ok && !hardcoded_ids.contains(&model_id)
                })
                .map(|(alias_name, full)| {
                    let full = full.as_str().unwrap_or("");
                    let model_id = full.replacen(&alias_prefix, "", 1);
                    row(
                        &Value::String(model_id),
                        Some(&Value::String(alias_name.clone())),
                        full,
                        KindField::Absent,
                        None,
                        true,
                        false,
                    )
                })
                .collect();

            let custom_alias_ids: Vec<String> = custom_alias_models
                .iter()
                .filter_map(|m| m.get("id").and_then(Value::as_str).map(String::from))
                .collect();
            let registered: Vec<Value> = custom_models
                .iter()
                .filter(|m| {
                    let Some(m_alias) = str_field(m, "providerAlias") else {
                        return false;
                    };
                    let Some(m_id) = m.get("id").and_then(Value::as_str) else {
                        return false;
                    };
                    m_alias == alias
                        && !hardcoded_ids.iter().any(|h| h == m_id)
                        && !custom_alias_ids.iter().any(|h| h == m_id)
                })
                .map(|m| {
                    let id = m.get("id").cloned().unwrap_or(Value::Null);
                    let row_name = m
                        .get("name")
                        .filter(|v| js_truthy(v))
                        .cloned()
                        .unwrap_or_else(|| id.clone());
                    row(
                        &id,
                        Some(&row_name),
                        &format!("{alias}/{}", id.as_str().unwrap_or("")),
                        KindField::Absent,
                        None,
                        true,
                        false,
                    )
                })
                .collect();

            // `applyQoderModelNames` returns the same list unless qd/qdcn.
            let named = match provider_custom_models_core::apply_qoder_model_names(
                &hardcoded_source,
                custom_models,
                &alias,
            ) {
                Some(v) => v,
                None => hardcoded_source.clone(),
            };

            let mut merged: Vec<Value> = named
                .iter()
                .map(|m| {
                    let id = m.get("id").cloned().unwrap_or(Value::Null);
                    let value = format!("{alias}/{}", id.as_str().unwrap_or(""));
                    let kind = model_kind(m).unwrap_or(Value::Null);
                    row(
                        &id,
                        m.get("name"),
                        &value,
                        KindField::Value(&kind),
                        live_model_caps(Some(m)).as_ref(),
                        false,
                        false,
                    )
                })
                .collect();
            merged.extend(custom_alias_models);
            merged.extend(registered);

            let mut seen: Vec<String> = Vec::new();
            let deduped = dedupe_by_value(merged, &mut seen);
            let mut all_models = filter_by_kind(deduped);

            if all_models.is_empty() {
                if let Some(k) = kind_filter {
                    if allow_provider_fallback_kinds.contains(&k)
                        && service_kind_supports(&provider_info, k)
                    {
                        all_models = vec![row(
                            &Value::String(provider_id.clone()),
                            Some(&display_name),
                            &alias,
                            KindField::Absent,
                            None,
                            false,
                            false,
                        )];
                    }
                }
            }

            if !all_models.is_empty() {
                groups.insert(
                    provider_id.clone(),
                    group(&display_name, &alias, color, all_models),
                );
            }
        }
    }

    // Disabled models, keyed by storage alias **or** provider id.
    let keys: Vec<String> = groups.keys().cloned().collect();
    for provider_id in keys {
        let alias_key = ui::provider_alias(&provider_id);
        let mut disabled_ids: Vec<String> = Vec::new();
        for key in [&alias_key, &provider_id] {
            for v in as_array(input.disabled_models.get(key.as_str())) {
                if let Some(s) = v.as_str() {
                    disabled_ids.push(s.to_string());
                }
            }
        }
        if disabled_ids.is_empty() {
            continue;
        }
        let Some(g) = groups.get_mut(&provider_id) else {
            continue;
        };
        let models = as_array(g.get("models"));
        let kept: Vec<Value> = models
            .into_iter()
            .filter(|m| {
                let id = m.get("id").and_then(Value::as_str).unwrap_or("");
                !disabled_ids.iter().any(|d| d == id)
            })
            .collect();
        if kept.is_empty() {
            groups.remove(&provider_id);
        } else if let Some(obj) = g.as_object_mut() {
            obj.insert("models".into(), Value::Array(kept));
        }
    }

    // Per-connection `providerSpecificData.enabledModels`.
    let keys: Vec<String> = groups.keys().cloned().collect();
    for provider_id in keys {
        let mut explicit: Vec<String> = Vec::new();
        for conn in filtered_active
            .iter()
            .filter(|p| str_field(p, "provider").as_deref() == Some(provider_id.as_str()))
        {
            let list = conn
                .get("providerSpecificData")
                .and_then(|d| d.get("enabledModels"))
                .and_then(Value::as_array);
            if let Some(list) = list.filter(|l| !l.is_empty()) {
                for v in list {
                    if let Some(s) = v.as_str() {
                        explicit.push(s.to_string());
                    }
                }
            }
        }
        if explicit.is_empty() {
            continue;
        }
        let Some(g) = groups.get_mut(&provider_id) else {
            continue;
        };
        let alias = g
            .get("alias")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(|| ui::provider_alias(&provider_id));
        let models = as_array(g.get("models"));
        let kept: Vec<Value> = models
            .into_iter()
            .filter(|m| {
                let id = m.get("id").and_then(Value::as_str).unwrap_or("");
                let value = m.get("value").and_then(Value::as_str).unwrap_or("");
                let stripped = value.replacen(&format!("{alias}/"), "", 1);
                explicit.iter().any(|e| e == id)
                    || explicit.iter().any(|e| e == value)
                    || explicit.iter().any(|e| e == &format!("{alias}/{id}"))
                    || (!stripped.is_empty() && explicit.iter().any(|e| e == &stripped))
            })
            .collect();
        if kept.is_empty() {
            groups.remove(&provider_id);
        } else if let Some(obj) = g.as_object_mut() {
            obj.insert("models".into(), Value::Array(kept));
        }
    }

    groups
}

/// `collectModelValues(groups)` — the routing values, deduped, in group order.
pub fn collect_model_values(groups: &Map<String, Value>) -> Vec<String> {
    let mut values: Vec<String> = Vec::new();
    for group in groups.values() {
        for model in as_array(group.get("models")) {
            let value = match &model {
                Value::String(s) => Some(s.clone()),
                _ => model.get("value").and_then(Value::as_str).map(String::from),
            };
            let Some(value) = value.filter(|v| !v.is_empty()) else {
                continue;
            };
            if !values.contains(&value) {
                values.push(value);
            }
        }
    }
    values
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input() -> BuildInput {
        BuildInput::default()
    }

    #[test]
    fn no_auth_ids_skip_hidden_providers() {
        let ids = no_auth_provider_ids();
        assert!(ids.contains(&"opencode".to_string()));
        assert!(ids.contains(&"searxng".to_string()));
        // Hidden no-auth providers are excluded.
        assert!(!ids.contains(&"coqui".to_string()));
        assert!(!ids.contains(&"tortoise".to_string()));
        assert!(!ids.contains(&"mimo-free".to_string()));
    }

    #[test]
    fn provider_order_starts_with_oauth_then_free() {
        let order = provider_order();
        assert_eq!(order[0], "antigravity");
        let free_at = order.iter().position(|p| p == "opencode").unwrap();
        let apikey_at = order.iter().position(|p| p == "anthropic").unwrap();
        assert!(free_at < apikey_at, "free providers precede API keys");
    }

    #[test]
    fn live_caps_are_undefined_without_capability_fields() {
        assert_eq!(live_model_caps(None), None);
        assert_eq!(
            live_model_caps(Some(&json!({ "id": "m", "name": "M" }))),
            None
        );
        assert_eq!(
            live_model_caps(Some(&json!({ "id": "m", "contextLength": 1000 }))),
            Some(json!({ "vision": false, "reasoning": false, "contextWindow": 1000 }))
        );
        assert_eq!(
            live_model_caps(Some(&json!({ "thinking_levels": ["low"] }))),
            Some(json!({ "vision": false, "reasoning": false, "thinking_levels": ["low"] }))
        );
    }

    #[test]
    fn an_empty_input_still_offers_no_auth_providers() {
        let groups = build_model_groups(&input());
        assert!(groups.contains_key("searxng") || groups.contains_key("opencode"));
        assert!(!collect_model_values(&groups).is_empty());
    }

    #[test]
    fn web_search_is_provider_as_model() {
        let mut i = input();
        i.kind_filter = Some("webSearch".into());
        let groups = build_model_groups(&i);
        assert_eq!(
            groups.get("searxng").unwrap().get("models"),
            Some(&json!([{ "id": "searxng", "name": "SearXNG", "value": "searxng" }]))
        );
    }

    #[test]
    fn a_deactivated_provider_drops_even_when_its_connection_is_active() {
        let mut i = input();
        i.connections = vec![json!({ "provider": "tavily", "isActive": true })];
        i.all_connections = Some(vec![json!({ "provider": "tavily", "isActive": false })]);
        i.kind_filter = Some("webSearch".into());
        let groups = build_model_groups(&i);
        assert!(!groups.contains_key("tavily"));
    }

    #[test]
    fn disabled_models_are_removed_and_empty_groups_deleted() {
        let mut i = input();
        i.kind_filter = Some("webSearch".into());
        i.disabled_models
            .insert("searxng".into(), json!(["searxng"]));
        let groups = build_model_groups(&i);
        assert!(!groups.contains_key("searxng"));
    }

    #[test]
    fn collect_values_dedupes_and_skips_empty() {
        let groups = json!({
            "a": { "models": [{ "value": "x" }, { "value": "x" }, { "value": "" }] },
            "b": { "models": ["y", { "value": "z" }] },
        });
        let map = groups.as_object().unwrap().clone();
        assert_eq!(collect_model_values(&map), vec!["x", "y", "z"]);
    }

    #[test]
    fn empty_groups_collect_to_empty() {
        assert_eq!(collect_model_values(&Map::new()), Vec::<String>::new());
    }
}
