#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
#
# A-VM Linux template build: lets the screen of a UEFI VM show the console
# (ADR-0020, amendment of 2026-12-20). cloud-init runs it as root from the
# build seed, before the disk is sealed.
#
# Debian's cloud images run GRUB with "terminal_output gfxterm" and every
# video driver. Under OVMF, GRUB's video_bochs driver then sets the VGA card
# to a mode the firmware's GOP does not know. Linux's efifb takes the GOP's
# mode and draws where the card shows nothing: the screen stays black. On
# the firmware console GRUB leaves the card in the GOP's mode.
#
# A GRUB that does not draw with gfxterm is left as it is. The script never
# fails the build: a template works without a screen, and the serial line
# says what happened.

set -u

say() {
    echo "avm-build: $*" > /dev/ttyS0
}

uses_gfxterm() {
    grep -q '^terminal_output .*gfxterm' "$cfg"
}

cfg=/boot/grub/grub.cfg
if [ ! -f "$cfg" ] || ! uses_gfxterm; then
    exit 0
fi
if [ ! -d /etc/default/grub.d ] || ! command -v update-grub > /dev/null 2>&1; then
    say "GRUB draws with gfxterm here; the screen of a UEFI VM may stay black"
    exit 0
fi

# The output terminals as the image configures them, gfxterm replaced by
# the firmware console. The image's own files are read as update-grub reads
# them, in a subshell.
outputs=$(
    set +u
    . /etc/default/grub
    for f in /etc/default/grub.d/*.cfg; do
        [ -f "$f" ] && . "$f"
    done
    echo "${GRUB_TERMINAL_OUTPUT:-}"
)
new=""
for t in $outputs; do
    [ "$t" = gfxterm ] && t=console
    case " $new " in
        *" $t "*) ;;
        *) new="${new:+$new }$t" ;;
    esac
done
[ -n "$new" ] || new=console

drop=/etc/default/grub.d/90-avm-console.cfg
echo "GRUB_TERMINAL_OUTPUT=\"$new\"" > "$drop"
if update-grub > /dev/null 2>&1 && ! uses_gfxterm; then
    say "GRUB uses the firmware console ($new)"
else
    rm -f "$drop"
    update-grub > /dev/null 2>&1
    say "GRUB could not be moved off gfxterm; the screen of a UEFI VM may stay black"
fi
