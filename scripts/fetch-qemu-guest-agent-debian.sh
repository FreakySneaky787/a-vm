#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
#
# Downloads the pinned QEMU Guest Agent package for Debian 13 amd64 described
# in poc/qemu-guest-agent-debian.json and verifies the SHA-256 from Debian's
# Packages index. avmd puts it on the seed volume of Linux template builds, so
# Debian guests get their agent offline instead of from a package mirror
# (ADR-0020). The package is not part of A-VM and not bundled (GPL-2.0, part
# of QEMU); avmd verifies the file again before use.
#
# Target (same default as avmd):
#   ${AVM_GUEST_TOOLS_DIR}, else
#   Linux:   ${XDG_CACHE_HOME:-$HOME/.cache}/a-vm/guest-tools
#   Windows: %LOCALAPPDATA%\a-vm\guest-tools  (Git Bash)
# Requires: curl, sha256sum.

set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
manifest="$repo_root/poc/qemu-guest-agent-debian.json"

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

file="$(field file)"
url="$(field url)"
sha256="$(field sha256)"

case "$url" in
    https://snapshot.debian.org/file/*) ;;
    *) echo "refusing to download from unapproved source: $url" >&2; exit 1 ;;
esac
case "$file" in
    */* | *\\* | "" ) echo "invalid file name: $file" >&2; exit 1 ;;
esac

if [[ -n "${AVM_GUEST_TOOLS_DIR:-}" ]]; then
    target="$AVM_GUEST_TOOLS_DIR"
elif [[ -n "${LOCALAPPDATA:-}" ]] && command -v cygpath >/dev/null; then
    target="$(cygpath -u "$LOCALAPPDATA")/a-vm/guest-tools"
else
    target="${XDG_CACHE_HOME:-$HOME/.cache}/a-vm/guest-tools"
fi

if [[ -f "$target/$file" ]] && echo "$sha256  $target/$file" | sha256sum --check --status; then
    echo "already present: $target/$file"
    exit 0
fi

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
echo "downloading $url"
curl --fail --location --proto '=https' --tlsv1.2 --output "$work/$file" "$url"
if ! echo "$sha256  $work/$file" | sha256sum --check --status; then
    echo "checksum mismatch for $file; download discarded" >&2
    exit 1
fi
mkdir -p "$target"
mv "$work/$file" "$target/$file.part"
mv "$target/$file.part" "$target/$file"
echo "installed $file: $target/$file"
