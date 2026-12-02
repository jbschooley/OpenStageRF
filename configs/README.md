# Profile configs

Each `*.toml` here is a **flashable deployment profile**, resolved at build
time (no_std has no runtime filesystem — `build.rs` reads the TOML and bakes
the values into the firmware as constants). The filename (without `.toml`) is
the profile name you pass to the xtask:

```bash
cargo xtask run ui_tx_470      # flashes configs/ui_tx_470.toml
cargo xtask build ui_rx
```

The xtask resolves `app` → the generic binary crate (`osrf-profile-<app>-app`),
`board` → the rustc target, sets `OSRF_PROFILE` (this file) and, unless it is already set, `OSRF_KEYS_FILE`
(`keys`), and builds it. The crate's `build.rs` reads `OSRF_PROFILE` and
generates `ROLE` / `TX_SOURCE` / `DIVERSITY` / `BAND_PLANS` / `POWER_POLICY` /
`CHEMISTRY` / `NAME`.

## Schema

| Key | Values | Notes |
|-----|--------|-------|
| `app` | `t114_ui` | Generic crate to build (`osrf-profile-<app>-app`). Required. |
| `board` | `t114` | Selects the rustc target via the board crate. Required. |
| `role` | `tx` \| `rx` | Required. |
| `name` | string | Operator-set unit label shown in the Idle top bar in place of the generic `OpenStageRF TX/RX` banner — handy for telling units apart at a venue. Truncated to 24 chars. Empty = generic banner. Will become BLE-settable. Default empty. |
| `tx_source` | `uart` \| `scenario` | TX only; `uart` = DIN MIDI, `scenario` = synthetic bench source. Default `uart`. |
| `diversity` | `true` \| `false` | RX only; dual-SPI receive diversity (radio0 + radio1 on SPI3). Default `false`. |
| `pinmap` | `breadboard` \| `protoboard` | Teensy 4.x pack only: which pin map the pack uses (`profiles/teensy41_audio_app/src/pinmap.rs`, one module per map; the file says which pins may move and how to add a map). `breadboard` is the bench pack's wiring; `protoboard` is the perfboard prototype's (OpenStageRF-Hardware `proto/`, `teensy41_pack_si4463_div_tlv_proto`). An unknown name, or `pinmap` on a rack profile, fails the build. Default `breadboard`. |
| `volume_pot` | bool | Teensy 4.x pack with `[audio] output = "tlv320dac3100"` only: a volume pot's wiper on the pin map's `Vol` pin (ADC1) sets the headphone analog volume (taper, smoothing and hysteresis in `drivers/audio/tlv320dac3100/src/pot.rs`, the reading task `pack::pot_task`). `OSRF_PACK_VOLPOT=0` at build leaves the pot unread. Anywhere else it fails the build. Default `false`. |
| `band_plans` | list of plan ids | Band plans this build offers in the Band Plan menu, by `band_plans/<id>.toml` stem. A trailing `*` is a prefix glob. Order is preserved; first entry is the boot default. Default `["ism915"]`. |
| `power_policy` | `battery` \| `wired` | `battery` = handheld, explicit user on/off; `wired` = permanent-install, auto-soft-off ~10 s after USB power is lost. Default `battery`. |
| `battery` | `lipo` \| `nimh` \| `regulated` | Battery chemistry / gauge model. `nimh` reads `battery_cells` (default 3); `regulated` reads `battery_shutdown_mv` / `battery_low_mv` (defaults 3000 / 3100). Default `lipo`. |
| `keys` | path | AEAD key file, relative to repo root (gitignored). Default `osrf-keys.toml`. |

## Audio profiles (`app = "pico2_audio"`)

The same pipeline builds the audio units: `cargo xtask run pico2_rack` bakes
`configs/pico2_rack.toml` into `profiles/pico2_audio_app` (`pico2_rack_si4463`
and `pico2_pack_si4463` are the same units on the Si4463 in direct mode).  Its `build.rs`
validates the profile against the real tables in `core/link_mode` and
`core/audio` (a mode that does not exist, a layout the block descriptor cannot
name, a mode that does not fit the layout on the carrier, a wrong label count,
a `mix` outside the layout) and generates `ROLE` / `FREQUENCY_HZ` / `LINK` /
`KEYS`.  `app`, `board`, `name` and `keys` are as above.

| Key | Values | Notes |
|-----|--------|-------|
| `role` | `iem_tx` \| `iem_rx` | Rack or pack. Required. (`mic_tx` / `mic_rx` are reserved.) |
| `link_modes` | list of `standard` \| `low_latency` \| `direct` \| `range` \| `clear` | Modes the rack offers in its Link mode menu, in order; first entry is the boot default. A pack assumes the first entry until the rack's beacon says otherwise. Default `["standard"]`. |
| `phy` | `sx126x` \| `si446x_stream` | The radio: the SX1262 on SPI0 with packet frames (bench), or the Si4463 in direct mode (the product path: continuous bitstream through PIO1, `core/stream` framing). Default `sx126x`. |
| `frequency_khz` | integer | Carrier. Default `915000`. On `si446x_stream` the whole carrier must sit at or above 470.000 MHz, edges included (build error otherwise): 470.650 MHz is the lowest centre the build accepts for the ~1.3 MHz dual carrier, 470.450 for narrow (the channel-plan tables start higher, at 470.750, with their -40 dB skirt plus 100 kHz margin); the bench configs use `471552`. On a rack with `ui = "rack"` it is the frequency with no channel-plan pick. |
| `rate_match` | `true` \| `false` | Follow the other end's clock in software (`core/audio::rate`): the rack's capture task is drained through a rate matcher into the router, the pack resamples decoded audio to its DAC clock, both at ~250 µs of added latency and a few ppm of tracking. `true` on every bench board (the shield's codec runs on the Pico's clock, the Si4463 on its own crystal, so without it the pack skips a block every few seconds and the rack overruns); `false` on a unit whose converter and radio share one clock (§3.9 / §4.6 of the plan). Default `true`. |
| `band_plans` | list of plan ids | The Channel / Band Plan / Scan menus' plans, by `band_plans/<id>.toml` stem (trailing `*` globs, as on the T114); first entry is the boot plan. The boot channel is the one whose frequency equals `frequency_khz` if the plan has it, else the plan's first; the saved channel and plan override both. Channel changes retune the unit's own radio(s) only — packs do not follow a rack yet. **Scan** sweeps the plan on the unit's receiver and shows RSSI per channel; a rack stops transmitting while its Scan screen is open. Default `["band470"]` on `si446x_stream`, `["ism915"]` on `sx126x`. **A rack with `ui = "rack"` on `si446x_stream` does not use band plans:** its Channel menu lists the groups and channels of the carrier's channel-plan table (`channel_plans/pico2_bench/us_part15/si4463_dual_gapless.toml`, or `si4463_narrow.toml` for `carrier_mode = "narrow"`: the bench Pico 2 rig's tables, which keep its own clock harmonics out; `docs/rf/channel_plan.md` §5.1, §6), the operator's pick is saved, and Scan sweeps the shown group's channels. A pack keeps these band-plan menus and only names its frequency from the table (Audio Stats). |
| `ui` | `none` \| `pack` \| `rack` | `pack` runs the live pack UI on the 2.0" panel and joystick (`boards/pico2::resources_pack`, or the diversity pack's shared-bus display): the Idle screen shows the rack's key state, mix labels, RSSI per branch and concealment from the audio task's once-a-second snapshot, and the mix / listen / volume menus act on the running decoder (`osrf_app_audio_link::PackLink`). `rack` runs the rack UI on the same panel (`pico2_rack_ui`): the Idle screen with one strip per enabled mix (label, source in words, horizontal meter; up to eight, all on one view of the 320x240 panel, paged with Up / Down on a panel too short for them), the **Sources** picker (a grid of input channels grouped by slot with live meters, pairs for a stereo mix, single channels for mono or a split route, `osrf_ui::rack`) and the link mode menu, both acting on the running pump (`osrf_app_audio_link::RackLink`). `tools/ui_preview` renders every screen to PNG. Needs `phy = "si446x_stream"` and the matching role. Settings start from the profile and then from flash (`core/persist` in `boards/pico2::storage::SETTINGS_RANGE`, the top 8 KB of the 4 MB flash): mix, listen, volume, link mode and routes survive a reboot on both units. Default `none`. |
| `diversity` | `true` \| `false` | `true` builds the two-radio pack (`boards/pico2::resources_diversity_pack`: both Si4463s and the display on one SPI bus, two direct-mode receive ports, joystick); needs `phy = "si446x_stream"` and `role = "iem_rx"`. Default `false`. |
| `[audio] mixes` | `["stereo", "stereo"]` \| `["mono", "mono", "mono", "mono"]` \| `["stereo"]` \| `["mono"]` | The carrier layout, one entry per mix. Rack: what it sends (`routes` says which inputs feed each mix). Pack: what it assumes until the beacon arrives, then it rebuilds for the rack's plan (`pico2_rack_quad` is the four-mono-mix rack; any pack follows it). Default `["mono"]`. |
| `[audio] labels` | list of strings | Rack: one name per mix, sent in the labels block and shown on packs; the boot names (`RackCommand::Label` renames a mix while the rack runs: the hook for the control API's `/mixes/{m}/name`, which no rack serves over a network yet; the Teensy rack takes it as a line on its USB log port, `docs/control/API.md` §1.8.1; a reboot starts from these again). Each follows the mix-name rule the API uses (`osrf_link_mode::label`): spaces around it trimmed, then 1 to 8 characters, each a letter `A`-`Z` or `a`-`z` (both cases), a digit `0`-`9`, space or `-` (no `_` or other punctuation; 6 bits each on air); anything else stops the build. In band the labels block carries one name per mix of the layout (up to 8) and repeats every 0.2-0.6 s (`osrf_audio::control::labels_bits`). Default `Mix 1`, `Mix 2`, … |
| `[audio] mix` | integer | Pack: which mix of the layout to decode. Default `0`. |
| `[audio] listen` | `stereo` \| `left` \| `right` \| `sum` \| `mono` | Pack: how to hear a stereo mix; a mono mix always plays mono. Default `stereo`. |
| `[audio] input` | `i2s` \| `tone` \| `pcm1863` | Rack: the capture the box has, which fixes how many input channels `routes` may name. `i2s` is the board's one stereo codec (channels 0 and 1). `tone` (Teensy rack) is four generated test tones, no codec. `pcm1863` (Teensy rack) is a HiFiBerry Studio ADC (a PCM1863 at I2C 0x4A, channels 0 and 1): the rack is its I2S master on BCK and LRCK only, with no MCLK, and the ADC's PLL runs from BCK. More captures (a TDM ADC, an Ultranet receiver, several boards combined) join here as the board crate grows them. Default `i2s`. |
| `[audio] routes` | list, one entry per mix: `[l, r]`, `[ch]` or `"none"` | Rack: which input channels feed each mix at boot. `[l, r]` on a stereo mix; `[ch]` on a mono mix, or on a stereo mix to hear one channel on both ears; `"none"` for silence. Channels count from 0 across every capture. Default: walk the inputs in order, a stereo mix taking two and a mono mix one, wrapping round when they run out — so the bench board's one stereo input feeds every mix and a four-input board feeds two stereo mixes as two pairs (`osrf_audio::input::default_routes`). The rack UI will change routes at run time; this key is the boot value. |
| `[audio] carrier_mode` | `dual_gapless` \| `narrow` | `si446x_stream` only: `dual_gapless`, the dual carrier (996 kb/s, two stereo or four mono mixes, ~1.3 MHz) received raw at exactly 3000 periods a second with the beacon and labels in band on one control bit of every block; or `narrow` (660 kb/s, one stereo mix, ~0.9 MHz; must be paired with a one-mix layout; bench only: it still gives periods to control). Chip setup `Setup::DUAL_470_GAPLESS` / `NARROW_470` with `frequency_khz` applied (`osrf_link_mode::carrier`). `dual` and `dual_raw`, which sent control blocks in place of audio blocks, were retired 2026-10-16: a profile naming either stops the build with a message pointing at `dual_gapless`. Default `dual_gapless`. |

The key file (`keys`) is the one the MIDI profiles use: every key table is baked
into the pack's key store, the rack transmits with the `active` key (else the
first) and salts its keystream with `device_id`.  The key is the rack's: a rack of
two carriers runs both on it, each carrier with a salt of its own (2026-10-16,
`docs/control/API.md` §1.3), and a pack is held to the one transmitter (key and
salt) it keyed to.  No key file bakes a test key
and warns.

`band_plans` examples:
- 902–928 MHz: `["ism915", "sennheiser", "shure", "dense_lo", "dense_mid", "dense_hi", "wide"]`
- 470–514 MHz: `["band470", "shure_g58_*", "senn_a1_*"]`

Band plan definitions live in [`band_plans/`](../band_plans/) (one `.toml` per plan: `label` + `channels_khz`). Add a plan = drop a file there; reference it by filename here. Adding a profile = drop a `.toml` in `configs/`. No new crate, no workspace edits.
