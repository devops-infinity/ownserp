use std::collections::{BTreeMap, BTreeSet};

use url::Url;

use super::passages::{keyword_hits, keywords, required_hits};
use crate::projection::{ResearchHit, is_google_redirect};
use crate::tools::args::ResearchAngle;

const FUSION_RANK_OFFSET: f64 = 60.0;
pub(crate) const PAGES_PER_HOST: usize = 2;
const MAX_REPLACEMENT_PAGES: usize = 3;
const GOOGLE_REDIRECT_PATH: &str = "/goto";

#[derive(Debug, Clone)]
pub(crate) struct Candidate {
    pub(crate) hit: ResearchHit,
    pub(crate) angle: ResearchAngle,
    pub(crate) found_by: Vec<ResearchAngle>,
    score: f64,
}

#[derive(Debug)]
pub(crate) struct Merged {
    pub(crate) candidates: Vec<Candidate>,
    pub(crate) results_seen: usize,
}

pub(crate) fn merge(found: &[(ResearchAngle, Vec<ResearchHit>)]) -> Merged {
    let mut order: Vec<String> = Vec::new();
    let mut by_key: BTreeMap<String, Candidate> = BTreeMap::new();
    let mut results_seen = 0usize;
    for (angle, hits) in found {
        for (rank, hit) in hits.iter().enumerate() {
            results_seen = results_seen.saturating_add(1);
            let weight = 1.0 / (FUSION_RANK_OFFSET + rank as f64 + 1.0);
            let key = crate::urls::dedupe_key(&hit.url);
            if let Some(existing) = by_key.get_mut(&key) {
                existing.score += weight;
                if !existing.found_by.contains(angle) {
                    existing.found_by.push(*angle);
                }
                fill_gaps(&mut existing.hit, hit);
                continue;
            }
            order.push(key.clone());
            by_key.insert(
                key,
                Candidate {
                    hit: hit.clone(),
                    angle: *angle,
                    found_by: vec![*angle],
                    score: weight,
                },
            );
        }
    }
    let mut ranked: Vec<(usize, Candidate)> = order
        .into_iter()
        .enumerate()
        .filter_map(|(position, key)| by_key.remove(&key).map(|candidate| (position, candidate)))
        .collect();
    ranked.sort_by(|(left_position, left), (right_position, right)| {
        right
            .score
            .total_cmp(&left.score)
            .then(left_position.cmp(right_position))
    });
    Merged {
        candidates: ranked.into_iter().map(|(_, candidate)| candidate).collect(),
        results_seen,
    }
}

fn fill_gaps(kept: &mut ResearchHit, other: &ResearchHit) {
    for (slot, offered) in [
        (&mut kept.title, &other.title),
        (&mut kept.snippet, &other.snippet),
        (&mut kept.date, &other.date),
    ] {
        if slot.is_none() {
            slot.clone_from(offered);
        }
    }
}

pub(crate) fn host_of(url: &str) -> String {
    Url::parse(url.trim())
        .map(|parsed| crate::urls::bare_host(&parsed))
        .unwrap_or_default()
}

// Hosts that share a registrable domain, such as docs.python.org and python.org, are one origin.
pub(crate) fn origin_of(host: &str) -> String {
    let bare = host.trim().trim_matches('.').to_ascii_lowercase();
    let is_address = bare
        .trim_start_matches('[')
        .trim_end_matches(']')
        .parse::<std::net::IpAddr>()
        .is_ok();
    if is_address {
        return bare;
    }
    psl::domain_str(&bare).map_or_else(|| bare.clone(), str::to_owned)
}

pub(crate) fn host_count(candidates: &[Candidate]) -> usize {
    candidates
        .iter()
        .map(|candidate| host_of(&candidate.hit.url))
        .filter(|host| !host.is_empty())
        .collect::<BTreeSet<String>>()
        .len()
}

pub(crate) fn keep_related(
    question: &str,
    candidates: Vec<Candidate>,
    max_sources: usize,
) -> (Vec<Candidate>, usize) {
    let words = keywords(question);
    let total = candidates.len();
    let hits: Vec<usize> = candidates
        .iter()
        .map(|candidate| keyword_hits(&haystack(&candidate.hit), &words))
        .collect();
    let related_at = |needed: usize| hits.iter().filter(|count| **count >= needed).count();
    let needed = [required_hits(words.len()), 1]
        .into_iter()
        .find(|needed| related_at(*needed) > 0)
        .unwrap_or(1);
    let related = related_at(needed);
    let is_filtering = !words.is_empty() && related > 0 && related < total;
    let mut kept: Vec<Candidate> = if is_filtering {
        candidates
            .into_iter()
            .zip(hits)
            .filter(|(_, count)| *count >= needed)
            .map(|(candidate, _)| candidate)
            .collect()
    } else {
        candidates
    };
    kept.truncate(max_sources);
    let filtered_out = if is_filtering { total - related } else { 0 };
    (kept, filtered_out)
}

fn haystack(hit: &ResearchHit) -> String {
    format!(
        "{} {} {}",
        hit.title.as_deref().unwrap_or_default(),
        hit.snippet.as_deref().unwrap_or_default(),
        hit.url
    )
}

pub(crate) fn pick_pages(candidates: &[Candidate], budget: usize, per_host: usize) -> Vec<usize> {
    picks_after(candidates, &[], &BTreeSet::new(), budget, per_host)
}

/// The sources whose pages would be read if their Google redirect links were real addresses.
pub(crate) fn redirects_to_read(
    candidates: &[Candidate],
    budget: usize,
    per_host: usize,
) -> Vec<usize> {
    let is_redirect = |candidate: &Candidate| is_google_redirect(&candidate.hit.url);
    let mut stand_ins = candidates.to_vec();
    for (index, candidate) in stand_ins.iter_mut().enumerate() {
        if is_redirect(candidate) {
            candidate.hit.url = format!("https://{index}.invalid/");
        }
    }
    let mut picked = pick_pages(&stand_ins, budget, per_host);
    picked.retain(|index| candidates.get(*index).is_some_and(is_redirect));
    picked
}

/// Gives each source its real address, and joins two that turn out to be the same page.
pub(crate) fn with_addresses(
    mut candidates: Vec<Candidate>,
    addresses: Vec<(usize, String)>,
) -> Vec<Candidate> {
    for (index, address) in addresses {
        if let Some(candidate) = candidates.get_mut(index) {
            candidate.hit.url = address;
        }
    }
    let mut kept: Vec<Candidate> = Vec::with_capacity(candidates.len());
    for candidate in candidates {
        let key = crate::urls::dedupe_key(&candidate.hit.url);
        let known = kept
            .iter_mut()
            .find(|known| crate::urls::dedupe_key(&known.hit.url) == key);
        let Some(known) = known else {
            kept.push(candidate);
            continue;
        };
        for angle in candidate.found_by {
            if !known.found_by.contains(&angle) {
                known.found_by.push(angle);
            }
        }
        fill_gaps(&mut known.hit, &candidate.hit);
    }
    kept
}

// Replacement reads after failed ones: never a host that failed, never a page already picked.
pub(crate) fn replacement_picks(
    candidates: &[Candidate],
    picked: &[usize],
    failed: &[usize],
    wanted: usize,
    per_host: usize,
) -> Vec<usize> {
    let failed_hosts: BTreeSet<String> = failed
        .iter()
        .filter_map(|index| candidates.get(*index))
        .map(|candidate| host_of(&candidate.hit.url))
        .collect();
    let wanted = wanted.min(failed.len()).min(MAX_REPLACEMENT_PAGES);
    picks_after(candidates, picked, &failed_hosts, wanted, per_host)
}

fn picks_after(
    candidates: &[Candidate],
    picked: &[usize],
    skipped_hosts: &BTreeSet<String>,
    budget: usize,
    per_host: usize,
) -> Vec<usize> {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for index in picked {
        if let Some(candidate) = candidates.get(*index) {
            *counts.entry(host_of(&candidate.hit.url)).or_default() += 1;
        }
    }
    let mut chosen = Vec::new();
    for (index, candidate) in candidates.iter().enumerate() {
        if chosen.len() >= budget {
            break;
        }
        if picked.contains(&index) || !is_readable(&candidate.hit.url) {
            continue;
        }
        let host = host_of(&candidate.hit.url);
        if skipped_hosts.contains(&host) {
            continue;
        }
        let count = counts.entry(host).or_default();
        if *count >= per_host {
            continue;
        }
        *count += 1;
        chosen.push(index);
    }
    chosen
}

fn is_readable(url: &str) -> bool {
    let Ok(parsed) = Url::parse(url.trim()) else {
        return false;
    };
    let is_redirect =
        crate::urls::bare_host(&parsed) == "google.com" && parsed.path() == GOOGLE_REDIRECT_PATH;
    matches!(parsed.scheme(), "http" | "https")
        && parsed.host_str().is_some()
        && parsed.username().is_empty()
        && parsed.password().is_none()
        && !is_redirect
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(url: &str, title: &str) -> ResearchHit {
        ResearchHit {
            url: url.to_owned(),
            title: Some(title.to_owned()),
            snippet: None,
            date: None,
        }
    }

    #[test]
    fn results_merge_by_url_and_a_url_two_angles_found_ranks_first() {
        let found = vec![
            (
                ResearchAngle::Search,
                vec![
                    hit("https://a.example/one", "a"),
                    hit("https://b.example/two/", "b"),
                ],
            ),
            (
                ResearchAngle::News,
                vec![
                    hit("https://www.B.example/two", "b again"),
                    ResearchHit {
                        date: Some("2026-03-01".to_owned()),
                        ..hit("https://a.example/one#part", "a again")
                    },
                ],
            ),
        ];
        let merged = merge(&found);
        assert_eq!(merged.results_seen, 4);
        assert_eq!(merged.candidates.len(), 2);
        let first = merged.candidates.first().expect("first");
        assert_eq!(first.hit.url, "https://a.example/one");
        assert_eq!(first.angle, ResearchAngle::Search);
        let both = [ResearchAngle::Search, ResearchAngle::News];
        assert_eq!(first.found_by, both);
        assert_eq!(first.hit.title.as_deref(), Some("a"));
        assert_eq!(first.hit.date.as_deref(), Some("2026-03-01"));
    }

    #[test]
    fn unrelated_results_are_dropped_only_when_some_are_related() {
        let candidates = merge(&[(
            ResearchAngle::Search,
            vec![
                hit("https://a.example/1", "Solid state battery chemistry"),
                hit("https://b.example/2", "Celebrity gossip"),
                hit("https://c.example/3", "Battery recycling"),
            ],
        )])
        .candidates;
        let (kept, dropped) = keep_related("solid state battery", candidates.clone(), 10);
        assert_eq!(dropped, 1);
        assert_eq!(kept.len(), 2);
        let (kept, dropped) = keep_related("volcanic ash", candidates.clone(), 10);
        assert_eq!(dropped, 0, "nothing related drops nothing");
        assert_eq!(kept.len(), 3);
        let (kept, _) = keep_related("solid state battery", candidates, 1);
        assert_eq!(kept.len(), 1);
    }

    #[test]
    fn page_picks_take_at_most_two_per_host_and_skip_unreadable_links() {
        let candidates = merge(&[(
            ResearchAngle::Search,
            vec![
                hit("https://a.example/1", "a"),
                hit("https://www.a.example/2", "a"),
                hit("https://a.example/3", "a"),
                hit("https://www.google.com/goto?url=x", "redirect"),
                hit("ftp://files.example/x", "ftp"),
                hit("https://b.example/1", "b"),
                hit("https://c.example/1", "c"),
            ],
        )])
        .candidates;
        assert_eq!(pick_pages(&candidates, 10, PAGES_PER_HOST), [0, 1, 5, 6]);
        assert_eq!(pick_pages(&candidates, 3, PAGES_PER_HOST), [0, 1, 5]);
        assert!(pick_pages(&candidates, 0, PAGES_PER_HOST).is_empty());
        assert_eq!(host_count(&candidates), 5);
        assert_eq!(pick_pages(&candidates, 10, 10), [0, 1, 2, 5, 6]);
    }

    #[test]
    fn hosts_fold_to_their_registrable_domain() {
        for (host, origin) in [
            ("docs.python.org", "python.org"),
            ("wiki.python.org", "python.org"),
            ("python.org", "python.org"),
            ("Docs.Example.COM", "example.com"),
            ("example.co.uk", "example.co.uk"),
            ("www.example.co.uk", "example.co.uk"),
            ("other.co.uk", "other.co.uk"),
            ("co.uk", "co.uk"),
            ("alpha.example", "alpha.example"),
            ("localhost", "localhost"),
            ("127.0.0.1", "127.0.0.1"),
            ("[::1]", "[::1]"),
            ("", ""),
        ] {
            assert_eq!(origin_of(host), origin, "{host}");
        }
    }

    #[test]
    fn replacement_picks_skip_failed_hosts_picked_pages_and_full_hosts() {
        let candidates = merge(&[(
            ResearchAngle::Search,
            vec![
                hit("https://a.example/1", "a"),
                hit("https://b.example/1", "b"),
                hit("https://a.example/2", "a"),
                hit("https://b.example/2", "b"),
                hit("https://b.example/3", "b"),
                hit("https://c.example/1", "c"),
                hit("https://d.example/1", "d"),
                hit("https://e.example/1", "e"),
                hit("https://f.example/1", "f"),
            ],
        )])
        .candidates;
        let picked = [0, 1];
        assert_eq!(
            replacement_picks(&candidates, &picked, &[0], 3, PAGES_PER_HOST),
            [3]
        );
        assert_eq!(
            replacement_picks(&candidates, &picked, &[0, 1], 3, PAGES_PER_HOST),
            [5, 6]
        );
        assert_eq!(
            replacement_picks(&candidates, &[0, 1, 2], &[0, 1, 2], 9, PAGES_PER_HOST),
            [5, 6, 7],
            "at most three replacement pages"
        );
        assert!(replacement_picks(&candidates, &picked, &[0], 0, PAGES_PER_HOST).is_empty());
        assert!(replacement_picks(&candidates, &picked, &[], 3, PAGES_PER_HOST).is_empty());
    }

    #[test]
    fn only_redirects_that_would_be_read_are_resolved_and_a_page_found_twice_is_one_source() {
        let redirect = |name: &str| format!("https://www.google.com/goto?url={name}");
        let candidates = merge(&[
            (
                ResearchAngle::Search,
                vec![
                    hit(&redirect("one"), "a"),
                    hit("https://b.example/", "b"),
                    hit(&redirect("two"), "c"),
                    hit(&redirect("three"), "d"),
                ],
            ),
            (ResearchAngle::News, vec![]),
        ])
        .candidates;
        assert_eq!(redirects_to_read(&candidates, 3, 1), [0, 2]);
        assert_eq!(redirects_to_read(&candidates, 1, 1), [0]);
        assert!(redirects_to_read(&candidates, 0, 1).is_empty());
        assert!(pick_pages(&candidates, 9, 1) == [1]);
        let addresses = vec![
            (0, "https://a.example/".to_owned()),
            (2, "https://b.example/".to_owned()),
        ];
        let resolved = with_addresses(candidates, addresses);
        let urls: Vec<&str> = resolved.iter().map(|one| one.hit.url.as_str()).collect();
        assert_eq!(
            urls,
            [
                "https://a.example/",
                "https://b.example/",
                &redirect("three")
            ]
        );
    }
}
