// Ported from io/detail/opl_output_format.hpp of libosmium.
//
// Copyright 2013-2026 Jochen Topf <jochen@topf.org> and others (see README).
//
// Distributed under the Boost Software License, Version 1.0.
// The full text is in LICENSE.txt.
//! Writes OPL files, which have one object on every line.

use crate::buffer::Buffer;
use crate::error::Result;
use crate::file::File;
use crate::location::Location;
use crate::metadata::Metadata;
use crate::object::{Changeset, Data, Diff, Entity, Object, Tags};
use crate::output::OutputFormat;
use crate::string_util::{append_int, append_opl};
use crate::timestamp::Timestamp;

pub(crate) struct OplOutput {
    metadata: Metadata,
    locations_on_ways: bool,
    diff: bool,
}

fn number(out: &mut Vec<u8>, name: &[u8], value: impl Into<i64>) {
    out.extend_from_slice(name);
    append_int(out, value.into());
}

fn time(out: &mut Vec<u8>, name: &[u8], value: Timestamp) {
    out.extend_from_slice(name);
    value.append_iso(out);
}

fn tags(out: &mut Vec<u8>, tags: &Tags) -> Result<()> {
    out.extend_from_slice(b" T");
    for (i, (key, value)) in tags.iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        append_opl(out, key)?;
        out.push(b'=');
        append_opl(out, value)?;
    }
    Ok(())
}

fn location(out: &mut Vec<u8>, location: Location, x: u8, y: u8) {
    out.extend([b' ', x]);
    if location.is_undefined() {
        out.extend([b' ', y]);
    } else {
        crate::location::append_coordinate(out, location.x);
        out.extend([b' ', y]);
        crate::location::append_coordinate(out, location.y);
    }
}

impl OplOutput {
    pub fn from_file(file: &File) -> Result<Self> {
        Ok(Self {
            metadata: Metadata::parse(file.options.get("add_metadata"))?,
            locations_on_ways: file.options.is_true("locations_on_ways"),
            diff: file.options.is_true("diff"),
        })
    }

    #[cfg(test)]
    pub fn new(options: &[(&str, &str)]) -> Self {
        let mut file = File::new(b"", b"opl");
        for (key, value) in options {
            file.options.set(key.as_bytes(), value.as_bytes());
        }
        Self::from_file(&file).unwrap()
    }

    fn object(&self, object: &Object, diff: Diff, out: &mut Vec<u8>) -> Result<()> {
        if self.diff {
            out.push(diff.to_char());
        }
        out.push(object.item_type().to_char());
        append_int(out, object.id);
        if self.metadata.any() {
            if self.metadata.version {
                number(out, b" v", object.version());
            }
            out.extend_from_slice(if object.visible() { b" dV" } else { b" dD" });
            if self.metadata.changeset {
                number(out, b" c", object.changeset);
            }
            if self.metadata.timestamp {
                time(out, b" t", object.timestamp);
            }
            if self.metadata.uid {
                number(out, b" i", object.uid);
            }
            if self.metadata.user {
                out.extend_from_slice(b" u");
                append_opl(out, &object.user)?;
            }
        }
        tags(out, &object.tags)?;
        match &object.data {
            Data::Node(place) => location(out, *place, b'x', b'y'),
            Data::Way(nodes) => {
                out.extend_from_slice(b" N");
                for (i, node) in nodes.iter().enumerate() {
                    number(out, if i > 0 { b",n" } else { b"n" }, node.id);
                    if self.locations_on_ways {
                        out.push(b'x');
                        if node.location.is_set() {
                            node.location.append(out, b'y')?;
                        } else {
                            out.push(b'y');
                        }
                    }
                }
            }
            Data::Relation(members) => {
                out.extend_from_slice(b" M");
                for (i, member) in members.iter().enumerate() {
                    if i > 0 {
                        out.push(b',');
                    }
                    number(out, &[member.item_type.to_char()], member.id);
                    out.push(b'@');
                    append_opl(out, &member.role)?;
                }
            }
        }
        out.push(b'\n');
        Ok(())
    }
}

fn changeset(changeset: &Changeset, out: &mut Vec<u8>) -> Result<()> {
    number(out, b"c", changeset.id);
    number(out, b" k", changeset.num_changes);
    time(out, b" s", changeset.created_at);
    time(out, b" e", changeset.closed_at);
    number(out, b" d", changeset.num_comments);
    number(out, b" i", changeset.uid);
    out.extend_from_slice(b" u");
    append_opl(out, &changeset.user)?;
    location(out, changeset.bounds.bottom_left, b'x', b'y');
    location(out, changeset.bounds.top_right, b'X', b'Y');
    tags(out, &changeset.tags)?;
    out.push(b'\n');
    Ok(())
}

impl OutputFormat for OplOutput {
    fn buffer(&mut self, buffer: &Buffer, out: &mut Vec<u8>) -> Result<()> {
        for (entity, diff) in buffer.compared() {
            match entity {
                Entity::Object(object) => self.object(object, diff, out)?,
                Entity::Changeset(data) => changeset(data, out)?,
            }
        }
        Ok(())
    }
}
