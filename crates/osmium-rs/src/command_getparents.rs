// Ported from command_getparents.cpp.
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
//! The command `getparents`.

use crate::cmd::{self, Command, Common, Inputs, Output, Setup};
use crate::id_file::{self, Ids};
use crate::program_options::{Group, Options, switch};
use osmium_oxide::Result;
use osmium_oxide::object::{Data, Entity, Object};
use osmium_oxide::progress_bar::ProgressBar;
use osmium_oxide::reader::Reader;
use osmium_oxide::types::{EntityBits, ItemType};
use std::io::Write;

struct GetParents {
    common: Common,
    inputs: Inputs,
    output: Output,
    default_type: ItemType,
    ids: Ids,
    add_self: bool,
    verbose_ids: bool,
}

pub fn setup(args: Vec<Vec<u8>>, out: &mut dyn Write) -> Setup {
    let mut own = id_file::options();
    own.push(switch(
        "add-self,s",
        "Add objects with specified IDs themselves",
    ));
    own.push(switch("verbose-ids", "Print all requested IDs"));
    let options = Options {
        groups: vec![
            Group {
                caption: "COMMAND OPTIONS",
                options: own,
            },
            cmd::common_options(true),
            cmd::input_options("Format of input file"),
            cmd::output_options(),
        ],
        positional: id_file::positional(),
        hidden: Vec::new(),
    };
    let usage = "[OPTIONS] OSM-FILE ID...\n       \
                 {program} getparents [OPTIONS] OSM-FILE -i ID-FILE\n       \
                 {program} getparents [OPTIONS] OSM-FILE -I ID-OSM-FILE";
    let parsed = Common::parse("getparents", usage, &options, args, out)?;
    let Some((mut common, matches)) = parsed else {
        return Ok(None);
    };
    common.setup_progress(&matches)?;
    let inputs = Inputs::single(&matches)?;
    let output = Output::new(&matches)?;
    let default_type = id_file::default_type(&matches)?;
    let verbose_ids = matches.has("verbose-ids");
    common.verbose.verbose |= verbose_ids;
    let ids = id_file::read(&matches, &inputs, &common.verbose)?;
    Ok(Some(Box::new(GetParents {
        common,
        inputs,
        output,
        default_type,
        ids,
        add_self: matches.has("add-self"),
        verbose_ids,
    })))
}

impl GetParents {
    fn needed_types(&self) -> EntityBits {
        let mut types = EntityBits::RELATION;
        if !self.ids.get(ItemType::Node).is_empty() {
            types |= EntityBits::WAY;
            if self.add_self {
                types |= EntityBits::NODE;
            }
        }
        if self.add_self && !self.ids.get(ItemType::Way).is_empty() {
            types |= EntityBits::WAY;
        }
        types
    }

    fn is_wanted(&self, object: &Object) -> bool {
        let has = |item_type, id: i64| self.ids.get(item_type).contains(id.unsigned_abs());
        if self.add_self && has(object.item_type(), object.id) {
            return true;
        }
        match &object.data {
            Data::Node(_) => false,
            Data::Way(nodes) => nodes.iter().any(|node| has(ItemType::Node, node.id)),
            Data::Relation(members) => members.iter().any(|m| has(m.item_type, m.id)),
        }
    }
}

impl Command for GetParents {
    fn common(&self) -> &Common {
        &self.common
    }

    fn show_arguments(&self) {
        let verbose = &self.common.verbose;
        self.inputs.show_single(verbose);
        self.output.show(verbose);
        verbose.line(&[b"  other options:"]);
        verbose.line(&[b"    add self: ", cmd::yes_no(self.add_self)]);
        let name = self.default_type.name().as_bytes();
        verbose.line(&[b"    default object type: ", name]);
        id_file::show(&self.ids, self.verbose_ids, "looking for", verbose);
    }

    fn run(&mut self, _out: &mut dyn Write) -> Result<bool> {
        let verbose = &self.common.verbose;
        verbose.line(&[b"Opening input file..."]);
        let mut reader = Reader::new(self.inputs.file(), self.needed_types())?;
        verbose.line(&[b"Opening output file..."]);
        let mut header = reader.header()?;
        self.output.setup_header(&mut header, None);
        let mut writer = self.output.open(header)?;
        verbose.line(&[b"Copying matching objects to output file..."]);
        let is_shown = self.common.display_progress(&self.inputs.files);
        let mut bar = ProgressBar::new(reader.file_size(), is_shown);
        while let Some(buffer) = reader.read()? {
            bar.update(reader.offset());
            for entity in buffer.entities {
                if matches!(&entity, Entity::Object(object) if self.is_wanted(object)) {
                    writer.write_entity(entity)?;
                }
            }
        }
        bar.done();
        verbose.line(&[b"Closing output file..."]);
        writer.close()?;
        verbose.line(&[b"Closing input file..."]);
        reader.close()?;
        self.common.show_memory_used();
        verbose.line(&[b"Done."]);
        Ok(true)
    }
}
