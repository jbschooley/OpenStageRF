// SPDX-License-Identifier: AGPL-3.0-or-later
//! FlexSPI configuration blocks (the boot ROM reads one at offset 0x400 of the boot NOR,
//! 0x3000_0400 on the 1170; imxrt-rt places the `.fcb` section there).
//!
//! [`VISIONSOM_QSPI`]: the SoMLabs VisionSOM-RT1176's QSPI NOR, a Winbond W25Q128FW, 16 MiB, on
//! FlexSPI1 port A.  Transcribed from SoMLabs' own boot header for that module
//! (`evkmimxrt1170_flexspi_nor_config.c`, `SL_QSPI_FLASH` branch, in `Xip_dcd_rt1172.zip` linked
//! from wiki.somlabs.com "How to flash VisionSOM-RT1176 QSPI memory", fetched 2026-10-13): read
//! sample clock looped back internally, CS hold/setup 3, 100 MHz, quad pads, 16 MiB on A1, and
//! the device-mode sequence the ROM runs before reading -- two LUT sequences from index 3, a
//! volatile status-register write enable (0x50) then "write status register 2" (0x31) with
//! 0x02 (QE), so quad reads work whatever the part's non-volatile QE bit is; reads are 0x6B
//! (fast read quad output) with 8 dummy cycles.  That puts 0x50, not 0x06, at the standard
//! write-enable index 3, which only matters to a flash driver that programs through this block
//! (the ROM's own flash API); SoMLabs ship it that way and it is kept.
//!
//! Differences from SoMLabs' block, because imxrt-boot-gen 0.4 has no setter for them: their
//! `dataValidTime = {16, 16}` and `busyOffset = 1` are left at 0 here (the first applies to the
//! DQS sampling modes, not internal loopback; the second is the write-in-progress bit the ROM
//! polls while programming, which is bit 0 of the W25Q status register 1).  Their `sectorSize`
//! 64 KiB / `blockSize` 4 KiB look swapped next to the LUT (0x20 erases 4 KiB, 0xD8 64 KiB);
//! here the sector is 4 KiB and the block 64 KiB.  Untested on hardware.

use imxrt_boot_gen::flexspi::{self, opcodes::sdr::*, *};
use imxrt_boot_gen::serial_flash::nor;

const CHIP: imxrt_boot_gen::Imxrt = imxrt_boot_gen::Imxrt::Imxrt1170;

const FAST_READ_QUAD_OUTPUT: u8 = 0x6B;
const READ_STATUS_REGISTER_1: u8 = 0x05;
const VOLATILE_SR_WRITE_ENABLE: u8 = 0x50;
const WRITE_STATUS_REGISTER_2: u8 = 0x31;
const SECTOR_ERASE_4K: u8 = 0x20;
const BLOCK_ERASE_64K: u8 = 0xD8;
const PAGE_PROGRAM: u8 = 0x02;
const CHIP_ERASE: u8 = 0x60;

/// LUT index of the "write status register 2" sequence (the device-mode sequence's second).
const SEQ_QUAD_ENABLE: usize = 4;
/// LUT index of SoMLabs' 64 KiB block erase.
const SEQ_BLOCK_ERASE: usize = 8;

const LUT: LookupTable = LookupTable::new()
    .command(
        Command::Read,
        SequenceBuilder::new()
            .instr(Instr::new(CMD, Pads::One, FAST_READ_QUAD_OUTPUT))
            .instr(Instr::new(RADDR, Pads::One, 24))
            .instr(Instr::new(DUMMY, Pads::Four, 8))
            .instr(Instr::new(READ, Pads::Four, 0))
            .build(),
    )
    .command(
        Command::ReadStatus,
        SequenceBuilder::new()
            .instr(Instr::new(CMD, Pads::One, READ_STATUS_REGISTER_1))
            .instr(Instr::new(READ, Pads::One, 4))
            .build(),
    )
    .command(
        Command::WriteEnable,
        SequenceBuilder::new()
            .instr(Instr::new(CMD, Pads::One, VOLATILE_SR_WRITE_ENABLE))
            .build(),
    )
    .custom_command(
        SEQ_QUAD_ENABLE,
        SequenceBuilder::new()
            .instr(Instr::new(CMD, Pads::One, WRITE_STATUS_REGISTER_2))
            .instr(Instr::new(WRITE, Pads::One, 1))
            .build(),
    )
    .command(
        Command::EraseSector,
        SequenceBuilder::new()
            .instr(Instr::new(CMD, Pads::One, SECTOR_ERASE_4K))
            .instr(Instr::new(RADDR, Pads::One, 24))
            .build(),
    )
    .custom_command(
        SEQ_BLOCK_ERASE,
        SequenceBuilder::new()
            .instr(Instr::new(CMD, Pads::One, BLOCK_ERASE_64K))
            .instr(Instr::new(RADDR, Pads::One, 24))
            .build(),
    )
    .command(
        Command::PageProgram,
        SequenceBuilder::new()
            .instr(Instr::new(CMD, Pads::One, PAGE_PROGRAM))
            .instr(Instr::new(RADDR, Pads::One, 24))
            .instr(Instr::new(WRITE, Pads::One, 4))
            .build(),
    )
    .command(
        Command::ChipErase,
        SequenceBuilder::new()
            .instr(Instr::new(CMD, Pads::One, CHIP_ERASE))
            .build(),
    );

const FLEXSPI: flexspi::ConfigurationBlock = flexspi::ConfigurationBlock::new(LUT)
    .read_sample_clk_src(ReadSampleClockSource::InternalLoopback)
    .cs_hold_time(3)
    .cs_setup_time(3)
    .column_address_width(ColumnAddressWidth::OtherDevices)
    .device_mode_configuration(DeviceModeConfiguration::Enabled {
        // QE is status register 2 bit 1
        device_mode_arg: 0x02,
        device_mode_seq: DeviceModeSequence::new(2, Command::WriteEnable as u8),
    })
    // 10 x 100 us
    .wait_time_cfg_commands(WaitTimeConfigurationCommands::new(1000))
    .flash_size(SerialFlashRegion::A1, 16 * 1024 * 1024)
    .serial_clk_freq(CHIP.serial_clock_frequency(SerialClockOption::MHz100))
    .serial_flash_pad_type(FlashPadType::Quad);

/// The VisionSOM-RT1176's boot block (W25Q128FW, 16 MiB).  An application places it with
/// `#[unsafe(no_mangle)] #[link_section = ".fcb"] static FLEXSPI_CONFIGURATION_BLOCK`.
pub const VISIONSOM_QSPI: nor::ConfigurationBlock = {
    let mut b = nor::ConfigurationBlock::new(CHIP, FLEXSPI)
        .page_size(256)
        .sector_size(4 * 1024);
    if let Some(extras) = b.extras(CHIP) {
        extras.block_size(64 * 1024);
    }
    b
};

/// The NOR size the runtime may use (imxrt-rt's `from_flexspi`).
pub const VISIONSOM_FLASH_BYTES: usize = 16 * 1024 * 1024;
