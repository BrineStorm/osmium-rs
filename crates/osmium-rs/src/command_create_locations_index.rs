// Ported from command_create_locations_index.cpp.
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
//! The command `create-locations-index`.

use crate::cmd::{self, Command, Common, Inputs, Setup};
use crate::program_options::{Group, Matches, Options, switch, value};
use crate::util;
use osmium_oxide::file::path;
use osmium_oxide::location_index::DenseFile;
use osmium_oxide::object::{Data, Entity};
use osmium_oxide::progress_bar::ProgressBar;
use osmium_oxide::reader::Reader;
use osmium_oxide::types::EntityBits;
use osmium_oxide::{Error, Result};
use std::fs::OpenOptions;
use std::io::{ErrorKind, Write};

struct CreateLocationsIndex {
    common: Common,
    inputs: Inputs,
    index_file: Vec<u8>,
    update: bool,
}

pub fn index_file(matches: &Matches) -> Result<Vec<u8>> {
    let name = matches.value("index-file");
    let name = name.ok_or_else(|| Error::new("Missing --index-file,-i option."))?;
    Ok(name.to_vec())
}

pub fn open_error(name: &[u8], error: &std::io::Error) -> Error {
    let what = [b"Can not open index file '", name, b"'"].concat();
    Error::system(what, error)
}

pub fn setup(args: Vec<Vec<u8>>, out: &mut dyn Write) -> Setup {
    let options = Options {
        groups: vec![
            Group {
                caption: "COMMAND OPTIONS",
                options: vec![
                    value("index-file,i", "Index file name (required)"),
                    switch("update,u", "Update existing index file"),
                ],
            },
            cmd::common_options(true),
            cmd::input_options("Format of input file"),
        ],
        positional: vec![cmd::single_input()],
        hidden: Vec::new(),
    };
    let usage = "-i INDEX-FILE [OPTIONS] OSM-FILE";
    let parsed = Common::parse("create-locations-index", usage, &options, args, out)?;
    let Some((mut common, matches)) = parsed else {
        return Ok(None);
    };
    common.setup_progress(&matches)?;
    let inputs = Inputs::single(&matches)?;
    let index_file = index_file(&matches)?;
    if matches.has("update") {
        util::check_outputs([&index_file[..]], matches.values("input-filename"))?;
    }
    Ok(Some(Box::new(CreateLocationsIndex {
        common,
        inputs,
        index_file,
        update: matches.has("update"),
    })))
}

impl CreateLocationsIndex {
    fn open(&self) -> Result<DenseFile> {
        let mut options = OpenOptions::new();
        options.read(true).write(true);
        if self.update {
            options.create(true).truncate(false);
        } else {
            options.create_new(true);
        }
        let file = options.open(path(&self.index_file)).map_err(|e| {
            if e.kind() == ErrorKind::AlreadyExists {
                return Error::new("Index file exists and you haven't specified --update/-u.");
            }
            open_error(&self.index_file, &e)
        })?;
        DenseFile::new(file, &path(&self.index_file))
    }
}

impl Command for CreateLocationsIndex {
    fn common(&self) -> &Common {
        &self.common
    }

    fn show_arguments(&self) {
        let verbose = &self.common.verbose;
        self.inputs.show_single(verbose);
        verbose.line(&[b"  other options:"]);
        verbose.line(&[b"    index file: ", &self.index_file]);
        verbose.line(&[
            b"    allow update of existing index file: ",
            cmd::yes_no(self.update),
        ]);
    }

    fn run(&mut self, _out: &mut dyn Write) -> Result<bool> {
        let mut index = self.open()?;
        let verbose = &self.common.verbose;
        let file = self.inputs.file();
        verbose.line(&[b"Reading input file '", &file.filename, b"'"]);
        let mut reader = Reader::new(file, EntityBits::NODE)?;
        let is_shown = self.common.display_progress(&self.inputs.files);
        let mut bar = ProgressBar::new(reader.file_size(), is_shown);
        while let Some(buffer) = reader.read()? {
            bar.update(reader.offset());
            for entity in &buffer.entities {
                if let Entity::Object(object) = entity
                    && let Data::Node(location) = object.data
                {
                    index.set(object.id.unsigned_abs(), location)?;
                }
            }
        }
        bar.done();
        reader.close()?;
        let size = index.used_memory() >> 30;
        index.finish()?;
        let line = format!("About {size} GBytes used for node location index on disk.");
        verbose.line(&[line.as_bytes()]);
        verbose.line(&[b"Done."]);
        Ok(true)
    }
}
