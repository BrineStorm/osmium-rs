// Ported from option_clean.cpp.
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
//! The option `--clean`, which removes attributes.

use crate::program_options::Matches;
use osmium_oxide::buffer::Buffer;
use osmium_oxide::object::{Entity, Object};
use osmium_oxide::timestamp::Timestamp;
use osmium_oxide::{Error, Result};

const NAMES: [&str; 5] = ["version", "changeset", "timestamp", "uid", "user"];

#[derive(Clone, Default)]
pub struct OptionClean([bool; 5]);

impl OptionClean {
    pub fn new(matches: &Matches) -> Result<Self> {
        let mut clean = Self::default();
        for value in matches.values("clean") {
            let index = NAMES.iter().position(|name| name.as_bytes() == value);
            let index = index.ok_or_else(|| {
                Error::parts(&[b"Unknown attribute on --clean option: '", value, b"'"])
            })?;
            clean.0[index] = true;
        }
        Ok(clean)
    }

    pub fn is_used(&self) -> bool {
        self.0.contains(&true)
    }

    /// The size of the buffer does not change.
    pub fn apply(&self, buffer: &mut Buffer) {
        if !self.is_used() {
            return;
        }
        for entity in &mut buffer.entities {
            if let Entity::Object(object) = entity {
                self.apply_to(object);
            }
        }
    }

    pub fn apply_to(&self, object: &mut Object) {
        let [version, changeset, timestamp, uid, user] = self.0;
        if version {
            object.set_version(0);
        }
        if changeset {
            object.changeset = 0;
        }
        if timestamp {
            object.timestamp = Timestamp::default();
        }
        if uid {
            object.uid = 0;
        }
        if user {
            object.user = Default::default();
        }
    }
}

impl std::fmt::Display for OptionClean {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let set = NAMES.iter().zip(self.0).filter(|name| name.1);
        let names: Vec<&str> = set.map(|name| *name.0).collect();
        f.write_str(if names.is_empty() { "(none)" } else { "" })?;
        f.write_str(&names.join(","))
    }
}
