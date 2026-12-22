#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
#
# Downloads the pinned Win32-OpenSSH MSI described in poc/openssh-windows.json
# and verifies the SHA-256 that GitHub publishes for it. avmd puts it on the
# setup volume of Windows template builds, so Windows guests get their SSH
# server offline instead of from Windows Update (ADR-0020). Win32-OpenSSH is
# not part of A-VM and not bundled; avmd verifies the file again before use.
#
# Target (same default as avmd):
#   ${AVM_GUEST_TOOLS_DIR}, else
#   Linux:   ${XDG_CACHE_HOME:-$HOME/.cache}/a-vm/guest-tools
#   Windows: %LOCALAPPDATA%\a-vm\guest-tools  (Git Bash)
# Requires: curl, sha256sum.

set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
manifest="$repo_root/poc/openssh-windows.json"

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
    https://github.com/PowerShell/Win32-OpenSSH/releases/download/*) ;;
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
