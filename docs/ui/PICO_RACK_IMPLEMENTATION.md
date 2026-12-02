# Pico rack panel: demo-to-live implementation

**Current D72 live adapter (2026-10-22):** the Pico now selects the modular
renderer and capability-checked controller described in
[PANEL_DESIGN_SYSTEM.md](PANEL_DESIGN_SYSTEM.md). It preserves the module-grouped
input grids and adds proportional fonts, tighter grids and scrolling lists.
Names/frequency save with Back, complete source choices submit when selected,
and mix level/mute changes submit immediately with readback/coalescing. Unsupported
group/channel controls remain disabled. Native Mixes and seven-mode selection
are now installed in the D74 candidate; transition acceptance is still pending.
The implementation history below describes the earlier compatible controller;
its explicit Apply gestures are superseded by D72 for the live adapter.


Committed previews: [revised gallery](previews/revised/index.html), [earlier reference gallery](previews/reference/index.html), and [generation/status notes](previews/README.md).


## Installed D74 candidate (2026-10-22)

Jacob approved the previews and requested installation. Source `2ab74148` is now
installed on the matched rack, pack and Pico2 panel. The panel updater verified
the complete image before the normal rack firmware was restored. Transient I²C
timeouts occurred during the Pico reboot; the subsequent normal-firmware sample
had zero panel errors and zero TX underruns. The ADC reports running/PLL locked.
In the final nineteen-second pack interval, 57,005 blocks decoded with no new
receiver faults or PLC events. Labels remain `Mix 69|Mix B`; protected settings
storage was not overwritten. A complete boot settings dump was not captured. Jacob subsequently confirmed
normal panel operation, retained settings, segmented units, High/Max menu
choices and normal audio.

This is finite baseline transport qualification, not listening acceptance or
qualification of every new mode. High/Max stereo and mono timing/listening,
Low latency four-mono operation, startup/resync listening, and current-layout
persistence acceptance remain on the bench checklist. Existing group/channel,
network/API and two-radio implementation items below remain open. Install
artifacts, hashes and raw logs are retained in ignored `target/capacity-units`.

**Transition acceptance (D75):** Jacob accepts pauses during explicit codec or
mix-layout changes. Record their duration/counters, then evaluate apply/readback,
recovery and subsequent steady playback separately. Such a pause is not itself
a failed test; ongoing stalls or faults after recovery still require investigation.

## Shared mix settings (D76, installed; initial physical check passed)

[Review previews](previews/mix-settings/index.html) use the real Rust renderer.
Stereo Input starts with adjacent L/R pairs and offers Split. Mono starts with
single channels and offers Sum for adjacent pairs such as 1+2; Single returns to
the individual grid. Toggling views never changes routing until a source is
selected. Mono sums retain the existing headroom-safe audio implementation.

Selecting a mix inside Radio → Mixes now opens the shared Name/Input/Level/Mute/
Format list, with scrolling Deactivate/Reactivate, Remove and Back actions.
The main live mix screen's Format opens the same capacity-checked selector.
Already-transmitting mixes use the existing immediate settings command and
verified readback; format/layout edits still save on leaving their editor.
New/inactive definitions stage name/input/level/mute with their layout, display
red differences and “Pending layout save,” and do not issue live commands.
Canceling the parent layout discards its staged edits. The host rechecks each
staged definition's original name/settings before accepting or committing it,
rejecting stale changes instead of overwriting a concurrent client.

The independent layout extension is now v2: metadata includes per-ID settings,
and requests can include bounded compare-before-write definition edits. Old
layout peers disable this extension on version mismatch; base live settings
remain available. Both rack and panel must be updated together for new layout
editing. The generic HTTP/demo control model rejects this native pair-routing
extension rather than silently ignoring it; connecting the native MCU to the
HTTP/WebSocket service remains separate work. Existing keyed storage holds these
settings, so no persistence-format migration was introduced.

Validation: 91 panel tests, four shared-layout tests, and ten native-layout host
tests pass. 61 control tests pass; final board checks are recorded below.
The preview generator checks bounds and full/incremental rendering equivalence.
Both Pico release targets and the HQ rack build pass; rack map audit reports
257,980/262,144 ITCM bytes, with control helpers in cached OCRAM. Hardware
acceptance of these new gestures and combined layout/settings requests remains
pending. Jacob approved the previews and requested installation; see the install record below. Preserve the user's current layout.

### D76 approved installation

Source `c9a73f45` is installed on the matched rack and Pico2 panel. Panel package
`49c45a33` (208,560-byte app, SHA-256 `346c3a9b…`) verified through the existing
resident updater at 186.55 seconds, then normal rack HEX `6fe3c43c` was restored.
The exact sole rack HalfKay identity/location was checked before each flash.
Transient I²C timeouts during the Pico reboot recovered before running-app
verification. Pack firmware, loader, frequency and saved-settings regions were
unchanged; no settings commands or historical preset restores were issued.

Boot readback restored Low latency/four mono, names Mix 69/Mix B, sources
0/1, 0/1, 0/0, Off, all at 0 dB/unmuted. This includes the user's newer Mix 3
single-input choice. The normal 35-second capture shows panel connected/errors0,
TX underruns0 and ADC run/PLL locked. The final 19.002-second pack interval
adds 56,996 decoded blocks with no new loss, bad tags, corrections, concealment,
output PLC or DAC stalls. This finite baseline does not close the earlier steady
PLC investigation or qualify the new edit gestures. Jacob confirms the shared settings screen, mono Single/Sum picker and normal
audio work after installation. Jacob also unplugged/replugged the hardware and reports it working afterward.
This is user-confirmed power-cycle recovery, without a captured settings comparison.
Broader staged-save/concurrency and format-change acceptance remains open. Frozen images, hashes and raw captures live in ignored
`target/mix-settings-install`; serial ports/bench ownership are released.

## D74 bench follow-up (2026-10-22)

Jacob completed familiar-track checks for High and Max quality stereo, both
modes with two mono mixes, and Low latency with four mono mixes. A reload of the
same installed rack image restored Low latency/four mono. Jacob confirms playback
stays muted until synchronization completes. Explicit mode/layout pauses are
accepted under D75. The raw captures still contain occasional short steady-state
PLC episodes, including episodes without additional packet-loss/bad-tag counts;
this remains an audio-path investigation, not a zero-fault qualification. These
results supersede pending listening/reload items in the historical checklist
below, without completing longer-run or all UI acceptance.

## Capacity units and Low latency mono (D74, 2026-10-22)

Low latency and Direct both remain available. Low latency uses the new
`sb180m_t8` mono codec (180 kb/s) with the same eight-tap filter and unchanged
stereo codec/detection. It admits two stereo or four mono mixes at 1 Mb/s.
The changed codec pair has air family13; family1 is retired. Rack and pack
need compatible firmware; older peers mute an unsupported profile. No automatic
conversion of old persisted profile ids is performed.

The Mixes bar now shows discrete capacity units: mono1, stereo2, inactive0.
Every offered mode has an exact 2:1 mono/stereo mix limit; raw wire-budget
validation still controls admission. Legacy nine-unit Range profiles remain
decodable but are excluded from new edits.
Host qualification: 21 link-mode, 60 control, three mix-layout, 85 codec,
128 audio and nine air/simulation integration tests pass (ignored tests remain
ignored), plus 84 panel and13 native adapter tests. A new four-mono runtime
test compares each pack bit-exactly with direct decode. Both Pico release
builds and HQ rack/compatible-pack release builds pass; rack ITCM uses
257,532/262,144bytes with the control helper audited in cached OCRAM.
These checks do not replace hardware timing/listening acceptance. Updated [previews](previews/hq/index.html)
include three-of-four units and Low latency's four mono mixes. These are source
previews of the now-installed candidate; they are not measured radio-capacity evidence.

## HQ source checkpoint (2026-10-22; subsequently installed with D74)

Recovered the original unmerged `hq-modes` work rather than replacing the selected
codecs. High quality remains 528 kb/s stereo / 264 kb/s mono. Max quality now has
768 kb/s stereo / a new 384 kb/s mono candidate, with registered family 12 rows
for one stereo or two mono per 1 Mb/s. The opt-in ten-bit runtime and experimental
seven-mode rack profile now build; codecs live in cached OCRAM and the pack's
fallback slot is caller-owned. Normal profiles remain unchanged. Source and build
qualification are separate from pending bench timing/listening acceptance. See [codec qualification](../codec/hq_modes.md#max-quality-mono-extension-2026-10-22)
and the authoritative [mode table](RADIO_CODEC_UI.md). The
[native HQ gallery](previews/hq/index.html) was approved; installation and baseline
acceptance are recorded above. New-mode bench qualification remains pending. Mode catalog v2 negotiates seven
choices; older mode peers retain the legacy layout frame and disable Mode.

## Remaining UI work — handover (2026-10-22)

Installed and checked: the new font/components, compact home tiles, scrolling
settings, original input-pair/split grids, naming, manual frequency Back-save,
and immediate level/mute/source changes. Jacob accepted the screen/navigation
and confirmed clean audio during level changes after the rack storage fix.
Native Mode and Mixes are installed and navigation accepted. Group/channel
remains disabled; mode/layout transitions still need bench acceptance.

- [x] **Native Mixes source path.** Shared draft/controller, revisioned native
  queue/admission, variable-layout executor, stable-ID routing and keyed
  mode/layout/inactive persistence, optional panel transport and live editor are
  connected behind `native-layout`. Add explicitly chooses Mono/Stereo; unsupported
  widths and full layouts are refused. Back saves once, Cancel discards, and
  success waits for complete applied readback. See [native implementation and
  acceptance](NATIVE_MIX_LAYOUT.md). Current native admission is one carrier,
  at most four active encoders, configured modes and registered fitting rows;
  sixteen stored IDs are independent of active capacity. Installed4aafbe65 admits shared-codeword mixed rows while
  retaining the gate for other modes.
- [x] **Mono/stereo input conversion in source.** Keep both source IDs. Mono uses
  `(L + R) / 2` with headroom; stereo restores independent L/R. Duplicate single
  input stays at unity; gain/mute persist. Input labels show `1+2`/`1-2`. This
  correction and updated panel labels are installed; streamed format acceptance
  remains pending.
- [x] **Physical panel ground repair.** Input-conversion4aafbe65 is installed
  and its initial rack/panel check passed, but the follow-up hit disconnects and
  underruns after the panel GND wire fell off (Jacob confirmed). Power off for
  repair completed. The post-repair35s check has zero panel errors/TX underruns
  and102016 decoded blocks with no new receiver faults. Format-transition
  acceptance remains separate; no regression conclusion was made from the
  disconnected-ground capture.
- [ ] **Pack resync audible ordering.** Jacob completed the mono/stereo round
  trip but reports a short burst, then seconds of mute after resync/power-on.
  Recorded pack log shows trim hold1375.520986→release1378.520987 (3s).
  The0.5s trim poll detects resync after playback may have resumed. Assert hold
  at the actual resync boundary when trim is enabled, then release once ready;
  validate startup and format switches. Shortening clock settling is separate.
  The source fix now asserts hold inside the DAC playout critical section and
  uses a generation-checked release, so a newer restart invalidates an older
  trim look. Same-stream rejoins and builds without trim retain their behavior.
  Three new host regressions pass. This fix is installed with the D74 pack;
  startup/resync listening and the correlated power-on trace remain pending.
- [ ] **Native Mixes hardware acceptance.** Rack, Pico2 and guarded MP13 pack
  candidates are installed (2026-10-22). Initial stationary streaming checks
  pass; physical navigation and transitions still need acceptance. Qualify add/remove,
  reorder, mono/stereo, inactive/reactivation, latency, errors/reconnect, delayed
  storage and retention through reboot/firmware update while streaming. Capture
  current settings before installing; never restore historical test values.
- [x] **Native mode selection source.** The negotiated alternative catalogs now
  connect the reusable picker to the same native layout queue and applied
  snapshots as Mixes. Mode changes save on Back; overflow requires explicit
  confirmation and remains inactive with its settings. Wider modes never
  reactivate it automatically. Preview/source tests cover Clear with two stereo
  mixes, Standard four-mono to Low latency retaining all four, and High quality
  overflow retaining the excess mixes inactive.
  Old hosts/panels keep their legacy Mixes behavior without this capability.
- [ ] **Mode hardware acceptance.** Approved D74 seven-mode firmware is installed;
  Jacob confirms the new choices and normal audio. Qualify actual mode changes,
  High/Max stereo and mono, Low latency four mono, conditional overflow,
  inactive reactivation, and reboot/update retention while streaming. The pack
  follows registered beacon profiles; unsupported profiles mute. Normal baseline
  counters are separate from qualification of each newly selected codec.
- [ ] **Group/channel editor.** Implement actual plan selection/resolution and
  host commands, with Group on the left and Channel on the right. Keep exact
  plan/API frequencies; manual buttons use the defined frequency grid. Save
  on return and show group/channel in the radio header only when applicable.
- [ ] **Dynamic home/radio views.** Connect the simulated1–16-mix/two-radio
  layouts to real host metadata and stable-ID focus. The single-radio1–4-active
  source path now follows native readback; its hardware acceptance is pending. One-radio tiles fill the
  available area; two-radio views have separate left/right columns and large
  centered frequency headers. Up from a top tile selects that radio's header;
  Center opens its settings. Test all counts, scrolling and capacity changes.
- [ ] **Real HTTP/WebSocket integration.** `web/control` exists, but its complete
  HTTP/WS service is currently the host mock, not the live Teensy runtime.
  Panel and network adapters must use the same validated command execution,
  revision/readback and change publication. Panel edits update subscribed
  browsers; browser edits update the panel. Preserve the web Apply workflow.
- [ ] **Editor failure/concurrency coverage.** Exercise rejection, stale layout,
  another client's edit, cancellation and reconnect during each new editor.
  Show pending/failure without claiming success before observed readback; keep
  device/chip boundaries out of product text. Qualify new control flows while
  streaming, including their delayed storage writes.
- [ ] **LCD black-level investigation.** Active black still looks gray; the
  between-flashes backlight-off state is not an equal-brightness comparison.
  Investigate with a controlled lit-black pattern. No fix is claimed.
- [ ] **Preview and hardware acceptance.** Reuse the shared design components;
  generate and inspect previews before flashing future layout/editor changes.
  Capacity bars and one-radio mode flows are installed; two-radio examples
  remain previews only.
  Retain the previous module-grouped pair/split screen layout. Rack Show Lock
  remains available but disabled by default; pack sleep policy is separate.

The native Mixes source path is connected on `pico-mix-editor`; its explicit
feature and compatible-panel negotiation keep earlier/default combinations
restricted. Review [native previews](previews/revised/index.html) before hardware
acceptance. The native mode/catalog selector and conditional overflow flow are connected
and installed; mode/layout transition acceptance remains pending. Group/channel and two-radio execution remain;
HTTP/WebSocket service remains a separate pending integration. Installed firmware
is the approved `2ab74148` D74 candidate described above; the
earlier level/storage timing repair source is `e12dbd2b`.

Reference: [RADIO_CODEC_UI.md](RADIO_CODEC_UI.md), especially terminology (§0),
Show lock/Apply (§4) and rack front-panel navigation (§10.3). The writeup was
copied unchanged from `ui-demo-panel` (`ff11d542`) into this worktree so it remains
available beside the implementation. Its original proposal/status/open questions
are historical, not a claim every screen is now implemented. The visual reference
is that branch's actual `MixGrid` renderer and `rack_grid_*` preview scenes.

**Historical D68/D69 behavior below (superseded by the current D72 adapter above).**
The Waveshare module is240x240. The rack view adapts the demo's black
background, white frames, inverted selected names, St/Mo labels, input names and
stereo green/yellow/red meters. It shows up to four mix tiles per page; navigation
scrolls through all eight supported mixes. Frequency is observed/read-only. The
small LIVE mark means fresh host data, not verified RF output state. Unsupported
mode/power/pairing/scan/cue controls are not simulated. Their full flows
remain in the writeup and need host capabilities before becoming live controls.

The current bench keeps the explicitly accepted staged route behavior: red
edited source, Undo to current observations, explicit Apply and verified observed
state before showing Applied. This differs from the old proposal's live-routing
policy. It does not change radio/codec/air formats or relax host validation.

## System screens (branch `panel-settings`, 2026-10-26; source and host tests only)

The web System page's panel-sized settings (`rack-settings`) on the Pico, with a VisionCB rack
built with `http-api`. Nothing here was run on a panel or a rack.

- **Entry.** A System entry in the home footer's left half joins the home focus cycle: Down from
  the bottom row of mix tiles, Up from a radio header; Down from it goes to the first radio's
  header; Center opens it. It shows `Keep net? N s` (orange) while a network trial counts down.
  Without the rack's report (an older rack, no `http-api`, settings not reported yet) there is no
  entry and the cycle is unchanged. Hold Center returns home, as elsewhere.
- **System list:** Network trial (only while one waits), Rack name, Network, IP (in use), Link,
  Host name, Firmware, Build, Panel lock (read only: set on the web page), Back.
- **Rack name:** a 16-position version of the mix-name keyboard (same alphabet, Y deletes,
  B / Save sends, X / Cancel). Closes on the rack's readback.
- **Network:** Mode (DHCP / Static / Off, L/R), Address, Mask (L/R, shown dotted), Gateway, DNS,
  Apply, Back. The fields start from the stored static setting, else from what is in use. Address fields open a 12-digit editor
  (Up/Down digit, Left/Right move, B done, X cancel). The panel checks the rack's address rules
  before sending (`osrf_panel::system::Net::problem`, the same as `NetConfig::valid`); the rack
  checks again.
- **Trial.** A change that keeps the clients' address is stored at once ("Saved" on readback).
  One that moves it (another address, DHCP from static, off, on again from off) is the web
  page's trial: in use after 1 s, put back after 60 s unless kept. The Trial screen shows the
  setting, the countdown and Put back / Keep; a trial started from the web page appears there too
  (`/config/network`'s "or the front panel confirms").
- **Lock.** `/system/panel/lock` greys Rack name and Network and the rack refuses those requests;
  Keep / Put back stay allowed.

Wire (configuration schema 7, `osrf_panel::system`): the rack sends a `Status` (at most 122
bytes, 16-byte chunks on 0x28, readback on 0x29) when it changes; the panel's one pending
request is read from 0x2a (polled through 0x29 ten times a second) and answered on 0x2b
(accepted, busy, invalid, locked, trial waiting, no trial, unavailable). Accepted is queued, not
applied: screens close only on the rack's report. The rack side is the M4's `http::panel`
(OCRAM), which decides through `rack_server`'s own settings calls, so every change is stored by
the M7 and fans out to web clients (C14). Schema 6 panels and Teensy racks are unaffected (the
Teensy host has a stub).

RF switch (configuration schema 10, `osrf_panel::system::RF_SCHEMA`, 2026-10-26): the `Status`
ends with two more bytes, `['R', bits]` (bit 0 the system switch `/system/rf_on`, bits 1..2 each
radio's own `/carriers/{c}/rf_on`), sent only to a panel reporting schema 10. On the home screen
the panel draws a big red RF OFF box over the column of a radio whose own switch is off, and a red
RF OFF banner across the screen while the system switch is off (redrawn over the meters). Holding
X for 5 s (`RF_HOLD_MS`; the Pico's input task sends key code 0xC8 once a hold, X's ordinary
0.7 s hold only says to keep holding) sends `Request::RfSystem` (kind 8, magic `RFSWITCH`) to
turn the system switch; the panel refuses it itself while its own show lock is engaged (as
Install), neither `/system/panel/lock` nor `/air/lock` applies. The M4 forwards it to the M7 as
a wire type 8 packet; the M7's state packet then reports the switch to every client and the panel.
The drawing and the hold are host-tested (`design::live` tests); on the panel itself they are
unverified.

Open questions (nothing decided them; the simplest option was taken):

1. Panel network changes use the web page's trial rule. `rack-settings` had them stored at once
   with no trial (the panel is not cut off by an address change); the request for these screens
   asked for the same trial safety.
2. Does Panel lock also refuse mix, radio and mode edits on the panel? Here it covers the System
   requests only.
3. Should a web-started trial pop up on the panel? Here it is the footer entry's countdown and a
   row in the System list.
4. Brightness and dim timeout (`/system/panel/*`) are not applied by the Pico (the backlight stays
   at its fixed 50 % PWM; D69 left the rack panel awake). The panel's own firmware version is not
   shown (the panel still does not report one).
5. Rack name entry uses the mix-name alphabet (letters, digits, space, `-`); the API takes any
   printable ASCII.

## Current lock policy (D69)

Jacob disabled rack Show Lock for now. Default builds start editable and remain
editable after reconnect; the badge, header navigation stop and held-Y toggle
are hidden/ignored. Apply/Undo and host freshness/validation still apply.
Build the Pico profile with `show-lock` to restore the optional lock behavior.
The historical default-on proposal in `RADIO_CODEC_UI.md` §4.4 is overridden here.
The control descriptions below that mention locking apply only to that option.

## Controls

- Home: Left/Right moves between adjacent tiles; Up/Down moves between rows,
  wrapping first/last rows. Additional rows scroll across pages. Center on a mix
  opens its settings. With optional Show Lock enabled, Up from the first row
  selects the header lock; Center toggles it, Up wraps to the bottom row, and
  Down returns to the first row.
- Mix settings: Edit name, Input, Level, Mute, Format in compact rows. Center on Input opens the source
  grid. Left/Right changes Level in0.5dB steps or Mute; Center also toggles Mute.
  Format is observed-only on this fixed-layout rack; it does not disguise a
  source fold-down as an on-air mono/stereo change. Level is the DSP mix master,
  not ADC analog gain. Unsupported hosts show Level/Mute as unavailable.
- Name opens a local eight-character keyboard using the same alphabet/validator as
  the control API. Arrows navigate character positions, the character grid and
  Apply/Undo/Back; Center inserts the selected character and advances the insertion
  position. `_` represents a space key. Red characters are edited. Name Apply sends
  only the rename; a pending route/master draft is left untouched. Undo restores
  the latest observed name. Hosts must explicitly advertise rename support.
- The header's `Rack:` line shows the observed value for the focused setting.
  The status line lists pending input/level/mute changes, shows Applying until
  observed readback, and keeps busy/refusal/timeout messages distinct from Applied.
  Back/Home cannot hide an in-flight Apply; disconnect still cancels the local wait.
- Source grid: sources grouped by input module, with meters per cell. Stereo
  mixes default to pairs; Split selects left then right individually. An odd
  final source in a module duplicates that channel, never crosses into another
  module. Mono mixes select one channel. Off selects silence; Back/B cancels.
  Spatial arrows navigate cells/actions and scroll. Selection stages the draft.
- Up/Down moves between settings and the action bar; Left/Right moves across
  Apply, Undo, Back. Up from any bottom action returns to Format. Center activates
  the focused action. Show Lock blocks source/master changes and Apply.
- Hold Center for1second to return home. A short Center is emitted on release;
  a hold never first emits a short Apply action.
- A Apply, X Undo, B Back and held Y lock are retained as optional shortcuts.
  They are not required for joystick navigation.
- Vertical navigation wraps: Up from the top settings row reaches the bottom
  action bar; Down from the action bar returns to the first row. The default home grid
  wraps directly between first/last mix rows; with Show Lock enabled the header
  lock joins that cycle. Source and name pickers also
  wrap vertically; footer actions wrap horizontally. Navigation alone never Applies.
- Main settings/source text uses8x13 pixels; small status/keyboard/action text uses
  7x13 instead of6x10. Titles remain9x18. Columns, truncation and button bounds
  are adjusted for the larger glyphs.
- The rack panel remains awake. Jacob deferred the10second timeout/sleep feature
  because this unit is on the rack; the pack power proposal is future work.

Rendering and navigation run on the Pico. The wire remains semantic protocolv2:
configuration on change, small meter deltas, explicit typed commands. A local
render planner compares visible state and repaints only changed cards/fields or
meter footprints. Switching screens/pages clears once. A centered-border ghosting
bug was caught by pixel-equivalence verification and fixed with inside borders.
The page and unfilled meter tracks are pure black; green/yellow/red zones touch
without separator ticks.

## Host API boundary (source-only rename/editor work)

The panel and a network client should read the same authoritative host state and
submit commands to its existing executor. They do **not** currently share an HTTP
handler on this Teensy: it has no network HTTP server. `core/control` and the host
mock implement a broader state/transaction API, which is not yet a production
bridge to this rack's route/master state.

The implemented rename paths share `control_line::rename`: the USB REST-style
line parser and panel adapter validate with `osrf_link_mode::label`, then queue
`RackCommand::MixName`. The audio task applies it and owns the existing background
name journal. The panel maps its carrier position through the **observed stable
mix ID** to the same zero-based ID the API uses. IDs travel in metadata's reserved
mix byte; changing identity while editing requires Undo rather than writing a new
mix by accident. Queue ACK is not readback or a guarantee that the journal has
finished saving; power loss before `rack: names saved` can restore earlier names.
The policy itself lives in the dependency-free `osrf-mix-label` crate, re-exported
unchanged as `osrf_link_mode::label` for existing clients. This keeps codec/FEC
dependencies (including unsupported RP2040 atomics) out of the panel build.

Metadata schema3 uses reserved byte9 for rename capability; schema2 and earlier
schema3 hosts keep renaming disabled. Request tag2 carries the existing six-byte
packed label in bytes16..22 of the unchanged24-byte CRC-protected request. Tags0/1
retain route/master behavior. Deduplication, session/generation/age validation and
explicit Apply remain in force. No new air-format or radio behavior is introduced.

Validation for this source-only work: `target/panel-name-preview` contains exact
renderer scenes, with incremental/full pixel equivalence checks. Firmware builds
and host tests do not qualify physical keyboard navigation or prove a live rename.
The previously working rack and Pico images remain installed.
The final check passed176 host tests (panel36, name policy4, control API50,
UI86), both RP2040/RP2350 builds, native rack and maintenance-updater builds.
Prepared images are frozen under `target/panel-name-rack`; the normal image uses
261608/262144 bytes of ITCM after moving background panel dispatch to the existing
cold-code section. No serial ports were opened and no firmware was installed.
Configuration schema v3 extends the metadata to272bytes with eight gain/mute
observations and a master-control capability flag; the atomic page stays352bytes.
The new panel still decodes v2 metadata from the old host, with master controls
disabled. An explicit request may include a bounded gain/mute patch in previously
reserved reply bytes. Host validation/dedup precedes queueing one MixSettings
command; the audio task validates the route before updating the existing master
stage. ACK means queued, not applied: route and gain/mute must all match observed
readback. Undo restores all three from current observations; conflicting external
changes require Undo before Apply. No drafts are auto-applied on reconnect.
Home meters remain input-source meters, not measured post-master output meters.
An M on a mix tile indicates observed mute. A small amber warning badge links the
main view to input hardware status; the source picker explains analog control
unavailability without putting that technical banner on every mix.
The backlight uses50% PWM at25kHz instead of full-on GPIO drive. The duty follows
[Waveshare's Pico-LCD-1.3 example](https://github.com/waveshare/Pico_code/blob/main/Python/Pico-LCD-1.3/Pico-LCD-1.3.py);
its gamma/power/inversion settings match the existing driver. Jacob reported a
gray background despite zero-valued framebuffer pixels. Reduced backlight may
make that black floor less visible; the physical contrast result needs checking.
This is fixed brightness, not the deferred sleep/timeout feature.

## Preview and verification

```sh
cargo run --offline --release --target aarch64-apple-darwin \
  -p osrf-panel-preview --bin panel-preview -- target/panel-preview
cargo test --offline --target aarch64-apple-darwin \
  -p osrf-panel --features graphics,update
```

The preview uses the exact firmware renderer with simulated values and exports
live, locked, pending, Apply-selected, waiting, applied, disconnected and1/4/8-mix
scenes. It also compares incremental output pixel-for-pixel against full renders
through selection/page/lock/edit/undo/stale/reconnect changes and checks that a
meter update paints only a meter region. Values in PNGs are simulated, never a
claim about attached hardware. The firmware uses the same RGB565 render functions.

RP2040/RP2350 builds, previews and host tests are required before transfer. The
resident updater changes only the UI app over the existing I2C wires; normal rack
firmware is restored afterward. Record actual flash identities/capture/user checks
in the shared bench log. RP2040 hardware, all-key/stress, physical route Apply and
power-cut testing remain separate qualification work.

Hardware transfer on2026-10-21:61760bytes staged/verified through rack I2C,
app running readback at58.663s; normal rack restored. Exact identities and captures
are in `target/panel-graphics-rack/SHA256SUMS` and `upload.raw`/`.txt`. This first
graphical live trial failed: INFO readback mismatches repeatedly restarted the
session, and Jacob confirmed the display cycled between mixes and Waiting for
rack. The failure is retained in `normal-after-graphics.raw`/`.txt`.

The communication task now runs on a dedicated interrupt executor (SWI0/P1,
hardware I2C IRQ/P0), ahead of synchronous framebuffer drawing on the thread
executor. Shared model/frame signals use critical-section mutexes. The host logs
actual/expected session, generation and rejection count on INFO mismatch rather
than suppressing the error. This prevents render work from delaying slave FIFO
service; the hardware result must still be recorded separately. The rack stays awake.

The priority fix was then installed over I2C:62,496bytes, verified running at
63.425s, normal rack restored. Four readback timeouts/recoveries during the
loader-to-app transition preceded successful identity verification; retained in
`target/panel-graphics-priority-rack/upload.txt`. The normal60second wall-time
capture (`normal-after.raw`/`.txt`, exact `normal.elf`) has six panel reports from
12.017s through62.057s: connected throughout those reports, one configuration,
593meter updates by the last report, zero panel errors and zero reported port
underruns. Maximum meter transaction7.042ms; host executor holds2–3us. Existing
ADC-control held-low warnings persist on the separate bus. These results support
render starvation as the cause of the prior cycling; they are a finite smoke
test, not a reliability soak or proof of analog audio quality. Jacob then
confirmed the graphical UI and music work, with no cycling, and requested the
spatial navigation and continuous/black-track meter refinements above. Route
Apply remains a separate physical check.

Spatial-navigation follow-up (`623613e8`):27core tests and exact-renderer pixel
checks pass; both Pico families build. The63,192-byte RP2350 app was installed
through rack I2C and verified running at63.910s. Normal rack restored. Frozen
artifacts/captures: `target/panel-spatial-release-rack`. Four panel reports in
the40second capture,12.017–42.032s, remain connected with one configuration,
393meter updates by the last report, zero panel errors and zero reported port
underruns. Maximum meter transaction7.046ms; host holds2us. Existing separate
ADC-control warnings persist. Jacob confirmed spatial navigation and continuous
meter colors work. The background still appears gray after the50% backlight
change: that attempt did not resolve the appearance. Black-level investigation
remains open; no route Apply was requested. In a follow-up comparison, Jacob
thought the selected title's black lettering and empty page looked the same,
but found it hard to judge. Both use RGB565 zero and the SPI path encodes that
as0000. This makes panel contrast/black floor more plausible than a different
background fill; it is not a measured diagnosis. Current firmware is retained.

Two preceding maintenance-image USB uploads stalled before reaching the Pico;
failures remain in `target/panel-spatial-rack/flash-failed.log` and
`target/panel-spatial-final-rack/flash-failed.log`. Recovery verified the sole
HalfKay bootloader's rack serial001FD50C/location00111000 and the pack's separate
running CDC identity before flashing. Upload from the settled bootloader passed;
four loader-to-app query timeouts preceded final successful panel identity
readback. The warm USB handoff issue is not yet diagnosed. The pack was untouched.

## HiFiBerry ADC control diagnosis

The warning reports control-plane availability, not absence of I2S audio. Jacob
reports music with an ADC2XLR board, SDA18 measured0.217V and SCL19 measured3.27V.
The current driver configures the green LED through the ADC's GPIO registers;
its absence is consistent with failed configuration, not proof the board is off.
The [vendor's Studio ADC documentation](https://www.hifiberry.com/docs/data-sheets/datasheet-studio-adc/)
describes software-controlled input selection/gain. Exact ADC identity could not
be queried while the control bus was held.

Software-only tests, all with existing wiring retained, are frozen beneath
`target/adc-software-ab` with raw captures and exact ELFs:

- `pre-panel`: saved rack655a8920 also failed ADC initialization with SDA held low.
- `release-probe`: controller disabled(MCR0), GPIO16/17 direction inputs(GDIR0),
  both muxes GPIO/SION0x15. For12seconds, snapshots repeatedly report SCL1/SDA0,
  without ADC transactions. The Teensy controller/GPIO outputs were not actively
  pulling SDA low during this test; the cause of the remaining low is unresolved.
- `slow-recovery`: real20us recovery half-clock waits, normal100kHz transactions;
  no recovery. That timing change was removed from normal firmware.
- `slow-control`:25kHz transactions/longer recovery, also no recovery. Boot logs
  were missed, but runtime bus failures persisted. The18second capture reports
  six port underruns by22.0s, so this is a failed experiment, not a live setting.
- Current normal image was restored after every experiment. No pack was opened
  or flashed; frequency and audio profile remained unchanged.

`adc-release-probe` and `adc-slow-control` are explicit diagnostic build features,
off by default. The former releases the two owned ADC pins without changing
wiring; the latter reproduces the negative slower-control test. Do not describe
either as a fix or enable them for normal use. Standard ADC timing remains100kHz.
The old logs' claim that the stream "carried silence until now" was corrected:
continued I2S capture with unverified ADC settings is the actual known behavior.
The ADC control fault remains OPEN; no diagnosis of hardware damage is claimed.

### History audit and next discriminator (2026-10-21)

The October 19 rename-persistence capture at
`~/osrf_soak/bench_20261019_rename_persistence/rack_reset_restored_v2.txt:15`
shows the ADC answering on try 1 in 5 ms, then reporting run with PLL locked at
line 17. Its session log records the boot-only reset at 11:11:06–11:11:08.
The saved `rack_names_candidate.hex` and the pre-panel `plc_v7_next_rack.hex`
used in today's negative A/B both hash to
`655a8920d616a00868115c632bb95f428fe3efa46be5afd3f0f81a313f59f5e1`.
Thus the same binary worked earlier and fails now. This establishes prior
control functionality; it does **not** exclude software leaving a target in a
persistent state that another MCU reset/reflash cannot clear.

Relevant changes: `b5a08a0f` added recovery/deadlines on October 14;
`d2c32af0` made the ADC transactions/recovery yield and increased boot retries
on October 18. Both precede successful October 19 operation. The October 18
`bench_20261018_q4_7/item7_adcfix` captures also show six successful boots with
the yielding implementation. Since `d2c32af0`, the PCM186x functional driver,
SAI input, clock-pad code and pin map are unchanged on this branch. The ADC's
normal register sequence and 100 kHz timing remain unchanged. Panel traffic
uses LPI2C3/16/17, while the ADC uses LPI2C1/19/18; recovery updates GPIO1/GPR26
with per-bus masks. The transaction command sequence matches the installed
imxrt-hal implementation for the single-byte register reads/writes used here.
No causal regression has been identified.

The opt-in `adc-bus-probe` feature builds a bounded diagnostic: disable the
ADC controller, release its pins, and only if SCL is high/SDA low, issue nine
low-only GPIO clock pulses with timer-based 100 us minimum half periods.
Record pad-level low/high samples and SCL rise waits for each clock, attempt
STOP, then remain passive. It sends no addressed ADC configuration writes;
pad samples are not scope measurements at the ADC. This checks whether the
requested recovery clocks actually appear at the Teensy pad, which existing
recovery counters do not establish. Initially the sandbox denied serial access
before any hardware action, and automatic approval review rejected the escalated
flash as outside the earlier read-only history review. After Jacob explicitly
approved the diagnostic and restore, the frozen probe was run (results below).
Diagnostic and normal rack builds pass; all seven PCM186x host tests pass.

[NXP UM10204 §3.1.16](https://www.nxp.com/docs/en/user-guide/UM10204.pdf)
specifies nine bus-clear clocks for SDA stuck low, followed by hardware reset
or power cycling if it remains low. The
[PCM186x data sheet](https://www.ti.com/lit/ds/symlink/pcm1863.pdf) §11.3 states
that there is no brownout detector or reset pin; §13.1 documents register reset
by writing 0xFE to register 0. That write requires working I2C. These are
recovery limits, not evidence of a brownout or damaged hardware here. Physical
panel acceptance is deferred while Jacob is away; no wiring test is pending.

### Approved bus-clear trace and restoration

`target/adc-bus-probe/live/capture.txt`, decoded with its saved exact ELF,
records the approved probe HEX
`e29c8771d64b6a73471b927ae68aee72823821cefdd5fb53a7e270e15a0b473f`
(ELF `df9c23d807dfa2c05ddcf0f5862d8b1a034b1371ac9eb80a551f88816e4238e2`).
The runner checked the sole rack HalfKay serial001FD50C/location00111000 before
each flash; the pack remained on its normal CDC port and was never opened.

- At 4.031792 s, the disabled ADC controller's GPIO inputs read SCL high/SDA low.
- All nine clocks read SCL low while driven low and high after release:
  `low_seen=0x1ff high_seen=0x1ff`. SDA never read high: `sda_high=0`.
- STOP did not release SDA. Final direction bits were both inputs, and passive
  snapshots at 6.036–14.036 s continued to report SCL high/SDA low.
- The recorded SCL rise waits were 15–35 us. These include 10 us polling waits
  and executor scheduling; they are **not measured analog rise times** and do
  not establish compliance or failure against the I2C rise-time specification.

The requested clocks therefore appeared at the Teensy pad in this test, yet
this bus-clear attempt did not recover the data line. It does not prove the
ADC received those edges, establish what holds SDA low, or exclude a persistent
state originally triggered by software. No addressed ADC transactions were
sent by the probe. A full ADC/rack power reset has not been performed here.

The runner restored the frozen normal620c5c26 image and captured startup for
12 seconds with ELF557caacd, followed by a 30-second read-only capture. Radio
configuration remained471552000Hz; the watchdog reached run phase, I2S input
peaks were nonzero, and recorded port underruns remained0. ADC configuration
still failed with SDA held low. **Restoration is not a clean panel-health pass:**
the initial capture recorded two generic protocol/CRC errors, and follow-up
records showed repeated renegotiations approximately4.25seconds apart, with
the error counter reaching12 at55.208s. The generic error does not identify
whether a checksum, packet format, or another protocol check failed. This
separate panel reconnect issue is OPEN; no further flash was attempted. Both
serial ports were closed afterward; no wiring or frequency changes were made.

Subsequent user evidence: Jacob reports that he **already removed rack power
earlier**; audio returned when reconnected, but the ADC green LED stayed off.
Record this as a user-reported power-cycle recovery failure. The statements
above about no full power reset refer to actions performed by the agent, not
to an unattempted user test. ADC supply discharge and an I2C capture at that
particular cold start were not measured. Do not ask Jacob to repeat a generic
power cycle or move wires as though this evidence were missing.

The documented bench wiring supplies ADC header2/4 from rack VIN and header1
from rack3.3V; it records no independent ADC supply. An alternate/back-power
path is unverified, not an established explanation. The
[Studio ADC documentation](https://www.hifiberry.com/docs/data-sheets/datasheet-studio-adc/)
describes header power, while [PJRC](https://www.pjrc.com/store/teensy41.html)
documents Teensy3.3V generation from VUSB/VIN. The user's report does not
establish a software-independent fault: normal firmware repeats ADC startup
after each power-on. A future discriminating test would cold-start with ADC
initialization disabled and capture SDA **before the first addressed ADC
transaction**, then compare with startup containing initialization. That test
has not been performed; it needs a deliberately different boot condition,
not another normal-firmware power cycle. No new hardware action was taken
in response to this report.

### Software-only follow-up while Jacob is away

Jacob authorized the distinct boot test, then clarified that physical access
was unavailable and requested other remote work. `adc-cold-probe` is an opt-in
image that diverges before the USB startup wait, ADC HAL construction/recovery,
SAI clocks, panel traffic, or radio configuration. It disables the ADC
controller and makes18/19 GPIO inputs with22k pull-ups. It emits no START/STOP,
recovery clocks, or addressed ADC commands. USB logging/reboot and the boot
watchdog remain active. Other diagnostic/panel features cannot be combined
with it. It does not power-cycle the ADC.

The image4f619e3a/ELFf11a2fba was run via **software restart only**, with exact
artifacts beneath `target/adc-cold-probe`. The USB capture missed its early
header/sample records. Its10.101261s cumulative report records sample200,
SCL1/SDA0, **zero SDA-high samples**, GDIRinputs0 and MCR0. This includes the
diagnostic's early samples but is not an analog waveform or cold-start test.
It establishes a persisting low without this image performing ADC transactions
or starting audio clocks. It cannot rule out a state left by earlier firmware.
Normal620c5c26 was restored afterward with its exact ELF startup capture.
The cold-start comparison remains unperformed; no physical action was requested.

The repeated panel reconnects were investigated separately. A logging-only
host image239c5223/ELF5aed3026 located every observed protocol failure at the
periodic INFO verification, after configuration readback succeeded. A second
imagea9cf9708/ELF461061e4 retained the rejected INFO frame with unchanged
checksum/header validation. Captured frames had the expected header and data
but a zero final CRC byte: e.g. session0x2f7/meter5 ended`2c00`, while CRC16 of
the received first22bytes is`0xb22c` (wire`2cb2`); following sessions ended
`3600`/`1200`, expected`36cb`/`1263`. Both experiments restored normal620c5c26
after bounded captures. This supports investigating the final-byte transfer
boundary, without identifying which physical/controller/target path loses it.
The stage diagnostic corrects the misleading generic claim that these errors
necessarily require different Pico firmware.

### Panel reply repair (software-only)

The extra-byte read experimentad361b1e did **not** recover INFO: the same zero
CRC tail/reconnects persisted across35seconds. That padding change and its
experimental test were removed. Normal host frames still have their original
lengths and strict CRC validation; no corrupt frame is accepted.

The installed embassy-rp0.9.0 `i2c_slave::respond_to_read` advances its buffer
chunks on each poll without first checking FIFO space. An early poll can thus
enqueue a tail while the preceding chunk remains in the16-byte FIFO. The
panel now supplies at most16bytes per responder future and waits for its
`NeedMoreBytes` result before supplying the next chunk. `core/panel/src/reply.rs`
holds this policy; the board adapter maps Done/LeftoverBytes to completion.
The existing25ms app timeout and reset-on-error remain. Tests cover early
polls,4/16/24/32byte replies, shorter reads, trailing fill, and error termination.
This addresses a source-supported FIFO overfill hazard; hardware triggering of
the early poll itself was not instrumented.

The first application update stopped on an invalid loader status reply after
69632/70420bytes were staged. The rack firmware restored, but the Pico remained
in its loader; that was **not** a healthy restoration. The updater now retries
only a CRC/header-invalid status query, at most five attempts10ms apart. It
does not replay ENTER, flash-write, FINISH, or RUN commands and never accepts
an invalid status. Tests verify bounded retry and no extra flash mutations.
The generic failure message no longer incorrectly asserts that the resident
loader is absent. Existing I2C bus errors remain errors; post-RUN boot polling
retains its existing bound.

The same application package was then installed successfully using
updater6d7e56a3/ELF5f42d037. `target/panel-reply-pacing-retry/upload.txt` records
VERIFIED at68.098980s; four loader-to-app bus-query timeout/recoveries remain in
the evidence. Installed app70420bytes has SHA256
`d5deb91d99803be2402b2292370a63d55fc8b62651b3038f57ebe75cfa986f31`,
package`ec52db3924f5a4cdb52db35db14f429b887f3cb238d662e71b0f6352c99965f4`.
Exact original Teensy normal620c5c26/ELF557caacd was restored, isolating the
Pico change from host-firmware changes. Its45second capture reports connected
at12.020–42.024s, configuration count1, panel errors0, port underruns0,
last meter count77, maximum meter transaction7039us and host hold3us. The
previous host/Pico combination repeatedly renegotiated approximately4.25s
apart. This finite result supports the reply repair; it is not a long soak or
a physical screen/listening check. ADC control still fails with SDA held low.

Both final RP2040 and RP2350 builds pass; the rebuilt RP2350 application hash
matches the installed image exactly. All33 panel/protocol/updater host tests
pass. Future initial USB loader builds use the same paced responder, but the
resident loader on this bench was **not rewritten** by this app update. The
status-query retry supports that existing loader. No device settings Apply,
frequency change, pack access, or wiring change occurred.

A subsequent rack-only **boot without programming** (`-b`, sole HalfKay
identity gated) left the Pico powered and exercised host-session recovery.
`target/panel-reply-pacing-retry/warm-reset` contains its35second raw capture
and exact normal ELF: reports at12.021/22.022/32.023s remain connected,
configuration count1, panel errors0 and port underruns0; last meter count57,
maximum observed meter transaction7042us and host hold3us. No Apply was sent.
Thus both initial attachment and this software-only host restart pass the
finite checks. The earlier repeated panel reconnect issue is resolved in these
observed runs; long soak, physical navigation/listening, and the ADC cold-start
test remain unverified. The rack is left on620c5c26 and the Pico ond5deb91d,
with all serial ports closed. The ADC fault is still OPEN.

## Mix editor installation

Source `aed342d4`:30panel tests, eight gain tests (one performance test ignored),
one router master test, both Pico builds, normal/maintenance rack builds and
incremental/full renderer pixel checks pass. The70,056byte RP2350 app transferred
through rack I2C and verified running at69.806s. Four loader-to-app query timeouts
preceded verification and are retained in `target/panel-mix-settings-rack/upload.txt`.
The matching normal rack620c5c26 was restored with standard ADC timing; no
diagnostic build feature is enabled. No cable changes were requested/performed.

`target/panel-mix-settings-rack/live` retains a45second capture with exact ELF.
At12.028,22.031,32.034,42.038s, the panel stays connected with one configuration,
394meter updates by the last report, zero panel errors and zero reported port
underruns; maximum meter transaction7.046ms, host holds2–3us. ADC control still
fails independently. This is a finite smoke check, not analog-audio qualification.
Physical source-picker navigation and a user-applied−1.0dB master/readback check
are pending. Master gain/mute remain volatile across a rack reboot, as routes do.

## Wraparound and larger text follow-up

`target/panel-wrap-preview` exercises top/bottom settings wrap as well as the
existing name/input/status scenes. Thirty-nine panel tests pass, including
wraparound with1–8 mixes, source cells and keyboard; all navigation stays local.
The name editor is the **Edit name** row at the top of each mix settings page.
Before this follow-up, the installed Pico image predated that editor. Both host
capability and the new Pico app are required to expose it.

### Installed wrap/font/default-unlocked build

Pico2 app `5332d783` (78876bytes), package `42c09843`, installed through the rack;
normal rack HEX `da3d3b93`, matching ELF `160b2992`, restored afterward. Artifacts,
raw logs, exact decoder ELF and evidence hashes are in `target/panel-unlocked-rack`.
Updater verified at77.156s; four loader-to-app timeout/recovery events are retained,
not presented as an error-free update. Resident loader remains unchanged.

The45s post-install capture contains configuration/readback at2.884s, followed by
four connected reports from12.026–42.031s: configuration count1, panel errors0,
port underruns0, meter count387 last, max meter transaction7044µs, host hold3µs.
The initial2.016s disconnected report predates configuration; evidence retains it
and verifies no disconnect after attachment. Input peaks were nonzero. These are
finite host observations, not a physical screen/navigation/listening qualification.
The existing ADC control fault persists. Pack, wiring, frequency471.552MHz and
profile hash `70f3d3a4` remain unchanged; no settings Apply/rename was sent by the agent.

Forty panel tests pass with default policy and with optional `show-lock`; both
Pico targets, native rack/updater and incremental/full renderer checks pass.
Current normal previews are in `target/panel-unlocked-preview`; the separate
`optional_show_lock` scene demonstrates the retained feature, not the default UI.

## Alternate ADC control pins (prepared, not hardware verified)

The `adc-i2c4` feature selects LPI2C4 for PCM186x rack control:

| ADC Pi-header signal | Default Teensy pin | Alternate Teensy pin |
| --- | --- | --- |
| Pin3 SDA | 18 | **25** |
| Pin5 SCL | 19 | **24** |

Both control wires must move with rack power removed. Audio, power and ground
wiring stay unchanged. The Pico panel remains on SDA17/SCL16 (LPI2C3). Pins18/19
are not configured or recovered by the alternate image. Pull-ups, pad-level
logging and the existing bounded/yielding recovery follow the selected pads.
The BSP configures the common 8MHz I2C clock root but does not expose LPI2C4;
the alternate startup claims that otherwise-unused instance and enables its gate
without changing the root or the panel controller.

Build with the existing rack profile and key file (do not print key contents):

```sh
OSRF_RACK_ADC_STATUS_SECS=15 cargo build --offline --release \
  --target thumbv7em-none-eabihf -p osrf-profile-teensy41-audio-app \
  --features pico-panel,adc-i2c4
```

Set `OSRF_PROFILE` to `configs/teensy41_rack_si4463_studioadc.toml` and
`OSRF_KEYS_FILE` to the existing key file before building. The feature is
restricted to the PCM186x live rack, with no original-pin diagnostics or
maintenance modes. Omitting it preserves the original pin map. An original-pin
restoration image is not suitable while the ADC is wired to24/25.

Artifacts live under `target/adc-i2c4`. Both pin variants build; alternate hardware
communication remains untested until the wires are moved and that image installed.
The suspected 5V contact/pin damage is a hypothesis, not a diagnosis. Acceptance
requires the selected-bus boot log, ADC configuration/status readback, running/PLL
status and panel health. Green LED and audible audio alone are insufficient.

Reflashing erases the rack mix-name journal; preserve the user's current labels
before flashing and restore them through the existing rename API afterward.
Master gain/mute and route edits are already volatile across reboots.


## ADC alternate-pin result and update-safe settings (D70)

**Historical schema2 implementation:** the512byte schema3/16-ID extension below
and `docs/control/PERSISTENCE.md` supersede this section's128byte/eight-ID
record and active-sector allocation. The ADC result remains current.

On the user-moved SDA25/SCL24 wiring, image `80861fcd` first answered PCM1863
at0x4A on try1 in5ms and reached run after102ms, PLL locked/supplies good.
Fifteen subsequent status reads remained running. Panel reports at12/22/32s
had zero errors/port underruns. Mix69 was restored through the existing API,
with a durable name-save confirmation. Evidence: `target/adc-i2c4/installed`
and `rename.txt`. This points toward the original pin/connection; it does not
prove 5V caused damage, nor qualify the remaining bass-distortion report. The
alternate peripheral's GPIO PSR diagnostic read0/0 despite successful bus
transactions; those multiplexed-pad samples must not be treated as proof of a
held bus. Controller transactions/status are the communication evidence.

D70 supersedes earlier sections' limitations on volatile applied mix controls
and erased name overrides. Names plus successfully applied input routing,
master level and mute now share one versioned128byte journal record, by stable
API ID. Board startup restores the snapshot before the rack's first audio step;
invalid routes for the current capture are refused and defaults retained.
Unapplied panel drafts do not enter this journal. Route-only and full patches
share one validated execution boundary; failures do not publish saved state.

The two journal sectors are now0x7C0000..0x7C2000, inside the Teensy4.1
EEPROM region retained by normal HalfKay uploads. The factory recovery sector
at0x7FF000 is never used. These two sectors exclusively contain OSRF records,
not Arduino's EEPROM-emulation format: do not use Arduino EEPROM on this rack.
Sources: [PJRC loader behavior](https://www.pjrc.com/teensy/td_code_security.html),
[PJRC EEPROM region](https://github.com/PaulStoffregen/cores/blob/master/teensy4/eeprom.c).
The linker image is confined below that region; the frozen HEX was separately
checked for address overlap. Factory restore/full external erase is distinct
from a normal firmware update and is not claimed to preserve settings.

Schema2 adds routing/gain/mute to the existing names record. Schema1 decodes
with no mix overrides. CRC/torn-record checks, sequence wrap and retaining the
old sector through verified replacement are unchanged. Recognizable newer
schemas disable writes; unrecognized foreign storage without any valid OSRF
record is also preserved read-only. Torn prefixes from the first save remain
recoverable. No reset-to-defaults write is performed just because a newer
schema cannot be read. The old0x780000 location was upload-erased; this initial
transition uses the user's supplied name backup rather than claiming automatic
migration from already-erased bytes.

Saves coalesce at one-second task checks and require program/readback success;
`rack: names saved` / `rack: settings saved` confirm durability. Removing power
before that save can lose the newest change while retaining the prior valid
snapshot. Applied/readback on the panel still indicates running configuration,
not a separate flash-durability acknowledgment. A future UI can expose save
failure/pending durability explicitly; it must not imply that drafts were applied.

Twelve host tests pass: eleven persistence tests (including legacy schema,
bit errors, every interrupted replacement prefix, future-schema preservation)
and one execution/restore test covering stable IDs, rejected patches, route-only
master preservation and absent inputs. Native alternate-pin/panel build passes;
new journal serialization runs in cached OCRAM, leaving ITCM261900/262144bytes.
Frozen image `6630fbd6` / ELF `d390a2b2`, manifest and tests are in
`target/rack-mix-persistence`. Physical upload/reset-retention results follow
separately; do not infer that they passed from the host tests.


## Schema3: sixteen stable mix IDs and extensible fields

The shared rack-wide API/storage capacity is16, independently of the active
carrier layout. Sparse TLV fields store names/applied controls by stable ID;
reducing active mix count retains inactive entries. Unknown fields are retained
verbatim (128byte retention budget), or storage stays read-only if the record
cannot be represented safely. See [storage format](../control/PERSISTENCE.md).
The current physical rack still has two active mixes; no audio format, RF profile
or pack firmware was expanded to sixteen simultaneous mixes.

Schema3 uses512byte records in0x7C2000..0x7C4000. The prior schema1/2 sectors
at0x7C0000..0x7C2000 remain read-only migration input. A background save expands
the old snapshot into the new sectors; only a verified new record supersedes it.
Future fields fitting the bounded record can be added without reshaping existing
fields; larger representations need an explicit migration rather than truncation.

The earlier schema2 changed-image update and independent boot-only restart both
retained Mix69, inputs0/1,−12.0dB and MuteOff without reapplying settings. Its first
assertion incorrectly expected padded spaces in a trimmed name log; corrected
verification used the retained original log, then completed the restart check.
That test-script failure is not presented as lost hardware data.
Evidence: `target/rack-mix-persistence/after-update`, `after-restart`, manifests
and `retention-result.json`. Schema3 native artifacts and migration/retention
checks are separately retained under `target/rack-settings16`.


### Verified schema3 migration and upload retention

Image `6f626d44` / exact ELF `6a850ec2` is installed. In the25s migration capture,
record3 saves at1.062s with Mix69/input0/1/−12.0dB/MuteOff; ADC configures on
try1/5ms and runs102ms later. The name and controls restore before audio.
A second full upload and20s capture retain the same observed settings without
configuration commands, another save or a repeated migration. Both checks show
zero reported panel errors and port underruns; this is a finite smoke check,
not a long soak or analog listening qualification. Evidence and manifests are
in `target/rack-settings16`, including `result.json` and exact decoder ELFs.

Sixty-six host tests pass (50API,15persistence,1command/restore), along with
normal original-pin and alternate-pin rack builds and control-mock host check.
Native ITCM261176/262144bytes. No Pico application update, pack access, RF
frequency change or manual reapplication was performed for the schema3 tests.
The previous schema2 test also independently verified a boot-only restart.

## Keyed settings and full-screen radio/mix overview (D71, 2026-10-22)

The fixed512-byte settings snapshot is now a generic keyed store in
`core/persist/src/keyed.rs`. Two32KiB banks at0x7C4000..0x7D4000 commit complete
multi-key transactions, writing the CRC-protected commit footer last. Keys and
values have variable lengths; values carry their own versions. Unknown values
stream directly from flash into the new bank, without the former128-byte RAM
retention limit. Legacy schema1–3 sectors remain read-only migration sources.
See `docs/control/PERSISTENCE.md` for the exact format, capacity and durability
boundary. The actual runtime still supports16 stable mix IDs, and the physical
rack still processes its compiled two-mix layout.

The panel uses one shared geometry model for drawing/navigation. All mixes are
visible without paging and use the available height. Two mixes are side by side;
three have a wide last tile; four use2×2. Incomplete last rows expand to fill their
width. Two-radio metadata divides the overview into left/right columns with
independent heights. Frequency headers are centered and prominent; Group/Ch is
secondary text only when the host supplies an explicit selection. Up from a top
mix focuses that radio header; Center opens its settings. Frequency edits stage
locally, turn red, and require Apply/host validation/observed readback. The bench
advertises25kHz manual steps, a single radio, and fixed mode/layout. No automatic
channel/profile selection or additional physical radio has been introduced.

Configuration v4 transports16 mix records and two radio ranges in a512-byte atomic
frame. The new panel also accepts old352-byte v1 text/v2/v3 semantic host frames;
new hosts check the v4 capability before publishing larger metadata. The resident
loader/update protocol is unchanged. Dirty-region capacity now accommodates all
sixteen meter updates; pixel-equivalence previews exercise every mix changing.

Explicit successful panel frequency requests persist after the PHY accepts the
retune; diagnostic/scan commands do not request persistence. A PHY error no longer
publishes the requested frequency as observed. The rack's next boot validates a
stored frequency using the shared whole-carrier floor/band checks. RF Apply was
**not** exercised on the live bench during this update;471.552MHz remained set.

### Validation and actual installation

[S]116 host tests passed:20 persistence,45 panel,50 API and1 shared applied-mix
boundary. Optional Show Lock also passed its45 tests. Original Pico and Pico2
builds passed. Exact-renderer previews cover all counts1..16 and two-radio2+2,
3+2 and8+8; incremental/full frames and meter checks pass. Native final rack
ITCM260808/262144bytes; ADC stays on SDA25/SCL24 and panel on17/16.

[M] `target/keyed-grid-rack/manifest.json` freezes the exact images; raw logs and
matching ELFs are retained alongside it. Installed artifacts:

- Rack `final.hex`: `ebc656ca29d8a4524652939b9d23d27cf53cb9f654ae184aaeee78b88abf0549`.
- Rack `final.elf`: `13a7df8920586cc8f59a5233005300f891626d9c0085c4f69000246dcd2c0782`.
- Pico2 application: `e54acff96866b56c300435bd9a2e81597710510e8f033b7479c742bb12331899` (89216bytes).
- Pico package: `e6732a992cf89f1f4c0de25ea087454fc48989bab1ce82b4b5cd3c9c3a7ee708`.

The first updater verified the new Pico at85.590s; four bounded app-transition
I2C timeouts were retained in its log. Its boot also migrated the settings before
maintenance began. The final maintenance source now excludes settings-task boot
and migration (as do the read-only ADC/bench diagnostic modes); a second same-app
check verified at2.027s without any settings-save log, then restored the final
normal rack image. This verifies the already-installed package; it is not another
full transfer qualification.

The initial script expected the previous test's−12dB and failed that assertion.
No level write was sent. A read-only audit image compared the **untouched latest
legacy record4** with keyed generation1: both contained Mix69's input0/1,
**0dB**, MuteOff. Thus the migration retained the actual newer saved value rather
than the older test fixture. The original failure is retained. The audit used the
same ADC/radio configuration and restored the final rack afterwards. An optional
`OSRF_SETTINGS_AUDIT=1` build logs this comparison after USB enumeration without
settings commands; default firmware does not run that audit.

Multiple firmware uploads retained that committed state without reapplying it or
rewriting settings. Final25s capture caught startup: PCM1863 answered try1/5ms,
radio471552000Hz, restored input0/1/0dB/MuteOff and names Mix69/MixB. At12s and22s,
panel config_updates1, errors0 and port_underruns0; ADC streaming/run/PLL status
remained good. These are finite host checks, not physical listening or prolonged
reliability qualification. Every flash freshly asserted sole rack HalfKay serial
001FD50C/location00111000. Initial restricted enumeration omitted the pack, but
privileged preflash inventory and subsequent checks saw pack11401 at0-1.1.4;
that port was never opened/reset/flashed. All serial handles were closed afterwards.

### Current preview collection and LCD black-level follow-up

Generate the current screenshot gallery with the command in
`tools/panel_preview/README.md`. The reviewed artifacts are
`target/panel-current-preview/index.html` and `layouts.png`, `editing.png`,
`radios.png`, with original240×240 images beside them. This is the current
renderer with simulated state, including normal ADC control plus an explicit
offline-controls example; it does not simulate the physical LCD's black level.

Jacob reports that the screen becomes black between flashes, then gray when
receiving state. Source inspection confirms panel resources start the GP13 PWM
backlight disabled; render enables it after the first completed frame at50% duty.
Framebuffer page/track pixels are0x0000 and preview pixel checks pass. The panel
power/gamma and inversion-on values match the
[Waveshare Pico-LCD-1.3 example](https://github.com/waveshare/Pico_code/blob/main/Python/Pico-LCD-1.3/Pico-LCD-1.3.py);
SPI color mode uses0x55 here versus0x05 in that example, and orientation is
intentionally rotated180degrees. No display-register change was made in response
to this observation. The flash-time dark state is not a same-backlight comparison;
it does not yet establish the cause of the active gray background. A controlled
lit all-zero-pixel comparison is still needed. Do not label this as proven panel
hardware damage or a fixed renderer defect.


### Revised UI level-update regression (2026-10-22)

The live auto-commit UI exposed synchronous keyed-store traversal on the shared
rack/audio executor: changing Level caused TX underruns and audible pack relock.
The rack now yields during keyed reads/validation/copying, as well as flash
BUSY waits. The stored format is unchanged. See `PANEL_DESIGN_SYSTEM.md`'s timing
investigation and `target/panel-level-timing` for tests, exact images, the initial
overstrict capture-triggered rollback, reinstall and finite live verification.
Jacob confirms constant audio after the repair; new-build control/save captures
show zero transmit underruns. Pack firmware and the installed revised Pico UI
were unchanged by the rack repair.


### VisionCB host port (2026-10-22, hardware acceptance pending)

The existing Pico image is unchanged. Teensy and VisionCB now share the semantic
host in `profiles/common/rack_panel_host.rs`, plus the existing layout bridge.
VisionCB's one LPI2C1 bus carries PCM1863 at0x4A and panel at0x42: a mutex protects
complete transactions and FIFO waits yield to the executor. The audio task owns
all setting changes and publishes the state used by the UI. The header wiring is
[visioncb_rack_wiring.md](../hardware_guides/visioncb_rack_wiring.md).

The first panel-enabled rack boots and audio streams with zero observed TX
underruns, but the Pico is NACKing and its physical UI acceptance is pending.
This port has **RAM-only settings**, the five original link modes, no HTTP
transport, no second-ADC capture and no resident Pico update bridge yet. These
are carrier integration gaps; the Teensy implementations remain in place.
