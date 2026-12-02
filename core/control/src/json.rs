// SPDX-License-Identifier: AGPL-3.0-or-later
//! JSON without allocation: a writer over `core::fmt::Write` and a pull
//! reader over a byte slice.  Only what the API needs: objects, arrays,
//! strings, numbers, booleans and null; strings decode into bounded
//! `heapless::String`s.

use core::fmt::{self, Write};
use heapless::{String, Vec};

/// Writes `s` as a JSON string literal.
pub fn write_str<W: Write>(w: &mut W, s: &str) -> fmt::Result {
    w.write_char('"')?;
    for c in s.chars() {
        match c {
            '"' => w.write_str("\\\"")?,
            '\\' => w.write_str("\\\\")?,
            '\n' => w.write_str("\\n")?,
            '\r' => w.write_str("\\r")?,
            '\t' => w.write_str("\\t")?,
            c if (c as u32) < 0x20 => write!(w, "\\u{:04x}", c as u32)?,
            c => w.write_char(c)?,
        }
    }
    w.write_char('"')
}

/// A dB value stored in tenths, written with one decimal.
pub fn write_db10<W: Write>(w: &mut W, v: i16) -> fmt::Result {
    let neg = v < 0;
    let a = (v as i32).unsigned_abs();
    write!(w, "{}{}.{}", if neg { "-" } else { "" }, a / 10, a % 10)
}

pub fn write_ip<W: Write>(w: &mut W, ip: &[u8; 4]) -> fmt::Result {
    write!(w, "\"{}.{}.{}.{}\"", ip[0], ip[1], ip[2], ip[3])
}

/// A bounded writer into a byte buffer; reports overflow as `fmt::Error`.
pub struct BufWriter<'a> {
    pub buf: &'a mut [u8],
    pub len: usize,
}

impl<'a> BufWriter<'a> {
    pub fn new(buf: &'a mut [u8]) -> Self {
        BufWriter { buf, len: 0 }
    }
    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }
}

impl Write for BufWriter<'_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let b = s.as_bytes();
        if self.len + b.len() > self.buf.len() {
            return Err(fmt::Error);
        }
        self.buf[self.len..self.len + b.len()].copy_from_slice(b);
        self.len += b.len();
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JsonError {
    Syntax,
    TooLong,
    TooMany,
}

/// A parsed scalar or short list, what a `set` carries.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Num(f32),
    Str(String<64>),
    /// As long as a carrier's layout can be.
    List(Vec<Item, { crate::MAX_MIXES_PER_CARRIER }>),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    Null,
    Num(f32),
    Str(String<16>),
}

impl Value {
    pub fn kind(&self) -> &'static str {
        match self {
            Value::Null => "null",
            Value::Bool(_) => "bool",
            Value::Num(_) => "number",
            Value::Str(_) => "string",
            Value::List(_) => "array",
        }
    }
}

/// Pull reader.  Positions are byte offsets into the input, so a caller can
/// remember the span of a value and come back to it.
pub struct Reader<'a> {
    pub s: &'a [u8],
    pub pos: usize,
}

impl<'a> Reader<'a> {
    pub fn new(s: &'a str) -> Self {
        Reader {
            s: s.as_bytes(),
            pos: 0,
        }
    }
    pub fn at(s: &'a str, pos: usize) -> Self {
        Reader {
            s: s.as_bytes(),
            pos,
        }
    }
    pub fn ws(&mut self) {
        while self.pos < self.s.len() && matches!(self.s[self.pos], b' ' | b'\t' | b'\n' | b'\r') {
            self.pos += 1;
        }
    }
    pub fn peek(&mut self) -> Option<u8> {
        self.ws();
        self.s.get(self.pos).copied()
    }
    pub fn eat(&mut self, c: u8) -> bool {
        if self.peek() == Some(c) {
            self.pos += 1;
            true
        } else {
            false
        }
    }
    pub fn expect(&mut self, c: u8) -> Result<(), JsonError> {
        if self.eat(c) {
            Ok(())
        } else {
            Err(JsonError::Syntax)
        }
    }
    /// At the end of input (whitespace allowed).
    pub fn done(&mut self) -> bool {
        self.peek().is_none()
    }

    /// Reads a string into a bounded buffer.
    pub fn string<const N: usize>(&mut self) -> Result<String<N>, JsonError> {
        let mut out = String::<N>::new();
        self.string_into(|c| out.push(c).map_err(|_| JsonError::TooLong))?;
        Ok(out)
    }

    fn string_into(
        &mut self,
        mut f: impl FnMut(char) -> Result<(), JsonError>,
    ) -> Result<(), JsonError> {
        self.expect(b'"')?;
        let start = self.pos;
        // Find the closing quote first so the raw run can be decoded as UTF-8.
        loop {
            match self.s.get(self.pos) {
                None => return Err(JsonError::Syntax),
                Some(b'"') => break,
                Some(b'\\') => self.pos += 2,
                Some(_) => self.pos += 1,
            }
        }
        let raw = core::str::from_utf8(&self.s[start..self.pos]).map_err(|_| JsonError::Syntax)?;
        self.pos += 1;
        let mut it = raw.chars();
        while let Some(c) = it.next() {
            if c != '\\' {
                f(c)?;
                continue;
            }
            let e = it.next().ok_or(JsonError::Syntax)?;
            let d = match e {
                '"' => '"',
                '\\' => '\\',
                '/' => '/',
                'b' => '\u{8}',
                'f' => '\u{c}',
                'n' => '\n',
                'r' => '\r',
                't' => '\t',
                'u' => {
                    let mut v = 0u32;
                    for _ in 0..4 {
                        let h = it
                            .next()
                            .and_then(|h| h.to_digit(16))
                            .ok_or(JsonError::Syntax)?;
                        v = v * 16 + h;
                    }
                    // Surrogate pairs are not needed for names; map them to U+FFFD.
                    char::from_u32(v).unwrap_or('\u{FFFD}')
                }
                _ => return Err(JsonError::Syntax),
            };
            f(d)?;
        }
        Ok(())
    }

    pub fn number(&mut self) -> Result<f32, JsonError> {
        self.ws();
        let start = self.pos;
        while self.pos < self.s.len()
            && matches!(
                self.s[self.pos],
                b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9'
            )
        {
            self.pos += 1;
        }
        let t = core::str::from_utf8(&self.s[start..self.pos]).map_err(|_| JsonError::Syntax)?;
        parse_f32(t).ok_or(JsonError::Syntax)
    }

    fn literal(&mut self, word: &[u8]) -> bool {
        self.ws();
        if self.s[self.pos..].starts_with(word) {
            self.pos += word.len();
            true
        } else {
            false
        }
    }

    /// Reads one value of the shapes [`Value`] allows.
    pub fn value(&mut self) -> Result<Value, JsonError> {
        match self.peek() {
            Some(b'"') => Ok(Value::Str(self.string()?)),
            Some(b't') if self.literal(b"true") => Ok(Value::Bool(true)),
            Some(b'f') if self.literal(b"false") => Ok(Value::Bool(false)),
            Some(b'n') if self.literal(b"null") => Ok(Value::Null),
            Some(b'[') => {
                self.pos += 1;
                let mut list = Vec::new();
                if !self.eat(b']') {
                    loop {
                        let item = match self.peek() {
                            Some(b'"') => Item::Str(self.string()?),
                            Some(b'n') if self.literal(b"null") => Item::Null,
                            _ => Item::Num(self.number()?),
                        };
                        list.push(item).map_err(|_| JsonError::TooMany)?;
                        if self.eat(b']') {
                            break;
                        }
                        self.expect(b',')?;
                    }
                }
                Ok(Value::List(list))
            }
            Some(_) => Ok(Value::Num(self.number()?)),
            None => Err(JsonError::Syntax),
        }
    }

    /// Skips any value, returning its byte span.
    pub fn skip(&mut self) -> Result<(usize, usize), JsonError> {
        self.ws();
        let start = self.pos;
        match self.peek() {
            Some(b'"') => {
                self.string_into(|_| Ok(()))?;
            }
            Some(b'{') | Some(b'[') => {
                let mut depth = 0i32;
                loop {
                    match self.s.get(self.pos) {
                        None => return Err(JsonError::Syntax),
                        Some(b'"') => {
                            self.string_into(|_| Ok(()))?;
                            continue;
                        }
                        Some(b'{') | Some(b'[') => depth += 1,
                        Some(b'}') | Some(b']') => {
                            depth -= 1;
                            if depth == 0 {
                                self.pos += 1;
                                break;
                            }
                        }
                        _ => {}
                    }
                    self.pos += 1;
                }
            }
            Some(_) => {
                while self.pos < self.s.len()
                    && !matches!(
                        self.s[self.pos],
                        b',' | b'}' | b']' | b' ' | b'\n' | b'\r' | b'\t'
                    )
                {
                    self.pos += 1;
                }
                if self.pos == start {
                    return Err(JsonError::Syntax);
                }
            }
            None => return Err(JsonError::Syntax),
        }
        Ok((start, self.pos))
    }

    /// Iterates an object: calls `f(key, reader)` with the reader positioned
    /// at each value; `f` must consume the value.
    pub fn object<const K: usize>(
        &mut self,
        mut f: impl FnMut(&str, &mut Reader<'a>) -> Result<(), JsonError>,
    ) -> Result<(), JsonError> {
        self.expect(b'{')?;
        if self.eat(b'}') {
            return Ok(());
        }
        loop {
            let key: String<K> = self.string()?;
            self.expect(b':')?;
            f(&key, self)?;
            if self.eat(b'}') {
                return Ok(());
            }
            self.expect(b',')?;
        }
    }
}

/// A decimal number as `f32`, in `str::parse::<f32>`'s grammar for what [`Reader::number`]
/// scans (`[+-]? (digits | digits '.' digits? | '.' digits) ([eE] [+-]? digits)?`), without
/// its tables (the rack's M4 has no room for core's 10 KB of them).  Correctly rounded when the
/// digits fit 24 bits and the decimal exponent is within ±10 (every value the API takes: dB in
/// tenths, kHz, pan, ids); otherwise within an ulp or two.
pub fn parse_f32(t: &str) -> Option<f32> {
    const POW10: [f32; 11] = [1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10];
    let b = t.as_bytes();
    let mut i = 0;
    let neg = match b.first() {
        Some(b'-') => {
            i += 1;
            true
        }
        Some(b'+') => {
            i += 1;
            false
        }
        _ => false,
    };
    let mut mant: u64 = 0;
    let mut exp: i32 = 0;
    let mut digits = 0;
    let take = |d: u8, frac: bool, mant: &mut u64, exp: &mut i32| {
        if *mant < 1_000_000_000_000_000_000 {
            *mant = *mant * 10 + d as u64;
            if frac {
                *exp = exp.saturating_sub(1);
            }
        } else if !frac {
            *exp = exp.saturating_add(1);
        }
    };
    while i < b.len() && b[i].is_ascii_digit() {
        take(b[i] - b'0', false, &mut mant, &mut exp);
        digits += 1;
        i += 1;
    }
    if i < b.len() && b[i] == b'.' {
        i += 1;
        while i < b.len() && b[i].is_ascii_digit() {
            take(b[i] - b'0', true, &mut mant, &mut exp);
            digits += 1;
            i += 1;
        }
    }
    if digits == 0 {
        return None;
    }
    if i < b.len() && matches!(b[i], b'e' | b'E') {
        i += 1;
        let eneg = match b.get(i) {
            Some(b'-') => {
                i += 1;
                true
            }
            Some(b'+') => {
                i += 1;
                false
            }
            _ => false,
        };
        let start = i;
        let mut e: i32 = 0;
        while i < b.len() && b[i].is_ascii_digit() {
            e = (e * 10 + (b[i] - b'0') as i32).min(100_000);
            i += 1;
        }
        if i == start {
            return None;
        }
        exp = exp.saturating_add(if eneg { -e } else { e });
    }
    if i != b.len() {
        return None;
    }
    let mut v = mant as f32;
    if mant != 0 {
        if exp > 0 {
            while exp > 10 && v.is_finite() {
                v *= POW10[10];
                exp -= 10;
            }
            // past f32's range the loop stops early with `v` infinite: stays so
            v *= POW10[exp.min(10) as usize];
        } else if exp < 0 {
            while exp < -10 && v != 0.0 {
                v /= POW10[10];
                exp += 10;
            }
            // and below it with `v` zero
            v /= POW10[(-exp).min(10) as usize];
        }
    }
    Some(if neg { -v } else { v })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_round_trip() {
        let mut r = Reader::new(
            r#" {"a": -6.5, "b": "x\"yé", "c": [null, 1, "mono"], "d": true, "e": {"z": [1,{"q":"}"}]}} "#,
        );
        let mut seen = 0;
        r.object::<8>(|k, r| {
            match k {
                "a" => assert_eq!(r.value().unwrap(), Value::Num(-6.5)),
                "b" => assert_eq!(
                    r.value().unwrap(),
                    Value::Str(String::try_from("x\"yé").unwrap())
                ),
                "c" => match r.value().unwrap() {
                    Value::List(l) => assert_eq!(l.len(), 3),
                    v => panic!("{v:?}"),
                },
                "d" => assert_eq!(r.value().unwrap(), Value::Bool(true)),
                _ => {
                    r.skip()?;
                }
            }
            seen += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(seen, 5);
        assert!(r.done());
    }

    #[test]
    fn string_escapes_out() {
        let mut b = [0u8; 32];
        let mut w = BufWriter::new(&mut b);
        write_str(&mut w, "a\"b\\\n").unwrap();
        assert_eq!(w.as_str(), r#""a\"b\\\n""#);
        let mut w = BufWriter::new(&mut b);
        write_db10(&mut w, -5).unwrap();
        assert_eq!(w.as_str(), "-0.5");
    }

    #[test]
    fn errors() {
        assert!(Reader::new("{\"a\":")
            .object::<4>(|_, r| r.skip().map(|_| ()))
            .is_err());
        // a list one longer than the longest layout
        let mut long: String<64> = String::new();
        for i in 0..=crate::MAX_MIXES_PER_CARRIER {
            let _ = core::fmt::Write::write_fmt(&mut long, format_args!("{}{i}", if i == 0 { "[" } else { "," }));
        }
        let _ = long.push(']');
        assert_eq!(Reader::new(&long).value(), Err(JsonError::TooMany));
        // and the longest layout itself parses
        let full: String<64> = String::try_from(&long[..long.rfind(',').unwrap()]).unwrap();
        let mut full = full;
        let _ = full.push(']');
        match Reader::new(&full).value() {
            Ok(Value::List(l)) => assert_eq!(l.len(), crate::MAX_MIXES_PER_CARRIER),
            other => panic!("{other:?}"),
        }
        assert!(Reader::new("\"abcdefghijklmnopq\"").string::<16>().is_err());
    }

    #[test]
    fn numbers_parse_as_core_parses_them() {
        extern crate std;
        use std::format;
        let exact = ["0", "-0", "42", "-1", "+1", "1.", ".5", "1.5", "-6.5", "-90", "10.0", "471552", "607350", "-.5e+3",
            "007", "0.1", "-0.3", "12.345", "1e5", "1E-5", "100", "-100", "3.14159", "9999999", "16777216", "1e10", "1e-10"];
        for t in exact {
            assert_eq!(parse_f32(t), t.parse::<f32>().ok(), "{t}");
        }
        for k in -900i32..=100 {
            let t = format!("{}.{}", k / 10, (k % 10).abs());
            let t = if k < 0 && k > -10 { format!("-{t}") } else { t };
            assert_eq!(parse_f32(&t), t.parse::<f32>().ok(), "{t}");
        }
        // long digit strings and large exponents: within two ulps
        for t in ["123456789012345678901234567890", "0.000000000000000000001234", "1e38", "3.4e38", "1.17549435e-38", "2.718281828459045"] {
            let (a, b) = (parse_f32(t).unwrap(), t.parse::<f32>().unwrap());
            assert!((a.to_bits() as i64 - b.to_bits() as i64).abs() <= 2, "{t}: {a} {b}");
        }
        assert_eq!(parse_f32("1e39"), Some(f32::INFINITY));
        // exponents far past f32's range saturate (no table index past 1e10)
        for t in ["1e100", "1e11", "1e21", "123e45", "9.9e99999", "1e4294967296", "-1e100"] {
            assert_eq!(parse_f32(t), t.parse::<f32>().ok(), "{t}");
        }
        for t in ["1e-100", "1e-46", "1e-55", "-1e-100", "123e-99999", "1e-4294967296"] {
            assert_eq!(parse_f32(t), t.parse::<f32>().ok(), "{t}");
        }
        for t in ["", "-", "+", ".", "e5", "1e", "1e+", "1-2", "1.2.3", "--1", "1x"] {
            assert_eq!(parse_f32(t), None, "{t}");
        }
    }
}
