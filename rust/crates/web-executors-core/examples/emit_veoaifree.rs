//! Emits the Rust results for `tests/compat/veoaifree-crosscheck.mjs`.

use std::io::Read;

use serde_json::{json, Value};
use web_executors_core::veoaifree as veo;

fn main() {
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .expect("cases on stdin");
    let cases: Vec<Value> = serde_json::from_str(&input).expect("JSON array");

    let results: Vec<Value> = cases
        .iter()
        .map(|case| match case["kind"].as_str().unwrap_or("") {
            "aspect" => json!(veo::map_aspect_ratio(
                case["size"].as_str(),
                case["prefix"].as_str().unwrap_or("X"),
            )),
            "nonce" => json!(veo::extract_nonce(case["html"].as_str().unwrap_or(""))),
            "setCookies" => {
                let lines: Vec<String> = case["setCookies"]
                    .as_array()
                    .map(|list| {
                        list.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                json!(veo::merge_set_cookies(
                    case["header"].as_str().unwrap_or(""),
                    &lines
                ))
            }
            "form" => {
                let params: Vec<(String, String)> = case["params"]
                    .as_array()
                    .map(|list| {
                        list.iter()
                            .map(|pair| {
                                (
                                    pair[0].as_str().unwrap_or("").to_string(),
                                    pair[1].as_str().unwrap_or("").to_string(),
                                )
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let borrowed: Vec<(&str, &str)> = params
                    .iter()
                    .map(|(k, v)| (k.as_str(), v.as_str()))
                    .collect();
                json!(veo::ajax_form(
                    case["nonce"].as_str().unwrap_or(""),
                    &borrowed
                ))
            }
            "replyFailed" => json!(veo::reply_failed(case["reply"].as_str().unwrap_or(""))),
            "imageParts" => json!(veo::image_parts(case["reply"].as_str().unwrap_or(""))
                .into_iter()
                .map(|part| match part {
                    veo::ImagePart::Url(url) => json!({"url": url}),
                    veo::ImagePart::B64(b64) => json!({"b64": b64}),
                })
                .collect::<Vec<Value>>()),
            "videoUrl" => json!(veo::video_url(case["reply"].as_str().unwrap_or(""))),
            "isMp4" => {
                // The case carries hex so the JS side and Rust see the same bytes.
                let bytes = from_hex(case["hex"].as_str().unwrap_or(""));
                json!(veo::is_mp4(&bytes))
            }
            "contentType" => json!(veo::artifact_content_type_allowed(
                case["value"].as_str().unwrap_or("")
            )),
            _ => Value::Null,
        })
        .collect();

    println!("{}", serde_json::to_string(&results).expect("json"));
}

fn from_hex(hex: &str) -> Vec<u8> {
    let digits: Vec<u8> = hex.bytes().filter(|b| b.is_ascii_hexdigit()).collect();
    digits
        .chunks(2)
        .filter(|pair| pair.len() == 2)
        .map(|pair| {
            let text = std::str::from_utf8(pair).unwrap_or("00");
            u8::from_str_radix(text, 16).unwrap_or(0)
        })
        .collect()
}
