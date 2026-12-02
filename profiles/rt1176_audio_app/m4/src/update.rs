// SPDX-License-Identifier: AGPL-3.0-or-later
//! Firmware update over USB, served by the M4: the M7's protocol (`../src/update.rs`, the one
//! `tools/rt1176_update.py` speaks) unchanged, the write done on this core while the M7 keeps
//! the audio running (DUAL_CORE_PLAN DC3: the M7 executes only from its TCMs after boot, and
//! after it hands USB over it has an MPU region forbidding the NOR's AHB window, so a stray
//! access of its would fault rather than stall).
//!
//! 1. A 16-byte header (`b"OSRFUPD1"`, length, CRC-32), answered `READY`; the image into OCRAM2
//!    ([`ipc::STAGE_ADDR`]); its CRC checked (`CRCFAIL <crc>`), then the image itself
//!    (`osrf_board_rt1176::image::check_image`: FCB, IVT, boot data, our tag naming the same
//!    board as the image running now) and the FCB the chip booted with (`check_fcb`: 4 KiB
//!    sectors, 256-byte pages); answered `RECEIVED`, or `REFUSED <step << 16 | reason>` (step 2
//!    the image, 9 the boot FCB; `image::Reject::code`) with nothing written.
//! 2. [`write_staged`]: the staged CRC and both checks again, the boot ROM's NOR driver
//!    configured from the boot FCB (copied at start-up, [`capture_boot_header`], so a retry
//!    after a failed write does not read a half-written NOR), a canary (a scratch sector erased,
//!    programmed and read back: `flash_test::canary`), the image's sectors erased and
//!    programmed, read back through the ROM (IP reads) and CRC-checked; `FLASH OK <crc>` and a
//!    chip reset (`crate::reset`), or `FLASH ERR <step> <status>` and no reset: the M4 stays up
//!    with USB and takes the update again.  After a failure at step 5, 6 or 7 the NOR holds no
//!    bootable image: the board must not be reset or powered off until an update succeeds.
//! 3. A transfer that stops for [`RX_TIMEOUT_US`] (a host killed mid-image) is dropped:
//!    `TIMEOUT`, and the next header is taken.
//!
//! Each step is also posted to the shared block (`ev`), which the M7 logs.

use core::sync::atomic::Ordering::*;

use osrf_rt1176_ipc as ipc;

use crate::image;
use crate::romapi::{self, Nor, NorConfig};

const MAGIC: &[u8; 8] = b"OSRFUPD1";
const SECTOR: u32 = image::SECTOR_BYTES;
const PAGE: usize = image::PAGE_BYTES as usize;
/// A header or image transfer with no bytes for this long is dropped.
pub const RX_TIMEOUT_US: u32 = 3_000_000;

enum State {
    Header { buf: [u8; 16], n: usize },
    Data { len: usize, crc: u32, got: usize },
    Ready { len: usize, crc: u32 },
}

static mut STATE: State = State::Header { buf: [0; 16], n: 0 };
/// When the host's last bytes came (GPT1 us).
static mut LAST_RX_US: u32 = 0;

fn state() -> &'static mut State {
    // SAFETY: this core's single thread (no interrupts); callers do not hold two references
    unsafe { &mut *core::ptr::addr_of_mut!(STATE) }
}

/// The FCB and image tag of the image the chip booted (0x3000_0400, 0x3000_0600).
struct BootHeader {
    fcb: NorConfig,
    tag: [u8; image::TAG_BYTES],
}

static mut BOOT: BootHeader = BootHeader { fcb: NorConfig([0; 512]), tag: [0; image::TAG_BYTES] };

fn boot() -> &'static BootHeader {
    // SAFETY: written once by `capture_boot_header` before USB starts, read-only afterwards
    unsafe { &*core::ptr::addr_of!(BOOT) }
}

/// Copy the boot FCB and tag out of the NOR (AHB reads), before anything can write it: main,
/// before USB starts.
pub fn capture_boot_header() {
    // SAFETY: this core's single thread, before any reader
    let b = unsafe { &mut *core::ptr::addr_of_mut!(BOOT) };
    for (i, v) in b.fcb.0.iter_mut().enumerate() {
        // SAFETY: the boot NOR's AHB window, the FCB this firmware booted with
        *v = unsafe { core::ptr::read_volatile((romapi::FLEXSPI1_AMBA_BASE as usize + image::FCB_OFFSET + i) as *const u8) };
    }
    for (i, v) in b.tag.iter_mut().enumerate() {
        // SAFETY: as above, the image tag
        *v = unsafe { core::ptr::read_volatile((romapi::FLEXSPI1_AMBA_BASE as usize + image::TAG_OFFSET + i) as *const u8) };
    }
}

/// The staged image may be written: the image's checks (step 2) and the boot FCB's (step 9),
/// the status being `image::Reject::code`.
fn check_staged(len: usize) -> Result<(), Failed> {
    image::check_image(staged(len), &boot().tag).map_err(|r| Failed(2, r.code() as i32))?;
    image::check_fcb(&boot().fcb.0).map_err(|r| Failed(9, r.code() as i32))
}

fn post(code: u32, arg: u32) {
    let sh = ipc::shared();
    sh.m4_update_arg.store(arg, Relaxed);
    sh.m4_update.store(code, Relaxed);
    sh.m4_update_seq.store(sh.m4_update_seq.load(Relaxed).wrapping_add(1), Release);
}

fn reply(text: &[u8]) {
    let mut p = [0u8; 64];
    let n = text.len().min(64 - 7);
    p[1..6].copy_from_slice(b"OSRF:");
    p[6..6 + n].copy_from_slice(&text[..n]);
    let _ = crate::usb::send_raw(&p[..7 + n]);
}

fn reply_hex(prefix: &[u8], v: u32) {
    let mut t = [0u8; 48];
    let n = prefix.len().min(38);
    t[..n].copy_from_slice(&prefix[..n]);
    t[n] = b' ';
    for i in 0..8 {
        let d = ((v >> (28 - 4 * i)) & 0xF) as u8;
        t[n + 1 + i] = if d < 10 { b'0' + d } else { b'a' + d - 10 };
    }
    reply(&t[..n + 9]);
}

fn stage() -> *mut u8 {
    ipc::STAGE_ADDR as *mut u8
}

fn staged(len: usize) -> &'static [u8] {
    // SAFETY: OCRAM2, written only by `on_host_bytes`, `len <= STAGE_BYTES`
    unsafe { core::slice::from_raw_parts(stage(), len) }
}

/// Bytes from the host (`usb.rs`).
pub fn on_host_bytes(mut data: &[u8]) {
    // SAFETY: this core's single thread
    unsafe { LAST_RX_US = crate::now_us() };
    let st = state();
    while !data.is_empty() {
        match st {
            State::Header { buf, n } => {
                let take = (16 - *n).min(data.len());
                buf[*n..*n + take].copy_from_slice(&data[..take]);
                *n += take;
                data = &data[take..];
                let have = (*n).min(8);
                if buf[..have] != MAGIC[..have] {
                    *n = 0;
                    continue;
                }
                if *n == 16 {
                    let len = u32::from_le_bytes([buf[8], buf[9], buf[10], buf[11]]) as usize;
                    let crc = u32::from_le_bytes([buf[12], buf[13], buf[14], buf[15]]);
                    *n = 0;
                    if len < 0x2000 || len > ipc::STAGE_BYTES {
                        reply(b"TOOBIG");
                        post(ipc::ev::TOOBIG, len as u32);
                        continue;
                    }
                    *st = State::Data { len, crc, got: 0 };
                    reply(b"READY");
                    post(ipc::ev::READY, len as u32);
                }
            }
            State::Data { len, crc, got } => {
                let take = (*len - *got).min(data.len());
                // SAFETY: the staging buffer, `got + take <= len <= STAGE_BYTES`
                unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), stage().add(*got), take) };
                *got += take;
                data = &data[take..];
                if *got == *len {
                    let (len, crc) = (*len, *crc);
                    let have = romapi::crc32_update(0, staged(len));
                    if have != crc {
                        *st = State::Header { buf: [0; 16], n: 0 };
                        reply_hex(b"CRCFAIL", have);
                        post(ipc::ev::CRCFAIL, have);
                    } else if let Err(Failed(step, why)) = check_staged(len) {
                        *st = State::Header { buf: [0; 16], n: 0 };
                        let code = (step << 16) | why as u32;
                        reply_hex(b"REFUSED", code);
                        post(ipc::ev::REFUSED, code);
                    } else {
                        *st = State::Ready { len, crc };
                        reply(b"RECEIVED");
                        post(ipc::ev::RECEIVED, crc);
                    }
                }
            }
            State::Ready { .. } => data = &[],
        }
    }
}

/// Drop a header or image the host stopped sending ([`RX_TIMEOUT_US`]); main's loop.
pub fn poll_timeout() {
    let st = state();
    let got = match st {
        State::Header { n: 0, .. } | State::Ready { .. } => return,
        State::Header { n, .. } => *n,
        State::Data { got, .. } => 16 + *got,
    };
    // SAFETY: this core's single thread
    if crate::now_us().wrapping_sub(unsafe { LAST_RX_US }) > RX_TIMEOUT_US {
        *st = State::Header { buf: [0; 16], n: 0 };
        reply(b"TIMEOUT");
        post(ipc::ev::TIMEOUT, got as u32);
    }
}

/// A staged image waiting to be written.
pub fn pending() -> Option<(usize, u32)> {
    match state() {
        State::Ready { len, crc } => Some((*len, *crc)),
        _ => None,
    }
}

/// No update in progress (nothing received past a header's first byte).
pub fn idle() -> bool {
    matches!(state(), State::Header { n: 0, .. })
}

/// Why the write stopped: the step (1 staged CRC, 2 image check, 3 init, 4 LUT, 5 erase,
/// 6 program, 7 verify, 8 the canary: a scratch sector erased and programmed first, nothing of
/// the image touched, 9 the boot FCB's check) and the ROM status (0 for our own checks; the
/// `image::Reject` code for steps 2 and 9).  Steps 5-7 leave the NOR without a bootable image.
pub struct Failed(pub u32, pub i32);

/// The boot ROM's NOR driver configured from the FCB the chip booted with
/// ([`capture_boot_header`]; refused unless it passes `image::check_fcb`), writes enabled.
pub fn open_nor() -> Result<Nor, Failed> {
    let fcb = &boot().fcb;
    image::check_fcb(&fcb.0).map_err(|r| Failed(9, r.code() as i32))?;
    let mut nor = Nor::init(fcb).map_err(|s| Failed(3, s))?;
    nor.enable_writes().map_err(|s| Failed(4, s))?;
    Ok(nor)
}

fn apply(len: usize, crc: u32) -> Result<u32, Failed> {
    let img = staged(len);
    if romapi::crc32_update(0, img) != crc {
        return Err(Failed(1, 0));
    }
    check_staged(len)?;
    let mut nor = open_nor()?;
    crate::flash_test::canary(&mut nor).map_err(|s| Failed(8, s))?;
    let erase_len = (len as u32).div_ceil(SECTOR) * SECTOR;
    nor.erase(0, erase_len).map_err(|s| Failed(5, s))?;
    // check_fcb: the boot FCB's pageSize is 256
    let page = PAGE;
    let mut buf = [0u32; 64];
    let mut off = 0usize;
    while off < len {
        let n = page.min(len - off);
        // SAFETY: `buf` is 64 words = 256 bytes, viewed as bytes for the page copy
        let bytes: &mut [u8; 256] = unsafe { &mut *(buf.as_mut_ptr() as *mut [u8; 256]) };
        bytes[..page].fill(0xFF);
        bytes[..n].copy_from_slice(&img[off..off + n]);
        nor.program_page(off as u32, &buf[..page / 4]).map_err(|s| Failed(6, s))?;
        off += page;
    }
    let mut got = 0u32;
    let mut off = 0usize;
    while off < len {
        let n = 256.min(len - off);
        nor.read(off as u32, &mut buf).map_err(|s| Failed(7, s))?;
        // SAFETY: plain words as bytes
        let bytes = unsafe { core::slice::from_raw_parts(buf.as_ptr() as *const u8, n) };
        got = romapi::crc32_update(got, bytes);
        off += n;
    }
    nor.clear_cache();
    if got != crc {
        return Err(Failed(7, 0));
    }
    Ok(got)
}

/// Write the staged image (module comment) and tell the host.  Written and verified: give the
/// reply 0.5 s to go out and reset the chip.  Failed: return, ready for the next header (no
/// reset: after an erase the NOR holds no bootable image, and USB is the way to write one).
pub fn write_staged(usb: &mut crate::usb::Usb, len: usize, crc: u32) {
    reply(b"FLASHING");
    post(ipc::ev::FLASHING, len as u32);
    // the FLASHING reply out first (one poll sends it)
    let t = crate::now_us();
    while crate::now_us().wrapping_sub(t) < 20_000 {
        usb.poll();
    }
    let r = apply(len, crc);
    match &r {
        Ok(c) => {
            post(ipc::ev::FLASH_OK, *c);
            reply_hex(b"FLASH OK", *c);
        }
        Err(Failed(step, status)) => {
            post(ipc::ev::FLASH_ERR, (step << 16) | (*status as u32 & 0xFFFF));
            let mut t = *b"FLASH ERR s ";
            t[10] = b'0' + (*step as u8 % 10);
            reply_hex(&t[..11], *status as u32);
        }
    }
    let t = crate::now_us();
    while crate::now_us().wrapping_sub(t) < 500_000 {
        usb.poll();
    }
    if r.is_ok() {
        crate::reset()
    }
    *state() = State::Header { buf: [0; 16], n: 0 };
    // SAFETY: this core's single thread
    unsafe { LAST_RX_US = crate::now_us() };
}
