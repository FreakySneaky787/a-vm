#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
#
# Downloads the pinned noVNC release described in poc/novnc.json, verifies
# the SHA-512 that the npm registry publishes for it, and unpacks it for the
# A-VM console (ADR-0013). noVNC is MPL-2.0 (core) and MIT (pako); it is not
# part of A-VM and not bundled. avmd verifies the unpacked files against the
# digest pinned in avm-console before it serves them.
#
# Target (same default as avmd):
#   ${AVM_NOVNC_DIR}, else
#   Linux:   ${XDG_CACHE_HOME:-$HOME/.cache}/a-vm/novnc/<version>
#   Windows: %LOCALAPPDATA%\a-vm\novnc\<version>  (Git Bash)
# Requires: curl, sha512sum, tar.

set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
manifest="$repo_root/poc/novnc.json"

field() {
    # The manifest is flat with plain string values (no escapes).
    local value
    value="$(sed -n "s/^[[:space:]]*\"$1\":[[:space:]]*\"\\([^\"\\\\]*\\)\".*/\\1/p" "$manifest")"
    if [[ -z "$value" ]]; then
        echo "manifest field '$1' missing or unreadable" >&2
        exit 1
    fi
    printf '%s\n' "$value"
}

version="$(field version)"
url="$(field url)"
sha512="$(field sha512)"

case "$url" in
    https://registry.npmjs.org/@novnc/novnc/-/*) ;;
    *) echo "refusing to download from unapproved source: $url" >&2; exit 1 ;;
esac

if [[ -n "${AVM_NOVNC_DIR:-}" ]]; then
    target="$AVM_NOVNC_DIR"
elif [[ -n "${LOCALAPPDATA:-}" ]] && command -v cygpath >/dev/null; then
    target="$(cygpath -u "$LOCALAPPDATA")/a-vm/novnc/$version"
else
    target="${XDG_CACHE_HOME:-$HOME/.cache}/a-vm/novnc/$version"
fi

if [[ -f "$target/core/rfb.js" ]]; then
    echo "already present: $target (avmd verifies it before use)"
    exit 0
fi

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
echo "downloading $url"
curl --fail --location --proto '=https' --tlsv1.2 --output "$work/novnc.tgz" "$url"
if ! echo "$sha512  $work/novnc.tgz" | sha512sum --check --status; then
    echo "checksum mismatch for noVNC $version; download discarded" >&2
    exit 1
fi

mkdir -p "$work/x"
tar -xzf "$work/novnc.tgz" -C "$work/x"
if [[ ! -f "$work/x/package/core/rfb.js" ]]; then
    echo "unexpected package layout; nothing installed" >&2
    exit 1
fi
mkdir -p "$(dirname "$target")"
rm -rf "$target.part"
mv "$work/x/package" "$target.part"
mv "$target.part" "$target"
echo "installed noVNC $version: $target"
