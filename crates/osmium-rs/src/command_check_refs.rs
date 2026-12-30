// Ported from command_check_refs.cpp.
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
//! The command `check-refs`.

use crate::cmd::{self, Command, Common, Inputs, Setup, output_error};
use crate::id_file::Ids;
use crate::program_options::{Group, Options, switch};
use osmium_oxide::Result;
use osmium_oxide::check_order::CheckOrder;
use osmium_oxide::id_set::IdSet;
use osmium_oxide::object::{Data, Entity, Member, Object};
use osmium_oxide::progress_bar::ProgressBar;
use osmium_oxide::reader::Reader;
use osmium_oxide::types::{EntityBits, ItemType};
use std::io::Write;

struct CheckRefs {
    common: Common,
    inputs: Inputs,
    show_ids: bool,
    check_relations: bool,
}

pub fn setup(args: Vec<Vec<u8>>, out: &mut dyn Write) -> Setup {
    let options = Options {
        groups: vec![
            Group {
                caption: "COMMAND OPTIONS",
                options: vec![
                    switch("show-ids,i", "Show IDs of missing objects"),
                    switch("check-relations,r", "Also check relations"),
                ],
            },
            cmd::common_options(true),
            cmd::input_options("Format of input file"),
        ],
        positional: vec![cmd::single_input()],
        hidden: Vec::new(),
    };
    let parsed = Common::parse("check-refs", "[OPTIONS] OSM-DATA-FILE", &options, args, out)?;
    let Some((mut common, matches)) = parsed else {
        return Ok(None);
    };
    common.setup_progress(&matches)?;
    Ok(Some(Box::new(CheckRefs {
        common,
        inputs: Inputs::single(&matches)?,
        show_ids: matches.has("show-ids"),
        check_relations: matches.has("check-relations"),
    })))
}

/// What was found so far.
#[derive(Default)]
struct State {
    order: CheckOrder,
    positive: Ids,
    negative: Ids,
    /// Relations that were not there yet and the relations they are in.
    relation_refs: Vec<(i64, i64)>,
    nodes: u64,
    ways: u64,
    relations: u64,
    missing_in_ways: u64,
    missing_nodes: u64,
    missing_ways: u64,
}

impl State {
    /// Returns whether the id is new.
    fn insert(&mut self, item_type: ItemType, id: i64) -> bool {
        let ids = if id > 0 {
            &mut self.positive
        } else {
            &mut self.negative
        };
        ids.get_mut(item_type).insert(id.unsigned_abs())
    }

    fn contains(&self, item_type: ItemType, id: i64) -> bool {
        let ids = if id > 0 {
            &self.positive
        } else {
            &self.negative
        };
        ids.get(item_type).contains(id.unsigned_abs())
    }

    fn used_memory(&self) -> u64 {
        let sets = self.positive.iter().chain(self.negative.iter());
        let refs = self.relation_refs.capacity() * size_of::<(i64, i64)>();
        sets.map(IdSet::used_memory).sum::<u64>() + refs as u64
    }

    /// Removes the relations that came later in the file.
    fn find_missing_relations(&mut self) {
        let mut refs = std::mem::take(&mut self.relation_refs);
        refs.sort_unstable();
        refs.retain(|pair| !self.contains(ItemType::Relation, pair.0));
        self.relation_refs = refs;
    }

    fn has_no_errors(&self) -> bool {
        self.missing_in_ways == 0
            && self.missing_nodes == 0
            && self.missing_ways == 0
            && self.relation_refs.is_empty()
    }
}

impl CheckRefs {
    fn missing(&self, c: char, id: i64, parent: &Object, out: &mut dyn Write) -> Result<()> {
        if !self.show_ids {
            return Ok(());
        }
        let parent_type = char::from(parent.item_type().to_char());
        writeln!(out, "{c}{id} in {parent_type}{}", parent.id).map_err(output_error)
    }

    fn members(
        &self,
        state: &mut State,
        relation: &Object,
        members: &[Member],
        out: &mut dyn Write,
    ) -> Result<()> {
        state.insert(ItemType::Relation, relation.id);
        for member in members {
            // Every node and way counts only once.
            match member.item_type {
                ItemType::Node => {
                    if state.insert(ItemType::Node, member.id) {
                        state.missing_nodes += 1;
                        self.missing('n', member.id, relation, out)?;
                    }
                }
                ItemType::Way => {
                    if state.insert(ItemType::Way, member.id) {
                        state.missing_ways += 1;
                        self.missing('w', member.id, relation, out)?;
                    }
                }
                ItemType::Relation
                    if member.id > relation.id
                        || !state.contains(ItemType::Relation, member.id) =>
                {
                    state.relation_refs.push((member.id, relation.id));
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn check(
        &self,
        state: &mut State,
        object: &Object,
        bar: &mut ProgressBar,
        out: &mut dyn Write,
    ) -> Result<()> {
        state.order.check(object)?;
        let (count, text) = match object.data {
            Data::Node(_) => (&mut state.nodes, "Reading nodes..."),
            Data::Way(_) => (&mut state.ways, "Reading ways..."),
            Data::Relation(_) => (&mut state.relations, "Reading relations..."),
        };
        *count += 1;
        if *count == 1 {
            bar.remove();
            self.common.verbose.line(&[text.as_bytes()]);
        }
        match &object.data {
            Data::Node(_) => {
                state.insert(ItemType::Node, object.id);
            }
            Data::Way(nodes) => {
                if self.check_relations {
                    state.insert(ItemType::Way, object.id);
                }
                for node in nodes.iter() {
                    if !state.contains(ItemType::Node, node.id) {
                        state.missing_in_ways += 1;
                        self.missing('n', node.id, object, out)?;
                    }
                }
            }
            Data::Relation(members) if self.check_relations => {
                self.members(state, object, members, out)?;
            }
            Data::Relation(_) => {}
        }
        Ok(())
    }

    fn report(&self, state: &State) {
        warn!(
            "There are {} nodes, {} ways, and {} relations in this file.",
            state.nodes, state.ways, state.relations
        );
        if !self.check_relations {
            warn!("Nodes in ways missing: {}", state.missing_in_ways);
            return;
        }
        for (name, count) in [
            ("Nodes     in ways     ", state.missing_in_ways),
            ("Nodes     in relations", state.missing_nodes),
            ("Ways      in relations", state.missing_ways),
            ("Relations in relations", state.relation_refs.len() as u64),
        ] {
            warn!("{name} missing: {count}");
        }
    }
}

impl Command for CheckRefs {
    fn common(&self) -> &Common {
        &self.common
    }

    fn show_arguments(&self) {
        let verbose = &self.common.verbose;
        self.inputs.show_single(verbose);
        verbose.line(&[b"  other options:"]);
        verbose.line(&[b"    show ids: ", cmd::yes_no(self.show_ids)]);
        verbose.line(&[b"    check relations: ", cmd::yes_no(self.check_relations)]);
    }

    fn run(&mut self, out: &mut dyn Write) -> Result<bool> {
        let mut reader = Reader::new(self.inputs.file(), EntityBits::ALL)?;
        let is_shown = self.common.display_progress(&self.inputs.files);
        let mut bar = ProgressBar::new(reader.file_size(), is_shown);
        let mut state = State::default();
        while let Some(buffer) = reader.read()? {
            bar.update(reader.offset());
            for entity in &buffer.entities {
                if let Entity::Object(object) = entity {
                    self.check(&mut state, object, &mut bar, out)?;
                }
            }
        }
        bar.done();
        reader.close()?;
        if self.check_relations {
            state.find_missing_relations();
            if self.show_ids {
                for (id, parent) in &state.relation_refs {
                    writeln!(out, "r{id} in r{parent}").map_err(output_error)?;
                }
            }
        }
        self.report(&state);
        let memory = state.used_memory() / (1024 * 1024);
        let verbose = &self.common.verbose;
        verbose.line(&[format!("Memory used for indexes: {memory} MBytes").as_bytes()]);
        self.common.show_memory_used();
        verbose.line(&[b"Done."]);
        Ok(state.has_no_errors())
    }
}
