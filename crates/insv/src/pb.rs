//! Schema-less protobuf wire-format reader, enough for the metadata record.

use crate::{Result, bad};

#[derive(Debug, Clone, Copy)]
pub enum Value<'a> {
    Varint(u64),
    Fixed64(u64),
    Fixed32(u32),
    Bytes(&'a [u8]),
}

impl<'a> Value<'a> {
    pub fn as_u64(&self) -> Option<u64> {
        match *self {
            Value::Varint(v) | Value::Fixed64(v) => Some(v),
            Value::Fixed32(v) => Some(v as u64),
            Value::Bytes(_) => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match *self {
            Value::Fixed64(v) => Some(f64::from_bits(v)),
            Value::Fixed32(v) => Some(f32::from_bits(v) as f64),
            _ => None,
        }
    }

    pub fn as_bytes(&self) -> Option<&'a [u8]> {
        match *self {
            Value::Bytes(b) => Some(b),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&'a str> {
        self.as_bytes().and_then(|b| std::str::from_utf8(b).ok())
    }
}

fn varint(b: &[u8], i: &mut usize) -> Result<u64> {
    let mut v = 0u64;
    for shift in (0..64).step_by(7) {
        let Some(&c) = b.get(*i) else { return bad("truncated varint") };
        *i += 1;
        v |= ((c & 0x7f) as u64) << shift;
        if c < 0x80 {
            return Ok(v);
        }
    }
    bad("varint too long")
}

/// Decodes one message level into `(field number, value)` pairs, in order.
pub fn fields(b: &[u8]) -> Result<Vec<(u32, Value<'_>)>> {
    Ok(fields_raw(b)?.into_iter().map(|(f, v, _)| (f, v)).collect())
}

/// A new value for a field in [`rewrite`].
pub enum Replacement {
    Varint(u64),
    Fixed64(u64),
    Bytes(Vec<u8>),
}

/// Re-encodes a message, replacing fields for which `patch` returns a value
/// and copying all others byte for byte.
pub fn rewrite(b: &[u8], mut patch: impl FnMut(u32, Value<'_>) -> Option<Replacement>) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(b.len() + 16);
    for (field, value, raw) in fields_raw(b)? {
        match patch(field, value) {
            None => out.extend_from_slice(raw),
            Some(Replacement::Varint(v)) => {
                put_varint(&mut out, (field as u64) << 3);
                put_varint(&mut out, v);
            }
            Some(Replacement::Fixed64(v)) => {
                put_varint(&mut out, (field as u64) << 3 | 1);
                out.extend_from_slice(&v.to_le_bytes());
            }
            Some(Replacement::Bytes(d)) => {
                put_varint(&mut out, (field as u64) << 3 | 2);
                put_varint(&mut out, d.len() as u64);
                out.extend_from_slice(&d);
            }
        }
    }
    Ok(out)
}

fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push(v as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// Like [`fields`], plus each field's raw encoded bytes (key included).
fn fields_raw(b: &[u8]) -> Result<Vec<(u32, Value<'_>, &[u8])>> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let start = i;
        let key = varint(b, &mut i)?;
        let field = (key >> 3) as u32;
        let take = |i: &mut usize, n: usize| -> Result<&[u8]> {
            let Some(s) = b.get(*i..*i + n) else { return bad("truncated field") };
            *i += n;
            Ok(s)
        };
        let value = match key & 7 {
            0 => Value::Varint(varint(b, &mut i)?),
            1 => Value::Fixed64(u64::from_le_bytes(take(&mut i, 8)?.try_into().unwrap())),
            2 => {
                let n = varint(b, &mut i)? as usize;
                Value::Bytes(take(&mut i, n)?)
            }
            5 => Value::Fixed32(u32::from_le_bytes(take(&mut i, 4)?.try_into().unwrap())),
            t => return bad(format!("unsupported protobuf wire type {t}")),
        };
        out.push((field, value, &b[start..i]));
    }
    Ok(out)
}

pub fn get<'a>(fields: &[(u32, Value<'a>)], field: u32) -> Option<Value<'a>> {
    fields.iter().find(|(f, _)| *f == field).map(|(_, v)| *v)
}
