// Ported from command_add_locations_to_ways.cpp.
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
//! The command `add-locations-to-ways`.

use crate::cmd::{self, Command, Common, Inputs, Output, Setup, output_error};
use crate::program_options::{Group, Options, switch, value};
use osmium_oxide::header::Header;
use osmium_oxide::location_index::{LocationIndex, NodeLocationsForWays, TYPES};
use osmium_oxide::object::{Data, Entity, Object};
use osmium_oxide::progress_bar::ProgressBar;
use osmium_oxide::reader::{Reader, ReaderOptions};
use osmium_oxide::types::{EntityBits, ItemType};
use osmium_oxide::writer::Writer;
use osmium_oxide::{Error, Result};
use std::io::Write;

struct AddLocationsToWays {
    common: Common,
    inputs: Inputs,
    output: Output,
    index_type: Vec<u8>,
    index_type_negative: Vec<u8>,
    keep_untagged_nodes: bool,
    keep_member_nodes: bool,
    ignore_missing_nodes: bool,
    /// Sorted.
    member_nodes: Vec<u64>,
}

pub fn check_index_type(name: &[u8]) -> Result<Vec<u8>> {
    let mut parts = name.split(|&c| c == b',');
    let start = parts.next().unwrap_or_default();
    if TYPES.iter().any(|known| known.as_bytes() == start) {
        return Ok(name.to_vec());
    }
    Err(Error::parts(&[
        b"Unknown index type '",
        name,
        b"'. Use --show-index-types or -I to get a list.",
    ]))
}

pub fn show_index_types(out: &mut dyn Write) -> Result<()> {
    for name in TYPES {
        writeln!(out, "{name}").map_err(output_error)?;
    }
    Ok(())
}

pub fn setup(args: Vec<Vec<u8>>, out: &mut dyn Write) -> Setup {
    let options = Options {
        groups: vec![
            Group {
                caption: "COMMAND OPTIONS",
                options: vec![
                    value("index-type,i", "Index type for positive IDs").with_default("flex_mem"),
                    value("index-type-neg", "Index type for negative IDs").with_default("flex_mem"),
                    switch("show-index-types,I", "Show available index types"),
                    switch("keep-member-nodes", "Keep node members of relations"),
                    switch("keep-untagged-nodes,n", "Keep untagged nodes"),
                    switch("ignore-missing-nodes", "Ignore missing nodes"),
                ],
            },
            cmd::common_options(true),
            cmd::input_options("Format of input files"),
            cmd::output_options(),
        ],
        positional: vec![cmd::multiple_inputs()],
        hidden: Vec::new(),
    };
    let matches = options.parse(args)?;
    if matches.has("show-index-types") {
        show_index_types(out)?;
        return Ok(None);
    }
    let index_type = |name| check_index_type(matches.value(name).unwrap_or(b"flex_mem"));
    let (positive, negative) = (index_type("index-type")?, index_type("index-type-neg")?);
    let usage = "[OPTIONS] OSM-FILE...";
    let parsed = Common::with_matches("add-locations-to-ways", usage, &options, matches, out)?;
    let Some((mut common, matches)) = parsed else {
        return Ok(None);
    };
    common.setup_progress(&matches)?;
    let inputs = Inputs::multiple(&matches)?;
    let output = Output::new(&matches)?;
    let keep_untagged_nodes = matches.has("keep-untagged-nodes");
    let mut keep_member_nodes = matches.has("keep-member-nodes");
    if keep_untagged_nodes && keep_member_nodes {
        warn!(
            "Warning! Option --keep-member-nodes is unnecessary when --keep-untagged-nodes is set."
        );
        keep_member_nodes = false;
    }
    Ok(Some(Box::new(AddLocationsToWays {
        common,
        inputs,
        output,
        index_type: positive,
        index_type_negative: negative,
        keep_untagged_nodes,
        keep_member_nodes,
        ignore_missing_nodes: matches.has("ignore-missing-nodes"),
        member_nodes: Vec::new(),
    })))
}

impl AddLocationsToWays {
    fn is_wanted(&self, object: &Object) -> bool {
        let is_member = || {
            let id = object.id.unsigned_abs();
            self.member_nodes.binary_search(&id).is_ok()
        };
        object.item_type() != ItemType::Node || !object.tags.is_empty() || is_member()
    }

    fn copy(
        &self,
        bar: &mut ProgressBar,
        reader: &mut Reader,
        writer: &mut Writer,
        locations: &mut NodeLocationsForWays,
    ) -> Result<()> {
        while let Some(mut buffer) = reader.read()? {
            bar.update(reader.offset());
            for entity in &mut buffer.entities {
                if let Entity::Object(object) = entity {
                    locations.apply(object)?;
                }
            }
            if self.keep_untagged_nodes {
                writer.write(&buffer)?;
                continue;
            }
            for entity in buffer.entities {
                if !matches!(&entity, Entity::Object(object) if !self.is_wanted(object)) {
                    writer.write_entity(entity)?;
                }
            }
        }
        Ok(())
    }

    fn find_member_nodes(&mut self) -> Result<()> {
        let verbose = &self.common.verbose;
        verbose.line(&[b"Getting all nodes referenced from relations..."]);
        let mut ids = Vec::new();
        for file in &self.inputs.files {
            let mut reader =
                Reader::new(file, ReaderOptions::without_metadata(EntityBits::RELATION))?;
            while let Some(buffer) = reader.read()? {
                for entity in &buffer.entities {
                    if let Entity::Object(object) = entity
                        && let Data::Relation(members) = &object.data
                    {
                        let nodes = members.iter().filter(|m| m.item_type == ItemType::Node);
                        ids.extend(nodes.map(|member| member.id.unsigned_abs()));
                    }
                }
            }
        }
        ids.sort_unstable();
        ids.dedup();
        let count = ids.len();
        let line = format!("Found {count} nodes referenced from relations.");
        verbose.line(&[line.as_bytes()]);
        self.member_nodes = ids;
        Ok(())
    }

    fn copy_all(&self, mut writer: Writer, locations: &mut NodeLocationsForWays) -> Result<()> {
        let verbose = &self.common.verbose;
        let files = &self.inputs.files;
        let is_shown = self.common.display_progress(files);
        let report = |name: &[u8]| verbose.line(&[b"Copying input file '", name, b"'..."]);
        if let [file] = files.as_slice() {
            report(&file.filename);
            let mut reader = Reader::new(file, EntityBits::ALL)?;
            let mut header = reader.header()?;
            self.output.setup_header(&mut header, None);
            writer.set_header(header);
            let mut bar = ProgressBar::new(reader.file_size(), is_shown);
            self.copy(&mut bar, &mut reader, &mut writer, locations)?;
            bar.done();
            writer.close()?;
            return reader.close();
        }
        let mut header = Header::default();
        self.output.setup_header(&mut header, None);
        writer.set_header(header);
        let mut bar = ProgressBar::new(self.inputs.size()?, is_shown);
        for file in files {
            bar.remove();
            report(&file.filename);
            let mut reader = Reader::new(file, EntityBits::ALL)?;
            self.copy(&mut bar, &mut reader, &mut writer, locations)?;
            bar.file_done(reader.file_size());
            reader.close()?;
        }
        bar.done();
        writer.close()?;
        Ok(())
    }
}

impl Command for AddLocationsToWays {
    fn common(&self) -> &Common {
        &self.common
    }

    fn show_arguments(&self) {
        let verbose = &self.common.verbose;
        self.inputs.show_multiple(verbose);
        self.output.show(verbose);
        verbose.line(&[b"  other options:"]);
        verbose.line(&[b"    index type (for positive ids): ", &self.index_type]);
        verbose.line(&[
            b"    index type (for negative ids): ",
            &self.index_type_negative,
        ]);
        verbose.line(&[
            b"    keep untagged nodes: ",
            cmd::yes_no(self.keep_untagged_nodes),
        ]);
        verbose.line(&[
            b"    keep nodes that are relation members: ",
            cmd::yes_no(self.keep_member_nodes),
        ]);
        verbose.line(&[]);
    }

    fn run(&mut self, _out: &mut dyn Write) -> Result<bool> {
        self.output.file.options.set(b"locations_on_ways", b"true");
        let writer = self.output.open(Header::default())?;
        if self.keep_member_nodes {
            self.find_member_nodes()?;
        }
        let positive = LocationIndex::new(&self.index_type)?;
        let negative = LocationIndex::new(&self.index_type_negative)?;
        let mut locations =
            NodeLocationsForWays::new(positive, negative, self.ignore_missing_nodes);
        self.copy_all(writer, &mut locations)?;
        let NodeLocationsForWays {
            positive, negative, ..
        } = locations;
        let memory = positive
            .used_memory()
            .saturating_add(negative.used_memory())
            / (1024 * 1024);
        positive.finish()?;
        negative.finish()?;
        let line = format!(
            "About {memory} MBytes used for node location index (in main memory or on disk)."
        );
        self.common.verbose.line(&[line.as_bytes()]);
        self.common.show_memory_used();
        self.common.verbose.line(&[b"Done."]);
        Ok(true)
    }
}
