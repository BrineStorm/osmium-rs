// Ported from command_tags_filter.cpp.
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
//! The command `tags-filter`.

use crate::cmd::{self, Command, Common, Inputs, Output, Setup};
use crate::command_getid::{
    add_nodes_and_ways, find_nodes_and_ways, for_each_object, mark_relations,
};
use crate::id_file::{self, Ids};
use crate::program_options::{Group, Options, switch, value, values};
use crate::util;
use osmium_oxide::header::Header;
use osmium_oxide::id_set::NwrArray;
use osmium_oxide::object::{Data, Entity, Object};
use osmium_oxide::progress_bar::ProgressBar;
use osmium_oxide::reader::{Reader, ReaderOptions};
use osmium_oxide::relations_map::RelationsMapStash;
use osmium_oxide::tags_filter::TagsFilter;
use osmium_oxide::types::{EntityBits, ItemType};
use osmium_oxide::writer::Writer;
use osmium_oxide::{Error, Result};
use std::io::Write;

/// The rules for nodes, ways, relations and areas.
#[derive(Default)]
struct Filters {
    nwr: NwrArray<TagsFilter>,
    areas: TagsFilter,
    invert: bool,
}

struct FilterTags {
    common: Common,
    inputs: Inputs,
    output: Output,
    filters: Filters,
    add_referenced: bool,
    remove_tags: bool,
    referenced: Ids,
    matching: Ids,
    passes: u32,
}

pub fn setup(args: Vec<Vec<u8>>, out: &mut dyn Write) -> Setup {
    let options = Options {
        groups: vec![
            Group {
                caption: "COMMAND OPTIONS",
                options: vec![
                    value("expressions,e", "Read filter expressions from file"),
                    switch(
                        "invert-match,i",
                        "Invert the sense of matching, exclude objects with matching tags",
                    ),
                    switch("omit-referenced,R", "Omit referenced objects"),
                    switch("remove-tags,t", "Remove tags from non-matching objects"),
                ],
            },
            cmd::common_options(true),
            cmd::input_options("Format of input file"),
            cmd::output_options(),
        ],
        positional: vec![
            value("input-filename", "OSM input file"),
            values("expression-list", "Filter expressions"),
        ],
        hidden: Vec::new(),
    };
    let usage = "[OPTIONS] OSM-FILE FILTER-EXPRESSION...\n       \
                 {program} tags-filter [OPTIONS] --expressions=FILE OSM-FILE";
    let parsed = Common::parse("tags-filter", usage, &options, args, out)?;
    let Some((mut common, matches)) = parsed else {
        return Ok(None);
    };
    common.setup_progress(&matches)?;
    let inputs = Inputs::single(&matches)?;
    let output = Output::new(&matches)?;
    let add_referenced = !matches.has("omit-referenced");
    if add_referenced && inputs.name() == b"-" {
        return Err(Error::new(
            "Can not read OSM input from STDIN (unless --omit-referenced/-R option is used).",
        ));
    }
    let mut filters = Filters {
        invert: matches.has("invert-match"),
        ..Filters::default()
    };
    for expression in matches.values("expression-list") {
        filters.add(expression)?;
    }
    if let Some(name) = matches.value("expressions") {
        common.verbose.line(&[b"Reading expressions file..."]);
        for expression in util::expressions(&util::read_file(name)?) {
            filters.add(expression)?;
        }
    }
    Ok(Some(Box::new(FilterTags {
        common,
        inputs,
        output,
        filters,
        add_referenced,
        remove_tags: matches.has("remove-tags"),
        referenced: Ids::default(),
        matching: Ids::default(),
        passes: 0,
    })))
}

impl Filters {
    fn add(&mut self, expression: &[u8]) -> Result<()> {
        let (types, expression) = util::filter_expression(expression)?;
        let matcher = util::tag_matcher(expression);
        for (bits, filter) in [
            (EntityBits::NODE, self.nwr.get_mut(ItemType::Node)),
            (EntityBits::AREA, &mut self.areas),
        ] {
            if types.has(bits) {
                filter.add_rule(true, matcher.clone());
            }
        }
        for (bits, item_type) in [
            (EntityBits::WAY, ItemType::Way),
            (EntityBits::RELATION, ItemType::Relation),
        ] {
            if types.has(bits) {
                let filter = self.nwr.get_mut(item_type);
                filter.add_rule(true, matcher.clone());
            }
        }
        Ok(())
    }

    /// Whether there are rules for the type.
    fn has(&self, item_type: ItemType) -> bool {
        let is_area = item_type != ItemType::Node && !self.areas.is_empty();
        is_area || !self.nwr.get(item_type).is_empty()
    }

    /// Whether the object should be in the output.
    fn accept(&self, object: &Object) -> bool {
        let tags = &object.tags;
        let is_area = || match &object.data {
            Data::Node(_) => false,
            Data::Way(nodes) => {
                let ends = nodes.first().zip(nodes.last());
                nodes.len() >= 4 && ends.is_some_and(|(first, last)| first.id == last.id)
            }
            Data::Relation(_) => {
                matches!(tags.get(b"type"), Some(b"multipolygon" | b"boundary"))
            }
        };
        let matches = self.nwr.get(object.item_type()).accepts_any(tags)
            || (is_area() && self.areas.accepts_any(tags));
        matches != self.invert
    }
}

impl FilterTags {
    fn needed_types(&self) -> EntityBits {
        if self.filters.invert {
            return EntityBits::NWR;
        }
        let mut types = EntityBits::NOTHING;
        for (item_type, bits) in [
            (ItemType::Node, EntityBits::NODE),
            (ItemType::Way, EntityBits::WAY),
            (ItemType::Relation, EntityBits::RELATION),
        ] {
            if !self.referenced.get(item_type).is_empty() || self.filters.has(item_type) {
                types |= bits;
            }
        }
        types
    }

    /// Returns whether there are any relations in relations.
    fn find_relations(&mut self) -> Result<bool> {
        let verbose = &self.common.verbose;
        verbose.line(&[b"  Reading input file to find relations in relations..."]);
        self.passes += 1;
        let mut stash = RelationsMapStash::default();
        for_each_object(&self.inputs, EntityBits::RELATION, |object| {
            if let Data::Relation(members) = &object.data {
                stash.add_members(object, members);
                if self.filters.accept(object) {
                    let matching = self.matching.get_mut(ItemType::Relation);
                    matching.insert(object.id.unsigned_abs());
                    add_nodes_and_ways(members, &mut self.referenced);
                }
            }
        })?;
        if stash.is_empty() {
            return Ok(false);
        }
        let start: Vec<u64> = self.matching.get(ItemType::Relation).iter().collect();
        mark_relations(stash, &start, &mut self.referenced);
        Ok(true)
    }

    fn find_nodes_in_ways(&mut self) -> Result<()> {
        let verbose = &self.common.verbose;
        verbose.line(&[b"  Reading input file to find nodes in ways..."]);
        self.passes += 1;
        for_each_object(&self.inputs, EntityBits::WAY, |object| {
            let Data::Way(nodes) = &object.data else {
                return;
            };
            let id = object.id.unsigned_abs();
            if self.filters.accept(object) {
                self.matching.get_mut(ItemType::Way).insert(id);
                id_file::add_nodes(nodes, &mut self.referenced);
            } else if self.referenced.get(ItemType::Way).contains(id) {
                id_file::add_nodes(nodes, &mut self.referenced);
            }
        })
    }

    fn find_referenced(&mut self) -> Result<()> {
        self.common.verbose.line(&[b"Following references..."]);
        let has_relations = self.filters.has(ItemType::Relation) || self.filters.invert;
        if has_relations && self.find_relations()? {
            let verbose = &self.common.verbose;
            verbose.line(&[b"  Reading input file to find nodes/ways in relations..."]);
            self.passes += 1;
            find_nodes_and_ways(&self.inputs, EntityBits::RELATION, &mut self.referenced)?;
        }
        if !self.referenced.get(ItemType::Way).is_empty() || self.filters.has(ItemType::Way) {
            self.find_nodes_in_ways()?;
        }
        self.common.verbose.line(&[b"Done following references."]);
        Ok(())
    }

    fn copy(&mut self, reader: &mut Reader, writer: &mut Writer) -> Result<()> {
        let verbose = &self.common.verbose;
        verbose.line(&[b"Copying matching objects to output file..."]);
        self.passes += 1;
        let is_shown = self.common.display_progress(&self.inputs.files);
        let mut bar = ProgressBar::new(reader.file_size(), is_shown);
        while let Some(buffer) = reader.read()? {
            bar.update(reader.offset());
            for entity in buffer.entities {
                let Entity::Object(mut object) = entity else {
                    continue;
                };
                let (item_type, id) = (object.item_type(), object.id.unsigned_abs());
                // With `add_referenced`, ways and relations were checked
                // before.
                let is_open = !self.add_referenced || item_type == ItemType::Node;
                let is_match = self.matching.get(item_type).contains(id)
                    || (is_open && self.filters.accept(&object));
                if !is_match {
                    if !self.referenced.get(item_type).contains(id) {
                        continue;
                    }
                    if self.remove_tags {
                        object.tags.clear();
                    }
                }
                writer.write_entity(Entity::Object(object))?;
            }
        }
        bar.done();
        Ok(())
    }
}

impl Command for FilterTags {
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
        line(b"    invert match: ", self.filters.invert);
        if self.add_referenced {
            line(
                b"    remove tags on non-matching objects: ",
                self.remove_tags,
            );
        }
        verbose.line(&[b"  looking for tags..."]);
        line(b"    on nodes: ", self.filters.has(ItemType::Node));
        line(b"    on ways: ", self.filters.has(ItemType::Way));
        line(b"    on relations: ", self.filters.has(ItemType::Relation));
    }

    fn run(&mut self, _out: &mut dyn Write) -> Result<bool> {
        self.common.verbose.line(&[b"Opening output file..."]);
        let mut writer = self.output.open(Header::default())?;
        if self.add_referenced {
            self.find_referenced()?;
        }
        self.common.verbose.line(&[b"Opening input file..."]);
        // Expressions match only objects with tags.
        let options = ReaderOptions {
            untagged: self.add_referenced || self.filters.invert,
            ..self.needed_types().into()
        };
        let mut reader = Reader::new(self.inputs.file(), options)?;
        let mut header = reader.header()?;
        self.output.setup_header(&mut header, None);
        writer.set_header(header);
        self.copy(&mut reader, &mut writer)?;
        let verbose = &self.common.verbose;
        verbose.line(&[b"Closing output file..."]);
        writer.close()?;
        verbose.line(&[b"Closing input file..."]);
        reader.close()?;
        self.common.show_memory_used();
        let passes = self.passes;
        let line = format!("Needed {passes} pass(es) through the input file.");
        verbose.line(&[line.as_bytes()]);
        verbose.line(&[b"Done."]);
        Ok(true)
    }
}
