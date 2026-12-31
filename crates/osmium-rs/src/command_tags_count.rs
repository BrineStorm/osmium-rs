// Ported from command_tags_count.cpp.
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
//! The command `tags-count`.

use crate::cmd::{self, Command, Common, Inputs, Setup, output_error, yes_no};
use crate::program_options::{Group, Options, number, switch, value, values};
use crate::util;
use osmium_oxide::object::{Entity, Object};
use osmium_oxide::progress_bar::ProgressBar;
use osmium_oxide::reader::{Reader, ReaderOptions};
use osmium_oxide::tags_filter::TagsFilter;
use osmium_oxide::writer::create_file;
use osmium_oxide::{Error, Result};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::io::{BufWriter, Write};

/// A key, or a key and a value with a NUL between them, and the number of
/// objects.
type Element = (Vec<u8>, u32);

struct TagsCount {
    common: Common,
    inputs: Inputs,
    output: Vec<u8>,
    overwrite: bool,
    keys: TagsFilter,
    tags: TagsFilter,
    order: SortOrder,
    min: u32,
    max: u32,
}

#[derive(Clone, Copy)]
struct SortOrder {
    name: &'static str,
    compare: fn(&Element, &Element) -> Ordering,
}

const ORDERS: [SortOrder; 4] = [
    SortOrder {
        name: "count-desc",
        compare: |a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)),
    },
    SortOrder {
        name: "count-asc",
        compare: |a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)),
    },
    SortOrder {
        name: "name-desc",
        compare: |a, b| b.0.cmp(&a.0),
    },
    SortOrder {
        name: "name-asc",
        compare: |a, b| a.0.cmp(&b.0),
    },
];

fn sort_order(name: &[u8]) -> Result<SortOrder> {
    let name = match name {
        b"name" => &b"name-asc"[..],
        b"count" => b"count-desc",
        name => name,
    };
    let order = ORDERS.iter().find(|order| order.name.as_bytes() == name);
    order
        .copied()
        .ok_or_else(|| Error::parts(&[b"Unknown sort order '", name, b"'"]))
}

pub fn setup(args: Vec<Vec<u8>>, out: &mut dyn Write) -> Setup {
    let options = Options {
        groups: vec![
            Group {
                caption: "COMMAND OPTIONS",
                options: vec![
                    value("expressions,e", "Read tag expressions from file"),
                    number("min-count,m", "Min count shown (default: 0)"),
                    number("max-count,M", "Max count shown (default: none)"),
                    value("output,o", "Output file (default: stdout)"),
                    switch(
                        "overwrite,O",
                        "Allow existing output file to be overwritten",
                    ),
                    value(
                        "sort,s",
                        "Sort order of results ('count-asc', 'count-desc' (default), 'name-asc', or 'name-desc')",
                    ),
                    values(
                        "object-type,t",
                        "Read only objects of given type (node, way, relation)",
                    ),
                ],
            },
            cmd::common_options(true),
            cmd::input_options("Format of input file"),
        ],
        positional: vec![
            value("input-filename", "OSM input file"),
            values("expression-list", "Count expressions"),
        ],
        hidden: Vec::new(),
    };
    let usage = "[OPTIONS] OSM-FILE [TAG-EXPRESSION...]\n       \
                 {program} tags-count [OPTIONS] --expressions=FILE OSM-FILE";
    let parsed = Common::parse("tags-count", usage, &options, args, out)?;
    let Some((mut common, matches)) = parsed else {
        return Ok(None);
    };
    common.setup_progress(&matches)?;
    common.setup_object_types_nwr(&matches)?;
    let inputs = Inputs::single(&matches)?;
    let list = matches.values("expression-list");
    let mut count = TagsCount {
        common,
        inputs,
        output: matches.value("output").unwrap_or_default().to_vec(),
        overwrite: matches.has("overwrite"),
        // Without expressions every key counts.
        keys: TagsFilter::new(list.is_empty()),
        tags: TagsFilter::default(),
        order: ORDERS[0],
        min: matches.number("min-count").unwrap_or(0),
        max: matches.number("max-count").unwrap_or(u32::MAX),
    };
    list.iter().for_each(|expression| count.add(expression));
    if let Some(name) = matches.value("expressions") {
        let verbose = &count.common.verbose;
        verbose.line(&[b"Reading expressions file..."]);
        util::expressions(&util::read_file(name)?).for_each(|expression| count.add(expression));
    }
    if let Some(name) = matches.value("sort") {
        count.order = sort_order(name)?;
    }
    Ok(Some(Box::new(count)))
}

fn increase(counts: &mut HashMap<Vec<u8>, u32>, name: &[u8]) {
    match counts.get_mut(name) {
        Some(count) => *count = count.wrapping_add(1),
        None => {
            counts.insert(name.to_vec(), 1);
        }
    }
}

fn write_results(results: &[Element], out: &mut dyn Write) -> std::io::Result<()> {
    let mut line = Vec::new();
    for (name, count) in results {
        line.clear();
        line.extend_from_slice(count.to_string().as_bytes());
        for part in name.split(|&c| c == 0) {
            line.extend_from_slice(b"\t\"");
            for &c in part {
                if c == b'"' {
                    line.push(c);
                }
                line.push(c);
            }
            line.push(b'"');
        }
        line.push(b'\n');
        out.write_all(&line)?;
    }
    out.flush()
}

impl TagsCount {
    fn add(&mut self, expression: &[u8]) {
        let matcher = util::tag_matcher(expression);
        let filter = if matcher.value.is_some() {
            &mut self.tags
        } else {
            &mut self.keys
        };
        filter.add_rule(true, matcher);
    }

    fn count(&self, object: &Object, counts: &mut HashMap<Vec<u8>, u32>, name: &mut Vec<u8>) {
        for (key, value) in object.tags.iter() {
            if self.keys.accepts(key, value) {
                increase(counts, key);
            }
            if self.tags.accepts(key, value) {
                name.clear();
                name.extend_from_slice(key);
                name.push(0);
                name.extend_from_slice(value);
                increase(counts, name);
            }
        }
    }
}

impl Command for TagsCount {
    fn common(&self) -> &Common {
        &self.common
    }

    fn show_arguments(&self) {
        let verbose = &self.common.verbose;
        self.inputs.show_single(verbose);
        verbose.line(&[b"  output options:"]);
        verbose.line(&[b"    file name: ", &self.output]);
        verbose.line(&[b"    overwrite: ", yes_no(self.overwrite)]);
        verbose.line(&[b"  other options:"]);
        verbose.line(&[b"    sort order: ", self.order.name.as_bytes()]);
        verbose.line(&[b"    min count: ", self.min.to_string().as_bytes()]);
        let max = match self.max {
            u32::MAX => "(none)".to_string(),
            max => max.to_string(),
        };
        verbose.line(&[b"    max count: ", max.as_bytes()]);
    }

    fn run(&mut self, out: &mut dyn Write) -> Result<bool> {
        let verbose = &self.common.verbose;
        verbose.line(&[b"Opening input file..."]);
        let mut reader = Reader::new(
            self.inputs.file(),
            ReaderOptions {
                untagged: false,
                members: false,
                ..ReaderOptions::without_metadata(self.common.types)
            },
        )?;
        verbose.line(&[b"Opening output file..."]);
        let file = match self.output.as_slice() {
            b"" | b"-" => None,
            name => Some(create_file(name, self.overwrite)?),
        };
        verbose.line(&[b"Count matching keys/tags..."]);
        let is_shown = self.common.display_progress(&self.inputs.files);
        let mut bar = ProgressBar::new(reader.file_size(), is_shown);
        let mut counts = HashMap::new();
        let mut name = Vec::new();
        while let Some(buffer) = reader.read()? {
            bar.update(reader.offset());
            for entity in &buffer.entities {
                if let Entity::Object(object) = entity {
                    self.count(object, &mut counts, &mut name);
                }
            }
        }
        bar.done();
        verbose.line(&[b"Closing input file..."]);
        reader.close()?;
        self.common.show_memory_used();
        verbose.line(&[b"Sorting results..."]);
        let limits = self.min..=self.max;
        let results = counts.into_iter().filter(|c| limits.contains(&c.1));
        let mut results: Vec<Element> = results.collect();
        results.sort_unstable_by(self.order.compare);
        self.common.show_memory_used();
        verbose.line(&[b"Writing results..."]);
        match file {
            Some(file) => write_results(&results, &mut BufWriter::new(file)),
            None => write_results(&results, out),
        }
        .map_err(output_error)?;
        verbose.line(&[b"Done."]);
        Ok(true)
    }
}
