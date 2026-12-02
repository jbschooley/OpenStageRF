#!/bin/sh
# Build the link block image for linkcount.py with the bench image's profile.
# Usage: sh tools/link_m7count/build.sh [m7|m33] [target-dir]   (prints the ELF's path)
#   m7:  thumbv7em-none-eabihf (RT1062 / RT1176), m33: thumbv8m.main-none-eabihf (RP2350)
set -e
D=$(cd "$(dirname "$0")" && pwd)
case "${1:-m7}" in
  m7)  TGT=thumbv7em-none-eabihf ;;
  m33) TGT=thumbv8m.main-none-eabihf ;;
  *)   echo "m7 or m33" >&2; exit 1 ;;
esac
T=${2:-$D/target}
cd "$D"
# RUSTFLAGS replaces the repository's per-target rustflags (defmt.x is not linked here)
RUSTFLAGS="-C link-arg=-T$D/link.ld -C link-arg=--gc-sections" CARGO_TARGET_DIR="$T" \
  cargo build -q --release --target $TGT --bin linkcount
echo "$T/$TGT/release/linkcount"
