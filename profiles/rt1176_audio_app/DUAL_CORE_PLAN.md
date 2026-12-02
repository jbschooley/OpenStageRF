# RT1176 dual-core plan: audio alone on the Cortex-M7, everything else on the Cortex-M4

**Status (2026-10-15, branch `rt1176-dualcore`): bring-up steps 3 and 4 done on the VisionSOM, step 6
partly (NOR writes on the M4 during the M7's capacity bench); steps 5 and 7 not started.** See
[Done and measured](#done-and-measured-2026-10-15). Facts marked [V] were measured or read in a
source; [U] are unverified or estimates. Decision IDs: DC1-DC9.

## Rack control implementation, 2026-10-22

`profiles/rt1176_rack_app` now embeds a separate `rt1176_rack_m4` image.
The M4 owns ADC/panel LPI2C1, semantic UI sessions, catalog generation and
command forwarding. The M7 owns audio/radio, validates/applies commands and
publishes observed state over bounded uncached SPSC queues. ADC capture and
radio peripherals remain exclusively M7-owned. Clock/pad setup stays in M7
boot code. Shared packets are explicitly encoded/versioned; queue-full returns
immediately, retains pending work and never blocks audio.

This is a partial implementation of DC1: USB logging/recovery still runs on M7
below the audio executor. Network/HTTP, persistent settings and the Pico updater
have not been ported to this rack. Do not infer completion of those subsystems
from this split. Build and message tests pass; hardware results belong in the
[rack acceptance notes](../rt1176_rack_app/README.md).

## Goal

The rack's audio and radio path must never miss a deadline because of control work (USB, network,
web UI/API, display, buttons, I2C, flash writes). On the RT1176 the M7 runs the audio path alone,
with no interrupt source other than its own audio DMA, and the M4 runs everything else. Success is
shown by the M7's per-block cycle counts staying put while the M4 is under full control load.

## Why (bench evidence, Teensy 4.1 / RT1062 at 600 MHz, single core)

- 4 stereo mixes on 2 carriers, audio only: 79 % of the core, of which codec + link ~69 % [V,
  rack-load bench 2026-10-13, branch `rack-load-bench`]. Worst block with every mix switching
  stereo domain: 82 % [V, m7-bench + switch-fast].
- All control placeholder loads added on the same core: ~95 % busy, pack clean in 1-5 min checks [V,
  short runs; the 10/30-min runs were in progress].
- A NOR driver that masks interrupts for up to 35 us per command starved the FlexIO radio output
  (32 us per-word deadline): the pack lost ~18 periods per sector erase [V]. The unmasked driver
  was clean [V].
- Reading the time cost 1.3-1.8k cycles before the PERCLK fix (branch `teensy-usb-timer`) [V].

## Split (DC1)

| Cortex-M7 (600 MHz on the internal DCDC; 800 MHz overdrive optional) | Cortex-M4 (400 MHz) |
|---|---|
| SAI TDM in (eDMA), radio bit streams (FlexIO + eDMA, not per-word IRQs) | USB device (log, recovery, config) |
| codec encode, ChaCha20/Poly1305, BCH, framing, per-mix gain, send matrix | Ethernet (ENET RMII, DP83825I), network stack, HTTP/WebSocket/OSC API |
| reads one parameter mailbox per block | display, buttons/encoders, metering presentation |
| interrupts: its own audio DMA only, or none (poll DMA completion per block) (DC2) | I2C: module ID EEPROMs via TCA9546A, ZL30252 clock chip; radio SPI configuration |
| code + hot data in ITCM/DTCM; never executes from flash after boot (DC3) | settings writes to NOR, firmware-update control, logging |

## Rules that keep the M7 deterministic

- **DC2 interrupts per core.** The RT1170 routes each peripheral IRQ to both NVICs [U: confirm in
  the reference manual]; enable each in exactly one core's NVIC. The M7 enables only its audio eDMA
  channel(s) (or none). USB, ENET, LPSPI (display), LPI2C, GPIO, FlexSPI go to the M4.
- **DC3 no flash on the M7 after boot.** Everything the M7 runs or reads is copied to its TCM at
  boot (code, codec tables, link tables). The M4 may then erase/program the NOR without stalling the
  M7. The NOR driver still must not mask interrupts on the M4 for long (see the Teensy finding).
- **DC4 one shared-memory touch per block.** The M7 reads a mailbox (gains, sends, routing, keys
  epoch) and writes meters/stats once per block, in a dedicated OCRAM region (non-cacheable for the
  M7, or cache-maintained). Everything else lives in the M7's own TCM. Messages Unit (MU) only to
  wake the M4; the M7 never waits on the M4. Lock-free single-writer blocks, like
  `osrf_audio::gain::MASTER` (branch `mix-gain`).
- **DC5 DMA engines.** Audio uses the main eDMA; the M4's peripherals use eDMA_LPSR or their own DMA
  (ENET, USB have their own masters) [U: check eDMA_LPSR channel/peripheral reach]. Set eDMA channel
  priorities so audio channels preempt.
- **DC6 clocks and power are owned by the M7's boot code.** The M4 never changes PLLs, clock roots,
  DCDC/overdrive or power modes while audio runs.
- **DC7 FlexIO radio output by DMA.** Replace the per-word IRQ refill with DMA from the radio ring,
  so even a stray hold-off can't starve the radio (also worth doing on the Teensy now).

## Remaining coupling (measure, don't assume)

- AXI/OCRAM bus contention when ENET/USB DMA and the M7's mailbox access coincide [U].
- Shared peripherals the M7 touches (SAI, FlexIO, eDMA registers) behind the same bus bridges as
  M4 peripherals [U].
- Boot: the M7 starts the M4 (SRC/GPR boot address, release reset) [U: register sequence from NXP's
  SDK `MCMGR`/`Prepare_CM4` code].

## Software work (DC8)

1. M4 image: a second Rust build for `thumbv7em-none-eabi(hf)` with its own memory map (M4 TCM, its
   own OCRAM slice), runtime and panic handling; imxrt-rt's RT1170 support covers the M7 — check
   what it offers for the M4 and fill gaps as the board layer did for clocks and pads.
2. Boot sequence on the M7: clocks, copy M4 image to its TCM/OCRAM, set its boot address, release it,
   then start audio.
3. Mailbox crate (no_std, lock-free, versioned layout) shared by both images; the control API's
   `osrf-control` state lives on the M4 and pushes compact parameter blocks to the M7.
4. Move USB logging to the M4 (the M7 writes log records into a ring the M4 drains).

## Bring-up steps on the VisionSOM-RT1176 + VisionCB (DC9)

1. **Single core first** (branch `rt1176-visioncb`): boot, clocks, the NAU88C22 tone and loopback,
   USB log. Confirm QSPI vs Octal module variant.
2. **Audio-path cost on the RT1176 M7**: port the m7-bench (branch `switch-fast-bench`) to the RT1176
   and measure 4 stereo mixes + 2 carriers' link at 600 MHz (and 800 MHz) with TCM placement; compare
   with the Teensy numbers.
3. **Start the M4** with a heartbeat and a mailbox ping; M7 still alone on audio.
4. **Move USB + log to the M4**; check the M7's per-block cycle histogram is unchanged.
5. **Network on the M4**: the VisionCB's KSZ9031 runs RGMII, so on the carrier use ENET_1G/QOS RGMII
   for the test (the product mainboard is RMII on a DP83825I); serve the control API and web UI
   (branch `web-ui`), WebSocket meters at 30 Hz.
6. **Flash writes on the M4** (settings save loop) with the M7 executing only from TCM.
7. **Determinism test**: run the rack-load bench's load generator against the M4 (HTTP/WS/OSC
   floods, display SPI stand-in, I2C polls, flash program/erase) while the M7 encodes 4 mixes; record
   the M7's per-block cycle distribution (min/mean/p99.9/max) with M4 idle vs fully loaded, plus
   audio deadline counters. Pass: max block time changes by < 1-2 % and 0 audio misses over 30 min.
8. Write the results into this file and the memory notes; then decide whether to adopt the split for
   the product firmware.

## Done and measured (2026-10-15)

Branch `rt1176-dualcore` (from `rt1176-capacity` 159f4821), VisionSOM-RT1176 on the VisionCB,
images flashed over USB1 with `tools/rt1176_update.py` only (no debugger attached). Logs and
images: `~/osrf_soak/bench_20261015_rt1176dc/` (`log.txt` lists every update in order).

**Code.** `m4/` (crate `osrf-rt1176-m4`) is the M4 image; `ipc/` (crate `osrf-rt1176-ipc`) the
memory map and shared block; `src/m4.rs` the M7's side; the profile key `usb_core` (`m4` default,
`m7`; `none` with the UART log) picks who serves USB after the window.

| Step | What | Result |
|---|---|---|
| DC8.1 M4 image | cortex-m-rt (`set-vtor`), code TCM 0x1FFE_0000, data/stack system TCM 0x2000_0000, USB DMA statics in `.ocram` (0x2029_0000), built by the M7's build.rs (nested cargo) and embedded in `.xip` (NOR only) | builds; 38 KB [V] |
| DC8.2 M4 boot | copy to 0x2020_0000, clean D-cache, IOMUXC_LPSR_GPR0/1 = boot >> 3 / >> 16, SRC CTRL_M4CORE SW_RESET, SRC SCR BT_RELEASE_M4 (NXP SDK MCUX_2.14.0 `mcmgr_internal_core_api_imxrt1170.c` `mcmgr_start_core_internal`; boot address and link address from the `evkmimxrt1170` multicore hello_world cm7 source and cm4 linker file) | the M4 writes its layout tag 112-188 us after the release; 198.5 MHz counted (DWT vs GPT1; the ROM's M4 root, left alone per DC6); reads the ROM API tree (0x4B03_0001) [V] |
| M4 VTOR | the M4 boots from GPR0/1's address but its VTOR read 0 | `set-vtor`; now reads 0x1FFE_0000 [V] |
| DC4 shared block | 0x202B_0000, 64 KiB, uncached MPU region 1 on the M7, single-writer fields, a 32 KiB log byte ring M7 -> M4 | works [V] |
| DC8.4 USB + log on the M4 | the M7 serves USB for 5 s (8 s in the bench image), detaches (USBCMD RS = 0), hands USB1 to the M4 and forwards its defmt bytes (imxrt-log `Poller::drain`) into the ring; the M4 runs a CDC port with imxrt-log's settings and sends them; the host decodes with the M7's ELF as before | works from image dc2c on; the port is back 0.3-0.6 s after the hand-over [V] |
| USB DMA addresses | with imxrt-usbd's queue heads/buffers in the M4's TCM the M4 never enumerated: bus masters see the M4 TCMs at +0x22_0000 (NXP CM4 `fsl_memory.h`, `FSL_MEM_M4_TCM_OFFSET`) | moved to OCRAM: enumerates [V] (the cause is inferred from the fix) |
| Update path on the M4 | same protocol; staging in OCRAM2; the boot ROM's NOR API run on the M4 (canary sector first); the M4 resets the chip (SRC SRMR M4REQ mode, else asks the M7) | refused image (no FCB) -> FLASH ERR 2 + reset [V]; dc3 -> dc4 and dc4 -> dc4 written by the M4, FLASH OK, booted [V] |
| DC3 M7 off the NOR | `.text` in ITCM, `.rodata`/`.data`/`.bss`/vectors in DTCM; `.xip` holds only Reset, `__pre_init` and the M4 image; after the hand-over MPU region 2 forbids the NOR's AHB window to the M7 (a stray read faults and resets instead of stalling) | link map [V]; no fault in 1696 M4 NOR passes and two M4 updates [V] |
| DC2 M7 off USB | after the hand-over the M7 does not touch USB1 (rate.rs's FRINDEX reads stop) | by code inspection [V]; IRQ routing (DC2) not looked at: neither core enables a USB interrupt |
| Bring-up safety | if the host has not configured the M4's USB 10 s after the hand-over, or the M4 panics / stops for 2 s (60 s while writing an update), the M7 writes a note in retained OCRAM and resets; the next boot keeps USB on the M7 | fired on both failed hand-over images and brought the M7's update path back each time [V] |
| ROM driver RAM | the M7's linker OCRAM is narrowed to 0x2024_1000..0x2029_0000 (build.rs) | link map [V] |

**M7 load before / after** (capacity bench, `standard`, paced by SAI1, per block over all carriers,
cycles at 798 MHz; before = single-core image 6377f6ef, the M7 polling USB between halves,
CAPACITY.md section 5; after = image dc3, the M4 serving USB):

| stereo mixes | before mean / p99.9 / max | after, M4 USB only (passes 1, 3) | after, M4 also erasing + programming the NOR (pass 2) |
|---|---|---|---|
| 2 | 70230 / 89440 / 95266 | 70083 / 89440 / 94961-94976 | 70083 / 89440 / 94955 |
| 4 | 140410 / 172120 / 177993 | 140123 / 171600 / 177240 | 140123 / 171600 / 177237 |
| 6 | 210566 / 251160 / 255142 | 210137 / 250120 / 254144-254159 | 210137 / 250120 / 254144 |
| 8 | 281444 / 318240 / 322997 (overrun) | 280876 / 317720 / 322042-322056 (overrun) | 280878 / 317720 / 322083 (overrun) |

0 misses at 2, 4 and 6 stereo in every pass. During pass 2 the M4 ran 1695 sector passes (erase
4 KiB, program 16 pages, read back) at 15 MiB with 0 errors, the longest 85 ms [V]. So the NOR
writes on the M4 move the M7's per-block cycles by at most ~40 cycles of 254k (max), and not at
all in mean or p99.9; the ~0.2-0.4 % drop from before is a different image (code layout) as well
as USB off the M7, not separated. 6 stereo stays at 95.5 % max: the control load is now off the
M7, but the headroom is still thin.

**Not done / unverified:**

- The 134-baud request through the M4 (not tried: it leaves the chip in the ROM's serial
  downloader, which needs NXP's tools or a power cycle to leave).
- Audio during an M4-written update: not observed (the log is lost at the reset; Jacob can listen
  during one). The bench shows the M4's NOR writes do not disturb the M7.
- Which core's reset request ended the M4 updates (SRC SRSR read 0x0002_0800 after them,
  0x0803_0803 after an M7-written update; the bits are not decoded here).
- Tone and loopback by ear on the dual-core images (the logs show 1000 halves/s, 47999.75-.78 Hz,
  codec on attempt 1, no SAI/DMA errors on every image).
- The M7's audio DMA still interrupts the M7 (DC2's "poll or own DMA only" holds: no other IRQ is
  enabled on it); MU doorbells are not used (both cores poll).
- DC5 (eDMA_LPSR for the M4's peripherals) and DC7 (FlexIO radio by DMA): not started.

**Next steps:** run the plan's step 7 load generator against the M4 (network needs step 5 first);
move the M4's clock root to 400 MHz from the M7's boot code (DC6) if the network stack wants it;
a mailbox for parameters (gains, sends) M4 -> M7 read once per block; decide whether the boot
window and the fallback stay in product firmware (they cost 5 s of USB on the M7 at boot).

## Open questions

- IRQ routing details and MU usage on the RT1170 [U] — read the reference manual chapters (needs NXP
  login; Jacob's account) or the SDK sources. (The M4 start sequence itself is now from the SDK
  sources and runs, above.)
- eDMA_LPSR reach for the peripherals the M4 owns [U].
- Whether the M4's 400 MHz handles the network stack + web server + display comfortably [U, expected
  yes: the control state is < 8 KB and the UI 14.7 KB gzipped].
