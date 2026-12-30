// Ported from command_diff.cpp.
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
//! The command `diff`.

use crate::cmd::{self, Command, Common, Inputs, Output, Setup, output_error};
use crate::program_options::{Group, Matches, Options, switch, value, values};
use osmium_oxide::crc::Crc32;
use osmium_oxide::file::{File, Format};
use osmium_oxide::header::Header;
use osmium_oxide::object::{Diff, Entity, Object};
use osmium_oxide::object_reader::ObjectReader;
use osmium_oxide::writer::{Writer, create_file};
use osmium_oxide::{Error, Result};
use std::cmp::Ordering;
use std::io::{BufWriter, Write};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Nothing,
    Compact,
    Osm,
}

struct DiffFiles {
    common: Common,
    inputs: Inputs,
    output: Output,
    overwrite: bool,
    action: Action,
    ignore_changeset: bool,
    ignore_uid: bool,
    ignore_user: bool,
    summary: bool,
    suppress_common: bool,
}

pub fn setup(args: Vec<Vec<u8>>, out: &mut dyn Write) -> Setup {
    let options = Options {
        groups: vec![
            Group {
                caption: "COMMAND OPTIONS",
                options: vec![
                    switch(
                        "ignore-changeset",
                        "Ignore changeset id when comparing objects",
                    ),
                    switch("ignore-uid", "Ignore user id when comparing objects"),
                    switch("ignore-user", "Ignore user name when comparing objects"),
                    values(
                        "object-type,t",
                        "Read only objects of given type (node, way, relation)",
                    ),
                    value("output,o", "Output file"),
                    value("output-format,f", "Format of output file"),
                    switch(
                        "overwrite,O",
                        "Allow existing output file to be overwritten",
                    ),
                    switch("quiet,q", "Report only when files differ"),
                    switch("summary,s", "Show summary on STDERR"),
                    switch("suppress-common,c", "Suppress common objects"),
                ],
            },
            cmd::common_options(true),
            cmd::input_options("Format of input files"),
        ],
        positional: vec![cmd::multiple_inputs()],
        hidden: Vec::new(),
    };
    let usage = "[OPTIONS] OSM-FILE1 OSM-FILE2";
    let parsed = Common::parse("diff", usage, &options, args, out)?;
    let Some((mut common, matches)) = parsed else {
        return Ok(None);
    };
    common.setup_progress(&matches)?;
    common.setup_object_types_nwr(&matches)?;
    let inputs = Inputs::multiple(&matches)?;
    inputs.pair()?;
    let (action, output) = setup_output(&matches)?;
    Ok(Some(Box::new(DiffFiles {
        common,
        inputs,
        output,
        overwrite: matches.has("overwrite"),
        action,
        ignore_changeset: matches.has("ignore-changeset"),
        ignore_uid: matches.has("ignore-uid"),
        ignore_user: matches.has("ignore-user"),
        summary: matches.has("summary"),
        suppress_common: matches.has("suppress-common"),
    })))
}

fn setup_output(matches: &Matches) -> Result<(Action, Output)> {
    let name = matches.value("output").unwrap_or_default();
    let format = matches.value("output-format").unwrap_or_default();
    let is_stdout = matches!(name, b"" | b"-");
    let (action, format) = if matches.has("quiet") {
        let others = ["output", "output-format", "overwrite", "suppress-common"];
        if others.iter().any(|option| matches.has(option)) {
            return Err(Error::new(
                "Do not use --quiet/-q with any of the output options.",
            ));
        }
        (Action::Nothing, &b"no output"[..])
    } else if format == b"compact" || (format.is_empty() && is_stdout) {
        (Action::Compact, &b"compact"[..])
    } else {
        (Action::Osm, format)
    };
    let mut file = File::default();
    if action == Action::Osm {
        file = File::new(name, format);
        file.check()?;
        let mut metadata = b"version+timestamp".to_vec();
        // `--ignore-changeset` also leaves out the user.
        if !matches.has("ignore-changeset") {
            metadata.extend_from_slice(b"+changeset");
        }
        if !matches.has("ignore-uid") {
            metadata.extend_from_slice(b"+uid");
        }
        if !matches.has("ignore-changeset") {
            metadata.extend_from_slice(b"+user");
        }
        file.options.set(b"add_metadata", &metadata);
        file.options.set(b"diff", b"true");
        if !matches!(file.format, Format::Opl | Format::Debug) {
            return Err(Error::new(
                "File format does not support diff output. Use 'compact', 'opl' or 'debug' format.",
            ));
        }
    }
    let overwrite = matches.has("overwrite");
    Ok((action, Output::with_file(file, name, format, overwrite)))
}

/// Where the objects go.
enum Target<'a> {
    Nothing,
    Compact(Box<dyn Write + 'a>),
    Osm(Box<Writer>),
}

impl Target<'_> {
    fn write(&mut self, object: Object, diff: Diff) -> Result<()> {
        match self {
            Self::Nothing => Ok(()),
            Self::Compact(out) => {
                let diff = char::from(diff.to_char());
                let item_type = char::from(object.item_type().to_char());
                let (id, version) = (object.id, object.version());
                writeln!(out, "{diff}{item_type}{id} v{version}").map_err(output_error)
            }
            Self::Osm(writer) => writer.write_compared(Entity::Object(object), diff),
        }
    }

    fn different(&mut self, left: Object, right: Object) -> Result<()> {
        if let Self::Osm(_) = self {
            self.write(left, Diff::Left)?;
            return self.write(right, Diff::Right);
        }
        // Shown as one line with a star.
        self.write(left, Diff::None)
    }

    fn close(self) -> Result<()> {
        match self {
            Self::Nothing => Ok(()),
            Self::Compact(mut out) => out.flush().map_err(output_error),
            Self::Osm(writer) => writer.close().map(|_| ()),
        }
    }
}

impl DiffFiles {
    fn checksum(&self, object: &Object) -> u32 {
        let mut crc = Crc32::default();
        crc.update(&[u8::from(object.visible())]);
        crc.update_u32(object.timestamp.0);
        crc.update_tags(&object.tags);
        if !self.ignore_changeset {
            crc.update_u32(object.changeset);
        }
        if !self.ignore_uid {
            crc.update_u32(object.uid);
        }
        if !self.ignore_user {
            crc.update(&object.user);
        }
        crc.update_data(&object.data);
        crc.checksum()
    }

    fn open<'a>(&self, out: &'a mut dyn Write) -> Result<Target<'a>> {
        Ok(match self.action {
            Action::Nothing => Target::Nothing,
            Action::Compact => match self.output.name() {
                b"" | b"-" => Target::Compact(Box::new(out)),
                name => {
                    let file = create_file(name, self.overwrite)?;
                    Target::Compact(Box::new(BufWriter::new(file)))
                }
            },
            Action::Osm => Target::Osm(Box::new(self.output.open(Header::default())?)),
        })
    }
}

impl Command for DiffFiles {
    fn common(&self) -> &Common {
        &self.common
    }

    fn show_arguments(&self) {
        let verbose = &self.common.verbose;
        self.inputs.show_multiple(verbose);
        self.output.show(verbose);
        verbose.line(&[b"  other options:"]);
        verbose.line(&[b"    show summary: ", cmd::yes_no(self.summary)]);
        verbose.line(&[
            b"    suppress common objects: ",
            cmd::yes_no(self.suppress_common),
        ]);
        self.common.show_object_types();
    }

    fn run(&mut self, out: &mut dyn Write) -> Result<bool> {
        let (first, second) = self.inputs.pair()?;
        let types = self.common.types;
        let is_shown = self.common.display_progress(&self.inputs.files);
        let mut lefts = ObjectReader::new(first, types, false)?;
        let mut rights = ObjectReader::new(second, types, is_shown)?;
        // The output is only created when both files can be read.
        lefts.peek()?;
        rights.peek()?;
        let mut target = self.open(out)?;
        let [mut left, mut right, mut same, mut different] = [0u64; 4];
        while let Some(order) = lefts.compare(&mut rights)? {
            let a = if order.is_le() {
                lefts.take_next()?
            } else {
                None
            };
            let b = if order.is_ge() {
                rights.take_next()?
            } else {
                None
            };
            match (order, a, b) {
                (Ordering::Less, Some(a), _) => {
                    left += 1;
                    target.write(a, Diff::Left)?;
                }
                (Ordering::Greater, _, Some(b)) => {
                    right += 1;
                    target.write(b, Diff::Right)?;
                }
                (Ordering::Equal, Some(a), Some(b)) => {
                    if self.checksum(&a) != self.checksum(&b) {
                        different += 1;
                        target.different(a, b)?;
                        continue;
                    }
                    same += 1;
                    if !self.suppress_common {
                        target.write(a, Diff::Both)?;
                    }
                }
                _ => {}
            }
        }
        target.close()?;
        if self.summary {
            warn!("Summary: left={left} right={right} same={same} different={different}");
        }
        self.common.show_memory_used();
        self.common.verbose.line(&[b"Done."]);
        Ok(left == 0 && right == 0 && different == 0)
    }
}
