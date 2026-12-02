#!/bin/sh
# SPDX-License-Identifier: AGPL-3.0-or-later
# Build/conversion only. Never enumerate, open, reset or flash a board.
set -eu
if [ "$#" -gt 1 ]; then printf 'Usage: sh tools/build_pico_panel.sh [pico|pico2]\n' >&2; exit 2; fi
root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$root"
board=${1:-pico}
case "$board" in
  pico) target=thumbv6m-none-eabi; family=RP2040
    cargo build --release --offline --target "$target" -p osrf-profile-pico-panel -p osrf-profile-pico-panel-loader ;;
  pico2) target=thumbv8m.main-none-eabihf; family=RP2350_ARM_S
    cargo build --release --offline --target "$target" -p osrf-profile-pico-panel -p osrf-profile-pico-panel-loader --no-default-features --features rp2350 ;;
  *) printf 'Usage: sh tools/build_pico_panel.sh [pico|pico2]\n' >&2; exit 2 ;;
esac
out="$root/target/pico-panel/$board"
mkdir -p "$out"
rust-objcopy -O binary "$root/target/$target/release/pico_panel" "$out/panel.bin"
rust-objcopy -O binary "$root/target/$target/release/pico_panel_loader" "$out/loader.bin"
cp "$root/target/$target/release/pico_panel" "$out/panel.elf"
cp "$root/target/$target/release/pico_panel_loader" "$out/loader.elf"
python3 tools/package_pico_panel.py --board "$board" --app "$out/panel.bin" --loader "$out/loader.bin" --out "$out"
python3 tools/uf2conv.py -c -b 0x10000000 -f "$family" -o "$out/panel.uf2" "$out/initial.bin"
printf 'Built, not flashed: %s (initial USB); %s (future I2C updates)\n' "$out/panel.uf2" "$out/panel.osp"
