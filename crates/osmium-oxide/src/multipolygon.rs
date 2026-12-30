// Ported from area/multipolygon_collector.hpp, area/multipolygon_manager.hpp,
// relations/collector.hpp and relations/relations_manager.hpp of libosmium.
//
// Copyright 2013-2026 Jochen Topf <jochen@topf.org> and others (see README).
//
// Distributed under the Boost Software License, Version 1.0.
// The full text is in LICENSE.txt.
//! Collects the ways of multipolygon relations and makes areas.

use crate::area::{self, Ring, Rings, way_ids};
use crate::error::Result;
use crate::object::{Data, NodeRef, Object};
use crate::parallel::{self, Task};
use std::collections::{HashMap, VecDeque};

/// A relation that waits for its ways.
struct Waiting {
    relation: Object,
    /// The number of members that are missing.
    missing: usize,
}

/// Knows which relations need a way. All relations must be added first.
#[derive(Default)]
pub struct WayCollector {
    relations: Vec<Option<Waiting>>,
    /// The relations that need a way, by the id of the way. A relation is
    /// listed once for every such member, with the position of the member.
    wanted: HashMap<i64, Vec<(usize, usize)>>,
    /// The ways that are still needed and how often.
    ways: HashMap<i64, (Object, usize)>,
    /// Whether the relations that a way completes come sorted by the position
    /// of the way in them. Otherwise they come in the order of the file.
    by_position: bool,
}

impl WayCollector {
    pub fn add_relation(&mut self, relation: Object) {
        let Data::Relation(members) = &relation.data else {
            return;
        };
        let mut missing = 0;
        for (position, member) in members.iter().enumerate() {
            // At most one id, because this is only one member.
            for id in way_ids(std::slice::from_ref(member)) {
                let wanted = self.wanted.entry(id).or_default();
                wanted.push((position, self.relations.len()));
                missing += 1;
            }
        }
        self.relations.push(Some(Waiting { relation, missing }));
    }

    /// Whether a relation needs the way.
    pub fn is_wanted(&self, id: i64) -> bool {
        self.wanted.contains_key(&id)
    }

    /// Adds a way. Calls the function with every relation that is complete
    /// now and with its ways in the order of the members.
    pub fn add_way(&mut self, way: Object, mut complete: impl FnMut(&Object, &[&Object])) {
        let id = way.id;
        let Some(mut relations) = self.wanted.remove(&id) else {
            return;
        };
        if self.by_position {
            relations.sort_unstable();
        }
        self.ways.insert(id, (way, relations.len()));
        for (_, number) in relations {
            let Some(waiting) = &mut self.relations[number] else {
                continue;
            };
            waiting.missing -= 1;
            if waiting.missing > 0 {
                continue;
            }
            let Some(Waiting { relation, .. }) = self.relations[number].take() else {
                continue;
            };
            if let Data::Relation(members) = &relation.data {
                let ids = way_ids(members);
                let ways = ids.filter_map(|id| self.ways.get(&id).map(|way| &way.0));
                complete(&relation, &ways.collect::<Vec<_>>());
                for id in way_ids(members) {
                    if let Some(way) = self.ways.get_mut(&id) {
                        way.1 -= 1;
                        if way.1 == 0 {
                            self.ways.remove(&id);
                        }
                    }
                }
            }
        }
    }
}

/// The rings that the ways of a relation make.
pub fn relation_rings(relation: &Object, ways: &[&Object]) -> Option<Rings> {
    match &relation.data {
        Data::Relation(members) => area::rings_from_relation(members, ways),
        _ => None,
    }
}

/// Whether the relation can be an area.
pub fn is_multipolygon(relation: &Object) -> bool {
    matches!(
        relation.tags.get(b"type"),
        Some(b"multipolygon" | b"boundary")
    ) && matches!(&relation.data, Data::Relation(members) if way_ids(members).next().is_some())
}

/// Whether the way can be an area. The nodes must have their locations.
pub fn is_closed_way(nodes: &[NodeRef]) -> bool {
    match nodes {
        [first, .., last] if nodes.len() > 3 => {
            first.location.is_set() && first.location == last.location
        }
        _ => false,
    }
}

/// The size of the output buffer in the original. Areas come out when it is
/// full, so the size has an effect on their order.
const MAX_OUTPUT_SIZE: usize = 800 * 1024;

/// An area from a closed way or a relation.
#[derive(Clone, Debug)]
pub struct Area {
    /// The attributes and tags of the way or relation without its nodes or
    /// members.
    pub object: Object,
    pub rings: Rings,
}

impl Area {
    /// Even for ways and odd for relations.
    pub fn id(&self) -> i64 {
        let is_relation = matches!(self.object.data, Data::Relation(_));
        let id = self.object.id.unsigned_abs().wrapping_mul(2) as i64;
        let id = id.wrapping_add(i64::from(is_relation));
        if self.object.id < 0 {
            id.wrapping_neg()
        } else {
            id
        }
    }

    /// The bytes the area takes in a buffer of the original.
    fn buffer_size(&self) -> usize {
        let size = |ring: &Ring| 8 + size_of::<NodeRef>() * ring.nodes.len();
        let tags = if self.object.tags.is_empty() { 8 } else { 0 };
        self.object.buffer_size() + tags + self.rings.iter().map(size).sum::<usize>()
    }
}

/// Objects and, for every way among them, the area that the way alone makes.
type WithAreas = (Vec<Object>, Vec<Option<Area>>);

/// Makes the areas of closed ways in other threads. The objects come out in
/// the order in which they went in.
#[derive(Default)]
pub struct WayAreas {
    waiting: VecDeque<Task<WithAreas>>,
}

impl WayAreas {
    /// All nodes of the ways must have their locations.
    pub fn push(&mut self, objects: Vec<Object>) {
        self.waiting.push_back(parallel::run(move || {
            let ways = objects.iter().filter(|o| matches!(o.data, Data::Way(_)));
            let areas = ways.map(way_area).collect();
            (objects, areas)
        }));
    }

    /// The next objects if they are ready. Waits for them when the queue is
    /// full or when all are wanted.
    pub fn pop(&mut self, all: bool) -> Option<WithAreas> {
        let is_full = self.waiting.len() > parallel::threads();
        let first = self.waiting.front_mut()?;
        if !all && !is_full && !first.is_done() {
            return None;
        }
        self.waiting.pop_front().map(Task::wait)
    }
}

/// Makes areas from relations and closed ways.
pub struct MultipolygonManager {
    collector: WayCollector,
    output: Vec<Area>,
    output_size: usize,
}

/// A function that is called for each area.
pub type AreaHandler<'a> = &'a mut dyn FnMut(&Area) -> Result<()>;

fn way_area(way: &Object) -> Option<Area> {
    let Data::Way(nodes) = &way.data else {
        return None;
    };
    let is_wanted = !way.tags.is_empty() && way.tags.get(b"area") != Some(b"no");
    if !is_wanted || !is_closed_way(nodes) {
        return None;
    }
    let rings = area::rings_from_way(nodes)?;
    let object = way.with(way.tags.clone(), Data::Way(Box::default()));
    Some(Area { object, rings })
}

fn relation_area(relation: &Object, ways: &[&Object]) -> Option<Area> {
    let rings = relation_rings(relation, ways)?;
    let tags = relation.tags.without(b"type");
    let object = relation.with(tags, Data::Relation(Box::default()));
    Some(Area { object, rings })
}

impl Default for MultipolygonManager {
    fn default() -> Self {
        let collector = WayCollector {
            by_position: true,
            ..WayCollector::default()
        };
        Self {
            collector,
            output: Vec::new(),
            output_size: 0,
        }
    }
}

impl MultipolygonManager {
    /// All relations must be there before the first way.
    pub fn add_relation(&mut self, relation: Object) {
        self.collector.add_relation(relation);
    }

    /// Adds a way and the area from `WayAreas`. Calls the function with the
    /// areas that are ready.
    pub fn add_way(
        &mut self,
        way: Object,
        own_area: Option<Area>,
        handler: AreaHandler,
    ) -> Result<()> {
        let mut areas = Vec::new();
        self.collector.add_way(way, |relation, ways| {
            areas.push(relation_area(relation, ways));
        });
        areas.push(own_area);
        for area in areas.into_iter().flatten() {
            self.output_size += area.buffer_size();
            self.output.push(area);
            if self.output_size > MAX_OUTPUT_SIZE {
                self.flush(handler)?;
            }
        }
        Ok(())
    }

    /// Must be called at the end for the last areas.
    pub fn flush(&mut self, handler: AreaHandler) -> Result<()> {
        self.output_size = 0;
        self.output.drain(..).try_for_each(|area| handler(&area))
    }

    /// The number of relations with missing ways.
    pub fn incomplete_relations(&self) -> usize {
        self.collector.relations.iter().flatten().count()
    }
}

#[test]
fn relations_with_common_ways() {
    use crate::object::Member;
    use crate::types::ItemType;
    let mut collector = WayCollector::default();
    for (id, ways) in [(1, &[10, 11][..]), (2, &[11, 11, 12]), (3, &[13, 14])] {
        let member = |&way: &i64| Member::new(ItemType::Way, way, b"").unwrap();
        let mut relation = Object::new(Data::Relation(Box::new(ways.iter().map(member).collect())));
        relation.id = id;
        collector.add_relation(relation);
    }
    assert!(collector.is_wanted(12) && !collector.is_wanted(1));
    let mut found = Vec::new();
    for id in 10..14 {
        let mut way = Object::new(Data::Way(Box::default()));
        way.id = id;
        collector.add_way(way, |relation, ways| {
            found.push((
                relation.id,
                ways.iter().map(|way| way.id).collect::<Vec<_>>(),
            ));
        });
    }
    assert_eq!(found, [(1, vec![10, 11]), (2, vec![11, 11, 12])]);
    assert_eq!(collector.ways.len(), 1);
}

#[test]
fn order_of_relations() {
    use crate::object::Member;
    use crate::types::ItemType;

    let relation = |id, ways: &[i64]| {
        let member = |&id: &i64| Member {
            item_type: ItemType::Way,
            id,
            role: Vec::new(),
        };
        let mut relation = Object::new(Data::Relation(Box::new(ways.iter().map(member).collect())));
        relation.id = id;
        relation
    };
    for (by_position, expected) in [(false, [1, 2]), (true, [2, 1])] {
        let mut collector = WayCollector {
            by_position,
            ..WayCollector::default()
        };
        collector.add_relation(relation(1, &[5, 6]));
        collector.add_relation(relation(2, &[6]));
        let mut order = Vec::new();
        for id in [5, 6] {
            let mut way = Object::new(Data::Way(Box::default()));
            way.id = id;
            collector.add_way(way, |relation, _| order.push(relation.id));
        }
        assert_eq!(order, expected);
    }
}
