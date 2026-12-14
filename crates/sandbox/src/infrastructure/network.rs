use std::fs;

const IPV4_ROUTES: &str = "/proc/net/route";
const IPV6_ROUTES: &str = "/proc/net/ipv6_route";
const ANY_IPV4: &str = "00000000";
const ANY_IPV6: &str = "00000000000000000000000000000000";
const NO_PREFIX: &str = "00";
const LOOPBACK: &str = "lo";

/// Docker gives a container a default route unless all its networks are internal.
pub fn has_default_route() -> bool {
    let read = |path| fs::read_to_string(path).unwrap_or_default();
    ipv4_default(&read(IPV4_ROUTES)) || ipv6_default(&read(IPV6_ROUTES))
}

fn ipv4_default(table: &str) -> bool {
    table.lines().skip(1).any(|line| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        matches!(fields[..], [_, ANY_IPV4, _, _, _, _, _, ANY_IPV4, ..])
    })
}

fn ipv6_default(table: &str) -> bool {
    table.lines().any(|line| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        matches!(fields[..], [ANY_IPV6, NO_PREFIX, .., interface] if interface != LOOPBACK)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER: &str = "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n";

    #[test]
    fn a_bridge_network_has_an_ipv4_default_route_and_an_internal_one_does_not() {
        let subnet = "eth0\t000013AC\t00000000\t0001\t0\t0\t0\t0000FFFF\t0\t0\t0\n";
        let default = "eth0\t00000000\t010013AC\t0003\t0\t0\t0\t00000000\t0\t0\t0\n";
        assert!(!ipv4_default(&format!("{HEADER}{subnet}")));
        assert!(ipv4_default(&format!("{HEADER}{default}{subnet}")));
        assert!(!ipv4_default(HEADER) && !ipv4_default(""));
    }

    #[test]
    fn the_unreachable_ipv6_route_on_loopback_is_not_a_way_out() {
        let route = |interface: &str| {
            format!("{ANY_IPV6} 00 {ANY_IPV6} 00 {ANY_IPV6} ffffffff 00000001 00000000 00200200 {interface}\n")
        };
        assert!(!ipv6_default(&route("      lo")));
        assert!(ipv6_default(&route("    eth0")));
        assert!(!ipv6_default(""));
    }
}
