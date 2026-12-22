use std::net::{IpAddr, Ipv6Addr, SocketAddr};

use axum::http::uri::Authority;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HostIdentity {
    pub(crate) host: String,
    pub(crate) port: Option<u16>,
}

pub(crate) fn parse_host(value: &str) -> Option<HostIdentity> {
    let authority: Authority = value.parse().ok()?;
    if authority.as_str().contains('@') {
        return None;
    }
    let raw = authority.host();
    let host = raw
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(raw);
    let host = host.to_ascii_lowercase();
    if host.is_empty() {
        return None;
    }
    Some(HostIdentity {
        host,
        port: authority.port_u16(),
    })
}

pub(super) fn is_host_entry(entry: &str) -> bool {
    let Ok(authority) = entry.parse::<Authority>() else {
        return false;
    };
    let host = authority.host();
    let Some(rest) = entry.strip_prefix(host) else {
        return false;
    };
    // The URI parser keeps a bad port as "no port", which would match every port.
    let is_port_valid = rest.is_empty()
        || rest
            .strip_prefix(':')
            .is_some_and(|port| port.parse::<u16>().is_ok());
    let host_ok = match host
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
    {
        Some(address) => address.parse::<Ipv6Addr>().is_ok(),
        None => {
            !host.is_empty()
                && host
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_'))
        }
    };
    is_port_valid && host_ok
}

pub(crate) fn bind_host(bind: &str) -> &str {
    let bind = bind.trim();
    if let Some(rest) = bind.strip_prefix('[') {
        return rest.split(']').next().unwrap_or(rest);
    }
    if bind.parse::<IpAddr>().is_ok() {
        return bind;
    }
    bind.rsplit_once(':').map_or(bind, |(host, _)| host)
}

pub(crate) fn bind_is_loopback(bind: &str) -> bool {
    let trimmed = bind.trim();
    if let Ok(address) = trimmed.parse::<SocketAddr>() {
        return address.ip().to_canonical().is_loopback();
    }
    let host = bind_host(trimmed);
    match host.parse::<IpAddr>() {
        Ok(address) => address.to_canonical().is_loopback(),
        Err(_) => host.eq_ignore_ascii_case("localhost"),
    }
}

const LOCAL_NAMES: [&str; 8] = [
    "localhost",
    "localdomain",
    "local",
    "lan",
    "home",
    "corp",
    "internal",
    "home.arpa",
];

/// Whether a host, without its port or brackets, is an address or a name of this machine or a private network.
pub fn is_local_host(host: &str) -> bool {
    if let Ok(address) = host.parse::<IpAddr>() {
        return is_local_address(address);
    }
    let name = host.strip_suffix('.').unwrap_or(host).to_ascii_lowercase();
    let is_under = |local: &&str| {
        name.strip_suffix(*local)
            .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
    };
    is_plain_name(&name) && (!name.contains('.') || LOCAL_NAMES.iter().any(is_under))
}

/// A bare number such as `0x08080808` is a public IPv4 address to many clients, so it is no name.
fn is_plain_name(name: &str) -> bool {
    let is_number = name.bytes().all(|byte| byte.is_ascii_digit())
        || name
            .strip_prefix("0x")
            .is_some_and(|digits| digits.bytes().all(|byte| byte.is_ascii_hexdigit()));
    !is_number
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_'))
}

fn is_local_address(address: IpAddr) -> bool {
    match address.to_canonical() {
        IpAddr::V4(address) => {
            let [first, second, ..] = address.octets();
            let is_carrier_shared = first == 100 && (64..128).contains(&second);
            address.is_loopback()
                || address.is_private()
                || address.is_link_local()
                || is_carrier_shared
        }
        IpAddr::V6(address) => {
            address.is_loopback() || address.is_unique_local() || address.is_unicast_link_local()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_rule_tells_a_local_host_from_a_public_one() {
        for host in [
            "127.0.0.1",
            "127.8.9.1",
            "::1",
            "10.0.0.5",
            "172.16.4.2",
            "192.168.1.5",
            "169.254.169.254",
            "100.64.0.1",
            "100.127.255.254",
            "fd00::1",
            "fe80::1",
            "::ffff:10.1.2.3",
            "localhost",
            "LOCALHOST.",
            "app.localhost",
            "intranet",
            "printer.local",
            "nas.lan",
            "media.home",
            "router.home.arpa",
            "db.Internal",
            "git.corp",
            "box.localdomain",
        ] {
            assert!(is_local_host(host), "{host}");
        }
        for host in [
            "",
            ".",
            "example.com",
            "8.8.8.8",
            "0.0.0.0",
            "::",
            "172.32.0.1",
            "100.63.0.1",
            "100.128.0.1",
            "2606:4700::1111",
            "::ffff:8.8.8.8",
            "localhost.example.org",
            "local.example.com",
            "internalnews.com",
            "192.168.1.5.example.com",
            "not.alocal",
            "134744072",
            "0x08080808",
            "0X08080808.",
            "010.0.0.1",
            "example\u{3002}com",
            "nas%2eexample",
            "fe80::1%en0",
        ] {
            assert!(!is_local_host(host), "{host}");
        }
    }

    #[test]
    fn one_loopback_rule_reads_every_bind_spelling() {
        for (bind, loopback) in [
            ("::1", true),
            ("[::1]:1", true),
            ("127.0.0.1:1", true),
            ("127.0.0.2:1", true),
            ("[::ffff:127.0.0.1]:1", true),
            ("localhost:1", true),
            ("LOCALHOST:1", true),
            ("[::1]", true),
            ("127.0.0.1", true),
            ("0.0.0.0:1", false),
            ("[::]:1", false),
            ("10.0.0.5:1", false),
            ("localhost.example:1", false),
            ("example.com:1", false),
        ] {
            assert_eq!(bind_is_loopback(bind), loopback, "{bind}");
        }
        assert_eq!(bind_host("::1"), "::1");
        assert_eq!(bind_host("[::1]:8777"), "::1");
        assert_eq!(bind_host("localhost:8777"), "localhost");
        assert_eq!(bind_host("0.0.0.0"), "0.0.0.0");
    }

    #[test]
    fn a_host_entry_is_a_name_or_address_with_an_optional_port() {
        for entry in [
            "api.example.com",
            "api.example.com:443",
            "my_host",
            "127.0.0.1",
            "[::1]",
            "[2001:db8::1]:8777",
        ] {
            assert!(is_host_entry(entry), "{entry}");
        }
        for entry in [
            "https://api.example.com",
            "api.example.com/",
            "api.example.com:",
            "api.example.com:https",
            "api.example.com:70000",
            "*.example.com",
            "::1",
            "[example.com]",
            "user@api.example.com",
            ":443",
            "has space",
        ] {
            assert!(!is_host_entry(entry), "{entry}");
        }
    }
}
