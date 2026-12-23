#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
#
# Builds the Linux release archive (docs/ALPHA_PLAN.md, slice 3):
# dist/release/a-vm-<version>-linux-x86_64.tar.gz and its line in
# dist/release/SHA256SUMS. The archive holds dist/a-vm/ from
# scripts/build-desktop.sh plus LICENSE, NOTICE, THIRD_PARTY_NOTICES.md,
# THIRD_PARTY_LICENSES.txt and INSTALL.md, under a-vm-<version>/.
#
# Usage: scripts/package-release.sh

set -euo pipefail

repo="$(cd "$(dirname "$0")/.." && pwd)"
cd "$repo"

if [ -n "$(git status --porcelain)" ]; then
    echo "the working tree has changes; release archives are built from a clean commit" >&2
    exit 1
fi
version="$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)"
# The check reads the installed npm packages, which a fresh clone lacks.
(cd desktop && npm ci --ignore-scripts --no-fund)
python3 -I scripts/third_party.py check

# rustc writes source paths into the programs (panic messages). They get
# neutral prefixes, so the archive does not name the builder's home directory.
cargo_home="${CARGO_HOME:-$HOME/.cargo}"
sysroot="$(rustc --print sysroot)"
sep=$'\x1f'
export CARGO_ENCODED_RUSTFLAGS="--remap-path-prefix=$cargo_home=/cargo$sep--remap-path-prefix=$sysroot=/rust$sep--remap-path-prefix=$repo=/a-vm"
scripts/build-desktop.sh

name="a-vm-$version"
release="$repo/dist/release"
stage="$release/$name"
rm -rf "$stage"
mkdir -p "$stage"
cp -R dist/a-vm/. "$stage/"
cp LICENSE NOTICE THIRD_PARTY_NOTICES.md "$stage/"
cp docs/INSTALL.md "$stage/INSTALL.md"
novnc_version="$(sed -n 's/^[[:space:]]*"version":[[:space:]]*"\([^"]*\)".*/\1/p' poc/novnc.json)"
python3 -I scripts/third_party.py licenses "$stage/THIRD_PARTY_LICENSES.txt" "$stage/novnc/$novnc_version"
git rev-parse HEAD > "$stage/COMMIT"
python3 -I scripts/check_release.py "$stage" "$cargo_home" "$sysroot"

archive="$name-linux-x86_64.tar.gz"
tar -C "$release" --owner=0 --group=0 --numeric-owner --sort=name -czf "$release/$archive" "$name"
rm -rf "$stage"
(cd "$release" && sha256sum "$archive") > "$release/$archive.sha256"
cat "$release/$name"-*.sha256 > "$release/SHA256SUMS"
echo "$release/$archive"
cat "$release/$archive.sha256"
