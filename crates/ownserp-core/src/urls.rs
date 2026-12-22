use url::{Host, Url};

use crate::config::is_local_host;

const TRACKING_NAMES: [&str; 24] = [
    "_ga", "_gl", "_hsenc", "_hsmi", "dclid", "fbclid", "gbraid", "gclid", "gclsrc", "igshid",
    "mc_cid", "mc_eid", "mkt_tok", "msclkid", "ref_src", "ref_url", "s_cid", "spm", "trk",
    "ttclid", "twclid", "wbraid", "wt_mc", "yclid",
];
const TRACKING_PREFIXES: [&str; 2] = ["hsa_", "utm_"];
const AMP_SUFFIXES: [&str; 3] = ["/amp", "/amp.html", "/amp/"];

fn is_tracking_param(name: &str) -> bool {
    let lowered = name.to_ascii_lowercase();
    TRACKING_PREFIXES
        .iter()
        .any(|prefix| lowered.starts_with(prefix))
        || TRACKING_NAMES.binary_search(&lowered.as_str()).is_ok()
}

fn is_amp_param(name: &str, value: &str) -> bool {
    match name.to_ascii_lowercase().as_str() {
        "amp" => value != "0",
        "output" => value.eq_ignore_ascii_case("amp"),
        _ => false,
    }
}

fn strip_amp(path: &str) -> &str {
    let lowered = path.to_ascii_lowercase();
    AMP_SUFFIXES
        .iter()
        .find(|suffix| lowered.ends_with(*suffix))
        .and_then(|suffix| path.get(..path.len().saturating_sub(suffix.len())))
        .unwrap_or(path)
}

pub(crate) fn bare_host(parsed: &Url) -> String {
    let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
    match host.strip_prefix("www.") {
        Some(bare) => bare.to_owned(),
        None => host,
    }
}

pub(crate) fn dedupe_key(raw: &str) -> String {
    let trimmed = raw.trim();
    let Ok(parsed) = Url::parse(trimmed) else {
        return trimmed.to_lowercase();
    };
    if parsed.host_str().is_none() {
        return trimmed.to_lowercase();
    }
    let mut key = bare_host(&parsed);
    if let Some(port) = parsed.port() {
        key.push(':');
        key.push_str(&port.to_string());
    }
    let is_amp = parsed
        .query_pairs()
        .any(|(name, value)| is_amp_param(&name, &value))
        || key.starts_with("amp.");
    if let Some(rest) = key.strip_prefix("amp.") {
        key = rest.to_owned();
    }
    let path = if is_amp {
        strip_amp(parsed.path())
    } else {
        parsed.path()
    };
    key.push_str(path.trim_end_matches('/'));
    let mut parameters: Vec<(String, String)> = parsed
        .query_pairs()
        .filter(|(name, value)| !is_tracking_param(name) && !is_amp_param(name, value))
        .map(|(name, value)| (name.to_ascii_lowercase(), value.into_owned()))
        .collect();
    parameters.sort();
    for (index, (name, value)) in parameters.iter().enumerate() {
        key.push(if index == 0 { '?' } else { '&' });
        key.push_str(name);
        key.push('=');
        key.push_str(value);
    }
    key
}

/// What to say when Serper could not read a URL on this machine or a private network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LocalAddressAdvice {
    pub(crate) reason: String,
    pub(crate) next_step: String,
}

impl LocalAddressAdvice {
    pub(crate) fn remedy(&self) -> String {
        format!("{}; {}.", self.reason, self.next_step)
    }
}

pub(crate) fn local_address_advice(raw: &str) -> Option<LocalAddressAdvice> {
    let parsed = Url::parse(raw.trim()).ok()?;
    let host = match parsed.host()? {
        Host::Domain(name) => is_local_host(name).then(|| name.to_owned()),
        Host::Ipv4(address) => {
            let shown = address.to_string();
            (is_local_host(&shown) || address.octets().starts_with(&[0])).then_some(shown)
        }
        Host::Ipv6(address) => {
            let shown = address.to_string();
            (is_local_host(&shown) || address.is_unspecified()).then_some(shown)
        }
    }?;
    Some(LocalAddressAdvice {
        reason: format!(
            "Serper reads from the internet, so it cannot reach the local address {host}"
        ),
        next_step: format!(
            "read it from your own machine with `ownsearch fetch {}`",
            command_word(parsed.as_str())
        ),
    })
}

fn command_word(url: &str) -> String {
    let is_plain =
        |character: char| character.is_ascii_alphanumeric() || "/._-+:@%=,".contains(character);
    if url.chars().all(is_plain) {
        url.to_owned()
    } else {
        format!("'{}'", url.replace('\'', "%27").replace('`', "%60"))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum LinkTarget {
    Web(String),
    Other,
    Blocked,
}

pub(crate) fn link_target(raw: &str, page: Option<&Url>) -> LinkTarget {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return LinkTarget::Other;
    }
    let parsed = match Url::parse(trimmed) {
        Ok(parsed) => parsed,
        Err(url::ParseError::RelativeUrlWithoutBase) => match page.map(|base| base.join(trimmed)) {
            Some(Ok(joined)) => joined,
            _ => return LinkTarget::Other,
        },
        Err(_) => return LinkTarget::Blocked,
    };
    match parsed.scheme() {
        "http" | "https" if parsed.host_str().is_some() => {
            LinkTarget::Web(without_tracking(parsed))
        }
        "http" | "https" | "mailto" | "tel" => LinkTarget::Other,
        _ => LinkTarget::Blocked,
    }
}

fn without_tracking(mut parsed: Url) -> String {
    let pairs = parsed.query_pairs().count();
    let kept: Vec<(String, String)> = parsed
        .query_pairs()
        .filter(|(name, _)| !is_tracking_param(name))
        .map(|(name, value)| (name.into_owned(), value.into_owned()))
        .collect();
    if kept.len() != pairs {
        if kept.is_empty() {
            parsed.set_query(None);
        } else {
            parsed.query_pairs_mut().clear().extend_pairs(kept);
        }
    }
    parsed.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tracking_list_is_sorted_and_lowercase() {
        assert!(TRACKING_NAMES.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(
            TRACKING_NAMES
                .iter()
                .all(|name| name.to_ascii_lowercase() == *name)
        );
        assert!(is_tracking_param("UTM_Source"));
        assert!(is_tracking_param("hsa_cam"));
        assert!(!is_tracking_param("page"));
    }

    #[test]
    fn copies_of_one_page_share_a_key() {
        let plain = dedupe_key("https://example.com/guide");
        for copy in [
            "https://www.example.com/guide/",
            "https://EXAMPLE.com/guide?utm_source=news&fbclid=abc",
            "https://example.com:443/guide",
            "http://example.com/guide",
            "https://example.com/guide/amp?amp=1",
            "https://amp.example.com/guide/amp",
            " https://example.com/guide?gclid=1 ",
        ] {
            assert_eq!(dedupe_key(copy), plain, "{copy}");
        }
    }

    #[test]
    fn different_pages_keep_different_keys() {
        let plain = dedupe_key("https://example.com/guide");
        for other in [
            "https://example.com/guide?page=2",
            "https://example.com:8443/guide",
            "https://docs.example.com/guide",
            "https://example.com/guide/amplifiers",
            "https://example.com/guide?amp=0",
        ] {
            assert_ne!(dedupe_key(other), plain, "{other}");
        }
        assert_eq!(
            dedupe_key("https://example.com/a?b=2&A=1"),
            "example.com/a?a=1&b=2"
        );
        assert_eq!(dedupe_key("not a url"), "not a url");
    }

    #[test]
    fn a_local_url_names_its_host_and_a_command_that_can_read_it() {
        for (url, host, command) in [
            (
                "http://localhost:3000",
                "localhost",
                "`ownsearch fetch http://localhost:3000/`",
            ),
            (
                "http://192.168.1.5:8080/a?b=1&c='`",
                "192.168.1.5",
                "`ownsearch fetch 'http://192.168.1.5:8080/a?b=1&c=%27%60'`",
            ),
            ("http://[::1]/", "::1", "`ownsearch fetch 'http://[::1]/'`"),
            (
                "http://nas.lan/",
                "nas.lan",
                "`ownsearch fetch http://nas.lan/`",
            ),
            (
                "http://0.0.0.0/",
                "0.0.0.0",
                "`ownsearch fetch http://0.0.0.0/`",
            ),
        ] {
            let found = local_address_advice(url).expect(url);
            assert!(
                found.reason.ends_with(&format!("the local address {host}")),
                "{found:?}"
            );
            assert!(found.next_step.ends_with(command), "{found:?}");
        }
        for url in ["https://example.org/x", "http://8.8.8.8/", "not a url"] {
            assert_eq!(local_address_advice(url), None, "{url}");
        }
    }

    #[test]
    fn a_page_link_is_made_absolute_and_loses_its_tracking_parameters() {
        let page = Url::parse("https://example.com/docs/guide").ok();
        let page = page.as_ref();
        assert_eq!(
            link_target("../about?utm_source=x&id=7", page),
            LinkTarget::Web("https://example.com/about?id=7".to_owned())
        );
        assert_eq!(
            link_target("https://other.org/a?fbclid=1", page),
            LinkTarget::Web("https://other.org/a".to_owned())
        );
        assert_eq!(
            link_target("https://other.org/a?b=%20c", page),
            LinkTarget::Web("https://other.org/a?b=%20c".to_owned())
        );
        assert_eq!(link_target("#part", page), LinkTarget::Other);
        assert_eq!(link_target("mailto:a@example.com", page), LinkTarget::Other);
        assert_eq!(link_target("/x", None), LinkTarget::Other);
        assert_eq!(
            link_target("javascript:alert(1)", page),
            LinkTarget::Blocked
        );
        assert_eq!(link_target("data:text/html,x", page), LinkTarget::Blocked);
        for unparsable in [
            "javascript://[%0aalert(1)",
            "JavaScript://[x",
            "https://[bad",
        ] {
            assert_eq!(
                link_target(unparsable, page),
                LinkTarget::Blocked,
                "{unparsable}"
            );
        }
    }
}
