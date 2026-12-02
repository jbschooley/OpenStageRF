#!/bin/sh
# Build the codec image for m7count.py with the bench image's profile.
# Usage: tools/codec_m7count/build.sh [target-dir] [m7|m33]   (prints the ELF's path)
#   m7:  thumbv7em-none-eabihf (RT1176 / RT1062), m33: thumbv8m.main-none-eabihf +dsp (RP2350;
#   without `ram-code`: the instruction count does not depend on where the code sits)
set -e
D=$(cd "$(dirname "$0")" && pwd)
T=${1:-$D/target}
case "${2:-m7}" in
  m7)  TGT=thumbv7em-none-eabihf; EXTRA= ;;
  m33) TGT=thumbv8m.main-none-eabihf; EXTRA="-C target-feature=+dsp" ;;
  *)   echo "m7 or m33" >&2; exit 1 ;;
esac
cd "$D"
# RUSTFLAGS replaces the repository's per-target rustflags (defmt.x is not linked here)
RUSTFLAGS="-C link-arg=-T$D/link.ld -C link-arg=--gc-sections $EXTRA" CARGO_TARGET_DIR="$T" \
  cargo build -q --release --target $TGT
echo "$T/$TGT/release/m7count"
