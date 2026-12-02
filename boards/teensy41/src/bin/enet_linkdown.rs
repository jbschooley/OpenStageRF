// SPDX-License-Identifier: AGPL-3.0-or-later
//! L6 of `BRINGUP_PLAN.md`: Ethernet on the Teensy 4.1 up to "link down" (and
//! beyond, if a cable is plugged in).
//!
//! Brings up the RT1062 ENET MAC and the board's DP83825I PHY over RMII exactly
//! the way PJRC's public `teensy41_ethernet` bring-up does it (pads, straps,
//! reset/power GPIOs, the 50 MHz reference clock the MCU supplies to the PHY),
//! reads the PHY ID registers over MDIO, initialises the MAC with `imxrt-enet`
//! and runs a `smoltcp` interface at **192.168.7.2/24** that answers ARP and
//! ICMP echo.  Once a second it logs PHY link status and the MAC's error and
//! MIB counters over the USB CDC logger (polled from the main loop, the pattern
//! this board has proven).
//!
//! # What to expect with no cable
//!
//! ```text
//! MDIO scan: PHY at address 0: ID1=0x2000 ID2=0xa140 (DP83825I: OUI 0x080028, model 0x14, rev 0)
//! link DOWN | BMSR=0x.... PHYSTS=0x.... | rx_frames=0 tx_frames=0 rx_crc=0 | EIR=0x00000000 errors=none
//! ```
//! every second, `MAC enabled` once, no `EIR errors`.  Plug in a cable and the
//! line changes to `link UP 100M full` and `ping 192.168.7.2` from a host on
//! 192.168.7.x should be answered (`tx_frames` climbs).
//!
//! # Verified vs assumed (2026-09-17)
//!
//! Verified from sources on disk or fetched this session:
//! - Pad map, pad settings, strap pulls, PHY reset/power GPIOs, IOMUXC daisy
//!   values, PLL6 sequence and GPR1 bits: PJRC's `teensy41_ethernet.ino`
//!   (github PaulStoffregen/teensy41_ethernet) and `imxrt.h` from
//!   PaulStoffregen/cores.  PHY reset = GPIO_B0_14, PHY power = GPIO_B0_15,
//!   RMII on GPIO_B1_04..11 (ALT3; B1_10 = ENET_REF_CLK ALT6+SION), MDC =
//!   GPIO_B1_14 ALT0, MDIO = GPIO_B1_15 ALT0.  These pads are not on the Teensy
//!   4.1 headers (not in `teensy4-pins`), so they are fabricated from the
//!   `imxrt-iomuxc` pad types here.
//! - CCGR1[CG5] gates ENET (`CCM_CCGR1_ENET` in `imxrt.h`); PLL6 = the ENET PLL
//!   with `DIV_SELECT=1` giving the 50 MHz `ENET_REF_CLK` (PJRC expects
//!   `PLL_ENET == 0x8020_2001` afterwards; logged here); `GPR1[ENET1_TX_CLK_DIR]=1`
//!   drives that clock out of the pad, `ENET1_CLK_SEL=0`.
//! - DP83825I `PHYIDR1 = 0x2000`, `PHYIDR2 = 0xA140` (TI SNLS638C datasheet
//!   sections 7.3/7.4, fetched); reset pulse >= 25 us, reset-to-SMI-ready 2 ms,
//!   power-up-to-SMI-ready 50 ms (datasheet timing tables); RCSR bit 7 =
//!   RMII reference clock select, PHYSTS bit 0 link / 1 speed (1 = 10 Mb/s) /
//!   2 duplex (1 = full); PhyAdd[1:0] strapped on RX_D0 / CRS_DV (datasheet
//!   table 6-9), pulled down by the pad config => address 0.
//! - `imxrt-enet` 0.1.0 neither configures clocks/pins/PHY nor sets `EIMR`
//!   (interrupts stay masked; error bits are polled here), places descriptor
//!   rings and buffers in the `static`s the caller allocates; the bsp links
//!   `.data`/`.bss` into DTCM (`teensy4-bsp` build.rs) and neither `imxrt-rt`
//!   nor the bsp enables the D-cache, so the rings are uncached and coherent
//!   with the MAC's DMA.  PJRC's example keeps its rings in DTCM statics too.
//!
//! Assumed (not verified against the RT1060 RM, which is not on disk):
//! - ENET's MDIO/module clock is IPG (`board::IPG_FREQUENCY`, 150 MHz); the
//!   `MSCR` divider is derived from it for a 2.5 MHz MDC (PJRC hard-codes
//!   `MII_SPEED(9)`, a faster MDC, and says 12 also works).
//! - PJRC's `RCSR = 0x0081` (50 MHz clock select + default elasticity buffer)
//!   and `LEDCR = 0x0280` are copied as-is.
//! - The MAC is enabled for 100 Mb/s full duplex before the link exists; a
//!   link that negotiates 10 Mb/s or half duplex is logged as a warning, not
//!   reconfigured (disabling the MAC resets its ring pointers under the driver).
//!
//! Status: builds for `thumbv7em-none-eabihf`; NOT flashed or run on hardware.

#![no_std]
#![no_main]

use teensy4_bsp as bsp;
use teensy4_panic as _;

use bsp::board;
use bsp::hal;
use bsp::hal::iomuxc;
use bsp::hal::pit::Channel;
use bsp::ral;

use imxrt_enet::{Duplex, Enet, MiimRead, MiimWrite, ReceiveBuffers, TransmitBuffers};
use smoltcp::iface::{Config, Interface, SocketSet, SocketStorage};
use smoltcp::time::Instant;
use smoltcp::wire::{EthernetAddress, IpAddress, IpCidr};
use static_cell::ConstStaticCell;

// --- configuration ----------------------------------------------------------------------

/// Locally administered MAC (bit 1 of the first octet set).
const MAC: [u8; 6] = [0x02, 0x4E, 0x9E, 0x54, 0x34, 0x31];
const IP: (u8, u8, u8, u8) = (192, 168, 7, 2);
const PREFIX_LEN: u8 = 24;

/// Frames in flight per direction (1536 bytes each, in DTCM).
const RX_FRAMES: usize = 4;
const TX_FRAMES: usize = 4;
static RX_BUFFERS: ConstStaticCell<ReceiveBuffers<RX_FRAMES>> =
    ConstStaticCell::new(ReceiveBuffers::new());
static TX_BUFFERS: ConstStaticCell<TransmitBuffers<TX_FRAMES>> =
    ConstStaticCell::new(TransmitBuffers::new());

/// ENET module / MDIO clock: IPG (assumed, see the module docs).
const ENET_MODULE_CLK_HZ: u32 = board::IPG_FREQUENCY;

/// Expected PHY identity (TI SNLS638C, sections 7.3 and 7.4).
const DP83825I_ID1: u16 = 0x2000;
const DP83825I_ID2: u16 = 0xA140;
/// `PHYIDR2[3:0]` is the silicon revision: compare the rest.
const ID2_REVISION_MASK: u16 = 0x000F;

// DP83825I registers (datasheet table 7-1).
const PHY_BMCR: u8 = 0x00;
const PHY_BMSR: u8 = 0x01;
const PHY_ID1: u8 = 0x02;
const PHY_ID2: u8 = 0x03;
const PHY_ANAR: u8 = 0x04;
const PHY_ANLPAR: u8 = 0x05;
const PHY_PHYSTS: u8 = 0x10;
const PHY_RCSR: u8 = 0x17;
const PHY_LEDCR: u8 = 0x18;
const PHY_PHYCR: u8 = 0x19;
const BMSR_LINK: u16 = 1 << 2;
const BMSR_AN_COMPLETE: u16 = 1 << 5;
const PHYSTS_LINK: u16 = 1 << 0;
const PHYSTS_10M: u16 = 1 << 1;
const PHYSTS_FULL: u16 = 1 << 2;
/// PHYSTS bit 14 = MDI/MDIX_Mode status (1 = pairs swapped).  With no link
/// partner, auto-MDIX keeps alternating the pair assignment, so the register
/// toggles between 0x4002 and 0x0002 (seen on hardware 2026-09-17); bit 1
/// (speed status = 10M) is meaningless while there is no link.  Not an error.
#[allow(dead_code)]
const PHYSTS_MDIX_SWAPPED: u16 = 1 << 14;
/// PJRC's values: link LED active high on LED_0; 50 MHz RMII reference clock in.
const LEDCR_PJRC: u16 = 0x0280;
/// Bit 7 = RMII_Clock_Select (1 = 50 MHz reference in), bits 1:0 = receive
/// elasticity buffer (default 01).  Reads back as 0x00A1 on hardware
/// (2026-09-17): bit 5 is a reserved read-only bit whose reset value is 1
/// (RCSR reset value is 0x0061; datasheet table 7-26 lists bits 6 and 5 as
/// "RESERVED R"), so the extra bit is not a write failure.
const RCSR_PJRC: u16 = 0x0081;

/// ENET EIR error bits (write-1-to-clear), from `imxrt.h`.
const EIR_BABR: u32 = 1 << 30;
const EIR_BABT: u32 = 1 << 29;
const EIR_EBERR: u32 = 1 << 22;
const EIR_LC: u32 = 1 << 21;
const EIR_RL: u32 = 1 << 20;
const EIR_UN: u32 = 1 << 19;
const EIR_PLR: u32 = 1 << 18;
const EIR_ERRORS: u32 = EIR_BABR | EIR_BABT | EIR_EBERR | EIR_LC | EIR_RL | EIR_UN | EIR_PLR;

// --- a microsecond clock for smoltcp (GPT1 on PERCLK = 1 MHz, extended to 64 bits) ------

const _: () = assert!(board::PERCLK_FREQUENCY == 1_000_000);

struct Clock {
    gpt: hal::gpt::Gpt,
    last: u32,
    high: u64,
}

impl Clock {
    fn new(mut gpt: hal::gpt::Gpt) -> Self {
        gpt.set_clock_source(hal::gpt::ClockSource::PeripheralClock);
        gpt.set_divider(1);
        gpt.set_mode(hal::gpt::Mode::FreeRunning);
        gpt.set_reset_on_enable(true);
        gpt.enable();
        Clock {
            gpt,
            last: 0,
            high: 0,
        }
    }
    /// Microseconds since boot; call at least once per 71 minutes.
    fn now_us(&mut self) -> u64 {
        let c = self.gpt.count();
        if c < self.last {
            self.high += 1 << 32;
        }
        self.last = c;
        self.high | c as u64
    }
    fn instant(&mut self) -> Instant {
        Instant::from_micros(self.now_us() as i64)
    }
}

/// Poll the USB logger for a while so the frames just logged go out before
/// the next lines are queued (imxrt-log's ring is 1 KB; a burst of lines
/// without polling overflows it and the early ones are lost).
fn log_flush(poller: &mut imxrt_log::Poller) {
    for _ in 0..40_000u32 {
        poller.poll();
    }
}

/// Busy-wait `ms` on PIT channel 1 while keeping the USB logger polled.
fn delay_ms(pit: &mut hal::pit::Pit, poller: &mut imxrt_log::Poller, ms: u32) {
    pit.set_load_timer_value(Channel::Chan1, board::PERCLK_FREQUENCY / 1_000 * ms);
    pit.enable(Channel::Chan1);
    while !pit.is_elapsed(Channel::Chan1) {
        poller.poll();
    }
    pit.clear_elapsed(Channel::Chan1);
    pit.disable(Channel::Chan1);
}

// --- clocks and pads (PJRC's sequence) -----------------------------------------------------

/// ENET clock gate, the ENET PLL (PLL6) at 50 MHz reference, and the GPR1 routing.
fn setup_enet_clocks(
    ccm: &mut ral::ccm::CCM,
    ccm_analog: &mut ral::ccm_analog::CCM_ANALOG,
    gpr: &mut ral::iomuxc_gpr::IOMUXC_GPR,
) -> (u32, u32) {
    // CCGR1[CG5] = ENET (imxrt.h: CCM_CCGR1_ENET at bits 10-11).
    ral::modify_reg!(ral::ccm, ccm, CCGR1, CG5: 0b11);
    // PLL6: power up, bypass while configuring, ENET_25M_REF on, DIV_SELECT=1 => 50 MHz.
    ral::write_reg!(ral::ccm_analog, ccm_analog, PLL_ENET_CLR,
        POWERDOWN: 1, BYPASS: 1, DIV_SELECT: 0b11, ENET2_DIV_SELECT: 0b11);
    ral::write_reg!(ral::ccm_analog, ccm_analog, PLL_ENET_SET,
        ENABLE: 1, BYPASS: 1, ENET_25M_REF_EN: 1, DIV_SELECT: 1);
    while ral::read_reg!(ral::ccm_analog, ccm_analog, PLL_ENET, LOCK == 0) {}
    ral::write_reg!(ral::ccm_analog, ccm_analog, PLL_ENET_CLR, BYPASS: 1);
    let pll_enet = ral::read_reg!(ral::ccm_analog, ccm_analog, PLL_ENET);
    // ENET1 reference clock from the PLL, driven out of the ENET_REF_CLK pad; ipg clock gated normally.
    ral::modify_reg!(ral::iomuxc_gpr, gpr, GPR1,
        ENET1_CLK_SEL: 0, ENET1_TX_CLK_DIR: 1, ENET_IPG_CLK_S_EN: 0);
    let gpr1 = ral::read_reg!(ral::iomuxc_gpr, gpr, GPR1);
    (pll_enet, gpr1)
}

/// PJRC's pad settings, decoded: 0x30E9 / 0xB0E9 / 0x0031.
const RMII_PAD_INPUT_PULLDOWN: iomuxc::Config = iomuxc::Config::zero()
    .set_slew_rate(iomuxc::SlewRate::Fast)
    .set_drive_strength(iomuxc::DriveStrength::R0_5)
    .set_speed(iomuxc::Speed::Max)
    .set_pull_keeper(Some(iomuxc::PullKeeper::Pulldown100k));
const RMII_PAD_INPUT_PULLUP: iomuxc::Config = iomuxc::Config::zero()
    .set_slew_rate(iomuxc::SlewRate::Fast)
    .set_drive_strength(iomuxc::DriveStrength::R0_5)
    .set_speed(iomuxc::Speed::Max)
    .set_pull_keeper(Some(iomuxc::PullKeeper::Pullup100k));
const RMII_PAD_CLOCK: iomuxc::Config = iomuxc::Config::zero()
    .set_slew_rate(iomuxc::SlewRate::Fast)
    .set_drive_strength(iomuxc::DriveStrength::R0_6)
    .set_speed(iomuxc::Speed::Low);

/// The RMII, MDC/MDIO pads and their IOMUXC input selects.  The pull settings
/// double as the PHY's straps while it is in reset: PhyAdd[1:0] = 00,
/// RMII follower (clock in), auto-MDIX on.
fn setup_rmii_pads() {
    use iomuxc::pads::gpio_b1::*;
    // SAFETY: these pads are not part of the Teensy 4.1 pin set the bsp hands
    // out (they are wired to the on-board PHY only), so nothing else owns them.
    let (mut rxd0, mut rxd1, mut crs_dv, mut txd0, mut txd1, mut txen, mut refclk, mut rxer) = unsafe {
        (
            GPIO_B1_04::new(),
            GPIO_B1_05::new(),
            GPIO_B1_06::new(),
            GPIO_B1_07::new(),
            GPIO_B1_08::new(),
            GPIO_B1_09::new(),
            GPIO_B1_10::new(),
            GPIO_B1_11::new(),
        )
    };
    let (mut mdc, mut mdio) = unsafe { (GPIO_B1_14::new(), GPIO_B1_15::new()) };
    iomuxc::configure(&mut rxd0, RMII_PAD_INPUT_PULLDOWN); // PhyAdd[0] = 0
    iomuxc::configure(&mut crs_dv, RMII_PAD_INPUT_PULLDOWN); // PhyAdd[1] = 0
    iomuxc::configure(&mut rxd1, RMII_PAD_INPUT_PULLUP); // RMII follower (50 MHz in)
    iomuxc::configure(&mut rxer, RMII_PAD_INPUT_PULLDOWN); // auto-MDIX enable
    iomuxc::configure(&mut txd0, RMII_PAD_INPUT_PULLUP);
    iomuxc::configure(&mut txd1, RMII_PAD_INPUT_PULLUP);
    iomuxc::configure(&mut txen, RMII_PAD_INPUT_PULLUP);
    iomuxc::configure(&mut refclk, RMII_PAD_CLOCK);
    iomuxc::alternate(&mut rxd1, 3); // ENET_RX_DATA01
    iomuxc::alternate(&mut rxd0, 3); // ENET_RX_DATA00
    iomuxc::alternate(&mut refclk, 6); // ENET_REF_CLK
    iomuxc::set_sion(&mut refclk);
    iomuxc::alternate(&mut rxer, 3); // ENET_RX_ER
    iomuxc::alternate(&mut crs_dv, 3); // ENET_RX_EN
    iomuxc::alternate(&mut txen, 3); // ENET_TX_EN
    iomuxc::alternate(&mut txd0, 3); // ENET_TX_DATA00
    iomuxc::alternate(&mut txd1, 3); // ENET_TX_DATA01
    iomuxc::alternate(&mut mdio, 0); // ENET_MDIO
    iomuxc::alternate(&mut mdc, 0); // ENET_MDC
    // Input daisy chains (PJRC's values, RM "pg 791-795").
    // SAFETY: the bsp consumed its IOMUXC handle when it built the pin set; only
    // the ENET select-input registers are written here, once, before the MAC runs.
    let iomuxc_regs = unsafe { ral::iomuxc::IOMUXC::instance() };
    ral::write_reg!(ral::iomuxc, iomuxc_regs, ENET_MDIO_SELECT_INPUT, 2); // GPIO_B1_15 ALT0
    ral::write_reg!(ral::iomuxc, iomuxc_regs, ENET0_RXDATA_SELECT_INPUT, 1); // GPIO_B1_04 ALT3
    ral::write_reg!(ral::iomuxc, iomuxc_regs, ENET1_RXDATA_SELECT_INPUT, 1); // GPIO_B1_05 ALT3
    ral::write_reg!(ral::iomuxc, iomuxc_regs, ENET_RXEN_SELECT_INPUT, 1); // GPIO_B1_06 ALT3
    ral::write_reg!(ral::iomuxc, iomuxc_regs, ENET_RXERR_SELECT_INPUT, 1); // GPIO_B1_11 ALT3
    ral::write_reg!(ral::iomuxc, iomuxc_regs, ENET_IPG_CLK_RMII_SELECT_INPUT, 1); // GPIO_B1_10 ALT6
    // The pad handles are plain tokens; forgetting them keeps the mux as set.
    core::mem::forget((rxd0, rxd1, crs_dv, txd0, txd1, txen, refclk, rxer, mdc, mdio));
}

// --- PHY over MDIO ----------------------------------------------------------------------

fn phy_read(enet: &mut Enet, addr: u8, reg: u8) -> u16 {
    MiimRead::read(enet, addr, reg).ok().unwrap_or(0xFFFF)
}

fn phy_write(enet: &mut Enet, addr: u8, reg: u8, value: u16) {
    let _ = MiimWrite::write(enet, addr, reg, value);
}

/// First address whose ID registers are neither all-ones (no device) nor zero.
fn scan_phy(enet: &mut Enet) -> Option<(u8, u16, u16)> {
    (0u8..32).find_map(|addr| {
        let id1 = phy_read(enet, addr, PHY_ID1);
        let id2 = phy_read(enet, addr, PHY_ID2);
        (id1 != 0xFFFF && id2 != 0xFFFF && (id1 != 0 || id2 != 0)).then_some((addr, id1, id2))
    })
}

/// Raw ENET registers, read-only plus EIR write-1-to-clear for the error bits.
fn enet_regs() -> ral::enet::ENET1 {
    // SAFETY: a pointer to ENET1's registers.  The driver owns the block; this
    // handle only reads status/MIB registers and clears EIR error flags, which
    // the driver never relies on.
    unsafe { ral::enet::ENET1::instance() }
}

#[bsp::rt::entry]
fn main() -> ! {
    let board::Resources {
        pins,
        mut gpio2,
        mut pit,
        gpt1,
        usb,
        mut ccm,
        mut ccm_analog,
        mut iomuxc_gpr,
        ..
    } = board::t41(board::instances());
    let led = board::led(&mut gpio2, pins.p13);

    let mut poller = imxrt_log::defmt::usbd(usb, imxrt_log::Interrupts::Disabled)
        .ok()
        .expect("USB logger initialised once");

    // Give the host 2 s to enumerate the CDC port and open it before the first lines.
    pit.set_interrupt_enable(Channel::Chan1, false);
    delay_ms(&mut pit, &mut poller, 2000);

    defmt::info!(
        "OpenStageRF enet_linkdown -- Teensy 4.1 / i.MX RT1062 ENET + DP83825I (RMII), MAC {=[u8; 6]:#04x}, IP {=u8}.{=u8}.{=u8}.{=u8}/{=u8}",
        MAC,
        IP.0,
        IP.1,
        IP.2,
        IP.3,
        PREFIX_LEN
    );
    log_flush(&mut poller);

    // PHY power (GPIO_B0_15) on, reset (GPIO_B0_14) held low while the pads/straps are set.
    // SAFETY: the two PHY control pads are not in the Teensy 4.1 pin set; nothing else owns them.
    let (phy_reset_pad, phy_power_pad) = unsafe {
        (
            iomuxc::pads::gpio_b0::GPIO_B0_14::new(),
            iomuxc::pads::gpio_b0::GPIO_B0_15::new(),
        )
    };
    let phy_reset = gpio2.output(phy_reset_pad).ok().expect("GPIO_B0_14 is a GPIO2 pad");
    let phy_power = gpio2.output(phy_power_pad).ok().expect("GPIO_B0_15 is a GPIO2 pad");
    phy_reset.clear();
    phy_power.set();

    let (pll_enet, gpr1) = setup_enet_clocks(&mut ccm, &mut ccm_analog, &mut iomuxc_gpr);
    defmt::info!(
        "clocks: CCGR1 ENET gate on, PLL_ENET={=u32:#010x} (PJRC expects 0x80202001), GPR1={=u32:#010x}, ENET module clock {=u32} Hz (assumed IPG)",
        pll_enet,
        gpr1,
        ENET_MODULE_CLK_HZ
    );
    log_flush(&mut poller);
    setup_rmii_pads();
    // Datasheet: power-up to SMI ready 50 ms; reset pulse >= 25 us; reset to SMI ready 2 ms.
    delay_ms(&mut pit, &mut poller, 60);
    phy_reset.set();
    delay_ms(&mut pit, &mut poller, 5);
    defmt::info!("PHY: power on (B0_15), reset released (B0_14), straps: PhyAdd=0, RMII follower, auto-MDIX");
    log_flush(&mut poller);

    // The MAC: resets the block, programs rings/MDC/MAC address, leaves ETHEREN off.
    // SAFETY: the bsp does not hand out ENET1; this is its only owner.
    let enet1 = unsafe { ral::enet::ENET1::instance() };
    let mut enet = Enet::new(
        enet1,
        TX_BUFFERS.take().take(),
        RX_BUFFERS.take().take(),
        ENET_MODULE_CLK_HZ,
        &MAC,
    );
    enet.enable_rmii_mode(true);
    enet.set_duplex(Duplex::Full);
    enet.enable_mib(true);
    enet.clear_mib();

    // Identify the PHY.
    let phy_addr = match scan_phy(&mut enet) {
        Some((addr, id1, id2)) => {
            let ok = id1 == DP83825I_ID1 && (id2 & !ID2_REVISION_MASK) == (DP83825I_ID2 & !ID2_REVISION_MASK);
            defmt::info!(
                "MDIO scan: PHY at address {=u8}: ID1={=u16:#06x} ID2={=u16:#06x} (expected DP83825I {=u16:#06x}/{=u16:#06x}: OUI 0x080028, model {=u16:#x}, rev {=u16}) -> {=str}",
                addr,
                id1,
                id2,
                DP83825I_ID1,
                DP83825I_ID2,
                (id2 >> 4) & 0x3F,
                id2 & ID2_REVISION_MASK,
                if ok { "MATCH" } else { "MISMATCH" }
            );
            log_flush(&mut poller);
            addr
        }
        None => {
            defmt::error!("MDIO scan: no PHY answered at any address (reads 0xFFFF/0): check PLL_ENET/GPR1/pads/reset");
            log_flush(&mut poller);
            0
        }
    };

    // PJRC's PHY configuration: link LED on LED_0, 50 MHz reference clock input.
    phy_write(&mut enet, phy_addr, PHY_LEDCR, LEDCR_PJRC);
    phy_write(&mut enet, phy_addr, PHY_RCSR, RCSR_PJRC);
    defmt::info!(
        "PHY regs: BMCR={=u16:#06x} BMSR={=u16:#06x} ANAR={=u16:#06x} PHYSTS={=u16:#06x} RCSR={=u16:#06x} (wrote {=u16:#06x}) LEDCR={=u16:#06x} (wrote {=u16:#06x}) PHYCR={=u16:#06x}",
        phy_read(&mut enet, phy_addr, PHY_BMCR),
        phy_read(&mut enet, phy_addr, PHY_BMSR),
        phy_read(&mut enet, phy_addr, PHY_ANAR),
        phy_read(&mut enet, phy_addr, PHY_PHYSTS),
        phy_read(&mut enet, phy_addr, PHY_RCSR),
        RCSR_PJRC,
        phy_read(&mut enet, phy_addr, PHY_LEDCR),
        LEDCR_PJRC,
        phy_read(&mut enet, phy_addr, PHY_PHYCR)
    );
    log_flush(&mut poller);

    enet.enable_mac(true);
    {
        let r = enet_regs();
        defmt::info!(
            "MAC enabled: ECR={=u32:#010x} RCR={=u32:#010x} TCR={=u32:#010x} MSCR={=u32:#010x} PALR={=u32:#010x} PAUR={=u32:#010x} MRBR={=u32} RDSR={=u32:#010x} TDSR={=u32:#010x} RDAR={=u32:#x} EIMR={=u32:#x}",
            ral::read_reg!(ral::enet, r, ECR),
            ral::read_reg!(ral::enet, r, RCR),
            ral::read_reg!(ral::enet, r, TCR),
            ral::read_reg!(ral::enet, r, MSCR),
            ral::read_reg!(ral::enet, r, PALR),
            ral::read_reg!(ral::enet, r, PAUR),
            ral::read_reg!(ral::enet, r, MRBR),
            ral::read_reg!(ral::enet, r, RDSR),
            ral::read_reg!(ral::enet, r, TDSR),
            ral::read_reg!(ral::enet, r, RDAR),
            ral::read_reg!(ral::enet, r, EIMR)
        );
    }
    log_flush(&mut poller);

    // smoltcp: one interface, no sockets; ARP and ICMP echo are answered by the interface itself.
    let mut clock = Clock::new(gpt1);
    let mut config = Config::new(EthernetAddress(MAC).into());
    config.random_seed = 0x5445_4E53_5934_3121;
    let mut iface = Interface::new(config, &mut enet, clock.instant());
    iface.update_ip_addrs(|addrs| {
        addrs
            .push(IpCidr::new(IpAddress::v4(IP.0, IP.1, IP.2, IP.3), PREFIX_LEN))
            .expect("one address fits");
    });
    let mut socket_storage: [SocketStorage; 1] = [SocketStorage::EMPTY];
    let mut sockets = SocketSet::new(&mut socket_storage[..]);
    defmt::info!("smoltcp interface up: answers ARP + ICMP echo at {=u8}.{=u8}.{=u8}.{=u8}", IP.0, IP.1, IP.2, IP.3);
    log_flush(&mut poller);

    let mut last_report = clock.now_us();
    let mut link_was_up = false;
    let mut second: u32 = 0;
    loop {
        poller.poll();
        let now = clock.instant();
        let _ = iface.poll(now, &mut enet, &mut sockets);

        let t = clock.now_us();
        if t.wrapping_sub(last_report) < 1_000_000 {
            continue;
        }
        last_report = t;
        second += 1;

        // BMSR's link bit is latched low: read twice for the current state.
        let _ = phy_read(&mut enet, phy_addr, PHY_BMSR);
        let bmsr = phy_read(&mut enet, phy_addr, PHY_BMSR);
        let physts = phy_read(&mut enet, phy_addr, PHY_PHYSTS);
        let link_up = bmsr & BMSR_LINK != 0 && physts & PHYSTS_LINK != 0;
        let speed_10m = physts & PHYSTS_10M != 0;
        let full = physts & PHYSTS_FULL != 0;
        if link_up != link_was_up {
            if link_up {
                defmt::info!(
                    "LINK UP: {=str} {=str} duplex, auto-neg {=str}, ANLPAR={=u16:#06x}",
                    if speed_10m { "10M" } else { "100M" },
                    if full { "full" } else { "half" },
                    if bmsr & BMSR_AN_COMPLETE != 0 { "complete" } else { "incomplete" },
                    phy_read(&mut enet, phy_addr, PHY_ANLPAR)
                );
                if speed_10m || !full {
                    defmt::warn!("MAC is configured for 100M full duplex; this link needs a MAC reconfiguration this binary does not do");
                }
            } else {
                defmt::info!("LINK DOWN");
            }
            link_was_up = link_up;
        }

        let r = enet_regs();
        let eir = ral::read_reg!(ral::enet, r, EIR);
        let errors = eir & EIR_ERRORS;
        if errors != 0 {
            ral::write_reg!(ral::enet, r, EIR, errors);
        }
        let rx_frames = ral::read_reg!(ral::enet, r, RMON_R_PACKETS);
        let tx_frames = ral::read_reg!(ral::enet, r, RMON_T_PACKETS);
        let rx_ok = ral::read_reg!(ral::enet, r, IEEE_R_FRAME_OK);
        let rx_crc = ral::read_reg!(ral::enet, r, IEEE_R_CRC);
        let rx_align = ral::read_reg!(ral::enet, r, IEEE_R_ALIGN);
        let rx_drop = ral::read_reg!(ral::enet, r, IEEE_R_DROP);
        let rdar = ral::read_reg!(ral::enet, r, RDAR);
        defmt::info!(
            "#{=u32} link {=str} | BMSR={=u16:#06x} PHYSTS={=u16:#06x} | rx_frames={=u32} rx_ok={=u32} tx_frames={=u32} rx_crc={=u32} rx_align={=u32} rx_drop={=u32} | EIR={=u32:#010x} errors={=u32:#x} RDAR={=u32:#x}",
            second,
            if link_up { "UP" } else { "DOWN" },
            bmsr,
            physts,
            rx_frames,
            rx_ok,
            tx_frames,
            rx_crc,
            rx_align,
            rx_drop,
            eir,
            errors,
            rdar
        );
        if errors & EIR_EBERR != 0 {
            defmt::error!("EIR EBERR: ENET bus error (descriptor/buffer memory not reachable by the MAC's DMA?)");
        }
        if link_up {
            led.toggle();
        } else {
            led.clear();
        }
    }
}
