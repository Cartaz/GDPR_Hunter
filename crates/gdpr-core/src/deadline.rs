use std::collections::{BTreeSet, HashMap};

use chrono::{Datelike, Duration, NaiveDate, Weekday};

use crate::{DomainError, DomainResult};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtensionNoticeAssessment {
    Timely,
    ReviewRequired,
    Late,
}

impl ExtensionNoticeAssessment {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Timely => "TIMELY",
            Self::ReviewRequired => "REVIEW_REQUIRED",
            Self::Late => "LATE",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeadlineSchedule {
    pub received_on: NaiveDate,
    pub initial_due_on: NaiveDate,
    pub extended_due_on: NaiveDate,
    pub public_holiday_review_required: bool,
}

/// Calculates GDPR Article 12 calendar deadlines without treating a month as 30 days.
#[derive(Debug, Default, Clone, Copy)]
pub struct DeadlineEngine;

impl DeadlineEngine {
    pub fn calculate(
        received_on: NaiveDate,
        public_holidays: Option<&BTreeSet<NaiveDate>>,
        holiday_calendar_complete: Option<bool>,
    ) -> DeadlineSchedule {
        let complete = holiday_calendar_complete.unwrap_or(public_holidays.is_some());
        let (initial_nominal, extended_nominal) = Self::nominal_due_dates(received_on);
        let empty = BTreeSet::new();
        let holidays = public_holidays.unwrap_or(&empty);
        DeadlineSchedule {
            received_on,
            initial_due_on: Self::next_working_day(initial_nominal, holidays),
            extended_due_on: Self::next_working_day(extended_nominal, holidays),
            public_holiday_review_required: !complete,
        }
    }

    pub fn nominal_due_dates(received_on: NaiveDate) -> (NaiveDate, NaiveDate) {
        (
            Self::add_months(received_on, 1),
            Self::add_months(received_on, 3),
        )
    }

    pub fn assess_extension_notice(
        notified_on: NaiveDate,
        schedule: DeadlineSchedule,
    ) -> ExtensionNoticeAssessment {
        if notified_on <= schedule.initial_due_on {
            return ExtensionNoticeAssessment::Timely;
        }
        if schedule.public_holiday_review_required {
            return ExtensionNoticeAssessment::ReviewRequired;
        }
        ExtensionNoticeAssessment::Late
    }

    fn add_months(value: NaiveDate, months: u32) -> NaiveDate {
        let month_index = (value.month() - 1) + months;
        let year = value.year() + (month_index / 12) as i32;
        let month = (month_index % 12) + 1;
        let max_day = days_in_month(year, month);
        let day = value.day().min(max_day);
        NaiveDate::from_ymd_opt(year, month, day)
            .unwrap_or_else(|| unreachable!("clamped date is always valid"))
    }

    fn next_working_day(value: NaiveDate, public_holidays: &BTreeSet<NaiveDate>) -> NaiveDate {
        let mut candidate = value;
        while matches!(candidate.weekday(), Weekday::Sat | Weekday::Sun)
            || public_holidays.contains(&candidate)
        {
            candidate += Duration::days(1);
        }
        candidate
    }
}

fn days_in_month(year: i32, month: u32) -> u32 {
    let (next_year, next_month) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    let first_of_next = NaiveDate::from_ymd_opt(next_year, next_month, 1)
        .unwrap_or_else(|| unreachable!("valid first of month"));
    (first_of_next - Duration::days(1)).day()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HolidayCalendarSnapshot {
    pub jurisdiction_code: String,
    pub holidays: BTreeSet<NaiveDate>,
    pub source: String,
    pub complete: bool,
}

pub trait JurisdictionHolidayCalendar: Send + Sync {
    fn jurisdiction_code(&self) -> &str;
    fn source(&self) -> &str;
    fn complete(&self) -> bool;
    fn holidays(&self, year: i32) -> BTreeSet<NaiveDate>;
}

/// Italian national statutory holidays verified for 2001 onward.
/// Local patronal holidays are deliberately excluded, so `complete()` is always `false`.
#[derive(Debug, Default, Clone, Copy)]
pub struct ItalianHolidayCalendar;

impl ItalianHolidayCalendar {
    pub const SOURCE: &'static str =
        "IT:L260/1949;L54/1977;DPR792/1985;L336/2000;L151/2025@2026-08-31";

    pub fn gregorian_easter_sunday(year: i32) -> NaiveDate {
        let a = year.rem_euclid(19);
        let b = year.div_euclid(100);
        let c = year.rem_euclid(100);
        let d = b.div_euclid(4);
        let e = b.rem_euclid(4);
        let f = (b + 8).div_euclid(25);
        let g = (b - f + 1).div_euclid(3);
        let h = (19 * a + b - d - g + 15).rem_euclid(30);
        let i = c.div_euclid(4);
        let k = c.rem_euclid(4);
        let l = (32 + 2 * e + 2 * i - h - k).rem_euclid(7);
        let m = (a + 11 * h + 22 * l).div_euclid(451);
        let month = ((h + l - 7 * m + 114).div_euclid(31)) as u32;
        let day = (((h + l - 7 * m + 114).rem_euclid(31)) + 1) as u32;
        NaiveDate::from_ymd_opt(year, month, day)
            .unwrap_or_else(|| unreachable!("Gregorian Easter date is valid"))
    }
}

impl JurisdictionHolidayCalendar for ItalianHolidayCalendar {
    fn jurisdiction_code(&self) -> &str {
        "IT"
    }

    fn source(&self) -> &str {
        Self::SOURCE
    }

    fn complete(&self) -> bool {
        false
    }

    fn holidays(&self, year: i32) -> BTreeSet<NaiveDate> {
        if year < 2001 {
            return BTreeSet::new();
        }
        let easter_monday = Self::gregorian_easter_sunday(year) + Duration::days(1);
        let mut set = BTreeSet::new();
        for (m, d) in [
            (1, 1),
            (1, 6),
            (4, 25),
            (5, 1),
            (6, 2),
            (8, 15),
            (11, 1),
            (12, 8),
            (12, 25),
            (12, 26),
        ] {
            if let Some(date) = NaiveDate::from_ymd_opt(year, m, d) {
                set.insert(date);
            }
        }
        set.insert(easter_monday);
        if year >= 2026
            && let Some(oct4) = NaiveDate::from_ymd_opt(year, 10, 4)
        {
            set.insert(oct4);
        }
        set
    }
}

pub struct HolidayCalendarProvider {
    calendars: HashMap<String, Box<dyn JurisdictionHolidayCalendar>>,
}

impl Default for HolidayCalendarProvider {
    fn default() -> Self {
        Self::with_default_calendars()
    }
}

impl HolidayCalendarProvider {
    pub fn with_default_calendars() -> Self {
        let mut calendars: HashMap<String, Box<dyn JurisdictionHolidayCalendar>> = HashMap::new();
        calendars.insert("IT".into(), Box::new(ItalianHolidayCalendar));
        Self { calendars }
    }

    pub fn from_calendars(list: Vec<Box<dyn JurisdictionHolidayCalendar>>) -> DomainResult<Self> {
        let mut calendars = HashMap::with_capacity(list.len());
        for cal in list {
            let code = cal.jurisdiction_code().to_owned();
            if calendars.insert(code, cal).is_some() {
                return Err(DomainError::Validation(
                    "Duplicate holiday calendar jurisdiction".into(),
                ));
            }
        }
        Ok(Self { calendars })
    }

    pub fn snapshot(
        &self,
        jurisdiction_code: &str,
        start_on: NaiveDate,
        end_on: NaiveDate,
    ) -> DomainResult<HolidayCalendarSnapshot> {
        let code = normalize_jurisdiction_code(jurisdiction_code)?;
        if end_on < start_on {
            return Err(DomainError::Validation(
                "Holiday calendar range is invalid".into(),
            ));
        }

        let Some(calendar) = self.calendars.get(&code) else {
            return Ok(HolidayCalendarSnapshot {
                source: format!("UNVERIFIED:{code}"),
                jurisdiction_code: code,
                holidays: BTreeSet::new(),
                complete: false,
            });
        };

        let mut holidays = BTreeSet::new();
        for year in start_on.year()..=end_on.year() {
            for item in calendar.holidays(year) {
                if item >= start_on && item <= end_on {
                    holidays.insert(item);
                }
            }
        }
        Ok(HolidayCalendarSnapshot {
            jurisdiction_code: code,
            holidays,
            source: calendar.source().to_owned(),
            complete: calendar.complete(),
        })
    }
}

pub fn normalize_jurisdiction_code(value: &str) -> DomainResult<String> {
    let normalized = value.trim().to_ascii_uppercase();
    if normalized.len() != 2 || !normalized.bytes().all(|b| b.is_ascii_uppercase()) {
        return Err(DomainError::Validation(
            "Jurisdiction must be a two-letter ISO-style country code".into(),
        ));
    }
    Ok(normalized)
}
