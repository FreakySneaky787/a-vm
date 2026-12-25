# SPDX-License-Identifier: Apache-2.0
#
# A-VM template build from a template (ADR-0038): makes the guest forget the
# build, so that every VM of the new template starts with an identity of its
# own. avmd runs it as root over SSH after the setup script:
#   sh -c <this text> avm-seal <marker> <account> <key type and body>
# It prints the marker once all of it worked and turns the guest off, because
# nobody can log in any more; without the marker there is no template.
# What the setup script left in the account's home stays.
set -eu
marker=$1
account=$2
key=$3

# Without cloud-init, the VMs of the template would get neither host keys nor
# a key for A-VM. Checked before anything changes.
if [ -e /etc/cloud/cloud-init.disabled ] ||
    cloud-init status 2>/dev/null | grep -q '^status: disabled'; then
    echo "cloud-init is turned off in this system, and VMs of the template" \
        "need it for their keys; turn it on again" >&2
    exit 1
fi

home=$(getent passwd "$account" | cut -d: -f6)
for file in "$home/.ssh/authorized_keys" /root/.ssh/authorized_keys; do
    [ -f "$file" ] || continue
    # Only the build's own key: the script may have added others.
    kept=$(grep -vF -e "$key" "$file" || true)
    printf '%s\n' "$kept" > "$file"
done
# No password, not even a locked one: a VM's login is set per VM.
usermod -p '!' "$account"
# The backup that usermod makes holds the password that was just taken out.
rm -f /etc/shadow-
rm -f /etc/ssh/ssh_host_*_key /etc/ssh/ssh_host_*_key.pub
# Stopped first: a running one writes the file again at the power-off.
systemctl stop systemd-random-seed.service 2>/dev/null || true
rm -f /var/lib/systemd/random-seed
cloud-init clean --logs
# Empty, so that every VM gets an id of its own. `cloud-init clean
# --machine-id` would write "uninitialized", which is a first start to
# systemd: it may turn services on again that the setup script turned off.
: > /etc/machine-id
if [ -f /var/lib/dbus/machine-id ] && [ ! -L /var/lib/dbus/machine-id ]; then
    rm -f /var/lib/dbus/machine-id
fi
sync
printf '%s\n' "$marker"
# The marker has to reach the host before the network goes.
sleep 1
systemctl poweroff --no-block || poweroff
