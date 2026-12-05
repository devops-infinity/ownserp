use std::fmt;

use serde::{Deserialize, Serialize};

/// A count of Serper account credits, kept apart from other counts such as calls, rows, and bytes.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct Credits(u64);

impl Credits {
    /// No credits.
    pub const ZERO: Self = Self(0);

    /// The given number of credits.
    #[must_use]
    pub const fn new(count: u64) -> Self {
        Self(count)
    }

    /// The number of credits.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }

    pub(crate) fn per_call(self) -> u32 {
        u32::try_from(self.0).unwrap_or(u32::MAX)
    }
}

impl From<u32> for Credits {
    fn from(count: u32) -> Self {
        Self(u64::from(count))
    }
}

impl From<Credits> for u64 {
    fn from(credits: Credits) -> Self {
        credits.0
    }
}

impl fmt::Display for Credits {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credits_round_trip_as_a_plain_number() {
        let credits = Credits::from(7u32);
        assert_eq!(credits.get(), 7);
        assert_eq!(u64::from(credits), 7);
        assert_eq!(credits.to_string(), "7");
        assert_eq!(serde_json::to_value(credits).expect("json"), 7);
        assert_eq!(Credits::new(u64::MAX).per_call(), u32::MAX);
        assert!(Credits::ZERO < credits);
    }
}
