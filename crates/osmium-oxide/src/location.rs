// Ported from osm/location.hpp of libosmium.
//
// Copyright 2013-2026 Jochen Topf <jochen@topf.org> and others (see README).
//
// Distributed under the Boost Software License, Version 1.0.
// The full text is in LICENSE.txt.
//! Coordinates as integers with seven digits after the decimal point.

use crate::error::{Error, Result};

pub const PRECISION: i32 = 10_000_000;
const UNDEFINED: i32 = i32::MAX;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Location {
    pub x: i32,
    pub y: i32,
}

impl Default for Location {
    fn default() -> Self {
        Self {
            x: UNDEFINED,
            y: UNDEFINED,
        }
    }
}

impl Location {
    pub fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }

    /// Large numbers give a location that is not valid.
    pub fn from_degrees(lon: f64, lat: f64) -> Self {
        let fix = |degrees: f64| (degrees * f64::from(PRECISION)).round() as i32;
        Self::new(fix(lon), fix(lat))
    }

    /// Whether both coordinates are set, `operator bool` in the original.
    pub fn is_set(self) -> bool {
        self.x != UNDEFINED && self.y != UNDEFINED
    }

    pub fn is_undefined(self) -> bool {
        self.x == UNDEFINED && self.y == UNDEFINED
    }

    /// Whether the location is on the earth.
    pub fn valid(self) -> bool {
        (-180 * i64::from(PRECISION)..=180 * i64::from(PRECISION)).contains(&i64::from(self.x))
            && (-90 * PRECISION..=90 * PRECISION).contains(&self.y)
    }

    pub fn lon(self) -> Result<f64> {
        self.check()?;
        Ok(f64::from(self.x) / f64::from(PRECISION))
    }

    pub fn lat(self) -> Result<f64> {
        self.check()?;
        Ok(f64::from(self.y) / f64::from(PRECISION))
    }

    fn check(self) -> Result<()> {
        if self.valid() {
            return Ok(());
        }
        Err(Error::location("invalid location"))
    }

    pub fn set_lon(&mut self, text: &[u8]) -> Result<()> {
        self.x = parse_whole(text)?;
        Ok(())
    }

    pub fn set_lat(&mut self, text: &[u8]) -> Result<()> {
        self.y = parse_whole(text)?;
        Ok(())
    }

    pub fn append_without_check(self, out: &mut Vec<u8>, separator: u8) {
        append_coordinate(out, self.x);
        out.push(separator);
        append_coordinate(out, self.y);
    }

    pub fn append(self, out: &mut Vec<u8>, separator: u8) -> Result<()> {
        self.check()?;
        self.append_without_check(out, separator);
        Ok(())
    }
}

fn parse_whole(text: &[u8]) -> Result<i32> {
    let mut at = 0;
    let value = parse_coordinate(text, &mut at)?;
    if at != text.len() {
        let rest = &text[at..];
        return Err(Error::location(
            [b"characters after coordinate: '", rest, b"'"].concat(),
        ));
    }
    Ok(value)
}

/// Parses a coordinate at the position and moves the position to its end.
pub fn parse_coordinate(text: &[u8], at: &mut usize) -> Result<i32> {
    let start = *at;
    let error = || {
        let full = text.get(start..).unwrap_or_default();
        Error::location([b"wrong format for coordinate: '", full, b"'"].concat())
    };
    let digit = |at: usize| {
        let c = text.get(at).copied().unwrap_or(0);
        c.is_ascii_digit().then(|| i64::from(c - b'0'))
    };
    // Reads digits and fails when there are `limit` of them.
    let digits = |at: &mut usize, limit: u32, value: &mut i64, keep: bool| {
        let mut left = limit;
        while left > 0
            && let Some(d) = digit(*at)
        {
            if keep {
                *value = *value * 10 + d;
            }
            *at += 1;
            left -= 1;
        }
        if left == 0 { Err(error()) } else { Ok(()) }
    };

    let mut result = 0i64;
    let mut scale = 8i64;
    let negative = text.get(*at) == Some(&b'-');
    if negative {
        *at += 1;
    }
    if text.get(*at) == Some(&b'.') {
        digit(*at + 1).ok_or_else(error)?;
    } else {
        result = digit(*at).ok_or_else(error)?;
        *at += 1;
        digits(at, 10, &mut result, true)?;
    }
    if text.get(*at) == Some(&b'.') {
        *at += 1;
        while scale > 0
            && let Some(d) = digit(*at)
        {
            result = result * 10 + d;
            scale -= 1;
            *at += 1;
        }
        // More digits have no effect.
        digits(at, 20, &mut result, false)?;
    }
    if matches!(text.get(*at), Some(b'e' | b'E')) {
        *at += 1;
        let negative = text.get(*at) == Some(&b'-');
        if negative {
            *at += 1;
        }
        let mut exponent = digit(*at).ok_or_else(error)?;
        *at += 1;
        digits(at, 5, &mut exponent, true)?;
        scale += if negative { -exponent } else { exponent };
    }
    while scale < 0 && result > 0 {
        result /= 10;
        scale += 1;
    }
    while scale > 0 {
        // This can wrap around. The result is 0 in the end for a large exponent.
        result = result.wrapping_mul(10);
        scale -= 1;
        if result == 0 {
            break;
        }
    }
    let result = result.wrapping_add(5) / 10;
    let result = if negative { -result } else { result };
    i32::try_from(result).map_err(|_| error())
}

pub fn append_coordinate(out: &mut Vec<u8>, value: i32) {
    if value < 0 {
        out.push(b'-');
    }
    let value = value.unsigned_abs();
    let precision = PRECISION.unsigned_abs();
    out.extend_from_slice((value / precision).to_string().as_bytes());
    let mut fraction = value % precision;
    if fraction != 0 {
        out.push(b'.');
        let mut unit = precision / 10;
        while fraction != 0 {
            out.push(b'0' + (fraction / unit) as u8);
            fraction %= unit;
            unit /= 10;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Option<i32> {
        parse_whole(text.as_bytes()).ok()
    }

    // The cases are based on test_location.cpp.
    #[test]
    fn coordinates_from_text() {
        for (text, value) in [
            ("0", 0),
            ("1", 10_000_000),
            ("-1", -10_000_000),
            ("1.1", 11_000_000),
            ("0.1234567", 1_234_567),
            ("0.12345670", 1_234_567),
            ("0.12345674", 1_234_567),
            ("0.12345675", 1_234_568),
            ("0.12345679", 1_234_568),
            ("-0.12345675", -1_234_568),
            ("180", 1_800_000_000),
            ("-90.0", -900_000_000),
            (".1", 1_000_000),
            ("1.2e2", 1_200_000_000),
            ("1.1e-1", 1_100_000),
            ("1e-10", 0),
            ("1.", 10_000_000),
            // A large exponent gives a 0.
            ("1e91", 0),
            ("1e99999", 0),
        ] {
            assert_eq!(parse(text), Some(value), "{text}");
        }
        for text in [
            "",
            "-",
            ".",
            "x",
            "1x",
            "1e",
            "1ex",
            "12345678901",
            "1e10",
            "1e1234567",
            "215",
            "+1",
            " 1",
        ] {
            assert_eq!(parse(text), None, "{text}");
        }
    }

    #[test]
    fn coordinates_to_text() {
        for (value, text) in [
            (0, "0"),
            (10_000_000, "1"),
            (-10_000_000, "-1"),
            (1, "0.0000001"),
            (-1_234_500, "-0.12345"),
            (1_800_000_000, "180"),
            (i32::MAX, "214.7483647"),
            (i32::MIN, "-214.7483648"),
        ] {
            let mut out = Vec::new();
            append_coordinate(&mut out, value);
            assert_eq!(String::from_utf8(out).unwrap(), text);
        }
    }
}
