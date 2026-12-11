use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub(crate) const DAY_SECS: u64 = 86_400;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Spend {
    pub(crate) ts_unix: u64,
    pub(crate) credits: u64,
    pub(crate) call: bool,
}

impl Spend {
    const fn counts_at(&self, now_unix: u64) -> bool {
        self.ts_unix.saturating_add(DAY_SECS) > now_unix
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Held {
    pub(crate) credits: u64,
    pub(crate) calls: u64,
}

impl Held {
    pub(crate) const fn one_call(credits: u64) -> Self {
        Self { credits, calls: 1 }
    }

    pub(crate) const fn plus(self, other: Self) -> Self {
        Self {
            credits: self.credits.saturating_add(other.credits),
            calls: self.calls.saturating_add(other.calls),
        }
    }

    pub(crate) const fn minus(self, other: Self) -> Self {
        Self {
            credits: self.credits.saturating_sub(other.credits),
            calls: self.calls.saturating_sub(other.calls),
        }
    }

    pub(crate) const fn is_empty(self) -> bool {
        self.credits == 0 && self.calls == 0
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct CallerBook {
    spends: BTreeMap<String, Vec<Spend>>,
}

impl CallerBook {
    pub(super) fn note(&mut self, caller: &str, spend: Spend, now_unix: u64) {
        if !spend.counts_at(now_unix) {
            return;
        }
        let spends = self.spends.entry(caller.to_owned()).or_default();
        spends.push(spend);
        if spends
            .first()
            .is_some_and(|oldest| !oldest.counts_at(now_unix))
        {
            spends.retain(|kept| kept.counts_at(now_unix));
        }
    }

    pub(super) fn recent(&self, caller: &str, now_unix: u64) -> Vec<Spend> {
        let mut found: Vec<Spend> = self
            .spends
            .get(caller)
            .map(|spends| {
                spends
                    .iter()
                    .filter(|spend| spend.counts_at(now_unix))
                    .copied()
                    .collect()
            })
            .unwrap_or_default();
        found.sort_by_key(|spend| spend.ts_unix);
        found
    }
}

/// One caller's rows in the shared ledger over the last 24 hours, and what it holds in flight in every process.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct CallerUse {
    pub(crate) now_unix: u64,
    pub(crate) recent: Vec<Spend>,
    pub(crate) held: Held,
}

impl CallerUse {
    fn counted(&self) -> impl Iterator<Item = &Spend> {
        self.recent
            .iter()
            .filter(|spend| spend.counts_at(self.now_unix))
    }

    pub(crate) fn day_credits(&self) -> u64 {
        self.counted()
            .map(|spend| spend.credits)
            .fold(0u64, u64::saturating_add)
    }

    pub(crate) fn day_calls(&self) -> u64 {
        self.counted().filter(|spend| spend.call).count() as u64
    }

    pub(crate) fn secs_until_credits_at_most(&self, most: u64) -> u64 {
        let mut left = self.day_credits();
        for spend in self.counted() {
            if left <= most {
                break;
            }
            left = left.saturating_sub(spend.credits);
            if left <= most {
                return self.leaves_in(spend);
            }
        }
        0
    }

    pub(crate) fn secs_until_calls_below(&self, limit: u64) -> u64 {
        let calls: Vec<&Spend> = self.counted().filter(|spend| spend.call).collect();
        let count = calls.len() as u64;
        let surplus = count.saturating_add(1).saturating_sub(limit);
        if surplus == 0 {
            return 0;
        }
        usize::try_from(surplus.saturating_sub(1))
            .ok()
            .and_then(|index| calls.get(index))
            .map_or(DAY_SECS, |spend| self.leaves_in(spend))
    }

    fn leaves_in(&self, spend: &Spend) -> u64 {
        spend
            .ts_unix
            .saturating_add(DAY_SECS)
            .saturating_sub(self.now_unix)
            .max(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spend(ts_unix: u64, credits: u64) -> Spend {
        Spend {
            ts_unix,
            credits,
            call: true,
        }
    }

    #[test]
    fn a_spend_older_than_a_day_leaves_the_count() {
        let now = 1_000_000;
        let mut book = CallerBook::default();
        book.note("alpha", spend(now - DAY_SECS, 5), now);
        book.note("alpha", spend(now - 10, 2), now);
        book.note("beta", spend(now - 5, 7), now);
        let recent = book.recent("alpha", now);
        assert_eq!(recent, vec![spend(now - 10, 2)]);
        assert!(book.recent("gamma", now).is_empty());
    }

    #[test]
    fn the_wait_names_when_enough_rows_age_out() {
        let now = 1_000_000;
        let usage = CallerUse {
            now_unix: now,
            recent: vec![spend(now - 100, 3), spend(now - 50, 4), spend(now - 10, 1)],
            held: Held::default(),
        };
        assert_eq!(usage.day_credits(), 8);
        assert_eq!(usage.day_calls(), 3);
        assert_eq!(usage.secs_until_credits_at_most(8), 0);
        assert_eq!(usage.secs_until_credits_at_most(5), DAY_SECS - 100);
        assert_eq!(usage.secs_until_credits_at_most(1), DAY_SECS - 50);
        assert_eq!(usage.secs_until_calls_below(4), 0);
        assert_eq!(usage.secs_until_calls_below(3), DAY_SECS - 100);
        assert_eq!(usage.secs_until_calls_below(1), DAY_SECS - 10);
        let later = CallerUse {
            now_unix: now + DAY_SECS - 60,
            ..usage
        };
        assert_eq!(later.day_credits(), 5, "the oldest row aged out");
    }
}
