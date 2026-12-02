# i.MX RT (Teensy 4.x) bring-up — the rack processor prototype

The rack must run **4 stereo / 8 mono streams simultaneously** plus 2–4 Si4463
radios in direct mode. The RP2350 does ~2 streams/chip (the codec is ~50% of one
core, see [[codec_fixed_point]]), so the rack is compute-bound. The chosen path is
an **i.MX RT crossover MCU**: prototype on a **Teensy 4.1 (i.MX RT1062**, 1× M7 @
600 MHz), target the **RT1170** (2×: M7 @ 1 GHz + M4, ~2 MB RAM) for the product.
FlexIO is the tiebreaker over STM32 — it is the only non-PIO peripheral that can
clock multiple Si4463 direct-mode bitstreams cleanly.

## What's already portable (verified)

The whole radio + audio stack compiles for `thumbv7em-none-eabihf` (the M7 target
the i.MX RT uses) **with zero changes** — confirmed by building each crate:

| crate | role | builds for M7 |
|---|---|---|
| `osrf-radio-si446x` | Si4463 chip driver, generic over `embedded_hal_async::spi::SpiDevice` + GPIO | ✅ |
| `osrf-phy-si446x-stream` | direct-mode streaming PHY (`Phy` trait impl), generic over the bitstream port `P` | ✅ |
| `osrf-phy-api` | the `Phy` trait | ✅ |
| `osrf-codec` | sub-band ADPCM codec (`sb384as_fx`) | ✅ |
| `osrf-link`, `osrf-stream` | link + stream layers | ✅ |

So **none of the radio/codec/link logic is MCU-specific.** Only two things are:

1. the **board crate** (HAL: SPI, GPIO, clocks, an executor + time driver), and
2. the **direct-mode bitstream port** — `boards/pico2/src/direct.rs` implements it
   with RP2350 **PIO**; the i.MX RT version implements the same `P` port with
   **FlexIO**.

## The port, in order

### 1. Board crate `boards/teensy41`
- HAL: `teensy4-bsp` + `imxrt-hal` (the `imxrt-rs` community stack for the RT10xx;
  `embassy-imxrt` targets RT5xx/6xx, not RT1062, so don't reach for it here).
- Bring up: clocks, a blinking LED, then SPI + the Si4463's SDN/IRQ GPIOs.
- Executor: for the first radio check you do **not** need a full async runtime —
  wrap the HAL's **blocking** SPI as an `SpiDevice` (`embedded-hal-bus`) and drive
  the driver's async methods with `phy_api::block_on` (the poll-once shim in
  `core/phy_api/src/lib.rs:205`). Move to an embassy executor + a GPT-based
  `embassy-time` driver once the radio talks.

### 2. Radio bring-up (no FlexIO yet)
- Instantiate `Si446x::new(spi, sdn, irq, delay)`.
- Read `part_info()` — expect part `0x4463`. This alone proves SPI + power + the
  driver on the i.MX. Then load a WDS property table, set frequency (470 band, see
  [[us_wireless_audio_rules]]) and do a **packet-mode** TX/RX loop against a known-
  good RP2350 node. That validates the whole SPI control path.
- Remember `.without_tcxo()` if the module has a crystal, not a TCXO
  ([[dx_lr30_no_tcxo]]).

### 3. FlexIO direct port (the real work)
- Implement the `P` bitstream port that `osrf-phy-si446x-stream` takes, using
  FlexIO shifters/timers to clock the Si4463 direct-mode data (GPIO0) against its
  recovered bit clock (GPIO1) — the FlexIO analogue of the pico2 PIO program in
  `boards/pico2/src/direct.rs`. Match the 500 µs direct-mode slot timing
  ([[audio_platform_decision]]).
- Drain each radio in its own task with a producer/consumer channel — do **not**
  race two IRQ waits in one `select` ([[diversity_rx_no_select_race]]).

### 4. Audio + streams
- SAI (the i.MX hardware TDM/I2S block) replaces the RP2350 PIO-I2S; the SGTL5000
  driver (`drivers/audio/sgtl5000`) and the Teensy Audio Shield the pico2 bench
  already uses carry over.
- Fan the 8 streams across the M7 (and the M4 on the RT1170). Measure the per-
  stream cost as on the RP2350 (plan R20 / [[pico2_bench_link]]).

## Fast path for tomorrow

`part_info() == 0x4463` over blocking SPI + `block_on` is the first milestone — it
needs only the board crate's SPI, no FlexIO, no async runtime. Get that, then
packet TX/RX, then FlexIO. If the Rust HAL async story fights you, a Teensyduino
sketch with an existing Si446x Arduino library validates the *hardware* in an
afternoon (throwaway — it does not reuse this Rust stack), but the Rust bring-up
above is the one that carries into the product.

## FlexIO direct-mode port outline (step 3)

The streaming PHY (`osrf-phy-si446x-stream`) is generic over a `BitPort`
(`core/stream/src/phy.rs`) — just two async methods over 32-bit words:

```rust
async fn write(&mut self, words: &[u32]) -> Result<(), E>;   // TX: shift out, MSB first
async fn read(&mut self, words: &mut [u32]) -> Result<usize, E>;  // RX: shift in
```

`boards/pico2/src/direct.rs` implements it with **one RP2350 PIO state machine +
DMA** (chip GPIO0 = data, GPIO1 = the chip's bit clock). The i.MX RT version does
the same job with **FlexIO** — a shifter clocked by a timer, fed/drained by eDMA:

**Wiring (unchanged):** Si4463 GPIO0 = DATA, GPIO1 = the recovered/TX bit clock,
each on a FlexIO-capable pin. The chip clocks the bits in both directions
(direct mode), so the FlexIO timer is a *slave* to the chip's clock, not a
generator — this is what makes the timing exact.

**RX (`read`):**
- A **FlexIO timer** in "dual 8-bit baud/bit" *counter* mode with its clock/trigger
  = the DATA-clock pin (GPIO1): it counts 32 external clock edges, then reloads.
- A **FlexIO shifter** in *Receive* mode, input = the DATA pin (GPIO0), shift
  clock = that timer. It samples DATA on each GPIO1 edge, MSB first; on the 32nd
  edge the shifter's `SHIFTBUF` latches a full word and raises a DMA request.
- **eDMA** (imxrt-dma) moves each `SHIFTBUF` word into a ring buffer. `read()`
  awaits the DMA half/full-complete and copies out — same shape as the PIO port's
  `DMA move 32-bit words`.

**TX (`write`):**
- A **FlexIO shifter** in *Transmit* mode, output = the DATA pin (GPIO0), shifting
  MSB first on the same timer clocked by the chip's TX bit clock (GPIO1 as the
  chip's clock output in direct-TX).
- **eDMA** refills `SHIFTBUF` from the caller's `words`. `write()` queues into the
  DMA ring and awaits space — mirrors the PIO `write`.

**Key details to match the PIO port:**
- 32-bit words, **MSB first** (FlexIO `SHIFTCFG`/`SHIFTCTL` shift direction).
- Bit rate is set by the *chip* (the carrier's `air_bits_per_second`), not FlexIO —
  the timer only counts the chip's edges, so there is no rate to program, only the
  32-count reload. This is why FlexIO (external-clocked) is the right fit and a
  free-running SPI/timer scheme is not.
- Drain RX in its own task via a channel; never race two IRQ waits in one `select`
  ([[diversity-rx-no-select-race]]).
- For **diversity** (two radios), instantiate two FlexIO shifter/timer pairs (the
  RT1062 has 3 FlexIO instances; the RT1170 more), one per radio.

A `BitPort` impl (`Si446xFlexIoPort`) wrapping the shifter + DMA rings drops
straight into `Si446xStreamPhy::new(radio, port, cfg)` with no PHY changes.

## Tomorrow — day-1 checklist (radios still shipping)

The Si4463 modules haven't arrived, so tomorrow is the **radio-free** software prep
-- which is most of the de-risking, and it front-loads the one number that decides
RT1062 vs RT1170.

**Radio-free (do these tomorrow):**
1. **Fix the build linker** (README, "the one integration to finish"): move
   `-Tlink.x`/`-Tdefmt.x` out of the shared `.cargo/config.toml` into each board's
   `build.rs`; `boards/teensy41` emits `-Tt4link.x`. Re-verify t114 still links.
2. **Fill in `board_init()`** (teensy4-bsp LPSPI4/GPIO/LED) and get the **LED
   blinking** -- proves the board boots, clocks + runtime are right, and the flash
   toolchain works. No radio needed.
3. **SPI loopback test:** jumper MOSI (p11) to MISO (p12) and run `run()` -- the
   Si4463 `part_info()` read will echo whatever you clock out. This validates the
   whole transport (LPSPI + `BlockingAsyncSpi` + `block_on`) **without a radio**;
   you'll see the bytes come back even though the part id is wrong.
4. **Codec benchmark on the M7 -- the key task.** Port `apps/codec_bench` (or a
   minimal harness) to run `sb384as_fx` on the Teensy and count how many streams
   fit on one 600 MHz M7. This is the number that settles RT1062-vs-RT1170 and
   needs **no radio at all**. Compare against the RP2350 figures ([[codec_fixed_point]]).
5. (Optional) stand up an embassy executor + a GPT-based `embassy-time` driver so
   the async path is ready for the radio.

**When the radios arrive:**
6. Wire the module (SCK→p13, MOSI→p11, MISO→p12, CS→p10, SDN→p9, 3V3/GND); flash
   and watch pin 13 -- fast blink = `part_info() == 0x4463` = radio + SPI alive.
7. WDS property table + 470-band packet TX/RX against a known-good RP2350 node.
8. The FlexIO direct port (outline above).
