# ports/

`embassy_stm32/` is a Cargo workspace crate (`osrf-port-embassy-stm32`).  It has nothing to do
with the rest of this file.

## Channel-plan engine ports: `chanplan-ts/`, `chanplan-py/`

The channel-plan engine (`core/chanplan`, design note `docs/rf/channel_plan.md`) ported to
TypeScript and Python, so web tools, coordination software, scripts and notebooks give the same
answers as the Rust crate (Jacob, 2026-10-15; `docs/coordination/PLAN.md` on `coord-plan`).
Each port has the device and carrier model, the width-aware IMD check (3rd/5th/7th order, 2- and
3-transmitter), the US band rules (`place`), our own hardware's spurs (the built-in platforms
and hardware sets, the line list, the spur rule and flags, the measured-line file parser;
`docs/rf/channel_plan.md` §6), candidate generation, the compatible-set search and the
TV-channel windows.  On top of the engine, each port has the host tool's group tables
(`plan_profile`: spread groups `G1`..`Gn`, compact groups `C1`..`Cn` and the best set per N,
from tools/chanplan) and
the firmware pair table (`firmware_table`), and the lookups on the firmware tables
(core/chanplan_tables: pair advice, display labels, the stored-pick words, the 470 MHz floor).
These are operator-facing: the operator picks each radio's group and channel, and pair advice
is a warning, never an automatic pick or retune.

Not ported: the venue file (`cargo chanplan plan VENUE.toml`, tools/chanplan `venue.rs`) and
the TOML/JSON/Markdown renderers (`render.rs`).

- **Why ports and not only WebAssembly** (2026-10-18, `docs/rf/channel_plan.md` §6.9): the
  coordination software must give the firmware tables' answers.  The ports are held to that by
  the vectors, which cover the integer model at its edges (the spur rule to the hertz around
  every line edge, every built-in clock's harmonics, every set's line list, the built-in data
  field by field).  Calling the Rust engine compiled to WebAssembly would make it identical by
  construction.  Decided 2026-10-18 (PLATFORM_PLAN D66): the ports now, the Rust engine as
  WebAssembly when the coordination app is built.
- **The Rust crate is the reference.**  The ports are checked against shared test vectors that
  the crate generates (`core/chanplan/vectors/*.json`).  A port that disagrees with a vector is
  wrong.  If the reference looks wrong, report it and fix it in `core/chanplan` first, then
  regenerate the vectors.  Do not change a port or a vector by hand to match.
- **Licence: AGPL-3.0-or-later**, like the rest of the repository.  Every source file carries the
  SPDX header.
- **Private.  Do not publish.**  Nothing here goes to npm, PyPI or any public repository.  The
  package metadata uses the neutral internal name `chanplan`: `"private": true` in
  `package.json`, and the `Private :: Do Not Upload` classifier in `pyproject.toml`, which PyPI
  refuses.  The wireless audio suite has not been announced.  Do not name it, or connect this
  code to it, in anything public.  Branches with this code go to the `private` remote only.

### Layout

| Path | What |
|---|---|
| `core/chanplan/vectors/` | the shared vectors (generated, committed) |
| `tools/chanplan/src/vectors.rs` | the generator, and the Rust test that the committed vectors are current |
| `chanplan-ts/src/` | TypeScript port: `span`, `device`, `region`, `imd`, `search`, `plan`, `tables`, `spur`, `hardware`, re-exported from `index.ts`.  ESM, strict TS, no runtime dependencies |
| `chanplan-ts/test/` | `node:test` suites over the vectors |
| `chanplan-py/chanplan/` | Python port, same modules.  Python 3.10 or newer, standard library only |
| `chanplan-py/tests/` | `unittest` suite over the vectors (pytest also runs it) |
| `check.sh` | runs all three checks below |

### Running

```
ports/check.sh                                   # all three; stops at the first failure

cargo test --target aarch64-apple-darwin -p osrf-chanplan-tool vectors::   # vectors current
cd ports/chanplan-ts && npm ci && npm test       # tsc, then node --test
cd ports/chanplan-py && python3 -m unittest discover -s tests
```

`npm ci` installs only dev dependencies (`typescript`, `@types/node`).  Set `CHANPLAN_VECTORS`
to point either port's tests at another vectors directory.

### Regenerating the vectors

Any change to the engine's answers changes the vectors.  This includes `core/chanplan` code,
its built-in devices or regions, and the generator itself.

```
cargo chanplan vectors            # rewrites core/chanplan/vectors/*.json
cargo chanplan vectors --check    # says which files are stale; exit 1 if any
```

Commit the regenerated files with the engine change.  Then run `ports/check.sh`, and change both
ports in the same change if it fails.

### What the vectors cover

- `data.json`: constants, the built-in devices (every field, plus `min_spacing`, `widest` and
  `lowest_centre`), the four US regions (every segment and rule), the kind labels, and the
  built-in hardware: every platform (every clock with its policy, basis and source) and every
  hardware set.
- `spurs.json`: per built-in and test clock, `harmonic(n)` at chosen n and `harmonics_in` over
  windows down to one hertz past a harmonic's reach; the line list (`spurs`) of every platform,
  every set and a test platform with lines of every policy, a zero-frequency clock and short
  buffers; the rule (`place`, `margin` against each line, `flagged`) at ±1 and ±2 Hz around every
  line edge for a raster-free 1.3 MHz device whose -40 dB width is 1.5 MHz, at random centres,
  and for the built-in profiles on their raster against each set; and the measured-line file
  parser on valid and malformed files (rows, or `null`).
- `spans.json`: `centred` (odd widths included), `gap` and `contains`, region spans, and per
  segment `channel_of` at every channel edge (±1 Hz), `channel_span`, `last_channel`, `allows`.
- `imd.json`: 93 full term enumerations (`walk`, in order, with spans, gaps, guards and margins),
  mixed devices, fixed carriers, all three width bases, with and without `involve`.  Also 160
  sets of up to 8 carriers: worst term, worst product term and margin for every `involve`, and
  `margin_floor` at four floors.  The early-stop value depends on the visiting order, so the
  order is part of the contract.
- `place.json` (environments now carry `spurs`, including the bench Teensy set's lines and the
  product set's with every line excluding): about 72,000 placements of 22 devices (the built-ins and test devices: mics,
  no-floor variants, odd widths, 4.5 and 6.5 MHz WMAS, VHF) in Part 15, Part 15 Hawaii, Part 74
  and a Part 74 licensee (`us_part74_part15`), with excluded TV channels and forbidden spans.  The centres sit at every band, channel
  and tuning edge ±(1 Hz to 3.25 MHz), plus random ones.  Every `Refusal` variant occurs.
- `sets.json`: `assess_set` verdicts and margins for every pair of the first 14 candidates, plus
  random sets, per device and basis, with fixed carriers.
- `search.json`: `spacing_bound`, 59 `candidates` cases (steps, caps, windows, fixed carriers,
  excluded channels), 34 `best_set` runs (the result, `exhaustive` and the exact `checks` count,
  under budgets from 0 to 10,000,000, with short scratch buffers and different `max_n`), and 168
  `tv_windows` cases.
- `plan.json` (also each firmware channel's flagged lines, and runs with the bench Teensy, bench
  Pico 2 and product sets' lines, one with every line flagging): 19 `plan_profile` runs (every built-in profile on Part 15, then excluded TV
  channels with forbidden spans and two other systems' carriers, skirt and point bases, Part 15
  Hawaii, Part 74 and the Part 74 licensee, a narrow limit, zero budgets, a zero separation
  (repeated groups), odd widths), each with every group (name, kind, window, channels,
  placement, TV channels, worst terms, `exhaustive`, `checks`), the
  per-N table, the band candidate count and the `firmware_table` result.  The settings are
  small (`SMALL` in the generator, budgets in the thousands) so an interpreter runs them in
  seconds; the committed tables use `SETTINGS` and are covered by `tables.json`.
- `tables.json`: the committed firmware tables of every hardware set (`channel_plans/<set>/`, as
  compiled by `core/chanplan_tables` with `all-sets`; each table names its `hw_set`, and a stored
  pick resolves within its set) with `ProfileTable::pair` for every incompatible pair both ways, every
  channel against itself, 200 random pairs and frequencies off the table; `label_of` and
  `channel_index` for every channel and off-table frequencies; each group's stored-pick key
  (`Selection::to_words`); and `low_edge_khz` / `above_floor` around 470 MHz.  The ports also
  recompute each table's incompatible pairs from its groups with the engine.

### Contract details

- All frequencies are integer Hz.  Results must match exactly; the engine has no floating point.
- Rust's `Hz::MAX` ("no term") is `null` in the vectors.  In TypeScript it is `HZ_MAX`
  (`Infinity`).  In Python it is `HZ_MAX` (`2**63 - 1`).  A `margin_floor` floor of `null` is
  `Hz::MIN`.
- The reference works in caller buffers, and their lengths change its answers: the candidate
  output length caps `candidates`, and the `ub` and `idx`/`margin` lengths cap `best_set`.  When
  they run out, that counts as running out of budget.  The ports take the same sizes as optional
  arguments (`cap`, `ub`/`ub_len`, `slab`, `probe`).  The defaults are what `tools/chanplan`
  allocates, which is always enough.
- `tables.json` comes from the committed firmware tables, so `cargo chanplan generate` (which
  rewrites `channel_plans/`) also needs `cargo chanplan vectors` after it.
- Names follow each language.  TypeScript uses camelCase (`minEdge`, `guards.txTx`,
  `guards.im3x2` for Rust `im3_2tx`).  Python uses the Rust names (`Device.cls` for `class`).
  Kinds and refusals are the Rust variant names as strings (`"Im3x2"`, `"StraddlesTvChannel"`).
