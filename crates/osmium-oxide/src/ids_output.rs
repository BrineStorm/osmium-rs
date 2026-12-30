// Ported from io/detail/ids_output_format.hpp of libosmium.
//
// Copyright 2013-2026 Jochen Topf <jochen@topf.org> and others (see README).
//
// Distributed under the Boost Software License, Version 1.0.
// The full text is in LICENSE.txt.
//! Writes files that contain only the ids.

use crate::buffer::Buffer;
use crate::error::Result;
use crate::file::File;
use crate::object::Entity;
use crate::output::OutputFormat;
use crate::string_util::append_int;

pub(crate) struct IdsOutput {
    with_type: bool,
}

impl IdsOutput {
    pub fn from_file(file: &File) -> Self {
        Self {
            with_type: !file.options.is_false("ids_with_type"),
        }
    }
}

impl OutputFormat for IdsOutput {
    fn buffer(&mut self, buffer: &Buffer, out: &mut Vec<u8>) -> Result<()> {
        for entity in &buffer.entities {
            if self.with_type {
                out.push(entity.item_type().to_char());
            }
            append_int(
                out,
                match entity {
                    Entity::Object(object) => object.id,
                    Entity::Changeset(changeset) => i64::from(changeset.id),
                },
            );
            out.push(b'\n');
        }
        Ok(())
    }
}
