// SPDX-License-Identifier: AGPL-3.0-or-later
//! The line-oriented configuration protocol shared by `usb_config` (CDC port)
//! and `uart_config` (LPUART6).  Transport-agnostic: the caller feeds bytes,
//! gets a `Reply` to send.  Included from the binaries with `#[path]`.
//!
//! Commands (CR/LF terminated, `> ` prompt):
//! `help` | `version` | `uptime` | `echo <text>` | `log <text>` | `stats`.

#![allow(dead_code)]

pub const LINE_MAX: usize = 128;

#[derive(Default)]
pub struct Stats {
    pub rx_bytes: u32,
    pub tx_bytes: u32,
    pub lines: u32,
    pub unknown: u32,
}

/// Small append-only text buffer for one response.
pub struct Reply {
    buf: [u8; 512],
    pub len: usize,
}

impl Reply {
    pub fn new() -> Self {
        Reply { buf: [0; 512], len: 0 }
    }
    pub fn push(&mut self, s: &[u8]) {
        let n = s.len().min(self.buf.len() - self.len);
        self.buf[self.len..self.len + n].copy_from_slice(&s[..n]);
        self.len += n;
    }
    pub fn push_u64(&mut self, mut v: u64) {
        let mut tmp = [0u8; 20];
        let mut i = tmp.len();
        if v == 0 {
            i -= 1;
            tmp[i] = b'0';
        }
        while v > 0 {
            i -= 1;
            tmp[i] = b'0' + (v % 10) as u8;
            v /= 10;
        }
        self.push(&tmp[i..]);
    }
    pub fn line(&mut self, s: &[u8]) {
        self.push(s);
        self.push(b"\r\n");
    }
    pub fn as_bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }
}

pub fn trim(s: &[u8]) -> &[u8] {
    let start = s.iter().position(|b| !b.is_ascii_whitespace()).unwrap_or(s.len());
    let end = s.iter().rposition(|b| !b.is_ascii_whitespace()).map_or(start, |e| e + 1);
    &s[start..end.max(start)]
}

/// The greeting sent when a terminal attaches.
pub fn greeting(transport: &[u8]) -> Reply {
    let mut r = Reply::new();
    r.push(b"osrf-teensy41 config channel (");
    r.push(transport);
    r.line(b"); type help");
    r.push(b"> ");
    r
}

/// Handle one complete line.  `uptime_us` is the board's clock; `transport`
/// and `extra` are appended to `version` / `stats` so the two channels are
/// distinguishable on the host.
pub fn handle_line(line: &[u8], uptime_us: u64, stats: &mut Stats, transport: &[u8], extra: &[u8]) -> Reply {
    let mut r = Reply::new();
    let line = trim(line);
    let (cmd, arg) = match line.iter().position(|b| *b == b' ') {
        Some(i) => (&line[..i], trim(&line[i + 1..])),
        None => (line, &line[..0]),
    };
    stats.lines += 1;
    match cmd {
        b"" => {}
        b"help" | b"?" => {
            r.line(b"commands: help | version | uptime | echo <text> | log <text> | stats");
        }
        b"version" => {
            r.push(b"osrf-board-teensy41 ");
            r.push(env!("CARGO_PKG_VERSION").as_bytes());
            r.push(b" (Teensy 4.1 / i.MX RT1062), config over ");
            r.line(transport);
        }
        b"uptime" => {
            r.push(b"uptime ");
            r.push_u64(uptime_us / 1_000_000);
            r.push(b".");
            let ms = (uptime_us / 1000) % 1000;
            if ms < 100 {
                r.push(b"0");
            }
            if ms < 10 {
                r.push(b"0");
            }
            r.push_u64(ms);
            r.line(b" s");
        }
        b"echo" => {
            r.line(arg);
        }
        b"log" => {
            // Shows the channels are independent: the text lands on the defmt log.
            defmt::info!("config channel says: {=[u8]:a}", arg);
            r.line(b"logged");
        }
        b"stats" => {
            r.push(b"rx_bytes ");
            r.push_u64(stats.rx_bytes as u64);
            r.push(b" tx_bytes ");
            r.push_u64(stats.tx_bytes as u64);
            r.push(b" lines ");
            r.push_u64(stats.lines as u64);
            r.push(b" unknown ");
            r.push_u64(stats.unknown as u64);
            r.push(b" ");
            r.line(extra);
        }
        _ => {
            stats.unknown += 1;
            r.line(b"unknown command (try help)");
        }
    }
    r.push(b"> ");
    r
}

/// Byte-at-a-time line assembly.  Returns `Some(line)` when a line completed.
pub struct LineBuf {
    line: [u8; LINE_MAX],
    len: usize,
}

impl LineBuf {
    pub const fn new() -> Self {
        LineBuf { line: [0; LINE_MAX], len: 0 }
    }
    /// Feed one byte; a completed line is returned as a slice into the buffer.
    pub fn push(&mut self, b: u8) -> Option<&[u8]> {
        match b {
            b'\r' | b'\n' => {
                if self.len > 0 || b == b'\r' {
                    let n = self.len;
                    self.len = 0;
                    return Some(&self.line[..n]);
                }
                None
            }
            0x08 | 0x7F => {
                self.len = self.len.saturating_sub(1);
                None
            }
            _ => {
                if self.len < LINE_MAX {
                    self.line[self.len] = b;
                    self.len += 1;
                }
                None
            }
        }
    }
}
