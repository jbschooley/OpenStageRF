// SPDX-License-Identifier: AGPL-3.0-or-later
//! HTTP/1.1 and WebSocket (RFC 6455) pieces without allocation, for a server on a small TCP
//! stack (the VisionCB rack's M4, `docs/control/VISIONCB_HTTP_API.md` §7 stage C): a request
//! head parser that works on the bytes waiting in a socket, response heads, chunked transfer
//! framing, the WebSocket accept key (SHA-1, base64) and frame headers.  The host mock has its
//! own std versions (`tools/control_mock/src/net.rs`); the known-answer tests are the same.

use core::fmt::{self, Write};

/// The parts of a request head the API uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Head<'a> {
    pub method: &'a str,
    /// The path, before any `?`, not percent-decoded (the API's paths need no escapes).
    pub path: &'a str,
    /// After the `?` (empty without one).
    pub query: &'a str,
    pub content_length: usize,
    /// `Upgrade: websocket`.
    pub upgrade: bool,
    pub ws_key: Option<&'a str>,
    /// `Connection: close`.
    pub close: bool,
    /// `If-None-Match` (a cached file's ETag, as sent: quoted).
    pub if_none_match: Option<&'a str>,
    /// `Authorization` (the API password, `crate::settings::header_password`).
    pub authorization: Option<&'a str>,
    /// `Cookie` (the web UI's session, `crate::settings::cookie_session`).
    pub cookie: Option<&'a str>,
    /// `Origin` and `Host` (a cookie's writes come from the rack's own page only).
    pub origin: Option<&'a str>,
    pub host: Option<&'a str>,
    /// Bytes of the head, the blank line included: the body starts here.
    pub len: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeadError {
    /// Not HTTP/1.x, or a malformed line.
    Malformed,
    /// More than [`MAX_HEADERS`] header lines.
    TooManyHeaders,
    /// A `Content-Length` over [`MAX_CONTENT_LENGTH`] (or past any integer).
    TooLarge,
}

pub const MAX_HEADERS: usize = 32;
/// The longest body [`parse_head`] takes: far over any buffer the rack has, and far under a
/// 32-bit `usize`'s range, so `len + content_length` cannot overflow.
pub const MAX_CONTENT_LENGTH: usize = 65536;

/// Parses the request head at the start of `buf`.  `Ok(None)` while the blank line has not
/// arrived yet.
pub fn parse_head(buf: &[u8]) -> Result<Option<Head<'_>>, HeadError> {
    let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Ok(None);
    };
    let text = core::str::from_utf8(&buf[..end]).map_err(|_| HeadError::Malformed)?;
    let mut lines = text.split("\r\n");
    let first = lines.next().ok_or(HeadError::Malformed)?;
    let mut parts = first.split(' ');
    let (Some(method), Some(target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(HeadError::Malformed);
    };
    if method.is_empty() || !target.starts_with('/') || !version.starts_with("HTTP/1.") {
        return Err(HeadError::Malformed);
    }
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let mut h = Head {
        method,
        path,
        query,
        content_length: 0,
        upgrade: false,
        ws_key: None,
        close: false,
        if_none_match: None,
        authorization: None,
        cookie: None,
        origin: None,
        host: None,
        len: end + 4,
    };
    for (n, line) in lines.enumerate() {
        if n >= MAX_HEADERS {
            return Err(HeadError::TooManyHeaders);
        }
        let (k, v) = line.split_once(':').ok_or(HeadError::Malformed)?;
        let (k, v) = (k.trim(), v.trim());
        if k.eq_ignore_ascii_case("content-length") {
            h.content_length = content_length(v)?;
        } else if k.eq_ignore_ascii_case("upgrade") {
            h.upgrade = v.eq_ignore_ascii_case("websocket");
        } else if k.eq_ignore_ascii_case("sec-websocket-key") {
            h.ws_key = Some(v);
        } else if k.eq_ignore_ascii_case("connection") {
            h.close = v.split(',').any(|t| t.trim().eq_ignore_ascii_case("close"));
        } else if k.eq_ignore_ascii_case("if-none-match") {
            h.if_none_match = Some(v);
        } else if k.eq_ignore_ascii_case("authorization") {
            h.authorization = Some(v);
        } else if k.as_bytes().eq_ignore_ascii_case(&SESSION_HEADERS[..6]) {
            h.cookie = Some(v);
        } else if k.as_bytes().eq_ignore_ascii_case(&SESSION_HEADERS[6..12]) {
            h.origin = Some(v);
        } else if k.as_bytes().eq_ignore_ascii_case(&SESSION_HEADERS[12..]) {
            h.host = Some(v);
        }
    }
    Ok(Some(h))
}

/// `Cookie`, `Origin`, `Host` (a named static, not literals: the M4's code TCM is full, its
/// memory.x keeps this crate's named rodata in OCRAM).
static SESSION_HEADERS: [u8; 16] = *b"cookieoriginhost";

/// A `Content-Length` value: digits only, at most [`MAX_CONTENT_LENGTH`].
fn content_length(v: &str) -> Result<usize, HeadError> {
    if v.is_empty() || !v.bytes().all(|c| c.is_ascii_digit()) {
        return Err(HeadError::Malformed);
    }
    let mut n: usize = 0;
    for c in v.bytes() {
        n = n * 10 + (c - b'0') as usize;
        if n > MAX_CONTENT_LENGTH {
            return Err(HeadError::TooLarge);
        }
    }
    Ok(n)
}

/// The value of `key` in a query string (`a=1&b=2`), if present.
pub fn query_get<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    query.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        (k == key).then_some(v)
    })
}

/// `?confirm=1` / `?confirm=true`.
pub fn query_flag(query: &str, key: &str) -> bool {
    matches!(query_get(query, key), Some("1" | "true"))
}

/// 431's reason (a named static: the M4 keeps this crate's named rodata in its OCRAM, literals
/// in its full code TCM; `rack_server::AUTH_TEXT`).
static HEAD_TOO_LARGE: [u8; 31] = *b"Request Header Fields Too Large";

pub fn reason(code: u16) -> &'static str {
    match code {
        431 => core::str::from_utf8(&HEAD_TOO_LARGE).unwrap_or("Status"),
        101 => "Switching Protocols",
        200 => "OK",
        304 => "Not Modified",
        202 => "Accepted",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        412 => "Precondition Failed",
        413 => "Payload Too Large",
        501 => "Not Implemented",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Status",
    }
}

/// A JSON response head with a known body length.  `close` adds `Connection: close`.
pub fn write_head<W: Write>(
    w: &mut W,
    code: u16,
    content_length: Option<usize>,
    etag: Option<u32>,
    close: bool,
) -> fmt::Result {
    write_head_with(w, code, content_length, etag, close, "")
}

/// [`write_head`] with `extra` header lines (each ending in CRLF) before the blank line.
pub fn write_head_with<W: Write>(
    w: &mut W,
    code: u16,
    content_length: Option<usize>,
    etag: Option<u32>,
    close: bool,
    extra: &str,
) -> fmt::Result {
    write!(
        w,
        "HTTP/1.1 {code} {}\r\nContent-Type: application/json\r\nCache-Control: no-cache\r\n",
        reason(code)
    )?;
    match content_length {
        Some(n) => write!(w, "Content-Length: {n}\r\n")?,
        None => w.write_str("Transfer-Encoding: chunked\r\n")?,
    }
    if let Some(rev) = etag {
        write!(w, "ETag: \"{rev}\"\r\n")?;
    }
    if close {
        w.write_str("Connection: close\r\n")?;
    }
    w.write_str(extra)?;
    w.write_str("\r\n")
}

/// A static file's response head: stored gzipped, so always `Content-Encoding: gzip` (every
/// browser asks for it); `no-cache` with the ETag, so a page load after a firmware update gets
/// the new files and one before it a `304`.  `body_len` `None` = `304 Not Modified` (no body).
pub fn write_file_head<W: Write>(w: &mut W, content_type: &str, body_len: Option<usize>, etag: &str, close: bool) -> fmt::Result {
    match body_len {
        Some(n) => write!(
            w,
            "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Encoding: gzip\r\nContent-Length: {n}\r\n"
        )?,
        None => w.write_str("HTTP/1.1 304 Not Modified\r\n")?,
    }
    write!(w, "Cache-Control: no-cache\r\nETag: \"{etag}\"\r\n")?;
    if close {
        w.write_str("Connection: close\r\n")?;
    }
    w.write_str("\r\n")
}

/// Room a chunk's framing takes: up to four hex digits, CRLF, and the CRLF after the data.
pub const CHUNK_OVERHEAD: usize = 8;
/// The last chunk of a chunked body.
pub const LAST_CHUNK: &[u8] = b"0\r\n\r\n";

/// Writes the size line of a chunk of `n` (< 65536) bytes into `out`; returns its length.
pub fn chunk_size_line(n: usize, out: &mut [u8; 6]) -> usize {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut k = 0;
    let mut started = false;
    for shift in [12u32, 8, 4, 0] {
        let d = (n >> shift) & 0xF;
        if d != 0 || started || shift == 0 {
            out[k] = HEX[d];
            k += 1;
            started = true;
        }
    }
    out[k] = b'\r';
    out[k + 1] = b'\n';
    k + 2
}

// --- WebSocket ------------------------------------------------------------------------------

const WS_GUID: &[u8] = b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

/// SHA-1 (FIPS 180-4), only for the handshake's accept key: `key` + the GUID, each at most
/// 64 bytes.
fn sha1_parts(parts: &[&[u8]]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let total: usize = parts.iter().map(|p| p.len()).sum();
    let mut block = [0u8; 64];
    let mut fill = 0;
    let compress = |block: &[u8; 64], h: &mut [u32; 5]| {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([block[4 * i], block[4 * i + 1], block[4 * i + 2], block[4 * i + 3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for (i, wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5A827999),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6u32),
            };
            let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(*wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = t;
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e]) {
            *x = x.wrapping_add(y);
        }
    };
    for p in parts {
        for &byte in p.iter() {
            block[fill] = byte;
            fill += 1;
            if fill == 64 {
                compress(&block, &mut h);
                fill = 0;
            }
        }
    }
    block[fill] = 0x80;
    fill += 1;
    if fill > 56 {
        block[fill..].fill(0);
        compress(&block, &mut h);
        fill = 0;
    }
    block[fill..56].fill(0);
    block[56..].copy_from_slice(&((total as u64) * 8).to_be_bytes());
    compress(&block, &mut h);
    let mut out = [0u8; 20];
    for (i, v) in h.iter().enumerate() {
        out[4 * i..4 * i + 4].copy_from_slice(&v.to_be_bytes());
    }
    out
}

/// Standard base64 of `data` into `out`; returns the length (`4 * ceil(len / 3)`).
pub fn base64(data: &[u8], out: &mut [u8]) -> usize {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut k = 0;
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for j in 0..4 {
            out[k] = if j <= c.len() { T[(n >> (18 - 6 * j) & 63) as usize] } else { b'=' };
            k += 1;
        }
    }
    k
}

/// `Sec-WebSocket-Accept` for a client's `Sec-WebSocket-Key`.
pub fn accept_key(key: &str) -> [u8; 28] {
    let mut out = [0u8; 28];
    base64(&sha1_parts(&[key.as_bytes(), WS_GUID]), &mut out);
    out
}

/// The `101 Switching Protocols` answer.
pub fn write_upgrade<W: Write>(w: &mut W, key: &str) -> fmt::Result {
    let accept = accept_key(key);
    w.write_str("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ")?;
    w.write_str(core::str::from_utf8(&accept).map_err(|_| fmt::Error)?)?;
    w.write_str("\r\n\r\n")
}

pub mod op {
    pub const CONTINUATION: u8 = 0x0;
    pub const TEXT: u8 = 0x1;
    pub const BINARY: u8 = 0x2;
    pub const CLOSE: u8 = 0x8;
    pub const PING: u8 = 0x9;
    pub const PONG: u8 = 0xA;
}

/// One client frame's header, as [`parse_frame`] found it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Frame {
    pub fin: bool,
    pub opcode: u8,
    pub mask: [u8; 4],
    /// The payload's offset and length in the buffer.
    pub start: usize,
    pub len: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameError {
    /// Clients must mask their frames (RFC 6455 §5.1).
    Unmasked,
    /// Longer than the caller allows.
    TooLong,
}

/// The frame at the start of `buf`; `Ok(None)` until all of it has arrived.
pub fn parse_frame(buf: &[u8], max_payload: usize) -> Result<Option<Frame>, FrameError> {
    if buf.len() < 2 {
        return Ok(None);
    }
    let fin = buf[0] & 0x80 != 0;
    let opcode = buf[0] & 0x0F;
    if buf[1] & 0x80 == 0 {
        return Err(FrameError::Unmasked);
    }
    let (len, mut at) = match buf[1] & 0x7F {
        126 => {
            if buf.len() < 4 {
                return Ok(None);
            }
            (u16::from_be_bytes([buf[2], buf[3]]) as u64, 4)
        }
        127 => {
            if buf.len() < 10 {
                return Ok(None);
            }
            (u64::from_be_bytes(buf[2..10].try_into().unwrap_or([0xFF; 8])), 10)
        }
        n => (n as u64, 2),
    };
    if len > max_payload as u64 {
        return Err(FrameError::TooLong);
    }
    if buf.len() < at + 4 {
        return Ok(None);
    }
    let mask = [buf[at], buf[at + 1], buf[at + 2], buf[at + 3]];
    at += 4;
    let len = len as usize;
    if buf.len() - at < len {
        return Ok(None);
    }
    Ok(Some(Frame { fin, opcode, mask, start: at, len }))
}

/// Unmasks a payload in place.
pub fn unmask(payload: &mut [u8], mask: [u8; 4]) {
    for (i, b) in payload.iter_mut().enumerate() {
        *b ^= mask[i % 4];
    }
}

/// A server frame header (unmasked, final) for a payload of `len` bytes; returns its length.
pub fn frame_header(opcode: u8, len: usize, out: &mut [u8; 4]) -> Option<usize> {
    out[0] = 0x80 | opcode;
    if len < 126 {
        out[1] = len as u8;
        Some(2)
    } else if len < 65536 {
        out[1] = 126;
        out[2..4].copy_from_slice(&(len as u16).to_be_bytes());
        Some(4)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::BufWriter;

    #[test]
    fn rfc6455_example_key() {
        // RFC 6455 §1.3
        assert_eq!(&accept_key("dGhlIHNhbXBsZSBub25jZQ=="), b"s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
    }

    #[test]
    fn sha1_and_base64_vectors() {
        let mut b = [0u8; 64];
        let n = base64(&sha1_parts(&[b"abc"]), &mut b);
        assert_eq!(&b[..n], b"qZk+NkcGgWq6PiVxeFDCbJzQ2J0=");
        // a message over one block, split across the parts
        let n = base64(&sha1_parts(&[b"abcdbcdecdefdefgefghfghighij", b"hijkijkljklmklmnlmnomnopnopq"]), &mut b);
        // FIPS 180 example 2: 84983e44 1c3bd26e baae4aa1 f95129e5 e54670f1
        assert_eq!(&b[..n], b"hJg+RBw70m66rkqh+VEp5eVGcPE=");
        for (input, want) in [(&b"f"[..], &b"Zg=="[..]), (b"fo", b"Zm8="), (b"foo", b"Zm9v")] {
            let n = base64(input, &mut b);
            assert_eq!(&b[..n], want);
        }
    }

    #[test]
    fn request_heads() {
        assert_eq!(parse_head(b"GET /api/v1/info HTTP/1.1\r\nHost: x\r\n"), Ok(None));
        let h = parse_head(b"PUT /api/v1/state/mixes/0/name?confirm=1 HTTP/1.1\r\nHost: r\r\ncontent-length: 7\r\nConnection: keep-alive, close\r\n\r\n\"Vox\"xx")
            .unwrap()
            .unwrap();
        assert_eq!((h.method, h.path, h.query, h.content_length, h.close), ("PUT", "/api/v1/state/mixes/0/name", "confirm=1", 7, true));
        assert!(query_flag(h.query, "confirm"));
        assert_eq!(&b"PUT /api/v1/state/mixes/0/name?confirm=1 HTTP/1.1\r\nHost: r\r\ncontent-length: 7\r\nConnection: keep-alive, close\r\n\r\n"[..].len(), &h.len);
        let ws = parse_head(b"GET /api/v1/ws HTTP/1.1\r\nUpgrade: WebSocket\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n").unwrap().unwrap();
        assert!(ws.upgrade && !ws.close);
        assert_eq!(ws.ws_key, Some("dGhlIHNhbXBsZSBub25jZQ=="));
        assert_eq!(parse_head(b"GET / HTTP/2\r\n\r\n"), Err(HeadError::Malformed));
        assert_eq!(parse_head(b"GET /x HTTP/1.1\r\nContent-Length: lots\r\n\r\n"), Err(HeadError::Malformed));
        assert_eq!(query_get("carrier=1&x", "carrier"), Some("1"));
        assert_eq!(query_get("carrier=1&x", "y"), None);
        let c = parse_head(b"GET /app.js HTTP/1.1\r\nIf-None-Match: \"0badf00d\"\r\n\r\n").unwrap().unwrap();
        assert_eq!(c.if_none_match, Some("\"0badf00d\""));
    }

    #[test]
    fn absurd_content_lengths_are_refused() {
        // usize::MAX on the host, u32::MAX (the M4's usize::MAX) and around it, and past u64
        for v in ["18446744073709551615", "4294967295", "4294967296", "4294967294", "99999999999999999999999999"] {
            let mut b = [0u8; 128];
            let mut w = BufWriter::new(&mut b);
            write!(w, "PUT /x HTTP/1.1\r\nContent-Length: {v}\r\n\r\n").unwrap();
            assert_eq!(parse_head(w.as_str().as_bytes()), Err(HeadError::TooLarge), "{v}");
        }
        let h = parse_head(b"PUT /x HTTP/1.1\r\nContent-Length: 65536\r\n\r\n").unwrap().unwrap();
        assert_eq!(h.content_length, MAX_CONTENT_LENGTH);
        assert_eq!(parse_head(b"PUT /x HTTP/1.1\r\nContent-Length: 65537\r\n\r\n"), Err(HeadError::TooLarge));
        assert_eq!(parse_head(b"PUT /x HTTP/1.1\r\nContent-Length: -1\r\n\r\n"), Err(HeadError::Malformed));
    }

    #[test]
    fn heads_and_chunks() {
        let mut b = [0u8; 256];
        let mut w = BufWriter::new(&mut b);
        write_head(&mut w, 200, None, Some(4), false).unwrap();
        assert_eq!(w.as_str(), "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nCache-Control: no-cache\r\nTransfer-Encoding: chunked\r\nETag: \"4\"\r\n\r\n");
        let mut w = BufWriter::new(&mut b);
        write_file_head(&mut w, "text/css; charset=utf-8", Some(2691), "0badf00d", false).unwrap();
        assert_eq!(w.as_str(), "HTTP/1.1 200 OK\r\nContent-Type: text/css; charset=utf-8\r\nContent-Encoding: gzip\r\nContent-Length: 2691\r\nCache-Control: no-cache\r\nETag: \"0badf00d\"\r\n\r\n");
        let mut w = BufWriter::new(&mut b);
        write_file_head(&mut w, "text/css; charset=utf-8", None, "0badf00d", true).unwrap();
        assert_eq!(w.as_str(), "HTTP/1.1 304 Not Modified\r\nCache-Control: no-cache\r\nETag: \"0badf00d\"\r\nConnection: close\r\n\r\n");
        let mut s = [0u8; 6];
        let n = chunk_size_line(0x1a2, &mut s);
        assert_eq!(&s[..n], b"1a2\r\n");
        let n = chunk_size_line(5, &mut s);
        assert_eq!(&s[..n], b"5\r\n");
        let n = chunk_size_line(0xffff, &mut s);
        assert_eq!(&s[..n], b"ffff\r\n");
    }

    #[test]
    fn frames() {
        // RFC 6455 §5.7: a masked "Hello"
        let mut f = [0x81u8, 0x85, 0x37, 0xfa, 0x21, 0x3d, 0x7f, 0x9f, 0x4d, 0x51, 0x58];
        assert_eq!(parse_frame(&f[..6], 125), Ok(None));
        let fr = parse_frame(&f, 125).unwrap().unwrap();
        assert_eq!((fr.fin, fr.opcode, fr.start, fr.len), (true, op::TEXT, 6, 5));
        unmask(&mut f[6..11], fr.mask);
        assert_eq!(&f[6..11], b"Hello");
        assert_eq!(parse_frame(&[0x81, 0x05, b'H'], 125), Err(FrameError::Unmasked));
        assert_eq!(parse_frame(&[0x81, 0xFE, 0x10, 0x00], 1024), Err(FrameError::TooLong));
        let mut h = [0u8; 4];
        assert_eq!(frame_header(op::TEXT, 5, &mut h), Some(2));
        assert_eq!(&h[..2], &[0x81, 5]);
        assert_eq!(frame_header(op::BINARY, 300, &mut h), Some(4));
        assert_eq!(h, [0x82, 126, 1, 44]);
    }
}
