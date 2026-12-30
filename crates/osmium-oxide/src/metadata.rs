// Ported from osm/metadata_options.hpp of libosmium.
//
// Copyright 2013-2026 Jochen Topf <jochen@topf.org> and others (see README).
//
// Distributed under the Boost Software License, Version 1.0.
// The full text is in LICENSE.txt.
//! The metadata attributes a file has or should get.

use crate::error::{Error, Result};
use crate::object::Object;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Metadata {
    pub version: bool,
    pub timestamp: bool,
    pub changeset: bool,
    pub uid: bool,
    pub user: bool,
}

impl Metadata {
    pub const ALL: Self = Self::same(true);
    pub const NONE: Self = Self::same(false);

    const fn same(value: bool) -> Self {
        Self {
            version: value,
            timestamp: value,
            changeset: value,
            uid: value,
            user: value,
        }
    }

    /// Parses the option `add_metadata`.
    pub fn parse(text: &[u8]) -> Result<Self> {
        match text {
            b"" | b"all" | b"true" | b"yes" => return Ok(Self::ALL),
            b"none" | b"false" | b"no" => return Ok(Self::NONE),
            _ => {}
        }
        let mut result = Self::NONE;
        for name in text.split(|&c| c == b'+').filter(|name| !name.is_empty()) {
            *match name {
                b"version" => &mut result.version,
                b"timestamp" => &mut result.timestamp,
                b"changeset" => &mut result.changeset,
                b"uid" => &mut result.uid,
                b"user" => &mut result.user,
                _ => {
                    let start = b"Unknown OSM object metadata attribute: '";
                    return Err(Error::parts(&[start, name, b"'"]));
                }
            } = true;
        }
        Ok(result)
    }

    /// The attributes an object has.
    pub fn of(object: &Object) -> Self {
        Self {
            version: object.version() > 0,
            timestamp: object.timestamp.valid(),
            changeset: object.changeset > 0,
            uid: object.uid > 0,
            user: !object.user.is_empty(),
        }
    }

    pub fn any(self) -> bool {
        self != Self::NONE
    }

    fn combine(self, other: Self, operation: fn(bool, bool) -> bool) -> Self {
        Self {
            version: operation(self.version, other.version),
            timestamp: operation(self.timestamp, other.timestamp),
            changeset: operation(self.changeset, other.changeset),
            uid: operation(self.uid, other.uid),
            user: operation(self.user, other.user),
        }
    }

    pub fn and(self, other: Self) -> Self {
        self.combine(other, |a, b| a && b)
    }

    pub fn or(self, other: Self) -> Self {
        self.combine(other, |a, b| a || b)
    }
}

impl std::fmt::Display for Metadata {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if *self == Self::NONE {
            return f.write_str("none");
        }
        if *self == Self::ALL {
            return f.write_str("all");
        }
        let names = [
            (self.version, "version"),
            (self.timestamp, "timestamp"),
            (self.changeset, "changeset"),
            (self.uid, "uid"),
            (self.user, "user"),
        ];
        let set: Vec<&str> = names.iter().filter(|n| n.0).map(|n| n.1).collect();
        f.write_str(&set.join("+"))
    }
}
