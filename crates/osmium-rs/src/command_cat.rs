// Ported from command_cat.cpp.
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
//! The command `cat`.

use crate::cmd::{self, Command, Common, Inputs, Output, Setup};
use crate::option_clean::OptionClean;
use crate::program_options::{Group, Options, switch, values};
use osmium_oxide::Result;
use osmium_oxide::buffer::Buffer;
use osmium_oxide::header::Header;
use osmium_oxide::progress_bar::ProgressBar;
use osmium_oxide::reader::Reader;
use osmium_oxide::writer::Writer;
use std::io::Write;

struct Cat {
    common: Common,
    inputs: Inputs,
    output: Output,
    clean: OptionClean,
    buffer_data: bool,
}

pub fn setup(args: Vec<Vec<u8>>, out: &mut dyn Write) -> Setup {
    let options = Options {
        groups: vec![
            Group {
                caption: "COMMAND OPTIONS",
                options: vec![
                    values(
                        "object-type,t",
                        "Read only objects of given type (node, way, relation, changeset)",
                    ),
                    values(
                        "clean,c",
                        "Clean attribute (version, changeset, timestamp, uid, user)",
                    ),
                    switch(
                        "buffer-data",
                        "Buffer all data in memory before writing it out",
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
    let parsed = Common::parse("cat", "[OPTIONS] OSM-FILE...", &options, args, out)?;
    let Some((mut common, matches)) = parsed else {
        return Ok(None);
    };
    common.setup_progress(&matches)?;
    common.setup_object_types(&matches)?;
    Ok(Some(Box::new(Cat {
        common,
        inputs: Inputs::multiple(&matches)?,
        output: Output::new(&matches)?,
        clean: OptionClean::new(&matches)?,
        buffer_data: matches.has("buffer-data"),
    })))
}

/// Where the data goes, to the file or first into memory.
enum Target<'a> {
    Writer(&'a mut Writer),
    Memory(&'a mut Vec<Buffer>),
}

impl Cat {
    fn copy(&self, bar: &mut ProgressBar, reader: &mut Reader, target: &mut Target) -> Result<()> {
        while let Some(mut buffer) = reader.read()? {
            bar.update(reader.offset());
            self.clean.apply(&mut buffer);
            match target {
                Target::Writer(writer) => writer.write(&buffer)?,
                Target::Memory(buffers) => buffers.push(buffer),
            }
        }
        Ok(())
    }

    fn write_buffers(&self, buffers: Vec<Buffer>, writer: &mut Writer) -> Result<()> {
        self.common.verbose.line(&[b"All data read."]);
        self.common.show_memory_used();
        self.common.verbose.line(&[b"Writing data..."]);
        let size = buffers.iter().map(|buffer| buffer.size as u64).sum();
        let mut bar = ProgressBar::new(size, self.common.display_progress(&self.inputs.files));
        let mut done = 0;
        for buffer in buffers {
            done += buffer.size as u64;
            writer.write(&buffer)?;
            bar.update(done);
        }
        Ok(())
    }

    fn read_all(&self, mut first: Option<Reader>, target: &mut Target) -> Result<()> {
        let files = &self.inputs.files;
        let mut size = 0;
        match &first {
            Some(reader) => size = reader.file_size(),
            None => {
                for file in files {
                    size += file.size()?;
                }
            }
        }
        let mut bar = ProgressBar::new(size, self.common.display_progress(files));
        for file in files {
            let mut reader = match first.take() {
                Some(reader) => reader,
                None => {
                    bar.remove();
                    let reader = Reader::new(file, self.common.types)?;
                    Inputs::report(&self.common.verbose, file, &reader);
                    reader
                }
            };
            self.copy(&mut bar, &mut reader, target)?;
            bar.file_done(reader.file_size());
            reader.close()?;
        }
        bar.done();
        Ok(())
    }
}

impl Command for Cat {
    fn common(&self) -> &Common {
        &self.common
    }

    fn show_arguments(&self) {
        let verbose = &self.common.verbose;
        self.inputs.show_multiple(verbose);
        self.output.show(verbose);
        verbose.line(&[b"  other options:"]);
        self.common.show_object_types();
        let clean = self.clean.to_string();
        verbose.line(&[b"    attributes to clean: ", clean.as_bytes()]);
    }

    fn run(&mut self, _out: &mut dyn Write) -> Result<bool> {
        let verbose = &self.common.verbose;
        let mut first = None;
        let mut header = Header::default();
        if let [file] = self.inputs.files.as_slice() {
            // The header of a single file is copied.
            let mut reader = Reader::new(file, self.common.types)?;
            let input_header = reader.header()?;
            Inputs::report(verbose, file, &reader);
            header = input_header;
            first = Some(reader);
        }
        self.output.setup_header(&mut header, None);
        let mut writer = self.output.open(header)?;
        if self.buffer_data {
            let mut buffers = Vec::new();
            self.read_all(first, &mut Target::Memory(&mut buffers))?;
            self.write_buffers(buffers, &mut writer)?;
        } else {
            self.read_all(first, &mut Target::Writer(&mut writer))?;
        }
        let written = writer.close()?;
        if written > 0 {
            verbose.line(&[format!("Wrote {written} bytes.").as_bytes()]);
        }
        self.common.show_memory_used();
        verbose.line(&[b"Done."]);
        Ok(true)
    }
}
