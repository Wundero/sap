//! Spend-limit reset period scheduling with UTC calendar boundaries.

use chrono::{DateTime, Datelike, Duration, NaiveDate, TimeZone, Timelike, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Maximum allowed custom reset period length.
pub const MAX_RESET_PERIOD_LENGTH: u32 = 10_000;

/// Unit used by a tenant spend reset period.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ResetUnit {
    /// Days.
    Day,
    /// Weeks.
    Week,
    /// Calendar months, clamped to the end of shorter months.
    Month,
}

impl ResetUnit {
    /// Stable database and wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Day => "day",
            Self::Week => "week",
            Self::Month => "month",
        }
    }

    /// Parses a stored reset unit.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "day" => Some(Self::Day),
            "week" => Some(Self::Week),
            "month" => Some(Self::Month),
            _ => None,
        }
    }
}

/// Error from a reset period calculation or validation.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ResetPeriodError {
    /// The period length was outside the supported range.
    #[error("reset period length must be between 1 and {MAX_RESET_PERIOD_LENGTH}")]
    InvalidLength,
    /// The monthly anchor day was outside 1..=31.
    #[error("reset period anchor day must be between 1 and 31")]
    InvalidAnchorDay,
    /// The date arithmetic overflowed.
    #[error("reset period date arithmetic overflowed")]
    Overflow,
}

/// A reset period schedule anchored at 00:00 UTC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResetSchedule {
    /// Reset unit.
    pub unit: ResetUnit,
    /// Number of units in each period.
    pub length: u32,
    /// Original day of month for monthly schedules (restored after clamping).
    pub anchor_day: u8,
}

impl ResetSchedule {
    /// Creates a validated schedule from an explicit monthly anchor day.
    pub fn new(unit: ResetUnit, length: u32, anchor_day: u8) -> Result<Self, ResetPeriodError> {
        if length == 0 || length > MAX_RESET_PERIOD_LENGTH {
            return Err(ResetPeriodError::InvalidLength);
        }
        if !(1..=31).contains(&anchor_day) {
            return Err(ResetPeriodError::InvalidAnchorDay);
        }
        Ok(Self {
            unit,
            length,
            anchor_day,
        })
    }

    /// Creates a schedule whose monthly anchor day comes from `start_date`.
    pub fn from_start_date(
        unit: ResetUnit,
        length: u32,
        start_date: NaiveDate,
    ) -> Result<Self, ResetPeriodError> {
        let day = u8::try_from(start_date.day()).map_err(|_| ResetPeriodError::InvalidAnchorDay)?;
        Self::new(unit, length, day)
    }
}

/// Returns midnight UTC for a calendar date.
pub fn utc_midnight(date: NaiveDate) -> Result<DateTime<Utc>, ResetPeriodError> {
    Utc.with_ymd_and_hms(date.year(), date.month(), date.day(), 0, 0, 0)
        .single()
        .ok_or(ResetPeriodError::Overflow)
}

fn days_in_month(year: i32, month: u32) -> Result<u32, ResetPeriodError> {
    let (next_year, next_month) = if month == 12 {
        (year.checked_add(1).ok_or(ResetPeriodError::Overflow)?, 1)
    } else {
        (year, month + 1)
    };
    let first_next =
        NaiveDate::from_ymd_opt(next_year, next_month, 1).ok_or(ResetPeriodError::Overflow)?;
    let last = first_next
        .checked_sub_signed(Duration::days(1))
        .ok_or(ResetPeriodError::Overflow)?;
    Ok(last.day())
}

fn add_months_clamped(
    base_year: i32,
    base_month: u32,
    anchor_day: u8,
    months: i64,
) -> Result<NaiveDate, ResetPeriodError> {
    let base_index = i64::from(base_year) * 12 + i64::from(base_month) - 1;
    let total = base_index
        .checked_add(months)
        .ok_or(ResetPeriodError::Overflow)?;
    let year = i32::try_from(total.div_euclid(12)).map_err(|_| ResetPeriodError::Overflow)?;
    let month = u32::try_from(total.rem_euclid(12) + 1).map_err(|_| ResetPeriodError::Overflow)?;
    let day = u32::from(anchor_day).min(days_in_month(year, month)?);
    NaiveDate::from_ymd_opt(year, month, day).ok_or(ResetPeriodError::Overflow)
}

/// Returns the next 00:00 UTC boundary after `period_start` for a schedule.
///
/// Monthly periods clamp 29/30/31 to shorter months and use the schedule's
/// original anchor day again for later months.
pub fn next_period_start(
    period_start: DateTime<Utc>,
    schedule: ResetSchedule,
) -> Result<DateTime<Utc>, ResetPeriodError> {
    if period_start.hour() != 0 || period_start.minute() != 0 || period_start.second() != 0 {
        return Err(ResetPeriodError::Overflow);
    }
    match schedule.unit {
        ResetUnit::Day => period_start
            .checked_add_signed(Duration::days(i64::from(schedule.length)))
            .ok_or(ResetPeriodError::Overflow),
        ResetUnit::Week => period_start
            .checked_add_signed(Duration::weeks(i64::from(schedule.length)))
            .ok_or(ResetPeriodError::Overflow),
        ResetUnit::Month => {
            let date = period_start.date_naive();
            let current_clamped =
                add_months_clamped(date.year(), date.month(), schedule.anchor_day, 0)?;
            if current_clamped > date {
                return utc_midnight(current_clamped);
            }
            let next = add_months_clamped(
                date.year(),
                date.month(),
                schedule.anchor_day,
                i64::from(schedule.length),
            )?;
            utc_midnight(next)
        }
    }
}

/// Finds the period containing `now` for a schedule anchored on `start_date`.
///
/// Returns `(period_start, next_reset_at)` in UTC.
pub fn period_containing(
    start_date: NaiveDate,
    schedule: ResetSchedule,
    now: DateTime<Utc>,
) -> Result<(DateTime<Utc>, DateTime<Utc>), ResetPeriodError> {
    let anchor = utc_midnight(start_date)?;
    if now < anchor {
        let next = next_period_start(anchor, schedule)?;
        return Ok((anchor, next));
    }
    match schedule.unit {
        ResetUnit::Day | ResetUnit::Week => {
            let unit_seconds = match schedule.unit {
                ResetUnit::Day => 86_400_i64,
                ResetUnit::Week => 7 * 86_400_i64,
                ResetUnit::Month => unreachable!("checked above"),
            };
            let period_seconds = unit_seconds
                .checked_mul(i64::from(schedule.length))
                .ok_or(ResetPeriodError::Overflow)?;
            let elapsed = (now - anchor).num_seconds().max(0);
            let index = elapsed / period_seconds;
            let start = anchor
                .checked_add_signed(Duration::seconds(
                    index
                        .checked_mul(period_seconds)
                        .ok_or(ResetPeriodError::Overflow)?,
                ))
                .ok_or(ResetPeriodError::Overflow)?;
            let next = start
                .checked_add_signed(Duration::seconds(period_seconds))
                .ok_or(ResetPeriodError::Overflow)?;
            Ok((start, next))
        }
        ResetUnit::Month => {
            let months_elapsed =
                (i64::from(now.date_naive().year()) - i64::from(start_date.year())) * 12
                    + i64::from(now.date_naive().month())
                    - i64::from(start_date.month());
            let length = i64::from(schedule.length);
            let mut index = (months_elapsed / length).max(0);
            let mut start = utc_midnight(add_months_clamped(
                start_date.year(),
                start_date.month(),
                schedule.anchor_day,
                index * length,
            )?)?;
            // Adjust for day-of-month clamping and exact boundaries.
            while start > now && index > 0 {
                index -= 1;
                start = utc_midnight(add_months_clamped(
                    start_date.year(),
                    start_date.month(),
                    schedule.anchor_day,
                    index * length,
                )?)?;
            }
            let mut next = next_period_start(start, schedule)?;
            while next <= now {
                start = next;
                next = next_period_start(start, schedule)?;
            }
            Ok((start, next))
        }
    }
}

/// Advances a stored period until `now` falls inside `[period_start, next_reset)`.
pub fn advance_period(
    mut period_start: DateTime<Utc>,
    mut next_reset: DateTime<Utc>,
    schedule: ResetSchedule,
    now: DateTime<Utc>,
) -> Result<(DateTime<Utc>, DateTime<Utc>), ResetPeriodError> {
    while next_reset <= now {
        period_start = next_reset;
        next_reset = next_period_start(period_start, schedule)?;
    }
    Ok((period_start, next_reset))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utc(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text)
            .unwrap()
            .with_timezone(&Utc)
    }

    fn date(text: &str) -> NaiveDate {
        NaiveDate::parse_from_str(text, "%Y-%m-%d").unwrap()
    }

    #[test]
    fn monthly_end_clamping_restores_original_day() {
        let schedule = ResetSchedule::new(ResetUnit::Month, 1, 31).unwrap();
        let jan = utc("2026-01-31T00:00:00Z");
        let feb = next_period_start(jan, schedule).unwrap();
        assert_eq!(feb, utc("2026-02-28T00:00:00Z"));
        let mar = next_period_start(feb, schedule).unwrap();
        assert_eq!(mar, utc("2026-03-31T00:00:00Z"));
        let apr = next_period_start(mar, schedule).unwrap();
        assert_eq!(apr, utc("2026-04-30T00:00:00Z"));
        assert_eq!(
            next_period_start(apr, schedule).unwrap(),
            utc("2026-05-31T00:00:00Z")
        );
    }

    #[test]
    fn scheduled_anchor_change_at_reset_uses_new_anchor() {
        let schedule = ResetSchedule::new(ResetUnit::Month, 1, 15).unwrap();
        let feb1 = utc("2026-02-01T00:00:00Z");
        let feb15 = next_period_start(feb1, schedule).unwrap();
        assert_eq!(feb15, utc("2026-02-15T00:00:00Z"));
        assert_eq!(
            next_period_start(feb15, schedule).unwrap(),
            utc("2026-03-15T00:00:00Z")
        );
        let month_end = ResetSchedule::new(ResetUnit::Month, 1, 31).unwrap();
        assert_eq!(
            next_period_start(feb1, month_end).unwrap(),
            utc("2026-02-28T00:00:00Z")
        );
    }

    #[test]
    fn leap_year_february_29_and_restoration() {
        let schedule = ResetSchedule::new(ResetUnit::Month, 1, 29).unwrap();
        let jan = utc("2024-01-29T00:00:00Z");
        let feb = next_period_start(jan, schedule).unwrap();
        assert_eq!(feb, utc("2024-02-29T00:00:00Z"));
        assert_eq!(
            next_period_start(feb, schedule).unwrap(),
            utc("2024-03-29T00:00:00Z")
        );
        let non_leap = ResetSchedule::new(ResetUnit::Month, 1, 30).unwrap();
        let jan30 = utc("2025-01-30T00:00:00Z");
        assert_eq!(
            next_period_start(jan30, non_leap).unwrap(),
            utc("2025-02-28T00:00:00Z")
        );
        assert_eq!(
            next_period_start(utc("2025-02-28T00:00:00Z"), non_leap).unwrap(),
            utc("2025-03-30T00:00:00Z")
        );
    }

    #[test]
    fn default_monthly_from_first_and_partway_period() {
        let schedule =
            ResetSchedule::from_start_date(ResetUnit::Month, 1, date("2000-01-01")).unwrap();
        let (start, next) =
            period_containing(date("2000-01-01"), schedule, utc("2026-03-17T12:34:56Z")).unwrap();
        assert_eq!(start, utc("2026-03-01T00:00:00Z"));
        assert_eq!(next, utc("2026-04-01T00:00:00Z"));
    }

    #[test]
    fn custom_day_week_and_multi_month_lengths() {
        let days = ResetSchedule::new(ResetUnit::Day, 10, 1).unwrap();
        let (start, next) =
            period_containing(date("2026-01-01"), days, utc("2026-01-15T10:00:00Z")).unwrap();
        assert_eq!(start, utc("2026-01-11T00:00:00Z"));
        assert_eq!(next, utc("2026-01-21T00:00:00Z"));

        let weeks = ResetSchedule::new(ResetUnit::Week, 2, 1).unwrap();
        let (start, next) =
            period_containing(date("2026-01-01"), weeks, utc("2026-01-14T00:00:00Z")).unwrap();
        assert_eq!(start, utc("2026-01-01T00:00:00Z"));
        assert_eq!(next, utc("2026-01-15T00:00:00Z"));

        let quarter = ResetSchedule::new(ResetUnit::Month, 3, 15).unwrap();
        let (start, next) =
            period_containing(date("2026-01-15"), quarter, utc("2026-05-01T00:00:00Z")).unwrap();
        assert_eq!(start, utc("2026-04-15T00:00:00Z"));
        assert_eq!(next, utc("2026-07-15T00:00:00Z"));
    }

    #[test]
    fn work_crossing_multiple_resets_advances_cleanly() {
        let schedule = ResetSchedule::new(ResetUnit::Month, 1, 1).unwrap();
        let (start, next) = advance_period(
            utc("2026-01-01T00:00:00Z"),
            utc("2026-02-01T00:00:00Z"),
            schedule,
            utc("2026-04-02T00:00:00Z"),
        )
        .unwrap();
        assert_eq!(start, utc("2026-04-01T00:00:00Z"));
        assert_eq!(next, utc("2026-05-01T00:00:00Z"));
    }
}
