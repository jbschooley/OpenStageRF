// SPDX-License-Identifier: AGPL-3.0-or-later
//! The VisionCB's Microchip KSZ9031RN (U401) over MDIO: found by its ID, set to advertise
//! 100BASE-TX only (full and half duplex; no 1000BASE-T, no 10BASE-T), its link read back.
//!
//! Registers from the KSZ9031RNX data sheet (DS00002117): IEEE 0-9 (BMCR, BMSR, PHYID1/2, ANAR,
//! 1000BASE-T control), MMD access through 0x0D/0x0E, and 0x1F "PHY Control" (bit 6 1000, bit 5
//! 100, bit 4 10 Mb/s status, bit 3 duplex status).  The MMD write that centres the
//! auto-negotiation FLP burst timing (device 0, registers 4 = 0x0006 and 3 = 0x1A80) is Linux's
//! `ksz9031_center_flp_timing` (drivers/net/phy/micrel.c), applied there to every KSZ9031.  No
//! RGMII pad-skew writes: at 100 Mb/s the RGMII clock is 25 MHz and its timing margins are wide
//! (revisit for 1000 Mb/s).  The PHY address is set by straps (LED1/LED2/RX_CLK); the scan tries
//! 1-7 and then 0 (the KSZ9031's broadcast address).

use super::enet::Enet;

/// Microchip/Micrel OUI in PHYID1.
const OUI_HI: u16 = 0x0022;

pub struct Phy {
    pub addr: u8,
    /// PHYID1 << 16 | PHYID2 (KSZ9031: 0x0022_162x; KSZ9131: 0x0022_164x).
    pub id: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Link {
    pub up: bool,
    pub mbps: u32,
    pub full_duplex: bool,
    pub bmsr: u16,
    pub ctrl: u16,
}

pub fn find(enet: &mut Enet) -> Option<Phy> {
    for addr in [1u8, 2, 3, 4, 5, 6, 7, 0] {
        let Some(id1) = enet.mdio_read(addr, 2) else { continue };
        if id1 != OUI_HI {
            continue;
        }
        let id2 = enet.mdio_read(addr, 3)?;
        return Some(Phy { addr, id: (id1 as u32) << 16 | id2 as u32 });
    }
    None
}

fn mmd_write(enet: &mut Enet, phy: u8, dev: u16, reg: u16, value: u16) -> Option<()> {
    enet.mdio_write(phy, 0x0D, dev)?;
    enet.mdio_write(phy, 0x0E, reg)?;
    enet.mdio_write(phy, 0x0D, 0x4000 | dev)?;
    enet.mdio_write(phy, 0x0E, value)
}

/// Advertise 100BASE-TX full and half duplex only and restart auto-negotiation.
pub fn configure(enet: &mut Enet, phy: &Phy) -> Option<()> {
    let a = phy.addr;
    mmd_write(enet, a, 0, 4, 0x0006)?;
    mmd_write(enet, a, 0, 3, 0x1A80)?;
    // 1000BASE-T control: advertise neither 1000 full nor half
    enet.mdio_write(a, 9, 0x0000)?;
    // ANAR: 100BASE-TX FD (bit 8) and HD (bit 7), selector 802.3
    enet.mdio_write(a, 4, 0x0181)?;
    // BMCR: auto-negotiation on and restarted
    enet.mdio_write(a, 0, 0x1200)
}

/// The link now (BMSR read twice: its link bit latches low).
pub fn link(enet: &mut Enet, phy: &Phy) -> Option<Link> {
    let _ = enet.mdio_read(phy.addr, 1)?;
    let bmsr = enet.mdio_read(phy.addr, 1)?;
    let up = bmsr & (1 << 2) != 0;
    let ctrl = if up { enet.mdio_read(phy.addr, 0x1F)? } else { 0 };
    let mbps = if !up {
        0
    } else if ctrl & (1 << 6) != 0 {
        1000
    } else if ctrl & (1 << 5) != 0 {
        100
    } else if ctrl & (1 << 4) != 0 {
        10
    } else {
        0
    };
    Some(Link {
        up: up && mbps != 0,
        mbps,
        full_duplex: ctrl & (1 << 3) != 0,
        bmsr,
        ctrl,
    })
}
