//! Zero-dependency JSON (RFC 8259) value type, parser and serializer.
//!
//! Hostile-input limits: nesting depth at most [`MAX_DEPTH`], at most
//! [`MAX_OBJECT_MEMBERS`] members per object, duplicate keys rejected,
//! non-finite numbers rejected in both directions.

#![forbid(unsafe_code)]

use std::fmt;

mod model;
pub use model::*;

pub const MAX_DEPTH: usize = 64;
pub const MAX_OBJECT_MEMBERS: usize = 512;

/// A JSON value. Objects keep insertion order.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Array(Vec<Value>),
    Object(Vec<(String, Value)>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    UnexpectedEnd,
    UnexpectedByte(u8),
    InvalidNumber,
    NonFiniteNumber,
    InvalidEscape,
    InvalidUnicode,
    UnpairedSurrogate,
    ControlCharInString,
    InvalidUtf8,
    TrailingCharacters,
    DepthExceeded,
    DuplicateKey,
    TooManyMembers,
}

/// Parse or encode error. For encode errors `offset` is 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Error {
    pub offset: usize,
    pub kind: ErrorKind,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "JSON {:?} at byte {}", self.kind, self.offset)
    }
}

impl std::error::Error for Error {}

// ── Value helpers ─────────────────────────────────────────────────────────

impl Value {
    /// Build an object from `(key, value)` pairs, keeping their order.
    pub fn object(members: Vec<(&str, Value)>) -> Value {
        Value::Object(members.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
    }

    /// Store an `f32` as the shortest decimal that round-trips at f32
    /// precision, so `0.1f32` serializes as `0.1`.
    pub fn from_f32(x: f32) -> Value {
        Value::Number(x.to_string().parse::<f64>().unwrap_or(x as f64))
    }

    /// Object member lookup. `None` for non-objects and missing keys.
    pub fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Object(members) => members
                .iter()
                .find(|(k, _)| k.as_str() == key)
                .map(|(_, v)| v),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Number(n) => Some(*n),
            _ => None,
        }
    }

    /// Integer value in `0..=2^53`. `None` for fractions and negatives.
    pub fn as_u64(&self) -> Option<u64> {
        const MAX_EXACT: f64 = 9_007_199_254_740_992.0;
        let n = self.as_f64()?;
        if n.fract() == 0.0 && (0.0..=MAX_EXACT).contains(&n) {
            Some(n as u64)
        } else {
            None
        }
    }

    pub fn as_array(&self) -> Option<&[Value]> {
        match self {
            Value::Array(items) => Some(items),
            _ => None,
        }
    }

    /// Compact serialization.
    pub fn to_json_string(&self) -> Result<String, Error> {
        let mut out = String::new();
        write_value(self, &mut out).map_err(|kind| Error { offset: 0, kind })?;
        Ok(out)
    }
}

impl From<bool> for Value {
    fn from(v: bool) -> Self {
        Value::Bool(v)
    }
}

impl From<u16> for Value {
    fn from(v: u16) -> Self {
        Value::Number(f64::from(v))
    }
}

impl From<u32> for Value {
    fn from(v: u32) -> Self {
        Value::Number(f64::from(v))
    }
}

impl From<u64> for Value {
    /// Exact up to 2^53, like every JSON number.
    fn from(x: u64) -> Self {
        Self::from(x as f64)
    }
}

impl From<f64> for Value {
    fn from(v: f64) -> Self {
        Value::Number(v)
    }
}

impl From<&str> for Value {
    fn from(v: &str) -> Self {
        Value::String(v.to_string())
    }
}

impl From<String> for Value {
    fn from(v: String) -> Self {
        Value::String(v)
    }
}

// ── Parser ────────────────────────────────────────────────────────────────

/// Parse a complete JSON document. Input must be UTF-8 and contain exactly
/// one value surrounded only by whitespace.
pub fn parse(input: &[u8]) -> Result<Value, Error> {
    let text = std::str::from_utf8(input).map_err(|e| Error {
        offset: e.valid_up_to(),
        kind: ErrorKind::InvalidUtf8,
    })?;
    let mut p = Parser {
        b: text.as_bytes(),
        pos: 0,
        depth: 0,
    };
    let v = p.value()?;
    p.skip_ws();
    if p.pos != p.b.len() {
        return p.err(ErrorKind::TrailingCharacters);
    }
    Ok(v)
}

struct Parser<'a> {
    b: &'a [u8],
    pos: usize,
    depth: usize,
}

impl<'a> Parser<'a> {
    fn err<T>(&self, kind: ErrorKind) -> Result<T, Error> {
        Err(Error {
            offset: self.pos,
            kind,
        })
    }

    fn peek(&self) -> Option<u8> {
        self.b.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while let Some(b' ' | b'\t' | b'\n' | b'\r') = self.peek() {
            self.pos += 1;
        }
    }

    fn expect(&mut self, want: u8) -> Result<(), Error> {
        match self.peek() {
            Some(c) if c == want => {
                self.pos += 1;
                Ok(())
            }
            Some(c) => self.err(ErrorKind::UnexpectedByte(c)),
            None => self.err(ErrorKind::UnexpectedEnd),
        }
    }

    fn literal(&mut self, lit: &[u8], v: Value) -> Result<Value, Error> {
        for &expected in lit {
            self.expect(expected)?;
        }
        Ok(v)
    }

    fn value(&mut self) -> Result<Value, Error> {
        self.skip_ws();
        match self.peek() {
            None => self.err(ErrorKind::UnexpectedEnd),
            Some(b'n') => self.literal(b"null", Value::Null),
            Some(b't') => self.literal(b"true", Value::Bool(true)),
            Some(b'f') => self.literal(b"false", Value::Bool(false)),
            Some(b'"') => Ok(Value::String(self.string()?)),
            Some(b'[') => self.nested(Self::array),
            Some(b'{') => self.nested(Self::object),
            Some(b'-' | b'0'..=b'9') => self.number(),
            Some(c) => self.err(ErrorKind::UnexpectedByte(c)),
        }
    }

    fn nested(&mut self, parse: fn(&mut Self) -> Result<Value, Error>) -> Result<Value, Error> {
        if self.depth >= MAX_DEPTH {
            return self.err(ErrorKind::DepthExceeded);
        }
        self.depth += 1;
        let result = parse(self);
        self.depth -= 1;
        result
    }

    fn array(&mut self) -> Result<Value, Error> {
        self.pos += 1; // '['
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(Value::Array(items));
        }
        loop {
            items.push(self.value()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(Value::Array(items));
                }
                Some(c) => return self.err(ErrorKind::UnexpectedByte(c)),
                None => return self.err(ErrorKind::UnexpectedEnd),
            }
        }
    }

    fn object(&mut self) -> Result<Value, Error> {
        self.pos += 1; // '{'
        let mut members: Vec<(String, Value)> = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(Value::Object(members));
        }
        loop {
            self.skip_ws();
            match self.peek() {
                Some(b'"') => {}
                Some(c) => return self.err(ErrorKind::UnexpectedByte(c)),
                None => return self.err(ErrorKind::UnexpectedEnd),
            }
            if members.len() >= MAX_OBJECT_MEMBERS {
                return self.err(ErrorKind::TooManyMembers);
            }
            let key_pos = self.pos;
            let key = self.string()?;
            if members.iter().any(|(k, _)| *k == key) {
                return Err(Error {
                    offset: key_pos,
                    kind: ErrorKind::DuplicateKey,
                });
            }
            self.skip_ws();
            self.expect(b':')?;
            let value = self.value()?;
            members.push((key, value));
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(Value::Object(members));
                }
                Some(c) => return self.err(ErrorKind::UnexpectedByte(c)),
                None => return self.err(ErrorKind::UnexpectedEnd),
            }
        }
    }

    fn string(&mut self) -> Result<String, Error> {
        self.pos += 1; // opening quote
        let mut out = String::new();
        let mut run_start = self.pos;
        loop {
            let c = match self.peek() {
                Some(c) => c,
                None => return self.err(ErrorKind::UnexpectedEnd),
            };
            match c {
                b'"' => {
                    out.push_str(self.slice(run_start, self.pos)?);
                    self.pos += 1;
                    return Ok(out);
                }
                b'\\' => {
                    out.push_str(self.slice(run_start, self.pos)?);
                    self.pos += 1;
                    let escape = match self.peek() {
                        Some(e) => e,
                        None => return self.err(ErrorKind::UnexpectedEnd),
                    };
                    self.pos += 1;
                    match escape {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{8}'),
                        b'f' => out.push('\u{c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let hi = self.hex4()?;
                            let cp = if (0xD800..0xDC00).contains(&hi) {
                                if self.b.get(self.pos..self.pos + 2) != Some(&b"\\u"[..]) {
                                    return self.err(ErrorKind::UnpairedSurrogate);
                                }
                                self.pos += 2;
                                let lo = self.hex4()?;
                                if !(0xDC00..0xE000).contains(&lo) {
                                    return self.err(ErrorKind::UnpairedSurrogate);
                                }
                                0x10000 + ((hi - 0xD800) << 10) + (lo - 0xDC00)
                            } else if (0xDC00..0xE000).contains(&hi) {
                                return self.err(ErrorKind::UnpairedSurrogate);
                            } else {
                                hi
                            };
                            let ch = char::from_u32(cp).ok_or(Error {
                                offset: self.pos,
                                kind: ErrorKind::InvalidUnicode,
                            })?;
                            out.push(ch);
                        }
                        _ => return self.err(ErrorKind::InvalidEscape),
                    }
                    run_start = self.pos;
                }
                0x00..=0x1F => return self.err(ErrorKind::ControlCharInString),
                _ => self.pos += 1,
            }
        }
    }

    fn slice(&self, from: usize, to: usize) -> Result<&str, Error> {
        std::str::from_utf8(&self.b[from..to]).map_err(|_| Error {
            offset: from,
            kind: ErrorKind::InvalidUtf8,
        })
    }

    fn hex4(&mut self) -> Result<u32, Error> {
        let mut v = 0u32;
        for _ in 0..4 {
            let digit = match self.peek() {
                Some(c @ b'0'..=b'9') => u32::from(c - b'0'),
                Some(c @ b'a'..=b'f') => u32::from(c - b'a' + 10),
                Some(c @ b'A'..=b'F') => u32::from(c - b'A' + 10),
                Some(_) => return self.err(ErrorKind::InvalidUnicode),
                None => return self.err(ErrorKind::UnexpectedEnd),
            };
            v = v * 16 + digit;
            self.pos += 1;
        }
        Ok(v)
    }

    fn number(&mut self) -> Result<Value, Error> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => self.digits(),
            _ => return self.err(ErrorKind::InvalidNumber),
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            self.require_digit()?;
            self.digits();
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            self.require_digit()?;
            self.digits();
        }
        let text = self.slice(start, self.pos)?;
        let n: f64 = text.parse().map_err(|_| Error {
            offset: start,
            kind: ErrorKind::InvalidNumber,
        })?;
        if !n.is_finite() {
            return Err(Error {
                offset: start,
                kind: ErrorKind::NonFiniteNumber,
            });
        }
        Ok(Value::Number(n))
    }

    fn digits(&mut self) {
        while let Some(b'0'..=b'9') = self.peek() {
            self.pos += 1;
        }
    }

    fn require_digit(&self) -> Result<(), Error> {
        match self.peek() {
            Some(b'0'..=b'9') => Ok(()),
            Some(c) => self.err(ErrorKind::UnexpectedByte(c)),
            None => self.err(ErrorKind::UnexpectedEnd),
        }
    }
}

// ── Serializer ────────────────────────────────────────────────────────────

fn write_value(v: &Value, out: &mut String) -> Result<(), ErrorKind> {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(n) => write_number(*n, out)?,
        Value::String(s) => write_string(s, out),
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_value(item, out)?;
            }
            out.push(']');
        }
        Value::Object(members) => {
            out.push('{');
            for (i, (key, value)) in members.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_string(key, out);
                out.push(':');
                write_value(value, out)?;
            }
            out.push('}');
        }
    }
    Ok(())
}

fn write_number(n: f64, out: &mut String) -> Result<(), ErrorKind> {
    if !n.is_finite() {
        return Err(ErrorKind::NonFiniteNumber);
    }
    if n.fract() == 0.0 && n.abs() < 1e15 {
        out.push_str(&(n as i64).to_string());
    } else {
        // Rust's Display for f64 prints the shortest round-trip decimal
        // without an exponent, which is valid JSON.
        out.push_str(&n.to_string());
    }
    Ok(())
}

fn write_string(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

// ── Tests ─────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(s: &str) -> Value {
        parse(s.as_bytes()).unwrap_or_else(|e| panic!("{s:?} should parse: {e}"))
    }

    fn err_kind(s: &str) -> ErrorKind {
        parse(s.as_bytes()).expect_err(s).kind
    }

    #[test]
    fn scalars() {
        assert_eq!(ok("null"), Value::Null);
        assert_eq!(ok(" true "), Value::Bool(true));
        assert_eq!(ok("false"), Value::Bool(false));
        assert_eq!(ok("0"), Value::Number(0.0));
        assert_eq!(ok("-12.5e2"), Value::Number(-1250.0));
        assert_eq!(ok("\"a\""), Value::String("a".into()));
    }

    #[test]
    fn nested_roundtrip_is_compact_and_ordered() {
        let src = r#"{"b":[1,2,{"x":null}],"a":"y"}"#;
        let v = ok(src);
        assert_eq!(v.to_json_string().unwrap(), src);
        assert_eq!(v.get("a").and_then(Value::as_str), Some("y"));
        assert!(v.get("missing").is_none());
    }

    #[test]
    fn string_escapes() {
        assert_eq!(
            ok(r#""\"\\\/\b\f\n\r\t\u0041""#),
            Value::String("\"\\/\u{8}\u{c}\n\r\tA".into())
        );
    }

    #[test]
    fn surrogate_pairs() {
        assert_eq!(ok(r#""\ud83d\ude00""#), Value::String("😀".into()));
        assert_eq!(err_kind(r#""\ud83d""#), ErrorKind::UnpairedSurrogate);
        assert_eq!(err_kind(r#""\ude00""#), ErrorKind::UnpairedSurrogate);
        assert_eq!(err_kind(r#""\ud83d\u0041""#), ErrorKind::UnpairedSurrogate);
    }

    #[test]
    fn rejects_raw_control_characters() {
        assert_eq!(err_kind("\"a\nb\""), ErrorKind::ControlCharInString);
    }

    #[test]
    fn rejects_invalid_numbers() {
        for s in ["01", "1.", "-", "1e", "+1", ".5", "1e999", "--1"] {
            assert!(parse(s.as_bytes()).is_err(), "{s} must be rejected");
        }
    }

    #[test]
    fn rejects_trailing_commas_and_garbage() {
        assert!(parse(b"1 2").is_err());
        assert!(parse(b"[1,]").is_err());
        assert!(parse(br#"{"a":1,}"#).is_err());
        assert!(parse(b"").is_err());
        assert!(parse(b"[1").is_err());
    }

    #[test]
    fn rejects_duplicate_keys() {
        assert_eq!(err_kind(r#"{"a":1,"a":2}"#), ErrorKind::DuplicateKey);
    }

    #[test]
    fn depth_limit() {
        let ok_src = format!("{}{}", "[".repeat(MAX_DEPTH), "]".repeat(MAX_DEPTH));
        assert!(parse(ok_src.as_bytes()).is_ok());
        let deep = format!("{}{}", "[".repeat(MAX_DEPTH + 1), "]".repeat(MAX_DEPTH + 1));
        assert_eq!(err_kind(&deep), ErrorKind::DepthExceeded);
    }

    #[test]
    fn member_limit() {
        let members = |n: usize| {
            let body: Vec<String> = (0..n).map(|i| format!("\"k{i}\":0")).collect();
            format!("{{{}}}", body.join(","))
        };
        assert!(parse(members(MAX_OBJECT_MEMBERS).as_bytes()).is_ok());
        assert_eq!(
            err_kind(&members(MAX_OBJECT_MEMBERS + 1)),
            ErrorKind::TooManyMembers
        );
    }

    #[test]
    fn rejects_invalid_utf8() {
        assert!(parse(&[b'"', 0xff, b'"']).is_err());
    }

    #[test]
    fn serializes_escapes_and_control_characters() {
        let v = Value::String("q\"\\\n\u{1}é".into());
        assert_eq!(v.to_json_string().unwrap(), "\"q\\\"\\\\\\n\\u0001é\"");
        let back = parse(v.to_json_string().unwrap().as_bytes()).unwrap();
        assert_eq!(back, v);
    }

    #[test]
    fn number_serialization() {
        assert_eq!(Value::Number(3.0).to_json_string().unwrap(), "3");
        assert_eq!(Value::Number(-0.5).to_json_string().unwrap(), "-0.5");
        assert_eq!(Value::from_f32(0.1).to_json_string().unwrap(), "0.1");
        assert_eq!(Value::from_f32(-12.25).to_json_string().unwrap(), "-12.25");
        let big = Value::Number(1.0e20);
        assert_eq!(parse(big.to_json_string().unwrap().as_bytes()).unwrap(), big);
    }

    #[test]
    fn non_finite_numbers_cannot_be_encoded() {
        assert!(Value::Number(f64::NAN).to_json_string().is_err());
        assert!(Value::Number(f64::INFINITY).to_json_string().is_err());
        assert!(Value::from_f32(f32::NAN).to_json_string().is_err());
    }

    #[test]
    fn as_u64_only_accepts_exact_non_negative_integers() {
        assert_eq!(Value::Number(5.0).as_u64(), Some(5));
        assert_eq!(Value::Number(5.5).as_u64(), None);
        assert_eq!(Value::Number(-1.0).as_u64(), None);
        assert_eq!(Value::String("5".into()).as_u64(), None);
    }

    #[test]
    fn object_builder_keeps_order() {
        let v = Value::object(vec![("z", 1u32.into()), ("a", true.into())]);
        assert_eq!(v.to_json_string().unwrap(), r#"{"z":1,"a":true}"#);
    }
}
