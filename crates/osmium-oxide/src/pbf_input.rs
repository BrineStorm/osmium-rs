// Ported from io/detail/pbf.hpp, io/detail/pbf_decoder.hpp and io/detail/pbf_input_format.hpp of libosmium.
//
// Copyright 2013-2026 Jochen Topf <jochen@topf.org> and others (see README).
//
// Distributed under the Boost Software License, Version 1.0.
// The full text is in LICENSE.txt.
//! Reads PBF files.

use crate::bounds::Bounds;
use crate::buffer::Buffer;
use crate::error::{Error, Result};
use crate::gzip;
use crate::header::Header;
use crate::location::Location;
use crate::lz4;
use crate::object::{
    Data, Entity, Member, NodeRef, Object, Tags, TagsBuilder, User, c_str, id_order,
};
use crate::pbf_block::{Keep, PbfBlock, packed_range};
use crate::protobuf::{Column, DeltaDecode, Message, Value, Values, varint};
use crate::reader::{Candidate, Decoded, Filter, Output, Parser, ReaderOptions};
use crate::timestamp::Timestamp;
use crate::types::{EntityBits, ItemType, MAX_STRING_LENGTH};
use std::borrow::Cow;
use std::sync::Arc;

const MAX_BLOB_HEADER_SIZE: usize = 64 * 1024;
pub(crate) const MAX_BLOB_SIZE: usize = 32 * 1024 * 1024;
const BUFFER_SIZE: usize = 64 * 1024;
/// From the resolution of the format to the one of a location.
const CONVERT: i64 = 100;

pub(crate) fn error(message: impl AsRef<[u8]>) -> Error {
    Error::parts(&[b"PBF error: ", message.as_ref()])
}

/// Compares like `strncmp` with the length of the second text.
fn starts_with(expected: &[u8], text: &[u8]) -> bool {
    for (at, &c) in text.iter().enumerate() {
        match expected.get(at) {
            Some(&e) if e == c => {}
            Some(_) => return false,
            None => return c == 0,
        }
    }
    true
}

enum Stage {
    Size,
    BlobHeader(usize),
    Blob(usize),
    Done,
}

pub(crate) struct PbfParser {
    options: ReaderOptions,
    pub filter: Option<Filter>,
    pub keep: Option<Arc<Keep>>,
    has_header: bool,
    stage: Stage,
    data: Vec<u8>,
}

impl PbfParser {
    pub fn new(options: ReaderOptions) -> Self {
        Self {
            options,
            filter: None,
            keep: None,
            has_header: false,
            stage: Stage::Size,
            data: Vec::new(),
        }
    }

    fn header(&mut self, data: &[u8], out: &mut Output) -> Result<Stage> {
        self.has_header = true;
        out.set_header(&decode_header(&decode_blob(data)?)?);
        Ok(if self.options.types == EntityBits::NOTHING {
            Stage::Done
        } else {
            Stage::Size
        })
    }

    /// Other threads unpack and decode the blocks later.
    fn block(&self, data: Vec<u8>, out: &mut Output) {
        let options = self.options;
        let filter = self.filter.clone();
        let keep = self.keep.clone();
        out.push_job(Box::new(move || {
            let unpacked = decode_blob(&data)?;
            let range = keep.and_then(|keep| packed_range(&data, &unpacked, &*keep));
            if let Some(range) = range {
                drop(unpacked);
                return Ok(Decoded {
                    block: Some(PbfBlock::new(data, range, options)),
                    ..Decoded::default()
                });
            }
            decode_block(&unpacked, options, filter.as_ref()).map(Decoded::from)
        }));
    }

    /// Returns how much of the data was used.
    fn run(&mut self, mut data: &[u8], last: bool, out: &mut Output) -> Result<usize> {
        let length = data.len();
        loop {
            let need = match self.stage {
                Stage::Size => 4,
                Stage::BlobHeader(size) | Stage::Blob(size) => size,
                Stage::Done => return Ok(length),
            };
            let Some((part, rest)) = data.split_at_checked(need) else {
                if !last {
                    return Ok(length - data.len());
                }
                if matches!(self.stage, Stage::Size) {
                    self.end(out)?;
                    return Ok(length);
                }
                return Err(error("unexpected EOF"));
            };
            data = rest;
            self.stage = match self.stage {
                Stage::Size => {
                    let size = part.iter().fold(0, |n, &c| n << 8 | usize::from(c));
                    if size > MAX_BLOB_HEADER_SIZE {
                        let text = "invalid BlobHeader size (> max_blob_header_size)";
                        return Err(error(text));
                    }
                    if size == 0 {
                        self.end(out)?;
                        return Ok(length);
                    }
                    Stage::BlobHeader(size)
                }
                Stage::BlobHeader(_) => {
                    let size = decode_blob_header(part, self.has_header)?;
                    if size > MAX_BLOB_SIZE as u64 {
                        return Err(error(format!("invalid blob size: {size}")));
                    }
                    Stage::Blob(size as usize)
                }
                Stage::Blob(_) if self.has_header => {
                    self.block(part.to_vec(), out);
                    Stage::Size
                }
                Stage::Blob(_) => self.header(part, out)?,
                Stage::Done => Stage::Done,
            };
        }
    }

    /// The end of the file. A file without a header is an error.
    fn end(&mut self, out: &mut Output) -> Result<()> {
        if !self.has_header {
            self.header(&[], out)?;
        }
        self.stage = Stage::Done;
        Ok(())
    }
}

impl Parser for PbfParser {
    fn feed(&mut self, data: &[u8], last: bool, out: &mut Output) -> Result<()> {
        if self.data.is_empty() {
            let used = self.run(data, last, out)?;
            self.data.extend_from_slice(&data[used..]);
            return Ok(());
        }
        let mut all = std::mem::take(&mut self.data);
        all.extend_from_slice(data);
        let used = self.run(&all, last, out)?;
        all.drain(..used);
        self.data = all;
        Ok(())
    }
}

fn decode_blob_header(data: &[u8], has_header: bool) -> Result<u64> {
    let mut message = Message(data);
    let mut blob_type: &[u8] = b"";
    let mut size = 0;
    while let Some(field) = message.next()? {
        match field {
            (1, Value::Bytes(value)) => blob_type = value,
            // A negative size counts as a very large one.
            (3, Value::Varint(value)) => size = i64::from(value as i32) as u64,
            _ => {}
        }
    }
    if size == 0 {
        return Err(error(
            "PBF format error: BlobHeader.datasize missing or zero.",
        ));
    }
    let expected: &[u8] = if has_header { b"OSMData" } else { b"OSMHeader" };
    if !starts_with(expected, blob_type) {
        return Err(error(
            "blob does not have expected type (OSMHeader in first blob, OSMData in following blobs)",
        ));
    }
    Ok(size)
}

/// The keys of fields with these compressions in a blob.
const LZMA_KEY: u32 = 4 << 3 | 2;
const ZSTD_KEY: u32 = 7 << 3 | 2;

pub(crate) fn decode_blob(data: &[u8]) -> Result<Cow<'_, [u8]>> {
    let mut message = Message(data);
    let mut raw_size = 0;
    let mut compressed: &[u8] = b"";
    let mut is_lz4 = false;
    loop {
        // These fail before their contents are read.
        match crate::protobuf::varint(&mut { message.0 }).unwrap_or(0) as u32 {
            LZMA_KEY => return Err(error("lzma blobs not supported")),
            ZSTD_KEY => return Err(error("zstd blobs not supported")),
            _ => {}
        }
        let Some(field) = message.next()? else {
            break;
        };
        match field {
            (1, Value::Bytes(value)) => {
                if value.len() > MAX_BLOB_SIZE {
                    return Err(error("illegal blob size"));
                }
                return Ok(value.into());
            }
            (2, Value::Varint(value)) => {
                raw_size = value as i32;
                if raw_size <= 0 || raw_size as usize > MAX_BLOB_SIZE {
                    return Err(error("illegal blob size"));
                }
            }
            (3, Value::Bytes(value)) => (compressed, is_lz4) = (value, false),
            (6, Value::Bytes(value)) => (compressed, is_lz4) = (value, true),
            _ => {}
        }
    }
    if compressed.is_empty() {
        return Err(error("blob contains no data or unknown compression method"));
    }
    if raw_size == 0 {
        return Err(error("missing raw_size in compressed blob"));
    }
    if is_lz4 {
        return Ok(lz4::uncompress(compressed, raw_size as usize)?.into());
    }
    Ok(gzip::zlib_uncompress(compressed, raw_size as usize)?.into())
}

fn decode_bounds(data: &[u8]) -> Result<Bounds> {
    // Left, right, top and bottom.
    let mut sides = [i64::MAX; 4];
    let mut message = Message(data);
    while let Some(field) = message.next()? {
        if let (tag @ 1..=4, Value::Varint(value)) = field {
            sides[tag as usize - 1] = crate::protobuf::zigzag(value);
        }
    }
    if sides.contains(&i64::MAX) {
        return Err(error("invalid bbox"));
    }
    let [left, right, top, bottom] = sides.map(|side| (side / CONVERT) as i32);
    let mut bounds = Bounds::default();
    bounds.extend(Location::new(left, bottom));
    bounds.extend(Location::new(right, top));
    Ok(bounds)
}

fn decode_header(data: &[u8]) -> Result<Header> {
    let mut header = Header::default();
    let mut optional_features = 0;
    let mut message = Message(data);
    while let Some(field) = message.next()? {
        let options = &mut header.options;
        match field {
            (1, Value::Bytes(value)) => header.boxes.push(decode_bounds(value)?),
            (4, Value::Bytes(value)) => {
                if starts_with(b"OsmSchema-V0.6", value) {
                } else if starts_with(b"DenseNodes", value) {
                    options.set(b"pbf_dense_nodes", b"true");
                } else if starts_with(b"HistoricalInformation", value) {
                    header.has_multiple_object_versions = true;
                } else {
                    let start = b"required feature not supported: ";
                    return Err(error([&start[..], value].concat()));
                }
            }
            (5, Value::Bytes(value)) => {
                let name = format!("pbf_optional_feature_{optional_features}");
                options.set(name.as_bytes(), value);
                optional_features += 1;
                if value == b"Sort.Type_then_ID" {
                    options.set(b"sorting", b"Type_then_ID");
                }
            }
            (16, Value::Bytes(value)) => options.set(b"generator", value),
            (32, Value::Varint(value)) => {
                let mut text = Vec::new();
                Timestamp(value as u32).append_iso(&mut text);
                options.set(b"osmosis_replication_timestamp", &text);
                options.set(b"timestamp", &text);
            }
            (33, Value::Varint(value)) => {
                let text = (value as i64).to_string();
                options.set(b"osmosis_replication_sequence_number", text.as_bytes());
            }
            (34, Value::Bytes(value)) => options.set(b"osmosis_replication_base_url", value),
            _ => {}
        }
    }
    Ok(header)
}

fn version(value: i64) -> Result<u32> {
    match value {
        ..=-2 => Err(error("object version must not be negative")),
        -1 => Ok(0),
        _ => Ok(value as u32),
    }
}

fn changeset(value: i64) -> Result<u32> {
    match value {
        -1 => Ok(0),
        0..0xffff_ffff => Ok(value as u32),
        _ => Err(error("object changeset_id must be between 0 and 2^32-1")),
    }
}

fn uid(value: i32) -> u32 {
    value.max(0) as u32
}

pub(crate) fn decode_block(
    data: &[u8],
    options: ReaderOptions,
    filter: Option<&Filter>,
) -> Result<Vec<Buffer>> {
    let mut decoder = Decoder::new(options);
    decoder.sieve = filter.map(Sieve::new);
    decoder.run(data)?;
    if let Some(sieve) = decoder.sieve.take()
        && sieve.filter.is_sorted
    {
        if !sieve.is_sorted {
            // The caller must find the first object with a wrong place.
            return decode_block(data, options, None);
        }
        decoder
            .full
            .extend(sieve.left_out.and_then(|(item_type, id)| {
                let mut object = Object::new(match item_type {
                    ItemType::Node => Data::Node(Location::default()),
                    ItemType::Way => Data::Way(Box::default()),
                    _ => Data::Relation(Box::default()),
                });
                object.id = id;
                decoder.buffer.push(Entity::Object(object))
            }));
    }
    decoder.full.push(decoder.buffer);
    Ok(decoder.full)
}

/// Finds the objects of a block that the caller needs.
struct Sieve<'a> {
    filter: &'a Filter,
    is_sorted: bool,
    last: Option<(ItemType, i64)>,
    /// The last object when the caller does not get it.
    left_out: Option<(ItemType, i64)>,
}

impl<'a> Sieve<'a> {
    fn new(filter: &'a Filter) -> Self {
        Self {
            filter,
            is_sorted: true,
            last: None,
            left_out: None,
        }
    }

    fn needs(&mut self, candidate: &Candidate) -> bool {
        let Candidate { item_type, id, .. } = *candidate;
        let object = (item_type, id);
        let last = self.last.replace(object);
        if let Some((last_type, last)) = last {
            let order = last_type.cmp(&item_type).then_with(|| id_order(last, id));
            self.is_sorted &= order.is_lt();
        }
        let is_needed = last.is_none() || self.filter.needs(candidate);
        self.left_out = (!is_needed).then_some(object);
        is_needed
    }
}

/// The attributes of an object that is made only when it is needed.
#[derive(Clone, Copy, Default)]
struct Info {
    version: u32,
    timestamp: Timestamp,
    changeset: u32,
    uid: u32,
    /// The number of the string with the name.
    user: Option<i64>,
    is_deleted: bool,
}

struct Decoder<'a> {
    types: EntityBits,
    metadata: bool,
    untagged: bool,
    has_tags: EntityBits,
    has_members: bool,
    strings: Vec<&'a [u8]>,
    /// The user names that were needed so far, at the places of their strings.
    users: Vec<Option<User>>,
    /// Memory for the tags and nodes that every object uses again.
    tags: TagsBuilder,
    nodes: Vec<NodeRef>,
    granularity: i64,
    date_factor: i64,
    lat_offset: i64,
    lon_offset: i64,
    sieve: Option<Sieve<'a>>,
    buffer: Buffer,
    full: Vec<Buffer>,
}

impl<'a> Decoder<'a> {
    fn new(options: ReaderOptions) -> Self {
        Self {
            types: options.types,
            metadata: options.metadata,
            untagged: options.untagged,
            has_tags: options.tags,
            has_members: options.members,
            strings: Vec::new(),
            users: Vec::new(),
            tags: TagsBuilder::default(),
            nodes: Vec::new(),
            granularity: 100,
            date_factor: 1000,
            lat_offset: 0,
            lon_offset: 0,
            sieve: None,
            buffer: Buffer::new(BUFFER_SIZE),
            full: Vec::new(),
        }
    }

    fn run(&mut self, data: &'a [u8]) -> Result<()> {
        let mut message = Message(data);
        while let Some(field) = message.next()? {
            match field {
                (1, Value::Bytes(value)) => self.read_strings(value)?,
                (17, Value::Varint(value)) => self.granularity = i64::from(value as i32),
                (18, Value::Varint(value)) => self.date_factor = i64::from(value as i32),
                (19, Value::Varint(value)) => self.lat_offset = value as i64,
                (20, Value::Varint(value)) => self.lon_offset = value as i64,
                _ => {}
            }
        }
        let mut message = Message(data);
        while let Some(field) = message.next()? {
            if let (2, Value::Bytes(group)) = field {
                self.group(group)?;
            }
        }
        Ok(())
    }

    fn read_strings(&mut self, data: &'a [u8]) -> Result<()> {
        if !self.strings.is_empty() {
            return Err(error("more than one stringtable in pbf file"));
        }
        let mut message = Message(data);
        while let Some(field) = message.next()? {
            let (1, Value::Bytes(text)) = field else {
                continue;
            };
            if text.len() > MAX_STRING_LENGTH {
                let parts = [b"overlong string (", &text[..20], b"...) in string table"];
                return Err(error(parts.concat()));
            }
            self.strings.push(text);
        }
        Ok(())
    }

    fn string(&self, index: i64) -> Result<&'a [u8]> {
        let index = usize::try_from(index).ok();
        let text = index.and_then(|index| self.strings.get(index));
        text.copied().ok_or_else(|| error("string id out of range"))
    }

    fn user(&mut self, index: i64) -> Result<User> {
        let text = self.string(index)?;
        let at = index as usize;
        if at >= self.users.len() {
            self.users.resize(self.strings.len(), None);
        }
        let user = self.users[at].get_or_insert_with(|| c_str(text).into());
        Ok(user.clone())
    }

    fn group(&mut self, data: &'a [u8]) -> Result<()> {
        let mut message = Message(data);
        while let Some((tag, value)) = message.next()? {
            let Value::Bytes(value) = value else {
                continue;
            };
            match tag {
                1 if self.types.has(EntityBits::NODE) => self.node(value)?,
                2 if self.types.has(EntityBits::NODE) => self.dense_nodes(value)?,
                3 if self.types.has(EntityBits::WAY) => self.way(value)?,
                4 if self.types.has(EntityBits::RELATION) => self.relation(value)?,
                _ => {}
            }
        }
        Ok(())
    }

    fn needs(&mut self, item_type: ItemType, id: i64, location: Location) -> bool {
        let Some(sieve) = &mut self.sieve else {
            return true;
        };
        let nodes = match item_type {
            ItemType::Way => &self.nodes[..],
            _ => &[],
        };
        sieve.needs(&Candidate {
            item_type,
            id,
            location,
            nodes,
        })
    }

    /// Whether the tags of an object that is needed must be read. Without a
    /// filter they count for the sizes of the buffers.
    fn needs_tags(&self, types: EntityBits) -> bool {
        self.sieve.is_none() || self.has_tags.has(types)
    }

    /// `extra` is the space for an empty list of tags, nodes or members.
    fn push(
        &mut self,
        id: i64,
        info: Info,
        tags: Tags,
        data: Data,
        mut extra: usize,
    ) -> Result<()> {
        if !self.untagged && tags.is_empty() {
            return Ok(());
        }
        let mut object = Object::new(data);
        object.id = id;
        object.set_version(info.version);
        object.set_deleted(info.is_deleted);
        object.changeset = info.changeset;
        object.timestamp = info.timestamp;
        object.uid = info.uid;
        if let Some(user) = info.user {
            object.user = self.user(user)?;
        }
        object.tags = tags;
        if self.sieve.is_none() && (self.has_tags == EntityBits::NOTHING || !self.has_members) {
            // Memory is freed faster here than in the thread of the caller.
            let size = object.buffer_size();
            if self.has_tags == EntityBits::NOTHING {
                object.tags.clear();
            }
            match &mut object.data {
                Data::Way(nodes) if !self.has_members => **nodes = Vec::new(),
                Data::Relation(members) if !self.has_members => **members = Vec::new(),
                _ => {}
            }
            extra += size - object.buffer_size();
        }
        let entity = Entity::Object(object);
        self.full.extend(self.buffer.push_with(entity, extra));
        Ok(())
    }

    fn location(&self, lon: i64, lat: i64) -> Location {
        let convert = |value: i64, offset| {
            if self.granularity == CONVERT
                && offset == 0
                && let Ok(value) = value.try_into()
            {
                return value;
            }
            let value = value.wrapping_mul(self.granularity).wrapping_add(offset);
            (value / CONVERT) as i32
        };
        Location::new(convert(lon, self.lon_offset), convert(lat, self.lat_offset))
    }

    fn timestamp(&self, value: i64) -> Timestamp {
        Timestamp((value.wrapping_mul(self.date_factor) / 1000) as u32)
    }

    fn info(&self, data: &[u8], info: &mut Info) -> Result<()> {
        // Every message sets the user, also one without a name.
        info.user = None;
        let mut message = Message(data);
        loop {
            let mut start = message.0;
            let Some(field) = message.next()? else {
                break;
            };
            let (tag, Value::Varint(value)) = field else {
                continue;
            };
            match tag {
                1 => info.version = version(i64::from(value as i32))?,
                2 => info.timestamp = self.timestamp(value as i64),
                3 => info.changeset = changeset(value as i64)?,
                4 => info.uid = uid(value as i32),
                5 => {
                    let user = i64::from(value as u32);
                    self.string(user)?;
                    info.user = Some(user);
                }
                6 => {
                    // Only the first byte of the value counts.
                    varint(&mut start)?;
                    info.is_deleted = start.first() == Some(&0);
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Checks the tags and returns them if they are needed.
    fn tags(&mut self, mut keys: Values, mut values: Values, is_needed: bool) -> Result<Tags> {
        while !keys.is_empty() && !values.is_empty() {
            let key = self.string(i64::from(keys.next()? as u32))?;
            let value = self.string(i64::from(values.next()? as u32))?;
            if is_needed {
                self.tags.push(key, value)?;
            }
        }
        Ok(self.tags.take())
    }

    fn node(&mut self, data: &[u8]) -> Result<()> {
        let (mut id, mut info) = (0, Info::default());
        let (mut keys, mut values) = (Values::default(), Values::default());
        let (mut lon, mut lat) = (i64::MAX, i64::MAX);
        let mut message = Message(data);
        while let Some(field) = message.next()? {
            match field {
                (1, Value::Varint(value)) => id = crate::protobuf::zigzag(value),
                (2, value) => keys.set(value),
                (3, value) => values.set(value),
                (4, Value::Bytes(value)) if self.metadata => self.info(value, &mut info)?,
                (8, Value::Varint(value)) => lat = crate::protobuf::zigzag(value),
                (9, Value::Varint(value)) => lon = crate::protobuf::zigzag(value),
                _ => {}
            }
        }
        let mut location = Location::default();
        if !info.is_deleted {
            if lon == i64::MAX || lat == i64::MAX {
                return Err(error("illegal coordinate format"));
            }
            location = self.location(lon, lat);
        }
        let is_needed = self.needs(ItemType::Node, id, location);
        let needs_tags = is_needed && self.needs_tags(EntityBits::NODE);
        let tags = self.tags(keys, values, needs_tags)?;
        if is_needed {
            self.push(id, info, tags, Data::Node(location), 0)?;
        }
        Ok(())
    }

    fn way(&mut self, data: &[u8]) -> Result<()> {
        let (mut id, mut info) = (0, Info::default());
        let mut lists = [Values::default(); 5];
        let mut message = Message(data);
        while let Some(field) = message.next()? {
            match field {
                (1, Value::Varint(value)) => id = value as i64,
                (tag @ 2..=3, value) => lists[tag as usize - 2].set(value),
                (4, Value::Bytes(value)) if self.metadata => self.info(value, &mut info)?,
                (tag @ 8..=10, value) => lists[tag as usize - 6].set(value),
                _ => {}
            }
        }
        let [keys, values, mut refs, mut lats, mut lons] = lists;
        self.nodes.clear();
        let has_list = !refs.is_empty();
        let (mut node, mut lon, mut lat) = Default::default();
        let update = |delta: &mut DeltaDecode, values: &mut Values| {
            values.next_signed().map(|value| delta.update(value))
        };
        if lats.is_empty() {
            while !refs.is_empty() {
                self.nodes.push(NodeRef {
                    id: update(&mut node, &mut refs)?,
                    location: Location::default(),
                });
            }
        } else {
            while !refs.is_empty() && !lons.is_empty() && !lats.is_empty() {
                let id = update(&mut node, &mut refs)?;
                let lon = update(&mut lon, &mut lons)?;
                let lat = update(&mut lat, &mut lats)?;
                let location = self.location(lon, lat);
                self.nodes.push(NodeRef { id, location });
            }
        }
        let extra = if has_list && self.nodes.is_empty() {
            8
        } else {
            0
        };
        let is_needed = self.needs(ItemType::Way, id, Location::default());
        let needs_tags = is_needed && self.needs_tags(EntityBits::WAY);
        let tags = self.tags(keys, values, needs_tags)?;
        if is_needed {
            let data = Data::Way(Box::new(self.nodes.clone()));
            self.push(id, info, tags, data, extra)?;
        }
        Ok(())
    }

    fn relation(&mut self, data: &[u8]) -> Result<()> {
        let (mut id, mut info) = (0, Info::default());
        let mut lists = [Values::default(); 5];
        let mut message = Message(data);
        while let Some(field) = message.next()? {
            match field {
                (1, Value::Varint(value)) => id = value as i64,
                (tag @ 2..=3, value) => lists[tag as usize - 2].set(value),
                (4, Value::Bytes(value)) if self.metadata => self.info(value, &mut info)?,
                (tag @ 8..=10, value) => lists[tag as usize - 6].set(value),
                _ => {}
            }
        }
        let [keys, values, mut roles, mut refs, mut types] = lists;
        let mut members = Vec::new();
        let has_list = !refs.is_empty();
        let mut member = DeltaDecode::default();
        while !roles.is_empty() && !refs.is_empty() && !types.is_empty() {
            let role = self.string(i64::from(roles.next()? as i32))?;
            let item_type = match types.next()? as i32 {
                0 => ItemType::Node,
                1 => ItemType::Way,
                2 => ItemType::Relation,
                _ => return Err(error("unknown relation member type")),
            };
            let id = member.update(refs.next_signed()?);
            members.push(Member::new(item_type, id, role)?);
        }
        members.shrink_to_fit();
        let extra = if has_list && members.is_empty() { 8 } else { 0 };
        let is_needed = self.needs(ItemType::Relation, id, Location::default());
        let needs_tags = is_needed && self.needs_tags(EntityBits::RELATION);
        let tags = self.tags(keys, values, needs_tags)?;
        if is_needed {
            let data = Data::Relation(Box::new(members));
            self.push(id, info, tags, data, extra)?;
        }
        Ok(())
    }

    fn dense_nodes(&mut self, data: &[u8]) -> Result<()> {
        let [mut ids, mut lats, mut lons, mut tags] = [Values::default(); 4];
        // Version, timestamp, changeset, uid, user and visible.
        let mut infos = [Values::default(); 6];
        let mut message = Message(data);
        while let Some(field) = message.next()? {
            match field {
                (1, value) => ids.set(value),
                (5, Value::Bytes(value)) if self.metadata => {
                    let mut message = Message(value);
                    while let Some(field) = message.next()? {
                        if let (tag @ 1..=6, value) = field {
                            infos[tag as usize - 1].set(value);
                        }
                    }
                }
                (8, value) => lats.set(value),
                (9, value) => lons.set(value),
                (10, value) => tags.set(value),
                _ => {}
            }
        }
        let [
            mut versions,
            mut times,
            mut changesets,
            mut uids,
            mut users,
            mut visibles,
        ] = infos.map(Column::new);
        let [mut ids, mut lats, mut lons, mut tags] = [ids, lats, lons, tags].map(Column::new);
        let columns = [&versions, &times, &changesets, &uids, &users, &visibles];
        let has_info = columns.iter().any(|column| !column.is_empty());
        let mut delta = [DeltaDecode::default(); 7];
        while !ids.is_empty() {
            if lons.is_empty() || lats.is_empty() {
                return Err(error("PBF format error"));
            }
            let id = delta[0].update(ids.next_signed()?);
            let mut info = Info::default();
            if has_info {
                if !versions.is_empty() {
                    info.version = version(i64::from(versions.next()? as i32))?;
                }
                if !changesets.is_empty() {
                    info.changeset = changeset(delta[1].update(changesets.next_signed()?))?;
                }
                if !times.is_empty() {
                    info.timestamp = self.timestamp(delta[2].update(times.next_signed()?));
                }
                if !uids.is_empty() {
                    let value = uids.next_signed_32()?;
                    info.uid = uid(delta[3].update(value) as i32);
                }
                if !visibles.is_empty() {
                    info.is_deleted = visibles.next()? as i32 == 0;
                }
                if !users.is_empty() {
                    let user = delta[4].update(users.next_signed_32()?);
                    self.string(user)?;
                    info.user = Some(user);
                }
            }
            let lon = delta[5].update(lons.next_signed()?);
            let lat = delta[6].update(lats.next_signed()?);
            let location = if info.is_deleted {
                Location::default()
            } else {
                self.location(lon, lat)
            };
            let is_needed = self.needs(ItemType::Node, id, location);
            let needs_tags = is_needed && self.needs_tags(EntityBits::NODE);
            let has_list = !tags.is_empty();
            while !tags.is_empty() {
                let key = tags.next()? as i32;
                if key == 0 {
                    break;
                }
                let key = self.string(i64::from(key))?;
                if tags.is_empty() {
                    return Err(error("PBF format error"));
                }
                let value = self.string(i64::from(tags.next()? as i32))?;
                if needs_tags {
                    self.tags.push(key, value)?;
                }
            }
            if is_needed {
                let tags = self.tags.take();
                let extra = if has_list && tags.is_empty() { 8 } else { 0 };
                self.push(id, info, tags, Data::Node(location), extra)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_lists_need_space() {
        // A relation with an id of a member, but without its type.
        let relation = [0x08, 30, 0x42, 1, 0, 0x4a, 1, 0x3e];
        let mut block = vec![0x0a, 2, 0x0a, 0, 0x12, 10, 0x22, 8];
        block.extend(relation);
        for (block, size) in [(&block[..], 48), (&[0x12, 4, 0x22, 2, 0x08, 30], 40)] {
            let buffers = decode_block(block, ReaderOptions::default(), None);
            let sizes: Vec<_> = buffers.unwrap().iter().map(|b| b.size).collect();
            assert_eq!(sizes, [size]);
        }
    }

    #[test]
    fn first_byte_of_visible_counts() {
        let decoder = Decoder::new(ReaderOptions::default());
        let mut info = Info::default();
        for (data, is_deleted) in [(&[0x30, 0][..], true), (&[0x30, 0x80, 0], false)] {
            decoder.info(data, &mut info).unwrap();
            assert_eq!(info.is_deleted, is_deleted);
        }
    }

    #[test]
    fn last_message_sets_the_user() {
        let decoder = Decoder::new(ReaderOptions::default());
        let mut info = Info {
            user: Some(1),
            ..Info::default()
        };
        decoder.info(&[0x20, 5], &mut info).unwrap();
        assert_eq!((info.uid, info.user), (5, None));
    }
}
