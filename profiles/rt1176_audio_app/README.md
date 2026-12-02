# rt1176_audio_app: first i.MX RT1176 audio bring-up (VisionCB carrier)

**Status: boots on the board (2026-10-15).** Written before the SoMLabs VisionSOM-RT1176 and its
VisionCB-RT1176-STD v1.2 carrier arrived (2026-10-13); every register value is from a data sheet,
NXP's SDK or the carrier schematic, cited where it is used. On the board [measured 2026-10-15]:
the image boots from the QSPI NOR (W25Q128FW, JEDEC EF 60 18), the USB CDC log comes up, the
audio PLL locks (ctrl 0x20002000), the NAU88C22 answers and powers up, SAI1 and both DMA channels
run with no SAI or DMA error. Jacob heard the 1 kHz tone on J600 and the microphone loopback
(S801-S804) [by ear]. SAI1 runs at 48 kHz: [the clock checks below](#clock-checks-measured-2026-10-15);
the log's old "2000 halves/s expected" was wrong (a half is 1 ms: 1000/s). The codec's I2C:
[codec bus](#codec-bus-measured-2026-10-15). Not yet checked: the scope points, the buttons
beyond the loopback toggle. Flashing and USB updates: [below](#flashing-and-updating-measured-2026-10-15).

What the firmware does, in order:

1. FlexRAM/stack set-up (imxrt-rt), code copied to ITCM; the boot block for the VisionSOM's
   QSPI NOR is in the image (`osrf_board_rt1176::fcb::VISIONSOM_QSPI`).
2. GPT1 at 1 MHz from the 24 MHz crystal (delays, heartbeat, defmt timestamps).
3. The logger: defmt over USB1 CDC (`log = "usb"`, default) or LPUART2 (`log = "uart"`).
   The boot log prints the M7 and bus clock roots the boot ROM left, and whether it left the
   D-cache on (it is turned off: the DMA buffers are in OCRAM).
4. The audio PLL at 393.216 MHz, SAI1's root at /32 = 12.288 MHz = 256 x 48 kHz, routed to the
   MCLK pad (IOMUXC_GPR GPR0).
5. LPI2C5 at 100 kHz behind `src/i2c_guard.rs` (the controller's first bus-busy window waited
   out, a hand recovery only if the bus stays busy, a deadline on every transaction; up to 10
   tries 20 ms apart, the attempt logged); the NAU88C22 (0x1A) checked by its device ID (R63 =
   0x01A) and powered up per its data sheet: I2S slave, 24-bit, MCLK direct, DAC to the
   headphones at -6 dB, the microphone through the PGA (+6 dB, +20 dB boost) to the ADC, MICBIAS 0.75 x VDDA.
6. SAI1 as the I2S master (BCLK 3.072 MHz, FS 48 kHz), TX and RX by eDMA channels 0 and 1 in
   1 ms ping-pong halves. Boot: a 1 kHz tone at -20 dBFS on both channels of J600. Any of
   S801-S804 toggles to microphone -> headphones (2 ms of buffering) and back.
7. LEDs: USER LED 2 (green) blinks at 1 Hz; USER LED 1 (amber) on = loopback; USER LED 3 (red)
   on = the codec did not answer, a DMA error, or a panic. Once a second the log reports
   halves handled (1000/s expected), the microphone's peak, SAI1's TCSR/RCSR, eDMA ES and the
   codec's attempt; every 10 s the frame rate, the CCM's clock measurements and the boot's I2C
   findings (`src/rate.rs`; repeated because the boot lines are often gone before a host opens
   the port).

Build (from the repo root):

```sh
cargo xtask build rt1176_visioncb        # log over USB CDC
cargo xtask build rt1176_visioncb_uart   # log over LPUART2 (J903)
# or directly:
OSRF_PROFILE=$PWD/configs/rt1176_visioncb.toml \
  cargo build --release --target thumbv7em-none-eabihf -p osrf-profile-rt1176-audio-app
rust-objcopy -O binary target/thumbv7em-none-eabihf/release/audio_rt1176 audio_rt1176.bin
```

The `.bin` starts at 0x3000_0000 (FCB at +0x400, IVT at +0x1000) and is written to the NOR at
0x3000_0000 as is. Build this crate on its own (`-p`): a single cargo invocation that also
builds a Teensy crate fails, because imxrt-ral and imxrt-hal take exactly one chip feature
(1062 vs 1176) per build. `cargo run` does not work: the workspace's runner for this target
triple is the nRF52's.

## Pin maps

`pinmap = "visioncb" | "osrf_mainboard"` in the profile selects the map (`build.rs` ->
`cfg(osrf_pinmap)`, as the Teensy pack does). Both maps live in `osrf-board-rt1176`
(`boards/rt1176/src/pinmap/`) and are compiled, with their compile-time pad checks, in every
build of that crate. This app accepts only `visioncb`: it drives the carrier's codec, which our
mainboard does not have.

The compile-time checks: a peripheral role's pad must carry that signal in NXP's mux table
(`boards/rt1176/src/pads.rs`, transcribed from the SDK's `fsl_iomuxc.h`, each entry's mux and
pad-control addresses cross-checked against imxrt-iomuxc's pad type at compile time); a GPIO
role's pad must be on the GPIO port the firmware drives it on; a radio bit-port pad must be a
FlexIO2 line. A wrong pad fails the build (tried: a wrong port, a wrong signal and a wrong mux
address each failed as expected).

### `visioncb`: SoMLabs VisionCB-RT1176-STD v1.2

From the carrier schematic (sheets 04, 09, 11, 12) and CONTRACTS.md section 1.

| Role | SO-DIMM pin | Pad | Function | On the carrier |
|---|---|---|---|---|
| MCLK | 60 | GPIO_DISP_B2_03 | SAI1_MCLK (out) | NAU88C22 MCLK |
| BCLK | 68 | GPIO_DISP_B2_05 | SAI1_RX_BCLK (out) | NAU88C22 BCLK, TP603 |
| FS | 66 | GPIO_DISP_B2_04 | SAI1_RX_SYNC (out) | NAU88C22 FS, TP602 |
| TX data | 64 | GPIO_DISP_B2_07 | SAI1_TX_DATA00 | NAU88C22 DACIN, TP601 |
| RX data | 62 | GPIO_DISP_B2_06 | SAI1_RX_DATA00 | NAU88C22 ADCOUT, TP600 |
| I2C SCL | 149 | GPIO_LPSR_09 | LPI2C5_SCL (ALT6) | NAU88C22 SCLK, TP605 |
| I2C SDA | 151 | GPIO_LPSR_08 | LPI2C5_SDA (ALT6) | NAU88C22 SDIO, TP606 |
| console TX / RX | 18 / 16 | GPIO_DISP_B2_10 / _11 | LPUART2 (ALT2) | J903 -> LPC11U35 "DAP/Cons" USB |
| USER LED 1..4 | 145 / 143 / 141 / 139 | GPIO_LPSR_00 / _01 / _04 / _05 | GPIO12 IO00/01/04/05 | amber / green / red / yellow, pad high = on |
| S801 / S802 / S803 / S804 | 20 / 22 / 24 / 26 | GPIO_AD_34 / _35 / _16 / _15 | GPIO10 IO01/02, GPIO9 IO15/14 | to GND via 100R; pad pull-ups |

Codec wiring (sheet 09): every NAU88C22 supply on the carrier's 3.3 V, MODE to GND (2-wire
control, address 0x1A), LHP/RHP to J600 through 100 uF, the microphone on J600 pin 1 biased from
MICBIAS through 2.2 kOhm into LMICP and RMICP, LMICN/RMICN AC-coupled to analog ground.

Radio B on the headers (not mapped yet): its SPI would be the UART1-EXT pins on J802 (GPIO_AD_24..27,
LPSPI2) and DATA/DCLK/SDN/nIRQ the UART3/UART5 pins on J801 (GPIO_AD_30/31/29/28). Radio A's SPI
is SPI4 on J802, but its DATA/DCLK (GPIO_AD_04/05) reach only an RS-485 chip through DNP
resistors, so radio A's bit port is not reachable on the carrier.

### `osrf_mainboard`: our half-rack mainboard (types and constants only; UNTESTED, board not built)

From OpenStageRF-Hardware `design_review_package/CONTRACTS.md` sections 0, 1, 4.1 and
`tools/imxrt1176_pins.py`.

| Role | SO-DIMM pin | Pad | Function |
|---|---|---|---|
| slot B MCLK | 60 | GPIO_DISP_B2_03 | SAI1_MCLK, **input** from the CS2500 via gate U19 |
| slot B BCLK / FCLK | 68 / 66 | GPIO_DISP_B2_05 / _04 | SAI1_RX_BCLK / RX_SYNC |
| slot B IN0 / OUT0 | 62 / 64 | GPIO_DISP_B2_06 / _07 | SAI1_RX_DATA00 / TX_DATA00 |
| slot B IN1 / OUT1 | 110 / 106 | GPIO_DISP_B2_00 / _02 | SAI1_RX_DATA01 / TX_DATA01 (boot-strap pads) |
| slot B MCLK gate | 100 | GPIO_AD_14 | GPIO9_IO13 |
| slot A MCLK | 139 | GPIO_LPSR_05 | SAI4_MCLK (input via gate U24) |
| slot A BCLK / FCLK | 150 / 151 | GPIO_LPSR_07 / _08 | SAI4_RX_BCLK / RX_SYNC |
| slot A IN0 / OUT0 | 152 / 149 | GPIO_LPSR_06 / _09 | SAI4_RX_DATA / TX_DATA (ALT7) |
| slot A IN1 / OUT1 (+ BCLK/FCLK) | 154 / 156 (module) | GPIO_EMC_B2_07 / _08 (_06 / _05) | SAI2 RX/TX data (RX_BCLK/RX_SYNC) |
| slot A IN2 / OUT2 (+ BCLK/FCLK) | 165 / 166 (module) | GPIO_EMC_B2_13 / _14 (_12 / _11) | SAI3 RX/TX data (RX_BCLK/RX_SYNC) |
| slot A MCLK gate | 145 | GPIO_LPSR_00 | GPIO12_IO00 |
| I2C (slots, radio cards, CS2500, TCA9546A) | 86 / 88 | GPIO_AD_32 / _33 | LPI2C1 |
| I2C switch reset | 143 | GPIO_LPSR_01 | GPIO12_IO01 |
| front-panel I2C | 82 / 84 | GPIO_AD_18 / _19 | LPI2C2 (ALT9) |
| radio A SCK / MISO / MOSI / nSEL | 124 / 120 / 122 / 118 | GPIO_DISP_B2_12 / _13 / _14 / _15 | LPSPI4 (ALT9) |
| radio A DATA / DCLK | 94 / 92 | GPIO_AD_04 / _05 | FlexIO2 D04 / D05 |
| radio A nIRQ / SDN | 98 / 96 | GPIO_AD_02 / _03 | GPIO9 IO01 / IO02 |
| radio B SCK / nSEL / MOSI / MISO | 35 / 33 / 29 / 31 | GPIO_AD_24 / _25 / _26 / _27 | LPSPI2 (ALT1) |
| radio B DATA / DCLK | 30 / 28 | GPIO_AD_30 / _31 | FlexIO2 D30 / D31 |
| radio B nIRQ / SDN | 34 / 32 | GPIO_AD_28 / _29 | GPIO9 IO27 / IO28 |
| radio nBOOT | 141 | GPIO_LPSR_04 | GPIO12_IO04 |

Firmware built for one map must never run on the other board: SoMLabs' I2C5 pins are our slot A
SAI4 lines, their console UART2 our slot B nRST (pin 18; pin 16 was slot B LOCK, unassigned since D78), their LED pins our MCLK gates, I2C switch
reset and radio nBOOT (CONTRACTS.md section 1, "the mismatched pairs").

## Jumpers (VisionCB v1.2)

| Jumper | What it does | Setting for this firmware |
|---|---|---|
| J803 | RECOVERY (SO-DIMM pin 57) to GND: boot ROM serial downloader on USB1 | open to run; fitted only to recover / flash over USB (below) |
| J903 | UART2 TX/RX to the on-board LPC11U35 (the "DAP/Cons" micro-USB serial port) | **open** for the default `log = "usb"` build. Fit it only for the `rt1176_visioncb_uart` build. Never fit it with firmware built for `osrf_mainboard` (pin 18 is our slot B nRST there; pin 16, slot B LOCK until D78, is unassigned), nor with our CPU module running mainboard firmware (CONTRACTS.md section 1) |
| J902 | SWDIO/SWCLK/reset from the LPC11U35 to the SOM's debug pins | open when an external probe is on J900 (SoMLabs' how-to connects only the console pins of the on-board chip) |

## Clock checks (measured 2026-10-15)

On the chip, every boot of the 2026-10-15 series (26 boots, USB updates and watchdog resets):

- SAI1 frame rate from the RX DMA's half buffers against GPT1: 47999.68-47999.73 Hz over 10 s,
  once 48004.49 Hz (one half more in the count: the count is +-1 half, +-100 ppm over 10 s),
  47999.80 Hz over 90 s. 1000 halves a second, each 48 frames (two 32-bit words a frame).
- GPT1 (1 MHz from the 24 MHz crystal) against the USB host's frame counter (FRINDEX): -30 to
  -43 ppm, so the GPT1 time base is the crystal's, not off by a factor.
- The CCM's clock observers (CCM_OBS, NXP SDK `CLOCK_GetFreqFromObs`): audio PLL 393.245 MHz
  (+75 ppm on 393.216), SAI1 root (MCLK) 12.2888-12.2890 MHz (+62 to +83 ppm), GPT1 root
  0.99994-1.00019 MHz, M7 root 396.2 MHz (the boot ROM's). Readings move in 256 Hz steps (256
  ppm of GPT1's 1 MHz); the observer's own reference was not looked into. The first reading
  took longer than 20 ms after a slice's start.

Not measured with a scope: TP603 BCLK, TP602 FS.

## Codec bus (measured 2026-10-15)

The details are in `src/i2c_guard.rs`'s module doc. In short: the first bring-up's one
`BUS_BUSY | TRANSMIT_DATA` failure in seven boots is the LPI2C controller's bus-busy window
right after its enable (seen here from 4 to 16-20 us, every boot), now waited out. The Teensy
guard's hand bus recovery before every boot made the NAU88C22 NACK its address once in 27 of 50
boots across the variants tried (the bus was idle; the next read answered; why is not
established); with the recovery run only when the bus stays busy, the codec came up on attempt 1
in 26 of 26 boots (13 USB updates, 13 watchdog resets).

## Flashing and updating (measured 2026-10-15)

What works on this board, no J-Link needed:

1. **First flash, through the carrier's on-board debugger** (the LPC11U35 CMSIS-DAP behind J902,
   probe id 0201800C here) with pyOCD (0.45.1 tested; probe-rs 0.31 times out on this probe) and
   our own RAM flasher (`tools/rt1176_ramflasher`), which drives the boot ROM's FlexSPI NOR API
   (`osrf_board_rt1176::romapi`):

   ```sh
   cargo xtask build rt1176_visioncb
   rust-objcopy -O binary target/thumbv7em-none-eabihf/release/audio_rt1176 audio_rt1176.bin
   tools/flash_rt1176.py --id                      # JEDEC ID: EF 60 18 (Winbond W25Q128FW)
   tools/flash_rt1176.py audio_rt1176.bin --reset  # write, verify, boot it
   ```

   The script builds the flasher, loads it into ITCM, inits the ROM driver from the image's own FCB
   (offset 0x400), backs up the region it will erase to `~/osrf_soak/rt1176_backups/`, erases
   only the 4 KiB sectors the image covers, programs, checks the NOR's CRC-32 against the image
   and reads the FCB/IVT back, then (`--reset`) resets the chip with the debugger out of the way.
   `--boot` only does that reset. For a 41 KB image at 500 kHz SWD: backup 2.2 s, erase 0.7 s,
   program 2.0 s [measured].
2. **Updates over USB, no debugger** (`log = "usb"` builds, `src/update.rs`):

   ```sh
   tools/rt1176_update.py /dev/cu.usbmodemXXXX audio_rt1176.bin [--log target/.../audio_rt1176]
   ```

   The image goes over the log's CDC port into OCRAM2 (up to 512 KiB), is CRC-checked, and only
   then does the firmware stop the audio, erase and program the NOR through the ROM API (with the
   FCB it booted with), CRC-check it, answer the host and reset. Tested A -> B -> A -> B with two
   builds of this app [measured; the transfer of 41 KB took 0.1 s]. A power cut
   between erase and the end of the write leaves no bootable image: re-flash with (1).

   **Dual-core images (branch `rt1176-dualcore`, DUAL_CORE_PLAN.md):** the M7 serves the port
   (product "imxrt_log") for 5 s after boot (8 s in the bench image), then hands USB1 to the
   Cortex-M4: the port goes away and comes back within ~0.3-0.6 s as "OpenStageRF RT1176 (M4)". The
   same tool and protocol work on either core. On the M4 the audio is not stopped: the M4 writes
   the NOR (after erasing and programming a scratch sector at 15 MiB + 64 KiB as a canary) while
   the M7 keeps running from its TCMs, answers `FLASHING` before the write (only the M4 does) and
   resets the chip. Measured 2026-10-15: dc3 -> dc4 and dc4 -> dc4 through the M4 (93 KB; the
   first took 3.2 s end to end). An update that starts inside the boot window is served by the M7 and holds the
   hand-over off. If the host has not configured the M4's USB 10 s after the hand-over, or the M4
   stops, the M7 resets and the next boot keeps USB on the M7 (seen twice on the bench, with the
   first two hand-over images). A host program reading the port must reopen it after the
   hand-over (pyserial kept a stale handle and read nothing).

   **What the updater refuses, and what it does on a failure** (both cores;
   `boards/rt1176/src/image.rs`, mirrored in `tools/rt1176_update.py`, which checks before
   sending):

   - The image: the FCB at +0x400 (tag, version V1.x, serial NOR, 16 MiB on A1 alone, pageSize
     256, sectorSize 4 KiB), the IVT at +0x1000 (header, self pointer 0x3000_1000, entry and boot
     data inside the image, the vector table's SP in DTCM/OCRAM and reset vector in the image),
     the boot data (start 0x3000_0000, size 8 KiB..image length, no plugin), and our image tag at
     +0x600 (`build.rs` writes it into the boot header's empty space after the FCB: "OSRFIMG1",
     the board name "rt1176-visioncb", the image length and its complement), whose board must
     be the running image's and whose length must be the file's. The firmware answers
     `REFUSED <step << 16 | reason>` (step 2) after the CRC check, before anything is erased.
   - The FCB the chip booted with (copied out of the NOR at start-up, so a retry after a failed
     write does not read a half-written NOR): the same FCB check, so a board still on SoMLabs'
     factory block (sectorSize 64 KiB, whose erases skip sectors) is refused (step 9) rather
     than half-erased.
   - A failed write (`FLASH ERR <step> <status>`) no longer resets the chip: the core that wrote
     stays up with USB and takes the update again (on the M7 the audio stays stopped until the
     next reset). After a failure at step 5, 6 or 7 (erase, program, verify) the NOR holds no
     bootable image: send the update again and do not reset or power off the board first.
   - A header or image the host stops sending for 3 s is dropped (`TIMEOUT`), so a host killed
     mid-transfer no longer leaves the updater swallowing the next run's header (or, on the M7,
     holding the hand-over to the M4 off for good). The tool sends its header again after a
     `TIMEOUT`.

   Measured 2026-10-15 on the board through the M4 (this branch's `rt1176_visioncb` release
   image, written over the previous image's USB updater): a Teensy 4.1 image (`audio_teensy`,
   FCB at offset 0) was refused by the tool and, sent anyway (`--no-host-check`), by the
   firmware: `REFUSED 00020002`; the same image with our FCB copied to +0x400 (the case the old FCFB/0xD1 check let
   through): `REFUSED 0002000b` (IVT self pointer); our image cut to half: `REFUSED 00020015`
   (boot data size); cut by 4 bytes: `REFUSED 0002001f` (tag length). In each case no
   `FLASHING`, and the log's uptime and the audio (1000 halves/s) ran on without a reset. A
   transfer stopped after the header and 20000 bytes with the port held open: `TIMEOUT` 3.05 s
   later (the M4's event: 20016 bytes taken), and the next header got `READY`. A host process
   killed mid-transfer: macOS took 6-9 s to close the port or open it again, by which time the
   transfer had timed out, and the next run went through (READY, FLASH OK, reboot). Through
   the M7 in its boot window (port "imxrt_log"): the Teensy image `REFUSED 00020002`; a transfer
   stopped after the header and 20000 bytes: `TIMEOUT` 3.03 s later, the M7's log line (20016
   bytes dropped) at 4.57 s and its hand-over to the M4 at 5.0 s. Updates between two builds of
   this branch (A, B: the profile name differs), six of them, five through the M4 and one
   through the M7's window: FLASH OK with the image's CRC and the board back on the port each
   time; the logs read after four of them show the audio running (1000 halves/s, codec up on
   attempt 1). Not tried: a write failing at steps 3-9 (no way to cause one
   safely), so "no reset after FLASH ERR" is untested on the board.

   **The remaining brick window.** From the first erase (step 5) to the end of the program and
   verify, the NOR holds no bootable image: for a 93 KB image through the M4, part of the
   3.2 s the whole update took (above; the erase-to-verify part was not timed on its own). A
   power cut or reset in that window, or after a `FLASH ERR` at steps 5-7 before a successful
   retry, leaves a board that only the debugger (1) or the ROM's serial downloader (3) can
   recover. Resets that can still happen in that window: the M7's HardFault handler (every
   image) and panic handler (bench image) reset after ~2 s. The M7's watch over the M4
   (`osrf_rt1176_ipc::supervise`) no longer resets once a write has begun until a `FLASH OK`
   (before branch rt1176-handoff-fix it reset when the M4 wrote for over 60 s, and, through a
   stale-beat bug, after any `FLASH OK` or `FLASH ERR` that followed a write of over 2 s:
   RT1176_HANDOFF.md).
3. **Recovery: the ROM's serial downloader.** Opening the log port at 134 baud
   (`tools/rt1176_update.py <port> --sdp`) calls the ROM's `runBootloader(0xEB100000)`, which
   stores its argument in SRC GPR4 and resets with SYSRESETREQ; the next boot serves the
   serial downloader and the board enumerates as "SE Blank RT Family", 1FC9:013D [measured].
   The firmware lets SYSRESETREQ reset the system first (SRC SRMR, see below; without that the
   ROM sat waiting for a reset that never came). NXP's tools (spsdk `sdphost` + their
   flashloader + `blhost`, or MCUXpresso Secure Provisioning) take it from there (not tried);
   `tools/flash_rt1176.py --boot` clears GPR4 and boots the NOR again [measured]. J803
   (RECOVERY) gets the same mode from reset without a working image (not tried). In the
   dual-core images the M4 sees the 134 baud after the hand-over and asks the M7, which makes the
   same call (not tried on the board: it leaves the chip in the serial downloader).
   The VisionCB rack app keeps this request as it is (2026-10-26): unlike a staged image, which
   waits for a confirmation on the front panel or through the control API, the 134-baud request
   is acted on at once and stops the audio, because it is the recovery path. Nobody running a
   show should have a serial terminal connected to the rack's USB port
   (docs/VISIONCB_FIRMWARE_UPDATER.md §8).
   **Untested: a plain power cycle after the serial-downloader entry.** The ROM keeps the request
   in SRC GPR4; whether that register survives a power-on reset (back to the serial downloader)
   or not (the NOR boots) was not looked up in the reference manual and not tried: with the
   on-board debugger unplugged (2026-10-15) a board left in the serial downloader could only be
   brought back with NXP's tools (not tried here) or by reconnecting the debugger
   (`tools/flash_rt1176.py --boot`, measured to clear GPR4 and boot the NOR).

What the bench showed:

- **The debugger's hold on boot.** After a system reset (SYSRESETREQ or WDOG1) with the debug
  port still powered, as pyOCD leaves it, the B0 boot ROM reads the FCB and IVT and then waits in
  a loop at 0x223104 instead of entering the image (it did so for the factory image and ours);
  with the DP power-up requests dropped before the reset, it boots ours [measured each way].
  pyOCD's `mimxrt1170` target also, on every connect, points the M7's reset vector (IOMUXC_LPSR
  GPR26) at that ROM loop, sets SRC SRMR so the M7's SYSRESETREQ resets nothing, and releases
  the M4 (its `target_MIMXRT1176xxxxx.py`); so `pyocd reset` does nothing useful here.
  `flash_rt1176.py --reset/--boot` arms WDOG1 (1 s), turns halting debug off and powers the debug
  port down, and the watchdog's system reset boots the NOR. A USB update's own reset likewise
  needs no debugger session holding the port (`tools/flash_rt1176.py` leaves it powered down).
  After a power cycle with no debugger session, the ROM is expected to boot normally (not tried).
- **Why `pyocd load` failed** ("flash init failure (result code 0x1)", builtin and pack
  algorithms): not established. The algorithms init the ROM driver with an option word
  (0xC0000007 is in pyOCD's builtin algorithm: SFDP probe, 133 MHz) rather than the FCB, after
  pyOCD's trap above; our flasher's `init` with the FCB from the same halted state works.
  [unverified]
- **The FCBs.** Ours (`boards/rt1176/src/fcb.rs`) boots [measured]. SoMLabs' factory block says
  sectorSize 64 KiB with the 4 KiB erase command (0x20) in its LUT: an erase through it skips 15
  of every 16 sectors [measured: an erase of 10 sectors through it left data; the script now
  refuses an FCB whose sectorSize is not 4 KiB]. Its busyOffset 1 polls WEL instead of WIP
  (bit 0, ours); dataValidTime only matters for DQS sampling (both use internal loopback). Both
  put 0x50 (volatile-SR write enable, for QE) at LUT 3, which the ROM uses as WRITE ENABLE before
  every erase/program; `romapi::Nor::enable_writes` puts 0x06 there in RAM after `init`.
- **The ROM NOR API's RAM.** It writes 0x2024_0000..0x2024_02FF (OCRAM1 start) [measured]: our
  `.uninit` audio buffers sat there, so the updater stops the audio first and stages in OCRAM2.
  The dual-core build's linker script starts the M7's OCRAM at 0x2024_1000 instead (build.rs).
- **Backups.** `~/osrf_soak/bench_20261015_visionsom/factory_flash_1MB.bin` is the first 1 MiB as
  shipped; each script run saves the region it erases. To put the factory boot region back:
  `tools/flash_rt1176.py ~/osrf_soak/rt1176_backups/nor_0x0_20261015_122547.bin --fcb audio_rt1176.bin`
  (done once on 2026-10-15; the factory image was not run afterwards).

## Earlier flashing plan (written before the board arrived)

1. **J-Link on J900** (SoMLabs' documented method, wiki "How to flash VisionSOM-RT1176 QSPI
   memory"): 10-pin Cortex debug header, SWD. SoMLabs' JLinkExe script, with our `.bin`:

   ```
   device MIMXRT1176XXX8_M7
   si SWD
   speed 4000
   r
   h
   loadbin audio_rt1176.bin 0x30000000
   r
   exit
   ```

   (The device name is as SoMLabs wrote it; check it against `JLinkExe`'s device list.) The
   SEGGER software is installed on this Mac.
2. **probe-rs** (0.31 here) has a `MIMXRT1170` target (CM7, NVM 0x3000_0000..0x3100_0000,
   16 MiB), so `probe-rs download --chip MIMXRT1170 target/.../audio_rt1176` through a J-Link
   or CMSIS-DAP probe on J900 may work; whether its flash algorithm drives the W25Q128FW is
   unverified. RTT is not used (the log is USB/UART). The carrier's own probe (LPC11U35 behind
   J902) runs firmware we have not identified; if it enumerates as CMSIS-DAP, probe-rs could
   use it.
3. **Serial downloader, no probe**: fit J803, reset (S800). The ROM speaks NXP's SDP protocol on
   USB1 (VID 0x1FC9, PID 0x013D; spsdk's device database for the RT117x). Either NXP's
   MCUXpresso Secure Provisioning Tool (GUI), or by hand with spsdk (`pip install spsdk`):
   `sdphost` writes NXP's flashloader (`ivt_flashloader.bin`, shipped with the SDK / SPT) to RAM
   and jumps to it; the flashloader then enumerates as VID 0x15A2, PID 0x0073 and takes `blhost`
   commands: configure the FlexSPI NOR (`fill-memory` an option word + `configure-memory 9`; the
   option value for this part must be taken from the reference manual's serial-NOR option
   table), `flash-erase-region 0x30000000 <len>`, `write-memory 0x30000000 audio_rt1176.bin`.
   Remove J803 and reset to boot. SoMLabs note that the *Octal* flash variant can only be
   programmed in recovery mode; ours is the QSPI variant (to be confirmed on the delivered
   module).

Reading the log (`log = "usb"`): the board enumerates a CDC port on USB1 after boot.
`cat /dev/cu.usbmodem* | defmt-print -e target/thumbv7em-none-eabihf/release/audio_rt1176`
(as on the Teensy; with the uart build, read the LPC11U35's port at 115200 instead).

## Rust support for the RT1176 (crate versions from Cargo.lock)

| Crate | 1170 support | Used for | Gaps found |
|---|---|---|---|
| imxrt-ral 0.6.2 | `imxrt1176_cm7` feature, full register set | everything by register | none found |
| imxrt-hal 0.6.0 | `imxrt1170` feature: LPI2C, LPUART, LPSPI, GPT, FlexPWM (chip-independent drivers), GPIO, eDMA (32 ch), PIT, SAI, SNVS, USBPHY PLL, CCM clock gates + clock outputs | LPI2C5 (`without_pins`), LPUART2 (`without_pins`), GPIO ports, DMA channel for the UART logger, USB PHY PLL | CCM: no clock-root or PLL configuration for the 1170 (done by register in `boards/rt1176/src/clocks.rs`). SAI driver: its pin-taking constructors need imxrt-iomuxc SAI impls that do not exist for the 1170; it also has `without_pins`, so it could run on our own pad muxing, but SAI1 is set up by register here to keep the Teensy pack's frame set-up exactly (whether the HAL's `SaiConfig` expresses it was not checked) |
| imxrt-iomuxc 0.3.2 | `imxrt1170` pad types and GPIO/FlexIO impls | pad types, GPIO port checks, FlexIO checks | peripheral impls are almost all missing (LPI2C5 only on LPSR_04/05, LPSPI1 only on AD_28..31, LPUART1 only, no SAI); `Config`/`configure()` encode the 1060's pad-control layout, wrong for the 1170. Hence `boards/rt1176/src/pads.rs` |
| imxrt-rt 0.1.8 | `Family::Imxrt1170`: FlexSPI1 at 0x3000_0000, boot header at 0x400/0x1000, FlexRAM, sets the stack pointer the 1170 ROM does not | runtime and linker script | does not enable caches (fine here) |
| imxrt-boot-gen 0.4.0 | `Imxrt::Imxrt1170` | the VisionSOM FCB | no setters for `dataValidTime`/`busyOffset` (left 0, see `fcb.rs`) |
| imxrt-log 0.2.0 + imxrt-usbd 0.4.2 | chip-independent | defmt over USB CDC / LPUART | the USB path on the 1170 (clock gate + PHY PLL as done here) is unverified |
| teensy4-bsp / teensy4-fcb | 1062 only | not used | n/a |

Not in any crate (done here or still open): audio PLL and clock roots (here), the core clock
(ARM PLL + DCDC + FBB: `core_clock.rs`, not yet run on the board), SAI4's LPSR-side DMA and
MCLK direction (open, mainboard only).

## Core clock and the capacity bench

Branch `rt1176-capacity`: the M7 at 798 MHz (ARM PLL, core supply 1.125 V, FBB; the SDK's
`BOARD_BootClockRUN_800M` for the M7 alone, `osrf_board_rt1176::core_clock`), I- and D-cache on
with the audio DMA buffers an uncached MPU region, and `--features capacity-bench`
(`src/bench.rs`): codec, link and SAI-paced rack-load cycles. Not yet run on the board; see
[CAPACITY.md](CAPACITY.md).

## When the board arrives

1. Confirm the module is the QSPI-flash variant (W25Q128FW; SoMLabs also sell an Octal one,
   which needs a different FCB) and check the FCB against SoMLabs' working image if one ships.
2. Flash with the J-Link (J900, J902 and J903 open), USB1 to the Mac, read the log.
3. First lines: the ROM's M7/bus roots and D-cache state; the audio PLL locked (bit 29); the
   codec's ID read. Then TP603 (BCLK 3.072 MHz), TP602 (FS 48 kHz), MCLK on SO-DIMM 60
   (12.288 MHz) on a scope; TP601 data.
4. Headphones on J600: the 1 kHz tone. A press of S801..S804: the microphone.
5. If USB logging stays silent, rebuild with `rt1176_visioncb_uart`, fit J903, read the
   LPC11U35's serial port.
6. Things most likely to need fixing: the USB device bring-up on the 1170; the SAI clocks
   leaving on the RX pads with RX synchronous to TX (the Teensy's arrangement, untried on the
   1170); the NAU88C22 headphone/mic levels; the I2C pull-ups (the bus's resistors are not on
   the codec sheet; the pads' weak pull-ups are on).

## VisionCB USB-A peripheral power

Startup now enables U301 EN2 through SO-DIMM79 / GPIO_AD_12 / GPIO9_IO11,
using `pinmap::visioncb::enable_usb_host_power` before peripheral initialization.
This powers J301 VBUS without requiring a USB host software stack, and is
reapplied at each boot of firmware containing this change. It does not enable
USB1/OTG sourcing. See the [internal power takeoff](../../docs/hardware_guides/visioncb_rack_wiring.md#internal-usb-a-power-takeoff)
for soldering/current limits and the live GPIO readback record. The installed
application was not flashed for the initial temporary debug enable; persistence
of startup enablement awaits that future installation.
