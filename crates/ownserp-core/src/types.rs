use std::borrow::Cow;

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};

use crate::error::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct CreditCost(u32);

impl CreditCost {
    pub(crate) const fn new(credits: u32) -> Self {
        Self(credits)
    }

    pub(crate) const fn get(self) -> u32 {
        self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "String", into = "String")]
pub(crate) struct MapViewport(String);

impl MapViewport {
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for MapViewport {
    type Error = Error;

    fn try_from(raw: String) -> Result<Self, Self::Error> {
        let trimmed = raw.trim();
        if trimmed.len() > 64 {
            return Err(Error::InvalidArgs(
                "ll is longer than 64 bytes; it takes latitude,longitude,zoom".into(),
            ));
        }
        let mut parts = trimmed.split(',');
        let lat = parts
            .next()
            .ok_or_else(|| Error::InvalidArgs("ll needs latitude,longitude,zoom".into()))?
            .trim_start_matches('@')
            .trim()
            .parse::<f64>()
            .map_err(|_| Error::InvalidArgs(format!("ll latitude is not a number: {raw}")))?;
        let lng = parts
            .next()
            .ok_or_else(|| Error::InvalidArgs("ll needs latitude,longitude,zoom".into()))?
            .trim()
            .parse::<f64>()
            .map_err(|_| Error::InvalidArgs(format!("ll longitude is not a number: {raw}")))?;
        let zoom_raw = parts
            .next()
            .ok_or_else(|| Error::InvalidArgs("ll needs latitude,longitude,zoom".into()))?;
        if parts.next().is_some() {
            return Err(Error::InvalidArgs(format!(
                "ll takes exactly three parts, got: {raw}"
            )));
        }
        let zoom_text = zoom_raw.trim();
        let zoom_digits = zoom_text
            .strip_suffix('z')
            .ok_or_else(|| Error::InvalidArgs(format!("ll zoom must end with z: {raw}")))?;
        let zoom = zoom_digits
            .parse::<u8>()
            .map_err(|_| Error::InvalidArgs(format!("ll zoom is not a number: {raw}")))?;
        if !(-90.0..=90.0).contains(&lat) {
            return Err(Error::InvalidArgs(format!(
                "latitude {lat} is outside -90..90"
            )));
        }
        if !(-180.0..=180.0).contains(&lng) {
            return Err(Error::InvalidArgs(format!(
                "longitude {lng} is outside -180..180"
            )));
        }
        if !(1..=21).contains(&zoom) {
            return Err(Error::InvalidArgs(format!("zoom {zoom} is outside 1..21")));
        }
        Ok(Self(format!("@{lat},{lng},{zoom}z")))
    }
}

impl From<MapViewport> for String {
    fn from(value: MapViewport) -> Self {
        value.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "String", into = "String")]
pub(crate) struct LocationQuery(String);

impl TryFrom<String> for LocationQuery {
    type Error = Error;

    fn try_from(raw: String) -> Result<Self, Self::Error> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(Error::InvalidArgs("location is empty".into()));
        }
        if trimmed.chars().count() > 256 {
            return Err(Error::InvalidArgs(
                "location is longer than 256 characters".into(),
            ));
        }
        if trimmed.chars().any(char::is_control) {
            return Err(Error::InvalidArgs(
                "location contains control characters".into(),
            ));
        }
        Ok(Self(trimmed.to_owned()))
    }
}

impl From<LocationQuery> for String {
    fn from(value: LocationQuery) -> Self {
        value.0
    }
}

/// How recent search results must be.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum TimeFilter {
    /// Results from the past hour.
    #[serde(rename = "qdr:h")]
    Hour,
    /// Results from the past day.
    #[serde(rename = "qdr:d")]
    Day,
    /// Results from the past week.
    #[serde(rename = "qdr:w")]
    Week,
    /// Results from the past month.
    #[serde(rename = "qdr:m")]
    Month,
    /// Results from the past year.
    #[serde(rename = "qdr:y")]
    Year,
    /// Results from any time.
    #[serde(rename = "all")]
    All,
}

// Hand-written so the variant docs stay out of the served schema.
impl JsonSchema for TimeFilter {
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("TimeFilter")
    }

    fn schema_id() -> Cow<'static, str> {
        Cow::Borrowed(concat!(module_path!(), "::TimeFilter"))
    }

    fn json_schema(_generator: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "string",
            "enum": ["qdr:h", "qdr:d", "qdr:w", "qdr:m", "qdr:y", "all"]
        })
    }
}

impl TimeFilter {
    pub(crate) const fn as_str(self) -> Option<&'static str> {
        match self {
            Self::Hour => Some("qdr:h"),
            Self::Day => Some("qdr:d"),
            Self::Week => Some("qdr:w"),
            Self::Month => Some("qdr:m"),
            Self::Year => Some("qdr:y"),
            Self::All => None,
        }
    }

    pub(crate) fn from_name(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "hour" => Some(Self::Hour),
            "day" => Some(Self::Day),
            "week" => Some(Self::Week),
            "month" => Some(Self::Month),
            "year" => Some(Self::Year),
            "all" => Some(Self::All),
            _ => None,
        }
    }

    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Hour => "hour",
            Self::Day => "day",
            Self::Week => "week",
            Self::Month => "month",
            Self::Year => "year",
            Self::All => "all",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub(crate) enum Preset {
    Minimal,
    #[default]
    Standard,
    Full,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub(crate) enum TextMode {
    #[default]
    Summary,
    Full,
}

/// Serper credit pack, which sets the price per 1,000 credits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum PackTier {
    /// 1.00 US dollars per 1,000 credits.
    #[default]
    Starter,
    /// 0.75 US dollars per 1,000 credits.
    Standard,
    /// 0.50 US dollars per 1,000 credits.
    Scale,
    /// 0.30 US dollars per 1,000 credits.
    Ultimate,
    /// Price set by the usd_per_1k setting.
    Custom,
}

impl PackTier {
    pub(crate) const fn usd_per_1k(self) -> Option<f64> {
        match self {
            Self::Starter => Some(1.00),
            Self::Standard => Some(0.75),
            Self::Scale => Some(0.50),
            Self::Ultimate => Some(0.30),
            Self::Custom => None,
        }
    }
}

/// Where the Serper API key came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ApiKeySource {
    /// The SERPER_API_KEY environment variable.
    Environment,
    /// The OS keychain.
    Keychain,
    /// No key was found.
    Missing,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viewport_round_trips_the_live_form() {
        let viewport = MapViewport::try_from("@40.7504178,-73.9824837,14z".to_owned())
            .expect("valid viewport");
        assert_eq!(viewport.as_str(), "@40.7504178,-73.9824837,14z");
    }

    #[test]
    fn viewport_rejects_bad_input() {
        for raw in [
            "40.7,-73.9",
            "@200,-73.9,14z",
            "@40.7,-200,14z",
            "@40.7,-73.9,0z",
            "@40.7,-73.9,14",
            "@40.7,-73.9,14z,extra",
        ] {
            assert!(
                MapViewport::try_from(raw.to_owned()).is_err(),
                "{raw} should not parse"
            );
        }
    }

    #[test]
    fn time_filter_uses_the_live_query_value() {
        assert_eq!(
            serde_json::to_string(&TimeFilter::Week).expect("serialize"),
            "\"qdr:w\""
        );
        assert_eq!(TimeFilter::Week.as_str(), Some("qdr:w"));
        assert_eq!(TimeFilter::All.as_str(), None);
    }

    #[test]
    fn the_time_filter_schema_lists_exactly_the_serialized_values() {
        let every = [
            TimeFilter::Hour,
            TimeFilter::Day,
            TimeFilter::Week,
            TimeFilter::Month,
            TimeFilter::Year,
            TimeFilter::All,
        ];
        for filter in every {
            match filter {
                TimeFilter::Hour
                | TimeFilter::Day
                | TimeFilter::Week
                | TimeFilter::Month
                | TimeFilter::Year
                | TimeFilter::All => {}
            }
        }
        let mut serialized: Vec<String> = every
            .iter()
            .map(|filter| {
                serde_json::to_value(filter)
                    .expect("serialize")
                    .as_str()
                    .expect("string")
                    .to_owned()
            })
            .collect();
        let schema = serde_json::to_value(schemars::schema_for!(TimeFilter)).expect("schema");
        let mut listed: Vec<String> = schema["enum"]
            .as_array()
            .expect("enum list")
            .iter()
            .map(|value| value.as_str().expect("string").to_owned())
            .collect();
        serialized.sort_unstable();
        listed.sort_unstable();
        assert_eq!(serialized, listed);
    }

    #[test]
    fn a_profile_name_maps_to_a_time_filter() {
        assert_eq!(TimeFilter::from_name("year"), Some(TimeFilter::Year));
        assert_eq!(TimeFilter::from_name(" ALL "), Some(TimeFilter::All));
        assert_eq!(TimeFilter::from_name("decade"), None);
    }

    #[test]
    fn pack_rates_match_the_published_table() {
        assert_eq!(PackTier::Starter.usd_per_1k(), Some(1.0));
        assert_eq!(PackTier::Ultimate.usd_per_1k(), Some(0.3));
        assert_eq!(PackTier::Custom.usd_per_1k(), None);
    }

    #[test]
    fn location_rejects_control_characters() {
        assert!(LocationQuery::try_from("Dhaka, Bangladesh".to_owned()).is_ok());
        assert!(LocationQuery::try_from("   ".to_owned()).is_err());
        assert!(LocationQuery::try_from("Dhaka\u{7}".to_owned()).is_err());
    }
}
