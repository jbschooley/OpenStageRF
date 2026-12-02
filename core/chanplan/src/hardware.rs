// SPDX-License-Identifier: AGPL-3.0-or-later
//! Built-in platforms (our own hardware, as clocks) and the rigs they make up
//! (`docs/rf/channel_plan.md` §6).
//!
//! Every clock below is [`Basis::Computed`]: its frequency is read from the clock setup in the
//! firmware or from the hardware documents, and its lines are arithmetic.  Measured lines are
//! data in `channel_plans/spurs/<platform>.csv`, added by the host tool.
//!
//! Policies (`docs/rf/channel_plan.md` §6.2):
//!
//! * [`Policy::Exclude`]: a clock that reaches a pin or a board trace and runs all the time in the
//!   rig's images (crystals, audio MCLK and BCLK, flash SCK, USB HS, RMII reference).  Its lines
//!   are where the bench saw them (Teensy SAI1, 2026-10-14) and where a receiver hears them.
//! * [`Policy::Flag`]: a clock that stays inside a chip (core, bus and PLL clocks) or reaches a
//!   pin only in some builds (a display's SPI).  Supply noise at those rates is real but is not a
//!   pin's harmonic series; the channel stays and is marked.
//! * [`Policy::Off`]: lines closer together than any carrier (LRCLK, the radio's ~1 MHz data
//!   clock), so a plan cannot avoid them, or clocks that only toggle in short bursts (SPI to the
//!   radio, I2C, UART) or only in bench binaries.  Kept here with the reason.
//!
//! Tolerances: crystals 50 ppm unless a part is named (assumed, as in `osrf-clock-plan`), trimmed
//! audio clocks 100 ppm (the crystal plus the DAC/air trim), USB HS 500 ppm (USB 2.0 §7.1.11).

use crate::spur::{Basis, Clock, HwSet, Platform, Policy};
use crate::MHZ;

const fn clock(
    name: &'static str,
    hz: i64,
    tol_ppm: u32,
    policy: Policy,
    source: &'static str,
) -> Clock<'static> {
    Clock {
        name,
        hz,
        tol_ppm,
        policy,
        basis: Basis::Computed,
        source,
    }
}

/// Teensy 4.1 (i.MX RT1062) running `profiles/teensy41_audio_app`, rack or pack: the same SAI1
/// clocks either way (the rack's SAI1 receives, the pack's transmits; a `tone` rack starts no
/// SAI1, which this table does not model: it keeps the lines).
pub const TEENSY41_CLOCKS: [Clock<'static>; 14] = [
    clock(
        "SAI1 BCLK 3.072 MHz",
        3_072_000,
        100,
        Policy::Exclude,
        "64 fs at 48 kHz on pin 21: sai_in.rs RCR2 DIV 1, sai_out.rs TCR2 DIV 1; trimmed with \
         MCLK (100 ppm); lines seen 2026-10-14 at x152/153/156 (channel_plans/spurs)",
    ),
    clock(
        "SAI1 MCLK 12.288 MHz",
        12_288_000,
        100,
        Policy::Exclude,
        "PLL4 688.128 MHz / 56 on pin 23: sai_in.rs SAI1_PRED 4, SAI1_PODF 14; live PLL4 trim; \
         not driven on a studio-ADC rack with OSRF_CLK_PAD low/min (kept: the default drives it)",
    ),
    clock(
        "24 MHz crystal",
        24_000_000,
        50,
        Policy::Exclude,
        "XTALI/XTALO, i.MX RT1060 data sheet table 3; 50 ppm assumed",
    ),
    clock(
        "USB HS 480 Mb/s",
        480_000_000,
        500,
        Policy::Exclude,
        "D+/D- while a host is attached (imxrt-log, high speed); USB 2.0 7.1.11 +-500 ppm",
    ),
    clock(
        "core 600 MHz",
        600_000_000,
        50,
        Policy::Flag,
        "ARM core and AHB, on chip only",
    ),
    clock(
        "IPG 150 MHz",
        150_000_000,
        50,
        Policy::Flag,
        "IPG bus clock, on chip only",
    ),
    clock(
        "FlexIO1 root 60 MHz",
        60_000_000,
        50,
        Policy::Flag,
        "PLL3 480 / 2 / 4 (main.rs FLEXIO_PRED 2, FLEXIO_PODF 4), on chip only",
    ),
    clock(
        "SAI1 LRCLK 48 kHz",
        48_000,
        100,
        Policy::Off,
        "pin 20; lines every 48 kHz, closer than any carrier: not plannable",
    ),
    clock(
        "radio DCLK ~990 kHz",
        990_000,
        100,
        Policy::Off,
        "the Si4463's data clock into FlexIO (rack TX, pack RX); lines closer than the carrier: \
         not plannable",
    ),
    clock(
        "LPSPI 4 MHz",
        4_000_000,
        50,
        Policy::Off,
        "radio SPI (main.rs SPI_HZ), bursts only",
    ),
    clock(
        "LPI2C 100 kHz",
        100_000,
        50,
        Policy::Off,
        "codec I2C, bursts only",
    ),
    clock(
        "LPUART 115200",
        115_200,
        50,
        Policy::Off,
        "log UART, bursts only",
    ),
    clock(
        "ENET ref 50 MHz",
        50_000_000,
        50,
        Policy::Off,
        "RMII REF_CLK out of GPIO_B1_10: only the enet_linkdown bench binary",
    ),
    clock(
        "SAI1 MCLK 24.576 MHz (sai_loopback)",
        24_576_000,
        100,
        Policy::Off,
        "PLL4 786.432 / 32: only the sai_loopback bench binary; its lines are a subset of \
         12.288 MHz's anyway",
    ),
];

pub const TEENSY41_RACK: Platform<'static> = Platform {
    name: "teensy41_rack",
    summary: "Teensy 4.1 rack (bench), profiles/teensy41_audio_app",
    clocks: &TEENSY41_CLOCKS,
    lines: &[],
};

pub const TEENSY41_PACK: Platform<'static> = Platform {
    name: "teensy41_pack",
    summary: "Teensy 4.x pack (i.MX RT1062; bench and the product pack CPU), \
              profiles/teensy41_audio_app",
    clocks: &TEENSY41_CLOCKS,
    lines: &[],
};

/// The Ashining AS10-M4463D module on the bench racks and packs.
pub const SI4463_MODULE: Platform<'static> = Platform {
    name: "si4463_module",
    summary: "Si4463 module (Ashining AS10-M4463D, bench)",
    clocks: &[clock(
        "Si4463 30 MHz crystal",
        30_000_000,
        20,
        Policy::Exclude,
        "module crystal (main.rs, boards/pico2: 30 MHz on the AS10-M4463D; WDS RADIO_XO_FREQ \
         30000000); no ppm in the module data sheet, 20 ppm is the bench budget \
         (FREQ_TRACK.md 2026-10-18)",
    )],
    lines: &[],
};

/// Raspberry Pi Pico 2 (RP2350) running `profiles/pico2_audio_app`, rack or pack.
pub const PICO2_CLOCKS: [Clock<'static>; 10] = [
    clock(
        "12 MHz crystal",
        12_000_000,
        50,
        Policy::Exclude,
        "XOSC (Pico 2 board); 50 ppm assumed",
    ),
    clock(
        "codec MCLK 12.5 MHz",
        12_500_000,
        100,
        Policy::Exclude,
        "PLL_SYS 200 / MCLK_DIV 16 on GPIO 21 (boards/pico2 lib.rs), fractional trim",
    ),
    clock(
        "I2S BCLK 3.072 MHz",
        3_072_000,
        100,
        Policy::Exclude,
        "64 fs at 48 kHz from the SGTL5000 master (its PLL on the 12.5 MHz MCLK), GPIO 9/10",
    ),
    clock(
        "QSPI SCK 100 MHz",
        100_000_000,
        50,
        Policy::Exclude,
        "200 MHz / FLASH_CLKDIV 2, toggling at every XIP miss",
    ),
    clock(
        "display SPI 32 MHz",
        32_000_000,
        50,
        Policy::Flag,
        "SPI1 to the ST7789 (lib.rs), only in builds with a display, in frame bursts",
    ),
    clock(
        "sys 200 MHz",
        200_000_000,
        50,
        Policy::Flag,
        "SYS_HZ (lib.rs), on chip only",
    ),
    clock(
        "PLL_USB 48 MHz",
        48_000_000,
        50,
        Policy::Flag,
        "1440 / 6 / 5 (embassy-rp), on chip only",
    ),
    clock(
        "I2S LRCLK 48 kHz",
        48_000,
        100,
        Policy::Off,
        "lines every 48 kHz: not plannable",
    ),
    clock(
        "radio DCLK ~990 kHz",
        990_000,
        100,
        Policy::Off,
        "the Si4463's data clock into PIO1: not plannable",
    ),
    clock(
        "radio SPI 8 MHz",
        8_000_000,
        50,
        Policy::Off,
        "SPI1 to the Si4463 (lib.rs), bursts only",
    ),
];

pub const PICO2_RACK: Platform<'static> = Platform {
    name: "pico2_rack",
    summary: "Raspberry Pi Pico 2 rack (bench), profiles/pico2_audio_app",
    clocks: &PICO2_CLOCKS,
    lines: &[],
};

pub const PICO2_PACK: Platform<'static> = Platform {
    name: "pico2_pack",
    summary: "Raspberry Pi Pico 2 pack (bench), profiles/pico2_audio_app",
    clocks: &PICO2_CLOCKS,
    lines: &[],
};

/// SoMLabs VisionSOM-RT1176 on our mainboard: the first-edition rack.
pub const RT1176_RACK: Platform<'static> = Platform {
    name: "rt1176_rack",
    summary: "VisionSOM-RT1176 rack on the OpenStageRF mainboard, profiles/rt1176_audio_app",
    clocks: &[
        clock(
            "24 MHz crystal",
            24_000_000,
            50,
            Policy::Exclude,
            "boards/rt1176 clocks.rs OSC_HZ; GPT1 measured -30 to -43 ppm against a USB host",
        ),
        clock(
            "SAI1 MCLK 12.288 MHz",
            12_288_000,
            100,
            Policy::Exclude,
            "audio PLL 393.216 / 32 to the MCLK pad (audio.rs); measured 12.2888-12.2890 MHz",
        ),
        clock(
            "SAI1 BCLK 3.072 MHz",
            3_072_000,
            100,
            Policy::Exclude,
            "64 fs at 48 kHz (audio.rs DIV 1)",
        ),
        clock(
            "FlexSPI 100 MHz",
            100_000_000,
            50,
            Policy::Exclude,
            "fcb.rs SerialClockOption::MHz100",
        ),
        clock(
            "USB HS 480 Mb/s",
            480_000_000,
            500,
            Policy::Exclude,
            "USB1 high speed (logger, control); USB 2.0 7.1.11",
        ),
        clock(
            "ENET ref 50 MHz",
            50_000_000,
            50,
            Policy::Exclude,
            "DP83825I RMII REF_CLK to SO-DIMM 121 (mainboard), from its 25 MHz crystal",
        ),
        clock(
            "PHY 25 MHz crystal",
            25_000_000,
            50,
            Policy::Exclude,
            "mainboard Y2, +-50 ppm (half_rack_main_imx.py)",
        ),
        clock(
            "MCLK generator 50 MHz crystal",
            50_000_000,
            50,
            Policy::Exclude,
            "mainboard Y5 for the ZL30252 (TXC 7M50070021); tolerance assumed",
        ),
        clock(
            "M7 798 MHz",
            798_000_000,
            50,
            Policy::Flag,
            "ARM PLL 24 x 133 / 4 (core_clock.rs), on chip only",
        ),
        clock(
            "audio PLL 393.216 MHz",
            393_216_000,
            100,
            Policy::Flag,
            "clocks.rs, on chip only (measured 393.245 MHz)",
        ),
        clock(
            "SAI1 LRCLK 48 kHz",
            48_000,
            100,
            Policy::Off,
            "lines every 48 kHz: not plannable",
        ),
        clock(
            "LPI2C 100 kHz",
            100_000,
            50,
            Policy::Off,
            "codec I2C, bursts only",
        ),
    ],
    lines: &[],
};

/// The EFR32FG23 radio card (M.2 2230), in the rack or a pack.
pub const FG23_CARD: Platform<'static> = Platform {
    name: "fg23_card",
    summary: "EFR32FG23 radio card (D52, 39 MHz TCXO)",
    clocks: &[
        clock(
            "39 MHz TCXO",
            39 * MHZ,
            2,
            Policy::Exclude,
            "ECS-TXO-20CSMV4-390, +-1.5 ppm, into HFXTAL_I (OpenStageRF-Hardware \
             radio_card_brief_2026-10 §4.4 and §4.6: harmonics 507, 546, 585, 624, 663 MHz)",
        ),
        clock(
            "DPLL 78 MHz",
            78 * MHZ,
            2,
            Policy::Flag,
            "SYSCLK from the DPLL (xG28 bench d4_direct.c, 2 x HFXO), on chip only",
        ),
        clock(
            "stream clock 1 MHz",
            1_000_000,
            2,
            Policy::Off,
            "RD_DCLK to the host (modem DCLK or EUSART SCLK, ~1 or 2 Mb/s): lines closer than \
             the carrier, not plannable",
        ),
        clock(
            "control SPI 8 MHz",
            8_000_000,
            50,
            Policy::Off,
            "USART0 to the host (brief §6.2 placeholder), bursts only",
        ),
    ],
    lines: &[],
};

/// The VisionSOM-RT1176 on SoMLabs' VisionCB-RT1176-STD carrier, from its expansion headers:
/// the bench rack `profiles/rt1176_rack_app` (config `configs/rt1176_visioncb_rack.toml`).  Its
/// audio clocks are not the mainboard rack's ([`RT1176_RACK`]): FlexIO2 is the I2S master from
/// SYS_PLL2 PFD3, so BCK is 79.866 MHz / 26 = 3.07175 MHz (-81 ppm from 3.072; 3.0769 MHz from
/// SYS_PLL3 before 2026-10-24 and still if PFD3 is taken), there is no MCLK, and the Ethernet
/// is the carrier's KSZ9031RN in RGMII (feature `http-api`), not the mainboard's DP83825I.
pub const VISIONCB_RACK: Platform<'static> = Platform {
    name: "visioncb_rack",
    summary: "VisionSOM-RT1176 rack on the SoMLabs VisionCB carrier (bench), profiles/rt1176_rack_app",
    clocks: &[
        clock(
            "24 MHz crystal",
            24_000_000,
            50,
            Policy::Exclude,
            "boards/rt1176 clocks.rs OSC_HZ (the VisionSOM's crystal); GPT1 measured -30 to -43 ppm \
             against a USB host",
        ),
        clock(
            "FlexIO2 I2S BCK 3.07175 MHz",
            3_071_751,
            50,
            Policy::Exclude,
            "SYS_PLL2 528 x 18 / PFD3 17 / root 7 = 79.866 MHz / (2 x BCK_HALF 13) on J802-7 \
             (GPIO_AD_19), boards/rt1176 flexio.rs clock::PFD3.bck_hz() (rounded down to the \
             hertz; the rack falls back to clock::PLL3_DIV2, 3.0769 MHz, if another root holds \
             PFD3, logged at boot); untrimmed, so the \
             24 MHz crystal's tolerance",
        ),
        clock(
            "FlexSPI 100 MHz",
            100_000_000,
            50,
            Policy::Exclude,
            "fcb.rs SerialClockOption::MHz100 (the VisionSOM's NOR)",
        ),
        clock(
            "USB HS 480 Mb/s",
            480_000_000,
            500,
            Policy::Exclude,
            "USB1 high speed (logger, updater); USB 2.0 7.1.11",
        ),
        clock(
            "KSZ9031RN 25 MHz reference",
            25_000_000,
            50,
            Policy::Exclude,
            "the VisionCB's Ethernet PHY: the KSZ9031RN data sheet requires a 25 MHz crystal or \
             reference; its RGMII RX_CLK / TX_CLK are 25 MHz at 100 Mb/s.  The board's part and \
             its tolerance are unverified (no VisionCB schematic); 50 ppm assumed",
        ),
        clock(
            "ENET2 root 125 MHz",
            125_000_000,
            50,
            Policy::Exclude,
            "SYS_PLL1 1 GHz / 2 / 4 on the ENET2 root, ENET_1G's RGMII transmit clock \
             (enet_prep.rs, feature http-api); its lines are a subset of 25 MHz's",
        ),
        clock(
            "M7 798 MHz",
            798_000_000,
            50,
            Policy::Flag,
            "ARM PLL 24 x 133 / 4 (core_clock.rs), on chip only",
        ),
        clock(
            "FlexIO2 root 79.866 MHz",
            79_865_546,
            50,
            Policy::Flag,
            "SYS_PLL2 PFD3 / 7 (flexio2.rs), on chip only",
        ),
        clock(
            "BUS root ~198 MHz",
            198_000_000,
            50,
            Policy::Flag,
            "left as the boot ROM set it (main.rs: 0x201, ~198 MHz measured), on chip only",
        ),
        clock(
            "I2S LRCK 47.996 kHz",
            47_996,
            50,
            Policy::Off,
            "BCK / 64 on J802-8: lines every 48 kHz, not plannable",
        ),
        clock(
            "radio DCLK ~990 kHz",
            990_000,
            100,
            Policy::Off,
            "the Si4463's data clock into FlexIO2 (J802-10): not plannable",
        ),
        clock(
            "radio SPI 4 MHz",
            4_000_000,
            50,
            Policy::Off,
            "LPSPI2 from the 24 MHz crystal (main.rs SPI_HZ), bursts only",
        ),
        clock(
            "LPI2C 100 kHz",
            100_000,
            50,
            Policy::Off,
            "ADC and panel I2C (LPI2C1), bursts only",
        ),
    ],
    lines: &[],
};

pub const PLATFORMS: [&Platform<'static>; 8] = [
    &TEENSY41_RACK,
    &TEENSY41_PACK,
    &SI4463_MODULE,
    &PICO2_RACK,
    &PICO2_PACK,
    &RT1176_RACK,
    &FG23_CARD,
    &VISIONCB_RACK,
];

const SI4463_PROFILES: [&str; 2] = ["si4463_dual_gapless", "si4463_narrow"];
const FG23_PROFILES: [&str; 5] = [
    "fg23_2g1m",
    "fg23_2g2m",
    "fg23_4g1m",
    "fg23_4g1n",
    "fg23_4g2m",
];

/// The bench Teensy rig: Teensy 4.1 rack and packs on Si4463 modules.
pub const TEENSY_BENCH: HwSet<'static> = HwSet {
    name: "teensy_bench",
    summary: "Teensy 4.1 rack + Teensy 4.x packs, Si4463 modules (bench)",
    platforms: &[&TEENSY41_RACK, &TEENSY41_PACK, &SI4463_MODULE],
    profiles: &SI4463_PROFILES,
};

/// The bench Pico 2 rig.
pub const PICO2_BENCH: HwSet<'static> = HwSet {
    name: "pico2_bench",
    summary: "Pico 2 rack + Pico 2 packs, Si4463 modules (bench)",
    platforms: &[&PICO2_RACK, &PICO2_PACK, &SI4463_MODULE],
    profiles: &SI4463_PROFILES,
};

/// The first edition: VisionSOM-RT1176 rack, FG23 radio cards, RT1062 packs.
pub const PRODUCT: HwSet<'static> = HwSet {
    name: "product",
    summary: "VisionSOM-RT1176 rack + FG23 radio cards + RT1062 packs (first edition)",
    platforms: &[&RT1176_RACK, &FG23_CARD, &TEENSY41_PACK],
    profiles: &FG23_PROFILES,
};

/// The bench VisionCB rig: the VisionSOM-RT1176 rack on the VisionCB carrier with one Si4463
/// module, and the Teensy 4.x packs (Jacob, 2026-10-24).
pub const VISIONCB_BENCH: HwSet<'static> = HwSet {
    name: "visioncb_bench",
    summary: "VisionSOM-RT1176 rack on the VisionCB carrier + Teensy 4.x packs, Si4463 modules (bench)",
    platforms: &[&VISIONCB_RACK, &TEENSY41_PACK, &SI4463_MODULE],
    profiles: &SI4463_PROFILES,
};

/// Sorted by name (the firmware tables' directory order).
pub const SETS: [&HwSet<'static>; 4] = [&PICO2_BENCH, &PRODUCT, &TEENSY_BENCH, &VISIONCB_BENCH];

pub fn set_by_name(name: &str) -> Option<&'static HwSet<'static>> {
    SETS.iter().copied().find(|s| s.name == name)
}

pub fn platform_by_name(name: &str) -> Option<&'static Platform<'static>> {
    PLATFORMS.iter().copied().find(|p| p.name == name)
}
