# Firmware update packages: one file for every part of the rack

Design, nothing built (2026-10-24, from `next` 0851d423). It answers Jacob's question: if
512 KiB is the limit for a USB update, how does one update package carry the main firmware, the
Pico panel, the radio cards and the I/O modules? Short answer: the package never sits in RAM. It
streams into a staging area of the boot NOR, is checked there, and each part is applied from the
NOR in turn.

It builds on [VISIONCB_FIRMWARE_UPDATER.md](VISIONCB_FIRMWARE_UPDATER.md) (FU1-FU15, the
updater as built) and PLATFORM_PLAN D18, D39, §3.11, D58, D59, D70, D71 and D79, and replaces
some of their details, as listed in §11. Decisions here are **FP*n***, proposed until Jacob
approves them. Approved ones get a D row in PLATFORM_PLAN.

Tags: **[C]** read in the code or docs on `next` 0851d423 (exists; not necessarily run),
**[M]** measured on hardware, **[S]** host tests, **[I]** inferred / not verified. Untagged
text is the proposal.

## 1. What exists today

| Fact | Tag |
|------|-----|
| Main image update over the USB log port: `OSRFUPD1` (16-byte header, flat image) staged in OCRAM2 (`STAGE_ADDR` 0x202C_0000, `STAGE_BYTES` 512 KiB), checked (CRC, `image::check_image`, boot FCB) and then written **in place at NOR offset 0**, with interrupts masked and audio stopped (`profiles/rt1176_audio_app/src/update.rs`). A power cut between the erase and the end of the program leaves no bootable image. | [C]; update [M] (README 2026-10-22) |
| `OSRFUPD2`: raw deflate, at most 460 KiB compressed (`STAGE_Z_BYTES`; the inflater's work area is the top of OCRAM2), inflated once to check and again while programming; image at most 1 MiB (`zimage::MAX_IMAGE_BYTES`, "the settings live from 0x7C_0000") (`boards/rt1176/src/zimage.rs`). | [C], host tests [S] |
| Panel: `OSRFPNL1` framing around a `.osp` (`OSPUI001`) package, staged in the same OCRAM2. The M4 sends it over LPI2C1 to the Pico's resident loader (`core/panel/src/update.rs` `upload(.., package: &[u8], ..)`), which stages it in the Pico's own flash (app 0x1_0000, staging 0xD_0000, ACTIVE/PENDING records 0x1F_0000) and resumes after an interruption. Audio is stopped for the job and the rack resets afterwards (FU2). | [C]; loader [S]; rack job not run on a board |
| Host bundle `.osfw`: a stored zip holding `manifest.json` and the files, optionally `manifest.sig` (Ed25519 over the manifest bytes). **The rack never sees it**: `tools/rt1176_fw_update.py` unpacks it and sends one job per component, parts first, main last (FU7). The rack checks no signature yet (FU11 not built). | [C], 7 host tests [S] |
| Boot NOR: **W25Q128FW, 16 MiB**, 4 KiB sectors, 256-byte pages (`image::FLASH_BYTES`, `fcb.rs`; `check_fcb` refuses any other size). The brief's "8 MB W25Q64" is the Teensy's NOR; the settings offsets were picked for it and kept. | [C] |
| The M7 runs only from ITCM after boot ("nothing runs from the NOR afterwards", `rt1176_rack_app/build.rs`); the M4 never reads the NOR (`rt1176_rack_m4/src/main.rs`). So NOR erase and program do not stall code on either core. | [C] |
| Settings: the keyed store and its predecessors at 0x7C_0000..0x7D_4000 (`core/persist`: `mix_names` 0x7C_0000, `rack_settings` 0x7C_2000, `keyed` 0x7C_4000 + 2 x 32 KiB banks), written by the M7 while audio runs, yielding between flash steps. `nor_flash::FLASH_LOCK` is an embassy mutex **inside the M7's executor**, not a cross-core lock (the M4 has no NOR access to guard). `rack_names::quiesce` saves and then holds the store before an update stops audio. | [C] |
| Watchdog: RTWDOG3, boot phase 3 s, run phase 1 s, reset reaches the whole system (`radio_off.rs`). | [C]; behaviour on the 1170 unverified (the module says so) |
| FlexSPI on the 1176 has AHB address remapping (`HADDRSTART.REMAPEN`, `HADDREND`, `HADDROFFSET` in imxrt-ral 0.6.2's `imxrt1176_cm7` FlexSPI block). | [C] registers exist; behaviour [I] |
| Control API: `POST /api/v1/firmware` (stages a signed bundle), `firmware_apply` (needs `confirm`), `/system/firmware/{version,build,update,staged_version}` with `update` = `idle`/`staged`/`applying`/`failed`, `busy` (503) during an update; the rack server answers `/firmware` with `unsupported` ("firmware is updated over the rack's USB port"). OpenAPI is generated from `core/control/src/openapi.rs`'s `ENDPOINTS`/`ACTIONS` tables and the state tree. | [C] |
| Crypto crates: `sha2` 0.10.9 is in `Cargo.lock`. `ed25519-compact` 2.6.0 is in the local cargo cache but not in this repo's lock file; its `no_std` build on the M7 has not been tried. | [C] / [I] |

**Why 512 KiB was the limit:** the whole image had to fit in OCRAM2 at once, because the only
copy of the running image is the one being overwritten. Both constraints go away once the NOR
holds a staging area and two image slots.

## 2. Decisions

| ID | Decision | Why |
|----|----------|-----|
| FP1 | **One release file, a binary container (`OSRFPKG1`, §3), and the rack parses it.** It replaces the zip as the distributable. The host tool still builds and reads the zip (format 1/2) during migration and can turn one into the other. | A browser `POST` has to send the file as it is, and parsing a zip and JSON on the M7 is more code than a fixed binary layout. One format covers USB and HTTP. |
| FP2 | **Signed manifest at the front, payloads after it.** The manifest lists every payload's offset, length and SHA-256 (stored bytes and, if compressed, the inflated image). One Ed25519 signature over the manifest bytes (FU10's rule, moved into the container). The rack checks the signature **before it accepts payload bytes**. | One signature covers everything. A bad or untrusted package is refused within the first few KiB, and nothing is staged. |
| FP3 | **Stream into NOR staging, never into RAM.** Payload bytes go through a small RAM ring (OCRAM2, now free) into the staging area (§5) at their manifest offsets, hashed as they arrive. Then the whole staging area is **read back and hashed again** before anything is applied. Every apply step hashes its source a third time as it reads it. | The 512 KiB limit becomes "the staging area" (8 MiB). The existing rule of checking twice before writing is kept. |
| FP4 | **Per-payload compression: raw deflate (as `OSRFUPD2`) or stored.** A flag per entry. Formats that are already compressed or that the target unpacks itself (a GBL, a bitstream the module inflates) are stored. | `zimage`'s inflater and its 32 KiB window already exist and are host-tested. Inflating while applying works from any source. |
| FP5 | **Main image: A/B slots behind a fixed first stage, confirm-or-revert (§6).** The running slot is never written. | A power cut at any point leaves a bootable rack. This is the rollback of D39 / §3.11 / FU Q8. |
| FP6 | **Order: main first, then the parts, applied by the new main (§7).** This replaces FU7's "parts first, main last". | Updater code for a new part (FG23 GBL over EZSP-SPI, a module's bootloader) ships in the new main. The old main cannot be assumed to know how to update it. With A/B the new main is the safe one to run. |
| FP7 | **Audio keeps running while the package is received and checked; maintenance mode (FU2) starts at apply.** | The NOR is written while audio runs today (settings), so staging can be too. The audio gap is then only the apply plus the reboots, not the upload. Jacob may prefer to stop audio at upload start (Q2). |
| FP8 | **A package journal in the NOR records each component's state** (`pending`/`done`/`failed`/`skipped`). After any reset the main re-reads it and carries on (resumes or reports). Staging is kept until every component is `done`, `skipped` or acknowledged as `failed`. | A power cut mid-package must not need the host to remember where it was. Same pattern as the Pico loader's PENDING/ACTIVE records [S]. |
| FP9 | **Each target keeps its own recovery; the rack never writes a target's last-resort path** (§8): the first stage on the rack, the Pico's resident loader, the FG23's Gecko bootloader behind nBOOT, a module's golden image or bootloader behind nBOOT/SWD (D79). | No sold part can be bricked by the package path (D79). |
| FP10 | **API: the existing endpoints and enum, extended (§9).** Upload stages, `firmware_apply` (needs `confirm`) applies. USB carries the same container behind the FU1 header form. | One control API (C14 fan-out); the OpenAPI tables stay the source. |

## 3. Container format (`OSRFPKG1`)

All integers little-endian. Payloads start on 4 KiB boundaries so a staging offset is a sector
offset.

```
0x0000  header, 64 B
        magic "OSRFPKG1" | format u16 = 1 | header_len u16 = 64
        manifest_len u32 | sig_len u32 | total_len u32 | crc32(header[0..60]) at 60
0x0040  manifest (manifest_len bytes, the signed bytes)
          package: package_version (u16 major, u16 minor, u16 patch, u32 build) | created u64 (Unix s)
                   rack_board [16] ("rt1176-visioncb", the image tag's board field)
                   min_running_main (version the running main must be to parse this format)
                   entry_count u16 | requires_count u16
          entries[entry_count], 128 B each:
                   kind u8 (1 main, 2 panel, 3 radio, 4 io_module, 5 pack)
                   flags u8 (bit0 deflate, bit1 project-key-only)
                   target: board [16] for main/panel/pack, or module type id u16 + hw_rev_min u8
                           + hw_rev_max u8 (the D18 / D79 ID-EEPROM fields) for radio/io_module
                   version (as package_version) | iface_min u16 | iface_max u16 (D18 contract)
                   offset u32 (from 0x0000) | stored_len u32 | stored_sha256 [32]
                   image_len u32 | image_sha256 [32] (= stored when not compressed)
          requires[requires_count]: (kind, target id, min version) the package needs present
                   and not updated by it, e.g. "radio type 0x0001 >= 1.2" for a main that drops an
                   old radio protocol
        signature block (sig_len bytes): key_id [8] | ed25519 signature [64] over the manifest
then    payloads, each at its 4 KiB-aligned offset, gaps 0xFF
```

- **Versions**: each entry carries a version. The rack compares it with what the target reports
  (main: its own; Pico: the loader's status; radio/module: its ID EEPROM or bootloader query). An
  equal version with an equal `image_sha256` is a no-op, as the Pico uploader's same-image skip
  [C] already does. Downgrades are allowed (§3.11) [C]. No anti-rollback counter (Q6).
- **Compatibility**: a present target with firmware is updated if an entry matches its type and
  hw rev. A present target with no matching entry is kept, but only if its interface version is
  inside the new main's `iface_min..iface_max` for that kind. Otherwise the package is refused at
  check time, with the target named, before anything is written. `requires` covers the rarer
  cross-component cases. This is D39's "compatibility matrix" made concrete.
- **Main-only for the main board**: `rack_board` and the main entry's `board` must equal the
  running image's tag, as `check_image` requires today [C].
- **Size**: 8 MiB of staging (§5) bounds `total_len`. An FPGA bitstream (1-4 MB, D14) fits next to
  everything else.

## 4. Signing and verification

- **Keys and enrollment as FU12-FU15** [C: designed, host side built]: project keys compiled in,
  up to 8 owner keys in the keyed store, enrollment confirmed by a front-panel press. Radio
  entries (flag bit1, and every `kind = radio`) need a project key (FU14). The FG23's Secure Boot
  refuses an unsigned radio image anyway (D79, radio requirements §6.2a; mechanics [I]).
- **What the signature binds**: the manifest bytes, which hold every payload's offsets, lengths
  and hashes. The header is not signed. It only frames the manifest, and the rack recomputes
  everything it says from the manifest.
- **Checks, in order**: header CRC and lengths. Then `min_running_main`. Then the signature
  against the trusted keys (`untrusted_key` / `bad_signature`). Then `rack_board`. Then
  compatibility against the targets present. Only now does the rack answer `READY` for payloads.
  Each payload's stored SHA-256 is checked as it streams in. When all are in, the staging area is
  read back and every hash checked again. A compressed entry is inflated once to check
  `image_len`/`image_sha256` and the component's own checks (`check_image` for main, the `.osp`
  header for panel), as `zimage::verify` does [C]. Only then is the package `staged`.
- **The target checks again**: the Pico loader's staged SHA-256 [C], the Gecko bootloader's GBL
  signature [I], a module's own check (D79), and the main's first stage checks the slot's SHA-256
  before every boot (§6).
- **Ed25519 on the M7** is the one new crate. Candidate: `ed25519-compact` (in the cargo cache,
  untried). It must go in the offline vendor set first. One verification per package; its speed
  does not matter.

## 5. NOR layout (16 MiB W25Q128FW)

The settings range does not move (D70: settings survive updates). Everything else is new.

| Range | Size | Use | Written by |
|-------|------|-----|------------|
| 0x000_0000-0x000_FFFF | 64 KiB | **First stage**: FCB at 0x400, IVT at 0x1000 (the ROM boots it), boot selector (§6) | debugger / ROM serial downloader only (Q7) |
| 0x001_0000-0x001_1FFF | 8 KiB | Boot records (2 x 4 KiB sectors used in turn, `boards/rt1176/src/slots.rs`); the rest of the 64 KiB reserved | first stage (appends), main (appends, compacts) |
| 0x002_0000-0x021_FFFF | 2 MiB | Slot A | main (when B is running) |
| 0x022_0000-0x041_FFFF | 2 MiB | Slot B | main (when A is running) |
| 0x042_0000-0x061_FFFF | 2 MiB | Factory slot: last stock-signed main (§3.11) (Q5) | main, only from a project-signed package |
| 0x062_0000-0x079_FFFF | 1.5 MiB | Reserved (a second first stage if Q7 says so) | - |
| 0x07A_0000-0x07B_FFFF | 128 KiB | Event log (ADC health events, a counters row every 10 s; `core/persist` `rack_log`, `profiles/rt1176_rack_app/src/rack_log.rs`) | main (event log task) |
| 0x07C_0000-0x07F_FFFF | 256 KiB | Settings (existing users to 0x7D_4000 [C]; owner keys FU12) | main (settings code) |
| 0x080_0000-0x0FF_FFFF | 8 MiB | **Package staging**; its last sector (0xFF_F000) the package journal (phase A) | main |

- A 2 MiB slot is about 4x today's image. Images today: 261,560 B (bench image, 2026-10-22
  [M]); the `http-api` build is over 512 KiB (README [C]). The M4 image is embedded in the
  main image and is at most 128 KiB (`build.rs` assert [C]), so "main" is one component.
- **Erase cost**: staging is erased only as far as `total_len` reaches, in 64 KiB blocks (the FCB
  LUT has a 64 KiB block erase, `SEQ_BLOCK_ERASE` [C]), during the upload. Expected: tens of
  seconds for a full 8 MiB, a few seconds for a typical 1-2 MiB package [I: W25Q128FW datasheet
  erase/program times not checked against a measurement].
- **Own SoM later**: a bigger NOR (D39 named 64 MB on the old mainboard) changes only the sizes.
  The layout is derived from the FCB's size, and `check_fcb`'s fixed 16 MiB becomes a list of
  allowed sizes.

## 6. Main image: first stage, A/B, confirm-or-revert

*Built in phase B (2026-10-27, branch `ab-slots`): see "Built in phase B" at the end of this
section; where it differs from the proposal below, the built text wins.*

- **First stage** (new, small, `no_std`, tested on the host like `image.rs`): the ROM boots it. It
  reads the boot records and picks the slot marked `active`, or the one marked `trial` if a trial
  is pending. It checks that slot's tag and SHA-256, arms RTWDOG3, and jumps into the slot.
  Mechanism, in order of preference:
  1. **FlexSPI AHB remap**: every app is linked for slot A's address (0x3002_0000). For slot B
     the first stage sets `HADDRSTART/HADDREND/HADDROFFSET` so that slot A's addresses read
     slot B, then jumps. One build of the app runs from either slot. The app's NOR writes use IP
     commands with physical offsets, so the remap does not affect them [I: remap behaviour, its
     interaction with the boot copy and with the ROM NOR API both to be checked against the
     RT1170 RM and NXP's MCUboot "remap" port before building].
  2. If remap does not work out: **staged copy**. The first stage copies a verified slot B into
     slot A, using resumable records like the Pico loader. That costs a copy at boot, and
     rollback then needs the old image kept in the third region.
- **App link address** moves from 0x3000_0000 to the slot. The image tag, the FCB/IVT checks and
  `rt1176_update.py` change with it. Open whether imxrt-rt's `from_flexspi` builder can place an
  image at an offset without patching [I].
- **Trial and confirm**: after writing and reading back the inactive slot, the main sets it to
  `trial` (attempts = 2) and resets. The new image confirms (`active`, and the old one becomes
  `previous`) once all of these hold: the M4 reports ready, the radio has reached
  `radio_off::run_phase`, settings loaded, the USB/HTTP control is up, and 10 s have passed
  without a fault. If it resets before that (watchdog, panic, power cut), the first stage counts
  the attempt down. At 0 it marks the slot `bad`, boots `previous`, and the old main reports
  `rolled_back` with the failed version.
- **Settings across slots**: the keyed store keeps unknown keys and never default-writes a newer
  schema (D70/D71 [C]), so a rollback to an older main keeps the newer settings.
- **Revert by hand**: action `firmware_revert` (needs `confirm`) boots `previous` if it is still
  valid.

### Built in phase B (2026-10-27, branch `ab-slots`) [C], host tests [S], bench [M]

- **Bench, 2026-10-27** [M] (VisionCB rack, dev build, packages over USB):
  - Remap (DAP probe): `HADDRSTART`/`HADDREND` are AHB addresses, the end exclusive; reads remap at
    once; the registers survive FlexSPI SWRESET and the ROM NOR driver's `init`; IP reads stay
    physical.
  - Installed by the debug port, records erased: slot A booted by its tag and recorded itself.
    Package 0.1.0+2102 went to B, trial, confirmed 13.2 s after boot; 0.1.0+2103 then went to A,
    trial, confirmed 19.0 s after boot.
  - `ab-skip-confirm` package into B: two trial boots, each reset at 120 s, then the first stage
    marked B bad and booted A.
  - 4 KiB of random bytes written into the confirmed active slot B by the DAP: the first stage
    marked B bad (hash) and booted A, on air 5 s after the reset.
  - `ab-reset-mid-write` main in B, a package sent: the chip reset half way through writing A;
    B booted again (A's record empty), on air.
  - Time: the first stage takes 47-48 ms to check a 797 KB slot (19.1 M cycles at the ROM's
    396 MHz, caches on, sha2 at opt-level 3; 110 ms before those), 97 us with nothing to check;
    from the first stage's start to main 196 ms (148 ms without the hash). After main, the first
    block goes to the radio at 283-286 ms on a fault reset, as before (288 ms on `next`). So a
    fault reset is back on air about 48 ms later than on `next`.
  - Pack (pfr2-base) on the final install, 60 s: 0 loss onsets, 0 blocks concealed.
- **How the main runs** [C]: imxrt-rt's start-up (`__pre_init`, run in place from the NOR) copies
  `.text` to ITCM, the vectors and `.rodata` to DTCM, and the cold code to OCRAM (`ocram_code.rs`)
  from absolute load addresses in the NOR; after that the main reads its own image only for the
  M4's images and web UI files (`m4.rs`, `m4_restart.rs`) and its own hash. So it is not
  position independent, and one link address per slot would need two images per package.
  **Chosen: one link address (slot A, 0x3002_0000) and the FlexSPI AHB remap for slot B**
  (§6 option 1). The first stage sets `HADDRSTART` = 0x3002_0001, `HADDREND` = 0x3022_0000,
  `HADDROFFSET` = 0x20_0000 and leaves it on, so the main sees its own image at its link address
  in either slot. [I: the registers' semantics (AHB addresses, end exclusive, whether FlexSPI
  SWRESET or the ROM NOR driver's `init` clear them) are not yet measured; the main sets the
  remap again after a ROM `init` and before an M4 restart reads its image, `slots::reassert`.]
- **Layout** (§5): first stage at 0 (16.9 KB image), boot records at 0x1_0000 (two sectors),
  slots A 0x2_0000 and B 0x22_0000 (2 MiB each). The settings (0x7C_0000), the NOR staging
  (0x80_0000) and the journal (0xFF_F000) do not move. `RACK_M4_NOR_ADDR` is now 0x3002_3000.
- **Boot records** (`boards/rt1176/src/slots.rs`, 10 host tests): 64-byte records `SLOT`
  (length, SHA-256, version; length 0 = being erased), `TRIAL` (boots allowed, 2), `ATTEMPT`,
  `CONFIRM`, `BAD`, appended and never rewritten; record 0 of a sector is its header (a
  generation), written last when the main compacts into the other sector, so a cut compaction
  leaves the old sector live. A torn record counts as an `ATTEMPT` against a pending trial.
- **First stage** (`profiles/rt1176_first_stage`): code in ITCM, no clocks, pads, interrupts or
  log. It clears any remap, replays the records and (`slots::decide`): boots a pending trial
  after appending its `ATTEMPT` (through the ROM NOR API) if it has boots left and its tag and
  SHA-256 match its `SLOT` record; otherwise marks it `BAD` and boots the active slot, then the
  previous, each checked the same way (a slot failing twice is marked `BAD`). No records at all
  (a rack just installed): slot A (else B) by its image tag, unchecked. Nothing bootable: the
  ROM's serial downloader. It leaves its cycle count in DWT `COMP1` and slot/flags in `COMP2`
  for the main's boot log.
- **Main** (`profiles/rt1176_rack_app/src/slots.rs`): reads the running slot from the remap and
  the records at boot. A boot the records do not know is recorded as its slot, confirmed. On a
  trial boot it goes on air and confirms itself once the first block went to the radio and the
  M4 is ready, plus 10 s; not confirmed 120 s after boot, it resets (a boot used). Packages and
  legacy images are refused during a trial (`0xC01`). A new main goes only to the slot not
  running, from a confirmed boot: `SLOT` (empty), erase, program, read back against its SHA-256,
  `SLOT`, `TRIAL`, reset. A failure before the `TRIAL` resets onto the running slot (no "NOR
  without an image" state any more). Package parts waiting in the journal are not applied on
  the trial: after its confirmation the rack resets and the confirmed main applies them, so the
  apply is main, reset, trial on air, confirm, reset, panel, reset (one reset more than phase A,
  and audio comes back for the trial's confirmation).
- **Legacy `OSRFUPD1/2`** (development builds only, Q8): written to the slot not running and
  recorded as a trial, like a package's main (no version in its record). The images must be
  linked for slot A (all rack builds now are); the bring-up app (`rt1176_audio_app`) stays at
  0x3000_0000 and in place.
- **Watchdog**: unchanged. The first stage does not arm RTWDOG3 (imxrt-rt's start-up in the main
  disables it before the main's own boot phase arms it, a few microseconds later).
- **Install** (debug port, since no package writes offset 0): `tools/rt1176_ab_image.py` makes one
  flat image (first stage, erased records, slot A) for `tools/flash_rt1176.py`, which gained
  `--offset` for writing a slot alone (bench tests). Bench flags: `ab-skip-confirm` (a trial that
  never confirms), `ab-reset-mid-write` (a reset half way through writing the new slot).

## 7. Applying a package, per target, and failures mid-package

Apply order (Q3, decided 2026-10-27): **main** (if it changes) → reset into the trial → the new
main confirms itself → the new main reads the journal and applies the **panel** first → **radio
cards** → **I/O modules** → final reset (Q4). Pack images are only stored (Q9).
Within a kind, slots go in order and one target at a time. If the main does not change, the
running main applies the parts directly, with no reset first.

| Target | Bus / owner core (FU3) | Delivery from staging | Target's recovery | Mid-job failure |
|--------|------------------------|-----------------------|-------------------|-----------------|
| **Main** (M7 + embedded M4) | FlexSPI, M7 | inflate staging → inactive slot, read back against `image_sha256` | first stage + `previous` slot; debugger or ROM serial downloader (J803) if the first stage itself is gone [C: today's recovery] | power cut while writing: the slot is not `trial`, the old main boots, the journal says `pending`, retried on the next apply |
| **Panel** (Pico 2) | LPI2C1, M4 | the M7 copies the `.osp` from NOR into an OCRAM2 window chunk by chunk (the M4 never reads the NOR); `update::upload` takes a chunk source instead of `&[u8]` (code change) | resident loader, never updated by a package; RP2350 ROM BOOTSEL; front-panel SWD via the D79 switch (own CPU module only) | the loader resumes [S]; the journal makes the M4 resume it after a rack reset, which also answers FU Q3 |
| **Radio card** (FG23, D56 provisional) | LPSPI2 + nBOOT (GPIO_LPSR_04) + SDN, M7 | GBL as stored, EZSP-SPI + XMODEM (D58) | nBOOT forces the Gecko bootloader whatever the app is (D58); blank or broken bootloader: SWD via the D79 switch (own CPU module), radio bench board (VisionSOM edition, D59) | the card stays in its bootloader (no valid app [I: Gecko standalone-bootloader behaviour]); that carrier's audio stays off; retried, then reported `failed` with the card named. **Si4463 cards have no firmware: no entry** [C] |
| **I/O module** (MCU or FPGA, D18/D79) | slot I2C / slot SPI, the core that owns the slot bus | MCU: the module's I2C bootloader behind nBOOT (slot pin 36). FPGA: config PROM over the slot SPI with PROGRAMN low, primary image only | golden image (FPGA) / bootloader + SWD (MCU, D79); the module declares its path in ID EEPROM descriptor v2 | as radio. The rack drives SWD/nBOOT only into a module that declares them (D79) [C: decided, not built]. Studio ADC (PCM1863) has no firmware [C] |
| **Pack** (RT1062) | rack: none; the separate pack update (below) | the rack update only stores the pack entry on the rack (Q9). Delivery is the separate pack update, not built | the pack's own USB flashing from a computer; its debug port | nothing applied by the rack update |

**Pack update (decided 2026-10-27, Q9; planned, not built).** A separate process from the rack
update: the rack keeps the pack image its package carried, and later:
1. audio stops;
2. the rack sends the image over the air to every pack that is on;
3. each pack checks the image is not corrupted, then asks to install it: product packs show a
   prompt; the screenless development pack flashes at once.
Other paths stay: a pack plugged into a computer over USB and flashed there, or recovered through
its debug port.

**Failure rules**
- Nothing is applied until the whole package is staged and checked twice (FP3). A failed upload
  costs nothing.
- If main fails (not confirmed), the old main runs with the journal saying `main failed`. No
  part is touched, since parts are applied by the new main only.
- If a part fails after main is confirmed, the new main runs and the other parts are still
  applied. The failed part is kept out of service if its interface version is outside the new
  main's range (the compatibility check passed it only on the assumption that the update
  succeeds), and stays in service if it is inside. It is reported per component, and
  `firmware_apply` retries the failed ones. `firmware_revert` gets back to the old main.
- If power is cut anywhere, the next boot reads the journal and resumes at the first component not
  `done`, after re-hashing that component's staging.

## 8. Audio and packs

- During upload and check (FP7), audio runs. The staging writer holds `FLASH_LOCK` per flash step
  and yields like the settings store [C: that store's pattern]. Whether staging writes disturb
  capture or the bit port must be measured on the bench before FP7 stands (the 2026-10-22 note
  about M4 bus reads delaying the eDMA is the known risk class).
- During apply, maintenance mode as FU2 [C: built for the panel job]. `rack_names::quiesce`, then
  `flexio2::stop` and `radio_off::disarm`, then `PAUSED`. The radio is off for the whole apply,
  including the trial boot (the new main brings audio up only after confirming and applying the
  parts, then resets once more or starts audio in place (Q4)).
- Packs: carrier loss → the pack mutes, as at any rack reboot [C: FU2]. Pack firmware is not
  updated by this path yet (§7).

## 9. API (HTTP and USB)

Consistent with `docs/control/API.md` §2 and the `openapi.rs` tables. New rows go into
`ENDPOINTS`/`ACTIONS` and the state tree so the generated `openapi.json` follows.

| Item | Shape |
|------|-------|
| `POST /api/v1/firmware` | body: the `OSRFPKG1` file (octet-stream), streamed: the M4 hands chunks to the M7 through an OCRAM2 ring, and the M7 writes the NOR. Answer once staged: `{"ok":true,"package":{"version","signer":"XXXX-XXXX-XXXX-XXXX","components":[{"kind","target","from","to","action":"update"\|"same"\|"skip"}]}}`. Errors: `bad_package`, `untrusted_key`, `bad_signature`, `wrong_board`, `incompatible` (names the target), `too_big`, `busy` (503). No `confirm`: staging does not disturb audio |
| `/system/firmware/update` | enum extended: `idle`, `receiving`, `staged`, `applying`, `confirming`, `failed`, `rolled_back` |
| `/system/firmware/staged_version` | exists [C] |
| new ro leaves | `/system/firmware/slot` (`a`/`b`), `/system/firmware/previous_version`, `/system/firmware/progress` (`{component, done, total}`), `/system/firmware/components/{k}/{kind, target, version, staged_version, state}` (one per present target) |
| `firmware_apply` | exists [C]; args `{}` = everything staged, or `{"components":[k...]}` (D39's advanced per-component apply, only inside the compatibility check). Needs `confirm` (C7) |
| new actions | `firmware_discard` `{}` (drops staging; no confirm), `firmware_revert` `{}` (needs confirm, §6) |
| fan-out | every state change above is published to all clients and the panel (C14) |
| USB | the FU1 header form with magic `OSRFPKG1` (length, CRC-32), then the container; replies `\0OSRF:...\0` as today: `READY`, `PKG STAGED`, `PKG REFUSED <code>`, `PKG APPLY <component> <done> <total>`, `PKG OK`, `PKG ERR <component> <code>`. `tools/rt1176_fw_update.py send` stages and then applies (one USB command), `--stage-only` stops at `PKG STAGED` |

## 10. Migration from today's formats

Each step ships on its own and keeps the previous paths working, unless the step says otherwise.

| Step | What | Removes / changes |
|------|------|-------------------|
| M1 | Host: `make-package` / `check` build and verify `OSRFPKG1` from the same inputs as the zip. `send` falls back to today's per-component jobs (OSRFUPD1/2, OSRFPNL1) for a rack that does not answer `OSRFPKG1` | nothing on the rack |
| M2 | Rack: NOR staging + `OSRFPKG1` over USB, unsigned (behind `fw-update`). Main still written **in place at 0** from staging (inflate from NOR). Panel fed from NOR | the 512 KiB / 460 KiB limits; OCRAM2 no longer holds whole packages |
| M3 | Signature check (FP2, FU10-FU13) on the rack, then enrollment | unsigned packages need a dev build feature |
| M4 | First stage + A/B (§6). One last in-place write puts the first stage at 0 and the current app in slot A, as a single migration image through the M2 path. This write carries the same power-cut risk as every update today, with debugger recovery | after M4, `OSRFUPD1/2` never write offset 0: they go to the inactive slot as a trial (developer convenience) or are refused (Q8) |
| M5 | `POST /api/v1/firmware` and the state/actions (§9) on the M4 HTTP server | rack server's `unsupported` for `/firmware` |
| M6 | Radio (FG23) and I/O module jobs, when that hardware exists; packs after their path is designed | - |

## 11. What this changes in earlier decisions

- **FU5** (one 512 KiB OCRAM2 buffer) → FP3: OCRAM2 becomes a streaming ring.
- **FU7** (parts first, main last) → FP6 (main first, applied by the new main). Needs Jacob's
  approval: Q1.
- **FU11** (a separate `OSRFMAN1` manifest job before component jobs) → the manifest is inside the
  container (FP1/FP2).
- **FU Q8** (A/B, staging over 512 KiB) → §5-§6.
- **FU Q3** (Pico left in its loader) → the package journal resumes it (§7).
- **§3.11** "the W25Q128 holds two application slots plus the bootloader and the persist store" →
  kept, with a staging area and the factory slot added (§5).

## 12. Questions for Jacob: decided 2026-10-27

Jacob answered Q1-Q9 on 2026-10-27; Q7 and Q9 were confirmed or restated the same day. Each
answer below is a decision (decided 2026-10-27) and replaces the proposal it answers where they
differ.

- **Q1. Order (FP6). Decided 2026-10-27: main first.** The new main applies the other parts.
- **Q2. Audio during upload (FP7). Decided 2026-10-27:** audio keeps running while a package
  uploads and is checked. It stops only at apply, after a confirm.
- **Q3. Panel order. Decided 2026-10-27:** apply order is main, then reboot, then the panel (the
  first part after the main), then the other parts. This replaces §7's "panel last".
- **Q4. After the parts. Decided 2026-10-27:** one more reset after the parts; audio comes back
  from that boot.
- **Q5. Factory slot. Decided 2026-10-27: no factory slot for now.** Jacob's note: it could break
  things, for example a much newer panel with a stock main. Later, a restore could offer options:
  keep the network settings, keep the keys, or wipe everything. §5's factory slot range stays
  reserved, unused.
- **Q6. Anti-rollback. Decided 2026-10-27:** only for radio compliance: a minimum version on radio
  images. Downgrades are allowed otherwise.
- **Q7. First-stage updates. Decided 2026-10-27, confirmed the same day:** the first stage is never
  updated in the field, and never by a package. A service fix goes through the 134-baud ROM serial
  downloader. The first stage stays tiny, with a frozen layout.
- **Q8. Legacy formats. Decided 2026-10-27:** the unsigned `OSRFUPD1/2` formats are accepted only in
  development builds (the `unattended-update` bench feature). Product builds refuse them.
- **Q9. Package scope. Decided 2026-10-27 (restated the same day):** the rack package carries the
  pack firmware, and a rack update only stores it on the rack. Sending it to packs is a separate
  "pack update" process, to be built later (§7). Other pack paths: plug the pack into a computer
  over USB and flash it there, or recover it through its debug port.

### Built in phase A (2026-10-27, branch `fw-package`)

Phase A applies the decisions above to the in-place main (no first stage, no A/B):
`core/fw_package` (the container, fail closed, and the check in steps), `tools/osrf_pkg.py`,
`profiles/rt1176_rack_app/src/pkg.rs` (upload into the SDRAM, check with audio running, the NOR
staging and journal, main in place, reboot, panel, reset). Main and panel entries are applied;
radio and I/O module entries are parsed, checked and reported (`skip`); pack entries are stored
in the NOR staging area at apply (`skip` in the API: no delivery). Product builds also refuse the
unsigned panel framing `OSRFPNL1` (Q8 read as "unsigned formats", not only the rack image's).

Choices made while building it (not in the decisions above):
- The package survives the main's reboot in the **NOR staging area** (§5, 0x80_0000), not the
  SDRAM (no refresh through a reset, and the boot test writes it). Only the head, the panel
  payload and pack payloads are written there; the main goes in place at 0 from the SDRAM.
- Journal: the staging area's last sector (0xFF_F000), 32-byte records `BEGIN`/`TRY`/`DONE`/
  `FAILED`; three `TRY`s without an outcome close it as failed.
- The Ed25519 verify runs in pieces: `ed25519-compact` 2.6.0 vendored (`vendor/ed25519-compact`,
  `opt_size`, its optional dependencies removed so it resolves offline) with one addition,
  `SteppedVerify`, host-tested against the crate's own `verify`.
- Compressed entries are refused for main and panel (`unsupported`); the host tool makes stored
  entries only. The M7's OCRAM code region grew to 128 KiB (OCRAM2's ECC bank) for the check.
- API: `GET /api/v1/update` names a staged package (`"component":"package"`, its version, signer
  and components with `from`/`to`/`action`); `GET /api/v1/firmware` shows the panel's reported
  version and build. `POST /api/v1/firmware` (web upload) and §9's new state leaves and actions
  are not built: upload is USB only. The panel's prompt shows a package as "Main".
- Owner keys (FU12-FU15) are not built; only the compiled-in DEV project key
  (`core/fw_package/src/keys.rs`, fingerprint 4346-FA3B-A911-9019) is trusted.

Bench (2026-10-27, VisionCB rack, Teensy pack on pfr2-base, Pico 2 panel) [M]:

| Test | Result |
|------|--------|
| main 0.1.0+2 + panel 0.1.0+1 (1,034,724 B) over USB, unattended build | staged and checked in 475 ms with audio running; main written and verified, `PKG RESET` 17.2 s after the start; the new main applied the panel (job 125 s) and reset; the panel then reports 0.1.0+1 and its app SHA-256 prefix e6b1f6c285; pack audio off from the apply to the last boot, about 156 s |
| Uploads with audio running | 7 refused uploads and 8 same-package uploads (1.03-1.11 MB, full check): 0 port underruns, 0 blocks concealed at the pack. Longest check step 174-238 us before the head was copied out of the uncached SDRAM, 85-97 us after (head 38-49, signature 58-68, payload hashes 34) |
| Refusals, nothing written | bad signature `0x300`, unknown key `0x200`, wrong board `0x600`, payload byte flipped `0x501`, truncated `0x101` |
| Same version and hash | main + panel (+ a stored pack) already running: `PKG SAME`, dropped, audio untouched |
| main + same panel + radio + pack entries | main written, radio `skip`, pack stored, no parts phase |
| Legacy `OSRFUPD1` on a development build | written and verified (12.3 s) |

Not tested: a confirm through the API or the panel (the bench API has a password), a product
build (legacy refusal, the confirm wait), a power cut in any phase, a failed panel job and the
journal's retry, packages near 8 MiB.

## 13. Not verified

Everything in §2-§10 is a proposal; none of it is built. The specific risks to check first:
FlexSPI remap for slot B (§6), imxrt-rt linking at an offset, Ed25519 on the M7, NOR staging
writes alongside running audio (FP7), the W25Q128FW erase times (§5), and the Gecko bootloader's
behaviour with an interrupted GBL (§7).
