#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
#
# Downloads the pinned POC test image described in poc/test-image.json into
# the A-VM image cache and verifies its SHA-512 checksum.
#
# Cache:
#   Linux:   ${AVM_IMAGE_CACHE:-${XDG_CACHE_HOME:-$HOME/.cache}/a-vm/images}
#   Windows: ${AVM_IMAGE_CACHE:-%LOCALAPPDATA%\a-vm\images}  (Git Bash)
# Requires: curl, sha512sum; python3 if available, else sed (JSON manifest).

set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
manifest="$repo_root/poc/test-image.json"
if [[ -n "${AVM_IMAGE_CACHE:-}" ]]; then
    cache="$AVM_IMAGE_CACHE"
elif [[ -n "${LOCALAPPDATA:-}" ]] && command -v cygpath >/dev/null; then
    cache="$(cygpath -u "$LOCALAPPDATA")/a-vm/images"
else
    cache="${XDG_CACHE_HOME:-$HOME/.cache}/a-vm/images"
fi

field() {
    local value
    if command -v python3 >/dev/null && python3 -c 'pass' 2>/dev/null; then
        value="$(python3 -I -c 'import json,sys; print(json.load(open(sys.argv[1]))[sys.argv[2]])' "$manifest" "$1")"
    else
        # The manifest is flat with plain string values (no escapes).
        value="$(sed -n "s/^[[:space:]]*\"$1\":[[:space:]]*\"\\([^\"\\\\]*\\)\".*/\\1/p" "$manifest")"
    fi
    if [[ -z "$value" ]]; then
        echo "manifest field '$1' missing or unreadable" >&2
        exit 1
    fi
    printf '%s\n' "$value"
}

file_name="$(field file_name)"
url="$(field url)"
sha512="$(field sha512)"

case "$url" in
    https://cloud.debian.org/*) ;;
    *) echo "refusing to download from unapproved source: $url" >&2; exit 1 ;;
esac

mkdir -p "$cache"
target="$cache/$file_name"

verify() {
    echo "$sha512  $1" | sha512sum --check --status
}

if [[ -f "$target" ]] && verify "$target"; then
    echo "already present and verified: $target"
    exit 0
fi

partial="$target.part"
echo "downloading $url"
curl --fail --location --proto '=https' --tlsv1.2 --output "$partial" "$url"

if ! verify "$partial"; then
    rm -f "$partial"
    echo "checksum mismatch for $file_name; download discarded" >&2
    exit 1
fi

mv "$partial" "$target"
chmod a-w "$target"
echo "verified: $target"
