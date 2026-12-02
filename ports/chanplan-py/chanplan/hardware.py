# SPDX-License-Identifier: AGPL-3.0-or-later
"""Built-in platforms and hardware sets (core/chanplan/src/hardware.rs; the values and the
reasons are documented there).  Checked against data.json."""

from .spur import Clock, HwSet, Platform

TEENSY41_RACK = Platform(
    name="teensy41_rack",
    summary="Teensy 4.1 rack (bench), profiles/teensy41_audio_app",
    clocks=(
        Clock("SAI1 BCLK 3.072 MHz", 3072000, 100, "exclude", "computed",
              "64 fs at 48 kHz on pin 21: sai_in.rs RCR2 DIV 1, sai_out.rs TCR2 DIV 1; trimmed with MCLK (100 ppm); lines seen 2026-10-14 at x152/153/156 (channel_plans/spurs)"),
        Clock("SAI1 MCLK 12.288 MHz", 12288000, 100, "exclude", "computed",
              "PLL4 688.128 MHz / 56 on pin 23: sai_in.rs SAI1_PRED 4, SAI1_PODF 14; live PLL4 trim; not driven on a studio-ADC rack with OSRF_CLK_PAD low/min (kept: the default drives it)"),
        Clock("24 MHz crystal", 24000000, 50, "exclude", "computed",
              "XTALI/XTALO, i.MX RT1060 data sheet table 3; 50 ppm assumed"),
        Clock("USB HS 480 Mb/s", 480000000, 500, "exclude", "computed",
              "D+/D- while a host is attached (imxrt-log, high speed); USB 2.0 7.1.11 +-500 ppm"),
        Clock("core 600 MHz", 600000000, 50, "flag", "computed",
              "ARM core and AHB, on chip only"),
        Clock("IPG 150 MHz", 150000000, 50, "flag", "computed",
              "IPG bus clock, on chip only"),
        Clock("FlexIO1 root 60 MHz", 60000000, 50, "flag", "computed",
              "PLL3 480 / 2 / 4 (main.rs FLEXIO_PRED 2, FLEXIO_PODF 4), on chip only"),
        Clock("SAI1 LRCLK 48 kHz", 48000, 100, "off", "computed",
              "pin 20; lines every 48 kHz, closer than any carrier: not plannable"),
        Clock("radio DCLK ~990 kHz", 990000, 100, "off", "computed",
              "the Si4463's data clock into FlexIO (rack TX, pack RX); lines closer than the carrier: not plannable"),
        Clock("LPSPI 4 MHz", 4000000, 50, "off", "computed",
              "radio SPI (main.rs SPI_HZ), bursts only"),
        Clock("LPI2C 100 kHz", 100000, 50, "off", "computed",
              "codec I2C, bursts only"),
        Clock("LPUART 115200", 115200, 50, "off", "computed",
              "log UART, bursts only"),
        Clock("ENET ref 50 MHz", 50000000, 50, "off", "computed",
              "RMII REF_CLK out of GPIO_B1_10: only the enet_linkdown bench binary"),
        Clock("SAI1 MCLK 24.576 MHz (sai_loopback)", 24576000, 100, "off", "computed",
              "PLL4 786.432 / 32: only the sai_loopback bench binary; its lines are a subset of 12.288 MHz's anyway"),
    ),
)

TEENSY41_PACK = Platform(
    name="teensy41_pack",
    summary="Teensy 4.x pack (i.MX RT1062; bench and the product pack CPU), profiles/teensy41_audio_app",
    clocks=(
        Clock("SAI1 BCLK 3.072 MHz", 3072000, 100, "exclude", "computed",
              "64 fs at 48 kHz on pin 21: sai_in.rs RCR2 DIV 1, sai_out.rs TCR2 DIV 1; trimmed with MCLK (100 ppm); lines seen 2026-10-14 at x152/153/156 (channel_plans/spurs)"),
        Clock("SAI1 MCLK 12.288 MHz", 12288000, 100, "exclude", "computed",
              "PLL4 688.128 MHz / 56 on pin 23: sai_in.rs SAI1_PRED 4, SAI1_PODF 14; live PLL4 trim; not driven on a studio-ADC rack with OSRF_CLK_PAD low/min (kept: the default drives it)"),
        Clock("24 MHz crystal", 24000000, 50, "exclude", "computed",
              "XTALI/XTALO, i.MX RT1060 data sheet table 3; 50 ppm assumed"),
        Clock("USB HS 480 Mb/s", 480000000, 500, "exclude", "computed",
              "D+/D- while a host is attached (imxrt-log, high speed); USB 2.0 7.1.11 +-500 ppm"),
        Clock("core 600 MHz", 600000000, 50, "flag", "computed",
              "ARM core and AHB, on chip only"),
        Clock("IPG 150 MHz", 150000000, 50, "flag", "computed",
              "IPG bus clock, on chip only"),
        Clock("FlexIO1 root 60 MHz", 60000000, 50, "flag", "computed",
              "PLL3 480 / 2 / 4 (main.rs FLEXIO_PRED 2, FLEXIO_PODF 4), on chip only"),
        Clock("SAI1 LRCLK 48 kHz", 48000, 100, "off", "computed",
              "pin 20; lines every 48 kHz, closer than any carrier: not plannable"),
        Clock("radio DCLK ~990 kHz", 990000, 100, "off", "computed",
              "the Si4463's data clock into FlexIO (rack TX, pack RX); lines closer than the carrier: not plannable"),
        Clock("LPSPI 4 MHz", 4000000, 50, "off", "computed",
              "radio SPI (main.rs SPI_HZ), bursts only"),
        Clock("LPI2C 100 kHz", 100000, 50, "off", "computed",
              "codec I2C, bursts only"),
        Clock("LPUART 115200", 115200, 50, "off", "computed",
              "log UART, bursts only"),
        Clock("ENET ref 50 MHz", 50000000, 50, "off", "computed",
              "RMII REF_CLK out of GPIO_B1_10: only the enet_linkdown bench binary"),
        Clock("SAI1 MCLK 24.576 MHz (sai_loopback)", 24576000, 100, "off", "computed",
              "PLL4 786.432 / 32: only the sai_loopback bench binary; its lines are a subset of 12.288 MHz's anyway"),
    ),
)

SI4463_MODULE = Platform(
    name="si4463_module",
    summary="Si4463 module (Ashining AS10-M4463D, bench)",
    clocks=(
        Clock("Si4463 30 MHz crystal", 30000000, 20, "exclude", "computed",
              "module crystal (main.rs, boards/pico2: 30 MHz on the AS10-M4463D; WDS RADIO_XO_FREQ 30000000); no ppm in the module data sheet, 20 ppm is the bench budget (FREQ_TRACK.md 2026-10-18)"),
    ),
)

PICO2_RACK = Platform(
    name="pico2_rack",
    summary="Raspberry Pi Pico 2 rack (bench), profiles/pico2_audio_app",
    clocks=(
        Clock("12 MHz crystal", 12000000, 50, "exclude", "computed",
              "XOSC (Pico 2 board); 50 ppm assumed"),
        Clock("codec MCLK 12.5 MHz", 12500000, 100, "exclude", "computed",
              "PLL_SYS 200 / MCLK_DIV 16 on GPIO 21 (boards/pico2 lib.rs), fractional trim"),
        Clock("I2S BCLK 3.072 MHz", 3072000, 100, "exclude", "computed",
              "64 fs at 48 kHz from the SGTL5000 master (its PLL on the 12.5 MHz MCLK), GPIO 9/10"),
        Clock("QSPI SCK 100 MHz", 100000000, 50, "exclude", "computed",
              "200 MHz / FLASH_CLKDIV 2, toggling at every XIP miss"),
        Clock("display SPI 32 MHz", 32000000, 50, "flag", "computed",
              "SPI1 to the ST7789 (lib.rs), only in builds with a display, in frame bursts"),
        Clock("sys 200 MHz", 200000000, 50, "flag", "computed",
              "SYS_HZ (lib.rs), on chip only"),
        Clock("PLL_USB 48 MHz", 48000000, 50, "flag", "computed",
              "1440 / 6 / 5 (embassy-rp), on chip only"),
        Clock("I2S LRCLK 48 kHz", 48000, 100, "off", "computed",
              "lines every 48 kHz: not plannable"),
        Clock("radio DCLK ~990 kHz", 990000, 100, "off", "computed",
              "the Si4463's data clock into PIO1: not plannable"),
        Clock("radio SPI 8 MHz", 8000000, 50, "off", "computed",
              "SPI1 to the Si4463 (lib.rs), bursts only"),
    ),
)

PICO2_PACK = Platform(
    name="pico2_pack",
    summary="Raspberry Pi Pico 2 pack (bench), profiles/pico2_audio_app",
    clocks=(
        Clock("12 MHz crystal", 12000000, 50, "exclude", "computed",
              "XOSC (Pico 2 board); 50 ppm assumed"),
        Clock("codec MCLK 12.5 MHz", 12500000, 100, "exclude", "computed",
              "PLL_SYS 200 / MCLK_DIV 16 on GPIO 21 (boards/pico2 lib.rs), fractional trim"),
        Clock("I2S BCLK 3.072 MHz", 3072000, 100, "exclude", "computed",
              "64 fs at 48 kHz from the SGTL5000 master (its PLL on the 12.5 MHz MCLK), GPIO 9/10"),
        Clock("QSPI SCK 100 MHz", 100000000, 50, "exclude", "computed",
              "200 MHz / FLASH_CLKDIV 2, toggling at every XIP miss"),
        Clock("display SPI 32 MHz", 32000000, 50, "flag", "computed",
              "SPI1 to the ST7789 (lib.rs), only in builds with a display, in frame bursts"),
        Clock("sys 200 MHz", 200000000, 50, "flag", "computed",
              "SYS_HZ (lib.rs), on chip only"),
        Clock("PLL_USB 48 MHz", 48000000, 50, "flag", "computed",
              "1440 / 6 / 5 (embassy-rp), on chip only"),
        Clock("I2S LRCLK 48 kHz", 48000, 100, "off", "computed",
              "lines every 48 kHz: not plannable"),
        Clock("radio DCLK ~990 kHz", 990000, 100, "off", "computed",
              "the Si4463's data clock into PIO1: not plannable"),
        Clock("radio SPI 8 MHz", 8000000, 50, "off", "computed",
              "SPI1 to the Si4463 (lib.rs), bursts only"),
    ),
)

RT1176_RACK = Platform(
    name="rt1176_rack",
    summary="VisionSOM-RT1176 rack on the OpenStageRF mainboard, profiles/rt1176_audio_app",
    clocks=(
        Clock("24 MHz crystal", 24000000, 50, "exclude", "computed",
              "boards/rt1176 clocks.rs OSC_HZ; GPT1 measured -30 to -43 ppm against a USB host"),
        Clock("SAI1 MCLK 12.288 MHz", 12288000, 100, "exclude", "computed",
              "audio PLL 393.216 / 32 to the MCLK pad (audio.rs); measured 12.2888-12.2890 MHz"),
        Clock("SAI1 BCLK 3.072 MHz", 3072000, 100, "exclude", "computed",
              "64 fs at 48 kHz (audio.rs DIV 1)"),
        Clock("FlexSPI 100 MHz", 100000000, 50, "exclude", "computed",
              "fcb.rs SerialClockOption::MHz100"),
        Clock("USB HS 480 Mb/s", 480000000, 500, "exclude", "computed",
              "USB1 high speed (logger, control); USB 2.0 7.1.11"),
        Clock("ENET ref 50 MHz", 50000000, 50, "exclude", "computed",
              "DP83825I RMII REF_CLK to SO-DIMM 121 (mainboard), from its 25 MHz crystal"),
        Clock("PHY 25 MHz crystal", 25000000, 50, "exclude", "computed",
              "mainboard Y2, +-50 ppm (half_rack_main_imx.py)"),
        Clock("MCLK generator 50 MHz crystal", 50000000, 50, "exclude", "computed",
              "mainboard Y5 for the ZL30252 (TXC 7M50070021); tolerance assumed"),
        Clock("M7 798 MHz", 798000000, 50, "flag", "computed",
              "ARM PLL 24 x 133 / 4 (core_clock.rs), on chip only"),
        Clock("audio PLL 393.216 MHz", 393216000, 100, "flag", "computed",
              "clocks.rs, on chip only (measured 393.245 MHz)"),
        Clock("SAI1 LRCLK 48 kHz", 48000, 100, "off", "computed",
              "lines every 48 kHz: not plannable"),
        Clock("LPI2C 100 kHz", 100000, 50, "off", "computed",
              "codec I2C, bursts only"),
    ),
)

FG23_CARD = Platform(
    name="fg23_card",
    summary="EFR32FG23 radio card (D52, 39 MHz TCXO)",
    clocks=(
        Clock("39 MHz TCXO", 39000000, 2, "exclude", "computed",
              "ECS-TXO-20CSMV4-390, +-1.5 ppm, into HFXTAL_I (OpenStageRF-Hardware radio_card_brief_2026-10 §4.4 and §4.6: harmonics 507, 546, 585, 624, 663 MHz)"),
        Clock("DPLL 78 MHz", 78000000, 2, "flag", "computed",
              "SYSCLK from the DPLL (xG28 bench d4_direct.c, 2 x HFXO), on chip only"),
        Clock("stream clock 1 MHz", 1000000, 2, "off", "computed",
              "RD_DCLK to the host (modem DCLK or EUSART SCLK, ~1 or 2 Mb/s): lines closer than the carrier, not plannable"),
        Clock("control SPI 8 MHz", 8000000, 50, "off", "computed",
              "USART0 to the host (brief §6.2 placeholder), bursts only"),
    ),
)

VISIONCB_RACK = Platform(
    name="visioncb_rack",
    summary="VisionSOM-RT1176 rack on the SoMLabs VisionCB carrier (bench), profiles/rt1176_rack_app",
    clocks=(
        Clock("24 MHz crystal", 24000000, 50, "exclude", "computed",
              "boards/rt1176 clocks.rs OSC_HZ (the VisionSOM's crystal); GPT1 measured -30 to -43 ppm against a USB host"),
        Clock("FlexIO2 I2S BCK 3.07175 MHz", 3071751, 50, "exclude", "computed",
              "SYS_PLL2 528 x 18 / PFD3 17 / root 7 = 79.866 MHz / (2 x BCK_HALF 13) on J802-7 (GPIO_AD_19), boards/rt1176 flexio.rs clock::PFD3.bck_hz() (rounded down to the hertz; the rack falls back to clock::PLL3_DIV2, 3.0769 MHz, if another root holds PFD3, logged at boot); untrimmed, so the 24 MHz crystal's tolerance"),
        Clock("FlexSPI 100 MHz", 100000000, 50, "exclude", "computed",
              "fcb.rs SerialClockOption::MHz100 (the VisionSOM's NOR)"),
        Clock("USB HS 480 Mb/s", 480000000, 500, "exclude", "computed",
              "USB1 high speed (logger, updater); USB 2.0 7.1.11"),
        Clock("KSZ9031RN 25 MHz reference", 25000000, 50, "exclude", "computed",
              "the VisionCB's Ethernet PHY: the KSZ9031RN data sheet requires a 25 MHz crystal or reference; its RGMII RX_CLK / TX_CLK are 25 MHz at 100 Mb/s.  The board's part and its tolerance are unverified (no VisionCB schematic); 50 ppm assumed"),
        Clock("ENET2 root 125 MHz", 125000000, 50, "exclude", "computed",
              "SYS_PLL1 1 GHz / 2 / 4 on the ENET2 root, ENET_1G's RGMII transmit clock (enet_prep.rs, feature http-api); its lines are a subset of 25 MHz's"),
        Clock("M7 798 MHz", 798000000, 50, "flag", "computed",
              "ARM PLL 24 x 133 / 4 (core_clock.rs), on chip only"),
        Clock("FlexIO2 root 79.866 MHz", 79865546, 50, "flag", "computed",
              "SYS_PLL2 PFD3 / 7 (flexio2.rs), on chip only"),
        Clock("BUS root ~198 MHz", 198000000, 50, "flag", "computed",
              "left as the boot ROM set it (main.rs: 0x201, ~198 MHz measured), on chip only"),
        Clock("I2S LRCK 47.996 kHz", 47996, 50, "off", "computed",
              "BCK / 64 on J802-8: lines every 48 kHz, not plannable"),
        Clock("radio DCLK ~990 kHz", 990000, 100, "off", "computed",
              "the Si4463's data clock into FlexIO2 (J802-10): not plannable"),
        Clock("radio SPI 4 MHz", 4000000, 50, "off", "computed",
              "LPSPI2 from the 24 MHz crystal (main.rs SPI_HZ), bursts only"),
        Clock("LPI2C 100 kHz", 100000, 50, "off", "computed",
              "ADC and panel I2C (LPI2C1), bursts only"),
    ),
)

PLATFORMS = (TEENSY41_RACK, TEENSY41_PACK, SI4463_MODULE, PICO2_RACK, PICO2_PACK, RT1176_RACK, FG23_CARD, VISIONCB_RACK)

PICO2_BENCH = HwSet(
    name="pico2_bench",
    summary="Pico 2 rack + Pico 2 packs, Si4463 modules (bench)",
    platforms=(PICO2_RACK, PICO2_PACK, SI4463_MODULE,),
    profiles=("si4463_dual_gapless", "si4463_narrow",),
)

PRODUCT = HwSet(
    name="product",
    summary="VisionSOM-RT1176 rack + FG23 radio cards + RT1062 packs (first edition)",
    platforms=(RT1176_RACK, FG23_CARD, TEENSY41_PACK,),
    profiles=("fg23_2g1m", "fg23_2g2m", "fg23_4g1m", "fg23_4g1n", "fg23_4g2m",),
)

TEENSY_BENCH = HwSet(
    name="teensy_bench",
    summary="Teensy 4.1 rack + Teensy 4.x packs, Si4463 modules (bench)",
    platforms=(TEENSY41_RACK, TEENSY41_PACK, SI4463_MODULE,),
    profiles=("si4463_dual_gapless", "si4463_narrow",),
)

VISIONCB_BENCH = HwSet(
    name="visioncb_bench",
    summary="VisionSOM-RT1176 rack on the VisionCB carrier + Teensy 4.x packs, Si4463 modules (bench)",
    platforms=(VISIONCB_RACK, TEENSY41_PACK, SI4463_MODULE,),
    profiles=("si4463_dual_gapless", "si4463_narrow",),
)

SETS = (PICO2_BENCH, PRODUCT, TEENSY_BENCH, VISIONCB_BENCH)
"""Sorted by name."""


def set_by_name(name):
    return next((s for s in SETS if s.name == name), None)


def platform_by_name(name):
    return next((p for p in PLATFORMS if p.name == name), None)
