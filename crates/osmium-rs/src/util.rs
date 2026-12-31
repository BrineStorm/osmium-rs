// Ported from util.cpp.
//
// Copyright (C) 2013-2026  Jochen Topf <jochen@topf.org>
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.
//
// This program is distributed in the hope that it will be useful,
// but WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
// GNU General Public License for more details.
//
// You should have received a copy of the GNU General Public License
// along with this program.  If not, see <https://www.gnu.org/licenses/>.
//! Helpers for the arguments of several commands.

use osmium_oxide::bounds::Bounds;
use osmium_oxide::file::path;
use osmium_oxide::location::Location;
use osmium_oxide::tags_filter::{StringMatcher, TagMatcher};
use osmium_oxide::timestamp::Timestamp;
use osmium_oxide::types::{EntityBits, ItemType};
use osmium_oxide::{Error, Result};

/// Splits a text at a separator. An empty text has no parts.
pub fn split(text: &[u8], separator: u8) -> Vec<&[u8]> {
    if text.is_empty() {
        return Vec::new();
    }
    text.split(|&c| c == separator).collect()
}

/// The lines of a text as `std::getline` returns them.
pub fn lines(text: &[u8]) -> impl Iterator<Item = &[u8]> {
    let text = text.strip_suffix(b"\n").map_or(text, |start| start);
    let count = if text.is_empty() { 0 } else { usize::MAX };
    text.split(|&c| c == b'\n').take(count)
}

/// What two names of the same regular file have in common.
#[cfg(unix)]
fn identity(name: &[u8]) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let data = std::fs::metadata(path(name)).ok()?;
    data.is_file().then(|| (data.dev(), data.ino()))
}

/// What two names of the same regular file have in common. Hard links differ.
#[cfg(not(unix))]
fn identity(name: &[u8]) -> Option<std::path::PathBuf> {
    let name = path(name);
    let is_file = std::fs::metadata(&name).ok()?.is_file();
    is_file.then(|| name.canonicalize().ok()).flatten()
}

/// Fails when a command would write over a file that it reads.
pub fn check_outputs<'a>(
    outputs: impl IntoIterator<Item = &'a [u8]>,
    inputs: impl IntoIterator<Item = &'a Vec<u8>>,
) -> Result<()> {
    // An empty name and "-" stand for the standard input and output.
    let is_file = |name: &[u8]| !name.is_empty() && name != b"-";
    let inputs: Vec<_> = inputs
        .into_iter()
        .filter(|name| is_file(name))
        .filter_map(|name| identity(name))
        .collect();
    for output in outputs {
        if is_file(output) && identity(output).is_some_and(|output| inputs.contains(&output)) {
            return Err(Error::parts(&[
                b"Output file '",
                output,
                b"' is also an input file.",
            ]));
        }
    }
    Ok(())
}

/// Reads all of a text file.
pub fn read_file(name: &[u8]) -> Result<Vec<u8>> {
    use std::io::Read;
    let mut data = Vec::new();
    let mut file = std::fs::File::open(path(name))
        .map_err(|_| Error::parts(&[b"Could not open file '", name, b"'"]))?;
    // An error while reading ends the text.
    let _ = file.read_to_end(&mut data);
    Ok(data)
}

/// The expressions in a file without comments and empty lines.
pub fn expressions(text: &[u8]) -> impl Iterator<Item = &[u8]> {
    let without_comment = |line: &'_ [u8]| line.iter().position(|&c| c == b'#');
    let parts = lines(text).map(move |line| &line[..without_comment(line).unwrap_or(line.len())]);
    let used = parts.filter(|line| !line.is_empty());
    used.map(|line| line.strip_suffix(b"\r").unwrap_or(line))
}

pub fn strip_spaces(mut text: &[u8]) -> &[u8] {
    while let [rest @ .., b' '] = text {
        text = rest;
    }
    while let [b' ', rest @ ..] = text {
        text = rest;
    }
    text
}

fn string_matcher(text: &[u8]) -> StringMatcher {
    match strip_spaces(text) {
        b"*" => StringMatcher::AlwaysTrue,
        [b'*', rest @ ..] => {
            StringMatcher::Substring(rest.strip_suffix(b"*").unwrap_or(rest).to_vec())
        }
        [prefix @ .., b'*'] => StringMatcher::Prefix(prefix.to_vec()),
        text if text.contains(&b',') => {
            let parts = split(text, b',').into_iter();
            StringMatcher::List(parts.map(|part| strip_spaces(part).to_vec()).collect())
        }
        text => StringMatcher::Equal(text.to_vec()),
    }
}

/// Parses `key`, `key=value` and `key!=value`.
pub fn tag_matcher(expression: &[u8]) -> TagMatcher {
    let Some(at) = expression.iter().position(|&c| c == b'=') else {
        return TagMatcher {
            key: string_matcher(expression),
            value: None,
            invert: false,
        };
    };
    let key = &expression[..at];
    let inverted = key.strip_suffix(b"!");
    TagMatcher {
        key: string_matcher(inverted.unwrap_or(key)),
        value: Some(string_matcher(&expression[at + 1..])),
        invert: inverted.is_some(),
    }
}

/// Splits an expression like `nw/key=value` into types and the rest.
pub fn filter_expression(text: &[u8]) -> Result<(EntityBits, &[u8])> {
    let Some(at) = text.iter().position(|&c| c == b'/') else {
        return Ok((EntityBits::NWR, text));
    };
    if at == 0 {
        return Ok((EntityBits::NWR, &text[1..]));
    }
    let mut types = EntityBits::NOTHING;
    for &c in &text[..at] {
        types |= match c {
            b'n' => EntityBits::NODE,
            b'w' => EntityBits::WAY,
            b'r' => EntityBits::RELATION,
            b'a' => EntityBits::AREA,
            _ => {
                return Err(Error::parts(&[
                    b"Unknown object type '",
                    &[c],
                    b"' (allowed are 'n', 'w', 'r', and 'a').",
                ]));
            }
        };
    }
    Ok((types, &text[at + 1..]))
}

/// Parses a bounding box from an option.
pub fn parse_box(text: &[u8], option: &str) -> Result<Bounds> {
    let [lon1, lat1, lon2, lat2] = split(text, b',')[..] else {
        return Err(Error::new(format!(
            "Need exactly four coordinates in {option} option."
        )));
    };
    let mut bounds = Bounds::default();
    for (lon, lat) in [(lon1, lat1), (lon2, lat2)] {
        let mut location = Location::default();
        location.set_lon(lon)?;
        location.set_lat(lat)?;
        bounds.extend(location);
    }
    if !bounds.valid() {
        return Err(Error::new(format!(
            "Invalid bounding box in {option} option. Format is LONG1,LAT1,LONG2,LAT2."
        )));
    }
    Ok(bounds)
}

pub fn now() -> Timestamp {
    let time = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    Timestamp(time.map_or(0, |time| time.as_secs() as u32))
}

pub fn parse_item_type(name: &[u8]) -> Result<ItemType> {
    match name {
        b"n" | b"node" => Ok(ItemType::Node),
        b"w" | b"way" => Ok(ItemType::Way),
        b"r" | b"relation" => Ok(ItemType::Relation),
        _ => Err(Error::parts(&[
            b"Unknown default type '",
            name,
            b"' (Allowed are 'node', 'way', and 'relation').",
        ])),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The cases are based on test/util/test_unit.cpp.
    #[test]
    fn matchers() {
        let text = |t: &str| t.as_bytes().to_vec();
        for (expression, expected) in [
            ("foo", StringMatcher::Equal(text("foo"))),
            (" foo ", StringMatcher::Equal(text("foo"))),
            ("", StringMatcher::Equal(text(""))),
            ("*", StringMatcher::AlwaysTrue),
            ("foo*", StringMatcher::Prefix(text("foo"))),
            ("*foo*", StringMatcher::Substring(text("foo"))),
            ("*foo", StringMatcher::Substring(text("foo"))),
            ("**", StringMatcher::Substring(text(""))),
            ("a, b", StringMatcher::List(vec![text("a"), text("b")])),
        ] {
            let matcher = string_matcher(expression.as_bytes());
            assert_eq!(matcher, expected, "{expression}");
        }
        for text in ["foo ", " foo", "foo    ", "    foo", "  foo "] {
            let expected = StringMatcher::Equal(b"foo".to_vec());
            assert_eq!(string_matcher(text.as_bytes()), expected);
        }
        for (expression, expected) in [
            (" foo* ", StringMatcher::Prefix(text("foo"))),
            (" *foo* ", StringMatcher::Substring(text("foo"))),
            (" * ", StringMatcher::AlwaysTrue),
            ("f*oo", StringMatcher::Equal(text("f*oo"))),
            ("*foo,bar", StringMatcher::Substring(text("foo,bar"))),
            (
                "foo,bar*,baz",
                StringMatcher::List(vec![text("foo"), text("bar*"), text("baz")]),
            ),
            (
                "  foo, bar   ,baz   ",
                StringMatcher::List(vec![text("foo"), text("bar"), text("baz")]),
            ),
        ] {
            let matcher = string_matcher(expression.as_bytes());
            assert_eq!(matcher, expected, "{expression}");
        }
        for (expression, key, value, expected) in [
            ("foo", "foo", "bar", true),
            ("foo=bar", "foo", "bar", true),
            ("foo!=bar", "foo", "baz", true),
            ("foo!=bar", "foo", "bar", false),
            ("highway=primary,secondary", "highway", "secondary", true),
            ("highway=primary,secondary", "highway", "residential", false),
            ("landuse,natural", "natural", "wood", true),
            ("landuse,natural", "highway", "motorway", false),
            ("addr:*", "addr:city", "Berlin", true),
            ("addr:*", "addr", "Berlin", false),
        ] {
            let matcher = tag_matcher(expression.as_bytes());
            let result = matcher.matches(key.as_bytes(), value.as_bytes());
            assert_eq!(result, expected, "{expression}");
        }
        let matcher = tag_matcher(b"highway!=primary,secondary");
        assert!(matcher.matches(b"highway", b"track"));
        assert!(!matcher.matches(b"highway", b"primary"));
        assert!(!matcher.matches(b"name", b"track"));
    }

    #[test]
    fn expressions_with_types() {
        let parse = |text: &'static str| filter_expression(text.as_bytes()).ok();
        assert_eq!(parse("foo"), Some((EntityBits::NWR, &b"foo"[..])));
        assert_eq!(parse("/foo"), Some((EntityBits::NWR, &b"foo"[..])));
        assert_eq!(parse("w/a/b"), Some((EntityBits::WAY, &b"a/b"[..])));
        assert_eq!(parse("n/foo"), Some((EntityBits::NODE, &b"foo"[..])));
        assert_eq!(parse("r/foo"), Some((EntityBits::RELATION, &b"foo"[..])));
        let types = EntityBits::NODE | EntityBits::WAY;
        assert_eq!(parse("nw/foo"), Some((types, &b"foo"[..])));
        assert_eq!(parse("foo/bar"), None);
        assert_eq!(parse("x/foo"), None);
        let lines: Vec<_> = expressions(b"a\r\n#b\n\nc#d\n").collect();
        assert_eq!(lines, [b"a", b"c"]);
    }
}
