//! Built-in date/time GraphQL scalars backed by `laravel::time` (`jiff`).

use std::str::FromStr;

use laravel::time::Timestamp;
use laravel::time::civil::{Date as CivilDate, DateTime as CivilDateTime};
use laravel::time::tz::Offset;
use serde_json::Value as JsonValue;

use crate::error::{MeridiasBeaconError, Result};
use crate::execution::ResolvedValue;
use crate::scalars::GraphQLScalar;

/// Supported built-in date/time scalar formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DateFormat {
    /// `Y-m-d` (e.g. `2011-05-23`).
    Date,
    /// `Y-m-d H:i:s` (e.g. `2018-05-23 13:43:32`).
    DateTime,
    /// ISO-8601 with timezone offset (e.g. `2020-04-20T13:53:12+02:00`).
    DateTimeTz,
    /// ISO-8601 UTC `Z` (e.g. `2020-04-20T13:53:12Z` or `2020-04-20T13:53:12.000Z`).
    DateTimeUtc,
}

/// Configurable base scalar implementation for Lighthouse date/time scalars.
///
/// Mirrors `Nuwave\Lighthouse\Schema\Types\Scalars\DateScalar`.
#[derive(Debug, Clone)]
pub struct DateScalar {
    scalar_name: String,
    format: DateFormat,
}

impl DateScalar {
    /// Creates a new [`DateScalar`] with the given SDL name and format.
    #[must_use]
    pub fn new(name: impl Into<String>, format: DateFormat) -> Self {
        Self {
            scalar_name: name.into(),
            format,
        }
    }

    /// Returns the configured [`DateFormat`].
    #[must_use]
    pub const fn format(&self) -> DateFormat {
        self.format
    }

    /// Validates and normalizes an input string according to `self.format`.
    pub fn normalize_str(&self, raw: &str) -> Result<String> {
        match self.format {
            DateFormat::Date => {
                let d = parse_date(raw)?;
                Ok(format_date(d))
            }
            DateFormat::DateTime => {
                let dt = parse_datetime(raw)?;
                Ok(format_datetime(dt))
            }
            DateFormat::DateTimeTz => {
                let (ts, offset) = parse_datetime_tz(raw)?;
                Ok(format_datetime_tz(ts, offset))
            }
            DateFormat::DateTimeUtc => {
                let ts = parse_datetime_utc(raw)?;
                Ok(format_datetime_utc(ts))
            }
        }
    }
}

impl GraphQLScalar for DateScalar {
    fn name(&self) -> &str {
        &self.scalar_name
    }

    fn serialize(&self, value: &ResolvedValue) -> Result<JsonValue> {
        match value {
            ResolvedValue::Null => Ok(JsonValue::Null),
            ResolvedValue::Scalar(JsonValue::String(s)) => {
                let normalized = self.normalize_str(s)?;
                Ok(JsonValue::String(normalized))
            }
            other => Err(MeridiasBeaconError::Execution(format!(
                "Cannot serialize non-string value `{other:?}` as scalar `{}`",
                self.scalar_name
            ))),
        }
    }

    fn parse_value(&self, value: &JsonValue) -> Result<JsonValue> {
        let Some(raw) = value.as_str() else {
            return Err(MeridiasBeaconError::Execution(format!(
                "Scalar `{}` expects a string value, got `{value}`",
                self.scalar_name
            )));
        };
        let normalized = self.normalize_str(raw)?;
        Ok(JsonValue::String(normalized))
    }
}

/// Built-in `Date` scalar (`YYYY-MM-DD`).
#[derive(Debug, Clone, Copy, Default)]
pub struct Date;

impl GraphQLScalar for Date {
    fn name(&self) -> &str {
        "Date"
    }

    fn serialize(&self, value: &ResolvedValue) -> Result<JsonValue> {
        DateScalar::new("Date", DateFormat::Date).serialize(value)
    }

    fn parse_value(&self, value: &JsonValue) -> Result<JsonValue> {
        DateScalar::new("Date", DateFormat::Date).parse_value(value)
    }
}

/// Built-in `DateTime` scalar (`YYYY-MM-DD HH:MM:SS`).
#[derive(Debug, Clone, Copy, Default)]
pub struct DateTime;

impl GraphQLScalar for DateTime {
    fn name(&self) -> &str {
        "DateTime"
    }

    fn serialize(&self, value: &ResolvedValue) -> Result<JsonValue> {
        DateScalar::new("DateTime", DateFormat::DateTime).serialize(value)
    }

    fn parse_value(&self, value: &JsonValue) -> Result<JsonValue> {
        DateScalar::new("DateTime", DateFormat::DateTime).parse_value(value)
    }
}

/// Built-in `DateTimeTz` scalar (ISO-8601 with timezone offset).
#[derive(Debug, Clone, Copy, Default)]
pub struct DateTimeTz;

impl GraphQLScalar for DateTimeTz {
    fn name(&self) -> &str {
        "DateTimeTz"
    }

    fn serialize(&self, value: &ResolvedValue) -> Result<JsonValue> {
        DateScalar::new("DateTimeTz", DateFormat::DateTimeTz).serialize(value)
    }

    fn parse_value(&self, value: &JsonValue) -> Result<JsonValue> {
        DateScalar::new("DateTimeTz", DateFormat::DateTimeTz).parse_value(value)
    }
}

/// Built-in `DateTimeUtc` scalar (ISO-8601 UTC `Z`).
#[derive(Debug, Clone, Copy, Default)]
pub struct DateTimeUtc;

impl GraphQLScalar for DateTimeUtc {
    fn name(&self) -> &str {
        "DateTimeUtc"
    }

    fn serialize(&self, value: &ResolvedValue) -> Result<JsonValue> {
        DateScalar::new("DateTimeUtc", DateFormat::DateTimeUtc).serialize(value)
    }

    fn parse_value(&self, value: &JsonValue) -> Result<JsonValue> {
        DateScalar::new("DateTimeUtc", DateFormat::DateTimeUtc).parse_value(value)
    }
}

/// Parses a `YYYY-MM-DD` date string into `laravel::time::civil::Date`.
pub fn parse_date(raw: &str) -> Result<CivilDate> {
    if raw.len() != 10 {
        return Err(MeridiasBeaconError::Execution(format!(
            "Invalid Date `{raw}`: expected format `YYYY-MM-DD`"
        )));
    }
    CivilDate::from_str(raw).map_err(|err| {
        MeridiasBeaconError::Execution(format!(
            "Invalid Date `{raw}`: expected format `YYYY-MM-DD` ({err})"
        ))
    })
}

/// Formats a `laravel::time::civil::Date` as `YYYY-MM-DD`.
#[must_use]
pub fn format_date(date: CivilDate) -> String {
    format!("{:04}-{:02}-{:02}", date.year(), date.month(), date.day())
}

/// Parses a `YYYY-MM-DD HH:MM:SS` datetime string into `laravel::time::civil::DateTime`.
pub fn parse_datetime(raw: &str) -> Result<CivilDateTime> {
    if raw.len() != 19 || raw.as_bytes().get(10) != Some(&b' ') {
        return Err(MeridiasBeaconError::Execution(format!(
            "Invalid DateTime `{raw}`: expected format `YYYY-MM-DD HH:MM:SS`"
        )));
    }
    let iso_like = format!("{}T{}", &raw[..10], &raw[11..]);
    CivilDateTime::from_str(&iso_like).map_err(|err| {
        MeridiasBeaconError::Execution(format!(
            "Invalid DateTime `{raw}`: expected format `YYYY-MM-DD HH:MM:SS` ({err})"
        ))
    })
}

/// Formats a `laravel::time::civil::DateTime` as `YYYY-MM-DD HH:MM:SS`.
#[must_use]
pub fn format_datetime(dt: CivilDateTime) -> String {
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        dt.year(),
        dt.month(),
        dt.day(),
        dt.hour(),
        dt.minute(),
        dt.second()
    )
}

/// Parses an ISO-8601 datetime with offset (e.g. `2020-04-20T13:53:12+02:00` or `Z`).
pub fn parse_datetime_tz(raw: &str) -> Result<(Timestamp, Offset)> {
    if !raw.contains('T') && !raw.contains('t') {
        return Err(MeridiasBeaconError::Execution(format!(
            "Invalid DateTimeTz `{raw}`: expected ISO-8601 string with `T` and offset"
        )));
    }

    let ts = Timestamp::from_str(raw).map_err(|err| {
        MeridiasBeaconError::Execution(format!(
            "Invalid DateTimeTz `{raw}`: expected ISO-8601 string with timezone offset ({err})"
        ))
    })?;

    let offset = extract_iso_offset(raw)?;
    Ok((ts, offset))
}

fn extract_iso_offset(raw: &str) -> Result<Offset> {
    let time_part = raw
        .split_once(['T', 't'])
        .map_or(raw, |(_, rest)| rest);

    if time_part.ends_with('Z') || time_part.ends_with('z') {
        return Ok(Offset::UTC);
    }

    if let Some(pos) = time_part.rfind(['+', '-']) {
        let offset_str = &time_part[pos..];
        return parse_iso_offset(offset_str).ok_or_else(|| {
            MeridiasBeaconError::Execution(format!(
                "Invalid DateTimeTz offset `{offset_str}` in `{raw}`"
            ))
        });
    }

    Err(MeridiasBeaconError::Execution(format!(
        "Invalid DateTimeTz `{raw}`: missing timezone offset"
    )))
}

fn parse_iso_offset(raw: &str) -> Option<Offset> {
    let (sign, rest) = if let Some(r) = raw.strip_prefix('+') {
        (1_i32, r)
    } else {
        let r = raw.strip_prefix('-')?;
        (-1_i32, r)
    };
    let (hours_str, mins_str) = if let Some((h, m)) = rest.split_once(':') {
        (h, m)
    } else if rest.len() == 4 {
        (&rest[..2], &rest[2..])
    } else if rest.len() == 2 {
        (rest, "00")
    } else {
        return None;
    };
    let hours: i32 = hours_str.parse().ok()?;
    let mins: i32 = mins_str.parse().ok()?;
    if hours > 23 || mins > 59 {
        return None;
    }
    Offset::from_seconds(sign * (hours * 3600 + mins * 60)).ok()
}

/// Formats a `laravel::time::Timestamp` with its timezone offset as ISO-8601.
#[must_use]
pub fn format_datetime_tz(ts: Timestamp, offset: Offset) -> String {
    ts.display_with_offset(offset).to_string()
}

/// Parses an ISO-8601 UTC datetime string into `laravel::time::Timestamp`.
pub fn parse_datetime_utc(raw: &str) -> Result<Timestamp> {
    if !raw.contains('T') && !raw.contains('t') {
        return Err(MeridiasBeaconError::Execution(format!(
            "Invalid DateTimeUtc `{raw}`: expected ISO-8601 UTC string ending in `Z`"
        )));
    }
    if !raw.ends_with('Z') && !raw.ends_with('z') {
        return Err(MeridiasBeaconError::Execution(format!(
            "Invalid DateTimeUtc `{raw}`: expected UTC timestamp ending with `Z`"
        )));
    }
    Timestamp::from_str(raw).map_err(|err| {
        MeridiasBeaconError::Execution(format!(
            "Invalid DateTimeUtc `{raw}`: expected ISO-8601 UTC timestamp ({err})"
        ))
    })
}

/// Formats a `laravel::time::Timestamp` in UTC ISO-8601 (`...Z`).
#[must_use]
pub fn format_datetime_utc(ts: Timestamp) -> String {
    ts.to_string()
}
