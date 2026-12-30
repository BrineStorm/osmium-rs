// Ported from command_merge_changes.cpp.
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
//! The command `merge-changes`.

use crate::cmd::{self, Command, Common, Inputs, Output, Setup};
use crate::program_options::{Group, Options, switch};
use osmium_oxide::Result;
use osmium_oxide::header::Header;
use osmium_oxide::object::{Entity, Object, sort_objects, sort_objects_reverse_version};
use osmium_oxide::progress_bar::ProgressBar;
use osmium_oxide::reader::Reader;
use osmium_oxide::types::EntityBits;
use std::io::Write;

struct MergeChanges {
    common: Common,
    inputs: Inputs,
    output: Output,
    simplify: bool,
}

pub fn setup(args: Vec<Vec<u8>>, out: &mut dyn Write) -> Setup {
    let options = Options {
        groups: vec![
            Group {
                caption: "COMMAND OPTIONS",
                options: vec![switch("simplify,s", "Simplify change")],
            },
            cmd::common_options(true),
            cmd::input_options("Format of input files"),
            cmd::output_options(),
        ],
        positional: vec![cmd::multiple_inputs()],
        hidden: Vec::new(),
    };
    let usage = "[OPTIONS] OSM-CHANGE-FILE...";
    let parsed = Common::parse("merge-changes", usage, &options, args, out)?;
    let Some((mut common, matches)) = parsed else {
        return Ok(None);
    };
    common.setup_progress(&matches)?;
    Ok(Some(Box::new(MergeChanges {
        common,
        inputs: Inputs::multiple(&matches)?,
        output: Output::new(&matches)?,
        simplify: matches.has("simplify"),
    })))
}

/// Adds all objects of a file to the list.
pub fn read_objects(
    reader: &mut Reader,
    objects: &mut Vec<Object>,
    mut progress: impl FnMut(&Reader),
) -> Result<()> {
    while let Some(buffer) = reader.read()? {
        progress(reader);
        for entity in buffer.entities {
            if let Entity::Object(object) = entity {
                objects.push(object);
            }
        }
    }
    Ok(())
}

impl Command for MergeChanges {
    fn common(&self) -> &Common {
        &self.common
    }

    fn show_arguments(&self) {
        self.inputs.show_multiple(&self.common.verbose);
        self.output.show(&self.common.verbose);
    }

    fn run(&mut self, _out: &mut dyn Write) -> Result<bool> {
        let verbose = &self.common.verbose;
        verbose.line(&[b"Opening output file..."]);
        let mut header = Header::default();
        self.output.setup_header(&mut header, None);
        let mut writer = self.output.open(header)?;
        verbose.line(&[b"Reading change file contents..."]);
        let is_shown = self.common.display_progress(&self.inputs.files);
        let mut bar = ProgressBar::new(self.inputs.size()?, is_shown);
        let mut objects = Vec::new();
        for file in &self.inputs.files {
            let mut reader = Reader::new(file, EntityBits::NWR)?;
            read_objects(&mut reader, &mut objects, |r| bar.update(r.offset()))?;
            bar.file_done(reader.file_size());
            reader.close()?;
        }
        bar.done();
        verbose.line(&[b"Sorting change data..."]);
        if self.simplify {
            objects.reverse();
            sort_objects_reverse_version(&mut objects);
            verbose.line(&[b"Writing last version of each object to output..."]);
            objects.dedup_by(|a, b| a.id_cmp(b).is_eq());
        } else {
            sort_objects(&mut objects);
            verbose.line(&[b"Writing all objects to output..."]);
        }
        for object in objects {
            writer.write_entity(Entity::Object(object))?;
        }
        verbose.line(&[b"Closing output file..."]);
        writer.close()?;
        self.common.show_memory_used();
        verbose.line(&[b"Done."]);
        Ok(true)
    }
}
