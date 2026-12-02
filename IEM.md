# OpenStageRF IEM

Wireless in-ear monitor (IEM) firmware: a **rack** transmitter sends stereo or mono monitor mixes
over UHF radio, and receive-only **bodypacks** play them on headphones. It shares this repository's
crates (crypto, key store, band plans, config pipeline, UI) with the OpenStageRF MIDI link
([README.md](README.md)).

This is development firmware for bench prototypes you wire yourself. It is not a product, it is
not certified, and the hardware designs are not public yet.

## What it does

- **Link:** the rack streams a continuous bitstream on a Silicon Labs **Si4463** in direct mode
  (4-GFSK, 996 kb/s, a ~1.3 MHz carrier), carrying **two stereo or four mono mixes**. There is no
  packet turnaround: blocks are framed in the stream, each with its own authentication tag.
- **Codec:** a frameless sub-band ADPCM codec with a fixed bit allocation (no frame-level
  adaptation, so no frame delay), plus FEC chosen by link mode.
- **Link modes:** `standard` (the default), `clear` (for good signal), `low_latency`, `direct`
  (no codec delay) and `range`. The rack announces the mode in its beacon; packs follow it.
- **Diversity:** a pack with two radios plays the first good copy of each block, so one radio
  fading or being blocked does not drop audio.
- **Packs only receive.** Mix names, the layout and the mode come from the rack in-band; the pack
  conceals lost blocks and mutes cleanly when the signal goes.
- **Clocking:** the pack trims its audio clock to the rack's, so playout stays at a fixed delay.
- **Security:** audio is encrypted and authenticated with keys from your key file (see
  **Keys** in [README.md](README.md)).
- **Rack control (RT1176 rack):** an HTTP/WebSocket API with a web UI, a front-panel UI on a
  Pico 2 panel, settings kept across reboots, and signed A/B firmware update packages.
  See [docs/control/README.md](docs/control/README.md) and
  [docs/FIRMWARE_UPDATE_PACKAGES.md](docs/FIRMWARE_UPDATE_PACKAGES.md).

## Boards

| Unit | Board | Profiles (`configs/`) |
|---|---|---|
| Rack | Teensy 4.1 (i.MX RT1062) + one Si4463 module, input from a HiFiBerry Studio ADC (XLR) or the Teensy Audio Shield | `teensy41_rack_si4463_studioadc`, `teensy41_rack_si4463_i2s` |
| Rack | SoMLabs VisionCB-RT1176 carrier + VisionSOM-RT1176, Si4463, HiFiBerry Studio ADC | `rt1176_visioncb_rack` (wiring: [docs/hardware_guides/visioncb_rack_wiring.md](docs/hardware_guides/visioncb_rack_wiring.md)) |
| Pack | Teensy 4.x + two Si4463 modules (diversity) + Adafruit TLV320DAC3100 headphone board, volume pot | `teensy41_pack_si4463_div_tlv*` |
| Pack | Teensy 4.x + one Si4463 + Teensy Audio Shield | `teensy41_pack_si4463` |
| Bench | Raspberry Pi Pico 2 (RP2350) racks and packs, the first audio bench | `pico2_*` |

Each profile's header comment gives its wiring. The schema is in
[configs/README.md](configs/README.md).

## Build and flash

Rust via rustup (the toolchain is pinned in `rust-toolchain.toml`). The Teensy and RT1176 images
must be release builds (a debug build does not fit the chip's fast RAM), so build them with cargo
directly, naming the profile file:

```bash
OSRF_PROFILE=$PWD/configs/teensy41_pack_si4463_div_tlv.toml \
  cargo build --release --target thumbv7em-none-eabihf -p osrf-profile-teensy41-audio-app
```

The rack profiles use the same crate on the Teensy and `osrf-profile-rt1176-rack-app` on the
RT1176. Without an `osrf-keys.toml` the build bakes in a test key and warns.

- **Teensy:** convert the ELF to Intel HEX and load it with PJRC's loader (no debug probe needed):
  see [boards/teensy41/README.md](boards/teensy41/README.md) (`rust-objcopy -O ihex`,
  `teensy_loader_cli`, or `tools/teensy_flash.sh` for hands-free flashing).
- **VisionCB RT1176:** the first flash goes through the board's debug port, and later updates go
  over USB (`tools/flash_rt1176.py`, `tools/rt1176_fw_update.py`). See the wiring guide above.
- **Pico 2:** `cargo xtask run pico2_rack_si4463` with a probe-rs debug probe.

Rack and packs must be built with the same key file and the same frequency.

## Radio rules

- Every build keeps the whole carrier at or above **470.000 MHz**, edges included; the build
  fails otherwise. The bench profiles run at 471.552 MHz.
- In the US, 470-608 MHz is TV spectrum: low-power unlicensed use is limited, and a
  multi-channel wireless audio system (WMAS) has its own rules. You are responsible for the
  licences, power and channel rules where you transmit.
- The Si4463 cannot tune 525-850 MHz.

## Where to read more

- [PLATFORM_PLAN.md](PLATFORM_PLAN.md): the design decisions (`D<n>`), with the reasons.
- [docs/link/](docs/link/), [docs/codec/](docs/codec/), [docs/rf/channel_plan.md](docs/rf/channel_plan.md):
  the air format, codec and channel plans.
- [docs/reliability.md](docs/reliability.md) and [docs/pack_stats.md](docs/pack_stats.md):
  watchdogs, fault logs and the pack's receive statistics.
