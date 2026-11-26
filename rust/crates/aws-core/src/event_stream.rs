//! Port of `open-sse/utils/awsEventStream.js`.
//!
//! Frame layout: `[totalLength u32][headersLength u32][preludeCrc u32][headers][payload][messageCrc u32]`,
//! all big-endian. Payload and string headers are UTF-8.
//!
//! Errors carry the JS message text so a caller porting a `catch` sees the same
//! string. Every integrity failure throws in the source rather than returning
//! partial data, and this port does the same.

use serde_json::Value;
use std::collections::BTreeMap;

/// Limits default to the values in `config-core` (`AWS_EVENTSTREAM`), which is
/// where the JS module reads them from too.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub max_message_bytes: u32,
    pub max_headers_bytes: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_message_bytes: config_core::AWS_EVENTSTREAM_MAX_MESSAGE_BYTES as u32,
            max_headers_bytes: config_core::AWS_EVENTSTREAM_MAX_HEADERS_BYTES as u32,
        }
    }
}

/// A decoded header value. The JS object holds booleans, numbers, raw bytes or
/// strings depending on the header type; the byte variants keep their raw form.
#[derive(Debug, PartialEq, Eq)]
pub enum HeaderValue {
    Bool(bool),
    I8(i8),
    I16(i16),
    I32(i32),
    /// Types 5 and 8 are skipped in the JS (`offset += 8` with no assignment), so
    /// they never appear in its output object. Kept here so the type is explicit.
    Skipped,
    Bytes(Vec<u8>),
    String(String),
}

#[derive(Debug, PartialEq)]
pub struct EventFrame {
    pub headers: BTreeMap<String, HeaderValue>,
    pub payload: Option<Value>,
}

fn crc32_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    for (index, slot) in table.iter_mut().enumerate() {
        let mut value = index as u32;
        for _ in 0..8 {
            value = (value >> 1) ^ if value & 1 != 0 { 0xedb8_8320 } else { 0 };
        }
        *slot = value;
    }
    table
}

/// `crc32(bytes)` — IEEE 802.3, reflected, as the source implements it.
pub fn crc32(bytes: &[u8]) -> u32 {
    let table = crc32_table();
    let mut crc: u32 = 0xffff_ffff;
    for byte in bytes {
        crc = table[((crc ^ (*byte as u32)) & 0xff) as usize] ^ (crc >> 8);
    }
    crc ^ 0xffff_ffff
}

fn read_u32(data: &[u8], offset: usize) -> u32 {
    u32::from_be_bytes([
        data[offset],
        data[offset + 1],
        data[offset + 2],
        data[offset + 3],
    ])
}

/// `parseEventFrame(data, limits)`.
pub fn parse_event_frame(data: &[u8], limits: Limits) -> Result<EventFrame, String> {
    if data.len() < 16 {
        return Err("AWS EventStream frame is shorter than 16 bytes".into());
    }
    let total_length = read_u32(data, 0);
    let headers_length = read_u32(data, 4);
    if total_length as usize != data.len() {
        return Err("AWS EventStream frame length does not match its prelude".into());
    }
    if total_length > limits.max_message_bytes
        || headers_length > limits.max_headers_bytes
        || headers_length > total_length.saturating_sub(16)
    {
        return Err("AWS EventStream frame bounds are invalid".into());
    }
    if read_u32(data, 8) != crc32(&data[..8]) {
        return Err("AWS EventStream prelude CRC mismatch".into());
    }
    let message_crc_at = total_length as usize - 4;
    if read_u32(data, message_crc_at) != crc32(&data[..message_crc_at]) {
        return Err("AWS EventStream message CRC mismatch".into());
    }

    let mut headers: BTreeMap<String, HeaderValue> = BTreeMap::new();
    let header_end = 12 + headers_length as usize;
    let mut offset = 12usize;

    // `requireBytes(count)`: the JS checks `offset + count > headerEnd`.
    macro_rules! require_bytes {
        ($count:expr) => {
            if offset + $count > header_end {
                return Err("AWS EventStream header exceeds its declared bounds".into());
            }
        };
    }

    while offset < header_end {
        require_bytes!(1);
        let name_length = data[offset] as usize;
        offset += 1;
        require_bytes!(name_length + 1);
        let name = String::from_utf8_lossy(&data[offset..offset + name_length]).into_owned();
        offset += name_length;
        if headers.contains_key(&name) {
            return Err(format!("AWS EventStream contains duplicate header: {name}"));
        }
        let header_type = data[offset];
        offset += 1;

        let value = match header_type {
            0 => HeaderValue::Bool(false),
            1 => HeaderValue::Bool(true),
            2 => {
                require_bytes!(1);
                let v = data[offset] as i8;
                offset += 1;
                HeaderValue::I8(v)
            }
            3 => {
                require_bytes!(2);
                let v = i16::from_be_bytes([data[offset], data[offset + 1]]);
                offset += 2;
                HeaderValue::I16(v)
            }
            4 => {
                require_bytes!(4);
                let v = i32::from_be_bytes([
                    data[offset],
                    data[offset + 1],
                    data[offset + 2],
                    data[offset + 3],
                ]);
                offset += 4;
                HeaderValue::I32(v)
            }
            5 | 8 => {
                require_bytes!(8);
                offset += 8;
                HeaderValue::Skipped
            }
            6 | 7 => {
                require_bytes!(2);
                let value_length = u16::from_be_bytes([data[offset], data[offset + 1]]) as usize;
                offset += 2;
                require_bytes!(value_length);
                let bytes = data[offset..offset + value_length].to_vec();
                offset += value_length;
                if header_type == 7 {
                    HeaderValue::String(String::from_utf8_lossy(&bytes).into_owned())
                } else {
                    HeaderValue::Bytes(bytes)
                }
            }
            9 => {
                require_bytes!(16);
                offset += 16;
                HeaderValue::Skipped
            }
            other => {
                return Err(format!(
                    "AWS EventStream header {name} has unknown type {other}"
                ));
            }
        };
        if !matches!(value, HeaderValue::Skipped) {
            headers.insert(name, value);
        }
    }

    let payload_start = header_end;
    let payload_end = total_length as usize - 4;
    let payload_bytes = &data[payload_start..payload_end];
    if payload_bytes.is_empty() {
        return Ok(EventFrame {
            headers,
            payload: None,
        });
    }
    let payload_text = String::from_utf8_lossy(payload_bytes);
    if payload_text.trim().is_empty() {
        return Ok(EventFrame {
            headers,
            payload: None,
        });
    }
    match serde_json::from_str::<Value>(&payload_text) {
        Ok(v) => Ok(EventFrame {
            headers,
            payload: Some(v),
        }),
        Err(e) => Err(format!(
            "AWS EventStream payload is not valid JSON ({})",
            json_error_text(&e)
        )),
    }
}

/// V8's parse-error wording, which the JS embeds in the thrown message. serde's
/// own text differs, so only the shape is reproduced; the crosscheck compares
/// the full string only for cases where V8's text is not part of the contract.
fn json_error_text(e: &serde_json::Error) -> String {
    format!("serde: {e}")
}

/// `encodeEventFrame(headers, payload)`.
///
/// Headers are written as type 7 (string) in **map iteration order**, matching
/// `Object.entries` over the caller's object. `BTreeMap` sorts, so callers that
/// need insertion order pass a `Vec` instead — see `encode_event_frame_ordered`.
pub fn encode_event_frame(headers: &[(&str, &str)], payload: Option<&Value>) -> Vec<u8> {
    let mut header_chunks: Vec<Vec<u8>> = Vec::with_capacity(headers.len());
    let mut headers_length = 0usize;
    for (name, value) in headers {
        let name_bytes = name.as_bytes();
        let value_bytes = value.as_bytes();
        let mut chunk = Vec::with_capacity(1 + name_bytes.len() + 1 + 2 + value_bytes.len());
        chunk.push(name_bytes.len() as u8);
        chunk.extend_from_slice(name_bytes);
        chunk.push(7); // string
        chunk.extend_from_slice(&(value_bytes.len() as u16).to_be_bytes());
        chunk.extend_from_slice(value_bytes);
        headers_length += chunk.len();
        header_chunks.push(chunk);
    }

    let payload_bytes: Vec<u8> = match payload {
        // `JSON.stringify` with no indentation; `serde_json` matches key order
        // only when `preserve_order` is on (it is, workspace-wide).
        Some(v) => serde_json::to_vec(v).expect("serialise"),
        None => Vec::new(),
    };
    let total_length = 16 + headers_length + payload_bytes.len();
    let mut frame = vec![0u8; total_length];
    frame[0..4].copy_from_slice(&(total_length as u32).to_be_bytes());
    frame[4..8].copy_from_slice(&(headers_length as u32).to_be_bytes());
    let prelude_crc = crc32(&frame[..8]);
    frame[8..12].copy_from_slice(&prelude_crc.to_be_bytes());

    let mut offset = 12;
    for chunk in &header_chunks {
        frame[offset..offset + chunk.len()].copy_from_slice(chunk);
        offset += chunk.len();
    }
    frame[offset..offset + payload_bytes.len()].copy_from_slice(&payload_bytes);
    let message_crc = crc32(&frame[..total_length - 4]);
    frame[total_length - 4..].copy_from_slice(&message_crc.to_be_bytes());
    frame
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32_vectors() {
        // node: crc32(new Uint8Array(0)) = 0, crc32("abc") = 891568578,
        // crc32([0,1,2,3]) = 2344191507
        assert_eq!(crc32(&[]), 0);
        assert_eq!(crc32(b"abc"), 891_568_578);
        assert_eq!(crc32(&[0, 1, 2, 3]), 2_344_191_507);
    }

    #[test]
    fn encode_matches_js_bytes() {
        // node encodeEventFrame({"a":"b"}, null) -> hex below
        let frame = encode_event_frame(&[("a", "b")], None);
        assert_eq!(
            hex::encode(&frame),
            "000000160000000663e1187e016107000162a5dc6154"
        );
    }

    #[test]
    fn encode_empty_object_matches_js_bytes() {
        let frame = encode_event_frame(&[], Some(&serde_json::json!({})));
        assert_eq!(hex::encode(&frame), "00000012000000007f021b8b7b7d2f9261fa");
    }

    #[test]
    fn round_trip_headers_and_payload() {
        let sorted: Vec<(&str, &str)> = vec![
            (":message-type", "event"),
            ("content-type", "application/json"),
        ];
        let payload = serde_json::json!({"hello": "world"});
        let frame = encode_event_frame(&sorted, Some(&payload));
        let parsed = parse_event_frame(&frame, Limits::default()).unwrap();
        assert_eq!(
            parsed.headers.get("content-type"),
            Some(&HeaderValue::String("application/json".into()))
        );
        assert_eq!(parsed.payload, Some(payload));
    }

    #[test]
    fn malformed_inputs_match_js_messages() {
        assert_eq!(
            parse_event_frame(&[0u8; 8], Limits::default()).unwrap_err(),
            "AWS EventStream frame is shorter than 16 bytes"
        );
        let mut frame = encode_event_frame(&[("a", "b")], None);
        frame[0] = 0xff;
        assert_eq!(
            parse_event_frame(&frame, Limits::default()).unwrap_err(),
            "AWS EventStream frame length does not match its prelude"
        );
        let mut crc_bad = encode_event_frame(&[("a", "b")], None);
        let last = crc_bad.len() - 1;
        crc_bad[last] ^= 0xff;
        assert_eq!(
            parse_event_frame(&crc_bad, Limits::default()).unwrap_err(),
            "AWS EventStream message CRC mismatch"
        );
    }

    #[test]
    fn limits_are_enforced() {
        let frame = encode_event_frame(&[("a", "b")], None);
        let limits = Limits {
            max_message_bytes: 4,
            max_headers_bytes: 128 * 1024,
        };
        assert_eq!(
            parse_event_frame(&frame, limits).unwrap_err(),
            "AWS EventStream frame bounds are invalid"
        );
    }

    #[test]
    fn duplicate_header_is_rejected() {
        // Two type-7 headers with the same name; built by hand so CRCs stay valid.
        let chunk = |name: &str| {
            let nb = name.as_bytes();
            let vb = b"x";
            let mut c = Vec::new();
            c.push(nb.len() as u8);
            c.extend_from_slice(nb);
            c.push(7);
            c.extend_from_slice(&(vb.len() as u16).to_be_bytes());
            c.extend_from_slice(vb);
            c
        };
        let h1 = chunk("a");
        let h2 = chunk("a");
        let headers_length = h1.len() + h2.len();
        let total = 16 + headers_length;
        let mut frame = vec![0u8; total];
        frame[0..4].copy_from_slice(&(total as u32).to_be_bytes());
        frame[4..8].copy_from_slice(&(headers_length as u32).to_be_bytes());
        let prelude_crc = crc32(&frame[..8]);
        frame[8..12].copy_from_slice(&prelude_crc.to_be_bytes());
        frame[12..12 + h1.len()].copy_from_slice(&h1);
        frame[12 + h1.len()..12 + headers_length].copy_from_slice(&h2);
        let crc = crc32(&frame[..total - 4]);
        frame[total - 4..].copy_from_slice(&crc.to_be_bytes());
        assert_eq!(
            parse_event_frame(&frame, Limits::default()).unwrap_err(),
            "AWS EventStream contains duplicate header: a"
        );
    }

    #[test]
    fn unicode_round_trip() {
        let frame = encode_event_frame(
            &[("a", "\u{1F600}")],
            Some(&serde_json::json!({"t": "héllo"})),
        );
        let parsed = parse_event_frame(&frame, Limits::default()).unwrap();
        assert_eq!(
            parsed.headers.get("a"),
            Some(&HeaderValue::String("\u{1F600}".into()))
        );
        assert_eq!(parsed.payload, Some(serde_json::json!({"t": "héllo"})));
    }
}
