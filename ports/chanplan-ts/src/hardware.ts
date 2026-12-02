// SPDX-License-Identifier: AGPL-3.0-or-later
// Built-in platforms and hardware sets (core/chanplan/src/hardware.rs; the values and the reasons
// are documented there).  Checked against data.json.

import { type HwSet, type Platform } from "./spur.js";

export const TEENSY41_RACK: Platform = {
  name: "teensy41_rack",
  summary: "Teensy 4.1 rack (bench), profiles/teensy41_audio_app",
  clocks: [
    { name: "SAI1 BCLK 3.072 MHz", hz: 3072000, tolPpm: 100, policy: "exclude", basis: "computed",
      source: "64 fs at 48 kHz on pin 21: sai_in.rs RCR2 DIV 1, sai_out.rs TCR2 DIV 1; trimmed with MCLK (100 ppm); lines seen 2026-10-14 at x152/153/156 (channel_plans/spurs)" },
    { name: "SAI1 MCLK 12.288 MHz", hz: 12288000, tolPpm: 100, policy: "exclude", basis: "computed",
      source: "PLL4 688.128 MHz / 56 on pin 23: sai_in.rs SAI1_PRED 4, SAI1_PODF 14; live PLL4 trim; not driven on a studio-ADC rack with OSRF_CLK_PAD low/min (kept: the default drives it)" },
    { name: "24 MHz crystal", hz: 24000000, tolPpm: 50, policy: "exclude", basis: "computed",
      source: "XTALI/XTALO, i.MX RT1060 data sheet table 3; 50 ppm assumed" },
    { name: "USB HS 480 Mb/s", hz: 480000000, tolPpm: 500, policy: "exclude", basis: "computed",
      source: "D+/D- while a host is attached (imxrt-log, high speed); USB 2.0 7.1.11 +-500 ppm" },
    { name: "core 600 MHz", hz: 600000000, tolPpm: 50, policy: "flag", basis: "computed",
      source: "ARM core and AHB, on chip only" },
    { name: "IPG 150 MHz", hz: 150000000, tolPpm: 50, policy: "flag", basis: "computed",
      source: "IPG bus clock, on chip only" },
    { name: "FlexIO1 root 60 MHz", hz: 60000000, tolPpm: 50, policy: "flag", basis: "computed",
      source: "PLL3 480 / 2 / 4 (main.rs FLEXIO_PRED 2, FLEXIO_PODF 4), on chip only" },
    { name: "SAI1 LRCLK 48 kHz", hz: 48000, tolPpm: 100, policy: "off", basis: "computed",
      source: "pin 20; lines every 48 kHz, closer than any carrier: not plannable" },
    { name: "radio DCLK ~990 kHz", hz: 990000, tolPpm: 100, policy: "off", basis: "computed",
      source: "the Si4463's data clock into FlexIO (rack TX, pack RX); lines closer than the carrier: not plannable" },
    { name: "LPSPI 4 MHz", hz: 4000000, tolPpm: 50, policy: "off", basis: "computed",
      source: "radio SPI (main.rs SPI_HZ), bursts only" },
    { name: "LPI2C 100 kHz", hz: 100000, tolPpm: 50, policy: "off", basis: "computed",
      source: "codec I2C, bursts only" },
    { name: "LPUART 115200", hz: 115200, tolPpm: 50, policy: "off", basis: "computed",
      source: "log UART, bursts only" },
    { name: "ENET ref 50 MHz", hz: 50000000, tolPpm: 50, policy: "off", basis: "computed",
      source: "RMII REF_CLK out of GPIO_B1_10: only the enet_linkdown bench binary" },
    { name: "SAI1 MCLK 24.576 MHz (sai_loopback)", hz: 24576000, tolPpm: 100, policy: "off", basis: "computed",
      source: "PLL4 786.432 / 32: only the sai_loopback bench binary; its lines are a subset of 12.288 MHz's anyway" },
  ],
  lines: [],
};

export const TEENSY41_PACK: Platform = {
  name: "teensy41_pack",
  summary: "Teensy 4.x pack (i.MX RT1062; bench and the product pack CPU), profiles/teensy41_audio_app",
  clocks: [
    { name: "SAI1 BCLK 3.072 MHz", hz: 3072000, tolPpm: 100, policy: "exclude", basis: "computed",
      source: "64 fs at 48 kHz on pin 21: sai_in.rs RCR2 DIV 1, sai_out.rs TCR2 DIV 1; trimmed with MCLK (100 ppm); lines seen 2026-10-14 at x152/153/156 (channel_plans/spurs)" },
    { name: "SAI1 MCLK 12.288 MHz", hz: 12288000, tolPpm: 100, policy: "exclude", basis: "computed",
      source: "PLL4 688.128 MHz / 56 on pin 23: sai_in.rs SAI1_PRED 4, SAI1_PODF 14; live PLL4 trim; not driven on a studio-ADC rack with OSRF_CLK_PAD low/min (kept: the default drives it)" },
    { name: "24 MHz crystal", hz: 24000000, tolPpm: 50, policy: "exclude", basis: "computed",
      source: "XTALI/XTALO, i.MX RT1060 data sheet table 3; 50 ppm assumed" },
    { name: "USB HS 480 Mb/s", hz: 480000000, tolPpm: 500, policy: "exclude", basis: "computed",
      source: "D+/D- while a host is attached (imxrt-log, high speed); USB 2.0 7.1.11 +-500 ppm" },
    { name: "core 600 MHz", hz: 600000000, tolPpm: 50, policy: "flag", basis: "computed",
      source: "ARM core and AHB, on chip only" },
    { name: "IPG 150 MHz", hz: 150000000, tolPpm: 50, policy: "flag", basis: "computed",
      source: "IPG bus clock, on chip only" },
    { name: "FlexIO1 root 60 MHz", hz: 60000000, tolPpm: 50, policy: "flag", basis: "computed",
      source: "PLL3 480 / 2 / 4 (main.rs FLEXIO_PRED 2, FLEXIO_PODF 4), on chip only" },
    { name: "SAI1 LRCLK 48 kHz", hz: 48000, tolPpm: 100, policy: "off", basis: "computed",
      source: "pin 20; lines every 48 kHz, closer than any carrier: not plannable" },
    { name: "radio DCLK ~990 kHz", hz: 990000, tolPpm: 100, policy: "off", basis: "computed",
      source: "the Si4463's data clock into FlexIO (rack TX, pack RX); lines closer than the carrier: not plannable" },
    { name: "LPSPI 4 MHz", hz: 4000000, tolPpm: 50, policy: "off", basis: "computed",
      source: "radio SPI (main.rs SPI_HZ), bursts only" },
    { name: "LPI2C 100 kHz", hz: 100000, tolPpm: 50, policy: "off", basis: "computed",
      source: "codec I2C, bursts only" },
    { name: "LPUART 115200", hz: 115200, tolPpm: 50, policy: "off", basis: "computed",
      source: "log UART, bursts only" },
    { name: "ENET ref 50 MHz", hz: 50000000, tolPpm: 50, policy: "off", basis: "computed",
      source: "RMII REF_CLK out of GPIO_B1_10: only the enet_linkdown bench binary" },
    { name: "SAI1 MCLK 24.576 MHz (sai_loopback)", hz: 24576000, tolPpm: 100, policy: "off", basis: "computed",
      source: "PLL4 786.432 / 32: only the sai_loopback bench binary; its lines are a subset of 12.288 MHz's anyway" },
  ],
  lines: [],
};

export const SI4463_MODULE: Platform = {
  name: "si4463_module",
  summary: "Si4463 module (Ashining AS10-M4463D, bench)",
  clocks: [
    { name: "Si4463 30 MHz crystal", hz: 30000000, tolPpm: 20, policy: "exclude", basis: "computed",
      source: "module crystal (main.rs, boards/pico2: 30 MHz on the AS10-M4463D; WDS RADIO_XO_FREQ 30000000); no ppm in the module data sheet, 20 ppm is the bench budget (FREQ_TRACK.md 2026-10-18)" },
  ],
  lines: [],
};

export const PICO2_RACK: Platform = {
  name: "pico2_rack",
  summary: "Raspberry Pi Pico 2 rack (bench), profiles/pico2_audio_app",
  clocks: [
    { name: "12 MHz crystal", hz: 12000000, tolPpm: 50, policy: "exclude", basis: "computed",
      source: "XOSC (Pico 2 board); 50 ppm assumed" },
    { name: "codec MCLK 12.5 MHz", hz: 12500000, tolPpm: 100, policy: "exclude", basis: "computed",
      source: "PLL_SYS 200 / MCLK_DIV 16 on GPIO 21 (boards/pico2 lib.rs), fractional trim" },
    { name: "I2S BCLK 3.072 MHz", hz: 3072000, tolPpm: 100, policy: "exclude", basis: "computed",
      source: "64 fs at 48 kHz from the SGTL5000 master (its PLL on the 12.5 MHz MCLK), GPIO 9/10" },
    { name: "QSPI SCK 100 MHz", hz: 100000000, tolPpm: 50, policy: "exclude", basis: "computed",
      source: "200 MHz / FLASH_CLKDIV 2, toggling at every XIP miss" },
    { name: "display SPI 32 MHz", hz: 32000000, tolPpm: 50, policy: "flag", basis: "computed",
      source: "SPI1 to the ST7789 (lib.rs), only in builds with a display, in frame bursts" },
    { name: "sys 200 MHz", hz: 200000000, tolPpm: 50, policy: "flag", basis: "computed",
      source: "SYS_HZ (lib.rs), on chip only" },
    { name: "PLL_USB 48 MHz", hz: 48000000, tolPpm: 50, policy: "flag", basis: "computed",
      source: "1440 / 6 / 5 (embassy-rp), on chip only" },
    { name: "I2S LRCLK 48 kHz", hz: 48000, tolPpm: 100, policy: "off", basis: "computed",
      source: "lines every 48 kHz: not plannable" },
    { name: "radio DCLK ~990 kHz", hz: 990000, tolPpm: 100, policy: "off", basis: "computed",
      source: "the Si4463's data clock into PIO1: not plannable" },
    { name: "radio SPI 8 MHz", hz: 8000000, tolPpm: 50, policy: "off", basis: "computed",
      source: "SPI1 to the Si4463 (lib.rs), bursts only" },
  ],
  lines: [],
};

export const PICO2_PACK: Platform = {
  name: "pico2_pack",
  summary: "Raspberry Pi Pico 2 pack (bench), profiles/pico2_audio_app",
  clocks: [
    { name: "12 MHz crystal", hz: 12000000, tolPpm: 50, policy: "exclude", basis: "computed",
      source: "XOSC (Pico 2 board); 50 ppm assumed" },
    { name: "codec MCLK 12.5 MHz", hz: 12500000, tolPpm: 100, policy: "exclude", basis: "computed",
      source: "PLL_SYS 200 / MCLK_DIV 16 on GPIO 21 (boards/pico2 lib.rs), fractional trim" },
    { name: "I2S BCLK 3.072 MHz", hz: 3072000, tolPpm: 100, policy: "exclude", basis: "computed",
      source: "64 fs at 48 kHz from the SGTL5000 master (its PLL on the 12.5 MHz MCLK), GPIO 9/10" },
    { name: "QSPI SCK 100 MHz", hz: 100000000, tolPpm: 50, policy: "exclude", basis: "computed",
      source: "200 MHz / FLASH_CLKDIV 2, toggling at every XIP miss" },
    { name: "display SPI 32 MHz", hz: 32000000, tolPpm: 50, policy: "flag", basis: "computed",
      source: "SPI1 to the ST7789 (lib.rs), only in builds with a display, in frame bursts" },
    { name: "sys 200 MHz", hz: 200000000, tolPpm: 50, policy: "flag", basis: "computed",
      source: "SYS_HZ (lib.rs), on chip only" },
    { name: "PLL_USB 48 MHz", hz: 48000000, tolPpm: 50, policy: "flag", basis: "computed",
      source: "1440 / 6 / 5 (embassy-rp), on chip only" },
    { name: "I2S LRCLK 48 kHz", hz: 48000, tolPpm: 100, policy: "off", basis: "computed",
      source: "lines every 48 kHz: not plannable" },
    { name: "radio DCLK ~990 kHz", hz: 990000, tolPpm: 100, policy: "off", basis: "computed",
      source: "the Si4463's data clock into PIO1: not plannable" },
    { name: "radio SPI 8 MHz", hz: 8000000, tolPpm: 50, policy: "off", basis: "computed",
      source: "SPI1 to the Si4463 (lib.rs), bursts only" },
  ],
  lines: [],
};

export const RT1176_RACK: Platform = {
  name: "rt1176_rack",
  summary: "VisionSOM-RT1176 rack on the OpenStageRF mainboard, profiles/rt1176_audio_app",
  clocks: [
    { name: "24 MHz crystal", hz: 24000000, tolPpm: 50, policy: "exclude", basis: "computed",
      source: "boards/rt1176 clocks.rs OSC_HZ; GPT1 measured -30 to -43 ppm against a USB host" },
    { name: "SAI1 MCLK 12.288 MHz", hz: 12288000, tolPpm: 100, policy: "exclude", basis: "computed",
      source: "audio PLL 393.216 / 32 to the MCLK pad (audio.rs); measured 12.2888-12.2890 MHz" },
    { name: "SAI1 BCLK 3.072 MHz", hz: 3072000, tolPpm: 100, policy: "exclude", basis: "computed",
      source: "64 fs at 48 kHz (audio.rs DIV 1)" },
    { name: "FlexSPI 100 MHz", hz: 100000000, tolPpm: 50, policy: "exclude", basis: "computed",
      source: "fcb.rs SerialClockOption::MHz100" },
    { name: "USB HS 480 Mb/s", hz: 480000000, tolPpm: 500, policy: "exclude", basis: "computed",
      source: "USB1 high speed (logger, control); USB 2.0 7.1.11" },
    { name: "ENET ref 50 MHz", hz: 50000000, tolPpm: 50, policy: "exclude", basis: "computed",
      source: "DP83825I RMII REF_CLK to SO-DIMM 121 (mainboard), from its 25 MHz crystal" },
    { name: "PHY 25 MHz crystal", hz: 25000000, tolPpm: 50, policy: "exclude", basis: "computed",
      source: "mainboard Y2, +-50 ppm (half_rack_main_imx.py)" },
    { name: "MCLK generator 50 MHz crystal", hz: 50000000, tolPpm: 50, policy: "exclude", basis: "computed",
      source: "mainboard Y5 for the ZL30252 (TXC 7M50070021); tolerance assumed" },
    { name: "M7 798 MHz", hz: 798000000, tolPpm: 50, policy: "flag", basis: "computed",
      source: "ARM PLL 24 x 133 / 4 (core_clock.rs), on chip only" },
    { name: "audio PLL 393.216 MHz", hz: 393216000, tolPpm: 100, policy: "flag", basis: "computed",
      source: "clocks.rs, on chip only (measured 393.245 MHz)" },
    { name: "SAI1 LRCLK 48 kHz", hz: 48000, tolPpm: 100, policy: "off", basis: "computed",
      source: "lines every 48 kHz: not plannable" },
    { name: "LPI2C 100 kHz", hz: 100000, tolPpm: 50, policy: "off", basis: "computed",
      source: "codec I2C, bursts only" },
  ],
  lines: [],
};

export const FG23_CARD: Platform = {
  name: "fg23_card",
  summary: "EFR32FG23 radio card (D52, 39 MHz TCXO)",
  clocks: [
    { name: "39 MHz TCXO", hz: 39000000, tolPpm: 2, policy: "exclude", basis: "computed",
      source: "ECS-TXO-20CSMV4-390, +-1.5 ppm, into HFXTAL_I (OpenStageRF-Hardware radio_card_brief_2026-10 §4.4 and §4.6: harmonics 507, 546, 585, 624, 663 MHz)" },
    { name: "DPLL 78 MHz", hz: 78000000, tolPpm: 2, policy: "flag", basis: "computed",
      source: "SYSCLK from the DPLL (xG28 bench d4_direct.c, 2 x HFXO), on chip only" },
    { name: "stream clock 1 MHz", hz: 1000000, tolPpm: 2, policy: "off", basis: "computed",
      source: "RD_DCLK to the host (modem DCLK or EUSART SCLK, ~1 or 2 Mb/s): lines closer than the carrier, not plannable" },
    { name: "control SPI 8 MHz", hz: 8000000, tolPpm: 50, policy: "off", basis: "computed",
      source: "USART0 to the host (brief §6.2 placeholder), bursts only" },
  ],
  lines: [],
};

export const VISIONCB_RACK: Platform = {
  name: "visioncb_rack",
  summary: "VisionSOM-RT1176 rack on the SoMLabs VisionCB carrier (bench), profiles/rt1176_rack_app",
  clocks: [
    { name: "24 MHz crystal", hz: 24000000, tolPpm: 50, policy: "exclude", basis: "computed",
      source: "boards/rt1176 clocks.rs OSC_HZ (the VisionSOM's crystal); GPT1 measured -30 to -43 ppm against a USB host" },
    { name: "FlexIO2 I2S BCK 3.07175 MHz", hz: 3071751, tolPpm: 50, policy: "exclude", basis: "computed",
      source: "SYS_PLL2 528 x 18 / PFD3 17 / root 7 = 79.866 MHz / (2 x BCK_HALF 13) on J802-7 (GPIO_AD_19), boards/rt1176 flexio.rs clock::PFD3.bck_hz() (rounded down to the hertz; the rack falls back to clock::PLL3_DIV2, 3.0769 MHz, if another root holds PFD3, logged at boot); untrimmed, so the 24 MHz crystal's tolerance" },
    { name: "FlexSPI 100 MHz", hz: 100000000, tolPpm: 50, policy: "exclude", basis: "computed",
      source: "fcb.rs SerialClockOption::MHz100 (the VisionSOM's NOR)" },
    { name: "USB HS 480 Mb/s", hz: 480000000, tolPpm: 500, policy: "exclude", basis: "computed",
      source: "USB1 high speed (logger, updater); USB 2.0 7.1.11" },
    { name: "KSZ9031RN 25 MHz reference", hz: 25000000, tolPpm: 50, policy: "exclude", basis: "computed",
      source: "the VisionCB's Ethernet PHY: the KSZ9031RN data sheet requires a 25 MHz crystal or reference; its RGMII RX_CLK / TX_CLK are 25 MHz at 100 Mb/s.  The board's part and its tolerance are unverified (no VisionCB schematic); 50 ppm assumed" },
    { name: "ENET2 root 125 MHz", hz: 125000000, tolPpm: 50, policy: "exclude", basis: "computed",
      source: "SYS_PLL1 1 GHz / 2 / 4 on the ENET2 root, ENET_1G's RGMII transmit clock (enet_prep.rs, feature http-api); its lines are a subset of 25 MHz's" },
    { name: "M7 798 MHz", hz: 798000000, tolPpm: 50, policy: "flag", basis: "computed",
      source: "ARM PLL 24 x 133 / 4 (core_clock.rs), on chip only" },
    { name: "FlexIO2 root 79.866 MHz", hz: 79865546, tolPpm: 50, policy: "flag", basis: "computed",
      source: "SYS_PLL2 PFD3 / 7 (flexio2.rs), on chip only" },
    { name: "BUS root ~198 MHz", hz: 198000000, tolPpm: 50, policy: "flag", basis: "computed",
      source: "left as the boot ROM set it (main.rs: 0x201, ~198 MHz measured), on chip only" },
    { name: "I2S LRCK 47.996 kHz", hz: 47996, tolPpm: 50, policy: "off", basis: "computed",
      source: "BCK / 64 on J802-8: lines every 48 kHz, not plannable" },
    { name: "radio DCLK ~990 kHz", hz: 990000, tolPpm: 100, policy: "off", basis: "computed",
      source: "the Si4463's data clock into FlexIO2 (J802-10): not plannable" },
    { name: "radio SPI 4 MHz", hz: 4000000, tolPpm: 50, policy: "off", basis: "computed",
      source: "LPSPI2 from the 24 MHz crystal (main.rs SPI_HZ), bursts only" },
    { name: "LPI2C 100 kHz", hz: 100000, tolPpm: 50, policy: "off", basis: "computed",
      source: "ADC and panel I2C (LPI2C1), bursts only" },
  ],
  lines: [],
};

export const PLATFORMS: readonly Platform[] = [TEENSY41_RACK, TEENSY41_PACK, SI4463_MODULE, PICO2_RACK, PICO2_PACK, RT1176_RACK, FG23_CARD, VISIONCB_RACK];

export const PICO2_BENCH: HwSet = {
  name: "pico2_bench",
  summary: "Pico 2 rack + Pico 2 packs, Si4463 modules (bench)",
  platforms: [PICO2_RACK, PICO2_PACK, SI4463_MODULE],
  profiles: ["si4463_dual_gapless", "si4463_narrow"],
};

export const PRODUCT: HwSet = {
  name: "product",
  summary: "VisionSOM-RT1176 rack + FG23 radio cards + RT1062 packs (first edition)",
  platforms: [RT1176_RACK, FG23_CARD, TEENSY41_PACK],
  profiles: ["fg23_2g1m", "fg23_2g2m", "fg23_4g1m", "fg23_4g1n", "fg23_4g2m"],
};

export const TEENSY_BENCH: HwSet = {
  name: "teensy_bench",
  summary: "Teensy 4.1 rack + Teensy 4.x packs, Si4463 modules (bench)",
  platforms: [TEENSY41_RACK, TEENSY41_PACK, SI4463_MODULE],
  profiles: ["si4463_dual_gapless", "si4463_narrow"],
};

export const VISIONCB_BENCH: HwSet = {
  name: "visioncb_bench",
  summary: "VisionSOM-RT1176 rack on the VisionCB carrier + Teensy 4.x packs, Si4463 modules (bench)",
  platforms: [VISIONCB_RACK, TEENSY41_PACK, SI4463_MODULE],
  profiles: ["si4463_dual_gapless", "si4463_narrow"],
};

/** Sorted by name. */
export const SETS: readonly HwSet[] = [PICO2_BENCH, PRODUCT, TEENSY_BENCH, VISIONCB_BENCH];

export function setByName(name: string): HwSet | undefined {
  return SETS.find((s) => s.name === name);
}

export function platformByName(name: string): Platform | undefined {
  return PLATFORMS.find((p) => p.name === name);
}
