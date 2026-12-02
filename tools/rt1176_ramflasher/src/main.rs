// SPDX-License-Identifier: AGPL-3.0-or-later
//! i.MX RT1176 RAM flasher.  The debugger writes this image to ITCM at 0x0, points the M7's PC at
//! `flasher_entry` and SP at [`STACK_TOP`], and resumes it; the flasher then serves commands from
//! a mailbox in DTCM at [`MAILBOX`]: the host writes the arguments, then `cmd`, and polls until
//! `cmd` reads 0 again, then reads `status` and the results.  The NOR is driven only through the
//! boot ROM's FlexSPI NOR API (`osrf_board_rt1176::romapi`), configured by the 512-byte FCB the
//! host puts in the mailbox (normally the one at offset 0x400 of the image being written).
//!
//! Host side: `tools/flash_rt1176.py`.  Mailbox layout (all little-endian u32):
//!
//! | offset | field | |
//! |---|---|---|
//! | 0x00 | magic | [`MAGIC_READY`] once the flasher runs |
//! | 0x04 | cmd | host writes a command, the flasher writes 0 when it is done |
//! | 0x08 | status | 0 = OK, a ROM status code, or one of the `ERR_` codes below |
//! | 0x0C | arg0 | NOR offset |
//! | 0x10 | arg1 | length in bytes |
//! | 0x14 | arg2 | RAM buffer address |
//! | 0x18 | result0 | |
//! | 0x1C | result1 | |
//! | 0x20 | done | count of commands finished |
//! | 0x40..0x240 | fcb | the configuration block for [`CMD_INIT`] |

#![no_std]
#![no_main]

use core::ptr::{read_volatile, write_volatile};

use osrf_board_rt1176::romapi::{self, Nor, NorConfig};

/// The mailbox, at the start of DTCM.
pub const MAILBOX: u32 = 0x2000_0000;
/// The stack grows down from here (DTCM, below the host's buffer area at 0x2001_0000).
pub const STACK_TOP: u32 = 0x2000_F000;

const MAGIC_READY: u32 = 0x5244_5952; // "RYDR"

/// `Nor::init` + `enable_writes` from the mailbox FCB; result0 = JEDEC ID, result1 = the ROM API
/// version (on failure: the step, 1 init, 2 LUT, 3 READ ID).
const CMD_INIT: u32 = 1;
/// Erase `[arg0, arg0 + arg1)` (whole sectors).
const CMD_ERASE: u32 = 2;
/// Program `arg1` bytes (a multiple of the page size) at `arg0` (page aligned) from `arg2`.
const CMD_PROGRAM: u32 = 3;
/// CRC-32 (zlib) of `arg1` bytes at `arg0`, read through the ROM -> result0.
const CMD_CRC: u32 = 4;
/// Read `arg1` bytes (a multiple of 4) at `arg0` through the ROM into `arg2`.
const CMD_READ: u32 = 5;
/// SYSRESETREQ.
const CMD_RESET: u32 = 6;

const ERR_NOT_INIT: i32 = -1;
const ERR_BAD_ARGS: i32 = -2;
const ERR_BAD_FCB: i32 = -3;
const ERR_UNKNOWN_CMD: i32 = -4;
/// Written to `status` by the fault handler, with the CFSR in result0 and HFSR in result1.
const ERR_FAULT: i32 = -0x0FA0;

const MAGIC: usize = 0x00;
const CMD: usize = 0x04;
const STATUS: usize = 0x08;
const ARG0: usize = 0x0C;
const ARG1: usize = 0x10;
const ARG2: usize = 0x14;
const RESULT0: usize = 0x18;
const RESULT1: usize = 0x1C;
const DONE: usize = 0x20;
const FCB: usize = 0x40;

fn rd(off: usize) -> u32 {
    // SAFETY: the mailbox is ours, in DTCM
    unsafe { read_volatile((MAILBOX as usize + off) as *const u32) }
}
fn wr(off: usize, v: u32) {
    // SAFETY: as in `rd`
    unsafe { write_volatile((MAILBOX as usize + off) as *mut u32, v) }
}

/// The vector table (VTOR is pointed here): every fault reports through the mailbox.
#[link_section = ".vectors"]
#[no_mangle]
#[used]
pub static VECTORS: [unsafe extern "C" fn() -> !; 16] = {
    let mut v: [unsafe extern "C" fn() -> !; 16] = [fault; 16];
    v[1] = flasher_entry;
    v
};

unsafe extern "C" fn fault() -> ! {
    // CFSR and HFSR
    let cfsr = read_volatile(0xE000_ED28 as *const u32);
    let hfsr = read_volatile(0xE000_ED2C as *const u32);
    wr(RESULT0, cfsr);
    wr(RESULT1, hfsr);
    wr(STATUS, ERR_FAULT as u32);
    wr(CMD, 0);
    loop {
        cortex_m::asm::nop();
    }
}

#[link_section = ".entry"]
#[no_mangle]
pub unsafe extern "C" fn flasher_entry() -> ! {
    cortex_m::interrupt::disable();
    // vectors at 0x0 (this image), FPU on (the hard-float target may use its registers)
    write_volatile(0xE000_ED08 as *mut u32, 0);
    let cpacr = 0xE000_ED88 as *mut u32;
    write_volatile(cpacr, read_volatile(cpacr) | (0xF << 20));
    cortex_m::asm::dsb();
    cortex_m::asm::isb();
    // zero .bss
    extern "C" {
        static mut __sbss: u32;
        static mut __ebss: u32;
    }
    let mut p = core::ptr::addr_of_mut!(__sbss);
    while p < core::ptr::addr_of_mut!(__ebss) {
        write_volatile(p, 0);
        p = p.add(1);
    }
    run()
}

fn run() -> ! {
    let mut nor: Option<Nor> = None;
    wr(CMD, 0);
    wr(MAGIC, MAGIC_READY);
    loop {
        let cmd = rd(CMD);
        if cmd == 0 {
            continue;
        }
        let (a0, a1, a2) = (rd(ARG0), rd(ARG1), rd(ARG2));
        let status = match command(&mut nor, cmd, a0, a1, a2) {
            Ok(()) => 0,
            Err(s) => s,
        };
        wr(STATUS, status as u32);
        wr(DONE, rd(DONE).wrapping_add(1));
        cortex_m::asm::dsb();
        wr(CMD, 0);
    }
}

fn command(nor: &mut Option<Nor>, cmd: u32, a0: u32, a1: u32, a2: u32) -> Result<(), i32> {
    match cmd {
        CMD_INIT => {
            let mut fcb = NorConfig([0; 512]);
            for (i, b) in fcb.0.iter_mut().enumerate() {
                // SAFETY: the mailbox's FCB area
                *b = unsafe { read_volatile((MAILBOX as usize + FCB + i) as *const u8) };
            }
            if !fcb.tag_ok() {
                return Err(ERR_BAD_FCB);
            }
            *nor = None;
            // result1 = the step that failed: 1 init, 2 LUT changes, 3 JEDEC ID
            wr(RESULT1, 1);
            let mut n = Nor::init(&fcb)?;
            wr(RESULT1, 2);
            n.enable_writes()?;
            wr(RESULT1, 3);
            wr(RESULT0, n.jedec_id()?);
            wr(RESULT1, romapi::rom_version());
            *nor = Some(n);
            Ok(())
        }
        CMD_ERASE => {
            let n = nor.as_mut().ok_or(ERR_NOT_INIT)?;
            n.erase(a0, a1)?;
            n.clear_cache();
            Ok(())
        }
        CMD_PROGRAM => {
            let n = nor.as_mut().ok_or(ERR_NOT_INIT)?;
            let page = n.config().page_size();
            if page == 0 || page > 1024 || a0 % page != 0 || a1 % page != 0 || a2 % 4 != 0 {
                return Err(ERR_BAD_ARGS);
            }
            let mut off = 0;
            while off < a1 {
                // SAFETY: the host's buffer, `a1` bytes at `a2`
                let src = unsafe {
                    core::slice::from_raw_parts((a2 + off) as *const u32, page as usize / 4)
                };
                n.program_page(a0 + off, src)?;
                off += page;
            }
            n.clear_cache();
            Ok(())
        }
        CMD_CRC => {
            let n = nor.as_mut().ok_or(ERR_NOT_INIT)?;
            let mut buf = [0u32; 256];
            let mut crc = 0u32;
            let mut off = 0;
            while off < a1 {
                let chunk = core::cmp::min(a1 - off, 1024);
                let words = ((chunk + 3) / 4) as usize;
                n.read(a0 + off, &mut buf[..words])?;
                // SAFETY: plain words as bytes
                let bytes = unsafe {
                    core::slice::from_raw_parts(buf.as_ptr() as *const u8, chunk as usize)
                };
                crc = romapi::crc32_update(crc, bytes);
                off += chunk;
            }
            wr(RESULT0, crc);
            Ok(())
        }
        CMD_READ => {
            let n = nor.as_mut().ok_or(ERR_NOT_INIT)?;
            if a1 % 4 != 0 || a2 % 4 != 0 {
                return Err(ERR_BAD_ARGS);
            }
            // SAFETY: the host's buffer, `a1` bytes at `a2`
            let dst = unsafe { core::slice::from_raw_parts_mut(a2 as *mut u32, a1 as usize / 4) };
            n.read(a0, dst)
        }
        CMD_RESET => {
            cortex_m::peripheral::SCB::sys_reset();
        }
        _ => Err(ERR_UNKNOWN_CMD),
    }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    // SAFETY: reports and spins
    unsafe { fault() }
}
