// Ported from command_sort.cpp.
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
//! The command `sort`.

use crate::cmd::{self, Command, Common, Inputs, Output, Setup};
use crate::command_fileinfo::gbytes;
use crate::program_options::{Options, value};
use osmium_oxide::bounds::Bounds;
use osmium_oxide::header::Header;
use osmium_oxide::object::{Entity, Object, sort_objects};
use osmium_oxide::progress_bar::ProgressBar;
use osmium_oxide::reader::Reader;
use osmium_oxide::types::EntityBits;
use osmium_oxide::writer::Writer;
use osmium_oxide::{Error, Result};
use std::io::Write;

struct Sort {
    common: Common,
    inputs: Inputs,
    output: Output,
    /// Reads the files once for every type of objects.
    multipass: bool,
}

pub fn setup(args: Vec<Vec<u8>>, out: &mut dyn Write) -> Setup {
    let options = Options {
        groups: vec![
            cmd::common_options(true),
            cmd::input_options("Format of input files"),
            cmd::output_options(),
        ],
        positional: vec![cmd::multiple_inputs()],
        hidden: vec![value("strategy,s", "Strategy (default: simple)")],
    };
    let parsed = Common::parse("sort", "[OPTIONS] OSM-FILE...", &options, args, out)?;
    let Some((mut common, matches)) = parsed else {
        return Ok(None);
    };
    common.setup_progress(&matches)?;
    let inputs = Inputs::multiple(&matches)?;
    let output = Output::new(&matches)?;
    let multipass = match matches.value("strategy") {
        None | Some(b"simple") => false,
        Some(b"multipass") => true,
        Some(name) => return Err(Error::parts(&[b"Unknown strategy: ", name])),
    };
    if multipass && inputs.has_stdin() {
        return Err(Error::new(
            "Can not read from STDIN when using multipass strategy",
        ));
    }
    Ok(Some(Box::new(Sort {
        common,
        inputs,
        output,
        multipass,
    })))
}

const READING: &[u8] = b"Reading contents of input files...";

/// The number and the sizes of the buffers.
#[derive(Default)]
struct Statistics {
    count: u64,
    size: u64,
    capacity: u64,
}

impl Sort {
    /// Reads all objects of the types from all files.
    fn read(
        &self,
        types: EntityBits,
        bounds: &mut Bounds,
        bar: &mut ProgressBar,
    ) -> Result<(Vec<Object>, Statistics)> {
        let mut objects = Vec::new();
        let mut statistics = Statistics::default();
        for file in &self.inputs.files {
            let mut reader = Reader::new(file, types)?;
            extend(bounds, &reader.header()?);
            while let Some(buffer) = reader.read()? {
                statistics.count += 1;
                statistics.size += buffer.size as u64;
                statistics.capacity += buffer.capacity as u64;
                bar.update(reader.offset());
                for entity in buffer.entities {
                    if let Entity::Object(object) = entity {
                        objects.push(object);
                    }
                }
            }
            bar.file_done(reader.file_size());
            reader.close()?;
        }
        Ok((objects, statistics))
    }

    fn show(&self, statistics: &Statistics) {
        let (size, capacity) = (statistics.size, statistics.capacity);
        let line = |text: String| self.common.verbose.line(&[text.as_bytes()]);
        line(format!("Number of buffers: {}", statistics.count));
        line(format!("Sum of buffer sizes: {size} ({} GB)", gbytes(size)));
        if capacity == 0 {
            line("Sum of buffer capacities: 0 (0 GB)".to_string());
            return;
        }
        let full = (100.0 * size as f64 / capacity as f64).round();
        line(format!(
            "Sum of buffer capacities: {capacity} ({} GB, {full}% full)",
            gbytes(capacity)
        ));
    }

    fn write(&self, mut objects: Vec<Object>, writer: &mut Writer) -> Result<()> {
        self.common.verbose.line(&[b"Sorting data..."]);
        sort_objects(&mut objects);
        self.common.verbose.line(&[b"Writing out sorted data..."]);
        for object in objects {
            writer.write_entity(Entity::Object(object))?;
        }
        Ok(())
    }

    fn set_header(&self, bounds: Bounds, writer: &mut Writer) {
        self.common.verbose.line(&[b"Opening output file..."]);
        let mut header = Header::default();
        self.output.setup_header(&mut header, None);
        if !self.multipass {
            header.options.set(b"sorting", b"Type_then_ID");
        }
        if bounds.is_set() {
            header.boxes.push(bounds);
        }
        writer.set_header(header);
    }

    fn progress_bar(&self, passes: u64) -> Result<ProgressBar> {
        let is_shown = self.common.display_progress(&self.inputs.files);
        Ok(ProgressBar::new(self.inputs.size()? * passes, is_shown))
    }

    fn simple(&self, writer: &mut Writer) -> Result<()> {
        self.common.verbose.line(&[READING]);
        let bar = &mut self.progress_bar(1)?;
        let mut bounds = Bounds::default();
        let (objects, statistics) = self.read(EntityBits::NWR, &mut bounds, bar)?;
        bar.done();
        self.show(&statistics);
        self.set_header(bounds, writer);
        self.write(objects, writer)
    }

    fn multipass(&self, writer: &mut Writer) -> Result<()> {
        let verbose = &self.common.verbose;
        let mut bounds = Bounds::default();
        verbose.line(&[b"Reading input file headers..."]);
        for file in &self.inputs.files {
            let mut reader = Reader::new(file, EntityBits::NOTHING)?;
            extend(&mut bounds, &reader.header()?);
            reader.close()?;
        }
        self.set_header(bounds, writer);
        let bar = &mut self.progress_bar(3)?;
        let passes = [EntityBits::NODE, EntityBits::WAY, EntityBits::RELATION];
        for (number, types) in (1..).zip(passes) {
            verbose.line(&[format!("Pass {number}...").as_bytes()]);
            verbose.line(&[READING]);
            let (objects, statistics) = self.read(types, &mut bounds, bar)?;
            if verbose.verbose {
                bar.remove();
            }
            self.show(&statistics);
            self.write(objects, writer)?;
        }
        bar.done();
        Ok(())
    }
}

fn extend(bounds: &mut Bounds, header: &Header) {
    for other in &header.boxes {
        bounds.extend_box(other);
    }
}

impl Command for Sort {
    fn common(&self) -> &Common {
        &self.common
    }

    fn show_arguments(&self) {
        let verbose = &self.common.verbose;
        self.inputs.show_multiple(verbose);
        self.output.show(verbose);
        verbose.line(&[b"  other options:"]);
        let name: &[u8] = if self.multipass {
            b"multipass"
        } else {
            b"simple"
        };
        verbose.line(&[b"    strategy: ", name]);
    }

    fn run(&mut self, _out: &mut dyn Write) -> Result<bool> {
        let mut writer = self.output.open(Header::default())?;
        if self.multipass {
            self.multipass(&mut writer)?;
        } else {
            self.simple(&mut writer)?;
        }
        self.common.verbose.line(&[b"Closing output file..."]);
        writer.close()?;
        self.common.show_memory_used();
        self.common.verbose.line(&[b"Done."]);
        Ok(true)
    }
}
