// Ported from command_time_filter.cpp.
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
//! The command `time-filter`.

use crate::cmd::{self, Command, Common, Inputs, Output, Setup};
use crate::program_options::{Options, value};
use crate::util;
use osmium_oxide::object::{Entity, Object};
use osmium_oxide::object_reader::ObjectReader;
use osmium_oxide::timestamp::Timestamp;
use osmium_oxide::types::EntityBits;
use osmium_oxide::{Error, Result};
use std::io::Write;

struct TimeFilter {
    common: Common,
    inputs: Inputs,
    output: Output,
    from: Timestamp,
    to: Timestamp,
}

pub fn setup(args: Vec<Vec<u8>>, out: &mut dyn Write) -> Setup {
    let options = Options {
        groups: vec![
            cmd::common_options(true),
            cmd::input_options("Format of input file"),
            cmd::output_options(),
        ],
        positional: vec![
            value("input-filename", "OSM input file"),
            value("time-from", "Start of time range"),
            value("time-to", "End of time range"),
        ],
        hidden: Vec::new(),
    };
    let usage = "[OPTIONS] OSM-HISTORY-FILE [TIME]\n       \
                 {program} time-filter [OPTIONS] OSM-HISTORY-FILE FROM-TIME TO-TIME";
    let parsed = Common::parse("time-filter", usage, &options, args, out)?;
    let Some((mut common, matches)) = parsed else {
        return Ok(None);
    };
    common.setup_progress(&matches)?;
    let inputs = Inputs::single(&matches)?;
    let output = Output::new(&matches)?;
    let parse = |name: &str, which: &str| {
        let text = matches.value(name)?;
        Some(
            Timestamp::parse_start(text)
                .map(|(time, _)| time)
                .map_err(|_| {
                    Error::new(format!(
                        "Wrong format for {which} timestamp (use YYYY-MM-DDThh:mm:ssZ)."
                    ))
                }),
        )
    };
    let from = parse("time-from", "(first)").unwrap_or_else(|| Ok(util::now()))?;
    let to = parse("time-to", "second").unwrap_or(Ok(from))?;
    if from > to {
        return Err(Error::new("Second timestamp is before first one."));
    }
    let has_versions = output.file.has_multiple_object_versions;
    if from == to && has_versions {
        warn!(
            "WARNING: You are writing to a file marked as having multiple object versions,\n\
             but there will be only a single version of each object."
        );
    }
    if from != to && !has_versions {
        warn!(
            "WARNING: You are writing to a file marked as having a single object version,\n\
             but there might be multiple versions of each object."
        );
    }
    Ok(Some(Box::new(TimeFilter {
        common,
        inputs,
        output,
        from,
        to,
    })))
}

fn iso(timestamp: Timestamp) -> Vec<u8> {
    let mut text = Vec::new();
    timestamp.append_iso(&mut text);
    text
}

impl TimeFilter {
    /// The next version replaces the object at the time `end`.
    fn is_wanted(&self, object: &Object, end: Timestamp) -> bool {
        let start = object.timestamp;
        if self.from == self.to {
            return start <= self.from && end > self.from && object.visible();
        }
        start < self.to && (end > self.from || (start == end && end == self.from))
    }
}

impl Command for TimeFilter {
    fn common(&self) -> &Common {
        &self.common
    }

    fn show_arguments(&self) {
        let verbose = &self.common.verbose;
        self.inputs.show_single(verbose);
        self.output.show(verbose);
        verbose.line(&[b"  other options:"]);
        verbose.line(&[
            b"    Filtering from time ",
            &iso(self.from),
            b" to ",
            &iso(self.to),
        ]);
    }

    fn run(&mut self, _out: &mut dyn Write) -> Result<bool> {
        let verbose = &self.common.verbose;
        verbose.line(&[b"Opening input file..."]);
        let is_shown = self.common.display_progress(&self.inputs.files);
        let mut reader = ObjectReader::new(self.inputs.file(), EntityBits::NWR, is_shown)?;
        verbose.line(&[b"Opening output file..."]);
        let mut header = reader.header()?;
        let name = "osmosis_replication_timestamp";
        if let Ok((time, _)) = Timestamp::parse_start(header.options.get(name))
            && time.valid()
            && time >= self.to
        {
            let before = u32::from(self.from != self.to);
            let time = iso(Timestamp(self.to.0.wrapping_sub(before)));
            verbose.line(&[b"Set output timestamp to ", &time]);
            header.options.set(name.as_bytes(), &time);
        }
        self.output.setup_header(&mut header, None);
        let mut writer = self.output.open(header)?;
        verbose.line(&[b"Filter data while copying it from input to output..."]);
        while let Some(object) = reader.take_next()? {
            let same =
                |next: &&Object| next.item_type() == object.item_type() && next.id == object.id;
            let next = reader.peek()?.filter(same);
            let end = next.map_or(Timestamp::END_OF_TIME, |next| next.timestamp);
            if self.is_wanted(&object, end) {
                writer.write_entity(Entity::Object(object))?;
            }
        }
        verbose.line(&[b"Closing output file..."]);
        writer.close()?;
        verbose.line(&[b"Closing input file..."]);
        reader.close()?;
        self.common.show_memory_used();
        verbose.line(&[b"Done."]);
        Ok(true)
    }
}
