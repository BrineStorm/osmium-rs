// Ported from command_apply_changes.cpp.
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
//! The command `apply-changes`.

use crate::cmd::{self, Command, Common, Inputs, Output, Setup};
use crate::command_merge_changes::read_objects;
use crate::program_options::{Group, Options, switch, value, values};
use osmium_oxide::file::{File, Format};
use osmium_oxide::header::Header;
use osmium_oxide::location_index::SparseIndex;
use osmium_oxide::object::{Data, Entity, Object, sort_objects, sort_objects_reverse_version};
use osmium_oxide::object_reader::ObjectReader;
use osmium_oxide::pbf_block::{BlockReader, Key, Piece, key_order};
use osmium_oxide::progress_bar::ProgressBar;
use osmium_oxide::reader::Reader;
use osmium_oxide::types::{EntityBits, ItemType};
use osmium_oxide::writer::Writer;
use osmium_oxide::{Error, Result};
use std::cmp::Ordering;
use std::io::Write;

/// Options for PBF files that change what blocks contain.
const CONTENT_OPTIONS: [&str; 4] = [
    "add_metadata",
    "pbf_add_metadata",
    "pbf_dense_nodes",
    "locations_on_ways",
];

struct ApplyChanges {
    common: Common,
    inputs: Inputs,
    output: Output,
    changes: Vec<Vec<u8>>,
    change_format: Vec<u8>,
    with_history: bool,
    redact: bool,
    locations_on_ways: bool,
    copy_blocks: bool,
}

pub fn setup(args: Vec<Vec<u8>>, out: &mut dyn Write) -> Setup {
    let options = Options {
        groups: vec![
            Group {
                caption: "COMMAND OPTIONS",
                options: vec![
                    value("change-file-format", "Format of the change file(s)"),
                    switch("redact", "Redact (patch) OSM files"),
                    switch("with-history,H", "Apply changes to history file"),
                    switch("locations-on-ways", "Expect and update locations on ways"),
                ],
            },
            cmd::common_options(true),
            cmd::input_options("Format of input file"),
            cmd::output_options(),
        ],
        positional: vec![
            value("input-filename", "OSM input file"),
            values("change-filenames", "OSM change input files"),
        ],
        hidden: vec![switch("copy-blocks", "Copy PBF blocks without changes as they are").added()],
    };
    let usage = "[OPTIONS] OSM-FILE OSM-CHANGE-FILE...";
    let parsed = Common::parse("apply-changes", usage, &options, args, out)?;
    let Some((mut common, matches)) = parsed else {
        return Ok(None);
    };
    common.setup_progress(&matches)?;
    let inputs = Inputs::single(&matches)?;
    let mut output = Output::new(&matches)?;
    let changes = matches.values("change-filenames").to_vec();
    if changes.is_empty() {
        return Err(Error::new(
            "Need data file and at least one change file on the command line.",
        ));
    }
    let locations_on_ways = matches.has("locations-on-ways");
    let fail = |text: &str| Err(Error::new(text));
    let mut with_history = matches.has("with-history");
    if with_history {
        if locations_on_ways {
            return fail("Can not use --with-history/-H and --locations-on-ways together.");
        }
        output.file.has_multiple_object_versions = true;
    } else {
        let input_has = inputs.file().has_multiple_object_versions;
        if input_has != output.file.has_multiple_object_versions {
            return fail(
                "Input and output file must both be OSM data files or both OSM history files (force with --with-history).",
            );
        }
        if input_has {
            if locations_on_ways {
                return fail("Can not use --locations-on-ways on history files.");
            }
            with_history = true;
        }
    }
    let redact = matches.has("redact");
    if redact {
        if locations_on_ways {
            return fail("Can not use --redact and --locations-on-ways together.");
        }
        with_history = true;
        output.file.has_multiple_object_versions = true;
    }
    let copy_blocks = matches.has("copy-blocks");
    if copy_blocks {
        if with_history || locations_on_ways {
            return fail(
                "Can not use --copy-blocks with history files, --redact, or --locations-on-ways.",
            );
        }
        if [inputs.file(), &output.file]
            .iter()
            .any(|file| file.format != Format::Pbf)
        {
            return fail("The --copy-blocks option needs PBF files as input and output.");
        }
        // The copied blocks would not follow them.
        for name in CONTENT_OPTIONS {
            if !output.file.options.get(name).is_empty() {
                return Err(Error::new(format!(
                    "Can not use --copy-blocks with the output format option '{name}'."
                )));
            }
        }
    }
    Ok(Some(Box::new(ApplyChanges {
        common,
        inputs,
        output,
        changes,
        change_format: matches
            .value("change-file-format")
            .unwrap_or_default()
            .to_vec(),
        with_history,
        redact,
        locations_on_ways,
        copy_blocks,
    })))
}

/// Calls `write` with the objects of both in order. Of equal objects only the
/// one in `changes` is used.
fn union(
    changes: Vec<Object>,
    input: &mut ObjectReader,
    order: impl Fn(&Object, &Object) -> Ordering,
    mut write: impl FnMut(Object) -> Result<()>,
) -> Result<()> {
    for change in changes {
        while let Some(next) = input.peek()? {
            let order = order(&change, next);
            if order.is_lt() {
                break;
            }
            let next = input.take_next()?;
            if order.is_eq() {
                break;
            }
            if let Some(next) = next {
                write(next)?;
            }
        }
        write(change)?;
    }
    while let Some(next) = input.take_next()? {
        write(next)?;
    }
    Ok(())
}

fn key(object: &Object) -> Key {
    (object.item_type(), object.id)
}

/// Writes only the last version of each object. Objects of different types can
/// have the same id, see https://github.com/osmcode/osmium-tool/issues/318.
struct LastVersions<'a> {
    writer: &'a mut Writer,
    last: Option<Key>,
}

impl LastVersions<'_> {
    fn write(&mut self, object: Object) -> Result<()> {
        let key = Some(key(&object));
        if key == self.last {
            return Ok(());
        }
        self.last = key;
        if !object.visible() {
            return Ok(());
        }
        self.writer.write_entity(Entity::Object(object))
    }
}

/// Copies the blocks of `input` that have no objects of `changes`, which are
/// sorted. The objects are the same as those that `union` gives.
fn copy_blocks(
    changes: Vec<Object>,
    input: &mut BlockReader,
    bar: &mut ProgressBar,
    writer: &mut Writer,
) -> Result<()> {
    let mut out = LastVersions { writer, last: None };
    let mut changes = changes.into_iter().peekable();
    while let Some(piece) = input.read()? {
        bar.update(input.offset());
        let buffers = match piece {
            Piece::Buffer(buffer) => vec![buffer],
            Piece::Block(block) => {
                let first = block.first();
                while let Some(change) =
                    changes.next_if(|change| key_order(&key(change), &first).is_lt())
                {
                    out.write(change)?;
                }
                if out.last != Some(first) {
                    out.writer.write_block(&block)?;
                    out.last = Some(block.last());
                    continue;
                }
                block.read()?
            }
        };
        for entity in buffers.into_iter().flat_map(|buffer| buffer.entities) {
            let Entity::Object(object) = entity else {
                continue;
            };
            while let Some(change) =
                changes.next_if(|change| change.order_reverse_version(&object).is_lt())
            {
                out.write(change)?;
            }
            // Of equal objects only the change is used.
            let is_same = |change: &Object| change.order_reverse_version(&object).is_eq();
            let change = changes.next_if(is_same);
            out.write(change.unwrap_or(object))?;
        }
    }
    bar.done();
    changes.try_for_each(|change| out.write(change))
}

/// Replaces the locations of all nodes that are in the index.
fn update_way(object: &mut Object, index: &SparseIndex) {
    if let Data::Way(nodes) = &mut object.data {
        for node in nodes.iter_mut() {
            let location = index.get(node.id.unsigned_abs());
            if location.is_set() {
                node.location = location;
            }
        }
    }
}

/// The nodes of the changes and the ids of the nodes in their ways.
struct ChangedNodes {
    ids: Vec<u64>,
    locations: SparseIndex,
}

impl ChangedNodes {
    fn new(changes: &[Object]) -> Self {
        let mut ids = Vec::new();
        let mut locations = SparseIndex::default();
        for object in changes {
            match &object.data {
                Data::Node(location) => locations.set(object.id.unsigned_abs(), *location),
                Data::Way(nodes) => ids.extend(nodes.iter().map(|node| node.id.unsigned_abs())),
                Data::Relation(_) => {}
            }
        }
        ids.sort_unstable();
        ids.dedup();
        Self { ids, locations }
    }
}

impl ApplyChanges {
    fn read_changes(&self) -> Result<Vec<Object>> {
        let mut objects = Vec::new();
        for name in &self.changes {
            if name == b"-" && self.change_format.is_empty() {
                return Err(Error::new(
                    "When reading the change file from STDIN you have to use\n\
                     the --change-file-format option to specify the file format.",
                ));
            }
            let file = File::new(name, &self.change_format);
            let mut reader = Reader::new(&file, EntityBits::NWR)?;
            read_objects(&mut reader, &mut objects, |_| {})?;
            reader.close()?;
        }
        Ok(objects)
    }

    fn apply_with_locations(
        &self,
        mut changes: Vec<Object>,
        nodes: ChangedNodes,
        input: &mut ObjectReader,
        writer: &mut Writer,
    ) -> Result<()> {
        let line = |text: String| self.common.verbose.line(&[text.as_bytes()]);
        changes.dedup_by(|a, b| a.id_cmp(b).is_eq());
        let count = changes.len();
        line(format!(
            "There are {count} unique objects in the change files"
        ));
        line("Creating node index...".to_string());
        let ChangedNodes { mut ids, locations } = nodes;
        line(format!("Node index has {} entries", ids.len()));
        line("Creating location index...".to_string());
        let mut index = locations;
        line(format!("Location index has {} entries", index.len()));
        line("Applying changes and writing them to output...".to_string());
        let mut write = |mut object: Object, index: &SparseIndex| {
            update_way(&mut object, index);
            writer.write_entity(Entity::Object(object))
        };
        let mut changes = changes.into_iter().peekable();
        let mut last_type = None;
        while let Some(object) = input.take_next()? {
            let item_type = object.item_type();
            if last_type.is_some_and(|last| item_type < last) {
                return Err(Error::new(
                    "Input data out of order. Need nodes, ways, relations in ID order.",
                ));
            }
            if let Data::Node(location) = object.data {
                let id = object.id.unsigned_abs();
                if ids.binary_search(&id).is_ok() && !index.get(id).is_set() {
                    index.set(id, location);
                }
            } else if item_type == ItemType::Way && last_type == Some(ItemType::Node) {
                index.sort();
                ids.clear();
            }
            last_type = Some(item_type);
            let is_same = |change: &Object| change.id_cmp(&object).is_eq();
            let mut is_changed = changes.peek().is_some_and(is_same);
            while let Some(change) =
                changes.next_if(|change| change.order_reverse_version(&object).is_lt())
            {
                is_changed = is_same(&change);
                if change.visible() {
                    write(change, &index)?;
                }
            }
            if !is_changed {
                write(object, &index)?;
            }
        }
        for change in changes.filter(Object::visible) {
            write(change, &index)?;
        }
        Ok(())
    }

    fn apply(
        &self,
        mut changes: Vec<Object>,
        input: &mut ObjectReader,
        writer: &mut Writer,
    ) -> Result<()> {
        let verbose = &self.common.verbose;
        verbose.line(&[b"Sorting change data..."]);
        let applying = b"Applying changes and writing them to output...";
        if self.with_history {
            sort_objects(&mut changes);
            verbose.line(&[applying]);
            let order = if self.redact {
                Object::order_without_timestamp
            } else {
                Object::order
            };
            return union(changes, input, order, |object| {
                writer.write_entity(Entity::Object(object))
            });
        }
        let nodes = self.locations_on_ways.then(|| ChangedNodes::new(&changes));
        changes.reverse();
        sort_objects_reverse_version(&mut changes);
        if let Some(nodes) = nodes {
            return self.apply_with_locations(changes, nodes, input, writer);
        }
        verbose.line(&[applying]);
        let mut out = LastVersions { writer, last: None };
        union(changes, input, Object::order_reverse_version, |object| {
            out.write(object)
        })
    }

    fn apply_to_blocks(
        &self,
        mut changes: Vec<Object>,
        is_shown: bool,
        mut writer: Writer,
    ) -> Result<()> {
        let verbose = &self.common.verbose;
        verbose.line(&[b"Sorting change data..."]);
        changes.reverse();
        sort_objects_reverse_version(&mut changes);
        let mut keys: Vec<Key> = changes.iter().map(key).collect();
        keys.dedup();
        let has_no_changes = move |first: &Key, last: &Key| {
            let next = keys.partition_point(|key| key_order(key, first).is_lt());
            keys.get(next)
                .is_none_or(|key| key_order(key, last).is_gt())
        };
        let mut input = BlockReader::new(self.inputs.file(), has_no_changes)?;
        let mut bar = ProgressBar::new(input.file_size(), is_shown);
        verbose.line(&[b"Applying changes and writing them to output..."]);
        copy_blocks(changes, &mut input, &mut bar, &mut writer)?;
        writer.close()?;
        input.close()
    }
}

impl Command for ApplyChanges {
    fn common(&self) -> &Common {
        &self.common
    }

    fn show_arguments(&self) {
        let verbose = &self.common.verbose;
        verbose.line(&[b"  input data file name: ", self.inputs.name()]);
        verbose.line(&[b"  input change file names: "]);
        for name in &self.changes {
            verbose.line(&[b"    ", name]);
        }
        verbose.line(&[b"  data file format: ", self.inputs.format()]);
        verbose.line(&[b"  change file format: ", &self.change_format]);
        self.output.show(verbose);
        verbose.line(&[
            b"  reading and writing history file: ",
            cmd::yes_no(self.with_history),
        ]);
        verbose.line(&[
            b"  locations on ways: ",
            cmd::yes_no(self.locations_on_ways),
        ]);
    }

    fn run(&mut self, _out: &mut dyn Write) -> Result<bool> {
        if self.locations_on_ways {
            self.output.file.options.set(b"locations_on_ways", b"true");
        }
        let verbose = &self.common.verbose;
        verbose.line(&[b"Opening output file..."]);
        let mut writer = self.output.open(Header::default())?;
        verbose.line(&[b"Reading change file contents..."]);
        let changes = self.read_changes()?;
        verbose.line(&[b"Opening input file..."]);
        let is_shown = self.common.display_progress(&self.inputs.files);
        let input = match self.copy_blocks {
            true => None,
            false => Some(ObjectReader::new(
                self.inputs.file(),
                EntityBits::NWR,
                is_shown,
            )?),
        };
        let mut header = Header::default();
        self.output.setup_header(&mut header, None);
        header.has_multiple_object_versions = self.with_history;
        writer.set_header(header);
        if let Some(mut input) = input {
            self.apply(changes, &mut input, &mut writer)?;
            writer.close()?;
            input.close()?;
        } else {
            self.apply_to_blocks(changes, is_shown, writer)?;
        }
        self.common.show_memory_used();
        verbose.line(&[b"Done."]);
        Ok(true)
    }
}
