//! Types and resolver for the capability tables in
//! [`crate::capabilities_generated`].
//!
//! [`resolve_capabilities`] is the port of `getCapabilitiesForModel`, including
//! the `commandcode`/`cmc` short-circuit and the four-step fallback, with the
//! catalog passed in as a [`CatalogSource`] instead of read from a global
//! (ADR-040). The individual lookups (`model_row`, `provider_model_row`,
//! `pattern_for_model`, `refine`) stay separate so each can be crosschecked
//! against its own oracle.
//!
//! # Why a struct and not `Value`
//!
//! Three properties have to survive the port exactly:
//!
//! 1. **Key order.** Every resolved object is `{...DEFAULT_CAPABILITIES, ...entry}`,
//!    so the 15 default keys come first in their literal order and any extra key
//!    follows. [`Caps::to_json`] reproduces that, with extras emitted in one
//!    global order.
//! 2. **`null` is a value.** `thinkingFormat: null` and `thinkingRange: null`
//!    must stay present as `null`, not be dropped.
//! 3. **Absent is not `false`.** `thinkingOffType` and `longDecode` have no
//!    default; the source omits them entirely on most entries, and a resolver
//!    reads `caps.thinkingOffType` / `caps.longDecode === true`. Writing
//!    `false` would change `"thinkingOffType" in caps` semantics, so the
//!    struct keeps them as `Option`.
//!
//! Extras are emitted in the order measured across the live tables —
//! `thinkingOffType`, `forcedToolChoice`, `longDecode` — which is also the order
//! they appear in inside each source entry.

use serde_json::{json, Map, Value};

use crate::capabilities_generated::{
    MODEL_CAPABILITIES, PATTERN_CAPABILITIES, PROVIDER_CAPABILITIES,
};

/// One capability-table value. Covers every shape present in the source tables:
/// 1002 booleans, 673 numbers, 309 strings, 2 `null`s and one `{min,max}` range.
#[derive(Debug, Clone, PartialEq)]
pub enum CapValue {
    Bool(bool),
    Num(i64),
    Str(&'static str),
    Null,
    /// `thinkingRange: { min, max }`. The only range key in the tables.
    Range(i64, i64),
}

impl CapValue {
    pub fn to_json(&self) -> Value {
        match self {
            CapValue::Bool(b) => Value::Bool(*b),
            CapValue::Num(n) => json!(n),
            CapValue::Str(s) => Value::String((*s).to_string()),
            CapValue::Null => Value::Null,
            CapValue::Range(min, max) => json!({"min": min, "max": max}),
        }
    }
}

/// A table row: `(key, value)` pairs in **source order**.
pub type Fields = &'static [(&'static str, CapValue)];

/// A resolved capability set.
///
/// The 15 default fields are typed; the three extras are `Option` because their
/// absence is meaningful. `thinking_format` and `thinking_range` are themselves
/// nullable in `DEFAULT_CAPABILITIES`, so `None` for them means `null`.
#[derive(Debug, Clone, PartialEq)]
pub struct Caps {
    pub vision: bool,
    pub pdf: bool,
    pub audio_input: bool,
    pub video_input: bool,
    pub image_output: bool,
    pub audio_output: bool,
    pub search: bool,
    pub tools: bool,
    pub reasoning: bool,
    /// `null` when the transport decides.
    pub thinking_format: Option<String>,
    pub thinking_can_disable: bool,
    /// `{min, max}` or `null`.
    pub thinking_range: Option<(i64, i64)>,
    pub thinking_effort_supported: bool,
    pub context_window: i64,
    pub max_output: i64,

    // Extras: absent on most rows.
    pub thinking_off_type: Option<String>,
    pub forced_tool_choice: Option<bool>,
    pub long_decode: Option<bool>,

    /// Raw catalog override for `contextWindow`, when [`refine`] applied one.
    ///
    /// `refine` assigns `result.contextWindow = limits.contextWindow` **without
    /// coercing**, so a catalog that hands back `"50000"` or `123.5` puts that
    /// exact value on the result. The typed `i64` above stays the table/default
    /// value; this slot carries the raw one and wins in [`Caps::to_json`].
    pub context_window_raw: Option<Value>,
    /// Same for `maxOutput`.
    pub max_output_raw: Option<Value>,
}

impl Default for Caps {
    fn default() -> Self {
        Caps {
            vision: false,
            pdf: false,
            audio_input: false,
            video_input: false,
            image_output: false,
            audio_output: false,
            search: false,
            tools: true,
            reasoning: false,
            thinking_format: None,
            thinking_can_disable: true,
            thinking_range: None,
            thinking_effort_supported: false,
            context_window: 200_000,
            max_output: 64_000,
            thinking_off_type: None,
            forced_tool_choice: None,
            long_decode: None,
            context_window_raw: None,
            max_output_raw: None,
        }
    }
}

impl Caps {
    /// `{ ...DEFAULT_CAPABILITIES, ...fields }` — the merge every table layer does.
    ///
    /// `fields` is a generated row; only the keys it names are overridden.
    pub fn from_fields(fields: Fields) -> Caps {
        let mut caps = Caps::default();
        caps.apply(fields);
        caps
    }

    /// Apply one row over the current values.
    pub fn apply(&mut self, fields: Fields) {
        for (key, value) in fields {
            match (*key, value) {
                ("vision", CapValue::Bool(b)) => self.vision = *b,
                ("pdf", CapValue::Bool(b)) => self.pdf = *b,
                ("audioInput", CapValue::Bool(b)) => self.audio_input = *b,
                ("videoInput", CapValue::Bool(b)) => self.video_input = *b,
                ("imageOutput", CapValue::Bool(b)) => self.image_output = *b,
                ("audioOutput", CapValue::Bool(b)) => self.audio_output = *b,
                ("search", CapValue::Bool(b)) => self.search = *b,
                ("tools", CapValue::Bool(b)) => self.tools = *b,
                ("reasoning", CapValue::Bool(b)) => self.reasoning = *b,
                ("thinkingFormat", CapValue::Str(s)) => {
                    self.thinking_format = Some((*s).to_string())
                }
                ("thinkingFormat", CapValue::Null) => self.thinking_format = None,
                ("thinkingCanDisable", CapValue::Bool(b)) => self.thinking_can_disable = *b,
                ("thinkingRange", CapValue::Range(min, max)) => {
                    self.thinking_range = Some((*min, *max))
                }
                ("thinkingRange", CapValue::Null) => self.thinking_range = None,
                ("thinkingEffortSupported", CapValue::Bool(b)) => {
                    self.thinking_effort_supported = *b
                }
                ("contextWindow", CapValue::Num(n)) => self.context_window = *n,
                ("maxOutput", CapValue::Num(n)) => self.max_output = *n,
                ("thinkingOffType", CapValue::Str(s)) => {
                    self.thinking_off_type = Some((*s).to_string())
                }
                ("forcedToolChoice", CapValue::Bool(b)) => self.forced_tool_choice = Some(*b),
                ("longDecode", CapValue::Bool(b)) => self.long_decode = Some(*b),
                // A key/value pair the type does not know means the JS tables grew
                // without the port following. Fail loudly rather than drop it.
                (key, value) => panic!("capability key {key} = {value:?} has no Rust field"),
            }
        }
    }

    /// Key order: the 15 default keys in `DEFAULT_CAPABILITIES` order, then the
    /// extras in their global order (the order they appear in the source rows).
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("vision".into(), Value::Bool(self.vision));
        m.insert("pdf".into(), Value::Bool(self.pdf));
        m.insert("audioInput".into(), Value::Bool(self.audio_input));
        m.insert("videoInput".into(), Value::Bool(self.video_input));
        m.insert("imageOutput".into(), Value::Bool(self.image_output));
        m.insert("audioOutput".into(), Value::Bool(self.audio_output));
        m.insert("search".into(), Value::Bool(self.search));
        m.insert("tools".into(), Value::Bool(self.tools));
        m.insert("reasoning".into(), Value::Bool(self.reasoning));
        m.insert(
            "thinkingFormat".into(),
            match &self.thinking_format {
                Some(s) => Value::String(s.clone()),
                None => Value::Null,
            },
        );
        m.insert(
            "thinkingCanDisable".into(),
            Value::Bool(self.thinking_can_disable),
        );
        m.insert(
            "thinkingRange".into(),
            match self.thinking_range {
                Some((min, max)) => json!({"min": min, "max": max}),
                None => Value::Null,
            },
        );
        m.insert(
            "thinkingEffortSupported".into(),
            Value::Bool(self.thinking_effort_supported),
        );
        m.insert(
            "contextWindow".into(),
            self.context_window_raw
                .clone()
                .unwrap_or_else(|| json!(self.context_window)),
        );
        m.insert(
            "maxOutput".into(),
            self.max_output_raw
                .clone()
                .unwrap_or_else(|| json!(self.max_output)),
        );
        if let Some(v) = &self.thinking_off_type {
            m.insert("thinkingOffType".into(), Value::String(v.clone()));
        }
        if let Some(v) = self.forced_tool_choice {
            m.insert("forcedToolChoice".into(), Value::Bool(v));
        }
        if let Some(v) = self.long_decode {
            m.insert("longDecode".into(), Value::Bool(v));
        }
        Value::Object(m)
    }
}

/// The two lookups `refine` needs from the synced catalog.
///
/// Measured with a `Proxy` over the live source object: `refine` calls **exactly**
/// these two methods and reads nothing else. Everything the JS keeps outside
/// `refine` — the `globalThis` slot, the file read, the mtime cache, the
/// install/invalidate dance — stays outside this trait.
///
/// Values are `Value` on purpose: the source assigns them without coercing, so a
/// catalog handing back `"50000"` or `123.5` must reach the result unchanged.
pub trait CatalogSource {
    /// `source.getModalities(provider, model)` — a partial object or absent.
    fn modalities(&self, provider: Option<&str>, model: &str) -> Option<Value>;
    /// `source.getLimits(provider, model)` — a partial object or absent.
    fn limits(&self, provider: Option<&str>, model: &str) -> Option<Value>;
}

/// The four keys `refine` reads from the catalog's modalities object, in the
/// source's `MODALITY_KEYS` order.
const MODALITY_KEYS: [&str; 4] = ["vision", "pdf", "audioInput", "videoInput"];

/// `refine(base, provider, model)` — catalog overlay plus the name heuristic.
///
/// Steps, in the source's order:
///
/// 1. `result = {...DEFAULT_CAPABILITIES, ...base}` — `None` is `base == null`.
/// 2. With a catalog: for each of the four modality keys, `=== true` sets `true`.
///    Nothing is ever written `false`.
/// 3. With a catalog: a limits field is copied when it compares `> 0`. The value
///    is stored raw (see [`Caps::context_window_raw`]).
/// 4. Without `vision` yet, the name heuristic may set it.
///
/// `base` is never mutated: the result is a fresh [`Caps`].
pub fn refine(
    base: Option<&Caps>,
    provider: Option<&str>,
    model: &str,
    catalog: Option<&dyn CatalogSource>,
) -> Caps {
    let mut result = base.cloned().unwrap_or_default();

    if let Some(catalog) = catalog {
        if let Some(modalities) = catalog.modalities(provider, model) {
            for key in MODALITY_KEYS {
                if modalities.get(key) == Some(&Value::Bool(true)) {
                    match key {
                        "vision" => result.vision = true,
                        "pdf" => result.pdf = true,
                        "audioInput" => result.audio_input = true,
                        "videoInput" => result.video_input = true,
                        _ => unreachable!("MODALITY_KEYS is fixed"),
                    }
                }
            }
        }
        if let Some(limits) = catalog.limits(provider, model) {
            for field in ["contextWindow", "maxOutput"] {
                let Some(value) = limits.get(field) else {
                    continue;
                };
                if !js_greater_than_zero(value) {
                    continue;
                }
                if field == "contextWindow" {
                    result.context_window_raw = Some(value.clone());
                } else {
                    result.max_output_raw = Some(value.clone());
                }
            }
        }
    }

    if !result.vision && crate::vision::looks_like_vision_model(Some(model)) {
        result.vision = true;
    }

    result
}

/// JS `value > 0` — relational comparison coerces with `ToNumber`, so `"50000"`
/// is `true`, `"abc"` is `false` (NaN), and `null`/`false` are `false` (`0 > 0`).
fn js_greater_than_zero(value: &Value) -> bool {
    match value {
        Value::Number(n) => n.as_f64().is_some_and(|x| x > 0.0),
        Value::String(s) => js_string_to_number(s) > 0.0,
        // `true > 0` is `1 > 0` — true. (Measured, not assumed.)
        Value::Bool(b) => *b,
        // `[50000] > 0` is true via `ToPrimitive` → `"50000"`; `[] > 0` is false.
        Value::Array(items) => match items.as_slice() {
            [only] => js_greater_than_zero(only),
            _ => false,
        },
        Value::Null | Value::Object(_) => false,
    }
}

/// `Number(string)` for the shapes a catalog can carry.
fn js_string_to_number(s: &str) -> f64 {
    let t = s.trim();
    if t.is_empty() {
        return 0.0;
    }
    t.parse::<f64>().unwrap_or(f64::NAN)
}

/// `baseModel` — the canonical model id with any vendor prefix removed.
///
/// The source is `model.includes("/") ? model.split("/").pop() : model`, which is
/// exactly "everything after the **last** `/`, or the input unchanged when there
/// is none". Measured edge cases:
///
/// ```text
/// "a/b"    -> "b"      "a/b/c"  -> "c"
/// "a/"     -> ""       "/a"     -> "a"
/// "a//b"   -> "b"      "a//"    -> ""
/// "/"      -> ""       "///"    -> ""
/// " vendor / model " -> " model "   (no trimming)
/// ```
///
/// No trimming, lowercasing or other normalisation: a caller that wants a
/// stripped name does it itself.
///
/// The JS form is only `string`-safe: it throws for `null`/numbers and returns an
/// array unchanged for `["x/y"]` (an array's `.includes` tests *elements*). The
/// typed signature has no such inputs, so those are outside scope rather than
/// emulated.
pub fn base_model(model: &str) -> &str {
    match model.rfind('/') {
        Some(i) => &model[i + 1..],
        None => model,
    }
}

/// The `MODEL_CAPABILITIES` row for `model`, or `None`.
///
/// This is the `MODEL_CAPABILITIES[model]` lookup the resolver performs at steps
/// C and D — and nothing more. It does **not** strip a vendor prefix (that is
/// `baseModel`, computed by the caller), does not run `refine`, and does not fall
/// through to a provider or pattern table.
///
/// The source lookup is an exact, **case-sensitive** own-property read: every one
/// of the 84 keys is lowercase, `"Claude-Opus-4.8"` misses, and the three
/// prototype names (`toString`, `valueOf`, `constructor`) resolve to inherited
/// functions the resolver then spreads into a DEFAULT copy — an answer that is
/// observationally identical to a miss. Returning `None` for them is therefore
/// equivalent, not a divergence (ADR-037).
pub fn model_row(model: &str) -> Option<Fields> {
    MODEL_CAPABILITIES
        .iter()
        .find(|(name, _)| *name == model)
        .map(|(_, fields)| *fields)
}

/// The `PROVIDER_CAPABILITIES[provider][model]` row, or `None`.
///
/// Provider names are compared exactly, like the JS object read. The table holds
/// 23 names over 18 distinct objects (four alias groups), and both names of every
/// alias carry identical rows, so an exact match on either name is correct.
pub fn provider_model_row(provider: &str, model: &str) -> Option<Fields> {
    PROVIDER_CAPABILITIES
        .iter()
        .find(|(p, m, _)| *p == provider && *m == model)
        .map(|(_, _, fields)| *fields)
}

/// The `PATTERN_CAPABILITIES` row the resolver's step 3 would pick.
///
/// The source is a single ordered loop:
///
/// ```js
/// for (const { pattern, caps } of PATTERN_CAPABILITIES) {
///   if (matchPattern(pattern, baseModel) || matchPattern(pattern, model)) return refine(caps, ...);
/// }
/// ```
///
/// Two consequences that are easy to get wrong:
///
/// 1. **The index decides, not the input.** `baseModel` is tested first only
///    *within* one iteration; a later pattern matching `baseModel` still loses to
///    an earlier one matching the full `model`. Measured:
///    `"claude-host/gemini-4-hydrogen"` picks `*claude*` (index 17, via the full
///    model) over `*gemini-4-hydrogen*` (index 19, via the base model).
/// 2. **`baseModel` is the caller's** — see [`base_model`]; an input without `/`
///    makes the two tests identical.
///
/// Returns `None` when no pattern matches, which the resolver answers with the
/// DEFAULT floor.
pub fn pattern_for_model(model: &str, base_model: &str) -> Option<(&'static str, Fields)> {
    PATTERN_CAPABILITIES
        .iter()
        .find(|(pattern, _)| {
            crate::patterns::match_pattern(pattern, base_model)
                || crate::patterns::match_pattern(pattern, model)
        })
        .map(|(pattern, fields)| (*pattern, *fields))
}

/// The own-property names of `Object.prototype`.
///
/// The resolver reads the tables with a bracket expression (`T[key]`), so these
/// names never miss: they resolve to a truthy inherited value. When that happens
/// the resolver's branch **fires and short-circuits** with
/// `{...DEFAULT_CAPABILITIES, ...<a function or Object.prototype>}`, whose only
/// enumerable own keys are none — i.e. it returns DEFAULT and never reaches
/// `refine`, patterns or the commandcode fallback. Measured:
/// `getCapabilitiesForModel("cmc", "toString")` has `reasoning: false`, not the
/// fallback's `true`, and `getCapabilitiesForModel("codex", "toString")` ignores
/// an installed catalog.
const OBJECT_PROTOTYPE_NAMES: [&str; 12] = [
    "constructor",
    "__defineGetter__",
    "__defineSetter__",
    "hasOwnProperty",
    "__lookupGetter__",
    "__lookupSetter__",
    "isPrototypeOf",
    "propertyIsEnumerable",
    "toString",
    "valueOf",
    "__proto__",
    "toLocaleString",
];

/// `name in OBJECT_PROTOTYPE_NAMES` — the model-side bracket read that hits the
/// prototype chain instead of the table.
fn is_object_prototype_name(name: &str) -> bool {
    OBJECT_PROTOTYPE_NAMES.contains(&name)
}

/// `getCapabilitiesForModel(provider, model)` — the four-step fallback chain.
///
/// Step order, which must not be simplified (ADR-040):
///
/// 0. Falsy model → DEFAULT, **no** `refine`.
/// 1. `commandcode`/`cmc`: provider table (exact, then base model), then a fixed
///    fallback — this runs **before** the generic provider override.
/// 2. Provider override: exact, then base model; no `refine`.
/// 3. `MODEL_CAPABILITIES[baseModel]`, then `[model]`, each through `refine`.
/// 4. First matching pattern, through `refine`.
/// 5. `refine(None, …)`.
///
/// `provider` follows the source's truthiness: `Some("")` behaves as `None` for
/// steps 2–5. The `commandcode` comparison happens before that check, exactly
/// like `provider === "commandcode"`, so it only ever matches those two strings.
pub fn resolve_capabilities(
    provider: Option<&str>,
    model: Option<&str>,
    catalog: Option<&dyn CatalogSource>,
) -> Caps {
    let Some(model) = model.filter(|m| !m.is_empty()) else {
        return Caps::default();
    };
    let base = base_model(model);

    // Step 1 — commandcode/cmc, ahead of the provider override.
    if matches!(provider, Some("commandcode") | Some("cmc")) {
        if let Some(fields) = provider_model_row("commandcode", model) {
            return Caps::from_fields(fields);
        }
        if let Some(fields) = provider_model_row("commandcode", base) {
            return Caps::from_fields(fields);
        }
        // Prototype read: truthy, not a row, so the spread is DEFAULT — and it
        // short-circuits the fallback (measured: `cmc`/`toString` is DEFAULT).
        // Only the base can be such a name: a model with a `/` never equals one.
        if is_object_prototype_name(base) {
            return Caps::default();
        }
        return commandcode_fallback(model);
    }

    // Step 2 — provider override, no refine.
    if let Some(provider) = provider.filter(|p| !p.is_empty()) {
        if let Some(fields) = provider_model_row(provider, model) {
            return Caps::from_fields(fields);
        }
        if let Some(fields) = provider_model_row(provider, base) {
            return Caps::from_fields(fields);
        }
        // Same prototype read as above; measured to skip `refine` too
        // (`codex`/`toString` ignores the catalog). `provider` is irrelevant to
        // this read: a function has no own row, and the whole branch is
        // unconditional on the provider, so either name short-circuits.
        if is_object_prototype_name(model) || is_object_prototype_name(base) {
            return Caps::default();
        }
    }

    // Step 3 — canonical exact, base model first. A prototype name is a *hit*
    // in the source (a truthy inherited function) and short-circuits into
    // `refine` with that non-row as the base; spreading a function adds no keys,
    // so the base is DEFAULT. `model` cannot be one of these names unless `base`
    // is too (the base is either the whole model or its last segment), so the
    // single check covers both reads. Returning here rather than falling through
    // keeps the branch structure identical to the source and independent of
    // which patterns happen to exist.
    if is_object_prototype_name(base) {
        return refine(None, provider, model, catalog);
    }
    if let Some(fields) = model_row(base) {
        return refine(Some(&Caps::from_fields(fields)), provider, model, catalog);
    }
    if let Some(fields) = model_row(model) {
        return refine(Some(&Caps::from_fields(fields)), provider, model, catalog);
    }

    // Step 4 — first matching pattern.
    if let Some((_, fields)) = pattern_for_model(model, base) {
        return refine(Some(&Caps::from_fields(fields)), provider, model, catalog);
    }

    // Step 5 — floor.
    refine(None, provider, model, catalog)
}

/// The `commandcode`/`cmc` fallback for a model with no table entry.
///
/// Every one of these keys is a default key, so `Caps` emits them in the source's
/// order without any extra work.
fn commandcode_fallback(model: &str) -> Caps {
    Caps {
        reasoning: true,
        thinking_format: Some("commandcode".to_string()),
        thinking_effort_supported: true,
        vision: !crate::patterns::is_command_code_text_only(Some(model)),
        context_window: 1_000_000,
        max_output: 384_000,
        ..Caps::default()
    }
}

/// Every provider name, in source order, deduplicated (23 names, 18 distinct
/// objects — the aliases are written out per name on purpose so a hand edit to
/// one name cannot silently desync its alias).
pub fn provider_names() -> Vec<&'static str> {
    let mut out: Vec<&'static str> = Vec::new();
    for (name, _, _) in PROVIDER_CAPABILITIES {
        if !out.contains(&name) {
            out.push(name);
        }
    }
    out
}

/// `(provider, model, fields)` rows, in source order.
pub fn provider_rows() -> &'static [(&'static str, &'static str, Fields)] {
    &PROVIDER_CAPABILITIES
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_row_matches_default_capabilities() {
        // The generated row and the typed `Default` must agree, or every
        // resolution start point is wrong.
        use crate::capabilities_generated::DEFAULT_CAPABILITIES;
        assert_eq!(Caps::from_fields(DEFAULT_CAPABILITIES), Caps::default());
        assert_eq!(DEFAULT_CAPABILITIES.len(), 15);
    }

    #[test]
    fn to_json_key_order_is_default_then_extras() {
        use crate::capabilities_generated::DEFAULT_CAPABILITIES;
        let json = Caps::from_fields(DEFAULT_CAPABILITIES).to_json();
        let keys: Vec<&str> = json
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            vec![
                "vision",
                "pdf",
                "audioInput",
                "videoInput",
                "imageOutput",
                "audioOutput",
                "search",
                "tools",
                "reasoning",
                "thinkingFormat",
                "thinkingCanDisable",
                "thinkingRange",
                "thinkingEffortSupported",
                "contextWindow",
                "maxOutput",
            ]
        );
        // Defaults serialise `null` for the two nullable fields, not absence.
        assert_eq!(json["thinkingFormat"], Value::Null);
        assert_eq!(json["thinkingRange"], Value::Null);
    }

    #[test]
    fn extras_are_appended_in_global_order() {
        let mut caps = Caps::default();
        caps.apply(&[
            ("longDecode", CapValue::Bool(true)),
            ("forcedToolChoice", CapValue::Bool(false)),
            ("thinkingOffType", CapValue::Str("between_tools")),
        ]);
        let json = caps.to_json();
        let keys: Vec<&str> = json
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            &keys[15..],
            &["thinkingOffType", "forcedToolChoice", "longDecode"]
        );
        // `false` is kept as `false`, not dropped.
        assert_eq!(json["forcedToolChoice"], Value::Bool(false));
    }

    struct Fake {
        modalities: Option<Value>,
        limits: Option<Value>,
    }
    impl CatalogSource for Fake {
        fn modalities(&self, _p: Option<&str>, _m: &str) -> Option<Value> {
            self.modalities.clone()
        }
        fn limits(&self, _p: Option<&str>, _m: &str) -> Option<Value> {
            self.limits.clone()
        }
    }
    const NO_CATALOG: Fake = Fake {
        modalities: None,
        limits: None,
    };

    #[test]
    fn refine_without_catalog_matches_base_plus_heuristic() {
        use crate::capabilities_generated::DEFAULT_CAPABILITIES;
        // No catalog, model name does not look like vision: identical to base.
        let base = Caps::from_fields(DEFAULT_CAPABILITIES);
        assert_eq!(refine(Some(&base), None, "zz-plain", None), base);
        // `None` base is DEFAULT.
        assert_eq!(refine(None, None, "zz-plain", None), Caps::default());
        // Heuristic turns vision on when the name matches.
        assert!(refine(None, None, "qwen3-vl-plus", None).vision);
        // ... but not when base already has it (no visible difference, same result).
        let v = Caps {
            vision: true,
            ..Caps::default()
        };
        assert!(refine(Some(&v), None, "qwen3-vl-plus", None).vision);
    }

    #[test]
    fn modalities_only_apply_on_strict_true() {
        let catalog = Fake {
            modalities: Some(
                json!({"vision": true, "pdf": "true", "audioInput": 1, "videoInput": null}),
            ),
            limits: None,
        };
        let got = refine(None, Some("acme"), "zz-model", Some(&catalog));
        assert!(got.vision);
        assert!(!got.pdf);
        assert!(!got.audio_input);
        assert!(!got.video_input);
    }

    #[test]
    fn modalities_never_write_false() {
        let base = Caps {
            vision: true,
            pdf: true,
            ..Caps::default()
        };
        let catalog = Fake {
            modalities: Some(json!({"vision": false, "pdf": false})),
            limits: None,
        };
        let got = refine(Some(&base), None, "zz-model", Some(&catalog));
        assert!(got.vision);
        assert!(got.pdf);
    }

    #[test]
    fn limits_keep_raw_type_and_use_js_greater_than_zero() {
        let catalog = Fake {
            modalities: None,
            limits: Some(json!({"contextWindow": "50000", "maxOutput": 123.5})),
        };
        let got = refine(None, Some("acme"), "zz-model", Some(&catalog));
        let json = got.to_json();
        assert_eq!(json["contextWindow"], json!("50000"));
        assert_eq!(json["maxOutput"], json!(123.5));

        for (limits, applied) in [
            (json!({"contextWindow": 0}), false),
            (json!({"contextWindow": -1}), false),
            (json!({"contextWindow": "abc"}), false),
            // `true > 0` is `1 > 0` — measured, so it IS applied.
            (json!({"contextWindow": true}), true),
            (json!({"contextWindow": null}), false),
            (json!({"contextWindow": 1}), true),
        ] {
            let catalog = Fake {
                modalities: None,
                limits: Some(limits.clone()),
            };
            let got = refine(None, None, "zz-model", Some(&catalog));
            let changed = got.to_json()["contextWindow"] != json!(200_000);
            assert_eq!(changed, applied, "{limits}");
        }
    }

    #[test]
    fn catalog_vision_wins_before_heuristic() {
        let catalog = Fake {
            modalities: Some(json!({"vision": true})),
            limits: None,
        };
        // The model name also matches the heuristic; result is true either way.
        assert!(refine(None, None, "qwen3-vl-plus", Some(&catalog)).vision);
    }

    #[test]
    fn extras_and_untouched_fields_survive() {
        let base = Caps {
            thinking_off_type: Some("between_tools".into()),
            forced_tool_choice: Some(false),
            long_decode: Some(true),
            ..Caps::default()
        };
        let catalog = Fake {
            modalities: Some(json!({"vision": true})),
            limits: Some(json!({"contextWindow": 999})),
        };
        let got = refine(Some(&base), None, "zz-model", Some(&catalog));
        assert_eq!(got.thinking_off_type.as_deref(), Some("between_tools"));
        assert_eq!(got.forced_tool_choice, Some(false));
        assert_eq!(got.long_decode, Some(true));
        // Key order unchanged, extras still last.
        let json = got.to_json();
        let keys: Vec<&str> = json
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            &keys[15..],
            &["thinkingOffType", "forcedToolChoice", "longDecode"]
        );
    }

    #[test]
    fn base_model_takes_the_last_segment() {
        assert_eq!(base_model("a/b"), "b");
        assert_eq!(base_model("a/b/c"), "c");
        assert_eq!(base_model("anthropic/claude-opus-4.8"), "claude-opus-4.8");
        // No slash: unchanged, including spaces and casing.
        assert_eq!(base_model("no-slash"), "no-slash");
        assert_eq!(base_model("A/B"), "B");
        assert_eq!(base_model(" vendor / model "), " model ");
    }

    #[test]
    fn base_model_slash_edges() {
        // Empty trailing segment is a real, empty result — not the input.
        assert_eq!(base_model("a/"), "");
        assert_eq!(base_model("/"), "");
        assert_eq!(base_model("///"), "");
        assert_eq!(base_model("a//"), "");
        assert_eq!(base_model("/a"), "a");
        assert_eq!(base_model("a//b"), "b");
        assert_eq!(base_model(""), "");
    }

    #[test]
    fn pattern_for_model_index_order_beats_input_order() {
        // Index 12 wins over later patterns matching either input.
        let hit = pattern_for_model("claude-3-opus", "claude-3-opus").unwrap();
        assert_eq!(hit.0, "*claude*opus*");
        // A later pattern matching the base model loses to an earlier one
        // matching the full model — measured, not assumed.
        let hit = pattern_for_model("claude-host/gemini-4-hydrogen", "gemini-4-hydrogen").unwrap();
        assert_eq!(hit.0, "*claude*");
        // The reverse: the base model's keyword is earlier.
        let hit = pattern_for_model("gemini-4-host/claude-3-opus", "claude-3-opus").unwrap();
        assert_eq!(hit.0, "*claude*opus*");
    }

    #[test]
    fn pattern_for_model_base_only_and_model_only() {
        // Model-only: the vendor prefix carries the keyword, the base does not.
        let hit = pattern_for_model("claude-vendor/gpt-4o", "gpt-4o").unwrap();
        assert_eq!(hit.0, "*claude*");
        // Base-only: the full model still matches because patterns have no `/`
        // and are end-anchored, so the base is the discriminating part.
        let hit = pattern_for_model("vendor/gpt-4o", "gpt-4o").unwrap();
        assert_eq!(hit.0, "*gpt-4o*");
        // No match anywhere.
        assert!(pattern_for_model("no-such-model-zzz", "no-such-model-zzz").is_none());
        assert!(pattern_for_model("", "").is_none());
    }

    #[test]
    fn pattern_for_model_returns_the_generated_row() {
        let (pattern, fields) = pattern_for_model("claude-3-opus", "claude-3-opus").unwrap();
        let source = crate::capabilities_generated::PATTERN_CAPABILITIES
            .iter()
            .find(|(p, _)| *p == pattern)
            .map(|(_, f)| *f);
        assert_eq!(Some(fields), source);
    }

    #[test]
    fn model_row_is_exact_and_case_sensitive() {
        assert!(model_row("claude-opus-4.8").is_some());
        // Dotted ids are real keys.
        assert!(model_row("claude-opus-5.5").is_some());
        assert!(model_row("sensenova-6.8-flash-lite").is_some());
        // Exact only, no case folding.
        assert!(model_row("Claude-Opus-4.8").is_none());
        // No vendor-prefix stripping: that is the caller's `baseModel`, not this.
        assert!(model_row("anthropic/claude-opus-4.8").is_none());
        assert!(model_row("").is_none());
        assert!(model_row("no-such-model").is_none());
        // Prototype names are a miss (JS gets an inherited function, which the
        // resolver spreads into a DEFAULT-identical object — same answer).
        for name in ["toString", "valueOf", "constructor", "__proto__"] {
            assert!(model_row(name).is_none(), "{name}");
        }
    }

    #[test]
    fn model_row_returns_the_generated_row() {
        // The returned fields must be the generated row itself, not a copy that
        // could drift; `Caps::from_fields` then applies it.
        assert_eq!(
            model_row("claude-opus-4.8"),
            crate::capabilities_generated::MODEL_CAPABILITIES
                .iter()
                .find(|(n, _)| *n == "claude-opus-4.8")
                .map(|(_, f)| *f)
        );
    }

    #[test]
    fn provider_model_row_is_exact_and_respects_aliases() {
        assert!(provider_model_row("codex", "gpt-5.6-sol").is_some());
        // Alias groups carry the same rows under both names.
        for (a, b) in [
            ("codex", "cx"),
            ("qoder", "qoder-cn"),
            ("minimax-code", "minimax-code-global"),
            ("devin-cli", "dv"),
            ("devin-cli", "devin"),
        ] {
            let a_rows: Vec<_> = provider_rows()
                .iter()
                .filter(|(p, _, _)| *p == a)
                .map(|(_, m, f)| (*m, *f))
                .collect();
            let b_rows: Vec<_> = provider_rows()
                .iter()
                .filter(|(p, _, _)| *p == b)
                .map(|(_, m, f)| (*m, *f))
                .collect();
            assert_eq!(a_rows, b_rows, "{a} vs {b}");
        }
        assert!(provider_model_row("CODE", "gpt-5.6-sol").is_none());
        assert!(provider_model_row("codex", "gpt-5.6-sol[1m]").is_some());
        assert!(provider_model_row("codex", "nope").is_none());
        assert!(provider_model_row("nope", "gpt-5.6-sol").is_none());
    }

    #[test]
    fn absent_catalog_methods_are_no_ops() {
        let got = refine(None, Some("acme"), "zz-model", Some(&NO_CATALOG));
        assert_eq!(got, Caps::default());
    }

    fn resolve(provider: Option<&str>, model: Option<&str>) -> Value {
        resolve_capabilities(provider, model, None).to_json()
    }

    #[test]
    fn resolver_falsy_model_is_default_without_refine() {
        // `Some("")` is the falsy string; `None` is `null`/`undefined`.
        for model in [None, Some("")] {
            assert_eq!(
                resolve_capabilities(Some("acme"), model, None),
                Caps::default()
            );
            // Even with a catalog that would otherwise apply.
            let catalog = Fake {
                modalities: Some(json!({"vision": true})),
                limits: Some(json!({"contextWindow": 777})),
            };
            assert_eq!(
                resolve_capabilities(Some("acme"), model, Some(&catalog)),
                Caps::default(),
                "model {model:?}"
            );
        }
    }

    #[test]
    fn resolver_commandcode_precedes_provider_override_and_skips_refine() {
        let catalog = Fake {
            modalities: Some(json!({"vision": false})),
            limits: Some(json!({"contextWindow": 777})),
        };
        // Exact hit in the commandcode table.
        let got = resolve_capabilities(Some("cmc"), Some("claude-haiku-5-5"), Some(&catalog));
        assert_eq!(got.context_window, 1_000_000);
        assert_eq!(got.max_output, 128_000);
        assert_eq!(got.thinking_format.as_deref(), Some("commandcode"));
        // Base-model hit: the vendor prefix is stripped for the second read.
        let got = resolve_capabilities(Some("commandcode"), Some("x/y/claude-haiku-5-5"), None);
        assert_eq!(got.context_window, 1_000_000);
        // Fallback: no table entry, no catalog overlay.
        let got = resolve_capabilities(Some("cmc"), Some("vendor/zz-model"), Some(&catalog));
        assert_eq!(got.context_window, 1_000_000);
        assert_eq!(got.max_output, 384_000);
        assert!(got.reasoning);
        assert!(got.thinking_effort_supported);
        assert_eq!(got.thinking_format.as_deref(), Some("commandcode"));
        // Text-only names lose vision; everything else keeps it.
        assert!(!resolve_capabilities(Some("cmc"), Some("zai-org/glm-5"), None).vision);
        assert!(resolve_capabilities(Some("cmc"), Some("acme-vision"), None).vision);
        // Text-only check uses the full model, not the base — both agree here
        // because the helper itself looks at the last segment and suffix.
        assert!(!resolve_capabilities(Some("cmc"), Some("glm-5"), None).vision);
    }

    #[test]
    fn resolver_provider_override_skips_refine() {
        let catalog = Fake {
            modalities: Some(json!({"vision": true})),
            limits: Some(json!({"contextWindow": 777})),
        };
        let got = resolve_capabilities(Some("mistral"), Some("mistral-large-4"), Some(&catalog));
        assert_eq!(got.context_window, 1_048_576); // not 777: no refine
        assert!(got.vision);
        // Base-model read.
        let got = resolve_capabilities(
            Some("mistral"),
            Some("vendor/mistral-large-4"),
            Some(&catalog),
        );
        assert_eq!(got.context_window, 1_048_576);
        // A model the provider table does not carry falls through to refine, so
        // the catalog applies (kept raw, hence `to_json`).
        let got = resolve_capabilities(Some("mistral"), Some("mistral-small"), Some(&catalog));
        assert_eq!(got.to_json()["contextWindow"], json!(777));
    }

    #[test]
    fn resolver_model_table_then_pattern_then_floor() {
        // Exact model-table hit, refined.
        let got = resolve_capabilities(None, Some("claude-opus-4.8"), None);
        assert!(got.reasoning);
        // Base-model hit with a vendor prefix.
        let got = resolve_capabilities(None, Some("anthropic/claude-opus-4.8"), None);
        assert!(got.reasoning);
        // Pattern hit: no model-table row, but `*claude*opus*` matches.
        let got = resolve_capabilities(None, Some("claude-3-opus"), None);
        assert!(got.reasoning);
        // Nothing at all: the DEFAULT floor.
        assert_eq!(
            resolve_capabilities(None, Some("zz-no-such-model"), None),
            Caps::default()
        );
    }

    #[test]
    fn resolver_prototype_names_short_circuit_to_default() {
        // Commandcode: the inherited function short-circuits the fallback, so
        // `reasoning` stays false (the fallback would set it true).
        for model in [
            "toString",
            "valueOf",
            "constructor",
            "__proto__",
            "hasOwnProperty",
        ] {
            let got = resolve_capabilities(Some("cmc"), Some(model), None);
            assert_eq!(got, Caps::default(), "cmc/{model}");
            let got = resolve_capabilities(Some("codex"), Some(model), None);
            assert_eq!(got, Caps::default(), "codex/{model}");
        }
        // With a catalog installed the provider branch still skips `refine`.
        let catalog = Fake {
            modalities: Some(json!({"pdf": true})),
            limits: Some(json!({"contextWindow": 777})),
        };
        assert_eq!(
            resolve_capabilities(Some("codex"), Some("toString"), Some(&catalog)),
            Caps::default()
        );
        // Without a provider there is no branch to short-circuit, so step 3's
        // own read hits the prototype and still lands on `refine(null)`: the
        // catalog applies.
        let got = resolve_capabilities(None, Some("toString"), Some(&catalog));
        assert_eq!(got.to_json()["contextWindow"], json!(777));
        assert!(got.pdf);
    }

    #[test]
    fn resolver_empty_provider_is_absent() {
        assert_eq!(
            resolve_capabilities(Some(""), Some("zz-no-such-model"), None),
            Caps::default()
        );
        // And it does not match the commandcode branch.
        assert!(!resolve_capabilities(Some(""), Some("zz-no-such-model"), None).reasoning);
    }

    #[test]
    fn resolver_key_order_is_the_default_order() {
        for (provider, model) in [
            (Some("cmc"), Some("zz-model")),
            (Some("mistral"), Some("mistral-large-4")),
            (None, Some("claude-opus-4.8")),
            (None, Some("claude-3-opus")),
            (None, Some("zz-no-such-model")),
        ] {
            let json = resolve(provider, model);
            let keys: Vec<&str> = json
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect();
            assert_eq!(keys.len(), 15, "{provider:?}/{model:?}");
            assert_eq!(
                keys[..8],
                [
                    "vision",
                    "pdf",
                    "audioInput",
                    "videoInput",
                    "imageOutput",
                    "audioOutput",
                    "search",
                    "tools"
                ]
            );
        }
    }

    #[test]
    fn range_and_null_round_trip() {
        let mut caps = Caps::default();
        caps.apply(&[("thinkingRange", CapValue::Range(0, 24576))]);
        assert_eq!(
            caps.to_json()["thinkingRange"],
            json!({"min": 0, "max": 24576})
        );
        caps.apply(&[("thinkingRange", CapValue::Null)]);
        assert_eq!(caps.to_json()["thinkingRange"], Value::Null);
    }
}
