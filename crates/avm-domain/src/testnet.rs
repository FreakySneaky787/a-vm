// SPDX-License-Identifier: Apache-2.0

//! The addresses on the private network between the VMs of one test target
//! (ADR-0041). Port 0 is the target's own VM, the helpers follow.

use std::net::Ipv4Addr;

/// The most helpers a target can have.
pub const MAX_HELPERS: usize = 3;
/// The name of the target's own VM on the network.
pub const TARGET_NAME: &str = "target";
/// The length of the network's prefix.
pub const PREFIX_LEN: u8 = 24;
/// The first network card of every VM, the one with the way out. It is
/// what QEMU gives a first card that has no address of its own.
pub const OUTSIDE_MAC: &str = "52:54:00:12:34:56";

const FIRST_HOST: u8 = 10;

/// The network, for firewall rules.
pub fn network() -> Ipv4Addr {
    Ipv4Addr::new(10, 213, 77, 0)
}

/// The address of the VM at `port`.
pub fn address(port: u8) -> Ipv4Addr {
    Ipv4Addr::new(10, 213, 77, FIRST_HOST + port)
}

/// The hardware address of its card on the network.
pub fn mac(port: u8) -> String {
    format!("52:54:00:d5:4d:{:02x}", FIRST_HOST + port)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_vm_has_its_own_addresses_inside_the_network() {
        let ports = 0..=u8::try_from(MAX_HELPERS).unwrap();
        let addresses: Vec<String> = ports.clone().map(|p| address(p).to_string()).collect();
        assert_eq!(
            addresses,
            [
                "10.213.77.10",
                "10.213.77.11",
                "10.213.77.12",
                "10.213.77.13"
            ]
        );
        let macs: std::collections::BTreeSet<String> =
            ports.map(mac).chain([OUTSIDE_MAC.to_owned()]).collect();
        assert_eq!(macs.len(), MAX_HELPERS + 2);
        assert!(macs.contains("52:54:00:d5:4d:0b"));
        assert_eq!(network().octets()[..3], address(0).octets()[..3]);
    }
}
