# Pico smart-panel bench package

Wiring and scope: [Pico panel guide](../../docs/hardware_guides/pico_panel.md).
The Teensy rack's optional `pico-panel` feature bridges observed state and
validated commands through `RackLink`; the Pico runs the UI. RT1176 and pack integration remain pending.
An optional Teensy `panel-bench` image exercises page readback and button echo
with RF/audio disabled; see the wiring guide for the four-wire test.

```sh
# Host protocol tests; no hardware access.
cargo test --offline --target aarch64-apple-darwin -p osrf-panel

# Original Pico (RP2040):
cargo build --release --offline --target thumbv6m-none-eabi -p osrf-profile-pico-panel

# Pico 2 (RP2350):
cargo build --release --offline --target thumbv8m.main-none-eabihf \
  -p osrf-profile-pico-panel --no-default-features --features rp2350
```

Do not enable both chip features. Each build emits `pico_panel` under its target's
release directory. These compile the relocated application alone; use the helper below for a USB-installable image. Neither command flashes a board. Linker checks reserve at least
16 KB stack; this is a static allocation guard, not a measured stack watermark.

With `rust-objcopy` installed, `sh tools/build_pico_panel.sh pico` (or `pico2`)
also produces `target/pico-panel/pico/panel.uf2` (or `pico2/panel.uf2`). It uses
the existing UF2 converter in convert-only mode; no board access. These are
unqualified bench images, not the live radio host images.

2026-10-21: 30 host tests pass with `graphics,update`; both RP2040 and RP2350
application + resident-loader release builds link. The new RP2350 app uses
121,272 bytes static RAM, including the framebuffer; loader uses 1,088 bytes.
These are static estimates, not measured stack watermarks. The RP2350 resident
loader/semantic UI are installed. A full 44,344-byte app update through the Teensy
passed staging, flash verification and running-app identity readback on2026-10-21;
the normal rack image was restored. RP2040 remains build-only; power-cut recovery,
UI response and broader reliability still need physical qualification.
Jacob confirmed the earlier RP2350 v1 prototype boots and displays the offline page. Rack page readbacks/button events worked at nominal 25 kHz using
host internal 22 kohm pull-ups after correcting wiring. Jacob confirmed directions
match on the second display module; screen-Up failed on the first module/contact
path. I2C waveforms, all nine keys and long-term reliability remain unqualified.

The framebuffer is 115,200 bytes in static RAM. Local SPI starts conservatively
at 16 MHz. Geometry is 240x240 with MADCTL 0xb0 and column offset 80, rotated
180 degrees from Waveshare's 0x70 orientation at Jacob's request. Jacob confirmed
the rotated RP2350 image is fully visible; the driver supplies its init sequence.
Gamma and color order remain unqualified on the purchased modules.
GP13 backlight now uses50% duty hardware PWM at25kHz, following the vendor
example's half-duty brightness instead of full-on drive. The page and empty
meter tracks are RGB565 zero; physical black-level improvement remains a visual
check. The rack stays awake.

## Updating the panel through the Teensy rack

**RP2350 bench transfer passed; broader reliability is unqualified.** The first combined `panel.uf2` needs
Pico USB BOOTSEL once to install the resident loader. The old v1 prototype could not install it over I2C; Jacob's RP2350 now has the
resident loader installed. Afterward, no extra wires are needed: rack
USB -> Teensy updater -> SDA/SCL -> Pico loader. The normal/live image never starts
an update automatically. This is an explicit bench maintenance operation that
pauses rack audio; the tool restores the normal rack image afterward.

Build initial USB image and future app-only package:

```sh
sh tools/build_pico_panel.sh pico2    # original Pico: pico
```

Outputs in `target/pico-panel/pico2/`:

- `panel.uf2`: initial combined loader, relocated app, active record and blank
  staging/pending space. **Use this for BOOTSEL**, not the raw relocated ELF/bin.
- `panel.osp`: header + app, linked at `0x10010000`, for future I2C updates.
- `panel.elf`, `loader.elf`: frozen build/debug identities.

For later updates, rebuild the package and both rack images without accessing
hardware (set the actual production key path locally; never print its contents):

```sh
OSRF_PROFILE="$PWD/configs/teensy41_rack_si4463_studioadc.toml" \
OSRF_KEYS_FILE=/absolute/path/to/osrf-keys.toml \
OSRF_PANEL_PACKAGE="$PWD/target/pico-panel/pico2/panel.osp" \
sh tools/build_panel_update_rack.sh
```

`target/panel-update-rack` contains the opt-in maintenance updater, normal
`pico-panel` restoration image, exact ELFs and SHA256SUMS. The maintenance branch
diverges before ADC/radio/audio initialization. It keeps the boot watchdog alive
between bounded transport delays. It waits for bus idle after controller setup;
no immediate recovery/transaction race is required. It does not set frequency or
route settings. It explicitly checks board identity, vectors, length and full
SHA-256 before requesting loader mode. It recognizes an already installed image
and skips flash writes.

Validate artifacts without opening a port:

```sh
python3 tools/flash_panel_via_teensy.py --directory target/panel-update-rack \
  --port /dev/cu.usbmodem11101 --expected-location 0-1.1.1
```

Adding `--flash` performs the maintenance update. The port and location must be
those of the **rack**, never the pack; the tool also retains its USB serial
identity across resets when the device supplies one and verifies all four ELF/HEX hashes before touching it.
It installs the maintenance image, decodes that exact ELF's bounded capture to
`upload.raw` / `upload.txt`, waits for running-app readback, then restores the
normal rack even if the transfer reports failure. Restoration failures are
reported and require recovery, not a success message. Pyserial,
`teensy_loader_cli`, `defmt-print` and `rust-objcopy` are local prerequisites.
Current internal22k/25kHz wiring makes transfers take tens of seconds, not instant.
A full maximum-size app takes longer; increase `--timeout` for large future images.

### Recovery, integrity and limits

The first 2 MiB use the same map on both chips:

| Flash offsets | Purpose |
|---|---|
| `0x000000..0x00ffff` | Resident loader, never an I2C write target |
| `0x010000..0x0cffff` | 768 KiB UI app, fixed vector address |
| `0x0d0000..0x18ffff` | Staged app, separate from the running app |
| `0x1f0000..0x1f0fff` | Active manifest |
| `0x1f1000..0x1f1fff` | Pending install manifest |

Protocol commands `0x40..0x47` implement Enter, Info, Metadata, Start, Data,
Finish, Run, Abort. Every mutation has CRC16; offsets are relative to the app,
sequential and bounded, with idempotent identical retries. Header CRC32, image
CRC32 + SHA-256, board identity and stack/reset vectors must match. The loader
checks each programmed page. It commits a pending manifest **after** all staged
bytes verify, then copies to the fixed app slot, verifies it again and publishes
the active record. Pending is erased last. A reset/power interruption before
commit keeps the old app; an interruption during copying resumes from the staged
copy on the next boot. Simulations cover interrupted installs, torn records,
corrupt staging, wrong board/address, incomplete/out-of-order transfer, duplicate
packets and end-to-end upload/running-app readback. Physical power-cut testing
has not been performed.

Hold the panel's printed **Y** while powering/resetting the Pico to stay in the
resident loader if a valid-but-broken UI cannot answer Enter. Release Y before
starting the update. No RUN/IRQ/BOOT wires are needed for this path. A hard fault
holding SDA can require a power cycle. A damaged resident loader still needs USB
BOOTSEL/SWD.

This bench path has integrity checks, **no signature authentication or automatic
rollback from a logically broken app**. Staging/recovery is not full A/B rollback.
It does not replace the product's signed-bundle/A/B requirements in D39. Loader
updates themselves remain a deliberate USB/SWD operation. The prepared `roundtrip.osp` bench package adds 256 erased-value padding bytes to
the same app to force a real transfer after the combined USB install; its identity
differs, its executable UI is unchanged. The maintenance artifacts currently embed
that package. Re-running them afterward tests the no-write/already-installed path.
A no-op result alone does not qualify flash programming. The first RP2350 hardware transfer staged44,344bytes from7.94s through41.75s
and reported verified/running at43.78s; normal rack restoration succeeded. An
earlier attempt stopped before any image transfer because an immediate manual
bus recovery left BUS_BUSY; waiting for idle without that redundant recovery
fixed it. That failed capture and successful capture remain under
`target/panel-update-rack/first-attempt/` and `upload.raw`/`upload.txt` respectively.
The source tool initially assumed PJRC's VID; it now checks the source-verified
imxrt-log VID:PID `5824:27dd`, exact rack USB location and serial identity if
available. Jacob confirmed resumed music, mix list/meters, Up/Down/Center/B navigation
and improved response after the update. A40s post-restore capture recorded panel
reconnection by13.07s, errors counter3 unchanged at22.89/32.89/42.90s, meter
transactions around7.0–7.6ms, executor I2C holds2–3us after settling and zero
reported audio-port underruns. Earlier retries are retained, not claimed absent;
the known separate ADC control-bus warning also persists. Captures:
`normal-after-update.raw`/`.txt`; a later12s capture at87–97s (`normal-settled`)
also showed connected/errorcount3 and zero reported port underruns. These are
bounded captures, not a continuous soak. Physical route Apply/readback, all-key/stress,
recovery-key and power-cut tests remain pending.

## Rack graphical UI

The live UI follows [the rack writeup](../../docs/ui/RADIO_CODEC_UI.md) and the
`ui-demo-panel` mix-grid renderer, adapted to240x240. See the
[implementation mapping and preview command](../../docs/ui/PICO_RACK_IMPLEMENTATION.md).
It uses mix tiles, source names, stereo color meters, selected labels, red drafts
and joystick-focusable Apply/Undo/Back/lock. Rendering stays entirely on the Pico;
normal telemetry updates repaint only affected meter regions. Legacy text pages
remain for migration. Unsupported driver controls are not presented as working.

The rack stays awake; Jacob deferred automatic sleep for this unit. Source18165801
passed26core tests, RP2040/RP2350/rack/updater builds and exact-renderer PNG/pixel
equivalence checks. The61760-byte graphical app transferred and verified through
the rack at58.66s on2026-10-21; the normal rack image was restored. That live trial
failed with repeated INFO mismatches and a mixes/Waiting screen cycle, confirmed
by Jacob. Captures are retained under `target/panel-graphics-rack`.

The slave bus now runs on its own interrupt executor (SWI0/P1, hardware I2C/P0),
so synchronous framebuffer drawing cannot starve FIFO service. Rendering, input
and UI housekeeping remain on the thread executor. Native host INFO mismatch
logs include actual/expected session, generation and rejected count. See the
implementation mapping for subsequent hardware results. The62,496-byte priority
fix installed and verified; normal rack restored. In the bounded60second capture,
six reports12.017–62.057s show connected=true, zero panel errors and zero port
underruns (593meter updates by the last report). Jacob confirmed the graphical
screen/navigation and music work; the follow-up uses spatial navigation and
continuous meter zones with black unfilled tracks. Broader reliability and a
physical route Apply remain unqualified.

## Pack power direction (not implemented; deferred for this rack)

Jacob requests an on-demand pack UI: approximately 10 seconds without button
input turns the screen off and sleeps the UI Pico until a button wakes it. This
is independent of the host audio/radio, which must continue uninterrupted. The
installed/prepared firmware still keeps the screen active; no sleep-power result
has been measured.

A first planning allowance is 5–10% shorter pack runtime with occasional UI use;
it is not a prediction from measured pack current. The exact penalty depends on
screen brightness/on-time, the Pico's actual sleep state, board leakage, converter
losses, and pack/volume baseline. Use power on a common supply basis, not currents
measured at different voltages:

`runtime_with_UI / runtime_without_UI = P_pack / (P_pack + P_UI_average)`

`P_UI_average = duty_on * P_UI_awake + (1 - duty_on) * P_UI_asleep`

For illustration only, a 0.35 W no-UI pack plus 0.25 W awake / 0.03 W sleeping UI,
awake for 10 seconds every five minutes, adds about 0.037 W average and cuts runtime
about 9.6%. A 0.005 W sleeping UI under the same assumptions adds about 0.013 W and
cuts runtime about 3.6%. These include assumed whole-panel loads; they are not
component guarantees or a measured consumption budget for the current Teensy pack.

Waveshare lists [40 mA operating current](https://www.waveshare.com/wiki/Pico-LCD-1.3)
without a stated measurement voltage; at 5 V this would be 0.20 W for the display
module alone. Raspberry Pi's [Pico 2 datasheet](https://datasheets.raspberrypi.com/pico/pico-2-datasheet.pdf)
shows typical simple active applications around 62–64 mW and deep power states
around 0.74–1.16 mW for the Pico board alone. The official
[low-power SDK table](https://github.com/raspberrypi/pico-sdk/blob/master/src/rp2_common/pico_low_power/include/pico/low_power.h)
measures ordinary sleep around31mW and low Pstates around1.1–1.3mW at5.2V. LCD sleep
and board regulator/leakage add to these values. A dark framebuffer alone does not
remove the backlight load, and ordinary async waiting is not deepest sleep.

Implementation needs to coordinate host and panel: turn off BL, send LCD sleep,
stop rendering/key polling timers, negotiate suspension of meter/command traffic,
then enter an appropriate button-wake power state. Continuous I2C polling must
not keep waking the panel. Validate which buttons can wake the selected mode;
“any button” and minimum-power Pstate must not be assumed interchangeable. On
wake, consume the first press for waking only, re-read current host state and
preserve explicit Apply semantics. Define draft retention separately from deep
power-state SRAM retention; never apply a saved draft on wake. A rebooting sleep
state must also distinguish wake-up from loader recovery so a waking Y press does
not accidentally leave the panel in its resident updater. The same four wires
can suffice for button-only wake and host resynchronization, but the sleeping
panel must be an expected host state rather than a repeated bus-fault recovery.

Qualification: compare battery-side power at the same audio volume/load with no
panel, active panel, LCD off, and fully sleeping panel. Check wake latency,
button behavior, repeated sleep/resume, any back-powering through SDA/SCL and
whether host audio continues without new faults. Do not change converter wiring
or disconnect a live pack during another agent's capture.

## Pico-owned rack UI (semantic protocol v2)

The Pico owns menu navigation, Show Lock, draft settings, text/layout and LCD
rendering. The host sends observed rack data and validates explicit commands.
No screen pages or raw button events cross the v2 link during normal operation.
Both Pico and rack need semantic protocolv2 once. The initial combined UF2 installs the
resident updater and relocated UI over Pico USB; subsequent UI updates can be
relayed through the rack over the same I2C wires. The new Pico also accepts the
original v1 bench host during migration.

The host caches mix/input descriptors, observed routes and master gain/mute. It sends configuration
only when these change, and small meter/state deltas when readings change (or a
500 ms heartbeat). Two input meters occupy an 18-byte packet. An idle command poll
reads only four bytes; full command data is fetched only for an explicit Apply.
The current short-wire bench keeps nominal25kHz/internal22k pull-ups: the100kHz
trial was unreliable and was reverted. No faster clock is required for local UI.

Left/Right selects adjacent mix tiles; Up/Down moves between rows and wraps
first/last rows. Center opens a mix. Show Lock is disabled by default (D69): no badge/header stop, and held Y
is ignored. The optional `show-lock` feature restores the previous lock and
relock-on-reconnect behavior.
The settings page shows Name, Input, Level, Mute, and observed Format. Name opens
a local eight-character keyboard when the host advertises support. Name Apply
uses the existing host rename validator/executor and waits for observed readback;
it does not apply any pending route/master draft. Arrows navigate positions,
characters and footer actions; Center types, and `_` means space. Undo restores
the current observed name. Center on Input
opens the demo-style module grid: stereo pairs, Split for separate left/right
choices, mono channels, meters, Off and Back. Choices stage drafts. Left/Right
adjusts the mix master in0.5dB steps or Mute. Mono/stereo remains fixed by this
bench's host layout; it is not an editable source-downmix switch. A `Rack:` header
shows the observed focused value; the status line names pending fields and
distinguishes Applying, Applied and unverified/refused commands.
Up/Down moves through rows and to the action bar; Left/Right selects Apply/Undo/Back.
Up from the action bar returns to Format. Red means pending;
A submits, X restores observed route/master, and B returns. Hold Center returns home. Center
clicks are emitted on release so a long hold cannot first apply a pending draft.
These actions render on the Pico, with changed pixel regions sent over local SPI. Input meter values
use the existing normalized0..100 scale. Off means silence for that route channel.
Metadata schema v3 advertises master support and adds observations inside the
unchanged352byte atomic page. Old v2 hosts remain usable with Level/Mute disabled.
Apply waits for route AND master readback; a queue ACK alone is not Applied.

Only explicit Apply queues a typed route/master or rename command with host session, configuration generation,
request sequence and age. The host checks bounds, freshness and generation, then
uses the existing audio-task command queue. Lost ACKs cannot repeat a command;
busy/stale requests require a new explicit press. Queue acceptance remains Waiting
for rack; Applied requires the requested route in a new observed configuration.
A stale link/reconnection discards temporary drafts and re-enables Show Lock.
Holding Y across a new host session cannot unlock it. Routes remain volatile
across rack reboots. Frequency/mode/ADC controls and presets remain outside this slice.

### Semantic wire records

Address0x42, one controller, little-endian integers. Metadata reuses the v1 atomic
chunk/commit transport below: outer page type2/subtype0, nonzero session and
configuration generation, then240 bytes of bounded data (mix/input counts,
frequency, eight mix descriptors and eight input-slot descriptors). It is data,
not a formatted screen. The Pico validates the complete record before replacing
its observed configuration. Remaining transport padding is zero.

| Register/command | Meaning |
|---|---|
| select0x30 / read24 | OSPS, version2, active flag, session, generation, meter sequence, rejected count, freshness, CRC |
| select0x34 / read4 | Pending request sequence or0, CRC |
| select0x31 / read24 | Typed route request: sequence, session, generation, mix, L/R inputs, age, CRC |
| write0x32 | Session, generation, meter sequence, offset/count, ADC-control status, up to16 normalized meter values, CRC |
| write0x33 | Session, request sequence, result (queued/busy/stale/invalid), CRC |

All new records use CRC16-CCITT-FALSE, little-endian trailing CRC. Replies are
fixed-length; writes never exceed32 bytes. Metadata remains atomic, partial data
cannot become active, and telemetry replay does not refresh a stale reading.
See `core/panel/src/state.rs` and its host/Pico roundtrip tests. Wire1 remains
available solely for original bench images. The host's `pico-panel` feature now
contains only a state/command adapter, with no UI formatting or raw-key handling.

## Bench protocol v1

I2C address **0x42**, host sole controller, 100 kHz initially / 400 kHz maximum.
Read replies are exactly 16 bytes. Replies end with CRC16-CCITT-FALSE over bytes
0..13, initial 0xffff, polynomial 0x1021, stored little-endian at 14..15.

| Transaction | Meaning |
|---|---|
| write `[0x00]`, repeated-start read 16 | `OSFP`, version, pending count, dropped count u16, rejected count u16, displayed page sequence u32, CRC |
| write `[0x0f]` | Begin a page, discard old partial-write mask |
| write `[0x10, chunk, 16 data bytes]` | Stage one of 22 page chunks |
| write `[0x11, crc_lo, crc_hi]` | Commit only a complete, valid page with matching CRC |
| write `[0x20]`, repeated-start read 16 | Oldest event: sequence u16, key u8, age-ms u16, host session u32, five reserved bytes, CRC; zero sequence means none |
| write `[0x21, seq_lo, seq_hi]` | ACK only the matching oldest event |

Pages are 352 bytes. Byte 0 version=1, byte 1 rows=12, bytes 2..5 sequence u32,
6..9 host-session u32, 10..15 reserved. Then 12 rows of 28 bytes: RGB565 u16,
text length u8, 25 printable ASCII bytes. All integers little-endian; text is
bounded, never silently truncated. New nonzero sequences heartbeat even an
unchanged page. Use a new nonzero session after host restart/panel reattachment;
it is a correlation token, **not authentication**.

Keys 1..9 = Up, Down, Left, Right, Center, A, B, X, Y. Directions follow the
rotated screen (GP18/2/20/16); letter keys retain the board's printed labels.
Bit 7 means held for
700 ms; the host must map long presses explicitly (not repeat an Apply action).
nINT stays low while an event is pending. Reads do not pop it; ACK does.
Eight-event FIFO; overflow increments a visible counter. Events expire after
2 seconds. After 3 seconds without a fresh committed page, the panel shows
Host not connected and drops new input. New host sessions discard old inputs.
CRC/missing chunks/stale sequence failures retain the previous visible page.

The generic `osrf_panel::host::Host` validates CRC and page readback and prevents
dispatching an event twice after a lost ACK. Callers must bound I2C transfers and
map inputs through existing menu/control validation. A read/queue ACK never
means gear was configured: report settings only from host observations. Air
changes still require the existing Apply flow, and reconnection never replays one.
The panel resets its I2C peripheral on a failed/timed-out read response; host RUN
control is the separate recovery path if a panel crashes holding the shared bus.
