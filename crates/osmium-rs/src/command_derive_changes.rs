// Ported from command_derive_changes.cpp.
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
//! The command `derive-changes`.

use crate::cmd::{self, Command, Common, Inputs, Output, Setup};
use crate::program_options::{Group, Options, switch};
use crate::util;
use osmium_oxide::Result;
use osmium_oxide::file::Format;
use osmium_oxide::header::Header;
use osmium_oxide::object::{Data, Entity, Object};
use osmium_oxide::object_reader::ObjectReader;
use osmium_oxide::types::EntityBits;
use osmium_oxide::writer::Writer;
use std::cmp::Ordering;
use std::io::Write;

struct DeriveChanges {
    common: Common,
    inputs: Inputs,
    output: Output,
    increment_version: bool,
    keep_details: bool,
    update_timestamp: bool,
}

pub fn setup(args: Vec<Vec<u8>>, out: &mut dyn Write) -> Setup {
    let options = Options {
        groups: vec![
            Group {
                caption: "COMMAND OPTIONS",
                options: vec![
                    switch("increment-version", "Increment version of deleted objects"),
                    switch(
                        "keep-details",
                        "Keep tags (and nodes of ways, members of relations) of deleted objects",
                    ),
                    switch(
                        "update-timestamp",
                        "Set timestamp of deleted objects to current time",
                    ),
                ],
            },
            cmd::common_options(true),
            cmd::input_options("Format of input files"),
            cmd::output_options(),
        ],
        positional: vec![cmd::multiple_inputs()],
        hidden: Vec::new(),
    };
    let usage = "[OPTIONS] OSM-FILE1 OSM-FILE2";
    let parsed = Common::parse("derive-changes", usage, &options, args, out)?;
    let Some((mut common, matches)) = parsed else {
        return Ok(None);
    };
    common.setup_progress(&matches)?;
    let inputs = Inputs::multiple(&matches)?;
    let output = Output::new(&matches)?;
    inputs.pair()?;
    Ok(Some(Box::new(DeriveChanges {
        common,
        inputs,
        output,
        increment_version: matches.has("increment-version"),
        keep_details: matches.has("keep-details"),
        update_timestamp: matches.has("update-timestamp"),
    })))
}

impl DeriveChanges {
    fn write_deleted(&self, writer: &mut Writer, mut object: Object) -> Result<()> {
        if self.increment_version {
            object.set_version(object.version().wrapping_add(1));
        }
        if self.update_timestamp {
            object.timestamp = util::now();
        }
        if !self.keep_details {
            let data = match object.data {
                Data::Node(_) => Data::Node(Default::default()),
                Data::Way(_) => Data::Way(Box::default()),
                Data::Relation(_) => Data::Relation(Box::default()),
            };
            let mut bare = Object::new(data);
            bare.id = object.id;
            bare.set_version(object.version());
            bare.timestamp = object.timestamp;
            object = bare;
        }
        object.set_deleted(true);
        writer.write_entity(Entity::Object(object))
    }
}

impl Command for DeriveChanges {
    fn common(&self) -> &Common {
        &self.common
    }

    fn show_arguments(&self) {
        let verbose = &self.common.verbose;
        self.inputs.show_multiple(verbose);
        self.output.show(verbose);
        verbose.line(&[b"  other options:"]);
        verbose.line(&[b"    on deleted objects:"]);
        let line = |name: &[u8], choice| verbose.line(&[name, cmd::yes_no(choice)]);
        line(b"      increment version: ", self.increment_version);
        line(b"      keep details: ", self.keep_details);
        line(b"      update timestamp: ", self.update_timestamp);
    }

    fn run(&mut self, _out: &mut dyn Write) -> Result<bool> {
        let verbose = &self.common.verbose;
        verbose.line(&[b"Opening output file..."]);
        let file = &self.output.file;
        if file.format != Format::Xml || !file.options.is_true("xml_change_format") {
            warn!(
                "WARNING: Output format chosen is not the XML change format. \
                 Use .osc(.gz|bz2) as suffix or -f option."
            );
        }
        let mut writer = self.output.open(Header::default())?;
        verbose.line(&[b"Opening input files..."]);
        let (first, second) = self.inputs.pair()?;
        let is_shown = self.common.display_progress(&self.inputs.files);
        let mut lefts = ObjectReader::new(first, EntityBits::NWR, false)?;
        let mut rights = ObjectReader::new(second, EntityBits::NWR, is_shown)?;
        lefts.peek()?;
        rights.peek()?;
        let mut header = Header::default();
        self.output.setup_header(&mut header, None);
        writer.set_header(header);
        rights.progress_bar().remove();
        verbose.line(&[b"Deriving changes..."]);
        while let Some(order) = lefts.compare(&mut rights)? {
            match order {
                Ordering::Less => {
                    let next = rights.peek()?.map(|object| object.id);
                    // With the same id there is a newer version.
                    if let Some(left) = lefts.take_next()?
                        && next != Some(left.id)
                    {
                        self.write_deleted(&mut writer, left)?;
                    }
                }
                Ordering::Greater => {
                    if let Some(right) = rights.take_next()? {
                        writer.write_entity(Entity::Object(right))?;
                    }
                }
                Ordering::Equal => {
                    lefts.take_next()?;
                    rights.take_next()?;
                }
            }
        }
        writer.close()?;
        rights.close()?;
        lefts.close()?;
        self.common.show_memory_used();
        verbose.line(&[b"Done."]);
        Ok(true)
    }
}
