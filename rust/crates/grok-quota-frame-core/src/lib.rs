//! Port of `open-sse/services/usage/grokCliQuotaFrame.js`.
//!
//! The whole module is pure: a gRPC-web frame decoder for xAI
//! `GetGrokCreditsConfig`. It takes bytes and returns `{ percentUsed, resetAt }`.
//! Nothing here fetches, caches or reads the clock.
//!
//! | JS | Rust |
//! |---|---|
//! | `probeFrameHeader(buffer, offset)` | [`probe_frame_header`] |
//! | `decodeGrokCreditsFrame(buffer)` | [`decode_grok_credits_frame`] |
//!
//! # Fidelity
//!
//! - **Fail-open.** Every malformed input returns `None` (the source returns
//!   `null`) and never panics.
//! - Varinats are accumulated as **BigInt** and only then narrowed with
//!   `Number(result)`, so a value above 2^53 loses precision exactly as JS does.
//!   A shift past `70n` aborts the read.
//! - `decodeFields` builds a `Map`, so a **repeated field number keeps the last
//!   occurrence**.
//! - `extractUsageRatio` returns `0` for a missing field (proto3 omission), reads
//!   `fixed32` as a little-endian f32 and `fixed64` as a little-endian f64.
//! - `percentUsed` is `Math.min(100, ratio * 100)`.

use js_date_core::iso_from_millis;
use serde_json::{json, Map, Value};

const FIELD_CREDITS_INFO: u32 = 1;
const CREDITS_FIELD_USAGE_RATIO: u32 = 1;
const CREDITS_FIELD_RESET_TIMESTAMP: u32 = 5;
const TIMESTAMP_FIELD_SECONDS: u32 = 1;
const TIMESTAMP_FIELD_NANOS: u32 = 2;

const WIRE_TYPE_VARINT: u8 = 0;
const WIRE_TYPE_FIXED64: u8 = 1;
const WIRE_TYPE_LENGTH_DELIMITED: u8 = 2;
const WIRE_TYPE_FIXED32: u8 = 5;

const GRPC_WEB_TRAILER_FLAG_BIT: u8 = 0x80;
/// `MAX_VARINT_SHIFT_BITS = 70n`.
const MAX_VARINT_SHIFT_BITS: u32 = 70;

/// A decoded frame header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameHeader {
    pub flag: u8,
    pub payload_start: usize,
    pub payload_length: usize,
}

/// `probeFrameHeader(buffer, offset = 0)`.
///
/// The flag must be `0x00`, `0x01`, `0x80` or `0x81`, and the declared length
/// must fit inside the buffer.
pub fn probe_frame_header(buffer: &[u8], offset: usize) -> Option<FrameHeader> {
    if buffer.len().saturating_sub(offset) < 5 {
        return None;
    }
    let flag = buffer[offset];
    if !matches!(flag, 0x00 | 0x01 | 0x80 | 0x81) {
        return None;
    }
    let payload_start = offset + 5;
    let payload_length = u32::from_be_bytes([
        buffer[offset + 1],
        buffer[offset + 2],
        buffer[offset + 3],
        buffer[offset + 4],
    ]) as usize;
    if payload_length > buffer.len() - payload_start {
        return None;
    }
    Some(FrameHeader {
        flag,
        payload_start,
        payload_length,
    })
}

/// `readVarint(buffer, offset)` — `(value, next)`.
fn read_varint(buffer: &[u8], offset: usize) -> Option<(f64, usize)> {
    let mut result: u128 = 0;
    let mut shift: u32 = 0;
    let mut pos = offset;
    loop {
        if pos >= buffer.len() {
            return None;
        }
        let byte = buffer[pos];
        // `result |= BigInt(byte & 0x7f) << shift`; a shift past 70 bits is
        // rejected *after* the byte is consumed, exactly as the loop does.
        if shift < 128 {
            result |= u128::from(byte & 0x7f) << shift;
        }
        pos += 1;
        if byte & 0x80 == 0 {
            break;
        }
        shift += 7;
        if shift > MAX_VARINT_SHIFT_BITS {
            return None;
        }
    }
    // `Number(result)`: a value above 2^53 rounds to the nearest f64.
    Some((result as f64, pos))
}

#[derive(Debug, Clone, PartialEq)]
struct Field {
    wire_type: u8,
    /// The raw bytes for a length-delimited or fixed field.
    bytes: Vec<u8>,
    /// The numeric value for a VARINT field.
    value: f64,
}

/// `decodeFields(buffer)` — a map keyed by field number, **last occurrence
/// wins**.
fn decode_fields(buffer: &[u8]) -> Option<Vec<(u32, Field)>> {
    let mut fields: Vec<(u32, Field)> = Vec::new();
    let mut offset = 0usize;
    while offset < buffer.len() {
        let (field_number, field, next) = read_field(buffer, offset)?;
        if let Some(slot) = fields.iter_mut().find(|(n, _)| *n == field_number) {
            slot.1 = field;
        } else {
            fields.push((field_number, field));
        }
        offset = next;
    }
    Some(fields)
}

fn read_field(buffer: &[u8], offset: usize) -> Option<(u32, Field, usize)> {
    let (tag, mut pos) = read_varint(buffer, offset)?;
    let tag_bits = tag as u64;
    let field_number = (tag_bits >> 3) as u32;
    let wire_type = (tag_bits & 0x7) as u8;
    if field_number == 0 {
        return None;
    }

    match wire_type {
        WIRE_TYPE_VARINT => {
            let (value, next) = read_varint(buffer, pos)?;
            pos = next;
            Some((
                field_number,
                Field {
                    wire_type,
                    bytes: Vec::new(),
                    value,
                },
                pos,
            ))
        }
        WIRE_TYPE_LENGTH_DELIMITED => {
            let (length, body_start) = read_varint(buffer, pos)?;
            if length < 0.0 {
                return None;
            }
            let end = body_start + length as usize;
            if end > buffer.len() {
                return None;
            }
            Some((
                field_number,
                Field {
                    wire_type,
                    bytes: buffer[body_start..end].to_vec(),
                    value: 0.0,
                },
                end,
            ))
        }
        WIRE_TYPE_FIXED64 => read_fixed_width(buffer, pos, 8, WIRE_TYPE_FIXED64)
            .map(|(field, next)| (field_number, field, next)),
        WIRE_TYPE_FIXED32 => read_fixed_width(buffer, pos, 4, WIRE_TYPE_FIXED32)
            .map(|(field, next)| (field_number, field, next)),
        _ => None,
    }
}

fn read_fixed_width(
    buffer: &[u8],
    offset: usize,
    width: usize,
    wire_type: u8,
) -> Option<(Field, usize)> {
    if offset + width > buffer.len() {
        return None;
    }
    Some((
        Field {
            wire_type,
            bytes: buffer[offset..offset + width].to_vec(),
            value: 0.0,
        },
        offset + width,
    ))
}

/// `findDataFramePayload(buffer)` — the first non-trailer frame's payload.
fn find_data_frame_payload(buffer: &[u8]) -> Option<&[u8]> {
    let mut offset = 0usize;
    while offset < buffer.len() {
        let frame = probe_frame_header(buffer, offset)?;
        let frame_end = frame.payload_start + frame.payload_length;
        let is_trailer = (frame.flag & GRPC_WEB_TRAILER_FLAG_BIT) != 0;
        if !is_trailer {
            return Some(&buffer[frame.payload_start..frame_end]);
        }
        offset = frame_end;
    }
    None
}

fn get(fields: &[(u32, Field)], number: u32) -> Option<&Field> {
    fields.iter().find(|(n, _)| *n == number).map(|(_, f)| f)
}

/// `extractUsageRatio(field)`.
///
/// A missing field is `0` (proto3 omission = 0% used); an unexpected wire type
/// is `None` (the source's `null`).
fn extract_usage_ratio(field: Option<&Field>) -> Option<f64> {
    let Some(field) = field else {
        return Some(0.0);
    };
    match field.wire_type {
        WIRE_TYPE_FIXED32 => Some(f32::from_le_bytes(field.bytes[..4].try_into().ok()?) as f64),
        WIRE_TYPE_FIXED64 => Some(f64::from_le_bytes(field.bytes[..8].try_into().ok()?)),
        _ => None,
    }
}

/// `extractResetAt(field)` — `Timestamp{seconds, nanos}` as an ISO string.
fn extract_reset_at(field: Option<&Field>) -> Option<String> {
    let field = field?;
    if field.wire_type != WIRE_TYPE_LENGTH_DELIMITED {
        return None;
    }
    let timestamp_fields = decode_fields(&field.bytes)?;
    let seconds = get(&timestamp_fields, TIMESTAMP_FIELD_SECONDS)
        .filter(|f| f.wire_type == WIRE_TYPE_VARINT)
        .map(|f| f.value)
        .unwrap_or(0.0);
    let nanos = get(&timestamp_fields, TIMESTAMP_FIELD_NANOS)
        .filter(|f| f.wire_type == WIRE_TYPE_VARINT)
        .map(|f| f.value)
        .unwrap_or(0.0);

    let millis = seconds * 1000.0 + (nanos / 1_000_000.0 + 0.5).floor();
    iso_from_millis(millis)
}

/// `decodeGrokCreditsFrame(buffer)`.
///
/// Returns `{ percentUsed, resetAt }`, or `None` for an empty, malformed or
/// unusable buffer. A framed response (first bytes are a valid frame) is walked
/// to its first data frame; otherwise the whole buffer is treated as a raw
/// protobuf payload.
pub fn decode_grok_credits_frame(buffer: &[u8]) -> Option<Value> {
    if buffer.is_empty() {
        return None;
    }
    let framed = probe_frame_header(buffer, 0).is_some();
    let payload: &[u8] = if framed {
        find_data_frame_payload(buffer)?
    } else {
        buffer
    };

    let top_level = decode_fields(payload)?;
    let credits_field = get(&top_level, FIELD_CREDITS_INFO)?;
    if credits_field.wire_type != WIRE_TYPE_LENGTH_DELIMITED {
        return None;
    }
    let credits_info = decode_fields(&credits_field.bytes)?;

    let usage_ratio = extract_usage_ratio(get(&credits_info, CREDITS_FIELD_USAGE_RATIO))?;
    if !usage_ratio.is_finite() || usage_ratio < 0.0 {
        return None;
    }

    let percent_used = (usage_ratio * 100.0).min(100.0);
    let reset_at = extract_reset_at(get(&credits_info, CREDITS_FIELD_RESET_TIMESTAMP));

    let mut out = Map::new();
    out.insert("percentUsed".into(), json!(percent_used));
    out.insert(
        "resetAt".into(),
        reset_at.map(Value::String).unwrap_or(Value::Null),
    );
    Some(Value::Object(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `tag(field, wire)` as varint bytes.
    fn varint(mut value: u64) -> Vec<u8> {
        let mut out = Vec::new();
        while value >= 0x80 {
            out.push(((value & 0x7f) as u8) | 0x80);
            value >>= 7;
        }
        out.push(value as u8);
        out
    }

    fn tag(field: u32, wire: u8) -> Vec<u8> {
        varint((u64::from(field) << 3) | u64::from(wire))
    }

    fn len_field(field: u32, bytes: &[u8]) -> Vec<u8> {
        let mut out = tag(field, WIRE_TYPE_LENGTH_DELIMITED);
        out.extend(varint(bytes.len() as u64));
        out.extend_from_slice(bytes);
        out
    }

    fn varint_field(field: u32, value: u64) -> Vec<u8> {
        let mut out = tag(field, WIRE_TYPE_VARINT);
        out.extend(varint(value));
        out
    }

    fn fixed32_field(field: u32, value: f32) -> Vec<u8> {
        let mut out = tag(field, WIRE_TYPE_FIXED32);
        out.extend_from_slice(&value.to_le_bytes());
        out
    }

    fn frame_data(payload: &[u8]) -> Vec<u8> {
        let mut out = vec![0x00];
        out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        out.extend_from_slice(payload);
        out
    }

    fn trailer() -> Vec<u8> {
        let mut out = vec![0x80];
        out.extend_from_slice(&0u32.to_be_bytes());
        out
    }

    fn credits_info(ratio: Option<f32>, seconds: u64, nanos: u64) -> Vec<u8> {
        let mut out = ratio
            .map(|r| fixed32_field(CREDITS_FIELD_USAGE_RATIO, r))
            .unwrap_or_default();
        let mut ts = varint_field(TIMESTAMP_FIELD_SECONDS, seconds);
        ts.extend(varint_field(TIMESTAMP_FIELD_NANOS, nanos));
        out.extend(len_field(CREDITS_FIELD_RESET_TIMESTAMP, &ts));
        out
    }

    #[test]
    fn decodes_a_framed_response_with_a_trailer() {
        let info = credits_info(Some(1.0), 1_784_825_940, 867_850_000);
        let payload = len_field(FIELD_CREDITS_INFO, &info);
        let mut buffer = frame_data(&payload);
        buffer.extend(trailer());
        let out = decode_grok_credits_frame(&buffer).unwrap();
        assert_eq!(out["percentUsed"], json!(100.0));
        assert_eq!(out["resetAt"], json!("2026-07-23T16:59:00.868Z"));
    }

    #[test]
    fn the_trailer_is_ignored_when_it_follows_the_data_frame() {
        let info = credits_info(Some(0.5), 1_784_825_940, 0);
        let payload = len_field(FIELD_CREDITS_INFO, &info);
        let without = frame_data(&payload);
        let mut with = without.clone();
        with.extend(trailer());
        assert_eq!(
            decode_grok_credits_frame(&without).unwrap(),
            decode_grok_credits_frame(&with).unwrap()
        );
        assert_eq!(
            decode_grok_credits_frame(&without).unwrap()["percentUsed"],
            json!(50.0)
        );
    }

    #[test]
    fn an_unframed_payload_decodes_directly() {
        let info = credits_info(Some(0.75), 1_784_825_940, 867_850_000);
        let payload = len_field(FIELD_CREDITS_INFO, &info);
        assert!(probe_frame_header(&payload, 0).is_none());
        let out = decode_grok_credits_frame(&payload).unwrap();
        assert!((out["percentUsed"].as_f64().unwrap() - 75.0).abs() < 1e-4);
    }

    #[test]
    fn the_percentage_is_capped_at_100() {
        let info = credits_info(Some(3.0), 0, 0);
        let payload = len_field(FIELD_CREDITS_INFO, &info);
        assert_eq!(
            decode_grok_credits_frame(&payload).unwrap()["percentUsed"],
            json!(100.0)
        );
    }

    #[test]
    fn a_missing_ratio_reads_as_zero() {
        // No field 1 at all inside the credits info: proto3 omission is 0%.
        let mut info = varint_field(TIMESTAMP_FIELD_SECONDS, 0);
        info.extend(varint_field(TIMESTAMP_FIELD_NANOS, 0));
        let mut wrapped = len_field(CREDITS_FIELD_RESET_TIMESTAMP, &info);
        let ts = wrapped.clone();
        wrapped.clear();
        wrapped.extend(len_field(CREDITS_FIELD_RESET_TIMESTAMP, &ts));
        let payload = len_field(FIELD_CREDITS_INFO, &wrapped);
        let out = decode_grok_credits_frame(&payload).unwrap();
        assert_eq!(out["percentUsed"], json!(0.0));
    }

    #[test]
    fn every_malformed_input_is_null_not_a_panic() {
        assert!(decode_grok_credits_frame(&[]).is_none());
        // A frame whose declared length runs past the buffer.
        assert!(decode_grok_credits_frame(&[0x00, 0x00, 0x00, 0x01, 0x00]).is_none());
        // No credits-info field.
        assert!(decode_grok_credits_frame(&varint_field(2, 1)).is_none());
        // A ratio that is neither fixed32 nor fixed64.
        let info = varint_field(CREDITS_FIELD_USAGE_RATIO, 1);
        let payload = len_field(FIELD_CREDITS_INFO, &info);
        assert!(decode_grok_credits_frame(&payload).is_none());
        // A negative ratio.
        let info = fixed32_field(CREDITS_FIELD_USAGE_RATIO, -1.0);
        assert!(decode_grok_credits_frame(&len_field(FIELD_CREDITS_INFO, &info)).is_none());
        // A truncated varint.
        assert!(decode_grok_credits_frame(&[0x08, 0x80]).is_none());
    }

    #[test]
    fn a_repeated_field_number_keeps_the_last_value() {
        // Two ratio fields; the map keeps the second (0.25).
        let mut info = fixed32_field(CREDITS_FIELD_USAGE_RATIO, 0.5);
        info.extend(fixed32_field(CREDITS_FIELD_USAGE_RATIO, 0.25));
        let payload = len_field(FIELD_CREDITS_INFO, &info);
        let out = decode_grok_credits_frame(&payload).unwrap();
        assert_eq!(out["percentUsed"], json!(25.0));
    }
}
