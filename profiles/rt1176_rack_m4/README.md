# VisionCB rack M4 control image

Built automatically by `../rt1176_rack_app/build.rs` with that image's generated
configuration. Do not build or install it independently: the M7 embeds it,
copies it to M4 code TCM and starts it after preparing clocks and I²C pads.

The M4 owns LPI2C1 (ADC 0x4A and Pico 0x42), ADC startup, semantic panel sessions,
layout catalogs, observed-state presentation and command forwarding. The Pico
continues to own graphics/navigation. The M7 owns capture, audio/radio, command
validation/application and clock/power setup. USB recovery/logging remains on M7
for now; this is not the older M4 USB updater.

`osrf-rt1176-ipc::control` contains bounded SPSC rings in uncached shared OCRAM.
Their producers/consumers are fixed: M7→M4 observations, M4→M7 requests. The wire
codec carries explicit bytes/versioning, not Rust pointers or shared locks. Full
queues never block M7. Only fresh M7 observations refresh the panel; forwarding
a request does not make it applied. The M7 validates layout revisions against
its authoritative state. Settings remain RAM-only on this carrier.

M4 code/data/stack use its own TCM. It reads the already-running GPT1 counter,
never reconfigures clocks, and cooperatively polls the panel future with a 1 ms
quiet interval. Bus operations have deadlines. Its logger is silent so its defmt
IDs cannot contaminate the M7 USB stream. Shared status reports ready=1 (running),
3 (panic), 4 (protocol mismatch); ADC=1 (running), 2 (startup unavailable).
A blocked/failed M4 cannot make the M7 wait for I²C or an IPC queue.

With the M7's `http-api` feature (off by default) the M4 also runs Ethernet (`src/net`): the
ENET_1G MAC and the VisionCB's KSZ9031RN at 100 Mb/s, smoltcp with DHCP (or the build-time
`OSRF_RACK_NET_STATIC`), ICMP echo, status in the shared block's `net` fields for the M7's
`net:` log line. The M7 sets its clocks, pads and PHY reset first. That code and the DMA rings
live in the M4's OCRAM slice (memory.x); the M7 copies the OCRAM part with the TCM image.
Each pass does at most four received frames, one egress pass and, every 500 ms, an MDIO link
check. Bench results: `docs/control/VISIONCB_HTTP_API.md` §7.1.

Host verification:

```sh
cargo test --offline --target aarch64-apple-darwin \
  -p osrf-rt1176-ipc -p osrf-app-audio-link
```

With the M7's `fw-update` feature the M4 also runs Pico panel update jobs the M7 posts
(`src/pico_update.rs`, ipc `panel`; not yet run on hardware):
[VISIONCB_FIRMWARE_UPDATER.md](../../docs/VISIONCB_FIRMWARE_UPDATER.md).

See the M7 profile README for hardware acceptance and remaining integration work.
