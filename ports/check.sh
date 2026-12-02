#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-or-later
# Checks the channel-plan engine's ports against the Rust reference (ports/README.md):
#   1. the committed vectors (core/chanplan/vectors/) are what `cargo chanplan vectors` makes;
#   2. the TypeScript port passes every vector;
#   3. the Python port passes every vector.
# Stops at the first failure.  Nothing is published or pushed.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
host="$(rustc -vV | sed -n 's/^host: //p')"

echo "== Rust: vectors are current (target $host)"
(cd "$root" && cargo test --quiet --target "$host" -p osrf-chanplan-tool vectors::)

echo "== TypeScript: ports/chanplan-ts"
cd "$root/ports/chanplan-ts"
if [ ! -d node_modules ]; then
  npm ci --no-audit --no-fund
fi
npm test --silent

echo "== Python: ports/chanplan-py"
cd "$root/ports/chanplan-py"
"${PYTHON:-python3}" -m unittest discover -s tests

echo "== all ports match the reference"
