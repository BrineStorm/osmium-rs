// Ported from index/relations_map.hpp of libosmium.
//
// Copyright 2013-2026 Jochen Topf <jochen@topf.org> and others (see README).
//
// Distributed under the Boost Software License, Version 1.0.
// The full text is in LICENSE.txt.
//! The relations that are members of other relations.

use crate::object::{Member, Object};
use crate::types::ItemType;

/// Collects pairs of a relation and a relation in it.
#[derive(Debug, Default)]
pub struct RelationsMapStash(Vec<(u64, u64)>);

impl RelationsMapStash {
    pub fn add(&mut self, member: u64, parent: u64) {
        self.0.push((parent, member));
    }

    /// Adds all relations that are members of this one.
    pub fn add_members(&mut self, relation: &Object, members: &[Member]) {
        for member in members {
            if member.item_type == ItemType::Relation {
                self.add(member.id.unsigned_abs(), relation.id.unsigned_abs());
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn parent_to_member(mut self) -> RelationsMapIndex {
        self.0.sort_unstable();
        self.0.dedup();
        RelationsMapIndex(self.0)
    }

    pub fn member_to_parent(mut self) -> RelationsMapIndex {
        for pair in &mut self.0 {
            *pair = (pair.1, pair.0);
        }
        self.parent_to_member()
    }
}

/// Finds the values for an id.
#[derive(Debug)]
pub struct RelationsMapIndex(Vec<(u64, u64)>);

impl RelationsMapIndex {
    pub fn get(&self, id: u64) -> impl Iterator<Item = u64> {
        let start = self.0.partition_point(|pair| pair.0 < id);
        let same = self.0[start..].iter().take_while(move |pair| pair.0 == id);
        same.map(|pair| pair.1)
    }

    /// Calls the function with everything that can be reached from the id.
    /// It returns whether the search should go on from there.
    pub fn follow(&self, id: u64, mut visit: impl FnMut(u64) -> bool) {
        let mut open = vec![id];
        while let Some(id) = open.pop() {
            open.extend(self.get(id).filter(|&next| visit(next)));
        }
    }
}
