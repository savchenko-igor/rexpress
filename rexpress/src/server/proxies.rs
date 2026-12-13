use std::net::{IpAddr, SocketAddr};

#[derive(Default)]
pub(super) struct TrustedProxies(Vec<Network>);

struct Network {
    addr: IpAddr,
    prefix: u32,
}

impl TrustedProxies {
    pub fn new<S: AsRef<str>>(entries: impl IntoIterator<Item = S>) -> Self {
        let parse = |entry: S| {
            let entry = entry.as_ref().trim();
            Network::parse(entry).unwrap_or_else(|| {
                panic!("set_trusted_proxies: {entry:?} is neither an IP address nor a network such as 10.0.0.0/8")
            })
        };
        Self(entries.into_iter().map(parse).collect())
    }

    pub fn trusts(&self, ip: IpAddr) -> bool {
        self.0.iter().any(|network| network.contains(ip))
    }

    pub fn client_ip(&self, peer: IpAddr, forwarded_for: Option<&str>) -> IpAddr {
        let mut client = peer;
        for entry in forwarded_for.unwrap_or_default().rsplit(',') {
            if !self.trusts(client) {
                break;
            }
            match parse_forwarded(entry.trim()) {
                Some(ip) => client = ip,
                None => break,
            }
        }
        client
    }
}

impl Network {
    fn parse(text: &str) -> Option<Self> {
        let (addr, prefix) = match text.split_once('/') {
            Some((addr, prefix)) => (addr.parse::<IpAddr>().ok()?, Some(prefix.parse::<u32>().ok()?)),
            None => (text.parse::<IpAddr>().ok()?.to_canonical(), None),
        };
        let bits = if addr.is_ipv4() { 32 } else { 128 };
        let prefix = prefix.unwrap_or(bits);
        (prefix <= bits).then_some(Self { addr, prefix })
    }

    fn contains(&self, ip: IpAddr) -> bool {
        let same_prefix = |net: u128, ip: u128, bits: u32| {
            let shift = bits - self.prefix;
            net.checked_shr(shift).unwrap_or(0) == ip.checked_shr(shift).unwrap_or(0)
        };
        match (self.addr, ip.to_canonical()) {
            (IpAddr::V4(net), IpAddr::V4(ip)) => same_prefix(u32::from(net).into(), u32::from(ip).into(), 32),
            (IpAddr::V6(net), IpAddr::V6(ip)) => same_prefix(net.into(), ip.into(), 128),
            _ => false,
        }
    }
}

fn parse_forwarded(entry: &str) -> Option<IpAddr> {
    let ip = entry.parse::<IpAddr>().or_else(|_| entry.parse::<SocketAddr>().map(|addr| addr.ip()));
    ip.ok().map(|ip| ip.to_canonical())
}

#[cfg(test)]
mod tests {
    use std::panic;

    use super::*;

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    #[test]
    fn addresses_and_networks_are_matched() {
        let proxies = TrustedProxies::new(["127.0.0.1", "10.0.0.0/8", " 192.168.1.0/24 ", "fd00::/8", "::1"]);
        for trusted in ["127.0.0.1", "10.1.2.3", "10.255.255.255", "192.168.1.7", "fd12::1", "::1", "::ffff:10.0.0.1"] {
            assert!(proxies.trusts(ip(trusted)), "{trusted}");
        }
        for untrusted in ["127.0.0.2", "11.0.0.1", "192.168.2.7", "fe80::1", "::2", "8.8.8.8"] {
            assert!(!proxies.trusts(ip(untrusted)), "{untrusted}");
        }
        assert!(TrustedProxies::new(["0.0.0.0/0"]).trusts(ip("8.8.8.8")), "/0 is every IPv4 address");
        assert!(TrustedProxies::new(["::/0"]).trusts(ip("2001:db8::1")));
        assert!(!TrustedProxies::new(["::/0"]).trusts(ip("8.8.8.8")), "IPv6 networks hold no IPv4 address");
        assert!(TrustedProxies::new(["::ffff:10.0.0.1"]).trusts(ip("10.0.0.1")));
        assert!(!TrustedProxies::default().trusts(ip("127.0.0.1")));
    }

    #[test]
    fn an_entry_that_is_not_an_address_panics() {
        for entry in ["localhost", "10.0.0.0/33", "::/129", "10.0.0.0/", "/8", "10.0.0/8", ""] {
            let caught = panic::catch_unwind(|| TrustedProxies::new([entry]));
            assert!(caught.is_err(), "{entry:?}");
        }
    }

    #[test]
    fn the_client_is_the_first_untrusted_address_from_the_right() {
        let proxies = TrustedProxies::new(["127.0.0.1", "10.0.0.0/8"]);
        let client = |peer: &str, forwarded_for: Option<&str>| proxies.client_ip(ip(peer), forwarded_for);

        assert_eq!(client("127.0.0.1", None), ip("127.0.0.1"), "a proxy that forwards nothing");
        assert_eq!(client("127.0.0.1", Some("203.0.113.7")), ip("203.0.113.7"));
        assert_eq!(client("127.0.0.1", Some("6.6.6.6, 203.0.113.7, 10.0.0.5")), ip("203.0.113.7"));
        assert_eq!(client("127.0.0.1", Some("10.0.0.9,10.0.0.5")), ip("10.0.0.9"), "only proxies: the leftmost");
        assert_eq!(client("127.0.0.1", Some("203.0.113.7:4711")), ip("203.0.113.7"), "a port is dropped");
        assert_eq!(client("127.0.0.1", Some("[2001:db8::7]:4711")), ip("2001:db8::7"));
        assert_eq!(client("127.0.0.1", Some("::ffff:203.0.113.7")), ip("203.0.113.7"));
        assert_eq!(client("127.0.0.1", Some("unknown, 10.0.0.5")), ip("10.0.0.5"), "garbage ends the search");
        assert_eq!(client("127.0.0.1", Some("")), ip("127.0.0.1"));
    }
}
