// Ported from osm/types.hpp, osm/item_type.hpp, osm/entity_bits.hpp and osm/types_from_string.hpp of libosmium.
//
// Copyright 2013-2026 Jochen Topf <jochen@topf.org> and others (see README).
//
// Distributed under the Boost Software License, Version 1.0.
// The full text is in LICENSE.txt.
//! Types of entities and the numbers in their attributes.

use crate::error::{Error, Result};

/// The longest key, value or role in bytes.
pub const MAX_STRING_LENGTH: usize = 256 * 4;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ItemType {
    #[default]
    Undefined = 0,
    Node = 1,
    Way = 2,
    Relation = 3,
    Area = 4,
    Changeset = 5,
}

impl ItemType {
    pub fn from_char(c: u8) -> Self {
        match c {
            b'n' => Self::Node,
            b'w' => Self::Way,
            b'r' => Self::Relation,
            b'a' => Self::Area,
            b'c' => Self::Changeset,
            _ => Self::Undefined,
        }
    }

    pub fn to_char(self) -> u8 {
        match self {
            Self::Node => b'n',
            Self::Way => b'w',
            Self::Relation => b'r',
            Self::Area => b'a',
            Self::Changeset => b'c',
            Self::Undefined => b'X',
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Node => "node",
            Self::Way => "way",
            Self::Relation => "relation",
            Self::Area => "area",
            Self::Changeset => "changeset",
            Self::Undefined => "undefined",
        }
    }

    /// Whether relations can have members of this type.
    pub fn is_nwr(self) -> bool {
        matches!(self, Self::Node | Self::Way | Self::Relation)
    }
}

/// A set of entity types.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EntityBits(u8);

impl EntityBits {
    pub const NOTHING: Self = Self(0);
    pub const NODE: Self = Self(0x01);
    pub const WAY: Self = Self(0x02);
    pub const RELATION: Self = Self(0x04);
    pub const NWR: Self = Self(0x07);
    pub const AREA: Self = Self(0x08);
    pub const CHANGESET: Self = Self(0x10);
    pub const ALL: Self = Self(0x1f);

    /// Whether the sets have a common type.
    pub fn has(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }

    pub fn has_type(self, item_type: ItemType) -> bool {
        self.has(match item_type {
            ItemType::Node => Self::NODE,
            ItemType::Way => Self::WAY,
            ItemType::Relation => Self::RELATION,
            ItemType::Area => Self::AREA,
            ItemType::Changeset => Self::CHANGESET,
            ItemType::Undefined => Self::NOTHING,
        })
    }
}

impl std::ops::BitOr for EntityBits {
    type Output = Self;
    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

impl std::ops::BitOrAssign for EntityBits {
    fn bitor_assign(&mut self, other: Self) {
        self.0 |= other.0;
    }
}

/// Parses all of the input like `strtoll` and `strtoul` do in the original,
/// where white space at the start is not allowed. Too large numbers saturate.
fn parse_number(input: &[u8]) -> Option<i64> {
    let (negative, digits) = match input {
        [b'-', rest @ ..] => (true, rest),
        [b'+', rest @ ..] => (false, rest),
        _ => (false, input),
    };
    if digits.is_empty() {
        return None;
    }
    let mut value = 0i64;
    for &c in digits {
        if !c.is_ascii_digit() {
            return None;
        }
        let digit = i64::from(c - b'0');
        value = value.saturating_mul(10);
        value = if negative {
            value.saturating_sub(digit)
        } else {
            value.saturating_add(digit)
        };
    }
    Some(value)
}

pub fn string_to_object_id(input: &[u8]) -> Result<i64> {
    parse_number(input)
        .filter(|&id| id != i64::MIN && id != i64::MAX)
        .ok_or_else(|| Error::value([b"illegal id: '", input, b"'"].concat()))
}

fn string_to_u32(input: &[u8], name: &str) -> Result<u32> {
    if input == b"-1" {
        return Ok(0);
    }
    parse_number(input)
        .filter(|_| !input.starts_with(b"-"))
        .and_then(|value| u32::try_from(value).ok())
        .filter(|&value| value != u32::MAX)
        .ok_or_else(|| Error::value([b"illegal ", name.as_bytes(), b": '", input, b"'"].concat()))
}

pub fn string_to_object_version(input: &[u8]) -> Result<u32> {
    string_to_u32(input, "version")
}

pub fn string_to_changeset_id(input: &[u8]) -> Result<u32> {
    string_to_u32(input, "changeset")
}

pub fn string_to_uid(input: &[u8]) -> Result<u32> {
    string_to_u32(input, "user id")
}

pub fn string_to_num_changes(input: &[u8]) -> Result<u32> {
    string_to_u32(input, "value for num changes")
}

pub fn string_to_num_comments(input: &[u8]) -> Result<u32> {
    string_to_u32(input, "value for num comments")
}

#[cfg(test)]
mod tests {
    use super::*;

    // The cases are based on test_types_from_string.cpp.
    #[test]
    fn ids() {
        for (text, id) in [("0", 0), ("17", 17), ("-1", -1)] {
            assert_eq!(string_to_object_id(text.as_bytes()), Ok(id));
        }
        let largest = "9223372036854775806";
        assert_eq!(string_to_object_id(largest.as_bytes()), Ok(i64::MAX - 1));
        for text in ["", " ", " 22", "x", "0x1", "12a", "12345678901234567890"] {
            assert!(string_to_object_id(text.as_bytes()).is_err(), "{text}");
        }
    }

    #[test]
    fn versions() {
        for (text, version) in [("0", 0), ("1", 1), ("-1", 0), ("4294967294", u32::MAX - 1)] {
            assert_eq!(string_to_object_version(text.as_bytes()), Ok(version));
        }
        for text in ["", " ", " 22", "-2", "x", "0x1", "12a", "4294967295"] {
            assert!(string_to_object_version(text.as_bytes()).is_err(), "{text}");
        }
    }
}
