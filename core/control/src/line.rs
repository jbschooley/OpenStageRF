// SPDX-License-Identifier: AGPL-3.0-or-later
//! The control API as one text line, for a rack that has a serial port but no network yet (the
//! Teensy rack's USB log port).  A line is the REST call of `docs/control/API.md` §2.1 with the
//! method, the path and the JSON body on one line:
//!
//! ```text
//! PUT /api/v1/state/mixes/1/name "Vocals"
//! ```
//!
//! Only `/mixes/{m}/name` is served this way so far.  The value is checked as the API checks it
//! (the mix-name rule, `osrf_link_mode::label`, §2.2) and refused with the API's code and
//! message; nothing is truncated or substituted.  `m` is the API's mix id (`/mixes/{m}/id`, on
//! air `m + 1`): the rack names whichever position of its carrier carries that mix.

use crate::apply::Code;
use crate::json::{JsonError, Reader};
use heapless::String;
use crate::MAX_MIXES;
use osrf_link_mode::label::{self, LABEL_LEN};

/// Longest line taken, in bytes (the method, the path and a quoted name with room for escapes).
pub const MAX_LINE: usize = 128;

/// What a line asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    /// `PUT /api/v1/state/mixes/{mix}/name`: mix id `mix` is now called `name` (space padded,
    /// [`label::pad`]; the rule holds, so never blank).
    MixName { mix: u8, name: [u8; LABEL_LEN] },
}

/// Why a line was refused: the API's error code and message (§2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineError {
    pub code: Code,
    pub message: &'static str,
}

const fn err(code: Code, message: &'static str) -> LineError {
    LineError { code, message }
}

/// The REST prefix of a state path.
const STATE: &str = "/api/v1/state";

/// Parse one line (without its line ending; spaces and a `\r` around it are ignored).
pub fn parse(line: &str) -> Result<Request, LineError> {
    let line = line.trim_matches(|c| c == ' ' || c == '\r' || c == '\t');
    let (method, rest) = line.split_once(' ').unwrap_or((line, ""));
    if method != "PUT" {
        return Err(err(Code::BadPath, "method not allowed"));
    }
    let rest = rest.trim_start_matches(' ');
    let (path, body) = rest.split_once(' ').unwrap_or((rest, ""));
    let mix = mix_name_path(path).ok_or(err(Code::BadPath, "no such path"))?;
    let s = string_value(body)?;
    let t = label::check(&s).map_err(|e| err(Code::Range, e.message()))?;
    let name = label::pad(t).map_err(|e| err(Code::Range, e.message()))?;
    Ok(Request::MixName { mix, name })
}

/// The JSON string `body` holds, or the API's refusal: `bad_type` for any other well-formed
/// value, `bad_json` for malformed JSON or anything after the value.  Written without
/// [`Reader::value`], whose number path brings the float parser (~12 KB, in the Teensy's ITCM)
/// into an image that never needs it; a number is only checked for its syntax here.
fn string_value(body: &str) -> Result<String<64>, LineError> {
    const MALFORMED: LineError = err(Code::BadJson, "malformed JSON");
    let mut r = Reader::new(body);
    r.ws();
    let v = if r.peek() == Some(b'"') {
        // a string longer than any name the API takes (64 bytes): the rule's own message
        Ok(r.string::<64>().map_err(|e| match e {
            JsonError::TooLong => err(Code::Range, label::LabelError::TooLong.message()),
            _ => MALFORMED,
        })?)
    } else {
        let (a, b) = r.skip().map_err(|_| MALFORMED)?;
        // (`get`, not indexing: the span is the reader's own, and indexing would bring the str
        // slicing panic's formatting along)
        let t = body.get(a..b).unwrap_or("");
        let ok = t.starts_with('[') || t.starts_with('{') || matches!(t, "true" | "false" | "null") || is_number(t);
        Err(if ok { err(Code::BadType, "expected a string") } else { MALFORMED })
    };
    if !r.done() {
        return Err(err(Code::BadJson, "trailing data"));
    }
    v
}

/// Whether `t` is a number as the API's JSON reader takes one: its characters from `-+.eE0-9`
/// and in `str::parse::<f32>`'s grammar, `[+-]? (digits | digits '.' digits? | '.' digits)
/// ([eE] [+-]? digits)?`.
fn is_number(t: &str) -> bool {
    let b = t.as_bytes();
    let mut i = 0;
    let digits = |i: &mut usize| {
        let s = *i;
        while *i < b.len() && b[*i].is_ascii_digit() {
            *i += 1;
        }
        *i - s
    };
    if i < b.len() && matches!(b[i], b'+' | b'-') {
        i += 1;
    }
    let int = digits(&mut i);
    let mut frac = 0;
    if i < b.len() && b[i] == b'.' {
        i += 1;
        frac = digits(&mut i);
    }
    if int + frac == 0 {
        return false;
    }
    if i < b.len() && matches!(b[i], b'e' | b'E') {
        i += 1;
        if i < b.len() && matches!(b[i], b'+' | b'-') {
            i += 1;
        }
        if digits(&mut i) == 0 {
            return false;
        }
    }
    i == b.len()
}

/// The mix id of `/api/v1/state/mixes/{m}/name`, if `path` is that with `m` below
/// [`MAX_MIXES`] (decimal, no sign, no leading zeros but `0` itself).
fn mix_name_path(path: &str) -> Option<u8> {
    let m = path.strip_prefix(STATE)?.strip_prefix("/mixes/")?.strip_suffix("/name")?;
    if m.is_empty() || m.len() > 1 && m.starts_with('0') || !m.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let m: usize = m.parse().ok()?;
    (m < MAX_MIXES).then_some(m as u8)
}

/// Collects bytes into lines (`\n` ends one; `\r` is dropped by [`parse`]).  A line longer than
/// [`MAX_LINE`] is dropped whole and reported once as [`Line::TooLong`] when it ends.
pub struct LineBuf {
    buf: [u8; MAX_LINE],
    len: usize,
    overflow: bool,
}

/// One finished line from [`LineBuf::push`].
#[derive(Debug, PartialEq, Eq)]
pub enum Line<'a> {
    Text(&'a str),
    /// Not UTF-8.
    NotText,
    /// More than [`MAX_LINE`] bytes: dropped.
    TooLong,
}

impl LineBuf {
    pub const fn new() -> Self {
        LineBuf { buf: [0; MAX_LINE], len: 0, overflow: false }
    }

    /// Add one byte; a `\n` hands back the line it ended (a blank line is skipped).
    pub fn push(&mut self, b: u8) -> Option<Line<'_>> {
        if b != b'\n' {
            if self.len < MAX_LINE {
                self.buf[self.len] = b;
                self.len += 1;
            } else {
                self.overflow = true;
            }
            return None;
        }
        let (len, overflow) = (self.len, self.overflow);
        self.len = 0;
        self.overflow = false;
        if overflow {
            return Some(Line::TooLong);
        }
        match core::str::from_utf8(&self.buf[..len]) {
            Ok(s) if s.trim_matches(|c| c == ' ' || c == '\r').is_empty() => None,
            Ok(s) => Some(Line::Text(s)),
            Err(_) => Some(Line::NotText),
        }
    }
}

impl Default for LineBuf {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::format;

    fn name(s: &str) -> [u8; LABEL_LEN] {
        label::pad(s).unwrap()
    }

    #[test]
    fn a_rename_parses() {
        assert_eq!(parse(r#"PUT /api/v1/state/mixes/0/name "Vocals""#), Ok(Request::MixName { mix: 0, name: name("Vocals") }));
        assert_eq!(parse("PUT /api/v1/state/mixes/7/name \"Keys-L\"\r"), Ok(Request::MixName { mix: 7, name: name("Keys-L") }));
        // the rule trims spaces around the name, keeps case, takes 8 characters
        assert_eq!(parse(r#"PUT /api/v1/state/mixes/1/name "  Drums 2 ""#), Ok(Request::MixName { mix: 1, name: name("Drums 2") }));
        assert_eq!(parse(r#"PUT /api/v1/state/mixes/1/name "ABCDEFGH""#), Ok(Request::MixName { mix: 1, name: name("ABCDEFGH") }));
        // JSON escapes are JSON's: A is A
        assert_eq!(parse(r#"PUT /api/v1/state/mixes/1/name "Ab""#), Ok(Request::MixName { mix: 1, name: name("Ab") }));
        // spaces around the line and before the body
        assert_eq!(parse(r#"  PUT  /api/v1/state/mixes/2/name   "x"  "#), Ok(Request::MixName { mix: 2, name: name("x") }));
    }

    #[test]
    fn names_follow_the_mix_name_rule() {
        let range = |m| Err(err(Code::Range, m));
        let bad = "a mix name takes only letters A-Z and a-z, digits 0-9, space and -";
        for (v, want) in [
            (r#""""#, range("a mix name needs 1 to 8 characters")),
            (r#""   ""#, range("a mix name needs 1 to 8 characters")),
            (r#""Drummer 2""#, range("a mix name has at most 8 characters")),
            (r#""Keys_L""#, range(bad)),
            (r#""Gtr.""#, range(bad)),
            (r#""Bass/DI""#, range(bad)),
            (r#""Señor""#, range(bad)),
            (r#""a\tb""#, range(bad)),
            // longer than the JSON reader keeps (64 bytes): the length message
            (concat!("\"", "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "\""), range("a mix name has at most 8 characters")),
        ] {
            let line = format!("PUT /api/v1/state/mixes/0/name {v}");
            assert_eq!(parse(&line), want, "{line}");
        }
        // and the same refusals as the API's own check (apply.rs, `/mixes/{m}/name`)
        assert_eq!(label::check("Keys_L").unwrap_err().message(), bad);
    }

    #[test]
    fn other_values_are_refused() {
        for (v, code, msg) in [
            ("42", Code::BadType, "expected a string"),
            ("null", Code::BadType, "expected a string"),
            ("true", Code::BadType, "expected a string"),
            (r#"["a"]"#, Code::BadType, "expected a string"),
            ("-1.5e3", Code::BadType, "expected a string"),
            (r#"{"a": 1}"#, Code::BadType, "expected a string"),
            ("1-2", Code::BadJson, "malformed JSON"),
            ("[1", Code::BadJson, "malformed JSON"),
            ("nul", Code::BadJson, "malformed JSON"),
            ("", Code::BadJson, "malformed JSON"),
            ("Vocals", Code::BadJson, "malformed JSON"),
            (r#""Vocals"#, Code::BadJson, "malformed JSON"),
            (r#""Vocals" x"#, Code::BadJson, "trailing data"),
            (r#""a" "b""#, Code::BadJson, "trailing data"),
        ] {
            let line = format!("PUT /api/v1/state/mixes/0/name {v}");
            assert_eq!(parse(&line), Err(err(code, msg)), "{line}");
        }
    }

    #[test]
    fn numbers_are_the_readers_numbers() {
        // what `Reader::number` (`str::parse::<f32>` on `-+.eE0-9`) takes, and what it does not
        for t in ["0", "42", "-1", "+1", "1.", ".5", "1.5", "1e5", "1E-5", "-.5e+3", "007"] {
            assert!(is_number(t), "{t}");
            assert!(t.parse::<f32>().is_ok(), "{t}");
        }
        for t in ["", "-", "+", ".", "e5", "1e", "1e+", "1-2", "1.2.3", "--1", "1x"] {
            assert!(!is_number(t), "{t}");
            assert!(t.parse::<f32>().is_err(), "{t}");
        }
    }

    #[test]
    fn other_paths_and_methods_are_refused() {
        assert_eq!(parse(r#"PUT /api/v1/state/mixes/15/name "Mix 16""#),
            Ok(Request::MixName {mix:15,name:*b"Mix 16  "}));
        let no_path = Err(err(Code::BadPath, "no such path"));
        for p in [
            "/api/v1/state/mixes/16/name",
            "/api/v1/state/mixes/255/name",
            "/api/v1/state/mixes/-1/name",
            "/api/v1/state/mixes/01/name",
            "/api/v1/state/mixes//name",
            "/api/v1/state/mixes/x/name",
            "/api/v1/state/mixes/0/color",
            "/api/v1/state/mixes/0",
            "/mixes/0/name",
            "/api/v1/state/mixes/0/name/",
        ] {
            assert_eq!(parse(&format!(r#"PUT {p} "Vocals""#)), no_path, "{p}");
        }
        let method = Err(err(Code::BadPath, "method not allowed"));
        for l in [r#"POST /api/v1/state/mixes/0/name "Vocals""#, r#"put /api/v1/state/mixes/0/name "Vocals""#, "GET /api/v1/state", "hello"] {
            assert_eq!(parse(l), method, "{l}");
        }
        assert_eq!(parse("PUT"), no_path);
    }

    #[test]
    fn lines_are_split_at_newlines() {
        let mut b = LineBuf::new();
        let mut got = std::vec::Vec::new();
        for &c in b"PUT a\r\n\n  \r\nPUT b\nPU".iter().chain(b"T c\n") {
            if let Some(l) = b.push(c) {
                got.push(match l {
                    Line::Text(s) => std::string::String::from(s),
                    Line::NotText => "<not text>".into(),
                    Line::TooLong => "<too long>".into(),
                });
            }
        }
        assert_eq!(got, ["PUT a\r", "PUT b", "PUT c"]);
        // an overlong line is dropped whole, and the next one is whole again
        for _ in 0..MAX_LINE + 5 {
            assert_eq!(b.push(b'x'), None);
        }
        assert_eq!(b.push(b'\n'), Some(Line::TooLong));
        for &c in b"ok" {
            b.push(c);
        }
        assert_eq!(b.push(b'\n'), Some(Line::Text("ok")));
        for &c in &[0xFFu8, 0xFE] {
            b.push(c);
        }
        assert_eq!(b.push(b'\n'), Some(Line::NotText));
    }
}
