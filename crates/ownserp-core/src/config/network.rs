use std::net::{IpAddr, SocketAddr};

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

#[cfg(test)]
mod tests {
    use super::*;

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
