//! Port of the **decode** half of `open-sse/utils/cursorProtobuf.js`.
//!
//! | JS | Rust |
//! |---|---|
//! | `decodeVarint(buffer, offset)` | [`decode_varint`] |
//! | `decodeField(buffer, offset)` | [`decode_field`] |
//! | `decodeMessage(data)` | [`decode_message`] |
//!
//! Only decoding is ported; every `encode*` in that module stays behind until a
//! caller needs it (Cursor chat is transport-bound).
//!
//! # Parity notes
//!
//! - `decodeVarint` returns `[result, pos]` and **never** reports truncation: a
//!   buffer ending mid-varint yields whatever accumulated. It also relies on JS
//!   bitwise operators, which coerce to 32-bit — a tag beyond 2^31 wraps. That
//!   cannot occur for protobuf field numbers, so both agree in practice; the
//!   wrapping is reproduced only where it is observable (see `decode_varint`).
//! - `decodeField` on an unknown wire type yields `value: null` but still
//!   advances by whatever `decodeVarint` consumed, so the caller's loop can spin
//!   on the same offset only if the varint itself consumed nothing.
//! - `decodeMessage` stops at the first `fieldNum === null`.

/// `WIRE_TYPE`.
pub const WIRE_TYPE_VARINT: u8 = 0;
pub const WIRE_TYPE_FIXED64: u8 = 1;
pub const WIRE_TYPE_LEN: u8 = 2;
pub const WIRE_TYPE_FIXED32: u8 = 5;

/// One decoded field record — the `{ wireType, value }` the source stores.
#[derive(Debug, Clone, PartialEq)]
pub struct FieldValue {
    pub wire_type: u8,
    /// `None` is the source's `null` (an unknown wire type, or a fixed slice
    /// that ran past the end and became `undefined`).
    pub value: Option<Vec<u8>>,
    /// True when the value came from a VARINT rather than a byte slice.
    pub is_varint: bool,
    /// The VARINT value, when there is one.
    number: Option<u64>,
}

impl FieldValue {
    /// The `value` as a number, for a VARINT field.
    pub fn as_u64(&self) -> Option<u64> {
        if self.is_varint {
            self.number
        } else {
            None
        }
    }

    /// The raw bytes, for a length-delimited or fixed field.
    pub fn bytes(&self) -> Option<&[u8]> {
        self.value.as_deref()
    }
}

/// `decodeVarint(buffer, offset)` — `(value, next_position)`.
///
/// The accumulation is `u32`-wrapped exactly like JS `|=` on a 32-bit operand,
/// which is what a protobuf tag and length fit in.
pub fn decode_varint(buffer: &[u8], offset: usize) -> (u32, usize) {
    let mut result: u32 = 0;
    let mut shift: u32 = 0;
    let mut pos = offset;
    while pos < buffer.len() {
        let byte = buffer[pos];
        result |= u32::from(byte & 0x7f).wrapping_shl(shift);
        pos += 1;
        if byte & 0x80 == 0 {
            break;
        }
        shift += 7;
    }
    (result, pos)
}

/// `decodeField(buffer, offset)` — `(fieldNum, wireType, value, next_position)`.
///
/// `field_num` is `None` at or past the end, matching the source's early return.
pub fn decode_field(buffer: &[u8], offset: usize) -> (Option<u32>, Option<u8>, FieldValue, usize) {
    if offset >= buffer.len() {
        return (
            None,
            None,
            FieldValue {
                wire_type: 0,
                value: None,
                is_varint: false,
                number: None,
            },
            offset,
        );
    }

    let (tag, mut pos) = decode_varint(buffer, offset);
    let field_num = tag >> 3;
    let wire_type = (tag & 0x07) as u8;

    let mut field = FieldValue {
        wire_type,
        value: None,
        is_varint: false,
        number: None,
    };

    match wire_type {
        WIRE_TYPE_VARINT => {
            let (value, next) = decode_varint(buffer, pos);
            field.number = Some(u64::from(value));
            field.is_varint = true;
            pos = next;
        }
        WIRE_TYPE_LEN => {
            let (length, start) = decode_varint(buffer, pos);
            let end = start + length as usize;
            // `buffer.slice(pos2, pos2 + length)` — a slice past the end is
            // simply shorter, never an error.
            field.value = Some(buffer[start.min(buffer.len())..end.min(buffer.len())].to_vec());
            pos = end;
        }
        WIRE_TYPE_FIXED64 => {
            let end = pos + 8;
            field.value = Some(buffer[pos.min(buffer.len())..end.min(buffer.len())].to_vec());
            pos = end;
        }
        WIRE_TYPE_FIXED32 => {
            let end = pos + 4;
            field.value = Some(buffer[pos.min(buffer.len())..end.min(buffer.len())].to_vec());
            pos = end;
        }
        _ => {
            field.value = None;
        }
    }

    (Some(field_num), Some(wire_type), field, pos)
}

/// `decodeMessage(data)` — `fieldNum → [records]`.
///
/// Returned as an ordered `Vec` so the caller sees the same field order the JS
/// `Map` would hold, and duplicate field numbers keep every record.
pub fn decode_message(data: &[u8]) -> Vec<(u32, Vec<FieldValue>)> {
    let mut fields: Vec<(u32, Vec<FieldValue>)> = Vec::new();
    let mut pos = 0;
    while pos < data.len() {
        let (field_num, _wire_type, value, next) = decode_field(data, pos);
        let Some(field_num) = field_num else { break };
        match fields.iter_mut().find(|(number, _)| *number == field_num) {
            Some((_, records)) => records.push(value),
            None => fields.push((field_num, vec![value])),
        }
        pos = next;
    }
    fields
}

/// The first record of a field, or `None` — `fields.get(n)?.[0]`.
pub fn first_record(fields: &[(u32, Vec<FieldValue>)], field_number: u32) -> Option<&FieldValue> {
    fields
        .iter()
        .find(|(number, _)| *number == field_number)
        .and_then(|(_, records)| records.first())
}

/// Every record of a field, or an empty slice.
pub fn records(fields: &[(u32, Vec<FieldValue>)], field_number: u32) -> &[FieldValue] {
    fields
        .iter()
        .find(|(number, _)| *number == field_number)
        .map(|(_, records)| records.as_slice())
        .unwrap_or(&[])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_varint_round_trips_small_values() {
        assert_eq!(decode_varint(&[0x00], 0), (0, 1));
        assert_eq!(decode_varint(&[0x01], 0), (1, 1));
        assert_eq!(decode_varint(&[0x7f], 0), (127, 1));
        // 128 = 0x80 0x01
        assert_eq!(decode_varint(&[0x80, 0x01], 0), (128, 2));
        assert_eq!(decode_varint(&[0xac, 0x02], 0), (300, 2));
    }

    #[test]
    fn a_truncated_varint_returns_what_accumulated() {
        // The source never reports truncation.
        assert_eq!(decode_varint(&[0x80], 0), (0, 1));
    }

    #[test]
    fn a_length_delimited_field_yields_its_bytes() {
        // field 1, wire type 2, length 3, "abc"
        let data = [0x0a, 0x03, b'a', b'b', b'c'];
        let (number, wire, value, pos) = decode_field(&data, 0);
        assert_eq!(number, Some(1));
        assert_eq!(wire, Some(2));
        assert_eq!(value.bytes(), Some(&b"abc"[..]));
        assert_eq!(pos, 5);
    }

    #[test]
    fn a_length_past_the_end_is_truncated_not_an_error() {
        let data = [0x0a, 0x09, b'a', b'b'];
        let (_, _, value, pos) = decode_field(&data, 0);
        assert_eq!(value.bytes(), Some(&b"ab"[..]));
        // `pos` still advances by the declared length, like the source.
        assert_eq!(pos, 11);
    }

    #[test]
    fn a_varint_field_carries_a_number() {
        // field 5, wire type 0, value 1
        let data = [0x28, 0x01];
        let (number, wire, value, _) = decode_field(&data, 0);
        assert_eq!(number, Some(5));
        assert_eq!(wire, Some(0));
        assert_eq!(value.as_u64(), Some(1));
        assert_eq!(value.bytes(), None);
    }

    #[test]
    fn fixed_width_fields_slice_their_width() {
        let data = [0x09, 1, 2, 3, 4, 5, 6, 7, 8];
        let (_, wire, value, pos) = decode_field(&data, 0);
        assert_eq!(wire, Some(1));
        assert_eq!(value.bytes().map(<[u8]>::len), Some(8));
        assert_eq!(pos, 9);

        let data = [0x0d, 1, 2, 3, 4];
        let (_, wire, value, pos) = decode_field(&data, 0);
        assert_eq!(wire, Some(5));
        assert_eq!(value.bytes().map(<[u8]>::len), Some(4));
        assert_eq!(pos, 5);
    }

    #[test]
    fn an_offset_past_the_end_reports_no_field() {
        let (number, wire, _, pos) = decode_field(&[1, 2], 5);
        assert_eq!(number, None);
        assert_eq!(wire, None);
        assert_eq!(pos, 5);
    }

    #[test]
    fn a_message_collects_repeated_fields_in_order() {
        // field 1 "a", field 1 "b", field 2 varint 7
        let data = [0x0a, 0x01, b'a', 0x0a, 0x01, b'b', 0x10, 0x07];
        let fields = decode_message(&data);
        assert_eq!(fields.len(), 2);
        assert_eq!(records(&fields, 1).len(), 2);
        assert_eq!(records(&fields, 1)[0].bytes(), Some(&b"a"[..]));
        assert_eq!(records(&fields, 1)[1].bytes(), Some(&b"b"[..]));
        assert_eq!(
            first_record(&fields, 2).and_then(FieldValue::as_u64),
            Some(7)
        );
    }

    #[test]
    fn an_empty_message_has_no_fields() {
        assert!(decode_message(&[]).is_empty());
    }
}
