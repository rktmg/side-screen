//! Conversion traits and field helpers shared by every crate that stores or
//! transmits JSON.

use crate::Value;
use std::fmt;

/// A required field is missing or has the wrong type or value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SchemaError(pub &'static str);

impl fmt::Display for SchemaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid or missing field `{}`", self.0)
    }
}

impl std::error::Error for SchemaError {}

/// Convert a value into JSON.
pub trait ToJson {
    fn to_json(&self) -> Value;
}

/// Build a value from parsed JSON.
pub trait FromJson: Sized {
    fn from_json(v: &Value) -> Result<Self, SchemaError>;
}

/// Look up a required object member.
pub fn required<'a>(v: &'a Value, key: &'static str) -> Result<&'a Value, SchemaError> {
    v.get(key).ok_or(SchemaError(key))
}

pub fn required_str(v: &Value, key: &'static str) -> Result<String, SchemaError> {
    required(v, key)?
        .as_str()
        .map(str::to_owned)
        .ok_or(SchemaError(key))
}

pub fn required_bool(v: &Value, key: &'static str) -> Result<bool, SchemaError> {
    required(v, key)?.as_bool().ok_or(SchemaError(key))
}

pub fn required_f64(v: &Value, key: &'static str) -> Result<f64, SchemaError> {
    required(v, key)?.as_f64().ok_or(SchemaError(key))
}

/// Required non-negative integer that must fit in `T`.
pub fn required_uint<T: TryFrom<u64>>(v: &Value, key: &'static str) -> Result<T, SchemaError> {
    let n = required(v, key)?.as_u64().ok_or(SchemaError(key))?;
    T::try_from(n).map_err(|_| SchemaError(key))
}

/// Required hex string, decoded to bytes.
pub fn required_hex(v: &Value, key: &'static str) -> Result<Vec<u8>, SchemaError> {
    let text = required(v, key)?.as_str().ok_or(SchemaError(key))?;
    hex_decode(text).ok_or(SchemaError(key))
}

/// Lowercase hex encoding.
pub fn hex_encode(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(char::from(DIGITS[usize::from(b >> 4)]));
        out.push(char::from(DIGITS[usize::from(b & 0x0f)]));
    }
    out
}

/// Decode hex in either case. `None` for odd length or non-hex characters.
pub fn hex_decode(s: &str) -> Option<Vec<u8>> {
    fn nibble(c: u8) -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        }
    }
    let b = s.as_bytes();
    if !b.len().is_multiple_of(2) {
        return None;
    }
    b.chunks_exact(2)
        .map(|p| Some((nibble(p[0])? << 4) | nibble(p[1])?))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_roundtrip_and_rejects() {
        assert_eq!(hex_encode(&[0x00, 0xab, 0xff]), "00abff");
        assert_eq!(hex_decode("00ABff"), Some(vec![0x00, 0xab, 0xff]));
        assert_eq!(hex_decode("abc"), None);
        assert_eq!(hex_decode("zz"), None);
    }

    #[test]
    fn required_helpers_report_field_name() {
        let v = crate::parse(br#"{"n":5,"s":"x","b":true,"h":"0a"}"#).unwrap();
        assert_eq!(required_uint::<u16>(&v, "n"), Ok(5));
        assert_eq!(required_str(&v, "s").unwrap(), "x");
        assert_eq!(required_bool(&v, "b"), Ok(true));
        assert_eq!(required_hex(&v, "h"), Ok(vec![0x0a]));
        assert_eq!(required_str(&v, "missing"), Err(SchemaError("missing")));
        assert_eq!(required_uint::<u8>(&v, "n").map(|x| x + 1), Ok(6));
        assert_eq!(required_uint::<u8>(&crate::parse(br#"{"n":300}"#).unwrap(), "n"), Err(SchemaError("n")));
    }
}
