# Native Mixes path — installed bench candidate

The native single-carrier executor, keyed layout persistence, panel transport and
live Mixes controller are connected on `pico-mix-editor`. Host simulations and
builds qualify source behavior. After preview approval on2026-10-22, the rack,
Pico2 panel and guarded diversity pack candidates were installed. Complete
streamed-transition and persistence acceptance is still pending.
[Previews](previews/revised/index.html) include a separate **Native Mixes path**
section generated through the live controller with the native admission catalog.

## Runtime and control boundary

`apps/audio_link/src/layout.rs` owns native admission and the shared request queue.
Panel adapters submit the same `osrf_mix_layout::Request` a future native network
adapter must use. The audio owner revalidates revision, registered profile,
configured modes, actual payload budget, compiled encoder count and confirmation
before scheduling MP13's generation switch. Queue acceptance is not applied
readback. The complete new layout/revision is published only at the boundary.

The current build has four encoders and one carrier. It can retain sixteen mix
IDs across active and inactive entries; sixteen stored definitions do not create
sixteen active encoder slots. Separate-core encoders retain their compiled layout
constraint. Installed4aafbe65 permits registered mixed rows when one shared
codeword protects the block, so the coding does not depend on a mix's width. Modes
without such a codeword remain gated. No profile or
carrier is chosen automatically from a mix's purpose or load.

Routes change as one validated batch, including clearing unused positions. On a
batch failure the pump cancels before sending a new-generation block. Names,
routes, level and mute follow stable IDs, and inactive definitions retain their
settings. Never-used definitions start silent. **Remove mix** removes placement
from this radio list; its definition keys remain retained. Adding an unassigned
ID can therefore bring back that ID's saved setup. Deactivate keeps the entry
visible in the list. This matches the host model's retained-definition behavior.
Position-based commands are refused during the transition; queued old-position
commands are discarded before publishing the new placement.

The existing native HTTP/WebSocket server is still pending. `web/control` and
the host mock are not a running HTTP service on the Teensy. Do not bridge that
mock's success response into hardware success; native adapters need this executor
and its applied snapshots. Existing USB name/frequency commands share their
previous boundaries and now refuse commands during a layout transition.

## Physical panel

The live adapter enables Mixes only after receiving matching capability metadata
for the observed radio. The reusable controller supplies add/remove, active/
inactive, mono/stereo, scrolling and hold-Center reorder. Add opens an explicit
Mono/Stereo choice; unavailable widths are disabled. Add is hidden when neither
width fits, and existing width changes use the same full-layout admission test.

Back from the list submits once. Cancel discards drafts. The panel stays pending
until a newer complete layout snapshot matches the request. Stale/rejected/
uncertain operations retain drafts without automatic replay. A lost connection
invalidates the session. Returning after successful readback opens the same radio
menu, even when its mix count changed. Home selection follows stable IDs through
another client's reorder. Pending screens expose no ineffective Cancel button.
The shared footer now clears its area when replacing empty or shorter labels.

The installed `4aafbe65` image still has Mode and Group/Ch disabled. The new
source connects Mode through alternative admission catalogs and the same native
queue/readback boundary. The picker saves on Back and confirms only when the
chosen mode would deactivate mixes; overflow settings remain retained. Wider
modes do not reactivate entries. Group/channel and two-radio execution remain
pending. See the new native-mode gallery before any installation.

## Optional protocol extension

Existing semantic protocol v2 / configuration schema4 and 24-byte replies remain
compatible. INFO byte20 advertises layout extension version1. An older panel does
not advertise it, and an older host never sends the extension; those combinations
keep layout controls disabled. The native host feature `native-layout` is opt-in.

- `0x35/36/37`: bounded Begin/Data/Commit metadata with per-packet CRC16 and a
  whole-payload CRC. Complete chunk receipt, session, configuration generation,
  layout revision, available IDs, canonical entries and catalog admission are
  checked before replacing the previous metadata.
- `0x38`: four indexed request reads, each at most24bytes with CRC, common sequence
  and age. The complete56-byte request has its own CRC and exact32-bit revision.
- `0x39/3a`: decision ACK and pending-request poll. The host records decisions
  before ACK, refuses altered/older sequence replays and handles sequence wrap.
- `0x3b`: metadata identity/digest readback. Publication is not accepted on I2C ACK
  alone. Native execution still requires matching applied layout readback.
- `0x3c`: rebind an unchanged catalog/list to a new configuration generation.
  Level/route changes do not retransmit the whole catalog; rebind verifies the
  previous digest and reads back the new identity/digest. Repeating an uncertain
  rebind at the same generation is idempotent.

Catalog construction yields between registry rows and is cached by mode. Metadata
is published only when the native layout and ordinary observed view agree.
Normal meters retain their existing small-delta transport.

## Persistent value and firmware updates

The existing two-bank keyed-store format/addresses and interrupted-write rules
are unchanged. `radio/00/layout`, value version1, contains a stable16-bit profile
ID, one-byte entry count, and two bytes per entry: zero-based ID and flags (bit0
stereo, bit1 active). Its length is5–35bytes for1–16 definitions. Menu indices and
Rust struct memory layouts are never serialized. The record is committed in the
same transaction as the captured name/route/master settings snapshot.

Unknown value versions, malformed values and unavailable profile IDs are kept
on flash. Layout editing is disabled rather than overwriting them with defaults;
unrelated known settings can still be saved, with opaque values copied through.
An unsupported record uses the image's configured layout at runtime and is not
claimed to have been restored. A later compatible image can recover the record.

Storage transfers retain the bounded32-byte reads/yields from the level-change
repair. Background storage and panel control futures execute from cached OCRAM,
including compiler-generated polls selected explicitly in the linker. `.rodata`
is collected before `.text` so those sections are captured before its wildcard;
the same startup copy symbols and RAM regions remain in use. No control code is
moved to execute-in-place NOR. `tools/check_native_layout_map.py` checks matching
ELF/map copy addresses, section limits, cached control functions and representative
hot audio functions remaining in ITCM. This is a static audit, not a timing test.

## Builds and remaining acceptance

Build the rack with its existing profile/keys and features
`pico-panel,adc-i2c4,native-layout`; omit `native-layout` for the disabled editor.
The Pico package is built with `sh tools/build_pico_panel.sh pico2` (or `pico`).
These commands only build; they do not open or flash hardware.

The software checkpoint passes 249 host tests across control, panel, persistence,
UI, labels, shared layout and the native audio adapter, plus ten focused receiver
identity-transition tests. The broader runtime run passes 57 tests with three
ignored and the long `sim_pack` group excluded. Release builds pass for RP2040,
RP2350, the enabled and disabled native rack, and the diversity TLV pack.
The enabled rack's static map audit leaves 8,548 bytes of ITCM and verifies 64
cached control functions and eight representative hot functions. These results
do not qualify streamed hardware timing. The gallery was regenerated and visually
reviewed; Jacob approved the previews and installation on2026-10-22.

Before enabling on the bench:

1. Review the committed native previews and record the current applied settings.
2. Prepare the appropriate updated pack image alongside rack and panel. Older
   packs do not have MP13's identity guard. Do not enable edits against them.
3. Test reorder, count/format changes and inactive/reactivation while streaming,
   including decoder handoff, errors, reconnect and delayed storage writes.
4. Verify names, inputs, master settings, active/inactive order and mode after
   reboot and a firmware update, without reapplying a preset.
5. Measure control latency, meter updates, underruns and memory/stack headroom.
   The link-map audit does not qualify audio timing or every streamed transition.

RF configuration and physical wiring remain unchanged in this software stage.
Group/channel, native HTTP/WS integration, two-radio execution, the LCD black-level
investigation and full hardware acceptance stay on the implementation checklist.


## Installation checkpoint — 2026-10-22

Jacob approved and confirmed that the first candidate opens the Mixes list with
Mix69/MixB and music playing. Rack HEX `4ffa5598e5082a86d33559d4d7167666d2ffb2839a9a7691f7655bc98cc2c1d2`,
compatible reversed-pot diversity pack HEX `a7ddc9f32f3f1f9979b7ea1ebc4b7c8f7f9aa0e006000b2a6889b975cde92aa8`,
and panel package `5129b2d877ce88f0c43c95e1b63ab7710ed3d5917fd5b7ea38377c928d51bb02`
were installed. The panel's full image verified. Both read-only post-install
captures show zero TX underruns/panel errors and advancing receiver decoding,
with no new concealed/lost blocks, bad tags, corrections, output PLC, stalls or
resyncs in their sampled intervals. Buffered prefixes and the maintenance outage
are retained, not counted as a clean continuous test. No preset/retune commands
were sent. Evidence/rollback: `target/native-mixes-install/manifest.json` and
`result.json`. The first pack check incorrectly expected a text log instead of
S-v7 records and restored the old image; a source-verified record check passed
before the panel/rack installation continued.

Mono was disabled by the original uniform-width guard, even though Standard has
one shared block codeword. The installed4aafbe65 correction admits mixed rows when one
shared codeword protects the block, without enabling a general mixed-width override.
Tests cover admitted mixed Standard rows, the still-gated non-shared-codeword
mode, independent fixed-encoder constraints and actual native catalog/budget
agreement. Ten audio-adapter and67panel tests pass; the rack release build and
static map audit pass. Jacob approved the updated previews and requested installation. Format/count/reorder transitions and reboot/update
retention for the new layout record still need streamed hardware acceptance.

D74 replaces the earlier wire-percentage display with discrete units: on the
current Si4463 profile, Standard single stereo is2/4units and dual stereo4/4.
Their actual payload costs remain159/303bits and302/303bits respectively.
Shared overhead is why wire percentage was misleading as mix capacity; exact
wire budgets still validate every edit.

## Input behavior on format changes

Both source IDs remain stored in their original order. Stereo-to-mono feeds the
codec a level-safe sum `(L + R) / 2`, using a wide intermediate to avoid overflow.
Mono-to-stereo sends those same two sources independently as left/right again;
it does not split an already summed audio signal. A mono source routed to both
sides stays at unity through the average and becomes dual mono in stereo. Gain
and mute are retained, and format changes never invent a new second source.

`osrf_audio::encode_input_group` supplies this boundary to block encoding (also
used by the separate encoder core) and the group-at-a-time runtime path. Codecs
retain their left-only mono contract; no air-format or decoder change is needed.
The panel labels the pair `1+2` for mono and `1-2` for stereo. Rack and panel
revision4aafbe65 were installed after approval on2026-10-22. The compatible
guarded pack remains unchanged.

Tests verify extreme-value headroom, a right-only contribution, unchanged stereo
inputs, duplicate mono level, a real Standard fixed-point encoder against a
manually averaged reference, and retained input IDs/master settings through a
format/record round trip. Two focused audio tests, eleven native adapter tests,
67 panel tests, and58 runtime tests pass (three ignored,38 long `sim_pack` tests
excluded). Rack and both Pico builds pass; streamed hardware acceptance remains
pending a streamed format round-trip check.


## Input-conversion install — 2026-10-22

Jacob approved the flash. Rack4aafbe65 HEX
`1950e47400a85af2ebbb07d308806cb98def91190a7fb92aeee6b3ee2f5157ff`
and Pico2 package
`d2b29526dc618b4a6d546d37ecd78dd1118dddf271cb8533e8e4acafbba4c49c`
are installed; the pack was not flashed. The full panel image verified, ADC
configured on try1/run/PLL locked, and both names, input pairs,0dB and MuteOff
were restored. Initial30seconds showed zero TX underruns and panel errors;
receiver counters include restart/relock losses and are not a clean-start claim.

The follow-up capture then recorded panel disconnect/I2C errors and46 cumulative
TX underruns. Jacob reported the panel ground wire had fallen off and needs
resoldering. Those logs are retained, not reclassified as a pass or proof of a
firmware regression. Checks are paused until the powered-off ground repair;
repeat settled health and mono/stereo round-trip checks afterward. Exact artifacts,
raw/decoded logs, and results: `target/native-mixes-install/pending-sum/`.


After Jacob repaired the ground and reconnected the rack, a35-second read-only
check found the panel connected with zero errors, zero TX underruns, and102016
new decoded blocks with no new concealed/lost blocks, bad tags, corrections,
output PLC, stalls, resyncs or timing steps in35 sampled receiver records. The
failed disconnected-ground capture remains retained. Evidence:
`target/native-mixes-install/pending-sum/ground-repaired/health.json`.

A subsequent90-second prompted format-test capture also remained clean, but no
new applied configuration was observed and no user completion was received in
that window. It is stationary-streaming evidence, not a passed mono/stereo round
trip. That physical conversion/listening check remains pending.


## Format round-trip feedback and resync mute

Jacob subsequently replied “done” to the Mono/Stereo check, reporting a brief
burst of audio followed by seconds of mute on resync and power-on. This happened
after the timed capture; do not treat that capture as measured transition evidence.
The user report confirms completion with an audible continuity issue, not seamless
switching or a measured sum waveform.

An earlier retained log independently shows the trim holding output at pack uptime
1375.520986 and releasing it at1378.520987 (“trim settled”):3seconds. The pack's
`dac_trim_task` observes `PACK_PLAYOUT_RESYNCS` on `DacTrim::DT =0.5s` ticks, then
sets `OUTPUT_HOLD`; the DAC can play before that observation. Its multi-look
settling/step logic explains the longer mute independently of MP13's labels wait.
This code path explains the resync burst/hold ordering. Startup already sets an
initial hold; the power-on burst may involve a subsequent resync/release and still
needs a correlated boot trace.

Next source change: synchronize the hold with the actual resync before playback
can resume, while retaining the trim controller's release and avoiding a permanent
hold on builds without DAC trim. Validate boot, format changes, same-stream return
and ordinary playback separately. Reducing the clock-settling time needs separate
measurement; no trim thresholds, pack firmware or other device settings were
changed during this source/log investigation.

## Resync ordering source correction (not installed)

The DAC playout mutation now asserts `OUTPUT_HOLD` in the same critical section
that changes its restart/resync count, when the profile opts into DAC trim. It
increments a separate local start generation. The trim task reads that generation
rather than the audio task's delayed statistics counter; releasing output checks
that the generation has not changed during the look. This closes both the delayed
mute window and an older trim look racing a newer restart. A same-stream rejoin
changes neither restart/resync count and remains audible without another hold.
Profiles without trim do not enable the policy. Existing settle periods, codec,
RF format/frequency and fade remain unchanged.

Three host tests cover a real playout restart versus same-stream rejoin, no-trim
behavior, and refusing a stale release (including counter wrap). A Teensy pack
release build passes. That compile check used fallback test keys and is not a
prepared installation image. No serial ports, resets, firmware uploads or device
settings were used for this work. Startup listening and streamed format transitions
remain unverified; the source correction does not establish that every power-on
burst has this cause or that the three-second settling interval can be shortened.

The new mode controller is separately previewed/tested using the shared layout
admission boundary. At the first component checkpoint the native catalog transport was still pending.
The follow-up below connects it; streamed transition/persistence acceptance is
still required before calling the mode flow qualified.

Software checkpoint: 72 panel tests and 61 runtime tests pass (three runtime tests
ignored; the 38-test long `sim_pack` group excluded). Both Pico release builds and
the Teensy diversity TLV pack release compile pass. Revised gallery generation
passes bounds and repaint checks; the mode contact sheet plus saving/overflow
screens were visually inspected. These are software checks, not hardware acceptance.


## Native mode catalog follow-up (source candidate, not installed)

INFO byte21 advertises alternative-mode catalog version2 independently of the
existing byte20 layout capability (catalog version1 supported five choices). A new host sends the extension only when the
panel advertises it. Without that capability it sends the original layout frame;
new panels also accept original frames from old hosts, keeping Mode disabled.
No opcode, semantic configuration schema, request size or resident loader changes.

Layout metadata byte5 is now0 (legacy) or1 (mode appendix). The appendix contains
version/counts, up to seven operator-visible mode menu indices/names and64 tagged admission
rows for alternative modes. The current mode retains its original catalog. Every
name is bounded printable ASCII, every row is checked for a known mode, valid
width mask/cost and duplicates, and current-mode rows may not be shadowed by the
appendix. Both current and alternative rows use the same carrier payload budget.
The maximum complete frame is1721bytes/108chunks, within the existing128-bit
chunk bitmap. A maximum-size atomic publish and truncation/malformed cases are
tested. Bounds fail without publishing partial catalogs; larger future mode
registries need an explicit capacity/format extension, never truncated choices.

The bridge caches alternatives for the current mode and yields between registry
rows/modes. Ordinary level edits still use the short digest-checked generation
rebind. The UI queues only an advertised complete layout, and the audio owner
independently revalidates it at execution. Matching newer applied readback closes
the picker and focuses Mode again; ACK alone never claims success. Disconnect,
stale metadata and uncertain results do not replay a mode change. Inactive entries
remain visible in the Mixes editor and retain stable IDs and stored definitions.
The existing keyed layout/profile value already persists mode; no storage schema
change was introduced here.

**Pack support correction:** `LinkConfig::modes` documents that a pack starts with
its first mode until a beacon says otherwise. `RxAudio::decodable`, `plan_for` and
the decoder rebuild use the registered profile/codec tables; the Standard boot
configuration is not a Standard-only decoder whitelist. Earlier notes claiming
that Clear required expanding the pack's configured mode list were incorrect.
Clear is already implemented and fits two stereo mixes on this carrier. It uses
a different stereo allocation with a small previously recorded listening benefit
and less error tolerance; mono is unchanged. It is not lossless. PCM is a separate
experimental16-bit stereo profile for the provisional faster carrier, not this
Si4463 bench option. No automatic quality-based profile selection is added.

The committed **Native mode selection — not installed** previews drive the live
adapter, target queue, native admission and encoded/decoded applied metadata.
They show Clear without an overflow popup and four mono mixes becoming three
active plus one inactive under Low latency. These are simulations, not evidence
of pack handoff, live continuity or persisted hardware state.

Software checks for this follow-up:76 panel tests and11 native audio-adapter tests
pass. Both Pico release builds, the native rack and the matching reversed-pot TLV
diversity pack compile. The rack map audit verifies66 cached control functions,
eight hot audio functions and7,588bytes free in ITCM. The new gallery passes bounds
and incremental/full repaint checks; visual review also caught and corrected mode
menu return focus before the final previews. These checks do not establish live
switching, timing or persistence acceptance. Staged candidates and logs are under
`target/live-modes`; they use the existing local key store, retain471.552MHz and
the current ADC/panel/pack pin maps, and have not been installed. The pack candidate
includes the previous resync-order correction. The resident loader is unchanged.


### Ten-bit HQ integration candidate (2026-10-22)

`hq` is an explicit application/profile feature. `osrf_link_mode::ALL` remains
its original five modes for compatibility and registry generation; the build's
`MENU` appends High quality at index5 and Max quality at6. Their stable local IDs
are6/7 and on-air families11/12. Never use a local ID as a menu index. The native
keyed record continues storing stable profile IDs, so saved records do not depend
on menu order. An older build preserves an unsupported record without applying it.

The experimental `teensy41_rack_si4463_hq.toml` opts into seven modes; the normal
rack profile stays unchanged. Only native-layout builds may offer an alternative
that needs a smaller layout than the boot layout. The first/boot mode must still
fit. Admission checks an actual BlockPlan, configured modes, complete registered
rows, four-encoder bound, carrier budget and policy before any request is accepted.

Mode-catalog version2 is negotiated separately from layout version1. Old version1
mode peers fall back to the legacy layout frame, retaining Mixes but disabling
Mode; they are never sent an oversized seven-choice extension. The maximum frame
round-trip test now fills all seven names,64 alternative rows and16 stored mixes.

The ten-bit app aliases both plain and shaped subband codecs and their snapshot
trait/state types to the HQ engine; Fullband and PCM are unchanged. The selected
Standard/Clear bitstreams remain identical. Rack codec storage and both pack codec
slots live in explicitly placed, uninitialised cached OCRAM. Raw MaybeUninit slots
are written in place before use; no StaticCell flag lives in uninitialised memory.
The pack's audio task accepts caller-owned fallback storage, preventing a second
large codec from being embedded in its executor future. Default eight-bit builds
retain their existing storage/API path.

Compile/map checks establish fit, not real-time performance. Timing, stack high
water, resync ordering, cache behavior and listening must be measured with paired
updated images after preview approval. No radio frequency, framing, cipher, loader
or storage-schema change is part of this integration.

### D74 capacity refinement (2026-10-22)

The current offered catalog uses mono1/stereo2 units, with twice as many mono
mixes as stereo in every mode; inactive definitions consume no units. Exact
wire-budget checks still apply. Low latency keeps its stereo codec and now uses
180 kb/s mono (`sb180m_t8`, air family13), admitting four mono at 1 Mb/s.
Legacy Range nine-unit rows remain decodable but are not offered for new edits.
Updated source previews are in `docs/ui/previews/hq`; hardware is unchanged.
