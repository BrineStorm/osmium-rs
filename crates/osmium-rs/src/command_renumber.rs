// Ported from command_renumber.cpp.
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
//! The command `renumber`.

use crate::cmd::{self, Command, Common, Inputs, Output, Setup, output_error};
use crate::command_getid::for_each_object;
use crate::program_options::{Group, Options, value, values};
use crate::util;
use osmium_oxide::check_order::CheckOrder;
use osmium_oxide::file::path;
use osmium_oxide::id_set::NwrArray;
use osmium_oxide::object::{Data, Entity, Object};
use osmium_oxide::progress_bar::ProgressBar;
use osmium_oxide::reader::Reader;
use osmium_oxide::types::{EntityBits, ItemType, string_to_object_id};
use osmium_oxide::{Error, Result};
use std::collections::HashMap;
use std::fs;
use std::io::{BufReader, BufWriter, ErrorKind, Read, Write};

const TYPES: [ItemType; 3] = [ItemType::Node, ItemType::Way, ItemType::Relation];

fn bits(item_type: ItemType) -> EntityBits {
    match item_type {
        ItemType::Node => EntityBits::NODE,
        ItemType::Way => EntityBits::WAY,
        ItemType::Relation => EntityBits::RELATION,
        _ => EntityBits::NOTHING,
    }
}

/// A number that sorts like the id does in files. Zero is first, then the
/// negative ids by their absolute value, then the positive ones.
fn key(id: i64) -> u64 {
    if id > 0 {
        id as u64 | 1 << 63
    } else {
        id.unsigned_abs()
    }
}

fn key_to_id(key: u64) -> i64 {
    if key > 1 << 63 {
        (key & !(1 << 63)) as i64
    } else {
        (key as i64).wrapping_neg()
    }
}

/// How many keys are in one block.
const BLOCK: usize = 64;

/// Sorted keys that need one or two bytes each in most files.
#[derive(Default)]
struct Keys {
    /// The first key of every block and where its other keys start in `steps`.
    blocks: Vec<(u64, usize)>,
    /// The differences between keys, 7 bits in every byte, low bits first.
    steps: Vec<u8>,
    len: usize,
    last: u64,
}

impl Keys {
    /// The key must not be smaller than the last one.
    fn push(&mut self, key: u64) {
        if self.len.is_multiple_of(BLOCK) {
            self.blocks.push((key, self.steps.len()));
        } else {
            let mut step = key.wrapping_sub(self.last);
            while step >= 0x80 {
                self.steps.push(step as u8 | 0x80);
                step >>= 7;
            }
            self.steps.push(step as u8);
        }
        self.len += 1;
        self.last = key;
    }

    fn last(&self) -> Option<u64> {
        (self.len > 0).then_some(self.last)
    }

    fn block(&self, number: usize) -> impl Iterator<Item = u64> {
        let (first, start) = self.blocks[number];
        let next = self.blocks.get(number + 1);
        let end = next.map_or(self.steps.len(), |next| next.1);
        let (mut key, mut step, mut shift) = (first, 0, 0);
        let others = self.steps[start..end].iter().filter_map(move |&byte| {
            step |= u64::from(byte & 0x7f) << shift;
            shift += 7;
            if byte >= 0x80 {
                return None;
            }
            key = key.wrapping_add(step);
            (step, shift) = (0, 0);
            Some(key)
        });
        std::iter::once(first).chain(others)
    }

    fn iter(&self) -> impl Iterator<Item = u64> {
        (0..self.blocks.len()).flat_map(|number| self.block(number))
    }

    /// The first place of the key.
    fn find(&self, key: u64) -> Option<usize> {
        let after = self.blocks.partition_point(|block| block.0 < key);
        if let Some(before) = after.checked_sub(1) {
            let found = self.block(before).zip(0..).find(|other| other.0 >= key);
            if let Some((other, at)) = found {
                return (other == key).then_some(before * BLOCK + at);
            }
        }
        let is_next = self.blocks.get(after).is_some_and(|block| block.0 == key);
        is_next.then_some(after * BLOCK)
    }
}

/// The old ids in the order of the new ones.
struct IdMap {
    /// The places of the extra ids repeat the id before.
    ids: Keys,
    /// The ids that came out of order and their places, counted from 1.
    extra: HashMap<i64, usize>,
    start: i64,
}

impl Default for IdMap {
    fn default() -> Self {
        Self {
            ids: Keys::default(),
            extra: HashMap::new(),
            start: 1,
        }
    }
}

impl IdMap {
    fn new_id(&self, place: usize) -> i64 {
        let place = place as i64;
        if self.start < 0 {
            self.start.wrapping_sub(place).wrapping_add(1)
        } else {
            self.start.wrapping_add(place).wrapping_sub(1)
        }
    }

    fn map(&mut self, id: i64) -> i64 {
        if let Some(&place) = self.extra.get(&id) {
            return self.new_id(place);
        }
        let key = key(id);
        match self.ids.last() {
            Some(last) if last >= key => {
                if let Some(at) = self.ids.find(key) {
                    return self.new_id(at + 1);
                }
                self.ids.push(last);
                self.extra.insert(id, self.ids.len);
            }
            _ => self.ids.push(key),
        }
        self.new_id(self.ids.len)
    }

    /// The old ids without repetitions.
    fn all(&self) -> impl Iterator<Item = i64> {
        let mut extra: Vec<_> = self.extra.iter().map(|(&id, &place)| (place, id)).collect();
        extra.sort_unstable();
        let mut extra = extra.into_iter().peekable();
        (1..).zip(self.ids.iter()).map(move |(place, key)| {
            let id = extra.next_if(|extra| extra.0 == place);
            id.map_or_else(|| key_to_id(key), |extra| extra.1)
        })
    }

    /// Adds the next id of an index file.
    fn load(&mut self, id: i64) {
        let last = self.ids.last().unwrap_or(0);
        if last < key(id) {
            self.ids.push(key(id));
        } else {
            self.ids.push(last);
            self.extra.insert(id, self.ids.len);
        }
    }
}

struct Renumber {
    common: Common,
    inputs: Inputs,
    output: Output,
    indexes: Indexes,
}

/// The maps and the directory they are stored in.
#[derive(Default)]
struct Indexes {
    directory: Vec<u8>,
    maps: NwrArray<IdMap>,
}

impl Indexes {
    fn set_start_ids(&mut self, text: &[u8]) -> Result<()> {
        let parts = util::split(text, b',');
        if !matches!(parts.len(), 1 | 3) {
            return Err(Error::new(
                "The --start-id/s option must be followed by exactly 1 ID or 3 IDs separated by commas",
            ));
        }
        for (item_type, part) in TYPES.into_iter().zip(parts.iter().cycle()) {
            let id = string_to_object_id(part)?;
            self.maps.get_mut(item_type).start = if id == 0 { 1 } else { id };
        }
        Ok(())
    }

    fn file_name(&self, name: &str) -> Vec<u8> {
        [&self.directory, &b"/"[..], name.as_bytes()].concat()
    }

    fn index_name(&self, item_type: ItemType) -> Vec<u8> {
        self.file_name(&format!("{}.idx", item_type.name()))
    }

    fn read_start_ids(&mut self) -> Result<()> {
        let Ok(text) = fs::read(path(&self.file_name("start_ids"))) else {
            return Ok(());
        };
        let mut words = text.split(u8::is_ascii_whitespace);
        let first = words.find(|word| !word.is_empty());
        self.set_start_ids(first.unwrap_or_default())
    }

    fn read(&mut self, item_type: ItemType) -> Result<()> {
        let name = self.index_name(item_type);
        let file = match fs::File::open(path(&name)) {
            Ok(file) => file,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(open_error(&name, &e)),
        };
        let mut file = BufReader::with_capacity(1 << 16, file);
        let map = self.maps.get_mut(item_type);
        let mut id = Vec::with_capacity(8);
        loop {
            id.clear();
            let read = file.by_ref().take(8).read_to_end(&mut id);
            read.map_err(|e| open_error(&name, &e))?;
            match <[u8; 8]>::try_from(id.as_slice()) {
                Ok(id) => map.load(i64::from_le_bytes(id)),
                Err(_) if id.is_empty() => return Ok(()),
                Err(_) => {
                    return Err(Error::parts(&[
                        b"Index file '",
                        &name,
                        b"' has wrong file size",
                    ]));
                }
            }
        }
    }

    fn write(&self, types: EntityBits) -> Result<()> {
        let [nodes, ways, relations] = TYPES.map(|t| self.maps.get(t).start);
        let text = format!("{nodes},{ways},{relations}\n");
        // The next file reports the same errors.
        let _ = fs::write(path(&self.file_name("start_ids")), text);
        for item_type in TYPES {
            if !types.has(bits(item_type)) {
                continue;
            }
            let name = self.index_name(item_type);
            let save = || {
                let mut file = BufWriter::new(fs::File::create(path(&name))?);
                for id in self.maps.get(item_type).all() {
                    file.write_all(&id.to_le_bytes())?;
                }
                file.flush()
            };
            save().map_err(|e| open_error(&name, &e))?;
        }
        Ok(())
    }

    fn show(&mut self, name: &[u8], out: &mut dyn Write) -> Result<()> {
        let item_type = match name {
            b"n" | b"node" => ItemType::Node,
            b"w" | b"way" => ItemType::Way,
            b"r" | b"relation" => ItemType::Relation,
            _ => {
                return Err(Error::new(
                    "Invalid value for --show-index option. Allowed are 'node', 'way', or 'relation'",
                ));
            }
        };
        self.read_start_ids()?;
        self.read(item_type)?;
        let map = self.maps.get(item_type);
        for (place, id) in (1..).zip(map.all()) {
            writeln!(out, "{id} {}", map.new_id(place)).map_err(output_error)?;
        }
        Ok(())
    }

    fn renumber(
        &mut self,
        object: &mut Object,
        types: EntityBits,
        order: &mut CheckOrder,
    ) -> Result<()> {
        let item_type = object.item_type();
        if types.has(bits(item_type)) {
            order.check(object)?;
            object.id = self.maps.get_mut(item_type).map(object.id);
        }
        match &mut object.data {
            Data::Way(nodes) if types.has(EntityBits::NODE) => {
                for node in nodes.iter_mut() {
                    node.id = self.maps.get_mut(ItemType::Node).map(node.id);
                }
            }
            Data::Relation(members) => {
                for member in members.iter_mut() {
                    if types.has(bits(member.item_type)) {
                        member.id = self.maps.get_mut(member.item_type).map(member.id);
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}

fn open_error(name: &[u8], error: &std::io::Error) -> Error {
    Error::system([b"Could not open file '", name, b"'"].concat(), error)
}

pub fn setup(args: Vec<Vec<u8>>, out: &mut dyn Write) -> Setup {
    let options = Options {
        groups: vec![
            Group {
                caption: "COMMAND OPTIONS",
                options: vec![
                    value("index-directory,i", "Index directory"),
                    values(
                        "object-type,t",
                        "Renumber only objects of given type (node, way, relation)",
                    ),
                    value("show-index", "Show contents of index file"),
                    value(
                        "start-id,s",
                        "Comma separated list of first node, way, and relation id to use (default: 1,1,1)",
                    ),
                ],
            },
            cmd::common_options(true),
            cmd::input_options("Format of input file"),
            cmd::output_options(),
        ],
        positional: vec![cmd::single_input()],
        hidden: Vec::new(),
    };
    let matches = options.parse(args)?;
    let mut indexes = Indexes {
        directory: matches
            .value("index-directory")
            .unwrap_or_default()
            .to_vec(),
        ..Indexes::default()
    };
    if let Some(name) = matches.value("show-index") {
        indexes.show(name, out)?;
        return Ok(None);
    }
    let usage = "[OPTIONS] OSM-FILE";
    let parsed = Common::with_matches("renumber", usage, &options, matches, out)?;
    let Some((mut common, matches)) = parsed else {
        return Ok(None);
    };
    common.setup_progress(&matches)?;
    common.setup_object_types_nwr(&matches)?;
    let inputs = Inputs::single(&matches)?;
    let output = Output::new(&matches)?;
    if let Some(text) = matches.value("start-id") {
        indexes.set_start_ids(text)?;
    }
    Ok(Some(Box::new(Renumber {
        common,
        inputs,
        output,
        indexes,
    })))
}

impl Renumber {
    fn read_indexes(&mut self) -> Result<()> {
        let verbose = &self.common.verbose;
        verbose.line(&[b"Reading index files..."]);
        self.indexes.read_start_ids()?;
        for item_type in TYPES {
            self.indexes.read(item_type)?;
        }
        for (item_type, name) in TYPES
            .into_iter()
            .zip(["Nodes    ", "Ways     ", "Relations"])
        {
            let count = self.indexes.maps.get(item_type).ids.len;
            let line = format!("  {name} index contains {count} items");
            verbose.line(&[line.as_bytes()]);
        }
        Ok(())
    }

    fn copy(&mut self) -> Result<()> {
        let mut reader = Reader::new(self.inputs.file(), EntityBits::ALL)?;
        let mut header = reader.header()?;
        self.output.setup_header(&mut header, None);
        header.options.set(b"xml_josm_upload", b"false");
        header.options.set(b"sorting", b"Type_then_ID");
        let mut writer = self.output.open(header)?;
        let is_shown = self.common.display_progress(&self.inputs.files);
        let mut bar = ProgressBar::new(reader.file_size(), is_shown);
        let mut order = CheckOrder::default();
        while let Some(mut buffer) = reader.read()? {
            bar.update(reader.offset());
            for entity in &mut buffer.entities {
                if let Entity::Object(object) = entity {
                    self.indexes
                        .renumber(object, self.common.types, &mut order)?;
                }
            }
            writer.write(&buffer)?;
        }
        bar.done();
        reader.close()?;
        self.common.verbose.line(&[b"Pass done."]);
        self.common.verbose.line(&[b"Closing output file..."]);
        writer.close()?;
        Ok(())
    }
}

impl Command for Renumber {
    fn common(&self) -> &Common {
        &self.common
    }

    fn show_arguments(&self) {
        let verbose = &self.common.verbose;
        self.inputs.show_single(verbose);
        self.output.show(verbose);
        verbose.line(&[b"  other options:"]);
        verbose.line(&[b"    index directory: ", &self.indexes.directory]);
        let mut line = "    object types that will be renumbered and their start IDs:".to_string();
        for item_type in TYPES {
            if self.common.types.has(bits(item_type)) {
                let start = self.indexes.maps.get(item_type).start;
                line += &format!(" {} ({start})", item_type.name());
            }
        }
        verbose.line(&[line.as_bytes()]);
    }

    fn run(&mut self, _out: &mut dyn Write) -> Result<bool> {
        let has_directory = !self.indexes.directory.is_empty();
        if has_directory {
            self.read_indexes()?;
        }
        let verbose = &self.common.verbose;
        if self.common.types.has(EntityBits::RELATION) {
            verbose.line(&[b"First pass (of two) through input file (reading relations)..."]);
            // Relations can have members that come later in the file.
            let map = self.indexes.maps.get_mut(ItemType::Relation);
            for_each_object(&self.inputs, EntityBits::RELATION, |object| {
                map.map(object.id);
            })?;
            verbose.line(&[b"First pass done."]);
            verbose.line(&[b"Second pass (of two) through input file..."]);
        } else {
            let line = b"Single pass through input file (because relation IDs are not mapped)...";
            verbose.line(&[line]);
        }
        self.copy()?;
        let verbose = &self.common.verbose;
        if has_directory {
            verbose.line(&[b"Writing index files..."]);
            self.indexes.write(self.common.types)?;
        }
        for item_type in TYPES {
            if self.common.types.has(bits(item_type)) {
                let count = self.indexes.maps.get(item_type).ids.len;
                let name = item_type.name();
                let line = format!("Largest (referenced) {name} id: {count}");
                verbose.line(&[line.as_bytes()]);
            }
        }
        self.common.show_memory_used();
        verbose.line(&[b"Done."]);
        Ok(true)
    }
}

#[test]
fn ids_out_of_order() {
    let mut map = IdMap::default();
    let new: Vec<i64> = [10, 20, 15, 30, 15, 10, 20, -1]
        .map(|id| map.map(id))
        .to_vec();
    assert_eq!(new, [1, 2, 3, 4, 3, 1, 2, 5]);
    let mut copy = IdMap::default();
    map.all().for_each(|id| copy.load(id));
    assert_eq!(copy.all().collect::<Vec<_>>(), [10, 20, 15, 30, -1]);
    copy.start = -3;
    let new = [30, 15, 40].map(|id| copy.map(id));
    assert_eq!(new, [-6, -5, -8]);
}

#[test]
fn keys_are_found() {
    let ends = [0, -1, -2, i64::MIN, 1, 2, i64::MAX];
    assert!(ends.is_sorted_by_key(|&id| key(id)));
    assert_eq!(ends.map(|id| key_to_id(key(id))), ends);
    let mut keys = Keys::default();
    let mut all = Vec::new();
    for number in 0..1000u64 {
        // Every third key is there three times, also across blocks.
        let repeat = if number % 3 == 0 { 3 } else { 1 };
        all.extend(std::iter::repeat_n(number.pow(6) * 2, repeat));
    }
    all.push(u64::MAX);
    all.iter().for_each(|&key| keys.push(key));
    assert!(keys.iter().eq(all.iter().copied()));
    for &key in &all {
        assert_eq!(keys.find(key), all.iter().position(|&other| other == key));
        assert_eq!(keys.find(key ^ 1), None);
    }
}
