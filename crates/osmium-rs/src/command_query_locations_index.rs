// Ported from command_query_locations_index.cpp.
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
//! The command `query-locations-index`.

use crate::cmd::{self, Command, Common, Output, Setup, output_error};
use crate::command_create_locations_index::{index_file, open_error};
use crate::id_file::parse_id;
use crate::program_options::{Group, Options, switch, value};
use osmium_oxide::buffer::Buffer;
use osmium_oxide::file::{File, path};
use osmium_oxide::header::Header;
use osmium_oxide::location_index::DenseFile;
use osmium_oxide::object::{Data, Entity, Object};
use osmium_oxide::types::{EntityBits, ItemType};
use osmium_oxide::{Error, Result};
use std::io::Write;

const BUFFER_SIZE: usize = 11 * 1024 * 1024;
const FULL_SIZE: usize = 10 * 1024 * 1024;

struct QueryLocationsIndex {
    common: Common,
    output: Output,
    index_file: Vec<u8>,
    /// `None` for all nodes.
    id: Option<i64>,
}

pub fn setup(args: Vec<Vec<u8>>, out: &mut dyn Write) -> Setup {
    let options = Options {
        groups: vec![
            Group {
                caption: "COMMAND OPTIONS",
                options: vec![
                    value("index-file,i", "Index file name (required)"),
                    switch("dump", "Dump all locations to STDOUT"),
                ],
            },
            cmd::common_options(false),
            cmd::output_options(),
        ],
        positional: vec![value("node-id", "Node ID")],
        hidden: Vec::new(),
    };
    let usage = "-i INDEX-FILE [OPTIONS] NODE-ID";
    let parsed = Common::parse("query-locations-index", usage, &options, args, out)?;
    let Some((common, matches)) = parsed else {
        return Ok(None);
    };
    let mut output = Output::without_check(&matches);
    let index_file = index_file(&matches)?;
    let dump = matches.has("dump");
    if dump {
        if matches!(output.name(), b"" | b"-") && output.format.is_empty() {
            output.format = b"opl,add_metadata=none".to_vec();
        }
        output.file = File::new(output.name(), &output.format);
        if output.format.is_empty() {
            output.file.options.set(b"add_metadata", b"none");
        }
        output.file.check()?;
    }
    let id = match matches.value("node-id") {
        Some(_) if dump => {
            return Err(Error::new("Either use --dump or use node ID, not both."));
        }
        Some(text) => Some(parse_id(text, EntityBits::NODE, ItemType::Node)?.1),
        None if dump => None,
        None => return Err(Error::new("Missing node ID on command line.")),
    };
    Ok(Some(Box::new(QueryLocationsIndex {
        common,
        output,
        index_file,
        id,
    })))
}

impl QueryLocationsIndex {
    fn dump(&self, index: &mut DenseFile) -> Result<()> {
        let verbose = &self.common.verbose;
        verbose.line(&[b"Opening output file..."]);
        let mut header = Header::default();
        self.output.setup_header(&mut header, None);
        let mut writer = self.output.open(header)?;
        verbose.line(&[b"Dumping index as OSM file..."]);
        let mut buffer = Buffer::new(BUFFER_SIZE);
        for id in 0..index.size() {
            let location = index.get(id)?;
            if !location.valid() {
                continue;
            }
            let mut object = Object::new(Data::Node(location));
            object.id = id as i64;
            if let Some(full) = buffer.push(Entity::Object(object)) {
                writer.write(&full)?;
            }
            if buffer.size > FULL_SIZE {
                writer.write(&buffer.take())?;
            }
        }
        if !buffer.is_empty() {
            writer.write(&buffer)?;
        }
        writer.close()?;
        Ok(())
    }
}

impl Command for QueryLocationsIndex {
    fn common(&self) -> &Common {
        &self.common
    }

    fn show_arguments(&self) {
        let verbose = &self.common.verbose;
        self.output.show(verbose);
        verbose.line(&[b"  other options:"]);
        verbose.line(&[b"    index file: ", &self.index_file]);
    }

    fn run(&mut self, out: &mut dyn Write) -> Result<bool> {
        let file = std::fs::File::open(path(&self.index_file));
        let file = file.map_err(|e| open_error(&self.index_file, &e))?;
        let mut index = DenseFile::new(file, &path(&self.index_file))?;
        if let Some(id) = self.id {
            let verbose = &self.common.verbose;
            verbose.line(&[b"Looking up location in index..."]);
            // Negative ids are never found.
            let location = index.find(id as u64)?;
            let mut text = b"(undefined,undefined)".to_vec();
            if location.is_set() {
                text = b"(".to_vec();
                location.append(&mut text, b',')?;
                text.push(b')');
            }
            text.push(b'\n');
            out.write_all(&text).map_err(output_error)?;
        } else {
            self.dump(&mut index)?;
        }
        self.common.verbose.line(&[b"Done."]);
        Ok(true)
    }
}
