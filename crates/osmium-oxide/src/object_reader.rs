// Ported from io/input_iterator.hpp and io/reader_with_progress_bar.hpp of libosmium.
//
// Copyright 2013-2026 Jochen Topf <jochen@topf.org> and others (see README).
//
// Distributed under the Boost Software License, Version 1.0.
// The full text is in LICENSE.txt.
//! A reader that returns single objects and shows its progress.

use crate::error::Result;
use crate::file::File;
use crate::header::Header;
use crate::object::{Entity, Object};
use crate::progress_bar::ProgressBar;
use crate::reader::Reader;
use crate::types::EntityBits;
use std::cmp::Ordering;

pub struct ObjectReader {
    reader: Reader,
    bar: ProgressBar,
    entities: std::vec::IntoIter<Entity>,
    /// The next object if it was read already.
    next: Option<Object>,
    done: bool,
}

impl ObjectReader {
    pub fn new(file: &File, types: EntityBits, show_progress: bool) -> Result<Self> {
        let reader = Reader::new(file, types)?;
        let bar = ProgressBar::new(reader.file_size(), show_progress);
        Ok(Self {
            reader,
            bar,
            entities: Vec::new().into_iter(),
            next: None,
            done: false,
        })
    }

    pub fn header(&mut self) -> Result<Header> {
        self.reader.header()
    }

    /// Returns the next object and keeps it.
    pub fn peek(&mut self) -> Result<Option<&Object>> {
        while self.next.is_none() && !self.done {
            match self.entities.next() {
                Some(Entity::Object(object)) => self.next = Some(object),
                Some(Entity::Changeset(_)) => {}
                None => match self.reader.read()? {
                    Some(buffer) => {
                        self.bar.update(self.reader.offset());
                        self.entities = buffer.entities.into_iter();
                    }
                    None => {
                        self.bar.done();
                        self.done = true;
                    }
                },
            }
        }
        Ok(self.next.as_ref())
    }

    pub fn take_next(&mut self) -> Result<Option<Object>> {
        self.peek()?;
        Ok(self.next.take())
    }

    /// Compares the next objects of two files. The end of a file comes after
    /// all objects. Returns `None` at the end of both files.
    pub fn compare(&mut self, other: &mut Self) -> Result<Option<Ordering>> {
        Ok(match (self.peek()?, other.peek()?) {
            (None, None) => None,
            (Some(_), None) => Some(Ordering::Less),
            (None, Some(_)) => Some(Ordering::Greater),
            (Some(a), Some(b)) => Some(a.order(b)),
        })
    }

    pub fn offset(&self) -> u64 {
        self.reader.offset()
    }

    pub fn progress_bar(&mut self) -> &mut ProgressBar {
        &mut self.bar
    }

    pub fn close(self) -> Result<()> {
        self.reader.close()
    }
}
