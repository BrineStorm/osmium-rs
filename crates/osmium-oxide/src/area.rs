// Ported from osm/area.hpp, area/assembler.hpp and area/detail/*.hpp of libosmium.
//
// Copyright 2013-2026 Jochen Topf <jochen@topf.org> and others (see README).
//
// Distributed under the Boost Software License, Version 1.0.
// The full text is in LICENSE.txt.
//! Builds the rings of areas from ways and multipolygon relations.

use crate::bounds::Bounds;
use crate::location::Location;
use crate::object::{Data, Member, NodeRef, Object};
use crate::types::ItemType;
use std::collections::HashSet;

/// A ring of an area.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ring {
    pub is_outer: bool,
    pub nodes: Vec<NodeRef>,
}

/// The rings of an area. Each outer ring is followed by its inner rings.
pub type Rings = Vec<Ring>;

pub fn envelope(rings: &[Ring]) -> Bounds {
    let mut bounds = Bounds::default();
    for ring in rings.iter().filter(|ring| ring.is_outer) {
        for node in &ring.nodes {
            bounds.extend(node.location);
        }
    }
    bounds
}

/// An area whose rings touch in more places than this gets no rings.
const MAX_SPLIT_LOCATIONS: usize = 100;

/// The largest depth of the search for a path through open rings.
const MAX_DEPTH: u32 = 20;

#[derive(Clone, Copy)]
struct Vector {
    x: i64,
    y: i64,
}

impl Vector {
    fn new(location: Location) -> Self {
        Self {
            x: location.x.into(),
            y: location.y.into(),
        }
    }

    fn minus(self, other: Self) -> Self {
        Self {
            x: self.x - other.x,
            y: self.y - other.y,
        }
    }

    /// The result wraps around for very long segments.
    fn cross(self, other: Self) -> i64 {
        let (a, b) = (self.x.wrapping_mul(other.y), self.y.wrapping_mul(other.x));
        a.wrapping_sub(b)
    }
}

/// A line between two nodes. The first node is the left one, or the lower one
/// of a vertical line.
#[derive(Clone, Copy)]
struct Segment {
    first: NodeRef,
    second: NodeRef,
    ring: Option<usize>,
    reverse: bool,
    direction_done: bool,
}

impl Segment {
    fn new(a: NodeRef, b: NodeRef) -> Self {
        let (first, second) = if a.location < b.location {
            (a, b)
        } else {
            (b, a)
        };
        Self {
            first,
            second,
            ring: None,
            reverse: false,
            direction_done: false,
        }
    }

    fn start(&self) -> NodeRef {
        if self.reverse {
            self.second
        } else {
            self.first
        }
    }

    fn stop(&self) -> NodeRef {
        if self.reverse {
            self.first
        } else {
            self.second
        }
    }

    fn det(&self) -> i64 {
        Vector::new(self.start().location).cross(Vector::new(self.stop().location))
    }

    fn locations(&self) -> (Location, Location) {
        (self.first.location, self.second.location)
    }

    /// The order from left to right. Segments with the same start are in the
    /// order of their slopes.
    fn order(&self, other: &Self) -> std::cmp::Ordering {
        let start = self.first.location.cmp(&other.first.location);
        start.then_with(|| {
            let vector =
                |s: &Self| Vector::new(s.second.location).minus(Vector::new(s.first.location));
            let (p, q) = (vector(self), vector(other));
            if p.x == 0 && q.x == 0 {
                return p.y.cmp(&q.y);
            }
            let (a, b) = (p.y * q.x, q.y * p.x);
            b.cmp(&a).then(p.x.cmp(&q.x))
        })
    }

    fn y_range(&self) -> (i32, i32) {
        let (a, b) = (self.first.location.y, self.second.location.y);
        (a.min(b), a.max(b))
    }

    /// Whether the segments have a common point that is not an end of both.
    /// Equal segments do not count.
    fn intersects(&self, other: &Self) -> bool {
        let ((p0, p1), (q0, q1)) = (self.locations(), other.locations());
        if (p0, p1) == (q0, q1) {
            return false;
        }
        let [vp0, vp1, vq0, vq1] = [p0, p1, q0, q1].map(Vector::new);
        let (pd, qd) = (vp1.minus(vp0), vq1.minus(vq0));
        let d = pd.cross(qd);
        if d != 0 {
            if p0 == q0 || p0 == q1 || p1 == q0 || p1 == q1 {
                return false;
            }
            let offset = vp0.minus(vq0);
            let (na, nb) = (qd.cross(offset), pd.cross(offset));
            return if d > 0 {
                (0..=d).contains(&na) && (0..=d).contains(&nb)
            } else {
                (d..=0).contains(&na) && (d..=0).contains(&nb)
            };
        }
        if pd.cross(vq0.minus(vp0)) != 0 {
            return false;
        }
        let mut ends = [(p0, 0), (p1, 0), (q0, 1), (q1, 1)];
        ends.sort_by_key(|end| end.0);
        ends[1].0 != ends[2].0 && ends[0].1 != ends[1].1
    }
}

struct ProtoRing {
    segments: Vec<usize>,
    inner: Vec<usize>,
    outer: Option<usize>,
    min_segment: usize,
    sum: i64,
}

/// An end of a segment.
#[derive(Clone, Copy)]
struct End {
    segment: usize,
    is_second: bool,
}

/// An end of an open ring.
#[derive(Clone, Copy)]
struct OpenEnd {
    location: Location,
    ring: usize,
    is_start: bool,
}

/// A path through open rings that may close to one ring.
#[derive(Clone)]
struct Candidate {
    sum: i64,
    rings: Vec<usize>,
    stop: Location,
}

/// No rings can be built. The original only counts these cases.
struct NoRings;

#[derive(Default)]
struct Assembler {
    segments: Vec<Segment>,
    /// A ring that became part of another one leaves a gap.
    rings: Vec<Option<ProtoRing>>,
    ends: Vec<End>,
    split_locations: Vec<Location>,
}

type Outcome<T> = Result<T, NoRings>;

impl Assembler {
    /// Fails when a location is not valid.
    fn add_way(&mut self, nodes: &[NodeRef]) -> Outcome<()> {
        if nodes.iter().any(|node| !node.location.valid()) {
            return Err(NoRings);
        }
        for pair in nodes.windows(2) {
            if pair[0].location != pair[1].location {
                self.segments.push(Segment::new(pair[0], pair[1]));
            }
        }
        Ok(())
    }

    fn ring(&self, ring: usize) -> Outcome<&ProtoRing> {
        self.rings.get(ring).and_then(Option::as_ref).ok_or(NoRings)
    }

    fn ring_mut(&mut self, ring: usize) -> Outcome<&mut ProtoRing> {
        let ring = self.rings.get_mut(ring);
        ring.and_then(Option::as_mut).ok_or(NoRings)
    }

    fn location(&self, end: End) -> Location {
        let segment = &self.segments[end.segment];
        if end.is_second {
            segment.second.location
        } else {
            segment.first.location
        }
    }

    /// The locations of the start and the end of a ring.
    fn ring_ends(&self, ring: usize) -> Outcome<(Location, Location)> {
        match self.ring(ring)?.segments.as_slice() {
            [] => Err(NoRings),
            [first, .., last] => Ok((
                self.segments[*first].start().location,
                self.segments[*last].stop().location,
            )),
            [only] => Ok((
                self.segments[*only].start().location,
                self.segments[*only].stop().location,
            )),
        }
    }

    fn is_closed(&self, ring: usize) -> Outcome<bool> {
        let (start, stop) = self.ring_ends(ring)?;
        Ok(start == stop)
    }

    fn new_ring(&mut self, segment: usize) -> Outcome<usize> {
        let ring = self.rings.len();
        self.rings.push(Some(ProtoRing {
            segments: Vec::new(),
            inner: Vec::new(),
            outer: None,
            min_segment: segment,
            sum: 0,
        }));
        self.add_to_ring(ring, segment)?;
        Ok(ring)
    }

    fn add_to_ring(&mut self, ring: usize, segment: usize) -> Outcome<()> {
        let min = self.ring(ring)?.min_segment;
        let is_less = self.segments[segment].order(&self.segments[min]).is_lt();
        let det = self.segments[segment].det();
        self.segments[segment].ring = Some(ring);
        let ring = self.ring_mut(ring)?;
        if is_less {
            ring.min_segment = segment;
        }
        ring.segments.push(segment);
        ring.sum = ring.sum.wrapping_add(det);
        Ok(())
    }

    fn reverse_ring(&mut self, ring: usize) -> Outcome<()> {
        let ring = self.ring_mut(ring)?;
        ring.segments.reverse();
        ring.sum = ring.sum.wrapping_neg();
        for segment in ring.segments.clone() {
            self.segments[segment].reverse ^= true;
        }
        Ok(())
    }

    /// Outer rings go counter-clockwise and inner rings clockwise.
    fn fix_direction(&mut self, ring: usize) -> Outcome<()> {
        let data = self.ring(ring)?;
        if (data.sum <= 0) == data.outer.is_none() {
            self.reverse_ring(ring)?;
        }
        Ok(())
    }

    fn mark_direction(&mut self, ring: usize, is_done: bool) -> Outcome<()> {
        for segment in self.ring(ring)?.segments.clone() {
            self.segments[segment].direction_done = is_done;
        }
        Ok(())
    }

    /// Removes pairs of equal segments, since they are not on the border of the
    /// area.
    fn remove_duplicate_segments(&mut self) {
        let mut kept: Vec<Segment> = Vec::with_capacity(self.segments.len());
        for segment in std::mem::take(&mut self.segments) {
            if kept
                .last()
                .is_some_and(|k| k.locations() == segment.locations())
            {
                kept.pop();
            } else {
                kept.push(segment);
            }
        }
        self.segments = kept;
    }

    fn has_intersections(&self) -> bool {
        self.segments.iter().enumerate().any(|(at, s1)| {
            let right = s1.second.location.x;
            let mut others = self.segments[at + 1..].iter();
            let (low, high) = s1.y_range();
            others
                .by_ref()
                .take_while(|s2| s2.first.location.x <= right)
                .any(|s2| {
                    let (other_low, other_high) = s2.y_range();
                    low <= other_high && other_low <= high && s1.intersects(s2)
                })
        })
    }

    fn create_ends(&mut self) {
        let ends = (0..self.segments.len())
            .flat_map(|segment| [false, true].map(|is_second| End { segment, is_second }));
        let mut ends: Vec<End> = ends.collect();
        ends.sort_by_key(|&end| self.location(end));
        self.ends = ends;
    }

    /// Finds the locations where rings touch. Fails when a ring is open.
    fn find_split_locations(&mut self) -> Outcome<()> {
        let locations: Vec<Location> = self.ends.iter().map(|&e| self.location(e)).collect();
        for same in locations.chunk_by(|a, b| a == b) {
            if same.len() % 2 != 0 {
                return Err(NoRings);
            }
            if same.len() > 2 {
                self.split_locations.push(same[0]);
            }
        }
        Ok(())
    }

    /// The segment that continues a ring from a location.
    fn next_segment(&self, location: Location) -> Outcome<usize> {
        let at = self
            .ends
            .partition_point(|&end| self.location(end) < location);
        let next = self.ends[at..].iter().take(2);
        let mut open = next.filter(|end| self.segments[end.segment].ring.is_none());
        let end = open.next().ok_or(NoRings)?;
        if self.location(*end) != location {
            return Err(NoRings);
        }
        Ok(end.segment)
    }

    /// The outer ring around the start of a segment, if there is one. Counts
    /// the segments below the start, and an odd number means that it is inside.
    fn enclosing_ring(&self, segment: usize) -> Outcome<Option<usize>> {
        let (location, end) = self.segments[segment].locations();
        let mut at = segment;
        while self.segments[at].first.location == location && at + 1 < self.segments.len() {
            at += 1;
        }
        let mut nesting = 0i64;
        let mut outer_rings: Vec<(f64, usize)> = Vec::new();
        for other in self.segments[..=at].iter().rev() {
            let Some(ring) = other.ring.filter(|_| other.direction_done) else {
                continue;
            };
            let (a, b) = other.locations();
            let (va, vb) = (Vector::new(a), Vector::new(b));
            let y = if a == location {
                let z = vb.minus(va).cross(Vector::new(end).minus(va));
                if z <= 0 {
                    continue;
                }
                f64::from(a.y)
            } else if a.x <= location.x && location.x < b.x {
                let (line, point) = (vb.minus(va), Vector::new(location).minus(va));
                if line.cross(point) < 0 {
                    continue;
                }
                let rise = line.y.wrapping_mul(point.x) as f64;
                va.y as f64 + rise / line.x as f64
            } else {
                continue;
            };
            nesting += if other.reverse { -1 } else { 1 };
            if self.ring(ring)?.outer.is_none() {
                outer_rings.push((y, ring));
            }
        }
        if nesting % 2 == 0 {
            return Ok(None);
        }
        let order = |a: &f64, b: &f64| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal);
        outer_rings.sort_by(|a, b| order(&a.0, &b.0));
        // A ring that comes twice in a row ends below the segment.
        let mut around: Vec<usize> = Vec::new();
        for (_, ring) in outer_rings {
            if around.last() == Some(&ring) {
                around.pop();
            } else {
                around.push(ring);
            }
        }
        around.first().copied().map(Some).ok_or(NoRings)
    }

    fn set_outer_ring(&mut self, ring: usize, outer: Option<usize>) -> Outcome<()> {
        if let Some(outer) = outer {
            self.ring_mut(outer)?.inner.push(ring);
            self.ring_mut(ring)?.outer = Some(outer);
        }
        Ok(())
    }

    /// Follows the segments from an end until the ring is closed or, in the
    /// complex case, until a location where rings touch.
    fn add_ring(&mut self, end: End, is_complex: bool) -> Outcome<()> {
        let segment = end.segment;
        let first = self.location(end);
        self.segments[segment].reverse ^= end.is_second;
        let outer = if is_complex || segment == 0 {
            None
        } else {
            self.enclosing_ring(segment)?
        };
        self.segments[segment].direction_done |= !is_complex;
        let ring = self.new_ring(segment)?;
        self.set_outer_ring(ring, outer)?;
        let mut last = self.segments[segment].stop().location;
        while last != first && !(is_complex && self.split_locations.contains(&last)) {
            let next = self.next_segment(last)?;
            self.segments[next].direction_done |= !is_complex;
            if self.segments[next].start().location != last {
                self.segments[next].reverse ^= true;
            }
            self.add_to_ring(ring, next)?;
            last = self.segments[next].stop().location;
        }
        if !is_complex {
            self.fix_direction(ring)?;
        }
        Ok(())
    }

    fn add_all_rings(&mut self, ends: &[End], is_complex: bool) -> Outcome<()> {
        for &end in ends {
            if self.segments[end.segment].ring.is_none() {
                self.add_ring(end, is_complex)?;
            }
        }
        Ok(())
    }

    /// The numbers of all closed or of all open rings.
    fn ring_numbers(&self, is_closed: bool) -> Outcome<Vec<usize>> {
        let mut numbers = Vec::new();
        for ring in (0..self.rings.len()).filter(|&ring| self.rings[ring].is_some()) {
            if self.is_closed(ring)? == is_closed {
                numbers.push(ring);
            }
        }
        Ok(numbers)
    }

    fn find_inner_and_outer_rings(&mut self) -> Outcome<()> {
        let mut rings = Vec::new();
        for ring in self.ring_numbers(true)? {
            rings.push((self.ring(ring)?.min_segment, ring));
        }
        rings.sort_by_key(|ring| ring.0);
        for (at, (min_segment, ring)) in rings.into_iter().enumerate() {
            if at > 0 {
                let outer = self.enclosing_ring(min_segment)?;
                self.set_outer_ring(ring, outer)?;
            }
            self.fix_direction(ring)?;
            self.mark_direction(ring, true)?;
        }
        Ok(())
    }

    /// The ends of open rings, sorted by location.
    fn open_ends(&self, open: &[usize]) -> Outcome<Vec<OpenEnd>> {
        let mut ends = Vec::with_capacity(open.len() * 2);
        for &ring in open {
            let (start, stop) = self.ring_ends(ring)?;
            for (location, is_start) in [(start, true), (stop, false)] {
                ends.push(OpenEnd {
                    location,
                    ring,
                    is_start,
                });
            }
        }
        ends.sort_by_key(|end| end.location);
        Ok(ends)
    }

    /// Adds the second ring to the first one, which may close it.
    fn merge_rings(&mut self, open: &mut Vec<usize>, r1: usize, r2: usize) -> Outcome<()> {
        let ((start1, stop1), (start2, stop2)) = (self.ring_ends(r1)?, self.ring_ends(r2)?);
        let is_backward = if stop1 == start2 {
            false
        } else if stop1 == stop2 {
            true
        } else {
            self.reverse_ring(r1)?;
            if start1 != start2 && start1 != stop2 {
                return Err(NoRings);
            }
            start1 != start2
        };
        if r1 == r2 {
            return Err(NoRings);
        }
        let mut segments = self.rings[r2].take().ok_or(NoRings)?.segments;
        if is_backward {
            segments.reverse();
        }
        for segment in segments {
            self.segments[segment].reverse ^= is_backward;
            self.add_to_ring(r1, segment)?;
        }
        let is_closed = self.is_closed(r1)?;
        open.retain(|&ring| ring != r2 && !(is_closed && ring == r1));
        Ok(())
    }

    /// Merges two rings at a location where no other open ring ends.
    fn merge_simple_pair(&mut self, open: &mut Vec<usize>) -> Outcome<bool> {
        let ends = self.open_ends(open)?;
        let mut groups = ends.chunk_by(|a, b| a.location == b.location);
        let Some(pair) = groups.find(|group| group.len() == 2) else {
            return Ok(false);
        };
        self.merge_rings(open, pair[0].ring, pair[1].ring)?;
        Ok(true)
    }

    /// Searches for closed paths and keeps the ones with the smallest and the
    /// largest area.
    fn find_candidates(
        &self,
        found: &mut Vec<Candidate>,
        visited: &mut Vec<Location>,
        ends: &[OpenEnd],
        candidate: &Candidate,
        start: Location,
        depth: u32,
    ) -> Outcome<()> {
        if depth > MAX_DEPTH {
            return Err(NoRings);
        }
        let from = ends.partition_point(|end| end.location < candidate.stop);
        let same = ends[from..].iter();
        for end in same.take_while(|end| end.location == candidate.stop) {
            if candidate.rings.last() == Some(&end.ring) {
                continue;
            }
            let (ring_start, ring_stop) = self.ring_ends(end.ring)?;
            let sum = self.ring(end.ring)?.sum;
            let mut next = candidate.clone();
            next.rings.push(end.ring);
            if end.is_start {
                next.stop = ring_stop;
                next.sum = next.sum.wrapping_add(sum);
            } else {
                next.stop = ring_start;
                next.sum = next.sum.wrapping_sub(sum);
            }
            if next.stop == start {
                let area = |candidate: &Candidate| candidate.sum.unsigned_abs();
                match found.as_mut_slice() {
                    [] => found.push(next),
                    [only] if area(&next) < area(only) => found.insert(0, next),
                    [_] => found.push(next),
                    [smallest, ..] if area(&next) < area(smallest) => *smallest = next,
                    [.., largest] if area(&next) > area(largest) => *largest = next,
                    _ => {}
                }
            } else if !visited.contains(&next.stop) {
                visited.push(next.stop);
                self.find_candidates(found, visited, ends, &next, start, depth + 1)?;
                visited.pop();
            }
        }
        Ok(())
    }

    /// Finds a closed path through open rings and merges them.
    fn join_connected_rings(&mut self, open: &mut Vec<usize>) -> Outcome<()> {
        let ends = self.open_ends(open)?;
        let mut first: Option<(usize, usize)> = None;
        for end in &ends {
            let min = self.ring(end.ring)?.min_segment;
            if first.is_none_or(|first| min < first.0) {
                first = Some((min, end.ring));
            }
        }
        let (min_segment, ring) = first.ok_or(NoRings)?;
        self.find_inner_and_outer_rings()?;
        let is_outer = self.enclosing_ring(min_segment)?.is_none();
        for ring in 0..self.rings.len() {
            if let Some(data) = &mut self.rings[ring] {
                data.inner.clear();
                data.outer = None;
                self.mark_direction(ring, false)?;
            }
        }
        let (start, stop) = self.ring_ends(ring)?;
        let candidate = Candidate {
            sum: self.ring(ring)?.sum,
            rings: vec![ring],
            stop,
        };
        let mut found = Vec::new();
        self.find_candidates(&mut found, &mut vec![stop], &ends, &candidate, start, 0)?;
        let chosen = if is_outer {
            found.first()
        } else {
            found.last()
        };
        for &other in &chosen.ok_or(NoRings)?.rings[1..] {
            self.merge_rings(open, ring, other)?;
        }
        Ok(())
    }

    fn create_complex_rings(&mut self) -> Outcome<()> {
        let is_split = |end: &End| self.split_locations.contains(&self.location(*end));
        let ends: Vec<End> = self.ends.iter().copied().filter(is_split).collect();
        self.add_all_rings(&ends, true)?;
        self.add_all_rings(&self.ends.clone(), true)?;
        let mut open = self.ring_numbers(false)?;
        while !open.is_empty() {
            while self.merge_simple_pair(&mut open)? {}
            if !open.is_empty() {
                self.join_connected_rings(&mut open)?;
            }
        }
        self.find_inner_and_outer_rings()
    }

    fn create_rings(&mut self) -> Outcome<Rings> {
        self.segments.sort_by(Segment::order);
        self.remove_duplicate_segments();
        if self.segments.is_empty() || self.has_intersections() {
            return Err(NoRings);
        }
        self.create_ends();
        self.find_split_locations()?;
        match self.split_locations.len() {
            0 => self.add_all_rings(&self.ends.clone(), false)?,
            1..=MAX_SPLIT_LOCATIONS => self.create_complex_rings()?,
            _ => return Err(NoRings),
        }
        let mut rings = Vec::new();
        for ring in self.rings.iter().flatten() {
            if ring.outer.is_none() {
                rings.push(self.finish_ring(ring, true));
                for &inner in &ring.inner {
                    rings.push(self.finish_ring(self.ring(inner)?, false));
                }
            }
        }
        Ok(rings)
    }

    fn finish_ring(&self, ring: &ProtoRing, is_outer: bool) -> Ring {
        let segments = ring.segments.iter().map(|&segment| &self.segments[segment]);
        let first = segments.clone().next().map(Segment::start);
        let nodes = first.into_iter().chain(segments.map(Segment::stop));
        Ring {
            is_outer,
            nodes: nodes.collect(),
        }
    }
}

/// The rings of a closed way, empty when no rings can be built. `None` with
/// fewer than two nodes or with a location that is not valid.
pub fn rings_from_way(nodes: &[NodeRef]) -> Option<Rings> {
    if nodes.len() < 2 {
        return None;
    }
    let mut assembler = Assembler::default();
    assembler.add_way(nodes).ok()?;
    Some(assembler.create_rings().unwrap_or_default())
}

/// The same for a relation. `ways` are its member ways in the order of the
/// members.
pub fn rings_from_relation(members: &[Member], ways: &[&Object]) -> Option<Rings> {
    if members.is_empty() {
        return None;
    }
    let mut assembler = Assembler::default();
    let mut ids = HashSet::new();
    for way in ways {
        // A way can be a member more than once.
        if let Data::Way(nodes) = &way.data
            && ids.insert(way.id)
        {
            assembler.add_way(nodes).ok()?;
        }
    }
    Some(assembler.create_rings().unwrap_or_default())
}

/// The ids of the member ways, in the order of the members.
pub fn way_ids(members: &[Member]) -> impl Iterator<Item = i64> {
    let ways = members.iter().filter(|m| m.item_type == ItemType::Way);
    ways.map(|member| member.id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn way(id: i64, points: &[(i32, i32)]) -> Object {
        let node = |&(x, y): &(i32, i32)| NodeRef {
            id: i64::from(x) * 100 + i64::from(y),
            location: Location::new(x, y),
        };
        let mut way = Object::new(Data::Way(Box::new(points.iter().map(node).collect())));
        way.id = id;
        way
    }

    /// The rings as text, the outer ones with a `+`.
    fn rings(ways: &[Object]) -> Option<Vec<String>> {
        let member = |way: &Object| Member::new(ItemType::Way, way.id, b"").unwrap();
        let members: Vec<Member> = ways.iter().map(member).collect();
        let ways: Vec<&Object> = ways.iter().collect();
        let rings = rings_from_relation(&members, &ways)?;
        let text = |ring: &Ring| {
            let sign = if ring.is_outer { "+" } else { "-" };
            let ids = ring.nodes.iter().map(|node| node.id.to_string());
            sign.to_string() + &ids.collect::<Vec<_>>().join(",")
        };
        Some(rings.iter().map(text).collect())
    }

    #[test]
    fn simple_rings() {
        let outer = [(1, 1), (1, 9), (9, 9), (9, 1), (1, 1)];
        assert_eq!(rings(&[way(1, &outer)]).unwrap(), ["+101,901,909,109,101"]);
        // Two halves of a ring with a hole.
        let hole = [(3, 3), (5, 3), (5, 5), (3, 3)];
        let ways = [way(1, &outer[..3]), way(2, &hole), way(3, &outer[2..])];
        let expected = ["+101,901,909,109,101", "-303,505,503,303"];
        assert_eq!(rings(&ways).unwrap(), expected);
        // An island in the hole of another ring is an outer ring.
        let hole = way(2, &[(2, 2), (8, 2), (8, 8), (2, 8), (2, 2)]);
        let island = way(3, &[(4, 4), (6, 4), (6, 6), (4, 4)]);
        let found = rings(&[island, hole, way(1, &outer)]).unwrap();
        let signs: Vec<_> = found.iter().map(|ring| &ring[..1]).collect();
        assert_eq!(signs, ["+", "-", "+"]);
    }

    #[test]
    fn broken_rings() {
        let no_rings = Some(Vec::new());
        assert_eq!(rings(&[way(1, &[(1, 1), (1, 9), (9, 9)])]), no_rings);
        let crossed = [(1, 1), (9, 9), (9, 1), (1, 9), (1, 1)];
        assert_eq!(rings(&[way(1, &crossed)]), no_rings);
        assert_eq!(rings(&[way(1, &[(1, 1), (1, 9), (1, 1)])]), no_rings);
        assert_eq!(rings(&[way(1, &[(1, 1), (i32::MAX, 9), (1, 1)])]), None);
        assert_eq!(rings(&[]), None);
    }

    #[test]
    fn touching_rings() {
        // Two triangles with a common point.
        let ways = [
            way(1, &[(1, 1), (5, 5), (1, 9), (1, 1)]),
            way(2, &[(5, 5), (9, 1), (9, 9), (5, 5)]),
        ];
        let found = rings(&ways).unwrap();
        assert_eq!(found.len(), 2);
        assert!(found.iter().all(|ring| ring.starts_with('+')));
        // A hole that touches the outer ring.
        let ways = [
            way(1, &[(1, 1), (9, 1), (9, 9), (1, 9), (1, 5), (1, 1)]),
            way(2, &[(1, 5), (5, 4), (5, 6), (1, 5)]),
        ];
        let found = rings(&ways).unwrap();
        let signs: Vec<_> = found.iter().map(|ring| &ring[..1]).collect();
        assert_eq!(signs, ["+", "-"]);
        // A hole that touches it in two points.
        let ways = [
            way(1, &[(1, 1), (9, 1), (9, 5), (9, 9), (1, 9), (1, 5), (1, 1)]),
            way(2, &[(1, 5), (5, 3), (9, 5), (5, 7), (1, 5)]),
        ];
        assert_eq!(rings(&ways).unwrap().len(), 2);
    }
}
