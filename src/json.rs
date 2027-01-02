//! Minimal strict RFC 8259 JSON parser (zero external crates).
//! Supports nested objects/arrays, `\uXXXX` (including UTF-16 surrogate pairs),
//! depth limiting, and exact error reporting for MCP JSON-RPC 2.0 & `zincos serve`.

use std::collections::BTreeMap;

const MAX_DEPTH: usize = 64;

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<Value>),
    Obj(BTreeMap<String, Value>),
}

impl Value {
    pub fn as_obj(&self) -> Option<&BTreeMap<String, Value>> {
        match self {
            Value::Obj(m) => Some(m),
            _ => None,
        }
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.as_obj()?.get(key)
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_usize(&self) -> Option<usize> {
        match self {
            Value::Num(n) if n.is_finite() && *n >= 0.0 && n.fract() == 0.0 => Some(*n as usize),
            _ => None,
        }
    }

    /// Format a JSON-RPC `id` value back to valid JSON (numbers kept exact when integer).
    pub fn to_json_id(&self) -> Option<String> {
        match self {
            Value::Str(s) => Some(format!("\"{}\"", escape_str(s))),
            Value::Num(n) if n.is_finite() => {
                if n.fract() == 0.0 && n.abs() < 9_007_199_254_740_992.0 {
                    Some(format!("{}", *n as i64))
                } else {
                    Some(format!("{n}"))
                }
            }
            Value::Null => Some("null".to_string()),
            _ => None,
        }
    }
}

pub fn escape_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

pub fn parse(input: &str) -> Result<Value, String> {
    let mut p = Parser {
        b: input.as_bytes(),
        i: 0,
    };
    p.ws();
    let v = p.value(0)?;
    p.ws();
    if p.i != p.b.len() {
        return Err(format!("trailing bytes at offset {}", p.i));
    }
    Ok(v)
}

struct Parser<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> Parser<'a> {
    fn ws(&mut self) {
        while self.i < self.b.len() && matches!(self.b[self.i], b' ' | b'\t' | b'\r' | b'\n') {
            self.i += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.b.get(self.i).copied()
    }

    fn expect(&mut self, ch: u8) -> Result<(), String> {
        match self.peek() {
            Some(c) if c == ch => {
                self.i += 1;
                Ok(())
            }
            _ => Err(format!("expected '{}' at offset {}", ch as char, self.i)),
        }
    }

    fn value(&mut self, depth: usize) -> Result<Value, String> {
        if depth > MAX_DEPTH {
            return Err("max nesting depth exceeded".to_string());
        }
        self.ws();
        match self.peek() {
            Some(b'"') => Ok(Value::Str(self.string()?)),
            Some(b'{') => self.object(depth + 1),
            Some(b'[') => self.array(depth + 1),
            Some(b't') => self.lit(b"true", Value::Bool(true)),
            Some(b'f') => self.lit(b"false", Value::Bool(false)),
            Some(b'n') => self.lit(b"null", Value::Null),
            Some(b'-' | b'0'..=b'9') => self.number(),
            Some(c) => Err(format!("unexpected byte 0x{c:02x} at offset {}", self.i)),
            None => Err("unexpected EOF".to_string()),
        }
    }

    fn lit(&mut self, word: &[u8], val: Value) -> Result<Value, String> {
        if self.b[self.i..].starts_with(word) {
            self.i += word.len();
            Ok(val)
        } else {
            Err(format!("invalid literal at offset {}", self.i))
        }
    }

    fn hex4(&mut self) -> Result<u16, String> {
        if self.i + 4 > self.b.len() {
            return Err(format!("truncated \\u escape at offset {}", self.i));
        }
        let s = std::str::from_utf8(&self.b[self.i..self.i + 4])
            .map_err(|_| format!("invalid utf8 in \\u escape at offset {}", self.i))?;
        let v = u16::from_str_radix(s, 16)
            .map_err(|_| format!("invalid hex escape '\\u{s}' at offset {}", self.i))?;
        self.i += 4;
        Ok(v)
    }

    fn string(&mut self) -> Result<String, String> {
        self.expect(b'"')?;
        let mut out = String::new();
        while let Some(c) = self.peek() {
            self.i += 1;
            match c {
                b'"' => return Ok(out),
                b'\\' => {
                    let esc = self.peek().ok_or_else(|| "truncated escape".to_string())?;
                    self.i += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{08}'),
                        b'f' => out.push('\u{0c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let u1 = self.hex4()?;
                            if (0xD800..=0xDBFF).contains(&u1) {
                                if !self.b[self.i..].starts_with(b"\\u") {
                                    return Err(format!(
                                        "missing low surrogate at offset {}",
                                        self.i
                                    ));
                                }
                                self.i += 2;
                                let u2 = self.hex4()?;
                                if !(0xDC00..=0xDFFF).contains(&u2) {
                                    return Err(format!("invalid low surrogate 0x{u2:04x}"));
                                }
                                let cp =
                                    0x10000 + (((u1 as u32 - 0xD800) << 10) | (u2 as u32 - 0xDC00));
                                let ch = char::from_u32(cp)
                                    .ok_or_else(|| "invalid codepoint".to_string())?;
                                out.push(ch);
                            } else if (0xDC00..=0xDFFF).contains(&u1) {
                                return Err(format!("unpaired low surrogate 0x{u1:04x}"));
                            } else {
                                let ch = char::from_u32(u1 as u32)
                                    .ok_or_else(|| "invalid codepoint".to_string())?;
                                out.push(ch);
                            }
                        }
                        other => {
                            return Err(format!(
                                "invalid escape '\\{}' at offset {}",
                                other as char, self.i
                            ))
                        }
                    }
                }
                c if c < 0x20 => {
                    return Err(format!(
                        "unescaped control char 0x{c:02x} at offset {}",
                        self.i
                    ))
                }
                c if c < 0x80 => out.push(c as char),
                _ => {
                    // Decode UTF-8 multi-byte sequence starting at self.i - 1
                    let start = self.i - 1;
                    let rest = &self.b[start..];
                    let s = std::str::from_utf8(rest).unwrap_or("");
                    let ch = if let Some(ch) = s.chars().next() {
                        ch
                    } else {
                        // Valid prefix up to next quote/escape/invalid byte
                        let valid_len = match std::str::from_utf8(rest) {
                            Ok(ok) => ok.len(),
                            Err(e) => e.valid_up_to(),
                        };
                        if valid_len == 0 {
                            return Err(format!("invalid utf8 at offset {start}"));
                        }
                        std::str::from_utf8(&rest[..valid_len])
                            .unwrap()
                            .chars()
                            .next()
                            .unwrap()
                    };
                    self.i = start + ch.len_utf8();
                    out.push(ch);
                }
            }
        }
        Err("unterminated string".to_string())
    }

    fn number(&mut self) -> Result<Value, String> {
        let start = self.i;
        if self.peek() == Some(b'-') {
            self.i += 1;
        }
        match self.peek() {
            Some(b'0') => self.i += 1,
            Some(b'1'..=b'9') => {
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.i += 1;
                }
            }
            _ => return Err(format!("invalid number at offset {start}")),
        }
        if self.peek() == Some(b'.') {
            self.i += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(format!("invalid fraction at offset {}", self.i));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.i += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.i += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.i += 1;
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(format!("invalid exponent at offset {}", self.i));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.i += 1;
            }
        }
        let s = std::str::from_utf8(&self.b[start..self.i]).unwrap();
        let n = s
            .parse::<f64>()
            .map_err(|e| format!("bad number '{s}': {e}"))?;
        if !n.is_finite() {
            return Err(format!("non-finite number '{s}'"));
        }
        Ok(Value::Num(n))
    }

    fn array(&mut self, depth: usize) -> Result<Value, String> {
        self.expect(b'[')?;
        let mut out = Vec::new();
        self.ws();
        if self.peek() == Some(b']') {
            self.i += 1;
            return Ok(Value::Arr(out));
        }
        loop {
            out.push(self.value(depth)?);
            self.ws();
            match self.peek() {
                Some(b',') => self.i += 1,
                Some(b']') => {
                    self.i += 1;
                    return Ok(Value::Arr(out));
                }
                _ => return Err(format!("expected ',' or ']' at offset {}", self.i)),
            }
        }
    }

    fn object(&mut self, depth: usize) -> Result<Value, String> {
        self.expect(b'{')?;
        let mut map = BTreeMap::new();
        self.ws();
        if self.peek() == Some(b'}') {
            self.i += 1;
            return Ok(Value::Obj(map));
        }
        loop {
            self.ws();
            let k = self.string()?;
            self.ws();
            self.expect(b':')?;
            let v = self.value(depth)?;
            map.insert(k, v);
            self.ws();
            match self.peek() {
                Some(b',') => self.i += 1,
                Some(b'}') => {
                    self.i += 1;
                    return Ok(Value::Obj(map));
                }
                _ => return Err(format!("expected ',' or '}}' at offset {}", self.i)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_unicode_surrogates_and_nesting() {
        let s = r#"{"a": "caf\u00e9 \uD83D\uDE80", "b": {"name": "inner", "n": 42, "ok": true, "arr": [1, -2.5e1, null]}}"#;
        let v = parse(s).unwrap();
        assert_eq!(v.get("a").and_then(Value::as_str), Some("café 🚀"));
        let b = v.get("b").unwrap();
        assert_eq!(b.get("name").and_then(Value::as_str), Some("inner"));
        assert_eq!(b.get("n").and_then(Value::as_usize), Some(42));
        assert_eq!(b.get("ok").and_then(Value::as_bool), Some(true));
        let arr = match b.get("arr").unwrap() {
            Value::Arr(a) => a,
            _ => panic!(),
        };
        assert_eq!(arr.len(), 3);
        assert_eq!(arr[2], Value::Null);
    }

    #[test]
    fn handles_utf8_and_escaped_quotes() {
        let v = parse(r#"{"q": "função \"ação\" \\ fim", "name": "outer"}"#).unwrap();
        assert_eq!(
            v.get("q").and_then(Value::as_str),
            Some("função \"ação\" \\ fim")
        );
        assert_eq!(v.get("name").and_then(Value::as_str), Some("outer"));
    }

    #[test]
    fn rejects_malformed_and_deep_nesting() {
        for bad in [
            "",
            "{",
            r#"{"a": 1} trailing"#,
            r#"{"a": "\u12"}"#,
            r#"{"a": "\uD83D"}"#,
            r#"{"a": "\uDE80"}"#,
            r#"{"a": "\x20"}"#,
            r#"{"a": 01}"#,
            r#"{"a": 1.}"#,
            "{\"a\": \"raw\nnewline\"}",
        ] {
            assert!(parse(bad).is_err(), "expected error for {bad:?}");
        }
        let deep = format!("{}{}", "[".repeat(80), "]".repeat(80));
        assert!(parse(&deep).is_err());
    }

    #[test]
    fn id_formatting_and_escaping() {
        assert_eq!(parse("7").unwrap().to_json_id().as_deref(), Some("7"));
        assert_eq!(
            parse(r#""a\"b""#).unwrap().to_json_id().as_deref(),
            Some(r#""a\"b""#)
        );
        assert_eq!(parse("null").unwrap().to_json_id().as_deref(), Some("null"));
        assert_eq!(parse("true").unwrap().to_json_id(), None);
        assert_eq!(escape_str("a\nb\tc\u{01}"), "a\\nb\\tc\\u0001");
    }
}
