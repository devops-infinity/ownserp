use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::config::Settings;
use crate::ledger::{ChainUse, DayUse};
use crate::response::{Note, note};
use crate::text::counted;

/// A number the operator set for reference, with what was used; passing it refuses nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ReferenceNumber {
    pub(crate) name: String,
    pub(crate) number: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) used: Option<u64>,
    pub(crate) counts: String,
}

impl ReferenceNumber {
    fn new(name: &str, number: u64, used: Option<u64>, counts: &str) -> Self {
        Self {
            name: name.to_owned(),
            number,
            used,
            counts: counts.to_owned(),
        }
    }

    pub(crate) fn is_passed(&self) -> bool {
        self.used.is_some_and(|used| used > self.number)
    }

    pub(crate) fn text(&self) -> String {
        let Self {
            name,
            number,
            used,
            counts,
        } = self;
        used.map_or_else(
            || format!("{name} is {number}, and what was used is not known here ({counts})"),
            |used| format!("{name} is {number}, with {used} used ({counts})"),
        )
    }
}

/// The numbers one caller has in callers.json.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct CallerNumbers {
    pub(crate) calls_per_minute: Option<u64>,
    pub(crate) calls_per_day: Option<u64>,
    pub(crate) credits_per_day: Option<u64>,
    pub(crate) power_credits: Option<u64>,
}

impl CallerNumbers {
    pub(crate) const fn counts_day(&self) -> bool {
        self.calls_per_day.is_some() || self.credits_per_day.is_some()
    }

    pub(crate) fn with_use(
        &self,
        minute_calls: Option<u64>,
        day: Option<DayUse>,
    ) -> Vec<ReferenceNumber> {
        let minute = self.calls_per_minute.map(|number| {
            ReferenceNumber::new(
                "callsPerMinute",
                number,
                minute_calls,
                "calls in this minute in this server process",
            )
        });
        let calls = self.calls_per_day.map(|number| {
            ReferenceNumber::new(
                "callsPerDay",
                number,
                day.map(|day| day.calls),
                "calls in the last 24 hours",
            )
        });
        let credits = self.credits_per_day.map(|number| {
            ReferenceNumber::new(
                "creditsPerDay",
                number,
                day.map(|day| day.credits),
                "credits in the last 24 hours",
            )
        });
        [minute, calls, credits].into_iter().flatten().collect()
    }
}

pub(crate) fn shared_credits_number(
    settings: &Settings,
    power_credits: Option<u64>,
    chain_credits: Option<u64>,
) -> Option<ReferenceNumber> {
    let session = settings.session_budget_credits().map(crate::Credits::get);
    let (name, number) = match power_credits {
        Some(power) => ("powerCredits", power),
        None => ("session_budget_credits", session?),
    };
    Some(ReferenceNumber::new(
        name,
        number,
        chain_credits,
        "credits all callers spent in this ledger chain",
    ))
}

pub(crate) fn call_cost_number(
    settings: &Settings,
    credits: Option<u64>,
    counts: &str,
) -> Option<ReferenceNumber> {
    let number = settings.per_call_credit_ceiling()?;
    Some(ReferenceNumber::new(
        "per_call_credit_ceiling",
        number,
        credits,
        counts,
    ))
}

pub(crate) fn settings_numbers(
    settings: &Settings,
    power_credits: Option<u64>,
    chain: Option<&ChainUse>,
) -> Vec<ReferenceNumber> {
    [
        call_cost_number(
            settings,
            chain.map(|chain| chain.costliest_call),
            "credits of the costliest request in this ledger chain",
        ),
        shared_credits_number(settings, power_credits, chain.map(|chain| chain.credits)),
    ]
    .into_iter()
    .flatten()
    .collect()
}

pub(crate) fn passed_note(numbers: &[ReferenceNumber]) -> Option<Note> {
    let passed: Vec<String> = numbers
        .iter()
        .filter(|number| number.is_passed())
        .map(ReferenceNumber::text)
        .collect();
    (!passed.is_empty()).then(|| {
        Note::new(
            note::NUMBER_PASSED,
            format!(
                "{} passed: {}",
                counted(
                    u64::try_from(passed.len()).unwrap_or(u64::MAX),
                    "reference number is",
                    "reference numbers are"
                ),
                passed.join("; ")
            ),
            "go on as usual, because these numbers refuse nothing",
        )
    })
}

/// One line for each reference number the settings hold, with what the ledger counts for it.
pub fn reference_numbers_text(settings: &Settings) -> Vec<String> {
    if settings.session_budget_credits().is_none() && settings.per_call_credit_ceiling().is_none() {
        return Vec::new();
    }
    let chain = crate::caller_policy::chain_use_on_disk(settings, &[]);
    settings_numbers(settings, None, chain.as_ref())
        .iter()
        .map(ReferenceNumber::text)
        .collect()
}
