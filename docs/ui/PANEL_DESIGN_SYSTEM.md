# Rack panel design system and preview checkpoint

2026-10-22. D72 records Jacob's revised interaction policy and modular UI request.
The revised renderer is now connected to the live semantic-protocol adapter.
The hardware install/verification record below distinguishes supported controls
from the broader product preview.

## Structure

The revised presentation code lives in `core/panel/src/design`:

| Module | Responsibility |
| --- | --- |
| `theme` | Semantic colors, shared spacing, row heights and density tokens |
| `font` | Licensed proportional glyphs, measurement, pixel-width fitting and antialiasing |
| `components` | Headers, footers, scrolling lists, focus, grid geometry, tiles, capacity and meters |
| `interaction` | Pure input rules, including directional manual-frequency grid snapping |
| `source` | Module-grouped four-column grids: stereo Pair/Split and mono Single/Sum, using the existing picker model |
| `screens` | Compose components from presentation data; no transport or configuration authority |
| `live` | Real observed-state adapter, validated command gestures and readback-aware rendering |
| `mixes` | Reusable revisioned mix-list controller over the codec-free shared draft and host catalogs; not yet enabled on the bench |

Screen code uses the shared list for mix settings, radio settings, mode choices,
group/channel choices and mix management. Input-pair and split-source screens
retain their original module headings, four-column grid, per-source meters and
Off/Split-or-Pairs/Back action bar (Jacob, 2026-10-22). They reuse the existing
`picker::Layout` and `picker::Picker` rather than a new list or a duplicate
navigation model. Mono opens individual sources with a Sum action for adjacent pairs (1+2); Single returns. Switching views does not apply routing. Split uses separate Left Input and Right Input screens. It does not draw a second
custom implementation of each list. One list state handles wrap and keeping the
selected item visible when the number of options grows. Grid geometry fills its
available area, using two-pixel gaps. Extremely short tiles put names beside
meters, rather than over them. Meter drawing is available separately from tile
chrome so telemetry can repaint just its footprint.

The renderer is generic over an embedded-graphics RGB565 `DrawTarget`, with no
heap, operating system, network stack or font engine at runtime. The preview tool
uses these same components against a framebuffer; PNG encoding and gallery HTML
stay in `tools/panel_preview`. Rasterized ASCII font data is compiled once. Font
license, source fingerprint and regeneration instructions are in
`core/panel/src/font_data` and `tools/panel_preview/fonts`.

The normal text size is 14px, section titles 16px, large frequency/name values
20px and dense labels 10px. These describe font em sizes; actual glyph ink is
smaller. Text is measured proportionally and clipped to its rectangle. Names,
frequencies and selection colors use common components rather than per-screen
font or color choices. Black means RGB565 `0x0000`; this preview does not diagnose
or change the physical LCD's gray black level.

This is the embedded-panel implementation of the design language. Native desktop
and phone clients should share meanings, hierarchy and vocabulary while using
their platform's native components; they need not use this framebuffer renderer.

## Interaction contract and current live subset

| Physical editor | Commit | Cancel |
| --- | --- | --- |
| Frequency | Back exits and submits the completed value | X discards the local draft |
| Mode | Back exits and submits the selected mode | X discards selection |
| Group / channel | Select group, choose precise channel, Back submits the selection | X discards selection |
| Mix list and mono/stereo edits | Back to the radio menu submits one atomic change | X discards the whole draft |
| Input selection / name | Back exits and submits the completed edit | X discards the draft |
| Mix level / mute | Submit immediately on each change | No hidden batch Apply; a reverse adjustment is a new edit |

The physical Back button is labeled `B: Save` inside an editor to make its
commit behavior visible; there is no additional Apply screen. In a menu it is
`B: Back`. Leaving because the connection failed is **not** a commit gesture.
Successful submission still requires authoritative readback before it is called
saved. Failed/refused writes retain drafts. External changes update untouched
fields; a conflict in a field being edited must be reviewed rather than silently
overwritten. Rapid level edits need ordered/coalesced delivery without blocking
navigation or dropping the final desired value.

Frequency Left/Right uses the advertised manual step (25kHz in the preview).
From 471.552MHz, Right selects 471.575MHz and Left selects 471.550MHz. A manual
edit clears the explicit group/channel selection. Group/channel and API writes
retain exact kHz precision. The host remains responsible for occupied-edge,
hardware, channel-table and permissions validation.

Hold Center on a mix to enter move mode; Up/Down moves the selected stable mix,
Center places it, and leaving the list commits the complete order. The capacity
bar receives **actual encoded usage and budget from the host**, not an assumption
that a slot count always fits. This matters for four mono mixes in Low latency.
Adding/removing/changing width is validated against the exact registered layout
for the operator-selected mode and hardware. No mode is selected or suggested
from mix count, names, instruments or required capacity.

Group/channel selection uses two independently scrolling columns: groups on the
left, channels with exact MHz on the right. Left/Right changes focus. Hide Add Mix
when the exact host-validated layout cannot accept another mix. A mono mix cannot
change to Stereo unless that expanded layout fits; show the disabled choice and
its capacity reason. Keep these admission checks at the shared host boundary too.

Only a mode change that would deactivate active mixes opens confirmation. It
names the affected mixes and preserves their definitions/settings as inactive.
The preview uses the real four-mono to three-mono Low latency capacity example.
Removing a mix from a radio also keeps its definition available to add later;
permanent deletion is a separate future operation. Cross-radio drag, pack follow,
and automatic channel/profile selection are not part of this change.

The web interface retains its existing Apply workflow. Both clients must use the
same authoritative host command/readback boundary. A successful panel transaction
must produce the same revision/change broadcast as HTTP/WS, and external changes
must update panel observations. `web/control` is present on this branch; its full
HTTP/WS backend currently runs in `tools/control_mock`. The Teensy has a smaller
USB/panel control adapter and a fixed two-mix audio runtime, not that complete
network backend.

## Review artifacts and verification

Generate without opening hardware or changing firmware:

```sh
cargo run --offline --target aarch64-apple-darwin -p osrf-panel-preview \
  --bin panel-revised-preview -- target/panel-revised-preview
```

Open `target/panel-revised-preview/index.html`. It includes font comparison,
1–16-mix density examples, two-radio columns, scrolling settings, inputs, names,
frequency, modes, group/channel, capacity/move/add/remove flows, overflow
confirmation, and save/conflict feedback. Sample tables and radio capabilities
are presentation fixtures, not a claim that all shown modes/layouts run on the
current bench. The old installed renderer's gallery remains separately under
`target/panel-current-preview`.

The Pico firmware now selects `design::live::Controller` and its renderer. It
uses the existing24-byte semantic requests and capability/validation/readback
checks, with no new host commands. Names and manual frequency commit with Back;
a completed source selection submits as it returns to the menu. Level/mute
submit immediately; additional changes made during a write coalesce and drain
only after authoritative readback. Timeouts and refusals never auto-retry.
Cancel clears pending buffered changes; identity/layout invalidation is not
mistaken for successful readback. The name editor retains the full API alphabet
and adds a visible character-position cursor. Telemetry-only frames repaint
home/source meters and do not redraw settings lists.

The live bench still has one radio and two fixed stereo mixes. Mode, group/channel,
format and mix-count/order changes remain disabled until host capabilities and
real audio/runtime support exist. The gallery's **Current live rack** group uses
this exact adapter; its broader mode/group/layout examples are future controls.
They are never used to fabricate observed device state or send unsupported writes.

Before those additional editors become live, finish the versioned capability
protocol, runtime mode/layout switching, durable added settings and shared
HTTP/WS command/change-broadcast integration. The current Teensy still has no
complete network backend. Existing host validation and storage stay in force.

Hardware installation evidence is recorded under `target/revised-panel-install`.
The installation relays only the UI app, preserves the resident loader, and
restores the exact previous rack image (ADC25/24,471.552MHz). No automated
configuration writes or pack updates are part of the installation check.

## Installed bench evidence (2026-10-22)

The user accepted the revised previews, requested restoration of the original
paired/split source grids, then authorized installation. The verified Pico2 UI
app is155412bytes, SHA256
`8e64cc6cdc694f2ee1486d062d01ccb2c0f97f6b23ae16bdc82f29aec8c1152a`.
Package SHA256 is
`c96de4dafbde723fe91bf7377f70dfe090663e12fcc7dcac1c6963104c35fe51`.
The transfer verified/app-running at141.007s; four bounded I2C transition
warnings recovered during activation. The resident loader was not replaced.
The exact previous rack HEX
`ebc656ca29d8a4524652939b9d23d27cf53cb9f654ae184aaeee78b88abf0549`
was restored with fresh rack-only HalfKay identity checks. See the frozen
manifest, upload log and startup capture under `target/revised-panel-install`.

51 host tests pass, including immediate/coalesced updates, readback gating,
Cancel/timeout behavior, layout invalidation and unsupported-control fencing.
The original-Pico application compiles, and Pico2 app/maintenance builds pass.
The live preview gallery checks pixel bounds and incremental/full equivalence
for its navigation sequence. Jacob confirmed the new screen, navigation and pair/split layouts. He also reported an audio interruption during level changes; see the timing investigation below.

The25second post-restore capture shows PCM1863 running/PLL locked, fresh panel
configuration plus195meter updates, errors0 and port underruns0. Saved Mix69,
MixB, mix0 inputs0/1, level0dB and MuteOff reopened; no automated settings
commands were sent. This is finite startup/stream health evidence, not a listening
or long-duration qualification. The LCD black-level question remains unresolved.


### Level-change timing investigation

After installation, Jacob reported crusty audio followed by a pack relock when
changing Level. Rack-only captures saw the TX underrun count increase from158
to167 around one requested change, then stay flat while idle. This establishes
an output timing problem, but those captures did not retain the exact command
and save timestamps, so they do not alone identify its cause.

The keyed store had asynchronous erase/program waits but synchronous read,
validation and merge traversals. These ran on the same cooperative executor as
the audio producer and could monopolize it between awaits. All keyed reads and
traversals now suspend through the flash adapter; the Teensy reads at most32bytes
then yields through a10microsecond timer. Per-record save logging also yields.
The transactional format, protected regions, unknown-key retention and applied
settings remain unchanged. The actual future polling bodies live in cached RAM,
not external flash; their placement also keeps audio ITCM within its limit.

21persistence tests pass, including interrupted writes and a new suspension test
that copies an unknown4096byte setting across many read yields. The native rack
build with `pico-panel,adc-i2c4` passes. Save logs now report wall time and longest
poll cycles (600cycles per microsecond at the configured600MHz). Evidence and
frozen artifacts are under `target/panel-level-timing`. Hardware verification of
level changes must include the delayed save and packet underrun counters;
startup alone is insufficient to call the audible issue fixed.


The proposed repair was installed as rack HEX
`677fa23feccbfb358f98b96c2818544376d9e45487dc43a412c27f85b7c51865`
(exact ELF `8f130f86205de2c20be656eb7297ae126833f020d18fe4718df2029a75166ff9`).
The first automated startup check restored the old image because early ADC boot
messages were missing from the capture, although subsequent periodic reports
showed clean audio and a connected panel. This was a capture/check limitation,
not evidence of an ADC startup failure. The same repair was reinstalled with
checks based on periodic streaming reports; no source or image changes were
made between these two attempts. All rack-only flashes checked the sole
HalfKay identity; the pack and resident panel loader remained untouched.

Jacob clarified that his second report of a pause referred to immediately
before the repair flash. After the flash, he reports that audio stays constant
while changing Level. The captured new-build commands and background saves
also show zero TX underruns. This is a finite regression check, not a long soak
or general qualification of all control operations. Latest user edits, including
routing, remain authoritative; do not restore historical values from this note.


The completed150second live capture plus its15second startup capture recorded
57MixSettings commands and19successful durable saves, with zero TX underruns,
zero panel errors and no failed saves. The longest recorded save poll was30112
cycles (50.19microseconds at600MHz); saves spanned roughly0.47–0.49seconds of
wall time while yielding to streaming. The last captured settings were inputs
0/1,0dB,MuteOff, stored in keyed generation36. These were Jacob's edits, not
commands sent by the test script. Both serial ports were closed after capture.

## Mix editor software integration (not installed)

Branch `pico-mix-editor` adds the reusable `core/mix_layout` crate and
`design::mixes::Controller`. The controller implements wrapping/scrolling mix
lists, hold-to-move/press-to-place, format/deactivate/delete options, Add hidden
when unavailable, disabled stereo expansion without capacity, local Cancel and
save-on-exit. It waits for a newer matching observed revision. Stale and
unverified writes retain the draft without automatic retries; delayed readback
can still verify an unconfirmed result, including across revision wrap.

The common model contains stable IDs, widths and active/inactive state only.
It has no radio/codec dependencies and compiles for both Pico targets. Host
admission and exact catalogs come from `osrf_control::mix_editor`, using actual
registered profiles and radio payload budgets. Reorder/delete preserve the
underlying mix definitions; mode overflow requires explicit confirmation and
retains the extra entries inactive. Reactivation is explicit.

The `edit_mixes` API action uses this same host transaction boundary. Inactive
identity/width are observable and included in config round-trips. Layout saves
broadcast a reload to both subscribed clients because global placement/width
fields change too. Config export also skips analog gain on modules without
that capability, fixing a round-trip failure exposed by the digital-module test.

The [software controller gallery](previews/revised/index.html) now includes
[mix-editor.png](previews/revised/mix-editor.png), generated by driving the real
controller against a host-generated catalog and committing its request to the
host model. These screens are explicitly separate from the installed live subset.
The existing MCU capability gates remain unchanged; no image was flashed.

The native source path is now connected behind the optional `native-layout`
feature: exact build/radio admission, revisioned queue, generation-bound executor,
stable-ID atomic routing, keyed active/inactive record, compatible extension and
live adapter. Details and remaining acceptance are in
[NATIVE_MIX_LAYOUT.md](NATIVE_MIX_LAYOUT.md). The native gallery uses the actual
native admission catalog. The candidate was installed after preview approval
on2026-10-22; full streamed-transition acceptance remains pending.

MP13 guards receiver identity, including the decoder-width handoff. Older packs
must be updated before enabling this path. Mode changes can wait for labels;
ordinary level/mute edits keep their existing path. Mode/group pickers, two-radio
execution, real native HTTP/WS and streamed hardware acceptance remain pending.
Installed4aafbe65 admits registered shared-codeword mixed rows
without an override; other modes stay gated. Both source IDs survive conversion:
mono averages the pair and stereo restores separate L/R.

The native adapter caps admission by the compiled encoder/runtime
capacity (currently four mixes in `apps/audio_link`), not just a radio's possible
profile rows. Catalog construction yields between rows; transfer and storage remain bounded/yielding
and their control code is cached. Timing still needs qualification on hardware.
