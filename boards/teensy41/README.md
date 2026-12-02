# osrf-board-teensy41 — i.MX RT bring-up host

Prototype host for the **rack processor** (D40): a **Teensy 4.1** (i.MX RT1062,
Cortex-M7 @ 600 MHz); the product target is the **RT1176**.  The plan, the
ecosystem survey and the RT1062-vs-RT1176 gap list are in
[BRINGUP_PLAN.md](BRINGUP_PLAN.md); the older port notes are in
`docs/build_guides/teensy_imxrt_bringup.md`.

## Binaries

| bin | rung | what it does | status |
|---|---|---|---|
| `blink_usb_log` | L0 | 1 Hz blink on pin 13 + `defmt` over USB CDC (`imxrt-log`) | **flashed and running 2026-09-17**: `teensy_loader_cli` found HalfKay, programmed 24,312 B; `defmt-print` on `/dev/cu.usbmodem1101` decoded `INFO tick 52/56/60` (one frame per 4 half-second ticks, as coded) |
| `codec_bench` | codec number for D40 | runs `osrf-app-codec-bench` on the M7, results over the USB CDC logger, looping with a 5 s heartbeat | **ran 2026-09-17, DSP path on**: sb384as_fx 1306/1173 cycles per stereo sample; rack side of 4 stereo on 2 carriers = 63 % of one core, 8 mono on 2 carriers = 69 %, all blocks decoded. Stack: `TEENSY4_STACK_SIZE=98304` in .cargo/config.toml, sized from the ELF's frame reservations (`profile()` and the pipeline's static-init temporaries; see lib.rs comments) |
| `radio_partinfo` | L2 | Si4463 `reset` + `POWER_UP` + `PART_INFO` over LPSPI4 (software CS p10, SDN p9), result on the USB log every 2 s | **PASS 2026-09-20 on an Ashining AS10-M4463D**: part 0x4463, chip rev 0x11 (B1), ROM 3, id 0x000f, first try at 1 MHz |
| `si4463_tx` | L2+ | Si446x packet-mode bench transmitter (embassy runtime, LPSPI4 radio, `Si446xConfig::BENCH_470`), now the antenna sweep: 430..510 MHz, PA levels 63 / 25, 8 frames each at 1/s, paired with `pico2_si4463_sweep_rx` (first run: one frame per second against `pico2_radio_rx`) | **over-the-air PASS 2026-09-20**: the Pico decoded every frame, sequence 0..53 with no gap, RSSI -18 dBm across the desk; (the Teensy's USB log looked silent at first: the Pico Debug Probe's UART bridge enumerates as a second usbmodem port; read the Teensy's, not the probe's). `OSRF_TX_MODE=dual_packets` / `dual_sweep`: 60-byte frames at 10/s on the 4-GFSK DUAL table (the sweep cycles the preamble length 8..128 bytes and a 2-GFSK control), paired with `pico2_radio_rx OSRF_RX_CONFIG=dual`: **4-GFSK packet PASS 2026-09-21**, 500/500 frames, 0 CRC errors, RSSI -17 dBm at ~6 ft, after the MODEM_TX_RAMP_DELAY fix in the driver (plan R2) |
| `embassy_blink` | L3/L7 | `embassy-executor` thread executor + an `embassy-time` driver on **GPT1** (1 MHz tick = PERCLK, 64-bit via a period counter); tasks: 1 Hz blink, USB-log polling (yielding), DWT-vs-embassy accuracy in ppm every 5 s | **builds, not flashed** (2026-09-17) — **ran 2026-09-17**: executor + GPT1 `embassy-time` at 1 MHz tick, accuracy task reports 0 ppm vs the DWT on every 5 s check |
| `flexio_loopback` | L3 | FlexIO1 direct-mode bit port looped back: shifter 0 transmits DATA on **pin 2** against the DCLK timer 2 generates on **pin 3**, shifter 1 + timer 1 receive on **pins 4/5** (jumper 2->4, 3->5); LFSR pattern compared bit-exact, per-second sent/received/errors/rate + PASS/FAIL over USB, plus diagnostics (error direction, error position in word, relock phase offset, words-in-lock at unlock, first-error hex dumps) | **first run 2026-09-17 (free-running TX): bit count and rate exact, no under/overruns, ~1.4 % bit errors in bursts, lock lost ~950/s.** Second configuration (pin-clocked TX, `TX_CLOCKING`/`RX_SAMPLE_ON_RISING`/`OUTPUT_PADS_SLOW` consts) **builds, not yet run** — **PASS on hardware 2026-09-17** (pin-clocked TX, pins 2->4 / 3->5): 16,000,576 bits sent = received, 0 errors, 1 lock / 0 unlocks, 1.000 Mb/s, 1 IRQ per word; the free-running I2S-master TX config (kept as `TxClocking::FreeRunning`) slipped ~1.4 % of bits |
| `enet_linkdown` | L6 | ENET + the on-board DP83825I over RMII, brought up PJRC's way (pads, straps, reset/power GPIOs, 50 MHz `ENET_REF_CLK` from PLL6); MDIO PHY ID check (expects `0x2000`/`0xA140`), MAC via `imxrt-enet` 0.1 with rings in DTCM statics, `smoltcp` 0.13 answering ARP/ICMP at 192.168.7.2/24; per-second link status, MIB counters, EIR errors over USB | **builds, not run** (2026-09-17); with no cable expect `PHY ... MATCH`, `link DOWN`, `rx_frames=0`, `errors=0` — **ran 2026-09-17, no cable**: PLL_ENET 0x80202001, DP83825I found at address 0 (ID 0x2000/0xA140 MATCH), MAC enabled, `link DOWN` each second with all counters 0 and EIR=0; link-up + ARP/ICMP at 192.168.7.2 still to be exercised with a cable |
| `nor_storage` | D39 storage tier 1 | FlexSPI1 IP commands: JEDEC ID, FCB chip-size widening 2->8 MB, settings journal (CRC-32 records, erase-on-entry wear walk) + A/B slot table above the image; every page read through the IP and AHB paths and compared | **PASS on hardware 2026-09-17, incl. a power cycle**: W25Q64JV-IM (JEDEC EF 70 17), seq 1 -> seq 2 at page 1 with no erase, boot_count 2, slot table read back, IP/AHB mismatches 0. Rev 1-3 history: FIFO-watermark waits on sub-watermark reads, then a stale RX-FIFO unit after short reads shifting every IP read by 8 bytes (fixed by clearing IPRXWA with the FIFO and popping the padded unit). Persistence must be tested by power cycle -- an upload erases the journal region |
| `usb_config` | L1 | its own USB composite (imxrt-usbd + usb-device + usbd-serial): CDC port 0 = defmt log (hand-rolled bbqueue logger; `defmt-print` works as before), CDC port 1 = line commands (`src/config_protocol.rs`: `help/version/uptime/echo/log/stats`) | revs 1-2 enumerated on macOS 15 with **no port**: root cause found and fixed in rev 3 -- the 141-byte two-CDC configuration descriptor overflowed usb-device's 128-byte control buffer (`control-buffer-256` now on); rev 3 **builds, not run** — **ran 2026-09-17**: two cu.usbmodem ports, 4 interfaces; config port answered help/version/uptime/echo/log/stats (0 unknown, 0 log bytes dropped), log port decodes with defmt-print. Root cause of the earlier no-port failure: usb-device's 128-byte control buffer vs the 141-byte two-CDC descriptor (`control-buffer-256`) |
| `uart_config` | L1 (plan a) | imxrt-log keeps USB1 for the defmt log; the same line protocol on **LPUART6, pins 0 (RX1) / 1 (TX1), 115200 8N1**, echo on | **builds, not run** (2026-09-17); the shipped shape if the composite still misbehaves |
| `sai_loopback` | L4 | SAI1 TDM loopback, the slot bus host side: 16 slots x 16 bits @ 48 kHz (BCLK 12.288 MHz, MCLK 24.576 MHz from PLL4 = 786.432 MHz/32), FS = 1-BCLK-wide active-high pulse one BCLK early, MSB first, change-on-falling/sample-on-rising; RX clock master on **pins 21/20**, TX synchronous; jumper **pin 7 -> pin 8**; per-frame LFSR pattern checked bit-exact per slot, frame rate measured by DWT, FIFO error counts, PASS/FAIL per second | rev 1 (2026-09-17) hit the SOS blink with nothing logged: imxrt-hal 0.6 `pll4::frequency()` panics for any PLL denominator outside 0..2 (it reads DENOM as the post divider); rev 2 computes PLL4 itself, has its own panic handler that logs the panic + last step over USB for 3 s before the SOS, and a flushed `step N` marker before every setup step -- **builds, not run** — **PASS on hardware 2026-09-17** (pin 7->8): 16x16-bit TDM at BCLK 12.288 MHz, 48,000 frames/s, aligned, 0 bit errors; rev 1 panicked in imxrt-hal 0.6 `pll4::frequency()` (reads DENOM as the post-divider; upstream bug, avoided) |

Crate stack: `teensy4-bsp 0.6` (`rt`, links `t4link.x` from `build.rs`),
`imxrt-hal 0.6` / `imxrt-ral 0.6` / `imxrt-rt 0.1.8` under it, `imxrt-log 0.2`
for USB CDC logging, `teensy4-panic 0.3`.

## Build

```
cargo build --release --target thumbv7em-none-eabihf -p osrf-board-teensy41
```

(`--bin blink_usb_log` to build one.)  The crate is a workspace member but not
in `default-members`, so a plain `cargo build` skips it.  The shared
`.cargo/config.toml` adds only `-Tdefmt.x` for this triple; `build.rs` adds
`-Tt4link.x`.

## Flash (no probe: the MKL02 bootloader chip + USB)

1. Convert the ELF to Intel HEX (`rust-objcopy` from cargo-binutils, or
   `arm-none-eabi-objcopy`):

   ```
   rust-objcopy -O ihex target/thumbv7em-none-eabihf/release/blink_usb_log blink_usb_log.hex
   ```

   Run it from the repo root: `rust-objcopy` looks for `llvm-objcopy` in the
   *active* toolchain, and only the 1.95.0 toolchain `rust-toolchain.toml`
   selects here has `llvm-tools`; from another directory it fails with
   "Could not find tool: objcopy".  `arm-none-eabi-objcopy -O ihex ...`
   produces a byte-identical file (checked 2026-09-17 on the L0 ELF).

2. Load it.  Either the command-line loader

   ```
   brew install teensy_loader_cli        # not installed on this machine as of 2026-09-17
   teensy_loader_cli --mcu=TEENSY41 -w -v blink_usb_log.hex
   ```

   (`-w` waits for the board; press the Teensy's program button when asked)
   or the Teensy Loader application from Teensyduino: open the `.hex`, press
   the button.

## Flash persistence tests

A `teensy_loader_cli` / Teensy Loader upload erases the flash below PJRC's
EEPROM-emulation area (the bootloader mass-erases before programming), which
takes `nor_storage`'s settings journal (0x710000) and slot table (0x700000)
with it.  Test persistence across a **power cycle**, not a reflash.

This applies to those early storage benches. The live rack now reserves
0x7C2000..0x7C4000 inside the preserved EEPROM area for its own versioned
name/mix-settings journal (D70). It must survive both reset and normal firmware
upload; test both. That range is exclusively OSRF-owned and must not also be
used through Arduino EEPROM emulation. The older0x7C0000..0x7C2000 journal
is retained read-only as a migration source. The factory recovery sector at0x7FF000
is outside the journal.

## Read the log

The firmware enumerates as a USB CDC serial device.  `defmt` frames come out
raw; decode them with `defmt-print` against the ELF:

```
cargo install defmt-print               # not installed on this machine as of 2026-09-17
cat /dev/cu.usbmodem* | defmt-print -e target/thumbv7em-none-eabihf/release/blink_usb_log
```

`DEFMT_LOG=info` is set in `.cargo/config.toml`.  `cargo xtask run` does not
apply to this board (its runner is probe-rs).

## Bring-up order

See BRINGUP_PLAN.md §4: L0 blink+USB log → L1 USB CDC channel → L2 LPSPI to the
Si4463 → L3 FlexIO direct-mode `BitPort` → L4 SAI TDM out → L5 uSDHC microSD →
L6 Ethernet, with the async runtime (embassy executor + a PIT `embassy-time`
driver) introduced at L3.

## Hands-free flashing

The Pico debug probe's UART TX (GP4, physical pin 6, debugprobe firmware) is wired to the
Teensy's PROGRAM pad, with a shared GND.  A serial break on the probe's UART port (the usbmodem
that is not the Teensy's own) pulls the pad low and the board enters HalfKay, so
`tools/teensy_flash.sh image.hex` starts the loader, sends the break, and the board is
programmed and rebooted with no button press (verified 2026-09-25).

The current rack settings backend (D71) uses keyed two-bank snapshots at
`0x7C4000..0x7D4000` inside the update-preserved EEPROM area. The schema1–3
journals below it are now read-only migration input. See
[storage allocation and transaction rules](../../docs/control/PERSISTENCE.md).
Never allocate another flash user in these ranges or the factory recovery sector.
