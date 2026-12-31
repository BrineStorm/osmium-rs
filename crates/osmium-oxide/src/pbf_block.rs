// Written for this library.
//
// Distributed under the Boost Software License, Version 1.0.
// The full text is in LICENSE.txt.
//! Reads PBF files and leaves blocks packed that a caller does not change.

use crate::buffer::Buffer;
use crate::error::Result;
use crate::file::{File, Format};
use crate::header::Header;
use crate::object::id_order;
use crate::pbf_input::{decode_blob, decode_block, error};
use crate::protobuf::{DeltaDecode, Message, Value, Values, zigzag};
use crate::reader::{Reader, ReaderOptions};
use crate::types::{EntityBits, ItemType};
use std::cmp::Ordering;
use std::sync::Arc;

/// The type and id of an object.
pub type Key = (ItemType, i64);

/// Compares in the order of sorted files.
pub fn key_order(a: &Key, b: &Key) -> Ordering {
    a.0.cmp(&b.0).then_with(|| id_order(a.1, b.1))
}

/// Gets the first and the last object of a block, and says whether the block
/// can stay packed.
pub(crate) type Keep = dyn Fn(&Key, &Key) -> bool + Send + Sync;

/// A packed block with sorted objects, of which every one is visible and has
/// only one version.
#[derive(Clone, Debug)]
pub struct PbfBlock {
    pub(crate) blob: Vec<u8>,
    first: Key,
    last: Key,
    options: ReaderOptions,
}

impl PbfBlock {
    pub(crate) fn new(blob: Vec<u8>, (first, last): (Key, Key), options: ReaderOptions) -> Self {
        Self {
            blob,
            first,
            last,
            options,
        }
    }

    pub fn first(&self) -> Key {
        self.first
    }

    pub fn last(&self) -> Key {
        self.last
    }

    /// Decodes the objects.
    pub fn read(&self) -> Result<Vec<Buffer>> {
        decode_block(&decode_blob(&self.blob)?, self.options, None)
    }
}

/// Returns the first and the last object of a block, or nothing when it must be
/// decoded. `data` is the contents of the blob.
pub(crate) fn packed_range(blob: &[u8], data: &[u8], keep: &Keep) -> Option<(Key, Key)> {
    // The decoder explains errors.
    if !has_common_packing(blob).unwrap_or(false) {
        return None;
    }
    let (first, last) = find_range(data).ok()??;
    keep(&first, &last).then_some((first, last))
}

/// Whether every program can read the blob.
fn has_common_packing(blob: &[u8]) -> Result<bool> {
    let mut message = Message(blob);
    while let Some((tag, _)) = message.next()? {
        if !(1..=3).contains(&tag) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The objects of a block that were found so far.
#[derive(Default)]
struct Range {
    first: Option<Key>,
    last: Key,
}

impl Range {
    /// Returns false when the object is not after the last one.
    fn add(&mut self, item_type: ItemType, id: i64) -> bool {
        let key = (item_type, id);
        if self.first.is_none() {
            self.first = Some(key);
        } else if key_order(&key, &self.last).is_le() {
            return false;
        }
        self.last = key;
        id > 0
    }
}

/// Returns the first and the last object, or nothing when the block has
/// something that is not in every file.
fn find_range(data: &[u8]) -> Result<Option<(Key, Key)>> {
    let mut range = Range::default();
    let mut message = Message(data);
    while let Some(field) = message.next()? {
        match field {
            (2, Value::Bytes(group)) => {
                if !add_group(group, &mut range)? {
                    return Ok(None);
                }
            }
            (1 | 17..=20, _) => {}
            _ => return Ok(None),
        }
    }
    Ok(range.first.map(|first| (first, range.last)))
}

fn add_group(data: &[u8], range: &mut Range) -> Result<bool> {
    let mut message = Message(data);
    while let Some(field) = message.next()? {
        let is_good = match field {
            (1, Value::Bytes(node)) => add_object(ItemType::Node, node, range)?,
            (2, Value::Bytes(nodes)) => add_dense_nodes(nodes, range)?,
            (3, Value::Bytes(way)) => add_object(ItemType::Way, way, range)?,
            (4, Value::Bytes(relation)) => add_object(ItemType::Relation, relation, range)?,
            _ => false,
        };
        if !is_good {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Whether the metadata says if the object is visible. Only files with history
/// have that.
fn has_visible(info: &[u8]) -> Result<bool> {
    let mut message = Message(info);
    while let Some((tag, _)) = message.next()? {
        if tag == 6 {
            return Ok(true);
        }
    }
    Ok(false)
}

fn add_object(item_type: ItemType, data: &[u8], range: &mut Range) -> Result<bool> {
    let is_node = item_type == ItemType::Node;
    let mut id = 0;
    let mut message = Message(data);
    while let Some(field) = message.next()? {
        match field {
            (1, Value::Varint(value)) if is_node => id = zigzag(value),
            (1, Value::Varint(value)) => id = value as i64,
            (4, Value::Bytes(info)) if has_visible(info)? => return Ok(false),
            // The locations of the nodes.
            (9 | 10, _) if item_type == ItemType::Way => return Ok(false),
            _ => {}
        }
    }
    Ok(range.add(item_type, id))
}

fn add_dense_nodes(data: &[u8], range: &mut Range) -> Result<bool> {
    let mut ids = Values::default();
    let mut message = Message(data);
    while let Some(field) = message.next()? {
        match field {
            (1, value) => ids.set(value),
            (5, Value::Bytes(info)) if has_visible(info)? => return Ok(false),
            _ => {}
        }
    }
    let mut delta = DeltaDecode::default();
    while !ids.is_empty() {
        if !range.add(ItemType::Node, delta.update(ids.next_signed()?)) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// A part of a file.
pub enum Piece {
    Buffer(Buffer),
    /// A block that stays packed.
    Block(PbfBlock),
}

/// Reads the objects of a PBF file. Blocks that `keep` accepts stay packed.
pub struct BlockReader(Reader);

impl BlockReader {
    /// `keep` gets the first and the last object of a block. It is not asked
    /// about blocks that are not sorted or have a part of a history.
    pub fn new(
        file: &File,
        keep: impl Fn(&Key, &Key) -> bool + Send + Sync + 'static,
    ) -> Result<Self> {
        if file.format != Format::Pbf {
            return Err(error("only PBF files have blocks"));
        }
        let reader = Reader::with_blocks(file, EntityBits::NWR.into(), Arc::new(keep))?;
        Ok(Self(reader))
    }

    pub fn header(&mut self) -> Result<Header> {
        self.0.header()
    }

    /// The next part, `None` at the end of the file.
    pub fn read(&mut self) -> Result<Option<Piece>> {
        self.0.read_piece()
    }

    /// The size of the file, 0 when it is unknown.
    pub fn file_size(&self) -> u64 {
        self.0.file_size()
    }

    /// How much of the file was read.
    pub fn offset(&self) -> u64 {
        self.0.offset()
    }

    pub fn close(self) -> Result<()> {
        self.0.close()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A field with a type and contents. All sizes are small.
    fn field(tag: u8, data: &[u8]) -> Vec<u8> {
        [&[tag << 3 | 2, data.len() as u8], data].concat()
    }

    /// A field with a number, or with an id from 0 to 63 in nodes.
    fn number(tag: u8, value: u8) -> Vec<u8> {
        vec![tag << 3, value]
    }

    fn node(id: u8) -> Vec<u8> {
        field(1, &number(1, id * 2))
    }

    fn block(groups: &[&[u8]]) -> Option<(Key, Key)> {
        let groups: Vec<_> = groups.iter().map(|group| field(2, group)).collect();
        find_range(&groups.concat()).unwrap()
    }

    #[test]
    fn range_of_sorted_blocks() {
        use ItemType::{Node, Relation, Way};
        let nodes = [node(2), node(5)].concat();
        let ways = [field(3, &number(1, 1)), field(3, &number(1, 7))].concat();
        let dense = field(2, &field(1, &[2, 2, 8]));
        let relation = field(4, &[number(1, 3), field(4, &number(1, 1))].concat());
        for (groups, first, last) in [
            (&[&nodes[..]][..], (Node, 2), (Node, 5)),
            (&[&ways], (Way, 1), (Way, 7)),
            (&[&dense], (Node, 1), (Node, 6)),
            (&[&relation], (Relation, 3), (Relation, 3)),
            (&[&nodes, &ways, &relation], (Node, 2), (Relation, 3)),
        ] {
            assert_eq!(block(groups), Some((first, last)));
        }
    }

    #[test]
    fn blocks_that_must_be_decoded() {
        let way = field(3, &number(1, 1));
        let negative = field(1, &number(1, 1));
        let visible = field(4, &number(6, 1));
        let in_dense = [field(1, &[2]), field(5, &field(6, &[1]))].concat();
        let cases: [&[&[u8]]; 13] = [
            &[],
            &[&[]],
            &[&[node(5), node(2)].concat()],
            &[&[node(2), node(2)].concat()],
            &[&node(5), &node(2)],
            &[&way, &node(2)],
            &[&node(0)],
            &[&negative],
            &[&field(2, &field(1, &[4, 1]))],
            &[&field(1, &[number(1, 2), visible].concat())],
            &[&field(2, &in_dense)],
            &[&field(3, &[number(1, 1), field(9, &[0])].concat())],
            // A changeset.
            &[&field(5, &number(1, 1))],
        ];
        for groups in cases {
            assert_eq!(block(groups), None, "{groups:?}");
        }
        assert_eq!(find_range(&field(3, &[])).unwrap(), None);
        assert!(find_range(&[0x12, 5]).is_err());
    }
}
