//! AHP's five-field schedule expressions, evaluated in a named time zone.
//!
//! No cron crate has AHP's exact rules: the ones built on `jiff` read `*/2`
//! in a day field as unrestricted, refuse steps wider than a field, and take
//! extensions (`L`, `W`, `#`) that AHP forbids. What is hard about schedules,
//! time zones, is left to `jiff`.

use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::{AmbiguousOffset, TimeZone};

/// How far a schedule is searched: past the eight years between two leap days
/// around a century that has none.
const HORIZON_DAYS: usize = 3000;

const MONTHS: &[&str] = &[
    "JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC",
];
const WEEKDAYS: &[&str] = &["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"];

/// A parsed schedule. Each field is a set of bits, one for each value.
#[derive(Debug, Clone)]
pub(in crate::host) struct Cron {
    minutes: u64,
    hours: u64,
    days: u64,
    months: u64,
    /// Sunday is 0.
    weekdays: u64,
    /// Both day fields are restricted, so either one is enough.
    either_day: bool,
    zone: TimeZone,
}

struct Field {
    name: &'static str,
    min: u8,
    max: u8,
    /// Names for the values from `min` on.
    names: &'static [&'static str],
}

impl Field {
    fn value(&self, text: &str) -> Result<u8, String> {
        let named = self
            .names
            .iter()
            .position(|name| name.eq_ignore_ascii_case(text))
            .and_then(|at| u8::try_from(at).ok());
        if let Some(at) = named {
            return Ok(self.min + at);
        }
        text.parse()
            .ok()
            .filter(|_| text.bytes().all(|byte| byte.is_ascii_digit()))
            .filter(|value| (self.min..=self.max).contains(value))
            .ok_or_else(|| format!("{text:?} is not a {}", self.name))
    }

    /// One value, a range, or a step on `*` or a range.
    fn item(&self, text: &str) -> Result<u64, String> {
        let (base, step) = match text.split_once('/') {
            None => (text, None),
            Some((base, step)) => {
                let digits = step.bytes().all(|byte| byte.is_ascii_digit());
                // A step past the field's width still names its first value.
                let step = step.parse::<u64>().ok().filter(|step| digits && *step > 0);
                let step = step.ok_or_else(|| format!("{text:?} has no positive step"))?;
                (base, Some(usize::try_from(step).unwrap_or(usize::MAX)))
            }
        };
        let (first, last) = if base == "*" && step.is_some() {
            (self.min, self.max)
        } else if let Some((first, last)) = base.split_once('-') {
            let first = self.value(first)?;
            // `FRI-SUN`: Sunday also ends the week.
            let last = match self.value(last)? {
                0 if first > 0 && self.max == 7 => 7,
                last => last,
            };
            (first, last)
        } else if step.is_some() {
            return Err(format!("{text:?} steps over neither * nor a range"));
        } else {
            let value = self.value(base)?;
            (value, value)
        };
        if first > last {
            return Err(format!("the range {base:?} ends before it starts"));
        }
        Ok((first..=last)
            .step_by(step.unwrap_or(1))
            .fold(0, |set, value| set | 1 << value))
    }

    fn parse(&self, text: &str) -> Result<u64, String> {
        if text == "*" {
            return Ok((self.min..=self.max).fold(0, |set, value| set | 1 << value));
        }
        text.split(',')
            .try_fold(0, |set, item| Ok(set | self.item(item)?))
    }
}

fn bits(set: u64) -> impl Iterator<Item = i8> {
    (0..60).filter(move |value| set & (1 << value) != 0)
}

impl Cron {
    /// Read `expression`, or say what is wrong with it.
    pub(in crate::host) fn parse(expression: &str, zone: &str) -> Result<Self, String> {
        let fields: Vec<&str> = expression.split_whitespace().collect();
        let [minute, hour, day, month, weekday] = fields[..] else {
            return Err(format!(
                "a schedule has five fields (minute hour day month weekday), not {}",
                fields.len()
            ));
        };
        let field = |name, min, max, names| Field {
            name,
            min,
            max,
            names,
        };
        let mut weekdays = field("weekday", 0, 7, WEEKDAYS).parse(weekday)?;
        if weekdays & (1 << 7) != 0 {
            weekdays |= 1;
        }
        Ok(Self {
            minutes: field("minute", 0, 59, &[]).parse(minute)?,
            hours: field("hour", 0, 23, &[]).parse(hour)?,
            days: field("day of the month", 1, 31, &[]).parse(day)?,
            months: field("month", 1, 12, MONTHS).parse(month)?,
            weekdays,
            either_day: day != "*" && weekday != "*",
            zone: TimeZone::get(zone).map_err(|_| format!("unknown time zone {zone:?}"))?,
        })
    }

    fn on(&self, date: Date) -> bool {
        let day = self.days & (1 << date.day()) != 0;
        let weekday = self.weekdays & (1 << date.weekday().to_sunday_zero_offset()) != 0;
        let matches = if self.either_day {
            day || weekday
        } else {
            day && weekday
        };
        matches && self.months & (1 << date.month()) != 0
    }

    /// Every occurrence on a local date. A minute the clocks skip has none, and
    /// one they repeat has two.
    fn instants(&self, date: Date) -> Vec<Timestamp> {
        let mut found = Vec::new();
        if !self.on(date) {
            return found;
        }
        for hour in bits(self.hours) {
            for minute in bits(self.minutes) {
                let local = date.at(hour, minute, 0, 0);
                let offsets = match self.zone.to_ambiguous_timestamp(local).offset() {
                    AmbiguousOffset::Unambiguous { offset } => [Some(offset), None],
                    AmbiguousOffset::Gap { .. } => [None, None],
                    AmbiguousOffset::Fold { before, after } => [Some(before), Some(after)],
                };
                found.extend(
                    offsets
                        .into_iter()
                        .flatten()
                        .filter_map(|offset| offset.to_timestamp(local).ok()),
                );
            }
        }
        found
    }

    /// The first occurrence after `after`, if there ever is one.
    pub(in crate::host) fn next_after(&self, after: Timestamp) -> Option<Timestamp> {
        // Clocks going back over midnight put an earlier date after a later one,
        // so a date's neighbors are looked at too.
        let start = self.zone.to_datetime(after).date().yesterday().ok()?;
        let mut first: Option<Timestamp> = None;
        for date in start.series(jiff::Span::new().days(1)).take(HORIZON_DAYS) {
            let done = first.is_some();
            let on_date = self.instants(date).into_iter().filter(|at| *at > after);
            first = on_date.chain(first).min();
            if done {
                break;
            }
        }
        first
    }

    /// The last occurrence after `after` and not later than `now`.
    pub(in crate::host) fn last_between(
        &self,
        after: Timestamp,
        now: Timestamp,
    ) -> Option<Timestamp> {
        let start = self.zone.to_datetime(now).date().tomorrow().ok()?;
        let end = self.zone.to_datetime(after).date().yesterday().ok()?;
        let mut last: Option<Timestamp> = None;
        for date in start.series(jiff::Span::new().days(-1)).take(HORIZON_DAYS) {
            let done = last.is_some();
            let on_date = self.instants(date).into_iter();
            last = on_date
                .filter(|at| *at > after && *at <= now)
                .chain(last)
                .max();
            if done || date <= end {
                break;
            }
        }
        last
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    fn next(expression: &str, zone: &str, after: &str, count: usize) -> Vec<String> {
        let cron = Cron::parse(expression, zone).unwrap();
        let mut from = at(after);
        let mut found = Vec::new();
        while found.len() < count {
            let Some(next) = cron.next_after(from) else {
                break;
            };
            found.push(next.to_string());
            from = next;
        }
        found
    }

    #[test]
    fn the_guides_examples() {
        let from = "2026-10-02T12:00:30Z"; // a Friday
        assert_eq!(next("0 * * * *", "UTC", from, 1), ["2026-10-02T13:00:00Z"]);
        assert_eq!(
            next("30 9 * * *", "Europe/Berlin", from, 1),
            ["2026-10-03T07:30:00Z"]
        );
        assert_eq!(
            next("30 9 * * MON-FRI", "UTC", from, 1),
            ["2026-10-05T09:30:00Z"]
        );
        assert_eq!(
            next("0 0 1,15 * *", "UTC", from, 2),
            ["2026-10-15T00:00:00Z", "2026-11-01T00:00:00Z"]
        );
        assert_eq!(
            next("*/15 * * * *", "UTC", from, 2),
            ["2026-10-02T12:15:00Z", "2026-10-02T12:30:00Z"]
        );
    }

    #[test]
    fn restricted_day_fields_match_either_and_a_step_restricts() {
        let from = "2026-10-02T12:00:00Z";
        // The 13th is a Tuesday; Fridays are the 9th and the 16th.
        assert_eq!(
            next("0 0 13 * FRI", "UTC", from, 3),
            [
                "2026-10-09T00:00:00Z",
                "2026-10-13T00:00:00Z",
                "2026-10-16T00:00:00Z"
            ]
        );
        // `*/10` is not `*`: the 1st, 11th, 21st, 31st, or a Monday.
        assert_eq!(
            next("0 0 */10 * MON", "UTC", from, 3),
            [
                "2026-10-05T00:00:00Z",
                "2026-10-11T00:00:00Z",
                "2026-10-12T00:00:00Z"
            ]
        );
    }

    #[test]
    fn sunday_is_zero_seven_and_the_end_of_a_range() {
        let from = "2026-10-02T12:00:00Z";
        for weekday in ["0", "7", "sun", "SUN"] {
            assert_eq!(
                next(&format!("0 0 * * {weekday}"), "UTC", from, 1),
                ["2026-10-04T00:00:00Z"],
                "{weekday}"
            );
        }
        for weekday in ["SAT-SUN", "6-7", "6-0"] {
            assert_eq!(
                next(&format!("0 0 * * {weekday}"), "UTC", from, 3),
                [
                    "2026-10-03T00:00:00Z",
                    "2026-10-04T00:00:00Z",
                    "2026-10-10T00:00:00Z"
                ],
                "{weekday}"
            );
        }
    }

    #[test]
    fn a_skipped_minute_has_no_occurrence_and_a_repeated_one_has_two() {
        // New York goes from 02:00 to 03:00 on 2026-03-08.
        assert_eq!(
            next("30 2 * * *", "America/New_York", "2026-03-07T12:00:00Z", 1),
            ["2026-03-09T06:30:00Z"]
        );
        // And from 02:00 back to 01:00 on 2026-11-01.
        assert_eq!(
            next("30 1 * * *", "America/New_York", "2026-10-31T12:00:00Z", 3),
            [
                "2026-11-01T05:30:00Z",
                "2026-11-01T06:30:00Z",
                "2026-11-02T06:30:00Z"
            ]
        );
        // Every quarter of an hour stays in order across the repeated hour.
        assert_eq!(
            next(
                "*/30 * * * *",
                "America/New_York",
                "2026-11-01T04:59:00Z",
                5
            ),
            [
                "2026-11-01T05:00:00Z",
                "2026-11-01T05:30:00Z",
                "2026-11-01T06:00:00Z",
                "2026-11-01T06:30:00Z",
                "2026-11-01T07:00:00Z"
            ]
        );
    }

    #[test]
    fn leap_days_are_found_and_impossible_dates_never_are() {
        assert_eq!(
            next("0 0 29 2 *", "UTC", "2096-03-01T00:00:00Z", 1),
            ["2104-02-29T00:00:00Z"]
        );
        let never = Cron::parse("0 0 31 2 *", "UTC").unwrap();
        assert_eq!(never.next_after(at("2026-01-01T00:00:00Z")), None);
    }

    #[test]
    fn the_last_missed_occurrence_is_found() {
        let cron = Cron::parse("0 9 * * *", "UTC").unwrap();
        let from = at("2026-10-02T09:00:00Z");
        assert_eq!(cron.last_between(from, at("2026-10-03T08:59:59Z")), None);
        assert_eq!(
            cron.last_between(from, at("2026-10-03T09:00:00Z")),
            Some(at("2026-10-03T09:00:00Z"))
        );
        assert_eq!(
            cron.last_between(from, at("2027-01-01T00:00:00Z")),
            Some(at("2026-12-31T09:00:00Z"))
        );
        // The clock went back.
        assert_eq!(cron.last_between(from, at("2026-09-01T00:00:00Z")), None);
    }

    #[test]
    fn only_the_protocols_grammar_is_taken() {
        for good in [
            "0-59 0-23 1-31 1-12 0-7",
            "1-30/2 */90 05 jan,Mar-MAY MON,WED",
            "0,*/20 * * * *",
            "  0\t0  * * *  ",
        ] {
            let parsed = Cron::parse(good, "UTC").map(drop);
            assert_eq!(parsed, Ok(()), "{good}");
        }
        for bad in [
            "",
            "* * * *",
            "* * * * * *",
            "@daily",
            "60 * * * *",
            "* 24 * * *",
            "* * 0 * *",
            "* * 32 * *",
            "* * * 13 *",
            "* * * * 8",
            "* * ? * *",
            "* * L * *",
            "* * 15W * *",
            "* * * * 5#3",
            "* * * * 5L",
            "H * * * *",
            "5/10 * * * *",
            "*/0 * * * *",
            "*/ * * * *",
            "*/+5 * * * *",
            "+5 * * * *",
            "-5 * * * *",
            "30-10 * * * *",
            "1,,2 * * * *",
            "1, * * * *",
            "*,5 * * * *",
            "* * * MON *",
            "* * JAN * *",
        ] {
            assert!(Cron::parse(bad, "UTC").is_err(), "{bad:?}");
        }
        for zone in ["", "Mars/Olympus", "+02:00", "../../etc/passwd"] {
            assert!(Cron::parse("* * * * *", zone).is_err(), "{zone:?}");
        }
    }
}
