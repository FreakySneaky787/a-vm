#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
#
# A-VM Linux template build: installs the QEMU Guest Agent (ADR-0020).
# cloud-init runs it as root from the build seed, before the disk is sealed.
#
# Usage: agent.sh <marker> <pinned|-> <online|offline> <timeout seconds>
#
#   pinned   the pinned package is on the seed volume (label cidata) as
#            qga.deb; it is installed first, without network access
#   online   if that is missing or does not install, the guest's package
#            manager may try its mirrors, for at most <timeout seconds>
#
# Prints "<marker>-agent-pinned", "<marker>-agent-package_manager" or
# "<marker>-agent-none" to the serial port. The host reads that line; an
# agent that did not install is not an error here, the template is then
# built without one and its VMs are checked for readiness over SSH alone.
# Every argument comes from validated values (avm_guest::cloudinit).

set -u

marker=$1
pinned=$2
network=$3
limit=$4
how=none

say() {
    echo "avm-build: $*" > /dev/ttyS0
}

has_agent() {
    command -v qemu-ga > /dev/null 2>&1
}

if has_agent; then
    # Some images ship it; nothing to install, and nothing to purge below.
    say "the image already has the guest agent"
    how=package_manager
elif [ "$pinned" = pinned ]; then
    dir=$(mktemp -d)
    if mount -t vfat -o ro /dev/disk/by-label/cidata "$dir"; then
        cp "$dir/qga.deb" /tmp/avm-qga.deb
        umount "$dir"
    fi
    rmdir "$dir"
    if [ -f /tmp/avm-qga.deb ] && command -v dpkg > /dev/null 2>&1; then
        # Its dependencies must already be in the image: dpkg fetches nothing.
        if dpkg -i /tmp/avm-qga.deb > /dev/ttyS0 2>&1 && has_agent; then
            how=pinned
        else
            say "the pinned guest agent package does not fit this image"
            dpkg --purge qemu-guest-agent > /dev/null 2>&1
        fi
    else
        say "the pinned guest agent package could not be read"
    fi
    rm -f /tmp/avm-qga.deb
fi

if [ "$how" = none ] && [ "$network" = online ]; then
    if command -v apt-get > /dev/null 2>&1; then
        timeout "$limit" sh -c 'apt-get update &&
            DEBIAN_FRONTEND=noninteractive apt-get install -y qemu-guest-agent' \
            > /dev/ttyS0 2>&1
    elif command -v dnf > /dev/null 2>&1; then
        timeout "$limit" dnf install -y qemu-guest-agent > /dev/ttyS0 2>&1
    else
        say "no supported package manager (apt-get, dnf)"
    fi
    if has_agent; then
        how=package_manager
    else
        say "the package manager did not install the guest agent"
    fi
fi

# On a line of its own: the getty's login prompt has no line end, and the
# host reads whole lines only.
printf '\n%s\n' "$marker-agent-$how" > /dev/ttyS0
