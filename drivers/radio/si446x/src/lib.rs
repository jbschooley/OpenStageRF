// SPDX-License-Identifier: AGPL-3.0-or-later
#![no_std]
#![allow(async_fn_in_trait)]

//! Si4463 (EZRadioPRO) driver: the command and property API over SPI,
//! per Silicon Labs' Si446x API description (AN625 / the EZRadioPRO
//! REVC2A API documentation), cross-checked against the command ids,
//! property addresses, GPIO functions, state numbers and PLL band table
//! in two public drivers (RadioHead `RH_RF24`, Zak Kemble `Si446x`).
//! **Not yet run on hardware** (2026-09-10); the modules arrive in
//! October.  Everything marked *unverified* below is a reading of the API
//! text that the bench has to confirm.
//!
//! What the driver owns and what a WDS table owns: the receive chain (IF,
//! decimation, bit-clock recovery, AFC, AGC, channel filter) is a few
//! hundred property bytes that only Silicon Labs' WDS computes, so
//! [`Si446x::load_table`] applies a WDS-generated
//! `RADIO_CONFIGURATION_DATA_ARRAY` verbatim (see `tables/README.md`),
//! and the driver then sets what it can derive itself: RF frequency
//! ([`Si446x::set_frequency`]), deviation, TX data rate, PA level, GPIO
//! functions, modulation source (packet handler, direct mode, PN9),
//! interrupts and the packet lengths.
//!
//! Bus protocol (API guide §1): every command is one chip-select pulse
//! carrying the command byte and its arguments; before it the host must
//! see **CTS**, read by sending `READ_CMD_BUFF` (0x44) and reading one
//! byte, 0xFF when the chip is ready.  A command's response follows the
//! CTS byte in that same read.  FIFO and fast-response-register reads
//! need no CTS.  `nIRQ` is active low and stays low until the pending
//! interrupt bits are cleared by `GET_INT_STATUS`.
//!
//! Generic over `embedded_hal_async::spi::SpiDevice` (chip select
//! included), an `OutputPin` for SDN (shutdown, active high), `Wait` for
//! nIRQ and `DelayNs` for the reset timing, so the host tests drive it
//! with mocks and a board hands it embassy types.

use embedded_hal::digital::OutputPin;
use embedded_hal_async::{delay::DelayNs, digital::Wait, spi::Operation, spi::SpiDevice};

pub mod health;
pub mod tables;

/// Command ids (API guide, "Command summary").
pub mod cmd {
    pub const NOP: u8 = 0x00;
    pub const PART_INFO: u8 = 0x01;
    pub const POWER_UP: u8 = 0x02;
    pub const FUNC_INFO: u8 = 0x10;
    pub const SET_PROPERTY: u8 = 0x11;
    pub const GET_PROPERTY: u8 = 0x12;
    pub const GPIO_PIN_CFG: u8 = 0x13;
    pub const GET_ADC_READING: u8 = 0x14;
    pub const FIFO_INFO: u8 = 0x15;
    pub const PACKET_INFO: u8 = 0x16;
    pub const IRCAL: u8 = 0x17;
    pub const PROTOCOL_CFG: u8 = 0x18;
    pub const GET_INT_STATUS: u8 = 0x20;
    pub const GET_PH_STATUS: u8 = 0x21;
    pub const GET_MODEM_STATUS: u8 = 0x22;
    pub const GET_CHIP_STATUS: u8 = 0x23;
    pub const START_TX: u8 = 0x31;
    pub const START_RX: u8 = 0x32;
    pub const REQUEST_DEVICE_STATE: u8 = 0x33;
    pub const CHANGE_STATE: u8 = 0x34;
    pub const RX_HOP: u8 = 0x36;
    pub const TX_HOP: u8 = 0x37;
    pub const READ_CMD_BUFF: u8 = 0x44;
    pub const FRR_A_READ: u8 = 0x50;
    pub const FRR_B_READ: u8 = 0x51;
    pub const FRR_C_READ: u8 = 0x53;
    pub const FRR_D_READ: u8 = 0x57;
    pub const WRITE_TX_FIFO: u8 = 0x66;
    pub const READ_RX_FIFO: u8 = 0x77;
}

/// Property addresses, `group << 8 | index`.
/// Bench: `0x100 | value` writes MODEM_AGC_CONTROL after the table in `Si446x::apply` (the
/// tables' 0xE2 reduces gain in 3 dB steps on a rising signal; the datasheet's warning for an
/// abrupt rise is compression in the RX chain, 2026-10-05).
pub static AGC_CONTROL_OVERRIDE: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

pub mod prop {
    pub const GLOBAL_XO_TUNE: u16 = 0x0000;
    pub const GLOBAL_CLK_CFG: u16 = 0x0001;
    pub const GLOBAL_CONFIG: u16 = 0x0003;
    pub const INT_CTL_ENABLE: u16 = 0x0100;
    pub const INT_CTL_PH_ENABLE: u16 = 0x0101;
    pub const INT_CTL_MODEM_ENABLE: u16 = 0x0102;
    pub const INT_CTL_CHIP_ENABLE: u16 = 0x0103;
    pub const FRR_CTL_A_MODE: u16 = 0x0200;
    pub const PREAMBLE_TX_LENGTH: u16 = 0x1000;
    pub const PREAMBLE_CONFIG: u16 = 0x1004;
    pub const SYNC_CONFIG: u16 = 0x1100;
    pub const SYNC_BITS_31_24: u16 = 0x1101;
    pub const PKT_CRC_CONFIG: u16 = 0x1200;
    pub const PKT_CONFIG1: u16 = 0x1206;
    pub const PKT_LEN: u16 = 0x1208;
    /// MODEM_AFC_GAIN (2 bytes); bit 15 ENFBPLL feeds the AFC back to the synthesizer.
    pub const MODEM_AFC_GAIN: u16 = 0x202E;
    pub const MODEM_AGC_CONTROL: u16 = 0x2035;
    pub const PKT_LEN_FIELD_SOURCE: u16 = 0x1209;
    pub const PKT_TX_THRESHOLD: u16 = 0x120B;
    pub const PKT_RX_THRESHOLD: u16 = 0x120C;
    pub const PKT_FIELD_1_LENGTH: u16 = 0x120D;
    pub const PKT_FIELD_1_CONFIG: u16 = 0x120F;
    pub const PKT_FIELD_1_CRC_CONFIG: u16 = 0x1210;
    pub const PKT_FIELD_2_LENGTH: u16 = 0x1211;
    pub const PKT_RX_FIELD_1_LENGTH: u16 = 0x1221;
    pub const MODEM_MOD_TYPE: u16 = 0x2000;
    pub const MODEM_MAP_CONTROL: u16 = 0x2001;
    pub const MODEM_DATA_RATE: u16 = 0x2003;
    pub const MODEM_TX_NCO_MODE: u16 = 0x2006;
    pub const MODEM_TX_RAMP_DELAY: u16 = 0x2018;
    pub const MODEM_FREQ_DEV: u16 = 0x200A;
    /// TX Gaussian shaping filter, centre tap first (`COEFF_8` … `COEFF_0`).
    pub const MODEM_TX_FILTER_COEFF_8: u16 = 0x200F;
    pub const MODEM_ANT_DIV_MODE: u16 = 0x2048;
    pub const MODEM_ANT_DIV_CONTROL: u16 = 0x2049;
    pub const MODEM_RSSI_THRESH: u16 = 0x204A;
    pub const MODEM_RSSI_CONTROL: u16 = 0x204C;
    pub const MODEM_RSSI_COMP: u16 = 0x204E;
    pub const MODEM_CLKGEN_BAND: u16 = 0x2051;
    pub const PA_MODE: u16 = 0x2200;
    pub const PA_PWR_LVL: u16 = 0x2201;
    pub const PA_BIAS_CLKDUTY: u16 = 0x2202;
    pub const PA_TC: u16 = 0x2203;
    pub const FREQ_CONTROL_INTE: u16 = 0x4000;
    pub const FREQ_CONTROL_FRAC: u16 = 0x4001;
    pub const FREQ_CONTROL_CHANNEL_STEP_SIZE: u16 = 0x4004;
}

/// GPIO pin functions (`GPIO_PIN_CFG` argument, low 6 bits).
pub mod gpio {
    pub const NO_CHANGE: u8 = 0;
    pub const TRISTATE: u8 = 1;
    pub const DRIVE0: u8 = 2;
    pub const DRIVE1: u8 = 3;
    pub const INPUT: u8 = 4;
    pub const DIV_CLK: u8 = 7;
    pub const CTS: u8 = 8;
    pub const INV_CTS: u8 = 9;
    pub const SDO: u8 = 11;
    /// Direct mode: TX bit clock out.
    pub const TX_DATA_CLK: u8 = 16;
    /// Direct mode: recovered RX bit clock out.
    pub const RX_DATA_CLK: u8 = 17;
    /// Direct mode: TX data in.
    pub const TX_DATA: u8 = 19;
    /// Direct mode: RX data out (clocked).
    pub const RX_DATA: u8 = 20;
    /// RX data before clock recovery.
    pub const RX_RAW_DATA: u8 = 21;
    pub const ANTENNA_1_SW: u8 = 22;
    pub const ANTENNA_2_SW: u8 = 23;
    pub const VALID_PREAMBLE: u8 = 24;
    pub const SYNC_WORD_DETECT: u8 = 26;
    pub const RSSI_ABOVE_CAT: u8 = 27;
    /// High while transmitting: drives an RF switch.
    pub const TX_STATE: u8 = 32;
    /// High while receiving.
    pub const RX_STATE: u8 = 33;
    pub const RX_FIFO_FULL: u8 = 34;
    pub const TX_FIFO_EMPTY: u8 = 35;
    /// The nIRQ pin's own function.
    pub const NIRQ: u8 = 39;
    /// OR into a mode to enable the pin's pull-up.
    pub const PULL_UP: u8 = 0x40;
}

/// Packet-handler interrupt bits (`PH_PEND` / `PH_STATUS`).
pub mod ph {
    pub const FILTER_MATCH: u8 = 0x80;
    pub const FILTER_MISS: u8 = 0x40;
    pub const PACKET_SENT: u8 = 0x20;
    pub const PACKET_RX: u8 = 0x10;
    pub const CRC_ERROR: u8 = 0x08;
    pub const TX_FIFO_ALMOST_EMPTY: u8 = 0x02;
    pub const RX_FIFO_ALMOST_FULL: u8 = 0x01;
}

/// Modem interrupt bits.
pub mod modem {
    pub const INVALID_SYNC: u8 = 0x20;
    pub const RSSI_JUMP: u8 = 0x10;
    pub const RSSI: u8 = 0x08;
    pub const INVALID_PREAMBLE: u8 = 0x04;
    pub const PREAMBLE_DETECT: u8 = 0x02;
    pub const SYNC_DETECT: u8 = 0x01;
}

/// Chip interrupt bits.
pub mod chip {
    pub const CAL: u8 = 0x40;
    pub const FIFO_UNDERFLOW_OVERFLOW: u8 = 0x20;
    pub const STATE_CHANGE: u8 = 0x10;
    pub const CMD_ERROR: u8 = 0x08;
    pub const CHIP_READY: u8 = 0x04;
    pub const LOW_BATT: u8 = 0x02;
    pub const WUT: u8 = 0x01;
}

/// Device states (`CHANGE_STATE`, `START_TX` / `START_RX` next states).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
#[repr(u8)]
pub enum State {
    NoChange = 0,
    Sleep = 1,
    SpiActive = 2,
    Ready = 3,
    Ready2 = 4,
    TxTune = 5,
    RxTune = 6,
    Tx = 7,
    Rx = 8,
}

impl State {
    pub fn from_u8(v: u8) -> Option<State> {
        Some(match v & 0x0F {
            0 => State::NoChange,
            1 => State::Sleep,
            2 => State::SpiActive,
            3 => State::Ready,
            4 => State::Ready2,
            5 => State::TxTune,
            6 => State::RxTune,
            7 => State::Tx,
            8 => State::Rx,
            _ => return None,
        })
    }
}

/// Modulation (`MODEM_MOD_TYPE[2:0]`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
#[repr(u8)]
pub enum ModType {
    Cw = 0,
    Ook = 1,
    Fsk2 = 2,
    Gfsk2 = 3,
    Fsk4 = 4,
    Gfsk4 = 5,
}

/// Where the transmitted bits come from (`MODEM_MOD_TYPE[4:3]`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub enum ModSource {
    /// The packet handler and TX FIFO.
    PacketHandler,
    /// Direct mode: bits on a GPIO, clocked by the chip (synchronous) or
    /// sampled as they come (asynchronous; FSK/OOK only).
    Direct { gpio: u8, asynchronous: bool },
    /// The chip's PN9 generator: a test signal.
    Pn9,
}

/// The `MODEM_MOD_TYPE` byte for a modulation and source.
pub const fn mod_type_byte(mod_type: ModType, source: ModSource) -> u8 {
    let (src, gpio, asynch) = match source {
        ModSource::PacketHandler => (0u8, 0u8, false),
        ModSource::Direct { gpio, asynchronous } => (1, gpio & 3, asynchronous),
        ModSource::Pn9 => (2, 0, false),
    };
    ((asynch as u8) << 7) | (gpio << 5) | (src << 3) | (mod_type as u8)
}

/// TX oversampling (`MODEM_TX_NCO_MODE[27:26]`).  The data-rate register
/// is `bit rate × TXOSR`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub enum TxOsr {
    X10,
    X40,
    X20,
}

impl TxOsr {
    const fn code(self) -> u32 {
        match self {
            TxOsr::X10 => 0,
            TxOsr::X40 => 1,
            TxOsr::X20 => 2,
        }
    }
    pub const fn factor(self) -> u32 {
        match self {
            TxOsr::X10 => 10,
            TxOsr::X40 => 40,
            TxOsr::X20 => 20,
        }
    }
}

/// Bandwidth-time product of the TX Gaussian shaping filter.  The chip's
/// filter is a 17-tap symmetric kernel on the 10× oversampled symbol
/// stream; Silicon Labs publishes the nine unique taps per BT (knowledge
/// base, "EZRadioPro Gaussian Tx filter BT factor adjustment"; the BT 0.5
/// row is the power-on default).  Rows from 0.65 up have half the gain,
/// so the deviation register must be doubled with them; the driver does
/// that in [`Si446x::set_deviation`] once a BT is set.  Silicon Labs'
/// advice: never below 0.25 at modulation index ≤ 2, and prefer lowering
/// the modulation index to lowering BT, since both cost sensitivity and
/// frequency-offset tolerance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub enum TxBt {
    Bt025,
    Bt027,
    Bt030,
    Bt035,
    Bt040,
    Bt045,
    Bt050,
    Bt055,
    Bt060,
    Bt065,
    Bt070,
    Bt075,
    Bt080,
    Bt085,
    Bt090,
    Bt095,
    Bt100,
}

impl TxBt {
    /// `MODEM_TX_FILTER_COEFF_8..0` and whether the deviation doubles.
    pub const fn coefficients(self) -> ([u8; 9], bool) {
        match self {
            TxBt::Bt025 => (
                [0x3A, 0x39, 0x36, 0x31, 0x2B, 0x25, 0x1E, 0x18, 0x12],
                false,
            ),
            TxBt::Bt027 => (
                [0x3C, 0x3B, 0x38, 0x32, 0x2B, 0x24, 0x1D, 0x16, 0x10],
                false,
            ),
            TxBt::Bt030 => (
                [0x3F, 0x3D, 0x39, 0x32, 0x2A, 0x21, 0x19, 0x12, 0x0C],
                false,
            ),
            TxBt::Bt035 => (
                [0x48, 0x46, 0x3F, 0x35, 0x29, 0x1E, 0x15, 0x0D, 0x08],
                false,
            ),
            TxBt::Bt040 => (
                [0x52, 0x4F, 0x45, 0x37, 0x28, 0x1A, 0x10, 0x09, 0x04],
                false,
            ),
            TxBt::Bt045 => (
                [0x5D, 0x57, 0x49, 0x37, 0x25, 0x16, 0x0C, 0x05, 0x02],
                false,
            ),
            TxBt::Bt050 => (
                [0x67, 0x60, 0x4D, 0x36, 0x21, 0x11, 0x08, 0x03, 0x01],
                false,
            ),
            TxBt::Bt055 => (
                [0x71, 0x68, 0x50, 0x34, 0x1C, 0x0D, 0x05, 0x02, 0x00],
                false,
            ),
            TxBt::Bt060 => (
                [0x7B, 0x6F, 0x52, 0x31, 0x18, 0x0A, 0x03, 0x01, 0x00],
                false,
            ),
            TxBt::Bt065 => ([0x43, 0x3B, 0x29, 0x17, 0x0A, 0x03, 0x01, 0x00, 0x00], true),
            TxBt::Bt070 => ([0x48, 0x3F, 0x29, 0x14, 0x08, 0x02, 0x00, 0x00, 0x00], true),
            TxBt::Bt075 => ([0x4D, 0x42, 0x29, 0x12, 0x06, 0x01, 0x00, 0x00, 0x00], true),
            TxBt::Bt080 => ([0x52, 0x45, 0x28, 0x10, 0x04, 0x01, 0x00, 0x00, 0x00], true),
            TxBt::Bt085 => ([0x57, 0x47, 0x26, 0x0E, 0x03, 0x01, 0x00, 0x00, 0x00], true),
            TxBt::Bt090 => ([0x5C, 0x49, 0x25, 0x0C, 0x02, 0x00, 0x00, 0x00, 0x00], true),
            TxBt::Bt095 => ([0x62, 0x4C, 0x23, 0x0A, 0x02, 0x00, 0x00, 0x00, 0x00], true),
            TxBt::Bt100 => ([0x67, 0x4D, 0x21, 0x08, 0x01, 0x00, 0x00, 0x00, 0x00], true),
        }
    }
    /// BT × 100.
    pub const fn centi(self) -> u8 {
        match self {
            TxBt::Bt025 => 25,
            TxBt::Bt027 => 27,
            TxBt::Bt030 => 30,
            TxBt::Bt035 => 35,
            TxBt::Bt040 => 40,
            TxBt::Bt045 => 45,
            TxBt::Bt050 => 50,
            TxBt::Bt055 => 55,
            TxBt::Bt060 => 60,
            TxBt::Bt065 => 65,
            TxBt::Bt070 => 70,
            TxBt::Bt075 => 75,
            TxBt::Bt080 => 80,
            TxBt::Bt085 => 85,
            TxBt::Bt090 => 90,
            TxBt::Bt095 => 95,
            TxBt::Bt100 => 100,
        }
    }
}

/// Crystal option for `POWER_UP`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub enum Xtal {
    Crystal,
    Tcxo,
}

/// `GPIO_PIN_CFG` arguments: a [`gpio`] function per pin, optionally
/// `| gpio::PULL_UP`.  `NO_CHANGE` leaves a pin as it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub struct GpioConfig {
    pub gpio: [u8; 4],
    pub nirq: u8,
    pub sdo: u8,
    /// `GEN_CONFIG`: drive strength, 0 = strongest.
    pub drive: u8,
}

impl GpioConfig {
    pub const UNCHANGED: GpioConfig = GpioConfig {
        gpio: [gpio::NO_CHANGE; 4],
        nirq: gpio::NO_CHANGE,
        sdo: gpio::NO_CHANGE,
        drive: 0,
    };
}

/// Direct-mode pin assignment: which of GPIO0–3 carries what.  TX data
/// goes in on `tx_data` clocked by the chip's `tx_clk` output; RX data
/// comes out on `rx_data` with the recovered clock on `rx_clk`.  A pin
/// may serve TX and RX if the host re-configures between them; the bench
/// uses four distinct pins.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub struct DirectMode {
    pub tx_data: u8,
    pub tx_clk: u8,
    pub rx_data: u8,
    pub rx_clk: u8,
    pub mod_type: ModType,
}

/// `PART_INFO` response.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub struct PartInfo {
    pub chip_rev: u8,
    /// BCD, e.g. `0x4463`.
    pub part: u16,
    pub part_build: u8,
    pub id: u16,
    pub customer: u8,
    pub rom_id: u8,
}

/// `GET_INT_STATUS` response.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub struct IntStatus {
    pub int_pend: u8,
    pub int_status: u8,
    pub ph_pend: u8,
    pub ph_status: u8,
    pub modem_pend: u8,
    pub modem_status: u8,
    pub chip_pend: u8,
    pub chip_status: u8,
}

/// A received packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub struct RxPacket {
    pub len: usize,
    /// RSSI latched at sync detect, if the table enabled latching
    /// (`MODEM_RSSI_CONTROL`); otherwise the value at read time.
    pub rssi_dbm: i16,
}

#[derive(Debug, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub enum Error<SdnErr> {
    Spi,
    Sdn(SdnErr),
    /// nIRQ wait failed.
    Irq,
    /// The chip never raised CTS: not powered, SDN high, wrong wiring, or
    /// a command it is still executing.
    CtsTimeout,
    /// Payload longer than the TX FIFO.
    PayloadTooLarge,
    /// The RX FIFO holds more than the caller's buffer.
    BufferTooSmall {
        got: u8,
        max: usize,
    },
    /// `PART_INFO` named a part outside the Si446x family.
    WrongPart {
        part: u16,
    },
    /// The chip's ROM revision is not the one the loaded patch is for.
    PatchRomMismatch {
        chip: u8,
        patch: u8,
    },
    /// A WDS table record runs past the end of the table.
    BadTable {
        offset: usize,
    },
    /// The table's `POWER_UP` names a different crystal than the driver.
    XoMismatch {
        table_hz: u32,
        driver_hz: u32,
    },
    /// Outside the Si4463 PLL bands, or below the synthesiser step.
    InvalidFrequency,
    /// `set_frequency` has not been called (the deviation needs the band).
    NoBand,
    /// Bad argument: property block over 12 bytes, GPIO index over 3, …
    InvalidArgument,
    /// The chip flagged a command error (`CHIP_PEND.CMD_ERROR`).
    CmdError,
    /// The received packet failed the packet handler's CRC.
    CrcError,
    /// nIRQ fired for something other than what we waited for.
    UnexpectedIrq {
        ph: u8,
        modem: u8,
        chip: u8,
    },
}

/// A Silicon Labs ROM patch: eight-byte lines sent before `POWER_UP`,
/// as `len, bytes…` records ending in a zero length, valid for one ROM
/// revision (`PART_INFO.rom_id`).  The committed one is
/// [`tables::patch_c2::PATCH`].
#[derive(Clone, Copy, Debug)]
pub struct Patch {
    pub rom_id: u8,
    pub patch_id: u8,
    pub cmds: &'static [u8],
}

/// A `Wait` for units that leave nIRQ unconnected (direct-mode packs:
/// nothing uses the packet interrupts).  Waiting on it never completes.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoIrq;
impl embedded_hal::digital::ErrorType for NoIrq {
    type Error = core::convert::Infallible;
}
impl Wait for NoIrq {
    async fn wait_for_high(&mut self) -> Result<(), Self::Error> {
        core::future::pending().await
    }
    async fn wait_for_low(&mut self) -> Result<(), Self::Error> {
        core::future::pending().await
    }
    async fn wait_for_rising_edge(&mut self) -> Result<(), Self::Error> {
        core::future::pending().await
    }
    async fn wait_for_falling_edge(&mut self) -> Result<(), Self::Error> {
        core::future::pending().await
    }
    async fn wait_for_any_edge(&mut self) -> Result<(), Self::Error> {
        core::future::pending().await
    }
}

/// An `OutputPin` for a radio whose shutdown line is driven by another
/// (two radios on one SDN reset together).
#[derive(Debug, Default, Clone, Copy)]
pub struct NoPin;
impl embedded_hal::digital::ErrorType for NoPin {
    type Error = core::convert::Infallible;
}
impl OutputPin for NoPin {
    fn set_low(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
    fn set_high(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
}

/// GPIOs that drive an external RF switch, if the module has one: the
/// chip raises `tx` in TX and `rx` in RX (`GPIO_PIN_CFG` functions 32
/// and 33).  The AS10-M4463D-SMA's wiring is unknown until it arrives;
/// the NiceRF RF4463PRO uses GPIO2/GPIO3.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub struct RfSwitch {
    pub tx: u8,
    pub rx: u8,
}

/// A table with no records: [`Si446x::apply`] issues `POWER_UP` itself
/// and leaves the modem at its power-on defaults, enough for a carrier or
/// a transmit-only smoke test, not for receiving.
pub const NO_TABLE: &[u8] = &[0];

/// Everything that brings a chip up for a link, shared by the packet and
/// stream adapters: the WDS table and patch, the carrier, and the
/// transmit-side settings the driver re-writes on top of the table
/// (`mod_type`, `symbol_rate`, `deviation_hz` must be what the table was
/// generated for).
#[derive(Clone, Copy, Debug)]
pub struct Setup {
    /// WDS table (`tables/README.md`), or [`NO_TABLE`].
    pub table: &'static [u8],
    /// ROM patch to boot with, if the table was generated for one.
    pub patch: Option<&'static Patch>,
    pub xtal: Xtal,
    pub frequency_hz: u32,
    pub mod_type: ModType,
    /// Symbols per second: the bit rate for 2-level FSK, half of it for
    /// 4-level (`MODEM_DATA_RATE` holds `symbol_rate × TXOSR`).
    pub symbol_rate: u32,
    pub tx_osr: TxOsr,
    /// Peak deviation as `MODEM_FREQ_DEV` holds it: the deviation for
    /// 2-level FSK, the **outer** deviation (3 × inner) for 4-level.
    pub deviation_hz: u32,
    /// `PA_PWR_LVL`, 0–0x7F.
    pub tx_power_level: u8,
    /// TX Gaussian filter BT; `None` keeps the chip's 0.5.
    pub tx_bt: Option<TxBt>,
    pub rf_switch: Option<RfSwitch>,
}

impl Setup {
    /// First bench setting for the 470 MHz modules: 2-GFSK, 100 kb/s,
    /// 50 kHz deviation, a quarter of the PA range, on the matching WDS
    /// table (generated with TXOSR 20, so the driver's re-write of the
    /// data rate lands on the same bytes).
    pub const BENCH_470: Setup = Setup {
        table: tables::gfsk2_100k_50k_30m::TABLE,
        patch: Some(&tables::patch_c2::PATCH),
        xtal: Xtal::Crystal,
        frequency_hz: 470_000_000,
        mod_type: ModType::Gfsk2,
        symbol_rate: 100_000,
        tx_osr: TxOsr::X20,
        deviation_hz: 50_000,
        tx_power_level: 0x20,
        tx_bt: None,
        rf_switch: None,
    };
    /// A 2-GFSK bench setting at 500 kb/s, 125 kHz deviation; not a
    /// product carrier (it cannot meet the WMAS mask).
    pub const BENCH_470_500K: Setup = Setup {
        table: tables::gfsk2_500k_125k_30m::TABLE,
        mod_type: ModType::Gfsk2,
        symbol_rate: 500_000,
        tx_osr: TxOsr::X10,
        deviation_hz: 125_000,
        ..Self::BENCH_470
    };
    /// The `dual` carrier as first generated: 4-GFSK, 500 ksym/s, inner
    /// deviation 83.3 kHz (outer 249.9 kHz).  The data sheet's
    /// characterised point; 10 dB short of the WMAS mask at 1.2 MHz in
    /// simulation (`docs/regulatory/wmas_mask_check.md`).
    pub const DUAL_470_H33: Setup = Setup {
        table: tables::gfsk4_500k_250k_30m::TABLE,
        mod_type: ModType::Gfsk4,
        symbol_rate: 500_000,
        tx_osr: TxOsr::X10,
        deviation_hz: 249_900,
        ..Self::BENCH_470
    };
    /// The `dual` carrier at the stream framing's 498 ksym/s with inner
    /// deviation 62.5 kHz (outer 187.5 kHz, index 0.25): passes the WMAS
    /// mask at a declared 1.3 MHz in simulation.
    pub const DUAL_470_H25: Setup = Setup {
        table: tables::gfsk4_496k_187k_30m::TABLE,
        mod_type: ModType::Gfsk4,
        // 496.506 ksym/s: the stream's 330-bit blocks at 3009.13 periods/s, so with one
        // settle block before each header (91 no-audio periods in 30 000: 80 header + 11
        // control) its audio periods come 3000 a second: 48 kHz exactly (`osrf_stream::DUAL_994K`).  Each rate needs its
        // own WDS table: the receiver's clock recovery did not follow 0.17 % (75 unlocks a
        // minute at -30 dBm, 2026-09-30); this one is the 496.672 ksym/s table, generated on a
        // miscount of 101, which follows 496.506 (0.033 % off: clean on the bench).  497.171
        // was the rate with two settle blocks.
        symbol_rate: 496_506,
        tx_osr: TxOsr::X10,
        deviation_hz: 187_500,
        ..Self::BENCH_470
    };
    /// As `DUAL_470_H25` with inner deviation 50 kHz (outer 150 kHz, index
    /// 0.20): passes at 1.2 MHz in simulation; receiver cost to be measured.
    pub const DUAL_470_H20: Setup = Setup {
        table: tables::gfsk4_498k_150k_30m::TABLE,
        mod_type: ModType::Gfsk4,
        // its table is 498 ksym/s (the receiver needs the table's rate): 48.08 kHz audio on
        // the 330-bit format until a 497.171 ksym/s table is generated at this deviation
        symbol_rate: 498_000,
        tx_osr: TxOsr::X10,
        deviation_hz: 150_000,
        ..Self::BENCH_470
    };
    /// `DUAL_470_H25` with the TX filter at BT 0.4: passes the mask at a
    /// declared 1.2 MHz in simulation; sensitivity cost to be measured.
    pub const DUAL_470_H25_BT04: Setup = Setup {
        tx_bt: Some(TxBt::Bt040),
        ..Self::DUAL_470_H25
    };
    /// The dual carrier received raw (no packet handler, no headers): 495.182 ksym/s, so with
    /// only the control schedule's 11 audio-less periods in 30 000 the audio periods come
    /// 3000 a second (48 kHz exactly).  Raw 4-GFSK receive needs `MODEM_AFC_GAIN` without
    /// the PLL-feedback bit (`AFC_GAIN_NO_PLL_FEEDBACK`, applied by the stream PHY).
    pub const DUAL_470_RAW: Setup = Setup {
        table: tables::gfsk4_495k_187k_30m::TABLE,
        symbol_rate: 495_182,
        ..Self::DUAL_470_H25
    };
    /// The dual carrier raw at exactly 3000 periods a second (495 ksym/s × 2 bits / 330 bits):
    /// control rides in band, no period carries anything but audio (2026-10-01).
    pub const DUAL_470_GAPLESS: Setup = Setup {
        table: tables::gfsk4_495k0_187k_30m::TABLE,
        symbol_rate: 495_000,
        ..Self::DUAL_470_RAW
    };
    /// The `dual` carrier the plan currently assumes.
    pub const DUAL_470: Setup = Self::DUAL_470_H25;
    /// The `narrow` carrier: 4-GFSK, 330 ksym/s = 660 kb/s, inner
    /// deviation 41.25 kHz so the outer is 123.75 kHz (index 0.25), one
    /// stereo mix at a declared ~0.9 MHz.
    pub const NARROW_470: Setup = Setup {
        table: tables::gfsk4_330k_124k_30m::TABLE,
        mod_type: ModType::Gfsk4,
        symbol_rate: 330_000,
        tx_osr: TxOsr::X10,
        deviation_hz: 123_750,
        ..Self::BENCH_470
    };

    /// A `PA_PWR_LVL` for a target power, assuming the register is
    /// roughly linear in dB from −20 dBm at 1 to +20 dBm at 0x7F.
    /// *Unverified*: RadioHead measured −20 dBm at 1 and +19 dBm at 0x7F
    /// on an RFM26 at 3.3 V, but the curve is not linear.  Measure it.
    pub const fn level_for_dbm(dbm: i8) -> u8 {
        let d = if dbm < -20 {
            -20
        } else if dbm > 20 {
            20
        } else {
            dbm
        };
        (((d as i32 + 20) * 127) / 40) as u8
    }
}

/// Whether a table carries its own `POWER_UP` (WDS tables do, possibly
/// after ROM-patch records that must precede it).
pub fn table_has_power_up(table: &[u8]) -> bool {
    let mut i = 0;
    while i < table.len() {
        let len = table[i] as usize;
        if len == 0 || i + 1 >= table.len() {
            return false;
        }
        if table[i + 1] == cmd::POWER_UP {
            return true;
        }
        i += 1 + len;
    }
    false
}

/// Parts that share the Si446x API and modem: the Si4460–Si4468
/// transceivers, the Si4438 (425–525 MHz variant of the Si4463), the
/// Si4362 receiver and the Si4060 / Si4063 transmitters.  The driver
/// treats them alike; band coverage and PA differ per part.
pub const fn is_si446x_family(part: u16) -> bool {
    matches!(part, 0x4460..=0x4468 | 0x4438 | 0x4362 | 0x4060 | 0x4063)
}

/// TX FIFO size in the default split (64 TX + 64 RX) and with
/// `GLOBAL_CONFIG.FIFO_MODE` merging them for one direction.
pub const FIFO_SPLIT: usize = 64;
pub const FIFO_MERGED: usize = 129;

/// CTS polls before giving up: the longest documented wait is `POWER_UP`
/// (about 15 ms), so 100 ms is generous.
const CTS_POLLS: u32 = 5000;
/// `IRCAL` (image rejection calibration) can take seconds.
const CTS_POLLS_IRCAL: u32 = 250_000;
const CTS_POLL_US: u32 = 20;
/// RSSI byte to dBm with the default `MODEM_RSSI_COMP` (0x40).
pub const fn rssi_dbm(raw: u8) -> i16 {
    (raw as i16) / 2 - 134
}

/// PLL band for the Si4463 / Si4460 / Si4461 (non-continuous bands):
/// (`outdiv`, `MODEM_CLKGEN_BAND.BAND`).
pub const fn band(hz: u32) -> Option<(u8, u8)> {
    match hz {
        850_000_000..=1_050_000_000 => Some((4, 0)),
        420_000_000..=525_000_000 => Some((8, 2)),
        284_000_000..=350_000_000 => Some((12, 3)),
        142_000_000..=175_000_000 => Some((24, 5)),
        _ => None,
    }
}

/// `FREQ_CONTROL_INTE` and `FRAC` for `hz` with a given crystal and
/// `outdiv`: `f = (INTE + FRAC / 2^19) × 2 × f_xo / outdiv`, with FRAC
/// kept in `[2^19, 2^20)` as the API requires.
pub const fn freq_control(hz: u32, xo_hz: u32, outdiv: u8) -> (u8, u32) {
    let f_pfd = 2 * xo_hz as u64 / outdiv as u64;
    let inte = (hz as u64 / f_pfd) - 1;
    let frac = ((hz as u64 - inte * f_pfd) << 19) / f_pfd;
    (inte as u8, frac as u32)
}

/// `MODEM_FREQ_DEV` for a peak deviation: `2^19 × outdiv × dev / (2 × f_xo)`,
/// rounded to nearest as WDS does.  For 4-level FSK the register (and
/// WDS's output) hold the **outer** deviation, three times the inner Δf.
pub const fn freq_dev(dev_hz: u32, xo_hz: u32, outdiv: u8) -> u32 {
    let num = (1u64 << 19) * outdiv as u64 * dev_hz as u64;
    let den = 2 * xo_hz as u64;
    ((num + den / 2) / den) as u32
}

pub struct Si446x<Spi, Sdn, Irq, Delay> {
    spi: Spi,
    sdn: Sdn,
    nirq: Irq,
    delay: Delay,
    xo_hz: u32,
    outdiv: u8,
    part: PartInfo,
    fifo_tx: usize,
    rx_len: u16,
    /// The current TX filter row halves the gain: double the deviation.
    dev_x2: bool,
}

impl<Spi, Sdn, Irq, Delay> Si446x<Spi, Sdn, Irq, Delay>
where
    Spi: SpiDevice,
    Sdn: OutputPin,
    Irq: Wait,
    Delay: DelayNs,
{
    /// `xo_hz` is the module's crystal (30 MHz on the AS10 and E30).
    pub fn new(spi: Spi, sdn: Sdn, nirq: Irq, delay: Delay, xo_hz: u32) -> Self {
        Si446x {
            spi,
            sdn,
            nirq,
            delay,
            xo_hz,
            outdiv: 0,
            part: PartInfo::default(),
            fifo_tx: FIFO_SPLIT,
            rx_len: 0,
            dev_x2: false,
        }
    }

    pub fn release(self) -> (Spi, Sdn, Irq, Delay) {
        (self.spi, self.sdn, self.nirq, self.delay)
    }

    /// What `PART_INFO` reported at [`Self::power_up`].
    /// The module's crystal, as given to [`Self::new`].
    pub fn xo_hz(&self) -> u32 {
        self.xo_hz
    }

    pub fn part(&self) -> &PartInfo {
        &self.part
    }

    // ── bus primitives ──────────────────────────────────────────────────

    /// Poll for CTS; when `resp` is not empty, read the previous command's
    /// response after the CTS byte (same chip-select pulse).
    async fn wait_cts(&mut self, resp: &mut [u8]) -> Result<(), Error<Sdn::Error>> {
        self.wait_cts_polls(resp, CTS_POLLS).await
    }

    async fn wait_cts_polls(
        &mut self,
        resp: &mut [u8],
        polls: u32,
    ) -> Result<(), Error<Sdn::Error>> {
        let mut buf = [0u8; 17];
        if resp.len() + 1 > buf.len() {
            return Err(Error::InvalidArgument);
        }
        let n = 1 + resp.len();
        for _ in 0..polls {
            self.spi
                .transaction(&mut [
                    Operation::Write(&[cmd::READ_CMD_BUFF]),
                    Operation::Read(&mut buf[..n]),
                ])
                .await
                .map_err(|_| Error::Spi)?;
            if buf[0] == 0xFF {
                resp.copy_from_slice(&buf[1..n]);
                return Ok(());
            }
            self.delay.delay_us(CTS_POLL_US).await;
        }
        Err(Error::CtsTimeout)
    }

    /// Send a command (CTS first) without reading a response.  An
    /// `IRCAL` gets the long CTS budget for the command *before* it too,
    /// since the chip is busy calibrating until CTS returns.
    pub async fn command(&mut self, bytes: &[u8]) -> Result<(), Error<Sdn::Error>> {
        self.wait_cts(&mut []).await?;
        self.spi.write(bytes).await.map_err(|_| Error::Spi)?;
        if bytes.first() == Some(&cmd::IRCAL) {
            self.wait_cts_polls(&mut [], CTS_POLLS_IRCAL).await?;
        }
        Ok(())
    }

    /// Send a command and read its response.
    pub async fn command_response(
        &mut self,
        bytes: &[u8],
        resp: &mut [u8],
    ) -> Result<(), Error<Sdn::Error>> {
        self.command(bytes).await?;
        self.wait_cts(resp).await
    }

    /// Write up to 12 consecutive property bytes.
    pub async fn set_property(
        &mut self,
        prop: u16,
        values: &[u8],
    ) -> Result<(), Error<Sdn::Error>> {
        if values.is_empty() || values.len() > 12 {
            return Err(Error::InvalidArgument);
        }
        let mut buf = [0u8; 16];
        buf[0] = cmd::SET_PROPERTY;
        buf[1] = (prop >> 8) as u8;
        buf[2] = values.len() as u8;
        buf[3] = prop as u8;
        buf[4..4 + values.len()].copy_from_slice(values);
        self.command(&buf[..4 + values.len()]).await
    }

    /// Read up to 16 consecutive property bytes.
    pub async fn get_property(
        &mut self,
        prop: u16,
        out: &mut [u8],
    ) -> Result<(), Error<Sdn::Error>> {
        if out.is_empty() || out.len() > 16 {
            return Err(Error::InvalidArgument);
        }
        self.command_response(
            &[
                cmd::GET_PROPERTY,
                (prop >> 8) as u8,
                out.len() as u8,
                prop as u8,
            ],
            out,
        )
        .await
    }

    // ── bring-up ────────────────────────────────────────────────────────

    /// Pulse SDN.  The chip is in its power-on state afterwards and needs
    /// `POWER_UP` (directly or as the first record of a table).
    pub async fn reset(&mut self) -> Result<(), Error<Sdn::Error>> {
        self.sdn.set_high().map_err(Error::Sdn)?;
        self.delay.delay_ms(10).await;
        self.sdn.set_low().map_err(Error::Sdn)?;
        self.delay.delay_ms(10).await;
        self.outdiv = 0;
        self.dev_x2 = false;
        self.wait_cts(&mut []).await
    }

    /// SDN driven directly (true: shut down), for a re-apply that does not wait
    /// ([`health::Reapply`]; [`Self::reset`] is the waiting one).
    pub fn set_shutdown(&mut self, on: bool) -> Result<(), Error<Sdn::Error>> {
        if on { self.sdn.set_high() } else { self.sdn.set_low() }.map_err(Error::Sdn)?;
        if on {
            self.outdiv = 0;
            self.dev_x2 = false;
        }
        Ok(())
    }
    /// After a [`health::Reapply`] of `s`: the driver's own record of the band and the TX
    /// filter's deviation doubling, as `apply` leaves them.
    pub fn note_reapplied(&mut self, s: &Setup) {
        self.outdiv = band(s.frequency_hz).map_or(0, |(o, _)| o);
        self.dev_x2 = s.tx_bt.is_some_and(|bt| bt.coefficients().1);
    }

    /// `POWER_UP` with the driver's crystal, then `PART_INFO`; refuses a
    /// part other than the Si4463.
    pub async fn power_up(&mut self, xtal: Xtal) -> Result<PartInfo, Error<Sdn::Error>> {
        let xo = self.xo_hz.to_be_bytes();
        let opts = match xtal {
            Xtal::Crystal => 0x00,
            Xtal::Tcxo => 0x01,
        };
        self.command(&[cmd::POWER_UP, 0x01, opts, xo[0], xo[1], xo[2], xo[3]])
            .await?;
        self.part_info().await
    }

    pub async fn part_info(&mut self) -> Result<PartInfo, Error<Sdn::Error>> {
        let mut r = [0u8; 8];
        self.command_response(&[cmd::PART_INFO], &mut r).await?;
        let info = PartInfo {
            chip_rev: r[0],
            part: u16::from_be_bytes([r[1], r[2]]),
            part_build: r[3],
            id: u16::from_be_bytes([r[4], r[5]]),
            customer: r[6],
            rom_id: r[7],
        };
        if !is_si446x_family(info.part) {
            return Err(Error::WrongPart { part: info.part });
        }
        self.part = info;
        Ok(info)
    }

    /// Apply a WDS `RADIO_CONFIGURATION_DATA_ARRAY`: `len, cmd, args…`
    /// records ending with a zero length.  The table's `POWER_UP` must
    /// name the driver's crystal.  Follow with [`Self::part_info`] and the
    /// driver's own settings.  Boots the plain ROM; see
    /// [`Self::load_table_with`] for a patched boot.
    pub async fn load_table(&mut self, table: &[u8]) -> Result<(), Error<Sdn::Error>> {
        self.load_table_with(None, table).await
    }

    /// [`Self::load_table`], optionally preceded by a ROM patch: the
    /// patch lines go out first (the chip must be fresh from reset),
    /// then the table with `POWER_UP`'s boot option marked "patched".
    /// After `POWER_UP`, [`Self::part_info`] checks the ROM id.
    pub async fn load_table_with(
        &mut self,
        patch: Option<&Patch>,
        table: &[u8],
    ) -> Result<(), Error<Sdn::Error>> {
        if let Some(p) = patch {
            self.send_records(p.cmds, false).await?;
        }
        self.send_records(table, patch.is_some()).await
    }

    async fn send_records(&mut self, table: &[u8], patched: bool) -> Result<(), Error<Sdn::Error>> {
        let mut i = 0;
        while i < table.len() {
            let len = table[i] as usize;
            if len == 0 {
                return Ok(());
            }
            let end = i + 1 + len;
            if end > table.len() {
                return Err(Error::BadTable { offset: i });
            }
            let rec = &table[i + 1..end];
            if rec[0] == cmd::POWER_UP {
                if rec.len() != 7 {
                    return Err(Error::BadTable { offset: i });
                }
                let table_hz = u32::from_be_bytes([rec[3], rec[4], rec[5], rec[6]]);
                if table_hz != self.xo_hz {
                    return Err(Error::XoMismatch {
                        table_hz,
                        driver_hz: self.xo_hz,
                    });
                }
                let mut pu = [0u8; 7];
                pu.copy_from_slice(rec);
                pu[1] = if patched { pu[1] | 0x80 } else { pu[1] & 0x7F };
                self.command(&pu).await?;
            } else {
                self.command(rec).await?;
            }
            i = end;
        }
        Err(Error::BadTable { offset: i })
    }

    /// Reset, load the table, read the part, clear interrupts.
    pub async fn init_with_table(&mut self, table: &[u8]) -> Result<PartInfo, Error<Sdn::Error>> {
        self.reset().await?;
        self.load_table(table).await?;
        let info = self.part_info().await?;
        self.get_int_status(true).await?;
        Ok(info)
    }

    // ── configuration ───────────────────────────────────────────────────

    /// The four GPIO pins' current levels (a `GPIO_PIN_CFG` with every pin
    /// left as is; bit 7 of each reply byte is the pin): a wiring check.
    pub async fn gpio_levels(&mut self) -> Result<[bool; 4], Error<Sdn::Error>> {
        let r = self.gpio_readback().await?;
        Ok([r[0] & 0x80 != 0, r[1] & 0x80 != 0, r[2] & 0x80 != 0, r[3] & 0x80 != 0])
    }
    /// The raw `GPIO_PIN_CFG` reply: per pin its function (low 6 bits) and level (bit 7).
    pub async fn gpio_readback(&mut self) -> Result<[u8; 7], Error<Sdn::Error>> {
        let mut r = [0u8; 7];
        self.command_response(&[cmd::GPIO_PIN_CFG, 0, 0, 0, 0, 0, 0, 0], &mut r).await?;
        Ok(r)
    }

    pub async fn configure_gpio(&mut self, g: &GpioConfig) -> Result<(), Error<Sdn::Error>> {
        self.command(&[
            cmd::GPIO_PIN_CFG,
            g.gpio[0],
            g.gpio[1],
            g.gpio[2],
            g.gpio[3],
            g.nirq,
            g.sdo,
            g.drive,
        ])
        .await
    }

    /// Program the synthesiser: `MODEM_CLKGEN_BAND` (band, high-performance
    /// SY_SEL) and `FREQ_CONTROL_INTE/FRAC`.  Remembers the band's `outdiv`
    /// for [`Self::set_deviation`].
    pub async fn set_frequency(&mut self, hz: u32) -> Result<(), Error<Sdn::Error>> {
        let (outdiv, band) = band(hz).ok_or(Error::InvalidFrequency)?;
        let (inte, frac) = freq_control(hz, self.xo_hz, outdiv);
        if !(1 << 19..1 << 20).contains(&frac) {
            return Err(Error::InvalidFrequency);
        }
        self.set_property(prop::MODEM_CLKGEN_BAND, &[band | 0x08])
            .await?;
        let f = frac.to_be_bytes();
        self.set_property(prop::FREQ_CONTROL_INTE, &[inte, f[1], f[2], f[3]])
            .await?;
        self.outdiv = outdiv;
        Ok(())
    }

    /// `MODEM_FREQ_DEV` for a peak deviation in Hz (2-level: half the
    /// outer-to-outer spacing; 4-level: the outer symbol's deviation).
    /// Doubled in the register when the TX filter row asks for it.
    pub async fn set_deviation(&mut self, dev_hz: u32) -> Result<(), Error<Sdn::Error>> {
        if self.outdiv == 0 {
            return Err(Error::NoBand);
        }
        let reg = freq_dev(dev_hz, self.xo_hz, self.outdiv) << (self.dev_x2 as u32);
        let d = reg.to_be_bytes();
        self.set_property(prop::MODEM_FREQ_DEV, &[d[1], d[2], d[3]])
            .await
    }

    /// TX bit rate: `MODEM_DATA_RATE = bps × TXOSR` and `MODEM_TX_NCO_MODE`
    /// clocked from the crystal.  The receive side's matching settings
    /// come from the table.
    pub async fn set_data_rate(&mut self, bps: u32, osr: TxOsr) -> Result<(), Error<Sdn::Error>> {
        self.set_data_rate_reg(bps * osr.factor(), osr).await
    }

    /// `MODEM_DATA_RATE` written as a raw count (`bps × TXOSR`, so one count is `1 / (bps ×
    /// TXOSR)` of the rate: ~0.2 ppm at 495 ksym/s × 10), with `MODEM_TX_NCO_MODE` as
    /// [`Self::set_data_rate`] writes it.  For trimming the symbol rate while transmitting
    /// (plan D61); whether the chip takes it mid-stream without a glitch is a bench question.
    pub async fn set_data_rate_reg(&mut self, rate: u32, osr: TxOsr) -> Result<(), Error<Sdn::Error>> {
        if rate >= 1 << 24 || self.xo_hz >= 1 << 26 {
            return Err(Error::InvalidArgument);
        }
        let r = rate.to_be_bytes();
        let nco = ((osr.code() << 26) | self.xo_hz).to_be_bytes();
        self.set_property(
            prop::MODEM_DATA_RATE,
            &[r[1], r[2], r[3], nco[0], nco[1], nco[2], nco[3]],
        )
        .await
    }

    /// TX Gaussian filter BT (`MODEM_TX_FILTER_COEFF_8..0`).  Call before
    /// [`Self::set_deviation`], which doubles the register for the BT ≥
    /// 0.65 rows.
    pub async fn set_tx_filter_bt(&mut self, bt: TxBt) -> Result<(), Error<Sdn::Error>> {
        let (coeffs, x2) = bt.coefficients();
        self.set_property(prop::MODEM_TX_FILTER_COEFF_8, &coeffs)
            .await?;
        self.dev_x2 = x2;
        Ok(())
    }

    pub async fn set_modulation(
        &mut self,
        mod_type: ModType,
        source: ModSource,
    ) -> Result<(), Error<Sdn::Error>> {
        self.set_property(prop::MODEM_MOD_TYPE, &[mod_type_byte(mod_type, source)])
            .await
    }

    /// `PA_PWR_LVL`, 0–0x7F.  The dBm this gives depends on the module's
    /// supply and match; measure it (RadioHead saw −20 dBm at 1 and
    /// +19 dBm at 0x7F on an RFM26 at 3.3 V).
    pub async fn set_tx_power(&mut self, level: u8) -> Result<(), Error<Sdn::Error>> {
        if level > 0x7F {
            return Err(Error::InvalidArgument);
        }
        self.set_property(prop::PA_PWR_LVL, &[level]).await
    }

    /// Interrupt enables: a mask per group; nIRQ asserts for any set bit.
    pub async fn set_interrupts(
        &mut self,
        ph_mask: u8,
        modem_mask: u8,
        chip_mask: u8,
    ) -> Result<(), Error<Sdn::Error>> {
        let enable =
            ((chip_mask != 0) as u8) << 2 | ((modem_mask != 0) as u8) << 1 | (ph_mask != 0) as u8;
        self.set_property(
            prop::INT_CTL_ENABLE,
            &[enable, ph_mask, modem_mask, chip_mask],
        )
        .await
    }

    /// Merge the FIFOs into one 129-byte FIFO for the active direction
    /// (`GLOBAL_CONFIG.FIFO_MODE`).  Keeps the other `GLOBAL_CONFIG` bits.
    pub async fn set_fifo_merged(&mut self, merged: bool) -> Result<(), Error<Sdn::Error>> {
        let mut v = [0u8; 1];
        self.get_property(prop::GLOBAL_CONFIG, &mut v).await?;
        let v = if merged { v[0] | 0x10 } else { v[0] & !0x10 };
        self.set_property(prop::GLOBAL_CONFIG, &[v]).await?;
        self.fifo_tx = if merged { FIFO_MERGED } else { FIFO_SPLIT };
        Ok(())
    }

    // ── state and status ────────────────────────────────────────────────

    pub async fn change_state(&mut self, s: State) -> Result<(), Error<Sdn::Error>> {
        self.command(&[cmd::CHANGE_STATE, s as u8]).await
    }

    /// Current state and channel.
    pub async fn device_state(&mut self) -> Result<(State, u8), Error<Sdn::Error>> {
        let mut r = [0u8; 2];
        self.command_response(&[cmd::REQUEST_DEVICE_STATE], &mut r)
            .await?;
        Ok((State::from_u8(r[0]).unwrap_or(State::NoChange), r[1]))
    }

    /// Read the interrupt status; `clear` releases nIRQ.
    pub async fn get_int_status(&mut self, clear: bool) -> Result<IntStatus, Error<Sdn::Error>> {
        let keep = if clear { 0x00 } else { 0xFF };
        let mut r = [0u8; 8];
        self.command_response(&[cmd::GET_INT_STATUS, keep, keep, keep], &mut r)
            .await?;
        Ok(IntStatus {
            int_pend: r[0],
            int_status: r[1],
            ph_pend: r[2],
            ph_status: r[3],
            modem_pend: r[4],
            modem_status: r[5],
            chip_pend: r[6],
            chip_status: r[7],
        })
    }

    /// (RX FIFO count, TX FIFO space), optionally resetting either FIFO.
    pub async fn fifo_info(
        &mut self,
        reset_rx: bool,
        reset_tx: bool,
    ) -> Result<(u8, u8), Error<Sdn::Error>> {
        let arg = ((reset_rx as u8) << 1) | reset_tx as u8;
        let mut r = [0u8; 2];
        self.command_response(&[cmd::FIFO_INFO, arg], &mut r)
            .await?;
        Ok((r[0], r[1]))
    }

    /// Instantaneous RSSI in dBm (`GET_MODEM_STATUS.CURR_RSSI`).
    pub async fn rssi_inst(&mut self) -> Result<i16, Error<Sdn::Error>> {
        let mut r = [0u8; 8];
        self.command_response(&[cmd::GET_MODEM_STATUS, 0xFF], &mut r)
            .await?;
        Ok(rssi_dbm(r[2]))
    }
    /// [`Self::rssi_inst`] that gives up after three CTS polls (~60 us): for a
    /// receive path that must not stall (a streaming pack's chip took 26 ms to
    /// answer once while re-entering RX, and every ms the reader waits is a
    /// ms the pump ring fills, 2026-09-25).
    pub async fn rssi_inst_quick(&mut self) -> Result<i16, Error<Sdn::Error>> {
        // both CTS waits bounded: the one before the command too
        self.wait_cts_polls(&mut [], 3).await?;
        self.spi.write(&[cmd::GET_MODEM_STATUS, 0xFF]).await.map_err(|_| Error::Spi)?;
        let mut r = [0u8; 8];
        self.wait_cts_polls(&mut r, 3).await?;
        Ok(rssi_dbm(r[2]))
    }
    /// [`Self::rssi_inst`] over the *blocking* SPI trait in two halves, no awaits and no
    /// waiting: for a receive path whose every await is an executor round trip that
    /// costs an audio step (a single async read stalled it up to 5 ms, 2026-09-27).  The
    /// chip takes ~90 us to answer GET_MODEM_STATUS (15 CTS polls of ~6 us, 2026-09-30),
    /// and a wait for it on the pack's radio executor held the DAC interrupt off, so
    /// this sends the command and [`Self::rssi_reply_blocking`] collects the answer
    /// later.  The RSSI is the one at the command.  `Err(CtsTimeout)`: the chip is busy.
    pub fn rssi_request_blocking(&mut self) -> Result<(), Error<Sdn::Error>>
    where
        Spi: embedded_hal::spi::SpiDevice,
    {
        use embedded_hal::spi::Operation as Op;
        let mut cts = [0u8; 1];
        embedded_hal::spi::SpiDevice::transaction(&mut self.spi, &mut [Op::Write(&[cmd::READ_CMD_BUFF]), Op::Read(&mut cts)])
            .map_err(|_| Error::Spi)?;
        if cts[0] != 0xFF {
            return Err(Error::CtsTimeout);
        }
        embedded_hal::spi::SpiDevice::write(&mut self.spi, &[cmd::GET_MODEM_STATUS, 0xFF]).map_err(|_| Error::Spi)
    }
    /// `PA_PWR_LVL` without awaiting, for the transmit path between blocks (bench: the rack's
    /// fade emulator, `OSRF_RACK_FADE`).  One CTS read and one write; `Err(CtsTimeout)` when the
    /// chip is busy (try again at the next block).
    pub fn set_tx_power_blocking(&mut self, level: u8) -> Result<(), Error<Sdn::Error>>
    where
        Spi: embedded_hal::spi::SpiDevice,
    {
        use embedded_hal::spi::Operation as Op;
        let mut cts = [0u8; 1];
        embedded_hal::spi::SpiDevice::transaction(&mut self.spi, &mut [Op::Write(&[cmd::READ_CMD_BUFF]), Op::Read(&mut cts)])
            .map_err(|_| Error::Spi)?;
        if cts[0] != 0xFF {
            return Err(Error::CtsTimeout);
        }
        let p = prop::PA_PWR_LVL;
        embedded_hal::spi::SpiDevice::write(&mut self.spi, &[cmd::SET_PROPERTY, (p >> 8) as u8, 1, p as u8, level.min(0x7F)])
            .map_err(|_| Error::Spi)
    }
    /// A command or its reply without waiting, over the *blocking* SPI trait (the stream's
    /// state read-back, [`health::Watch::poll`]'s `io`): with `command` not empty, one CTS read and,
    /// if the chip is clear, the command (`Ok(false)`: busy, nothing sent); with `command` empty, one
    /// read of the last command's reply into `out` (`Ok(false)`: not ready yet).
    pub fn command_nowait(&mut self, command: &[u8], out: &mut [u8]) -> Result<bool, Error<Sdn::Error>>
    where
        Spi: embedded_hal::spi::SpiDevice,
    {
        use embedded_hal::spi::Operation as Op;
        let mut buf = [0u8; 17];
        let n = if command.is_empty() { 1 + out.len() } else { 1 };
        if n > buf.len() {
            return Err(Error::InvalidArgument);
        }
        embedded_hal::spi::SpiDevice::transaction(&mut self.spi, &mut [Op::Write(&[cmd::READ_CMD_BUFF]), Op::Read(&mut buf[..n])])
            .map_err(|_| Error::Spi)?;
        if buf[0] != 0xFF {
            return Ok(false);
        }
        if command.is_empty() {
            out.copy_from_slice(&buf[1..n]);
        } else {
            embedded_hal::spi::SpiDevice::write(&mut self.spi, command).map_err(|_| Error::Spi)?;
        }
        Ok(true)
    }
    /// The answer to [`Self::rssi_request_blocking`], in dBm: one read.  `Err(CtsTimeout)`
    /// when the chip has not answered yet.  Only meaningful if no other command went out
    /// in between.
    pub fn rssi_reply_blocking(&mut self) -> Result<i16, Error<Sdn::Error>>
    where
        Spi: embedded_hal::spi::SpiDevice,
    {
        use embedded_hal::spi::Operation as Op;
        let mut buf = [0u8; 9];
        embedded_hal::spi::SpiDevice::transaction(&mut self.spi, &mut [Op::Write(&[cmd::READ_CMD_BUFF]), Op::Read(&mut buf)])
            .map_err(|_| Error::Spi)?;
        if buf[0] != 0xFF {
            return Err(Error::CtsTimeout);
        }
        Ok(rssi_dbm(buf[3]))
    }

    /// The RSSI latched at the last sync detect, in dBm (`GET_MODEM_STATUS.LATCH_RSSI`):
    /// what a streaming receiver can read, since the current RSSI reads zero mid-packet.
    pub async fn rssi_latched(&mut self) -> Result<i16, Error<Sdn::Error>> {
        let mut r = [0u8; 8];
        self.command_response(&[cmd::GET_MODEM_STATUS, 0xFF], &mut r).await?;
        Ok(rssi_dbm(r[3]))
    }
    /// Bench: the raw `GET_MODEM_STATUS` reply and the `MODEM_RSSI_CONTROL` property.
    pub async fn modem_status_raw(&mut self) -> Result<([u8; 8], u8), Error<Sdn::Error>> {
        let mut r = [0u8; 8];
        self.command_response(&[cmd::GET_MODEM_STATUS, 0x00], &mut r).await?;
        let mut c = [0u8; 1];
        self.get_property(prop::MODEM_RSSI_CONTROL, &mut c).await?;
        Ok((r, c[0]))
    }

    /// Read `buf.len()` bytes out of the RX FIFO (no packet bookkeeping;
    /// see [`Self::read_packet`] for the interrupt-driven path).
    pub async fn read_rx_fifo(&mut self, buf: &mut [u8]) -> Result<(), Error<Sdn::Error>> {
        if buf.is_empty() {
            return Ok(());
        }
        self.wait_cts(&mut []).await?;
        self.spi
            .transaction(&mut [
                Operation::Write(&[cmd::READ_RX_FIFO]),
                Operation::Read(buf),
            ])
            .await
            .map_err(|_| Error::Spi)
    }

    /// Wait for nIRQ to assert.  Cancel-safe: a pure pin wait.
    pub async fn wait_irq(&mut self) -> Result<(), Error<Sdn::Error>> {
        self.nirq.wait_for_low().await.map_err(|_| Error::Irq)
    }

    // ── packet mode ─────────────────────────────────────────────────────

    /// Transmit one packet through the packet handler and wait for
    /// `PACKET_SENT`.  `START_TX.TX_LEN` sets the length, so the table's
    /// field lengths do not matter; the chip returns to READY.
    pub async fn tx(&mut self, payload: &[u8]) -> Result<(), Error<Sdn::Error>> {
        if payload.is_empty() || payload.len() > self.fifo_tx || payload.len() > 0x1FFF {
            return Err(Error::PayloadTooLarge);
        }
        self.fifo_info(false, true).await?;
        self.get_int_status(true).await?;
        self.wait_cts(&mut []).await?;
        self.spi
            .transaction(&mut [
                Operation::Write(&[cmd::WRITE_TX_FIFO]),
                Operation::Write(payload),
            ])
            .await
            .map_err(|_| Error::Spi)?;
        let len = (payload.len() as u16).to_be_bytes();
        self.command(&[
            cmd::START_TX,
            0,
            (State::Ready as u8) << 4,
            len[0],
            len[1],
            0,
            0,
        ])
        .await?;
        self.wait_irq().await?;
        let s = self.get_int_status(true).await?;
        if s.ph_pend & ph::PACKET_SENT != 0 {
            Ok(())
        } else if s.chip_pend & chip::CMD_ERROR != 0 {
            Err(Error::CmdError)
        } else {
            Err(Error::UnexpectedIrq {
                ph: s.ph_pend,
                modem: s.modem_pend,
                chip: s.chip_pend,
            })
        }
    }

    /// Arm the receiver for packets of `len` bytes (`START_RX.RX_LEN`).
    /// A good packet parks the chip in READY with the payload in the
    /// FIFO; a bad CRC re-arms RX.  Pair with [`Self::wait_irq`] and
    /// [`Self::read_packet`], which re-arms after each packet.
    pub async fn rx_start(&mut self, len: u16) -> Result<(), Error<Sdn::Error>> {
        if len == 0 || len > 0x1FFF {
            return Err(Error::InvalidArgument);
        }
        self.rx_len = len;
        self.fifo_info(true, false).await?;
        self.get_int_status(true).await?;
        self.start_rx_raw(len).await
    }

    async fn start_rx_raw(&mut self, len: u16) -> Result<(), Error<Sdn::Error>> {
        let l = len.to_be_bytes();
        self.command(&[
            cmd::START_RX,
            0,
            0,
            l[0],
            l[1],
            State::NoChange as u8,
            State::Ready as u8,
            State::Rx as u8,
        ])
        .await
    }

    /// Read the packet nIRQ announced and re-arm the receiver.  Not
    /// cancel-safe (several commands).
    pub async fn read_packet(&mut self, buf: &mut [u8]) -> Result<RxPacket, Error<Sdn::Error>> {
        let s = self.get_int_status(true).await?;
        if s.ph_pend & ph::CRC_ERROR != 0 {
            self.fifo_info(true, false).await?;
            self.start_rx_raw(self.rx_len).await?;
            return Err(Error::CrcError);
        }
        if s.ph_pend & ph::PACKET_RX == 0 {
            return Err(Error::UnexpectedIrq {
                ph: s.ph_pend,
                modem: s.modem_pend,
                chip: s.chip_pend,
            });
        }
        let (count, _) = self.fifo_info(false, false).await?;
        if count as usize > buf.len() {
            self.fifo_info(true, false).await?;
            self.start_rx_raw(self.rx_len).await?;
            return Err(Error::BufferTooSmall {
                got: count,
                max: buf.len(),
            });
        }
        self.wait_cts(&mut []).await?;
        self.spi
            .transaction(&mut [
                Operation::Write(&[cmd::READ_RX_FIFO]),
                Operation::Read(&mut buf[..count as usize]),
            ])
            .await
            .map_err(|_| Error::Spi)?;
        let mut m = [0u8; 8];
        self.command_response(&[cmd::GET_MODEM_STATUS, 0xFF], &mut m)
            .await?;
        self.start_rx_raw(self.rx_len).await?;
        Ok(RxPacket {
            len: count as usize,
            rssi_dbm: rssi_dbm(m[3]),
        })
    }

    // ── link bring-up ───────────────────────────────────────────────────

    /// Reset, boot (table with patch, or a bare `POWER_UP`), check the
    /// part and ROM revision, and write the carrier and transmit
    /// settings.  Leaves the modulation source on the packet handler; the
    /// stream adapter switches it to direct mode.
    pub async fn apply(&mut self, s: &Setup) -> Result<PartInfo, Error<Sdn::Error>> {
        self.reset().await?;
        let info = if table_has_power_up(s.table) {
            self.load_table_with(s.patch, s.table).await?;
            self.part_info().await?
        } else {
            let info = self.power_up(s.xtal).await?;
            self.load_table(s.table).await?;
            info
        };
        // bench: MODEM_AGC_CONTROL over the table's (`AGC_CONTROL_OVERRIDE`)
        let agc = AGC_CONTROL_OVERRIDE.load(core::sync::atomic::Ordering::Relaxed);
        if agc & 0x100 != 0 {
            self.set_property(prop::MODEM_AGC_CONTROL, &[agc as u8]).await?;
        }
        if let Some(p) = s.patch {
            if table_has_power_up(s.table) && info.rom_id != p.rom_id {
                return Err(Error::PatchRomMismatch {
                    chip: info.rom_id,
                    patch: p.rom_id,
                });
            }
        }
        self.set_frequency(s.frequency_hz).await?;
        self.set_modulation(s.mod_type, ModSource::PacketHandler)
            .await?;
        self.set_data_rate(s.symbol_rate, s.tx_osr).await?;
        if let Some(bt) = s.tx_bt {
            self.set_tx_filter_bt(bt).await?;
        }
        self.set_deviation(s.deviation_hz).await?;
        self.set_tx_power(s.tx_power_level).await?;
        // WDS writes MODEM_TX_RAMP_DELAY 0x05 into the 4-GFSK tables (0x01 into the 2-GFSK
        // ones).  Measured on the AS10-M4463D (Si4463 C2, 2026-09-21): with 0x05 the packet
        // handler sends the first packet after boot whole, then cuts every later one after
        // 8 bytes and still raises PACKET_SENT -- whatever the modulation, preamble length or
        // field flags; a SLEEP before each START_TX or 0x01 here makes every packet complete.
        self.set_property(prop::MODEM_TX_RAMP_DELAY, &[0x01]).await?;
        if let Some(sw) = s.rf_switch {
            if sw.tx > 3 || sw.rx > 3 || sw.tx == sw.rx {
                return Err(Error::InvalidArgument);
            }
            let mut g = GpioConfig::UNCHANGED;
            g.gpio[sw.tx as usize] = gpio::TX_STATE;
            g.gpio[sw.rx as usize] = gpio::RX_STATE;
            self.configure_gpio(&g).await?;
        }
        Ok(info)
    }

    // ── direct mode and test signals ────────────────────────────────────

    /// Direct-mode transmit on two GPIOs: `data` in from the host, `clk`
    /// out from the chip; modulation source set to that data pin.  A unit
    /// is a transmitter or a receiver, so both roles may share the same
    /// two pins and the other two stay free for an RF switch.
    /// *Unverified* on hardware.
    pub async fn configure_direct_tx(
        &mut self,
        mod_type: ModType,
        data: u8,
        clk: u8,
    ) -> Result<(), Error<Sdn::Error>> {
        if data > 3 || clk > 3 || data == clk {
            return Err(Error::InvalidArgument);
        }
        let mut g = GpioConfig::UNCHANGED;
        g.gpio[data as usize] = gpio::TX_DATA;
        g.gpio[clk as usize] = gpio::TX_DATA_CLK;
        self.configure_gpio(&g).await?;
        self.set_modulation(
            mod_type,
            ModSource::Direct {
                gpio: data,
                asynchronous: false,
            },
        )
        .await
    }

    /// Direct-mode receive on two GPIOs: `data` and the recovered `clk`
    /// out from the chip.  *Unverified* on hardware.
    /// For raw (packet-handler-less) 4-GFSK receive: keep the AFC's gain but stop it feeding
    /// back to the synthesizer (MODEM_AFC_GAIN bit 15 off), as WDS's "BER mode" does for 2-GFSK.
    /// With the table's feedback on, raw 4-GFSK direct RX scored ~72 % on PN9; with it off, 100 %
    /// in 27 of 27 captures and over ±15 kHz of carrier offset (2026-09-30).  Call after the
    /// table is loaded.
    pub async fn afc_no_pll_feedback(&mut self) -> Result<(), Error<Sdn::Error>> {
        let mut g = [0u8; 2];
        self.get_property(prop::MODEM_AFC_GAIN, &mut g).await?;
        self.set_property(prop::MODEM_AFC_GAIN, &[g[0] & 0x7F, g[1]]).await
    }

    pub async fn configure_direct_rx(
        &mut self,
        data: u8,
        clk: u8,
    ) -> Result<(), Error<Sdn::Error>> {
        if data > 3 || clk > 3 || data == clk {
            return Err(Error::InvalidArgument);
        }
        let mut g = GpioConfig::UNCHANGED;
        g.gpio[data as usize] = gpio::RX_DATA;
        g.gpio[clk as usize] = gpio::RX_DATA_CLK;
        self.configure_gpio(&g).await
    }

    /// Route the modem's bit interface to GPIOs and select direct mode as
    /// the modulation source (synchronous: the chip clocks the data).
    /// *Unverified* on hardware; the API text says GPIO functions 16/17
    /// are the TX/RX bit clocks and 19/20 the data.
    pub async fn configure_direct_mode(&mut self, d: &DirectMode) -> Result<(), Error<Sdn::Error>> {
        let pins = [d.tx_data, d.tx_clk, d.rx_data, d.rx_clk];
        if pins.iter().any(|p| *p > 3) {
            return Err(Error::InvalidArgument);
        }
        let mut g = GpioConfig::UNCHANGED;
        g.gpio[d.tx_data as usize] = gpio::TX_DATA;
        g.gpio[d.tx_clk as usize] = gpio::TX_DATA_CLK;
        g.gpio[d.rx_data as usize] = gpio::RX_DATA;
        g.gpio[d.rx_clk as usize] = gpio::RX_DATA_CLK;
        self.configure_gpio(&g).await?;
        self.set_modulation(
            d.mod_type,
            ModSource::Direct {
                gpio: d.tx_data,
                asynchronous: false,
            },
        )
        .await
    }

    /// Start transmitting bits from the direct-mode pin until
    /// [`Self::change_state`]`(Ready)`.  *Unverified*: `START_TX` with
    /// `TX_LEN = 0` and no completion state is the documented way to
    /// enter TX without the packet handler ending it.
    pub async fn start_direct_tx(&mut self) -> Result<(), Error<Sdn::Error>> {
        self.command(&[cmd::START_TX, 0, 0, 0, 0, 0, 0]).await
    }

    /// Start receiving with data and clock on the direct-mode pins until
    /// [`Self::change_state`]`(Ready)`.  *Unverified*, as above.
    /// Receive a direct-mode stream through the packet handler ("FIFO
    /// direct mode"): once it has found the two-level preamble + sync word
    /// (`osrf_stream::phy::PhHeader`) it puts every following bit on the
    /// `RX_DATA` / `RX_DATA_CLK` GPIOs bit-exact -- the raw direct-mode
    /// output is not a four-level decision on this chip (plan R2).  The
    /// packet spans `span_bytes` after the sync ([`Self::set_ph_stream_span`],
    /// up to five chained fields of 8191 bytes = 40955 bytes, 329 ms at
    /// 996 kb/s); the stream's headers come exactly that far apart, so the
    /// packet ends where the next header begins and the handler, whose
    /// end-of-packet state is RX, catches it with no command from the host.
    /// Field whitening and CRC are off (the stream does its own framing);
    /// the table's preamble threshold and sync word (0xB42B) stay.
    pub async fn configure_ph_stream_rx(
        &mut self,
        data: u8,
        clk: u8,
        four_level: bool,
        span_bytes: u32,
    ) -> Result<(), Error<Sdn::Error>> {
        self.configure_direct_rx(data, clk).await?;
        let mut c1 = [0u8; 1];
        self.get_property(prop::PKT_CONFIG1, &mut c1).await?;
        self.set_property(prop::PKT_CONFIG1, &[c1[0] & !0x80]).await?;   // fields shared TX/RX
        self.set_property(prop::PKT_CRC_CONFIG, &[0x00]).await?;
        self.set_ph_stream_span(four_level, span_bytes).await?;
        // latch the RSSI at each sync detect (the stream's headers): a receiver mid-packet
        // reads zero for the current RSSI, so this is the level a streaming pack can log
        self.set_property(prop::MODEM_RSSI_CONTROL, &[0x0A]).await?;
        // latch the modem's sync / preamble events so the host can tell whether a header was
        // caught (nIRQ asserts too; nothing waits on it in this mode)
        self.set_interrupts(0, modem::SYNC_DETECT | modem::PREAMBLE_DETECT | modem::INVALID_SYNC, 0)
            .await?;
        Ok(())
    }

    /// The packet handler's span for [`Self::configure_ph_stream_rx`]:
    /// `span_bytes` (at most 40955) spread over fields 1..5, the rest unused.
    pub async fn set_ph_stream_span(
        &mut self,
        four_level: bool,
        span_bytes: u32,
    ) -> Result<(), Error<Sdn::Error>> {
        if span_bytes > 5 * 8191 {
            return Err(Error::InvalidArgument);
        }
        let fc = if four_level { 0x10 } else { 0x00 };
        let mut left = span_bytes;
        let mut fields = [0u8; 20];
        for f in fields.chunks_mut(4) {
            let n = left.min(8191);
            left -= n;
            f[0] = (n >> 8) as u8;
            f[1] = n as u8;
            f[2] = fc;
            f[3] = 0;
        }
        self.set_property(prop::PKT_FIELD_1_LENGTH, &fields[..12]).await?;
        self.set_property(0x1219, &fields[12..]).await
    }

    /// `START_RX` for [`Self::configure_ph_stream_rx`]: the field lengths
    /// give the span; a good or bad packet end goes straight back to RX.
    pub async fn start_ph_stream_rx(&mut self) -> Result<(), Error<Sdn::Error>> {
        // A bare START_RX, also mid-span (a "cold" arm through READY took 1.2 ms and lost the
        // header, 2026-09-25).
        self.command(&[
            cmd::START_RX,
            0,
            0,
            0,
            0,
            State::NoChange as u8,
            State::Rx as u8,
            State::Rx as u8,
        ])
        .await
    }

    pub async fn start_direct_rx(&mut self) -> Result<(), Error<Sdn::Error>> {
        self.command(&[
            cmd::START_RX,
            0,
            0,
            0,
            0,
            State::NoChange as u8,
            State::NoChange as u8,
            State::NoChange as u8,
        ])
        .await
    }

    /// Transmit an unmodulated carrier (`cw = true`) or PN9-modulated
    /// `mod_type` for spectrum and power measurements, until
    /// [`Self::change_state`]`(Ready)`.  Restore the modulation source
    /// afterwards with [`Self::set_modulation`].  *Unverified.*
    pub async fn start_test_carrier(
        &mut self,
        cw: bool,
        mod_type: ModType,
    ) -> Result<(), Error<Sdn::Error>> {
        let mt = if cw { ModType::Cw } else { mod_type };
        self.set_modulation(mt, ModSource::Pn9).await?;
        self.command(&[cmd::START_TX, 0, 0, 0, 0, 0, 0]).await
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use core::convert::Infallible;
    use std::collections::VecDeque;
    use std::vec::Vec;

    /// Records every byte written and answers reads from a queue; a
    /// one-byte read with an empty queue is a CTS poll and returns 0xFF,
    /// a longer unqueued read is a test bug.
    struct MockSpi {
        writes: Vec<Vec<u8>>,
        reads: VecDeque<Vec<u8>>,
    }
    impl embedded_hal_async::spi::ErrorType for MockSpi {
        type Error = Infallible;
    }
    impl SpiDevice for MockSpi {
        async fn transaction(&mut self, ops: &mut [Operation<'_, u8>]) -> Result<(), Infallible> {
            let mut w = Vec::new();
            for op in ops.iter_mut() {
                match op {
                    Operation::Write(b) => w.extend_from_slice(b),
                    Operation::Read(b) => {
                        let r = self.reads.pop_front().unwrap_or_else(|| {
                            assert_eq!(b.len(), 1, "unqueued read of {} bytes", b.len());
                            std::vec![0xFF]
                        });
                        for (i, x) in b.iter_mut().enumerate() {
                            *x = r.get(i).copied().unwrap_or(0xFF);
                        }
                    }
                    Operation::Transfer(r, t) => {
                        w.extend_from_slice(t);
                        r.fill(0xFF);
                    }
                    Operation::TransferInPlace(b) => {
                        w.extend_from_slice(b);
                        b.fill(0xFF);
                    }
                    Operation::DelayNs(_) => {}
                }
            }
            if !w.is_empty() {
                self.writes.push(w);
            }
            Ok(())
        }
    }
    struct Pin;
    impl embedded_hal::digital::ErrorType for Pin {
        type Error = Infallible;
    }
    impl OutputPin for Pin {
        fn set_low(&mut self) -> Result<(), Infallible> {
            Ok(())
        }
        fn set_high(&mut self) -> Result<(), Infallible> {
            Ok(())
        }
    }
    impl Wait for Pin {
        async fn wait_for_high(&mut self) -> Result<(), Infallible> {
            Ok(())
        }
        async fn wait_for_low(&mut self) -> Result<(), Infallible> {
            Ok(())
        }
        async fn wait_for_rising_edge(&mut self) -> Result<(), Infallible> {
            Ok(())
        }
        async fn wait_for_falling_edge(&mut self) -> Result<(), Infallible> {
            Ok(())
        }
        async fn wait_for_any_edge(&mut self) -> Result<(), Infallible> {
            Ok(())
        }
    }
    struct NoDelay;
    impl DelayNs for NoDelay {
        async fn delay_ns(&mut self, _: u32) {}
    }

    type Radio = Si446x<MockSpi, Pin, Pin, NoDelay>;

    fn radio() -> Radio {
        Si446x::new(
            MockSpi {
                writes: Vec::new(),
                reads: VecDeque::new(),
            },
            Pin,
            Pin,
            NoDelay,
            30_000_000,
        )
    }

    fn block_on<F: core::future::Future>(f: F) -> F::Output {
        use core::task::{Context, Poll, RawWaker, RawWakerVTable, Waker};
        fn noop(_: *const ()) {}
        fn clone(p: *const ()) -> RawWaker {
            RawWaker::new(p, &VTABLE)
        }
        static VTABLE: RawWakerVTable = RawWakerVTable::new(clone, noop, noop, noop);
        let waker = unsafe { Waker::from_raw(RawWaker::new(core::ptr::null(), &VTABLE)) };
        let mut cx = Context::from_waker(&waker);
        let mut f = core::pin::pin!(f);
        match f.as_mut().poll(&mut cx) {
            Poll::Ready(v) => v,
            Poll::Pending => panic!("mock pended"),
        }
    }

    /// Writes that are not CTS polls.
    fn commands(r: &Radio) -> Vec<Vec<u8>> {
        r.spi
            .writes
            .iter()
            .filter(|w| w[0] != cmd::READ_CMD_BUFF)
            .cloned()
            .collect()
    }

    #[test]
    fn frequency_470_mhz_is_outdiv_8_band_2() {
        // f_pfd = 7.5 MHz; 470 / 7.5 = 62.667 → INTE 61, FRAC 1.667 × 2^19.
        assert_eq!(band(470_000_000), Some((8, 2)));
        assert_eq!(freq_control(470_000_000, 30_000_000, 8), (61, 0xD5555));
        let mut r = radio();
        block_on(r.set_frequency(470_000_000)).unwrap();
        let c = commands(&r);
        assert_eq!(c[0], [0x11, 0x20, 1, 0x51, 0x0A]);
        assert_eq!(c[1], [0x11, 0x40, 4, 0x00, 61, 0x0D, 0x55, 0x55]);
        assert_eq!(r.outdiv, 8);
    }

    #[test]
    fn frequency_915_mhz_is_outdiv_4() {
        // f_pfd = 15 MHz; 915 / 15 = 61 exactly → INTE 60, FRAC 2^19.
        assert_eq!(freq_control(915_000_000, 30_000_000, 4), (60, 0x80000));
        assert_eq!(band(600_000_000), None);
        let mut r = radio();
        assert_eq!(
            block_on(r.set_frequency(600_000_000)),
            Err(Error::InvalidFrequency)
        );
    }

    #[test]
    fn deviation_and_data_rate() {
        // 2^19 × 8 × 50 kHz / 60 MHz = 3495.3 → 0x000DA7.
        assert_eq!(freq_dev(50_000, 30_000_000, 8), 0x0DA7);
        let mut r = radio();
        assert_eq!(block_on(r.set_deviation(50_000)), Err(Error::NoBand));
        block_on(r.set_frequency(470_000_000)).unwrap();
        block_on(r.set_deviation(50_000)).unwrap();
        block_on(r.set_data_rate(100_000, TxOsr::X10)).unwrap();
        let c = commands(&r);
        assert_eq!(c[2], [0x11, 0x20, 3, 0x0A, 0x00, 0x0D, 0xA7]);
        // 100 kb/s × 10 = 1 000 000 = 0x0F4240; NCO = 30 MHz = 0x01C9C380.
        assert_eq!(
            c[3],
            [0x11, 0x20, 7, 0x03, 0x0F, 0x42, 0x40, 0x01, 0xC9, 0xC3, 0x80]
        );
    }

    #[test]
    fn mod_type_packing() {
        assert_eq!(
            mod_type_byte(ModType::Gfsk2, ModSource::PacketHandler),
            0x03
        );
        assert_eq!(
            mod_type_byte(
                ModType::Gfsk4,
                ModSource::Direct {
                    gpio: 1,
                    asynchronous: false
                }
            ),
            0x2D
        );
        assert_eq!(mod_type_byte(ModType::Cw, ModSource::Pn9), 0x10);
        assert_eq!(rssi_dbm(0x80), -70);
        assert_eq!(rssi_dbm(0), -134);
    }

    #[test]
    fn table_loader_checks_crystal_and_bounds() {
        let good: [u8; 16] = [
            7, 0x02, 0x01, 0x00, 0x01, 0xC9, 0xC3, 0x80, // POWER_UP 30 MHz
            5, 0x11, 0x00, 0x01, 0x00, 0x52, // GLOBAL_XO_TUNE = 0x52
            0, 0xEE, // past the terminator: never read
        ];
        let mut r = radio();
        block_on(r.load_table(&good)).unwrap();
        let c = commands(&r);
        assert_eq!(c.len(), 2);
        assert_eq!(c[0], good[1..8]);
        assert_eq!(c[1], good[9..14]);

        let bad_xo = [7u8, 0x02, 0x01, 0x00, 0x01, 0x8C, 0xBA, 0x80, 0];
        let mut r = radio();
        assert_eq!(
            block_on(r.load_table(&bad_xo)),
            Err(Error::XoMismatch {
                table_hz: 26_000_000,
                driver_hz: 30_000_000
            })
        );
        let truncated = [7u8, 0x02, 0x01];
        let mut r = radio();
        assert_eq!(
            block_on(r.load_table(&truncated)),
            Err(Error::BadTable { offset: 0 })
        );
        let unterminated = [2u8, 0x34, 0x03];
        let mut r = radio();
        assert_eq!(
            block_on(r.load_table(&unterminated)),
            Err(Error::BadTable { offset: 3 })
        );
    }

    #[test]
    fn power_up_and_part_info() {
        let mut r = radio();
        // CTS before POWER_UP, CTS before PART_INFO, then CTS + response.
        r.spi.reads.push_back(std::vec![0xFF]);
        r.spi.reads.push_back(std::vec![0xFF]);
        r.spi.reads.push_back(std::vec![
            0xFF, 0x22, 0x44, 0x63, 0x00, 0x00, 0x0F, 0x00, 0x03
        ]);
        let info = block_on(r.power_up(Xtal::Crystal)).unwrap();
        assert_eq!(info.part, 0x4463);
        assert_eq!(info.chip_rev, 0x22);
        let c = commands(&r);
        assert_eq!(c[0], [0x02, 0x01, 0x00, 0x01, 0xC9, 0xC3, 0x80]);
        assert_eq!(c[1], [0x01]);

        let mut r = radio();
        r.spi.reads.push_back(std::vec![0xFF]);
        r.spi.reads.push_back(std::vec![0xFF]);
        r.spi
            .reads
            .push_back(std::vec![0xFF, 0x11, 0x12, 0x34, 0, 0, 0, 0, 0]);
        assert_eq!(
            block_on(r.power_up(Xtal::Tcxo)),
            Err(Error::WrongPart { part: 0x1234 })
        );
    }

    #[test]
    fn family_check() {
        for p in [
            0x4460, 0x4463, 0x4464, 0x4467, 0x4468, 0x4438, 0x4362, 0x4063,
        ] {
            assert!(is_si446x_family(p), "{p:#x}");
        }
        for p in [0x4432, 0x1234, 0x4470, 0x0000] {
            assert!(!is_si446x_family(p), "{p:#x}");
        }
    }

    #[test]
    fn ircal_waits_with_the_long_budget() {
        // After IRCAL the driver polls CTS again with the long budget; a
        // chip that answers on the 6000th poll (past the normal 5000)
        // is still fine.
        let mut r = radio();
        r.spi.reads.push_back(std::vec![0xFF]);
        for _ in 0..6000 {
            r.spi.reads.push_back(std::vec![0x00]);
        }
        block_on(r.command(&[cmd::IRCAL, 0x56, 0x10, 0xCA, 0xF0])).unwrap();
        assert!(r.spi.reads.is_empty());
    }

    #[test]
    fn cts_timeout_when_chip_silent() {
        let mut r = radio();
        for _ in 0..CTS_POLLS {
            r.spi.reads.push_back(std::vec![0x00]);
        }
        assert_eq!(block_on(r.command(&[cmd::NOP])), Err(Error::CtsTimeout));
    }

    #[test]
    fn packet_tx_sequence() {
        let mut r = radio();
        // Every command is preceded by a one-byte CTS poll; commands with
        // a response poll again and read it after the CTS byte.
        let cts = || std::vec![0xFF];
        r.spi.reads.push_back(cts()); // FIFO_INFO
        r.spi.reads.push_back(std::vec![0xFF, 0, 64]);
        r.spi.reads.push_back(cts()); // GET_INT_STATUS
        r.spi
            .reads
            .push_back(std::vec![0xFF, 0, 0, 0, 0, 0, 0, 0, 0]);
        r.spi.reads.push_back(cts()); // WRITE_TX_FIFO
        r.spi.reads.push_back(cts()); // START_TX
        r.spi.reads.push_back(cts()); // GET_INT_STATUS after nIRQ
        r.spi
            .reads
            .push_back(std::vec![0xFF, 0x01, 0x01, ph::PACKET_SENT, 0, 0, 0, 0, 0]);
        block_on(r.tx(&[0xA5, 0x5A, 0x01])).unwrap();
        let c = commands(&r);
        assert_eq!(c[0], [cmd::FIFO_INFO, 0x01]);
        assert_eq!(c[1], [cmd::GET_INT_STATUS, 0, 0, 0]);
        assert_eq!(c[2], [cmd::WRITE_TX_FIFO, 0xA5, 0x5A, 0x01]);
        assert_eq!(c[3], [cmd::START_TX, 0, 0x30, 0, 3, 0, 0]);
        assert_eq!(c[4], [cmd::GET_INT_STATUS, 0, 0, 0]);

        let mut r = radio();
        assert_eq!(block_on(r.tx(&[0; 65])), Err(Error::PayloadTooLarge));
        assert_eq!(block_on(r.tx(&[])), Err(Error::PayloadTooLarge));
    }

    #[test]
    fn packet_rx_sequence() {
        let mut r = radio();
        let cts = || std::vec![0xFF];
        r.spi.reads.push_back(cts()); // FIFO_INFO
        r.spi.reads.push_back(std::vec![0xFF, 0, 64]);
        r.spi.reads.push_back(cts()); // GET_INT_STATUS
        r.spi
            .reads
            .push_back(std::vec![0xFF, 0, 0, 0, 0, 0, 0, 0, 0]);
        block_on(r.rx_start(12)).unwrap();
        let c = commands(&r);
        assert_eq!(c[0], [cmd::FIFO_INFO, 0x02]);
        assert_eq!(c[2], [cmd::START_RX, 0, 0, 0, 12, 0, 3, 8]);

        // read_packet: int status (PACKET_RX), fifo count 12, FIFO bytes,
        // modem status with latched RSSI 0x70 → −78 dBm, re-arm.
        let mut r = radio();
        r.rx_len = 12;
        r.spi.reads.push_back(cts()); // GET_INT_STATUS
        r.spi
            .reads
            .push_back(std::vec![0xFF, 0x01, 0x01, ph::PACKET_RX, 0, 0, 0, 0, 0]);
        r.spi.reads.push_back(cts()); // FIFO_INFO
        r.spi.reads.push_back(std::vec![0xFF, 12, 52]);
        r.spi.reads.push_back(cts()); // before READ_RX_FIFO
        r.spi.reads.push_back((1..=12).collect());
        r.spi.reads.push_back(cts()); // GET_MODEM_STATUS
        r.spi
            .reads
            .push_back(std::vec![0xFF, 0, 0, 0x80, 0x70, 0, 0, 0, 0]);
        let mut buf = [0u8; 32];
        let p = block_on(r.read_packet(&mut buf)).unwrap();
        assert_eq!(
            p,
            RxPacket {
                len: 12,
                rssi_dbm: -78
            }
        );
        assert_eq!(&buf[..12], &(1..=12).collect::<Vec<u8>>()[..]);
        let c = commands(&r);
        assert_eq!(c[2], [cmd::READ_RX_FIFO]);
        assert_eq!(c[4], [cmd::START_RX, 0, 0, 0, 12, 0, 3, 8]);

        // CRC error: reset the FIFO and re-arm.
        let mut r = radio();
        r.rx_len = 12;
        r.spi.reads.push_back(cts());
        r.spi
            .reads
            .push_back(std::vec![0xFF, 0x01, 0x01, ph::CRC_ERROR, 0, 0, 0, 0, 0]);
        r.spi.reads.push_back(cts());
        r.spi.reads.push_back(std::vec![0xFF, 0, 64]);
        assert_eq!(block_on(r.read_packet(&mut buf)), Err(Error::CrcError));
        let c = commands(&r);
        assert_eq!(c[1], [cmd::FIFO_INFO, 0x02]);
        assert_eq!(c[2][0], cmd::START_RX);
    }

    #[test]
    fn wds_table_loads_plain_or_patched() {
        use crate::tables::{gfsk2_100k_50k_30m as t, patch_c2};
        assert_eq!(t::XO_HZ, 30_000_000);
        assert_eq!(t::FOR_PATCH, patch_c2::PATCH.cmds.len() > 1);
        assert_eq!(patch_c2::PATCH.rom_id, 3);

        let mut r = radio();
        block_on(r.load_table(t::TABLE)).unwrap();
        let c = commands(&r);
        assert_eq!(c.len(), 28);
        assert_eq!(c[0][..2], [cmd::POWER_UP, 0x01], "plain ROM boot");

        let mut r = radio();
        block_on(r.load_table_with(Some(&patch_c2::PATCH), t::TABLE)).unwrap();
        let c = commands(&r);
        let pu = c.iter().position(|r| r[0] == cmd::POWER_UP).unwrap();
        assert!(
            pu > 0 && c[..pu].iter().all(|r| r.len() == 8),
            "patch lines first"
        );
        assert_eq!(c[pu][1], 0x81, "patched boot");
        assert_eq!(c.len() - pu, 28);
        // WDS's FREQ_CONTROL for 470 MHz is what freq_control() computes.
        let fc = c
            .iter()
            .find(|r| r[..4] == [0x11, 0x40, 0x08, 0x00])
            .unwrap();
        let (inte, frac) = freq_control(470_000_000, 30_000_000, 8);
        assert_eq!(
            &fc[4..8],
            &[inte, (frac >> 16) as u8, (frac >> 8) as u8, frac as u8]
        );
    }

    /// Every committed table: DATA_RATE = symbol rate × TXOSR, FREQ_DEV =
    /// freq_dev(peak deviation), both as WDS wrote them.
    #[test]
    fn all_wds_tables_match_the_driver_math() {
        use crate::tables::*;
        // (table, symbol rate, TXOSR code, peak deviation, MOD_TYPE)
        let cases: [(&[u8], u32, u8, u32, u8); 10] = [
            (gfsk2_100k_50k_30m::TABLE, 100_000, 2, 50_000, 0x03),
            (gfsk2_500k_125k_30m::TABLE, 500_000, 0, 125_000, 0x03),
            (gfsk4_500k_250k_30m::TABLE, 500_000, 0, 249_900, 0x05),
            (gfsk4_498k_187k_30m::TABLE, 498_000, 0, 187_500, 0x05),
            (gfsk4_497k_187k_30m::TABLE, 497_171, 0, 187_500, 0x05),
            (gfsk4_496k_187k_30m::TABLE, 496_672, 0, 187_500, 0x05),
            (gfsk4_495k_187k_30m::TABLE, 495_182, 0, 187_500, 0x05),
            (gfsk4_495k0_187k_30m::TABLE, 495_000, 0, 187_500, 0x05),
            (gfsk4_498k_150k_30m::TABLE, 498_000, 0, 150_000, 0x05),
            (gfsk4_330k_124k_30m::TABLE, 330_000, 0, 123_750, 0x05),
        ];
        for (table, sps, osr_code, dev, mt_byte) in cases {
            let mut r = radio();
            block_on(r.load_table(table)).unwrap();
            let c = commands(&r);
            let mt = c
                .iter()
                .find(|r| r[..4] == [0x11, 0x20, 0x0C, 0x00])
                .unwrap();
            assert_eq!(mt[4], mt_byte);
            let osr = [10u32, 40, 20][osr_code as usize];
            let rate = (sps * osr).to_be_bytes();
            assert_eq!(&mt[7..10], &rate[1..]);
            assert_eq!(mt[10] >> 2, osr_code);
            let d = freq_dev(dev, 30_000_000, 8);
            assert_eq!(&mt[14..16], &[(d >> 16) as u8, (d >> 8) as u8]);
            let fd = c
                .iter()
                .find(|r| r[..4] == [0x11, 0x20, 0x01, 0x0C])
                .unwrap();
            assert_eq!(fd[4], d as u8, "{sps} sps / {dev} Hz");
        }
    }

    #[test]
    fn tx_filter_rows_write_nine_taps_and_scale_deviation() {
        // The BT 0.5 row is the chip's default; every row is monotonic
        // from the centre tap out.
        let (c, x2) = TxBt::Bt050.coefficients();
        assert_eq!(c, [0x67, 0x60, 0x4D, 0x36, 0x21, 0x11, 0x08, 0x03, 0x01]);
        assert!(!x2);
        for bt in [
            TxBt::Bt025,
            TxBt::Bt040,
            TxBt::Bt060,
            TxBt::Bt065,
            TxBt::Bt100,
        ] {
            let (c, _) = bt.coefficients();
            assert!(c.windows(2).all(|w| w[0] >= w[1]), "{bt:?}");
        }
        let mut r = radio();
        block_on(r.set_frequency(470_000_000)).unwrap();
        block_on(r.set_tx_filter_bt(TxBt::Bt040)).unwrap();
        block_on(r.set_deviation(187_500)).unwrap();
        block_on(r.set_tx_filter_bt(TxBt::Bt070)).unwrap();
        block_on(r.set_deviation(187_500)).unwrap();
        let c = commands(&r);
        assert_eq!(c[2][..4], [0x11, 0x20, 9, 0x0F]);
        assert_eq!(
            c[2][4..],
            [0x52, 0x4F, 0x45, 0x37, 0x28, 0x1A, 0x10, 0x09, 0x04]
        );
        let d = freq_dev(187_500, 30_000_000, 8);
        assert_eq!(&c[3][4..], &[(d >> 16) as u8, (d >> 8) as u8, d as u8]);
        let d2 = d * 2;
        assert_eq!(&c[5][4..], &[(d2 >> 16) as u8, (d2 >> 8) as u8, d2 as u8]);
    }

    #[test]
    fn direct_mode_gpio_and_source() {
        let mut r = radio();
        block_on(r.configure_direct_mode(&DirectMode {
            tx_data: 0,
            tx_clk: 1,
            rx_data: 2,
            rx_clk: 3,
            mod_type: ModType::Gfsk4,
        }))
        .unwrap();
        let c = commands(&r);
        assert_eq!(
            c[0],
            [
                cmd::GPIO_PIN_CFG,
                gpio::TX_DATA,
                gpio::TX_DATA_CLK,
                gpio::RX_DATA,
                gpio::RX_DATA_CLK,
                0,
                0,
                0
            ]
        );
        assert_eq!(c[1], [0x11, 0x20, 1, 0x00, 0x0D]);
        block_on(r.set_interrupts(ph::PACKET_RX | ph::CRC_ERROR, 0, chip::CMD_ERROR)).unwrap();
        let c = commands(&r);
        assert_eq!(c[2], [0x11, 0x01, 4, 0x00, 0x05, 0x18, 0x00, 0x08]);
    }
}
