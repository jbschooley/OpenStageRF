// SPDX-License-Identifier: AGPL-3.0-or-later
#![no_std]
#![allow(async_fn_in_trait)]
//! Bench smart panel: bounded command-level pages and input events, never audio or RF.
//! The Pico owns its UI; the host validates explicit commands. Legacy pages remain for migration.

#[cfg(feature = "update")]
pub mod update;
#[cfg(feature = "graphics")]
pub mod graphics;
/// Reusable presentation components shared by the live UI and preview tool.
/// Device writes remain capability-checked at the semantic host boundary.
#[cfg(feature = "graphics")]
pub mod design;
#[cfg(feature = "rack-ui")]
pub mod layouts;
#[cfg(feature = "rack-ui")]
pub mod mode_catalog;
pub mod host;
pub mod frequency;
pub mod reply;
#[cfg(feature = "rack-ui")]
pub mod rack;
#[cfg(feature = "rack-ui")]
pub mod grid;
#[cfg(feature = "rack-ui")]
pub mod picker;
#[cfg(feature = "rack-ui")]
pub mod name;
#[cfg(feature = "rack-ui")]
pub mod state;
#[cfg(feature = "rack-ui")]
pub mod chanplan;
#[cfg(feature = "rack-ui")]
pub mod system;

pub const ADDRESS: u8 = 0x42;
pub const ROWS: usize = 12;
pub const COLS: usize = 25;
pub const PAGE_BYTES: usize = 512;
pub const CHUNK: usize = 16;
pub const CHUNKS: usize = PAGE_BYTES / CHUNK;
pub const EVENT_TTL_MS: u32 = 2000;
pub const FRAME_TTL_MS: u32 = 3000;
pub const IDENT: u8 = 0;
pub const BEGIN: u8 = 0x0f;
pub const DATA: u8 = 0x10;
pub const COMMIT: u8 = 0x11;
pub const EVENT: u8 = 0x20;
pub const ACK: u8 = 0x21;

pub fn crc16(bytes: &[u8]) -> u16 {
    let mut crc = 0xffff;
    for &b in bytes {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x1021
            } else {
                crc << 1
            };
        }
    }
    crc
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Page {
    pub bytes: [u8; PAGE_BYTES],
}
impl Page {
    pub const fn empty() -> Self {
        Self {
            bytes: [0; PAGE_BYTES],
        }
    }
    pub fn new(session: u32, sequence: u32) -> Self {
        let mut p = Self::empty();
        p.bytes[0] = 1;
        p.bytes[1] = ROWS as u8;
        p.bytes[2..6].copy_from_slice(&sequence.to_le_bytes());
        p.bytes[6..10].copy_from_slice(&session.to_le_bytes());
        p
    }
    pub fn session(&self) -> u32 {
        u32::from_le_bytes(self.bytes[6..10].try_into().unwrap())
    }
    pub fn sequence(&self) -> u32 {
        u32::from_le_bytes(self.bytes[2..6].try_into().unwrap())
    }
    /// RGB565 and printable ASCII; the host handles names/layout and localization.
    pub fn set_row(&mut self, row: usize, color: u16, text: &str) -> Result<(), Error> {
        if row >= ROWS || text.len() > COLS || !text.bytes().all(|b| (32..=126).contains(&b)) {
            return Err(Error::Format);
        }
        let at = 16 + row * 28;
        self.bytes[at..at + 28].fill(0);
        self.bytes[at..at + 2].copy_from_slice(&color.to_le_bytes());
        self.bytes[at + 2] = text.len() as u8;
        self.bytes[at + 3..at + 3 + text.len()].copy_from_slice(text.as_bytes());
        Ok(())
    }
    pub fn row(&self, row: usize) -> (u16, &str) {
        let at = 16 + row * 28;
        let n = (self.bytes[at + 2] as usize).min(COLS);
        (
            u16::from_le_bytes([self.bytes[at], self.bytes[at + 1]]),
            core::str::from_utf8(&self.bytes[at + 3..at + 3 + n]).unwrap_or("Invalid text"),
        )
    }
    fn valid(&self) -> bool {
        #[cfg(feature = "rack-ui")]
        if self.bytes[0] == 2 {
            return self.bytes[1] == 0
                && self.session() != 0
                && self.sequence() != 0
                && state::decode(&self.bytes[16..]).is_ok();
        }
        self.bytes[0] == 1
            && self.bytes[1] == ROWS as u8
            && self.session() != 0
            && self.sequence() != 0
            && (0..ROWS).all(|row| {
                let at = 16 + row * 28;
                let n = self.bytes[at + 2] as usize;
                n <= COLS
                    && self.bytes[at + 3..at + 3 + n]
                        .iter()
                        .all(|b| (32..=126).contains(b))
            })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Format,
    Incomplete,
    Checksum,
    Sequence,
}

#[derive(Clone, Copy)]
struct Input {
    sequence: u16,
    code: u8,
    at: u32,
}

/// Externally serialized model; the runtime shares it through short mutex borrows.
pub struct Panel {
    pub page: Page,
    stage: Page,
    written: u64,
    received: Option<u32>,
    events: [Input; 8],
    count: usize,
    next: u16,
    pub dropped: u16,
    pub rejected: u16,
    register: u8,
}
impl Panel {
    pub const fn new() -> Self {
        Self {
            page: Page::empty(),
            stage: Page::empty(),
            written: 0,
            received: None,
            events: [Input {
                sequence: 0,
                code: 0,
                at: 0,
            }; 8],
            count: 0,
            next: 1,
            dropped: 0,
            rejected: 0,
            register: IDENT,
        }
    }
    pub fn fresh(&self, now: u32) -> bool {
        self.received
            .map_or(false, |t| now.wrapping_sub(t) < FRAME_TTL_MS)
    }
    pub fn input(&mut self, code: u8, now: u32) {
        self.expire(now);
        if !(1..=9).contains(&(code & 0x7f)) || !self.fresh(now) {
            return;
        }
        if self.count == self.events.len() {
            self.dropped = self.dropped.saturating_add(1);
            return;
        }
        self.events[self.count] = Input {
            sequence: self.next,
            code,
            at: now,
        };
        self.count += 1;
        self.next = self.next.wrapping_add(1).max(1);
    }
    pub fn expire(&mut self, now: u32) {
        if !self.fresh(now) {
            self.count = 0;
            return;
        }
        while self.count > 0 && now.wrapping_sub(self.events[0].at) >= EVENT_TTL_MS {
            self.pop();
        }
    }
    pub fn interrupt(&self) -> bool {
        self.count > 0
    }
    fn pop(&mut self) {
        self.events.copy_within(1..self.count, 0);
        self.count -= 1;
    }
    /// Returns true only for a complete, validated page commit. No partial frames become visible.
    pub fn write(&mut self, bytes: &[u8], now: u32) -> Result<bool, Error> {
        let result = self.write_inner(bytes, now);
        if result.is_err() {
            self.rejected = self.rejected.wrapping_add(1);
        }
        result
    }
    fn write_inner(&mut self, bytes: &[u8], now: u32) -> Result<bool, Error> {
        self.expire(now);
        match bytes {
            [reg] if matches!(*reg, IDENT | EVENT) => {
                self.register = *reg;
                Ok(false)
            }
            [BEGIN] => {
                self.written = 0;
                self.stage = Page::empty();
                Ok(false)
            }
            [DATA, index, payload @ ..] if (*index as usize) < CHUNKS && payload.len() == CHUNK => {
                let at = *index as usize * CHUNK;
                self.stage.bytes[at..at + CHUNK].copy_from_slice(payload);
                self.written |= 1 << index;
                Ok(false)
            }
            [COMMIT, lo, hi] => {
                let len=if self.written==(1u64<<22)-1 {352} else {PAGE_BYTES};
                if self.written != (1u64 << (len/CHUNK)) - 1 {
                    return Err(Error::Incomplete);
                }
                if crc16(&self.stage.bytes[..len]) != u16::from_le_bytes([*lo, *hi]) {
                    return Err(Error::Checksum);
                }
                if !self.stage.valid() {
                    return Err(Error::Format);
                }
                let same_session = self.stage.session() == self.page.session();
                let delta = self.stage.sequence().wrapping_sub(self.page.sequence());
                if same_session && (delta == 0 || delta >= 0x8000_0000) {
                    return Err(Error::Sequence);
                }
                if !same_session {
                    self.count = 0;
                }
                self.page = self.stage;
                self.written = 0;
                self.received = Some(now);
                Ok(true)
            }
            [ACK, lo, hi] => {
                if self.count > 0 && self.events[0].sequence == u16::from_le_bytes([*lo, *hi]) {
                    self.pop();
                }
                Ok(false)
            }
            _ => Err(Error::Format),
        }
    }
    pub fn read(&mut self, now: u32) -> [u8; 16] {
        self.expire(now);
        let mut out = [0; 16];
        if self.register == EVENT {
            if self.count > 0 {
                let e = self.events[0];
                out[0..2].copy_from_slice(&e.sequence.to_le_bytes());
                out[2] = e.code;
                out[3..5].copy_from_slice(&(now.wrapping_sub(e.at) as u16).to_le_bytes());
                out[5..9].copy_from_slice(&self.page.session().to_le_bytes());
            }
        } else {
            out[..4].copy_from_slice(b"OSFP");
            out[4] = 1;
            out[5] = self.count as u8;
            out[6..8].copy_from_slice(&self.dropped.to_le_bytes());
            out[8..10].copy_from_slice(&self.rejected.to_le_bytes());
            out[10..14].copy_from_slice(&self.page.sequence().to_le_bytes());
        }
        let crc = crc16(&out[..14]);
        out[14..].copy_from_slice(&crc.to_le_bytes());
        out
    }
}
impl Default for Panel {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn stage(panel: &mut Panel, page: Page, now: u32) -> Result<bool, Error> {
        panel.write(&[BEGIN], now)?;
        for (i, data) in page.bytes.chunks(CHUNK).enumerate() {
            let mut packet = [0; CHUNK + 2];
            packet[0] = DATA;
            packet[1] = i as u8;
            packet[2..].copy_from_slice(data);
            panel.write(&packet, now)?;
        }
        let crc = crc16(&page.bytes).to_le_bytes();
        panel.write(&[COMMIT, crc[0], crc[1]], now)
    }
    #[test]
    fn checksum_known_vector() {
        assert_eq!(crc16(b"123456789"), 0x29b1);
    }
    #[test]
    fn atomic_pages_and_stale_replay() {
        let mut panel = Panel::new();
        let mut p = Page::new(42, 1);
        p.set_row(0, 0xffff, "Rack").unwrap();
        stage(&mut panel, p, 100).unwrap();
        assert_eq!(panel.page.row(0).1, "Rack");
        assert!(panel.fresh(200));
        assert_eq!(stage(&mut panel, p, 200), Err(Error::Sequence));
        assert!(!panel.fresh(3100)); // Replay must not refresh the heartbeat.
        panel.write(&[BEGIN], 4000).unwrap();
        assert_eq!(panel.write(&[COMMIT, 0, 0], 4000), Err(Error::Incomplete));
        assert_eq!(panel.page, p);
    }
    #[test]
    fn bad_crc_or_fields_never_replace_page() {
        let mut panel = Panel::new();
        let p = Page::new(1, 1);
        stage(&mut panel, p, 0).unwrap();
        let mut invalid = Page::new(1, 2);
        invalid.bytes[18] = 255;
        assert_eq!(stage(&mut panel, invalid, 0), Err(Error::Format));
        assert_eq!(panel.page, p);
        stage(&mut panel, Page::new(1, 2), 0).unwrap();
        panel.written = (1u64 << CHUNKS) - 1;
        assert_eq!(panel.write(&[COMMIT, 0, 0], 0), Err(Error::Checksum));
    }
    #[test]
    fn events_require_fresh_host_and_expire_without_replay() {
        let mut p = Panel::new();
        p.input(5, 0);
        assert!(!p.interrupt());
        stage(&mut p, Page::new(99, 1), 100).unwrap();
        p.input(5, 110);
        p.write(&[EVENT], 120).unwrap();
        let event = p.read(120);
        assert_eq!(event[2], 5);
        assert_eq!(p.read(120), event); // Read alone never acknowledges an event.
        p.write(&[ACK, 99, 99], 120).unwrap();
        assert!(p.interrupt());
        p.write(&[ACK, event[0], event[1]], 120).unwrap();
        assert!(!p.interrupt());
        p.input(1, 200);
        p.expire(2200);
        assert!(!p.interrupt());
        p.input(5, 4000);
        assert!(!p.interrupt());
        stage(&mut p, Page::new(99, 2), 5000).unwrap();
        p.input(5, 7999);
        assert!(p.interrupt());
        p.expire(8000); // A stale host also invalidates even a recent pending press.
        assert!(!p.interrupt());
    }
    #[test]
    fn changed_host_session_discards_old_inputs_and_overflow_is_visible() {
        let mut p = Panel::new();
        stage(&mut p, Page::new(1, 1), 0).unwrap();
        for _ in 0..10 {
            p.input(5, 1);
        }
        assert_eq!(p.count, 8);
        assert_eq!(p.dropped, 2);
        stage(&mut p, Page::new(2, 1), 2).unwrap();
        assert!(!p.interrupt());
    }
    #[test]
    fn rejects_overlength_text_and_handles_clock_wrap() {
        let mut page = Page::new(1, 1);
        assert_eq!(
            page.set_row(0, 0, "abcdefghijklmnopqrstuvwxyz"),
            Err(Error::Format)
        );
        let mut p = Panel::new();
        stage(&mut p, page, u32::MAX - 100).unwrap();
        p.input(5, u32::MAX - 10);
        assert!(p.fresh(50));
        p.expire(2000);
        assert!(!p.interrupt());
    }
}
