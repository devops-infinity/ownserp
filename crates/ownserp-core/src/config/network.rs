use std::net::{IpAddr, SocketAddr};

use super::SettingSource;
use super::profile::ProxyList;
use super::resolve::{Resolver, setting_env};
use crate::error::{Error, Result};

const MIN_TRUSTED_IPV4_PREFIX: u8 = 8;
const MIN_TRUSTED_IPV6_PREFIX: u8 = 16;
const QUIET_IPV4_PREFIX: u8 = 24;
const QUIET_IPV6_PREFIX: u8 = 48;
const NON_PUBLIC_BLOCKS: [&str; 7] = [
    "10.0.0.0/8",
    "172.16.0.0/12",
    "192.168.0.0/16",
    "127.0.0.0/8",
    "169.254.0.0/16",
    "fc00::/7",
    "fe80::/10",
];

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

pub fn bind_is_loopback(bind: &str) -> bool {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct IpNetwork {
    network: IpAddr,
    prefix: u8,
}

impl IpNetwork {
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let (address, prefix) = match text.split_once('/') {
            Some((address, prefix)) => (address.trim(), Some(prefix.trim())),
            None => (text.trim(), None),
        };
        let parsed: IpAddr = address.parse().ok()?;
        let full = if parsed.is_ipv4() { 32 } else { 128 };
        let prefix = match prefix {
            Some(prefix) => prefix.parse::<u8>().ok().filter(|prefix| *prefix <= full)?,
            None => full,
        };
        match parsed {
            IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
                Some(v4) => prefix.checked_sub(96).map(|prefix| Self {
                    network: IpAddr::V4(v4),
                    prefix,
                }),
                None => Some(Self {
                    network: parsed,
                    prefix,
                }),
            },
            IpAddr::V4(_) => Some(Self {
                network: parsed,
                prefix,
            }),
        }
    }

    const fn minimum_trusted_prefix(&self) -> u8 {
        match self.network {
            IpAddr::V4(_) => MIN_TRUSTED_IPV4_PREFIX,
            IpAddr::V6(_) => MIN_TRUSTED_IPV6_PREFIX,
        }
    }

    pub(crate) fn is_wide_public(&self) -> bool {
        let narrowest_quiet = match self.network {
            IpAddr::V4(_) => QUIET_IPV4_PREFIX,
            IpAddr::V6(_) => QUIET_IPV6_PREFIX,
        };
        self.prefix < narrowest_quiet
            && !NON_PUBLIC_BLOCKS.iter().any(|block| {
                IpNetwork::parse(block).is_some_and(|block| {
                    block.prefix <= self.prefix && block.contains(self.network)
                })
            })
    }

    pub(crate) fn contains(&self, address: IpAddr) -> bool {
        match (self.network, address.to_canonical()) {
            (IpAddr::V4(network), IpAddr::V4(address)) => {
                let mask = u32::MAX
                    .checked_shl(32 - u32::from(self.prefix))
                    .unwrap_or(0);
                u32::from(network) & mask == u32::from(address) & mask
            }
            (IpAddr::V6(network), IpAddr::V6(address)) => {
                let mask = u128::MAX
                    .checked_shl(128 - u32::from(self.prefix))
                    .unwrap_or(0);
                u128::from(network) & mask == u128::from(address) & mask
            }
            _ => false,
        }
    }
}

impl std::fmt::Display for IpNetwork {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}/{}", self.network, self.prefix)
    }
}

fn parse_networks<'a>(
    source: &str,
    entries: impl Iterator<Item = &'a str>,
) -> Result<Vec<IpNetwork>> {
    entries
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(|entry| trusted_network(source, entry))
        .collect()
}

fn trusted_network(source: &str, entry: &str) -> Result<IpNetwork> {
    let network = IpNetwork::parse(entry).ok_or_else(|| {
        Error::Config(format!(
            "{source} entry {entry:?} is not an IP address or a CIDR range such as 10.0.0.0/8 or fd00::/16"
        ))
    })?;
    let minimum = network.minimum_trusted_prefix();
    if network.prefix < minimum {
        return Err(Error::Config(format!(
            "{source} entry {entry:?} trusts /{} of the address space; a trusted proxy range needs a prefix of at least /{minimum}, because a wider range lets any caller choose its own X-Forwarded-For address",
            network.prefix
        )));
    }
    Ok(network)
}

pub(super) fn trusted_proxies(
    resolver: &mut Resolver<'_>,
    env: &impl Fn(&str) -> Option<String>,
    profile: Option<ProxyList>,
) -> Result<Vec<IpNetwork>> {
    let parsed = match setting_env(env, "trusted_proxies") {
        Some((var, raw)) => {
            resolver.record("trusted_proxies", SettingSource::Environment);
            parse_networks(var, raw.split(','))
        }
        None => match &profile {
            Some(ProxyList::Joined(raw)) => {
                resolver.record("trusted_proxies", SettingSource::Profile);
                parse_networks("trusted_proxies", raw.split(','))
            }
            Some(ProxyList::Entries(entries)) => {
                resolver.record("trusted_proxies", SettingSource::Profile);
                parse_networks("trusted_proxies", entries.iter().map(String::as_str))
            }
            None => {
                resolver.record("trusted_proxies", SettingSource::Default);
                Ok(Vec::new())
            }
        },
    };
    Ok(resolver
        .tolerate("trusted_proxies", parsed)?
        .unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::test_support::{base_overrides, load};

    #[test]
    fn trusted_proxies_come_from_the_environment_first() {
        let settings = load(
            "proxies-env",
            "trusted_proxies = [\"192.0.2.0/24\"]\n",
            &[(
                "OWNSERP_TRUSTED_PROXIES",
                " 10.0.0.0/8 , fd12::/16 ,127.0.0.1",
            )],
            base_overrides(),
        )
        .expect("settings");
        let proxies = settings.trusted_proxies();
        assert_eq!(proxies.len(), 3);
        assert!(proxies[0].contains("10.20.30.40".parse().expect("ip")));
        assert!(!proxies[0].contains("11.0.0.1".parse().expect("ip")));
        assert!(proxies[1].contains("fd12::1".parse().expect("ip")));
        assert!(proxies[2].contains("::ffff:127.0.0.1".parse().expect("ip")));
        assert!(!proxies[2].contains("127.0.0.2".parse().expect("ip")));
    }

    #[test]
    fn trusted_proxies_read_from_the_profile_as_a_list_or_a_string() {
        for (label, body) in [
            (
                "proxies-list",
                "trusted_proxies = [\"192.0.2.0/24\", \"::1\"]\n",
            ),
            (
                "proxies-string",
                "trusted_proxies = \"192.0.2.0/24, ::1\"\n",
            ),
        ] {
            let settings = load(label, body, &[], base_overrides()).expect("settings");
            let proxies = settings.trusted_proxies();
            assert_eq!(proxies.len(), 2, "{label}");
            assert!(proxies[0].contains("192.0.2.77".parse().expect("ip")));
            assert!(proxies[1].contains("::1".parse().expect("ip")));
        }
        let empty = load("proxies-none", "", &[], base_overrides()).expect("settings");
        assert!(empty.trusted_proxies().is_empty());
    }

    #[test]
    fn a_bad_trusted_proxy_entry_is_refused_by_name() {
        for (label, raw) in [
            ("proxies-word", "proxy.example"),
            ("proxies-prefix", "10.0.0.0/33"),
            ("proxies-v6-prefix", "fd00::/129"),
        ] {
            let error = load(
                label,
                "",
                &[("OWNSERP_TRUSTED_PROXIES", raw)],
                base_overrides(),
            )
            .expect_err("must fail");
            let text = error.to_string();
            assert!(text.contains("OWNSERP_TRUSTED_PROXIES"), "{text}");
            assert!(text.contains("CIDR"), "{text}");
        }
    }

    #[test]
    fn a_trusted_proxy_range_wider_than_the_minimum_is_refused_by_name() {
        for (raw, minimum) in [
            ("0.0.0.0/0", "/8"),
            ("10.0.0.0/7", "/8"),
            ("::/0", "/16"),
            ("2001::/15", "/16"),
            ("::ffff:0.0.0.0/96", "/8"),
        ] {
            let error = load(
                "proxies-wide",
                "",
                &[("OWNSERP_TRUSTED_PROXIES", raw)],
                base_overrides(),
            )
            .expect_err("must fail");
            let text = error.to_string();
            assert!(text.contains("OWNSERP_TRUSTED_PROXIES"), "{text}");
            assert!(text.contains(raw), "{text}");
            assert!(text.contains(&format!("at least {minimum}")), "{text}");
        }
        for raw in ["10.0.0.0/8", "fd00::/16", "::ffff:10.0.0.0/104"] {
            let settings = load(
                "proxies-narrow",
                "",
                &[("OWNSERP_TRUSTED_PROXIES", raw)],
                base_overrides(),
            )
            .expect("settings");
            assert_eq!(settings.trusted_proxies().len(), 1, "{raw}");
        }
    }

    #[test]
    fn a_zero_prefix_network_holds_every_address_of_its_family() {
        let any_ipv4 = IpNetwork::parse("0.0.0.0/0").expect("network");
        assert!(any_ipv4.contains("203.0.113.9".parse().expect("ip")));
        assert!(!any_ipv4.contains("2001:db8::1".parse().expect("ip")));
        assert_eq!(any_ipv4.to_string(), "0.0.0.0/0");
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
}
