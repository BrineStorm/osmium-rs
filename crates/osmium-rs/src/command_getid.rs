// Ported from command_getid.cpp.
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
//! The command `getid`.

use crate::cmd::{self, Command, Common, Inputs, Output, Setup};
use crate::id_file::{self, Ids};
use crate::program_options::{Group, Options, switch};
use osmium_oxide::header::Header;
use osmium_oxide::id_set::IdSet;
use osmium_oxide::object::{Data, Entity, Member, Object};
use osmium_oxide::progress_bar::ProgressBar;
use osmium_oxide::reader::{Reader, ReaderOptions};
use osmium_oxide::relations_map::RelationsMapStash;
use osmium_oxide::types::{EntityBits, ItemType};
use osmium_oxide::{Error, Result};
use std::io::Write;

struct GetId {
    common: Common,
    inputs: Inputs,
    output: Output,
    default_type: ItemType,
    /// The requested ids.
    matching: Ids,
    /// The requested ids and the ones they refer to.
    ids: Ids,
    add_referenced: bool,
    with_history: bool,
    remove_tags: bool,
    verbose_ids: bool,
}

pub fn setup(args: Vec<Vec<u8>>, out: &mut dyn Write) -> Setup {
    let mut own = id_file::options();
    own.extend([
        switch("with-history,H", "Make it work with history files"),
        switch("add-referenced,r", "Recursively add referenced objects"),
        switch(
            "remove-tags,t",
            "Remove tags from objects not explicitly requested",
        ),
        switch("verbose-ids", "Print all requested and missing IDs"),
    ]);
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
                 {program} getid [OPTIONS] OSM-FILE -i ID-FILE\n       \
                 {program} getid [OPTIONS] OSM-FILE -I ID-OSM-FILE";
    let parsed = Common::parse("getid", usage, &options, args, out)?;
    let Some((mut common, matches)) = parsed else {
        return Ok(None);
    };
    common.setup_progress(&matches)?;
    let inputs = Inputs::single(&matches)?;
    let output = Output::new(&matches)?;
    let add_referenced = matches.has("add-referenced");
    if add_referenced && inputs.has_stdin() {
        return Err(Error::new(
            "Can not read OSM input from STDIN when --add-referenced/-r option is used.",
        ));
    }
    let default_type = id_file::default_type(&matches)?;
    let remove_tags = matches.has("remove-tags");
    if remove_tags && !add_referenced {
        warn!("Warning! Without -r/--add-referenced use of -t/--remove-tags isn't doing anything.");
    }
    let verbose_ids = matches.has("verbose-ids");
    common.verbose.verbose |= verbose_ids;
    let ids = id_file::read(&matches, &inputs, &common.verbose)?;
    Ok(Some(Box::new(GetId {
        common,
        inputs,
        output,
        default_type,
        matching: ids.clone(),
        ids,
        add_referenced,
        with_history: matches.has("with-history"),
        remove_tags,
        verbose_ids,
    })))
}

/// Calls the function with every object of the types.
pub fn for_each_object(
    inputs: &Inputs,
    options: impl Into<ReaderOptions>,
    mut function: impl FnMut(&Object),
) -> Result<()> {
    let mut reader = Reader::new(inputs.file(), options)?;
    while let Some(buffer) = reader.read()? {
        for entity in &buffer.entities {
            if let Entity::Object(object) = entity {
                function(object);
            }
        }
    }
    reader.close()
}

/// Adds the nodes and ways of a relation.
pub fn add_nodes_and_ways(members: &[Member], ids: &mut Ids) {
    for member in members {
        if matches!(member.item_type, ItemType::Node | ItemType::Way) {
            let ids = ids.get_mut(member.item_type);
            ids.insert(member.id.unsigned_abs());
        }
    }
}

/// Adds the nodes and ways of all relations in the set.
pub fn find_nodes_and_ways(
    inputs: &Inputs,
    options: impl Into<ReaderOptions>,
    ids: &mut Ids,
) -> Result<()> {
    for_each_object(inputs, options, |object| {
        if let Data::Relation(members) = &object.data
            && ids
                .get(ItemType::Relation)
                .contains(object.id.unsigned_abs())
        {
            add_nodes_and_ways(members, ids);
        }
    })
}

/// Adds all relations that the ones in `start` contain, at any depth.
pub fn mark_relations(stash: RelationsMapStash, start: &[u64], ids: &mut Ids) {
    let index = stash.parent_to_member();
    for &id in start {
        index.follow(id, |id| ids.get_mut(ItemType::Relation).insert(id));
    }
}

impl GetId {
    fn needed_types(&self) -> EntityBits {
        let mut types = EntityBits::NOTHING;
        for (item_type, bits) in [
            (ItemType::Node, EntityBits::NODE),
            (ItemType::Way, EntityBits::WAY),
            (ItemType::Relation, EntityBits::RELATION),
        ] {
            if !self.ids.get(item_type).is_empty() {
                types |= bits;
            }
        }
        types
    }

    /// Returns whether there are any relations in relations.
    fn find_relations(&mut self) -> Result<bool> {
        let verbose = &self.common.verbose;
        verbose.line(&[b"  Reading input file to find relations in relations..."]);
        let mut stash = RelationsMapStash::default();
        let ids = &mut self.ids;
        let options = ReaderOptions::without_metadata(EntityBits::RELATION);
        for_each_object(&self.inputs, options, |object| {
            let Data::Relation(members) = &object.data else {
                return;
            };
            for member in members.iter() {
                if member.item_type == ItemType::Relation {
                    stash.add(member.id as u64, object.id as u64);
                }
            }
            if ids
                .get(ItemType::Relation)
                .contains(object.id.unsigned_abs())
            {
                add_nodes_and_ways(members, ids);
            }
        })?;
        if stash.is_empty() {
            return Ok(false);
        }
        let start: Vec<u64> = ids.get(ItemType::Relation).iter().collect();
        mark_relations(stash, &start, ids);
        Ok(true)
    }

    fn find_referenced(&mut self) -> Result<()> {
        self.common.verbose.line(&[b"Following references..."]);
        if !self.ids.get(ItemType::Relation).is_empty() && self.find_relations()? {
            let verbose = &self.common.verbose;
            verbose.line(&[b"  Reading input file to find nodes/ways in relations..."]);
            find_nodes_and_ways(
                &self.inputs,
                ReaderOptions::without_metadata(EntityBits::RELATION),
                &mut self.ids,
            )?;
        }
        let verbose = &self.common.verbose;
        if !self.ids.get(ItemType::Way).is_empty() {
            verbose.line(&[b"  Reading input file to find nodes in ways..."]);
            let ids = &mut self.ids;
            for_each_object(
                &self.inputs,
                ReaderOptions::without_metadata(EntityBits::WAY),
                |object| {
                    if let Data::Way(nodes) = &object.data
                        && ids.get(ItemType::Way).contains(object.id.unsigned_abs())
                    {
                        id_file::add_nodes(nodes, ids);
                    }
                },
            )?;
        }
        verbose.line(&[b"Done following references."]);
        Ok(())
    }
}

impl Command for GetId {
    fn common(&self) -> &Common {
        &self.common
    }

    fn show_arguments(&self) {
        let verbose = &self.common.verbose;
        self.inputs.show_single(verbose);
        self.output.show(verbose);
        verbose.line(&[b"  other options:"]);
        let line = |name: &[u8], choice| verbose.line(&[name, cmd::yes_no(choice)]);
        line(b"    add referenced objects: ", self.add_referenced);
        if self.add_referenced {
            line(
                b"    remove tags on non-matching objects: ",
                self.remove_tags,
            );
        }
        line(b"    work with history files: ", self.with_history);
        let name = self.default_type.name().as_bytes();
        verbose.line(&[b"    default object type: ", name]);
        id_file::show(&self.ids, self.verbose_ids, "looking for", verbose);
    }

    fn run(&mut self, _out: &mut dyn Write) -> Result<bool> {
        self.common.verbose.line(&[b"Opening output file..."]);
        let mut writer = self.output.open(Header::default())?;
        if self.add_referenced {
            self.find_referenced()?;
        }
        let verbose = &self.common.verbose;
        verbose.line(&[b"Opening input file..."]);
        let mut reader = Reader::new(self.inputs.file(), self.needed_types())?;
        let mut header = reader.header()?;
        self.output.setup_header(&mut header, None);
        writer.set_header(header);
        verbose.line(&[b"Copying matching objects to output file..."]);
        let is_shown = self.common.display_progress(&self.inputs.files);
        let mut bar = ProgressBar::new(reader.file_size(), is_shown);
        while let Some(buffer) = reader.read()? {
            bar.update(reader.offset());
            for entity in buffer.entities {
                let Entity::Object(mut object) = entity else {
                    continue;
                };
                let (item_type, id) = (object.item_type(), object.id.unsigned_abs());
                let is_match = self.matching.get(item_type).contains(id);
                if !is_match && !self.ids.get(item_type).contains(id) {
                    continue;
                }
                if !self.with_history {
                    self.ids.get_mut(item_type).remove(id);
                }
                if !is_match && self.remove_tags {
                    object.tags.clear();
                }
                writer.write_entity(Entity::Object(object))?;
            }
        }
        bar.done();
        verbose.line(&[b"Closing output file..."]);
        writer.close()?;
        verbose.line(&[b"Closing input file..."]);
        reader.close()?;
        let is_complete = id_file::are_empty(&self.ids);
        if !self.with_history {
            if is_complete {
                verbose.line(&[b"Found all objects."]);
            } else {
                let count: u64 = self.ids.iter().map(IdSet::len).sum();
                verbose.line(&[format!("Did not find {count} object(s).").as_bytes()]);
                if self.verbose_ids {
                    id_file::print_missing(&self.ids);
                }
            }
        }
        self.common.show_memory_used();
        verbose.line(&[b"Done."]);
        Ok(self.with_history || is_complete)
    }
}
