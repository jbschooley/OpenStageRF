// SPDX-License-Identifier: AGPL-3.0-or-later
//! Compressed firmware updates (`b"OSRFUPD2"`): an image too big for the 512 KiB staging buffer
//! (OCRAM2) goes over USB deflated, is staged compressed and is inflated twice, once to check
//! it and once to write it, never whole in RAM.
//!
//! The header ([`HEADER2_BYTES`]): [`MAGIC2`], the compressed length, its CRC-32, the image's
//! length and its CRC-32 (u32 LE each, CRC-32 as zlib's).  The payload is a raw deflate stream
//! (RFC 1951, no zlib or gzip wrapper: `zlib.compressobj(9, zlib.DEFLATED, -15)`) of a flat
//! image from 0x3000_0000, the same bytes the `b"OSRFUPD1"` path takes as they are.
//!
//! [`install`] is the whole write, in this order, nothing touching the NOR before step 3:
//!
//! 1. the staged bytes' CRC against the header (step 1, as the plain path's re-check);
//! 2. [`verify`]: a full inflate with nothing written: the stream must end exactly at the
//!    staged length and inflate to exactly the header's length and CRC-32 (step 10, [`Bad`]),
//!    and the inflated image must pass `image::check_image` (step 2, `image::Reject` codes) as
//!    the plain path's does, on its first 8 KiB plus the vector table's and boot data's words
//!    caught on the way past (`image::check_image_head`); then the boot FCB's check (step 9);
//! 3. the NOR opened (the caller's: the ROM driver from the boot FCB, steps 3 and 4), the
//!    sectors the image covers erased (5), a second inflate programming it page by page (6),
//!    the NOR read back and CRC-checked against the header's image CRC (7).  The step and status
//!    codes are the plain path's (`update.rs`'s `Failed`); step 6 with status 0 is this pass's
//!    own inflate failing (it cannot once step 2 passed on the same bytes).
//!
//! The inflater is `miniz_oxide`'s streaming core (no allocation) writing into a wrapping
//! [`WINDOW_BYTES`] window; it and the rest of the work state are one [`Work`], which the
//! firmware keeps at the top of OCRAM2 above the staged bytes (`update.rs`).
//!
//! Pure `core` code over a [`Flash`] trait, so it is tested on the host against real images:
//! `cargo test -p osrf-board-rt1176 --target aarch64-apple-darwin zimage` (`RT1176_BINS`).

use miniz_oxide::inflate::core::{decompress, DecompressorOxide};
use miniz_oxide::inflate::TINFLStatus;

use crate::image::{self, Reject, HEADER_BYTES, PAGE_BYTES, SECTOR_BYTES};
use crate::romapi::crc32_update;

pub const MAGIC2: [u8; 8] = *b"OSRFUPD2";
pub const HEADER2_BYTES: usize = 24;
/// The inflater's output window: deflate's longest match distance, a power of two (the
/// wrapping mode of `miniz_oxide::inflate::core::decompress`).
pub const WINDOW_BYTES: usize = 32 * 1024;
/// The longest image the compressed path writes (the NOR's settings live from 0x7C_0000).
pub const MAX_IMAGE_BYTES: usize = 1024 * 1024;

const PAGE: usize = PAGE_BYTES as usize;

/// The `b"OSRFUPD2"` header's fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header2 {
    /// The compressed bytes sent (and staged) and their CRC-32.
    pub zlen: usize,
    pub zcrc: u32,
    /// The image they inflate to and its CRC-32.
    pub len: usize,
    pub crc: u32,
}

impl Header2 {
    /// The fields of a header (its first 8 bytes [`MAGIC2`]); `None` if they are out of range:
    /// the compressed length 1..=`stage_max`, the image [`HEADER_BYTES`]..=[`MAX_IMAGE_BYTES`].
    pub fn parse(b: &[u8; HEADER2_BYTES], stage_max: usize) -> Option<Header2> {
        let w = |at: usize| u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
        let h = Header2 { zlen: w(8) as usize, zcrc: w(12), len: w(16) as usize, crc: w(20) };
        let ok = b[..8] == MAGIC2
            && (1..=stage_max).contains(&h.zlen)
            && (HEADER_BYTES..=MAX_IMAGE_BYTES).contains(&h.len);
        ok.then_some(h)
    }
}

/// The plain path's header magic (`update.rs`: length and CRC-32 follow, 16 bytes in all).
pub const MAGIC1: [u8; 8] = *b"OSRFUPD1";

/// A complete update header, as [`HeaderBuf::push`] gives it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hdr {
    /// `b"OSRFUPD1"`: the image's length and CRC-32 (the caller checks the length).
    Plain { len: usize, crc: u32 },
    /// `b"OSRFUPD2"`: its fields, or `None` out of range ([`Header2::parse`]).
    Z(Option<Header2>),
}

/// Collects an update header of either kind from the host's bytes: the magic a byte at a time,
/// then the rest of that kind's header; bytes that are not the start of one of the magics are
/// dropped (resynchronising at the next "O", which the magics have only at their start).
#[derive(Clone, Copy)]
pub struct HeaderBuf {
    buf: [u8; HEADER2_BYTES],
    n: usize,
}

impl HeaderBuf {
    pub const fn new() -> HeaderBuf {
        HeaderBuf { buf: [0; HEADER2_BYTES], n: 0 }
    }

    /// Bytes of a header held so far.
    pub fn len(&self) -> usize {
        self.n
    }

    /// Take bytes from the front of `data` (non-empty): returns how many, and the header once
    /// one is complete (the buffer is then empty again).  `stage_z_max` as for [`Header2::parse`].
    pub fn push(&mut self, data: &[u8], stage_z_max: usize) -> (usize, Option<Hdr>) {
        let want = if self.n < 8 {
            self.n + 1
        } else if self.buf[..8] == MAGIC1 {
            16
        } else {
            HEADER2_BYTES
        };
        let take = (want - self.n).min(data.len());
        self.buf[self.n..self.n + take].copy_from_slice(&data[..take]);
        self.n += take;
        let have = self.n.min(8);
        if self.buf[..have] != MAGIC1[..have] && self.buf[..have] != MAGIC2[..have] {
            // the byte that broke the match may start the next magic
            self.n = 0;
            if take == 1 && data[0] == MAGIC1[0] {
                self.buf[0] = data[0];
                self.n = 1;
            }
            return (take, None);
        }
        if self.n < want || self.n <= 8 {
            return (take, None);
        }
        self.n = 0;
        let b = &self.buf;
        let w = |at: usize| u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
        let hdr = if self.buf[..8] == MAGIC1 {
            Hdr::Plain { len: w(8) as usize, crc: w(12) }
        } else {
            Hdr::Z(Header2::parse(b, stage_z_max))
        };
        (take, Some(hdr))
    }
}

/// Why the compressed stream itself was refused (step 10, [`Bad::code`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bad {
    /// Not a deflate stream, or one cut short.
    Corrupt,
    /// It inflates past the header's image length.
    Long,
    /// It ends before the header's image length.
    Short,
    /// The inflated image's CRC-32 is not the header's.
    Crc,
    /// Bytes after the end of the deflate stream.
    Trailing,
}

impl Bad {
    pub const fn code(self) -> u32 {
        match self {
            Bad::Corrupt => 1,
            Bad::Long => 2,
            Bad::Short => 3,
            Bad::Crc => 4,
            Bad::Trailing => 5,
        }
    }
}

/// The step that failed and its status, as the plain path's `Failed`: 1 the staged CRC, 2 the
/// image's checks (`Reject::code`), 3-4 the caller's NOR set-up, 5 erase, 6 program (status 0:
/// the inflate), 7 the read-back (status 0: CRC), 9 the boot FCB's check, 10 the compressed
/// stream ([`Bad::code`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fail(pub u32, pub i32);

impl Fail {
    fn bad(b: Bad) -> Fail {
        Fail(10, b.code() as i32)
    }
    fn reject(r: Reject) -> Fail {
        Fail(2, r.code() as i32)
    }
}

/// The NOR as [`install`] uses it (the firmware's: the boot ROM's driver, `romapi::Nor`).
pub trait Flash {
    fn erase(&mut self, offset: u32, len: u32) -> Result<(), i32>;
    fn program_page(&mut self, offset: u32, page: &[u32; PAGE / 4]) -> Result<(), i32>;
    fn read(&mut self, offset: u32, buf: &mut [u32; PAGE / 4]) -> Result<(), i32>;
}

impl<F: Flash> Flash for &mut F {
    fn erase(&mut self, offset: u32, len: u32) -> Result<(), i32> {
        (**self).erase(offset, len)
    }
    fn program_page(&mut self, offset: u32, page: &[u32; PAGE / 4]) -> Result<(), i32> {
        (**self).program_page(offset, page)
    }
    fn read(&mut self, offset: u32, buf: &mut [u32; PAGE / 4]) -> Result<(), i32> {
        (**self).read(offset, buf)
    }
}

impl Flash for crate::romapi::Nor {
    fn erase(&mut self, offset: u32, len: u32) -> Result<(), i32> {
        crate::romapi::Nor::erase(self, offset, len)
    }
    fn program_page(&mut self, offset: u32, page: &[u32; PAGE / 4]) -> Result<(), i32> {
        crate::romapi::Nor::program_page(self, offset, page)
    }
    fn read(&mut self, offset: u32, buf: &mut [u32; PAGE / 4]) -> Result<(), i32> {
        crate::romapi::Nor::read(self, offset, buf)
    }
}

/// [`Work`]'s size (the firmware reserves it, `update.rs`).
pub const WORK_BYTES: usize = core::mem::size_of::<Work>();

/// The inflater's state and window and what [`verify`] keeps of the image: one block of RAM the
/// firmware places itself (no allocation, too big for a stack).  All-zero bytes are a valid
/// `Work` (`DecompressorOxide::new` is all fields 0, its state `Start` = 0), which is how the
/// firmware makes one ([`Work::from_zeroed`]; the host tests make theirs the same way).
#[repr(C, align(8))]
pub struct Work {
    window: [u8; WINDOW_BYTES],
    inflate: DecompressorOxide,
    keep: Keep,
}

/// What [`verify`] keeps of the image and [`install`]'s page buffer (apart from the window, so
/// the sinks can borrow both).
#[repr(C)]
struct Keep {
    /// The image's first [`HEADER_BYTES`].
    head: [u8; HEADER_BYTES],
    /// The vector table's first two words and the boot data's three, from the image (their
    /// offsets from the IVT in `head`); `usize::MAX` until known.
    vt_at: usize,
    vt: [u8; 8],
    bd_at: usize,
    bd: [u8; 12],
    page: [u32; PAGE / 4],
    /// The address the image is linked to run from (`image::check_image_at`); 0 (a zeroed
    /// `Work`) means `image::FLASH_BASE`.
    base: u32,
}

impl Work {
    /// A `Work` at `at`, zeroed.
    ///
    /// # Safety
    ///
    /// `at` is valid for writes of `size_of::<Work>()` bytes, 8-aligned, and nothing else uses
    /// those bytes for the returned lifetime.
    pub unsafe fn from_zeroed<'a>(at: *mut u8) -> &'a mut Work {
        // SAFETY: the caller's; all-zero bytes are a valid Work (type comment)
        unsafe {
            core::ptr::write_bytes(at, 0, core::mem::size_of::<Work>());
            &mut *(at as *mut Work)
        }
    }

    /// The image is linked to run from `base` (an A/B slot's link address), not the NOR's
    /// start: the checks take its IVT's pointers relative to it (`image::check_image_at`).
    pub fn set_base(&mut self, base: u32) {
        self.keep.base = base;
    }
}

impl Keep {
    fn base(&self) -> u32 {
        if self.base == 0 {
            image::FLASH_BASE
        } else {
            self.base
        }
    }

    fn byte_at(&self, at: usize) -> u8 {
        if at < HEADER_BYTES {
            self.head[at]
        } else if (self.vt_at..self.vt_at.saturating_add(8)).contains(&at) {
            self.vt[at - self.vt_at]
        } else if (self.bd_at..self.bd_at.saturating_add(12)).contains(&at) {
            self.bd[at - self.bd_at]
        } else {
            0
        }
    }

    fn word_at(&self, at: usize) -> u32 {
        u32::from_le_bytes([self.byte_at(at), self.byte_at(at + 1), self.byte_at(at + 2), self.byte_at(at + 3)])
    }

    /// Keep what the image checks need from the inflated bytes at `pos`.
    fn catch(&mut self, pos: usize, data: &[u8]) {
        let copy = |dst: &mut [u8], dst_at: usize| {
            // the overlap of [pos, pos + len) with [dst_at, dst_at + dst.len())
            let lo = pos.max(dst_at);
            let hi = (pos + data.len()).min(dst_at.saturating_add(dst.len()));
            if lo < hi {
                dst[lo - dst_at..hi - dst_at].copy_from_slice(&data[lo - pos..hi - pos]);
            }
        };
        copy(&mut self.head, 0);
        if self.vt_at == usize::MAX && pos + data.len() >= HEADER_BYTES {
            // the head is complete: where the IVT says the vector table and boot data are
            let w = |at: usize| u32::from_le_bytes([self.head[at], self.head[at + 1], self.head[at + 2], self.head[at + 3]]);
            let iv = image::IVT_OFFSET;
            self.vt_at = w(iv + 4).wrapping_sub(self.base()) as usize;
            self.bd_at = w(iv + 16).wrapping_sub(self.base()) as usize;
        }
        if self.vt_at != usize::MAX {
            let (vt_at, bd_at) = (self.vt_at, self.bd_at);
            copy(&mut self.vt, vt_at);
            copy(&mut self.bd, bd_at);
        }
    }
}

/// Inflate `z` (all of the stream) through `w`'s window, handing each run of output to `sink`
/// with its offset in the image; stops at `max` bytes ([`Bad::Long`]).  Returns the length.
fn inflate<E>(
    z: &[u8],
    w: &mut Work,
    max: usize,
    mut sink: impl FnMut(&mut Keep, usize, &[u8]) -> Result<(), E>,
) -> Result<usize, Result<Bad, E>> {
    w.inflate.init();
    let (mut in_pos, mut out_pos, mut total) = (0usize, 0usize, 0usize);
    loop {
        // no TINFL_FLAG_HAS_MORE_INPUT: all of the stream is here, so a cut one is an error
        let (st, n_in, n_out) = decompress(&mut w.inflate, &z[in_pos..], &mut w.window, out_pos, 0);
        in_pos += n_in;
        if total + n_out > max {
            return Err(Ok(Bad::Long));
        }
        sink(&mut w.keep, total, &w.window[out_pos..out_pos + n_out]).map_err(Err)?;
        total += n_out;
        out_pos = (out_pos + n_out) & (WINDOW_BYTES - 1);
        match st {
            TINFLStatus::Done => break,
            // (out_pos never sits at the window's end, so each call makes progress)
            TINFLStatus::HasMoreOutput if n_in + n_out > 0 => {}
            _ => return Err(Ok(Bad::Corrupt)),
        }
    }
    if in_pos != z.len() {
        return Err(Ok(Bad::Trailing));
    }
    Ok(total)
}

/// The compressed stream `z` inflates to exactly the image `h` names, and that image may be
/// written to this board (`image::check_image`, against the running image's tag); nothing is
/// written anywhere but `w`.
pub fn verify(z: &[u8], h: &Header2, w: &mut Work, running_tag: &[u8]) -> Result<(), Fail> {
    w.keep.vt_at = usize::MAX;
    w.keep.bd_at = usize::MAX;
    let mut crc = 0u32;
    let len = inflate::<()>(z, w, h.len, |k, pos, data| {
        crc = crc32_update(crc, data);
        k.catch(pos, data);
        Ok(())
    })
    .map_err(|e| Fail::bad(e.unwrap_or(Bad::Corrupt)))?;
    if len != h.len {
        return Err(Fail::bad(Bad::Short));
    }
    if crc != h.crc {
        return Err(Fail::bad(Bad::Crc));
    }
    let k = &w.keep;
    image::check_image_head_at(&k.head, len as u32, |at| k.word_at(at), running_tag, k.base()).map_err(Fail::reject)
}

/// [`verify`] a bounded step at a time, for a caller that must keep other work running between
/// steps (the rack's receive-time check, with audio running and interrupts on): each
/// [`Verify::step`] inflates at most `in_step` stream bytes or checks at most `out_step` inflated
/// bytes.  The same checks and the same verdict as [`verify`]; `w` and `z` must not change
/// between the steps of one check.
#[derive(Clone, Copy, Debug, Default)]
pub struct Verify {
    started: bool,
    ended: bool,
    in_pos: usize,
    out_pos: usize,
    total: usize,
    crc: u32,
    /// Inflated bytes in the window not yet checked: where, how many.
    pend_at: usize,
    pend_n: usize,
    /// Steps in a row that took no input and gave no output (the input slice grows with them).
    stalls: usize,
}

impl Verify {
    /// Stream bytes inflated so far (progress).
    pub fn input_done(&self) -> usize {
        self.in_pos
    }

    pub const fn new() -> Self {
        Verify { started: false, ended: false, in_pos: 0, out_pos: 0, total: 0, crc: 0, pend_at: 0, pend_n: 0, stalls: 0 }
    }

    /// One step; `Some(verdict)` once the check is done (call [`Verify::new`] for another).
    pub fn step(&mut self, z: &[u8], h: &Header2, w: &mut Work, running_tag: &[u8], in_step: usize, out_step: usize) -> Option<Result<(), Fail>> {
        use miniz_oxide::inflate::core::inflate_flags::TINFL_FLAG_HAS_MORE_INPUT;
        if !self.started {
            *self = Verify::new();
            self.started = true;
            w.inflate.init();
            w.keep.vt_at = usize::MAX;
            w.keep.bd_at = usize::MAX;
            return None;
        }
        if self.pend_n > 0 {
            let k = self.pend_n.min(out_step.max(1));
            let data = &w.window[self.pend_at..self.pend_at + k];
            self.crc = crc32_update(self.crc, data);
            w.keep.catch(self.total, data);
            self.total += k;
            self.pend_at += k;
            self.pend_n -= k;
            return None;
        }
        if self.ended {
            let r = if self.in_pos != z.len() {
                Err(Fail::bad(Bad::Trailing))
            } else if self.total != h.len {
                Err(Fail::bad(Bad::Short))
            } else if self.crc != h.crc {
                Err(Fail::bad(Bad::Crc))
            } else {
                let k = &w.keep;
                image::check_image_head_at(&k.head, self.total as u32, |at| k.word_at(at), running_tag, k.base()).map_err(Fail::reject)
            };
            self.started = false;
            return Some(r);
        }
        let end = self.in_pos.saturating_add(in_step.max(1).saturating_mul(1 + self.stalls)).min(z.len());
        let flags = if end < z.len() { TINFL_FLAG_HAS_MORE_INPUT } else { 0 };
        let (st, n_in, n_out) = decompress(&mut w.inflate, &z[self.in_pos..end], &mut w.window, self.out_pos, flags);
        self.in_pos += n_in;
        let fail = |s: &mut Verify, b: Bad| {
            s.started = false;
            Some(Err(Fail::bad(b)))
        };
        if self.total + n_out > h.len {
            return fail(self, Bad::Long);
        }
        self.pend_at = self.out_pos;
        self.pend_n = n_out;
        self.out_pos = (self.out_pos + n_out) & (WINDOW_BYTES - 1);
        let progress = n_in + n_out > 0;
        self.stalls = if progress { 0 } else { self.stalls + 1 };
        match st {
            TINFLStatus::Done => self.ended = true,
            TINFLStatus::HasMoreOutput if progress => {}
            // all of this slice taken, more of the stream to come
            TINFLStatus::NeedsMoreInput if flags != 0 => {}
            _ => return fail(self, Bad::Corrupt),
        }
        None
    }
}

/// Write the compressed image `z` (staged, header `h`) to the NOR (module comment): verified
/// whole first, then `open` (the NOR driver set up, writes enabled), erase, program, read-back.
/// On success the NOR holds the image; returns its CRC-32 as read back.
pub fn install<F: Flash>(
    z: &[u8],
    h: &Header2,
    w: &mut Work,
    running_tag: &[u8],
    boot_fcb: &[u8],
    open: impl FnOnce() -> Result<F, Fail>,
) -> Result<u32, Fail> {
    if z.len() != h.zlen || crc32_update(0, z) != h.zcrc {
        return Err(Fail(1, 0));
    }
    verify(z, h, w, running_tag)?;
    image::check_fcb(boot_fcb).map_err(|r| Fail(9, r.code() as i32))?;
    let mut nor = open()?;
    let erase_len = (h.len as u32).div_ceil(SECTOR_BYTES) * SECTOR_BYTES;
    nor.erase(0, erase_len).map_err(|s| Fail(5, s))?;

    // the second inflate, a page at a time into w.page (bytes in its words, the NOR's order)
    let r = inflate(z, w, h.len, |k, pos, data| {
        let mut done = 0;
        while done < data.len() {
            let p = (pos + done) % PAGE;
            let take = (PAGE - p).min(data.len() - done);
            // SAFETY: the page buffer's words as its 256 bytes
            let page = unsafe { &mut *(k.page.as_mut_ptr() as *mut [u8; PAGE]) };
            page[p..p + take].copy_from_slice(&data[done..done + take]);
            done += take;
            if p + take == PAGE {
                nor.program_page((pos + done - PAGE) as u32, &k.page)?;
            }
        }
        Ok(())
    });
    let len = r.map_err(|e| match e {
        Ok(_) => Fail(6, 0),
        Err(s) => Fail(6, s),
    })?;
    if len != h.len {
        return Err(Fail(6, 0));
    }
    if len % PAGE != 0 {
        // the last, partial page: the rest erased-state 0xFF
        // SAFETY: as above
        let page = unsafe { &mut *(w.keep.page.as_mut_ptr() as *mut [u8; PAGE]) };
        page[len % PAGE..].fill(0xFF);
        nor.program_page((len - len % PAGE) as u32, &w.keep.page).map_err(|s| Fail(6, s))?;
    }

    // read back (the ROM's IP reads in the firmware, so no stale AHB prefetch data)
    let mut got = 0u32;
    let mut off = 0usize;
    while off < len {
        let n = PAGE.min(len - off);
        nor.read(off as u32, &mut w.keep.page).map_err(|s| Fail(7, s))?;
        // SAFETY: plain words as bytes
        let bytes = unsafe { core::slice::from_raw_parts(w.keep.page.as_ptr() as *const u8, n) };
        got = crc32_update(got, bytes);
        off += n;
    }
    if got != h.crc {
        return Err(Fail(7, 0));
    }
    Ok(got)
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::boxed::Box;
    use std::vec;
    use std::vec::Vec;

    use super::*;

    /// A zeroed `Work` on the heap, as the firmware's in OCRAM2.
    fn work() -> Box<Work> {
        let layout = std::alloc::Layout::new::<Work>();
        // SAFETY: a fresh allocation of Work's layout, all-zero bytes being a valid Work
        unsafe { Box::from_raw(std::alloc::alloc_zeroed(layout) as *mut Work) }
    }

    /// The NOR as a byte array (erased = 0xFF), with a log of what was done to it.
    struct MockNor {
        mem: Vec<u8>,
        ops: Vec<&'static str>,
        fail_program_at: Option<u32>,
    }

    impl MockNor {
        fn new() -> MockNor {
            MockNor { mem: vec![0xA5; 2 * MAX_IMAGE_BYTES], ops: Vec::new(), fail_program_at: None }
        }
    }

    impl Flash for MockNor {
        fn erase(&mut self, offset: u32, len: u32) -> Result<(), i32> {
            assert_eq!(offset % SECTOR_BYTES, 0);
            assert_eq!(len % SECTOR_BYTES, 0);
            self.ops.push("erase");
            self.mem[offset as usize..(offset + len) as usize].fill(0xFF);
            Ok(())
        }
        fn program_page(&mut self, offset: u32, page: &[u32; PAGE / 4]) -> Result<(), i32> {
            assert_eq!(offset as usize % PAGE, 0);
            self.ops.push("program");
            if self.fail_program_at == Some(offset) {
                return Err(4242);
            }
            for (i, w) in page.iter().enumerate() {
                for (j, b) in w.to_le_bytes().iter().enumerate() {
                    let m = &mut self.mem[offset as usize + 4 * i + j];
                    assert_eq!(*m, 0xFF, "programmed twice or not erased at {:#x}", offset as usize + 4 * i + j);
                    *m = *b;
                }
            }
            Ok(())
        }
        fn read(&mut self, offset: u32, buf: &mut [u32; PAGE / 4]) -> Result<(), i32> {
            for (i, w) in buf.iter_mut().enumerate() {
                let at = offset as usize + 4 * i;
                *w = u32::from_le_bytes(self.mem[at..at + 4].try_into().unwrap());
            }
            Ok(())
        }
    }

    const BOARD: &[u8] = b"rt1176-visioncb";

    fn running() -> [u8; image::TAG_BYTES] {
        image::make_tag(BOARD, 0x1_0000)
    }

    fn put(img: &mut [u8], at: usize, v: u32) {
        img[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }

    /// A synthetic image laid out as ours (image.rs's tests), its vector table at `vt`, with
    /// pseudo-random filler (some of it compressible) after the boot header.
    fn synthetic(len: usize, vt: u32) -> Vec<u8> {
        let mut img = vec![0xFFu8; len];
        let f = image::FCB_OFFSET;
        img[f..f + 4].copy_from_slice(b"FCFB");
        put(&mut img, f + 4, 0x5601_0000);
        img[f + 0x44] = 1;
        put(&mut img, f + 0x50, image::FLASH_BYTES);
        for o in [0x54, 0x58, 0x5C] {
            put(&mut img, f + o, 0);
        }
        put(&mut img, f + 0x1C0, 256);
        put(&mut img, f + 0x1C4, 4096);
        img[image::TAG_OFFSET..image::TAG_OFFSET + image::TAG_BYTES].copy_from_slice(&image::make_tag(BOARD, len as u32));
        for (k, w) in [0x4020_00D1, image::FLASH_BASE + vt, 0, 0, 0x3000_1020, 0x3000_1000, 0, 0].iter().enumerate() {
            put(&mut img, image::IVT_OFFSET + 4 * k, *w);
        }
        put(&mut img, 0x1020, image::FLASH_BASE);
        put(&mut img, 0x1024, len as u32 - 0x30);
        put(&mut img, 0x1028, 0);
        let mut x = 0x1234_5678u32;
        for (i, b) in img[HEADER_BYTES..].iter_mut().enumerate() {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            *b = if (i / 4096) % 2 == 0 { (x >> 24) as u8 } else { (i % 61) as u8 };
        }
        put(&mut img, vt as usize, 0x2000_8000);
        put(&mut img, vt as usize + 4, image::FLASH_BASE + vt + 0x401);
        img
    }

    fn deflate(img: &[u8]) -> Vec<u8> {
        miniz_oxide::deflate::compress_to_vec(img, 9)
    }

    fn header(img: &[u8], z: &[u8]) -> Header2 {
        Header2 { zlen: z.len(), zcrc: crc32_update(0, z), len: img.len(), crc: crc32_update(0, img) }
    }

    /// Install `z` onto a mock NOR; the result and the NOR.
    fn run(z: &[u8], h: &Header2, fcb: &[u8]) -> (Result<u32, Fail>, MockNor) {
        // the stepped check gives the one-pass check's verdict, at any step sizes
        let mut w = work();
        let want = verify(z, h, &mut w, &running());
        for (in_step, out_step) in [(1, 1), (64, 100), (512, 1024), (usize::MAX / 4, usize::MAX)] {
            if in_step == 1 && h.len > 0x2_0000 {
                continue;
            }
            assert_eq!(stepped(z, h, in_step, out_step), want, "steps {in_step}/{out_step}");
        }
        let mut nor = MockNor::new();
        let mut w = work();
        let r = install(z, h, &mut w, &running(), fcb, || Ok(&mut nor));
        (r, nor)
    }

    /// [`Verify`] stepped to its verdict.
    fn stepped(z: &[u8], h: &Header2, in_step: usize, out_step: usize) -> Result<(), Fail> {
        let mut w = work();
        let mut v = Verify::new();
        for _ in 0..50_000_000 {
            if let Some(r) = v.step(z, h, &mut w, &running(), in_step, out_step) {
                return r;
            }
        }
        panic!("no verdict");
    }

    #[test]
    fn stepped_check_bounds_each_step() {
        let img = synthetic(WINDOW_BYTES * 3 + 1, 0x1800);
        let z = deflate(&img);
        let h = header(&img, &z);
        let mut w = work();
        let mut v = Verify::new();
        let mut steps = 0;
        loop {
            let before = (v.in_pos, v.total);
            steps += 1;
            if let Some(r) = v.step(&z, &h, &mut w, &running(), 256, 1024) {
                assert_eq!(r, Ok(()));
                break;
            }
            assert!(v.in_pos - before.0 <= 256 && v.total - before.1 <= 1024);
        }
        assert!(steps > img.len() / 1024, "{steps} steps");
        // checks_agree_with_check_image's damaged images, stepped
        for (off, val) in [(0x1004usize, 0x3002_0000u32), (0x1024, 0x2_0001), (0x2000, 0x1000_0000)] {
            let mut bad = img.clone();
            put(&mut bad, off, val);
            let z = deflate(&bad);
            assert_eq!(stepped(&z, &header(&bad, &z), 300, 700), image::check_image(&bad, &running()).map_err(Fail::reject));
        }
    }

    /// Install `img` compressed and check the NOR holds exactly it, erased past it to the
    /// sector end and untouched beyond.
    fn round_trip(img: &[u8]) {
        let z = deflate(img);
        let h = header(img, &z);
        let (r, nor) = run(&z, &h, &img[image::FCB_OFFSET..image::FCB_OFFSET + 512]);
        assert_eq!(r, Ok(h.crc));
        assert_eq!(&nor.mem[..img.len()], img);
        let end = img.len().div_ceil(4096) * 4096;
        assert!(nor.mem[img.len()..end].iter().all(|&b| b == 0xFF));
        assert!(nor.mem[end..end + 4096].iter().all(|&b| b == 0xA5));
        assert_eq!(nor.ops.iter().filter(|o| **o == "erase").count(), 1);
        assert_eq!(nor.ops[0], "erase");
    }

    #[test]
    fn work_size() {
        std::eprintln!("Work: {WORK_BYTES} bytes");
        assert!(WORK_BYTES <= 56 * 1024);
    }

    /// Feed `data` to a HeaderBuf `chunk` bytes at a time; the headers and the bytes left after
    /// each.
    fn headers(data: &[u8], chunk: usize) -> Vec<(Hdr, usize)> {
        let mut h = HeaderBuf::new();
        let mut out = Vec::new();
        let mut at = 0;
        while at < data.len() {
            let end = (at + chunk).min(data.len());
            let mut d = &data[at..end];
            while !d.is_empty() {
                let (took, got) = h.push(d, 460 * 1024);
                assert!(took > 0);
                d = &d[took..];
                if let Some(x) = got {
                    out.push((x, data.len() - (end - d.len())));
                }
            }
            at = end;
        }
        out
    }

    #[test]
    fn header_collector() {
        let mut plain = MAGIC1.to_vec();
        plain.extend_from_slice(&0x9000u32.to_le_bytes());
        plain.extend_from_slice(&0xCAFEu32.to_le_bytes());
        let mut z = MAGIC2.to_vec();
        for v in [1000u32, 0xDEAD, 0x9000, 0xBEEF] {
            z.extend_from_slice(&v.to_le_bytes());
        }
        let zh = Hdr::Z(Some(Header2 { zlen: 1000, zcrc: 0xDEAD, len: 0x9000, crc: 0xBEEF }));
        for chunk in [1, 3, 7, 16, 24, 64] {
            // each kind alone, with the image bytes after it left to the caller
            let mut d = plain.clone();
            d.extend_from_slice(b"image bytes");
            assert_eq!(headers(&d, chunk), [(Hdr::Plain { len: 0x9000, crc: 0xCAFE }, 11)], "chunk {chunk}");
            let mut d = z.clone();
            d.extend_from_slice(b"stream");
            assert_eq!(headers(&d, chunk), [(zh, 6)], "chunk {chunk}");
            // after junk that is not a magic's start
            let mut d = b"\0\0junk\x01OSRFxxOSOOSRFUPD".to_vec();
            d.extend_from_slice(&z);
            assert_eq!(headers(&d, chunk), [(zh, 0)], "chunk {chunk}");
        }
        // an OSRFUPD2 header out of range (compressed bigger than the stage)
        let mut big = z.clone();
        big[8..12].copy_from_slice(&(461u32 * 1024).to_le_bytes());
        assert_eq!(headers(&big, 5), [(Hdr::Z(None), 0)]);
        // another digit is not a header
        let mut other = z.clone();
        other[7] = b'3';
        assert_eq!(headers(&other, 24), []);
    }

    #[test]
    fn header_fields() {
        let mut b = [0u8; HEADER2_BYTES];
        b[..8].copy_from_slice(&MAGIC2);
        b[8..12].copy_from_slice(&1000u32.to_le_bytes());
        b[12..16].copy_from_slice(&0xDEADBEEFu32.to_le_bytes());
        b[16..20].copy_from_slice(&0x9000u32.to_le_bytes());
        b[20..24].copy_from_slice(&0x1234u32.to_le_bytes());
        assert_eq!(Header2::parse(&b, 2000), Some(Header2 { zlen: 1000, zcrc: 0xDEADBEEF, len: 0x9000, crc: 0x1234 }));
        assert_eq!(Header2::parse(&b, 999), None);
        b[16..20].copy_from_slice(&0x1000u32.to_le_bytes());
        assert_eq!(Header2::parse(&b, 2000), None);
        b[16..20].copy_from_slice(&(MAX_IMAGE_BYTES as u32 + 1).to_le_bytes());
        assert_eq!(Header2::parse(&b, 2000), None);
        b[16..20].copy_from_slice(&0x9000u32.to_le_bytes());
        b[7] = b'1';
        assert_eq!(Header2::parse(&b, 2000), None);
    }

    #[test]
    fn synthetic_round_trips() {
        // whole pages, a partial last page, one past the window, the vector table in and past
        // the boot header and past the window
        for (len, vt) in [(0x9000, 0x2000), (0x9000 + 77, 0x2000), (WINDOW_BYTES * 3 + 1, 0x1800), (200_000, 0x1_2340)] {
            round_trip(&synthetic(len, vt as u32));
        }
    }

    #[test]
    fn refused_before_the_nor() {
        let img = synthetic(0x2_0000, 0x2000);
        let fcb = &img[image::FCB_OFFSET..image::FCB_OFFSET + 512];
        let z = deflate(&img);
        let h = header(&img, &z);
        let expect_untouched = |r: Result<u32, Fail>, nor: MockNor, want: Fail| {
            assert_eq!(r, Err(want));
            assert!(nor.ops.is_empty(), "NOR touched: {:?}", nor.ops);
            assert!(nor.mem.iter().all(|&b| b == 0xA5));
        };
        // the staged bytes damaged (their CRC no longer the header's)
        let mut bad = z.clone();
        bad[z.len() / 2] ^= 0x10;
        let (r, nor) = run(&bad, &h, fcb);
        expect_untouched(r, nor, Fail(1, 0));
        // damaged but with a matching compressed CRC (the host's bug, or a forged header)
        let h2 = Header2 { zcrc: crc32_update(0, &bad), ..h };
        let (r, nor) = run(&bad, &h2, fcb);
        assert!(matches!(r, Err(Fail(10, 1)) | Err(Fail(10, 2)) | Err(Fail(10, 3)) | Err(Fail(10, 4))), "{r:?}");
        assert!(nor.ops.is_empty());
        // cut short
        let cut = &z[..z.len() - 100];
        let (r, nor) = run(cut, &Header2 { zlen: cut.len(), zcrc: crc32_update(0, cut), ..h }, fcb);
        expect_untouched(r, nor, Fail(10, 1));
        // trailing bytes
        let mut long = z.clone();
        long.extend_from_slice(b"junk");
        let (r, nor) = run(&long, &Header2 { zlen: long.len(), zcrc: crc32_update(0, &long), ..h }, fcb);
        expect_untouched(r, nor, Fail(10, 5));
        // the wrong image CRC in the header
        let (r, nor) = run(&z, &Header2 { crc: h.crc ^ 1, ..h }, fcb);
        expect_untouched(r, nor, Fail(10, 4));
        // the wrong image length in the header (longer: short stream; shorter: too long)
        let (r, nor) = run(&z, &Header2 { len: h.len + 4096, ..h }, fcb);
        expect_untouched(r, nor, Fail(10, 3));
        let (r, nor) = run(&z, &Header2 { len: h.len - 1, ..h }, fcb);
        expect_untouched(r, nor, Fail(10, 2));
        // a good stream of an image that fails its checks (the tag's length off by one page)
        let mut img2 = img.clone();
        img2[image::TAG_OFFSET..image::TAG_OFFSET + 32].copy_from_slice(&image::make_tag(BOARD, img.len() as u32 + 256));
        let z2 = deflate(&img2);
        let (r, nor) = run(&z2, &header(&img2, &z2), fcb);
        expect_untouched(r, nor, Fail(2, Reject::TagLength.code() as i32));
        // another board's image
        let mut img3 = img.clone();
        img3[image::TAG_OFFSET..image::TAG_OFFSET + 32].copy_from_slice(&image::make_tag(b"rt1176-mainboard", img.len() as u32));
        let z3 = deflate(&img3);
        let (r, nor) = run(&z3, &header(&img3, &z3), fcb);
        expect_untouched(r, nor, Fail(2, Reject::WrongBoard.code() as i32));
        // a vector table past the boot header, bad (caught on the way past)
        let mut img4 = img.clone();
        put(&mut img4, 0x2004, 0x6000_1031);
        let z4 = deflate(&img4);
        let (r, nor) = run(&z4, &header(&img4, &z4), fcb);
        expect_untouched(r, nor, Fail(2, Reject::VectorTable.code() as i32));
        // the boot FCB with 64 KiB sectors (SoMLabs' factory block)
        let mut f2 = fcb.to_vec();
        put(&mut f2, 0x1C4, 0x1_0000);
        let (r, nor) = run(&z, &h, &f2);
        expect_untouched(r, nor, Fail(9, Reject::FcbSectorSize.code() as i32));
        // not deflate at all
        let junk: Vec<u8> = (0..5000u32).map(|i| (i * 7919 >> 3) as u8).collect();
        let (r, nor) = run(&junk, &Header2 { zlen: junk.len(), zcrc: crc32_update(0, &junk), ..h }, fcb);
        assert!(matches!(r, Err(Fail(10, _))), "{r:?}");
        assert!(nor.ops.is_empty());
    }

    #[test]
    fn program_error_reported() {
        let img = synthetic(0x1_2000, 0x2000);
        let z = deflate(&img);
        let h = header(&img, &z);
        let mut nor = MockNor::new();
        nor.fail_program_at = Some(0x8000);
        let mut w = work();
        let r = install(&z, &h, &mut w, &running(), &img[0x400..0x600], || Ok(&mut nor));
        assert_eq!(r, Err(Fail(6, 4242)));
    }

    #[test]
    fn checks_agree_with_check_image() {
        // the streamed checks give what check_image gives on the whole image
        let base = synthetic(0x2_0000, 0x2000);
        for (off, v) in [(0x1004usize, 0x3002_0000u32), (0x1010, 0x3001_FFF8), (0x1024, 0x2_0001), (0x2000, 0x1000_0000), (0x1028, 1)] {
            let mut img = base.clone();
            put(&mut img, off, v);
            let want = image::check_image(&img, &running());
            let z = deflate(&img);
            let mut w = work();
            let got = verify(&z, &header(&img, &z), &mut w, &running());
            assert_eq!(got, want.map_err(Fail::reject), "+{off:#x} = {v:#x}");
        }
    }

    /// Update streams as `tools/rt1176_update.py` sends them (`RT1176_UPDS=a.upd:b.upd`, each
    /// its `pack(img, "always")` header and payload in one file): the header parses as the
    /// firmware parses it and the stream installs onto a mock NOR.
    #[test]
    fn tool_streams() {
        let Ok(list) = std::env::var("RT1176_UPDS") else {
            std::eprintln!("RT1176_UPDS not set: skipped");
            return;
        };
        for path in list.split(':').filter(|p| !p.is_empty()) {
            let f = std::fs::read(path).unwrap();
            let hb: [u8; HEADER2_BYTES] = f[..HEADER2_BYTES].try_into().unwrap();
            let h = Header2::parse(&hb, 460 * 1024).expect("header refused");
            let z = &f[HEADER2_BYTES..];
            assert_eq!(z.len(), h.zlen);
            let mut nor = MockNor::new();
            let mut w = work();
            // the image's own FCB as the boot FCB (the running image's on the board)
            let mut head = work();
            verify(z, &h, &mut head, &running()).unwrap();
            let fcb = head.keep.head[0x400..0x600].to_vec();
            let r = install(z, &h, &mut w, &running(), &fcb, || Ok(&mut nor));
            assert_eq!(r, Ok(h.crc), "{path}");
            assert_eq!(crc32_update(0, &nor.mem[..h.len]), h.crc);
            std::eprintln!("{path}: {} -> {} bytes, installed, CRC {:#010x}", h.zlen, h.len, h.crc);
        }
    }

    /// Real built images (`RT1176_BINS=a.bin:b.bin`, `rust-objcopy -O binary`): each
    /// round-trips through the compressed path, and damaged copies are refused untouched.
    #[test]
    fn real_images() {
        let Ok(list) = std::env::var("RT1176_BINS") else {
            std::eprintln!("RT1176_BINS not set: skipped");
            return;
        };
        for path in list.split(':').filter(|p| !p.is_empty()) {
            let img = std::fs::read(path).unwrap();
            image::check_image(&img, &running()).unwrap();
            let z = deflate(&img);
            std::eprintln!("{path}: {} -> {} bytes deflated", img.len(), z.len());
            round_trip(&img);
            let h = header(&img, &z);
            let fcb = &img[0x400..0x600];
            let mut bad = z.clone();
            bad[z.len() / 3] ^= 0x01;
            let (r, nor) = run(&bad, &Header2 { zcrc: crc32_update(0, &bad), ..h }, fcb);
            assert!(matches!(r, Err(Fail(10, _))), "{path}: corrupted stream gave {r:?}");
            assert!(nor.ops.is_empty());
            let (r, nor) = run(&bad, &h, fcb);
            assert_eq!(r, Err(Fail(1, 0)));
            assert!(nor.ops.is_empty());
            let (r, nor) = run(&z, &Header2 { crc: h.crc.wrapping_add(1), ..h }, fcb);
            assert_eq!(r, Err(Fail(10, 4)), "{path}");
            assert!(nor.ops.is_empty());
        }
    }
}
