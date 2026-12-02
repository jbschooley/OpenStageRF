# Rack panel UI previews

Committed renderer-generated previews; no hardware or serial connection is needed.
Open either HTML gallery locally, or browse its individual PNGs/contact sheets on GitHub.

| Collection | Gallery | Contact sheets |
| --- | --- | --- |
| Approved mix settings (D76, installed; initial physical check passed) | [Gallery](mix-settings/index.html) | [Mix controls](mix-settings/mix-controls.png), [mono Single/Sum](mix-settings/mono.png), [stereo Pair/Split](mix-settings/stereo.png) |
| Revised D72 design | [Gallery](revised/index.html) | [Installed live screens](revised/live.png), [editing](revised/editing.png), [layouts](revised/layouts.png), [radios](revised/radios.png) |
| Firmware update and boot screens (not installed) | [Gallery](update/index.html) | [Boot and prompt](update/confirm.png), [Main](update/main.png), [UI and reserved parts](update/parts.png) |
| Earlier D71 reference | [Gallery](reference/index.html) | [editing](reference/editing.png), [layouts](reference/layouts.png), [radios](reference/radios.png) |

The revised gallery's **Current live rack** section reflects the installed
controller's supported screens. Other sections illustrate future mode,
group/channel and variable mix-layout flows; their appearance does not mean
those controls are enabled on the current fixed two-mix rack. The reference
collection preserves the earlier layout/controller for comparison.

The revised gallery also contains a **Mix editor controller: software integration, not installed** section and [contact sheet](revised/mix-editor.png). It drives the new controller against exact host catalogs, including a software-model save/readback. This is separate from the installed MCU flow.

These are simulated framebuffer images using sample data, not LCD photographs.
They cannot demonstrate the physical LCD black level. Individual frames are
240×240 pixels; contact sheets enlarge pixels without smoothing.

See [remaining implementation work](../PICO_RACK_IMPLEMENTATION.md#remaining-ui-work--handover-2026-10-22).

Regenerate from the repository root (no new downloads required):

```sh
cargo run --offline --target aarch64-apple-darwin -p osrf-panel-preview --bin panel-revised-preview -- docs/ui/previews/revised
cargo run --offline --target aarch64-apple-darwin -p osrf-panel-preview --bin panel-preview -- docs/ui/previews/reference
cargo run --offline --target aarch64-apple-darwin -p osrf-panel-preview --bin panel-update-preview -- docs/ui/previews/update
```

The generators check bounds and incremental/full rendering equivalence. Update
these committed images when the reviewed UI changes; do not add firmware images,
keys or bench logs to this directory.

Native Mixes source previews are in `revised/native-mixes.png` and the gallery's
**Native Mixes path** section. They drive the live adapter against the native
single-radio catalog (compiled maximum four encoders). The first candidate was
installed on2026-10-22, followed by the approved4aafbe65 correction for
shared-codeword mono admission and pair sum/split behavior. Full transition
acceptance is pending. Add's width choice remains
explicit, with unsupported choices disabled. The separate software controller examples can show broader
future mixed-width or mode behavior; these do not enable it on the current rack.

The **Mode editor controller** section and
[contact sheet](revised/mode-controller.png) exercise the reusable component.
The **Native mode selection — not installed** section and
[contact sheet](revised/native-modes.png) use the live adapter with native
registered budgets and encoded/decoded applied readback. Clear keeps two stereo
mixes without a popup; Low latency retains the fourth mono mix inactive after
confirmation. These controls are now connected in source, but are not installed
or hardware-qualified. Older host/panel combinations keep Mode disabled.

The pack's Standard configuration is its boot default, not a decoder whitelist;
registered Clear support already exists. The pack update being prepared addresses
resync ordering. No firmware is flashed by preview generation.


## High / Max quality native candidate (2026-10-22)

[Review gallery](hq/index.html) and [contact sheet](hq/hq-modes.png). Nine new
screens use the live adapter, negotiated seven-mode catalog and actual native
1 Mb/s budgets. High quality keeps one stereo and asks before retaining the
second inactive; two Max mono fit without a popup and consume all303 plan bits.
One Max stereo uses301. These are computed capacities, not random preview values.
The new mono codec's sound and board real-time behavior remain unqualified.

Generate with:

```sh
cargo run --offline --target aarch64-apple-darwin -p osrf-panel-preview \
  --features hq --bin panel-revised-preview -- target/panel-hq-preview
```

The HQ subgallery is generated under `target/panel-hq-preview/hq`; its HTML and
PNGs are copied into `docs/ui/previews/hq`. Bounds, full/incremental repaint,
capacity and the complete saving/readback path are asserted during generation.
The contact sheet was visually inspected. Previews must be approved before any
rack/panel/pack install. No hardware is opened by generation or builds.

D74 source previews (not installed): [mode/unit gallery](hq/index.html).
The Mixes bar counts mono1/stereo2 units, including a three-of-four example
and Low latency's four mono mixes. Generate the revised collection with
`--features hq` to include all seven mode choices.

D76 regenerates into `target/panel-mix-settings-preview` with the revised generator and `--features hq`; copy its `mix-settings/` subdirectory here after reviewing. These candidate images do not update the installed-firmware record.

D76 was subsequently approved and installed from `c9a73f45`; see the implementation install record. The gallery preserves the reviewed source-preview wording.
