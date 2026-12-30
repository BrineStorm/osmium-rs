// Ported from io/detail/o5m_input_format.hpp of libosmium.
//
// Copyright 2013-2026 Jochen Topf <jochen@topf.org> and others (see README).
//
// Distributed under the Boost Software License, Version 1.0.
// The full text is in LICENSE.txt.
//! Reads O5M and O5C files.

use crate::bounds::Bounds;
use crate::error::{Error, Result};
use crate::header::Header;
use crate::location::Location;
use crate::object::{Data, Entity, Member, NodeRef, Object, TagsBuilder, user_name};
use crate::protobuf::{DeltaDecode, varint, zigzag_varint};
use crate::reader::{Output, Parser};
use crate::timestamp::Timestamp;
use crate::types::{EntityBits, ItemType};

const TABLE_SIZE: usize = 15000;
const ENTRY_SIZE: usize = 256;
/// Longer texts are not stored in the table.
const MAX_LENGTH: usize = 250 + 2;

fn error(message: &str) -> Error {
    Error::new(format!("o5m format error: {message}"))
}

/// The last texts of a file, which can be used again.
///
/// An entry is not cleared before it is used again. In a damaged file a
/// reference can read an entry in another way than it was stored and then gets
/// the zeros or older bytes after it.
#[derive(Default)]
struct ReferenceTable {
    entries: Vec<u8>,
    current: usize,
}

impl ReferenceTable {
    fn add(&mut self, text: &[u8]) {
        if self.entries.is_empty() {
            self.entries = vec![0; TABLE_SIZE * ENTRY_SIZE];
        }
        if text.len() <= MAX_LENGTH {
            let start = self.current * ENTRY_SIZE;
            self.entries[start..start + text.len()].copy_from_slice(text);
            self.current = (self.current + 1) % TABLE_SIZE;
        }
    }

    fn get(&self, index: u64) -> Result<&[u8]> {
        if self.entries.is_empty() || index == 0 || index > TABLE_SIZE as u64 {
            return Err(error("reference to non-existing string in table"));
        }
        let entry = (self.current + TABLE_SIZE - index as usize) % TABLE_SIZE;
        Ok(&self.entries[entry * ENTRY_SIZE..])
    }
}

/// Takes the text before the next NUL.
fn text<'a>(data: &mut &'a [u8], message: &str) -> Result<&'a [u8]> {
    let end = data.iter().position(|&c| c == 0);
    let end = end.ok_or_else(|| error(message))?;
    let text = &data[..end];
    *data = &data[end + 1..];
    Ok(text)
}

fn user<'a>(data: &mut &'a [u8]) -> Result<(u32, &'a [u8])> {
    let uid = u32::try_from(varint(data)?).map_err(|_| error("uid out of range"))?;
    let rest = data
        .split_first()
        .ok_or_else(|| error("missing user name"))?
        .1;
    *data = rest;
    Ok((uid, text(data, "no null byte in user name")?))
}

fn tag<'a>(data: &mut &'a [u8]) -> Result<(&'a [u8], &'a [u8])> {
    let key = text(data, "no null byte in tag key")?;
    Ok((key, text(data, "no null byte in tag value")?))
}

fn role<'a>(data: &mut &'a [u8]) -> Result<(ItemType, &'a [u8])> {
    let (item_type, rest) = data.split_first().ok_or_else(|| error("missing role"))?;
    let item_type = match item_type {
        b'0' => ItemType::Node,
        b'1' => ItemType::Way,
        b'2' => ItemType::Relation,
        _ => return Err(error("unknown member type")),
    };
    if rest.is_empty() {
        return Err(error("missing role"));
    }
    *data = rest;
    Ok((item_type, text(data, "no null byte in role")?))
}

/// The values that later ones are relative to.
#[derive(Default)]
struct State {
    table: ReferenceTable,
    id: DeltaDecode,
    timestamp: DeltaDecode,
    changeset: DeltaDecode,
    lon: DeltaDecode,
    lat: DeltaDecode,
    way_node: DeltaDecode,
    members: [DeltaDecode; 3],
}

impl State {
    /// Reads a text from the data or from the table and gives its parts to
    /// the function.
    fn string(
        &mut self,
        data: &mut &[u8],
        mut parse: impl FnMut(&mut &[u8]) -> Result<()>,
    ) -> Result<()> {
        if data.first() != Some(&0) {
            let index = varint(data)?;
            return parse(&mut self.table.get(index)?);
        }
        *data = &data[1..];
        if data.is_empty() {
            return Err(error("string format error"));
        }
        let start = *data;
        parse(data)?;
        self.table.add(&start[..start.len() - data.len()]);
        Ok(())
    }

    fn info(&mut self, object: &mut Object, data: &mut &[u8]) -> Result<()> {
        match data.first() {
            None => {
                return Err(error("premature end of file while parsing object metadata"));
            }
            Some(0) => {
                *data = &data[1..];
                return Ok(());
            }
            Some(_) => {}
        }
        let version = u32::try_from(varint(data)?);
        object.set_version(version.map_err(|_| error("object version too large"))?);
        let timestamp = self.timestamp.update(zigzag_varint(data)?);
        if timestamp == 0 {
            return Ok(());
        }
        object.timestamp = Timestamp(timestamp as u32);
        object.changeset = self.changeset.update(zigzag_varint(data)?) as u32;
        if data.is_empty() {
            return Ok(());
        }
        // The user 0 has no name, except when it is read from the table.
        if let Some((0, rest)) = data.split_first() {
            let mut rest = rest;
            if matches!(varint(&mut rest), Ok(0)) && !rest.is_empty() {
                *data = &rest[1..];
                self.table.add(b"\0\0");
                return Ok(());
            }
        }
        self.string(data, |data| {
            let (uid, name) = user(data)?;
            object.uid = uid;
            object.user = user_name(name).into();
            Ok(())
        })
    }

    fn tags(&mut self, object: &mut Object, data: &mut &[u8]) -> Result<()> {
        let mut tags = TagsBuilder::default();
        while !data.is_empty() {
            self.string(data, |data| {
                let (key, value) = tag(data)?;
                tags.push(key, value)
            })?;
        }
        object.tags = tags.take();
        Ok(())
    }

    /// Reads the parts that all objects have, then the ones of the type.
    fn object(&mut self, item_type: ItemType, mut data: &[u8]) -> Result<Object> {
        let data = &mut data;
        let mut object = Object::new(match item_type {
            ItemType::Way => Data::Way(Box::default()),
            ItemType::Relation => Data::Relation(Box::default()),
            _ => Data::Node(Location::default()),
        });
        object.id = self.id.update(zigzag_varint(data)?);
        self.info(&mut object, data)?;
        if data.is_empty() {
            object.set_deleted(true);
            return Ok(object);
        }
        match &mut object.data {
            Data::Node(location) => {
                let lon = self.lon.update(zigzag_varint(data)?);
                let lat = self.lat.update(zigzag_varint(data)?);
                *location = Location::new(lon as i32, lat as i32);
            }
            Data::Way(nodes) => {
                let end = section_end(data, "way nodes ref section too long")?;
                while data.len() > end {
                    nodes.push(NodeRef {
                        id: self.way_node.update(zigzag_varint(data)?),
                        location: Location::default(),
                    });
                }
            }
            Data::Relation(members) => {
                let end = section_end(data, "relation format error")?;
                while data.len() > end {
                    let delta = zigzag_varint(data)?;
                    if data.is_empty() {
                        return Err(error("relation member format error"));
                    }
                    self.string(data, |data| {
                        let (item_type, role) = role(data)?;
                        members.push(Member::new(item_type, 0, role)?);
                        Ok(())
                    })?;
                    if let Some(member) = members.last_mut() {
                        let index = match member.item_type {
                            ItemType::Node => 0,
                            ItemType::Way => 1,
                            _ => 2,
                        };
                        member.id = self.members[index].update(delta);
                    }
                }
            }
        }
        self.tags(&mut object, data)?;
        Ok(object)
    }
}

/// Reads the length of a section. Returns how much data follows the section.
fn section_end(data: &mut &[u8], message: &str) -> Result<usize> {
    let length = varint(data)?;
    let length = usize::try_from(length).ok();
    let end = length.and_then(|length| data.len().checked_sub(length));
    end.ok_or_else(|| error(message))
}

#[derive(Default)]
pub(crate) struct O5mParser {
    data: Vec<u8>,
    header: Header,
    has_start: bool,
    state: State,
    /// Set when the caller does not want more.
    is_done: bool,
}

impl O5mParser {
    fn start(&mut self, data: &[u8]) -> Result<()> {
        let is_change = match data {
            [0xff, 0xe0, 0x04, b'o', b'5', b'm', b'2'] => false,
            [0xff, 0xe0, 0x04, b'o', b'5', b'c', b'2'] => true,
            _ => return Err(error("wrong header magic")),
        };
        self.header.has_multiple_object_versions = is_change;
        self.has_start = true;
        Ok(())
    }

    fn dataset(&mut self, kind: u8, mut data: &[u8], out: &mut Output) -> Result<()> {
        let item_type = match kind {
            0x10 => ItemType::Node,
            0x11 => ItemType::Way,
            0x12 => ItemType::Relation,
            0xdb => {
                let mut sides = [0; 4];
                for side in &mut sides {
                    *side = zigzag_varint(&mut data)? as i32;
                }
                self.header.boxes.push(Bounds {
                    bottom_left: Location::new(sides[0], sides[1]),
                    top_right: Location::new(sides[2], sides[3]),
                });
                return Ok(());
            }
            0xdc => {
                let mut text = Vec::new();
                let timestamp = Timestamp(zigzag_varint(&mut data)? as u32);
                timestamp.append_iso(&mut text);
                self.header.options.set(b"o5m_timestamp", &text);
                self.header.options.set(b"timestamp", &text);
                return Ok(());
            }
            _ => return Ok(()),
        };
        out.set_header(&self.header);
        if out.types().has_type(item_type) {
            out.start(item_type);
            out.push(Entity::Object(self.state.object(item_type, data)?));
        }
        self.is_done = out.types() == EntityBits::NOTHING;
        Ok(())
    }

    /// Returns how much of the data was used.
    fn run(&mut self, all: &[u8], last: bool, out: &mut Output) -> Result<usize> {
        let mut data = all;
        if !self.has_start {
            let Some((start, rest)) = data.split_at_checked(7) else {
                if last {
                    return Err(error("file too short (incomplete header info)"));
                }
                return Ok(0);
            };
            self.start(start)?;
            data = rest;
        }
        while let Some((&kind, mut rest)) = data.split_first() {
            if self.is_done {
                return Ok(all.len());
            }
            if kind > 0xef {
                if kind == 0xff {
                    self.state = State {
                        table: std::mem::take(&mut self.state.table),
                        ..State::default()
                    };
                    self.state.table.current = 0;
                }
                data = rest;
                continue;
            }
            if rest.len() < 10 && !last {
                break;
            }
            let is_short = rest.len() < 10;
            let length = match varint(&mut rest) {
                Err(_) if is_short => return Err(error("premature end of file")),
                length => length?,
            };
            let length = usize::try_from(length).unwrap_or(usize::MAX);
            let Some((dataset, rest)) = rest.split_at_checked(length) else {
                if last {
                    return Err(error("premature end of file"));
                }
                break;
            };
            self.dataset(kind, dataset, out)?;
            data = rest;
        }
        if last {
            out.set_header(&self.header);
        }
        Ok(all.len() - data.len())
    }
}

impl Parser for O5mParser {
    fn feed(&mut self, data: &[u8], last: bool, out: &mut Output) -> Result<()> {
        let mut all = std::mem::take(&mut self.data);
        all.extend_from_slice(data);
        let used = self.run(&all, last, out)?;
        all.drain(..used);
        self.data = all;
        Ok(())
    }
}
