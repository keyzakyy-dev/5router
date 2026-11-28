//! `detectRequiredCapabilities`, `reorderByCapabilities`, `getRotatedModels`.
//!
//! The capability scan reads the **current user turn only** — history media must
//! not pin a combo to a vision model, because older turns get stripped and
//! placeholdered downstream anyway.

use std::collections::{BTreeSet, HashMap};

use serde_json::Value;

/// `HARD_CAPS` — input modalities; missing one drops request data.
pub const HARD_CAPS: [&str; 4] = ["vision", "pdf", "audioInput", "videoInput"];

fn is_hard(cap: &str) -> bool {
    HARD_CAPS.contains(&cap)
}

/// `trailingUserItems(arr)` — the run after the last assistant/model turn.
fn trailing_user_items(arr: Option<&Vec<Value>>) -> Vec<Value> {
    let Some(arr) = arr else { return Vec::new() };
    if arr.is_empty() {
        return Vec::new();
    }
    let is_assistant = |r: Option<&str>| matches!(r, Some("assistant") | Some("model"));
    let mut i = arr.len() as isize - 1;
    while i >= 0 {
        let role = arr[i as usize].get("role").and_then(Value::as_str);
        if is_assistant(role) {
            break;
        }
        i -= 1;
    }
    arr[(i + 1) as usize..].to_vec()
}

fn data_uri_mime(s: &str) -> Option<String> {
    // `String(x).match(/^data:([^;,]+)/)?.[1]`
    let rest = s.strip_prefix("data:")?;
    let end = rest.find([';', ','])?;
    let mime = &rest[..end];
    if mime.is_empty() || mime.contains(';') {
        return None;
    }
    Some(mime.to_string())
}

struct CapScan {
    required: BTreeSet<&'static str>,
}

impl CapScan {
    fn new() -> Self {
        CapScan {
            required: BTreeSet::new(),
        }
    }

    fn add_by_mime(&mut self, mime: Option<&str>) {
        let Some(mime) = mime else { return };
        if mime.starts_with("image/") {
            self.required.insert("vision");
        } else if mime == "application/pdf" {
            self.required.insert("pdf");
        } else if mime.starts_with("audio/") {
            self.required.insert("audioInput");
        } else if mime.starts_with("video/") {
            self.required.insert("videoInput");
        }
    }

    fn scan_block(&mut self, b: &Value) {
        if !b.is_object() {
            return;
        }
        match b.get("type").and_then(Value::as_str) {
            Some("image_url") | Some("image") | Some("input_image") => {
                self.required.insert("vision");
            }
            Some("input_audio") | Some("audio_url") | Some("audio") => {
                self.required.insert("audioInput");
            }
            Some("input_video") | Some("video_url") | Some("video") => {
                self.required.insert("videoInput");
            }
            Some("file") | Some("document") | Some("input_file") => {
                let fmime: Option<String> = if let Some(fmt) =
                    b.pointer("/input_audio/format").and_then(Value::as_str)
                {
                    Some(format!("audio/{fmt}"))
                } else if let Some(data) = b.pointer("/file/file_data").and_then(Value::as_str) {
                    data_uri_mime(data)
                } else if let Some(mt) = b.pointer("/source/media_type").and_then(Value::as_str) {
                    Some(mt.to_string())
                } else if let Some(data) = b.pointer("/source/data").and_then(Value::as_str) {
                    data_uri_mime(data)
                } else {
                    None
                };
                match fmime {
                    Some(mime) => self.add_by_mime(Some(&mime)),
                    None => {
                        self.required.insert("pdf");
                    }
                }
            }
            _ => {}
        }
        let inline = b
            .pointer("/inlineData/mimeType")
            .or_else(|| b.pointer("/fileData/mimeType"))
            .and_then(Value::as_str)
            .map(str::to_string);
        self.add_by_mime(inline.as_deref());
    }

    fn scan_content(&mut self, content: Option<&Value>) {
        if let Some(items) = content.and_then(Value::as_array) {
            for b in items {
                self.scan_block(b);
            }
        }
    }

    fn scan_message(&mut self, m: &Value) {
        if !m.is_object() {
            return;
        }
        if let Some(images) = m.get("images").and_then(Value::as_array) {
            if !images.is_empty() {
                self.required.insert("vision");
            }
        }

        let attachments = m
            .get("experimental_attachments")
            .or_else(|| m.get("attachments"))
            .and_then(Value::as_array);
        if let Some(atts) = attachments {
            for att in atts {
                if att.is_null() {
                    continue;
                }
                let mime = att
                    .get("contentType")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or_else(|| {
                        att.get("mediaType")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    })
                    .or_else(|| {
                        att.get("url")
                            .and_then(Value::as_str)
                            .and_then(data_uri_mime)
                    });
                match mime {
                    Some(mime) => self.add_by_mime(Some(&mime)),
                    None => {
                        if att.get("url").is_some() || att.get("data").is_some() {
                            self.required.insert("vision");
                        }
                    }
                }
            }
        }

        if m.get("image_url").is_some() || m.get("image").is_some() {
            self.required.insert("vision");
        }
        if m.get("audio_url").is_some() || m.get("audio").is_some() {
            self.required.insert("audioInput");
        }

        self.scan_content(m.get("content"));

        if let Some(text) = m.get("content").and_then(Value::as_str) {
            if text.contains("data:image/") {
                self.required.insert("vision");
            } else if text.contains("data:audio/") {
                self.required.insert("audioInput");
            } else if text.contains("data:application/pdf") {
                self.required.insert("pdf");
            }
        }
    }
}

/// `detectRequiredCapabilities(body)` — subset of
/// `{"vision","pdf","audioInput","videoInput"}`.
///
/// `search` is deliberately absent: the source disables it in auto-switch.
pub fn detect_required_capabilities(body: &Value) -> BTreeSet<&'static str> {
    let mut scan = CapScan::new();
    if !body.is_object() {
        return scan.required;
    }

    for m in trailing_user_items(body.get("messages").and_then(Value::as_array)) {
        scan.scan_message(&m);
    }
    for it in trailing_user_items(body.get("input").and_then(Value::as_array)) {
        scan.scan_content(it.get("content"));
    }
    let contents = body
        .get("contents")
        .and_then(Value::as_array)
        .or_else(|| body.pointer("/request/contents").and_then(Value::as_array));
    for c in trailing_user_items(contents) {
        scan.scan_content(c.get("parts"));
    }

    scan.required
}

/// `normalizeStickyLimit(stickyLimit)` — `parseInt`, finite and positive, else 1.
pub fn normalize_sticky_limit(sticky_limit: &Value) -> u64 {
    let raw = match sticky_limit {
        Value::String(s) => {
            let trimmed = s.trim_start();
            let end = trimmed
                .char_indices()
                .find(|(_, c)| !(c.is_ascii_digit() || *c == '-' || *c == '+'))
                .map(|(i, _)| i)
                .unwrap_or(trimmed.len());
            trimmed[..end].parse::<f64>().ok()
        }
        Value::Number(n) => n.as_f64(),
        _ => None,
    };
    match raw {
        Some(n) if n.is_finite() && n > 0.0 => n as u64,
        _ => 1,
    }
}

/// `reorderByCapabilities(models, required)` — stable sort by tier.
///
/// Tier 0 satisfies every hard **and** soft requirement, tier 1 every hard one,
/// tier 2 the rest. No model is ever dropped, so fallback stays intact.
pub fn reorder_by_capabilities(models: &[String], required: &BTreeSet<&str>) -> Vec<String> {
    if required.is_empty() || models.len() <= 1 {
        return models.to_vec();
    }
    let hard: Vec<&str> = required.iter().copied().filter(|c| is_hard(c)).collect();
    let soft: Vec<&str> = required.iter().copied().filter(|c| !is_hard(c)).collect();

    let tier_of = |m: &str| -> u8 {
        let caps = crate::caps_for(m);
        let hard_ok = hard.iter().all(|c| {
            matches!(*c, "vision" if caps.vision)
                || matches!(*c, "pdf" if caps.pdf)
                || matches!(*c, "audioInput" if caps.audio_input)
                || matches!(*c, "videoInput" if caps.video_input)
        });
        if !hard_ok {
            return 2;
        }
        let soft_ok = soft.iter().all(|c| match *c {
            "vision" => caps.vision,
            "pdf" => caps.pdf,
            "audioInput" => caps.audio_input,
            "videoInput" => caps.video_input,
            _ => false,
        });
        if soft_ok {
            0
        } else {
            1
        }
    };

    let mut keyed: Vec<(usize, u8, String)> = models
        .iter()
        .enumerate()
        .map(|(i, m)| (i, tier_of(m), m.clone()))
        .collect();
    keyed.sort_by(|a, b| a.1.cmp(&b.1).then(a.0.cmp(&b.0)));
    keyed.into_iter().map(|(_, _, m)| m).collect()
}

/// One `getRotatedModels` call's outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RotationDecision {
    /// Models in the order they should be tried.
    pub models: Vec<String>,
    /// State the caller must store back (the source mutates a module map).
    pub next_index: usize,
    pub next_consecutive_use_count: u64,
}

/// `comboRotationState` — keyed by combo name, `__default__` when unnamed.
///
/// The source keeps this in a module-level `Map`; here it is an explicit value so
/// the caller owns the lifetime.
#[derive(Debug, Default, Clone)]
pub struct ComboRotation {
    state: HashMap<String, (usize, u64)>,
}

impl ComboRotation {
    pub fn new() -> Self {
        ComboRotation::default()
    }

    /// `resetComboRotation(comboName)` — omit the name to clear everything.
    pub fn reset(&mut self, combo_name: Option<&str>) {
        match combo_name {
            Some(name) => {
                self.state.remove(name);
            }
            None => self.state.clear(),
        }
    }

    /// `getRotatedModels(models, comboName, strategy, stickyLimit)`.
    ///
    /// Anything but `round-robin`, or a list of at most one model, returns the
    /// list untouched and does not advance state — exactly as the source.
    pub fn rotate(
        &mut self,
        models: &[String],
        combo_name: Option<&str>,
        strategy: &str,
        sticky_limit: &Value,
    ) -> Vec<String> {
        if models.len() <= 1 || strategy != "round-robin" {
            return models.to_vec();
        }

        let key = combo_name.unwrap_or("__default__").to_string();
        let sticky = normalize_sticky_limit(sticky_limit);
        let (index, count) = self.state.get(&key).copied().unwrap_or((0, 0));

        let current_index = index % models.len();
        let rotated = rotate_from_index(models, current_index);
        let next_count = count + 1;

        if next_count >= sticky {
            self.state
                .insert(key, ((current_index + 1) % models.len(), 0));
        } else {
            self.state.insert(key, (current_index, next_count));
        }

        rotated
    }
}

fn rotate_from_index(models: &[String], current_index: usize) -> Vec<String> {
    let mut rotated = models.to_vec();
    for _ in 0..current_index {
        let moved = rotated.remove(0);
        rotated.push(moved);
    }
    rotated
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sticky_limit_parses_like_parse_int() {
        assert_eq!(normalize_sticky_limit(&json!(3)), 3);
        assert_eq!(normalize_sticky_limit(&json!("4")), 4);
        assert_eq!(normalize_sticky_limit(&json!("12abc")), 12);
        assert_eq!(normalize_sticky_limit(&json!(0)), 1);
        assert_eq!(normalize_sticky_limit(&json!(-2)), 1);
        assert_eq!(normalize_sticky_limit(&json!("nope")), 1);
        assert_eq!(normalize_sticky_limit(&Value::Null), 1);
        assert_eq!(normalize_sticky_limit(&json!(2.9)), 2);
    }

    #[test]
    fn rotation_advances_only_after_sticky_limit() {
        let mut rot = ComboRotation::new();
        let models: Vec<String> = ["a", "b", "c"].iter().map(|s| s.to_string()).collect();

        // sticky = 2: first two calls keep index 0, the third advances.
        assert_eq!(
            rot.rotate(&models, Some("x"), "round-robin", &json!(2)),
            models
        );
        assert_eq!(
            rot.rotate(&models, Some("x"), "round-robin", &json!(2)),
            models
        );
        assert_eq!(
            rot.rotate(&models, Some("x"), "round-robin", &json!(2)),
            vec!["b", "c", "a"]
        );
        assert_eq!(
            rot.rotate(&models, Some("x"), "round-robin", &json!(2)),
            vec!["b", "c", "a"]
        );
        assert_eq!(
            rot.rotate(&models, Some("x"), "round-robin", &json!(2)),
            vec!["c", "a", "b"]
        );
    }

    #[test]
    fn fallback_strategy_never_rotates() {
        let mut rot = ComboRotation::new();
        let models: Vec<String> = ["a", "b"].iter().map(|s| s.to_string()).collect();
        assert_eq!(
            rot.rotate(&models, Some("x"), "fallback", &json!(1)),
            models
        );
        assert_eq!(
            rot.rotate(&models, Some("x"), "fallback", &json!(1)),
            models
        );
    }

    #[test]
    fn single_model_list_never_rotates() {
        let mut rot = ComboRotation::new();
        let models = vec!["only".to_string()];
        assert_eq!(
            rot.rotate(&models, Some("x"), "round-robin", &json!(1)),
            models
        );
    }

    #[test]
    fn trailing_user_run_stops_at_assistant() {
        let arr = vec![
            json!({"role": "user", "content": "a"}),
            json!({"role": "assistant", "content": "b"}),
            json!({"role": "user", "content": [{"type": "image_url"}]}),
        ];
        assert_eq!(trailing_user_items(Some(&arr)).len(), 1);
    }

    #[test]
    fn capabilities_come_from_the_current_turn_only() {
        // An image in history must not require vision.
        let body = json!({"messages": [
            {"role": "user", "content": [{"type": "image_url", "image_url": {"url": "x"}}]},
            {"role": "assistant", "content": "ok"},
            {"role": "user", "content": "plain text"}
        ]});
        assert!(detect_required_capabilities(&body).is_empty());
    }

    #[test]
    fn image_block_requires_vision() {
        let body = json!({"messages": [
            {"role": "user", "content": [{"type": "image_url", "image_url": {"url": "x"}}]}
        ]});
        let caps = detect_required_capabilities(&body);
        assert_eq!(caps.iter().copied().collect::<Vec<_>>(), vec!["vision"]);
    }

    #[test]
    fn data_uri_in_string_content_requires_vision() {
        let body =
            json!({"messages": [{"role": "user", "content": "see data:image/png;base64,AA"}]});
        assert!(detect_required_capabilities(&body).contains("vision"));
    }

    #[test]
    fn responses_input_scan_works() {
        let body = json!({"input": [
            {"role": "user", "content": [{"type": "input_file", "input_file": {"file_data": "data:application/pdf;base64,AA"}}]}
        ]});
        assert!(detect_required_capabilities(&body).contains("pdf"));
    }

    #[test]
    fn gemini_contents_scan_works() {
        let body = json!({"contents": [
            {"role": "user", "parts": [{"inlineData": {"mimeType": "audio/wav"}}]}
        ]});
        assert!(detect_required_capabilities(&body).contains("audioInput"));
    }

    #[test]
    fn reorder_is_stable_and_never_drops() {
        let models: Vec<String> = vec!["a/none".into(), "b/none".into(), "c/none".into()];
        let mut required = BTreeSet::new();
        required.insert("vision");
        let out = reorder_by_capabilities(&models, &required);
        assert_eq!(out.len(), 3);
        let mut sorted_in = models.clone();
        let mut sorted_out = out.clone();
        sorted_in.sort();
        sorted_out.sort();
        assert_eq!(sorted_in, sorted_out);
    }
}
