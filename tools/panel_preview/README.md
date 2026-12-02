# Pico rack-panel previews

Generate screenshots and a review gallery using the same renderer as the Pico:

```sh
cargo run --offline --target aarch64-apple-darwin -p osrf-panel-preview --bin panel-preview -- target/panel-current-preview
```

The output directory contains `index.html`, individual 240×240 PNGs, and three
contact sheets: `layouts.png`, `editing.png`, and `radios.png`. Screens use sample
state; they are not photographs of the LCD. Contact sheets enlarge pixels 2×
without smoothing. No hardware, serial port, RF or settings are touched.

The collection covers 1–16 mixes, one/two radios with uneven counts, frequency
header focus, radio frequency Apply/readback, paired/split/mono input selection,
mix level/mute drafts, name editing, applying/applied/unverified states, offline
input controls, and reconnecting. The optional lock screen is included for review;
the normal app keeps that feature disabled.

The generator also compares incremental redraws with complete frames, checks
meter-only redraw planning and verifies continuous color zones/black meter tracks.
A host advertising group/channel must clear that selection after a manual frequency
Apply; the simulated readback follows that contract too.

Committed review galleries and regeneration commands: [docs/ui/previews](../../docs/ui/previews/README.md).
