// Ported from extract/extract.cpp, extract/extract_bbox.cpp and
// extract/extract_polygon.cpp.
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
//! An output file of `extract` and its region.

use crate::option_clean::OptionClean;
use osmium_oxide::area::{self, Rings};
use osmium_oxide::bounds::Bounds;
use osmium_oxide::buffer::Buffer;
use osmium_oxide::compact::CompactBuffer;
use osmium_oxide::file::File;
use osmium_oxide::geometry;
use osmium_oxide::location::{Location, PRECISION};
use osmium_oxide::object::Object;
use osmium_oxide::writer::Writer;
use osmium_oxide::{Error, Result};
use std::sync::Arc;

const BUFFER_SIZE: usize = 10 * 1024 * 1024;

const SEGMENTS_PER_BAND: usize = 10;
const MAX_BANDS: usize = 10_000;

/// A polygon with its lines in horizontal bands, so only the lines near a
/// location must be checked.
pub struct Polygon {
    rings: Rings,
    envelope: Bounds,
    bands: Vec<Vec<(Location, Location)>>,
    band_height: i64,
}

impl Polygon {
    pub fn new(rings: Rings) -> Self {
        let envelope = area::envelope(&rings);
        // Inner rings before the first outer ring have no effect.
        let used = rings.iter().skip_while(|ring| !ring.is_outer);
        let pairs = used.flat_map(|ring| ring.nodes.windows(2));
        let segments: Vec<_> = pairs.map(|p| (p[0].location, p[1].location)).collect();
        let count = (segments.len() / SEGMENTS_PER_BAND).clamp(1, MAX_BANDS);
        let (low, high) = (envelope.bottom_left.y, envelope.top_right.y);
        let height = i64::from(high) - i64::from(low);
        let mut polygon = Self {
            rings,
            envelope,
            bands: vec![Vec::new(); count + 1],
            // All locations can have the same latitude.
            band_height: ((height + count as i64 - 1) / count as i64).max(1),
        };
        for (first, second) in segments {
            let from = polygon.band(first.y.min(second.y));
            let to = polygon.band(first.y.max(second.y));
            for band in polygon.bands.iter_mut().take(to + 1).skip(from) {
                band.push((first, second));
            }
        }
        polygon
    }

    /// Inner rings can be outside of the envelope.
    fn band(&self, y: i32) -> usize {
        let offset = i64::from(y) - i64::from(self.envelope.bottom_left.y);
        usize::try_from(offset / self.band_height).unwrap_or(0)
    }

    /// Counts the lines on one side. Locations on a corner are inside.
    fn contains(&self, location: Location) -> bool {
        let lines = self.bands.get(self.band(location.y));
        let mut inside = false;
        for &(first, second) in lines.into_iter().flatten() {
            if first == location || second == location {
                return true;
            }
            if (second.y > location.y) != (first.y > location.y) {
                let from_second = |other: Location| {
                    (
                        i64::from(other.x) - i64::from(second.x),
                        i64::from(other.y) - i64::from(second.y),
                    )
                };
                let ((ax, ay), (tx, ty)) = (from_second(first), from_second(location));
                inside ^= (ay > 0) == (tx * ay < ax * ty);
            }
        }
        inside
    }
}

pub enum Region {
    Box(Bounds),
    Polygon(Polygon),
}

impl Region {
    fn envelope(&self) -> Bounds {
        match self {
            Self::Box(bounds) => *bounds,
            Self::Polygon(polygon) => polygon.envelope,
        }
    }

    fn contains(&self, location: Location) -> bool {
        location.valid()
            && self.envelope().contains(location)
            && match self {
                Self::Box(_) => true,
                Self::Polygon(polygon) => polygon.contains(location),
            }
    }
}

pub struct Extract {
    pub file: File,
    pub description: Vec<u8>,
    pub header_options: Vec<Vec<u8>>,
    region: Arc<Region>,
    /// Objects for formats that need many at once. There can be hundreds of
    /// extracts, so this must be small.
    buffer: CompactBuffer,
    output: Option<(Writer, OptionClean)>,
}

fn write(output: &mut Option<(Writer, OptionClean)>, mut buffer: Buffer) -> Result<()> {
    let Some((writer, clean)) = output else {
        return Err(Error::new("The output file is not open."));
    };
    clean.apply(&mut buffer);
    writer.write(&buffer)?;
    writer.free_memory();
    Ok(())
}

impl Extract {
    pub fn new(file: File, description: &[u8], region: Region) -> Self {
        Self {
            file,
            description: description.to_vec(),
            header_options: Vec::new(),
            region: Arc::new(region),
            buffer: CompactBuffer::new(BUFFER_SIZE),
            output: None,
        }
    }

    pub fn envelope(&self) -> Bounds {
        self.region.envelope()
    }

    pub fn region_type(&self) -> &'static str {
        match *self.region {
            Region::Box(_) => "bbox",
            Region::Polygon(_) => "polygon",
        }
    }

    pub fn region_text(&self) -> Result<Vec<u8>> {
        let mut text = Vec::new();
        match &*self.region {
            Region::Box(bounds) => {
                text.extend_from_slice(b"BOX(");
                bounds.bottom_left.append(&mut text, b' ')?;
                text.push(b',');
                bounds.top_right.append(&mut text, b' ')?;
                text.push(b')');
            }
            Region::Polygon(polygon) => geometry::wkt_multipolygon(&mut text, &polygon.rings)?,
        }
        Ok(text)
    }

    pub fn open(&mut self, writer: Writer, clean: &OptionClean) {
        self.output = Some((writer, clean.clone()));
    }

    pub fn write(&mut self, object: &Object) -> Result<()> {
        if object.buffer_size() > BUFFER_SIZE {
            write(&mut self.output, self.buffer.take()?)?;
            return Err(Error::new("Osmium buffer is full"));
        }
        if let Some((writer, clean)) = &mut self.output
            && writer.takes_objects()
        {
            if !clean.is_used() {
                return writer.write_object(object);
            }
            let mut object = object.clone();
            clean.apply_to(&mut object);
            return writer.write_object(&object);
        }
        match self.buffer.push(object)? {
            Some(full) => write(&mut self.output, full),
            None => Ok(()),
        }
    }

    /// Starts to pack the last objects before all extracts are closed.
    pub fn prepare_close(&mut self) {
        if let Some((writer, _)) = &mut self.output {
            writer.prepare_close();
        }
    }

    pub fn close(&mut self) -> Result<()> {
        if !self.buffer.is_empty() {
            write(&mut self.output, self.buffer.take()?)?;
        }
        if let Some((writer, _)) = self.output.take() {
            writer.close()?;
        }
        Ok(())
    }
}

/// The regions of all extracts.
pub struct Regions {
    regions: Vec<Arc<Region>>,
    grid: Grid,
}

impl Regions {
    pub fn new(extracts: &[Extract]) -> Self {
        let regions: Vec<_> = extracts.iter().map(|e| Arc::clone(&e.region)).collect();
        Self {
            grid: Grid::new(&regions),
            regions,
        }
    }

    /// The numbers of the extracts with this location in ascending order.
    pub fn find(&self, location: Location) -> impl Iterator<Item = usize> {
        let near = self.grid.near(location).iter().map(|&n| usize::from(n));
        near.filter(move |&number| self.regions[number].contains(location))
    }
}

/// The largest number of columns and rows of a `Grid`.
const CELLS: usize = 128;

/// Finds the extracts that can contain a location by the cell of a grid, so
/// most of the others need no check.
struct Grid {
    west: i64,
    south: i64,
    /// The size of a cell is a power of two.
    shift: [u32; 2],
    columns: usize,
    /// The numbers of the extracts for every cell, one row after the other.
    cells: Vec<Vec<u16>>,
}

/// The valid locations in a box as west, south, east and north.
fn valid_part(bounds: &Bounds) -> Option<[i64; 4]> {
    let (x, y) = (180 * i64::from(PRECISION), 90 * i64::from(PRECISION));
    let (first, last) = (bounds.bottom_left, bounds.top_right);
    let west = i64::from(first.x).max(-x);
    let south = i64::from(first.y).max(-y);
    let east = i64::from(last.x).min(x);
    let north = i64::from(last.y).min(y);
    (west <= east && south <= north).then_some([west, south, east, north])
}

impl Grid {
    fn new(regions: &[Arc<Region>]) -> Self {
        let boxes = regions.iter().map(|region| valid_part(&region.envelope()));
        let boxes: Vec<_> = (0..=u16::MAX).zip(boxes).collect();
        let mut used = boxes.iter().filter_map(|(_, sides)| *sides);
        let first = used.next();
        let around = |a: [i64; 4], b: [i64; 4]| {
            let [west, south, east, north] = b;
            [
                a[0].min(west),
                a[1].min(south),
                a[2].max(east),
                a[3].max(north),
            ]
        };
        let frame = first.map(|first| used.fold(first, around));
        let mut grid = Self {
            west: 0,
            south: 0,
            shift: [0; 2],
            columns: 0,
            cells: Vec::new(),
        };
        let Some([west, south, east, north]) = frame else {
            return grid;
        };
        let shift = |size: i64| {
            let is_enough = |shift: &u32| size >> shift < CELLS as i64;
            (0..32).find(is_enough).unwrap_or(32)
        };
        (grid.west, grid.south) = (west, south);
        grid.shift = [shift(east - west), shift(north - south)];
        grid.columns = ((east - west) >> grid.shift[0]) as usize + 1;
        let rows = ((north - south) >> grid.shift[1]) as usize + 1;
        grid.cells = vec![Vec::new(); grid.columns * rows];
        for (number, sides) in boxes {
            let Some([west, south, east, north]) = sides else {
                continue;
            };
            let (left, bottom) = grid.place(west, south);
            let (right, top) = grid.place(east, north);
            for row in grid
                .cells
                .chunks_mut(grid.columns)
                .take(top + 1)
                .skip(bottom)
            {
                for cell in row.iter_mut().take(right + 1).skip(left) {
                    cell.push(number);
                }
            }
        }
        grid
    }

    /// The column and the row. Too large for locations in the west or south.
    fn place(&self, x: i64, y: i64) -> (usize, usize) {
        let place = |offset: i64, shift| usize::try_from(offset >> shift).unwrap_or(usize::MAX);
        (
            place(x - self.west, self.shift[0]),
            place(y - self.south, self.shift[1]),
        )
    }

    /// The numbers of the extracts in ascending order.
    fn near(&self, location: Location) -> &[u16] {
        let (column, row) = self.place(location.x.into(), location.y.into());
        if column >= self.columns || row >= CELLS {
            return &[];
        }
        let cell = self.cells.get(row * self.columns + column);
        cell.map_or(&[], Vec::as_slice)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use osmium_oxide::area::Ring;
    use osmium_oxide::object::NodeRef;

    fn ring(is_outer: bool, points: &[(i32, i32)]) -> Ring {
        let node = |&(x, y): &(i32, i32)| NodeRef {
            id: 0,
            location: Location::new(x, y),
        };
        Ring {
            is_outer,
            nodes: points.iter().map(node).collect(),
        }
    }

    #[test]
    fn locations_in_polygons() {
        let square = |low: i32, high: i32| {
            [
                (low, low),
                (high, low),
                (high, high),
                (low, high),
                (low, low),
            ]
        };
        let rings = vec![ring(true, &square(0, 90)), ring(false, &square(30, 60))];
        let region = Region::Polygon(Polygon::new(rings));
        let contains = |x, y| region.contains(Location::new(x, y));
        assert!(contains(10, 10) && contains(0, 0) && contains(70, 45));
        assert!(!contains(45, 45) && !contains(91, 10) && !contains(-1, 45));
        assert!(contains(30, 30) && !contains(i32::MAX, i32::MAX));
    }

    #[test]
    fn every_extract_with_a_location_is_near() {
        let far = i32::MAX;
        let boxes = [
            (0, 0, 1000, 1000),
            (500, 500, 500, 500),
            (-7000, 900, 90_000, 901),
            (far, far, far, far),
            (-far, -far, far, far),
            (1_799_999_990, 899_999_990, 1_800_000_000, 900_000_000),
        ];
        for range in [0..0, 0..1, 1..2, 0..3, 0..4, 3..4, 0..6] {
            let extract = |&(x1, y1, x2, y2): &(i32, i32, i32, i32)| {
                let bounds = Bounds {
                    bottom_left: Location::new(x1, y1),
                    top_right: Location::new(x2, y2),
                };
                Extract::new(File::default(), b"", Region::Box(bounds))
            };
            let extracts: Vec<_> = boxes[range].iter().map(extract).collect();
            let regions = Regions::new(&extracts);
            let sides = [
                -far,
                -7001,
                -7000,
                -1,
                0,
                1,
                499,
                500,
                501,
                900,
                901,
                1000,
                1001,
                90_000,
                899_999_995,
                900_000_000,
                1_799_999_995,
                1_800_000_000,
                far,
            ];
            for (x, y) in sides.iter().flat_map(|&x| sides.map(|y| (x, y))) {
                let location = Location::new(x, y);
                let is_inside = |number: &usize| extracts[*number].region.contains(location);
                let expected = (0..extracts.len()).filter(is_inside);
                assert!(regions.find(location).eq(expected));
            }
        }
    }

    #[test]
    fn strange_polygons() {
        for rings in [
            vec![ring(true, &[(0, 5), (9, 5), (3, 5)])],
            vec![ring(false, &[(0, 0), (9, 5), (3, 5)])],
            vec![
                ring(true, &[(0, 0), (9, 5), (3, 5)]),
                ring(false, &[(0, -900_000_000), (9, 900_000_000), (3, 5)]),
            ],
        ] {
            let region = Region::Polygon(Polygon::new(rings));
            assert!(!region.contains(Location::new(0, 900)));
            region.contains(Location::new(3, 5));
        }
    }
}
