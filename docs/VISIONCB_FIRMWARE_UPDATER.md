# VisionCB rack: firmware updater

Branch `visioncb-pico-updater` (from `next` 8b5e42b9). Tags as in [HANDOVER.md](HANDOVER.md):
**[M]** measured on hardware, **[S]** host simulation/tests, **[I]** inferred / not verified.
**Nothing on this branch has run on a board.**

**Direction (Jacob, 2026-10-23):** the Pico panel updater is one part of a single firmware
updater that updates the rack's main firmware and the firmware on the Pico panel, the future
radio module and any audio I/O module. **Audio pauses while firmware is updating; that is
expected.** This applies the rack-side half of PLATFORM_PLAN D39 (one bundle, every component
updated by the rack, per-component apply inside a compatibility check; §3.11) to the VisionCB
rack. Revision history: the first version of this document (4b5d5270) designed a Pico-only
updater that kept audio running (PU1-PU9); §3 lists what changes.

## 0. Components

| Component | Today on the VisionCB bench | Image | Bus and owner | Target's own recovery | State |
|-----------|-----------------------------|-------|---------------|-----------------------|-------|
| **Main** (M7 + embedded M4 image) | VisionSOM RT1176 | flat NOR image, `OSRFUPD1` framing | FlexSPI1 NOR, M7 | none yet: written in place (no A/B); debugger or ROM serial downloader (J803) | works [M] (`tools/rt1176_update.py`) |
| **Panel** | Pico 2 (RP2350) | `.osp` (`OSPUI001`) | LPI2C1 0x42, M4 | resident loader, PENDING/ACTIVE records, interrupted installs resume [S] | written, untested (this branch) |
| **Radio module** | Si4463 (no firmware: configured by the host) | none | - | - | nothing to update |
| Radio module, product | EFR32FG23 (D56, provisional) | Gecko Bootloader image (GBL) | LPSPI2 control SPI + nIRQ, nBOOT on GPIO_LPSR_04 (D58), M7 | Gecko Bootloader forced by nBOOT; blank chip first-flashed on the radio bench board (D59) | not started (no FG23 module yet) |
| **Audio I/O module** | Studio ADC, PCM1863 (no firmware) | none | - | - | nothing to update |
| Audio I/O module, future | MCU or FPGA module (D18) | per module type | slot control bus (I2C) or FPGA config-flash SPI | module's own A/B or golden/primary (D39) | not started (no such module) |

**Pin note:** D58 puts the product's RADIO_nBOOT on GPIO_LPSR_04 (SO-DIMM pin 141). On the
VisionCB carrier that pad is J801-10, the SDA pin suggested on 2026-10-22 for a separate Pico I2C
bus (LPI2C5, LPSR_04/LPSR_05). Using it for the Pico on the bench is fine, but the radio-module
job would then need nBOOT on another pad on this carrier.

**Packs (Jacob, 2026-10-23): a pack update pauses audio too.** This replaces PLATFORM_PLAN
§3.11's "while audio keeps running" for packs. The over-the-air pack path is not designed yet;
it comes after the rack's own parts.

## 1. Model (FU*n*; Jacob 2026-10-23: make the code changes, implement the rest later)

| ID | Decision | Why |
|----|----------|-----|
| FU1 | **One updater, one host framing, a component per job.** One USB port and one 16-byte header form (magic, length, CRC-32); the magic names the component: `OSRFUPD1` main (unchanged), `OSRFPNL1` panel, later e.g. `OSRFRAD1` radio and `OSRFIOM1` I/O module with the slot index in the package. `panel::dispatch` gives the stream to whichever parser's magic matches; a new component is a new parser. The bundle of D39 later carries several jobs. | Jacob's direction; D39's per-component apply; the proven main-image parser stays as it is. |
| FU2 | **Maintenance mode: audio stops for any job.** When a job is accepted the M7 stops the radio and capture exactly as the main updater does today (`flexio2::stop`, `radio_off::disarm`: SDN high, FlexIO2 and the I2S DMA stopped), reports `PAUSED`, runs the job, then resets the rack, which brings audio back from a clean boot with the saved settings (D70). The pack mutes on carrier loss as it does at a rack reboot. | Audio pausing is expected; one tested stop path; a reset is the simplest deterministic restart and the main-image job resets anyway. |
| FU3 | **The core that owns a bus updates the part on it.** Main: M7 (FlexSPI). Panel: M4 (LPI2C1). Radio: M7 (LPSPI2, nBOOT, SDN). I/O module: whichever core owns that slot's bus (the M4 owns the ADC's I2C today). | No bus changes hands; the M4 keeps no audio duty while audio is stopped. |
| FU4 | **No pacing while audio is stopped.** The M4 checks CRC and SHA-256 at full speed and runs the Teensy uploader's plain sequence (`update::upload`), not `upload_paced`. The 2026-10-22 constraint (M4 bus reads delaying the eDMA) only matters while the eDMA carries audio. | Shorter jobs; less code to keep correct. |
| FU5 | **One staging buffer (OCRAM2, 512 KiB), one job at a time.** Unchanged from PU4. A job over 512 KiB (an FPGA bitstream) needs NOR staging: open (Q8). Since 2026-10-27 the rack image stages in the SDRAM instead (up to 4 MiB) once the SDRAM passed its boot test; OCRAM2 stays the panel package's buffer and the rack image's fallback; still one job at a time (§9). | |
| FU6 | **Verify before touching the target; the target verifies again.** Transfer CRC; component header (board, length, vectors, CRC, SHA-256); then the target's own check (Pico loader's staged SHA, Gecko Bootloader's GBL check, module A/B confirm). Unsigned until D39's signing lands (Q4). | Same as PU6, per component. |
| FU7 | **Order inside a bundle: parts first, main image last.** Each part job ends with the part's new identity read back; the main image is written last and its reset ends the update. If a part job fails the rack reports it and does not write the main image. | The running main image is the one that knows how to talk to every part; a failed part never leaves the rack on a new image it may not match. |
| FU8 | **Progress reaches every control client.** Job start, per-component progress and result are published like any applied state (C14 fan-out): HTTP clients see them; the panel would show it too, but its protocol has no state for it yet [I]. | The control API's fan-out rule (C14 in docs/control/VISIONCB_HTTP_API.md on `visioncb-http-api`). |
| FU9 | **Off by default** (`fw-update` feature, was `pico-update`) until a bench pass. | Same as PU8. |
| FU16 | **A staged update waits for a person** (Jacob 2026-10-26). A rack image or panel package staged over the USB log port is checked with audio running and then waits until someone confirms it on the front panel (two steps, Cancel focused) or through the password-protected control API (`POST /api/v1/update/confirm?confirm=1`); only then does FU2's maintenance mode start. A cancel, or nobody deciding within 5 minutes, drops it; a new transfer replaces it. Development benches can build with `unattended-update` (off by default) to write at once as before. The 134-baud serial-downloader request is kept as it is (recovery). §8. | Plugging a USB host in and sending data must never stop a show. |

### What runs where (target)

```
host --USB CDC--> M7: one header parser -> component job -> audio off (radio + capture), PAUSED
                    | main: stage SDRAM (OCRAM2 without it) -> NOR write (M7) -> reset
                    | panel: stage OCRAM2 -> Mailbox -> M4 -> LPI2C1 -> Pico loader -> reset
                    | radio n: stage OCRAM2 -> M7 -> nBOOT low, SDN release -> SPI bootloader -> reset
                    | I/O slot n: stage OCRAM2 -> owning core -> module bootloader -> reset
```

## 2. Pico panel job as built (4b5d5270)

Built and host-tested; superseded where §3 says. Teensy background first.

### 2.1 How the Teensy rack updates the Pico

Source: `profiles/teensy41_audio_app/src/panel_update.rs`, `core/panel/src/update.rs`,
`profiles/pico_panel_loader`, `tools/build_pico_panel.sh`, `tools/package_pico_panel.py`,
`tools/build_panel_update_rack.sh`, `tools/flash_panel_via_teensy.py`, and the install records in
[PICO_RACK_IMPLEMENTATION.md](ui/PICO_RACK_IMPLEMENTATION.md).

- **Not resident in the rack firmware.** `panel-update` builds a separate *maintenance image* of
  the Teensy rack with the `.osp` package embedded (`include_bytes!`, `OSRF_PANEL_PACKAGE`). It
  turns the radio off, never starts audio or RF, uploads, logs `VERIFIED` or `FAILED`, then idles.
  `flash_panel_via_teensy.py --flash` flashes `updater.hex` (HalfKay), watches the defmt log for
  the verdict, then always flashes `normal.hex` back. **Audio is down for the whole update**
  plus two rack flashes. The recorded uploads logged `VERIFIED` 58.7-186.6 s after the
  maintenance image started [M] (records 2026-10-21/22, 60-204 KiB apps).
- **Package (`.osp`).** 64-byte header `OSPUI001`: board (1 RP2040, 2 RP2350), destination
  0x1001_0000, app length (256 B..768 KiB), SHA-256, CRC-32 of the app, CRC-32 of the header;
  then the app binary. Built by `tools/build_pico_panel.sh` (it also writes the first-install
  `panel.uf2` with the loader).
- **Pico side.** A resident loader (first 64 KiB of flash, never an update target) owns all
  flash writes. App slot 0x1_0000 (768 KiB), staging slot 0xD_0000, ACTIVE and PENDING records at
  0x1F_0000 / 0x1F_1000. The running app enters the loader on an `ENTER` packet (watchdog scratch
  + reboot). The loader takes `META` (header in four parts), `START`, `DATA` (16 bytes per
  packet, offset-ordered, idempotent retries), `FINISH` (full SHA-256/CRC/vector check of the
  staged copy, then writes PENDING), `RUN` (reboot). Every reset runs `recover()`: a valid PENDING
  is copied to the app slot, checked, ACTIVE written, PENDING erased last; an invalid one never
  erases the running app. Host tests prove every flash mutation of an install can be cut and
  resumed [S] (`every_install_mutation_can_be_interrupted_and_restarted`).
- **Host uploader** (`update::upload`): status query (bounded retry of a bad status only),
  package check before `ENTER`, no-op when the Pico already runs the same image (length, CRC,
  SHA prefix), paced packets (1 ms; 20 ms at page ends; 400 ms at 4 KiB erase boundaries), a
  status readback every 256 bytes, `FINISH`, `RUN`, then up to 120 s of status polls for the new
  app's identity.
- **If interrupted:** before `FINISH`, the Pico's old app still boots after a Pico power cycle
  (no PENDING). A Pico left powered in its loader stays there until the next upload or power
  cycle; the next upload resumes from the loader state (no `ENTER`, `ABORT`, restart). A loader
  left in `READY` (PENDING written, `RUN` not sent) refuses a new `START`
  (`Refused(State)`); a Pico power cycle installs the pending image.

### 2.2 VisionCB panel job (PU1-PU9 as built)

| ID | Decision | Why |
|----|----------|-----|
| PU1 | **Resident, audio keeps running.** No maintenance image: the normal rack image (built with `pico-update`) takes a panel package on its USB log port while capture, codec and radio run. | The M4 owns the panel bus, so the M7's audio path need not stop. Avoids two NOR rewrites of the rack per panel update. |
| PU2 | **The M7 only moves bytes.** It frames the package off USB, copies each USB packet into OCRAM2 (`STAGE_ADDR` 0x202C_0000, 512 KiB) and cleans it out of its D-cache, posts a job, and relays progress. No CRC/SHA on the M7, no waits on the M4, no I²C. | Hard requirement: audio/radio timing independent of panel work. The rack updater computes its CRC inside a critical section; the panel path does not. |
| PU3 | **The M4 does the work, paced.** Between panel polls it takes the job, stops serving the panel, checks the transfer CRC 1 KiB per ms, checks the package (SHA-256 etc.) 1 KiB per ms (`upload_paced`), then runs the Teensy uploader's exact send sequence on LPI2C1, through the same `i2c_guard` (paced status polls, 10 ms transaction deadline). The 1 ms quiet interval of the main loop stays. A fresh panel session is served afterwards. | 2026-10-22: the M4's back-to-back bus reads (GPT1) delayed the eDMA. Keep M4 bus access bounded and spaced. |
| PU4 | **One staging buffer, one updater at a time.** OCRAM2 is shared with the rack image updater. `panel::dispatch` feeds host bytes to both parsers one byte at a time until one matches its magic (`OSRFUPD1` or `OSRFPNL1`), then only to that one. A posted panel job keeps the stream until the M4 finishes: rack headers then get `PANEL BUSY` and nothing is written. While a rack image is arriving the panel parser sees no bytes; a panel header that completes while one is staged gets `PANEL REFUSED 2`. | The M4 reads OCRAM2 for minutes; a rack transfer would overwrite it. |
| PU5 | **Framing like the rack updater.** 16-byte header (`OSRFPNL1`, length, CRC-32 of the package), `PANEL READY`, package, `PANEL RECEIVED <crc>`, progress `PANEL CHECK/SEND <done> <total>`, `PANEL OK` or `PANEL ERR <code> <arg>`; raw `\0OSRF:...\0` packets among the defmt frames. A stalled transfer is dropped after 3 s (`PANEL TIMEOUT`). | Same port and the same host parsing (`rt1176_update.py`'s reply format); the logger keeps running. |
| PU6 | **Verification = the Teensy's.** Transfer CRC-32 (M4), then `.osp` header CRC, board (from the Pico's status), destination, length, vectors, app CRC-32 and SHA-256 (M4, before `ENTER`), then the loader's own staged SHA-256 check and its install/readback, then the new app's identity. No signature: the `.osp` format has none today (open question Q4). | Reuse what the loader already enforces; no new Pico firmware needed. |
| PU7 | **M4 failure handling.** If the M4 panics (`ready` = 3) or its beat stops for 5 s during a job, the M7 gives the job up (`PANEL ERR M4`) and frees OCRAM2. | The M7 must not be held by a dead M4. A hung-then-resumed M4 could read OCRAM2 again; the loader's SHA check would refuse a changed image [I]. |
| PU8 | **Off by default.** Cargo feature `pico-update` on `osrf-profile-rt1176-rack-app` (passed to the M4 by build.rs). Without it neither core contains updater code; only the shared block's layout tag moved (0x4F53_0001 → 0x4F53_0002, `Shared::panel` added after `control`). | Normal behaviour unchanged until the path has run on the bench. |
| PU9 | **Host tool:** `tools/rt1176_panel_update.py`. Checks the `.osp` as `Header::parse/matches` do; opens the port only with `--port … --send`. `--stop-after` and `--no-host-check` for fault tests. The Teensy tools are not reused for transport (they flash HalfKay images); the package builder (`build_pico_panel.sh`) is. | |

Timing estimate [I]: with the M4's 1 ms quiet interval each 16-byte packet costs about 2-3 ms
plus the Teensy uploader's erase/page waits: roughly 60-90 s for a 200 KiB app, then the
loader's install and the new app's boot.

#### What runs where (as built)

```
host --USB CDC--> M7 USB task: dispatch -> rack updater (OSRFUPD1) | panel Receiver (OSRFPNL1)
                                                 |                     | copy + D-cache clean
                                                 v                     v
                                     OCRAM2 0x202C_0000 (one user at a time)
                                                                       | Mailbox (shared block)
                                                                       v
                         M4 main loop: serve panel ... take job -> CRC (paced) -> upload_paced
                                                                       | LPI2C1, 0x42
                                                                       v
                                                         Pico app -> ENTER -> resident loader
```


## 3. Changes from the first version

| Was | Becomes | State |
|-----|---------|-------|
| PU1 audio keeps running | FU2 maintenance mode | **Done.** The M7 stages the package with audio running; then `main::panel_job` stops the radio and capture (`flexio2::stop`, `radio_off::disarm`), posts the job, serves only the log and `pico_update::poll` until the verdict, sends `PANEL RESET` and resets. The audio tasks never run again in that boot. |
| PU2 M7 only moves bytes, never waits | FU3 | **Done** (the maintenance loop waits on the job; the M7 still never touches the panel's bus). The 1-in-256 throttle on looking at the M4 is gone. |
| PU3 paced M4 work | FU4 unpaced | **Done.** The M4 checks the CRC in one pass and runs `update::upload`. `core/panel/src/update.rs` is back to `next`'s (no `upload_paced`, `matches_paced`, `crc32_step`). |
| PU5 `OSRFPNL1` panel framing | FU1 | Kept: the magic is the component field. |
| PU7 M4 failure gives the job up | unchanged; the rack then resets | Done (the reset follows every verdict). |
| PU8 `pico-update` | FU9 `fw-update` | **Done.** |
| PU4, PU6, PU9 | FU5, FU6, FU1 | unchanged |
| - | FU7 parts before the main image | **Done host-side:** `tools/rt1176_fw_update.py` (below). |
| - | FU8 progress to every client | Later: needs the HTTP API. |
| - | radio and I/O module jobs | Later: no module with firmware exists yet. |

The Pico-side protocol, the `.osp` package and the OCRAM2 hand-over do not change. Host side:
`tools/rt1176_panel_update.py` shows `PANEL PAUSED` and `PANEL RESET` and says the rack resets.

**One host tool and the bundle (FU1, FU7).** `tools/rt1176_fw_update.py` updates any component
(`send PORT --main rack.bin`, `--panel panel.osp:pico2`, or both) or a bundle (`send PORT
bundle.osfw`); `make-bundle` and `check` build and verify one. A bundle is a stored zip with
`manifest.json` (format `osrf-fw-bundle` version 1, bundle version, rack board, and per component
its kind, board, file, length and SHA-256) and the files. It is checked whole before anything is
sent (format, lengths and hashes, no unnamed file, one component per kind, each component's own
checks) and applied parts first, main image last; a part that fails stops it before the main
image. Not signed yet (Q4). `rt1176_update.py` and `rt1176_panel_update.py` stay as they are for
single jobs and fault tests; the new tool calls their transfer functions (`send_image`,
`wait_reboot`, `send`). Tests: `tools/test_rt1176_fw_update.py` (7, no hardware). Bench
2026-10-23: `send --main` reinstalled the running image (FLASH OK, one boot, clean audio); a
bundle with a panel component has not run (Pico down).

## 4. Files

| Where | What | Verified |
|-------|------|----------|
| `core/panel/src/update.rs` | unchanged from `next` | 91 host tests pass with `update,graphics` [S] (with `show-lock` 2 `design::live` tests fail on `next` too) |
| `profiles/rt1176_audio_app/ipc/src/panel.rs` | `Receiver` (framing), `dispatch`, `Mailbox`, `Outcome` | 21 + 3 host tests pass [S] |
| `profiles/rt1176_audio_app/ipc/src/lib.rs` | `Shared::panel`, `LAYOUT` 2 | builds |
| `profiles/rt1176_audio_app/src/update.rs` | `claimed()` for the routing | builds (rack and bring-up app) |
| `profiles/rt1176_rack_app/src/{pico_update,main}.rs` | M7 half; `panel_job` (maintenance loop) | builds with and without `fw-update` |
| `profiles/rt1176_rack_m4/src/{main,pico_update}.rs` | M4 half; main loop's per-poll work in `Step` | builds (M4 image 87,544 B with the feature, 78,600 B without; limit 128 KiB) |
| `tools/rt1176_panel_update.py`, `tools/test_rt1176_panel_update.py` | host side | 6 tests (1 skipped without `PANEL_OSP`) pass against a simulated rack [S]; check-only run on `wpf-pico-ui/target/mix-settings-install/panel.osp` passes |

Build: `OSRF_KEYS_FILE=… OSRF_PROFILE=$PWD/configs/rt1176_visioncb_rack.toml cargo build --offline
--release --target thumbv7em-none-eabihf -p osrf-profile-rt1176-rack-app --features fw-update`.
With the feature the M7 `.text` (ITCM) is 198,500 B of 256 KiB (194,380 B without).

## 5. Open questions

- **Q1. Loader at 100 kHz.** The Teensy updater ran the bus at 25 kHz with the Teensy's internal
  pull-ups; the VisionCB M4 runs LPI2C1 at 100 kHz (the panel app works there [M]). The resident
  loader's responder at 100 kHz has not been exercised. If it fails, drop LPI2C1 to a lower
  rate for the job only (audio, and so the PCM1863, is stopped then).
- **Q2.** (Was: effect of a panel update on running audio.) Withdrawn by FU2: audio is stopped.
  What remains to check is that audio comes back cleanly after the job's reset.
- **Q3. A Pico left in its loader** (rack reset or power cut mid-job) is not brought back by the
  rack: the panel stays dark until the update is re-sent (it resumes from the loader state) or
  the Pico is power-cycled. Should the M4 send `RUN` when it finds the loader with a valid
  ACTIVE image and no job? (The Teensy does not either.)
- **Q4. Signing.** Neither `.osp` nor the rack image is signed; D39 wants one signed bundle.
  Out of scope for the bench updater.
- **Q5. Default on?** After a bench pass, decide whether `fw-update` goes into the default
  features and whether a D row (refining D39 for the VisionCB rack) records FU1-FU9.
- **Q6. A second job while one runs.** `rt1176_update.py` prints `BUSY` and then fails on "no
  READY": acceptable, or should it wait?
- **Q7. Packs.** Answered 2026-10-23: pack updates pause audio too (§0).
- **Q10. Owner keys and back-to-stock.** Should restoring the stock image (factory slot) also
  forget the owner keys, or keep them?
- **Q9. A settings save in flight.** Done (visioncb-rack-fixes 42104482): once a rack image or a
  panel package is staged, the M7's USB task runs `rack_names::quiesce` (a save now, then the
  flash lock held) before the audio stops; bench-verified for a rack image, not yet for a panel
  job.
- **Q8. Main image A/B** (later, per Jacob). The main job writes the running image in place (a power cut between
  erase and program leaves no bootable image; recovery is the debugger or the ROM serial
  downloader). D39 wants A/B with a self-confirmation. The VisionSOM's 16 MiB NOR has room for
  two slots; this needs a small bootloader stage. Same question for staging jobs over 512 KiB
  (an FPGA bitstream) in NOR instead of OCRAM2.

## 8. Confirmation before an update (FU16; built 2026-10-26, not run on a board)

**Why.** Before this, any host on the rack's USB log port could stop a show: a complete,
check-passing image was written at once (audio off, NOR rewritten, reset). Owner's decision
2026-10-26: plugging a USB host in and sending data must never stop a show.

**Flow as built** (default build: `http-api,fw-update`, no `unattended-update`) [S: host tests;
the firmware builds; nothing here has run on hardware]:

1. The host sends the header and the image or package; the M7 copies USB packets into OCRAM2
   as before (`update.rs` `on_host_bytes`, `pico_update.rs` `feed`), now only moving bytes.
2. **The receive-time check runs with interrupts on and audio running**, a few steps per pass of
   the USB task with a 20 us budget, about one step a pass (`staged.rs` `CHECK_BUDGET_US`; 100 us
   before 2026-10-27, which underran the radio port, §9):
   - rack image: the staged bytes' CRC-32 in 256-byte steps, then the image checks (`check_image`
     and the boot FCB), or for a compressed image a stepped inflate (`zimage::Verify`: at most
     64 stream bytes inflated or 256 bytes of output CRC-checked per step) with the same checks as
     the old one-pass `verify` (`update.rs` `check_step`). The old code ran all of this inside a
     critical section, interrupts masked, from the logger's poll.
   - panel package: the transfer CRC-32, the `.osp` header, the app's length, CRC-32, SHA-256
     and vector table in 1 KiB steps (`osrf_panel::update::PackageCheck`, `pico_update.rs`
     `check_step`), which the M7 did not check at all before (the M4 still checks again before
     sending, FU6).
   - The replies are as before (`RECEIVED`, `CRCFAIL`, `REFUSED`; `PANEL RECEIVED <crc>`, and
     new `PANEL REFUSED 4` transfer CRC / `5` package), now only after the check. The log line
     gives the check's total time, step count and longest step (to be measured on the bench).
3. **The checked image is offered** (`staged.rs` `poll`, `osrf_rt1176_ipc::confirm::Gate`):
   reply `WAITING <seconds>` / `PANEL WAITING <seconds>` (hex, 0x12c = 300), a log line, and the
   offer (id, kind, length, CRC, seconds left) in the shared block (`Shared::confirm`, layout
   tag 0x4F53_000B). The M4 shows it in `GET /api/v1/update` and, to a panel reporting
   configuration schema 8, in the System status: the panel opens a two-step prompt (Install /
   Cancel, Cancel focused at each step) over the home screens, and its System entry reads
   "Update waiting". Audio keeps running.
4. **Decisions**, each naming the offer's id so a decision cannot start a different image:
   - panel: Install twice sends `UpdateConfirm(id)` (request kind 6, payload `UPDATE-G` + id);
     Cancel sends `UpdateCancel(id)` (kind 7); Back only closes the prompt. The web page's panel
     lock does not apply (owner 2026-10-26); only the panel's own show lock (`show-lock`
     feature, off in the shipped build) refuses Install while engaged; Cancel always works.
   - API: `POST /api/v1/update/confirm?confirm=1[&id=N]` (C7's confirm, as for any disruptive
     change) and `POST /api/v1/update/cancel[?id=N]`; both are writes: the password when one is
     set, refused while the server has not heard the settings or cannot read them (fail closed).
   - The M4 writes the decision word to the shared block; the M7 acts on it in its USB task.
5. **Confirmed:** `CONFIRMED` / `PANEL CONFIRMED`, the image is locked (host bytes are dropped,
   no new header can replace it), the offer shows "installing" (API `state`, panel page), and
   the update runs exactly as before: settings quiesced, radio and capture stopped, the write
   (re-checking CRC and image with interrupts masked, as before) or the M4's panel job, reset.
6. **Not confirmed:** `CANCELLED`, `EXPIRED` (5 minutes, `confirm::TIMEOUT_US`) or `REPLACED`
   (a new header of either updater took the staging buffer; it gets `READY` and is checked and
   offered in turn) drop it; audio is never touched.

**The Updating screen** (2026-10-26, branch `panel-update-status`; previews in
[docs/ui/previews/update](ui/previews/update/index.html); not run on hardware). The M7 publishes
what is happening in the same shared record (`confirm::Board`, layout 12: phase, step, `done`
of `total` bytes, reason): uploading and checking with audio running, the prompt, then the
install's steps, then done or failed. The M4 sends it to a panel of configuration schema 9
(`system::Progress`: component, stage, step, reason, step `index` of `count`, bytes) as a screen
over everything: the component (Main, UI; Radio and I/O module reserved), a line saying what
happens now (Receiving over USB, Checking image, Waiting for confirm, Stopping audio, Erasing
flash, Writing flash, Verifying, Sending to panel, Restarting), "Step i of n" with a segment per
step, and a bar of the step's bytes where they are known (a full grey bar where they are not:
stopping audio, the masked re-check, the erase). Step ids are plain bytes (0..=63 reserved; an
unknown one reads "Working"), so new steps need no format change. Uploading and checking can be
hidden with Back (audio still runs); the install cannot.
- *Main:* the write's progress comes from `update::apply` through a callback (plain stores to the
  shared block with the M7's interrupts masked); the M4 never touches the NOR and keeps serving
  the panel, so the screen moves through erase, write and verify [I: not seen on a board].
  The erase is one ROM call: no progress inside it. Done is shown 1.5 s before the reset;
  a failure stays on screen (the rack stays up).
- *UI:* the M7 publishes "Sending to panel" before posting the job and the M4 serves the panel
  session 0.8 s more before taking the bus, so that is the last frame. The Pico's loader does not
  drive the display, and the Pico's reset releases the LCD's reset and backlight pins, so the
  screen most likely goes dark while the panel reflashes [I]; the new app then shows its boot
  screen. A job that fails before the loader (the M4's package check, a bus error) is shown as
  failed for 2 s before the rack resets.
- *Old panels* (schema 7 or 8) get no progress record and keep their behaviour; *builds without
  http-api* send no System status, so no screen.

**Builds without a confirm path.** Without `http-api` there are no panel System screens and no
API, so nothing can confirm: a checked image is dropped at once with `NOCONFIRM`. Such builds
need `unattended-update` to update over USB at all.

**`unattended-update`** (rack app feature, off by default; development benches only): a checked
image is confirmed at once, the behaviour before FU16 (with the check now stepped). Never in an
image that runs a show. The bring-up app (`rt1176_audio_app`) has no confirmation either.

**After a failed write** (steps 5-7, the NOR without a bootable image) the rack stays in its
maintenance loop with audio already stopped and takes a re-sent image without confirmation, as
before.

**Old and new parts together:**
- *Old panel (schema 7), new rack:* the rack sends the System status without the update field
  (an old panel refuses a status carrying it), so there is no prompt; confirm through the API
  or let it expire.
- *New panel (schema 8), old rack:* the rack never offers an update; nothing changes.
- *Old host tool, new rack:* after `RECEIVED` the old `rt1176_update.py` waits about 60 s for
  `FLASH OK` (printing `WAITING`): it succeeds if someone confirms within that time, else fails
  with "no FLASH OK/FLASH ERR" while the update keeps waiting on the rack until it expires. The
  old `rt1176_panel_update.py` waits up to its `--timeout` (900 s) for `PANEL OK`, so a confirm
  within 5 minutes works; an expiry makes it time out.
- *New host tools, old rack or unattended build:* `RECEIVED` then `FLASH OK` (or
  `PANEL PAUSED`) as before; handled.

**Host tools.** `rt1176_update.py`, `rt1176_panel_update.py` and `rt1176_fw_update.py send`
print "waiting for confirm on the panel or the API" and wait; with `--api HOST` (and
`--confirm-password PW`, or `OSRF_API_PASSWORD` in the environment, when the rack has a password;
it locks reads too) they confirm through the API themselves
after checking that the update waiting there has the CRC they sent.

**The 134-baud request is not gated (recovery path).** Opening the rack's USB log port at 134
baud (`tools/rt1176_update.py PORT --sdp`, or any terminal set to 134 baud) still makes the M7
stop the radio and capture and leave for the boot ROM's serial downloader at once, with no
confirmation: it is the documented recovery path for a rack whose image no longer updates
(profiles/rt1176_audio_app/README.md, item 3, "Recovery: the ROM's serial downloader"). It
stops the audio. **Nobody running a show
should have a serial terminal connected to the rack's USB port.**

**Tests** [S]: `osrf-rt1176-ipc` `confirm` (4: own decision or timeout, replacement, clock wrap,
ids) and `panel` (a holding receiver); `osrf-board-rt1176` `zimage` (the stepped check agrees
with `verify` at four step sizes on every existing case, and bounds each step); `osrf-panel`
`update` (stepped package check), `system` (the update field and requests on the wire) and
`design::live` (the prompt: opens by itself, two steps, lock, replacement, cancel, not over an
editor); `osrf-control` `rack_server` (`/api/v1/update`: password, fail closed, `confirm`,
the id, installing); `tools/test_rt1176_update.py` and `tools/test_rt1176_panel_update.py`
(simulated racks that wait, confirm, expire, cancel, replace, `NOCONFIRM`). Not host-tested:
`update.rs`'s and `staged.rs`'s firmware state handling (fixed addresses, ROM calls).

**Bench plan (not run).** With the default build: send an image, check the audio at the pack
keeps playing through `RECEIVED` and `WAITING` (and record the log's check time and longest
step), cancel on the panel, send again and let it expire, send again and confirm on the panel,
then through the API (`--api`), each time checking nothing is written before `CONFIRMED`; send a
second image while one waits (`REPLACED`); a panel package the same way; an old panel (schema 7)
against the new rack.

## 9. SDRAM staging for the rack image (phase 1; built and benched 2026-10-27)

Branch `sdram-staging` (from `next` d1245437). **Why:** the merged `next` image is 730,948 B,
477,474 B compressed: over both OCRAM2 limits (512 KiB plain, 471,040 B compressed), so it could
only be installed through the debug port. **Scope (Jacob 2026-10-26):** the existing USB path
stages the rack image in the 64 MiB SDRAM and writes the same NOR location as before; no A/B
slots, no bootloader change, no web upload, no flash-drive path (later branches).

**Flow.** As §8, except where the bytes go:

1. At boot, once the SDRAM passed its test (`sdram.rs`), the M7 calls `update::use_sdram`
   (log: `update: rack images stage in the SDRAM at 0x81000000 ...`). From then on a rack
   image's header stages into the SDRAM: plain or compressed, up to 4 MiB
   (`update::MAX_IMAGE_BYTES`; the rack app asserts it ends below the settings store at NOR
   0x7C_0000). A header taken before that (USB is served from early boot) keeps OCRAM2: each
   transfer records its buffer.
2. The receive-time checks are §8's (CRC-32, `check_image`, the boot FCB), stepped with audio
   running; the log line says where it staged (`staged in the SDRAM` / `staged in OCRAM2`).
3. The confirmation is §8's, unchanged (panel or password-protected API; `unattended-update`
   writes at once; nothing is written while audio runs; an unconfirmed image is dropped).
4. On confirm, `update::apply` re-checks the staged bytes with interrupts masked and writes the
   NOR from 0x3000_0000, reading the image out of the SDRAM: the same erase, program and
   read-back as before.

**Where in the SDRAM** (`osrf_rt1176_ipc::RACK_UPDATE_SDRAM_ADDR` / `_BYTES`): 0x8100_0000,
4 MiB, 16 MiB into the chip. The SDRAM's other users: the M4's web UI files at 0x8010_0000
(64 KiB, `RACK_M4_UI_SDRAM_ADDR`, copied at boot and by `m4_restart`), the only other data in
it (asserted not to overlap). The M4 maps the whole chip read-only (write-through cached) and
never reads the staging area. `m4-sdram-code` (named in `sdram.rs`) is not built on this branch.

**Cache rules.** The M7 sees the SDRAM through MPU region 7 (`m4::mpu_region::SDRAM`), opened by
`sdram.rs` only after a pass: Normal, not cacheable, shareable, never executed. So the staging
writes and the check's reads go straight to the chip: no clean or invalidate anywhere. The strict
map's no-access background still covers 0x8000_0000 on a rack whose SDRAM did not pass, and the
bring-up app's speculative-read guard (`m4::guard_unpopulated`, region 6) keeps it no-access
there; neither calls `use_sdram`, so they never touch it.

**Fallback.** A rack whose SDRAM failed or was skipped stages in OCRAM2 as before: 512 KiB plain,
460 KiB compressed (log: `update: no SDRAM, rack images stage in OCRAM2 ...`). Below that the
134-baud ROM serial downloader stays the recovery path (§8). Bench flag:
`OSRF_RACK_SDRAM_FORCE_FAIL=1` at build makes every boot report the SDRAM as failed without
touching it (`Outcome::Forced`: no M4, OCRAM2 staging).

**Host tool.** `rt1176_update.py` (default `--compress auto`) now sends the image plain at any
size up to 4 MiB; a rack staging in OCRAM2 only (SDRAM failed, or firmware before this branch)
answers `TOOBIG` to a plain header over 512 KiB, and the tool then sends it compressed when that
fits OCRAM2, or stops with nothing sent. The API confirm names the CRC of what was staged (the
compressed stream after a fallback). Older host tools send images over 512 KiB compressed, which
the SDRAM path also takes (up to 4 MiB of stream, 1 MiB of image).

**Check steps (fix found on the bench).** The receive-time check runs on the USB task, which
shares the executor with the encoder; the radio port's ring is 12 words (384 us). With §8's
100 us budget and 1 KiB CRC steps, every upload with audio running underran the port, on `next`
too [M]. Now: 256-byte CRC steps, copied out of the staging buffer in words before the ROM's
byte-wise CRC (the SDRAM is uncached: 1 KiB in place took 276 us), a 20 us budget (about one step
a pass), and 64/256-byte inflate steps. The panel package's check (`pico_update::check_step`,
1 KiB SHA-256 steps) gets the same budget but keeps its step size: not measured.

**Bench (2026-10-27, VisionCB rack + Teensy pack on pfr2-base) [M]:**

| Test | Image | Result |
|------|-------|--------|
| Big image over USB, SDRAM, unattended | 731,564 B (`sds-ff`) and 731,396 B (`sds-un2`, `sds-un3`, `sds-final` = 7e781d64) | READY to RECEIVED 0.21-0.32 s (upload ~0.2 s, check 114-128 ms; 226 ms in the first build); NOR write 11.1 s; `FLASH OK`; port back 15.4 s after the start; pack audio off ~16 s, its output back ~20 s after the write began |
| Upload, check and wait with audio running, final steps | 731,396 B twice, 495,356 B once (`sds-conf3`) | check 126 ms (2,858 steps, longest 32 us) / 86 ms (longest 44 us); encoder step max 420-426 us (384 us idle); **0 port underruns; 0 blocks concealed at the pack** |
| The same on `next` (OCRAM2, 1 KiB steps, 100 us budget) | 495,356 B three times (`sds-baseconf`) | check 42 ms (longest step 66-68 us); step max 623-641 us; **78-88 port underruns per upload; the pack lost 192-234 blocks and muted and re-settled each time** |
| The same, SDRAM with 1 KiB steps (first build) | 731,396 B three times (`sds-conf2`) | check 113 ms (longest 119 us); step max 559-565 us; 2-4 underruns; 233-1,163 blocks concealed |
| Partial upload, host stops | 400-600 KB of 731,396 B | `TIMEOUT`, dropped; 0 concealed |
| Corrupted upload (one byte flipped, header CRC of the good image) | 731,396 B | `CRCFAIL`, nothing written; 0 concealed |
| Wrong board in the image tag (`--no-host-check`) | 731,396 B | `REFUSED 00020020`, nothing written |
| Waiting, nobody confirms | 731,396 B (`sds-conf2`) | `EXPIRED` after 300 s, `dropped, audio untouched`; a second upload while one waits: `REPLACED` |
| Forced SDRAM failure (`OSRF_RACK_SDRAM_FORCE_FAIL=1`, `sds-ff`) | 731,364 B | `TOOBIG`, the tool stops: does not fit even compressed (477,776 of 471,040 B), nothing sent |
| Forced SDRAM failure | 495,356 B | staged in OCRAM2, checked 42 ms, written 7.1 s, `FLASH OK`; that image (SDRAM passing) then took 731,396 B through the SDRAM |

**Not tested:** a confirm through the API (`--api`): the bench rack's API has a password set
(401) that this run did not have; a confirm on the front panel; the confirmed install itself
runs the same `apply` as the unattended one above. A real SDRAM failure (only the forced one). A
compressed image staged in the SDRAM (only through the host tool's tests). The panel package
path (unchanged code, shares the check budget).

**Sizes** (`http-api,fw-update,unattended-update`): M7 ITCM `.text` 249,744 -> 249,872 B (of
262,144); M7 OCRAM code 57,248 -> 57,536 B (of 65,536); M4 code TCM image 130,456 B before and
after (of 131,072).

## 6. Bench test plan (Pico reconnected)

Preconditions: bench owner and ports per the Agent status file; identify the rack's CDC port
(not the pack's, not DAP/CONS). Keep the pack running and logging throughout. Every job
(including a failed one) stops audio after `PANEL RECEIVED` and ends with `PANEL RESET` and a
rack reboot; record when the pack's audio stops and comes back.

1. **Builds and packages (no hardware).** Build the rack default and `--features fw-update`;
   `sh tools/build_pico_panel.sh pico2`; `python3 tools/rt1176_panel_update.py
   target/pico-panel/pico2/panel.osp --board pico2` (check only). Freeze images + SHA256SUMS in a
   run folder.
2. **Regression, no update.** Install the `fw-update` rack image with `tools/rt1176_update.py`.
   Expect: M4 ready 1, `panel=1` in `rack health`, meters on the Pico, audio at the pack; 5 min
   capture with 0 overruns/underruns/DMA errors (as the 2026-10-22 acceptance).
3. **Same-image no-op.** Send the package the Pico already runs (if known; else skip). Expect
   `PANEL PAUSED`, `PANEL CHECK`, then `PANEL OK` with no `ENTER`, `PANEL RESET`. Confirms the
   OCRAM2 hand-over, the maintenance loop and the M4 check path with no flash write.
4. **Real update.** Send a different package (e.g. a rebuild of the current panel source).
   Record: total time, every `PANEL` line, the new app's identity, the audio gap at the pack.
   Pass: `PANEL OK`, `PANEL RESET`, the rack boots with the saved settings, panel back with the
   new app, audio at the pack afterwards with clean counters for 5 min.
5. **Fault cases** (each followed by a clean update):
   - `--stop-after 4096`: expect `PANEL TIMEOUT` after 3 s, no job, audio never stopped, panel
     still served.
   - `--no-host-check` with one app byte flipped: expect `PANEL ERR 4` (package) before `ENTER`,
     then the reset; the Pico keeps its old app.
   - Main image update attempted during a job: expect `PANEL BUSY`, nothing written.
   - Pico power pulled mid-SEND: expect `PANEL ERR 5/6/8`; Pico back on boots its old app.
   - Rack reset mid-SEND (debugger reset, or power): Pico stays in its loader, panel dark;
     re-send: expect it to resume and `PANEL OK` (Q3).
6. **Soak.** 30 min with the panel connected after the update; panel edits apply.

Any result goes into PICO_RACK_IMPLEMENTATION.md / the rack README with **[M]** tags only for
what was observed.

## 7. Signed updates and key enrollment (FU10-FU15; designed 2026-10-23, host side only built)

Jacob 2026-10-23: the rack firmware is open source. The updater accepts firmware signed by
approved keys; an owner can add their own key, seamlessly, confirmed by a press on the front
panel; or flash anything over the debug pins. Radio modules stay within their FCC grant by their
own Secure Boot and signed compliance tables (OpenStageRF-Hardware
docs/radio_module_requirements_2026-10.md 6.2a), not by the rack.

| ID | Decision | Why |
|----|----------|-----|
| FU10 | **Ed25519 signatures over the bundle manifest.** A bundle (format version 2) may carry `manifest.sig`: `{"key_id": ..., "signature": ...}`, an Ed25519 signature over the exact bytes of `manifest.json`, which lists every component's length and SHA-256, so one signature covers every file. `key_id` = the first 8 bytes of SHA-256(public key), shown as the **fingerprint** `XXXX-XXXX-XXXX-XXXX`. | Small keys (32 B) and signatures (64 B), a fast verify on the M7, no key-size choices to get wrong. |
| FU11 | **The rack checks the signature before any component is written.** A new job, the manifest (magic `OSRFMAN1`: manifest + signature), goes first; the rack verifies it against its trusted keys and then accepts only component jobs whose SHA-256 matches an entry of that manifest. A component without a verified manifest is refused (`fw-update` builds; the bench's unsigned path stays only behind a build feature). | The signature has to bind what is actually written, and the rack receives components one job at a time. |
| FU12 | **Trusted keys:** the project key(s) compiled into the image (cannot be removed) plus up to 8 owner keys in the settings store (`fw/key/NN`: public key, name, added-at; survives updates like every setting, D70). | Stock bundles always install; owners add their own. |
| FU13 | **Enrollment: one USB step and one press on the rack.** `rt1176_fw_update.py enroll PORT key.pub --name NAME` sends the public key (magic `OSRFKEY1`); the rack holds it as pending for 60 s and publishes "Trust key NAME, fingerprint XXXX-XXXX-XXXX-XXXX?" to the front panel (and, read-only, to every control client, C14 fan-out); the operator compares the fingerprint with the one the tool printed and confirms with a long press on the panel; the rack stores the key and answers `KEY OK`. No confirmation in 60 s: `KEY TIMEOUT`, nothing stored. **Only the front panel can confirm**: not USB, not the HTTP API, so a remote or USB-only attacker cannot add a key. Removing a key: the same confirm, from the panel's menu or the tool. | Jacob: seamless, no debug pins needed; a physical press is the presence check. |
| FU14 | **What an owner key may sign:** the rack image (`main`), the panel, I/O modules. A radio component signed by an owner key is refused by the rack with a clear message (the radio's own Secure Boot would refuse it anyway). | FCC: the radio's compliance layer is ours alone (radio requirements 6.2a). |
| FU15 | **Back to stock:** the stock bundle always installs over a custom one (the project key is always trusted); a later factory slot (PLATFORM_PLAN 3.11) restores the last stock image. Whether restoring stock also forgets owner keys: open (Q10). | |

Built (host side, `tools/rt1176_fw_update.py`, needs PyNaCl only for signing/verifying):
`keygen`, `make-bundle --sign KEY`, `check` (shows the signer's fingerprint, and with `--trusted`
whether it is trusted), `fingerprint`. Not built: the rack's manifest job, Ed25519 verify on the
M7 (needs an Ed25519 crate: none is in the offline cache), the key store, the enroll job and the
panel's confirm prompt (a Pico firmware change; the Pico is down).
