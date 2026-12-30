// Ported from extract/geojson_file_parser.cpp, extract/geometry_util.cpp,
// extract/osm_file_parser.cpp and extract/poly_file_parser.cpp.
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
//! Reads polygons from files in the formats GeoJSON, poly and OSM.

use crate::json::Json;
use crate::json_parser::{self, JsonError};
use osmium_oxide::area::{self, Ring, Rings};
use osmium_oxide::check_order::CheckOrder;
use osmium_oxide::file::{File, path};
use osmium_oxide::location::Location;
use osmium_oxide::location_index::{LocationIndex, NodeLocationsForWays};
use osmium_oxide::multipolygon::{WayCollector, is_closed_way, is_multipolygon, relation_rings};
use osmium_oxide::object::{Data, Entity, NodeRef};
use osmium_oxide::reader::Reader;
use osmium_oxide::types::EntityBits;
use osmium_oxide::{Error, ErrorKind};

/// The kinds of errors that are reported in different ways.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Config,
    Poly,
    GeoJson,
    /// An error while an OSM file is read.
    Osm,
    Other,
}

#[derive(Debug)]
pub struct Failure {
    pub kind: Kind,
    pub error: Error,
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Self {
            kind: Kind::Other,
            error,
        }
    }
}

pub type Outcome<T> = Result<T, Failure>;

fn fail<T>(kind: Kind, message: impl Into<Vec<u8>>) -> Outcome<T> {
    Err(Failure {
        kind,
        error: Error::new(message),
    })
}

/// An error in the arguments or the config file.
pub fn config<T>(message: impl Into<Vec<u8>>) -> Outcome<T> {
    fail(Kind::Config, message)
}

fn read(name: &[u8], end: &str) -> Outcome<Vec<u8>> {
    use std::io::Read;
    let Ok(mut file) = std::fs::File::open(path(name)) else {
        return config([b"Could not open file '", name, b"'", end.as_bytes()].concat());
    };
    let mut data = Vec::new();
    // An error while reading ends the text.
    let _ = file.read_to_end(&mut data);
    Ok(data)
}

fn invalid_location<T>(lon: f64, lat: f64) -> Outcome<T> {
    config(format!(
        "Invalid location in boundary (multi)polygon: ({lon:.6}, {lat:.6})."
    ))
}

/// Whether the ring goes counter-clockwise.
fn is_ccw(points: &[(f64, f64)]) -> bool {
    let areas = points
        .windows(2)
        .map(|p| (p[0].0 * p[1].1) - (p[1].0 * p[0].1));
    areas.fold(0.0, |sum, area| sum + area) > 0.0
}

/// Outer rings go counter-clockwise and inner rings clockwise.
fn ring(is_outer: bool, points: &[(f64, f64)], mut nodes: Vec<Location>) -> Ring {
    if is_ccw(points) != is_outer {
        nodes.reverse();
    }
    let node = |location| NodeRef { id: 0, location };
    Ring {
        is_outer,
        nodes: nodes.into_iter().map(node).collect(),
    }
}

/// The member of an object. `None` if it is missing or the value is not an
/// object.
pub fn member<'a>(value: &'a Json, name: &str) -> Option<&'a Json> {
    let Json::Object(members) = value else {
        return None;
    };
    let member = members.iter().find(|member| member.0 == name.as_bytes());
    member.map(|member| &member.1)
}

/// The text of a member, which is empty when it is not there.
pub fn text<'a>(value: &'a Json, name: &str) -> Outcome<&'a [u8]> {
    match member(value, name) {
        None => Ok(b""),
        Some(Json::String(text)) => Ok(text),
        Some(_) => config(format!("Value for name '{name}' must be a string.")),
    }
}

pub fn number(value: &Json) -> Option<f64> {
    match value {
        Json::Int(value) => Some(*value as f64),
        Json::Float(value) => Some(*value),
        _ => None,
    }
}

fn coordinates(value: &Json) -> Outcome<(f64, f64)> {
    let Json::Array(items) = value else {
        return config("Coordinates must be an array.");
    };
    let [lon, lat] = items.as_slice() else {
        return config("Coordinates array must have exactly two elements.");
    };
    match (number(lon), number(lat)) {
        (Some(lon), Some(lat)) => Ok((lon, lat)),
        _ => config("Coordinates array must contain numbers."),
    }
}

fn json_ring(value: &Json, is_outer: bool) -> Outcome<Ring> {
    let Json::Array(items) = value else {
        return config("Ring must be an array.");
    };
    if items.len() < 3 {
        return config("Ring must contain at least three coordinate pairs.");
    }
    let mut points = Vec::with_capacity(items.len());
    for item in items {
        points.push(coordinates(item)?);
    }
    if is_ccw(&points) != is_outer {
        points.reverse();
    }
    let mut nodes = Vec::with_capacity(points.len());
    for &(lon, lat) in &points {
        let location = Location::from_degrees(lon, lat);
        if !location.valid() {
            return invalid_location(lon, lat);
        }
        nodes.push(NodeRef { id: 0, location });
    }
    Ok(Ring { is_outer, nodes })
}

/// Reads the array with the rings of a polygon.
pub fn json_polygon(items: &[Json]) -> Outcome<Rings> {
    if items.is_empty() {
        return config("Polygon must contain at least one ring.");
    }
    let rings = items.iter().enumerate();
    rings.map(|(at, item)| json_ring(item, at == 0)).collect()
}

/// Reads an array with the arrays of polygons.
pub fn json_multipolygon(items: &[Json]) -> Outcome<Rings> {
    if items.is_empty() {
        return config("Multipolygon must contain at least one polygon array.");
    }
    let mut rings = Vec::new();
    for item in items {
        let Json::Array(polygon) = item else {
            return config("Polygon must be an array.");
        };
        rings.extend(json_polygon(polygon)?);
    }
    Ok(rings)
}

/// The error for a file with a wrong syntax.
pub fn json_failure(name: &[u8], error: JsonError) -> Failure {
    match error {
        JsonError::Syntax(at, what) => {
            let place = format!("':\nJSON error at offset {at} : ");
            Failure {
                kind: Kind::GeoJson,
                error: Error::parts(&[b"In file '", name, place.as_bytes(), &what]),
            }
        }
        JsonError::Other(error) => error.into(),
    }
}

fn geojson(name: &[u8], text_of_file: &[u8]) -> Outcome<Rings> {
    fn error<T>(name: &[u8], message: &str) -> Outcome<T> {
        let message = [b"In file '", name, b"':\n", message.as_bytes()].concat();
        fail(Kind::GeoJson, message)
    }
    fn array<'a>(name: &[u8], geometry: &'a Json) -> Outcome<&'a [Json]> {
        match member(geometry, "coordinates") {
            Some(Json::Array(items)) => Ok(items),
            Some(_) => error(
                name,
                "Expected 'geometry.coordinates' value to be an array.",
            ),
            None => error(name, "Missing 'coordinates' name in 'geometry' object."),
        }
    }
    let feature = |value: &Json| {
        let geometry = match member(value, "geometry") {
            Some(geometry @ Json::Object(_)) => geometry,
            Some(_) => return error(name, "Expected 'geometry' value to be an object."),
            None => return error(name, "Missing 'geometry' name."),
        };
        match text(geometry, "type")? {
            b"" => error(name, "Missing 'geometry.type'."),
            b"Polygon" => json_polygon(array(name, geometry)?),
            b"MultiPolygon" => json_multipolygon(array(name, geometry)?),
            _ => error(
                name,
                "Expected 'geometry.type' value to be 'Polygon' or 'MultiPolygon'.",
            ),
        }
    };
    let top = json_parser::parse(text_of_file).map_err(|e| json_failure(name, e))?;
    if !matches!(top, Json::Object(_)) {
        return error(name, "Top-level value must be an object.");
    }
    match text(&top, "type")? {
        b"" => error(
            name,
            "Expected 'type' name with the value 'Feature', 'FeatureCollection', 'Polygon', \
             or 'MultiPolygon'.",
        ),
        b"Polygon" => json_polygon(array(name, &top)?),
        b"MultiPolygon" => json_multipolygon(array(name, &top)?),
        b"Feature" => feature(&top),
        b"FeatureCollection" => {
            let first = match member(&top, "features") {
                Some(Json::Array(features)) => features.first(),
                Some(_) => return error(name, "Expected 'features' value to be an array."),
                None => return error(name, "Missing 'features' name."),
            };
            match first {
                Some(first @ Json::Object(_)) if text(first, "type")? == b"Feature" => {
                    feature(first)
                }
                Some(Json::Object(_)) => error(name, "Expected 'type' value to be 'Feature'."),
                Some(_) => error(name, "Expected values of 'features' array to be a objects."),
                None => config("Features array must contain at least one polygon."),
            }
        }
        _ => error(name, "Expected 'type' value to be 'Feature'."),
    }
}

/// Reads the first polygon of a GeoJSON file.
pub fn geojson_file(name: &[u8]) -> Outcome<Rings> {
    let data = read(name, ".")?;
    geojson(name, &data).map_err(|mut failure| {
        if failure.kind == Kind::Config {
            failure.kind = Kind::GeoJson;
        }
        failure
    })
}

/// Reads a number at the start of the text like a C++ stream.
fn stream_number(text: &[u8]) -> Option<(f64, &[u8])> {
    let is_space = |c: &u8| matches!(c, b' ' | 9..=13);
    let text = &text[text.iter().take_while(|&c| is_space(c)).count()..];
    let (mut has_digit, mut has_point, mut has_exponent) = (false, false, false);
    let mut end = 0;
    while let Some(&c) = text.get(end) {
        match c {
            b'0'..=b'9' => has_digit = true,
            b'.' if !has_point && !has_exponent => has_point = true,
            b'e' | b'E' if has_digit && !has_exponent => has_exponent = true,
            b'+' | b'-' if end == 0 || matches!(text[end - 1], b'e' | b'E') => {}
            _ => break,
        }
        end += 1;
    }
    let value: f64 = std::str::from_utf8(&text[..end]).ok()?.parse().ok()?;
    value.is_finite().then_some((value, &text[end..]))
}

/// Reads the polygons of a file in the format poly.
pub fn poly_file(name: &[u8]) -> Outcome<Rings> {
    let data = read(name, "")?;
    let lines = data.split(|&c| c == b'\n').filter(|line| !line.is_empty());
    let lines: Vec<&[u8]> = lines.map(|l| l.strip_suffix(b"\r").unwrap_or(l)).collect();
    if lines.is_empty() {
        return fail(Kind::Poly, [b"File '", name, b"' is empty."].concat());
    }
    let error = |line: usize, message: &str| {
        let place = format!("' on line {}:\n{message}", line + 1);
        fail(Kind::Poly, [b"In file '", name, place.as_bytes()].concat())
    };
    let mut rings = Vec::new();
    let mut at = 0;
    'polygons: while at < lines.len() {
        // The first line is a name.
        at += 1;
        while at < lines.len() {
            if lines[at] == b"END" {
                at += 1;
                if at == 2 {
                    return error(at, "Need at least one ring in (multi)polygon.");
                }
                continue 'polygons;
            }
            let is_outer = lines[at].first() != Some(&b'!');
            at += 1;
            let mut nodes: Vec<Location> = Vec::new();
            while at < lines.len() {
                if lines[at] == b"END" {
                    if nodes.len() < 3 {
                        return error(at, "Expected at least three lines with coordinates.");
                    }
                    if nodes.first() != nodes.last() {
                        nodes.push(nodes[0]);
                    }
                    let mut points = Vec::with_capacity(nodes.len());
                    for node in &nodes {
                        points.push((node.lon()?, node.lat()?));
                    }
                    rings.push(ring(is_outer, &points, std::mem::take(&mut nodes)));
                    at += 1;
                    break;
                }
                let lon = stream_number(lines[at]);
                let both = lon.and_then(|(lon, rest)| Some((lon, stream_number(rest)?.0)));
                let Some((lon, lat)) = both else {
                    return error(at, "Expected coordinates or 'END' to end the ring.");
                };
                let location = Location::from_degrees(lon, lat);
                if !location.valid() {
                    return invalid_location(lon, lat);
                }
                nodes.push(location);
                at += 1;
            }
        }
        return error(at - 1, "Expected 'END' for end of (multi)polygon.");
    }
    Ok(rings)
}

fn osm(name: &[u8]) -> Outcome<Rings> {
    let file = File::new(name, b"");
    let mut collector = WayCollector::default();
    let mut reader = Reader::new(&file, EntityBits::RELATION)?;
    while let Some(buffer) = reader.read()? {
        for entity in buffer.entities {
            if let Entity::Object(object) = entity
                && is_multipolygon(&object)
            {
                collector.add_relation(object);
            }
        }
    }
    reader.close()?;

    let in_file = |start: &str| [start.as_bytes(), name, b"'."].concat();
    let missing = || config(in_file("Missing node in boundary (multi)polygon in '"));
    let index = || LocationIndex::new(b"sparse_mem_array");
    let mut locations = NodeLocationsForWays::new(index()?, index()?, false);
    let mut check_order = CheckOrder::default();
    let mut rings = Vec::new();
    let mut reader = Reader::new(&file, EntityBits::ALL)?;
    loop {
        let buffer = match reader.read() {
            Ok(Some(buffer)) => buffer,
            Ok(None) => break,
            Err(error) if error.kind == ErrorKind::InvalidLocation => {
                return config(in_file("Invalid location in boundary (multi)polygon in '"));
            }
            Err(error) => return Err(error.into()),
        };
        for entity in buffer.entities {
            let Entity::Object(mut object) = entity else {
                continue;
            };
            if locations.apply(&mut object).is_err() {
                return missing();
            }
            let Data::Way(nodes) = &object.data else {
                continue;
            };
            check_order.check(&object)?;
            if collector.is_wanted(object.id) {
                collector.add_way(object, |relation, ways| {
                    rings.extend(relation_rings(relation, ways).unwrap_or_default());
                });
            } else if is_closed_way(nodes) {
                rings.extend(area::rings_from_way(nodes).unwrap_or_default());
            }
        }
    }
    reader.close()?;
    if rings.is_empty() {
        return Err(Error::new("No areas found in the OSM file.").into());
    }
    Ok(rings)
}

/// Reads all areas of an OSM file.
pub fn osm_file(name: &[u8]) -> Outcome<Rings> {
    osm(name).map_err(|failure| {
        let error = failure.error;
        let is_value = matches!(error.kind, ErrorKind::InvalidLocation | ErrorKind::Value);
        if failure.kind != Kind::Other || is_value {
            return Failure { error, ..failure };
        }
        Failure {
            kind: Kind::Osm,
            error: Error::parts(&[b"While reading file '", name, b"':\n", &error.message]),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The kind of the error or the first location and the type of all rings.
    fn check(outcome: Outcome<Rings>) -> Result<Vec<(f64, bool)>, Kind> {
        let first = |ring: &Ring| (ring.nodes[0].location.lon().unwrap(), ring.is_outer);
        let rings = outcome.map_err(|failure| failure.kind)?;
        Ok(rings.iter().map(first).collect())
    }

    fn name(file: &str) -> Vec<u8> {
        let root = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../upstream/osmium-tool/test/extract/"
        );
        format!("{root}{file}").into_bytes()
    }

    // The cases are those of test/extract/test_unit.cpp.
    #[test]
    fn poly_files() {
        let read = |file| check(poly_file(&name(file)));
        assert_eq!(read("missing.poly"), Err(Kind::Config));
        for file in [
            "empty.poly",
            "one-line.poly",
            "two-line.poly",
            "missing-end-ring.poly",
            "missing-end-polygon.poly",
        ] {
            assert_eq!(read(file), Err(Kind::Poly), "{file}");
        }
        let (outer, inner, other) = ((10.0, true), (11.0, false), (20.0, true));
        assert_eq!(read("polygon-one-outer.poly"), Ok(vec![outer]));
        assert_eq!(read("polygon-crlf.poly"), Ok(vec![outer]));
        assert_eq!(read("polygon-two-outer.poly"), Ok(vec![outer, other]));
        assert_eq!(read("polygon-outer-inner.poly"), Ok(vec![outer, inner]));
        for file in ["two-polygons.poly", "two-polygons-empty-line.poly"] {
            assert_eq!(read(file), Ok(vec![outer, inner, other]), "{file}");
        }
    }

    #[test]
    fn osm_files() {
        let read = |file| check(osm_file(&name(file)));
        for file in ["missing.osm.opl", "empty.osm.opl", "no-polygon.osm.opl"] {
            assert_eq!(read(file), Err(Kind::Osm), "{file}");
        }
        let (outer, inner, other) = ((10.0, true), (11.0, false), (20.0, true));
        assert_eq!(read("polygon-way.osm.opl"), Ok(vec![outer]));
        assert_eq!(read("polygon-two-ways.osm.opl"), Ok(vec![outer, other]));
        let found = read("multipolygon.osm.opl");
        assert_eq!(found, Ok(vec![outer, inner, other]));
    }

    #[test]
    fn geojson_files() {
        let read = |file| check(geojson_file(&name(file)));
        assert_eq!(read("missing.geojson"), Err(Kind::Config));
        for file in [
            "empty.geojson",
            "invalid.geojson",
            "invalid-root.geojson",
            "empty-root.geojson",
            "wrong-geometry-type.geojson",
        ] {
            assert_eq!(read(file), Err(Kind::GeoJson), "{file}");
        }
    }

    #[test]
    fn orientation() {
        let clockwise = [(0.0, 0.0), (0.0, 1.0), (1.0, 1.0), (1.0, 0.0), (0.0, 0.0)];
        assert!(!is_ccw(&clockwise));
        let mut other = clockwise;
        other.reverse();
        assert!(is_ccw(&other));
    }

    #[test]
    fn numbers_from_streams() {
        for (text, value, rest) in [
            (" 1.5 2", 1.5, " 2"),
            ("-1e1x", -10.0, "x"),
            ("1.2.3", 1.2, ".3"),
            ("+.5-", 0.5, "-"),
        ] {
            let found = stream_number(text.as_bytes());
            assert_eq!(found, Some((value, rest.as_bytes())), "{text}");
        }
        for text in ["", "x", "1e", ".", "-", "1e999", "nan", "inf"] {
            assert_eq!(stream_number(text.as_bytes()), None, "{text}");
        }
    }
}
