// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Cortex-M4 (DUAL_CORE_PLAN DC1, DC8 steps 1-2, bring-up step 3): its image embedded in
//! this one, started from here, and watched through the shared block (`osrf-rt1176-ipc`).
//!
//! **Image.** build.rs builds `m4/` (crate `osrf-rt1176-m4`, linked for the M4's code TCM at
//! 0x1FFE_0000) and flattens it; [`M4_IMAGE`] holds it in the `.xip` section, which imxrt-rt
//! leaves in the NOR (VMA = LMA), so it costs no TCM.  It is read once, at [`start`].
//!
//! **Start** ([`start`]), as NXP's SDK does it (MCUX_2.14.0): the image copied to the M4's code
//! TCM in the system map, 0x2020_0000, as `evkmimxrt1170/multicore_examples/hello_world/cm7`'s
//! `memcpy((void *)CORE1_BOOT_ADDRESS, CORE1_IMAGE_START, size)` with `CORE1_BOOT_ADDRESS
//! 0x20200000`; then mcux-sdk-middleware-multicore `mcmgr/src/mcmgr_internal_core_api_imxrt1170.c`
//! `mcmgr_start_core_internal`: `IOMUXC_LPSR_GPR->GPR0 = CM4_INIT_VTOR_LOW(boot >> 3)`,
//! `IOMUXC_LPSR_GPR->GPR1 = CM4_INIT_VTOR_HIGH(boot >> 16)`, `SRC->CTRL_M4CORE = SW_RESET`,
//! `SRC->SCR |= BT_RELEASE_M4`.  The boot address is the system-map one (0x2020_0000); the
//! image's vectors point into 0x1FFE_xxxx, the same TCM in the M4's own map.  This core's data
//! cache covers 0x2020_0000, so the copy is cleaned to memory before the release.
//!
//! **Memory.** The shared block is an MPU region of its own here, normal memory, not cacheable
//! ([`mpu_regions`]); the M4 runs with its caches off.  After USB goes to the M4, a second region
//! forbids the NOR's AHB window to this core ([`forbid_nor`]): DC3 says the M7 never reads the
//! NOR after boot, and with the M4 erasing it a stray read would stall the audio for
//! milliseconds; with the region it faults instead (and the HardFault handler resets).
// the NOR region and the USB hand-over are `usb_core = "m4"`'s
#![cfg_attr(not(osrf_usb_core = "m4"), allow(dead_code))]

use core::sync::atomic::Ordering::*;

use osrf_rt1176_ipc as ipc;

use crate::ral;
use crate::time;

/// The M4 image (build.rs), in the NOR only.
#[link_section = ".xip.osrf_m4_image"]
#[used]
static M4_IMAGE: [u8; include_bytes!(concat!(env!("OUT_DIR"), "/rt1176_m4.bin")).len()] =
    *include_bytes!(concat!(env!("OUT_DIR"), "/rt1176_m4.bin"));

/// The M4 image's part that runs from its OCRAM slice (`ipc::M4_OCRAM_ADDR`): the rack's
/// network code (`profiles/rt1176_rack_m4/memory.x` `.ocram_text`), split out by that build.rs,
/// which sets `osrf_m4_ocram`.  Copied there by [`start`] with the code TCM image.
#[cfg(osrf_m4_ocram)]
#[link_section = ".xip.osrf_m4_ocram_image"]
#[used]
static M4_OCRAM_IMAGE: [u8; include_bytes!(concat!(env!("OUT_DIR"), "/rt1176_m4_ocram.bin")).len()] =
    *include_bytes!(concat!(env!("OUT_DIR"), "/rt1176_m4_ocram.bin"));

/// The M4 image's data stored in the NOR (the rack UI's files, `profiles/rt1176_rack_m4/
/// memory.x` `.m4_nor`), which that build.rs splits out and sets `osrf_m4_nor` and
/// `OSRF_M4_UI_CRC` for: placed by this image's linker script at `ipc::RACK_M4_NOR_ADDR`.
/// [`start`] copies it to `ipc::RACK_M4_UI_SDRAM_ADDR` (the M4 is linked to read it there;
/// the rack starts the M4 only once its SDRAM passed, `profiles/rt1176_rack_app/src/sdram.rs`)
/// through this core's SDRAM window (not cacheable: nothing to clean) and checks the CRC before
/// the release, so the M4's file server never reads the NOR.
#[cfg(osrf_m4_nor)]
#[link_section = ".xip.osrf_m4_nor"]
#[used]
static M4_NOR_DATA: [u8; include_bytes!(concat!(env!("OUT_DIR"), "/rt1176_m4_nor.bin")).len()] =
    *include_bytes!(concat!(env!("OUT_DIR"), "/rt1176_m4_nor.bin"));

#[cfg(osrf_m4_nor)]
const M4_UI_CRC: u32 = parse_dec(env!("OSRF_M4_UI_CRC"));

/// A decimal build-time number.
#[allow(dead_code)]
const fn parse_dec(s: &str) -> u32 {
    let s = s.as_bytes();
    let mut v = 0u32;
    let mut i = 0;
    while i < s.len() {
        v = v * 10 + (s[i] - b'0') as u32;
        i += 1;
    }
    v
}

/// CRC-32 (IEEE, reflected, as zlib's; the rack build.rs's `crc32`) by volatile reads.
#[allow(dead_code)]
fn crc32(p: *const u8, n: usize) -> u32 {
    let mut c = !0u32;
    for i in 0..n {
        // SAFETY: inside the range the caller copied
        c ^= unsafe { core::ptr::read_volatile(p.add(i)) } as u32;
        for _ in 0..8 {
            c = (c >> 1) ^ (0xEDB8_8320 & (c & 1).wrapping_neg());
        }
    }
    !c
}

/// Copy `src` to the SDRAM at `dst` (through this core's uncached window) and check the copy's
/// CRC-32 against `crc`.
#[allow(dead_code)]
fn to_sdram(src: &[u8], dst: usize, crc: u32) -> bool {
    // SAFETY: the SDRAM, open to this core once it passed its test; the caller's range, which
    // nothing else in this image uses; the M4 in reset
    unsafe { core::ptr::copy_nonoverlapping(src.as_ptr(), dst as *mut u8, src.len()) };
    cortex_m::asm::dsb();
    crc32(dst as *const u8, src.len()) == crc
}

/// What [`start`] saw.
#[derive(defmt::Format, Clone, Copy)]
pub struct Started {
    pub image_bytes: u32,
    /// SRC SCR before the release (bit 0 BT_RELEASE_M4: 1 = the M4 was already running).
    pub scr_before: u32,
    /// The copy read back equal to the image.
    pub copy_ok: bool,
    /// Microseconds from the release to the M4's layout tag in the shared block (None: it did
    /// not write it within 100 ms).
    pub alive_after_us: Option<u32>,
    /// The M4's layout tag (`ipc::LAYOUT` if both images agree).
    pub m4_layout: u32,
    /// The web UI's files copied to the SDRAM (0 bytes: none in this image) and the copy with
    /// its CRC check in microseconds.
    pub ui_bytes: u32,
    pub ui_copy_us: u32,
    /// Every SDRAM copy matched its CRC (the M4 is not released otherwise).
    pub sdram_crc_ok: bool,
}

/// MPU region 1 over the shared block: normal, not cacheable (TEX 001, C 0, B 0), shareable,
/// read/write, never executed.  Call with the MPU set up by `audio::mpu_uncached` (region 0)
/// and before the data cache is turned on.
pub fn mpu_regions(mpu: &mut cortex_m::peripheral::MPU) {
    region(mpu, SHARED_REGION, ipc::SHARED_ADDR as u32, ipc::SHARED_BYTES, AP_RW | TEX1 | S);
}

/// MPU region numbers.  A higher-numbered region wins where two overlap, so the rack's strict
/// map ([`strict_map`]: 0 no-access background, 1-6 the memories) sits below the uncached
/// regions (8-12).  The bring-up app keeps the default map behind its regions (its audio DMA
/// region is 0) and uses [`guard_unpopulated`] (5, 6) instead of the strict map.
pub mod mpu_region {
    /// The rack's SDRAM window once its SEMC is set up (`profiles/rt1176_rack_app/src/sdram.rs`);
    /// below the strict map's background otherwise.
    pub const SDRAM: u32 = 7;
    pub const I2S_RING: u32 = 8;
    pub const TX_RING: u32 = 9;
    pub const RESET_NOTE: u32 = 10;
    pub const SHARED: u32 = 11;
    pub const NOR_FORBID: u32 = 12;
    /// The rack: the M4's memory not cacheable for this core ([`super::rack_m4_uncached`]).
    pub const M4_TCM: u32 = 13;
    pub const M4_SLICE: u32 = 14;
    pub const M4_SLICE_LOW: u32 = 15;
}

/// The rack: the M4's memory not cacheable for this core (MPU regions 13-15: the M4's code TCM
/// in the system map, 0x2020_0000 128 KiB; its OCRAM slice `ipc::RACK_M4_OCRAM_ADDR`, as
/// 0x2028_0000 256 KiB, which takes in the shared block with the same attributes as its own
/// region, and 0x2027_C000 16 KiB without its first two 2 KiB subregions, the radio TX
/// buffer's and the gap above it).  Normal, not cacheable, shareable, never executed: the M7
/// only copies and checks them (`start`, the rack's `m4_restart`), and through the data cache
/// that streamed the M4's whole image through it and evicted the audio's lines (the restart's
/// underruns, 2026-10-26).  Before the data cache is turned on.  False (nothing written) if
/// this MPU has fewer than 16 regions.
#[allow(dead_code)]
pub fn rack_m4_uncached(mpu: &mut cortex_m::peripheral::MPU) -> bool {
    let regions = (mpu._type.read() >> 8) & 0xFF;
    if regions < 16 {
        return false;
    }
    const ATTRS: u32 = XN | AP_RW | TEX1 | S;
    const SRD_LOW2: u32 = 0b0000_0011 << 8;
    let layout: [(u32, u32, usize, u32); 3] = [
        (mpu_region::M4_TCM, ipc::M4_CODE_TCM_SYS as u32, ipc::M4_CODE_TCM_BYTES, 0),
        (mpu_region::M4_SLICE, 0x2028_0000, 256 * 1024, 0),
        (mpu_region::M4_SLICE_LOW, 0x2027_C000, 16 * 1024, SRD_LOW2),
    ];
    // SAFETY: the MPU off while the regions are written, then as it was; regions 13-15 are this
    // function's alone
    unsafe {
        let ctrl = mpu.ctrl.read();
        mpu.ctrl.write(0);
        cortex_m::asm::dsb();
        cortex_m::asm::isb();
        for (n, base, bytes, srd) in layout {
            assert!(bytes.is_power_of_two() && base as usize % bytes == 0);
            mpu.rnr.write(n);
            mpu.rbar.write(base & !0x1F);
            mpu.rasr.write(ATTRS | srd | ((bytes.trailing_zeros() - 1) << 1) | 1);
        }
        mpu.ctrl.write(if ctrl & 1 != 0 { ctrl } else { 0b101 });
        cortex_m::asm::dsb();
        cortex_m::asm::isb();
    }
    const _: () = assert!(ipc::RACK_M4_OCRAM_ADDR >= 0x2027_D000 && ipc::RACK_M4_OCRAM_ADDR + ipc::RACK_M4_OCRAM_BYTES <= 0x202C_0000);
    true
}
const SHARED_REGION: u32 = mpu_region::SHARED;

/// The rack's MPU map as NXP's `BOARD_ConfigMPU` (mcux-sdk boards/evkmimxrt1170/board.c) lays it
/// out: region 0 a 4 GiB no-access, never-executed, strongly ordered background (Arm erratum
/// 1013783 / NXP ERR011573 and the speculative-read hang of 312a6de8), then Normal memory only
/// where memory is: ITCM and DTCM 256 KiB each (the fuse-default FlexRAM split), the OCRAM window
/// 0x2020_0000 (2 MiB: the M4's TCM alias, OCRAM1, OCRAM2), the NOR's AHB window (16 MiB,
/// read-only, never executed: nothing runs from the NOR after boot) and the boot ROM (read-only,
/// for the ROM API); the peripheral space 0x4000_0000 (256 MiB) as shareable Device memory,
/// never executed.  The TCMs are Normal (write-back) rather than NXP's strongly ordered: code here
/// makes unaligned accesses, which strongly ordered memory faults.  PRIVDEFENA off (no default
/// map behind) and HFNMIENA on (the map stays in force in the HardFault and NMI handlers, whose
/// recovery paths would otherwise run on the default map again).  A stack overflow below
/// 0x2000_0000 now faults on the background instead of reading on.  Call after the other
/// regions (the uncached ones are 8-12) and before the data cache is turned on.  Measured
/// 2026-10-23 with the debugger: this map (the same regions and attributes) ran 10 s of normal
/// work and 6 level changes with no fault.
pub fn strict_map(mpu: &mut cortex_m::peripheral::MPU) {
    const NORMAL_WB: u32 = TEX1 | C | B;
    const AP_RO: u32 = 0b110 << 24;
    const DEVICE: u32 = B | S;
    const EXEC: u32 = 0;
    let layout: [(u32, u32, usize, u32); 7] = [
        (0, 0x0000_0000, 0, XN | AP_NONE),                       // 4 GiB background
        (1, 0x0000_0000, 256 * 1024, EXEC | AP_RW | NORMAL_WB),  // ITCM
        (2, 0x2000_0000, 256 * 1024, EXEC | AP_RW | NORMAL_WB),  // DTCM
        (3, 0x2020_0000, 2 * 1024 * 1024, EXEC | AP_RW | NORMAL_WB), // M4 TCM alias, OCRAM1/2
        (4, NOR_BASE, NOR_BYTES, XN | AP_RO | NORMAL_WB),        // the NOR's AHB window
        (5, 0x0020_0000, 256 * 1024, EXEC | AP_RO | NORMAL_WB),  // boot ROM (ROM API)
        (6, 0x4000_0000, 256 * 1024 * 1024, XN | AP_RW | DEVICE), // peripherals
    ];
    // SAFETY: the MPU off while the map is written, the caches not on yet (the caller's order),
    // nothing running that could fault meanwhile
    unsafe {
        mpu.ctrl.write(0);
        cortex_m::asm::dsb();
        cortex_m::asm::isb();
        for (n, base, bytes, attrs) in layout {
            // 4 GiB: SIZE 31 (2^(31+1)); otherwise as `region`
            let size = if bytes == 0 { 31 << 1 } else { (bytes.trailing_zeros() - 1) << 1 };
            assert!(bytes == 0 || (bytes.is_power_of_two() && base as usize % bytes == 0));
            mpu.rnr.write(n);
            mpu.rbar.write(base & !0x1F);
            mpu.rasr.write(attrs | size | 1);
        }
        mpu.ctrl.write(0b011); // HFNMIENA | ENABLE, no PRIVDEFENA
        cortex_m::asm::dsb();
        cortex_m::asm::isb();
    }
}

/// The bring-up app's guard (the rack uses [`strict_map`] instead): MPU regions 5 and 6, the
/// external-memory windows nothing is fitted behind on these boards,
/// 0x6000_0000 (FlexSPI2's AHB window and above) and 0x8000_0000 (the SEMC's SDRAM window), each
/// 512 MiB: no access, strongly ordered, never executed.  The default memory map makes both
/// Normal memory, so the M7 may read them speculatively (a load down a path not taken, with a
/// data value as its address); nothing answers there, and the read hangs the core's bus: the
/// core cannot be halted, its interrupts stop, and the watchdog resets the chip.  Measured
/// 2026-10-23 on the VisionCB: a non-unity mix level in the stage C HTTP API build hung the M7
/// every time (12 of 12, with and without a debugger); with one no-access region over the SDRAM
/// window added by the debugger, 4 of 4 level changes applied, and with the whole map strict (no
/// background region) 6 of 6, with no fault raised by normal running.  NXP's SDK
/// guards against the same with a no-access background region.  Call after the other regions.
pub fn guard_unpopulated(mpu: &mut cortex_m::peripheral::MPU) {
    region(mpu, 5, 0x6000_0000, 512 * 1024 * 1024, AP_NONE);
    region(mpu, 6, 0x8000_0000, 512 * 1024 * 1024, AP_NONE);
}

const XN: u32 = 1 << 28;
const AP_RW: u32 = 0b011 << 24;
const AP_NONE: u32 = 0;
const TEX1: u32 = 0b001 << 19;
const S: u32 = 1 << 18;
const C: u32 = 1 << 17;
const B: u32 = 1 << 16;
/// MPU region [`mpu_region::NOR_FORBID`]: the NOR's AHB window (FlexSPI1, 16 MiB of the board's NOR).
const NOR_REGION: u32 = mpu_region::NOR_FORBID;
const NOR_BASE: u32 = 0x3000_0000;
const NOR_BYTES: usize = 16 * 1024 * 1024;

fn region(mpu: &mut cortex_m::peripheral::MPU, n: u32, base: u32, bytes: usize, attrs: u32) {
    assert!(bytes.is_power_of_two() && bytes >= 32 && base as usize % bytes == 0);
    let size = (bytes.trailing_zeros() - 1) << 1;
    // SAFETY: the MPU off while the region is written, then on with the default map behind it
    // (PRIVDEFENA) unless a map is already on; regions 5-6 and 11-12 are this module's (the
    // bring-up app's audio.rs owns 0; the rack's strict map 0-6)
    unsafe {
        let ctrl = mpu.ctrl.read();
        mpu.ctrl.write(0);
        cortex_m::asm::dsb();
        cortex_m::asm::isb();
        mpu.rnr.write(n);
        mpu.rbar.write(base & !0x1F);
        mpu.rasr.write(XN | attrs | size | 1);
        // a map already on is kept as it is (the rack's strict map has no PRIVDEFENA);
        // otherwise on with the default map behind
        mpu.ctrl.write(if ctrl & 1 != 0 { ctrl } else { 0b101 });
        cortex_m::asm::dsb();
        cortex_m::asm::isb();
    }
}

/// ERR050396 (IMXRT1170ACE 2.30, also in the RT1170B errata): sparse USB writes to the M7's TCM
/// can corrupt data unless IOMUXC_GPR28[CACHE_USB] (bit 13) is clear; the boot ROM may leave it
/// set (NXP's SystemInit, system_MIMXRT1176_cm7.c, clears it).  The USB logger's endpoint state
/// and buffers are DTCM statics here.  Before USB starts.  The value at boot, for the log.
pub fn usb_tcm_errata() -> u32 {
    const GPR28: *mut u32 = 0x400E_4070 as *mut u32; // IOMUXC_GPR (0x400E_4000) + 0x70
    // SAFETY: one IOMUXC_GPR register (its clock on: the caller's IOMUXC gate), read-modify-write
    // before anything uses USB
    unsafe {
        let v = GPR28.read_volatile();
        GPR28.write_volatile(v & !(1 << 13));
        v
    }
}

/// The silicon revision (ANADIG MISC_DIFPROG: 0x0011_70B0 RT1170A, 0x0011_70C0 RT1170B, NXP
/// AN14716) and the M7's CPUID (0x411F_C272 = r1p2), for the log.
pub fn chip_ids() -> (u32, u32) {
    // SAFETY: two read-only identification registers
    unsafe { ((0x40C8_4800 as *const u32).read_volatile(), (0xE000_ED00 as *const u32).read_volatile()) }
}

/// From here on this core may not touch the NOR's AHB window (module comment).
pub fn forbid_nor() {
    // SAFETY: the core's MPU; regions as in `region`
    let mut cp = unsafe { cortex_m::Peripherals::steal() };
    region(&mut cp.MPU, NOR_REGION, NOR_BASE, NOR_BYTES, AP_NONE);
}

/// Undo [`forbid_nor`] (before handing the chip to the boot ROM).
pub fn allow_nor() {
    // SAFETY: the core's MPU, the NOR region off
    let cp = unsafe { cortex_m::Peripherals::steal() };
    unsafe {
        cp.MPU.rnr.write(NOR_REGION);
        cp.MPU.rasr.write(0);
    }
    cortex_m::asm::dsb();
    cortex_m::asm::isb();
}

/// The shared block cleared and `cmd` set, as [`start`] leaves it before the release, with the
/// M4 left held (after a system reset BT_RELEASE_M4 = 0): the rack whose SDRAM did not pass,
/// whose NOR gate and ADC flags are read with no M4.
#[allow(dead_code)]
pub fn hold(cmd: u32) {
    init_shared(cmd);
}

fn init_shared(cmd: u32) {
    let sh = ipc::shared();
    // SAFETY: after a system reset the M4 is held (BT_RELEASE_M4 = 0) and nothing else uses the
    // block; if a debugger had released it, `start`'s SW_RESET restarts it on the new image
    unsafe { sh.init() };
    sh.cmd.store(cmd, Release);
    sh.control.version.store(ipc::control::VERSION, Release);
}

/// Clear the shared block, copy the M4 image, set its boot address, release it (module
/// comment); `cmd` is in the shared block before the M4 runs.  Waits up to 100 ms for the M4 to
/// write its layout tag.
pub fn start(cmd: u32) -> Started {
    let sh = ipc::shared();
    // SAFETY: SRC and IOMUXC_LPSR_GPR: only this module touches the M4's reset and boot address
    let src = unsafe { ral::src::SRC::instance() };
    let scr_before = ral::read_reg!(ral::src, src, SCR);
    init_shared(cmd);

    let dst = ipc::M4_CODE_TCM_SYS as *mut u8;
    let n = M4_IMAGE.len();
    // SAFETY: the M4's code TCM (128 KiB, the image is at most that: build.rs), the M4 in reset
    unsafe { core::ptr::copy_nonoverlapping(M4_IMAGE.as_ptr(), dst, n) };
    // SAFETY: this core's SCB, for a cache clean of the range just written
    let mut cp = unsafe { cortex_m::Peripherals::steal() };
    cp.SCB.clean_dcache_by_address(dst as usize, n);
    cortex_m::asm::dsb();
    // SAFETY: read back what was copied
    #[allow(unused_mut)]
    let mut copy_ok = (0..n).all(|i| unsafe { core::ptr::read_volatile(dst.add(i)) } == M4_IMAGE[i]);
    #[cfg(osrf_m4_ocram)]
    {
        let o = ipc::RACK_M4_OCRAM_ADDR as *mut u8;
        let m = M4_OCRAM_IMAGE.len();
        assert!(m <= ipc::RACK_M4_OCRAM_BYTES);
        // SAFETY: the M4's OCRAM slice (nothing of this image's is there: build.rs), the M4 in
        // reset
        unsafe { core::ptr::copy_nonoverlapping(M4_OCRAM_IMAGE.as_ptr(), o, m) };
        cp.SCB.clean_dcache_by_address(o as usize, m);
        cortex_m::asm::dsb();
        // SAFETY: read back what was copied
        copy_ok &= (0..m).all(|i| unsafe { core::ptr::read_volatile(o.add(i)) } == M4_OCRAM_IMAGE[i]);
    }
    #[allow(unused_mut)]
    let mut sdram_crc_ok = true;
    #[cfg(not(osrf_m4_nor))]
    let (ui_bytes, ui_copy_us) = (0u32, 0u32);
    #[cfg(osrf_m4_nor)]
    let (ui_bytes, ui_copy_us) = {
        assert!(M4_NOR_DATA.len() <= ipc::RACK_M4_NOR_BYTES);
        let t = time::now_us();
        sdram_crc_ok &= to_sdram(&M4_NOR_DATA, ipc::RACK_M4_UI_SDRAM_ADDR, M4_UI_CRC);
        (M4_NOR_DATA.len() as u32, time::now_us().wrapping_sub(t))
    };
    copy_ok &= sdram_crc_ok;
    if !sdram_crc_ok {
        let s = Started { image_bytes: n as u32, scr_before, copy_ok, alive_after_us: None, m4_layout: 0, ui_bytes, ui_copy_us, sdram_crc_ok };
        // SAFETY: the main context, once
        unsafe { *core::ptr::addr_of_mut!(STARTED) = Some(s) };
        return s;
    }

    release();
    let t = time::now_us();
    let mut alive_after_us = None;
    while time::now_us().wrapping_sub(t) < 100_000 {
        if sh.m4_layout.load(Acquire) != 0 {
            alive_after_us = Some(time::now_us().wrapping_sub(t));
            break;
        }
    }
    let s = Started {
        image_bytes: n as u32,
        scr_before,
        copy_ok,
        alive_after_us,
        m4_layout: sh.m4_layout.load(Acquire),
        ui_bytes,
        ui_copy_us,
        sdram_crc_ok,
    };
    // SAFETY: the main context, once
    unsafe { *core::ptr::addr_of_mut!(STARTED) = Some(s) };
    s
}

/// The M4 from its boot address in its code TCM (module comment): VTOR, its reset slice's
/// software reset, the release.
fn release() {
    boot_from(ipc::M4_CODE_TCM_SYS as u32);
    // SAFETY: SRC: only this module touches the M4's reset
    let src = unsafe { ral::src::SRC::instance() };
    ral::modify_reg!(ral::src, src, SCR, BT_RELEASE_M4: 1);
}

/// The M4's boot address set and its reset slice reset (a running M4 starts again from `boot`
/// at once, a held one when released).
fn boot_from(boot: u32) {
    // SAFETY: SRC and IOMUXC_LPSR_GPR: only this module touches the M4's reset and boot address
    let src = unsafe { ral::src::SRC::instance() };
    let gpr = unsafe { ral::iomuxc_lpsr_gpr::IOMUXC_LPSR_GPR::instance() };
    ral::write_reg!(ral::iomuxc_lpsr_gpr, gpr, GPR0, CM4_INIT_VTOR_LOW: boot >> 3);
    ral::write_reg!(ral::iomuxc_lpsr_gpr, gpr, GPR1, CM4_INIT_VTOR_HIGH: boot >> 16);
    ral::write_reg!(ral::src, src, CTRL_M4CORE, SW_RESET: 1);
}

/// The rack's M4 restart (`profiles/rt1176_rack_app/src/m4_restart.rs`): the pieces of
/// [`start`] it repeats, with the copies left to the caller (in slices, between which the
/// audio runs).
#[allow(dead_code)]
pub mod again {
    use super::*;

    /// Stop the M4 without touching the chip: its reset asserted (SCR BT_RELEASE_M4 = 0) and,
    /// in case clearing that bit does not hold a released core, its reset slice reset into the
    /// shared block's parking image (`ipc::Restart::park`: a `wfi` loop that touches no memory).
    /// Either way it runs none of its own code until [`release`].  Returns at once: poll
    /// [`parked`] for the slice's reset to end (no wait here: the caller shares the audio's
    /// executor).
    pub fn park() {
        let park = ipc::shared().restart.park_image();
        cortex_m::asm::dsb();
        // SAFETY: SRC: only this module touches the M4's reset
        let src = unsafe { ral::src::SRC::instance() };
        ral::modify_reg!(ral::src, src, SCR, BT_RELEASE_M4: 0);
        boot_from(park);
    }

    /// After [`park`]: `Some((SRC SCR, SRC STAT_M4CORE))` once the slice's software reset has
    /// ended (SW_RESET self-cleared, UNDER_RST clear; measured 4-16 us, SCR 0x1, STAT 0x8,
    /// 2026-10-26), None while it is still in progress.
    pub fn parked() -> Option<(u32, u32)> {
        // SAFETY: SRC, read only
        let src = unsafe { ral::src::SRC::instance() };
        let done = ral::read_reg!(ral::src, src, CTRL_M4CORE, SW_RESET) == 0
            && ral::read_reg!(ral::src, src, STAT_M4CORE, UNDER_RST) == 0;
        done.then(|| (ral::read_reg!(ral::src, src, SCR), ral::read_reg!(ral::src, src, STAT_M4CORE)))
    }

    /// Start the M4 again from its code TCM (after the caller's copies).
    pub fn release() {
        super::release();
    }

    /// The M4's code TCM image and where it goes (system map).
    pub fn code() -> (&'static [u8], usize) {
        (&M4_IMAGE, ipc::M4_CODE_TCM_SYS)
    }

    /// The M4's OCRAM code and where it goes.
    pub fn ocram() -> Option<(&'static [u8], usize)> {
        #[cfg(osrf_m4_ocram)]
        return Some((&M4_OCRAM_IMAGE, ipc::RACK_M4_OCRAM_ADDR));
        #[cfg(not(osrf_m4_ocram))]
        None
    }

    /// The M4's SDRAM data (the web UI's files), where it goes, and its CRC-32.
    pub fn ui() -> Option<(&'static [u8], usize, u32)> {
        #[cfg(osrf_m4_nor)]
        return Some((&M4_NOR_DATA, ipc::RACK_M4_UI_SDRAM_ADDR, M4_UI_CRC));
        #[cfg(not(osrf_m4_nor))]
        None
    }

    /// CRC-32 (as [`super::crc32`]) carried on over `n` bytes at `p` from `c` (start at
    /// `!0`, finish with `!`); whole words read as words (the SDRAM is slow to byte reads).
    pub fn crc32_more(mut c: u32, p: *const u8, n: usize) -> u32 {
        let mut i = 0;
        while i < n {
            let (v, k) = if (p as usize + i) % 4 == 0 && n - i >= 4 {
                // SAFETY: the caller's range, an aligned word inside it
                (unsafe { core::ptr::read_volatile(p.add(i) as *const u32) }, 4)
            } else {
                // SAFETY: the caller's range
                (unsafe { core::ptr::read_volatile(p.add(i)) } as u32, 1)
            };
            for b in 0..k {
                c ^= (v >> (8 * b)) & 0xFF;
                for _ in 0..8 {
                    c = (c >> 1) ^ (0xEDB8_8320 & (c & 1).wrapping_neg());
                }
            }
            i += k;
        }
        c
    }

    /// A word hash (FNV-1a over words, then the tail bytes) carried on over `n` bytes at `p`
    /// from `h` (start at [`SUM_START`]): what the M4's code regions hold, compared, not
    /// checked against anything outside.
    pub fn sum_more(mut h: u32, p: *const u8, n: usize) -> u32 {
        let mut i = 0;
        while i + 4 <= n {
            // SAFETY: the caller's range (word aligned: the callers' regions are)
            h = (h ^ unsafe { core::ptr::read_volatile(p.add(i) as *const u32) }).wrapping_mul(0x0100_0193);
            i += 4;
        }
        while i < n {
            // SAFETY: the caller's range
            h = (h ^ unsafe { core::ptr::read_volatile(p.add(i)) } as u32).wrapping_mul(0x0100_0193);
            i += 1;
        }
        h
    }
    pub const SUM_START: u32 = 0x811C_9DC5;
}

/// [`start`]'s findings, for repeating in the log (the boot lines are often gone before a host
/// opens the port).
static mut STARTED: Option<Started> = None;

/// Log [`start`]'s findings again.
pub fn log_started() {
    // SAFETY: written once by `start`, in the main context, as this read
    if let Some(s) = unsafe { *core::ptr::addr_of!(STARTED) } {
        defmt::info!("M4 start (repeated): {}", s);
    }
}

/// The fallback note (`ipc::FALLBACK_ADDR`): `Some(reason code)` if the last boot reset because
/// the M4's USB did not come up (`ipc::supervise::Reason`; 0 from an image that did not record
/// one).  Read and cleared at boot, before [`start`].
pub fn take_fallback() -> Option<u32> {
    let p = ipc::FALLBACK_ADDR as *mut u32;
    let r = ipc::FALLBACK_REASON_ADDR as *mut u32;
    // SAFETY: the shared block's last two words, this core's alone before the M4 starts
    unsafe {
        let v = core::ptr::read_volatile(p);
        let why = core::ptr::read_volatile(r);
        core::ptr::write_volatile(p, 0);
        core::ptr::write_volatile(r, 0);
        (v == ipc::FALLBACK_MAGIC).then_some(why)
    }
}

/// A fallback reason code ([`take_fallback`]) as text.
pub fn fallback_text(code: u32) -> &'static str {
    match ipc::supervise::Reason::from_u32(code) {
        Some(r) => r.text(),
        None => "no reason recorded",
    }
}

/// After the hand-over: `ipc::supervise::Supervisor` (its rules and why they changed are in its
/// module comment) fed from the shared block.  A fallback notes the reason in the fallback word
/// and resets: the next boot keeps USB on the M7, so a broken M4 path can't leave the board
/// without one (DUAL_CORE_PLAN, bring-up safety).
pub struct Supervisor(ipc::supervise::Supervisor);

fn snapshot() -> ipc::supervise::Snapshot {
    let sh = ipc::shared();
    ipc::supervise::Snapshot {
        usb_configured: sh.m4_usb_configured.load(Relaxed) != 0,
        panicked: sh.m4_panic_len.load(Acquire) != 0,
        beat: sh.m4_beat.load(Acquire),
        update_seq: sh.m4_update_seq.load(Acquire),
        update: sh.m4_update.load(Relaxed),
    }
}

impl Supervisor {
    pub fn new(now: u32) -> Supervisor {
        Supervisor(ipc::supervise::Supervisor::new(now, &snapshot()))
    }

    pub fn check(&mut self, now: u32) -> ipc::supervise::Verdict {
        self.0.check(now, &snapshot())
    }
}

/// Write the fallback note with its reason (the next boot keeps USB on the M7).
pub fn set_fallback(why: ipc::supervise::Reason) {
    // SAFETY: the shared block's last two words, written only by this core
    unsafe {
        core::ptr::write_volatile(ipc::FALLBACK_REASON_ADDR as *mut u32, why as u32);
        core::ptr::write_volatile(ipc::FALLBACK_ADDR as *mut u32, ipc::FALLBACK_MAGIC);
    }
    cortex_m::asm::dsb();
}

/// The M4's status for the once-a-second log line, and what changed since the last call.
pub struct Watch {
    beat: u32,
    seq: u32,
    panic_logged: bool,
}

impl Watch {
    pub const fn new() -> Watch {
        Watch { beat: 0, seq: 0, panic_logged: false }
    }

    /// Log anything new from the M4 at once (update events, a panic); cheap enough to call
    /// every loop.
    pub fn events(&mut self) {
        let sh = ipc::shared();
        let seq = sh.m4_update_seq.load(Acquire);
        if seq != self.seq {
            self.seq = seq;
            let (code, arg) = (sh.m4_update.load(Relaxed), sh.m4_update_arg.load(Relaxed));
            let what = match code {
                ipc::ev::READY => "READY (header taken; length)",
                ipc::ev::RECEIVED => "RECEIVED (image staged, CRC good)",
                ipc::ev::CRCFAIL => "CRCFAIL (staged image's CRC)",
                ipc::ev::FLASHING => "FLASHING (writing the NOR from the M4; length)",
                ipc::ev::FLASH_OK => "FLASH OK (NOR CRC; the M4 resets the chip next)",
                ipc::ev::FLASH_ERR => "FLASH ERR (step << 16 | ROM status; no reset, the M4 takes the update again; steps 5-7 left the NOR unbootable: do not reset or power off)",
                ipc::ev::TOOBIG => "TOOBIG (length)",
                ipc::ev::REFUSED => "REFUSED (step << 16 | reason: 2 the image, 9 the boot FCB; nothing written)",
                ipc::ev::TIMEOUT => "TIMEOUT (the host stopped mid-transfer; bytes taken)",
                _ => "?",
            };
            defmt::warn!("M4 update event {=u32}: {=str} {=u32:#010x}", seq, what, arg);
        }
        if !self.panic_logged {
            let mut buf = [0u8; 128];
            if let Some(t) = sh.panic_text(&mut buf) {
                defmt::error!("M4 stopped: {=str}", t);
                self.panic_logged = true;
            }
        }
    }

    /// The once-a-second report.
    pub fn report(&mut self) {
        let sh = ipc::shared();
        let beat = sh.m4_beat.load(Acquire);
        let flash = sh.cmd.load(Relaxed) & ipc::cmd::FLASH_TEST != 0;
        defmt::info!(
            "M4: {=u32} loops/s, {=u32} Hz, VTOR {=u32:#010x}, ROM API {=u32:#010x}; USB configured {=u32}, host rate {=u32}, log bytes sent {=u32}, ring backlog {=u32}; NOR test {=bool}: {=u32} passes, {=u32} errors, status {=u32:#x}, longest {=u32} us",
            beat.wrapping_sub(self.beat),
            sh.m4_hz.load(Relaxed),
            sh.m4_vtor.load(Relaxed),
            sh.m4_rom_version.load(Relaxed),
            sh.m4_usb_configured.load(Relaxed),
            sh.m4_host_rate.load(Relaxed),
            sh.m4_tx_bytes.load(Relaxed),
            sh.ring_head.load(Relaxed).wrapping_sub(sh.ring_tail.load(Relaxed)),
            flash,
            sh.m4_flash_passes.load(Relaxed),
            sh.m4_flash_errors.load(Relaxed),
            sh.m4_flash_status.load(Relaxed),
            sh.m4_flash_max_us.load(Relaxed)
        );
        self.beat = beat;
    }
}

/// The M4's request, if any (`ipc::req`), taken (cleared) by this call.
pub fn take_request() -> u32 {
    let sh = ipc::shared();
    let r = sh.m4_req.load(Acquire);
    if r != ipc::req::NONE {
        sh.m4_req.store(ipc::req::NONE, Release);
    }
    r
}

/// Set or clear `cmd` bits (this core is the block's only `cmd` writer).
#[cfg_attr(not(feature = "capacity-bench"), allow(dead_code))]
pub fn set_cmd(bits: u32, on: bool) {
    let sh = ipc::shared();
    let c = sh.cmd.load(Relaxed);
    sh.cmd.store(if on { c | bits } else { c & !bits }, Release);
}

/// The logger's queued bytes into the shared ring (after USB went to the M4).  What the ring
/// cannot take stays in the logger's queue; the M7 never waits.
pub fn forward_log(poller: &mut imxrt_log::Poller) {
    let sh = ipc::shared();
    // twice: the logger's queue may wrap
    for _ in 0..2 {
        poller.drain(|b| sh.ring_push(b));
    }
}
