//! Civil dates in UTC on epoch milliseconds: proleptic Gregorian, total on `i64`, after Howard
//! Hinnant's `days_from_civil` and `civil_from_days`
//! (<https://howardhinnant.github.io/date_algorithms.html>).
//!
//! Callers pass moments derived from the model's timestamps (1970 to 9999, plus at most a few
//! centuries of window arithmetic either side), so nothing here comes near overflowing `i64`.

/// Milliseconds in a day.
pub(crate) const DAY_MS: i64 = 86_400_000;

/// A date in the proleptic Gregorian calendar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Date {
    /// The year; year 0 is 1 BC.
    pub(crate) year: i64,
    /// The month, 1 to 12.
    pub(crate) month: i64,
    /// The day of the month, 1 to 31.
    pub(crate) day: i64,
}

/// A moment split into its UTC date and the milliseconds since that date's midnight.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Moment {
    pub(crate) date: Date,
    /// Milliseconds since midnight, 0 to `DAY_MS` − 1.
    pub(crate) time: i64,
}

impl Moment {
    /// The UTC date and time of day of `at`, in epoch milliseconds.
    pub(crate) fn of(at: i64) -> Self {
        Self {
            date: date_of_day(at.div_euclid(DAY_MS)),
            time: at.rem_euclid(DAY_MS),
        }
    }

    /// The moment in epoch milliseconds.
    pub(crate) fn epoch_ms(self) -> i64 {
        day_of_date(self.date) * DAY_MS + self.time
    }
}

impl Date {
    /// Months since year 0's January, so months add and subtract as integers.
    pub(crate) fn month_index(self) -> i64 {
        self.year * 12 + (self.month - 1)
    }

    /// The first of the month `index` months after year 0's January.
    pub(crate) fn first_of_month(index: i64) -> Self {
        Self {
            year: index.div_euclid(12),
            month: index.rem_euclid(12) + 1,
            day: 1,
        }
    }
}

/// Whether `year` has a February 29.
fn is_leap(year: i64) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

/// How many days `month` (1 to 12) of `year` has.
pub(crate) fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        2 if is_leap(year) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Days since 1970-01-01 of `date`.
pub(crate) fn day_of_date(date: Date) -> i64 {
    let year = if date.month <= 2 {
        date.year - 1
    } else {
        date.year
    };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let shifted_month = if date.month > 2 {
        date.month - 3
    } else {
        date.month + 9
    };
    let day_of_year = (153 * shifted_month + 2) / 5 + date.day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The date `days` days after 1970-01-01.
pub(crate) fn date_of_day(days: i64) -> Date {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400;
    Date {
        year: if month <= 2 { year + 1 } else { year },
        month,
        day,
    }
}

/// The weekday of the day `days` days after 1970-01-01, counting from Sunday as 0. That day was
/// a Thursday.
pub(crate) fn weekday_of_day(days: i64) -> i64 {
    (days + 4).rem_euclid(7)
}
