#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
#
# Downloads the pinned Debian live ISO described in poc/debian-live.json,
# the real fixture of ISO templates with a serial console login (ADR-0034,
# slice 2; crates/avmd/tests/live_iso_debian.rs). It fetches SHA512SUMS and
# its signature, checks the signature with the pinned Debian CD signing key
# (in a scratch keyring), and checks that the ISO's SHA-512 is the pinned one.
# The ISO is about 2 GB and not part of A-VM.
#
# Target: the directory given as the first argument, else
#   Linux:   ${XDG_CACHE_HOME:-$HOME/.cache}/a-vm/images/debian-live
#   Windows: %LOCALAPPDATA%\a-vm\images\debian-live  (Git Bash)
# Requires: curl, gpg, sha512sum.

set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
manifest="$repo_root/poc/debian-live.json"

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
sha512="$(field sha512)"
fpr="$(field signing_key)"

case "$url" in
    https://cdimage.debian.org/debian-cd/*/) ;;
    *) echo "refusing to download from unapproved source: $url" >&2; exit 1 ;;
esac
case "$file" in
    */* | *\\* | "" ) echo "invalid file name: $file" >&2; exit 1 ;;
esac
case "$fpr" in
    *[!0-9A-F]* | "" ) echo "invalid key fingerprint: $fpr" >&2; exit 1 ;;
esac

if [[ $# -ge 1 ]]; then
    target="$1"
elif [[ -n "${LOCALAPPDATA:-}" ]] && command -v cygpath >/dev/null; then
    target="$(cygpath -u "$LOCALAPPDATA")/a-vm/images/debian-live"
else
    target="${XDG_CACHE_HOME:-$HOME/.cache}/a-vm/images/debian-live"
fi

if [[ -f "$target/$file" ]] && echo "$sha512  $target/$file" | sha512sum --check --status; then
    echo "already present: $target/$file"
    exit 0
fi

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
fetch() {
    curl --fail --location --proto '=https' --tlsv1.2 --output "$2" "$1"
}

echo "fetching the Debian CD signing key $fpr"
fetch "https://keyring.debian.org/pks/lookup?op=get&search=0x$fpr" "$work/key.html"
# The key server wraps the key in HTML: keep the armored block.
sed -n '/-----BEGIN PGP PUBLIC KEY BLOCK-----/,/-----END PGP PUBLIC KEY BLOCK-----/p' \
    "$work/key.html" > "$work/key.asc"
mkdir "$work/gnupg"
# Git Bash cannot always set modes; gpg only warns then.
chmod 700 "$work/gnupg" 2>/dev/null || true
gnupghome="$work/gnupg"
if command -v cygpath >/dev/null; then
    # MSYS gpg needs a POSIX path.
    gnupghome="$(cygpath -u "$gnupghome")"
fi
export GNUPGHOME="$gnupghome"
gpg --batch --quiet --import "$work/key.asc"
if ! gpg --batch --with-colons --fingerprint | grep -q "^fpr:::::::::$fpr:"; then
    echo "the key server did not give key $fpr" >&2
    exit 1
fi

echo "fetching SHA512SUMS and its signature"
fetch "${url}SHA512SUMS" "$work/SHA512SUMS"
fetch "${url}SHA512SUMS.sign" "$work/SHA512SUMS.sign"
if ! gpg --batch --status-fd 1 --verify "$work/SHA512SUMS.sign" "$work/SHA512SUMS" 2>/dev/null \
        | grep -q "^\[GNUPG:\] VALIDSIG $fpr "; then
    echo "SHA512SUMS is not signed by $fpr; download discarded" >&2
    exit 1
fi
if ! grep -q "^$sha512  $file\$" "$work/SHA512SUMS"; then
    echo "SHA512SUMS does not list the pinned SHA-512 of $file" >&2
    exit 1
fi

mkdir -p "$target"
echo "downloading ${url}$file (about 2 GB)"
fetch "${url}$file" "$target/$file.part"
if ! echo "$sha512  $target/$file.part" | sha512sum --check --status; then
    rm -f "$target/$file.part"
    echo "checksum mismatch for $file; download discarded" >&2
    exit 1
fi
mv "$target/$file.part" "$target/$file"
cp "$work/SHA512SUMS" "$work/SHA512SUMS.sign" "$target/"
echo "installed $file: $target/$file"
