// SPDX-License-Identifier: AGPL-3.0-or-later
//! The i.MX RT1176's Cortex-M4 image (DUAL_CORE_PLAN DC1, DC8 step 1): the control side.
//!
//! Started by the M7 image, which embeds this image, copies it to the M4's code TCM and releases
//! the M4 (`profiles/rt1176_audio_app/src/m4.rs`).  It runs from its own TCMs only, with no
//! interrupts and its LMEM caches off (so the shared OCRAM block needs no cache upkeep here),
//! and never touches clocks, PLLs or power (DC6: the M7's boot code owns them).
//!
//! What it does, in its main loop:
//!
//! 1. Reports through the shared block (`osrf-rt1176-ipc`): the layout tag it was built with, a
//!    beat count, its clock (DWT cycles against GPT1, which the M7 runs), its VTOR, the boot
//!    ROM API's version as this core reads it.
//! 2. Once the M7 sets `cmd::USB`: USB1 as the CDC port the M7 had (`usb.rs`), sending the M7's
//!    defmt bytes from the shared ring and taking firmware updates (`update.rs`: staged in
//!    OCRAM2, checked, written with the boot ROM's FlexSPI NOR API from this core while the M7
//!    keeps the audio running, DC3), then resetting the chip (on a failed write it stays up
//!    and takes the update again).
//! 3. With `cmd::FLASH_TEST`: erases and programs scratch sectors of the NOR in a loop
//!    (`flash_test.rs`), the M7's determinism test.
//!
//! It does not log with defmt (its frames would need this ELF to decode, and the host reads one
//! stream): the M7 logs what the M4 reports.  A panic or HardFault records its message in the
//! shared block, which the M7 logs.
#![no_std]
#![no_main]

mod flash_test;
#[path = "../../../../boards/rt1176/src/romapi.rs"]
#[allow(dead_code)]
mod romapi;
#[path = "../../../../boards/rt1176/src/image.rs"]
#[allow(dead_code)]
mod image;
mod update;
mod usb;

use core::sync::atomic::Ordering::*;

use osrf_rt1176_ipc as ipc;

/// GPT1's counter: 1 MHz, run by the M7 (`time.rs` there); this core only reads it.
const GPT1_CNT: *const u32 = 0x400E_C024 as *const u32;

pub fn now_us() -> u32 {
    // SAFETY: a read of GPT1's free-running counter
    unsafe { core::ptr::read_volatile(GPT1_CNT) }
}

fn cycles() -> u32 {
    cortex_m::peripheral::DWT::cycle_count()
}

/// This core's clock: DWT cycles over `us` microseconds of GPT1.
fn core_hz(us: u32) -> u32 {
    let t0 = now_us();
    while now_us() == t0 {}
    let t1 = t0.wrapping_add(1);
    let c1 = cycles();
    while now_us().wrapping_sub(t1) < us {}
    let c2 = cycles();
    let t2 = now_us();
    (c2.wrapping_sub(c1) as u64 * 1_000_000 / t2.wrapping_sub(t1).max(1) as u64) as u32
}

/// `.ocram` (memory.x) from its load image: before anything uses its statics.
fn init_ocram() {
    extern "C" {
        static mut __socram: u32;
        static mut __eocram: u32;
        static __siocram: u32;
    }
    // SAFETY: the linker's symbols for .ocram's VMA range and LMA; nothing has used it yet
    unsafe {
        let dst = core::ptr::addr_of_mut!(__socram) as *mut u8;
        let end = core::ptr::addr_of_mut!(__eocram) as *mut u8;
        let src = core::ptr::addr_of!(__siocram) as *const u8;
        core::ptr::copy_nonoverlapping(src, dst, end as usize - dst as usize);
    }
}

#[cortex_m_rt::entry]
fn main() -> ! {
    init_ocram();
    let sh = ipc::shared();
    sh.m4_layout.store(ipc::LAYOUT, Release);
    // SAFETY: this core's own system control block, read once
    let vtor = unsafe { (*cortex_m::peripheral::SCB::PTR).vtor.read() };
    sh.m4_vtor.store(vtor, Relaxed);
    // SAFETY: this core's own debug and trace blocks: the cycle counter on
    let mut cp = unsafe { cortex_m::Peripherals::steal() };
    cp.DCB.enable_trace();
    cp.DWT.enable_cycle_counter();
    sh.m4_hz.store(core_hz(100_000), Relaxed);
    sh.m4_rom_version.store(romapi::rom_version(), Release);

    // before anything can write the NOR
    update::capture_boot_header();
    let mut usb: Option<usb::Usb> = None;
    let mut test = flash_test::Test::new();
    loop {
        sh.m4_beat.store(sh.m4_beat.load(Relaxed).wrapping_add(1), Release);
        let cmd = sh.cmd.load(Acquire);
        if usb.is_none() && cmd & ipc::cmd::USB != 0 {
            usb = Some(usb::Usb::start());
        }
        if let Some(u) = usb.as_mut() {
            u.poll();
            update::poll_timeout();
            if let Some((len, crc)) = update::pending() {
                update::write_staged(u, len, crc);
            }
        }
        if cmd & ipc::cmd::FLASH_TEST != 0 && update::idle() {
            test.step();
        }
    }
}

/// Reset the chip from this core: SRC SRMR's M4 request reset mode set to "reset system"
/// (bits 11:10 = 0; imxrt-ral `src::SRMR::M4REQ_RESET_MODE`), then SYSRESETREQ.  If that does
/// not take within 100 ms, ask the M7 (`req::RESET`), whose reset is the one proven on the board.
pub fn reset() -> ! {
    const SRC_SRMR: *mut u32 = 0x40C0_4004 as *mut u32;
    // SAFETY: SRC's reset-mode register; we are about to reset anyway
    unsafe { core::ptr::write_volatile(SRC_SRMR, core::ptr::read_volatile(SRC_SRMR) & !(3 << 10)) };
    cortex_m::asm::dsb();
    // SAFETY: this core's own SCB AIRCR, SYSRESETREQ with the key; the call returns if the reset
    // mode keeps the system running
    unsafe {
        let aircr = 0xE000_ED0C as *mut u32;
        let prigroup = core::ptr::read_volatile(aircr) & 0x700;
        core::ptr::write_volatile(aircr, 0x05FA_0000 | prigroup | (1 << 2));
    }
    cortex_m::asm::dsb();
    let t = now_us();
    while now_us().wrapping_sub(t) < 100_000 {}
    ipc::shared().m4_req.store(ipc::req::RESET, Release);
    loop {
        cortex_m::asm::nop();
    }
}

/// A fixed buffer for the panic message.
struct Buf {
    b: [u8; 128],
    n: usize,
}

impl core::fmt::Write for Buf {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let take = s.len().min(self.b.len() - self.n);
        self.b[self.n..self.n + take].copy_from_slice(&s.as_bytes()[..take]);
        self.n += take;
        Ok(())
    }
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    cortex_m::interrupt::disable();
    let mut b = Buf { b: [0; 128], n: 0 };
    let _ = core::fmt::write(&mut b, format_args!("M4 panic: {}", info));
    ipc::shared().set_panic(&b.b[..b.n]);
    loop {
        cortex_m::asm::nop();
    }
}

#[cortex_m_rt::exception]
unsafe fn HardFault(ef: &cortex_m_rt::ExceptionFrame) -> ! {
    let mut b = Buf { b: [0; 128], n: 0 };
    // SAFETY: this core's CFSR / HFSR / BFAR, read only
    let (cfsr, hfsr, bfar) = unsafe {
        (
            core::ptr::read_volatile(0xE000_ED28 as *const u32),
            core::ptr::read_volatile(0xE000_ED2C as *const u32),
            core::ptr::read_volatile(0xE000_ED38 as *const u32),
        )
    };
    let _ = core::fmt::write(
        &mut b,
        format_args!("M4 HardFault pc {:#010x} lr {:#010x} CFSR {:#010x} HFSR {:#010x} BFAR {:#010x}", ef.pc(), ef.lr(), cfsr, hfsr, bfar),
    );
    ipc::shared().set_panic(&b.b[..b.n]);
    loop {
        cortex_m::asm::nop();
    }
}
