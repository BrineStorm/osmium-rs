// Ported from memory/buffer.hpp of libosmium.
//
// Copyright 2013-2026 Jochen Topf <jochen@topf.org> and others (see README).
//
// Distributed under the Boost Software License, Version 1.0.
// The full text is in LICENSE.txt.
//! Groups of entities.
//!
//! The original writes the bytes of entities into buffers. Where a buffer ends
//! is visible in change files and in the output of fileinfo, so the port counts
//! the same bytes.

use crate::object::{Diff, Entity};
use std::iter::repeat;

#[derive(Clone, Debug)]
pub struct Buffer {
    pub entities: Vec<Entity>,
    /// How the entities differ between two files. Empty when nothing was
    /// compared.
    pub diffs: Vec<Diff>,
    /// The size of the entities in the original.
    pub size: usize,
    /// The size of the memory in the original.
    pub capacity: usize,
}

impl Buffer {
    pub fn new(capacity: usize) -> Self {
        Self {
            entities: Vec::new(),
            diffs: Vec::new(),
            size: 0,
            capacity,
        }
    }

    /// Adds an entity. Returns the full buffer when there was no space left.
    pub fn push(&mut self, entity: Entity) -> Option<Self> {
        self.push_with(entity, 0)
    }

    /// Like `push`, for an entity that takes `extra` more bytes.
    pub(crate) fn push_with(&mut self, entity: Entity, extra: usize) -> Option<Self> {
        let size = entity.buffer_size() + extra;
        let full = self.is_full(size).then(|| self.take());
        self.grow(size);
        self.entities.push(entity);
        full
    }

    /// Whether the contents must be taken before an entity is added.
    pub(crate) fn is_full(&self, size: usize) -> bool {
        self.size > 0 && self.size + size > self.capacity
    }

    /// Counts the bytes of an entity.
    pub(crate) fn grow(&mut self, size: usize) {
        // The smallest buffer of the original.
        self.capacity = self.capacity.max(64);
        while size > self.capacity {
            self.capacity *= 2;
        }
        self.size += size;
    }

    /// Returns the contents and leaves an empty buffer. It reserves space for
    /// as many entities, since the next buffer often has about the same number.
    pub fn take(&mut self) -> Self {
        let mut empty = Self::new(self.capacity);
        empty.entities.reserve(self.entities.len());
        std::mem::replace(self, empty)
    }

    /// The entities together with their differences.
    pub fn compared(&self) -> impl Iterator<Item = (&Entity, Diff)> {
        let diffs = self.diffs.iter().copied().chain(repeat(Diff::None));
        self.entities.iter().zip(diffs)
    }

    pub fn is_empty(&self) -> bool {
        self.entities.is_empty()
    }
}
