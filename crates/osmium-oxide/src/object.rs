// Ported from osm/object.hpp, osm/node.hpp, osm/way.hpp, osm/relation.hpp, osm/changeset.hpp and osm/tag.hpp of libosmium.
//
// Copyright 2013-2026 Jochen Topf <jochen@topf.org> and others (see README).
//
// Distributed under the Boost Software License, Version 1.0.
// The full text is in LICENSE.txt.
//! Nodes, ways, relations and changesets.

use crate::bounds::Bounds;
use crate::error::{Error, Result};
use crate::location::Location;
use crate::timestamp::Timestamp;
use crate::types::{self, ItemType, MAX_STRING_LENGTH};
use std::cmp::Ordering;
use std::ops::Deref;
use std::sync::Arc;

/// Rounds up to the alignment of the items in a buffer of the original.
const fn padded(length: usize) -> usize {
    (length + 7) & !7
}

/// The name of a user, for which the original has a length of 16 bits.
pub(crate) fn user_name(text: &[u8]) -> &[u8] {
    let name = c_str(text);
    &name[..name.len() % (1 << 16)]
}

/// The part of a text before the first NUL, where a C string ends.
pub(crate) fn c_str(text: &[u8]) -> &[u8] {
    let end = text.iter().position(|&c| c == 0).unwrap_or(text.len());
    &text[..end]
}

/// The name of a user, which objects from the same block of a file can share.
/// An empty name needs no memory.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct User(Option<Arc<Box<[u8]>>>);

impl From<&[u8]> for User {
    fn from(name: &[u8]) -> Self {
        Self((!name.is_empty()).then(|| Arc::new(name.into())))
    }
}

impl Deref for User {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        self.0.as_ref().map_or(&[], |name| name)
    }
}

/// The tags of an object in their order. Every key and every value ends with
/// a NUL, so many small tags need one allocation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tags {
    /// `None` when there are no tags.
    text: Option<Box<[u8]>>,
}

/// Collects the tags of one object after the other in the same memory.
#[derive(Debug, Default)]
pub struct TagsBuilder {
    text: Vec<u8>,
}

impl TagsBuilder {
    pub fn push(&mut self, key: &[u8], value: &[u8]) -> Result<()> {
        if key.len() > MAX_STRING_LENGTH {
            return Err(Error::value("OSM tag key is too long"));
        }
        if value.len() > MAX_STRING_LENGTH {
            return Err(Error::value("OSM tag value is too long"));
        }
        self.add(c_str(key), c_str(value));
        Ok(())
    }

    fn add(&mut self, key: &[u8], value: &[u8]) {
        for text in [key, value] {
            self.text.extend_from_slice(text);
            self.text.push(0);
        }
    }

    pub fn clear(&mut self) {
        self.text.clear();
    }

    /// Returns the tags so far and starts again without any.
    pub fn take(&mut self) -> Tags {
        let text = (!self.text.is_empty()).then(|| self.text.as_slice().into());
        self.text.clear();
        Tags { text }
    }
}

impl Tags {
    pub(crate) fn data(&self) -> &[u8] {
        self.text.as_deref().unwrap_or_default()
    }

    /// The opposite of `data`.
    pub(crate) fn from_data(data: &[u8]) -> Self {
        Self {
            text: (!data.is_empty()).then(|| data.into()),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_none()
    }

    pub fn len(&self) -> usize {
        self.iter().count()
    }

    pub fn clear(&mut self) {
        self.text = None;
    }

    pub fn iter(&self) -> impl Iterator<Item = (&[u8], &[u8])> {
        let mut texts = self.data().split(|&c| c == 0);
        // The empty part after the last NUL has no partner.
        std::iter::from_fn(move || Some((texts.next()?, texts.next()?)))
    }

    pub fn get(&self, key: &[u8]) -> Option<&[u8]> {
        self.iter().find(|tag| tag.0 == key).map(|tag| tag.1)
    }

    /// All tags except the ones with this key.
    pub fn without(&self, key: &[u8]) -> Self {
        let mut tags = TagsBuilder::default();
        for tag in self.iter().filter(|tag| tag.0 != key) {
            tags.add(tag.0, tag.1);
        }
        tags.take()
    }

    pub(crate) fn buffer_size(&self) -> usize {
        if self.is_empty() {
            return 0;
        }
        8 + padded(self.data().len())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NodeRef {
    pub id: i64,
    pub location: Location,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Member {
    pub item_type: ItemType,
    pub id: i64,
    pub role: Vec<u8>,
}

impl Member {
    pub fn new(item_type: ItemType, id: i64, role: &[u8]) -> Result<Self> {
        if role.len() > MAX_STRING_LENGTH {
            return Err(Error::value("OSM relation member role is too long"));
        }
        let role = c_str(role).to_vec();
        Ok(Self {
            item_type,
            id,
            role,
        })
    }

    pub(crate) fn buffer_size(&self) -> usize {
        16 + padded(self.role.len() + 1)
    }
}

/// How an object differs between two files.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Diff {
    #[default]
    None,
    Left,
    Right,
    Both,
}

impl Diff {
    pub fn to_char(self) -> u8 {
        match self {
            Self::None => b'*',
            Self::Left => b'-',
            Self::Right => b'+',
            Self::Both => b' ',
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Data {
    Node(Location),
    /// Boxed like the members, so nodes need less memory.
    Way(Box<Vec<NodeRef>>),
    Relation(Box<Vec<Member>>),
}

/// The bit in the version of deleted objects.
const DELETED: u32 = 1 << 31;

/// A node, way or relation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Object {
    pub id: i64,
    /// The version. Deleted objects also have the bit `DELETED`, which saves
    /// memory when there are many objects.
    version: u32,
    pub changeset: u32,
    pub timestamp: Timestamp,
    pub uid: u32,
    pub user: User,
    pub tags: Tags,
    pub data: Data,
}

/// The space for a user name after a struct that has `free` bytes for it.
fn user_size(length: usize, free: usize) -> usize {
    8 + if length > free {
        padded(length - free)
    } else {
        0
    }
}

impl Object {
    pub fn new(data: Data) -> Self {
        Self {
            id: 0,
            version: 0,
            changeset: 0,
            timestamp: Timestamp::default(),
            uid: 0,
            user: User::default(),
            tags: Tags::default(),
            data,
        }
    }

    /// An object with the same attributes and other contents.
    pub(crate) fn with(&self, tags: Tags, data: Data) -> Self {
        let user = self.user.clone();
        Self {
            user,
            tags,
            data,
            ..*self
        }
    }

    pub fn item_type(&self) -> ItemType {
        match self.data {
            Data::Node(_) => ItemType::Node,
            Data::Way(_) => ItemType::Way,
            Data::Relation(_) => ItemType::Relation,
        }
    }

    pub fn visible(&self) -> bool {
        self.version & DELETED == 0
    }

    pub fn set_deleted(&mut self, deleted: bool) {
        self.version = self.version() | if deleted { DELETED } else { 0 };
    }

    pub fn version(&self) -> u32 {
        self.version & !DELETED
    }

    /// The original has 31 bits for the version.
    pub fn set_version(&mut self, version: u32) {
        self.version = self.version & DELETED | version & !DELETED;
    }

    /// Sets an attribute from its form in XML. Unknown ones have no effect.
    pub fn set_attribute(&mut self, name: &[u8], value: &[u8]) -> Result<()> {
        match name {
            b"id" => self.id = types::string_to_object_id(value)?,
            b"version" => self.set_version(types::string_to_object_version(value)?),
            b"changeset" => self.changeset = types::string_to_changeset_id(value)?,
            b"timestamp" => self.timestamp = Timestamp::parse(value)?,
            b"uid" => self.uid = types::string_to_uid(value)?,
            b"visible" => match value {
                b"true" => self.set_deleted(false),
                b"false" => self.set_deleted(true),
                _ => {
                    return Err(Error::value(
                        "Unknown value for visible attribute (allowed is 'true' or 'false')",
                    ));
                }
            },
            _ => {}
        }
        Ok(())
    }

    /// The order by type, id, version and timestamp. Negative ids come first
    /// and are ordered by their absolute value.
    pub fn order(&self, other: &Self) -> Ordering {
        let both = self.timestamp.valid() && other.timestamp.valid();
        self.order_without_timestamp(other).then_with(|| {
            if both {
                self.timestamp.cmp(&other.timestamp)
            } else {
                Ordering::Equal
            }
        })
    }

    pub fn order_without_timestamp(&self, other: &Self) -> Ordering {
        let key = |o: &Self| (o.item_type(), o.id > 0, o.id.unsigned_abs(), o.version());
        key(self).cmp(&key(other))
    }

    /// The order by type and id.
    pub fn id_cmp(&self, other: &Self) -> Ordering {
        let key = |o: &Self| (o.item_type(), o.id > 0, o.id.unsigned_abs());
        key(self).cmp(&key(other))
    }

    /// Like `order` with the last version first.
    pub fn order_reverse_version(&self, other: &Self) -> Ordering {
        self.id_cmp(other)
            .then_with(|| match other.version().cmp(&self.version()) {
                Ordering::Equal if self.timestamp.valid() && other.timestamp.valid() => {
                    other.timestamp.cmp(&self.timestamp)
                }
                order => order,
            })
    }

    /// The bytes the object takes in a buffer of the original.
    pub fn buffer_size(&self) -> usize {
        let (own, list) = match &self.data {
            Data::Node(_) => (40, 0),
            Data::Way(nodes) if nodes.is_empty() => (32, 0),
            Data::Way(nodes) => (32, 8 + 16 * nodes.len()),
            Data::Relation(members) if members.is_empty() => (32, 0),
            Data::Relation(members) => {
                let sizes = members.iter().map(Member::buffer_size);
                (32, 8 + sizes.sum::<usize>())
            }
        };
        own + user_size(self.user.len(), 5) + self.tags.buffer_size() + list
    }
}

/// Sorts by type, id, version and timestamp. Equal objects keep their order.
pub fn sort_objects(objects: &mut [Object]) {
    sort_by(objects, Object::order_without_timestamp, Object::order);
}

/// Like `sort_objects` with the last version of an object first.
pub fn sort_objects_reverse_version(objects: &mut [Object]) {
    let order = |a: &Object, b: &Object| a.id_cmp(b).then(b.version().cmp(&a.version()));
    sort_by(objects, order, Object::order_reverse_version);
}

fn sort_by(
    objects: &mut [Object],
    without_timestamp: impl Fn(&Object, &Object) -> Ordering,
    order: impl Fn(&Object, &Object) -> Ordering,
) {
    if objects.is_sorted_by(|a, b| without_timestamp(a, b).is_lt()) {
        return;
    }
    let mut places: Vec<usize> = (0..objects.len()).collect();
    places.sort_by(|&a, &b| without_timestamp(&objects[a], &objects[b]));
    let mut is_mixed = false;
    let same = |&a: &usize, &b: &usize| without_timestamp(&objects[a], &objects[b]).is_eq();
    for group in places.chunk_by_mut(same) {
        // A timestamp only counts when both objects have one.
        let valid = group.iter().filter(|&&at| objects[at].timestamp.valid());
        let valid = valid.count();
        if valid == group.len() {
            group.sort_by(|&a, &b| order(&objects[a], &objects[b]));
        } else if valid > 0 {
            is_mixed = true;
        }
    }
    if is_mixed {
        // This is not a total order, so the result depends on the steps of the
        // sort.
        places = (0..objects.len()).collect();
        stable_sort(&mut places, |&a, &b| {
            order(&objects[a], &objects[b]).is_lt()
        });
    }
    // Every cycle of places is followed once. Done places point to themselves.
    for start in 0..places.len() {
        let mut at = start;
        loop {
            let from = std::mem::replace(&mut places[at], at);
            if from == start {
                break;
            }
            objects.swap(at, from);
            at = from;
        }
    }
}

/// Makes the same comparisons as `std::stable_sort` of libstdc++.
fn stable_sort<T: Copy>(data: &mut [T], is_less: impl Fn(&T, &T) -> bool) {
    let (left, right) = data.split_at_mut(data.len().div_ceil(2));
    sort_half(left, &is_less);
    sort_half(right, &is_less);
    if right.is_empty() {
        return;
    }
    let (first, second) = (left.to_vec(), right.to_vec());
    if first.len() <= second.len() {
        merge(&first, &second, data, &is_less);
        return;
    }
    // The longer first half is merged from the end.
    let (mut a, mut b) = (first.len(), second.len());
    for at in (0..data.len()).rev() {
        data[at] = if b == 0 || (a > 0 && is_less(&second[b - 1], &first[a - 1])) {
            a -= 1;
            first[a]
        } else {
            b -= 1;
            second[b]
        };
    }
}

fn sort_half<T: Copy>(data: &mut [T], is_less: &impl Fn(&T, &T) -> bool) {
    const CHUNK: usize = 7;
    for chunk in data.chunks_mut(CHUNK) {
        for end in 1..chunk.len() {
            let value = chunk[end];
            let mut at = end;
            if is_less(&value, &chunk[0]) {
                at = 0;
            } else {
                while at > 0 && is_less(&value, &chunk[at - 1]) {
                    at -= 1;
                }
            }
            chunk[at..=end].rotate_right(1);
        }
    }
    let mut step = CHUNK;
    while step < data.len() {
        let from = data.to_vec();
        for (from, to) in from.chunks(2 * step).zip(data.chunks_mut(2 * step)) {
            let (first, second) = from.split_at(step.min(from.len()));
            merge(first, second, to, is_less);
        }
        step *= 2;
    }
}

fn merge<T: Copy>(first: &[T], second: &[T], out: &mut [T], is_less: &impl Fn(&T, &T) -> bool) {
    let (mut a, mut b) = (0, 0);
    for to in out {
        let is_second = match (first.get(a), second.get(b)) {
            (Some(first), Some(second)) => is_less(second, first),
            (first, _) => first.is_none(),
        };
        if is_second {
            *to = second[b];
            b += 1;
        } else {
            *to = first[a];
            a += 1;
        }
    }
}

/// The order of ids in files, 0 first, then negative ones.
pub fn id_order(a: i64, b: i64) -> Ordering {
    let key = |id: i64| (id != 0, id > 0, id.unsigned_abs());
    key(a).cmp(&key(b))
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Comment {
    pub date: Timestamp,
    pub uid: u32,
    pub user: Vec<u8>,
    pub text: Vec<u8>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Changeset {
    pub id: u32,
    pub created_at: Timestamp,
    pub closed_at: Timestamp,
    pub num_changes: u32,
    pub num_comments: u32,
    pub uid: u32,
    pub user: Vec<u8>,
    pub bounds: Bounds,
    pub tags: Tags,
    pub discussion: Vec<Comment>,
}

impl Changeset {
    pub fn is_open(&self) -> bool {
        !self.closed_at.valid()
    }

    /// Sets an attribute from its form in XML. Unknown ones have no effect.
    pub fn set_attribute(&mut self, name: &[u8], value: &[u8]) -> Result<()> {
        match name {
            b"id" => self.id = types::string_to_changeset_id(value)?,
            b"num_changes" => self.num_changes = types::string_to_num_changes(value)?,
            b"comments_count" => self.num_comments = types::string_to_num_comments(value)?,
            b"created_at" => self.created_at = Timestamp::parse_start(value)?.0,
            b"closed_at" => self.closed_at = Timestamp::parse_start(value)?.0,
            b"uid" => self.uid = types::string_to_uid(value)?,
            _ => {}
        }
        Ok(())
    }

    /// The bytes the changeset takes in a buffer of the original.
    pub fn buffer_size(&self) -> usize {
        let size = |c: &Comment| padded(16 + c.user.len() + 1 + c.text.len() + 1);
        let discussion = match self.discussion.len() {
            0 => 0,
            _ => 8 + self.discussion.iter().map(size).sum::<usize>(),
        };
        56 + user_size(self.user.len(), 7) + self.tags.buffer_size() + discussion
    }
}

/// Everything an OSM file can contain.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entity {
    Object(Object),
    Changeset(Box<Changeset>),
}

impl Entity {
    pub fn item_type(&self) -> ItemType {
        match self {
            Self::Object(object) => object.item_type(),
            Self::Changeset(_) => ItemType::Changeset,
        }
    }

    pub fn buffer_size(&self) -> usize {
        match self {
            Self::Object(object) => object.buffer_size(),
            Self::Changeset(changeset) => changeset.buffer_size(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn objects_are_small() {
        assert!(size_of::<Entity>() <= 64);
    }

    #[test]
    fn tags_keep_their_order() {
        assert_eq!(Tags::default().iter().count(), 0);
        let mut tags = TagsBuilder::default();
        assert!(tags.push(&[b'x'; 1025], b"").is_err());
        assert!(tags.push(&[b'x'; 1024], b"").is_ok());
        tags.clear();
        tags.push(b"b", b"1").unwrap();
        tags.push(b"", b"").unwrap();
        tags.push(b"a", b"2\0x").unwrap();
        let tags = tags.take();
        let all: Vec<_> = tags.iter().collect();
        assert_eq!(all, [(&b"b"[..], &b"1"[..]), (b"", b""), (b"a", b"2")]);
        assert_eq!(tags.get(b"a"), Some(&b"2"[..]));
        assert_eq!(
            tags.without(b"a").without(b"b").without(b""),
            Tags::default()
        );
    }

    #[test]
    fn one_late_object_is_sorted_quickly() {
        let node = |id| {
            let mut object = Object::new(Data::Node(Location::default()));
            object.id = id;
            object
        };
        // A quadratic number of steps would take minutes.
        let count = 300_000;
        let mut objects: Vec<_> = (2..=count).chain([1]).map(node).collect();
        sort_objects(&mut objects);
        assert!(objects.iter().map(|o| o.id).eq(1..=count));
        let mut objects: Vec<_> = [count].into_iter().chain(1..count).map(node).collect();
        sort_objects(&mut objects);
        assert!(objects.iter().map(|o| o.id).eq(1..=count));
        let mut objects: Vec<_> = (0..count).map(|i| node(i * 7919 % count)).collect();
        sort_objects(&mut objects);
        assert!(objects.iter().map(|o| o.id).eq(0..count));
    }

    #[test]
    fn stable_sort_of_numbers() {
        for size in 0..200u32 {
            let numbers = (0..size).map(|i| (i * 7919 % 31, i));
            let mut data: Vec<_> = numbers.collect();
            let mut expected = data.clone();
            stable_sort(&mut data, |a, b| a.0 < b.0);
            expected.sort_by_key(|pair| pair.0);
            assert_eq!(data, expected);
        }
    }

    #[test]
    fn sorting_with_missing_timestamps() {
        let mut objects = Vec::new();
        for i in 0..20_000u32 {
            let mut object = Object::new(Data::Way(Box::default()));
            object.id = 1;
            object.timestamp = Timestamp(if i == 0 { 0 } else { 30_000 - i });
            objects.push(object);
        }
        sort_objects(&mut objects);
        let count = objects.iter().filter(|o| o.timestamp.0 == 0).count();
        assert_eq!((objects.len(), count), (20_000, 1));
    }

    // The cases are those of test_object_comparisons.cpp.
    #[test]
    fn order_of_ids() {
        let ids = [0, -1, -2, -3, 1, 2, 3];
        for pair in ids.windows(2) {
            assert_eq!(id_order(pair[0], pair[1]), Ordering::Less);
        }
    }
}
