// Ported from io/detail/pbf_output_format.hpp and io/detail/string_table.hpp of libosmium.
//
// Copyright 2013-2026 Jochen Topf <jochen@topf.org> and others (see README).
//
// Distributed under the Boost Software License, Version 1.0.
// The full text is in LICENSE.txt.
//! Writes PBF files.

use crate::bounds::Bounds;
use crate::buffer::Buffer;
use crate::deflate;
use crate::error::{Error, Result};
use crate::file::File;
use crate::header::Header;
use crate::lz4;
use crate::metadata::Metadata;
use crate::object::{Data, Entity, NodeRef, Object};
use crate::output::OutputFormat;
use crate::parallel::{self, Task};
use crate::pbf_input::MAX_BLOB_SIZE;
use crate::protobuf::{DeltaEncode, Packed, put_bytes, put_number, put_signed};
use crate::string_util::parse_integer;
use crate::timestamp::Timestamp;
use crate::types::ItemType;
use std::collections::VecDeque;
use std::hash::{BuildHasher, RandomState};
use std::ops::Range;

const MAX_ENTITIES: usize = 8000;
const MAX_USED_SIZE: usize = MAX_BLOB_SIZE * 95 / 100;

#[derive(Clone, Copy, PartialEq, Eq)]
enum BlobCompression {
    None,
    Zlib,
    Lz4,
}

impl BlobCompression {
    fn parse(text: &[u8]) -> Result<Self> {
        match text {
            b"" | b"zlib" | b"true" => Ok(Self::Zlib),
            b"none" | b"false" => Ok(Self::None),
            b"lz4" => Ok(Self::Lz4),
            _ => Err(Error::new("Unknown value for 'pbf_compression' option.")),
        }
    }
}

/// The texts of a block. The hash is simple and starts with a random number, so
/// that nobody can make files with many equal hashes.
struct StringTable {
    seed: u64,
    /// The hashes and numbers of texts. Free places have the number 0.
    slots: Vec<(u32, u32)>,
    /// The places of the texts in the data.
    texts: Vec<Range<usize>>,
    data: Vec<u8>,
}

fn mix(a: u64, b: u64) -> u64 {
    let product = u128::from(a) * u128::from(b);
    product as u64 ^ (product >> 64) as u64
}

fn hash(seed: u64, text: &[u8]) -> u32 {
    const FACTOR: u64 = 0x9e37_79b9_7f4a_7c15;
    let (words, rest) = text.as_chunks();
    let mut hash = seed ^ text.len() as u64;
    for &word in words {
        hash = mix(hash ^ u64::from_le_bytes(word), FACTOR ^ seed);
    }
    let last = rest.iter().fold(0, |n, &c| n << 8 | u64::from(c));
    mix(hash ^ last, FACTOR ^ seed) as u32
}

impl StringTable {
    fn new() -> Self {
        let mut data = Vec::new();
        put_bytes(&mut data, 1, b"");
        Self {
            seed: RandomState::new().hash_one(0),
            slots: vec![(0, 0); 1024],
            texts: Vec::new(),
            data,
        }
    }

    fn add(&mut self, text: &[u8]) -> i32 {
        let hash = hash(self.seed, text);
        let mut at = hash as usize & (self.slots.len() - 1);
        while self.slots[at].1 != 0 {
            let (other, index) = self.slots[at];
            if other == hash && self.data[self.texts[index as usize - 1].clone()] == *text {
                return index as i32;
            }
            at = (at + 1) & (self.slots.len() - 1);
        }
        put_bytes(&mut self.data, 1, text);
        let end = self.data.len();
        self.texts.push(end - text.len()..end);
        // The first entry of the data is empty and not in the list.
        let index = self.texts.len() as u32;
        self.slots[at] = (hash, index);
        if self.texts.len() * 2 > self.slots.len() {
            self.grow();
        }
        index as i32
    }

    fn grow(&mut self) {
        let mask = self.slots.len() * 2 - 1;
        let mut slots = vec![(0, 0); mask + 1];
        for &(hash, index) in self.slots.iter().filter(|slot| slot.1 != 0) {
            let mut at = hash as usize & mask;
            while slots[at].1 != 0 {
                at = (at + 1) & mask;
            }
            slots[at] = (hash, index);
        }
        self.slots = slots;
    }
}

/// The number of the field in a group that has the objects.
#[derive(Clone, Copy, PartialEq, Eq)]
enum GroupType {
    Nodes = 1,
    DenseNodes = 2,
    Ways = 3,
    Relations = 4,
}

#[derive(Default)]
struct DenseNodes {
    ids: Packed,
    lats: Packed,
    lons: Packed,
    tags: Packed,
    /// Version, timestamp, changeset, uid, user and visible.
    info: [Packed; 6],
    delta: [DeltaEncode; 7],
}

/// The entities for the next blob.
struct Block {
    group_type: GroupType,
    strings: StringTable,
    group: Vec<u8>,
    dense: DenseNodes,
    count: usize,
}

impl Block {
    fn can_add(&self, group_type: GroupType) -> bool {
        let dense = match self.group_type {
            GroupType::DenseNodes => self.count * 24,
            _ => 0,
        };
        self.group_type == group_type
            && self.count < MAX_ENTITIES
            && self.group.len() + self.strings.texts.len() + 1 + dense < MAX_USED_SIZE
    }

    /// Returns the contents of the blob.
    fn finish(mut self) -> Vec<u8> {
        if self.group_type == GroupType::DenseNodes {
            let dense = &self.dense;
            let mut data = Vec::new();
            dense.ids.write(&mut data, 1);
            let mut info = Vec::new();
            for (tag, values) in (1..).zip(&dense.info) {
                values.write(&mut info, tag);
            }
            if !info.is_empty() {
                put_bytes(&mut data, 5, &info);
            }
            dense.lats.write(&mut data, 8);
            dense.lons.write(&mut data, 9);
            dense.tags.write(&mut data, 10);
            put_bytes(&mut self.group, GroupType::DenseNodes as u32, &data);
        }
        let mut data = Vec::with_capacity(self.strings.data.len() + self.group.len() + 20);
        put_bytes(&mut data, 1, &self.strings.data);
        put_bytes(&mut data, 2, &self.group);
        data
    }
}

/// How blobs are written.
#[derive(Clone, Copy)]
struct Packing {
    compression: BlobCompression,
    level: u32,
}

impl Packing {
    /// Returns a blob with its header.
    fn pack(&self, data: &[u8], blob_type: &[u8]) -> Vec<u8> {
        let mut blob = Vec::new();
        match self.compression {
            BlobCompression::None => put_bytes(&mut blob, 1, data),
            BlobCompression::Zlib => {
                put_number(&mut blob, 2, data.len() as u64);
                let packed = deflate::zlib_compress(data, self.level as u8);
                put_bytes(&mut blob, 3, &packed);
            }
            BlobCompression::Lz4 => {
                put_number(&mut blob, 2, data.len() as u64);
                put_bytes(&mut blob, 6, &lz4::compress(data, self.level));
            }
        }
        with_blob_header(&blob, blob_type)
    }
}

fn with_blob_header(blob: &[u8], blob_type: &[u8]) -> Vec<u8> {
    let mut header = Vec::new();
    put_bytes(&mut header, 1, blob_type);
    put_number(&mut header, 3, blob.len() as u64);
    let mut out = Vec::with_capacity(4 + header.len() + blob.len());
    out.extend_from_slice(&(header.len() as u32).to_be_bytes());
    out.extend_from_slice(&header);
    out.extend_from_slice(blob);
    out
}

/// Memory that every object uses again.
#[derive(Default)]
struct Scratch {
    object: Vec<u8>,
    info: Vec<u8>,
    lists: [Packed; 3],
}

/// What is written about an object.
struct Encoder {
    metadata: Metadata,
    /// Whether the file has several versions of objects.
    history: bool,
    locations_on_ways: bool,
}

pub(crate) struct PbfOutput {
    packing: Packing,
    dense_nodes: bool,
    encoder: Encoder,
    block: Option<Block>,
    scratch: Scratch,
    /// Blocks that other threads pack.
    waiting: VecDeque<Task<Vec<u8>>>,
}

impl PbfOutput {
    pub fn from_file(file: &File) -> Result<Self> {
        let options = &file.options;
        if !options.get("pbf_add_metadata").is_empty() {
            return Err(Error::new(
                "The 'pbf_add_metadata' option is deprecated. Please use 'add_metadata' instead.",
            ));
        }
        let compression = BlobCompression::parse(options.get("pbf_compression"))?;
        let metadata = Metadata::parse(options.get("add_metadata"))?;
        let mut level = match compression {
            BlobCompression::Lz4 => 1,
            _ => 6,
        };
        let text = options.get("pbf_compression_level");
        if !text.is_empty() {
            let value = parse_integer(text).ok_or_else(|| {
                Error::new("The 'pbf_compression_level' option must be an integer.")
            })?;
            // The checks use 32 bits.
            let value = value as i32;
            level = match (compression, value) {
                (BlobCompression::None, _) => {
                    return Err(Error::new(
                        "The 'pbf_compression_level' option doesn't make sense without 'pbf_compression' set.",
                    ));
                }
                (BlobCompression::Zlib, 0..=9) => value as u32,
                (BlobCompression::Zlib, _) => {
                    return Err(Error::new(
                        "The 'pbf_compression_level' for zlib compression must be between 0 and 9.",
                    ));
                }
                (BlobCompression::Lz4, 1..=65537) => value as u32,
                (BlobCompression::Lz4, _) => {
                    return Err(Error::new(
                        "The 'pbf_compression_level' for lz4 compression must be between 1 and 65537.",
                    ));
                }
            };
        }
        Ok(Self {
            packing: Packing { compression, level },
            dense_nodes: !options.is_false("pbf_dense_nodes"),
            encoder: Encoder {
                metadata,
                history: file.has_multiple_object_versions,
                locations_on_ways: options.is_true("locations_on_ways"),
            },
            block: None,
            scratch: Scratch::default(),
            waiting: VecDeque::new(),
        })
    }

    /// Writes the packed blocks until at most `limit` are left.
    fn write_blobs(&mut self, limit: usize, out: &mut Vec<u8>) {
        while let Some(mut task) = self.waiting.pop_front() {
            if self.waiting.len() < limit && !task.is_done() {
                self.waiting.push_front(task);
                return;
            }
            out.extend_from_slice(&task.wait());
        }
    }

    fn write_block(&mut self, out: &mut Vec<u8>) {
        if let Some(block) = self.block.take() {
            let packing = self.packing;
            let task = parallel::run_large(move || packing.pack(&block.finish(), b"OSMData"));
            self.waiting.push_back(task);
            self.write_blobs(parallel::threads(), out);
        }
    }

    fn add(&mut self, object: &Object, out: &mut Vec<u8>) {
        let group_type = match object.item_type() {
            ItemType::Way => GroupType::Ways,
            ItemType::Relation => GroupType::Relations,
            _ if self.dense_nodes => GroupType::DenseNodes,
            _ => GroupType::Nodes,
        };
        if !self.block.as_ref().is_some_and(|b| b.can_add(group_type)) {
            self.write_block(out);
        }
        let block = self.block.get_or_insert_with(|| Block {
            group_type,
            strings: StringTable::new(),
            group: Vec::new(),
            dense: DenseNodes::default(),
            count: 0,
        });
        block.count += 1;
        if group_type == GroupType::DenseNodes {
            self.encoder.dense_node(object, block);
        } else {
            self.encoder.object(object, block, &mut self.scratch);
        }
    }
}

impl Encoder {
    fn object(&self, object: &Object, block: &mut Block, scratch: &mut Scratch) {
        let data = &mut scratch.object;
        data.clear();
        match &object.data {
            Data::Node(_) => put_signed(data, 1, object.id),
            _ => put_number(data, 1, object.id as u64),
        }
        self.meta(object, &mut block.strings, scratch);
        self.object_data(object, &mut block.strings, scratch);
        put_bytes(&mut block.group, block.group_type as u32, &scratch.object);
    }

    fn dense_node(&self, node: &Object, block: &mut Block) {
        let Data::Node(location) = node.data else {
            return;
        };
        let (dense, strings) = (&mut block.dense, &mut block.strings);
        let delta = &mut dense.delta;
        let info = &mut dense.info;
        dense.ids.push_signed(delta[0].update(node.id));
        if self.metadata.version {
            info[0].push(u64::from(node.version()));
        }
        if self.metadata.timestamp {
            info[1].push_signed(delta[1].update(i64::from(node.timestamp.0)));
        }
        if self.metadata.changeset {
            info[2].push_signed(delta[2].update(i64::from(node.changeset)));
        }
        if self.metadata.uid {
            // The difference has 32 bits.
            let difference = delta[3].update(i64::from(node.uid)) as i32;
            info[3].push_signed(i64::from(difference));
        }
        if self.metadata.user {
            let user = strings.add(&node.user);
            info[4].push_signed(delta[4].update(i64::from(user)));
        }
        if self.history {
            info[5].push(u64::from(node.visible()));
        }
        dense.lats.push_signed(delta[5].update(location.y.into()));
        dense.lons.push_signed(delta[6].update(location.x.into()));
        for (key, value) in node.tags.iter() {
            dense.tags.push(strings.add(key) as u64);
            dense.tags.push(strings.add(value) as u64);
        }
        dense.tags.push(0);
    }

    fn meta(&self, object: &Object, strings: &mut StringTable, scratch: &mut Scratch) {
        let Scratch {
            object: data,
            info,
            lists: [keys, values, _],
        } = scratch;
        keys.clear();
        values.clear();
        info.clear();
        for (key, _) in object.tags.iter() {
            keys.push(strings.add(key) as u64);
        }
        for (_, value) in object.tags.iter() {
            values.push(strings.add(value) as u64);
        }
        keys.write(data, 2);
        values.write(data, 3);
        if self.metadata.version {
            put_number(info, 1, u64::from(object.version()));
        }
        if self.metadata.timestamp {
            put_number(info, 2, u64::from(object.timestamp.0));
        }
        if self.metadata.changeset {
            put_number(info, 3, u64::from(object.changeset));
        }
        if self.metadata.uid {
            put_number(info, 4, i64::from(object.uid as i32) as u64);
        }
        if self.metadata.user {
            put_number(info, 5, strings.add(&object.user) as u64);
        }
        if self.history {
            put_number(info, 6, u64::from(object.visible()));
        }
        if !info.is_empty() {
            put_bytes(data, 4, info);
        }
    }

    fn object_data(&self, object: &Object, strings: &mut StringTable, scratch: &mut Scratch) {
        let Scratch {
            object: data,
            lists,
            ..
        } = scratch;
        lists.iter_mut().for_each(Packed::clear);
        let [roles, ids, types] = lists;
        match &object.data {
            Data::Node(location) => {
                put_signed(data, 8, location.y.into());
                put_signed(data, 9, location.x.into());
            }
            Data::Way(nodes) => {
                let mut write = |tag, value: fn(&NodeRef) -> i64| {
                    ids.clear();
                    let mut delta = DeltaEncode::default();
                    for node in nodes.iter() {
                        ids.push_signed(delta.update(value(node)));
                    }
                    ids.write(data, tag);
                };
                write(8, |n| n.id);
                if self.locations_on_ways {
                    write(10, |n| n.location.x.into());
                    write(9, |n| n.location.y.into());
                }
            }
            Data::Relation(members) => {
                let mut delta = DeltaEncode::default();
                for member in members.iter() {
                    roles.push(strings.add(&member.role) as u64);
                    ids.push_signed(delta.update(member.id));
                    types.push(match member.item_type {
                        ItemType::Way => 1,
                        ItemType::Relation => 2,
                        _ => 0,
                    });
                }
                roles.write(data, 8);
                ids.write(data, 9);
                types.write(data, 10);
            }
        }
    }
}

impl OutputFormat for PbfOutput {
    fn header(&mut self, header: &Header, out: &mut Vec<u8>) -> Result<()> {
        let options = &header.options;
        let mut data = Vec::new();
        if !header.boxes.is_empty() {
            let mut bounds = Bounds::default();
            header.boxes.iter().for_each(|b| bounds.extend_box(b));
            let mut sides = Vec::new();
            for (tag, degrees) in [
                (1, bounds.bottom_left.lon()?),
                (2, bounds.top_right.lon()?),
                (3, bounds.top_right.lat()?),
                (4, bounds.bottom_left.lat()?),
            ] {
                put_signed(&mut sides, tag, (degrees * 1e9) as i64);
            }
            put_bytes(&mut data, 1, &sides);
        }
        put_bytes(&mut data, 4, b"OsmSchema-V0.6");
        if self.dense_nodes {
            put_bytes(&mut data, 4, b"DenseNodes");
        }
        if self.encoder.history {
            put_bytes(&mut data, 4, b"HistoricalInformation");
        }
        if self.encoder.locations_on_ways {
            put_bytes(&mut data, 5, b"LocationsOnWays");
        }
        if options.get("sorting") == b"Type_then_ID" {
            put_bytes(&mut data, 5, b"Sort.Type_then_ID");
        }
        put_bytes(&mut data, 16, options.get("generator"));
        let timestamp = options.get("osmosis_replication_timestamp");
        if !timestamp.is_empty() {
            let (timestamp, _) = Timestamp::parse_start(timestamp)?;
            put_number(&mut data, 32, u64::from(timestamp.0));
        }
        let number = options.get("osmosis_replication_sequence_number");
        if !number.is_empty() {
            let number = parse_integer(number).filter(|n| (0..i64::MAX).contains(n));
            put_number(&mut data, 33, number.unwrap_or(0) as u64);
        }
        let url = options.get("osmosis_replication_base_url");
        if !url.is_empty() {
            put_bytes(&mut data, 34, url);
        }
        out.extend_from_slice(&self.packing.pack(&data, b"OSMHeader"));
        Ok(())
    }

    fn buffer(&mut self, buffer: &Buffer, out: &mut Vec<u8>) -> Result<()> {
        for entity in &buffer.entities {
            if let Entity::Object(object) = entity {
                self.add(object, out);
            }
        }
        Ok(())
    }

    fn takes_objects(&self) -> bool {
        true
    }

    fn add_object(&mut self, object: &Object, out: &mut Vec<u8>) {
        self.add(object, out);
    }

    fn add_blob(&mut self, blob: &[u8], out: &mut Vec<u8>) -> bool {
        self.write_block(out);
        let blob = with_blob_header(blob, b"OSMData");
        self.waiting.push_back(Task::ready(blob));
        self.write_blobs(parallel::threads(), out);
        true
    }

    fn prepare_end(&mut self, out: &mut Vec<u8>) {
        self.write_block(out);
    }

    fn end(&mut self, out: &mut Vec<u8>) -> Result<()> {
        self.write_block(out);
        self.write_blobs(0, out);
        Ok(())
    }

    fn give_up(&mut self, out: &mut Vec<u8>) {
        self.write_blobs(0, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texts_get_numbers_in_order() {
        let mut table = StringTable::new();
        let texts: Vec<_> = (0..5000)
            .map(|n| "x".repeat(n % 20) + &n.to_string())
            .collect();
        for _ in 0..2 {
            for (index, text) in (1..).zip(&texts) {
                assert_eq!(table.add(text.as_bytes()), index);
            }
        }
        // An empty text in an object is not the first entry.
        assert_eq!(table.add(b""), 5001);
        assert_eq!(table.add(b""), 5001);
    }
}
