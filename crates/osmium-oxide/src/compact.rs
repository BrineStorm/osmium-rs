// Written for this library.
//
// Distributed under the Boost Software License, Version 1.0.
// The full text is in LICENSE.txt.
//! Keeps objects packed in memory until they are written.

use crate::buffer::Buffer;
use crate::error::Result;
use crate::location::Location;
use crate::object::{Data, Entity, Member, NodeRef, Object, Tags, User};
use crate::protobuf::{DeltaDecode, DeltaEncode, put_varint, varint, zigzag};
use crate::timestamp::Timestamp;
use crate::types::ItemType;

const TYPES: [ItemType; 3] = [ItemType::Node, ItemType::Way, ItemType::Relation];

/// The object has another user than the one before.
const NEW_USER: u8 = 4;
/// The nodes of the way have locations.
const LOCATIONS: u8 = 8;

/// Has the same limits as a `Buffer`, but the objects are packed until it is
/// full. Useful when there are many buffers at once.
#[derive(Debug)]
pub struct CompactBuffer {
    data: Vec<u8>,
    users: Vec<User>,
    ids: DeltaEncode,
    places: [DeltaEncode; 2],
    count: usize,
    /// Only counts the size. It has no entities.
    buffer: Buffer,
}

fn put_signed(out: &mut Vec<u8>, value: i64) {
    put_varint(out, (value << 1 ^ value >> 63) as u64);
}

fn put_bytes(out: &mut Vec<u8>, data: &[u8]) {
    put_varint(out, data.len() as u64);
    out.extend_from_slice(data);
}

fn get_u32(data: &mut &[u8]) -> Result<u32> {
    Ok(varint(data)? as u32)
}

fn get_bytes<'a>(data: &mut &'a [u8]) -> Result<&'a [u8]> {
    let length = varint(data)? as usize;
    let (bytes, rest) = data.split_at(length.min(data.len()));
    *data = rest;
    Ok(bytes)
}

fn get_byte(data: &mut &[u8]) -> u8 {
    data.split_off_first().copied().unwrap_or(0)
}

fn type_number(item_type: ItemType) -> u8 {
    match item_type {
        ItemType::Node => 0,
        ItemType::Way => 1,
        _ => 2,
    }
}

fn get_type(number: u8) -> ItemType {
    TYPES[usize::from(number & 3).min(2)]
}

/// The state while objects are unpacked.
#[derive(Default)]
struct Unpacker {
    ids: DeltaDecode,
    places: [DeltaDecode; 2],
}

impl Unpacker {
    fn id(&mut self, data: &mut &[u8]) -> Result<i64> {
        Ok(self.ids.update(zigzag(varint(data)?)))
    }

    fn location(&mut self, data: &mut &[u8]) -> Result<Location> {
        let [x, y] = &mut self.places;
        let x = x.update(zigzag(varint(data)?)) as i32;
        let y = y.update(zigzag(varint(data)?)) as i32;
        Ok(Location { x, y })
    }

    fn object(&mut self, data: &mut &[u8], flags: u8, user: User) -> Result<Object> {
        let id = self.id(data)?;
        let version = varint(data)?;
        let changeset = get_u32(data)?;
        let timestamp = Timestamp(get_u32(data)?);
        let uid = get_u32(data)?;
        let tags = Tags::from_data(get_bytes(data)?);
        let contents = match get_type(flags) {
            ItemType::Node => Data::Node(self.location(data)?),
            ItemType::Way => {
                let count = varint(data)? as usize;
                let mut nodes = Vec::with_capacity(count.min(data.len()));
                for _ in 0..count {
                    let id = self.id(data)?;
                    let location = if flags & LOCATIONS == 0 {
                        Location::default()
                    } else {
                        self.location(data)?
                    };
                    nodes.push(NodeRef { id, location });
                }
                Data::Way(nodes.into())
            }
            _ => {
                let count = varint(data)? as usize;
                let mut members = Vec::with_capacity(count.min(data.len()));
                for _ in 0..count {
                    members.push(Member {
                        item_type: get_type(get_byte(data)),
                        id: self.id(data)?,
                        role: get_bytes(data)?.to_vec(),
                    });
                }
                Data::Relation(members.into())
            }
        };
        let mut object = Object::new(contents);
        object.id = id;
        object.set_version((version >> 1) as u32);
        object.set_deleted(version & 1 == 1);
        object.changeset = changeset;
        object.timestamp = timestamp;
        object.uid = uid;
        object.user = user;
        object.tags = tags;
        Ok(object)
    }
}

impl CompactBuffer {
    pub fn new(capacity: usize) -> Self {
        Self {
            data: Vec::new(),
            users: Vec::new(),
            ids: DeltaEncode::default(),
            places: Default::default(),
            count: 0,
            buffer: Buffer::new(capacity),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Adds an object. Returns the full buffer when there was no space left.
    pub fn push(&mut self, object: &Object) -> Result<Option<Buffer>> {
        let size = object.buffer_size();
        let full = if self.buffer.is_full(size) {
            Some(self.take()?)
        } else {
            None
        };
        self.buffer.grow(size);
        self.pack(object);
        Ok(full)
    }

    fn put_id(&mut self, id: i64) {
        put_signed(&mut self.data, self.ids.update(id));
    }

    fn put_location(&mut self, location: Location) {
        for (delta, value) in self.places.iter_mut().zip([location.x, location.y]) {
            put_signed(&mut self.data, delta.update(value.into()));
        }
    }

    fn pack(&mut self, object: &Object) {
        self.count += 1;
        let mut flags = type_number(object.item_type());
        if self.users.last() != Some(&object.user) {
            self.users.push(object.user.clone());
            flags |= NEW_USER;
        }
        if let Data::Way(nodes) = &object.data
            && nodes.iter().any(|n| n.location != Location::default())
        {
            flags |= LOCATIONS;
        }
        self.data.push(flags);
        self.put_id(object.id);
        let version = u64::from(object.version()) << 1 | u64::from(!object.visible());
        for number in [
            version,
            object.changeset.into(),
            object.timestamp.0.into(),
            object.uid.into(),
        ] {
            put_varint(&mut self.data, number);
        }
        put_bytes(&mut self.data, object.tags.data());
        match &object.data {
            Data::Node(location) => self.put_location(*location),
            Data::Way(nodes) => {
                put_varint(&mut self.data, nodes.len() as u64);
                for node in nodes.iter() {
                    self.put_id(node.id);
                    if flags & LOCATIONS != 0 {
                        self.put_location(node.location);
                    }
                }
            }
            Data::Relation(members) => {
                put_varint(&mut self.data, members.len() as u64);
                for member in members.iter() {
                    self.data.push(type_number(member.item_type));
                    self.put_id(member.id);
                    put_bytes(&mut self.data, &member.role);
                }
            }
        }
    }

    /// Returns the contents and leaves an empty buffer.
    pub fn take(&mut self) -> Result<Buffer> {
        let empty = Self::new(self.buffer.capacity);
        let Self {
            data,
            users,
            count,
            mut buffer,
            ..
        } = std::mem::replace(self, empty);
        let mut data = data.as_slice();
        let mut users = users.into_iter();
        let mut user = User::default();
        let mut unpacker = Unpacker::default();
        buffer.entities.reserve(count);
        for _ in 0..count {
            let flags = get_byte(&mut data);
            if flags & NEW_USER != 0 {
                user = users.next().unwrap_or_default();
            }
            let object = unpacker.object(&mut data, flags, user.clone())?;
            buffer.entities.push(Entity::Object(object));
        }
        Ok(buffer)
    }
}

#[test]
fn objects_and_limits_stay_the_same() {
    use crate::object::TagsBuilder;
    let mut state = 1u64;
    let mut random = move || {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        (state >> 33) as u32 >> (state >> 59)
    };
    let mut plain = Buffer::new(3000);
    let mut compact = CompactBuffer::new(3000);
    let mut full = 0;
    for _ in 0..5000 {
        let location = |random: &mut dyn FnMut() -> u32| match random() % 3 {
            0 => Location::default(),
            _ => Location::new(random() as i32, (random() as i32).wrapping_neg()),
        };
        let mut id = || i64::from(random()).wrapping_mul(i64::from(random()) - 1000);
        let ids = [id(), id(), i64::MIN, i64::MAX, id()];
        let count = random() as usize % 6;
        let mut object = Object::new(match random() % 3 {
            0 => Data::Node(location(&mut random)),
            1 => {
                let has_locations = random() % 2 == 0;
                let node = |&id: &i64| NodeRef {
                    id,
                    location: if has_locations {
                        location(&mut random)
                    } else {
                        Location::default()
                    },
                };
                let copies = if count == 5 { 60 } else { 1 };
                Data::Way(Box::new(
                    ids[..count].repeat(copies).iter().map(node).collect(),
                ))
            }
            _ => {
                let member = |&id: &i64| Member {
                    item_type: TYPES[random() as usize % 3],
                    id,
                    role: vec![b'r'; random() as usize % 9],
                };
                Data::Relation(Box::new(ids[..count].iter().map(member).collect()))
            }
        });
        object.id = ids[4];
        object.set_version(random());
        object.set_deleted(random() % 2 == 0);
        object.changeset = u32::MAX - random();
        object.timestamp = Timestamp(random());
        object.uid = random();
        object.user = [&b""[..], b"a", b"somebody"][random() as usize % 3].into();
        let mut tags = TagsBuilder::default();
        for _ in 0..random() % 4 {
            let value = vec![b'v'; random() as usize % 200];
            tags.push(b"key", &value).unwrap();
        }
        object.tags = tags.take();
        let packed = compact.push(&object).unwrap();
        let other = plain.push(Entity::Object(object));
        full += usize::from(packed.is_some());
        assert_eq!(packed.is_some(), other.is_some());
        if let (Some(packed), Some(other)) = (packed, other) {
            assert_eq!(packed.entities, other.entities);
            let limits = |buffer: &Buffer| (buffer.size, buffer.capacity);
            assert_eq!(limits(&packed), limits(&other));
        }
    }
    assert!(full > 20 && !compact.is_empty());
    assert_eq!(compact.take().unwrap().entities, plain.take().entities);
    assert!(compact.is_empty());
}
