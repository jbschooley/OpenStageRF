// SPDX-License-Identifier: AGPL-3.0-or-later
//! Resident-loader update contract. Only the loader writes flash; its first 64 KiB
//! are never an update target. Staging and pending records survive interrupted installs.
use sha2::{Digest, Sha256};
pub const FLASH_BYTES: usize = 2 * 1024 * 1024;
pub const APP: u32 = 0x10000;
pub const SLOT: u32 = 0xc0000;
pub const STAGE: u32 = APP + SLOT;
pub const ACTIVE: u32 = 0x1f0000;
pub const PENDING: u32 = ACTIVE + 4096;
pub const BASE: u32 = 0x10000000;
pub const HEADER: usize = 64;
/// Board adapter guard: updater code can mutate only these app/staging/record regions.
/// The loader and unused flash are excluded even if a future caller supplies bad offsets.
pub fn writable(offset: u32, len: usize) -> bool {
    let Some(end) = offset.checked_add(len as u32) else {
        return false;
    };
    len <= SLOT as usize
        && [
            (APP, APP + SLOT),
            (STAGE, STAGE + SLOT),
            (ACTIVE, ACTIVE + 4096),
            (PENDING, PENDING + 4096),
        ]
        .iter()
        .any(|&(start, limit)| offset >= start && end <= limit)
}
pub const SCRATCH: u32 = 0x50554932;
pub const ENTER: u8 = 0x40;
pub const INFO: u8 = 0x41;
pub const META: u8 = 0x42;
pub const START: u8 = 0x43;
pub const DATA: u8 = 0x44;
pub const FINISH: u8 = 0x45;
pub const RUN: u8 = 0x46;
pub const ABORT: u8 = 0x47;
pub const IDLE: u8 = 0;
pub const RECEIVING: u8 = 1;
pub const READY: u8 = 2;
pub const FAILED: u8 = 3;
pub const BOARD_2040: u8 = 1;
pub const BOARD_2350: u8 = 2;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Header,
    Board,
    Bounds,
    Crc,
    Order,
    Flash,
    Image,
    State,
}
impl Error {
    pub fn code(self) -> u8 {
        self as u8 + 1
    }
}
pub fn crc32(bytes: &[u8]) -> u32 {
    crc32_update(0, bytes)
}
/// [`crc32`] continued over more bytes (`crc32_update(crc32(a), b) == crc32(a ++ b)`).
pub fn crc32_update(crc: u32, bytes: &[u8]) -> u32 {
    let mut c = !crc;
    for b in bytes {
        c ^= *b as u32;
        for _ in 0..8 {
            c = (c >> 1) ^ (0xedb88320 & (0u32.wrapping_sub(c & 1)));
        }
    }
    !c
}
/// Why a [`PackageCheck`] refused a package.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackageFault {
    /// The package's CRC-32 is not the transfer's: the value computed.
    Transfer(u32),
    /// Its header does not parse (`Header::parse`, against the board the header names).
    Header(Error),
    /// The app is not the one the header names (length, CRC-32, SHA-256, vector table).
    Image,
}
/// A whole `.osp` package (`[header][app]`) checked a bounded step at a time: its CRC-32 against
/// the transfer's, then [`Header::parse`] (for the board the header names; the Pico's own board
/// is checked when the package goes to it) and [`Header::matches`].  The VisionCB rack's M7 checks
/// a staged package this way with audio running, before the update waits for its confirmation.
pub struct PackageCheck {
    at: usize,
    transfer: u32,
    app_crc: u32,
    sha: Sha256,
}
impl Default for PackageCheck {
    fn default() -> Self {
        Self::new()
    }
}
impl PackageCheck {
    pub fn new() -> Self {
        Self { at: 0, transfer: 0, app_crc: 0, sha: Sha256::new() }
    }
    /// Bytes checked so far (progress).
    pub fn checked_bytes(&self) -> usize {
        self.at
    }
    /// The next `n` bytes of `package` (the same slice every step); the verdict after the last.
    pub fn step(&mut self, package: &[u8], transfer_crc: u32, n: usize) -> Option<Result<Header, PackageFault>> {
        let end = self.at.saturating_add(n.max(1)).min(package.len());
        let chunk = &package[self.at..end];
        self.transfer = crc32_update(self.transfer, chunk);
        if end > HEADER {
            let app = &package[self.at.max(HEADER)..end];
            self.app_crc = crc32_update(self.app_crc, app);
            self.sha.update(app);
        }
        self.at = end;
        if end < package.len() {
            return None;
        }
        Some(self.verdict(package, transfer_crc))
    }
    fn verdict(&mut self, package: &[u8], transfer_crc: u32) -> Result<Header, PackageFault> {
        if self.transfer != transfer_crc {
            return Err(PackageFault::Transfer(self.transfer));
        }
        if package.len() < HEADER {
            return Err(PackageFault::Header(Error::Header));
        }
        let bytes: [u8; HEADER] = package[..HEADER].try_into().unwrap();
        let h = Header::parse(bytes, bytes[8]).map_err(PackageFault::Header)?;
        let app = &package[HEADER..];
        let sha = core::mem::replace(&mut self.sha, Sha256::new()).finalize();
        if app.len() != h.len() as usize || self.app_crc != h.crc() || sha[..] != h.bytes[20..52] || !vectors(app, h.board()) {
            return Err(PackageFault::Image);
        }
        Ok(h)
    }
}
pub fn seal(packet: &mut [u8]) {
    let n = packet.len();
    let c = crate::crc16(&packet[..n - 2]);
    packet[n - 2..].copy_from_slice(&c.to_le_bytes());
}
pub fn checked(packet: &[u8]) -> bool {
    packet.len() >= 3
        && crate::crc16(&packet[..packet.len() - 2])
            == u16::from_le_bytes(packet[packet.len() - 2..].try_into().unwrap())
}
pub fn command(op: u8) -> [u8; 3] {
    let mut p = [op, 0, 0];
    seal(&mut p);
    p
}
pub fn enter(packet: &[u8]) -> bool {
    packet == command(ENTER)
}
fn word(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(b[i..i + 4].try_into().unwrap())
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub bytes: [u8; HEADER],
}
impl Header {
    pub fn parse(bytes: [u8; HEADER], board: u8) -> Result<Self, Error> {
        if &bytes[..8] != b"OSPUI001"
            || bytes[9] != 1
            || bytes[10..12] != [0; 2]
            || bytes[56..60] != [0; 4]
        {
            return Err(Error::Header);
        }
        if crc32(&bytes[..60]) != word(&bytes, 60) {
            return Err(Error::Crc);
        }
        if bytes[8] != board || !matches!(board, 1 | 2) {
            return Err(Error::Board);
        }
        let len = word(&bytes, 16);
        if word(&bytes, 12) != BASE + APP || !(256..=SLOT).contains(&len) {
            return Err(Error::Bounds);
        }
        Ok(Self { bytes })
    }
    pub fn len(self) -> u32 {
        word(&self.bytes, 16)
    }
    pub fn crc(self) -> u32 {
        word(&self.bytes, 52)
    }
    pub fn board(self) -> u8 {
        self.bytes[8]
    }
    pub fn matches(self, image: &[u8]) -> bool {
        image.len() == self.len() as usize
            && crc32(image) == self.crc()
            && Sha256::digest(image)[..] == self.bytes[20..52]
            && vectors(image, self.board())
    }
}
pub fn vectors(image: &[u8], board: u8) -> bool {
    if image.len() < 256 {
        return false;
    }
    let sp = word(image, 0);
    let pc = word(image, 4);
    let ram_end = if board == BOARD_2040 {
        0x20042000
    } else {
        0x20080000
    };
    sp > 0x20000000
        && sp <= ram_end
        && sp % 8 == 0
        && pc & 1 == 1
        && pc >= BASE + APP
        && (pc & !1) < BASE + APP + image.len() as u32
}
/// All offsets are checked by this module, not accepted from packet destinations.
pub trait Flash {
    fn read(&mut self, offset: u32, bytes: &mut [u8]) -> Result<(), Error>;
    fn erase(&mut self, offset: u32) -> Result<(), Error>;
    fn write(&mut self, offset: u32, bytes: &[u8]) -> Result<(), Error>;
}
pub fn header(f: &mut impl Flash, offset: u32, board: u8) -> Option<Header> {
    let mut b = [0; HEADER];
    f.read(offset, &mut b).ok()?;
    Header::parse(b, board).ok()
}
pub fn valid(f: &mut impl Flash, offset: u32, h: Header) -> Result<bool, Error> {
    let mut sha = Sha256::new();
    let mut crc = !0u32;
    let mut buf = [0; 256];
    let mut done = 0;
    while done < h.len() {
        let n = (h.len() - done).min(256) as usize;
        f.read(offset + done, &mut buf[..n])?;
        if done == 0 && !vectors_prefix(&buf, h) {
            return Ok(false);
        }
        sha.update(&buf[..n]);
        for &b in &buf[..n] {
            crc ^= b as u32;
            for _ in 0..8 {
                crc = (crc >> 1) ^ (0xedb88320 & 0u32.wrapping_sub(crc & 1));
            }
        }
        done += n as u32;
    }
    Ok(!crc == h.crc() && sha.finalize()[..] == h.bytes[20..52])
}
fn vectors_prefix(bytes: &[u8], h: Header) -> bool {
    let sp = word(bytes, 0);
    let pc = word(bytes, 4);
    let end = if h.board() == 1 {
        0x20042000
    } else {
        0x20080000
    };
    sp > 0x20000000
        && sp <= end
        && sp % 8 == 0
        && pc & 1 == 1
        && pc >= BASE + APP
        && (pc & !1) < BASE + APP + h.len()
}
fn record(f: &mut impl Flash, offset: u32, h: Header) -> Result<(), Error> {
    f.erase(offset)?;
    let mut page = [0xff; 256];
    page[..HEADER].copy_from_slice(&h.bytes);
    f.write(offset, &page)?;
    let mut read = [0; HEADER];
    f.read(offset, &mut read)?;
    if read != h.bytes {
        return Err(Error::Flash);
    }
    Ok(())
}
/// Called before booting an app. A valid pending record is retained until copying,
/// SHA-256/readback and the active record have all completed. Repeating is safe.
/// Invalid pending/staging never cause erasing the currently installed app.
pub fn recover(f: &mut impl Flash, board: u8) -> Result<Option<Header>, Error> {
    if let Some(h) = header(f, PENDING, board) {
        if !valid(f, STAGE, h)? {
            return Err(Error::Image);
        }
        let sectors = (h.len() + 4095) / 4096;
        let mut page = [0xff; 256];
        for sector in 0..sectors {
            f.erase(APP + sector * 4096)?;
            for p in 0..16 {
                let offset = sector * 4096 + p * 256;
                if offset >= h.len() {
                    break;
                }
                page.fill(0xff);
                let n = (h.len() - offset).min(256) as usize;
                f.read(STAGE + offset, &mut page[..n])?;
                f.write(APP + offset, &page)?;
            }
        }
        if !valid(f, APP, h)? {
            return Err(Error::Image);
        }
        record(f, ACTIVE, h)?;
        f.erase(PENDING)?;
    }
    if let Some(h) = header(f, ACTIVE, board) {
        if valid(f, APP, h)? {
            return Ok(Some(h));
        }
    }
    Ok(None)
}
pub struct Receiver {
    board: u8,
    meta: [u8; 64],
    mask: u8,
    pub state: u8,
    pub next: u32,
    pub error: u8,
    expected: Option<Header>,
    page: [u8; 256],
    pub run: bool,
}
impl Receiver {
    pub const fn new(board: u8) -> Self {
        Self {
            board,
            meta: [0; 64],
            mask: 0,
            state: IDLE,
            next: 0,
            error: 0,
            expected: None,
            page: [0xff; 256],
            run: false,
        }
    }
    pub fn write(&mut self, f: &mut impl Flash, packet: &[u8]) -> Result<(), Error> {
        let result = self.process(f, packet);
        self.error = match result {
            Err(e) => e.code(),
            Ok(()) => 0,
        };
        result
    }
    fn process(&mut self, f: &mut impl Flash, p: &[u8]) -> Result<(), Error> {
        if !checked(p) {
            return Err(Error::Crc);
        }
        match p[0] {
            META if p.len() == 20 && p[1] < 4 => {
                if self.state == RECEIVING || self.state == READY {
                    return Err(Error::State);
                }
                let i = p[1] as usize;
                self.meta[i * 16..i * 16 + 16].copy_from_slice(&p[2..18]);
                self.mask |= 1 << i;
            }
            START if p.len() == 3 => {
                if self.state == RECEIVING && self.next == 0 {
                    return Ok(());
                } // lost START reply
                if self.state == READY || self.mask != 15 {
                    return Err(Error::State);
                }
                let h = Header::parse(self.meta, self.board)?;
                // Never erase a pending recovery image until it has been installed.
                if header(f, PENDING, self.board).is_some() {
                    return Err(Error::State);
                }
                f.erase(PENDING)?;
                self.expected = Some(h);
                self.next = 0;
                self.page.fill(0xff);
                self.state = RECEIVING;
                self.error = 0;
            }
            DATA if p.len() >= 8 && p.len() <= 23 => {
                if self.state != RECEIVING {
                    return Err(Error::State);
                }
                let h = self.expected.ok_or(Error::State)?;
                let offset = word(p, 1);
                let data = &p[5..p.len() - 2];
                let n = (h.len().saturating_sub(offset)).min(16) as usize;
                if data.len() != n || n == 0 || offset % 16 != 0 {
                    return Err(Error::Bounds);
                }
                if offset < self.next {
                    // idempotent retry, only when the actual bytes match
                    if offset + data.len() as u32 > self.next {
                        return Err(Error::Order);
                    }
                    let mut old = [0; 16];
                    if self.next < h.len()
                        && offset / 256 == self.next / 256
                        && self.next % 256 != 0
                    {
                        old[..n].copy_from_slice(
                            &self.page[offset as usize % 256..offset as usize % 256 + n],
                        );
                    } else {
                        f.read(STAGE + offset, &mut old[..n])?;
                    }
                    return if old[..n] == *data {
                        Ok(())
                    } else {
                        Err(Error::Order)
                    };
                }
                if offset != self.next {
                    return Err(Error::Order);
                }
                if offset % 4096 == 0 {
                    f.erase(STAGE + offset)?;
                }
                let i = offset as usize % 256;
                self.page[i..i + n].copy_from_slice(data);
                self.next += n as u32;
                if self.next % 256 == 0 || self.next == h.len() {
                    let base = offset / 256 * 256;
                    f.write(STAGE + base, &self.page)?;
                    let mut verify = [0; 256];
                    f.read(STAGE + base, &mut verify)?;
                    if verify != self.page {
                        self.state = FAILED;
                        return Err(Error::Flash);
                    }
                    self.page.fill(0xff);
                }
            }
            FINISH if p.len() == 3 => {
                if self.state == READY {
                    return Ok(());
                }
                let h = self.expected.ok_or(Error::State)?;
                if self.state != RECEIVING || self.next != h.len() {
                    return Err(Error::Order);
                }
                if !valid(f, STAGE, h)? {
                    self.state = FAILED;
                    return Err(Error::Image);
                }
                record(f, PENDING, h)?;
                self.state = READY;
            }
            RUN if p.len() == 3 => {
                if self.state == RECEIVING {
                    return Err(Error::State);
                }
                if self.state != READY {
                    let h = header(f, ACTIVE, self.board).ok_or(Error::Image)?;
                    if !valid(f, APP, h)? {
                        return Err(Error::Image);
                    }
                }
                self.run = true;
            }
            ABORT if p.len() == 3 => {
                if self.state == READY {
                    return Err(Error::State);
                }
                *self = Self::new(self.board);
            }
            _ => return Err(Error::State),
        }
        Ok(())
    }
    pub fn info(&self, f: &mut impl Flash) -> [u8; 32] {
        info(f, self.board, true, self.state, self.next, self.error)
    }
}
pub fn info(
    f: &mut impl Flash,
    board: u8,
    loader: bool,
    state: u8,
    next: u32,
    error: u8,
) -> [u8; 32] {
    let mut p = [0; 32];
    p[..4].copy_from_slice(b"OSPU");
    p[4] = 1;
    p[5] = board;
    p[6] = loader as u8;
    p[7] = state;
    p[8..12].copy_from_slice(&next.to_le_bytes());
    p[12] = error;
    if let Some(h) = header(f, ACTIVE, board) {
        p[16..20].copy_from_slice(&h.len().to_le_bytes());
        p[20..24].copy_from_slice(&h.crc().to_le_bytes());
        p[24..28].copy_from_slice(&h.bytes[20..24]);
    }
    seal(&mut p);
    p
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::{vec, vec::Vec};
    #[derive(Clone)]
    struct Memory {
        bytes: Vec<u8>,
        mutations: usize,
        fail: Option<usize>,
    }
    impl Memory {
        fn new() -> Self {
            Self {
                bytes: vec![0xff; FLASH_BYTES],
                mutations: 0,
                fail: None,
            }
        }
        fn step(&mut self, offset: u32, n: usize) -> Result<(), Error> {
            // Even malformed remote input must never touch loader or outside partitions.
            assert!(offset >= APP && offset as usize + n <= FLASH_BYTES);
            if self.fail == Some(self.mutations) {
                return Err(Error::Flash);
            }
            self.mutations += 1;
            Ok(())
        }
    }
    impl Flash for Memory {
        fn read(&mut self, o: u32, b: &mut [u8]) -> Result<(), Error> {
            b.copy_from_slice(&self.bytes[o as usize..o as usize + b.len()]);
            Ok(())
        }
        fn erase(&mut self, o: u32) -> Result<(), Error> {
            assert_eq!(o % 4096, 0);
            self.step(o, 4096)?;
            self.bytes[o as usize..o as usize + 4096].fill(0xff);
            Ok(())
        }
        fn write(&mut self, o: u32, b: &[u8]) -> Result<(), Error> {
            assert_eq!(o % 256, 0);
            assert_eq!(b.len(), 256);
            self.step(o, b.len())?;
            for (i, v) in b.iter().enumerate() {
                assert_eq!(self.bytes[o as usize + i] & v, *v);
                self.bytes[o as usize + i] &= v;
            }
            Ok(())
        }
    }
    fn image(seed: u8, n: usize) -> (Header, Vec<u8>) {
        let mut b = vec![seed; n];
        b[..4].copy_from_slice(&0x20040000u32.to_le_bytes());
        b[4..8].copy_from_slice(&(BASE + APP + 129).to_le_bytes());
        let mut h = [0; 64];
        h[..8].copy_from_slice(b"OSPUI001");
        h[8] = BOARD_2350;
        h[9] = 1;
        h[12..16].copy_from_slice(&(BASE + APP).to_le_bytes());
        h[16..20].copy_from_slice(&(n as u32).to_le_bytes());
        h[20..52].copy_from_slice(&Sha256::digest(&b));
        h[52..56].copy_from_slice(&crc32(&b).to_le_bytes());
        let c = crc32(&h[..60]);
        h[60..64].copy_from_slice(&c.to_le_bytes());
        (Header::parse(h, BOARD_2350).unwrap(), b)
    }
    fn meta(r: &mut Receiver, f: &mut Memory, h: Header) {
        for i in 0..4 {
            let mut p = [0; 20];
            p[0] = META;
            p[1] = i;
            p[2..18].copy_from_slice(&h.bytes[i as usize * 16..i as usize * 16 + 16]);
            seal(&mut p);
            r.write(f, &p).unwrap();
        }
    }
    fn data(offset: usize, b: &[u8]) -> Vec<u8> {
        let mut p = vec![0; b.len() + 7];
        p[0] = DATA;
        p[1..5].copy_from_slice(&(offset as u32).to_le_bytes());
        p[5..5 + b.len()].copy_from_slice(b);
        seal(&mut p);
        p
    }
    fn stage(f: &mut Memory, h: Header, b: &[u8]) -> Receiver {
        let mut r = Receiver::new(BOARD_2350);
        meta(&mut r, f, h);
        r.write(f, &command(START)).unwrap();
        for (i, chunk) in b.chunks(16).enumerate() {
            let p = data(i * 16, chunk);
            r.write(f, &p).unwrap();
            r.write(f, &p).unwrap();
        }
        r.write(f, &command(FINISH)).unwrap();
        r
    }
    fn initial() -> Memory {
        let mut f = Memory::new();
        let (h, b) = image(5, 4352);
        stage(&mut f, h, &b);
        recover(&mut f, BOARD_2350).unwrap().unwrap();
        f
    }
    fn checked(package: &[u8], crc: u32, n: usize) -> Result<Header, PackageFault> {
        let mut c = PackageCheck::new();
        let mut steps = 0;
        loop {
            steps += 1;
            if let Some(r) = c.step(package, crc, n) {
                assert_eq!(steps, package.len().div_ceil(n).max(1));
                return r;
            }
        }
    }
    #[test]
    fn a_package_is_checked_in_steps() {
        let (h, b) = image(9, 8517);
        let mut osp = h.bytes.to_vec();
        osp.extend_from_slice(&b);
        let crc = crc32(&osp);
        assert_eq!(crc32_update(crc32(&osp[..100]), &osp[100..]), crc);
        for n in [1, 7, 64, 1000, 100_000] {
            assert_eq!(checked(&osp, crc, n), Ok(h), "{n}");
        }
        // the transfer damaged
        assert_eq!(checked(&osp, crc ^ 1, 512), Err(PackageFault::Transfer(crc)));
        // a good transfer of a bad package: the app, its header, its vectors
        let mut bad = osp.clone();
        bad[HEADER + 5000] ^= 1;
        assert_eq!(checked(&bad, crc32(&bad), 512), Err(PackageFault::Image));
        let mut bad = osp.clone();
        bad[3] = b'X';
        assert_eq!(checked(&bad, crc32(&bad), 512), Err(PackageFault::Header(Error::Header)));
        let mut bad = osp.clone();
        bad.truncate(osp.len() - 1);
        assert_eq!(checked(&bad, crc32(&bad), 512), Err(PackageFault::Image));
        let (h2, mut b2) = image(9, 8517);
        b2[0..4].copy_from_slice(&0x3000_0000u32.to_le_bytes());
        let mut h2b = h2.bytes;
        h2b[20..52].copy_from_slice(&Sha256::digest(&b2));
        h2b[52..56].copy_from_slice(&crc32(&b2).to_le_bytes());
        let c = crc32(&h2b[..60]);
        h2b[60..64].copy_from_slice(&c.to_le_bytes());
        let mut bad = h2b.to_vec();
        bad.extend_from_slice(&b2);
        assert_eq!(checked(&bad, crc32(&bad), 512), Err(PackageFault::Image));
        assert_eq!(checked(&osp[..10], crc32(&osp[..10]), 512), Err(PackageFault::Header(Error::Header)));
    }
    /// A built package (`PANEL_OSP=target/pico-panel/pico2/panel.osp`) passes the rack's stepped
    /// check; skipped without it.
    #[test]
    fn a_built_package_passes_the_stepped_check() {
        let Ok(path) = std::env::var("PANEL_OSP") else {
            std::eprintln!("PANEL_OSP not set: skipped");
            return;
        };
        let osp = std::fs::read(path).unwrap();
        let h = checked(&osp, crc32(&osp), 1024).unwrap();
        assert_eq!(h.len() as usize + HEADER, osp.len());
    }
    #[test]
    fn staged_sha_and_readback_install_with_duplicate_packets() {
        let mut f = initial();
        let (h, b) = image(9, 8517);
        let mut r = stage(&mut f, h, &b);
        assert_eq!(r.state, READY);
        r.write(&mut f, &command(FINISH)).unwrap();
        let old = header(&mut f, ACTIVE, BOARD_2350).unwrap();
        assert!(valid(&mut f, APP, old).unwrap());
        assert_eq!(recover(&mut f, BOARD_2350), Ok(Some(h)));
        assert_eq!(&f.bytes[APP as usize..APP as usize + b.len()], &b);
        assert!(header(&mut f, PENDING, BOARD_2350).is_none());
    }
    #[test]
    fn every_install_mutation_can_be_interrupted_and_restarted() {
        let mut base = initial();
        let (h, b) = image(9, 8517);
        stage(&mut base, h, &b);
        base.mutations = 0;
        let mut full = base.clone();
        recover(&mut full, BOARD_2350).unwrap();
        let count = full.mutations;
        for fail in 0..count {
            let mut f = base.clone();
            f.fail = Some(fail);
            assert!(recover(&mut f, BOARD_2350).is_err());
            f.fail = None;
            assert_eq!(
                recover(&mut f, BOARD_2350),
                Ok(Some(h)),
                "power cut at mutation {fail}"
            );
            assert!(valid(&mut f, APP, h).unwrap());
        }
    }
    #[test]
    fn torn_commit_and_torn_app_resume_or_keep_old() {
        let mut base = initial();
        let old = header(&mut base, ACTIVE, BOARD_2350).unwrap();
        let (h, b) = image(8, 4097);
        stage(&mut base, h, &b);
        // A torn pending program has no valid commit: the untouched old app boots.
        for n in 0..64 {
            let mut f = base.clone();
            f.bytes[PENDING as usize + n..PENDING as usize + 64].fill(0xff);
            assert_eq!(recover(&mut f, BOARD_2350), Ok(Some(old)));
        }
        // A torn destination erase/program is overwritten in full on reboot.
        let mut f = base;
        f.bytes[APP as usize..APP as usize + 4000].fill(0x42);
        assert_eq!(recover(&mut f, BOARD_2350), Ok(Some(h)));
    }
    #[test]
    fn partial_transfer_never_changes_active_and_crc_board_order_are_checked() {
        let mut f = initial();
        let before = f.bytes[APP as usize..(APP + SLOT) as usize].to_vec();
        let (h, b) = image(10, 4097);
        let mut r = Receiver::new(BOARD_2040);
        meta(&mut r, &mut f, h);
        let n = f.mutations;
        assert_eq!(r.write(&mut f, &command(START)), Err(Error::Board));
        assert_eq!(f.mutations, n);
        let mut r = Receiver::new(BOARD_2350);
        meta(&mut r, &mut f, h);
        r.write(&mut f, &command(START)).unwrap();
        let mut p = data(0, &b[..16]);
        p[6] ^= 1;
        assert_eq!(r.write(&mut f, &p), Err(Error::Crc));
        assert_eq!(r.next, 0);
        assert_eq!(r.write(&mut f, &data(16, &b[16..32])), Err(Error::Order));
        r.write(&mut f, &data(0, &b[..16])).unwrap();
        assert_eq!(r.write(&mut f, &command(FINISH)), Err(Error::Order));
        assert!(header(&mut f, PENDING, BOARD_2350).is_none());
        recover(&mut f, BOARD_2350).unwrap().unwrap();
        assert_eq!(&f.bytes[APP as usize..(APP + SLOT) as usize], &before);
    }
    #[test]
    fn corrupt_staged_data_is_refused_before_app_erasure() {
        let mut f = initial();
        let (h, b) = image(7, 4097);
        let mut r = stage(&mut f, h, &b);
        f.bytes[STAGE as usize + 100] ^= 1;
        let before = f.mutations;
        assert_eq!(recover(&mut f, BOARD_2350), Err(Error::Image));
        assert_eq!(before, f.mutations);
        r.state = RECEIVING;
        assert_eq!(r.write(&mut f, &command(FINISH)), Err(Error::Image));
    }
    #[test]
    fn package_destination_and_vectors_cannot_target_loader_or_other_board_ram() {
        let (h, mut b) = image(7, 4097);
        assert!(h.matches(&b));
        b[4..8].copy_from_slice(&(BASE + 1).to_le_bytes());
        assert!(!vectors(&b, 2));
        let mut bad = h.bytes;
        bad[12..16].copy_from_slice(&BASE.to_le_bytes());
        let c = crc32(&bad[..60]);
        bad[60..64].copy_from_slice(&c.to_le_bytes());
        assert_eq!(Header::parse(bad, 2), Err(Error::Bounds));
        assert_eq!(crc32(b"123456789"), 0xcbf43926);
        assert!(!writable(0, 256));
        assert!(!writable(APP - 256, 256));
        assert!(!writable(STAGE + SLOT, 4096));
        assert!(!writable(u32::MAX, 256));
        assert!(!writable(ACTIVE + 4096 - 256, 512));
        assert!(writable(PENDING, 4096));
    }
    struct Bus {
        flash: Memory,
        loader: bool,
        receiver: Receiver,
        entered: usize,
        packets: usize,
    }
    impl embedded_hal_async::i2c::ErrorType for Bus {
        type Error = core::convert::Infallible;
    }
    impl embedded_hal_async::i2c::I2c for Bus {
        async fn transaction(
            &mut self,
            address: u8,
            ops: &mut [embedded_hal_async::i2c::Operation<'_>],
        ) -> Result<(), Self::Error> {
            assert_eq!(address, crate::ADDRESS);
            for op in ops {
                match op {
                    embedded_hal_async::i2c::Operation::Write(p) => {
                        assert!(p.len() <= 32);
                        self.packets += 1;
                        if *p == [INFO] {
                            continue;
                        }
                        if !self.loader {
                            assert!(enter(p));
                            self.entered += 1;
                            self.loader = true;
                            self.receiver = Receiver::new(BOARD_2350);
                        } else {
                            self.receiver.write(&mut self.flash, p).unwrap();
                            if self.receiver.run {
                                recover(&mut self.flash, BOARD_2350).unwrap().unwrap();
                                self.loader = false;
                            }
                        }
                    }
                    embedded_hal_async::i2c::Operation::Read(p) => {
                        let reply = if self.loader {
                            self.receiver.info(&mut self.flash)
                        } else {
                            info(&mut self.flash, BOARD_2350, false, 0, 0, 0)
                        };
                        p.copy_from_slice(&reply);
                    }
                }
            }
            Ok(())
        }
    }
    struct Delay;
    impl embedded_hal_async::delay::DelayNs for Delay {
        async fn delay_ns(&mut self, _: u32) {}
    }
    fn run<F: core::future::Future>(future: F) -> F::Output {
        let mut f = std::boxed::Box::pin(future);
        match f.as_mut().poll(&mut core::task::Context::from_waker(
            std::task::Waker::noop(),
        )) {
            core::task::Poll::Ready(v) => v,
            core::task::Poll::Pending => panic!("simulated transport never blocks"),
        }
    }
    #[test]
    fn teensy_uploader_roundtrip_restart_readback_and_same_image_noop() {
        let mut bus = Bus {
            flash: initial(),
            loader: false,
            receiver: Receiver::new(2),
            entered: 0,
            packets: 0,
        };
        let (h, b) = image(9, 8517);
        let mut package = h.bytes.to_vec();
        package.extend_from_slice(&b);
        let mut progress = 0;
        run(upload(&mut bus, &mut Delay, &package, |done, _| {
            progress = done
        }))
        .unwrap();
        assert_eq!(progress, h.len());
        assert_eq!(bus.entered, 1);
        assert!(!bus.loader);
        assert!(valid(&mut bus.flash, APP, h).unwrap());
        // No ENTER, erase, program or reboot for an already installed image.
        let mutations = bus.flash.mutations;
        run(upload(&mut bus, &mut Delay, &package, |_, _| {
            panic!("not another upload")
        }))
        .unwrap();
        assert_eq!(bus.entered, 1);
        assert_eq!(bus.flash.mutations, mutations);
        // Malformed/cross-board images are refused before requesting loader mode.
        package[100] ^= 1;
        assert!(matches!(
            run(upload(&mut bus, &mut Delay, &package, |_, _| {})),
            Err(UploadError::Package)
        ));
        assert_eq!(bus.entered, 1);
        assert_eq!(bus.flash.mutations, mutations);
    }
    struct BadStatus { inner: Bus, remaining: usize, reads: usize }
    impl embedded_hal_async::i2c::ErrorType for BadStatus { type Error = core::convert::Infallible; }
    impl embedded_hal_async::i2c::I2c for BadStatus {
        async fn transaction(&mut self, address: u8, ops: &mut [embedded_hal_async::i2c::Operation<'_>]) -> Result<(), Self::Error> {
            self.inner.transaction(address, ops).await?;
            for op in ops {
                if let embedded_hal_async::i2c::Operation::Read(bytes) = op {
                    self.reads += 1;
                    if self.remaining != 0 { bytes[31] ^= 1; self.remaining -= 1; }
                }
            }
            Ok(())
        }
    }
    #[test]
    fn corrupt_status_retries_are_bounded_and_never_mutate_flash() {
        let inner = Bus { flash: initial(), loader: false, receiver: Receiver::new(2), entered: 0, packets: 0 };
        let mutations = inner.flash.mutations;
        let mut b = BadStatus { inner, remaining: 2, reads: 0 };
        assert!(run(query_retry(&mut b, &mut Delay)).is_ok());
        assert_eq!(b.reads, 3);
        assert_eq!(b.inner.entered, 0);
        assert_eq!(b.inner.flash.mutations, mutations);
        b.reads = 0;
        b.remaining = 10;
        assert!(matches!(run(query_retry(&mut b, &mut Delay)), Err(UploadError::Protocol)));
        assert_eq!(b.reads, 5);
        assert_eq!(b.inner.entered, 0);
        assert_eq!(b.inner.flash.mutations, mutations);
    }
}

#[derive(Debug)]
pub enum UploadError<E> {
    Bus(E),
    Package,
    Protocol,
    Refused(u8),
    Readback,
}
/// Status is selected/read only; never erases or boots a panel.
pub async fn query<I: embedded_hal_async::i2c::I2c>(
    bus: &mut I,
) -> Result<[u8; 32], UploadError<I::Error>> {
    let mut s = [0; 32];
    bus.write_read(crate::ADDRESS, &[INFO], &mut s)
        .await
        .map_err(UploadError::Bus)?;
    if &s[..4] != b"OSPU" || s[4] != 1 || !matches!(s[5], 1 | 2) || s[6] > 1 || !checked(&s) {
        return Err(UploadError::Protocol);
    }
    Ok(s)
}
/// Only the selected status read is retried. No flash command, ENTER, or RUN is replayed.
async fn query_retry<I: embedded_hal_async::i2c::I2c, D: embedded_hal_async::delay::DelayNs>(
    bus: &mut I, delay: &mut D,
) -> Result<[u8; 32], UploadError<I::Error>> {
    let mut retries = 0;
    loop {
        match query(bus).await {
            Err(UploadError::Protocol) if retries < 4 => {
                retries += 1;
                delay.delay_ms(10).await;
            }
            result => return result,
        }
    }
}
fn same(s: &[u8; 32], h: Header) -> bool {
    s[5] == h.board()
        && s[16..20] == h.bytes[16..20]
        && s[20..24] == h.bytes[52..56]
        && s[24..28] == h.bytes[20..24]
}
/// Explicitly invoked updater only. No default/live host invokes it. Board identity,
/// bounded destination, full SHA-256 and vectors are checked before ENTER is sent.
/// Local updater never sends screen state, settings commands or RF changes.
pub async fn upload<I: embedded_hal_async::i2c::I2c, D: embedded_hal_async::delay::DelayNs>(
    bus: &mut I,
    delay: &mut D,
    package: &[u8],
    mut progress: impl FnMut(u32, u32),
) -> Result<(), UploadError<I::Error>> {
    if package.len() < HEADER {
        return Err(UploadError::Package);
    }
    let mut s = query_retry(bus, delay).await?;
    let h = Header::parse(package[..HEADER].try_into().unwrap(), s[5])
        .map_err(|_| UploadError::Package)?;
    let image = &package[HEADER..];
    if !h.matches(image) {
        return Err(UploadError::Package);
    }
    if s[6] == 0 && same(&s, h) {
        return Ok(());
    }
    if s[6] == 0 {
        bus.write(crate::ADDRESS, &command(ENTER))
            .await
            .map_err(UploadError::Bus)?;
        delay.delay_ms(2000).await;
        s = query_retry(bus, delay).await?;
    }
    if s[6] != 1 || s[5] != h.board() {
        return Err(UploadError::Protocol);
    }
    if s[7] == READY {
        return Err(UploadError::Refused(Error::State.code()));
    }
    bus.write(crate::ADDRESS, &command(ABORT))
        .await
        .map_err(UploadError::Bus)?;
    delay.delay_ms(10).await;
    for i in 0..4 {
        let mut p = [0; 20];
        p[0] = META;
        p[1] = i;
        p[2..18].copy_from_slice(&h.bytes[i as usize * 16..i as usize * 16 + 16]);
        seal(&mut p);
        bus.write(crate::ADDRESS, &p)
            .await
            .map_err(UploadError::Bus)?;
        delay.delay_ms(5).await;
    }
    bus.write(crate::ADDRESS, &command(START))
        .await
        .map_err(UploadError::Bus)?;
    delay.delay_ms(400).await;
    s = query_retry(bus, delay).await?;
    if s[12] != 0 {
        return Err(UploadError::Refused(s[12]));
    }
    if s[6] != 1 || s[7] != RECEIVING || word(&s, 8) != 0 {
        return Err(UploadError::Protocol);
    }
    for (i, chunk) in image.chunks(16).enumerate() {
        let offset = i as u32 * 16;
        let end = offset + chunk.len() as u32;
        let mut p = [0; 23];
        p[0] = DATA;
        p[1..5].copy_from_slice(&offset.to_le_bytes());
        p[5..5 + chunk.len()].copy_from_slice(chunk);
        let len = chunk.len() + 7;
        seal(&mut p[..len]);
        bus.write(crate::ADDRESS, &p[..len])
            .await
            .map_err(UploadError::Bus)?;
        // Bootloader is single core, no DMA; NOR erase/program briefly masks its IRQs.
        // Host waits at transaction boundaries rather than holding SCL through writes.
        delay
            .delay_ms(if offset % 4096 == 0 {
                400
            } else if end % 256 == 0 || end == h.len() {
                20
            } else {
                1
            })
            .await;
        if end % 256 == 0 || end == h.len() {
            s = query_retry(bus, delay).await?;
            if s[12] != 0 {
                return Err(UploadError::Refused(s[12]));
            }
            if s[6] != 1 || s[7] != RECEIVING || word(&s, 8) != end {
                return Err(UploadError::Readback);
            }
        }
        if end % 4096 == 0 || end == h.len() {
            progress(end, h.len());
        }
    }
    bus.write(crate::ADDRESS, &command(FINISH))
        .await
        .map_err(UploadError::Bus)?;
    delay.delay_ms(1000).await;
    s = query_retry(bus, delay).await?;
    if s[12] != 0 {
        return Err(UploadError::Refused(s[12]));
    }
    if s[6] != 1 || s[7] != READY {
        return Err(UploadError::Readback);
    }
    bus.write(crate::ADDRESS, &command(RUN))
        .await
        .map_err(UploadError::Bus)?;
    // Bounded wait accommodates full 768 KiB slot copy with conservative erase times.
    // Each failed read releases the controller via the caller's bounded I2C implementation.
    for _ in 0..120 {
        delay.delay_ms(1000).await;
        if let Ok(status) = query(bus).await {
            if status[6] == 0 && same(&status, h) {
                return Ok(());
            }
        }
    }
    Err(UploadError::Readback)
}
