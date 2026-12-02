# Teensy 4.1 bring-up plan — the i.MX RT rack prototype

Status 2026-09-17: research + plan, written before any Teensy binary has been
flashed.  Nothing in this file has run on hardware.  Claims are tagged
**verified** (seen this session in a datasheet page, a crate's source, or this
repo) or **unverified** (from memory or inference; check before relying on it).
Decision IDs (`D<n>`) are the owner's; this file only proposes candidates as
`R-Teensy-<n>` for the owner to accept, reject, or turn into `D` rows in
[PLATFORM_PLAN.md](../../PLATFORM_PLAN.md).

Context: D40 makes the rack CPU an i.MX RT crossover MCU, prototyped on the
Teensy 4.1 (MIMXRT1062, one Cortex-M7 at 600 MHz) and shipped on the RT1176
(D45 pins the mainboard's peripherals).  The pack stays RP2350.  The earlier
notes in [docs/build_guides/teensy_imxrt_bringup.md](../../docs/build_guides/teensy_imxrt_bringup.md)
still hold; this file adds the ecosystem survey, the RT1062-vs-RT1176 gap list,
and an ordered ladder.

## 1. What the Teensy 4.1 can and cannot stand in for

The RT1062 and RT1176 share the same peripheral IP blocks for everything the
rack firmware touches (SAI, FlexIO, uSDHC, LPSPI, LPI2C, LPUART, eDMA, USB
OTG, ENET, FlexSPI boot), so driver *code* written against the RAL/HAL ports
between them with instance and pin changes.  What differs is instance counts,
the clock tree (CCM 10xx vs 11xx are different register layouts — **verified**,
`imxrt-hal` ships `ccm_10xx` and `ccm_11xx` as separate drivers), the second
core, and the GbE MACs.

| Block | Teensy 4.1 / RT1062 | RT1176 mainboard (D45) | Stand-in quality |
|---|---|---|---|
| Core | 1x M7 @ 600 MHz (**verified**, PJRC) | M7 @ 1 GHz + M4 @ 400 MHz (D40; the 400 MHz figure is **unverified**) | Codec cost per M7 core scales by clock; the M7/M4 split (D40) cannot be rehearsed |
| RAM | 512 KB FlexRAM (ITCM/DTCM/OCRAM) + 512 KB OCRAM2 = 1 MB; `teensy4-bsp` lays out 192 KB ITCM / 320 KB DTCM / 512 KB OCRAM (**verified**, bsp lib.rs docs) | ~2 MB on-chip SRAM (**unverified**) | Fine for 2-4 streams; the 8-stream budget is a paper exercise on the Teensy |
| Boot flash | 8 MB W25Q64JV QSPI NOR on FlexSPI (**verified**, PJRC) | 64 MB NOR on FlexSPI1 port A (D39/D45, **verified** in `hardware/tools/imxrt1176_pins.py`) | Same boot mechanism (FCB + ROM), same runtime crate |
| SAI | SAI1, SAI2, SAI3 exposed by the BSP (**verified**, `board.rs`); BSP configures the SAI1 root clock + Audio PLL, not SAI2/3 roots (**verified**, bsp CHANGELOG 0.5.2) | SAI1 (4 data lines/dir, only DATA0 + 3 shared pads on this package), SAI2, SAI3, SAI4 single-lane (**verified** in the pins file / D45) | Good: SAI1 TDM out on the Teensy is the same block as slot A. The D45 SAI2-slaved-to-SAI3 frame-offset question can be rehearsed on SAI2+SAI3 here |
| FlexIO | FLEXIO1, FLEXIO2, FLEXIO3 instances exposed (**verified**, `board.rs`); BSP does *not* set the FlexIO1/2 root clocks (**verified**, bsp docs) | FlexIO1 on the EMC_B1 pads (**verified**, pins file); FlexIO2 exists (**unverified**) | Good: the direct-mode `BitPort` port is the whole point of D40 and the IP is the same |
| uSDHC | USDHC1 instance + root clock exposed by bsp 0.6 (**verified**, CHANGELOG); Teensy 4.1 microSD socket is wired SDIO 4-bit to USDHC1 (**verified**, PJRC "SDIO (4 bit data)") | uSDHC1 4-bit internal microSD on GPIO_SD_B1 (D45, **verified** pins file) | Good, once a driver exists (none does; see §2) |
| LPSPI | LPSPI1-4 exposed (**verified**, `board.rs`); the Si4463 module goes on LPSPI4 (pins 10-13) per the existing scaffold | LPSPI1 = radio A, LPSPI2 = radio B (D45) | Same block; one bus on the Teensy vs one-per-radio on the mainboard |
| USB | USB1 OTG (the micro-B port, HS) via `imxrt-usbd` (**verified**); the USB host pins are USB2 (**verified**, PJRC "USB Host 5 pins") | USB1 OTG (`USB1_DP/DN/VBUS` in the pins file, **verified**) with a TUSB320 DRP controller (D39) | Device mode + CDC identical; host/OTG role switching cannot be rehearsed without a breakout on the Teensy's USB2 pads |
| Ethernet | 10/100 ENET + DP83825 RMII PHY (**verified**, PJRC), 50 MHz RMII reference; MDIO on the MCU | ENET_1G RGMII (**verified**, pins file) | Weak: `imxrt-enet` 0.1.0 states "ENET_1G is not supported" (**verified**, its CHANGELOG). The Teensy proves the MAC driver + stack, not the GbE path |
| eDMA | 32 channels via `imxrt-dma` (**verified**, `board.rs` `CHANNEL_COUNT` array) | eDMA per core domain (**unverified**) | Same driver |
| Debug | No SWD/JTAG pads brought out; programming is via the MKL02 bootloader chip + Teensy Loader over USB (**verified** that PJRC sells the "MKL02 T4.x bootloader chip" and that `imxrt-hal` documents the Teensy 4 as loader-only while the EVKs use a DAP; the "no pads" detail is **unverified** beyond that) | JTAG TCK/TMS on GPIO_LPSR_14/15 (**verified**, pins file), so probe-rs/RTT will work on the mainboard | **This changes the workflow**: no `probe-rs run`, no `defmt-rtt`, no `--catch-hardfault`. Logs go out USB CDC. `src/bin/codec_bench.rs` currently uses `defmt-rtt` and therefore cannot print on a stock Teensy 4.1; it needs the USB logger from `blink_usb_log` (open item, not changed here) |
| Temperature grade | commercial (**unverified**) | industrial (D24) | n/a on the bench |

Bottom line: the Teensy rehearses every *driver* the RT1176 needs (SAI TDM,
FlexIO direct mode, uSDHC, LPSPI, USB device, eDMA, boot-from-NOR runtime) and
the single-core codec budget.  It cannot rehearse the M7/M4 split, GbE, USB
host/OTG role switching, or the 11xx clock tree.

## 2. Rust ecosystem for i.MX RT10xx/11xx (surveyed 2026-09-17)

All versions are the crates.io `max_version` on 2026-09-17, read with
`curl https://crates.io/api/v1/crates/<name>`; feature lists from
`index.crates.io`; coverage from the upstream source on GitHub.

| Crate | Version | RT1062 | RT1176 | What it gives / gaps | Source |
|---|---|---|---|---|---|
| `imxrt-ral` | 0.6.2 (2026-04-12) | yes (`imxrt1062`) | yes (`imxrt1176_cm7`, `imxrt1176_cm4`); also 1011/1015/1021/1051/1052/1061/1064/1189 | Register access for every peripheral incl. FlexIO, uSDHC, ENET, SAI; `rt` feature = interrupt table | https://github.com/imxrt-rs/imxrt-ral (README chip list, **verified**) |
| `imxrt-hal` | 0.6.0 (2026-07-26) | yes (`imxrt1060`) | yes (`imxrt1170`) | Common drivers on every chip: `lpspi` (blocking + eh1 `SpiBus` + DMA futures), `lpuart`, `lpi2c`, `gpt`, `flexpwm`, `ccm`. Chip drivers for 1060: `adc, dcdc, dma, gpio, ocotp, pit, sai, snvs, tempmon, trng`; for 1170: `dma, gpio, ocotp, pit, sai, snvs, usbphy, ccm_11xx`. **No FlexIO driver, no uSDHC driver, no ENET driver** in the HAL. 0.6 removed type states (breaking vs the 0.5 the lock file had) | https://github.com/imxrt-rs/imxrt-hal (`src/chip/imxrt1060.rs`, `imxrt1170.rs`, CHANGELOG, **verified**) |
| `imxrt-rt` | 0.1.8 (2026-04-12) | yes (`Family::Imxrt1060`) | yes (1170 EVK is a supported board in imxrt-hal's `board/`) | Runtime on top of `cortex-m-rt`: FlexRAM bank split, copies `.text` to ITCM / data to DTCM before `main`, links with its own script (`t4link.x` via the BSP, `imxrt-link.x` by default). Needs an FCB static (`teensy4-fcb` for the Teensy; `imxrt-boot-gen` 0.4.0 to write one for the mainboard's NOR) | https://github.com/imxrt-rs/imxrt-rt (lib.rs docs, **verified**) |
| `teensy4-bsp` | 0.6.0 (2026-07-26) | yes | n/a | `board::t41()` brings up clocks (ARM 600 MHz, PERCLK, LPSPI/LPUART/LPI2C/SAI1/USDHC1 roots), hands out `pins`, `gpio1-4`, `pit`, `gpt1/2`, `dma[32]`, `usb` (USB1), `lpspi1-4`, `lpuart1-8`, `lpi2c1/3`, `flexio1-3`, `sai1-3`, `usdhc1`, `flexspi2`; helpers `led()`, `lpspi()`, `lpuart()`, `lpi2c()`; `rt` feature pulls `imxrt-rt` + `t4link.x`. Re-exports `hal`, `ral`, `usbd` (= `imxrt-usbd`), `pins` | https://github.com/mciantyre/teensy4-rs (`src/board.rs`, `build.rs`, **verified**) |
| `teensy4-panic` | 0.3.0 | yes | n/a | Panic handler that blinks SOS on the LED; optional `log` feature | crates.io index, **verified** |
| `teensy4-fcb` | 0.5.0 | yes | n/a | The FlexSPI configuration block for the Teensy's W25Q64 | crates.io, **verified** |
| `imxrt-usbd` | 0.4.2 (2026-06-09) | yes | yes ("all i.MX RT MCUs supported by imxrt-ral") | `usb-device` 0.3 bus (HS or FS); CDC via `usbd-serial` 0.2. Does not touch CCM; the BSP's `t41()` handles USB clocks | https://github.com/imxrt-rs/imxrt-usbd (README, **verified**) |
| `imxrt-log` | 0.2.0 (2026-07-26) | yes | yes (same deps) | `defmt` or `log` frontend over **USB CDC** (`imxrt_log::defmt::usbd`) or **LPUART + DMA** (`imxrt_log::defmt::lpuart`); returns a `Poller` you call from a loop or the USB IRQ. This is the Teensy's replacement for `defmt-rtt` | https://github.com/imxrt-rs/imxrt-hal/tree/master/logging (**verified**) |
| `imxrt-dma` | 0.2.0 | yes | yes | eDMA: unsafe channel API + safe `memcpy`/`read`/`write`/`full_duplex` futures (executor-agnostic) | https://github.com/imxrt-rs/imxrt-dma (lib.rs, **verified**) |
| `imxrt-iomuxc` | 0.3.2 | yes (`imxrt1060`) | yes (`imxrt1170`) | Pad mux/config types the HAL pins are checked against | crates.io, **verified** |
| `imxrt-enet` | 0.1.0 (2026-03-22) | yes (10/100 `ENET`) | ENET (10/100) only; **"ENET_1G is not supported"** | MAC driver implementing `smoltcp::phy::Device` (smoltcp 0.13) + an MDIO (`mdio` 0.1) interface. Does *not* configure clocks, pins, or the PHY | https://github.com/imxrt-rs/imxrt-enet (lib.rs docs + CHANGELOG, **verified**) |
| DP83825 PHY driver | **none** | — | — | crates.io search for `dp83825` returns nothing (**verified**). Generic MDIO helpers exist: `eth-mdio-phy` 0.3.0, `mdio` 0.1.2, `phys` 0.1.0; `eth-phy-lan87xx` covers LAN87xx only. The DP83825 needs only IEEE-standard BMCR/BMSR auto-negotiation plus its RMII reference-clock strap, so a ~50-line MDIO init is expected (**unverified**) | crates.io search, **verified** for absence |
| uSDHC / SD driver | **none** | — | — | crates.io search for `usdhc` finds nothing i.MX-related (**verified**). `embedded-sdmmc` 0.10.0 provides FAT + the `BlockDevice` trait over an SPI-mode or native SD driver; a native uSDHC `BlockDevice` has to be written against `imxrt-ral` (**verified** that none exists in imxrt-hal 0.6) | crates.io search, **verified** |
| FlexIO driver | **none** in the HAL | RAL only | RAL only | `ws2812-flexio` 0.3.0 (2024) is the one published FlexIO user and a pattern reference for shifter/timer setup over the RAL; the direct-mode `BitPort` is a write-it-yourself item (as it was on the RP2350 with PIO) | crates.io search, **verified** |
| SAI driver | in `imxrt-hal` 0.6 | yes | yes | Blocking FIFO (`write_frame_u32/u16/u8`, `read_frame_*`), `enable_dma_transmit/receive`; "up to 32 audio words per frame, 8-32-bit words"; **DMA uses only the lowest-numbered enabled data line per direction** (so SAI1 DATA0+DATA1 for slot A's two lanes means two SAI instances or an IRQ-driven second line — open). Master/slave/BCLK-master modes. No async wrapper; pair with `imxrt-dma` futures. imxrt-hal ships `rtic_sai_sgtl5000.rs` (Teensy Audio Shield) and `rtic_sai_pcm5102.rs` examples | `src/chip/drivers/sai.rs` docs, **verified** |
| `embassy-imxrt` | 0.0.0 on crates.io (name reserved); 0.1.0 in-tree | **no** | **no** | Covers MIMXRT685S / MIMXRT633S only (RT6xx, Cortex-M33). Not for this project | https://github.com/embassy-rs/embassy/tree/main/embassy-imxrt (Cargo.toml + README, **verified**) |
| `embassy-nxp` (git only, unpublished) | 0.1.0 in-tree, last commits 2026-08-28 | partial (`mimxrt1062`) | no | Chip features `mimxrt1011`, `mimxrt1062` (+ LPC55). For rt1xxx it has **GPIO and a PIT `embassy-time` driver only** — `spi`, `usart`, `dma`, `adc`, `pwm` are `#[cfg(lpc55)]`. Uses a git `nxp-pac`, not `imxrt-ral`, so it does not compose with `imxrt-hal`. Examples: `blinky.rs`, `button.rs` for the 1062 EVK | `embassy-nxp/src/lib.rs`, `Cargo.toml`, `examples/mimxrt1062-evk` (**verified**) |
| `embassy-executor` | 0.10.0 | yes (`platform-cortex-m` is chip-agnostic) | yes | Thread + interrupt executors work on any Cortex-M; nothing i.MX-specific needed. Already used by every profile here | crates.io + repo lock, **verified** |
| `embassy-time` | 0.5.1 | needs a driver | needs a driver | **No published `embassy-time-driver` for the imxrt-rs stack.** Options: (a) write a PIT- or GPT-based `embassy_time_driver::Driver` (~100 lines) in this board crate; (b) take `embassy-nxp`'s `time_driver/pit.rs` as a reference (it targets `nxp-pac`, so copy the approach, not the code) | embassy-nxp `Cargo.toml` `time-driver-pit`, **verified** |
| `embassy-net` (repo uses 0.9) | 0.9 | — | — | `imxrt-enet` implements `smoltcp::phy::Device`, not `embassy_net_driver::Driver`; an adapter (or running smoltcp directly, as imxrt-enet documents) is required to reuse `pico2_net_spike`'s embassy-net code | **verified** from both crates' APIs |
| `cortex-m-rt` / `cortex-m` | 0.7.5 / 0.7.7 (lock) | yes | yes | `imxrt-rt` re-exports `cortex-m-rt`'s `entry`/`interrupt`; `teensy4-bsp` enables `critical-section-single-core` | **verified** |

The two ecosystem gaps that matter for the ladder: **no uSDHC driver** and
**no FlexIO driver** exist anywhere; both are RAL-level work.  The two that
matter for the product: **no ENET_1G support** in `imxrt-enet`, and **no
`embassy-time` driver**, so the async runtime this repo is built on needs a
small piece of board-crate code before any existing `core/` runtime task can
run on the i.MX.

## 3. Toolchain path (checked on this machine, 2026-09-17)

- Target: `thumbv7em-none-eabihf` is already installed (`rustup target list
  --installed`), the same triple the nRF T114 uses.  The i.MX RT M7 is
  Cortex-M7 with FPv5 double precision; `thumbv7em-none-eabihf` only assumes
  single-precision hard-float, so `f64` math is soft (**unverified** whether
  it matters; the codec is fixed-point).
- Linker script: `teensy4-bsp` (`rt`) needs `-Tt4link.x`, emitted by
  `boards/teensy41/build.rs`; the shared `.cargo/config.toml` only adds
  `-Tdefmt.x` for this triple (done in commit 8527c45).
- Hex conversion: `rust-objcopy` (cargo-binutils 0.4.0, `llvm-tools` component)
  and `arm-none-eabi-objcopy` are both installed.  `rust-objcopy` only works
  from inside the repo (the `llvm-tools` component is on the pinned 1.95.0
  toolchain, not on the default `stable`); both tools produced an identical
  68,448-byte `.hex` from the L0 ELF this session.
- Loader: `teensy_loader_cli` is **not installed**; `brew info
  teensy_loader_cli` shows formula 2.3 (bottled) available.  Its Teensy 4.1
  MCU switch is `--mcu=TEENSY41` (**verified**, PJRC loader_cli page).  The
  Teensy Loader GUI (with Teensyduino) is the alternative.
- Boot: the RT1062 ROM boots from the QSPI NOR via the FCB
  (`teensy4-fcb`); `imxrt-rt` copies the image into ITCM/DTCM at reset.
  The MKL02 bootloader chip owns the Program button and writes the NOR over
  USB (**verified** that the part exists and is "pre-programmed Teensy 4.x
  bootloader"; internal protocol details **unverified**).  Pressing the
  button (or `teensy_loader_cli -s` soft reboot from a running sketch, which
  our firmware does not implement) enters program mode.
- Logs: `defmt` frames over USB CDC (`imxrt-log`).  The host side is
  `defmt-print -e <elf>` reading the serial device; `defmt-print` is **not
  installed** (`cargo install defmt-print`, matching defmt 1.x).  With
  `DEFMT_LOG=info` from `.cargo/config.toml`.
- No `probe-rs`, no `cargo xtask run` (its runner is probe-rs) for this board.

## 4. Bring-up ladder

Each rung names the binary, the crates, what "done" looks like, and what is
unverified going in.  Rungs are ordered so each one adds exactly one new
peripheral.

### L0 — blink + defmt over USB CDC (`src/bin/blink_usb_log.rs`, in tree, **builds, not flashed**)

- `teensy4-bsp 0.6` (`rt`), `imxrt-log 0.2` (`defmt` + `usbd`), `teensy4-panic 0.3`.
- Blocking `main`: PIT channel 0 paces a 1 Hz toggle on pin 13; `poller.poll()`
  runs every loop iteration with USB interrupts disabled (the pattern of
  imxrt-hal's `hal_logging.rs`).
- Done when: LED blinks and `defmt-print` shows `tick N` lines.
- Unverified: USB CDC enumerates with polling from a tight loop (the HAL
  example does exactly this, so expected to work); the SOS-on-panic from
  `teensy4-panic` if something is wrong.
- Also here: switch `codec_bench.rs` from `defmt-rtt` to the same USB logger
  so the D40 streams-per-core number can actually be read out.

### L1 — USB CDC as an application channel

- Same USB stack, but built by hand: `imxrt_usbd::BusAdapter` + `usbd-serial`
  0.2 + `usb-device` 0.3, with `USB_OTG1` interrupt-driven polling (the
  `rtic_defmt_usb_log.rs` shape, minus RTIC).  Splits "logging" from "a
  control-API transport" (what `pico2_net_spike` does over CDC-NCM on the
  Pico).
- Done when: a host script echoes bytes through the second CDC interface while
  defmt keeps flowing.  A composite device (CDC-ACM log + CDC-ACM control, or
  CDC-NCM) is the mainboard's USB-device role from D39.
- Unverified: `imxrt-log` and a user `BusAdapter` cannot share USB1; L1 must
  build its own composite and move the defmt frontend onto it (imxrt-log's
  buffer is single-consumer — `defmt-bbq` is the drop-in, as the bsp example
  shows).

### L2 — LPSPI4 to an Si4463 module — **DONE 2026-09-20 (PART_INFO 0x4463 rev 0x11 ROM 3 on an AS10-M4463D; `src/main.rs`)**

- Wiring as run: SCK p13, MOSI p11, MISO p12, CS p10 (GPIO, software CS), SDN p9, nIRQ p6 (unused), 3V3/GND;
  module GPIO0-3 open (GPIO2/3 drive the module's antenna switch, firmware sets RX_STATE/TX_STATE later).
  Note pin 13 is *also* the LED: LPSPI4 SCK and the LED share it (**verified**,
  `board.rs` LED = P13 and the `lpspi()` doc example uses `sck: pins.p13`), so
  once SPI is up the LED is not usable as a status light — move status to
  another GPIO or accept the SCK flicker.
- Fill `board_init()` with the 0.6 API: `board::lpspi(lpspi4, LpspiPins{..}, 1_000_000)`
  (blocking, eh1 `SpiBus`), `gpio2.output(pins.p10)` for CS, `gpio2.output(pins.p9)` for SDN.
  The existing `BlockingAsyncSpi` + `block_on` glue then drives the async
  `osrf-radio-si446x` driver unchanged.
- First run a MOSI→MISO loopback with no radio (the guide's step 3).
- Done when: `part_info() == 0x4463`, then a packet-mode TX/RX against a
  known-good Pico 2 node with the WDS table.
- Unverified: `Lpspi::with_pins` default mode/polarity match what the Si4463
  wants (mode 0), and the 0.6 `disabled(|spi| spi.set_clock_hz(..))` shape
  the BSP helper uses.

### L3 — FlexIO direct-mode `BitPort` — **DONE 2026-09-17 (loopback PASS, 0 errors in 16 Mbit at 1.000 Mb/s; TX must be pin-clocked, see flexio_loopback.rs)** (the pack link; the D40 reason for the i.MX)

- Implements `osrf_stream::phy::BitPort` (`core/stream/src/phy.rs`: `write(&[u32])`,
  `read(&mut [u32]) -> usize`, MSB-first 32-bit words) the way
  `boards/pico2/src/direct.rs` does with PIO.  The FlexIO design from the guide:
  one timer in counter mode clocked by the chip's DATA_CLK pin (Si4463 GPIO1),
  one shifter in receive (or transmit) mode on the DATA pin (GPIO0), reload
  every 32 edges, eDMA (`imxrt-dma` 0.2) draining/refilling `SHIFTBUF` into a
  ring, `read`/`write` awaiting the DMA half/complete futures.
- No HAL driver: write it against `imxrt_ral::flexio` registers; take
  `ws2812-flexio` as a worked example of RAL-level FlexIO shifter/timer setup.
  The BSP leaves the FlexIO1/2 root clock unset (**verified**); set it via
  `hal::ccm` first.
- Pins: any FlexIO1-capable Teensy pins for DATA and DATA_CLK (the exact pin
  choice is open; the RT1176 uses FlexIO1 D00-D03 on EMC_B1, D45).
- Done when: the `pico2_stream_loop`-equivalent (jumpered clock/data, no
  radio) passes, then `Si446xStreamPhy::new(radio, port, cfg)` streams the
  `dual` carrier against a Pico 2 pack.  Drain each radio in its own task
  (the diversity lesson).
- Unverified: FlexIO timer "external clock" input can be the pin rather than
  the FlexIO clock (the RM's timer modes support pin-clocked counters — from
  memory); edge polarity (the same scope check `direct.rs` calls out).
- This rung is the one that needs an executor.  Introduce `embassy-executor`
  0.10 (`platform-cortex-m`, thread executor) plus a PIT-based
  `embassy-time-driver` written in this crate (R-Teensy-3); the DMA futures
  from `imxrt-dma` are executor-agnostic and will run under it.

### L4 — SAI1 TDM out to a breakout — **PASS 2026-09-17 as a loopback** (16x16 TDM, BCLK 12.288 MHz, 0 errors); a breakout/DAC listen test remains optional

- `imxrt-hal 0.6` `sai` driver; BSP already runs the SAI1 root clock and Audio
  PLL (**verified**, CHANGELOG 0.5.2).  Start with the Teensy Audio Shield rev D
  (SGTL5000 on I2S, `drivers/audio/sgtl5000` + LPI2C1 on pins 18/19) exactly as
  imxrt-hal's `rtic_sai_sgtl5000.rs` does, then switch the frame to the slot
  contract's TDM (16 ch/lane at 12.288 MHz, D26; the driver allows 32 words of
  8-32 bits per frame, so 16x32-bit fits).
- DMA: `enable_dma_transmit` + `imxrt-dma` `write` future; only the
  lowest-numbered enabled data line is DMA-fed per direction (**verified**), so
  the second lane of slot A (D45) either goes on a second SAI instance for the
  test or is fed by the FIFO-request IRQ — decide at the mainboard.
- Done when: a 1 kHz tone appears on the shield's headphone jack, then a
  scope shows the TDM frame (BCLK 12.288 MHz, FS 48 kHz, 16 slots) on a
  breakout.  Then SAI2 slaved to SAI3's clocks to measure the D45 frame-offset
  question.
- Unverified: the SAI driver's `Mode::Master` with an MCLK output on the
  Teensy's MCLK pin (23) matches the shield's expectation; TDM slot masks
  (the driver exposes the low-level FIFO/config registers, so it can be
  patched if not).

- Status 2026-09-17: `src/bin/sai_loopback.rs` **builds, not run**.  The hal's
  `sai` driver does take an arbitrary word/frame size, so no RAL rewrite:
  `split(16, 16, Packing::None, cfg)` with RX as clock master (pins 21/20, the
  Audio-Library arrangement) and TX synchronous; only SYWD is patched to a
  1-BCLK frame-sync pulse.  PLL4 is reconfigured to 786.432 MHz (the bsp sets
  it for 44.1 kHz) for MCLK 24.576 / BCLK 12.288 MHz.  Note D26 fixes the lane
  at 16 ch x 12.288 MHz, i.e. 16-bit slots; `SLOT_BITS = 32` is the 24.576 MHz
  variant D26 rules out.

### L5 — uSDHC1 microSD

- bsp 0.6 exposes `usdhc1` and its root clock (`USDHC1_FREQUENCY`); pin mux and
  the driver are "left to the caller" (**verified**, CHANGELOG).  Write a
  native 4-bit uSDHC `embedded_sdmmc::BlockDevice` over `imxrt_ral::usdhc`
  (CMD0/8/55/ACMD41/2/3/7/16, then CMD17/18/24/25 with the ADMA2 or simple
  PIO data path) and put `embedded-sdmmc` 0.10 on top.  An SPI-mode shortcut
  is not available: the socket is wired to USDHC1's pads (**verified** SDIO
  wiring; whether those pads have an LPSPI ALT is **unverified**, and moot on
  the mainboard where the card sits on uSDHC1 by D45).
- Done when: `embedded-sdmmc` lists a FAT32 root and reads a file; the same
  driver ports to the RT1176's uSDHC1 with instance/pin changes.
- Since D45 makes the card optional at runtime, this rung can slip behind L6
  without blocking the product firmware; it stays in the ladder because the
  card doubles as the unbrick path.

### L6 — Ethernet (ENET + DP83825) — **verified to link-down 2026-09-17** (PHY IDs match, MAC up, 0 errors; link-up/ping pending a cable)

- `imxrt-enet 0.1.0` + `smoltcp 0.13`.  Firmware must: set the ENET root/ref
  clock (the DP83825 on the Teensy is RMII with the 50 MHz reference; whether
  the MCU sources it on `ENET_REF_CLK` or the PHY's crystal is **unverified**
  — check the Teensy 4.1 schematic), mux the RMII + MDIO pads, reset the PHY,
  auto-negotiate over MDIO (no crate; write the DP83825 bring-up on the
  `mdio::Read/Write` the driver implements), `enable_rmii_mode(true)`,
  `enable_mac(true)`.
- Done when: DHCP + a TCP status responder (port `pico2_net_spike`'s responder
  onto smoltcp, or write an `embassy-net-driver` adapter around `Enet`).
- What it proves for the mainboard: the MAC driver, buffer descriptors, and
  the network stack.  What it does not: ENET_1G/RGMII (unsupported by
  `imxrt-enet` 0.1.0, **verified**).  See open question Q4.

- Status 2026-09-17: `src/bin/enet_linkdown.rs` **builds, not run**.  It
  follows PJRC's `teensy41_ethernet.ino` (fetched) for the Teensy-specific
  parts: PHY reset = GPIO_B0_14, PHY power = GPIO_B0_15, RMII on
  GPIO_B1_04..11 (ALT3, B1_10 = `ENET_REF_CLK` ALT6+SION, the MCU **sources**
  the 50 MHz reference from PLL6 `DIV_SELECT=1` with `GPR1[ENET1_TX_CLK_DIR]=1`
  — this settles the "ENET_REF_CLK or PHY crystal" question above: the DP83825I
  is strapped RMII *follower* by the pull-up on RX_D1), MDC/MDIO on
  GPIO_B1_14/15 ALT0, CCGR1[CG5], and the six ENET `SELECT_INPUT` daisy values.
  PHY IDs expected `0x2000`/`0xA140` (TI SNLS638C, fetched).  `imxrt-enet`
  0.1.0 + `smoltcp` 0.13 (`default-features = false`) + `static_cell` are the
  new deps; rings live in DTCM statics (bsp links `.bss` there; no D-cache is
  enabled by `imxrt-rt`/bsp, so no maintenance is needed).  Assumed: the MDIO
  clock is IPG (150 MHz).  With no cable the log should read `link DOWN`,
  `rx_frames=0`, `errors=0`; with a cable, `LINK UP 100M full` and pings to
  192.168.7.2 answered.

### L8 — FlexSPI NOR storage (D39 tier 1) — **PASS 2026-09-17** (JEDEC EF 70 17 = W25Q64JV-IM; settings journal + slot table on the boot NOR verified)

- Status 2026-09-17: `src/bin/nor_storage.rs` **builds, not run**.  No HAL
  driver exists (checked imxrt-hal 0.6), so it is `imxrt-ral` on `FLEXSPI1`:
  IP commands through LUT sequences 12..15 (the FCB's own occupy 0..11), the
  8-byte FIFO watermark flow from the RT1170 RM, `MCR0[SWRESET]` after every
  program/erase — the same recipe PJRC's `teensy4/eeprom.c` runs on this
  chip.  Two facts that shape it: (1) all code runs from ITCM and `.rodata`
  from OCRAM (bsp `build.rs` + imxrt-rt defaults, confirmed in the ELF), so
  XIP only happens during the boot copy and erase/program cannot stall the
  CPU; (2) the bsp's `teensy4-fcb` declares a **2 MB** flash
  (`flash_size(A1, 0x0020_0000)`), so `FLSHA1CR0[FLSHSZ]` must be widened to
  8 MB before touching anything above 2 MB.  Region map in the file: image
  0–2 MB reserved, slots A/B 2.5 MB each, slot table 0x700000, settings
  0x710000, PJRC's EEPROM-emulation area at 0x7C0000 left alone.
  Unverified: the W25Q64JV datasheet itself (JEDEC `EF 40 17`, 0x0B dummy
  count, timings are from common references and PJRC's code), the exact FCB
  byte offsets used only for logging.

### L1 status (2026-09-17)

- `src/bin/usb_config.rs` **builds, not run**: a two-port CDC-ACM composite
  (defmt log + text commands) on USB1, built from imxrt-usbd/usb-device/
  usbd-serial with a hand-rolled bbqueue defmt logger (`defmt-bbq` pins
  defmt 0.3).  `imxrt-log` cannot share its device, so the alternative — keep
  imxrt-log and put commands on LPUART6, Teensy pins 0 (RX1) / 1 (TX1) — is
  delivered as `src/bin/uart_config.rs` (**builds, not run**), the shipped
  shape if the composite misbehaves.  `usb_config` revs 1-2 enumerated on
  macOS with no port; the cause was usb-device's 128-byte control buffer vs
  the 141-byte two-CDC configuration descriptor (`control-buffer-256` fixes
  it; rev 3 not yet run).  Both bins share `src/config_protocol.rs`.

### L7 (parallel, after L3) — the async runtime

- `embassy-executor` 0.10 thread executor + a PIT `embassy-time-driver` +
  `imxrt-dma` futures = enough to run `runtime/audio` and `core/link_runtime`
  tasks.  Interrupt executors for the radio-drain tasks bind to `FLEXIO1`/`DMA*`
  IRQs via `imxrt-ral`'s `rt` interrupt table.
- Unverified: `embassy-executor`'s Cortex-M interrupt executor with
  `imxrt-rt`'s vector table in DTCM (it relocates VTOR; should be transparent).

## 5. Crate choices (this crate, as of the L0 skeleton)

| Crate | Version pinned | Why |
|---|---|---|
| `teensy4-bsp` | 0.6 (`rt`) | Current; 0.5 in the lock was two majors of `imxrt-hal`/`imxrt-usbd` behind `imxrt-log` |
| `teensy4-panic` | 0.3 | Matches bsp 0.6 |
| `imxrt-log` | 0.2, `default-features = false`, `defmt` + `usbd` | USB CDC defmt; `lpuart` left off (it would pull `imxrt-hal` a second way; enable when a UART console is wanted) |
| `defmt` | workspace (1.0) | Same frames as the rest of the repo |
| `defmt-rtt` | 1.0 (kept for `codec_bench`) | Should go once codec_bench moves to USB (open item) |
| `cortex-m` | 0.7 | via bsp |
| `embedded-hal`, `embedded-hal-async`, `embedded-hal-bus` | workspace | The Si4463 driver's traits |
| `osrf-radio-si446x`, `osrf-app-codec-bench` | workspace | L2 and the codec number |
| (L3+) `embassy-executor` 0.10, `embassy-time` 0.5, `embassy-time-driver` 0.2, `imxrt-dma` 0.2 | not yet added | Added at the rung that needs them |

## 6. Candidate decisions for the owner (proposals, not decisions)

- **R-Teensy-1 — HAL stack for the i.MX prototype and product: `imxrt-ral` +
  `imxrt-hal` + `imxrt-rt` (+ `teensy4-bsp` on the Teensy), not `embassy-nxp`.**
  embassy-nxp covers only GPIO + PIT on the RT1062, is unpublished, and uses a
  different PAC; imxrt-hal covers LPSPI/SAI/DMA/USB/PIT/GPT on both the 1062
  and the 1176 with a stable release train.  Embassy stays as the executor.
- **R-Teensy-2 — Logging on the Teensy is `defmt` over USB CDC (`imxrt-log`);
  `defmt-rtt` is not used on this board.**  The mainboard has JTAG pads
  (pins file), so it can go back to RTT there.
- **R-Teensy-3 — Write the `embassy-time` driver (PIT, 1 MHz tick) in
  `boards/teensy41`, sized to port to the RT1176 PIT.**  ~100 lines; the
  alternative (embassy-nxp) is rejected by R-Teensy-1.
- **R-Teensy-4 — The FlexIO direct-mode `BitPort` is written against the RAL
  in the board crate, one shifter+timer+DMA-ring per radio, instance-generic
  so the RT1176 (FlexIO1 D00-D03) reuses it.**  Mirrors `boards/pico2/src/direct.rs`.
- **R-Teensy-5 — uSDHC is a write-it-yourself driver, scheduled after
  Ethernet unless the SD-as-unbrick path (D45) is needed for the rev B
  bring-up.**
- **R-Teensy-6 — Because `imxrt-enet` 0.1.0 does not support ENET_1G, the
  mainboard either (a) budgets a GbE driver extension to `imxrt-enet` (the
  ENET_1G block is a different IP — 10/100 ENET vs the 1G ENET vs the
  ENET_QOS — **unverified** which of the three the driver would extend to),
  or (b) routes the 10/100 `ENET` RMII to the PHY instead of ENET_1G RGMII on
  the rev B.**  This is a pin-map question that must be settled before the
  mainboard is sent out.

## 7. Open questions for the owner

- **Q1 (pins).** Which Teensy pins for the Si4463 direct-mode DATA/DATA_CLK
  (must be FlexIO1- or FlexIO2-capable), and is the SCK-on-pin-13 LED
  conflict acceptable for L2, or should the module move to LPSPI1/3?
- **Q2 (Ethernet on the product).** Accept R-Teensy-6 (a) or (b)?  The
  answer changes `hardware/tools/imxrt1176_pins.py` (RGMII on DISP_B1 today)
  and the PHY part.
- **Q3 (SD scope).** Is the uSDHC driver wanted on the Teensy at all, given
  D45 makes the card optional and the mainboard will have JTAG for unbrick?
- **Q4 (async runtime timing).** Should the PIT `embassy-time` driver come
  before L2 (so the radio bring-up uses the real async path from the start)
  or after L3 as laid out here (blocking `block_on` for L2, matching the
  existing scaffold)?
- **Q5 (USB composite).** For D39's "device mode for config-from-a-laptop",
  CDC-ACM (serial) or CDC-NCM (Ethernet-over-USB, as `pico2_net_spike` uses)?
  It decides what L1 builds.
- **Q6 (codec_bench).** OK to switch `src/bin/codec_bench.rs` to the USB
  logger (it cannot print over RTT on a stock Teensy 4.1)?  Not changed in
  this pass.
- **Q7 (Teensy 4.1 SWD).** Does the owner want to attempt the hardware mod
  for SWD (unverified feasibility) or accept USB-only bring-up until rev B?
