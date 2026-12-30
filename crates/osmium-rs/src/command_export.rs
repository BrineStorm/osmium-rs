// Ported from command_export.cpp.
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
//! The command `export`.

use crate::cmd::{self, Command, Common, Inputs, Setup, output_error, warn_bytes};
use crate::command_add_locations_to_ways::{check_index_type, show_index_types};
use crate::exporter::{
    ATTRIBUTES, ExportOptions, Exporter, Feature, RuleType, Ruleset, UniqueId, area_feature,
    is_geometry_error, line_feature,
};
use crate::json::Json;
use crate::json_parser::{self, JsonError};
use crate::polygon_file::member;
use crate::program_options::{Group, Matches, Options, switch, value, values};
use crate::util::{split, tag_matcher};
use osmium_oxide::buffer::Buffer;
use osmium_oxide::check_order::CheckOrder;
use osmium_oxide::file::{File, path};
use osmium_oxide::location_index::{LocationIndex, NodeLocationsForWays};
use osmium_oxide::multipolygon::{Area, MultipolygonManager, WayAreas, is_multipolygon};
use osmium_oxide::object::{Data, Entity, Object};
use osmium_oxide::progress_bar::ProgressBar;
use osmium_oxide::reader::Reader;
use osmium_oxide::tags_filter::TagsFilter;
use osmium_oxide::types::EntityBits;
use osmium_oxide::{Error, Result};
use std::io::Write;

const DEFAULT_CONFIG: &str = r#"{
    "attributes": {
        "type":      false,
        "id":        false,
        "version":   false,
        "changeset": false,
        "timestamp": false,
        "uid":       false,
        "user":      false,
        "way_nodes": false
    },
    "format_options": {
    },
    "linear_tags":  true,
    "area_tags":    true,
    "exclude_tags": [],
    "include_tags": []
}
"#;

/// The attributes in the order of the verbose output.
const SHOWN_ATTRIBUTES: [(&str, usize); 8] = [
    ("type:      ", 0),
    ("id:        ", 1),
    ("version:   ", 2),
    ("changeset: ", 3),
    ("timestamp: ", 6),
    ("uid:       ", 4),
    ("user:      ", 5),
    ("way_nodes: ", 7),
];

struct CommandExport {
    common: Common,
    inputs: Inputs,
    /// Moved to the exporter when the command runs.
    options: ExportOptions,
    linear: Ruleset,
    area: Ruleset,
    include_tags: Vec<Vec<u8>>,
    exclude_tags: Vec<Vec<u8>>,
    index_type: Vec<u8>,
    output: Vec<u8>,
    format: Vec<u8>,
    geometry_types: GeometryTypes,
    overwrite: bool,
    fsync: bool,
    show_errors: bool,
    stop_on_error: bool,
}

#[derive(Clone, Copy)]
struct GeometryTypes {
    point: bool,
    line: bool,
    polygon: bool,
}

fn command_options() -> Options {
    Options {
        groups: vec![
            Group {
                caption: "COMMAND OPTIONS",
                options: vec![
                    value(
                        "add-unique-id,u",
                        "Add unique id to each feature ('counter' or 'type_id')",
                    ),
                    value("config,c", "Config file"),
                    values("format-option,x", "Output format options"),
                    switch("fsync", "Call fsync after writing file"),
                    value(
                        "geometry-types",
                        "Geometry types that should be written (default: 'point,linestring,polygon')",
                    ),
                    value("index-type,i", "Index type to use").with_default("flex_mem"),
                    switch("keep-untagged,n", "Keep features that don't have any tags"),
                    value("output,o", "Output file (default: STDOUT)"),
                    value(
                        "output-format,f",
                        "Output format (default depends on output file suffix)",
                    ),
                    switch(
                        "overwrite,O",
                        "Allow existing output file to be overwritten",
                    ),
                    switch("print-default-config,C", "Print default config on STDOUT"),
                    switch("show-errors,e", "Output any geometry errors on STDOUT"),
                    switch("stop-on-error,E", "Stop on the first error encountered"),
                    switch("show-index-types,I", "Show available index types"),
                    value(
                        "attributes,a",
                        "Comma-separated list of attributes to add to the output (default: none)",
                    ),
                ],
            },
            cmd::common_options(true),
            cmd::input_options("Format of input file"),
        ],
        positional: vec![cmd::single_input()],
        hidden: Vec::new(),
    }
}

/// The output format from its option or the name of the file.
fn output_format(matches: &Matches) -> Result<Vec<u8>> {
    let name = matches.value("output").unwrap_or_default();
    let dot = name.iter().rposition(|&c| c == b'.');
    let suffix = dot.map_or(&b""[..], |dot| &name[dot + 1..]);
    let format = matches.value("output-format").unwrap_or(suffix);
    let format: &[u8] = match format.to_ascii_lowercase().as_slice() {
        b"json" | b"geojson" => b"geojson",
        b"jsonseq" | b"geojsonseq" => b"geojsonseq",
        b"txt" | b"text" => b"text",
        b"pg" => b"pg",
        _ => {
            return Err(Error::new(
                "Set output format with --output-format or -f to \
                 'geojson', 'geojsonseq', 'pg', or 'text'.",
            ));
        }
    };
    Ok(format.to_vec())
}

fn geometry_types(names: &[u8]) -> Result<GeometryTypes> {
    let mut types = GeometryTypes {
        point: false,
        line: false,
        polygon: false,
    };
    for name in split(names, b',') {
        match name {
            b"point" => types.point = true,
            b"linestring" => types.line = true,
            b"polygon" | b"multipolygon" => types.polygon = true,
            _ => {
                return Err(Error::parts(&[
                    b"Unknown geometry type in --geometry-types option: ",
                    name,
                    b".",
                ]));
            }
        }
    }
    if !types.point && !types.line && !types.polygon {
        return Err(Error::new("No geometry types in --geometry-types option."));
    }
    Ok(types)
}

pub fn setup(args: Vec<Vec<u8>>, out: &mut dyn Write) -> Setup {
    let options = command_options();
    let matches = options.parse(args)?;
    if matches.has("print-default-config") {
        out.write_all(DEFAULT_CONFIG.as_bytes())
            .map_err(output_error)?;
        return Ok(None);
    }
    if matches.has("show-index-types") {
        show_index_types(out)?;
        out.write_all(b"none\n").map_err(output_error)?;
        return Ok(None);
    }
    let usage = "[OPTIONS] OSM-FILE";
    let parsed = Common::with_matches("export", usage, &options, matches, out)?;
    let Some((mut common, matches)) = parsed else {
        return Ok(None);
    };
    common.setup_progress(&matches)?;
    let mut command = CommandExport {
        common,
        inputs: Inputs::single(&matches)?,
        options: ExportOptions::default(),
        linear: Ruleset::default(),
        area: Ruleset::default(),
        include_tags: Vec::new(),
        exclude_tags: Vec::new(),
        index_type: Vec::new(),
        output: matches.value("output").unwrap_or(b"-").to_vec(),
        format: output_format(&matches)?,
        geometry_types: GeometryTypes {
            point: true,
            line: true,
            polygon: true,
        },
        overwrite: matches.has("overwrite"),
        fsync: matches.has("fsync"),
        show_errors: matches.has("show-errors") || matches.has("stop-on-error"),
        stop_on_error: matches.has("stop-on-error"),
    };
    let format_options = &mut command.options.format_options;
    match command.format.as_slice() {
        b"geojsonseq" => format_options.set(b"print_record_separator", b"true"),
        b"pg" => format_options.set(b"tags_type", b"json"),
        _ => {}
    }
    if let Some(name) = matches.value("config") {
        command.read_config(name)?;
    }
    command.options.unique_id = match matches.value("add-unique-id") {
        None => UniqueId::None,
        Some(b"counter") => UniqueId::Counter,
        Some(b"type_id") => UniqueId::TypeId,
        Some(_) => {
            return Err(Error::new(
                "Unknown --add-unique-id, -u setting. Use 'counter' or 'type_id'.",
            ));
        }
    };
    if let Some(names) = matches.value("geometry-types") {
        command.geometry_types = geometry_types(names)?;
    }
    for name in split(matches.value("attributes").unwrap_or_default(), b',') {
        let known = ATTRIBUTES.iter().position(|a| a.as_bytes() == name);
        let Some(at) = known else {
            return Err(Error::parts(&[
                b"Unknown attribute in --attributes option: ",
                name,
                b".",
            ]));
        };
        command.options.attributes[at] = [b"@", name].concat();
    }
    let index_type = matches.value("index-type").unwrap_or(b"flex_mem");
    command.index_type = match index_type {
        b"none" => index_type.to_vec(),
        _ => check_index_type(index_type)?,
    };
    command.options.keep_untagged = matches.has("keep-untagged");
    for option in matches.values("format-option") {
        command.options.format_options.set_pair(option);
    }
    command.options.tags_filter = match (
        command.include_tags.as_slice(),
        command.exclude_tags.as_slice(),
    ) {
        ([], []) => TagsFilter::new(true),
        (include, []) => tags_filter(false, include),
        ([], exclude) => tags_filter(true, exclude),
        _ => {
            return Err(Error::new(
                "Setting both 'include_tags' and 'exclude_tags' is not allowed.",
            ));
        }
    };
    if command.inputs.has_stdin() {
        return Err(Error::new(
            "Can not read from STDIN, because input file has to be read twice.",
        ));
    }
    Ok(Some(Box::new(command)))
}

fn tags_filter(default: bool, expressions: &[Vec<u8>]) -> TagsFilter {
    let mut filter = TagsFilter::new(default);
    for expression in expressions {
        filter.add_rule(!default, tag_matcher(expression));
    }
    filter
}

/// The texts in an array except the empty ones.
fn strings(items: &[Json], key: &str) -> Result<Vec<Vec<u8>>> {
    let mut texts = Vec::new();
    for item in items {
        let Json::String(text) = item else {
            return Err(Error::new(format!(
                "Array elements in '{key}' must be strings."
            )));
        };
        if !text.is_empty() {
            texts.push(text.clone());
        }
    }
    Ok(texts)
}

fn string_array(top: &Json, key: &str) -> Result<Vec<Vec<u8>>> {
    match member(top, key) {
        None => Ok(Vec::new()),
        Some(Json::Array(items)) => strings(items, key),
        Some(_) => Err(Error::new(format!(
            "'{key}' member in top-level object must be array."
        ))),
    }
}

fn ruleset(top: &Json, key: &str) -> Result<Ruleset> {
    let of_type = |rule_type| Ruleset {
        rule_type,
        ..Ruleset::default()
    };
    match member(top, key) {
        None | Some(Json::Null) => Ok(of_type(RuleType::Other)),
        Some(Json::Bool(true)) => Ok(of_type(RuleType::Any)),
        Some(Json::Bool(false)) => Ok(of_type(RuleType::None)),
        Some(Json::Array(items)) if items.is_empty() => {
            warn!(
                "Warning! An empty array for 'linear_tags' or 'area_tags' matches any tags.\n         \
                 Please use 'true' instead of the array."
            );
            Ok(of_type(RuleType::Any))
        }
        Some(Json::Array(items)) => Ok(Ruleset {
            tags: strings(items, key)?,
            ..of_type(RuleType::List)
        }),
        Some(_) => Err(Error::new(format!(
            "'{key}' member in top-level object must be false, true, null, or an array."
        ))),
    }
}

/// The name of an attribute in the output, empty when it is not wanted.
fn attribute_name(attributes: &Json, name: &str) -> Vec<u8> {
    match member(attributes, name) {
        Some(Json::String(text)) => text.clone(),
        Some(Json::Bool(true)) => format!("@{name}").into_bytes(),
        _ => Vec::new(),
    }
}

impl CommandExport {
    fn read_config(&mut self, name: &[u8]) -> Result<()> {
        // A missing file is like an empty one.
        let data = std::fs::read(path(name)).unwrap_or_default();
        let result = match json_parser::parse(&data) {
            Ok(top) => self.parse_config(&top),
            Err(JsonError::Syntax(at, what)) => {
                let place = format!("JSON error at offset {at}: ");
                Err(Error::parts(&[place.as_bytes(), &what]))
            }
            Err(JsonError::Other(error)) => return Err(error),
        };
        if result.is_err() {
            warn_bytes(&[b"Error while reading config file '", name, b"':"]);
        }
        result
    }

    fn parse_config(&mut self, top: &Json) -> Result<()> {
        if !matches!(top, Json::Object(_)) {
            return Err(Error::new("Top-level value must be an object."));
        }
        if let Some(attributes) = member(top, "attributes") {
            if !matches!(attributes, Json::Object(_)) {
                return Err(Error::new("'attributes' member must be an object."));
            }
            self.options.attributes = ATTRIBUTES.map(|name| attribute_name(attributes, name));
        }
        match member(top, "format_options") {
            None => {}
            Some(Json::Object(options)) => {
                for (key, value) in options {
                    self.set_format_option(key, value)?;
                }
            }
            Some(_) => {
                return Err(Error::new("'format_options' member must be an object."));
            }
        }
        self.linear = ruleset(top, "linear_tags")?;
        self.area = ruleset(top, "area_tags")?;
        if self.linear.rule_type == RuleType::Other && self.area.rule_type == RuleType::Other {
            self.linear.rule_type = RuleType::Any;
            self.area.rule_type = RuleType::Any;
        }
        self.include_tags = string_array(top, "include_tags")?;
        self.exclude_tags = string_array(top, "exclude_tags")?;
        Ok(())
    }

    fn set_format_option(&mut self, key: &[u8], value: &Json) -> Result<()> {
        let wrong = |what: &[u8]| {
            let parts = [b"Option value for key '", key, b"' can not be ", what, b"."];
            Err(Error::parts(&parts))
        };
        let text = match value {
            Json::Null => b"false".to_vec(),
            Json::Bool(value) => value.to_string().into_bytes(),
            Json::String(text) => text.clone(),
            Json::Int(value) => value.to_string().into_bytes(),
            Json::Float(value) => format!("{value:.6}").into_bytes(),
            Json::Object(_) => return wrong(b"of type object"),
            Json::Array(_) => return wrong(b"an array"),
        };
        self.options.format_options.set(key, &text);
        Ok(())
    }

    fn show_ruleset(&self, start: &[u8], ruleset: &Ruleset) {
        let text: &[u8] = match ruleset.rule_type {
            RuleType::None => b"none",
            RuleType::Any => b"any",
            RuleType::List => b"one of the following:",
            RuleType::Other => b"if other tag list doesn't match",
        };
        self.common.verbose.line(&[start, text]);
        self.show_tags(&ruleset.tags);
    }

    fn show_tags(&self, tags: &[Vec<u8>]) {
        for tag in tags {
            self.common.verbose.line(&[b"    ", tag]);
        }
    }

    /// Reads the file and writes all features. The end of the output is written
    /// later.
    fn export(&self, handler: &mut Handler) -> Result<()> {
        let verbose = &self.common.verbose;
        let line = |text: &str| verbose.line(&[text.as_bytes()]);
        let mut manager = MultipolygonManager::default();
        line("First pass (of two) through input file (reading relations)...");
        let mut reader = Reader::new(self.inputs.file(), EntityBits::RELATION)?;
        while let Some(buffer) = reader.read()? {
            for entity in buffer.entities {
                if let Entity::Object(relation) = entity
                    && is_multipolygon(&relation)
                {
                    manager.add_relation(relation);
                }
            }
        }
        reader.close()?;
        line("First pass done.");
        line("Second pass (of two) through input file...");

        let mut locations = None;
        let mut file = self.inputs.file().clone();
        if self.index_type != b"none" {
            let index = || LocationIndex::new(&self.index_type);
            let handler = NodeLocationsForWays::new(index()?, index()?, !self.stop_on_error);
            locations = Some(handler);
            // Here the format comes from the name of the file.
            file = File::new(self.inputs.name(), b"");
        }
        let mut check_order = CheckOrder::default();
        let mut reader = Reader::new(&file, EntityBits::ALL)?;
        let is_shown = self.common.display_progress(&self.inputs.files);
        let mut bar = ProgressBar::new(reader.file_size(), is_shown);
        let mut way_areas = WayAreas::default();
        let mut result = Ok(true);
        while matches!(result, Ok(true)) {
            result = reader.read().and_then(|buffer| {
                let Some(buffer) = buffer else {
                    return Ok(false);
                };
                bar.update(reader.offset());
                let mut objects = Vec::with_capacity(buffer.entities.len());
                let located = locate(buffer, &mut check_order, &mut locations, &mut objects);
                way_areas.push(objects);
                located.map(|()| true)
            });
            // What was read before an error is written first.
            let is_end = !matches!(result, Ok(true));
            while let Some((objects, areas)) = way_areas.pop(is_end) {
                let mut areas = areas.into_iter();
                for object in objects {
                    handler.object(&object)?;
                    if matches!(object.data, Data::Way(_)) {
                        let own_area = areas.next().flatten();
                        manager.add_way(object, own_area, &mut |area| handler.area(area))?;
                    }
                }
            }
        }
        result?;
        manager.flush(&mut |area| handler.area(area))?;
        bar.done();
        reader.close()?;
        if let Some(locations) = locations {
            let (positive, negative) = (locations.positive, locations.negative);
            let memory = positive
                .used_memory()
                .saturating_add(negative.used_memory());
            let memory = memory / (1024 * 1024);
            line(&format!(
                "About {memory} MBytes used for node location index (in main memory or on disk)."
            ));
            positive.finish()?;
            negative.finish()?;
        }
        let incomplete = manager.incomplete_relations();
        if self.stop_on_error && incomplete > 0 {
            return Err(Error::geometry(format!(
                "Found {incomplete} incomplete relation(s)"
            )));
        }
        line("Second pass done.");
        Ok(())
    }
}

/// Takes the objects out of a buffer and adds the locations to the ways. After
/// an error `objects` contains the objects before it.
fn locate(
    buffer: Buffer,
    check_order: &mut CheckOrder,
    locations: &mut Option<NodeLocationsForWays>,
    objects: &mut Vec<Object>,
) -> Result<()> {
    for entity in buffer.entities {
        if let Entity::Object(mut object) = entity {
            check_order.check(&object)?;
            if let Some(locations) = locations {
                locations.apply(&mut object)?;
            }
            objects.push(object);
        }
    }
    Ok(())
}

/// Selects the features and counts errors.
struct Handler<'a> {
    command: &'a CommandExport,
    exporter: Exporter,
    out: &'a mut dyn Write,
    errors: u64,
}

impl Handler<'_> {
    fn write(&mut self, feature: Result<Option<Feature>>) -> Result<()> {
        let with_geometry = feature.and_then(|feature| match feature {
            Some(feature) => {
                let geometry = feature.geometry(&mut self.exporter)?;
                Ok(Some((feature, geometry)))
            }
            None => Ok(None),
        });
        match with_geometry {
            Ok(Some((feature, geometry))) => self.exporter.write(&feature, &geometry, self.out),
            Ok(None) => Ok(()),
            Err(error) if is_geometry_error(&error) && !self.command.stop_on_error => {
                self.errors += 1;
                if self.command.show_errors {
                    warn!("Geometry error: {error}");
                }
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    fn object(&mut self, object: &Object) -> Result<()> {
        let command = self.command;
        let keep_untagged = self.exporter.keep_untagged();
        match object.data {
            Data::Node(_) if command.geometry_types.point => {
                let is_wanted = keep_untagged || !object.tags.is_empty();
                self.write(Ok(is_wanted.then_some(Feature::Node(object))))
            }
            Data::Way(_) if command.geometry_types.line => {
                let is_line = || command.linear.matches(&command.area, object, false);
                self.write(line_feature(object, keep_untagged, is_line))
            }
            _ => Ok(()),
        }
    }

    fn area(&mut self, area: &Area) -> Result<()> {
        let command = self.command;
        if !command.geometry_types.polygon {
            return Ok(());
        }
        let is_area = || command.area.matches(&command.linear, &area.object, true);
        self.write(area_feature(area, is_area))
    }
}

impl Command for CommandExport {
    fn common(&self) -> &Common {
        &self.common
    }

    fn show_arguments(&self) {
        let verbose = &self.common.verbose;
        self.inputs.show_single(verbose);
        verbose.line(&[b"  output options:"]);
        verbose.line(&[b"    file name: ", &self.output]);
        verbose.line(&[b"    file format: ", &self.format]);
        verbose.line(&[b"    overwrite: ", cmd::yes_no(self.overwrite)]);
        verbose.line(&[b"    fsync: ", cmd::yes_no(self.fsync)]);
        verbose.line(&[b"  attributes:"]);
        for (title, at) in SHOWN_ATTRIBUTES {
            let name = match self.options.attributes[at].as_slice() {
                b"" => b"(omitted)",
                name => name,
            };
            verbose.line(&[b"    ", title.as_bytes(), name]);
        }
        let mut options = self.options.format_options.iter().peekable();
        if options.peek().is_some() {
            verbose.line(&[b"  output format options:"]);
        }
        for (name, value) in options {
            verbose.line(&[b"    ", name, b" = ", value]);
        }
        self.show_ruleset(b"  linear tags: ", &self.linear);
        self.show_ruleset(b"  area tags:   ", &self.area);
        if !self.include_tags.is_empty() {
            verbose.line(&[b"  include only these tags:"]);
            self.show_tags(&self.include_tags);
        } else if !self.exclude_tags.is_empty() {
            verbose.line(&[b"  exclude these tags:"]);
            self.show_tags(&self.exclude_tags);
        }
        verbose.line(&[b"  other options:"]);
        verbose.line(&[b"    index type: ", &self.index_type]);
        let unique_id: &[u8] = match self.options.unique_id {
            UniqueId::None => b"no",
            UniqueId::Counter => b"counter",
            UniqueId::TypeId => b"type and id",
        };
        verbose.line(&[b"    add unique IDs: ", unique_id]);
        let keep_untagged = cmd::yes_no(self.options.keep_untagged);
        verbose.line(&[b"    keep untagged features: ", keep_untagged]);
    }

    fn run(&mut self, out: &mut dyn Write) -> Result<bool> {
        let options = std::mem::take(&mut self.options);
        let exporter = Exporter::new(
            &self.format,
            &self.output,
            self.overwrite,
            self.fsync,
            options,
        )?;
        for ruleset in [&mut self.linear, &mut self.area] {
            ruleset.filter = match ruleset.rule_type {
                RuleType::None | RuleType::Other => TagsFilter::new(false),
                RuleType::Any => TagsFilter::new(true),
                RuleType::List => tags_filter(false, &ruleset.tags),
            };
        }
        let verbose = &self.common.verbose;
        if verbose.verbose {
            exporter.explain(verbose, &self.output);
        }
        let mut handler = Handler {
            command: self,
            exporter,
            out,
            errors: 0,
        };
        let result = self.export(&mut handler);
        // The end of the output is written even after an error.
        let closed = handler.exporter.close(handler.out);
        result.and(closed)?;
        let line = |text: String| verbose.line(&[text.as_bytes()]);
        line(format!("Wrote {} features.", handler.exporter.count));
        line(format!("Encountered {} errors.", handler.errors));
        self.common.show_memory_used();
        line("Done.".to_string());
        Ok(true)
    }
}
