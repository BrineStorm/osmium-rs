// Ported from util/options.hpp of libosmium.
//
// Copyright 2013-2026 Jochen Topf <jochen@topf.org> and others (see README).
//
// Distributed under the Boost Software License, Version 1.0.
// The full text is in LICENSE.txt.
//! Options with a name and a value, ordered by name.

use std::collections::BTreeMap;
use std::collections::btree_map::Iter;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Options(BTreeMap<Vec<u8>, Vec<u8>>);

impl Options {
    pub fn set(&mut self, key: &[u8], value: &[u8]) {
        self.0.insert(key.to_vec(), value.to_vec());
    }

    /// Sets an option from `key=value`, or to `true` when there is no value.
    pub fn set_pair(&mut self, data: &[u8]) {
        match data.iter().position(|&c| c == b'=') {
            Some(at) => self.set(&data[..at], &data[at + 1..]),
            None => self.set(data, b"true"),
        }
    }

    /// The value, which is empty for an unknown option.
    pub fn get(&self, key: &str) -> &[u8] {
        self.get_bytes(key.as_bytes())
    }

    pub fn get_bytes(&self, key: &[u8]) -> &[u8] {
        self.0.get(key).map_or(b"", Vec::as_slice)
    }

    pub fn is_true(&self, key: &str) -> bool {
        matches!(self.get(key), b"true" | b"yes")
    }

    pub fn is_false(&self, key: &str) -> bool {
        matches!(self.get(key), b"false" | b"no")
    }

    pub fn iter(&self) -> Iter<'_, Vec<u8>, Vec<u8>> {
        self.0.iter()
    }
}
