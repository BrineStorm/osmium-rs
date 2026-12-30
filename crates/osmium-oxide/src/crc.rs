// Ported from osm/crc.hpp and osm/crc_zlib.hpp of libosmium.
//
// Copyright 2013-2026 Jochen Topf <jochen@topf.org> and others (see README).
//
// Distributed under the Boost Software License, Version 1.0.
// The full text is in LICENSE.txt.
//! Checksums of entities with the CRC-32 of zlib.

use crate::location::Location;
use crate::object::{Changeset, Data, Object, Tags};

/// The number of bytes processed at once.
const STEP: usize = 16;

/// The first table is for a single byte. The others are for bytes with 1 to
/// 15 more bytes after them.
static TABLES: [[u32; 256]; STEP] = {
    let mut tables = [[0; 256]; STEP];
    let mut i = 0;
    while i < 256 {
        let mut value = i as u32;
        let mut bit = 0;
        while bit < 8 {
            value = (value >> 1) ^ if value & 1 == 1 { 0xedb8_8320 } else { 0 };
            bit += 1;
        }
        tables[0][i] = value;
        i += 1;
    }
    let mut i = 256;
    while i < 256 * STEP {
        let value = tables[i / 256 - 1][i % 256];
        tables[i / 256][i % 256] = (value >> 8) ^ tables[0][(value & 0xff) as usize];
        i += 1;
    }
    tables
};

#[derive(Clone, Copy, Debug, Default)]
pub struct Crc32(u32);

impl Crc32 {
    pub fn checksum(self) -> u32 {
        self.0
    }

    pub fn update(&mut self, data: &[u8]) {
        let (steps, rest) = data.as_chunks::<STEP>();
        let mut crc = !self.0;
        for step in steps {
            let mut step = *step;
            for (byte, old) in step.iter_mut().zip(crc.to_le_bytes()) {
                *byte ^= old;
            }
            crc = 0;
            for (table, byte) in TABLES.iter().rev().zip(step) {
                crc ^= table[usize::from(byte)];
            }
        }
        for byte in rest {
            crc = (crc >> 8) ^ TABLES[0][usize::from(crc as u8 ^ byte)];
        }
        self.0 = !crc;
    }

    pub fn update_u32(&mut self, value: u32) {
        self.update(&value.to_le_bytes());
    }

    fn update_id(&mut self, id: i64) {
        self.update(&id.to_le_bytes());
    }

    fn update_location(&mut self, location: Location) {
        self.update(&location.x.to_le_bytes());
        self.update(&location.y.to_le_bytes());
    }

    pub fn update_tags(&mut self, tags: &Tags) {
        for (key, value) in tags.iter() {
            self.update(key);
            self.update(value);
        }
    }

    pub fn update_object(&mut self, object: &Object) {
        self.update_id(object.id);
        self.update(&[u8::from(object.visible())]);
        self.update_u32(object.version());
        self.update_u32(object.timestamp.0);
        self.update_u32(object.uid);
        self.update(&object.user);
        self.update_tags(&object.tags);
        self.update_data(&object.data);
    }

    /// Adds the location, the nodes or the members.
    pub fn update_data(&mut self, data: &Data) {
        match data {
            Data::Node(location) => self.update_location(*location),
            Data::Way(nodes) => {
                for node in nodes.iter() {
                    self.update_id(node.id);
                    self.update_location(node.location);
                }
            }
            Data::Relation(members) => {
                for member in members.iter() {
                    self.update_id(member.id);
                    self.update(&(member.item_type as u16).to_le_bytes());
                    self.update(&member.role);
                }
            }
        }
    }

    pub fn update_changeset(&mut self, changeset: &Changeset) {
        self.update_id(i64::from(changeset.id));
        self.update_u32(changeset.created_at.0);
        self.update_u32(changeset.closed_at.0);
        self.update_location(changeset.bounds.bottom_left);
        self.update_location(changeset.bounds.top_right);
        self.update_u32(changeset.num_changes);
        self.update_u32(changeset.num_comments);
        self.update_u32(changeset.uid);
        self.update(&changeset.user);
        self.update_tags(&changeset.tags);
        for comment in &changeset.discussion {
            self.update_u32(comment.date.0);
            self.update_u32(comment.uid);
            self.update(&comment.user);
            self.update(&comment.text);
        }
    }
}

#[test]
fn known_checksum() {
    let mut crc = Crc32::default();
    crc.update(b"12345");
    crc.update(b"6789");
    assert_eq!(crc.checksum(), 0xcbf4_3926);
}
