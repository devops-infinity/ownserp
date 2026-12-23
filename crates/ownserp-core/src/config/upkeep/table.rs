use super::edit::{GoneKey, OldDefault, Release, Table};

const V6_0_0: Release = Release {
    version: "6.0.0",
    at: "2026-12-22T14:07:26Z",
};

/// Everything that an earlier release wrote or read in the profile and today's release does not.
pub(crate) const TABLE: Table = Table {
    form_key: "version",
    form: 1,
    gone_keys: GONE_KEYS,
    old_defaults: OLD_DEFAULTS,
};

const GONE_KEYS: &[GoneKey] = &[
    GoneKey {
        key: "qps",
        gone_in: "2.0.0",
        new_key: None,
        why: "ownserp does not hold back requests to Serper",
        step: "",
    },
    GoneKey {
        key: "http_qps",
        gone_in: "2.0.0",
        new_key: None,
        why: "ownserp does not limit requests",
        step: "",
    },
    GoneKey {
        key: "trusted_proxies",
        gone_in: "3.0.0",
        new_key: None,
        why: "the server reads each client address from its own TCP connection",
        step: "",
    },
    GoneKey {
        key: "require_token",
        gone_in: "4.0.0",
        new_key: None,
        why: "serve --http now requires a bearer token on every bind, loopback included",
        step: "run ownserp token create <name> and give the token to each HTTP client, or connect the client over stdio (ownserp serve without --http), which needs no token",
    },
    GoneKey {
        key: "rate_limit_per_minute",
        gone_in: "8.0.0",
        new_key: None,
        why: "ownserp does not limit requests",
        step: "",
    },
];

const OLD_DEFAULTS: &[OldDefault] = &[
    OldDefault {
        key: "cache_ttl_secs",
        value: "0",
        until: V6_0_0,
        new_value: None,
        why: "0 was the default until 6.0.0, and today it is 6 hours",
    },
    // 900 was never a default: it is how a profile turned the cache on while it was off by default.
    OldDefault {
        key: "cache_ttl_secs",
        value: "900",
        until: V6_0_0,
        new_value: None,
        why: "it turned the cache on while it was off by default, until 6.0.0, and today it is on for 6 hours",
    },
];

/// The entry of a profile key that an earlier release read and today's does not.
pub(crate) fn gone_key(key: &str) -> Option<&'static GoneKey> {
    GONE_KEYS.iter().find(|gone| gone.key == key)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::config::Overrides;
    use crate::config::test_support::load_overrides;
    use crate::utc::parse_rfc3339;

    /// Every profile key with every default it ever had, as `ownserp config show` prints it. A row is only ever added.
    const EVERY_DEFAULT: &[(&str, &str)] = &[
        ("pack", "starter"),
        ("usd_per_1k", "<unset; the starter pack rate $1.00 applies>"),
        ("qps", "the rate of the pack"),
        ("cache_ttl_secs", "0"),
        ("cache_ttl_secs", "21600"),
        ("cache_max_bytes", "16777216"),
        ("ledger_dir", "/home/you/.local/share/ownserp/ledger"),
        ("per_call_credit_ceiling", "<unset>"),
        ("session_budget_credits", "<unset>"),
        ("enable_batch", "false"),
        ("enable_batch", "true"),
        ("http", "false"),
        ("bind", "127.0.0.1:8777"),
        ("request_timeout_secs", "30"),
        ("http_qps", "<unset>"),
        (
            "allowed_hosts",
            "<local addresses, local names, and the bind address>",
        ),
        ("trusted_proxies", "<unset>"),
        ("default_freshness", "year"),
        ("auto_resolve_links", "true"),
        ("allowed_tools", "<every tool the other settings turn on>"),
        ("require_token", "true"),
        (
            "token_store",
            "/home/you/.config/ownserp/tokens.json (not present)",
        ),
        ("rate_limit_per_minute", "600"),
    ];

    /// Keys that open or close access or name data: an old default of one stays in the file.
    const KEYS_THAT_STAY: &[&str] = &[
        "allowed_hosts",
        "allowed_tools",
        "bind",
        "enable_batch",
        "http",
        "ledger_dir",
        "token_store",
    ];

    fn todays_defaults() -> BTreeSet<(&'static str, String)> {
        load_overrides(Overrides::default(), &[("HOME", "/home/you")])
            .expect("the defaults load")
            .describe()
            .into_iter()
            .filter_map(|row| row.profile_key.map(|key| (key, row.value)))
            .collect()
    }

    #[test]
    fn every_key_and_default_of_an_earlier_release_has_its_entry() {
        let today = todays_defaults();
        for (key, default) in &today {
            assert!(
                EVERY_DEFAULT.contains(&(*key, default)),
                "{key} = {default} is new: add it to EVERY_DEFAULT, keep the row of the old default, and give that one its entry in OLD_DEFAULTS"
            );
        }
        for (key, default) in EVERY_DEFAULT {
            let is_known_today = today.iter().any(|(known, _)| known == key);
            let is_covered = if is_known_today {
                today.contains(&(*key, (*default).to_owned()))
                    || KEYS_THAT_STAY.contains(key)
                    || OLD_DEFAULTS
                        .iter()
                        .any(|old| old.key == *key && old.value.trim_matches('"') == *default)
            } else {
                gone_key(key).is_some()
            };
            assert!(
                is_covered,
                "{key} = {default} is from an earlier release: a key that is gone or renamed needs its entry in GONE_KEYS, and a changed default its entry in OLD_DEFAULTS"
            );
        }
    }

    #[test]
    fn no_entry_touches_a_key_of_today_it_should_not() {
        let today = todays_defaults();
        let is_known = |key: &str| today.iter().any(|(known, _)| *known == key);
        for gone in GONE_KEYS {
            assert!(!is_known(gone.key), "{} is a key of today", gone.key);
            assert!(gone.new_key.is_none_or(is_known), "{}", gone.key);
        }
        for old in OLD_DEFAULTS {
            assert!(is_known(old.key), "{}", old.key);
            assert!(
                old.new_value.is_some() || !KEYS_THAT_STAY.contains(&old.key),
                "{} decides about access or names data, so its line is never dropped",
                old.key
            );
            assert!(
                !today.contains(&(old.key, old.value.trim_matches('"').to_owned())),
                "{} = {} is the default of today",
                old.key,
                old.value
            );
            assert!(parse_rfc3339(old.until.at).is_some(), "{}", old.until.at);
        }
    }
}
