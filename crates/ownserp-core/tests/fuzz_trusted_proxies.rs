#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "a fuzz property fails loudly on any value it did not expect"
)]

#[path = "../src/ledger/scratch.rs"]
mod scratch;

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::Path;
use std::sync::LazyLock;

use ownserp_core::{Error, Overrides, SettingSource, Settings};
use proptest::prelude::*;
use scratch::ScratchDir;

const CASES: u32 = 2500;
const VARIABLE: &str = "OWNSERP_TRUSTED_PROXIES";
const MIN_IPV4_PREFIX: u8 = 8;
const MIN_IPV6_PREFIX: u8 = 16;

static SCRATCH: LazyLock<ScratchDir> = LazyLock::new(|| {
    let dir = ScratchDir::new("fuzz-trusted-proxies");
    std::fs::write(dir.join("profile.toml"), "").expect("profile");
    dir
});

fn overrides(dir: &Path) -> Overrides {
    Overrides {
        profile: Some(dir.join("profile.toml")),
        ledger_dir: Some(dir.join("ledger")),
        ..Overrides::default()
    }
}

fn environment(raw: String) -> impl Fn(&str) -> Option<String> {
    move |name| match name {
        "SERPER_API_KEY" => Some("fuzz-key".to_owned()),
        VARIABLE => Some(raw.clone()),
        _ => None,
    }
}

fn proxies_row(settings: &Settings) -> (String, SettingSource) {
    let row = settings
        .describe()
        .into_iter()
        .find(|row| row.name == "trusted_proxies")
        .expect("trusted_proxies row");
    (row.value, row.source)
}

#[derive(Debug, Clone)]
struct Entry {
    text: String,
    shown: Option<String>,
}

fn v4_entry() -> impl Strategy<Value = Entry> {
    (any::<u32>(), prop::option::of(0u8..=40)).prop_map(|(bits, prefix)| {
        let address = Ipv4Addr::from(bits);
        let text = prefix.map_or_else(|| address.to_string(), |p| format!("{address}/{p}"));
        let shown = match prefix {
            None => Some(format!("{address}/32")),
            Some(p) if (MIN_IPV4_PREFIX..=32).contains(&p) => Some(format!("{address}/{p}")),
            Some(_) => None,
        };
        Entry { text, shown }
    })
}

fn v6_entry() -> impl Strategy<Value = Entry> {
    (
        prop_oneof![
            3 => any::<u128>(),
            1 => any::<u32>().prop_map(|v4| 0xffff_0000_0000 | u128::from(v4)),
        ],
        prop::option::of(0u8..=140),
    )
        .prop_map(|(bits, prefix)| {
            let address = Ipv6Addr::from(bits);
            let text = prefix.map_or_else(|| address.to_string(), |p| format!("{address}/{p}"));
            let full = prefix.unwrap_or(128);
            let shown = if full > 128 {
                None
            } else {
                match address.to_ipv4_mapped() {
                    Some(v4) => full
                        .checked_sub(96)
                        .filter(|p| *p >= MIN_IPV4_PREFIX)
                        .map(|p| format!("{v4}/{p}")),
                    None => (full >= MIN_IPV6_PREFIX).then(|| format!("{address}/{full}")),
                }
            };
            Entry { text, shown }
        })
}

fn junk_entry() -> impl Strategy<Value = Entry> {
    prop_oneof![
        "[0-9./:a-fA-F]{1,20}",
        "[^,]{1,20}",
        Just("10.0.0.0/-1".to_owned()),
        Just("10.0.0.0/".to_owned()),
        Just("/8".to_owned()),
        Just("::ffff:10.0.0.1/95".to_owned()),
        Just("[::1]".to_owned()),
        Just("0.0.0.0/0".to_owned()),
        Just("::/0".to_owned()),
        Just("10.0.0.0/7".to_owned()),
        Just("2001:db8::/15".to_owned()),
        Just("10.0.0.1:80".to_owned()),
    ]
    .prop_filter("a blank entry is skipped, not judged", |text| {
        !text.trim().is_empty()
    })
    .prop_map(|text| {
        let shown = expected_display(text.trim());
        Entry { text, shown }
    })
}

fn expected_display(text: &str) -> Option<String> {
    let (address, prefix) = match text.split_once('/') {
        Some((address, prefix)) => (address.trim(), Some(prefix.trim())),
        None => (text, None),
    };
    let parsed: IpAddr = address.parse().ok()?;
    let full = if parsed.is_ipv4() { 32 } else { 128 };
    let prefix = match prefix {
        Some(prefix) => prefix.parse::<u8>().ok().filter(|p| *p <= full)?,
        None => full,
    };
    match parsed {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => prefix
                .checked_sub(96)
                .filter(|p| *p >= MIN_IPV4_PREFIX)
                .map(|p| format!("{v4}/{p}")),
            None => (prefix >= MIN_IPV6_PREFIX).then(|| format!("{v6}/{prefix}")),
        },
        IpAddr::V4(v4) => (prefix >= MIN_IPV4_PREFIX).then(|| format!("{v4}/{prefix}")),
    }
}

fn entry() -> impl Strategy<Value = Entry> {
    prop_oneof![3 => v4_entry(), 3 => v6_entry(), 1 => junk_entry()]
}

fn padded_list() -> impl Strategy<Value = (Vec<Entry>, String)> {
    prop::collection::vec(
        (
            entry(),
            "[ \t]{0,2}",
            "[ \t]{0,2}",
            prop::bool::weighted(0.1),
        ),
        1..6,
    )
    .prop_map(|items| {
        let mut parts = Vec::new();
        let mut entries = Vec::new();
        for (entry, before, after, blank_after) in items {
            parts.push(format!("{before}{}{after}", entry.text));
            if blank_after {
                parts.push(" ".to_owned());
            }
            entries.push(entry);
        }
        (entries, parts.join(","))
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(CASES))]

    #[test]
    fn any_text_loads_without_panic_and_never_half_applies(raw in "(?s).{0,200}") {
        let (settings, problems) =
            Settings::load_tolerant_with(overrides(&SCRATCH), environment(raw.clone())).unwrap();
        let (shown, source) = proxies_row(&settings);
        let strict = Settings::load_with(overrides(&SCRATCH), environment(raw.clone()));
        match strict {
            Ok(_) => {
                prop_assert!(problems.is_empty(), "{:?}", problems);
                prop_assert!(source == SettingSource::Environment || raw.trim().is_empty());
            }
            Err(Error::Config(text)) => {
                prop_assert!(text.contains(VARIABLE), "{}", text);
                prop_assert_eq!(problems.len(), 1);
                prop_assert_eq!(source, SettingSource::Fallback);
                prop_assert_eq!(shown, "<none>");
            }
            Err(other) => prop_assert!(false, "unexpected error kind: {other:?}"),
        }
    }

    #[test]
    fn a_list_of_networks_loads_exactly_its_members((entries, raw) in padded_list()) {
        let (settings, problems) =
            Settings::load_tolerant_with(overrides(&SCRATCH), environment(raw.clone())).unwrap();
        let (shown, source) = proxies_row(&settings);
        let expected: Option<Vec<String>> = entries.iter().map(|entry| entry.shown.clone()).collect();
        match expected {
            Some(networks) => {
                prop_assert!(problems.is_empty(), "{:?} for {:?}", problems, raw);
                prop_assert_eq!(source, SettingSource::Environment);
                prop_assert_eq!(shown, networks.join(", "), "{:?}", raw);
            }
            None => {
                prop_assert_eq!(problems.len(), 1, "{:?}", raw);
                prop_assert!(problems[0].contains(VARIABLE), "{}", problems[0]);
                prop_assert_eq!(source, SettingSource::Fallback);
                prop_assert_eq!(shown, "<none>");
            }
        }
    }
}
