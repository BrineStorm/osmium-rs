// Ported from handler/check_order.hpp of libosmium.
//
// Copyright 2013-2026 Jochen Topf <jochen@topf.org> and others (see README).
//
// Distributed under the Boost Software License, Version 1.0.
// The full text is in LICENSE.txt.
//! A check that the objects of a file are sorted.

use crate::error::{Error, ErrorKind, Result};
use crate::object::{Object, id_order};
use crate::types::ItemType;

#[derive(Clone, Debug, Default)]
pub struct CheckOrder {
    last: Option<(ItemType, i64)>,
    last_version: u32,
    has_way: bool,
    /// Whether there can be several versions of an object.
    with_history: bool,
}

fn error(message: impl Into<Vec<u8>>) -> Error {
    Error {
        kind: ErrorKind::OutOfOrder,
        message: message.into(),
    }
}

impl CheckOrder {
    pub fn new(with_history: bool) -> Self {
        Self {
            with_history,
            ..Self::default()
        }
    }

    pub fn check(&mut self, object: &Object) -> Result<()> {
        let item_type = object.item_type();
        let name = match item_type {
            ItemType::Node => "Node",
            ItemType::Way => "Way",
            _ => "Relation",
        };
        match self.last {
            Some((last_type, _)) if last_type > item_type => {
                // A node after ways and relations is reported as a node after a
                // way.
                let last_type = if item_type == ItemType::Node && self.has_way {
                    ItemType::Way
                } else {
                    last_type
                };
                let (now, last) = (item_type.name(), last_type.name());
                return Err(error(format!("Found a {now} after a {last}.")));
            }
            Some((last_type, last)) if last_type == item_type => {
                if last == object.id && !self.with_history {
                    return Err(error(format!(
                        "{name} ID twice in input. Maybe you are using a history or change file?"
                    )));
                }
                if last == object.id && object.version() <= self.last_version {
                    return Err(error("Versions out of order"));
                }
                if id_order(object.id, last).is_lt() {
                    return Err(error(format!("{name} IDs out of order: {}", object.id)));
                }
            }
            _ => {}
        }
        self.last = Some((item_type, object.id));
        self.last_version = object.version();
        self.has_way |= item_type == ItemType::Way;
        Ok(())
    }
}

#[test]
fn messages() {
    use crate::object::Data;
    let check = |with_history, objects: &[(char, i64, u32)]| {
        let mut order = CheckOrder::new(with_history);
        for &(c, id, version) in objects {
            let data = match c {
                'n' => Data::Node(Default::default()),
                'w' => Data::Way(Box::default()),
                _ => Data::Relation(Box::default()),
            };
            let mut object = Object::new(data);
            object.id = id;
            object.set_version(version);
            if let Err(error) = order.check(&object) {
                return String::from_utf8_lossy(&error.message).into_owned();
            }
        }
        String::new()
    };
    let twice = "Way ID twice in input. Maybe you are using a history or change file?";
    let sorted = [
        ('n', 0, 1),
        ('n', -1, 1),
        ('n', 1, 1),
        ('w', 1, 1),
        ('r', 1, 1),
    ];
    assert_eq!(check(false, &sorted), "");
    assert_eq!(check(false, &[('w', 1, 1), ('w', 1, 2)]), twice);
    assert_eq!(check(true, &[('w', 1, 1), ('w', 1, 2)]), "");
    assert_eq!(
        check(true, &[('w', 1, 2), ('w', 1, 2)]),
        "Versions out of order"
    );
    assert_eq!(
        check(false, &[('n', 2, 1), ('n', -3, 1)]),
        "Node IDs out of order: -3"
    );
    assert_eq!(
        check(false, &[('r', 1, 1), ('n', 1, 1)]),
        "Found a node after a relation."
    );
    let node_last = [('w', 1, 1), ('r', 1, 1), ('n', 1, 1)];
    assert_eq!(check(false, &node_last), "Found a node after a way.");
}
