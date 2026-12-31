// Ported from io/detail/output_format.hpp of libosmium.
//
// Copyright 2013-2026 Jochen Topf <jochen@topf.org> and others (see README).
//
// Distributed under the Boost Software License, Version 1.0.
// The full text is in LICENSE.txt.
//! The part all output formats have in common.

use crate::buffer::Buffer;
use crate::debug_output::DebugOutput;
use crate::error::Result;
use crate::file::{File, Format};
use crate::header::Header;
use crate::ids_output::IdsOutput;
use crate::object::Object;
use crate::opl_output::OplOutput;
use crate::pbf_output::PbfOutput;
use crate::xml_output::XmlOutput;

pub(crate) trait OutputFormat {
    fn header(&mut self, _header: &Header, _out: &mut Vec<u8>) -> Result<()> {
        Ok(())
    }

    fn buffer(&mut self, buffer: &Buffer, out: &mut Vec<u8>) -> Result<()>;

    /// Whether objects can be added one by one without a buffer.
    fn takes_objects(&self) -> bool {
        false
    }

    /// Adds a single object when the format can do it.
    fn add_object(&mut self, _object: &Object, _out: &mut Vec<u8>) {}

    /// Adds a packed block of a PBF file. Returns false when the format has no
    /// such blocks.
    fn add_blob(&mut self, _blob: &[u8], _out: &mut Vec<u8>) -> bool {
        false
    }

    /// Starts the work for the end of the file without waiting for it.
    fn prepare_end(&mut self, _out: &mut Vec<u8>) {}

    fn end(&mut self, _out: &mut Vec<u8>) -> Result<()> {
        Ok(())
    }

    /// Leaves only what was finished before an error.
    fn give_up(&mut self, out: &mut Vec<u8>) {
        out.clear();
    }
}

/// Ported from io/detail/blackhole_output_format.hpp, writes nothing.
struct BlackholeOutput;

impl OutputFormat for BlackholeOutput {
    fn buffer(&mut self, _buffer: &Buffer, _out: &mut Vec<u8>) -> Result<()> {
        Ok(())
    }
}

pub(crate) fn create(file: &File) -> Result<Box<dyn OutputFormat>> {
    Ok(match file.format {
        Format::Opl => Box::new(OplOutput::from_file(file)?),
        Format::Xml => Box::new(XmlOutput::from_file(file)?),
        Format::Pbf => Box::new(PbfOutput::from_file(file)?),
        Format::Debug => Box::new(DebugOutput::from_file(file)?),
        Format::Ids => Box::new(IdsOutput::from_file(file)),
        Format::Blackhole => Box::new(BlackholeOutput),
        Format::Unknown | Format::Json | Format::O5m => {
            return Err(file.unsupported("writing"));
        }
    })
}
