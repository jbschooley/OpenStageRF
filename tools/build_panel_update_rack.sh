#!/bin/sh
# SPDX-License-Identifier: AGPL-3.0-or-later
# Build only. Intentionally requires explicit profile/keys; no hardware opened.
set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$root"
: "${OSRF_PROFILE:?Set the rack OSRF_PROFILE}"
: "${OSRF_KEYS_FILE:?Set OSRF_KEYS_FILE without printing key contents}"
: "${OSRF_PANEL_PACKAGE:?Set OSRF_PANEL_PACKAGE to the panel.osp package}"
out=${1:-"$root/target/panel-update-rack"}
mkdir -p "$out"
# Freeze the normal restoration image from exactly this source/profile first.
# Match the installed ADC wiring; maintenance mode itself does not touch the ADC.
normal_features=pico-panel
if [ -n "${OSRF_RACK_EXTRA_FEATURES:-}" ]; then normal_features="$normal_features,$OSRF_RACK_EXTRA_FEATURES"; fi
cargo build --release --offline --target thumbv7em-none-eabihf -p osrf-profile-teensy41-audio-app --features "$normal_features"
cp target/thumbv7em-none-eabihf/release/audio_teensy "$out/normal.elf"
rust-objcopy -O ihex "$out/normal.elf" "$out/normal.hex"
cargo build --release --offline --target thumbv7em-none-eabihf -p osrf-profile-teensy41-audio-app --features panel-update
cp target/thumbv7em-none-eabihf/release/audio_teensy "$out/updater.elf"
rust-objcopy -O ihex "$out/updater.elf" "$out/updater.hex"
shasum -a 256 "$out/normal.elf" "$out/normal.hex" "$out/updater.elf" "$out/updater.hex" "$OSRF_PANEL_PACKAGE" > "$out/SHA256SUMS"
printf 'Built, not flashed: %s\n' "$out"
