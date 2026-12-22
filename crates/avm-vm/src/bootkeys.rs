// SPDX-License-Identifier: Apache-2.0

//! Pressing Space while the firmware starts, for a Windows installation ISO
//! whose boot manager waits a few seconds for a key ("Press any key to boot
//! from CD or DVD"). The console connects too late for a person to press it,
//! because the firmware start alone can take over 20 s under WHPX. The
//! template build does the same (avm-controller `templates.rs`).
//!
//! OVMF logs which device it starts on the serial line. Pressing stops 10 s
//! after it starts a DVD, at once when it starts anything else (an installed
//! system on the disk), and after 60 s without either (at most 120 s).

use std::time::{Duration, Instant};

/// How long to press without a sign from the firmware.
pub const WINDOW: Duration = Duration::from_secs(60);
/// How long to go on after the DVD started.
pub const AFTER_DVD: Duration = Duration::from_secs(10);
/// The longest pressing ever lasts.
pub const MAX: Duration = Duration::from_secs(120);
/// How often a key is pressed.
pub const EVERY: Duration = Duration::from_millis(300);

/// What the firmware's serial output says so far.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Firmware {
    /// Nothing started yet.
    Waiting,
    /// OVMF started a DVD: the boot manager may be waiting for the key.
    Dvd,
    /// OVMF started another device: no key is needed.
    Other,
}

/// Reads OVMF's `BdsDxe: starting Boot…` lines.
pub fn firmware(serial: &str) -> Firmware {
    for line in serial.lines() {
        if line.contains("BdsDxe: starting Boot") {
            return if line.contains("DVD-ROM") {
                Firmware::Dvd
            } else {
                Firmware::Other
            };
        }
    }
    Firmware::Waiting
}

/// The state of the pressing for one launch.
#[derive(Debug)]
pub struct BootKeys {
    started: Instant,
    until: Instant,
    dvd: bool,
    next: Instant,
}

impl BootKeys {
    pub fn new(now: Instant) -> BootKeys {
        BootKeys {
            started: now,
            until: now + WINDOW,
            dvd: false,
            next: now,
        }
    }

    /// Whether to press a key now, given the serial output so far; `None`
    /// once pressing is over.
    pub fn tick(&mut self, now: Instant, serial: &str) -> Option<bool> {
        match firmware(serial) {
            Firmware::Other => return None,
            Firmware::Dvd if !self.dvd => {
                self.dvd = true;
                self.until = (now + AFTER_DVD).min(self.started + MAX);
            }
            _ => {}
        }
        if now >= self.until {
            return None;
        }
        if now >= self.next {
            self.next = now + EVERY;
            return Some(true);
        }
        Some(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DVD: &str = "BdsDxe: loading Boot0001 \"UEFI QEMU DVD-ROM QM00003 \" from PciRoot(0x0)\n\
                       BdsDxe: starting Boot0001 \"UEFI QEMU DVD-ROM QM00003 \" from PciRoot(0x0)\n";
    const DISK: &str = "BdsDxe: starting Boot0004 \"Windows Boot Manager\" from HD(1,GPT)\n";

    #[test]
    fn the_first_started_device_counts() {
        assert_eq!(firmware(""), Firmware::Waiting);
        assert_eq!(
            firmware("BdsDxe: failed to load Boot0002 \"disk\"\n"),
            Firmware::Waiting
        );
        assert_eq!(firmware(DVD), Firmware::Dvd);
        assert_eq!(firmware(DISK), Firmware::Other);
    }

    #[test]
    fn pressing_stops_after_the_dvd_or_at_another_device() {
        let t0 = Instant::now();
        let mut keys = BootKeys::new(t0);
        assert_eq!(keys.tick(t0, ""), Some(true));
        assert_eq!(keys.tick(t0 + Duration::from_millis(100), ""), Some(false));
        assert_eq!(keys.tick(t0 + Duration::from_millis(400), ""), Some(true));
        // The DVD starts at 30 s: 10 s more.
        let at = t0 + Duration::from_secs(30);
        assert_eq!(keys.tick(at, DVD), Some(true));
        assert_eq!(keys.tick(at + Duration::from_secs(9), DVD), Some(true));
        assert_eq!(keys.tick(at + Duration::from_secs(10), DVD), None);

        let mut keys = BootKeys::new(t0);
        assert_eq!(keys.tick(t0 + Duration::from_secs(5), DISK), None);

        let mut keys = BootKeys::new(t0);
        assert_eq!(keys.tick(t0 + WINDOW, ""), None);
    }
}
