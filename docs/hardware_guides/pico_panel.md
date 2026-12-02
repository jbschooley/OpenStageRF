# Waveshare Pico-LCD-1.3 smart-panel bench wiring

2026-10-21. RP2350 firmware flashed; Jacob confirmed the offline LCD page and
180-degree rotation are fully visible. Rack page readbacks and button events were
observed with internal pull-ups; Jacob confirmed correct directions after swapping
to the second display. The first module/contact path failed on screen-Up (GP18).
Full button/reliability checks remain pending. The rack's opt-in `pico-panel`
feature integrates status and staged input routes with live audio. The newer
Pico-owned semantic UI and resident I2C updater are now installed on the RP2350;
a full44,344-byte I2C firmware transfer, flash verification/running-app identity
readback and normal-rack restoration passed. Power-cut/stress and physical UI/audio
confirmation remain separate. Worktree
`wpf-pico-ui`, branch `pico-ui-sidecar`. Original Pico and Pico 2 share these header numbers.

The requirement is **host I2C -> panel MCU -> local SPI LCD**, not host UART or
host streaming LCD pixels. See hardware repo `tools/front_panel.py` and
`docs/visionsom_base_product.md` section 3b; historical bench wiring is in hardware
commit `fe824cf:docs/bench_display_controls.md`. The latter was not on that repo's
checked-out branch when this was prepared. Its distinction between direct SPI displays
and smart I2C panels still applies.

The panel is I2C target **0x42**, maximum **400 kHz**, host sole controller.
Start at 100 kHz on jumper wires. Use 3.3 V logic and one pair of approximately
4.7 kohm pull-ups at the host. The Pico firmware disables internal I2C pull-ups and
general-call responses. It does not answer the product USB-C controller's 0x60/0x61.

For Jacob's four-wire rack trial without external resistors, the optional
`panel-bench` Teensy image enables the host's internal 22 kohm pull-ups and a
nominal 25 kHz clock. Page readback and input worked on the corrected bench wiring;
this is a short-wire smoke test, not electrical/timing qualification. It does not
replace the external pull-ups in the normal wiring recommendation.

## Solder these Pico connections

| Signal | Pico GPIO | Physical header pin | Direction at panel |
|---|---|---|---|
| SDA | GP4 | 6 | I2C bidirectional |
| SCL | GP5 | 7 | From host |
| FP_nINT | GP6 | 9 | Open drain to host; requires host 10k pull-up to 3.3 V |
| FP_BOOT, reserved | GP7 | 10 | From host; **not Pico BOOTSEL** |
| FP_nRST | RUN | 30 | From host, active low; host pulls low or releases |
| Ground | GND | 8 (or another GND) | Common ground |
| Optional system supply | VSYS | 39 | Regulated system supply, see power below |

The display module occupies the two Pico header rows. Use stacking headers or solder
the accessible rear header joints/castellations so these wires remain reachable.
Match the module's USB-end marking to the Pico USB connector.

## Existing Teensy bench hosts

| Signal | Rack (Studio ADC / current single-radio rack) | Current protoboard diversity pack |
|---|---|---|
| SDA -> Pico GP4 | **Teensy 17** | **Teensy 18** |
| SCL -> Pico GP5 | **Teensy 16** | **Teensy 19** |
| nINT <- Pico GP6 | **Teensy 15** | **Teensy 15** |
| nRST -> Pico RUN | **Teensy 14** | **Teensy 4** |
| Reserved BOOT -> Pico GP7 | **Teensy 22** | **Teensy 5** |
| Ground | GND | GND |

**Pack evidence:** the saved `production_profile.toml` beside restored image
`be0327564bbc02a177879c5cea51c36a8625e3058526a94b0b20a6fef7e24577`
(`~/osrf_soak/codec_quality_review_20261019/replan_counter_fixed_images_v1/`)
selects `pinmap = "protoboard"`, `volume_pot = true`, and TLV320DAC3100 output.
That codec already uses 16/17; the panel uses the separate 18/19 bus. The pot is on
22. Radio B occupies 0/1. Do not reuse any of those as panel UART/boot pins.

**Rack evidence:** the default `profiles/teensy41_audio_app/src/main.rs` uses 19/18 for the ADC/
codec, leaving 16/17 for the panel. The proposed IRQ/reset/boot pins are unused by
the inspected single-radio rack. Re-audit a two-carrier or differently wired rack.

**Current rack exception (2026-10-21):** Jacob moved ADC SDA to **25** and SCL
to **24**, with `adc-i2c4` enabled. Keep panel SDA17/SCL16 unchanged. When building
an updater bundle for this rack, set `OSRF_RACK_EXTRA_FEATURES=adc-i2c4` so the
normal restoration image matches that wiring. The maintenance image does not
access the ADC; do not restore a default 18/19 image on the current 24/25 wiring.

For an **older breadboard pack**, use **SDA 17 / SCL 16**, not the protoboard column;
its codec already uses 18/19. IRQ 15, reset 4, boot 5 remain the proposed choices.

### Four-wire rack electrical test

Only SDA17 → GP4, SCL16 → GP5, GND → GND and regulated 5 V → VSYS are needed
for this polling test. Disconnect the VSYS supply wire whenever the Pico is
powered by its own USB; remove Pico USB before restoring rack power to VSYS.

Build without accessing hardware:

```sh
OSRF_PROFILE="$PWD/configs/teensy41_rack_si4463_studioadc.toml" \
  cargo build --release --offline --target thumbv7em-none-eabihf \
  -p osrf-profile-teensy41-audio-app --features panel-bench
```

This optional image diverges before ADC/radio/audio startup, leaves the rack radio
in shutdown, publishes a CRC-checked status page, and echoes button presses.
It does **not** provide the live rack UI. It rejects pack profiles at compile time.
All I2C waits use the existing bounded/yielding bus adapter; errors are logged and
recovery is followed by a new panel session. Default images do not enable these
pull-ups or include this test. Preserve the known-good normal rack image before
flashing; restore it after the electrical trial.

### Live rack image

Use `--features pico-panel` instead of `panel-bench`, the normal rack profile and
the paired gear's existing `OSRF_KEYS_FILE`. It starts the normal audio/radio path
and a separate yielding panel task on 16/17, using the same nominal25kHz/internal22k
short-wire setup. `RackLink.status` has this panel as its consumer; future clients
need a shared snapshot/broadcast rather than competing for the signal.

Status is read from audio-task snapshots. Route edits require fresh snapshots,
Show Lock off, and an explicit A press. The existing audio task validates/applies
the route; queue acceptance is not displayed as success. Applied requires observed
readback. Reconnection resets Show Lock and does not replay settings. Directions
and controls: `profiles/pico_panel/README.md`.

Initial hardware observation: connected/CRC-verified pages, no panel bus errors
or port underruns in the 40-second capture; I2C work between executor yields was
at most3us in emitted stats. This is a smoke test, not full end-to-end audio or
long-duration qualification. The ADC I2C-control warning seen with audible music
on the normal image persists here; no ADC settings are exposed by this UI.
Listening and physical menu/Apply checks on the live-panel image remain pending.

## VisionSOM + VisionCB-RT1176-STD v1.2 + Studio ADC + radio

Full combined connection table and current power/integration limits:
[visioncb_rack_wiring.md](visioncb_rack_wiring.md) (2026-10-22). In particular,
the official carrier pinout limits external3.3V output to80mA; do not budget
the combined radio/ADC/display from the header3.3V pin.

Yes: all three fit the documented rack-on-headers assignment. The panel shares
**LPI2C1** with the ADC for control. It does not share the radio's SPI data bus.

| Panel connection | VisionCB connection |
|---|---|
| Pico GP4, SDA | **J802-5**, I2C1.SDA, GPIO_AD_33 |
| Pico GP5, SCL | **J802-6**, I2C1.SCL, GPIO_AD_32 |
| Pico GND | **J802-16** (or J801-16) |
| Pico GP6, nINT | Leave unconnected; use four-wire polling |
| Pico RUN, nRST | Leave unconnected; updater uses the existing I2C wires |
| Pico GP7, BOOT | Leave unconnected for this first carrier bench |
| Power | Pico USB initially; do not budget the panel from J802-15 |

**Revised radio placement:** J802-9/10 are now radio data/clock. The earlier
optional panel nINT/reset proposal on those pins is superseded. The optional
second ADC DOUT moves to J801-2, keeping the panel on its four-wire link.
See [visioncb_rack_wiring.md](visioncb_rack_wiring.md) for the full pin map
and the separate I2C4 bus for ADC2.

The ADC is normally at 0x4A, the panel at 0x42: no address collision. Confirm
the actual ADC variant/address at bring-up. This bus must have one owner/arbiter;
the panel task cannot independently steal the ADC driver's peripheral. Keep its
work bounded and lower priority than audio/radio.

**Do not use J802-7/8 for panel I2C:** the rack-on-headers firmware muxes them
to the ADC's BCK/LRCK. The revised radio plan uses J802-11..14 for hardware
SPI2, J802-9/10 for direct-mode data/clock and J802-2 for shutdown.
ADC1 DOUT remains J801-3. Matching carrier firmware changes are still required.

Sources: [SoMLabs v1.2 pinout](https://wiki.somlabs.com/index.php/VisionCB-RT1176-STD_v.1.2_Datasheet_and_Pinout),
[carrier schematic, sheets 3/4/11](https://somlabs.com/wp-content/uploads/VisionCB-RT1176-STD-v12.pdf),
firmware `rt1176-rack-hdr-handoff:profiles/rt1176_audio_app/RACK_HEADERS.md`.
This is the **development carrier**, not our planned custom mainboard's J8 header.

## Display wiring and power

The module itself uses SPI1: SCK GP10, MOSI GP11, CS GP9, D/C GP8, reset GP12,
backlight GP13. Joystick U/D/L/R/C: GP2/18/16/20/3. A/B/X/Y: GP15/17/19/21.
Those are local to each UI Pico, leaving the host-link pins above free.
Source: [Waveshare wiring](https://www.waveshare.com/wiki/Pico-LCD-1.3).
With the requested 180-degree display rotation, logical screen-relative
Up/Down/Left/Right are GP18/2/20/16. Center and A/B/X/Y retain their mappings.

Start with Pico USB power and common signal ground. For a self-contained build,
feed **VSYS (39)** from the regulated/switched system supply within the Pico and
LCD voltage limits; use the Pico datasheet's external-supply diode arrangement
if USB can also be connected. Do not tie two 3V3 regulator outputs together,
feed the Pico from the rack's 12 V input, or assume the VisionCB header's 3.3 V
budget covers the LCD. Measure the added pack/display load before battery operation.
See [Pico power design](https://datasheets.raspberrypi.com/pico/pico-datasheet.pdf).

GP7 is reserved, not a direct wire to BOOTSEL. The new resident loader accepts an
explicit updater request over the existing I2C wires; no extra pin is required.
It needs a **first USB BOOTSEL install**; Jacob's RP2350 has completed that and
one full I2C update. Printed Y held at power/reset enters the new loader for
recovery; that physical recovery-key/power-cut path remains unverified. See the complete procedure
and limits in [panel README](../../profiles/pico_panel/README.md#updating-the-panel-through-the-teensy-rack).

## Software package and qualification

- `boards/pico_panel`: actual Waveshare pins, independent SPI1 LCD and I2C0 target,
  open-drain IRQ, reserved boot input. Uses the existing ST7789 driver.
- `profiles/pico_panel`: Rust firmware for RP2040 or RP2350, 240x240 RGB565 framebuffer,
  graphical mix tiles/meters/input editor, nine debounced keys and disconnected screen.
  Legacy12-row text pages remain for migration.
- `core/panel`: bounded page transfer, CRC/readback, input FIFO, session/sequence checks,
  event expiry and a generic host adapter over `embedded-hal-async::i2c::I2c`.

This is a bench slice of the smart-panel UI. Semantic v2 gives the Pico menu
state, drafts and rendering; the host sends observed descriptors/routes and
meter deltas and validates typed Apply commands. No screen pages or raw keys are
needed on the normal v2 link. V1 host-formatted pages remain only for migration.
The larger graphical UI remains in `ui-demo-panel:docs/ui/RADIO_CODEC_UI.md`.
No radio/audio/key drivers run on the Pico. The opt-in live rack bridge uses the
existing audio-task route commands, observed readback and conservative 25kHz bus.

Historical v1 live trial: 40 seconds recorded zero panel errors / zero reported
port underruns; Jacob confirmed music, navigation, staged red/Pending fields and
X undo. A later 100kHz trial timed out/NACKed and was reverted to the stable25kHz
image. Those observations do **not** qualify the new semantic UI's response or audio.
Current source:25core tests and both Pico/rack/updater builds pass. RP2350 boot
handoff/I2C programming/readback/normal-rack restore passed on2026-10-21. Jacob also confirmed resumed music, visible mix/meters, working navigation
and improved response. A40s post-restore log recorded zero audio-port underruns;
three early panel retries recovered by13.07s and stayed at3 through42.90s. Physical
Apply/readback, recovery-key/power-cut, all-key and reconnect/stress checks remain
pending; the short user check is not a long listening qualification. Existing rack ADC control
bus warning is separate; it was present despite audible music and no ADC settings
are exposed. Normal rack and pack fallback images remain saved; pack untouched.

### Full mix overview and radio headers (D71)

The semantic configuration v4 carries up to16 mixes and two explicit radio ranges.
The Pico draws the entire overview without four-mix paging. Each radio has a
large centered frequency header and optional explicit group/channel below it.
Up from a top-row mix focuses the corresponding header; Center opens that radio.
Left/Right changes a supported frequency locally in host-advertised steps. Apply
sends one explicit typed request; Undo returns to the current observed frequency.
ACK is queue acceptance, not applied state. The single-radio Teensy adapter rejects
other radio IDs and frequencies outside its band/whole-carrier floor. Mode/layout
remain fixed on this bench. The old 352-byte text/v2/v3 host frames remain readable
by the new panel; install the new Pico app before the v4 host. The resident updater
protocol and loader are unchanged.
