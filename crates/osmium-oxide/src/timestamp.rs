// Ported from osm/timestamp.hpp of libosmium.
//
// Copyright 2013-2026 Jochen Topf <jochen@topf.org> and others (see README).
//
// Distributed under the Boost Software License, Version 1.0.
// The full text is in LICENSE.txt.
//! Seconds since 1970 and their form in OSM files.

use crate::error::{Error, Result};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Timestamp(pub u32);

/// The days from the start of 1970 to the date, for years from 1970 on.
fn days(year: u32, month: u32, day: u32) -> u32 {
    let leap = |y: u32| y / 4 - y / 100 + y / 400;
    let is_leap = u32::from(leap(year) != leap(year - 1));
    let before = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];
    let month_days = before[month as usize] + if month > 1 { is_leap } else { 0 };
    (year - 1970) * 365 + leap(year - 1) - leap(1969) + month_days + day - 1
}

impl Timestamp {
    pub const START_OF_TIME: Self = Self(1);
    pub const END_OF_TIME: Self = Self(u32::MAX);

    pub fn valid(self) -> bool {
        self.0 != 0
    }

    /// Parses the start of the text and returns the length of the timestamp.
    pub fn parse_start(text: &[u8]) -> Result<(Self, usize)> {
        Self::parse_fields(text)
            .ok_or_else(|| Error::value([b"can not parse timestamp: '", text, b"'"].concat()))
    }

    fn parse_fields(text: &[u8]) -> Option<(Self, usize)> {
        let pattern = b"dddd-dd-ddTdd:dd:dd";
        let start = text.get(..pattern.len())?;
        let fits = |(c, &p): (&u8, &u8)| match p {
            b'd' => c.is_ascii_digit(),
            _ => *c == p,
        };
        if !start.iter().zip(pattern).all(fits) {
            return None;
        }
        let mut end = pattern.len();
        if matches!(text.get(end), Some(b'.' | b',')) {
            // Fractions of seconds have no effect.
            let digits = text[end + 1..].iter().take_while(|c| c.is_ascii_digit());
            let count = digits.count();
            if count == 0 {
                return None;
            }
            end += 1 + count;
        }
        if text.get(end) != Some(&b'Z') {
            return None;
        }
        let number = |from: usize, to: usize| {
            let digits = start[from..to].iter();
            digits.fold(0, |n, &c| n * 10 + u32::from(c - b'0'))
        };
        let (year, month, day) = (number(0, 4), number(5, 7), number(8, 10));
        let (hour, minute, second) = (number(11, 13), number(14, 16), number(17, 19));
        let lengths = [31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
        let length = *lengths.get(month.checked_sub(1)? as usize)?;
        if year < 1900 || day < 1 || day > length || hour > 23 || minute > 59 || second > 60 {
            return None;
        }
        let of_day = hour * 3600 + minute * 60 + second;
        let seconds = if year >= 1970 {
            i64::from(days(year, month - 1, day)) * 86400
        } else {
            // Any 400 years in a row have the same number of days.
            (i64::from(days(year + 400, month - 1, day)) - 146_097) * 86400
        } + i64::from(of_day);
        // Times outside of the range wrap.
        Some((Self(seconds as u32), end + 1))
    }

    /// Parses all of the text.
    pub fn parse(text: &[u8]) -> Result<Self> {
        let (timestamp, length) = Self::parse_start(text)?;
        if length != text.len() {
            return Err(Error::value(
                "can not parse timestamp: garbage after timestamp",
            ));
        }
        Ok(timestamp)
    }

    /// Appends nothing for a timestamp that is not set.
    pub fn append_iso(self, out: &mut Vec<u8>) {
        if self.valid() {
            self.append_iso_all(out);
        }
    }

    pub fn append_iso_all(self, out: &mut Vec<u8>) {
        let (day, second) = (self.0 / 86400, self.0 % 86400);
        // The algorithm counts from March 1 in the year 0.
        let z = day + 719_468;
        let era = z / 146_097;
        let doe = z % 146_097;
        let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = doy - (153 * mp + 2) / 5 + 1;
        let month = if mp < 10 { mp + 3 } else { mp - 9 };
        let year = yoe + era * 400 + u32::from(month <= 2);
        for (value, digits, end) in [
            (year, 4, b'-'),
            (month, 2, b'-'),
            (day, 2, b'T'),
            (second / 3600, 2, b':'),
            (second / 60 % 60, 2, b':'),
            (second % 60, 2, b'Z'),
        ] {
            for power in (0..digits).rev() {
                out.push(b'0' + (value / 10u32.pow(power) % 10) as u8);
            }
            out.push(end);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn iso(seconds: u32) -> String {
        let mut out = Vec::new();
        Timestamp(seconds).append_iso_all(&mut out);
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn conversion_in_both_directions() {
        for (text, seconds) in [
            ("1970-01-01T00:00:01Z", 1),
            ("2000-01-01T00:00:00Z", 946_684_800),
            ("2000-02-29T23:59:59Z", 951_868_799),
            ("2021-01-01T00:00:00Z", 1_609_459_200),
            ("2100-03-01T00:00:00Z", 4_107_542_400),
            ("2106-02-07T06:28:15Z", u32::MAX),
        ] {
            let parsed = Timestamp::parse(text.as_bytes());
            assert_eq!(parsed, Ok(Timestamp(seconds)), "{text}");
            assert_eq!(iso(seconds), text);
        }
        // Every day once.
        for day in 0..u32::MAX / 86400 {
            let text = iso(day * 86400);
            assert_eq!(
                Timestamp::parse(text.as_bytes()),
                Ok(Timestamp(day * 86400))
            );
        }
    }

    // The cases are based on test_timestamp.cpp.
    #[test]
    fn wrong_format() {
        for text in [
            "",
            "x",
            "2000-01-01T00:00:00",
            "2000-01-01x00:00:00Z",
            "2000-01-01T00:00:0dZ",
            "dddd-dd-ddTdd:dd:ddZ",
            "2000-00-01T00:00:00Z",
            "2000-13-01T00:00:00Z",
            "2000-01-32T00:00:00Z",
            "2000-01-01T24:00:00Z",
            "2000-01-01T00:60:00Z",
            "2000-01-01T00:00:61Z",
            "2000-01-01T00:00:00.Z",
            "2000-01-01T00:00:00Zx",
        ] {
            assert!(Timestamp::parse(text.as_bytes()).is_err(), "{text}");
        }
        let fraction = Timestamp::parse(b"2000-01-01T00:00:00.123Z");
        assert_eq!(fraction, Ok(Timestamp(946_684_800)));
    }
}
