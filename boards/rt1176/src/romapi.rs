// SPDX-License-Identifier: AGPL-3.0-or-later
//! The RT1170 boot ROM's API: its FlexSPI NOR driver (erase, program, read the boot NOR without a
//! flash algorithm of our own) and `runBootloader`.
//!
//! Layouts from NXP's MCUXpresso SDK for the MIMXRT1176 (`devices/MIMXRT1176/drivers/fsl_romapi.h`
//! and `fsl_romapi.c`, NXP.MIMXRT1176_DFP 26.09.00): the API tree's address is the word at
//! 0x0021_001C (0x0020_001C on A0 silicon, `ANADIG_MISC->MISC_DIFPROG == 0x001170A0`); the tree is
//! `{runBootloader, version, copyright, flexSpiNorDriver, ...}`; the NOR driver interface is
//! `{version, init, page_program, erase_all, erase, read, clear_cache, xfer, update_lut,
//! get_config, erase_sector, erase_block, reserved, wait_busy, ...}`.
//!
//! Read off the VisionSOM-RT1176 on 2026-10-15 [measured]: DIFPROG 0x0011_70B0 (B0), the tree at
//! 0x0021_2C1C, version 0x4B03_0001 ("K" 3.0.1), copyright "Copyright 2018 - 2020 NXP.", NOR
//! driver version 0x0001_0700 (the SDK header's 1.7.0), its `clear_cache` slot null (the SDK
//! resets the FlexSPI by hand instead, as [`Nor::clear_cache`] does).
//!
//! Flash addresses passed to the driver (and `xfer`'s base address) are offsets into the NOR
//! (0 = 0x3000_0000), not AHB addresses [measured: a ROM read at offset 0x400 returns the FCB's
//! "FCFB" tag; READ ID through `xfer` with base 0x3000_0000 fails with status 7001
//! (kStatus_ROM_FLEXSPI_InvalidSequence), with base 0 it returns EF 60 18].
//!
//! The driver keeps working data at the start of OCRAM1: a call sequence init / erase / program /
//! read changed 0x2024_0000..0x2024_02FF and nothing in the OCRAM2 or high OCRAM1 windows checked
//! [measured 2026-10-15].  Buffers handed to it, and anything that must survive it, stay out of
//! that range (the audio app's `.uninit` DMA buffers are there: the updater stops the audio).
//!
//! The driver is driven by a FlexSPI NOR configuration block, the same 512-byte layout the boot
//! ROM reads at 0x3000_0400 ([`crate::fcb`]).  [`Nor::init`] takes one; [`Nor::enable_writes`] fixes the one entry
//! SoMLabs' block (and ours, copied from it) gets wrong for programming: LUT sequence 3, which the
//! ROM sends before every erase and page program as WRITE ENABLE, holds 0x50 (Winbond's
//! "write enable for volatile status register", the first half of the device-mode sequence that
//! sets QE).  0x50 does not set WEL, so erases and programs through it would do nothing.  The
//! boot ROM only reads, so the block in flash keeps 0x50; the copy used for writing gets 0x06
//! after `init` has run the device-mode sequence.

use core::ptr;

/// A ROM status code (`status_t`): 0 is success; FlexSPI errors are group 70, NOR driver errors
/// group 201 (`MAKE_STATUS(group, code) = group * 100 + code`).
pub type Status = i32;

/// `kStatus_Success`.
pub const OK: Status = 0;

/// FlexSPI1, the boot NOR's controller (the ROM API's instance numbers start at 1).
pub const FLEXSPI1: u32 = 1;

/// FlexSPI1's AHB window (XIP reads of the NOR).
pub const FLEXSPI1_AMBA_BASE: u32 = 0x3000_0000;

const DIFPROG: *const u32 = 0x40C8_4800 as *const u32;
const DIFPROG_A0: u32 = 0x0011_70A0;

/// `bootloader_api_entry_t` (the fields up to the NOR driver).
#[repr(C)]
struct ApiTree {
    run_bootloader: unsafe extern "C" fn(arg: *mut u32),
    version: u32,
    copyright: *const u8,
    nor: *const NorDriver,
}

/// `flexspi_nor_driver_interface_t`.
#[repr(C)]
struct NorDriver {
    version: u32,
    init: unsafe extern "C" fn(u32, *mut NorConfig) -> Status,
    page_program: unsafe extern "C" fn(u32, *mut NorConfig, u32, *const u32) -> Status,
    erase_all: unsafe extern "C" fn(u32, *mut NorConfig) -> Status,
    erase: unsafe extern "C" fn(u32, *mut NorConfig, u32, u32) -> Status,
    read: unsafe extern "C" fn(u32, *mut NorConfig, *mut u32, u32, u32) -> Status,
    clear_cache: usize,
    xfer: unsafe extern "C" fn(u32, *mut Xfer) -> Status,
    update_lut: unsafe extern "C" fn(u32, u32, *const u32, u32) -> Status,
    get_config: unsafe extern "C" fn(u32, *mut NorConfig, *const u32) -> Status,
    erase_sector: unsafe extern "C" fn(u32, *mut NorConfig, u32) -> Status,
    erase_block: unsafe extern "C" fn(u32, *mut NorConfig, u32) -> Status,
    reserved0: u32,
    wait_busy: unsafe extern "C" fn(u32, *mut NorConfig, bool, u32) -> Status,
}

/// `flexspi_xfer_t`.
#[repr(C)]
struct Xfer {
    operation: u32,
    base_address: u32,
    seq_id: u32,
    seq_num: u32,
    is_parallel_mode_enable: bool,
    tx_buffer: *mut u32,
    tx_size: u32,
    rx_buffer: *mut u32,
    rx_size: u32,
}

/// `kFLEXSPIOperation_Read`.
const XFER_READ: u32 = 3;

fn tree() -> &'static ApiTree {
    // SAFETY: the boot ROM is always mapped; the tree pointer's address is from the SDK
    unsafe {
        let at = if ptr::read_volatile(DIFPROG) == DIFPROG_A0 { 0x0020_001C } else { 0x0021_001C };
        &*(ptr::read_volatile(at as *const u32) as *const ApiTree)
    }
}

fn driver() -> &'static NorDriver {
    // SAFETY: the ROM's driver table, constant
    unsafe { &*tree().nor }
}

/// The ROM API's version word ("K" 3.0.1 = 0x4B03_0001 on the B0 part).
pub fn rom_version() -> u32 {
    tree().version
}

/// The NOR driver's version word.
pub fn nor_driver_version() -> u32 {
    driver().version
}

/// `runBootloader(arg)`: leave the application for the ROM's boot flow with the boot parameter
/// `arg`.  The SDK only points to the reference manual's System Boot chapter for its format
/// (not read here); the layout used, tag 0xEB in bits 31:24 and boot mode 1 = serial
/// downloader in bits 23:20, is recalled from NXP's RT10xx material and not checked against a
/// document [unverified; the value [`BOOTLOADER_SERIAL_DOWNLOADER`] was measured to work].
/// Never returns.
///
/// # Safety
///
/// Leaves the application: everything it set up is abandoned.
pub unsafe fn run_bootloader(arg: u32) -> ! {
    let mut a = arg;
    (tree().run_bootloader)(&mut a);
    loop {
        cortex_m::asm::nop();
    }
}

/// `runBootloader`'s argument for the serial downloader (`0xEB10_0000`: tag 0xEB, boot mode 1,
/// the rest 0).  Measured 2026-10-15 on the VisionSOM: after this call the chip enumerates on USB1
/// as "SE Blank RT Family", VID 0x1FC9 PID 0x013D (NXP SDP).
pub const BOOTLOADER_SERIAL_DOWNLOADER: u32 = 0xEB10_0000;

/// A FlexSPI NOR configuration block (`flexspi_nor_config_t`, 512 bytes).
#[repr(C, align(4))]
#[derive(Clone)]
pub struct NorConfig(pub [u8; 512]);

impl NorConfig {
    fn u32_at(&self, at: usize) -> u32 {
        u32::from_le_bytes([self.0[at], self.0[at + 1], self.0[at + 2], self.0[at + 3]])
    }
    fn set_u32_at(&mut self, at: usize, v: u32) {
        self.0[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }
    /// "FCFB" (0x4246_4346) at offset 0.
    pub fn tag_ok(&self) -> bool {
        self.u32_at(0) == 0x4246_4346
    }
    /// `pageSize` (offset 0x1C0).
    pub fn page_size(&self) -> u32 {
        self.u32_at(0x1C0)
    }
    /// `sectorSize` (offset 0x1C4), the unit `erase` works in.
    pub fn sector_size(&self) -> u32 {
        self.u32_at(0x1C4)
    }
    /// LUT sequence `seq`'s 4 words (`lookupTable` at offset 0x80).
    pub fn lut_seq(&self, seq: usize) -> [u32; 4] {
        let at = 0x80 + seq * 16;
        [self.u32_at(at), self.u32_at(at + 4), self.u32_at(at + 8), self.u32_at(at + 12)]
    }
    fn set_lut_seq(&mut self, seq: usize, words: [u32; 4]) {
        for (i, w) in words.iter().enumerate() {
            self.set_u32_at(0x80 + seq * 16 + 4 * i, *w);
        }
    }
}

/// A FlexSPI LUT instruction pair (`FSL_ROM_FLEXSPI_LUT_SEQ`): opcode in bits 15:10, pads 9:8,
/// operand 7:0, the second instruction in the upper half.
pub const fn lut(op0: u32, pads0: u32, opr0: u32, op1: u32, pads1: u32, opr1: u32) -> u32 {
    (opr0 & 0xFF) | ((pads0 & 3) << 8) | ((op0 & 0x3F) << 10) | ((opr1 & 0xFF) << 16) | ((pads1 & 3) << 24) | ((op1 & 0x3F) << 26)
}
const CMD_SDR: u32 = 0x01;
const READ_SDR: u32 = 0x09;
const STOP: u32 = 0;
const PAD1: u32 = 0;

/// LUT index the ROM uses for WRITE ENABLE (`NOR_CMD_LUT_SEQ_IDX_WRITEENABLE`).
const SEQ_WRITE_ENABLE: usize = 3;
/// LUT index for READ ID (`NOR_CMD_LUT_SEQ_IDX_READID`; unused by our block and SoMLabs').
const SEQ_READ_ID: usize = 7;
const WREN: [u32; 4] = [lut(CMD_SDR, PAD1, 0x06, STOP, PAD1, 0), 0, 0, 0];
const READ_JEDEC_ID: [u32; 4] = [lut(CMD_SDR, PAD1, 0x9F, READ_SDR, PAD1, 0x04), 0, 0, 0];

/// The boot NOR through the ROM driver.
pub struct Nor {
    config: NorConfig,
}

impl Nor {
    /// `init` the ROM driver from `config` (an FCB, e.g. a copy of the one at 0x3000_0400): the
    /// ROM sets up the FlexSPI pads, clock and LUT and runs the block's device-mode sequence (QE
    /// on for the W25Q128FW).  Then [`Nor::enable_writes`] must run before an erase or program.
    ///
    /// Must not run from the NOR (the ROM reprograms the controller under the reader): the
    /// caller's code and the `config` live in RAM.
    pub fn init(config: &NorConfig) -> Result<Self, Status> {
        let mut nor = Nor { config: config.clone() };
        // SAFETY: the ROM's documented entry point, our RAM copy of the block
        status(unsafe { (driver().init)(FLEXSPI1, &mut nor.config) })?;
        Ok(nor)
    }

    /// LUT 3 becomes WRITE ENABLE (0x06) and LUT 7 READ ID (0x9F), in the controller and in the
    /// copy kept here.
    pub fn enable_writes(&mut self) -> Result<(), Status> {
        self.config.set_lut_seq(SEQ_WRITE_ENABLE, WREN);
        self.config.set_lut_seq(SEQ_READ_ID, READ_JEDEC_ID);
        let d = driver();
        // SAFETY: the ROM's documented entry point; the LUT words are in RAM
        unsafe {
            status((d.update_lut)(FLEXSPI1, SEQ_WRITE_ENABLE as u32, WREN.as_ptr(), 1))?;
            status((d.update_lut)(FLEXSPI1, SEQ_READ_ID as u32, READ_JEDEC_ID.as_ptr(), 1))
        }
    }

    /// The configuration in use (after the LUT changes).
    pub fn config(&self) -> &NorConfig {
        &self.config
    }

    /// JEDEC ID (0x9F): manufacturer in bits 7:0, memory type 15:8, capacity 23:16 (W25Q128FW:
    /// 0xEF, 0x60, 0x18).
    pub fn jedec_id(&mut self) -> Result<u32, Status> {
        let mut id = 0u32;
        let mut x = Xfer {
            operation: XFER_READ,
            base_address: 0,
            seq_id: SEQ_READ_ID as u32,
            seq_num: 1,
            is_parallel_mode_enable: false,
            tx_buffer: ptr::null_mut(),
            tx_size: 0,
            rx_buffer: &mut id,
            rx_size: 3,
        };
        // SAFETY: as in `new`
        let s = unsafe { (driver().xfer)(FLEXSPI1, &mut x) };
        if s == OK {
            Ok(id & 0x00FF_FFFF)
        } else {
            Err(s)
        }
    }

    /// Erase `[offset, offset + len)`, rounded out to whole sectors by the ROM.
    pub fn erase(&mut self, offset: u32, len: u32) -> Result<(), Status> {
        // SAFETY: as in `new`
        status(unsafe { (driver().erase)(FLEXSPI1, &mut self.config, offset, len) })
    }

    /// Program one page (`page_size()` bytes, 256 here) at `offset` (page aligned) from `src`.
    pub fn program_page(&mut self, offset: u32, src: &[u32]) -> Result<(), Status> {
        debug_assert!(src.len() * 4 >= self.config.page_size() as usize);
        // SAFETY: as in `new`; `src` holds a whole page
        status(unsafe { (driver().page_program)(FLEXSPI1, &mut self.config, offset, src.as_ptr()) })
    }

    /// Read `dst.len()` words at `offset` through IP commands (not the AHB window, so no stale
    /// prefetch-buffer data after a program).
    pub fn read(&mut self, offset: u32, dst: &mut [u32]) -> Result<(), Status> {
        // SAFETY: as in `new`
        status(unsafe {
            (driver().read)(FLEXSPI1, &mut self.config, dst.as_mut_ptr(), offset, (dst.len() * 4) as u32)
        })
    }

    /// Reset the FlexSPI's logic so AHB (XIP) reads stop returning prefetched data from before an
    /// erase or program (`ROM_FLEXSPI_NorFlash_ClearCache` in the SDK: MCR0 SWRESET).
    pub fn clear_cache(&mut self) {
        const MCR0: *mut u32 = 0x400C_C000 as *mut u32;
        // SAFETY: FlexSPI1's MCR0; the caller does not run from the NOR
        unsafe {
            ptr::write_volatile(MCR0, ptr::read_volatile(MCR0) | 1);
            while ptr::read_volatile(MCR0) & 1 != 0 {}
        }
        cortex_m::asm::isb();
    }
}

fn status(s: Status) -> Result<(), Status> {
    if s == OK {
        Ok(())
    } else {
        Err(s)
    }
}

/// CRC-32 (IEEE 802.3, reflected, init and final XOR 0xFFFF_FFFF: zlib's `crc32`), bitwise.
pub fn crc32_update(mut crc: u32, data: &[u8]) -> u32 {
    crc = !crc;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}
