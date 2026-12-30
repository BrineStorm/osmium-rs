// Ported from extract/strategy.hpp, extract/strategy_simple.cpp,
// extract/strategy_complete_ways.cpp, extract/strategy_smart.cpp and
// extract/strategy_complete_ways_with_history.cpp.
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
//! The strategies of `extract` for objects that are only partly in a region.

use crate::cmd::warn_bytes;
use crate::extract::{Extract, Regions};
use crate::util::split;
use osmium_oxide::check_order::CheckOrder;
use osmium_oxide::file::File;
use osmium_oxide::id_set::{IdSets, NwrArray};
use osmium_oxide::object::{Data, Entity, Object};
use osmium_oxide::options::Options;
use osmium_oxide::progress_bar::ProgressBar;
use osmium_oxide::reader::{Candidate, Filter, Reader, ReaderOptions};
use osmium_oxide::relations_map::{RelationsMapIndex, RelationsMapStash};
use osmium_oxide::tags_filter::{StringMatcher, TagMatcher, TagsFilter};
use osmium_oxide::types::{EntityBits, ItemType};
use osmium_oxide::verbose_output::VerboseOutput;
use osmium_oxide::{Error, Result};
use std::sync::{Arc, OnceLock};

pub enum Strategy {
    Simple,
    CompleteWays { types: EntityBits },
    CompleteWaysWithHistory,
    Smart(Smart),
}

/// The options of the strategy `smart`.
pub struct Smart {
    /// The types of relations that are completed. All types if it is empty.
    types: Vec<Vec<u8>>,
    percentage: u64,
    tags: Vec<Vec<u8>>,
    filter: TagsFilter,
}

/// The ids for all extracts. The sets have the numbers of the extracts.
#[derive(Clone, Default)]
struct Ids {
    /// Objects in the region and objects that refer to them.
    inside: NwrArray<Arc<IdSets>>,
    /// Objects that complete the others.
    extra: NwrArray<IdSets>,
}

/// The extracts that a step has found for one object.
struct Found {
    numbers: Vec<usize>,
    /// How many nodes, ways or members were found for each extract.
    counts: Vec<usize>,
}

fn has(ids: &IdSets, id: i64) -> bool {
    ids.find(id.unsigned_abs()).next().is_some()
}

fn id(object: &Object) -> u64 {
    object.id.unsigned_abs()
}

impl Found {
    fn new(extracts: usize) -> Self {
        Self {
            numbers: Vec::new(),
            counts: vec![0; extracts],
        }
    }

    fn clear(&mut self) {
        // Most objects are in no extract.
        if !self.numbers.is_empty() {
            for number in self.numbers.drain(..) {
                self.counts[number] = 0;
            }
        }
    }

    fn add(&mut self, numbers: impl Iterator<Item = usize>) {
        numbers.for_each(|number| self.add_one(number));
    }

    fn add_one(&mut self, number: usize) {
        if self.counts[number] == 0 {
            self.numbers.push(number);
        }
        self.counts[number] += 1;
    }

    /// Errors must come in the order of the extracts.
    fn sort(&mut self) {
        if self.numbers.len() > 1 {
            self.numbers.sort_unstable();
        }
    }
}

impl Ids {
    fn is_inside(&self, item_type: ItemType, id: i64) -> impl Iterator<Item = usize> {
        self.inside.get(item_type).find(id.unsigned_abs())
    }

    /// Whether an extract needs the object.
    fn has(&self, item_type: ItemType, id: i64) -> bool {
        has(self.inside.get(item_type), id) || has(self.extra.get(item_type), id)
    }

    fn insert(&mut self, object: &Object, found: &Found) {
        if found.numbers.is_empty() {
            return;
        }
        let ids = Arc::make_mut(self.inside.get_mut(object.item_type()));
        for &number in &found.numbers {
            ids.insert(number, id(object));
        }
    }

    /// Adds an object that completes others. Nothing is needed for objects that
    /// are inside already.
    fn insert_extra(&mut self, number: usize, item_type: ItemType, id: i64) {
        let id = id.unsigned_abs();
        if !self.inside.get(item_type).contains(number, id) {
            self.extra.get_mut(item_type).insert(number, id);
        }
    }

    /// Finds the extracts with a node or way that the object refers to.
    fn find_references(&self, object: &Object, found: &mut Found) {
        found.clear();
        match &object.data {
            Data::Node(_) => {}
            Data::Way(nodes) => {
                for node in nodes.iter() {
                    found.add(self.is_inside(ItemType::Node, node.id));
                }
            }
            Data::Relation(members) => {
                let others = members.iter().filter(|m| m.item_type != ItemType::Relation);
                for member in others {
                    found.add(self.is_inside(member.item_type, member.id));
                }
            }
        }
        found.sort();
    }

    /// Adds all relations that contain the selected ones, at any depth.
    fn add_parents(&mut self, map: &RelationsMapIndex) {
        let relations = Arc::make_mut(self.inside.get_mut(ItemType::Relation));
        for (number, id) in relations.iter().collect::<Vec<_>>() {
            map.follow(id, |parent| relations.insert(number, parent));
        }
    }

    /// Selects all nodes of a way.
    fn add_nodes(&mut self, number: usize, way: &Object) {
        if let Data::Way(nodes) = &way.data {
            for node in nodes.iter() {
                self.insert_extra(number, ItemType::Node, node.id);
            }
        }
    }
}

fn number(text: &[u8]) -> u64 {
    let text = std::str::from_utf8(text)
        .unwrap_or_default()
        .trim_ascii_start();
    text.parse::<i64>()
        .ok()
        .and_then(|n| n.try_into().ok())
        .unwrap_or(0)
}

fn tag_matcher(tag: &[u8]) -> TagMatcher {
    let equal = |text: &[u8]| StringMatcher::Equal(text.to_vec());
    let at = tag.iter().position(|&c| c == b'=');
    TagMatcher {
        key: equal(&tag[..at.unwrap_or(tag.len())]),
        value: at.map(|at| equal(&tag[at + 1..])),
        invert: false,
    }
}

/// The parts between commas that are not empty.
fn list(text: &[u8]) -> Vec<Vec<u8>> {
    let parts = split(text, b',').into_iter();
    parts
        .filter(|part| !part.is_empty())
        .map(Into::into)
        .collect()
}

impl Smart {
    fn new(options: &Options) -> Self {
        let mut smart = Self {
            types: vec![b"multipolygon".to_vec()],
            percentage: 100,
            tags: Vec::new(),
            filter: TagsFilter::new(true),
        };
        for (name, value) in options.iter() {
            match name.as_slice() {
                b"types" => {
                    smart.types = match value.as_slice() {
                        b"" | b"any" | b"true" => Vec::new(),
                        types => list(types),
                    };
                }
                b"complete-partial-relations" if value.is_empty() => {}
                b"complete-partial-relations" => {
                    smart.percentage = match number(value) {
                        percentage @ 1..=100 => percentage,
                        _ => 100,
                    };
                }
                b"tags" => {
                    smart.tags = list(value);
                    smart.filter = TagsFilter::new(false);
                    for tag in &smart.tags {
                        smart.filter.add_rule(true, tag_matcher(tag));
                    }
                }
                _ => warn_about_option(name, "smart"),
            }
        }
        smart
    }

    fn has_type(&self, relation: &Object) -> bool {
        let is_type = |text: &[u8]| self.types.iter().any(|other| other == text);
        self.types.is_empty() || relation.tags.get(b"type").is_some_and(is_type)
    }

    /// Whether all nodes and ways of the relation are added.
    /// `count` members are inside, at least one.
    fn is_completed(&self, relation: &Object, members: usize, count: usize) -> bool {
        let is_enough = count as u64 * 100 >= members as u64 * self.percentage;
        self.filter.accepts_any(&relation.tags) && (is_enough || self.has_type(relation))
    }

    fn show(&self, verbose: &VerboseOutput) {
        verbose.line(&[b"Additional strategy options:"]);
        let types = if self.types.is_empty() {
            b"any".to_vec()
        } else {
            self.types.join(&b", "[..])
        };
        verbose.line(&[b"  - [types] relation types: ", &types]);
        let relations = match self.percentage {
            100 => "do not complete partial relations".to_string(),
            percentage => format!(
                "complete partial relations when {percentage}% or more members are in extract"
            ),
        };
        verbose.line(&[b"  - [complete-partial-relations] ", relations.as_bytes()]);
        if self.tags.is_empty() {
            verbose.line(&[b"  - [tags] no tags defined"]);
        } else {
            verbose.line(&[b"  - [tags] ", &self.tags.join(&b","[..])]);
        }
        verbose.line(&[]);
    }
}

fn warn_about_option(name: &[u8], strategy: &str) {
    let end = format!("' for '{strategy}' strategy.");
    warn_bytes(&[b"WARNING: Ignoring unknown option '", name, end.as_bytes()]);
}

/// Finds the extracts that objects are written to.
struct Wanted<'a> {
    ids: NwrArray<[&'a IdSets; 2]>,
    found: Found,
}

impl<'a> Wanted<'a> {
    fn new(ids: &'a Ids, extracts: usize) -> Self {
        let sets_of = |item_type| [ids.inside.get(item_type), ids.extra.get(item_type)];
        Self {
            ids: NwrArray::new(sets_of),
            found: Found::new(extracts),
        }
    }

    fn find(&mut self, object: &Object) -> &Found {
        self.found.clear();
        for sets in self.ids.get(object.item_type()) {
            self.found.add(sets.find(id(object)));
        }
        self.found.sort();
        &self.found
    }
}

/// Reads the file once and calls `visit` with every object.
fn pass(
    bar: &mut ProgressBar,
    file: &File,
    options: impl Into<ReaderOptions>,
    filter: Filter,
    mut visit: impl FnMut(&Object) -> Result<()>,
) -> Result<()> {
    let mut reader = Reader::with_filter(file, options, filter)?;
    while let Some(buffer) = reader.read()? {
        bar.update(reader.offset());
        for entity in &buffer.entities {
            if let Entity::Object(object) = entity {
                visit(object)?;
            }
        }
    }
    reader.close()
}

/// The options for a pass that only selects objects. `tags` are the types for
/// which it needs tags.
fn options(types: EntityBits, tags: EntityBits) -> ReaderOptions {
    ReaderOptions {
        tags,
        ..ReaderOptions::without_metadata(types)
    }
}

fn wanted_objects(ids: &Arc<Ids>) -> Filter {
    let ids = Arc::clone(ids);
    Filter::new(move |object| ids.has(object.item_type, object.id))
}

/// Writes the objects that were selected before.
fn write_pass(
    bar: &mut ProgressBar,
    file: &File,
    types: EntityBits,
    extracts: &mut [Extract],
    ids: Ids,
) -> Result<()> {
    let ids = Arc::new(ids);
    let mut wanted = Wanted::new(&ids, extracts.len());
    pass(bar, file, types, wanted_objects(&ids), |object| {
        write(extracts, wanted.find(object), object)
    })
}

fn write(extracts: &mut [Extract], found: &Found, object: &Object) -> Result<()> {
    for &number in &found.numbers {
        extracts[number].write(object)?;
    }
    Ok(())
}

/// Selects nodes in the regions and objects that refer to selected ones.
struct Selection {
    regions: Arc<Regions>,
    /// The nodes in the regions, as soon as the first way of a sorted file
    /// shows that they are complete.
    nodes: Arc<OnceLock<Arc<IdSets>>>,
    ids: Ids,
    /// The extracts that the last object was selected for.
    found: Found,
}

impl Selection {
    fn new(extracts: &[Extract]) -> Self {
        Self {
            regions: Arc::new(Regions::new(extracts)),
            nodes: Arc::default(),
            ids: Ids::default(),
            found: Found::new(extracts.len()),
        }
    }

    /// Finds the objects that can have an effect. The nodes are not known yet
    /// for the first ways.
    fn needs(&self) -> impl Fn(&Candidate) -> bool + Send + Sync + 'static {
        let regions = Arc::clone(&self.regions);
        let nodes = Arc::clone(&self.nodes);
        move |object| match object.item_type {
            ItemType::Node => regions.find(object.location).next().is_some(),
            ItemType::Way => nodes
                .get()
                .is_none_or(|ids| object.nodes.iter().any(|node| has(ids, node.id))),
            _ => true,
        }
    }

    /// Like `select` for files with all nodes before the ways.
    fn select_sorted(&mut self, object: &Object) {
        if let Data::Way(_) = object.data {
            let nodes = self.ids.inside.get(ItemType::Node);
            self.nodes.get_or_init(|| Arc::clone(nodes));
        }
        self.select(object);
    }

    fn select(&mut self, object: &Object) {
        if let Data::Node(location) = object.data {
            self.found.clear();
            self.found.add(self.regions.find(location));
        } else {
            self.ids.find_references(object, &mut self.found);
        }
        self.ids.insert(object, &self.found);
    }

    fn add_all_parents(mut self, relations: RelationsMapStash) -> Ids {
        self.ids.add_parents(&relations.member_to_parent());
        self.ids
    }
}

impl Strategy {
    pub fn new(name: &[u8], options: &Options, with_history: bool) -> Result<Self> {
        let no_history = || {
            let name = String::from_utf8_lossy(name);
            Err(Error::new(format!(
                "The '{name}' strategy is not supported for history files."
            )))
        };
        match name {
            b"simple" | b"smart" if with_history => no_history(),
            b"simple" => {
                for (option, _) in options.iter() {
                    warn_about_option(option, "simple");
                }
                Ok(Self::Simple)
            }
            b"complete_ways" if with_history => Ok(Self::CompleteWaysWithHistory),
            b"complete_ways" => {
                for (option, _) in options.iter().filter(|option| option.0 != b"relations") {
                    warn_about_option(option, "complete_ways");
                }
                let types = if options.is_false("relations") {
                    EntityBits::NODE | EntityBits::WAY
                } else {
                    EntityBits::NWR
                };
                Ok(Self::CompleteWays { types })
            }
            b"smart" => Ok(Self::Smart(Smart::new(options))),
            _ => Err(Error::parts(&[b"Unknown extract strategy: '", name, b"'."])),
        }
    }

    pub fn show_arguments(&self, verbose: &VerboseOutput) {
        if let Self::Smart(smart) = self {
            smart.show(verbose);
        }
    }

    pub fn run(
        &self,
        verbose: &VerboseOutput,
        display_progress: bool,
        file: &File,
        extracts: &mut [Extract],
    ) -> Result<()> {
        let (name, note, passes) = match self {
            Self::Simple => ("simple", "", 1),
            Self::CompleteWays { .. } => ("complete_ways", "", 2),
            Self::CompleteWaysWithHistory => ("complete_ways", " on history file", 2),
            Self::Smart(_) => ("smart", "", 3),
        };
        if passes > 1 && file.filename.is_empty() {
            return Err(Error::new(format!(
                "Can not read from STDIN when using '{name}' strategy."
            )));
        }
        let count = ["one pass", "two passes", "three passes"][passes - 1];
        let line = format!("Running '{name}' strategy{note} in {count}...");
        verbose.line(&[line.as_bytes()]);
        let size = file.size()?;
        let bar = &mut ProgressBar::new(size * passes as u64, display_progress);
        let selection = Selection::new(extracts);
        let next = |bar: &mut ProgressBar, line: &str| {
            bar.file_done(size);
            bar.remove();
            verbose.line(&[line.as_bytes()]);
        };
        match self {
            Self::Simple => simple(bar, file, extracts, selection)?,
            Self::CompleteWays { types } => {
                verbose.line(&[b"First pass (of two)..."]);
                let ids = find_complete_ways(bar, file, *types, selection)?;
                next(bar, "Second pass (of two)...");
                write_pass(bar, file, *types, extracts, ids)?;
            }
            Self::CompleteWaysWithHistory => {
                verbose.line(&[b"First pass (of two)..."]);
                let ids = find_with_history(bar, file, selection)?;
                next(bar, "Second pass (of two)...");
                write_pass(bar, file, EntityBits::ALL, extracts, ids)?;
            }
            Self::Smart(smart) => {
                verbose.line(&[b"First pass (of three)..."]);
                let ids = find_smart(bar, file, smart, selection)?;
                next(bar, "Second pass (of three)...");
                let ids = add_nodes_of_ways(bar, file, extracts.len(), ids)?;
                next(bar, "Third pass (of three)...");
                write_pass(bar, file, EntityBits::ALL, extracts, ids)?;
            }
        }
        bar.done();
        Ok(())
    }
}

fn simple(
    bar: &mut ProgressBar,
    file: &File,
    extracts: &mut [Extract],
    mut selection: Selection,
) -> Result<()> {
    let mut check_order = CheckOrder::default();
    let filter = Filter::for_sorted(selection.needs());
    pass(bar, file, EntityBits::ALL, filter, |object| {
        check_order.check(object)?;
        if let Data::Relation(members) = &object.data {
            // Only the first member that is a node or way counts.
            let mut others = members.iter().filter(|m| m.item_type != ItemType::Relation);
            let Selection { ids, found, .. } = &mut selection;
            found.clear();
            if let Some(member) = others.next() {
                found.add(ids.is_inside(member.item_type, member.id));
            }
        } else {
            selection.select_sorted(object);
        }
        write(extracts, &selection.found, object)
    })
}

fn find_complete_ways(
    bar: &mut ProgressBar,
    file: &File,
    types: EntityBits,
    mut selection: Selection,
) -> Result<Ids> {
    let mut check_order = CheckOrder::default();
    let mut relations = RelationsMapStash::default();
    pass(
        bar,
        file,
        options(types, EntityBits::NOTHING),
        Filter::for_sorted(selection.needs()),
        |object| {
            check_order.check(object)?;
            if let Data::Relation(members) = &object.data {
                relations.add_members(object, members);
            }
            selection.select_sorted(object);
            if let Data::Way(nodes) = &object.data {
                let Selection { ids, found, .. } = &mut selection;
                // Nothing is missing when all nodes are inside.
                let is_partial = |number: &&usize| found.counts[**number] < nodes.len();
                for &number in found.numbers.iter().filter(is_partial) {
                    ids.add_nodes(number, object);
                }
            }
            Ok(())
        },
    )?;
    Ok(selection.add_all_parents(relations))
}

fn find_with_history(bar: &mut ProgressBar, file: &File, mut selection: Selection) -> Result<Ids> {
    let mut relations = RelationsMapStash::default();
    // The id of the last way and the nodes in all its versions. The id is
    // unsigned here, so nothing is found for a way with a negative id.
    let mut current = 0u64;
    let mut nodes: Vec<i64> = Vec::new();
    let add_last_way = |current: u64, nodes: &mut Vec<i64>, ids: &mut Ids| {
        let ways: Vec<_> = ids.inside.get(ItemType::Way).find(current).collect();
        for number in ways {
            for &node in nodes.iter() {
                ids.insert_extra(number, ItemType::Node, node);
            }
        }
        nodes.clear();
    };
    let filter = Filter::new(selection.needs());
    let options = ReaderOptions {
        tags: EntityBits::NOTHING,
        ..ReaderOptions::default()
    };
    pass(bar, file, options, filter, |object| {
        match &object.data {
            Data::Node(_) => {}
            Data::Way(way_nodes) => {
                if current != id(object) {
                    add_last_way(current, &mut nodes, &mut selection.ids);
                    current = object.id as u64;
                }
                nodes.extend(way_nodes.iter().map(|node| node.id));
            }
            Data::Relation(members) => relations.add_members(object, members),
        }
        selection.select(object);
        Ok(())
    })?;
    add_last_way(current, &mut nodes, &mut selection.ids);
    Ok(selection.add_all_parents(relations))
}

fn find_smart(
    bar: &mut ProgressBar,
    file: &File,
    smart: &Smart,
    mut selection: Selection,
) -> Result<Ids> {
    let mut check_order = CheckOrder::default();
    let mut relations = RelationsMapStash::default();
    pass(
        bar,
        file,
        options(EntityBits::ALL, EntityBits::RELATION),
        Filter::for_sorted(selection.needs()),
        |object| {
            check_order.check(object)?;
            selection.select_sorted(object);
            if let Data::Relation(members) = &object.data {
                relations.add_members(object, members);
                let Selection { ids, found, .. } = &mut selection;
                for &number in &found.numbers {
                    if smart.is_completed(object, members.len(), found.counts[number]) {
                        let others = members.iter().filter(|m| m.item_type != ItemType::Relation);
                        for member in others {
                            ids.insert_extra(number, member.item_type, member.id);
                        }
                    }
                }
            }
            Ok(())
        },
    )?;
    Ok(selection.add_all_parents(relations))
}

/// Selects the nodes of all ways that were selected before.
fn add_nodes_of_ways(
    bar: &mut ProgressBar,
    file: &File,
    extracts: usize,
    mut ids: Ids,
) -> Result<Ids> {
    let mut nodes = std::mem::take(ids.extra.get_mut(ItemType::Node));
    let ids = Arc::new(ids);
    let mut wanted = Wanted::new(&ids, extracts);
    let options = options(EntityBits::WAY, EntityBits::NOTHING);
    pass(bar, file, options, wanted_objects(&ids), |way| {
        for &number in &wanted.find(way).numbers {
            if let Data::Way(refs) = &way.data {
                for node in refs.iter() {
                    let id = node.id.unsigned_abs();
                    if !ids.inside.get(ItemType::Node).contains(number, id) {
                        nodes.insert(number, id);
                    }
                }
            }
        }
        Ok(())
    })?;
    let mut ids = Arc::unwrap_or_clone(ids);
    *ids.extra.get_mut(ItemType::Node) = nodes;
    Ok(ids)
}
