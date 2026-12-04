//! IP parsing, special-range filtering, CIDR matching, and whitelist helpers.

use std::net::IpAddr;

/// Normalized IPv4 or IPv6 CIDR block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cidr {
    V4 { net: u32, mask: u32 },
    V6 { net: u128, mask: u128 },
}

impl Cidr {
    /// Returns `true` if `ip` (after IPv4-mapped IPv6 normalization) falls inside this CIDR.
    pub fn contains(&self, ip: IpAddr) -> bool {
        match (*self, normalize_ip(ip)) {
            (Cidr::V4 { net, mask }, IpAddr::V4(v4)) => (u32::from(v4) & mask) == net,
            (Cidr::V6 { net, mask }, IpAddr::V6(v6)) => (u128::from(v6) & mask) == net,
            _ => false,
        }
    }
}

/// Converts IPv4-mapped IPv6 addresses (`::ffff:a.b.c.d`) to plain IPv4.
pub fn normalize_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        },
        other => other,
    }
}

/// Parses a single IP address string and normalizes IPv4-mapped IPv6.
pub fn parse_ip(raw: &str) -> Option<IpAddr> {
    raw.trim().parse::<IpAddr>().ok().map(normalize_ip)
}

/// Parses a single IP or `ip/prefix` CIDR notation (IPv4 or IPv6).
pub fn parse_cidr(raw: &str) -> Option<Cidr> {
    let trimmed = raw.trim();
    if let Some((ip_part, prefix_part)) = trimmed.split_once('/') {
        let ip = parse_ip(ip_part)?;
        let prefix: u32 = prefix_part.trim().parse().ok()?;
        cidr_from_ip_and_prefix(ip, prefix)
    } else {
        let ip = parse_ip(trimmed)?;
        let prefix = match ip {
            IpAddr::V4(_) => 32,
            IpAddr::V6(_) => 128,
        };
        cidr_from_ip_and_prefix(ip, prefix)
    }
}

fn cidr_from_ip_and_prefix(ip: IpAddr, prefix: u32) -> Option<Cidr> {
    match ip {
        IpAddr::V4(v4) => {
            if prefix > 32 {
                return None;
            }
            let mask = if prefix == 0 {
                0
            } else {
                !0u32 << (32 - prefix)
            };
            Some(Cidr::V4 {
                net: u32::from(v4) & mask,
                mask,
            })
        }
        IpAddr::V6(v6) => {
            if prefix > 128 {
                return None;
            }
            let mask = if prefix == 0 {
                0
            } else {
                !0u128 << (128 - prefix)
            };
            Some(Cidr::V6 {
                net: u128::from(v6) & mask,
                mask,
            })
        }
    }
}

/// Returns `true` for loopback, private, link-local, CGNAT, and other non-routable addresses.
pub fn is_ignored_ip(ip: IpAddr) -> bool {
    match normalize_ip(ip) {
        IpAddr::V4(v4) => {
            let octets = v4.octets();
            let is_cgnat = octets[0] == 100 && (octets[1] & 0b1100_0000) == 64;
            let is_this_network = octets[0] == 0;
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || is_cgnat
                || is_this_network
        }
        IpAddr::V6(v6) => {
            let first = v6.segments()[0];
            let is_ula = (first & 0xfe00) == 0xfc00;
            let is_link_local = (first & 0xffc0) == 0xfe80;
            v6.is_loopback() || v6.is_unspecified() || v6.is_multicast() || is_ula || is_link_local
        }
    }
}

/// Returns `true` if `ip` matches any single-IP or CIDR entry in `entries`.
pub fn matches_ip_list(ip: IpAddr, entries: &[String]) -> bool {
    let normalized = normalize_ip(ip);
    entries
        .iter()
        .filter_map(|entry| parse_cidr(entry))
        .any(|cidr| cidr.contains(normalized))
}

/// Returns `true` if `name` or `uuid` matches any player whitelist entry (case-insensitive).
pub fn matches_player_list(name: &str, uuid: &str, entries: &[String]) -> bool {
    entries.iter().any(|entry| {
        let trimmed = entry.trim();
        !trimmed.is_empty()
            && (trimmed.eq_ignore_ascii_case(name) || trimmed.eq_ignore_ascii_case(uuid))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignored_ip_covers_local_private_link_local_and_cgnat() {
        for addr in [
            "127.0.0.1",
            "127.1.2.3",
            "10.0.0.1",
            "172.16.0.1",
            "172.31.255.254",
            "192.168.1.50",
            "169.254.10.20",
            "100.64.0.1",
            "100.127.255.254",
            "0.0.0.0",
            "::1",
            "::",
            "fe80::1",
            "fc00::1",
            "fd12:3456:789a::1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.5",
            "::ffff:100.64.1.2",
        ] {
            let parsed = parse_ip(addr).expect("valid ip");
            assert!(is_ignored_ip(parsed), "expected {addr} to be ignored");
        }

        for addr in [
            "1.1.1.1",
            "8.8.8.8",
            "100.63.255.255",
            "100.128.0.0",
            "172.15.255.255",
            "172.32.0.1",
            "203.0.113.7",
            "2606:4700:4700::1111",
            "::ffff:8.8.8.8",
        ] {
            let parsed = parse_ip(addr).expect("valid ip");
            assert!(!is_ignored_ip(parsed), "expected {addr} to be checked");
        }
    }

    #[test]
    fn cidr_matching_v4_and_v6() {
        let v4_net = parse_cidr("203.0.113.0/24").expect("valid v4 cidr");
        assert!(v4_net.contains(parse_ip("203.0.113.1").unwrap()));
        assert!(v4_net.contains(parse_ip("203.0.113.254").unwrap()));
        assert!(v4_net.contains(parse_ip("::ffff:203.0.113.42").unwrap()));
        assert!(!v4_net.contains(parse_ip("203.0.114.1").unwrap()));

        let v4_single = parse_cidr("198.51.100.7").expect("valid v4 single");
        assert!(v4_single.contains(parse_ip("198.51.100.7").unwrap()));
        assert!(!v4_single.contains(parse_ip("198.51.100.8").unwrap()));

        let v4_zero = parse_cidr("0.0.0.0/0").expect("valid v4 /0");
        assert!(v4_zero.contains(parse_ip("1.2.3.4").unwrap()));

        let v6_net = parse_cidr("2001:db8:abcd::/48").expect("valid v6 cidr");
        assert!(v6_net.contains(parse_ip("2001:db8:abcd::1").unwrap()));
        assert!(v6_net.contains(parse_ip("2001:db8:abcd:ffff::9").unwrap()));
        assert!(!v6_net.contains(parse_ip("2001:db8:abce::1").unwrap()));
        assert!(!v6_net.contains(parse_ip("1.2.3.4").unwrap()));

        assert!(parse_cidr("1.2.3.4/33").is_none());
        assert!(parse_cidr("2001:db8::/129").is_none());
        assert!(parse_cidr("not-an-ip").is_none());
    }

    #[test]
    fn whitelist_matching_handles_case_and_cidrs() {
        let players = vec![
            "Notch".to_owned(),
            "069a79f4-44e9-4726-a5be-fca90e38aaf5".into(),
        ];
        assert!(matches_player_list("notch", "other", &players));
        assert!(matches_player_list(
            "someone",
            "069A79F4-44E9-4726-A5BE-FCA90E38AAF5",
            &players
        ));
        assert!(!matches_player_list("Dinnerbone", "other", &players));

        let ips = vec!["203.0.113.0/24".to_owned(), "2001:db8::/32".to_owned()];
        assert!(matches_ip_list(parse_ip("203.0.113.99").unwrap(), &ips));
        assert!(matches_ip_list(parse_ip("2001:db8:1::5").unwrap(), &ips));
        assert!(!matches_ip_list(parse_ip("8.8.8.8").unwrap(), &ips));
    }
}
