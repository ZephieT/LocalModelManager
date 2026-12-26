//! Which addresses sharing may listen on, and which peers each of them may serve.
//!
//! Every listener belongs to exactly one network and only answers peers of that same
//! network, so switching one network on never opens another. Public addresses are never used.
use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Network {
    /// Private IPv4, the home network. Always part of sharing.
    Lan,
    /// This computer's address in its Tailscale network. Only when switched on.
    Tailscale,
    /// A unique local IPv6 address (fd..) outside of tunnels. Only when switched on.
    Ipv6,
}

/// Tailscale gives every device an address in the shared carrier range 100.64.0.0/10,
/// except for the part ChromeOS uses.
fn tailscale_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    a == 100 && (64..128).contains(&b) && !(b == 115 && (c == 92 || c == 93))
}

/// Tailscale's own block, fd7a:115c:a1e0::/48.
fn tailscale_v6(ip: Ipv6Addr) -> bool {
    ip.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0]
}

fn tailscale_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => tailscale_v4(ip),
        IpAddr::V6(ip) => tailscale_v6(ip),
    }
}

/// The address range alone doesn't prove it: internet providers hand out 100.64.0.0/10 to
/// their customers too, and other VPNs use it. Linux and Windows name the interface after
/// Tailscale. macOS calls every VPN utunN, so there the interface also has to carry
/// Tailscale's IPv6 address.
fn tailscale_interface(name: &str, addresses: &[IpAddr]) -> bool {
    name.get(..9).is_some_and(|n| n.eq_ignore_ascii_case("tailscale"))
        || (name.starts_with("utun") && addresses.iter().any(|ip| matches!(ip, IpAddr::V6(ip) if tailscale_v6(*ip))))
}

/// Tunnels that use private IPv6. Some VPN providers put all their customers in one
/// subnet, so those neighbours are strangers.
fn tunnel(name: &str) -> bool {
    const STARTS: [&str; 11] = ["utun", "tun", "tap", "wg", "ppp", "ipsec", "tailscale", "zt", "feth", "nordlynx", "proton"];
    const PARTS: [&str; 5] = ["vpn", "tap-", "zerotier", "wireguard", "wintun"];
    let name = name.to_ascii_lowercase();
    STARTS.iter().any(|p| name.starts_with(p)) || PARTS.iter().any(|p| name.contains(p))
}

fn classify(name: &str, addresses: &[IpAddr]) -> Vec<(IpAddr, Network)> {
    let tailscale = tailscale_interface(name, addresses);
    addresses
        .iter()
        .filter_map(|&ip| {
            let network = match ip {
                IpAddr::V4(v4) if v4.is_private() => Network::Lan,
                _ if tailscale_ip(ip) => tailscale.then_some(Network::Tailscale)?,
                IpAddr::V6(v6) if v6.octets()[0] == 0xfd && !tunnel(name) => Network::Ipv6,
                _ => return None,
            };
            Some((ip, network))
        })
        .collect()
}

/// This computer's addresses that sharing could use, whether switched on or not.
#[derive(Default)]
pub(crate) struct Interfaces {
    pub addresses: BTreeMap<IpAddr, Network>,
    /// Subnets in Tailscale's ranges that belong to something else, such as an internet
    /// provider. Neighbours there look like Tailscale devices by address alone.
    carrier: Vec<(IpAddr, u8)>,
}

impl Interfaces {
    pub fn read() -> Self {
        let mut result = Self::default();
        for (name, data) in sysinfo::Networks::new_with_refreshed_list().iter() {
            result.add(name, &data.ip_networks().iter().map(|n| (n.addr, n.prefix)).collect::<Vec<_>>());
        }
        #[cfg(windows)]
        for (name, networks) in windows_adapters() {
            result.add_tailscale(&name, &networks);
        }
        result
    }

    /// Only what matters for Tailscale. sysinfo leaves out Windows adapters without a
    /// hardware address, and Tailscale's is one. Other VPNs' adapters stay left out.
    #[cfg(any(windows, test))]
    fn add_tailscale(&mut self, name: &str, networks: &[(IpAddr, u8)]) {
        let mut found = Self::default();
        found.add(name, networks);
        self.addresses.extend(found.addresses.into_iter().filter(|(_, n)| *n == Network::Tailscale));
        self.carrier.extend(found.carrier);
    }

    fn add(&mut self, name: &str, networks: &[(IpAddr, u8)]) {
        let addresses: Vec<IpAddr> = networks.iter().map(|(ip, _)| *ip).collect();
        self.addresses.extend(classify(name, &addresses));
        if !tailscale_interface(name, &addresses) {
            self.carrier.extend(networks.iter().filter(|(ip, _)| tailscale_ip(*ip)));
        }
    }

    /// Whether `peer` is a neighbour on a carrier subnet and not a Tailscale device.
    pub fn is_carrier(&self, peer: IpAddr) -> bool {
        self.carrier.iter().any(|&(ip, prefix)| match (ip, peer) {
            (IpAddr::V4(ip), IpAddr::V4(peer)) => {
                let differ = u32::from(ip) ^ u32::from(peer);
                differ.leading_zeros() >= u32::from(prefix)
            }
            (IpAddr::V6(ip), IpAddr::V6(peer)) => {
                let differ = u128::from(ip) ^ u128::from(peer);
                differ.leading_zeros() >= u32::from(prefix)
            }
            _ => false,
        })
    }
}

/// Every connected adapter with its name in Windows and its addresses.
#[cfg(windows)]
fn windows_adapters() -> Vec<(String, Vec<(IpAddr, u8)>)> {
    use windows_sys::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_SUCCESS};
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetAdaptersAddresses, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR_IN, SOCKADDR_IN6};

    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut size: u32 = 16 * 1024;
    let mut result = Vec::new();
    // The list can grow between two calls.
    for _ in 0..4 {
        let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
        let first = buffer.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        // SAFETY: the buffer is aligned for the structure and `size` bytes long.
        match unsafe { GetAdaptersAddresses(u32::from(AF_UNSPEC), flags, std::ptr::null(), first, &mut size) } {
            ERROR_BUFFER_OVERFLOW => continue,
            ERROR_SUCCESS => {}
            _ => break,
        }
        // SAFETY: Windows filled the buffer with a linked list that points only into it,
        // and it lives until the end of this iteration.
        unsafe {
            let mut next = first.cast_const();
            while let Some(adapter) = next.as_ref() {
                next = adapter.Next;
                if adapter.OperStatus != IfOperStatusUp || adapter.FriendlyName.is_null() {
                    continue;
                }
                let length = (0..256).take_while(|&i| *adapter.FriendlyName.add(i) != 0).count();
                let name = String::from_utf16_lossy(std::slice::from_raw_parts(adapter.FriendlyName, length));
                let mut addresses = Vec::new();
                let mut unicast = adapter.FirstUnicastAddress.cast_const();
                while let Some(address) = unicast.as_ref() {
                    unicast = address.Next;
                    let Some(socket) = address.Address.lpSockaddr.as_ref() else { continue };
                    let ip = match socket.sa_family {
                        AF_INET => {
                            let v4 = &*address.Address.lpSockaddr.cast::<SOCKADDR_IN>();
                            IpAddr::from(v4.sin_addr.S_un.S_addr.to_ne_bytes())
                        }
                        AF_INET6 => IpAddr::from((*address.Address.lpSockaddr.cast::<SOCKADDR_IN6>()).sin6_addr.u.Byte),
                        _ => continue,
                    };
                    addresses.push((ip, address.OnLinkPrefixLength));
                }
                result.push((name, addresses));
            }
        }
        break;
    }
    result
}

impl Network {
    /// Whether a connection to `local`, an address of this network, may come from `peer`.
    /// `peer` is the address the TCP connection really comes from, never a header.
    pub fn accepts(self, local: IpAddr, peer: IpAddr) -> bool {
        match (self, local, peer) {
            (Network::Lan, IpAddr::V4(_), IpAddr::V4(peer)) => peer.is_private(),
            (Network::Tailscale, _, peer) => tailscale_ip(peer),
            // The same /64, so other sites behind a VPN or a router stay out.
            (Network::Ipv6, IpAddr::V6(local), IpAddr::V6(peer)) => {
                peer.is_unique_local() && !tailscale_v6(peer) && peer.segments()[..4] == local.segments()[..4]
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    fn found(name: &str, addresses: &[&str]) -> Vec<(String, Network)> {
        let addresses: Vec<IpAddr> = addresses.iter().map(|a| ip(a)).collect();
        classify(name, &addresses).into_iter().map(|(ip, n)| (ip.to_string(), n)).collect()
    }

    #[test]
    fn public_loopback_and_link_local_addresses_are_never_used() {
        let never = [
            "127.0.0.1",
            "0.0.0.0",
            "169.254.1.2",
            "8.8.8.8",
            "100.63.255.255",
            "100.128.0.1",
            "172.32.0.1",
            "192.169.1.1",
            "::1",
            "::",
            "fe80::1",
            "2001:db8::1",
            "2400:4050::1",
            "::ffff:192.168.1.2",
        ];
        for name in ["en0", "eth0", "tailscale0", "Tailscale", "utun4"] {
            assert_eq!(found(name, &never), [], "{name}");
        }
    }

    #[test]
    fn carrier_addresses_count_as_tailscale_only_on_its_interface() {
        let both = ["100.64.0.5", "fd7a:115c:a1e0::5"];
        for name in ["tailscale0", "Tailscale", "utun4"] {
            assert_eq!(found(name, &both).iter().map(|(_, n)| *n).collect::<Vec<_>>(), [Network::Tailscale; 2], "{name}");
        }
        // A provider's carrier-grade NAT, another VPN, and a router that announces Tailscale's prefix.
        assert_eq!(found("en0", &["100.64.0.5"]), []);
        assert_eq!(found("wt0", &["100.64.0.5"]), []);
        assert_eq!(found("utun3", &["100.96.0.5", "fe80::1", "fd00::5"]), []);
        assert_eq!(found("en0", &both), []);
        // ChromeOS containers.
        assert_eq!(found("tailscale0", &["100.115.92.2"]), []);
        // Names are compared by character, whatever the system calls its interfaces.
        assert_eq!(found("以太网适配器", &["192.168.1.2"]), [("192.168.1.2".to_string(), Network::Lan)]);
    }

    #[test]
    fn private_ipv6_is_used_outside_of_tunnels() {
        for name in ["en0", "eth0", "Ethernet", "以太网"] {
            assert_eq!(found(name, &["fd00::5", "fc00:bbbb::5"]), [("fd00::5".to_string(), Network::Ipv6)], "{name}");
        }
        for name in ["utun3", "tun0", "wg0", "ppp0", "tailscale0", "feth1", "nordlynx", "ZeroTier One [1a2b]", "OpenVPN TAP-Windows6"] {
            assert_eq!(found(name, &["fd00::5"]), [], "{name}");
        }
    }

    #[test]
    fn windows_adapters_only_add_tailscale() {
        let mut all = Interfaces::default();
        all.add_tailscale("Tailscale", &[(ip("100.64.0.5"), 32), (ip("fd7a:115c:a1e0::5"), 128)]);
        all.add_tailscale("Company VPN", &[(ip("10.8.0.5"), 24), (ip("fd00::5"), 64), (ip("100.70.0.2"), 24)]);
        assert_eq!(all.addresses.values().collect::<Vec<_>>(), [&Network::Tailscale; 2]);
        assert!(all.is_carrier(ip("100.70.0.9")));
    }

    #[test]
    fn neighbours_on_a_carrier_subnet_are_not_tailscale_devices() {
        let mut all = Interfaces::default();
        all.add("tailscale0", &[(ip("100.64.0.5"), 32)]);
        all.add("en0", &[(ip("192.168.1.2"), 24)]);
        assert!(!all.is_carrier(ip("100.70.0.9")));
        all.add("en5", &[(ip("100.70.0.2"), 24)]);
        assert_eq!(all.addresses.len(), 2);
        assert!(all.is_carrier(ip("100.70.0.9")));
        assert!(!all.is_carrier(ip("100.70.1.9")) && !all.is_carrier(ip("100.64.0.9")) && !all.is_carrier(ip("fd00::9")));
        // Someone on the local link announces Tailscale's IPv6 prefix.
        all.add("en0", &[(ip("fd7a:115c:a1e0:1::2"), 64)]);
        assert!(all.is_carrier(ip("fd7a:115c:a1e0:1::9")) && !all.is_carrier(ip("fd7a:115c:a1e0:2::9")));
        // Another VPN's single address stands for itself only.
        let mut vpn = Interfaces::default();
        vpn.add("utun3", &[(ip("100.96.0.5"), 32)]);
        assert!(vpn.is_carrier(ip("100.96.0.5")) && !vpn.is_carrier(ip("100.96.0.6")));
    }

    #[test]
    fn each_listener_only_answers_its_own_network() {
        let (lan, tail, tail6, v6) = (ip("192.168.1.2"), ip("100.64.0.5"), ip("fd7a:115c:a1e0::5"), ip("fd00:1:2:3::5"));
        let peers = [
            ("192.168.1.9", [true, false, false, false]),
            ("10.0.0.9", [true, false, false, false]),
            ("100.101.0.9", [false, true, true, false]),
            ("fd7a:115c:a1e0:ab12::9", [false, true, true, false]),
            ("fd00:1:2:3::9", [false, false, false, true]),
            ("fd00:1:2:4::9", [false, false, false, false]),
            ("fe80::9", [false, false, false, false]),
            ("2001:db8::9", [false, false, false, false]),
            ("::ffff:192.168.1.9", [false, false, false, false]),
            ("::ffff:100.101.0.9", [false, false, false, false]),
            ("8.8.8.8", [false, false, false, false]),
            ("127.0.0.1", [false, false, false, false]),
            ("::1", [false, false, false, false]),
        ];
        for (peer, expected) in peers {
            let peer = ip(peer);
            let actual = [
                Network::Lan.accepts(lan, peer),
                Network::Tailscale.accepts(tail, peer),
                Network::Tailscale.accepts(tail6, peer),
                Network::Ipv6.accepts(v6, peer),
            ];
            assert_eq!(actual, expected, "{peer}");
        }
    }
}
