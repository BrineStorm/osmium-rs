// Ported from util/delta.hpp and io/detail/protobuf_tags.hpp of libosmium.
//
// Copyright 2013-2026 Jochen Topf <jochen@topf.org> and others (see README).
//
// Distributed under the Boost Software License, Version 1.0.
// The full text is in LICENSE.txt.
//! The parts of the protocol buffers format that OSM files use.
//!
//! The rules and the messages for wrong data are those of protozero.

use crate::error::{Error, Result};

fn end_of_buffer() -> Error {
    Error::value("end of buffer exception")
}

/// Reads a number and moves the start of the data after it.
#[inline]
pub(crate) fn varint(data: &mut &[u8]) -> Result<u64> {
    match **data {
        [byte @ ..0x80, ref rest @ ..] => {
            *data = rest;
            Ok(u64::from(byte))
        }
        _ => long_varint(data),
    }
}

fn long_varint(data: &mut &[u8]) -> Result<u64> {
    let mut value = 0;
    for (at, &byte) in data.iter().take(10).enumerate() {
        value |= u64::from(byte & 0x7f) << (7 * at);
        if byte < 0x80 {
            *data = &data[at + 1..];
            return Ok(value);
        }
    }
    if data.len() < 10 {
        return Err(end_of_buffer());
    }
    Err(Error::value("varint too long exception"))
}

pub(crate) fn zigzag(value: u64) -> i64 {
    (value >> 1) as i64 ^ -((value & 1) as i64)
}

pub(crate) fn zigzag_varint(data: &mut &[u8]) -> Result<i64> {
    varint(data).map(zigzag)
}

/// Adds up differences.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct DeltaDecode(i64);

impl DeltaDecode {
    pub fn update(&mut self, delta: i64) -> i64 {
        self.0 = self.0.wrapping_add(delta);
        self.0
    }
}

/// Returns the differences between values.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct DeltaEncode(i64);

impl DeltaEncode {
    pub fn update(&mut self, value: i64) -> i64 {
        value.wrapping_sub(std::mem::replace(&mut self.0, value))
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Value<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
    /// Never used by OSM files.
    Fixed,
}

/// The fields of a message.
pub(crate) struct Message<'a>(pub &'a [u8]);

impl<'a> Message<'a> {
    /// Returns the number and the value of the next field.
    pub fn next(&mut self) -> Result<Option<(u32, Value<'a>)>> {
        if self.0.is_empty() {
            return Ok(None);
        }
        let key = varint(&mut self.0)? as u32;
        let tag = key >> 3;
        if tag == 0 || (19000..=19999).contains(&tag) {
            return Err(Error::value("invalid tag exception"));
        }
        let value = match key & 7 {
            0 => Value::Varint(varint(&mut self.0)?),
            1 => {
                self.skip(8)?;
                Value::Fixed
            }
            2 => {
                let length = varint(&mut self.0)? as u32;
                Value::Bytes(self.skip(length as usize)?)
            }
            5 => {
                self.skip(4)?;
                Value::Fixed
            }
            _ => return Err(Error::value("unknown pbf field type exception")),
        };
        Ok(Some((tag, value)))
    }

    fn skip(&mut self, length: usize) -> Result<&'a [u8]> {
        let (value, rest) = self.0.split_at_checked(length).ok_or_else(end_of_buffer)?;
        self.0 = rest;
        Ok(value)
    }
}

/// The numbers of a field, which can also be a single one.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Values<'a> {
    data: &'a [u8],
    single: Option<u64>,
}

impl<'a> Values<'a> {
    /// Sets the values if the field has a type for that.
    pub fn set(&mut self, value: Value<'a>) {
        match value {
            Value::Varint(single) => {
                self.data = &[];
                self.single = Some(single);
            }
            Value::Bytes(data) => {
                self.data = data;
                self.single = None;
            }
            Value::Fixed => {}
        }
    }

    pub fn is_empty(&self) -> bool {
        self.data.is_empty() && self.single.is_none()
    }

    pub fn next(&mut self) -> Result<u64> {
        match self.single.take() {
            Some(value) => Ok(value),
            None => varint(&mut self.data),
        }
    }

    pub fn next_signed(&mut self) -> Result<i64> {
        self.next().map(zigzag)
    }
}

/// How many numbers of a `Column` are read at once.
const BATCH: usize = 64;
/// The bits that are set in all bytes of a number except the last one.
const MORE: u64 = 0x8080_8080_8080_8080;

/// A long list of numbers, which is faster than `Values` for them.
pub(crate) struct Column<'a> {
    values: Values<'a>,
    batch: [u64; BATCH],
    /// The part of the batch that is not used yet.
    at: usize,
    end: usize,
}

/// Puts the bits of a number with up to 8 bytes together.
fn join(number: u64) -> u64 {
    let number = number & 0x007f_007f_007f_007f | (number & 0x7f00_7f00_7f00_7f00) >> 1;
    let number = number & 0x0000_3fff_0000_3fff | (number & 0x3fff_0000_3fff_0000) >> 2;
    number & 0x0fff_ffff | (number & 0x0fff_ffff_0000_0000) >> 4
}

impl<'a> Column<'a> {
    pub fn new(values: Values<'a>) -> Self {
        Self {
            values,
            batch: [0; BATCH],
            at: 0,
            end: 0,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.at == self.end && self.values.is_empty()
    }

    #[inline]
    pub fn next(&mut self) -> Result<u64> {
        if self.at == self.end {
            self.read()?;
        }
        let value = self.batch[self.at % BATCH];
        self.at += 1;
        Ok(value)
    }

    #[inline]
    pub fn next_signed(&mut self) -> Result<i64> {
        self.next().map(zigzag)
    }

    /// Like `next_signed` for a field with 32 bits.
    #[inline]
    pub fn next_signed_32(&mut self) -> Result<i64> {
        self.next().map(|value| zigzag(u64::from(value as u32)))
    }

    /// Reads at least one number. An error is found only when its number is the
    /// first one, because the caller does not need the others yet.
    #[inline(never)]
    fn read(&mut self) -> Result<()> {
        self.batch[0] = self.values.next()?;
        let mut end = 1;
        let mut data = self.values.data;
        while end <= BATCH - 8
            && let Some((bytes, rest)) = data.split_first_chunk::<8>()
        {
            let word = u64::from_le_bytes(*bytes);
            let ends = !word & MORE;
            if ends == MORE {
                for (value, &byte) in self.batch[end..end + 8].iter_mut().zip(bytes) {
                    *value = byte.into();
                }
                end += 8;
                data = rest;
                continue;
            }
            if ends == 0 {
                break;
            }
            // Most words have two numbers at least.
            let first = ends ^ (ends - 1);
            self.batch[end] = join(word & first);
            end += 1;
            let mut size = ends.trailing_zeros() + 1;
            let ends = ends & (ends - 1);
            if ends != 0 {
                let second = ends ^ (ends - 1);
                self.batch[end] = join((word & second) >> size);
                end += 1;
                size = ends.trailing_zeros() + 1;
            }
            data = &data[size as usize / 8..];
        }
        self.values.data = data;
        (self.at, self.end) = (0, end);
        Ok(())
    }
}

pub(crate) fn put_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn to_zigzag(value: i64) -> u64 {
    (value << 1 ^ value >> 63) as u64
}

pub(crate) fn put_number(out: &mut Vec<u8>, tag: u32, value: u64) {
    put_varint(out, u64::from(tag << 3));
    put_varint(out, value);
}

pub(crate) fn put_signed(out: &mut Vec<u8>, tag: u32, value: i64) {
    put_number(out, tag, to_zigzag(value));
}

pub(crate) fn put_bytes(out: &mut Vec<u8>, tag: u32, data: &[u8]) {
    put_varint(out, u64::from(tag << 3 | 2));
    put_varint(out, data.len() as u64);
    out.extend_from_slice(data);
}

/// A list of numbers in one field.
#[derive(Clone, Debug, Default)]
pub(crate) struct Packed(Vec<u8>);

impl Packed {
    pub fn clear(&mut self) {
        self.0.clear();
    }

    pub fn push(&mut self, value: u64) {
        put_varint(&mut self.0, value);
    }

    pub fn push_signed(&mut self, value: i64) {
        self.push(to_zigzag(value));
    }

    /// Writes the field when there are any numbers.
    pub fn write(&self, out: &mut Vec<u8>, tag: u32) {
        if !self.0.is_empty() {
            put_bytes(out, tag, &self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_have_the_same_numbers() {
        let mut state = 1u32;
        let mut random = move |limit: usize| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as usize % limit
        };
        for round in 0..5000 {
            // The share of bytes that are not the last one of a number.
            let share = round % 9;
            let more = |byte, is_more| if is_more { byte | 0x80 } else { byte & 0x7f };
            let data: Vec<u8> = (0..random(300))
                .map(|_| more(random(256) as u8, random(8) < share))
                .collect();
            let mut values = Values::default();
            values.set(match round {
                0 => Value::Varint(300),
                _ => Value::Bytes(&data),
            });
            let mut column = Column::new(values);
            loop {
                assert_eq!(values.is_empty(), column.is_empty());
                match (values.next(), column.next()) {
                    (Ok(expected), Ok(value)) => assert_eq!(expected, value),
                    (Err(expected), Err(error)) => {
                        assert_eq!(expected.to_string(), error.to_string());
                        break;
                    }
                    _ => panic!("only one has an error"),
                }
            }
        }
    }
}
