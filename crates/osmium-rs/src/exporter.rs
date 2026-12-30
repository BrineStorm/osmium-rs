// Ported from export/export_handler.cpp and export/export_format*.cpp.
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
//! Writes the features for `export` as GeoJSON, as text or for PostgreSQL.

use crate::json;
use osmium_oxide::area::Ring;
use osmium_oxide::geometry;
use osmium_oxide::location::Location;
use osmium_oxide::multipolygon::Area;
use osmium_oxide::object::{Data, NodeRef, Object};
use osmium_oxide::options::Options;
use osmium_oxide::string_util::append_opl;
use osmium_oxide::tags_filter::TagsFilter;
use osmium_oxide::types::ItemType;
use osmium_oxide::verbose_output::VerboseOutput;
use osmium_oxide::writer::create_file;
use osmium_oxide::{Error, ErrorKind, Result};
use std::fs::File;
use std::io::{self, Write};

const FLUSH_SIZE: usize = 800 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UniqueId {
    #[default]
    None,
    Counter,
    TypeId,
}

/// The attributes in the order of the output.
pub const ATTRIBUTES: [&str; 8] = [
    "type",
    "id",
    "version",
    "changeset",
    "uid",
    "user",
    "timestamp",
    "way_nodes",
];

const TYPE: usize = 0;
const TIMESTAMP: usize = 6;
const WAY_NODES: usize = 7;

pub struct ExportOptions {
    pub tags_filter: TagsFilter,
    /// The names in the output. Attributes with an empty name are omitted.
    pub attributes: [Vec<u8>; 8],
    pub unique_id: UniqueId,
    pub format_options: Options,
    pub keep_untagged: bool,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            tags_filter: TagsFilter::new(true),
            attributes: Default::default(),
            unique_id: UniqueId::default(),
            format_options: Options::default(),
            keep_untagged: false,
        }
    }
}

enum Format {
    Json { is_sequence: bool, separator: bool },
    Postgres { hstore: bool },
    Text,
}

pub enum Feature<'a> {
    Node(&'a Object),
    Way(&'a Object),
    Area(&'a Area),
}

pub struct Exporter {
    options: ExportOptions,
    format: Format,
    /// `None` for the standard output.
    file: Option<File>,
    fsync: bool,
    buffer: Vec<u8>,
    /// The text of the last feature if it was not written. The formats `text`
    /// and `pg` put it at the end of the output.
    rest: Vec<u8>,
    pub count: u64,
}

fn write_error(error: io::Error) -> Error {
    Error::system("Write failed", &error)
}

fn number(out: &mut Vec<u8>, value: impl Into<i64>) {
    out.extend_from_slice(value.into().to_string().as_bytes());
}

/// A coordinate with at least one digit after the decimal point.
fn json_coordinate(out: &mut Vec<u8>, degrees: f64) {
    let text = format!("{degrees:.7}");
    let short = text.trim_end_matches('0');
    out.extend_from_slice(short.as_bytes());
    if short.ends_with('.') {
        out.push(b'0');
    }
}

fn json_location(out: &mut Vec<u8>, location: Location) -> Result<()> {
    out.push(b'[');
    json_coordinate(out, location.lon()?);
    out.push(b',');
    json_coordinate(out, location.lat()?);
    out.push(b']');
    Ok(())
}

fn json_locations(out: &mut Vec<u8>, nodes: &[NodeRef]) -> Result<()> {
    out.push(b'[');
    for (at, node) in nodes.iter().enumerate() {
        if at > 0 {
            out.push(b',');
        }
        json_location(out, node.location)?;
    }
    out.push(b']');
    Ok(())
}

fn json_rings(out: &mut Vec<u8>, rings: &[Ring]) -> Result<()> {
    out.push(b'[');
    for (at, ring) in rings.iter().enumerate() {
        out.extend_from_slice(match (at, ring.is_outer) {
            (0, _) => b"[",
            (_, true) => b"],[",
            (_, false) => b",",
        });
        json_locations(out, &ring.nodes)?;
    }
    out.extend_from_slice(b"]]");
    Ok(())
}

/// Escapes a text for the command `COPY`.
fn append_postgres(out: &mut Vec<u8>, text: &[u8]) {
    for &c in text {
        match c {
            b'\\' => out.extend_from_slice(b"\\\\"),
            b'\n' => out.extend_from_slice(b"\\n"),
            b'\r' => out.extend_from_slice(b"\\r"),
            b'\t' => out.extend_from_slice(b"\\t"),
            _ => out.push(c),
        }
    }
}

fn append_hstore(out: &mut Vec<u8>, text: &[u8]) {
    out.push(b'"');
    for &c in text {
        if matches!(c, b'"' | b'\\') {
            out.push(b'\\');
        }
        out.push(c);
    }
    out.push(b'"');
}

/// Removes a comma at the end.
fn remove_comma(out: &mut Vec<u8>) {
    if out.last() == Some(&b',') {
        out.pop();
    }
}

impl Feature<'_> {
    fn object(&self) -> &Object {
        match self {
            Self::Node(object) | Self::Way(object) => object,
            Self::Area(area) => &area.object,
        }
    }

    fn unique_id(&self) -> (u8, i64) {
        match self {
            Self::Node(object) => (b'n', object.id),
            Self::Way(object) => (b'w', object.id),
            Self::Area(area) => (b'a', area.id()),
        }
    }

    /// Fails when the geometry has an error, before anything is written to
    /// the output.
    pub fn geometry(&self, exporter: &mut Exporter) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        exporter.start(self);
        let is_text = match exporter.format {
            Format::Json { .. } => {
                self.json_geometry(&mut out)?;
                return Ok(out);
            }
            Format::Postgres { .. } => false,
            Format::Text => true,
        };
        match (self, is_text) {
            (Self::Node(node), _) => {
                if let Data::Node(location) = node.data {
                    if is_text {
                        geometry::wkt_point(&mut out, location)?;
                    } else {
                        geometry::wkb_point(&mut out, location)?;
                    }
                }
            }
            (Self::Way(way), _) => {
                if let Data::Way(nodes) = &way.data {
                    if is_text {
                        geometry::wkt_line(&mut out, way.id, nodes)?;
                    } else {
                        geometry::wkb_line(&mut out, way.id, nodes)?;
                    }
                }
            }
            (Self::Area(area), true) => geometry::wkt_multipolygon(&mut out, &area.rings)?,
            (Self::Area(area), false) => geometry::wkb_multipolygon(&mut out, &area.rings)?,
        }
        Ok(out)
    }

    fn json_geometry(&self, out: &mut Vec<u8>) -> Result<()> {
        out.extend_from_slice(b",\"geometry\":{\"type\":\"");
        match self {
            Self::Area(area) => {
                out.extend_from_slice(b"MultiPolygon\",\"coordinates\":");
                json_rings(out, &area.rings)?;
            }
            Self::Node(object) | Self::Way(object) => match &object.data {
                Data::Node(location) => {
                    out.extend_from_slice(b"Point\",\"coordinates\":");
                    json_location(out, *location)?;
                }
                Data::Way(nodes) => {
                    out.extend_from_slice(b"LineString\",\"coordinates\":");
                    json_locations(out, nodes)?;
                }
                Data::Relation(_) => {}
            },
        }
        out.push(b'}');
        Ok(())
    }

    /// The value of an attribute except the nodes of a way.
    fn attribute(&self, attribute: usize, is_postgres: bool) -> Vec<u8> {
        let object = self.object();
        let mut out = Vec::new();
        match ATTRIBUTES[attribute] {
            "type" => out.extend_from_slice(object.item_type().name().as_bytes()),
            "id" => number(&mut out, object.id),
            "version" => number(&mut out, object.version()),
            "changeset" => number(&mut out, object.changeset),
            "uid" => number(&mut out, object.uid),
            "user" => out.extend_from_slice(&object.user),
            "timestamp" if is_postgres => object.timestamp.append_iso(&mut out),
            "timestamp" => number(&mut out, object.timestamp.0),
            _ => {}
        }
        out
    }

    /// The nodes of a way that is not an area.
    fn way_nodes(&self, separator: &str) -> Option<Vec<u8>> {
        match self {
            Self::Way(way) => match &way.data {
                Data::Way(nodes) => {
                    let ids: Vec<String> = nodes.iter().map(|n| n.id.to_string()).collect();
                    Some(ids.join(separator).into_bytes())
                }
                _ => None,
            },
            _ => None,
        }
    }
}

impl Exporter {
    /// The names of formats are `geojson`, `geojsonseq`, `pg` and `text`.
    pub fn new(
        format: &[u8],
        name: &[u8],
        overwrite: bool,
        fsync: bool,
        options: ExportOptions,
    ) -> Result<Self> {
        let file = match name {
            b"" | b"-" => None,
            _ => Some(create_file(name, overwrite)?),
        };
        let wrong = |name: &[u8], value: &[u8]| {
            let parts = [b"Unknown value for ", name, b" option: '", value, b"'."];
            Err(Error::parts(&parts))
        };
        let mut buffer = Vec::new();
        let format = match format {
            b"geojsonseq" => {
                let value = options.format_options.get("print_record_separator");
                if !matches!(value, b"true" | b"false") {
                    return wrong(b"print_record_separator", value);
                }
                Format::Json {
                    is_sequence: true,
                    separator: value == b"true",
                }
            }
            b"pg" => match options.format_options.get("tags_type") {
                b"hstore" => Format::Postgres { hstore: true },
                b"json" | b"jsonb" => Format::Postgres { hstore: false },
                value => return wrong(b"tags_format", value),
            },
            b"text" => Format::Text,
            _ => {
                buffer.extend_from_slice(b"{\"type\":\"FeatureCollection\",\"features\":[\n");
                Format::Json {
                    is_sequence: false,
                    separator: false,
                }
            }
        };
        Ok(Self {
            options,
            format,
            file,
            fsync,
            buffer,
            rest: Vec::new(),
            count: 0,
        })
    }

    pub fn keep_untagged(&self) -> bool {
        self.options.keep_untagged
    }

    fn flush(&mut self, out: &mut dyn Write) -> Result<()> {
        let result = match &mut self.file {
            Some(file) => file.write_all(&self.buffer),
            None => out.write_all(&self.buffer),
        };
        self.buffer.clear();
        result.map_err(write_error)
    }

    /// Stores the text in front of the geometry in `rest`, because the geometry
    /// can fail.
    fn start(&mut self, feature: &Feature) {
        let separator = match self.format {
            Format::Postgres { .. } => b'\t',
            _ => b' ',
        };
        let mut rest = Vec::new();
        self.unique_id(&mut rest, feature, separator);
        self.rest = rest;
    }

    /// Writes a feature with the geometry from `Feature::geometry`.
    pub fn write(&mut self, feature: &Feature, geometry: &[u8], out: &mut dyn Write) -> Result<()> {
        let mut text = Vec::new();
        let has_tags = match self.format {
            Format::Json { .. } => self.json_feature(&mut text, feature, geometry),
            Format::Postgres { hstore } => {
                self.postgres_feature(&mut text, feature, geometry, hstore)
            }
            Format::Text => self.text_feature(&mut text, feature, geometry),
        };
        let has_tags = match has_tags {
            Ok(has_tags) => has_tags,
            Err(error) => {
                self.rest = text;
                return Err(error);
            }
        };
        if !has_tags && !self.options.keep_untagged {
            self.rest = text;
        } else {
            self.buffer.extend_from_slice(&text);
            match self.format {
                Format::Json { .. } => {}
                Format::Postgres { .. } => self.buffer.push(b'\n'),
                Format::Text => {
                    remove_comma(&mut self.buffer);
                    self.buffer.push(b'\n');
                }
            }
            self.rest.clear();
            self.count += 1;
            if self.buffer.len() > FLUSH_SIZE {
                self.flush(out)?;
            }
        }
        Ok(())
    }

    /// Writes the end of the output.
    pub fn close(&mut self, out: &mut dyn Write) -> Result<()> {
        if let Format::Json { is_sequence, .. } = self.format {
            let end: &[u8] = if is_sequence { b"\n" } else { b"\n]}\n" };
            self.buffer.extend_from_slice(end);
        } else {
            self.buffer.append(&mut self.rest);
        }
        self.flush(out)?;
        match &self.file {
            Some(file) if self.fsync => file
                .sync_all()
                .map_err(|error| Error::system("Fsync failed", &error)),
            _ => Ok(()),
        }
    }

    /// The tags that the filter accepts, without those that have the name of an
    /// attribute.
    fn tags<'a>(&self, object: &'a Object) -> impl Iterator<Item = (&'a [u8], &'a [u8])> {
        object.tags.iter().filter(|(key, value)| {
            let is_attribute = |name: &Vec<u8>| !name.is_empty() && name == key;
            self.options.tags_filter.accepts(key, value)
                && !self.options.attributes.iter().any(is_attribute)
        })
    }

    /// The attributes in the output, as places in `ATTRIBUTES`, and their
    /// names.
    fn attributes(&self) -> impl Iterator<Item = (usize, &[u8])> {
        let names = self.options.attributes.iter().map(Vec::as_slice);
        names.enumerate().filter(|(_, name)| !name.is_empty())
    }

    /// The unique id in the formats `text` and `pg`.
    fn unique_id(&self, out: &mut Vec<u8>, feature: &Feature, separator: u8) {
        match self.options.unique_id {
            UniqueId::None => return,
            UniqueId::Counter => out.extend_from_slice((self.count + 1).to_string().as_bytes()),
            UniqueId::TypeId => {
                let (letter, id) = feature.unique_id();
                out.push(letter);
                number(out, id);
            }
        }
        out.push(separator);
    }

    fn json_feature(&self, out: &mut Vec<u8>, feature: &Feature, geometry: &[u8]) -> Result<bool> {
        let (is_sequence, separator) = match self.format {
            Format::Json {
                is_sequence,
                separator,
            } => (is_sequence, separator),
            _ => (false, false),
        };
        if self.count > 0 {
            out.extend_from_slice(if is_sequence { b"\n" } else { b",\n" });
        }
        if separator {
            out.push(0x1e);
        }
        out.extend_from_slice(b"{\"type\":\"Feature\"");
        match self.options.unique_id {
            UniqueId::None => {}
            UniqueId::Counter => {
                out.extend_from_slice(format!(",\"id\":{}", self.count + 1).as_bytes());
            }
            UniqueId::TypeId => {
                let (letter, id) = feature.unique_id();
                let letter = char::from(letter);
                out.extend_from_slice(format!(",\"id\":\"{letter}{id}\"").as_bytes());
            }
        }
        out.extend_from_slice(geometry);
        out.extend_from_slice(b",\"properties\":{");
        for (attribute, name) in self.attributes() {
            let value = if attribute == WAY_NODES {
                let Some(nodes) = feature.way_nodes(",") else {
                    continue;
                };
                [&b"["[..], &nodes, b"]"].concat()
            } else {
                let value = feature.attribute(attribute, false);
                if attribute == TYPE || ATTRIBUTES[attribute] == "user" {
                    let mut text = Vec::new();
                    json::append_string(&value, &mut text)?;
                    text
                } else {
                    value
                }
            };
            json::append_string(name, out)?;
            out.push(b':');
            out.extend_from_slice(&value);
            out.push(b',');
        }
        let mut has_tags = false;
        for (key, value) in self.tags(feature.object()) {
            has_tags = true;
            json::append_string(key, out)?;
            out.push(b':');
            json::append_string(value, out)?;
            out.push(b',');
        }
        remove_comma(out);
        out.extend_from_slice(b"}}");
        Ok(has_tags)
    }

    fn text_feature(&self, out: &mut Vec<u8>, feature: &Feature, geometry: &[u8]) -> Result<bool> {
        self.unique_id(out, feature, b' ');
        out.extend_from_slice(geometry);
        out.push(b' ');
        for (attribute, name) in self.attributes() {
            if attribute == WAY_NODES {
                // There is no comma after the nodes.
                if let Some(nodes) = feature.way_nodes("/") {
                    out.extend_from_slice(&[name, b"=", &nodes].concat());
                }
                continue;
            }
            let value = feature.attribute(attribute, false);
            out.extend_from_slice(&[name, b"=", &value, b","].concat());
        }
        let mut has_tags = false;
        for (key, value) in self.tags(feature.object()) {
            has_tags = true;
            append_opl(out, key)?;
            out.push(b'=');
            append_opl(out, value)?;
            out.push(b',');
        }
        Ok(has_tags)
    }

    fn postgres_feature(
        &self,
        out: &mut Vec<u8>,
        feature: &Feature,
        geometry: &[u8],
        hstore: bool,
    ) -> Result<bool> {
        self.unique_id(out, feature, b'\t');
        out.extend_from_slice(geometry);
        out.push(b'\t');
        for (attribute, _) in self.attributes() {
            if attribute == WAY_NODES {
                match feature.way_nodes(",") {
                    Some(nodes) => out.extend_from_slice(&[b"{", &nodes[..], b"}"].concat()),
                    None => out.extend_from_slice(b"\\N"),
                }
            } else {
                append_postgres(out, &feature.attribute(attribute, true));
            }
            out.push(b'\t');
        }
        // Here a tag can have the name of an attribute.
        let mut tags = Vec::new();
        for (key, value) in feature.object().tags.iter() {
            if !self.options.tags_filter.accepts(key, value) {
                continue;
            }
            if hstore {
                append_hstore(&mut tags, key);
                tags.extend_from_slice(b"=>");
                append_hstore(&mut tags, value);
            } else {
                json::append_string(key, &mut tags)?;
                tags.push(b':');
                json::append_string(value, &mut tags)?;
            }
            tags.push(b',');
        }
        let has_tags = !tags.is_empty();
        remove_comma(&mut tags);
        if !hstore {
            tags = [b"{", &tags[..], b"}"].concat();
        }
        append_postgres(out, &tags);
        Ok(has_tags)
    }

    /// Shows how to import the file into PostgreSQL.
    pub fn explain(&self, verbose: &VerboseOutput, name: &[u8]) {
        let Format::Postgres { hstore } = self.format else {
            return;
        };
        let line = |text: &str| verbose.line(&[text.as_bytes()]);
        line("");
        line("Create table with something like this:");
        if hstore {
            line("CREATE EXTENSION IF NOT EXISTS hstore;");
        }
        line("CREATE TABLE osmdata (");
        match self.options.unique_id {
            UniqueId::None => {}
            UniqueId::Counter => line("    id        BIGINT PRIMARY KEY,"),
            UniqueId::TypeId => line("    id        TEXT PRIMARY KEY,"),
        }
        line("    geom      GEOMETRY, -- or GEOGRAPHY");
        for (attribute, _) in self.attributes() {
            line(match attribute {
                TYPE => "    osm_type  TEXT,",
                1 => "    osm_id    BIGINT,",
                2 => "    version   INTEGER,",
                3 => "    changeset INTEGER,",
                4 => "    uid       INTEGER,",
                TIMESTAMP => "    timestamp TIMESTAMP (0) WITH TIME ZONE,",
                WAY_NODES => "    way_nodes BIGINT[],",
                _ => "    \"user\"      TEXT,",
            });
        }
        line(if hstore {
            "    tags      hstore"
        } else {
            "    tags      JSONB -- or JSON, or TEXT"
        });
        line(");");
        line("Then load data with something like this:");
        verbose.line(&[b"\\copy osmdata FROM '", name, b"'"]);
        line("");
    }
}

/// Which tags make a closed way a line or an area.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RuleType {
    None,
    #[default]
    Any,
    List,
    Other,
}

#[derive(Default)]
pub struct Ruleset {
    pub rule_type: RuleType,
    pub tags: Vec<Vec<u8>>,
    pub filter: TagsFilter,
}

impl Ruleset {
    pub fn matches(&self, other: &Self, object: &Object, is_area: bool) -> bool {
        match object.tags.get(b"area") {
            Some(b"no") => !is_area,
            Some(b"yes") => is_area,
            _ if self.rule_type == RuleType::Other => !other.filter.accepts_any(&object.tags),
            _ => self.filter.accepts_any(&object.tags),
        }
    }
}

/// Whether the error is only about one feature.
pub fn is_geometry_error(error: &Error) -> bool {
    matches!(error.kind, ErrorKind::Geometry | ErrorKind::InvalidLocation)
}

/// The feature of a way, if it should be a line.
pub fn line_feature<'a>(
    way: &'a Object,
    keep_untagged: bool,
    is_line: impl FnOnce() -> bool,
) -> Result<Option<Feature<'a>>> {
    let Data::Way(nodes) = &way.data else {
        return Ok(None);
    };
    let [first, .., last] = nodes.as_slice() else {
        let id = way.id;
        return Err(Error::geometry(format!(
            "Way with less than two nodes (id={id})"
        )));
    };
    if !first.location.is_set() || !last.location.is_set() {
        return Err(Error::location("invalid location"));
    }
    let is_wanted =
        (way.tags.is_empty() && keep_untagged) || first.location != last.location || is_line();
    Ok(is_wanted.then_some(Feature::Way(way)))
}

/// The feature of an area, if its tags fit.
pub fn area_feature<'a>(
    area: &'a Area,
    is_area: impl FnOnce() -> bool,
) -> Result<Option<Feature<'a>>> {
    if area.object.item_type() == ItemType::Way && !is_area() {
        return Ok(None);
    }
    if area.rings.is_empty() {
        return Err(Error::geometry("Could not build area geometry"));
    }
    Ok(Some(Feature::Area(area)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use osmium_oxide::object::TagsBuilder;

    #[test]
    fn coordinates() {
        for (degrees, expected) in [
            (0.0, "0.0"),
            (10.0, "10.0"),
            (-1.25, "-1.25"),
            (0.000_000_1, "0.0000001"),
        ] {
            let mut out = Vec::new();
            json_coordinate(&mut out, degrees);
            assert_eq!(out, expected.as_bytes());
        }
    }

    fn export(format: &str, configure: impl FnOnce(&mut ExportOptions)) -> String {
        let nodes = [(5, 1), (6, 2)].map(|(id, y)| NodeRef {
            id,
            location: Location::new(10_000_000, y * 10_000_000),
        });
        let mut way = Object::new(Data::Way(Box::new(nodes.to_vec())));
        way.id = 3;
        way.user = b"a\tb"[..].into();
        let mut tags = TagsBuilder::default();
        tags.push(b"k", b"\"v\\ ").unwrap();
        tags.push(b"@id", b"x").unwrap();
        way.tags = tags.take();
        let mut options = ExportOptions::default();
        options.attributes[1] = b"@id".to_vec();
        options.attributes[5] = b"@user".to_vec();
        options.attributes[7] = b"@way_nodes".to_vec();
        configure(&mut options);
        let mut exporter = Exporter::new(format.as_bytes(), b"-", false, false, options).unwrap();
        let mut out = Vec::new();
        let feature = Feature::Way(&way);
        let geometry = feature.geometry(&mut exporter).unwrap();
        exporter.write(&feature, &geometry, &mut out).unwrap();
        exporter.close(&mut out).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn formats() {
        assert_eq!(
            export("text", |_| {}),
            "LINESTRING(1 1,1 2) @id=3,@user=a\tb,@way_nodes=5/6k=\"v\\%20%\n"
        );
        assert_eq!(
            export("geojson", |options| options.unique_id = UniqueId::TypeId),
            "{\"type\":\"FeatureCollection\",\"features\":[\n{\"type\":\"Feature\",\"id\":\"w3\",\
             \"geometry\":{\"type\":\"LineString\",\"coordinates\":[[1.0,1.0],[1.0,2.0]]},\
             \"properties\":{\"@id\":3,\"@user\":\"a\\tb\",\"@way_nodes\":[5,6],\
             \"k\":\"\\\"v\\\\ \"}}\n]}\n"
        );
        let text = export("pg", |options| {
            options.format_options.set(b"tags_type", b"hstore");
        });
        let (geometry, rest) = text.split_once('\t').unwrap();
        assert!(geometry.starts_with("0102000020E610000002000000"));
        let expected = "3\ta\\tb\t{5,6}\t\"k\"=>\"\\\\\"v\\\\\\\\ \",\"@id\"=>\"x\"\n";
        assert_eq!(rest, expected);
    }
}
