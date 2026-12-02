// SPDX-License-Identifier: AGPL-3.0-or-later
//! i.MX RT1176 dual core (DUAL_CORE_PLAN DC1-DC4): what the M7 image and the M4 image agree on.
//!
//! * The memory map around the two cores' shared state (all addresses as both cores see them:
//!   OCRAM is at the same system addresses for the M7 and the M4).
//! * [`Shared`], one block of OCRAM at [`SHARED_ADDR`], non-cacheable for the M7 (an MPU region
//!   of its own): the M7's commands to the M4, the M4's status and requests, and the M7's log
//!   byte ring that the M4 drains to USB.
//! * The M4's view of it through a cache ([`invalidate`]): the VisionCB rack M4 (`http-api`)
//!   runs with its LMEM system bus cache on, which caches OCRAM whatever its MPU says
//!   [measured 2026-10-26].  Every M4-side read here of a field the M7 writes is preceded by an
//!   invalidate of exactly the lines it reads; a no-op on the M7 and on an M4 image without the
//!   cache (no hook set).
//!
//! Every field has one writer (the M7 or the M4, as named), so there are no read-modify-writes
//! across the cores: the M7 never waits on the M4 (DC4).  Release / acquire on the indices put
//! a DMB between the data and the index that publishes it.
#![cfg_attr(not(test), no_std)]

pub mod supervise;
pub mod restart;
pub mod control;
pub mod net;
pub mod panel;
pub mod presets;
pub mod confirm;
pub mod package;

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering::*};

/// The M4's cache invalidate ([`set_invalidate`]): 0 = none (the M7, an M4 without a cache).
static INVALIDATE: AtomicUsize = AtomicUsize::new(0);

/// M4, once, as it turns its system bus cache on: `f(addr, len)` drops every cache line holding
/// any byte of `addr..addr + len` (and ends with a DSB), so the next read of them comes from
/// the memory.  The rack M4's LMEM system bus cache holds OCRAM lines even where its MPU says
/// Normal non-cacheable [measured 2026-10-26: ENET receive descriptors at 0x202A_C840 read
/// stale until the cache was invalidated before each read], and so the lines of this block the
/// M7 writes.  With the cache forced write-through (PSCR2) every M4 store reaches the OCRAM at
/// once, so only reads need this; the M7 never sets it (its MPU makes the block uncached for it).
pub fn set_invalidate(f: fn(usize, usize)) {
    INVALIDATE.store(f as usize, Release);
}

/// Drop the cache lines of `addr..addr + len` on a core that set [`set_invalidate`]; nothing
/// otherwise.  Before every read of memory another master writes while this core runs (the
/// rule in `profiles/rt1176_rack_m4/src/main.rs` `cache`): for an index and what it publishes,
/// the index's line first, the index read, and only then the data's lines (a data line may have
/// been cached with older bytes before the index moved).
#[inline(never)]
pub fn invalidate(addr: usize, len: usize) {
    let f = INVALIDATE.load(Acquire);
    if f != 0 {
        // SAFETY: only set_invalidate stores here, a `fn(usize, usize)`
        let f: fn(usize, usize) = unsafe { core::mem::transmute::<usize, fn(usize, usize)>(f) };
        f(addr, len);
    }
}

/// [`invalidate`] over the bytes of `r`.
#[inline(always)]
pub(crate) fn invalidate_of<T>(r: &T) {
    invalidate(r as *const T as usize, core::mem::size_of::<T>());
}

/// The boot ROM's FlexSPI NOR driver works in 0x2024_0000..0x2024_02FF [measured 2026-10-15,
/// `osrf_board_rt1176::romapi`]: with the M4 writing the NOR while the M7 runs, nothing of the
/// M7's may live there.  The M7's linker script starts its OCRAM above this (build.rs).
pub const ROM_SCRATCH_ADDR: usize = 0x2024_0000;
pub const ROM_SCRATCH_BYTES: usize = 0x1000;

/// The M4's slice of OCRAM: what bus masters must reach (its USB controller's buffers and queue
/// heads), since they see the M4's TCMs at other addresses.  The M7's linker script ends its
/// OCRAM below this (build.rs).
pub const M4_OCRAM_ADDR: usize = 0x2029_0000;
pub const M4_OCRAM_BYTES: usize = 128 * 1024;

/// The VisionCB rack's M4 slice with its control API (`http-api`: the network and API code and
/// the rack UI's files run and live in it, the ENET's rings too): [`M4_OCRAM_ADDR`]'s slice
/// grown 76 KiB downwards (`docs/control/VISIONCB_HTTP_API.md` §5), down to the 4 KiB boundary
/// above the rack M7's OCRAM (its `.uninit` ends at 0x2027_C800, 2026-10-24; its build.rs
/// asserts it stays below this).
pub const RACK_M4_OCRAM_ADDR: usize = 0x2027_D000;
pub const RACK_M4_OCRAM_BYTES: usize = 204 * 1024;
const _: () = assert!(RACK_M4_OCRAM_ADDR + RACK_M4_OCRAM_BYTES == M4_OCRAM_ADDR + M4_OCRAM_BYTES);

/// The VisionCB rack M4's read-only data stored in the NOR (the rack UI's gzipped files:
/// `profiles/rt1176_rack_m4/memory.x` `.m4_nor`).  The M7 image carries it at this address, the
/// first 4 KiB boundary of its `.xip` (`profiles/rt1176_rack_app/build.rs` asserts it), and
/// copies it to [`RACK_M4_UI_SDRAM_ADDR`] at boot; the M4 never reads it here.  The rack's
/// image is linked for A/B slot A (`osrf_board_rt1176::slots::LINK_BASE`, 0x3002_0000).
pub const RACK_M4_NOR_ADDR: usize = 0x3002_3000;
pub const RACK_M4_NOR_BYTES: usize = 64 * 1024;
/// Where the rack M4 reads that data: the M7 copies it from [`RACK_M4_NOR_ADDR`] into the
/// SDRAM here and checks its CRC before releasing the M4 (`profiles/rt1176_audio_app/src/m4.rs`),
/// so the M4's file server never reads the NOR.  [`RACK_M4_NOR_BYTES`] long.
pub const RACK_M4_UI_SDRAM_ADDR: usize = 0x8010_0000;

/// The VisionCB rack's firmware update staging in the SDRAM (docs/VISIONCB_FIRMWARE_UPDATER.md
/// §9): the M7 stages a rack image here, once its SDRAM passed its boot test, instead of in
/// OCRAM2 ([`STAGE_ADDR`]), so images over OCRAM2's 512 KiB install over USB.  16 MiB into the
/// chip, clear of the M4's web UI copy ([`RACK_M4_UI_SDRAM_ADDR`], the SDRAM's only other
/// user); written and read by the M7 only, through its uncached SDRAM window (the M4 maps the
/// whole chip read-only and never reads here).  8 MiB (2026-10-27, was 4): a firmware package
/// (`OSRFPKG1`, docs/FIRMWARE_UPDATE_PACKAGES.md §5's 8 MiB of staging) stages here whole; a
/// rack image still takes at most 4 MiB of it (`update::MAX_IMAGE_BYTES`).
pub const RACK_UPDATE_SDRAM_ADDR: usize = 0x8100_0000;
pub const RACK_UPDATE_SDRAM_BYTES: usize = 8 * 1024 * 1024;
const _: () = assert!(
    RACK_UPDATE_SDRAM_ADDR >= RACK_M4_UI_SDRAM_ADDR + RACK_M4_NOR_BYTES
        && RACK_UPDATE_SDRAM_ADDR + RACK_UPDATE_SDRAM_BYTES <= 0x8000_0000 + 64 * 1024 * 1024
);

/// The shared block: the top 64 KiB of OCRAM1 (0x2024_0000..0x202B_FFFF).  The M7's linker
/// script ends its OCRAM below this (build.rs).
pub const SHARED_ADDR: usize = 0x202B_0000;
/// The M7's MPU region over [`SHARED_ADDR`] (a power of two, the block's alignment).
pub const SHARED_BYTES: usize = 64 * 1024;

/// Firmware update staging: OCRAM2, written by whichever core serves USB.  The rack image's
/// updater and the Pico panel updater (`panel`) share it, one at a time (`panel::dispatch`).
pub const STAGE_ADDR: usize = 0x202C_0000;
pub const STAGE_BYTES: usize = 512 * 1024;

/// The M4's code TCM in the system map (the M7 copies the M4 image here, and the M4's boot
/// address is this: NXP SDK MCUX_2.14.0 `evkmimxrt1170/multicore_examples/hello_world/cm7`,
/// `CORE1_BOOT_ADDRESS (void *)0x20200000`) and in the M4's own map (where the M4 image is
/// linked: the same example's `cm4/armgcc/MIMXRT1176xxxxx_cm4_ram.ld`, `m_interrupts` at
/// 0x1FFE_0000).
pub const M4_CODE_TCM_SYS: usize = 0x2020_0000;
pub const M4_CODE_TCM_LOCAL: usize = 0x1FFE_0000;
pub const M4_CODE_TCM_BYTES: usize = 128 * 1024;

/// The last word of the shared block, outside [`Shared`] (not cleared by [`Shared::init`]): the
/// M7 writes [`FALLBACK_MAGIC`] here before it resets because the M4's USB did not come up; OCRAM
/// keeps it through the reset, and the next boot keeps USB on the M7 (and clears it).
pub const FALLBACK_ADDR: usize = SHARED_ADDR + SHARED_BYTES - 4;
pub const FALLBACK_MAGIC: u32 = 0x5553_4237;
/// The word below [`FALLBACK_ADDR`]: the fallback's `supervise::Reason` code, for the next
/// boot's log (written with the note, read and cleared with it).
pub const FALLBACK_REASON_ADDR: usize = FALLBACK_ADDR - 4;

/// [`Shared::layout`]: this layout's tag.  Bump the low half when [`Shared`] changes.
/// 5: [`Shared::panel`] (the Pico panel update mailbox) after `net_stored`.
/// 7: `net_stored` names a name server and networking off; [`Shared::system`] at the end.
/// 8: [`Shared::nor`] at the end.
/// 9: `net::Net::mac_restarts` after `link_ups`.
/// 10: [`Shared::restart`] at the end.
/// 11: `control::Control::adc_reinits` after `command_rejects`.
/// 12: [`Shared::confirm`] (a staged update waiting for its confirmation) at the end.
/// 13: `confirm::Board` carries the update's step and progress (`step`, `done`, `total`,
/// `reason`) for the front panel's Updating screen.
/// 14: [`Shared::package`] and [`Shared::panel_ident`] at the end.
/// 15: `control::Control::adc_gates` and `adc_log` after `adc_reinits`.
pub const LAYOUT: u32 = 0x4F53_000F;

/// The log ring's size (a power of two).
pub const RING_BYTES: usize = 32 * 1024;

/// [`Shared::cmd`] bits (the M7 sets them).
pub mod cmd {
    /// USB1 is the M4's: the M7 has detached and will not touch it again until a reset.
    pub const USB: u32 = 1 << 0;
    /// The M4 runs its NOR erase / program loop on the scratch sectors (the M7's determinism
    /// test, DUAL_CORE_PLAN step 6).
    pub const FLASH_TEST: u32 = 1 << 1;
}

/// [`Shared::m4_req`] values: the M4 asks, the M7 acts (it owns the paths proven on this board).
pub mod req {
    pub const NONE: u32 = 0;
    /// The host opened the port at 134 baud: leave for the boot ROM's serial downloader.
    pub const SERIAL_DOWNLOADER: u32 = 1;
    /// Reset the chip (the M4's own system reset request did not take).
    pub const RESET: u32 = 2;
}

/// [`Shared::m4_update`] event codes (the M4's update path; `m4_update_arg` carries the value).
pub mod ev {
    pub const READY: u32 = 1;
    pub const RECEIVED: u32 = 2;
    pub const CRCFAIL: u32 = 3;
    pub const FLASHING: u32 = 4;
    pub const FLASH_OK: u32 = 5;
    /// arg: step << 16 | (ROM status & 0xFFFF)
    pub const FLASH_ERR: u32 = 6;
    pub const TOOBIG: u32 = 7;
    /// The image (or the boot FCB) failed its checks; nothing written.  arg: step << 16 | reason
    /// (step 2 the image, 9 the boot FCB; `osrf_board_rt1176::image::Reject::code`).
    pub const REFUSED: u32 = 8;
    /// The host stopped sending mid-header or mid-image; dropped.  arg: bytes taken.
    pub const TIMEOUT: u32 = 9;
}

/// The shared block (module comment).  `m7_*`-free names are the M4's to write unless noted.
#[repr(C)]
pub struct Shared {
    /// M7: [`LAYOUT`] once the block is cleared, before the M4 is released.
    pub layout: AtomicU32,
    /// M7: [`cmd`] bits.
    pub cmd: AtomicU32,
    /// M4: [`LAYOUT`] as the M4 image knows it, written first thing (it runs, and agrees).
    pub m4_layout: AtomicU32,
    /// M4: its main loop's count.
    pub m4_beat: AtomicU32,
    /// M4: its core clock, DWT cycles over GPT1 microseconds.
    pub m4_hz: AtomicU32,
    /// M4: the boot ROM API's version word as the M4 reads it (0 if not read).
    pub m4_rom_version: AtomicU32,
    /// M4: its VTOR (where it booted from).
    pub m4_vtor: AtomicU32,
    /// M4: 1 once USB is configured by the host, 0 otherwise.
    pub m4_usb_configured: AtomicU32,
    /// M4: the CDC data rate the host last set.
    pub m4_host_rate: AtomicU32,
    /// M4: a [`req`] value; the M7 acts on anything not `NONE`.
    pub m4_req: AtomicU32,
    /// M4: the latest update event ([`ev`]), its value, and a count of events.
    pub m4_update: AtomicU32,
    pub m4_update_arg: AtomicU32,
    pub m4_update_seq: AtomicU32,
    /// M4: log bytes sent to the host.
    pub m4_tx_bytes: AtomicU32,
    /// M4: the NOR test loop ([`cmd::FLASH_TEST`]): passes (erase + program + verify), errors,
    /// the last ROM status, and the longest pass in microseconds.
    pub m4_flash_passes: AtomicU32,
    pub m4_flash_errors: AtomicU32,
    pub m4_flash_status: AtomicU32,
    pub m4_flash_max_us: AtomicU32,
    /// M4: its panic message's length and bytes (UTF-8, packed into words).
    pub m4_panic_len: AtomicU32,
    pub m4_panic: [AtomicU32; 32],
    /// M7: bytes written to the ring (free-running); M4: bytes taken out.
    pub ring_head: AtomicU32,
    pub ring_tail: AtomicU32,
    ring: UnsafeCell<[u8; RING_BYTES]>,
    /// Versioned rack-control transport; no lock or peripheral access on the audio core.
    pub control: control::Control,
    /// M4: its Ethernet status (the rack's `http-api` feature; all zero without it).
    pub net: net::Net,
    /// M7: the network setting in its settings store (`http-api`; zero without it).
    pub net_stored: net::Stored,
    /// The Pico panel update job (`panel`): the package in OCRAM2 ([`STAGE_ADDR`]), the M4's
    /// progress and outcome.
    pub panel: panel::Mailbox,
    /// M7: the presets in its settings store (`http-api`; empty without it).
    pub presets: presets::Presets,
    /// M7: the system settings record in its settings store (`http-api`; none without it).
    pub system: net::System,
    /// Who may use the NOR now ([`NorGate`]).
    pub nor: NorGate,
    /// The rack M7's restarts of the M4 ([`Restart`], [`restart`]).
    pub restart: Restart,
    /// A staged firmware update waiting for a person's confirmation ([`confirm`]): the M7's
    /// offer, the M4's decision (from the front panel or the control API).
    pub confirm: confirm::Board,
    /// M7: the staged firmware package's summary for the control API ([`package::Summary`]).
    pub package: package::Summary,
    /// M4: the front panel's own firmware identity ([`package::PanelIdent`]).
    pub panel_ident: package::PanelIdent,
}

/// The M4 restarted by the M7 (the VisionCB rack: [`restart`] decides,
/// `profiles/rt1176_rack_app/src/m4_restart.rs` does it).
#[repr(C)]
pub struct Restart {
    /// M7, before it releases the M4: 0 at the boot's first start; on a restart the restart's
    /// number.  Nonzero: the PCM1863s are already set up and running (the M7 captures them), so
    /// the M4 leaves them alone and `control.adc1` / `adc2` stand as the first start left them.
    pub warm: AtomicU32,
    /// M7: restarts this boot (the M4's status for the log; `warm` is the M4's to read).
    pub count: AtomicU32,
    /// M4: 1 once it is in its main loop (the M7 clears it before a restart).
    pub running: AtomicU32,
    /// M7, bench builds only (`m4-fault-test`): [`fault`] asked of the M4.
    pub fault: AtomicU32,
    /// M7: the parking image the M4 is reset into while the M7 replaces its code (the M4's
    /// vector table: initial SP at its top, reset, NMI and HardFault, then a `wfi` loop; the
    /// rest its stack for an exception frame); 128-byte aligned for the M4's VTOR.
    pub park: Park,
}

#[repr(C, align(128))]
pub struct Park(pub [AtomicU32; 32]);

/// [`Restart::fault`] codes (bench).
pub mod fault {
    pub const NONE: u32 = 0;
    /// panic!
    pub const PANIC: u32 = 1;
    /// a loop with no beat
    pub const HANG: u32 = 2;
}

impl Restart {
    /// M4: this start is a restart (leave the ADCs alone).
    pub fn m4_warm(&self) -> bool {
        invalidate_of(&self.warm);
        self.warm.load(Acquire) != 0
    }

    /// M4: the bench's fault request ([`fault`]).
    pub fn m4_fault(&self) -> u32 {
        invalidate_of(&self.fault);
        self.fault.load(Acquire)
    }

    /// M7: the parking image written; its address (the M4's VTOR while parked).
    pub fn park_image(&self) -> u32 {
        let base = self.park.0.as_ptr() as u32;
        let code = base + 16;
        // Thumb at `code`: `wfi` (0xBF30), then `b` back to it (0xE7FD: -6 from the PC + 4)
        let w = [base + 128, code | 1, code | 1, code | 1, 0xE7FD_BF30];
        for (i, d) in self.park.0.iter().enumerate() {
            d.store(w.get(i).copied().unwrap_or(0), Relaxed);
        }
        base
    }
}

/// The NOR between the cores: the M7 erases and programs it (its settings store, an update)
/// while the M4 may be reading the NOR over AHB (no M4 reader uses it since the web UI's files
/// are read from their SDRAM copy, [`RACK_M4_UI_SDRAM_ADDR`]; kept for any).  A read while the chip is
/// busy returns what the bus happens to hold, and an AHB read meeting the M7's FlexSPI software
/// reset may fault, so neither core uses it while the other holds it.  Each side raises its
/// own flag and then looks at the other's (both stores are ordered before the loads, so at
/// least one of two racing sides sees the other): the M4 backs off when it sees the M7's, the
/// M7 waits out the M4's (one bounded copy).
#[repr(C)]
pub struct NorGate {
    /// M7: 1 while it issues FlexSPI commands or the chip may be busy with them.
    pub m7: AtomicU32,
    /// M4: 1 while it reads the NOR.
    pub m4: AtomicU32,
}

impl NorGate {
    /// M4: true = it may read the NOR until [`NorGate::m4_end`]; false = the M7 has it.
    pub fn m4_begin(&self) -> bool {
        self.m4.store(1, SeqCst);
        invalidate_of(&self.m7);
        if self.m7.load(SeqCst) != 0 {
            self.m4.store(0, SeqCst);
            return false;
        }
        true
    }

    /// M4: done reading.
    pub fn m4_end(&self) {
        self.m4.store(0, SeqCst);
    }

    /// M7: no new M4 reads from now on; true once none is in progress (call until it is, or
    /// give up waiting).
    pub fn m7_take(&self) -> bool {
        self.m7.store(1, SeqCst);
        self.m4.load(SeqCst) == 0
    }

    /// M7: the M4 may read again.
    pub fn m7_release(&self) {
        self.m7.store(0, SeqCst);
    }
}

// SAFETY: the ring's bytes are written only by the producer between `ring_tail` and the next
// `ring_head`, read only by the consumer between `ring_tail` and `ring_head` (module comment)
unsafe impl Sync for Shared {}

const _: () = assert!(core::mem::size_of::<Shared>() <= SHARED_BYTES - 8);
const _: () = assert!(RING_BYTES.is_power_of_two());

/// The shared block.
pub fn shared() -> &'static Shared {
    // SAFETY: SHARED_ADDR is OCRAM reserved for this block by both images' memory maps
    unsafe { &*(SHARED_ADDR as *const Shared) }
}

impl Shared {
    /// M7, before the M4 is released: the whole block zeroed, then [`LAYOUT`].
    ///
    /// # Safety
    ///
    /// Nothing else may use the block now (the M4 is held in reset).
    pub unsafe fn init(&self) {
        // SAFETY: the caller's guarantee; the block is SHARED_BYTES of OCRAM
        unsafe { core::ptr::write_bytes(SHARED_ADDR as *mut u8, 0, core::mem::size_of::<Shared>()) };
        self.layout.store(LAYOUT, Release);
    }

    fn ring_ptr(&self) -> *mut u8 {
        self.ring.get().cast()
    }

    /// M7: put as much of `data` in the ring as fits; returns how much did.
    pub fn ring_push(&self, data: &[u8]) -> usize {
        let head = self.ring_head.load(Relaxed);
        let tail = self.ring_tail.load(Acquire);
        let free = RING_BYTES - head.wrapping_sub(tail) as usize;
        let n = data.len().min(free);
        let at = head as usize & (RING_BYTES - 1);
        let first = n.min(RING_BYTES - at);
        // SAFETY: [head, head + n) is free (the consumer is behind `tail`); in bounds by the split
        unsafe {
            core::ptr::copy_nonoverlapping(data.as_ptr(), self.ring_ptr().add(at), first);
            core::ptr::copy_nonoverlapping(data.as_ptr().add(first), self.ring_ptr(), n - first);
        }
        self.ring_head.store(head.wrapping_add(n as u32), Release);
        n
    }

    /// M4: the next run of bytes in the ring (contiguous; empty if none).  Hand back what was
    /// used with [`Self::ring_release`].
    pub fn ring_peek(&self) -> &[u8] {
        let tail = self.ring_tail.load(Relaxed);
        // the M7's index, then (after it) the bytes it published
        invalidate_of(&self.ring_head);
        let head = self.ring_head.load(Acquire);
        let len = head.wrapping_sub(tail) as usize;
        let at = tail as usize & (RING_BYTES - 1);
        let n = len.min(RING_BYTES - at);
        invalidate(self.ring_ptr() as usize + at, n);
        // SAFETY: [tail, tail + n) was published by the producer's release store of `head`
        unsafe { core::slice::from_raw_parts(self.ring_ptr().add(at), n) }
    }

    /// M4: `n` bytes of the last [`Self::ring_peek`] are done with.
    pub fn ring_release(&self, n: usize) {
        let tail = self.ring_tail.load(Relaxed);
        self.ring_tail.store(tail.wrapping_add(n as u32), Release);
    }

    /// M4: record a panic message (truncated to 128 bytes).
    pub fn set_panic(&self, text: &[u8]) {
        let n = text.len().min(self.m4_panic.len() * 4);
        for (i, w) in self.m4_panic.iter().enumerate() {
            let mut b = [0u8; 4];
            for (j, x) in b.iter_mut().enumerate() {
                if let Some(&c) = text[..n].get(4 * i + j) {
                    *x = c;
                }
            }
            w.store(u32::from_le_bytes(b), Relaxed);
        }
        self.m4_panic_len.store(n as u32, Release);
    }

    /// M7: the M4's panic message, if it recorded one.
    pub fn panic_text<'a>(&self, buf: &'a mut [u8; 128]) -> Option<&'a str> {
        let n = self.m4_panic_len.load(Acquire) as usize;
        if n == 0 {
            return None;
        }
        for (i, w) in self.m4_panic.iter().enumerate() {
            buf[4 * i..4 * i + 4].copy_from_slice(&w.load(Relaxed).to_le_bytes());
        }
        Some(core::str::from_utf8(&buf[..n.min(128)]).unwrap_or("(not UTF-8)"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The M4's parking image: its SP at the image's top, every vector the `wfi` loop at word 4
    /// (Thumb bit set), and the loop's two instructions.
    #[test]
    fn the_parking_image() {
        let r = Restart {
            warm: AtomicU32::new(0),
            count: AtomicU32::new(0),
            running: AtomicU32::new(0),
            fault: AtomicU32::new(0),
            park: Park([const { AtomicU32::new(0xFFFF_FFFF) }; 32]),
        };
        let base = r.park_image();
        assert_eq!(base as usize % 128, 0);
        let w: [u32; 32] = core::array::from_fn(|i| r.park.0[i].load(Relaxed));
        assert_eq!(w[0], base.wrapping_add(128));
        for v in &w[1..4] {
            assert_eq!(*v, base.wrapping_add(16) | 1);
        }
        assert_eq!((w[4] & 0xFFFF) as u16, 0xBF30, "wfi");
        // b: imm11 = (target - (pc + 4)) / 2, from the halfword at +2 back to +0
        assert_eq!((w[4] >> 16) as u16, 0xE000 | ((-3i32 as u32) & 0x7FF) as u16);
        assert!(w[5..].iter().all(|v| *v == 0));
    }

    #[test]
    fn the_nor_gate_lets_one_side_in() {
        let g = NorGate { m7: AtomicU32::new(0), m4: AtomicU32::new(0) };
        // the M4 reading: the M7 waits, and the M4 gets no new read once the M7 asked
        assert!(g.m4_begin());
        assert!(!g.m7_take());
        g.m4_end();
        assert!(!g.m4_begin());
        assert_eq!(g.m4.load(SeqCst), 0, "a refused read leaves no flag up");
        assert!(g.m7_take());
        g.m7_release();
        assert!(g.m4_begin());
        g.m4_end();
    }
}
