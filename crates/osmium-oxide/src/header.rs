// Ported from io/header.hpp of libosmium.
//
// Copyright 2013-2026 Jochen Topf <jochen@topf.org> and others (see README).
//
// Distributed under the Boost Software License, Version 1.0.
// The full text is in LICENSE.txt.
//! The header of an OSM file.

use crate::bounds::Bounds;
use crate::options::Options;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Header {
    pub options: Options,
    pub boxes: Vec<Bounds>,
    /// Set for files with changes or history.
    pub has_multiple_object_versions: bool,
}
