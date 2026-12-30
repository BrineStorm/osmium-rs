// Ported from io/detail/string_util.hpp of libosmium.
//
// Copyright 2013-2026 Jochen Topf <jochen@topf.org> and others (see README).
//
// Distributed under the Boost Software License, Version 1.0.
// The full text is in LICENSE.txt.
//! Encodings of texts in the output formats.

use crate::error::{Error, Result};

/// Reads a code point and returns its length, which depends only on the first
/// byte.
fn next_codepoint(text: &[u8]) -> Result<(u32, usize)> {
    let first = u32::from(text[0]);
    let (length, bits) = match first {
        0..0x80 => (1, first),
        0xc0..0xe0 => (2, first & 0x1f),
        0xe0..0xf0 => (3, first & 0x0f),
        0xf0..0xf8 => (4, first & 0x07),
        _ => return Err(Error::new("invalid Unicode codepoint")),
    };
    if text.len() < length {
        return Err(Error::new("incomplete Unicode codepoint"));
    }
    let rest = text[1..length].iter();
    let codepoint = rest.fold(bits, |value, &c| (value << 6) | u32::from(c & 0x3f));
    Ok((codepoint, length))
}

/// Writes the text and lets `encode` write the code points that are not plain.
fn append_encoded(
    out: &mut Vec<u8>,
    mut text: &[u8],
    is_plain: fn(u32) -> bool,
    mut encode: impl FnMut(&mut Vec<u8>, u32),
) -> Result<()> {
    while !text.is_empty() {
        let (codepoint, length) = next_codepoint(text)?;
        let (this, rest) = text.split_at(length);
        if is_plain(codepoint) {
            out.extend_from_slice(this);
        } else {
            encode(out, codepoint);
        }
        text = rest;
    }
    Ok(())
}

/// The last four digits and those of the first two that are not 0.
fn hex_digits(c: u32) -> String {
    let high = c >> 16;
    let mut out = String::new();
    for digit in [high >> 4, high & 0xf] {
        if digit > 0 {
            out.push_str(&format!("{digit:X}"));
        }
    }
    out + &format!("{:04X}", c & 0xffff)
}

/// The encoding of OPL files, where `%20%` stands for a space.
pub fn append_opl(out: &mut Vec<u8>, text: &[u8]) -> Result<()> {
    let is_plain = |c| {
        matches!(c, 0x21..=0x24 | 0x26..=0x2b | 0x2d..=0x3c | 0x3e..=0x3f
            | 0x41..=0x7e | 0xa1..=0xac | 0xae..=0x5ff)
    };
    append_encoded(out, text, is_plain, |out, c| {
        let hex = if c <= 0xff {
            format!("%{c:02x}%")
        } else {
            format!("%{}%", hex_digits(c).to_lowercase())
        };
        out.extend_from_slice(hex.as_bytes());
    })
}

/// The encoding of the debug format, with the codes for colors around the
/// characters that are not plain.
pub fn append_debug(out: &mut Vec<u8>, text: &[u8], prefix: &str, suffix: &str) -> Result<()> {
    let is_plain = |c| {
        matches!(c, 0x20..=0x21 | 0x23..=0x3b | 0x3d | 0x3f..=0x7e
            | 0xa1..=0xac | 0xae..=0x5ff)
    };
    append_encoded(out, text, is_plain, |out, c| {
        out.extend_from_slice(format!("{prefix}<U+{}>{suffix}", hex_digits(c)).as_bytes());
    })
}

pub fn append_xml(out: &mut Vec<u8>, text: &[u8]) {
    for &c in text {
        let entity: &[u8] = match c {
            b'&' => b"&amp;",
            b'"' => b"&quot;",
            b'\'' => b"&apos;",
            b'<' => b"&lt;",
            b'>' => b"&gt;",
            b'\n' => b"&#xA;",
            b'\r' => b"&#xD;",
            b'\t' => b"&#x9;",
            _ => {
                out.push(c);
                continue;
            }
        };
        out.extend_from_slice(entity);
    }
}

/// Writes any number the way the original does, also those that are no
/// Unicode characters.
pub fn append_codepoint(out: &mut Vec<u8>, codepoint: u32) {
    let next = |shift: u32| ((codepoint >> shift) & 0x3f) as u8 | 0x80;
    match codepoint {
        0..0x80 => out.push(codepoint as u8),
        0x80..0x800 => out.extend([(codepoint >> 6) as u8 | 0xc0, next(0)]),
        0x800..0x10000 => out.extend([(codepoint >> 12) as u8 | 0xe0, next(6), next(0)]),
        _ => out.extend([(codepoint >> 18) as u8 | 0xf0, next(12), next(6), next(0)]),
    }
}

pub fn append_int(out: &mut Vec<u8>, value: i64) {
    let mut digits = [0; 20];
    let mut at = digits.len();
    let mut rest = value.unsigned_abs();
    loop {
        at -= 1;
        digits[at] = b'0' + (rest % 10) as u8;
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    if value < 0 {
        out.push(b'-');
    }
    out.extend_from_slice(&digits[at..]);
}

/// Reads a number like `strtoll`. Fails when there is anything after it.
pub(crate) fn parse_integer(text: &[u8]) -> Option<i64> {
    let start = text.iter().position(|c| !matches!(c, b' ' | 9..=13))?;
    let (is_negative, digits) = match &text[start..] {
        [b'-', rest @ ..] => (true, rest),
        [b'+', rest @ ..] => (false, rest),
        rest => (false, rest),
    };
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let value = digits.iter().fold(0i64, |n, c| {
        let digit = i64::from(c - b'0');
        let n = n.saturating_mul(10);
        if is_negative {
            n.saturating_sub(digit)
        } else {
            n.saturating_add(digit)
        }
    });
    Some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    // The cases are based on test_output_utils.cpp.
    #[test]
    fn opl() {
        for (text, expected) in [
            ("a\nb", "a%0a%b"),
            (" ", "%20%"),
            ("\u{1}", "%01%"),
            ("\u{ad}", "%ad%"),
            ("%,=@", "%25%%2c%%3d%%40%"),
            ("Ä", "Ä"),
            ("\u{30dc}", "%30dc%"),
            ("\u{1f6eb}", "%1f6eb%"),
        ] {
            let mut out = Vec::new();
            append_opl(&mut out, text.as_bytes()).unwrap();
            assert_eq!(String::from_utf8(out).unwrap(), expected);
        }
        assert!(append_opl(&mut Vec::new(), b"\x80").is_err());
        assert!(append_opl(&mut Vec::new(), b"\xc3").is_err());
    }

    #[test]
    fn debug() {
        let mut out = Vec::new();
        append_debug(&mut out, "a\"\n\u{1f6eb}".as_bytes(), "[", "]").unwrap();
        let expected = "a[<U+0022>][<U+000A>][<U+1F6EB>]";
        assert_eq!(String::from_utf8(out).unwrap(), expected);
    }

    #[test]
    fn integers() {
        for value in [0, 7, -7, 10, i64::MAX, i64::MIN] {
            let mut out = Vec::new();
            append_int(&mut out, value);
            assert_eq!(String::from_utf8(out).unwrap(), value.to_string());
        }
    }
}
