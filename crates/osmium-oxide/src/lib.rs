// Ported from the library of libosmium.
//
// Copyright 2013-2026 Jochen Topf <jochen@topf.org> and others (see README).
//
// Distributed under the Boost Software License, Version 1.0.
// The full text is in LICENSE.txt.
#![doc = include_str!("../README.md")]
#![forbid(unsafe_code)]

pub mod area;
pub mod bounds;
pub mod buffer;
mod bzip2;
mod bzip2_output;
mod bzip2_random;
mod bzip2_sort;
pub mod check_order;
pub mod compact;
pub mod crc;
mod debug_output;
mod deflate;
pub mod error;
pub mod file;
pub mod geometry;
mod gzip;
pub mod header;
pub mod id_set;
mod ids_output;
pub mod location;
pub mod location_index;
mod lz4;
pub mod metadata;
pub mod multipolygon;
mod o5m_input;
pub mod object;
pub mod object_reader;
mod opl_input;
mod opl_output;
pub mod options;
mod output;
mod parallel;
pub mod pbf_block;
mod pbf_input;
mod pbf_output;
pub mod progress_bar;
mod protobuf;
pub mod reader;
pub mod relations_map;
pub mod string_util;
pub mod tags_filter;
pub mod timestamp;
pub mod types;
pub mod verbose_output;
pub mod writer;
mod xml;
mod xml_input;
mod xml_names;
mod xml_output;

pub use error::{Error, ErrorKind, Result};

/// The version of the original, `LIBOSMIUM_VERSION_STRING` in version.hpp.
pub const LIBOSMIUM_VERSION: &str = "2.23.1";
