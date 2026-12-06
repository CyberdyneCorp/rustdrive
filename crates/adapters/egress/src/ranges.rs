//! The address ranges no request may reach (decision C5): private, loopback, link-local,
//! CGNAT, benchmarking, multicast, reserved, NAT64 and the cloud metadata addresses.
//!
//! IPv4-mapped (`::ffff:a.b.c.d`) and IPv4-compatible (`::a.b.c.d`) IPv6 addresses are judged
//! as the IPv4 address they carry, so `::ffff:127.0.0.1` is loopback. NAT64 prefixes are refused
//! whole: a NAT64 gateway would translate them to whatever IPv4 address they embed. So are the
//! other prefixes that carry or reach an IPv4 address through translation (6to4, Teredo,
//! IPv4-translated), deprecated site-local and the discard-only prefix.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use ipnet::{Ipv4Net, Ipv6Net};

/// Blocked IPv4 networks, as `(address, prefix length)`.
const BLOCKED_V4: [(Ipv4Addr, u8); 13] = [
    (Ipv4Addr::UNSPECIFIED, 8),          // "this network"
    (Ipv4Addr::new(10, 0, 0, 0), 8),     // RFC 1918
    (Ipv4Addr::new(100, 64, 0, 0), 10),  // CGNAT (RFC 6598)
    (Ipv4Addr::new(127, 0, 0, 0), 8),    // loopback
    (Ipv4Addr::new(169, 254, 0, 0), 16), // link-local, cloud metadata 169.254.169.254
    (Ipv4Addr::new(172, 16, 0, 0), 12),  // RFC 1918
    (Ipv4Addr::new(192, 0, 0, 0), 24),   // IETF protocol assignments
    (Ipv4Addr::new(192, 168, 0, 0), 16), // RFC 1918
    (Ipv4Addr::new(198, 18, 0, 0), 15),  // benchmarking
    (Ipv4Addr::new(224, 0, 0, 0), 4),    // multicast
    (Ipv4Addr::new(240, 0, 0, 0), 4),    // reserved, broadcast
    (Ipv4Addr::new(192, 88, 99, 0), 24), // 6to4 relay anycast (deprecated)
    (Ipv4Addr::BROADCAST, 32),           // limited broadcast (also in 240/4)
];

/// Blocked IPv6 networks, as `(address, prefix length)`.
const BLOCKED_V6: [(Ipv6Addr, u8); 13] = [
    (Ipv6Addr::UNSPECIFIED, 128),                              // ::
    (Ipv6Addr::LOCALHOST, 128),                                // ::1
    (Ipv6Addr::new(0xfc00, 0, 0, 0, 0, 0, 0, 0), 7),           // unique local
    (Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 0), 10),          // link-local
    (Ipv6Addr::new(0xff00, 0, 0, 0, 0, 0, 0, 0), 8),           // multicast
    (Ipv6Addr::new(0x64, 0xff9b, 0, 0, 0, 0, 0, 0), 96),       // NAT64 (RFC 6052)
    (Ipv6Addr::new(0x64, 0xff9b, 1, 0, 0, 0, 0, 0), 48),       // local-use NAT64 (RFC 8215)
    (Ipv6Addr::new(0xfd00, 0xec2, 0, 0, 0, 0, 0, 0x254), 128), // AWS metadata (also in fc00::/7)
    (Ipv6Addr::new(0, 0, 0, 0, 0xffff, 0, 0, 0), 96),          // IPv4-translated (RFC 2765)
    (Ipv6Addr::new(0x100, 0, 0, 0, 0, 0, 0, 0), 64),           // discard-only (RFC 6666)
    (Ipv6Addr::new(0x2001, 0, 0, 0, 0, 0, 0, 0), 32),          // Teredo (embeds IPv4)
    (Ipv6Addr::new(0x2002, 0, 0, 0, 0, 0, 0, 0), 16),          // 6to4 (embeds IPv4)
    (Ipv6Addr::new(0xfec0, 0, 0, 0, 0, 0, 0, 0), 10),          // site-local (deprecated)
];

/// Whether no request may reach `ip`.
pub fn is_blocked(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_blocked_v4(v4),
        IpAddr::V6(v6) => match embedded_v4(v6) {
            Some(v4) => is_blocked_v4(v4),
            None => is_blocked_v6(v6),
        },
    }
}

fn is_blocked_v4(ip: Ipv4Addr) -> bool {
    BLOCKED_V4
        .iter()
        .any(|&(net, len)| Ipv4Net::new(net, len).is_ok_and(|net| net.contains(&ip)))
}

fn is_blocked_v6(ip: Ipv6Addr) -> bool {
    BLOCKED_V6
        .iter()
        .any(|&(net, len)| Ipv6Net::new(net, len).is_ok_and(|net| net.contains(&ip)))
}

/// The IPv4 address an IPv4-mapped (`::ffff:0:0/96`) or IPv4-compatible (`::/96`, other than
/// `::` and `::1`, which [`BLOCKED_V6`] names) address carries.
fn embedded_v4(ip: Ipv6Addr) -> Option<Ipv4Addr> {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return Some(v4);
    }
    let compatible = ip.segments()[..6].iter().all(|&s| s == 0);
    let special = ip == Ipv6Addr::UNSPECIFIED || ip == Ipv6Addr::LOCALHOST;
    (compatible && !special).then(|| {
        let [.., a, b, c, d] = ip.octets();
        Ipv4Addr::new(a, b, c, d)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    /// One address inside and the first address past the end of every blocked range.
    #[test]
    fn ssrf_every_blocked_ipv4_range_is_refused() {
        let cases = [
            ("0.0.0.0", "1.0.0.0"),
            ("10.255.255.255", "11.0.0.0"),
            ("100.127.255.255", "100.128.0.0"),
            ("127.0.0.1", "128.0.0.0"),
            ("169.254.169.254", "169.255.0.0"),
            ("172.31.255.255", "172.32.0.0"),
            ("192.0.0.170", "192.0.1.0"),
            ("192.168.1.1", "192.169.0.0"),
            ("198.19.255.255", "198.20.0.0"),
            ("224.0.0.1", "223.255.255.255"),
            ("239.255.255.250", "8.8.8.8"),
            ("240.0.0.1", "1.1.1.1"),
            ("255.255.255.255", "93.184.215.14"),
            ("192.88.99.1", "192.88.100.0"),
        ];
        for (inside, outside) in cases {
            assert!(is_blocked(ip(inside)), "{inside} must be blocked");
            assert!(!is_blocked(ip(outside)), "{outside} must be allowed");
        }
        assert!(!is_blocked(ip("100.63.255.255")), "just below CGNAT");
        assert!(!is_blocked(ip("172.15.255.255")), "just below 172.16/12");
        assert!(!is_blocked(ip("198.17.255.255")), "just below 198.18/15");
    }

    #[test]
    fn ssrf_every_blocked_ipv6_range_is_refused() {
        let cases = [
            ("::ffff:0:a00:5", "::fffe:0:a00:5"),
            ("100::1", "100:0:0:1::1"),
            ("2001::a9fe:a9fe", "2001:1::1"),
            ("2002:a9fe:a9fe::", "2003::1"),
            ("2002:a00:5::1", "2001:db7:ffff::1"),
            ("fec0::1", "fbff::1"),
            ("feff::1", "2606:4700:4700::1111"),
        ];
        for (inside, outside) in cases {
            assert!(is_blocked(ip(inside)), "{inside} must be blocked");
            assert!(!is_blocked(ip(outside)), "{outside} must be allowed");
        }
        let cases = [
            "::",
            "::1",
            "fc00::1",
            "fdff:ffff::1",
            "fe80::1",
            "febf::1",
            "ff02::1",
            "64:ff9b::a00:1",
            "64:ff9b::808:808",
            "64:ff9b:1::1",
            "fd00:ec2::254",
        ];
        for blocked in cases {
            assert!(is_blocked(ip(blocked)), "{blocked} must be blocked");
        }
        for allowed in ["2606:4700:4700::1111", "2001:4860:4860::8888", "fbff::1"] {
            assert!(!is_blocked(ip(allowed)), "{allowed} must be allowed");
        }
    }

    #[test]
    fn ssrf_ipv4_mapped_ipv6_is_judged_as_its_ipv4() {
        for blocked in [
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.5",
            "::ffff:169.254.169.254",
            "::ffff:192.168.0.1",
            "::ffff:0.0.0.0",
        ] {
            assert!(is_blocked(ip(blocked)), "{blocked} must be blocked");
        }
        assert!(!is_blocked(ip("::ffff:8.8.8.8")));
    }

    #[test]
    fn ssrf_ipv4_compatible_ipv6_is_judged_as_its_ipv4() {
        for blocked in [
            "::127.0.0.1",
            "::10.0.0.5",
            "::169.254.169.254",
            "::0.0.0.2",
        ] {
            assert!(is_blocked(ip(blocked)), "{blocked} must be blocked");
        }
        assert!(!is_blocked(ip("::8.8.8.8")));
    }

    #[test]
    fn ssrf_nat64_is_refused_whatever_it_embeds() {
        assert!(is_blocked(ip("64:ff9b::7f00:1")), "embeds 127.0.0.1");
        assert!(is_blocked(ip("64:ff9b::808:808")), "embeds 8.8.8.8");
    }

    #[test]
    fn ssrf_the_aws_ipv6_metadata_address_is_refused() {
        assert!(is_blocked(ip("fd00:ec2::254")));
        assert!(is_blocked(ip("169.254.169.254")));
    }

    #[test]
    fn every_listed_network_is_well_formed() {
        for (net, len) in BLOCKED_V4 {
            assert!(Ipv4Net::new(net, len).is_ok(), "{net}/{len}");
        }
        for (net, len) in BLOCKED_V6 {
            assert!(Ipv6Net::new(net, len).is_ok(), "{net}/{len}");
        }
    }
}
