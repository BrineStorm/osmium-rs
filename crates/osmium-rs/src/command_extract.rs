// Ported from command_extract.cpp.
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
//! The command `extract`.

use crate::cmd::{self, Command, Common, Inputs, Output, Setup, warn_bytes};
use crate::extract::{Extract, Polygon, Region};
use crate::extract_strategy::Strategy;
use crate::json::Json;
use crate::json_parser;
use crate::option_clean::OptionClean;
use crate::polygon_file::{self, Failure, Kind, Outcome, config, member, number, text};
use crate::program_options::{self, Group, Options, switch, value, values};
use crate::util::{self, parse_box};
use osmium_oxide::area::Rings;
use osmium_oxide::bounds::Bounds;
use osmium_oxide::file::{File, Format, path};
use osmium_oxide::header::Header;
use osmium_oxide::location::Location;
use osmium_oxide::reader::Reader;
use osmium_oxide::types::EntityBits;
use osmium_oxide::{Error, Result, options};
use std::collections::HashSet;
use std::io::Write;

const MAX_EXTRACTS: u32 = 500;

/// The numbers of the extracts have two bytes.
const MAX_MAX_EXTRACTS: u32 = 65_535;

struct CommandExtract {
    common: Common,
    inputs: Inputs,
    output: Output,
    clean: OptionClean,
    extracts: Vec<Extract>,
    options: options::Options,
    config_file: Vec<u8>,
    /// Empty or with a slash at the end.
    directory: Vec<u8>,
    strategy: Vec<u8>,
    with_history: bool,
    set_bounds: bool,
    max_extracts: u32,
}

pub fn setup(args: Vec<Vec<u8>>, out: &mut dyn Write) -> Setup {
    let options = Options {
        groups: vec![
            Group {
                caption: "COMMAND OPTIONS",
                options: vec![
                    value("bbox,b", "Bounding box"),
                    value("config,c", "Config file"),
                    value("directory,d", "Output directory (default: from config)"),
                    values("option,S", "Set strategy option"),
                    value("polygon,p", "Polygon file"),
                    value("strategy,s", "Use named extract strategy").with_default("complete_ways"),
                    switch(
                        "with-history,H",
                        "Input file and output files are history files",
                    ),
                    switch("set-bounds", "Sets bounds (bounding box) in header"),
                    values(
                        "clean",
                        "Clean attribute (version, changeset, timestamp, uid, user)",
                    ),
                ],
            },
            cmd::common_options(true),
            cmd::input_options("Format of input file"),
            cmd::output_options(),
        ],
        positional: vec![cmd::single_input()],
        hidden: vec![
            program_options::number(
                "max-extracts",
                "Maximum number of extracts in the config file, up to 65535",
            )
            .with_default("500")
            .added(),
        ],
    };
    let usage = "--config CONFIG-FILE [OPTIONS] OSM-FILE\n       \
                 {program} extract --bbox LEFT,BOTTOM,RIGHT,TOP [OPTIONS] OSM-FILE\n       \
                 {program} extract --polygon POLYGON-FILE [OPTIONS] OSM-FILE";
    let parsed = Common::parse("extract", usage, &options, args, out)?;
    let Some((mut common, matches)) = parsed else {
        return Ok(None);
    };
    common.setup_progress(&matches)?;
    let mut command = CommandExtract {
        common,
        inputs: Inputs::single(&matches)?,
        output: Output::without_check(&matches),
        clean: OptionClean::new(&matches)?,
        extracts: Vec::new(),
        options: options::Options::default(),
        config_file: matches.value("config").unwrap_or_default().to_vec(),
        directory: Vec::new(),
        strategy: matches
            .value("strategy")
            .unwrap_or(b"complete_ways")
            .to_vec(),
        with_history: matches.has("with-history"),
        set_bounds: matches.has("set-bounds"),
        max_extracts: matches.number("max-extracts").unwrap_or(MAX_EXTRACTS),
    };
    if !(1..=MAX_MAX_EXTRACTS).contains(&command.max_extracts) {
        return Err(Error::new(format!(
            "The --max-extracts option needs a number from 1 to {MAX_MAX_EXTRACTS}."
        )));
    }
    let sources = ["config", "bbox", "polygon"];
    if sources.iter().filter(|name| matches.has(name)).count() > 1 {
        return Err(Error::new(
            "Can only use one of --config/-c, --bbox/-b, or --polygon/-p.",
        ));
    }
    if matches.has("config") {
        if let Some(directory) = matches.value("directory") {
            command.set_directory(directory).map_err(|e| e.error)?;
        }
        if matches.has("output") {
            warn!("WARNING: Ignoring --output/-o option.");
        }
        if matches.has("output-format") {
            warn!("WARNING: Ignoring --output-format/-f option.");
        }
    } else if matches.has("bbox") || matches.has("polygon") {
        if matches.has("directory") {
            warn!("WARNING: Ignoring --directory/-d option.");
        }
        command.output.check()?;
        command.output.file.has_multiple_object_versions |= command.with_history;
        let region = if let Some(bbox) = matches.value("bbox") {
            Region::Box(parse_box(bbox, "--box/-b")?)
        } else {
            let name = matches.value("polygon").unwrap_or_default();
            let rings = polygon_file(b"./", name, b"").map_err(|e| e.error)?;
            Region::Polygon(Polygon::new(rings))
        };
        let extract = Extract::new(command.output.file.clone(), b"", region);
        command.extracts.push(extract);
    }
    for option in matches.values("option") {
        command.options.set_pair(option);
    }
    Ok(Some(Box::new(command)))
}

fn is_absolute(name: &[u8]) -> bool {
    match name {
        [b'/', ..] => true,
        [b'\\', ..] => cfg!(windows),
        // Some other characters are accepted as a drive too.
        [c, b':', ..] => cfg!(windows) && (*c | 0x20 <= b'z' || *c >= 0x80),
        _ => false,
    }
}

/// The part of the name after the first dot.
fn suffix(name: &[u8]) -> &[u8] {
    let slash = name.iter().rposition(|&c| c == b'/').unwrap_or(0);
    let dot = name[slash..].iter().position(|&c| c == b'.');
    dot.map_or(b"", |dot| &name[slash + dot + 1..])
}

/// Reads a file with a polygon. If `file_type` is empty, the type comes from
/// the name.
fn polygon_file(directory: &[u8], name: &[u8], file_type: &[u8]) -> Outcome<Rings> {
    if name.is_empty() {
        return config("Missing 'file_name' in '(multi)polygon' object.");
    }
    let name = if is_absolute(name) {
        name.to_vec()
    } else {
        [directory, name].concat()
    };
    let detected: &[u8] = if !file_type.is_empty() {
        file_type
    } else if name.ends_with(b".poly") {
        b"poly"
    } else if name.ends_with(b".json") || name.ends_with(b".geojson") {
        b"geojson"
    } else if File::new(b"", suffix(&name)).format != Format::Unknown {
        b"osm"
    } else {
        b""
    };
    match detected {
        b"osm" => polygon_file::osm_file(&name),
        b"geojson" => polygon_file::geojson_file(&name),
        b"poly" => polygon_file::poly_file(&name),
        b"" => {
            config("Could not autodetect file type in '(multi)polygon' object. Add a 'file_type'.")
        }
        _ => {
            let parts = [
                b"Unknown file type: '",
                detected,
                b"' in '(multi)polygon.file_type'",
            ];
            config(parts.concat())
        }
    }
}

fn check_coordinate(value: f64, limit: f64) -> Outcome<()> {
    if (-limit..=limit).contains(&value) {
        return Ok(());
    }
    config(format!("Invalid coordinate in bbox: {value:.6}."))
}

fn json_box(value: &Json) -> Outcome<Bounds> {
    match value {
        Json::Array(items) => {
            let [a, b, c, d] = items.as_slice() else {
                return config("'bbox' must be an array with exactly four elements.");
            };
            let (Some(a), Some(b), Some(c), Some(d)) = (number(a), number(b), number(c), number(d))
            else {
                return config("'bbox' array elements must be numbers.");
            };
            for (value, limit) in [(a, 180.0), (b, 90.0), (c, 180.0), (d, 90.0)] {
                check_coordinate(value, limit)?;
            }
            let mut bounds = Bounds::default();
            bounds.extend(Location::from_degrees(a, b));
            bounds.extend(Location::from_degrees(c, d));
            Ok(bounds)
        }
        Json::Object(_) => {
            let side = |name| member(value, name);
            let (Some(left), Some(right), Some(top), Some(bottom)) =
                (side("left"), side("right"), side("top"), side("bottom"))
            else {
                return config(
                    "Need 'left', 'right', 'top', and 'bottom' members in 'bbox' object.",
                );
            };
            let (Some(left), Some(right), Some(top), Some(bottom)) =
                (number(left), number(right), number(top), number(bottom))
            else {
                return config("Members in 'bbox' object must be numbers.");
            };
            for (value, limit) in [(left, 180.0), (right, 180.0), (top, 90.0), (bottom, 90.0)] {
                check_coordinate(value, limit)?;
            }
            let bottom_left = Location::from_degrees(left, bottom);
            let top_right = Location::from_degrees(right, top);
            if bottom_left.x >= top_right.x || bottom_left.y >= top_right.y {
                return config("Need 'left' < 'right' and 'bottom' < 'top' in 'bbox' object.");
            }
            Ok(Bounds {
                bottom_left,
                top_right,
            })
        }
        _ => config("'bbox' member is not an array or object."),
    }
}

impl CommandExtract {
    fn set_directory(&mut self, directory: &[u8]) -> Outcome<()> {
        if !std::fs::metadata(path(directory)).is_ok_and(|data| data.is_dir()) {
            let message = b"Output directory is missing or not accessible: ";
            return config([message, directory].concat());
        }
        self.directory = directory.to_vec();
        if !directory.ends_with(b"/") {
            self.directory.push(b'/');
        }
        Ok(())
    }

    fn json_region(&self, item: &Json) -> Outcome<Region> {
        if let Some(bbox) = member(item, "bbox") {
            return Ok(Region::Box(json_box(bbox)?));
        }
        let from_file = |value: &Json| {
            let slash = self.config_file.iter().rposition(|&c| c == b'/');
            let directory = &self.config_file[..slash.map_or(0, |at| at + 1)];
            let (name, file_type) = (text(value, "file_name")?, text(value, "file_type")?);
            polygon_file(directory, name, file_type)
        };
        let rings = if let Some(polygon) = member(item, "polygon") {
            match polygon {
                Json::Array(items) => polygon_file::json_polygon(items)?,
                Json::Object(_) => from_file(polygon)?,
                _ => return config("Polygon must be an object or array."),
            }
        } else if let Some(multipolygon) = member(item, "multipolygon") {
            match multipolygon {
                Json::Array(items) => polygon_file::json_multipolygon(items)?,
                Json::Object(_) => from_file(multipolygon)?,
                _ => return config("Multipolygon must be an object or array."),
            }
        } else {
            return config(
                "Missing geometry for extract. Need 'bbox', 'polygon', or 'multipolygon'.",
            );
        };
        Ok(Region::Polygon(Polygon::new(rings)))
    }

    fn json_extract(&self, item: &Json, output: &mut Vec<u8>) -> Outcome<Extract> {
        if !matches!(item, Json::Object(_)) {
            return config("Members in 'extracts' array must be objects.");
        }
        *output = text(item, "output")?.to_vec();
        if output.is_empty() {
            return config("Missing 'output' field for extract.");
        }
        let verbose = &self.common.verbose;
        verbose.line(&[b"    Looking at extract '", output, b"'..."]);
        let format = text(item, "output_format")?;
        let description = text(item, "description")?;
        let mut file = File::new(&[&self.directory[..], output].concat(), format);
        if self.with_history {
            file.has_multiple_object_versions = true;
        } else if file.has_multiple_object_versions {
            return config(
                "Looks like you are trying to write a history file, \
                 but option --with-history is not set.",
            );
        }
        let mut extract = Extract::new(file, description, self.json_region(item)?);
        match member(item, "output_header") {
            None => {}
            Some(Json::Object(options)) => {
                for (name, value) in options {
                    let option = match value {
                        Json::Null => [name, &b"!"[..]].concat(),
                        Json::String(value) => [name, &b"="[..], value].concat(),
                        _ => {
                            return config(
                                "Values in 'output_header' object must be strings or null.",
                            );
                        }
                    };
                    extract.header_options.push(option);
                }
            }
            Some(_) => return config("Optional 'output_header' field must be an object."),
        }
        Ok(extract)
    }

    fn parse_config(&mut self) -> Outcome<()> {
        // A missing file is like an empty one.
        let data = std::fs::read(path(&self.config_file)).unwrap_or_default();
        let top = json_parser::parse(&data)
            .map_err(|error| polygon_file::json_failure(&self.config_file, error))?;
        if !matches!(top, Json::Object(_)) {
            return config("Top-level value must be an object.");
        }
        let directory = text(&top, "directory")?;
        if !directory.is_empty() && self.directory.is_empty() {
            let verbose = &self.common.verbose;
            verbose.line(&[b"  Directory set to '", directory, b"'."]);
            self.set_directory(directory)?;
        }
        let items = match member(&top, "extracts") {
            Some(Json::Array(items)) => items,
            Some(_) => return config("'extracts' member in top-level object must be array."),
            None => return config("Missing 'extracts' member in top-level object."),
        };
        let line = b"  Reading extracts from config file...";
        self.common.verbose.line(&[line]);
        for (at, item) in items.iter().enumerate() {
            let mut output = Vec::new();
            let extract = self.json_extract(item, &mut output);
            let extract = extract.map_err(|failure| explain_extract(failure, at + 1, &output))?;
            self.extracts.push(extract);
        }
        self.common.verbose.line(&[]);
        Ok(())
    }

    /// Files that are opened again for every write need different names.
    fn check_names(&self) -> Result<()> {
        let mut names = HashSet::new();
        for extract in &self.extracts {
            let name = &extract.file.filename[..];
            if !names.insert(name) {
                let text = [b"Two extracts have the same output file '", name, b"'."];
                return Err(Error::parts(&text));
            }
        }
        Ok(())
    }

    fn show_extracts(&self) -> Result<()> {
        let verbose = &self.common.verbose;
        verbose.line(&[b"Extracts:"]);
        for (at, extract) in self.extracts.iter().enumerate() {
            let number = format!("[{:02}] Output:      ", at + 1);
            verbose.line(&[number.as_bytes(), &extract.file.filename]);
            let format = extract.file.format.name();
            verbose.line(&[b"     Format:      ", format.as_bytes()]);
            verbose.line(&[b"     Description: ", &extract.description]);
            for (at, option) in extract.header_options.iter().enumerate() {
                let start = if at == 0 { "     Header opts: " } else { "" };
                verbose.line(&[format!("{start:18}").as_bytes(), option]);
            }
            let mut envelope = Vec::new();
            extract.envelope().append(&mut envelope);
            verbose.line(&[b"     Envelope:    ", &envelope]);
            let region_type = extract.region_type();
            verbose.line(&[b"     Type:        ", region_type.as_bytes()]);
            verbose.line(&[b"     Geometry:    ", &extract.region_text()?]);
        }
        verbose.line(&[]);
        Ok(())
    }

    /// The header for all output files and that of the input file.
    fn headers(&self) -> Result<(Header, Header)> {
        let mut header = Header::default();
        let mut input = Header::default();
        let file = self.inputs.file();
        if file.filename.is_empty() {
            self.output.setup_header(&mut header, None);
        } else {
            let mut reader = Reader::new(file, EntityBits::NOTHING)?;
            input = reader.header()?;
            self.output.setup_header(&mut header, Some(&input));
            reader.close()?;
        }
        header.options.set(b"sorting", b"Type_then_ID");
        header.has_multiple_object_versions |= self.with_history;
        Ok((header, input))
    }
}

/// Says which extract has the error.
fn explain_extract(mut failure: Failure, number: usize, output: &[u8]) -> Failure {
    let kind = match failure.kind {
        Kind::Config => {
            let start = format!("In extract {number}: ");
            let message = [start.as_bytes(), &failure.error.message].concat();
            failure.error = Error::new(message);
            return failure;
        }
        Kind::Poly => "poly",
        Kind::GeoJson => "GeoJSON",
        Kind::Osm => "OSM",
        Kind::Other => return failure,
    };
    let start = format!("Error while reading {kind} file for extract {number} (");
    warn_bytes(&[start.as_bytes(), output, b"):"]);
    failure
}

impl Command for CommandExtract {
    fn common(&self) -> &Common {
        &self.common
    }

    fn show_arguments(&self) {
        let verbose = &self.common.verbose;
        self.inputs.show_single(verbose);
        self.output.show(verbose);
        verbose.line(&[b"  strategy options:"]);
        verbose.line(&[b"    strategy: ", &self.strategy]);
        verbose.line(&[b"    with history: ", cmd::yes_no(self.with_history)]);
        verbose.line(&[b"  other options:"]);
        verbose.line(&[b"    config file: ", &self.config_file]);
        verbose.line(&[b"    output directory: ", &self.directory]);
        let clean = self.clean.to_string();
        verbose.line(&[b"    attributes to clean: ", clean.as_bytes()]);
        verbose.line(&[]);
    }

    fn run(&mut self, _out: &mut dyn Write) -> Result<bool> {
        if !self.config_file.is_empty() {
            self.common.verbose.line(&[b"Reading config file..."]);
            if let Err(failure) = self.parse_config() {
                if failure.kind == Kind::Config {
                    let name = &self.config_file;
                    warn_bytes(&[b"Error while reading config file '", name, b"':"]);
                }
                return Err(failure.error);
            }
        }
        if self.extracts.is_empty() {
            return Err(Error::new(
                "No extract specified in config file or on the command line.",
            ));
        }
        if self.extracts.len() > self.max_extracts as usize {
            return Err(Error::new(format!(
                "Too many extracts specified in config file (Maximum: {}).",
                self.max_extracts
            )));
        }
        let are_many = self.extracts.len() > MAX_EXTRACTS as usize;
        if are_many {
            self.check_names()?;
        }
        self.show_extracts()?;
        if self.output.overwrites() {
            let outputs = self
                .extracts
                .iter()
                .map(|extract| &extract.file.filename[..]);
            util::check_outputs(outputs, [&self.inputs.file().filename])?;
        }
        let strategy = Strategy::new(&self.strategy, &self.options, self.with_history)?;
        strategy.show_arguments(&self.common.verbose);
        let (header, input) = self.headers()?;
        for extract in &mut self.extracts {
            let mut header = header.clone();
            if self.set_bounds {
                header.boxes.push(extract.envelope());
            }
            cmd::set_header_options(&mut header, &input, &extract.header_options);
            let writer = if are_many {
                self.output.open_one_of_many(&extract.file, header)?
            } else {
                self.output.open_file(&extract.file, header)?
            };
            extract.open(writer, &self.clean);
        }
        let is_shown = self.common.display_progress(&self.inputs.files);
        let verbose = &self.common.verbose;
        strategy.run(verbose, is_shown, self.inputs.file(), &mut self.extracts)?;
        self.extracts.iter_mut().for_each(Extract::prepare_close);
        for extract in &mut self.extracts {
            extract.close()?;
        }
        self.common.show_memory_used();
        verbose.line(&[b"Done."]);
        Ok(true)
    }
}
