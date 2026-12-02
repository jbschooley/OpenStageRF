// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pico panel firmware update on the VisionCB rack (docs/VISIONCB_FIRMWARE_UPDATER.md).
//!
//! The host sends a panel package (`.osp`, `tools/package_pico_panel.py`) on the M7's USB log
//! port, framed as the rack updater frames a rack image (`update.rs`) but with its own magic:
//! a 16-byte header, [`MAGIC`], the package length (u32 LE) and its CRC-32 (zlib, u32 LE), then
//! the package.  The M7 copies the bytes into OCRAM2 ([`crate::STAGE_ADDR`]), stops the audio
//! and posts a job in the [`Mailbox`]; the M4, which owns the panel's I2C bus, checks the CRC
//! and the package and sends it to the Pico's resident loader (`osrf_panel::update::upload`).
//! The M7 never checks the package itself and never touches the bus; it resets the rack after
//! the job's verdict.
//!
//! * [`Receiver`]: the M7's framing state (pure: the caller supplies the time, the staging
//!   writes and the replies).
//! * [`dispatch`]: one host byte stream shared by the rack updater and this one: while neither
//!   has matched its magic, bytes go to both one at a time; after that, only to the one that
//!   did.  A posted panel job keeps the stream (and OCRAM2) until the M4 finishes.
//! * [`Mailbox`]: the job hand-over in the shared block, one writer per field.
use core::sync::atomic::{AtomicU32, Ordering::*};

/// The header's magic (the rack updater's is `OSRFUPD1`).
pub const MAGIC: [u8; 8] = *b"OSRFPNL1";
pub const HEADER_BYTES: usize = 16;
/// The smallest package: the 64-byte `.osp` header and a 256-byte app
/// (`osrf_panel::update::Header::parse`).
pub const MIN_PACKAGE: usize = 64 + 256;
/// The largest package: what OCRAM2 holds.  (The Pico's slot holds 768 KiB; the panel apps
/// built so far are about 60..210 KiB.)
pub const MAX_PACKAGE: usize = crate::STAGE_BYTES;
/// A header or package the host stops sending for this long is dropped (the rack updater's).
pub const RX_TIMEOUT_US: u32 = 3_000_000;
/// The least time between two `Busy` replies.
pub const BUSY_REPLY_US: u32 = 1_000_000;

/// What the M7 answers the host (the caller formats it as `\0OSRF:PANEL ...\0`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reply {
    /// Header taken; send the package.
    Ready,
    /// The header's length is outside [`MIN_PACKAGE`]..=[`MAX_PACKAGE`].
    TooBig(u32),
    /// Refused by the caller's gate (no M4, the rack updater mid-transfer, ...): the code.
    Refused(u8),
    /// A job is running: nothing taken.
    Busy,
    /// All of the package is staged (and, without [`Receiver::holding`], the job posted).
    Received { len: u32, crc: u32 },
    /// A header was taken while a package waited ([`Receiver::holding`]): that one is dropped
    /// (its bytes are overwritten from here).  Comes just before [`Reply::Ready`].
    Replaced { len: u32, crc: u32 },
    /// The host stopped mid-header or mid-package: the bytes taken, dropped.
    Timeout(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Header {
        buf: [u8; HEADER_BYTES],
        n: usize,
    },
    Data {
        len: u32,
        crc: u32,
        got: u32,
    },
    /// Staged, posted to the M4: everything from the host is dropped until [`Receiver::release`].
    Posted {
        len: u32,
        crc: u32,
    },
}

/// The M7's framing state (module comment).
pub struct Receiver {
    state: State,
    last_rx: u32,
    last_busy: Option<u32>,
    /// [`Receiver::holding`]: a complete package waits in [`Receiver::waiting`] (the stream
    /// free for a new header) instead of being posted at once.
    hold: bool,
    waiting: Option<(u32, u32)>,
}

impl Default for Receiver {
    fn default() -> Self {
        Self::new()
    }
}

impl Receiver {
    pub const fn new() -> Self {
        Self {
            state: State::Header {
                buf: [0; HEADER_BYTES],
                n: 0,
            },
            last_rx: 0,
            last_busy: None,
            hold: false,
            waiting: None,
        }
    }

    /// A receiver whose complete package waits ([`Receiver::waiting`]) until the caller posts
    /// it ([`Receiver::post_waiting`], after the package's check and a person's confirmation,
    /// `crate::confirm`) or drops it ([`Receiver::drop_waiting`]); a new header replaces it.
    pub const fn holding() -> Self {
        let mut r = Self::new();
        r.hold = true;
        r
    }

    /// A package arriving: (bytes taken, of how many), for a progress display.
    pub fn receiving(&self) -> Option<(u32, u32)> {
        match self.state {
            State::Data { len, got, .. } => Some((got, len)),
            _ => None,
        }
    }

    /// The complete package waiting ([`Receiver::holding`]): its length and CRC.
    pub fn waiting(&self) -> Option<(u32, u32)> {
        self.waiting
    }

    /// The waiting package is dropped (refused by its check, cancelled, expired, or its bytes
    /// taken by the rack updater); true if there was one.
    pub fn drop_waiting(&mut self) -> bool {
        self.waiting.take().is_some()
    }

    /// The waiting package `(len, crc)` becomes the posted job: the stream is held (everything
    /// dropped) until [`Receiver::release`].  False if it is no longer the one waiting.
    pub fn post_waiting(&mut self, len: u32, crc: u32) -> bool {
        if self.waiting != Some((len, crc)) {
            return false;
        }
        self.waiting = None;
        self.state = State::Posted { len, crc };
        true
    }

    /// The stream is this updater's: its magic matched, a package is arriving, or a job runs.
    pub fn claimed(&self) -> bool {
        !matches!(self.state, State::Header { n, .. } if n < MAGIC.len())
    }

    /// Nothing taken past a header's first byte.
    pub fn idle(&self) -> bool {
        matches!(self.state, State::Header { n: 0, .. })
    }

    /// The staged package's length and CRC while a job is posted.
    pub fn posted(&self) -> Option<(u32, u32)> {
        match self.state {
            State::Posted { len, crc } => Some((len, crc)),
            _ => None,
        }
    }

    /// The job finished (or was given up): back to waiting for a header.
    pub fn release(&mut self) {
        self.state = State::Header {
            buf: [0; HEADER_BYTES],
            n: 0,
        };
    }

    /// Take host bytes.  `gate` is asked once a header is complete (and its length in bounds):
    /// `Err(code)` refuses it.  `stage(offset, bytes)` writes package bytes to the staging
    /// buffer (`offset + bytes.len() <= len <= MAX_PACKAGE`).  `reply` gets the answers.
    pub fn feed(
        &mut self,
        mut data: &[u8],
        now: u32,
        mut gate: impl FnMut() -> Result<(), u8>,
        mut stage: impl FnMut(usize, &[u8]),
        mut reply: impl FnMut(Reply),
    ) {
        if data.is_empty() {
            return;
        }
        self.last_rx = now;
        while !data.is_empty() {
            match &mut self.state {
                State::Header { buf, n } => {
                    let b = data[0];
                    data = &data[1..];
                    if *n < MAGIC.len() && b != MAGIC[*n] {
                        // resynchronise: this byte may start a new magic
                        *n = 0;
                        if b != MAGIC[0] {
                            continue;
                        }
                    }
                    buf[*n] = b;
                    *n += 1;
                    if *n == HEADER_BYTES {
                        let len = u32::from_le_bytes([buf[8], buf[9], buf[10], buf[11]]);
                        let crc = u32::from_le_bytes([buf[12], buf[13], buf[14], buf[15]]);
                        *n = 0;
                        if !(MIN_PACKAGE as u32..=MAX_PACKAGE as u32).contains(&len) {
                            reply(Reply::TooBig(len));
                        } else if let Err(code) = gate() {
                            reply(Reply::Refused(code));
                        } else {
                            if let Some((len, crc)) = self.waiting.take() {
                                reply(Reply::Replaced { len, crc });
                            }
                            self.state = State::Data { len, crc, got: 0 };
                            reply(Reply::Ready);
                        }
                    }
                }
                State::Data { len, crc, got } => {
                    let take = ((*len - *got) as usize).min(data.len());
                    stage(*got as usize, &data[..take]);
                    *got += take as u32;
                    data = &data[take..];
                    if *got == *len {
                        let (len, crc) = (*len, *crc);
                        if self.hold {
                            self.waiting = Some((len, crc));
                            self.release();
                        } else {
                            self.state = State::Posted { len, crc };
                        }
                        reply(Reply::Received { len, crc });
                    }
                }
                State::Posted { .. } => {
                    if self
                        .last_busy
                        .is_none_or(|t| now.wrapping_sub(t) >= BUSY_REPLY_US)
                    {
                        self.last_busy = Some(now);
                        reply(Reply::Busy);
                    }
                    return;
                }
            }
        }
    }

    /// Drop a header or package the host stopped sending ([`RX_TIMEOUT_US`]).
    pub fn poll_timeout(&mut self, now: u32) -> Option<Reply> {
        let got = match self.state {
            State::Header { n: 0, .. } | State::Posted { .. } => return None,
            State::Header { n, .. } => n as u32,
            State::Data { got, .. } => HEADER_BYTES as u32 + got,
        };
        if now.wrapping_sub(self.last_rx) <= RX_TIMEOUT_US {
            return None;
        }
        self.release();
        Some(Reply::Timeout(got))
    }
}

/// One host byte parser sharing the stream ([`dispatch`]).
pub trait Sink {
    /// Its magic matched (or it is past its header): the rest of the stream is its.
    fn claimed(&self) -> bool;
    fn feed(&mut self, data: &[u8]);
}

/// Route host bytes between two parsers (module comment): one byte at a time to both while
/// neither has claimed the stream, the rest of the packet to the one that has.  `first` wins a
/// tie (both claimed is impossible with distinct magics; it would mean a parser bug).
pub fn dispatch(mut data: &[u8], first: &mut impl Sink, second: &mut impl Sink) {
    while !data.is_empty() {
        if first.claimed() {
            first.feed(data);
            return;
        }
        if second.claimed() {
            second.feed(data);
            return;
        }
        first.feed(&data[..1]);
        second.feed(&data[..1]);
        data = &data[1..];
    }
}

/// [`Mailbox::phase`] values (the M4's).
pub mod phase {
    pub const IDLE: u32 = 0;
    /// The transfer CRC check.
    pub const CHECK: u32 = 1;
    /// Sending to the Pico's loader (`staged` of `total` app bytes acknowledged).
    pub const SEND: u32 = 2;
}

/// How a job ended ([`Mailbox::finish`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The Pico runs the package's app (its INFO reply names the same length, CRC and SHA
    /// prefix); or it already did and nothing was written.
    Installed,
    /// The posted length is outside the bounds (a M7 bug: the receiver checks it).
    Length,
    /// The staged bytes' CRC-32 is not the header's: the value computed.
    Crc(u32),
    /// The `.osp` failed its own checks (header, board, length, vectors, CRC, SHA-256).
    Package,
    /// An I2C error (the bus was recovered afterwards).
    Bus,
    /// The Pico's status replies did not validate.
    Protocol,
    /// The Pico's loader refused a step: its error code.
    Refused(u8),
    /// The Pico's progress or final identity did not read back as expected.
    Readback,
}

impl Outcome {
    fn encode(self) -> (u32, u32) {
        match self {
            Outcome::Installed => (1, 0),
            Outcome::Length => (2, 0),
            Outcome::Crc(c) => (3, c),
            Outcome::Package => (4, 0),
            Outcome::Bus => (5, 0),
            Outcome::Protocol => (6, 0),
            Outcome::Refused(c) => (7, c as u32),
            Outcome::Readback => (8, 0),
        }
    }
    fn decode(code: u32, arg: u32) -> Option<Self> {
        Some(match code {
            1 => Outcome::Installed,
            2 => Outcome::Length,
            3 => Outcome::Crc(arg),
            4 => Outcome::Package,
            5 => Outcome::Bus,
            6 => Outcome::Protocol,
            7 => Outcome::Refused(arg as u8),
            8 => Outcome::Readback,
            _ => return None,
        })
    }
    /// The code and argument as the host sees them (`PANEL ERR <code> <arg>`).
    pub fn code(self) -> (u32, u32) {
        self.encode()
    }
}

/// A posted job, as the M4 takes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Job {
    pub seq: u32,
    pub len: u32,
    pub crc: u32,
}

/// The job hand-over (module comment).  `posted`, `len`, `crc` are the M7's; the rest the M4's.
/// A job is running while `finished != posted`; zeroed by `Shared::init`, so none at boot.
#[repr(C)]
pub struct Mailbox {
    pub posted: AtomicU32,
    pub len: AtomicU32,
    pub crc: AtomicU32,
    pub taken: AtomicU32,
    pub finished: AtomicU32,
    pub phase: AtomicU32,
    pub staged: AtomicU32,
    pub total: AtomicU32,
    pub result: AtomicU32,
    pub arg: AtomicU32,
}

// Mailbox::take invalidates `len` and `crc` as one 8-byte range
const _: () = assert!(core::mem::offset_of!(Mailbox, crc) == core::mem::offset_of!(Mailbox, len) + 4);

impl Default for Mailbox {
    fn default() -> Self {
        Self::new()
    }
}

impl Mailbox {
    pub const fn new() -> Self {
        Self {
            posted: AtomicU32::new(0),
            len: AtomicU32::new(0),
            crc: AtomicU32::new(0),
            taken: AtomicU32::new(0),
            finished: AtomicU32::new(0),
            phase: AtomicU32::new(0),
            staged: AtomicU32::new(0),
            total: AtomicU32::new(0),
            result: AtomicU32::new(0),
            arg: AtomicU32::new(0),
        }
    }

    /// M7: no job running.
    pub fn idle(&self) -> bool {
        self.finished.load(Acquire) == self.posted.load(Relaxed)
    }

    /// M7: post a job (the package staged and, on the M7, cleaned from its data cache first);
    /// `None` if one is still running.  Returns its sequence number.
    pub fn post(&self, len: u32, crc: u32) -> Option<u32> {
        if !self.idle() {
            return None;
        }
        let seq = self.posted.load(Relaxed).wrapping_add(1);
        self.len.store(len, Relaxed);
        self.crc.store(crc, Relaxed);
        self.posted.store(seq, Release);
        Some(seq)
    }

    /// M7: job `seq`'s outcome once the M4 has finished it (`Some(None)`: an unknown code).
    pub fn outcome(&self, seq: u32) -> Option<Option<Outcome>> {
        if self.finished.load(Acquire) != seq {
            return None;
        }
        Some(Outcome::decode(
            self.result.load(Relaxed),
            self.arg.load(Relaxed),
        ))
    }

    /// M7: give a job up because the M4 is gone (it panicked or stopped beating): marks it
    /// finished from the M7's side so a new one can be posted.  Only when the M4 cannot be
    /// running it any more (the caller's check); this is the one write to an M4 field.
    pub fn abandon(&self, seq: u32) {
        self.finished.store(seq, Release);
    }

    /// M4: the next posted job, once.
    pub fn take(&self) -> Option<Job> {
        // the M7's `posted` and `finished` (it may abandon a job), then, once a job is there,
        // its length and CRC: each after an invalidate of its lines (crate::invalidate)
        crate::invalidate_of(&self.posted);
        crate::invalidate_of(&self.finished);
        let seq = self.posted.load(Acquire);
        if seq == self.taken.load(Relaxed) || seq == self.finished.load(Relaxed) {
            return None;
        }
        self.taken.store(seq, Relaxed);
        self.staged.store(0, Relaxed);
        self.total.store(0, Relaxed);
        self.phase.store(phase::CHECK, Release);
        crate::invalidate(&self.len as *const _ as usize, 8);
        Some(Job {
            seq,
            len: self.len.load(Relaxed),
            crc: self.crc.load(Relaxed),
        })
    }

    /// M4: progress.
    pub fn progress(&self, phase: u32, staged: u32, total: u32) {
        self.staged.store(staged, Relaxed);
        self.total.store(total, Relaxed);
        self.phase.store(phase, Release);
    }

    /// M4: job `seq` is done.
    pub fn finish(&self, seq: u32, outcome: Outcome) {
        let (code, arg) = outcome.encode();
        self.result.store(code, Relaxed);
        self.arg.store(arg, Relaxed);
        self.phase.store(phase::IDLE, Relaxed);
        self.finished.store(seq, Release);
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::{vec, vec::Vec};

    fn header(magic: &[u8; 8], len: u32, crc: u32) -> Vec<u8> {
        let mut h = magic.to_vec();
        h.extend_from_slice(&len.to_le_bytes());
        h.extend_from_slice(&crc.to_le_bytes());
        h
    }

    struct Rig {
        rx: Receiver,
        stage: Vec<u8>,
        replies: Vec<Reply>,
        gate: Result<(), u8>,
        now: u32,
    }
    impl Rig {
        fn new() -> Self {
            Rig {
                rx: Receiver::new(),
                stage: vec![0; MAX_PACKAGE],
                replies: vec![],
                gate: Ok(()),
                now: 0,
            }
        }
        fn feed(&mut self, d: &[u8]) {
            let gate = self.gate;
            let stage = &mut self.stage;
            let replies = &mut self.replies;
            self.rx.feed(
                d,
                self.now,
                || gate,
                |at, b| stage[at..at + b.len()].copy_from_slice(b),
                |r| replies.push(r),
            );
        }
    }
    impl Sink for Rig {
        fn claimed(&self) -> bool {
            self.rx.claimed()
        }
        fn feed(&mut self, data: &[u8]) {
            Rig::feed(self, data)
        }
    }

    /// The rack updater's header parser as `update.rs` has it: takes bytes, drops what it has
    /// on a magic mismatch, and after the header everything is image.
    struct RackUpdater {
        buf: Vec<u8>,
        image: Option<Vec<u8>>,
        len: usize,
    }
    impl Sink for RackUpdater {
        fn claimed(&self) -> bool {
            self.buf.len() >= 8 || self.image.is_some()
        }
        fn feed(&mut self, mut data: &[u8]) {
            while !data.is_empty() {
                if let Some(img) = &mut self.image {
                    img.extend_from_slice(data);
                    return;
                }
                self.buf.push(data[0]);
                data = &data[1..];
                let have = self.buf.len().min(8);
                if self.buf[..have] != b"OSRFUPD1"[..have] {
                    self.buf.clear();
                    continue;
                }
                if self.buf.len() == 16 {
                    self.len = u32::from_le_bytes(self.buf[8..12].try_into().unwrap()) as usize;
                    self.image = Some(vec![]);
                }
            }
        }
    }

    fn package(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i * 7 + 3) as u8).collect()
    }

    #[test]
    fn whole_transfer_in_odd_chunks_stages_every_byte_and_posts() {
        let mut r = Rig::new();
        let p = package(70_001);
        r.feed(b"noise before");
        r.feed(&header(&MAGIC, p.len() as u32, 0x1234_5678));
        assert_eq!(r.replies, vec![Reply::Ready]);
        assert!(r.rx.claimed());
        for c in p.chunks(509) {
            r.feed(c);
        }
        assert_eq!(&r.stage[..p.len()], &p[..]);
        assert_eq!(
            r.replies[1],
            Reply::Received {
                len: p.len() as u32,
                crc: 0x1234_5678
            }
        );
        assert_eq!(r.rx.posted(), Some((p.len() as u32, 0x1234_5678)));
        // while posted: nothing staged, Busy at most once a second, still claimed
        let before = r.stage.clone();
        r.feed(&header(&MAGIC, 400, 1));
        r.feed(&[0xAA; 64]);
        r.now += BUSY_REPLY_US;
        r.feed(&[0xAA; 64]);
        assert_eq!(&r.replies[2..], &[Reply::Busy, Reply::Busy]);
        assert!(r.stage == before);
        assert!(r.rx.claimed());
        assert_eq!(r.rx.poll_timeout(r.now + 10 * RX_TIMEOUT_US), None);
        r.rx.release();
        assert!(r.rx.idle() && !r.rx.claimed());
    }

    #[test]
    fn a_holding_receiver_keeps_the_package_waiting_and_a_new_header_replaces_it() {
        let mut r = Rig::new();
        r.rx = Receiver::holding();
        let p = package(5_000);
        r.feed(&header(&MAGIC, p.len() as u32, 7));
        r.feed(&p);
        let first = Reply::Received { len: p.len() as u32, crc: 7 };
        assert_eq!(r.replies, vec![Reply::Ready, first]);
        // waiting: not posted, the stream free (nothing claimed), no timeout
        assert_eq!(r.rx.waiting(), Some((p.len() as u32, 7)));
        assert_eq!(r.rx.posted(), None);
        assert!(!r.rx.claimed() && r.rx.idle());
        assert_eq!(r.rx.poll_timeout(r.now + 10 * RX_TIMEOUT_US), None);
        // a new header replaces it
        r.feed(&header(&MAGIC, 4_000, 8));
        assert_eq!(&r.replies[2..], &[Reply::Replaced { len: p.len() as u32, crc: 7 }, Reply::Ready]);
        assert_eq!(r.rx.waiting(), None);
        r.feed(&p[..4_000]);
        assert_eq!(r.rx.waiting(), Some((4_000, 8)));
        // posting needs the one waiting; then the stream is held
        assert!(!r.rx.post_waiting(p.len() as u32, 7));
        assert!(r.rx.post_waiting(4_000, 8));
        assert_eq!(r.rx.posted(), Some((4_000, 8)));
        assert!(r.rx.claimed());
        r.rx.release();
        // dropped (cancelled, expired, refused): nothing waits
        r.feed(&header(&MAGIC, 4_000, 9));
        r.feed(&p[..4_000]);
        assert!(r.rx.drop_waiting());
        assert!(!r.rx.drop_waiting());
        assert!(!r.rx.post_waiting(4_000, 9));
        // a refused header (the gate) leaves a waiting package alone
        r.feed(&header(&MAGIC, 4_000, 10));
        r.feed(&p[..4_000]);
        r.gate = Err(2);
        r.feed(&header(&MAGIC, 4_000, 11));
        assert_eq!(r.replies.last(), Some(&Reply::Refused(2)));
        assert_eq!(r.rx.waiting(), Some((4_000, 10)));
    }

    #[test]
    fn length_bounds_gate_and_resync() {
        let mut r = Rig::new();
        r.feed(&header(&MAGIC, MIN_PACKAGE as u32 - 1, 0));
        r.feed(&header(&MAGIC, MAX_PACKAGE as u32 + 1, 0));
        r.gate = Err(3);
        r.feed(&header(&MAGIC, MIN_PACKAGE as u32, 0));
        assert_eq!(
            r.replies,
            vec![
                Reply::TooBig(MIN_PACKAGE as u32 - 1),
                Reply::TooBig(MAX_PACKAGE as u32 + 1),
                Reply::Refused(3)
            ]
        );
        assert!(r.rx.idle());
        // a magic that restarts inside a false start ("OSROSRFPNL1...")
        r.gate = Ok(());
        let mut d = b"OSR".to_vec();
        d.extend_from_slice(&header(&MAGIC, MAX_PACKAGE as u32, 9));
        r.feed(&d);
        assert_eq!(r.replies.last(), Some(&Reply::Ready));
    }

    #[test]
    fn a_stalled_transfer_times_out_and_the_next_header_is_taken() {
        let mut r = Rig::new();
        r.feed(&header(&MAGIC, 1000, 0));
        r.feed(&[1; 100]);
        assert_eq!(r.rx.poll_timeout(RX_TIMEOUT_US), None);
        assert_eq!(
            r.rx.poll_timeout(RX_TIMEOUT_US + 1),
            Some(Reply::Timeout(116))
        );
        assert!(r.rx.idle());
        r.now = RX_TIMEOUT_US + 2;
        r.feed(&MAGIC[..5]);
        assert_eq!(
            r.rx.poll_timeout(r.now + RX_TIMEOUT_US + 1),
            Some(Reply::Timeout(5))
        );
        r.feed(&header(&MAGIC, 1000, 0));
        assert_eq!(r.replies.last(), Some(&Reply::Ready));
    }

    #[test]
    fn dispatch_routes_each_header_to_its_parser_even_in_one_packet() {
        // panel header + package in one packet: the rack parser never sees past the 'P'
        let mut panel = Rig::new();
        let mut rack = RackUpdater {
            buf: vec![],
            image: None,
            len: 0,
        };
        let p = package(MIN_PACKAGE);
        let mut d = header(&MAGIC, p.len() as u32, 7);
        // a rack header inside the panel package must stay package bytes
        let mut p2 = p.clone();
        p2[..16].copy_from_slice(&header(b"OSRFUPD1", 9999, 1));
        d.extend_from_slice(&p2);
        dispatch(&d, &mut panel, &mut rack);
        assert_eq!(&panel.stage[..p2.len()], &p2[..]);
        assert_eq!(
            panel.replies,
            vec![
                Reply::Ready,
                Reply::Received {
                    len: p2.len() as u32,
                    crc: 7
                }
            ]
        );
        assert!(rack.image.is_none() && rack.buf.is_empty());
        // while the job runs, a rack header is not the rack updater's (OCRAM2 is in use)
        dispatch(&header(b"OSRFUPD1", 9999, 1), &mut panel, &mut rack);
        assert!(rack.image.is_none());
        panel.rx.release();

        // rack header + image in one packet: the panel parser never sees past the 'U'
        let mut d = header(b"OSRFUPD1", 300, 1);
        let mut img = package(300);
        img[..16].copy_from_slice(&header(&MAGIC, MIN_PACKAGE as u32, 2));
        d.extend_from_slice(&img);
        let replies = panel.replies.len();
        dispatch(&d, &mut panel, &mut rack);
        assert_eq!(rack.image.as_deref(), Some(&img[..]));
        assert_eq!(rack.len, 300);
        assert!(panel.rx.idle() && panel.replies.len() == replies);
    }

    #[test]
    fn mailbox_one_job_at_a_time_and_outcomes_round_trip() {
        let m = Mailbox::new();
        assert!(m.idle());
        assert_eq!(m.take(), None);
        let seq = m.post(1000, 0xABCD).unwrap();
        assert!(!m.idle());
        assert_eq!(m.post(1, 1), None);
        assert_eq!(m.outcome(seq), None);
        assert_eq!(
            m.take(),
            Some(Job {
                seq,
                len: 1000,
                crc: 0xABCD
            })
        );
        assert_eq!(m.take(), None);
        m.progress(phase::SEND, 512, 900);
        assert_eq!(m.phase.load(Relaxed), phase::SEND);
        m.finish(seq, Outcome::Crc(0xDEAD_BEEF));
        assert_eq!(m.outcome(seq), Some(Some(Outcome::Crc(0xDEAD_BEEF))));
        assert!(m.idle());
        for o in [
            Outcome::Installed,
            Outcome::Length,
            Outcome::Package,
            Outcome::Bus,
            Outcome::Protocol,
            Outcome::Refused(5),
            Outcome::Readback,
        ] {
            let seq = m.post(1, 1).unwrap();
            assert_eq!(m.take().map(|j| j.seq), Some(seq));
            m.finish(seq, o);
            assert_eq!(m.outcome(seq), Some(Some(o)));
        }
        // an abandoned job (the M4 gone) frees the mailbox; the M4 does not take it later
        let seq = m.post(5, 5).unwrap();
        m.abandon(seq);
        assert!(m.idle());
        assert_eq!(m.take(), None);
    }

    #[test]
    fn mailbox_across_threads() {
        let m = std::sync::Arc::new(Mailbox::new());
        let m4 = m.clone();
        let t = std::thread::spawn(move || {
            let mut done = 0;
            while done < 1000 {
                if let Some(j) = m4.take() {
                    assert_eq!(j.len, j.seq * 3);
                    assert_eq!(j.crc, !j.seq);
                    m4.finish(j.seq, Outcome::Refused(j.seq as u8));
                    done += 1;
                }
                std::thread::yield_now();
            }
        });
        for i in 1..=1000u32 {
            let seq = loop {
                if let Some(s) = m.post(i * 3, !i) {
                    break s;
                }
                std::thread::yield_now();
            };
            assert_eq!(seq, i);
            while m.outcome(seq).is_none() {
                std::thread::yield_now();
            }
            assert_eq!(m.outcome(seq), Some(Some(Outcome::Refused(i as u8))));
        }
        t.join().unwrap();
    }
}
