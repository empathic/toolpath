//! Minimal protobuf wire-format reader and writer for Antigravity BLOBs.
//!
//! Covers the wire types Antigravity uses: varints (wire type 0) and
//! length-delimited bytes/strings/embedded messages/packed varints (wire type 2).
//! Fixed-width fields (wire types 1 and 5) are skipped on read; deprecated
//! groups (wire types 3 and 4) are rejected.

use crate::error::{AntigravityError, Result};
use chrono::{DateTime, TimeZone, Utc};

/// Append `n` as a base-128 varint.
pub fn put_varint(out: &mut Vec<u8>, mut n: u64) {
    loop {
        let b = (n & 0x7f) as u8;
        n >>= 7;
        if n == 0 {
            out.push(b);
            return;
        }
        out.push(b | 0x80);
    }
}

/// Append a varint field (wire type 0).
pub fn put_varint_field(out: &mut Vec<u8>, field: u32, value: u64) {
    put_varint(out, u64::from(field) << 3);
    put_varint(out, value);
}

/// Append a length-delimited field (wire type 2): bytes, string, or embedded message.
pub fn put_bytes(out: &mut Vec<u8>, field: u32, data: &[u8]) {
    put_varint(out, (u64::from(field) << 3) | 2);
    put_varint(out, data.len() as u64);
    out.extend_from_slice(data);
}

/// Append a UTF-8 string field (wire type 2).
pub fn put_string(out: &mut Vec<u8>, field: u32, value: &str) {
    put_bytes(out, field, value.as_bytes());
}

/// Append a packed repeated varint field (wire type 2).
pub fn put_packed_varints(out: &mut Vec<u8>, field: u32, values: &[u64]) {
    if values.is_empty() {
        return;
    }
    let mut inner = Vec::with_capacity(values.len() * 2);
    for &v in values {
        put_varint(&mut inner, v);
    }
    put_bytes(out, field, &inner);
}

/// Encode a `google.protobuf.Timestamp` (`{1: seconds, 2: nanos}`).
pub fn encode_timestamp(dt: DateTime<Utc>) -> Vec<u8> {
    let mut out = Vec::with_capacity(16);
    let secs = dt.timestamp();
    if secs != 0 {
        put_varint_field(&mut out, 1, secs as u64);
    }
    let nanos = dt.timestamp_subsec_nanos();
    if nanos != 0 {
        put_varint_field(&mut out, 2, u64::from(nanos));
    }
    out
}

/// A field decoded from the protobuf wire format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
}

/// Decode every field of one protobuf message in wire order.
pub fn fields(mut buf: &[u8]) -> Result<Vec<(u32, Value<'_>)>> {
    let mut out = Vec::new();
    while !buf.is_empty() {
        let key = take_varint(&mut buf)?;
        let field = u32::try_from(key >> 3).map_err(|_| malformed("field number"))?;
        match key & 7 {
            0 => out.push((field, Value::Varint(take_varint(&mut buf)?))),
            1 => buf = buf.get(8..).ok_or_else(|| malformed("fixed64"))?,
            2 => {
                let len =
                    usize::try_from(take_varint(&mut buf)?).map_err(|_| malformed("length"))?;
                let data = buf.get(..len).ok_or_else(|| malformed("length"))?;
                out.push((field, Value::Bytes(data)));
                buf = &buf[len..];
            }
            5 => buf = buf.get(4..).ok_or_else(|| malformed("fixed32"))?,
            t => return Err(malformed(&format!("wire type {t}"))),
        }
    }
    Ok(out)
}

/// Last varint value for `field` (proto3 last-value-wins semantics).
pub fn last_varint(msg: &[(u32, Value<'_>)], field: u32) -> Option<u64> {
    msg.iter().rev().find_map(|(f, v)| match v {
        Value::Varint(n) if *f == field => Some(*n),
        _ => None,
    })
}

/// Every length-delimited value for `field`, in wire order.
pub fn repeated_bytes<'a>(msg: &[(u32, Value<'a>)], field: u32) -> Vec<&'a [u8]> {
    msg.iter()
        .filter_map(|(f, v)| match v {
            Value::Bytes(b) if *f == field => Some(*b),
            _ => None,
        })
        .collect()
}

/// Last length-delimited value for `field`.
pub fn last_bytes<'a>(msg: &[(u32, Value<'a>)], field: u32) -> Option<&'a [u8]> {
    msg.iter().rev().find_map(|(f, v)| match v {
        Value::Bytes(b) if *f == field => Some(*b),
        _ => None,
    })
}

/// Last UTF-8 string value for `field` (lossy UTF-8 fallback if invalid).
pub fn last_str(msg: &[(u32, Value<'_>)], field: u32) -> Option<String> {
    last_bytes(msg, field).map(|b| String::from_utf8_lossy(b).into_owned())
}

/// Every UTF-8 string value for `field`, in wire order.
pub fn repeated_str(msg: &[(u32, Value<'_>)], field: u32) -> Vec<String> {
    repeated_bytes(msg, field)
        .into_iter()
        .map(|b| String::from_utf8_lossy(b).into_owned())
        .collect()
}

/// Decode a packed repeated varint buffer.
pub fn decode_packed_varints(mut buf: &[u8]) -> Result<Vec<u64>> {
    let mut out = Vec::new();
    while !buf.is_empty() {
        out.push(take_varint(&mut buf)?);
    }
    Ok(out)
}

/// Decode a `google.protobuf.Timestamp` message (`{1: seconds, 2: nanos}`).
pub fn decode_timestamp(buf: &[u8]) -> Result<Option<DateTime<Utc>>> {
    let f = fields(buf)?;
    let Some(secs_raw) = last_varint(&f, 1) else {
        return Ok(None);
    };
    let secs = secs_raw as i64;
    let nanos = last_varint(&f, 2).unwrap_or(0) as u32;
    Ok(Utc.timestamp_opt(secs, nanos).single())
}

fn take_varint(buf: &mut &[u8]) -> Result<u64> {
    let mut n = 0u64;
    for shift in (0..64).step_by(7) {
        let (&b, rest) = buf.split_first().ok_or_else(|| malformed("varint"))?;
        *buf = rest;
        n |= u64::from(b & 0x7f) << shift;
        if b & 0x80 == 0 {
            return Ok(n);
        }
    }
    Err(malformed("varint"))
}

fn malformed(detail: &str) -> AntigravityError {
    AntigravityError::MalformedPayload {
        what: "protobuf".into(),
        detail: format!("truncated or invalid {detail}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varints_round_trip() {
        for n in [0u64, 1, 127, 128, 300, 16_383, 16_384, u64::MAX] {
            let mut buf = Vec::new();
            put_varint(&mut buf, n);
            let mut s = buf.as_slice();
            assert_eq!(take_varint(&mut s).unwrap(), n);
            assert!(s.is_empty());
        }
    }

    #[test]
    fn fields_and_packed_varints_round_trip() {
        let mut buf = Vec::new();
        put_varint_field(&mut buf, 1, 15);
        put_string(&mut buf, 2, "hello");
        put_packed_varints(&mut buf, 3, &[0, 4, 128]);
        put_string(&mut buf, 2, "world");

        let f = fields(&buf).unwrap();
        assert_eq!(last_varint(&f, 1), Some(15));
        assert_eq!(last_str(&f, 2).as_deref(), Some("world"));
        assert_eq!(repeated_str(&f, 2), vec!["hello", "world"]);
        let packed = decode_packed_varints(last_bytes(&f, 3).unwrap()).unwrap();
        assert_eq!(packed, vec![0, 4, 128]);
    }

    #[test]
    fn timestamp_round_trip() {
        let dt = Utc.with_ymd_and_hms(2026, 11, 28, 12, 34, 56).unwrap();
        let encoded = encode_timestamp(dt);
        let decoded = decode_timestamp(&encoded).unwrap().unwrap();
        assert_eq!(decoded, dt);
    }

    #[test]
    fn truncated_input_errors() {
        let mut buf = Vec::new();
        put_string(&mut buf, 1, "hello");
        assert!(fields(&buf[..buf.len() - 1]).is_err());
        assert!(fields(&[0x80]).is_err());
    }
}
