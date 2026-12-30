// Ported from command_merge.cpp.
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
//! The command `merge`.

use crate::cmd::{self, Command, Common, Inputs, Output, Setup, warn_bytes};
use crate::program_options::{Group, Options, switch};
use osmium_oxide::file::File;
use osmium_oxide::header::Header;
use osmium_oxide::object::{Entity, Object, id_order};
use osmium_oxide::object_reader::ObjectReader;
use osmium_oxide::progress_bar::ProgressBar;
use osmium_oxide::reader::Reader;
use osmium_oxide::types::{EntityBits, ItemType};
use osmium_oxide::writer::Writer;
use osmium_oxide::{Error, Result};
use std::cmp::Ordering;
use std::io::Write;

struct Merge {
    common: Common,
    inputs: Inputs,
    output: Output,
    with_history: bool,
}

pub fn setup(args: Vec<Vec<u8>>, out: &mut dyn Write) -> Setup {
    let options = Options {
        groups: vec![
            Group {
                caption: "COMMAND OPTIONS",
                options: vec![switch(
                    "with-history,H",
                    "Do not warn about input files with multiple object versions",
                )],
            },
            cmd::common_options(true),
            cmd::input_options("Format of input files"),
            cmd::output_options(),
        ],
        positional: vec![cmd::multiple_inputs()],
        hidden: Vec::new(),
    };
    let parsed = Common::parse("merge", "[OPTIONS] OSM-FILE...", &options, args, out)?;
    let Some((mut common, matches)) = parsed else {
        return Ok(None);
    };
    common.setup_progress(&matches)?;
    Ok(Some(Box::new(Merge {
        common,
        inputs: Inputs::multiple(&matches)?,
        output: Output::new(&matches)?,
        with_history: matches.has("with-history"),
    })))
}

/// A file with its next object.
struct Source {
    reader: ObjectReader,
    name: Vec<u8>,
    object: Option<Object>,
    /// Type, id and version of the last object.
    last: (ItemType, i64, u32),
    warn: bool,
}

fn key(object: &Object) -> (ItemType, i64, u32) {
    (object.item_type(), object.id, object.version())
}

impl Source {
    fn new(file: &File, with_history: bool) -> Result<Self> {
        let mut reader = ObjectReader::new(file, EntityBits::ALL, false)?;
        let object = reader.take_next()?;
        Ok(Self {
            reader,
            name: file.filename.clone(),
            last: object.as_ref().map_or((ItemType::Node, 0, 0), key),
            object,
            warn: !with_history,
        })
    }

    /// Reads the next object. Returns false at the end of the file.
    fn advance(&mut self) -> Result<bool> {
        self.object = self.reader.take_next()?;
        let Some(object) = &self.object else {
            return Ok(false);
        };
        let next = key(object);
        let last = std::mem::replace(&mut self.last, next);
        let fail = |start: &str, end: &str| {
            Err(Error::parts(&[
                start.as_bytes(),
                b" in input file '",
                &self.name,
                b"' ",
                end.as_bytes(),
            ]))
        };
        let order = next.0.cmp(&last.0);
        if order.is_lt() {
            let text = "out of order (must be nodes, then ways, then relations).";
            return fail("Objects", text);
        }
        let order = order.then_with(|| id_order(next.1, last.1));
        if order.is_lt() {
            return fail("Objects", "out of order (smaller ids must come first).");
        }
        if order.is_gt() {
            return Ok(true);
        }
        match next.2.cmp(&last.2) {
            Ordering::Less => {
                return fail("Objects", "out of order (smaller version must come first).");
            }
            Ordering::Equal => return fail("Two objects", "with same version."),
            Ordering::Greater => {}
        }
        if self.warn {
            self.warn = false;
            warn_bytes(&[
                b"Warning: Multiple objects with same id in input file '",
                &self.name,
                b"'!\nIf you are reading history files, this is to be expected. \
                  Use --with-history to disable warning.",
            ]);
        }
        Ok(true)
    }
}

/// The numbers of the sources, the one with the smallest object first. Which
/// one of several equal objects comes first depends on the steps of the heap,
/// so these are the steps of the C++ library of GCC.
#[derive(Default)]
struct Queue(Vec<usize>);

impl Queue {
    fn push(&mut self, source: usize, sources: &[Source]) {
        self.0.push(source);
        self.move_up(self.0.len() - 1, source, sources);
    }

    /// Whether the object of the first source comes after the other one.
    fn is_after(a: usize, b: usize, sources: &[Source]) -> bool {
        match (&sources[a].object, &sources[b].object) {
            (Some(a), Some(b)) => a.order(b).is_gt(),
            _ => false,
        }
    }

    fn move_up(&mut self, mut hole: usize, source: usize, sources: &[Source]) {
        while hole > 0 {
            let parent = (hole - 1) / 2;
            if !Self::is_after(self.0[parent], source, sources) {
                break;
            }
            self.0[hole] = self.0[parent];
            hole = parent;
        }
        self.0[hole] = source;
    }

    fn pop(&mut self, sources: &[Source]) -> Option<usize> {
        let last = self.0.pop()?;
        let Some(&first) = self.0.first() else {
            return Some(last);
        };
        let length = self.0.len();
        let mut hole = 0;
        while 2 * hole + 2 < length {
            let mut child = 2 * hole + 2;
            if Self::is_after(self.0[child], self.0[child - 1], sources) {
                child -= 1;
            }
            self.0[hole] = self.0[child];
            hole = child;
        }
        if 2 * hole + 2 == length {
            self.0[hole] = self.0[length - 1];
            hole = length - 1;
        }
        self.move_up(hole, last, sources);
        Some(first)
    }
}

impl Merge {
    fn copy(&self, writer: &mut Writer) -> Result<()> {
        let verbose = &self.common.verbose;
        verbose.line(&[b"Single input file. Copying to output file..."]);
        let mut reader = Reader::new(&self.inputs.files[0], EntityBits::ALL)?;
        let is_shown = self.common.display_progress(&self.inputs.files);
        let mut bar = ProgressBar::new(reader.file_size(), is_shown);
        while let Some(buffer) = reader.read()? {
            bar.update(reader.offset());
            writer.write(&buffer)?;
        }
        bar.done();
        Ok(())
    }

    fn merge(&self, writer: &mut Writer) -> Result<()> {
        let files = &self.inputs.files;
        let line = format!("Merging {} input files to output file...", files.len());
        self.common.verbose.line(&[line.as_bytes()]);
        let mut bar = ProgressBar::new(self.inputs.size()?, self.common.display_progress(files));
        let mut sources = Vec::new();
        let mut queue = Queue::default();
        for (number, file) in files.iter().enumerate() {
            sources.push(Source::new(file, self.with_history)?);
            if sources[number].object.is_some() {
                queue.push(number, &sources);
            }
        }
        let mut count = 0;
        while let Some(number) = queue.pop(&sources) {
            let next = queue
                .0
                .first()
                .and_then(|&next| sources[next].object.as_ref());
            let is_last = next.map(key) != sources[number].object.as_ref().map(key);
            if let Some(object) = sources[number].object.take()
                && is_last
            {
                writer.write_entity(Entity::Object(object))?;
            }
            if sources[number].advance()? {
                queue.push(number, &sources);
            }
            count += 1;
            if count > 10_000 {
                count = 0;
                bar.update(sources.iter().map(|source| source.reader.offset()).sum());
            }
        }
        Ok(())
    }
}

impl Command for Merge {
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
        if self.inputs.files.len() == 1 {
            self.copy(&mut writer)?;
        } else {
            self.merge(&mut writer)?;
        }
        verbose.line(&[b"Closing output file..."]);
        writer.close()?;
        self.common.show_memory_used();
        verbose.line(&[b"Done."]);
        Ok(true)
    }
}
