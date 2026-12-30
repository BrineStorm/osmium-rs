// Ported from index/id_set.hpp and index/nwr_array.hpp of libosmium.
//
// Copyright 2013-2026 Jochen Topf <jochen@topf.org> and others (see README).
//
// Distributed under the Boost Software License, Version 1.0.
// The full text is in LICENSE.txt.
//! Sets of ids.

use crate::types::ItemType;
use std::collections::BTreeMap;

const CHUNK_SIZE: usize = 1 << 22;
/// Chunks with higher numbers are in a map, because damaged files can have
/// any id.
const DIRECT_CHUNKS: usize = 1 << 16;

/// The ids of a small region are many short runs, so memory is needed only for
/// the small parts of a chunk that have ids. Every table is for 32 smaller
/// parts.
const PART_SIZE: usize = 1 << 7;
type Part = Option<Box<[u8; PART_SIZE]>>;
type Table<T> = Option<Box<[T; 32]>>;
type Chunk<P> = Table<Table<Table<P>>>;

const _: () = assert!(CHUNK_SIZE == 32 * 32 * 32 * PART_SIZE);

/// The places in the three tables and in the part.
fn path(offset: usize) -> [usize; 4] {
    let part = offset / PART_SIZE;
    [part >> 10, part >> 5 & 31, part & 31, offset % PART_SIZE]
}

/// Something for every part that has ids.
#[derive(Clone, Debug)]
struct Tree<P> {
    chunks: Vec<Chunk<P>>,
    high: BTreeMap<usize, Chunk<P>>,
}

impl<P> Default for Tree<P> {
    fn default() -> Self {
        Self {
            chunks: Vec::new(),
            high: BTreeMap::new(),
        }
    }
}

impl<P: Default> Tree<P> {
    fn get(&self, chunk: usize, [a, b, c]: [usize; 3]) -> Option<&P> {
        let chunk = if chunk < DIRECT_CHUNKS {
            self.chunks.get(chunk)?
        } else {
            self.high.get(&chunk)?
        };
        Some(&chunk.as_ref()?[a].as_ref()?[b].as_ref()?[c])
    }

    fn get_mut(&mut self, chunk: usize, [a, b, c]: [usize; 3]) -> &mut P {
        let chunk = if chunk < DIRECT_CHUNKS {
            if chunk >= self.chunks.len() {
                self.chunks.resize_with(chunk + 1, Chunk::default);
            }
            &mut self.chunks[chunk]
        } else {
            self.high.entry(chunk).or_default()
        };
        let table = &mut chunk.get_or_insert_default()[a];
        let table = &mut table.get_or_insert_default()[b];
        &mut table.get_or_insert_default()[c]
    }

    /// The parts with the numbers of their first bytes.
    fn iter(&self) -> impl Iterator<Item = (usize, &P)> {
        let high = self.high.iter().map(|(&number, chunk)| (number, chunk));
        let chunks = self.chunks.iter().enumerate().chain(high);
        chunks.flat_map(|(number, chunk)| {
            let start = number * CHUNK_SIZE;
            let tables = parts(chunk, start, CHUNK_SIZE / 32);
            let tables = tables.flat_map(|(at, t)| parts(t, at, CHUNK_SIZE / (32 * 32)));
            tables.flat_map(|(at, table)| parts(table, at, PART_SIZE))
        })
    }
}

/// A set with one bit for every possible id.
#[derive(Clone, Debug, Default)]
pub struct IdSet {
    tree: Tree<Part>,
    size: u64,
}

fn place(id: u64) -> (usize, usize, u8) {
    let byte = (id >> 3) as usize;
    (byte / CHUNK_SIZE, byte % CHUNK_SIZE, 1 << (id & 7))
}

/// The parts in a table with the places where they start.
fn parts<T>(table: &Table<T>, start: usize, size: usize) -> impl Iterator<Item = (usize, &T)> {
    (start..)
        .step_by(size)
        .zip(table.iter().flat_map(|table| table.iter()))
}

/// The ids of the bits in a byte.
fn ids(at: usize, byte: u8) -> impl Iterator<Item = u64> {
    let first = (at as u64) << 3;
    let bits = (0..if byte == 0 { 0 } else { 8 }).filter(move |bit| byte >> bit & 1 == 1);
    bits.map(move |bit| first + bit)
}

impl IdSet {
    fn byte(&mut self, chunk: usize, offset: usize) -> &mut u8 {
        let [a, b, c, at] = path(offset);
        let part = self.tree.get_mut(chunk, [a, b, c]);
        &mut part.get_or_insert_with(|| Box::new([0; PART_SIZE]))[at]
    }

    /// Returns whether the id is new.
    pub fn insert(&mut self, id: u64) -> bool {
        let (chunk, offset, bit) = place(id);
        let byte = self.byte(chunk, offset);
        let is_new = *byte & bit == 0;
        *byte |= bit;
        self.size += u64::from(is_new);
        is_new
    }

    pub fn remove(&mut self, id: u64) {
        if self.contains(id) {
            let (chunk, offset, bit) = place(id);
            *self.byte(chunk, offset) &= !bit;
            self.size -= 1;
        }
    }

    pub fn contains(&self, id: u64) -> bool {
        let (chunk, offset, bit) = place(id);
        let [a, b, c, at] = path(offset);
        let part = self.tree.get(chunk, [a, b, c]).and_then(Option::as_ref);
        part.is_some_and(|part| part[at] & bit != 0)
    }

    pub fn is_empty(&self) -> bool {
        self.size == 0
    }

    pub fn len(&self) -> u64 {
        self.size
    }

    /// The ids in ascending order.
    pub fn iter(&self) -> impl Iterator<Item = u64> {
        self.tree.iter().flat_map(|(start, part)| {
            let bytes = part.iter().flat_map(|part| part.iter());
            (start..).zip(bytes).flat_map(|(at, &byte)| ids(at, byte))
        })
    }

    /// The memory that the original needs for this set.
    pub fn used_memory(&self) -> u64 {
        let last = self.tree.high.keys().next_back();
        let count = last.map_or(self.tree.chunks.len(), |last| last + 1);
        (count as u64).saturating_mul(CHUNK_SIZE as u64)
    }
}

/// The ids that one of several sets has in a part.
#[derive(Clone, Debug)]
struct Share {
    set: usize,
    bits: [u8; PART_SIZE],
}

/// The shares of a part in the order of the sets.
#[derive(Clone, Debug, Default)]
struct Shares {
    list: Vec<Share>,
}

/// Many sets of ids. Finds the sets with an id without a look at the others.
#[derive(Clone, Debug, Default)]
pub struct IdSets {
    /// Most places in the tables are empty, so they must be small.
    tree: Tree<Option<Box<Shares>>>,
}

fn list(shares: &Option<Box<Shares>>) -> &[Share] {
    shares.as_ref().map_or(&[], |shares| &shares.list)
}

/// The numbers of the sets with the id.
fn with_id(shares: &[Share], id: u64) -> impl Iterator<Item = usize> {
    let (_, offset, bit) = place(id);
    let at = offset % PART_SIZE;
    let found = shares.iter().filter(move |share| share.bits[at] & bit != 0);
    found.map(|share| share.set)
}

impl IdSets {
    /// Returns whether the id is new in this set.
    pub fn insert(&mut self, set: usize, id: u64) -> bool {
        let (chunk, offset, bit) = place(id);
        let [a, b, c, at] = path(offset);
        let shares = self.tree.get_mut(chunk, [a, b, c]);
        let shares = &mut shares.get_or_insert_default().list;
        let number = shares.partition_point(|share| share.set < set);
        if shares.get(number).is_none_or(|share| share.set != set) {
            if shares.len() == shares.capacity() {
                // Most parts have only a few shares.
                shares.reserve_exact(shares.len() / 2 + 1);
            }
            let bits = [0; PART_SIZE];
            shares.insert(number, Share { set, bits });
        }
        let byte = &mut shares[number].bits[at];
        let is_new = *byte & bit == 0;
        *byte |= bit;
        is_new
    }

    pub fn contains(&self, set: usize, id: u64) -> bool {
        self.find(id).any(|other| other == set)
    }

    /// The numbers of the sets with this id in ascending order.
    pub fn find(&self, id: u64) -> impl Iterator<Item = usize> {
        with_id(self.shares(id), id)
    }

    /// The shares of the part with the id.
    fn shares(&self, id: u64) -> &[Share] {
        let (chunk, offset, _) = place(id);
        let [a, b, c, _] = path(offset);
        let shares = self.tree.get(chunk, [a, b, c]);
        shares.map_or(&[], |shares| list(shares))
    }

    /// All ids with the numbers of their sets.
    pub fn iter(&self) -> impl Iterator<Item = (usize, u64)> {
        self.tree.iter().flat_map(|(start, shares)| {
            list(shares).iter().flat_map(move |share| {
                let ids = (start..).zip(&share.bits).flat_map(|(at, &b)| ids(at, b));
                ids.map(|id| (share.set, id))
            })
        })
    }
}

/// One value each for nodes, ways and relations.
#[derive(Clone, Debug, Default)]
pub struct NwrArray<T>([T; 3]);

impl<T> NwrArray<T> {
    pub fn new(create: impl Fn(ItemType) -> T) -> Self {
        Self([ItemType::Node, ItemType::Way, ItemType::Relation].map(create))
    }

    /// Other types count as relations. They do not occur in files.
    pub fn get(&self, item_type: ItemType) -> &T {
        match item_type {
            ItemType::Node => &self.0[0],
            ItemType::Way => &self.0[1],
            _ => &self.0[2],
        }
    }

    pub fn get_mut(&mut self, item_type: ItemType) -> &mut T {
        match item_type {
            ItemType::Node => &mut self.0[0],
            ItemType::Way => &mut self.0[1],
            _ => &mut self.0[2],
        }
    }

    pub fn iter(&self) -> std::slice::Iter<'_, T> {
        self.0.iter()
    }
}

#[test]
fn ids_come_back_in_order() {
    let mut set = IdSet::default();
    let ids = [
        7,
        0,
        1 << 25,
        8,
        u64::MAX,
        (1 << 25) - 1,
        1023,
        1024,
        70_000,
    ];
    for id in ids {
        assert!(!set.contains(id));
        assert!(set.insert(id));
        assert!(!set.insert(id));
        assert!(set.contains(id));
    }
    assert_eq!(set.len(), 9);
    let mut sorted = ids.to_vec();
    sorted.sort_unstable();
    assert_eq!(set.iter().collect::<Vec<_>>(), sorted);
    set.remove(8);
    set.remove(9);
    assert!(!set.contains(8));
    assert_eq!(set.len(), 8);
}

#[test]
fn many_sets_are_like_single_ones() {
    let mut state = 1u64;
    let mut random = move || {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        state >> 33
    };
    let mut sets = vec![IdSet::default(); 9];
    let mut together = IdSets::default();
    let mut used = Vec::new();
    for _ in 0..20_000 {
        let id = match random() % 9 {
            0 => u64::MAX - random() % 5000,
            1 => random() << 20,
            _ => random() % 50_000,
        };
        let set = random() as usize % sets.len();
        assert_eq!(together.insert(set, id), sets[set].insert(id));
        used.extend([id, id ^ 1]);
    }
    for id in used {
        let expected = (0..sets.len()).filter(|&set| sets[set].contains(id));
        assert!(together.find(id).eq(expected));
        assert_eq!(together.contains(3, id), sets[3].contains(id));
    }
    for (number, set) in sets.iter().enumerate() {
        let same = together.iter().filter(|(set, _)| *set == number);
        assert!(same.map(|(_, id)| id).eq(set.iter()));
    }
}
