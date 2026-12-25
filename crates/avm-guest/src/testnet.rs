// SPDX-License-Identifier: Apache-2.0

//! How a guest joins the private network between the VMs of a test target
//! (ADR-0041): its second network card gets a fixed address, and the names
//! of all VMs go into its `hosts` file. Linux guests learn it from their
//! cloud-init seed, Windows guests from a script.

use std::net::Ipv4Addr;

/// One guest's place on the network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestNetwork {
    /// Hardware addresses of the card with the way out and of the card on
    /// this network, `52:54:00:…`.
    pub outside_mac: String,
    pub mac: String,
    pub address: Ipv4Addr,
    pub network: Ipv4Addr,
    pub prefix_len: u8,
    /// Every VM on it, this one too.
    pub hosts: Vec<(Ipv4Addr, String)>,
}

impl TestNetwork {
    /// Everything below goes into files and a script as it is.
    pub fn validate(&self) -> Result<(), String> {
        let is_name = |s: &str| {
            !s.is_empty()
                && s.len() <= 63
                && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        };
        let is_mac = |s: &str| {
            s.split(':').count() == 6
                && s.split(':')
                    .all(|p| p.len() == 2 && p.bytes().all(|b| b.is_ascii_hexdigit()))
        };
        if let Some((_, name)) = self.hosts.iter().find(|(_, n)| !is_name(n)) {
            return Err(format!("{name:?} is not a host name"));
        }
        for mac in [&self.outside_mac, &self.mac] {
            if !is_mac(mac) {
                return Err(format!("{mac:?} is not a hardware address"));
            }
        }
        Ok(())
    }

    /// cloud-init's `network-config` (version 2). The first card is set up
    /// as cloud-init does it on its own.
    pub fn cloud_init_config(&self) -> String {
        format!(
            "version: 2\n\
             ethernets:\n  \
               outside:\n    \
                 match: {{macaddress: \"{}\"}}\n    \
                 dhcp4: true\n    \
                 dhcp6: true\n  \
               test:\n    \
                 match: {{macaddress: \"{}\"}}\n    \
                 addresses: [{}/{}]\n    \
                 optional: true\n",
            self.outside_mac, self.mac, self.address, self.prefix_len
        )
    }

    /// The whole `/etc/hosts` of a Linux guest called `hostname`.
    pub fn linux_hosts_file(&self, hostname: &str) -> String {
        let mut out = format!(
            "127.0.0.1 localhost\n\
             127.0.1.1 {hostname}\n\
             ::1 localhost ip6-localhost ip6-loopback\n\
             ff02::1 ip6-allnodes\n\
             ff02::2 ip6-allrouters\n"
        );
        for (address, name) in &self.hosts {
            out.push_str(&format!("{address} {name}\n"));
        }
        out
    }

    /// Sets a Windows guest up: the address of its second card, the names,
    /// and that its firewall lets the other VMs in. It can run again, as
    /// after a power failure, which may have taken some of it.
    pub fn windows_script(&self) -> String {
        let names: Vec<String> = self
            .hosts
            .iter()
            .map(|(address, name)| format!("'{address} {name}'"))
            .collect();
        format!(
            r#"$ErrorActionPreference = 'Stop'
$until = (Get-Date).AddSeconds(90)
function Wait-For([string]$what, [scriptblock]$check) {{
    while (-not (& $check)) {{
        if ((Get-Date) -gt $until) {{ throw "the test network: $what" }}
        Start-Sleep -Milliseconds 300
    }}
}}
Wait-For 'its network card did not appear' {{
    $script:card = Get-NetAdapter | Where-Object {{ $_.MacAddress -eq '{mac}' }}
    $card
}}
if (-not (Get-NetIPAddress -InterfaceIndex $card.ifIndex -IPAddress '{address}' -ErrorAction SilentlyContinue)) {{
    Set-NetIPInterface -InterfaceIndex $card.ifIndex -AddressFamily IPv4 -Dhcp Disabled
    New-NetIPAddress -InterfaceIndex $card.ifIndex -IPAddress '{address}' -PrefixLength {prefix} | Out-Null
}}
if (-not (Get-NetFirewallRule -DisplayName 'A-VM test network' -ErrorAction SilentlyContinue)) {{
    New-NetFirewallRule -DisplayName 'A-VM test network' -Direction Inbound -Action Allow -Profile Any -RemoteAddress '{network}/{prefix}' | Out-Null
}}
$file = "$env:SystemRoot\System32\drivers\etc\hosts"
if (@(Get-Content -LiteralPath $file -ErrorAction SilentlyContinue) -notcontains {last}) {{
    Add-Content -LiteralPath $file -Encoding Ascii -Value @('', {names})
}}
Wait-For 'its address was not taken' {{
    (Get-NetIPAddress -InterfaceIndex $card.ifIndex -IPAddress '{address}').AddressState -eq 'Preferred'
}}
"#,
            mac = self.mac.to_uppercase().replace(':', "-"),
            address = self.address,
            prefix = self.prefix_len,
            network = self.network,
            last = names.last().map_or("''", String::as_str),
            names = names.join(", "),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn network() -> TestNetwork {
        TestNetwork {
            outside_mac: "52:54:00:12:34:56".into(),
            mac: "52:54:00:d5:4d:0b".into(),
            address: Ipv4Addr::new(10, 1, 2, 11),
            network: Ipv4Addr::new(10, 1, 2, 0),
            prefix_len: 24,
            hosts: vec![
                (Ipv4Addr::new(10, 1, 2, 10), "target".into()),
                (Ipv4Addr::new(10, 1, 2, 11), "db-1".into()),
            ],
        }
    }

    #[test]
    fn cloud_init_tells_the_cards_apart() {
        assert_eq!(
            network().cloud_init_config(),
            "version: 2\n\
             ethernets:\n  \
               outside:\n    \
                 match: {macaddress: \"52:54:00:12:34:56\"}\n    \
                 dhcp4: true\n    \
                 dhcp6: true\n  \
               test:\n    \
                 match: {macaddress: \"52:54:00:d5:4d:0b\"}\n    \
                 addresses: [10.1.2.11/24]\n    \
                 optional: true\n"
        );
    }

    #[test]
    fn the_hosts_file_keeps_the_guest_s_own_names() {
        let hosts = network().linux_hosts_file("run-1-db");
        assert!(hosts.starts_with("127.0.0.1 localhost\n127.0.1.1 run-1-db\n"));
        assert!(hosts.contains("\n::1 "), "{hosts}");
        assert!(hosts.ends_with("\n10.1.2.10 target\n10.1.2.11 db-1\n"));
    }

    #[test]
    fn a_windows_guest_is_told_by_a_script() {
        let script = network().windows_script();
        for part in [
            "'52-54-00-D5-4D-0B'",
            "-IPAddress '10.1.2.11' -PrefixLength 24",
            "-RemoteAddress '10.1.2.0/24'",
            "'10.1.2.10 target', '10.1.2.11 db-1'",
        ] {
            assert!(script.contains(part), "{part} not in\n{script}");
        }
    }

    #[test]
    fn a_name_that_is_no_host_name_is_refused() {
        assert_eq!(network().validate(), Ok(()));
        for bad in ["", "a b", "a'; x", "a\nb", "Ä"] {
            let mut n = network();
            n.hosts[1].1 = bad.into();
            assert!(n.validate().is_err(), "{bad:?}");
        }
        let mut n = network();
        n.mac = "x\": y".into();
        assert!(n.validate().is_err());
    }

    #[test]
    fn the_windows_script_can_run_again() {
        // After a power failure some of it may be there and some not.
        let script = network().windows_script();
        for (test, act) in [
            ("if (-not (Get-NetIPAddress ", "New-NetIPAddress "),
            ("if (-not (Get-NetFirewallRule ", "New-NetFirewallRule "),
            ("-notcontains '10.1.2.11 db-1'", "Add-Content "),
        ] {
            let at = script
                .find(test)
                .unwrap_or_else(|| panic!("{test}: {script}"));
            assert!(script[at..].contains(act), "{act}: {script}");
            assert_eq!(script.matches(act).count(), 1);
        }
    }
}
