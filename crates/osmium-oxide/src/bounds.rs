// Ported from osm/box.hpp of libosmium.
//
// Copyright 2013-2026 Jochen Topf <jochen@topf.org> and others (see README).
//
// Distributed under the Boost Software License, Version 1.0.
// The full text is in LICENSE.txt.
//! Bounding boxes.

use crate::location::Location;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Bounds {
    pub bottom_left: Location,
    pub top_right: Location,
}

impl Bounds {
    /// Locations that are not valid have no effect.
    pub fn extend(&mut self, location: Location) {
        if !location.valid() {
            return;
        }
        if self.bottom_left.is_set() {
            self.bottom_left.x = self.bottom_left.x.min(location.x);
            self.bottom_left.y = self.bottom_left.y.min(location.y);
            self.top_right.x = self.top_right.x.max(location.x);
            self.top_right.y = self.top_right.y.max(location.y);
        } else {
            self.bottom_left = location;
            self.top_right = location;
        }
    }

    pub fn extend_box(&mut self, other: &Self) {
        self.extend(other.bottom_left);
        self.extend(other.top_right);
    }

    pub fn is_set(&self) -> bool {
        self.bottom_left.is_set() && self.top_right.is_set()
    }

    pub fn valid(&self) -> bool {
        self.bottom_left.valid() && self.top_right.valid()
    }

    /// Whether the location is in the box or on its border.
    pub fn contains(&self, location: Location) -> bool {
        (self.bottom_left.x..=self.top_right.x).contains(&location.x)
            && (self.bottom_left.y..=self.top_right.y).contains(&location.y)
    }

    /// Whether the boxes have a common point.
    pub fn overlaps(&self, other: &Self) -> bool {
        self.bottom_left.x <= other.top_right.x
            && self.bottom_left.y <= other.top_right.y
            && other.bottom_left.x <= self.top_right.x
            && other.bottom_left.y <= self.top_right.y
    }

    /// Appends the box in the form `(x1,y1,x2,y2)`.
    pub fn append(&self, out: &mut Vec<u8>) {
        if self.is_set() {
            out.push(b'(');
            self.bottom_left.append_without_check(out, b',');
            out.push(b',');
            self.top_right.append_without_check(out, b',');
            out.push(b')');
        } else {
            out.extend_from_slice(b"(undefined)");
        }
    }
}
