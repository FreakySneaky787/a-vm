#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
#
# Sets up GitHub's self-hosted runner for A-VM on a Linux host (ADR-0030,
# docs/GITHUB_ACTIONS.md). The Linux counterpart of
# scripts/install-runner-windows.ps1. Run it yourself, as the account the
# runner will run as; it is not part of A-VM and nothing in A-VM runs it.
#
# Steps:
#   1. Refuse a public repository (ADR-0030 D2).
#   2. Download the pinned runner (https, github.com) and verify its SHA-256
#      against the value pinned here, which GitHub publishes in the release
#      notes. The runner later updates itself: that is GitHub's software,
#      outside A-VM's manifests.
#   3. Register it for the repository with labels self-hosted, Linux, X64
#      and a-vm. The registration token comes from `gh` and is never printed.
#   4. Give its jobs CI's own A-VM directories (D7) in the runner's .env:
#      AVM_DATA_DIR, AVM_RUNTIME_DIR, and AVM_CLI=<ci-root>/bin/avm (put avm
#      and avmd there), which A-VM's action uses.
#
# Usage (bash, with `gh` logged in):
#   scripts/install-runner-linux.sh --repo owner/name [--ci-root ~/a-vm-ci] [--name NAME]
# Then start it with <ci-root>/runner/run.sh (see the documentation for
# starting it at login).

set -euo pipefail

REPO=""
CI_ROOT="$HOME/a-vm-ci"
NAME="$(hostname -s | tr '[:upper:]' '[:lower:]')-linux"
VERSION="2.339.1"
SHA256="54f810059f43463d2caf9d57fec2fc04fab8f57fd207c6d77be57ff7f07ba11f"

die() { echo "error: $*" >&2; exit 1; }

while [ $# -gt 0 ]; do
    case "$1" in
        --repo) REPO="${2:-}"; shift 2 ;;
        --ci-root) CI_ROOT="${2:-}"; shift 2 ;;
        --name) NAME="${2:-}"; shift 2 ;;
        -h|--help) sed -n '2,25p' "$0"; exit 0 ;;
        *) die "unknown argument '$1' (see --help)" ;;
    esac
done

[[ "$REPO" =~ ^[A-Za-z0-9-]+/[A-Za-z0-9._-]+$ ]] || die "--repo must be owner/name, got '$REPO'"
[[ "$NAME" =~ ^[A-Za-z0-9._-]+$ ]] || die "--name may hold only letters, digits, '.', '_' and '-', got '$NAME'"
[ -n "$CI_ROOT" ] || die "--ci-root must not be empty"
command -v gh >/dev/null || die "gh (GitHub CLI) is not on PATH"
[ "$(uname -m)" = x86_64 ] || die "this script installs the x64 runner; this host is $(uname -m)"
for tool in curl sha256sum tar python3; do
    command -v "$tool" >/dev/null || die "$tool is not on PATH"
done

# 1. Private repositories only.
private="$(gh repo view "$REPO" --json isPrivate --jq .isPrivate)" \
    || die "cannot read repository $REPO with gh"
if [ "$private" != true ]; then
    die "$REPO is public. A-VM's runner is for private repositories only: a workflow's steps run on this host (docs/GITHUB_ACTIONS.md)."
fi

CI_ROOT="$(mkdir -p "$CI_ROOT" && cd "$CI_ROOT" && pwd)"
runner_dir="$CI_ROOT/runner"
data_dir="$CI_ROOT/data"
bin_dir="$CI_ROOT/bin"
# Short: AF_UNIX socket paths below it are limited to 100 bytes. The runner
# runs as this account, so its XDG_RUNTIME_DIR is the same as here.
runtime_dir="${XDG_RUNTIME_DIR:-/tmp}/avm-ci"
mkdir -p "$runner_dir" "$data_dir" "$bin_dir"

if [ -f "$runner_dir/.runner" ]; then
    echo "A runner is already configured in $runner_dir; only its environment is updated."
else
    # 2. Download and verify.
    archive="actions-runner-linux-x64-$VERSION.tar.gz"
    url="https://github.com/actions/runner/releases/download/v$VERSION/$archive"
    tmp="$(mktemp -d "$CI_ROOT/.runner-download.XXXXXX")"
    trap 'rm -rf "$tmp"' EXIT
    echo "Downloading $url"
    curl --proto '=https' --tlsv1.2 -fsSL -o "$tmp/$archive" "$url"
    actual="$(sha256sum "$tmp/$archive" | cut -d' ' -f1)"
    if [ "$actual" != "$SHA256" ]; then
        die "SHA-256 mismatch for $archive: expected $SHA256, got $actual. Nothing was installed."
    fi
    echo "SHA-256 ok: $actual"
    tar -xzf "$tmp/$archive" -C "$runner_dir"
    rm -rf "$tmp"
    trap - EXIT

    # 3. Register. The token is short-lived and never shown.
    token="$(gh api -X POST "repos/$REPO/actions/runners/registration-token" --jq .token)" || token=""
    [ -n "$token" ] || die "cannot get a registration token with gh (repository admin rights needed)"
    (
        cd "$runner_dir"
        ./config.sh --unattended --url "https://github.com/$REPO" --token "$token" \
            --name "$NAME" --labels a-vm --work _work --replace
    ) || { token=""; die "config.sh failed"; }
    token=""
fi

# 4. CI's own A-VM directories for every job of this runner.
env_file="$runner_dir/.env"
new_env="$(mktemp "$runner_dir/.env.XXXXXX")"
if [ -f "$env_file" ]; then
    command grep -Ev '^(AVM_DATA_DIR|AVM_RUNTIME_DIR|AVM_CLI)=' "$env_file" >"$new_env" || true
fi
avm_cli="$bin_dir/avm"
printf 'AVM_DATA_DIR=%s\nAVM_RUNTIME_DIR=%s\nAVM_CLI=%s\n' "$data_dir" "$runtime_dir" "$avm_cli" >>"$new_env"
mv "$new_env" "$env_file"

echo
echo "Runner '$NAME' for $REPO is set up in $runner_dir."
echo "  AVM_DATA_DIR    = $data_dir"
echo "  AVM_RUNTIME_DIR = $runtime_dir"
echo "  AVM_CLI         = $avm_cli (put avm and avmd in $bin_dir)"
echo "Start it with: $runner_dir/run.sh"
