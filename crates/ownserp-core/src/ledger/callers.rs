use std::collections::{BTreeMap, VecDeque};

use serde::{Deserialize, Serialize};

pub(crate) const DAY_SECS: u64 = 86_400;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Spend {
    pub(crate) ts_unix: u64,
    pub(crate) credits: u64,
    pub(crate) calls: u64,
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
    spends: BTreeMap<String, VecDeque<Spend>>,
}

impl CallerBook {
    pub(super) fn note(&mut self, caller: &str, spend: Spend, now_unix: u64) {
        if !spend.counts_at(now_unix) {
            return;
        }
        let spends = self.spends.entry(caller.to_owned()).or_default();
        spends.push_back(spend);
        while spends
            .front()
            .is_some_and(|oldest| !oldest.counts_at(now_unix))
        {
            spends.pop_front();
        }
    }

    pub(super) fn callers(&self) -> impl Iterator<Item = &str> {
        self.spends.keys().map(String::as_str)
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

    pub(super) fn day(&self, caller: &str, now_unix: u64) -> DayUse {
        self.recent(caller, now_unix)
            .into_iter()
            .map(|spend| DayUse {
                calls: spend.calls,
                credits: spend.credits,
            })
            .fold(DayUse::default(), DayUse::plus)
    }
}

/// What one caller's rows in the shared ledger add up to over the last 24 hours.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct DayUse {
    pub(crate) calls: u64,
    pub(crate) credits: u64,
}

impl DayUse {
    pub(super) const fn plus(self, other: Self) -> Self {
        Self {
            calls: self.calls.saturating_add(other.calls),
            credits: self.credits.saturating_add(other.credits),
        }
    }
}

/// What the current ledger chain holds against the numbers an operator set for reference.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ChainUse {
    pub(crate) credits: u64,
    pub(crate) costliest_call: u64,
    pub(crate) days: BTreeMap<String, DayUse>,
}

impl ChainUse {
    pub(crate) fn unspent(callers: &[String]) -> Self {
        Self {
            days: callers
                .iter()
                .map(|caller| (caller.clone(), DayUse::default()))
                .collect(),
            ..Self::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spend(ts_unix: u64, credits: u64) -> Spend {
        Spend {
            ts_unix,
            credits,
            calls: 1,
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
        assert_eq!(book.callers().collect::<Vec<_>>(), ["alpha", "beta"]);
    }

    #[test]
    fn a_spend_that_carries_several_calls_counts_each_and_ages_out_as_one() {
        let now = 1_000_000;
        let mut book = CallerBook::default();
        let carried = Spend {
            ts_unix: now - 100,
            credits: 30,
            calls: 10,
        };
        book.note("alpha", carried, now);
        book.note("alpha", spend(now - 10, 1), now);
        let day = |now_unix| book.day("alpha", now_unix);
        assert_eq!((day(now).calls, day(now).credits), (11, 31));
        let later = now + DAY_SECS - 60;
        assert_eq!((day(later).calls, day(later).credits), (1, 1));
        assert_eq!(book.day("gamma", now), DayUse::default());
    }

    #[test]
    fn spends_older_than_a_day_leave_from_the_front_as_new_ones_arrive() {
        let now = 1_000_000;
        let mut book = CallerBook::default();
        for offset in 0..5 {
            book.note(
                "alpha",
                spend(now - DAY_SECS + offset, 1),
                now - DAY_SECS + offset,
            );
        }
        book.note("alpha", spend(now + 2, 1), now + 2);
        assert_eq!(book.recent("alpha", now + 2).len(), 3);
    }
}
