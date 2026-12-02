// SPDX-License-Identifier: AGPL-3.0-or-later
#![no_std]
#![allow(async_fn_in_trait)]

//! [`Phy`] over the Si4463 driver in packet mode (plan A6, the fallback
//! to direct-mode streaming).  **Not yet run on hardware.**
//!
//! Every packet on air is exactly [`Si446xConfig::payload_max`] bytes:
//! a length byte, the frame, zero padding.  Fixed length keeps the
//! adapter independent of how the WDS table set up the packet handler's
//! fields (`START_TX.TX_LEN` / `START_RX.RX_LEN` give the length
//! explicitly) and gives every frame the same airtime, which is what a
//! slotted transport wants anyway.  The chip's CRC covers the packet;
//! a failed CRC comes back as `Ok` with `crc_ok == false`, as the SX1262
//! adapter does, so a receiver can count hits without leaving RX.
//!
//! The adapter borrows the driver so a board's `Resources` keeps owning
//! it, and `release` hands the borrow back for direct-mode experiments.

use embedded_hal::digital::OutputPin;
use embedded_hal_async::{delay::DelayNs, digital::Wait, spi::SpiDevice};
use osrf_phy_api::{
    CrcCaps, Dir, FecCaps, MetaCaps, Phy, PhyCaps, PhyError, PhyKind, RxMeta, SlotDesc, TxSlot,
};
use osrf_radio_si446x::{chip, ph, prop, Error, Setup, Si446x};

/// Longest frame `tx` accepts: the merged 129-byte FIFO less the length
/// byte.  A configuration may cap it lower with `payload_max`.
pub const PAYLOAD_MAX: u8 = (osrf_radio_si446x::FIFO_MERGED - 1) as u8;

static SLOTS: [SlotDesc; 1] = [SlotDesc {
    id: 0,
    bytes: PAYLOAD_MAX as u16,
    dir: Dir::Down,
}];

/// What every Si4463 offers in packet mode.  The power range is the
/// `PA_PWR_LVL` register's reach on a +20 dBm module, mapped by
/// [`Setup::level_for_dbm`]; both ends are *unverified*.
pub static CAPS: PhyCaps = PhyCaps {
    drops: osrf_phy_api::DropSchedule::NONE,
    kind: PhyKind::PacketRadio,
    slot_period_us: 0,
    tx_slots: &SLOTS,
    rx_slots: &SLOTS,
    fec: FecCaps::None,
    crc: CrcCaps::Internal,
    sync_tick: false,
    meta: MetaCaps {
        rssi: true,
        snr: false,
        antenna: false,
    },
    freq_min_khz: 142_000,
    freq_max_khz: 1_050_000,
    freq_step_khz: 1,
    tx_power_min_dbm: -20,
    tx_power_max_dbm: 20,
};

/// Link parameters: the chip [`Setup`] plus the packet size.
#[derive(Clone, Copy, Debug)]
pub struct Si446xConfig {
    pub setup: Setup,
    /// Bytes per packet on air, 2..=129; frames up to `payload_max − 1`.
    pub payload_max: u8,
}

impl Si446xConfig {
    /// The bring-up link on `Setup::BENCH_470`, 64-byte packets.
    pub const BENCH_470: Si446xConfig = Si446xConfig {
        setup: Setup::BENCH_470,
        payload_max: 64,
    };
    pub const BENCH_470_500K: Si446xConfig = Si446xConfig {
        setup: Setup::BENCH_470_500K,
        ..Self::BENCH_470
    };
    pub const DUAL_470: Si446xConfig = Si446xConfig {
        setup: Setup::DUAL_470,
        ..Self::BENCH_470
    };
    pub const NARROW_470: Si446xConfig = Si446xConfig {
        setup: Setup::NARROW_470,
        ..Self::BENCH_470
    };
}

pub struct Si446xPhy<'a, Spi, Sdn, Irq, Delay>
where
    Spi: SpiDevice,
    Sdn: OutputPin,
    Irq: Wait,
    Delay: DelayNs,
{
    radio: &'a mut Si446x<Spi, Sdn, Irq, Delay>,
    payload_max: u8,
    tx_period: u32,
    rx_period: u32,
    in_rx: bool,
    branch: u8,
    raw: [u8; osrf_radio_si446x::FIFO_MERGED],
}

fn map_err<E>(e: Error<E>) -> PhyError {
    match e {
        Error::PayloadTooLarge | Error::BufferTooSmall { .. } | Error::InvalidArgument => {
            PhyError::Frame
        }
        Error::WrongPart { .. }
        | Error::BadTable { .. }
        | Error::XoMismatch { .. }
        | Error::InvalidFrequency
        | Error::NoBand
        | Error::PatchRomMismatch { .. } => PhyError::Config,
        _ => PhyError::Io,
    }
}

impl<'a, Spi, Sdn, Irq, Delay> Si446xPhy<'a, Spi, Sdn, Irq, Delay>
where
    Spi: SpiDevice,
    Sdn: OutputPin,
    Irq: Wait,
    Delay: DelayNs,
{
    pub fn new(radio: &'a mut Si446x<Spi, Sdn, Irq, Delay>) -> Self {
        Si446xPhy {
            radio,
            payload_max: PAYLOAD_MAX + 1,
            tx_period: 0,
            rx_period: 0,
            in_rx: false,
            branch: 0,
            raw: [0; osrf_radio_si446x::FIFO_MERGED],
        }
    }
    /// Diversity branch id reported in `RxMeta::antenna`.
    pub fn with_branch(mut self, branch: u8) -> Self {
        self.branch = branch;
        self
    }
    pub fn branch(&self) -> u8 {
        self.branch
    }
    pub fn release(self) -> &'a mut Si446x<Spi, Sdn, Irq, Delay> {
        self.radio
    }
    /// Direct access; the chip is no longer assumed to be in RX afterwards.
    pub fn radio(&mut self) -> &mut Si446x<Spi, Sdn, Irq, Delay> {
        self.in_rx = false;
        self.radio
    }

    async fn apply(&mut self, cfg: &Si446xConfig) -> Result<(), Error<Sdn::Error>> {
        self.radio.apply(&cfg.setup).await?;
        self.radio.set_fifo_merged(true).await?;
        // Packet handler: WDS's standard-packet projects leave the field
        // layout and CRC to the host.  One field of `payload_max` bytes
        // (the same length START_TX / START_RX carry), whitened so the
        // zero padding keeps bit transitions, CRC-16 CCITT seeded with
        // ones over the field, checked on receive.  The field config is
        // read first: the table sets its 4-FSK bit there.
        let n = (cfg.payload_max as u16).to_be_bytes();
        self.radio
            .set_property(prop::PKT_CRC_CONFIG, &[0x80 | 0x05])
            .await?;
        let mut fc = [0u8; 1];
        self.radio
            .get_property(prop::PKT_FIELD_1_CONFIG, &mut fc)
            .await?;
        self.radio
            .set_property(
                prop::PKT_FIELD_1_LENGTH,
                &[n[0], n[1], fc[0] | 0x02, 0x80 | 0x20 | 0x08 | 0x02],
            )
            .await?;
        self.radio
            .set_interrupts(
                ph::PACKET_SENT | ph::PACKET_RX | ph::CRC_ERROR,
                0,
                chip::CMD_ERROR,
            )
            .await?;
        self.radio.get_int_status(true).await?;
        Ok(())
    }
}

impl<'a, Spi, Sdn, Irq, Delay> Phy for Si446xPhy<'a, Spi, Sdn, Irq, Delay>
where
    Spi: SpiDevice,
    Sdn: OutputPin,
    Irq: Wait,
    Delay: DelayNs,
{
    type Config = Si446xConfig;

    fn caps(&self) -> &PhyCaps {
        &CAPS
    }

    async fn configure(&mut self, cfg: &Si446xConfig) -> Result<(), PhyError> {
        if cfg.payload_max < 2 || cfg.payload_max as usize > osrf_radio_si446x::FIFO_MERGED {
            return Err(PhyError::Config);
        }
        if cfg.setup.frequency_hz / 1000 < CAPS.freq_min_khz
            || cfg.setup.frequency_hz / 1000 > CAPS.freq_max_khz
            || cfg.setup.tx_power_level > 0x7F
        {
            return Err(PhyError::Config);
        }
        self.payload_max = cfg.payload_max;
        self.in_rx = false;
        self.apply(cfg).await.map_err(map_err)
    }

    async fn set_frequency_khz(&mut self, khz: u32) -> Result<(), PhyError> {
        if khz < CAPS.freq_min_khz || khz > CAPS.freq_max_khz {
            return Err(PhyError::Config);
        }
        self.in_rx = false;
        self.radio.set_frequency(khz * 1000).await.map_err(map_err)
    }

    async fn set_tx_power_dbm(&mut self, dbm: i8) -> Result<(), PhyError> {
        if dbm < CAPS.tx_power_min_dbm || dbm > CAPS.tx_power_max_dbm {
            return Err(PhyError::Config);
        }
        self.in_rx = false;
        self.radio
            .set_tx_power(Setup::level_for_dbm(dbm))
            .await
            .map_err(map_err)
    }

    async fn next_tx_slot(&mut self) -> TxSlot {
        let p = self.tx_period;
        self.tx_period = self.tx_period.wrapping_add(1);
        TxSlot { slot: 0, period: p }
    }

    async fn tx(&mut self, slot: u8, bytes: &[u8]) -> Result<(), PhyError> {
        let n = self.payload_max as usize;
        if slot != 0 || bytes.is_empty() || bytes.len() >= n {
            return Err(PhyError::Frame);
        }
        self.in_rx = false;
        self.raw[0] = bytes.len() as u8;
        self.raw[1..1 + bytes.len()].copy_from_slice(bytes);
        self.raw[1 + bytes.len()..n].fill(0);
        // Split the borrow: the frame lives in `raw`, the driver in `radio`.
        let Si446xPhy { radio, raw, .. } = self;
        radio.tx(&raw[..n]).await.map_err(map_err)
    }

    async fn rx(&mut self, buf: &mut [u8]) -> Result<RxMeta, PhyError> {
        if !self.in_rx {
            self.radio
                .rx_start(self.payload_max as u16)
                .await
                .map_err(map_err)?;
            self.in_rx = true;
        }
        let period = self.rx_period;
        self.rx_period = self.rx_period.wrapping_add(1);
        let base = RxMeta {
            slot: 0,
            len: 0,
            period,
            rssi_dbm: None,
            snr_db: None,
            antenna: self.branch,
            crc_ok: true,
            sync_tick: false,
            partial_bits: 0,
        };
        self.radio.wait_irq().await.map_err(map_err)?;
        let Si446xPhy { radio, raw, .. } = self;
        match radio.read_packet(&mut raw[..]).await {
            Ok(pkt) => {
                let len = raw[0] as usize;
                if pkt.len < 1 || len > pkt.len - 1 {
                    // A packet that passed the CRC but carries a length
                    // outside the frame: not ours.
                    return Ok(RxMeta {
                        crc_ok: false,
                        rssi_dbm: Some(pkt.rssi_dbm),
                        ..base
                    });
                }
                let n = len.min(buf.len());
                buf[..n].copy_from_slice(&raw[1..1 + n]);
                Ok(RxMeta {
                    len: n,
                    rssi_dbm: Some(pkt.rssi_dbm),
                    ..base
                })
            }
            Err(Error::CrcError) => Ok(RxMeta {
                crc_ok: false,
                ..base
            }),
            Err(e) => {
                self.in_rx = false;
                Err(map_err(e))
            }
        }
    }

    async fn rssi_inst(&mut self) -> Result<i16, PhyError> {
        self.radio.rssi_inst().await.map_err(map_err)
    }

    fn max_frame_len(&self, slot: u8) -> usize {
        if slot == 0 {
            self.payload_max as usize - 1
        } else {
            0
        }
    }
}
