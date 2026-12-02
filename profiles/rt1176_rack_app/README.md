# VisionCB rack on expansion headers

One HiFiBerry ADC2 XLR/Studio ADC (PCM1863) and one Si4463 on the
[revised J801/J802 wiring](../../docs/hardware_guides/visioncb_rack_wiring.md).
The Pico is optional. The M4 polls its existing semantic UI on LPI2C1, shared with the ADC.
The Pico renders the display locally; the M7 owns audio and confirms changes.

Build the defaults with the same private key file used by the pack. Set
`OSRF_KEYS_FILE` to its absolute path; keep that file outside version control:

```sh
: "${OSRF_KEYS_FILE:?Set OSRF_KEYS_FILE to the existing paired key file}"
OSRF_PROFILE="$PWD/configs/rt1176_visioncb_rack.toml" \
  cargo build --offline --release --target thumbv7em-none-eabihf \
  -p osrf-profile-rt1176-rack-app
rust-objcopy -O binary target/thumbv7em-none-eabihf/release/rack_rt1176 target/rack_rt1176.bin
```

Defaults are Standard, two stereo mixes (Mix A/B), both using ADC L/R,
471.750 MHz (the profile's `frequency_khz`; G1 channel 1 of the rack's channel plan, so a fresh
rack shows the pick "G1 / 1"), and the configured bench power. Without an existing key file the
build falls back to a test key, which cannot authenticate to a pack built with
different keys. USB-A peripheral
power starts automatically. No settings from the Teensy rack/pack are imported.
The default panel bridge reuses the Teensy host and mix-layout editor, offering
name/input/level/mute, frequency and the five configured link modes. Only settings
confirmed by the audio task are published back to the panel. The M4 exclusively owns runtime ADC/panel I²C transactions, UI sessions and
layout catalogs. Bounded single-producer queues carry observed state from M7
and validated requests back to it. The M7 never waits for a queue or an I²C
transaction. Boot clocks remain M7-owned, and USB logging/recovery still runs
on the cooperative M7 executor; moving them is a separate integration step.

**Group / Ch** (2026-10-24): the rack carries the `visioncb_bench` channel-plan tables
(`osrf-chanplan-tables` feature `hw-visioncb-bench` on the M7 and the M4; this rig's own clocks,
the Si4463 module and the Teensy packs, `docs/rf/channel_plan.md` §6.3) and uses `us_part15`
`si4463_dual_gapless` (`src/chanplan.rs`).  The M4 sends the panel the groups and channels
(`osrf_panel::chanplan`, configuration schema 5); the operator picks on the radio screen's
Group / Ch row, at any time, as with Frequency.  A pick tunes through the same path a frequency
edit takes (`control_core::tune` -> `control_line::retune`) and is kept with the frequency
(`radio/00/pick`); a typed frequency afterwards shows Custom unless it is the pick's channel.
The rack never picks or retunes on its own.  A fresh rack (no stored frequency) starts on G1
channel 1 with that pick shown; a rack with a stored frequency keeps it, and its pick only if one
was stored with it (none before this change: Custom until the operator picks).

**Settings persist** (mix names, inputs/level/mute, the mix layout, the frequency, the channel
pick) in the
Teensy rack's keyed store (`teensy41_audio_app/src/rack_names.rs`, shared), at the same NOR
offsets (0x7C_2000..0x7D_4000 of the VisionSOM's 16 MiB W25Q128FW, far above the image; a USB
update leaves them). The M7 saves about a second after an applied change, from ITCM, yielding
between flash steps. High and Max quality are built in (`hq`). HTTP/network access and second-ADC
capture have not yet been ported. A firmware updater job for the Pico panel (M7 stages the
package from USB, stops audio, M4 sends it over I²C, the rack resets) is behind the
off-by-default `fw-update` feature, built but not yet run on hardware: [VISIONCB_FIRMWARE_UPDATER.md](../../docs/VISIONCB_FIRMWARE_UPDATER.md). The pack and Pico firmware
are unchanged; the Pico continues to render its previously approved UI.

Update a running rack over its normal USB application port:

```sh
python3 tools/rt1176_update.py /dev/cu.usbmodemXXXX target/rack_rt1176.bin \
  --log target/thumbv7em-none-eabihf/release/rack_rt1176
```

An image over the 512 KiB staging buffer (the `http-api` build) goes compressed
(`OSRFUPD2`, `boards/rt1176/src/zimage.rs`; `--compress always|never` forces either format):
the M7 stages up to 460 KiB of raw deflate, inflates it once to check the length, CRC and
image checks before `RECEIVED`, and again while programming. A rack running an image without
the compressed path does not answer that header: give it an image under 512 KiB first (the
default build), then the big one. On this app the M7 serves every update (the M4 never takes
USB), so the M7's updater is the only one that needs the format.

A default build does not write a staged image at once: after `RECEIVED` the rack answers
`WAITING` and keeps its audio running until someone confirms the update on the front panel (a
two-step prompt) or through the control API (`POST /api/v1/update/confirm?confirm=1`, with the
password when one is set; the tool does it with `--api HOST [--confirm-password PW]`). Nobody
confirming within 5 minutes, or a cancel, drops it. `--features unattended-update` (development
benches only) writes at once as before; a build without `http-api` has no way to confirm and
drops checked images (`NOCONFIRM`). Opening the port at 134 baud still leaves for the boot ROM's
serial downloader at once (recovery; it stops the audio): keep serial terminals off a rack that
runs a show. [VISIONCB_FIRMWARE_UPDATER.md](../../docs/VISIONCB_FIRMWARE_UPDATER.md) §8.

Identify the board before selecting a port: names change when cables move.
DAP/CONS is the separate CMSIS-DAP debugger; its CDC port is not the updater.
Debugger recovery uses `tools/flash_rt1176.py` and its RAM helper, with a backup,
CRC verification and both cores halted before accessing NOR. The helper bounds
transfers to32KiB: a64KiB ROM IP read produced a bad final word on this B0 chip,
while32KiB reads matched the independent backup and ROM CRC.

## Bench acceptance, 2026-10-22

- Release build passes;12 board tests and9 image/updater tests pass (one
  unrelated Teensy-image test skipped).
- Radio SPI identity, GPIO0/1 independent patterns and SDN shutdown passed
  before installation. ADC control reads at0x4A and supply flags passed.
- Initial bring-up image SHA256 `1576f0833bdb7bd6b4ff6e5b9c8431efb9a7b9392624f6c8ebc84bebccaf10ca`,
  261560 bytes, CRC32 `94de6f6f`. The single-core rack's own USB updater verified
  that CRC, reset, and resumed streaming.
- Boot log: ADC reset/configured, PLL locked, supply flags7, BCK/LRCK ratio64,
  Run after409ms. Clock status11 reports SCK-related flags with no external
  MCLK; do not report all clock flags as clear.
- ADC capture approximately48.077kHz (47.996kHz from SYS_PLL2 PFD3 since 2026-10-24, measured 47.9961kHz) and radio bit port approximately990kb/s.
  Finite captures show zero TX underruns, stray interrupts, misaligned samples,
  DMA errors, input overruns, TX errors or source errors. One initial capture
  restart remained unchanged during the settled capture.
- With the pack reconnected, RF frames arrived at both receivers (RSSI about
  −12/−11 dBm), but the initial image used a fallback key absent from the pack.
  Rebuilding with the existing private bench key file fixed authentication.
- Corrected image SHA256 `7cf91c37ddbca4d2579338ebb2b8570f9ff420877acd9bcd3c2df88edf35e887`,
  USB updater verified CRC32 `c94dad5e`. Pack decoded73,330 blocks, zero bad tags;
  final counters included2 startup lost blocks and no DAC stalls. Rack input
  peaks reached approximately2.4M/8.4M with music, with no capture/TX errors.
  Jacob confirms audible music through the pack after the fix. Physical cold
  power-cycle remains pending. Pack/Pico
  firmware and settings were unchanged.

The old **M4 bring-up updater** accepted the image and then stopped replying
before replacing it. The prior image was confirmed intact by ROM CRC and an
independent backup; debugger recovery installed the rack. The cause of that
older M4 updater stall is unresolved. This is separate from the successful
single-core rack USB update above.

Local frozen images, original1MiB backup, recovery backup, raw logs and manifest:
`target/visioncb-rack-install/`. Earlier source comments saying “not yet run”
record the original2026-10-15 implementation; acceptance above supersedes that
status for the revised single-radio/single-ADC wiring only.

## Panel integration check, 2026-10-22

- Both rack targets build after sharing `profiles/common/rack_panel_host.rs`;
  the Teensy retains its cached-OCRAM placement, while the VisionCB uses its normal
  linker sections. The image check rejected the initial section mismatch before
  any flash. The corrected298180-byte image passes9 updater/image tests (1skip);
  all49 panel host tests pass.
- `rack-panel.bin` SHA256
  `373e40b619fe9012daec9cec4b6ca313e98c7bafd451a93add251838865b8911`,
  USB update verified CRC32 `7b213b68`, rebooted and resumed ADC audio/RF.
- Settled capture shows zero radio underruns or capture/TX/source errors. The
  Pico NACKed its address0x42 at the time (a broken SDA joint, since repaired; the
  dual-core images below see the panel connected).

## Dual-core (M4 panel/ADC control) acceptance, 2026-10-22/23

Images are local in `target/visioncb-rack-install/`; numbers are from finite captures.

- **Restart loop fixed** (the scatter/gather radio DMA): the radio TX now runs from a fixed
  two-half DMA ring. 0 resets, radio underruns and shifter errors.
- **ADC overruns fixed** (~10 a second with the M4 running): GPT1's root at 24 MHz, prescaled
  to 1 MHz (`time.rs`). 5-minute soak: 0 overruns, radio underruns, shifter or DMA errors;
  the pack's loss, sync-fail, error and DAC-stall counters flat over 300 s.
- **HQ modes**: High and Max quality are built in; Jacob switched to both from the panel and
  the pack locked and played. The HQ image needed the crypto code out of the DTCM (it hung
  the M7 at start-up from there).
- **Panel**: connected, meters ~10 a second, 0 panel errors over the soak; a level change
  from the panel applies (Jacob). Not yet tested: a panel edit (name, level, layout) across
  a reboot.
- **Settings**: saved to NOR and restored after a USB re-flash and after a cold power cycle
  (SRC SRSR power-on reset; a rename and a level change made through the M7's command path
  came back, then were reverted).
- Not run on hardware: the bench tone input (`[audio] input = "tone"`; it builds).
- 30-60 minute soak with the panel connected: not yet run.

