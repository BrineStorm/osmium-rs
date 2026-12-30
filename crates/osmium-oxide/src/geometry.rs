// Ported from geom/factory.hpp, geom/wkb.hpp and geom/wkt.hpp of libosmium.
//
// Copyright 2013-2026 Jochen Topf <jochen@topf.org> and others (see README).
//
// Distributed under the Boost Software License, Version 1.0.
// The full text is in LICENSE.txt.
//! Geometries in the formats WKT and WKB.

use crate::area::Ring;
use crate::error::{Error, Result};
use crate::location::Location;
use crate::object::NodeRef;

/// The locations of the nodes without repetitions in a row and without an unset
/// location at the start.
fn unique(nodes: &[NodeRef]) -> Vec<Location> {
    let mut locations: Vec<Location> = nodes.iter().map(|node| node.location).collect();
    locations.dedup();
    if locations.first() == Some(&Location::default()) {
        locations.remove(0);
    }
    locations
}

/// The points of a way. Fewer than two are an error.
fn line_points(id: i64, nodes: &[NodeRef]) -> Result<Vec<Location>> {
    let locations = unique(nodes);
    for location in &locations {
        location.lon()?;
    }
    if locations.len() < 2 {
        return Err(Error::geometry(match id {
            0 => "need at least two points for linestring".to_string(),
            _ => format!("need at least two points for linestring (way_id={id})"),
        }));
    }
    Ok(locations)
}

fn wkt_points(out: &mut Vec<u8>, points: &[Location]) -> Result<()> {
    out.push(b'(');
    for (at, point) in points.iter().enumerate() {
        if at > 0 {
            out.push(b',');
        }
        point.append(out, b' ')?;
    }
    out.push(b')');
    Ok(())
}

pub fn wkt_point(out: &mut Vec<u8>, location: Location) -> Result<()> {
    out.extend_from_slice(b"POINT");
    wkt_points(out, &[location])
}

pub fn wkt_line(out: &mut Vec<u8>, id: i64, nodes: &[NodeRef]) -> Result<()> {
    let points = line_points(id, nodes)?;
    out.extend_from_slice(b"LINESTRING");
    wkt_points(out, &points)
}

pub fn wkt_multipolygon(out: &mut Vec<u8>, rings: &[Ring]) -> Result<()> {
    out.extend_from_slice(b"MULTIPOLYGON(");
    let mut is_first = true;
    for ring in rings {
        if !ring.is_outer {
            out.push(b',');
        } else if std::mem::take(&mut is_first) {
            out.push(b'(');
        } else {
            out.extend_from_slice(b"),(");
        }
        wkt_points(out, &unique(&ring.nodes))?;
    }
    out.extend_from_slice(b"))");
    Ok(())
}

const WKB_POINT: u32 = 1;
const WKB_LINE: u32 = 2;
const WKB_POLYGON: u32 = 3;
const WKB_MULTIPOLYGON: u32 = 6;
const WKB_WITH_SRID: u32 = 0x2000_0000;

/// The EPSG code for longitude and latitude in degrees (WGS 84).
const SRID: u32 = 4326;

/// The two hexadecimal digits of every byte.
const HEX: [[u8; 2]; 256] = {
    let digits = b"0123456789ABCDEF";
    let mut table = [[0; 2]; 256];
    let mut byte = 0;
    while byte < 256 {
        table[byte] = [digits[byte >> 4], digits[byte & 15]];
        byte += 1;
    }
    table
};

/// Extended WKB with little endian numbers, written as hexadecimal digits.
struct Wkb<'a>(&'a mut Vec<u8>);

impl Wkb<'_> {
    fn bytes<const N: usize>(&mut self, bytes: &[u8; N]) {
        let digits = bytes.map(|byte| HEX[usize::from(byte)]);
        self.0.extend_from_slice(digits.as_flattened());
    }

    fn header(&mut self, geometry: u32) {
        self.bytes(&[1]);
        self.bytes(&(geometry | WKB_WITH_SRID).to_le_bytes());
        self.bytes(&SRID.to_le_bytes());
    }

    fn count(&mut self, count: usize) -> Result<()> {
        let count = u32::try_from(count);
        let count = count.map_err(|_| Error::geometry("Too many points in geometry"))?;
        self.bytes(&count.to_le_bytes());
        Ok(())
    }

    fn point(&mut self, location: Location) -> Result<()> {
        self.bytes(&location.lon()?.to_le_bytes());
        self.bytes(&location.lat()?.to_le_bytes());
        Ok(())
    }

    fn points(&mut self, points: &[Location]) -> Result<()> {
        self.count(points.len())?;
        points.iter().try_for_each(|&point| self.point(point))
    }
}

pub fn wkb_point(out: &mut Vec<u8>, location: Location) -> Result<()> {
    let mut wkb = Wkb(out);
    wkb.header(WKB_POINT);
    wkb.point(location)
}

pub fn wkb_line(out: &mut Vec<u8>, id: i64, nodes: &[NodeRef]) -> Result<()> {
    let points = line_points(id, nodes)?;
    let mut wkb = Wkb(out);
    wkb.header(WKB_LINE);
    wkb.points(&points)
}

pub fn wkb_multipolygon(out: &mut Vec<u8>, rings: &[Ring]) -> Result<()> {
    let mut wkb = Wkb(out);
    wkb.header(WKB_MULTIPOLYGON);
    let polygons = rings.chunk_by(|_, next| !next.is_outer);
    wkb.count(polygons.clone().count())?;
    for polygon in polygons {
        wkb.header(WKB_POLYGON);
        wkb.count(polygon.len())?;
        for ring in polygon {
            wkb.points(&unique(&ring.nodes))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nodes(points: &[(i32, i32)]) -> Vec<NodeRef> {
        let node = |&(x, y): &(i32, i32)| NodeRef {
            id: 1,
            location: Location::new(x * 10_000_000, y * 10_000_000),
        };
        points.iter().map(node).collect()
    }

    fn text(write: impl FnOnce(&mut Vec<u8>) -> Result<()>) -> String {
        let mut out = Vec::new();
        match write(&mut out) {
            Ok(()) => String::from_utf8(out).unwrap(),
            Err(error) => error.to_string(),
        }
    }

    fn rings() -> Vec<Ring> {
        let ring = |is_outer| Ring {
            is_outer,
            nodes: nodes(&[(1, 2), (3, 4), (3, 4), (1, 2)]),
        };
        vec![ring(true), ring(false), ring(true)]
    }

    // The point and its results are those of test_wkt.cpp and test_wkb.cpp.
    #[test]
    fn wkt() {
        let point = Location::new(32_000_000, 42_000_000);
        assert_eq!(text(|out| wkt_point(out, point)), "POINT(3.2 4.2)");
        let line = nodes(&[(3, 4), (3, 4), (3, 5)]);
        assert_eq!(text(|out| wkt_line(out, 1, &line)), "LINESTRING(3 4,3 5)");
        let error = "need at least two points for linestring (way_id=7)";
        assert_eq!(text(|out| wkt_line(out, 7, &line[..2])), error);
        let expected = "MULTIPOLYGON(((1 2,3 4,1 2),(1 2,3 4,1 2)),((1 2,3 4,1 2)))";
        assert_eq!(text(|out| wkt_multipolygon(out, &rings())), expected);
        let error = text(|out| wkt_point(out, Location::default()));
        assert_eq!(error, "invalid location");
    }

    #[test]
    fn wkb() {
        let point = Location::new(32_000_000, 42_000_000);
        let expected = "0101000020E61000009A99999999990940CDCCCCCCCCCC1040";
        assert_eq!(text(|out| wkb_point(out, point)), expected);
        let line = text(|out| wkb_line(out, 1, &nodes(&[(1, 0), (1, 0), (2, 0)])));
        let one = "000000000000F03F0000000000000000";
        let two = "00000000000000400000000000000000";
        assert_eq!(line, format!("0102000020E610000002000000{one}{two}"));
        let polygons = text(|out| wkb_multipolygon(out, &rings()));
        assert!(
            polygons.starts_with("0106000020E6100000020000000103000020E61000000200000003000000")
        );
    }
}
