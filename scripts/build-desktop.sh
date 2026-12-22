#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
#
# Builds the A-VM desktop application and the programs it ships with
# (PHASE5_PLAN.md D12, D12b): the frontend in desktop/ with npm, then the
# release binaries with cargo, copied into dist/a-vm/ - the directory
# layout of the alpha archives, which the end-to-end tests also use.
#
# noVNC (the console's VNC client, MPL-2.0, not A-VM's code) is copied
# unmodified, with its license, into dist/a-vm/novnc/<version>, where avmd
# finds it; scripts/fetch-novnc.sh fetches and checks the pinned release
# first if it is not there yet (PHASE5_PLAN.md D4).
#
# Needs Node 22 and npm, Rust, and on Linux WebKitGTK 4.1 (see docs/DESKTOP.md).
# Usage: scripts/build-desktop.sh

set -euo pipefail

repo="$(cd "$(dirname "$0")/.." && pwd)"
cd "$repo/desktop"
npm ci --ignore-scripts --no-fund
npm run build

cd "$repo"
cargo build --release -p avm-desktop -p avmd -p avm-cli -p avm-mcp

target="${CARGO_TARGET_DIR:-$repo/target}/release"
out="$repo/dist/a-vm"
rm -rf "$out"
mkdir -p "$out"
for bin in avm-desktop avmd avm avm-mcp; do
    cp "$target/$bin" "$out/"
done

"$repo/scripts/fetch-novnc.sh"
version="$(sed -n 's/^[[:space:]]*"version":[[:space:]]*"\([^"]*\)".*/\1/p' "$repo/poc/novnc.json")"
novnc="${AVM_NOVNC_DIR:-${XDG_CACHE_HOME:-$HOME/.cache}/a-vm/novnc/$version}"
mkdir -p "$out/novnc"
cp -R "$novnc" "$out/novnc/$version"
echo "$out"
