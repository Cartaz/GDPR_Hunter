//! Tolerant UTC timestamp formatting and parsing.
//!
//! Existing SQLite rows mix SQLite's `datetime('now')` (`YYYY-MM-DD HH:MM:SS`)
//! and ISO-8601 UTC (`YYYY-MM-DDTHH:MM:SS[.ffffff]Z` / `+00:00`). Both are accepted.

use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};

use crate::{DomainError, DomainResult};

/// Current UTC timestamp in canonical ISO-8601 format with `Z` suffix.
pub fn utc_now_iso() -> String {
    Utc::now().format("%Y-%m-%dT%H:%M:%S%.6fZ").to_string()
}

/// Parses either ISO-8601 UTC (`...Z` / `+00:00`) or SQLite `YYYY-MM-DD HH:MM:SS`.
pub fn parse_utc_timestamp(raw: &str) -> DomainResult<DateTime<Utc>> {
    let trimmed = raw.trim();
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Ok(dt.with_timezone(&Utc));
    }
    for fmt in [
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S",
    ] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(trimmed, fmt) {
            return Ok(naive.and_utc());
        }
    }
    Err(DomainError::Validation(format!(
        "Invalid UTC timestamp: {trimmed}"
    )))
}

/// Parses a strict `YYYY-MM-DD` ISO date string.
pub fn parse_iso_date(raw: &str) -> DomainResult<NaiveDate> {
    NaiveDate::parse_from_str(raw.trim(), "%Y-%m-%d")
        .map_err(|_| DomainError::Validation("Date must use YYYY-MM-DD format".into()))
}

/// Formats a `NaiveDate` as `YYYY-MM-DD`.
pub fn format_iso_date(value: NaiveDate) -> String {
    value.format("%Y-%m-%d").to_string()
}
