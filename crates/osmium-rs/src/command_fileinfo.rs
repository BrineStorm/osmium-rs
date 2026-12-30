// Ported from command_fileinfo.cpp.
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
//! The command `fileinfo`.

use crate::cmd::{self, Command, Common, Inputs, Setup, output_error, yes_no};
use crate::json::Json;
use crate::program_options::{Group, Options, switch, value, values};
use osmium_oxide::bounds::Bounds;
use osmium_oxide::buffer::Buffer;
use osmium_oxide::crc::Crc32;
use osmium_oxide::file::File;
use osmium_oxide::header::Header;
use osmium_oxide::metadata::Metadata;
use osmium_oxide::object::{Data, Entity, Object, id_order};
use osmium_oxide::progress_bar::ProgressBar;
use osmium_oxide::reader::{Reader, ReaderOptions};
use osmium_oxide::timestamp::Timestamp;
use osmium_oxide::types::{EntityBits, ItemType};
use osmium_oxide::{Error, Result};
use std::io::Write;

const VARIABLES: [&str; 44] = [
    "file.name",
    "file.format",
    "file.compression",
    "file.size",
    "header.boxes",
    "header.with_history",
    "header.option.generator",
    "header.option.osmosis_replication_base_url",
    "header.option.osmosis_replication_sequence_number",
    "header.option.osmosis_replication_timestamp",
    "header.option.pbf_dense_nodes",
    "header.option.timestamp",
    "header.option.version",
    "data.bbox",
    "data.timestamp.first",
    "data.timestamp.last",
    "data.objects_ordered",
    "data.multiple_versions",
    "data.crc32",
    "data.count.nodes",
    "data.count.ways",
    "data.count.relations",
    "data.count.changesets",
    "data.minid.nodes",
    "data.minid.ways",
    "data.minid.relations",
    "data.minid.changesets",
    "data.maxid.nodes",
    "data.maxid.ways",
    "data.maxid.relations",
    "data.maxid.changesets",
    "data.buffers.count",
    "data.buffers.size",
    "data.buffers.capacity",
    "metadata.all_objects.version",
    "metadata.all_objects.timestamp",
    "metadata.all_objects.changeset",
    "metadata.all_objects.uid",
    "metadata.all_objects.user",
    "metadata.some_objects.version",
    "metadata.some_objects.timestamp",
    "metadata.some_objects.changeset",
    "metadata.some_objects.uid",
    "metadata.some_objects.user",
];

/// The number of entities of a type and the range of their ids.
#[derive(Clone, Copy, Default)]
struct Ids {
    count: u64,
    range: Option<(i64, i64)>,
}

impl Ids {
    fn update(&mut self, id: i64) {
        self.count += 1;
        self.range = Some(match self.range {
            Some((min, max)) => (min.min(id), max.max(id)),
            None => (id, id),
        });
    }

    /// The smallest id. It is 0 if there is none or if it is the largest 64-bit
    /// number.
    fn min(&self) -> i64 {
        let id = self.range.map_or(0, |range| range.0);
        if id == i64::MAX { 0 } else { id }
    }

    fn max(&self) -> i64 {
        let id = self.range.map_or(0, |range| range.1);
        if id == i64::MIN { 0 } else { id }
    }
}

struct Info {
    bounds: Bounds,
    changesets: Ids,
    nodes: Ids,
    ways: Ids,
    relations: Ids,
    buffers: u64,
    size: u64,
    capacity: u64,
    all: Metadata,
    some: Metadata,
    /// The first and the last one.
    timestamps: Option<(Timestamp, Timestamp)>,
    crc: Option<Crc32>,
    is_ordered: bool,
    multiple_versions: bool,
    last: (ItemType, i64),
}

impl Info {
    fn new(with_crc: bool) -> Self {
        Self {
            bounds: Bounds::default(),
            changesets: Ids::default(),
            nodes: Ids::default(),
            ways: Ids::default(),
            relations: Ids::default(),
            buffers: 0,
            size: 0,
            capacity: 0,
            all: Metadata::ALL,
            some: Metadata::NONE,
            timestamps: None,
            crc: with_crc.then(Crc32::default),
            is_ordered: true,
            multiple_versions: false,
            last: (ItemType::Undefined, 0),
        }
    }

    fn add(&mut self, buffer: &Buffer) {
        self.buffers += 1;
        self.size += buffer.size as u64;
        self.capacity += buffer.capacity as u64;
        for entity in &buffer.entities {
            match entity {
                Entity::Object(object) => self.object(object),
                Entity::Changeset(changeset) => {
                    let id = i64::from(changeset.id);
                    if self.last.0 == ItemType::Changeset && self.last.1 > id {
                        self.is_ordered = false;
                    }
                    self.last = (ItemType::Changeset, id);
                    if let Some(crc) = &mut self.crc {
                        crc.update_changeset(changeset);
                    }
                    self.changesets.update(id);
                }
            }
        }
    }

    fn object(&mut self, object: &Object) {
        let time = object.timestamp;
        self.timestamps = Some(match self.timestamps {
            Some((first, last)) => (first.min(time), last.max(time)),
            // Starts at the smallest valid time as in the original.
            None => (time, time.max(Timestamp::START_OF_TIME)),
        });
        let metadata = Metadata::of(object);
        self.all = self.all.and(metadata);
        self.some = self.some.or(metadata);
        let item_type = object.item_type();
        let (last_type, last_id) = self.last;
        if last_type == item_type {
            self.multiple_versions |= last_id == object.id;
            self.is_ordered &= id_order(object.id, last_id).is_ge();
        } else if last_type != ItemType::Changeset && last_type > item_type {
            self.is_ordered = false;
        }
        self.last = (item_type, object.id);
        if let Some(crc) = &mut self.crc {
            crc.update_object(object);
        }
        match &object.data {
            Data::Node(location) => {
                self.bounds.extend(*location);
                self.nodes.update(object.id);
            }
            Data::Way(_) => self.ways.update(object.id),
            Data::Relation(_) => self.relations.update(object.id),
        }
    }

    fn timestamps(&self) -> Option<(Timestamp, Timestamp)> {
        self.timestamps
            .filter(|(first, _)| *first != Timestamp::END_OF_TIME)
    }

    fn checksum(&self) -> String {
        format!("{:x}", self.crc.unwrap_or_default().checksum())
    }

    fn ids(&self) -> [(&'static str, Ids); 4] {
        [
            ("changesets", self.changesets),
            ("nodes", self.nodes),
            ("ways", self.ways),
            ("relations", self.relations),
        ]
    }
}

fn attributes(metadata: Metadata) -> [(&'static str, bool); 5] {
    [
        ("version", metadata.version),
        ("timestamp", metadata.timestamp),
        ("changeset", metadata.changeset),
        ("user", metadata.user),
        ("uid", metadata.uid),
    ]
}

fn time(timestamp: Timestamp) -> Vec<u8> {
    let mut out = Vec::new();
    timestamp.append_iso(&mut out);
    out
}

fn bounds_text(bounds: &Bounds) -> Vec<u8> {
    let mut out = Vec::new();
    bounds.append(&mut out);
    out
}

/// A number the way C++ writes it by default, with six digits.
fn six_digits(value: f64) -> String {
    let scientific = format!("{value:.5e}");
    let (digits, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let trim = |text: &str| match text.contains('.') {
        true => text.trim_end_matches('0').trim_end_matches('.').to_string(),
        false => text.to_string(),
    };
    let exponent: i32 = exponent.parse().unwrap_or(0);
    if (-4..6).contains(&exponent) {
        let decimals = usize::try_from(5 - exponent).unwrap_or(0);
        return trim(&format!("{value:.decimals$}"));
    }
    let sign = if exponent < 0 { '-' } else { '+' };
    format!("{}e{sign}{:02}", trim(digits), exponent.abs())
}

pub fn gbytes(bytes: u64) -> String {
    six_digits((bytes / (1024 * 1024)) as f64 / 1000.0)
}

enum Format {
    Human,
    Json(Vec<(&'static str, Json)>),
    Variable(Vec<u8>),
}

struct Fileinfo {
    common: Common,
    inputs: Inputs,
    format: Format,
    extended: bool,
    crc: bool,
}

pub fn setup(args: Vec<Vec<u8>>, out: &mut dyn Write) -> Setup {
    let options = Options {
        groups: vec![
            Group {
                caption: "COMMAND OPTIONS",
                options: vec![
                    switch("extended,e", "Extended output"),
                    value("get,g", "Get value"),
                    switch("show-variables,G", "Show variables for --get option"),
                    switch("json,j", "JSON output"),
                    switch("crc,c", "Calculate CRC"),
                    switch("no-crc", "Do not calculate CRC"),
                    values(
                        "object-type,t",
                        "Read only objects of given type (node, way, relation, changeset)",
                    ),
                ],
            },
            cmd::common_options(true),
            cmd::input_options("Format of input file"),
        ],
        positional: vec![cmd::single_input()],
        hidden: Vec::new(),
    };
    let parsed = Common::parse("fileinfo", "[OPTIONS] OSM-FILE", &options, args, out)?;
    let Some((mut common, matches)) = parsed else {
        return Ok(None);
    };
    common.setup_progress(&matches)?;
    common.setup_object_types(&matches)?;
    let (extended, json) = (matches.has("extended"), matches.has("json"));
    let (with_crc, no_crc) = (matches.has("crc"), matches.has("no-crc"));
    if with_crc && no_crc {
        return Err(Error::new(
            "Can not use --crc/-c option and --no-crc at the same time.",
        ));
    }
    let mut crc = extended && (with_crc || (json && !no_crc));
    if matches.has("show-variables") {
        for name in VARIABLES {
            writeln!(out, "{name}").map_err(output_error)?;
        }
        return Ok(None);
    }
    let inputs = Inputs::single(&matches)?;
    let mut format = if json {
        Format::Json(Vec::new())
    } else {
        Format::Human
    };
    if let Some(name) = matches.value("get") {
        let is_known = VARIABLES.iter().any(|known| known.as_bytes() == name);
        if !is_known && !name.starts_with(b"header.option.") {
            return Err(Error::parts(&[
                b"Unknown value for --get/-g option '",
                name,
                b"'. Use --show-variables/-G to see list of known values.",
            ]));
        }
        if name.starts_with(b"data.") && !extended {
            return Err(Error::new(
                "You need to set --extended/-e for any 'data.*' variables to be available.",
            ));
        }
        crc = name == b"data.crc32";
        if json {
            return Err(Error::new(
                "You can not use --get/-g and --json/-j together.",
            ));
        }
        // An empty name is the same as none in the original.
        if !name.is_empty() {
            format = Format::Variable(name.to_vec());
        }
    }
    Ok(Some(Box::new(Fileinfo {
        common,
        inputs,
        format,
        extended,
        crc,
    })))
}

/// Writes a line from its parts.
fn line(out: &mut dyn Write, parts: &[&[u8]]) -> Result<()> {
    let mut line = parts.concat();
    line.push(b'\n');
    out.write_all(&line).map_err(output_error)
}

fn human_file(name: &[u8], file: &File, out: &mut dyn Write) -> Result<()> {
    line(out, &[b"File:"])?;
    line(out, &[b"  Name: ", name])?;
    line(out, &[b"  Format: ", file.format.name().as_bytes()])?;
    line(
        out,
        &[b"  Compression: ", file.compression.name().as_bytes()],
    )?;
    if !file.filename.is_empty() {
        out.write_all(b"  Size: ").map_err(output_error)?;
        line(out, &[file.size()?.to_string().as_bytes()])?;
    }
    Ok(())
}

fn human_header(header: &Header, out: &mut dyn Write) -> Result<()> {
    line(out, &[b"Header:"])?;
    line(out, &[b"  Bounding boxes:"])?;
    for bounds in &header.boxes {
        line(out, &[b"    ", &bounds_text(bounds)])?;
    }
    let history = yes_no(header.has_multiple_object_versions);
    line(out, &[b"  With history: ", history])?;
    line(out, &[b"  Options:"])?;
    for (key, value) in header.options.iter() {
        line(out, &[b"    ", key, b"=", value])?;
    }
    Ok(())
}

fn human_data(header: &Header, info: &Info, out: &mut dyn Write) -> Result<()> {
    line(out, &[b"Data:"])?;
    line(out, &[b"  Bounding box: ", &bounds_text(&info.bounds)])?;
    if let Some((first, last)) = info.timestamps() {
        line(out, &[b"  Timestamps:"])?;
        line(out, &[b"    First: ", &time(first)])?;
        line(out, &[b"    Last: ", &time(last)])?;
    }
    let ordered = yes_no(info.is_ordered);
    line(out, &[b"  Objects ordered (by type and id): ", ordered])?;
    let versions: &[u8] = b"  Multiple versions of same object: ";
    if info.is_ordered {
        line(out, &[versions, yes_no(info.multiple_versions)])?;
        if info.multiple_versions != header.has_multiple_object_versions {
            let warning = b"    WARNING! This is different from the setting in the header.";
            line(out, &[warning])?;
        }
    } else {
        let unknown = b"unknown (because objects in file are unordered)";
        line(out, &[versions, unknown])?;
    }
    let crc = match info.crc {
        Some(_) => info.checksum(),
        None => "not calculated (use --crc/-c to enable)".into(),
    };
    let mut text = format!("  CRC32: {crc}\n");
    for (name, ids) in info.ids() {
        text += &format!("  Number of {name}: {}\n", ids.count);
    }
    for (name, ids) in info.ids() {
        let name = name.trim_end_matches('s');
        text += &format!("  Smallest {name} ID: {}\n", ids.min());
    }
    for (name, ids) in info.ids() {
        let name = name.trim_end_matches('s');
        text += &format!("  Largest {name} ID: {}\n", ids.max());
    }
    let objects: u64 = info.ids().iter().map(|ids| ids.1.count).sum();
    text += &format!("  Number of buffers: {}", info.buffers);
    if let Some(average) = objects.checked_div(info.buffers) {
        text += &format!(" (avg {average} objects per buffer)");
    }
    let (size, capacity) = (info.size, info.capacity);
    text += &format!("\n  Sum of buffer sizes: {size} ({} GB)\n", gbytes(size));
    text += &format!(
        "  Sum of buffer capacities: {capacity} ({} GB",
        gbytes(capacity)
    );
    if capacity != 0 {
        let fill = (100.0 * size as f64 / capacity as f64).round();
        text += &format!(", {}% full", six_digits(fill));
    }
    text += &format!(
        ")\nMetadata:\n  All objects have following metadata attributes: {}\n  \
         Some objects have following metadata attributes: {}",
        info.all, info.some
    );
    line(out, &[text.as_bytes()])
}

fn json_file(name: &[u8], file: &File) -> Result<Json> {
    let mut json = vec![
        ("name", Json::text(name)),
        ("format", Json::text(file.format.name().as_bytes())),
        (
            "compression",
            Json::text(file.compression.name().as_bytes()),
        ),
    ];
    if !file.filename.is_empty() {
        json.push(("size", Json::int(file.size()?)));
    }
    Ok(Json::object(json))
}

fn json_bounds(bounds: &Bounds) -> Result<Json> {
    Ok(Json::Array(vec![
        Json::Float(bounds.bottom_left.lon()?),
        Json::Float(bounds.bottom_left.lat()?),
        Json::Float(bounds.top_right.lon()?),
        Json::Float(bounds.top_right.lat()?),
    ]))
}

fn json_header(header: &Header) -> Result<Json> {
    let boxes = header.boxes.iter().map(json_bounds);
    let options = header.options.iter();
    let options: Vec<_> = options.map(|(k, v)| (k.clone(), Json::text(v))).collect();
    let options = if options.is_empty() {
        Json::Null
    } else {
        Json::Object(options)
    };
    Ok(Json::object(vec![
        ("boxes", Json::Array(boxes.collect::<Result<_>>()?)),
        (
            "with_history",
            Json::Bool(header.has_multiple_object_versions),
        ),
        ("option", options),
    ]))
}

fn json_data(info: &Info) -> Result<Json> {
    let mut json = vec![("bbox", json_bounds(&info.bounds)?)];
    if let Some((first, last)) = info.timestamps() {
        let times = vec![
            ("first", Json::text(&time(first))),
            ("last", Json::text(&time(last))),
        ];
        json.push(("timestamp", Json::object(times)));
    }
    json.push(("objects_ordered", Json::Bool(info.is_ordered)));
    if info.is_ordered {
        json.push(("multiple_versions", Json::Bool(info.multiple_versions)));
    }
    if info.crc.is_some() {
        json.push(("crc32", Json::text(info.checksum().as_bytes())));
    }
    let numbers = |number: fn(&Ids) -> Json| {
        let ids = info.ids();
        Json::object(ids.iter().map(|(name, ids)| (*name, number(ids))).collect())
    };
    json.push(("count", numbers(|ids| Json::int(ids.count))));
    json.push(("minid", numbers(|ids| Json::Int(ids.min().into()))));
    json.push(("maxid", numbers(|ids| Json::Int(ids.max().into()))));
    let buffers = vec![
        ("count", Json::int(info.buffers)),
        ("size", Json::int(info.size)),
        ("capacity", Json::int(info.capacity)),
    ];
    json.push(("buffers", Json::object(buffers)));
    let metadata = |metadata| {
        let set = attributes(metadata);
        Json::object(set.map(|(name, set)| (name, Json::Bool(set))).to_vec())
    };
    let all = vec![
        ("all_objects", metadata(info.all)),
        ("some_objects", metadata(info.some)),
    ];
    json.push(("metadata", Json::object(all)));
    Ok(Json::object(json))
}

fn variable_header(name: &[u8], header: &Header, out: &mut dyn Write) -> Result<()> {
    match name {
        b"header.boxes" => {
            for bounds in &header.boxes {
                line(out, &[&bounds_text(bounds)])?;
            }
        }
        b"header.with_history" => {
            line(out, &[yes_no(header.has_multiple_object_versions)])?;
        }
        _ => {
            for (key, value) in header.options.iter() {
                if name.strip_prefix(b"header.option.") == Some(key) {
                    line(out, &[value])?;
                }
            }
        }
    }
    Ok(())
}

/// The value of a variable that needs the data of the file.
fn variable_data(name: &str, info: &Info) -> Option<Vec<u8>> {
    let times = info.timestamps();
    let text = match name {
        "data.bbox" => return Some(bounds_text(&info.bounds)),
        "data.timestamp.first" => return Some(times.map_or(Vec::new(), |t| time(t.0))),
        "data.timestamp.last" => return Some(times.map_or(Vec::new(), |t| time(t.1))),
        "data.objects_ordered" => return Some(yes_no(info.is_ordered).to_vec()),
        "data.multiple_versions" if info.is_ordered => {
            return Some(yes_no(info.multiple_versions).to_vec());
        }
        "data.multiple_versions" => "unknown".into(),
        "data.crc32" => info.checksum(),
        "data.buffers.count" => info.buffers.to_string(),
        "data.buffers.size" => info.size.to_string(),
        "data.buffers.capacity" => info.capacity.to_string(),
        _ => {
            let (group, last) = name.rsplit_once('.')?;
            let metadata = match group {
                "metadata.all_objects" => info.all,
                "metadata.some_objects" => info.some,
                _ => {
                    let ids = info.ids();
                    let ids = ids.iter().find(|ids| ids.0 == last)?.1;
                    return Some(match group {
                        "data.count" => ids.count.to_string().into(),
                        "data.minid" => ids.min().to_string().into(),
                        "data.maxid" => ids.max().to_string().into(),
                        _ => return None,
                    });
                }
            };
            let set = attributes(metadata);
            let is_set = set.iter().find(|attribute| attribute.0 == last)?.1;
            return Some(yes_no(is_set).to_vec());
        }
    };
    Some(text.into_bytes())
}

impl Fileinfo {
    fn show_file(&mut self, file: &File, out: &mut dyn Write) -> Result<()> {
        let name = self.inputs.name();
        match &mut self.format {
            Format::Human => human_file(name, file, out),
            Format::Json(json) => {
                json.push(("file", json_file(name, file)?));
                Ok(())
            }
            Format::Variable(variable) => match variable.as_slice() {
                b"file.name" => line(out, &[name]),
                b"file.format" => line(out, &[file.format.name().as_bytes()]),
                b"file.compression" => line(out, &[file.compression.name().as_bytes()]),
                b"file.size" => line(out, &[file.size()?.to_string().as_bytes()]),
                _ => Ok(()),
            },
        }
    }

    fn show_header(&mut self, header: &Header, out: &mut dyn Write) -> Result<()> {
        match &mut self.format {
            Format::Human => human_header(header, out),
            Format::Json(json) => {
                json.push(("header", json_header(header)?));
                Ok(())
            }
            Format::Variable(name) => variable_header(name, header, out),
        }
    }

    fn show_data(&mut self, header: &Header, info: &Info, out: &mut dyn Write) -> Result<()> {
        match &mut self.format {
            Format::Human => human_data(header, info, out),
            Format::Json(json) => {
                json.push(("data", json_data(info)?));
                Ok(())
            }
            Format::Variable(name) => {
                let name = std::str::from_utf8(name).unwrap_or_default();
                match variable_data(name, info) {
                    Some(value) => line(out, &[&value]),
                    None => Ok(()),
                }
            }
        }
    }

    fn show(&mut self, file: &File, out: &mut dyn Write) -> Result<()> {
        self.show_file(file, out)?;
        let types = if self.extended {
            self.common.types
        } else {
            EntityBits::NOTHING
        };
        // Only the checksum needs all the contents.
        let options = ReaderOptions {
            types,
            tags: if self.crc {
                EntityBits::ALL
            } else {
                EntityBits::NOTHING
            },
            members: self.crc,
            ..ReaderOptions::default()
        };
        let mut reader = Reader::new(file, options)?;
        let header = reader.header()?;
        self.show_header(&header, out)?;
        if self.extended {
            let mut info = Info::new(self.crc);
            let progress = self.common.display_progress(&self.inputs.files);
            let mut bar = ProgressBar::new(reader.file_size(), progress);
            while let Some(buffer) = reader.read()? {
                bar.update(reader.offset());
                info.add(&buffer);
            }
            bar.done();
            self.show_data(&header, &info, out)?;
        }
        reader.close()
    }
}

impl Command for Fileinfo {
    fn common(&self) -> &Common {
        &self.common
    }

    fn show_arguments(&self) {
        let verbose = &self.common.verbose;
        self.inputs.show_single(verbose);
        verbose.line(&[b"  other options:"]);
        self.common.show_object_types();
        verbose.line(&[b"    extended output: ", yes_no(self.extended)]);
        verbose.line(&[b"    calculate CRC: ", yes_no(self.crc)]);
    }

    fn run(&mut self, out: &mut dyn Write) -> Result<bool> {
        for file in self.inputs.files.clone() {
            self.show(&file, out)?;
        }
        if let Format::Json(json) = &mut self.format {
            let text = Json::object(std::mem::take(json)).pretty()?;
            line(out, &[&text])?;
        }
        self.common.verbose.line(&[b"Done."]);
        Ok(true)
    }
}

#[test]
fn numbers_with_six_digits() {
    for (value, text) in [
        (0.0, "0"),
        (0.001, "0.001"),
        (100.0, "100"),
        (1.024, "1.024"),
        (1234.567, "1234.57"),
        (1_234_567.0, "1.23457e+06"),
        (0.000_012, "1.2e-05"),
    ] {
        assert_eq!(six_digits(value), text);
    }
}
