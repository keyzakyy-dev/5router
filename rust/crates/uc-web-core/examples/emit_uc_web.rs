//! Emits the Rust results for `tests/compat/uc-web-crosscheck.mjs`.

use std::io::Read;

use serde_json::{json, Value};
use uc_web_core as uc;

fn main() {
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .expect("cases on stdin");
    let cases: Vec<Value> = serde_json::from_str(&input).expect("JSON array");

    let results: Vec<Value> = cases
        .iter()
        .map(|case| match case["kind"].as_str().unwrap_or("") {
            "imageModels" => json!(uc::image_models()),
            "videoModels" => json!(uc::video_models()),
            "aspect" => {
                let allowed: Vec<&str> = case["allowed"]
                    .as_array()
                    .map(|list| list.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                let aspect = uc::aspect_for(case["size"].as_str(), &allowed);
                json!({
                    "aspect_ratio": aspect.ratio,
                    "imageWidth": aspect.width,
                    "imageHeight": aspect.height,
                })
            }
            "imageBody" => json!(uc::image_body(
                case["prompt"].as_str().unwrap_or(""),
                case["model"].as_str().unwrap_or(""),
                case["size"].as_str(),
                case["resolution"].as_str(),
            )),
            "videoBody" => json!(uc::video_body(
                case["prompt"].as_str().unwrap_or(""),
                case["model"].as_str().unwrap_or(""),
                case["duration"].as_f64(),
                case["resolution"].as_str(),
                case["blob"].as_str(),
            )),
            "rotatedClient" => json!(uc::with_rotated_client(
                case["header"].as_str().unwrap_or(""),
                case["rotated"].as_str().unwrap_or(""),
            )),
            "setCookie" => {
                let lines: Vec<String> = case["lines"]
                    .as_array()
                    .map(|list| {
                        list.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                json!(uc::set_cookie_value(
                    &lines,
                    case["name"].as_str().unwrap_or("")
                ))
            }
            "sessionId" => json!(uc::active_session_id(&case["body"])),
            "imageRef" => json!(
                uc::decode_image_ref(case["ref"].as_str().unwrap_or("")).map(|value| match value {
                    uc::ImageBytes::Bytes(bytes) =>
                        json!({"kind": "bytes", "b64": base64_encode(&bytes)}),
                    uc::ImageBytes::Remote(url) => json!({"kind": "remote", "url": url}),
                })
            ),
            "status" => json!(uc::status_for_error(case["message"].as_str().unwrap_or(""))),
            _ => Value::Null,
        })
        .collect();

    println!("{}", serde_json::to_string(&results).expect("json"));
}

fn base64_encode(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}
