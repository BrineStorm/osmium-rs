// Ported from io/gzip_compression.hpp and io/detail/zlib.hpp of libosmium.
//
// Copyright 2013-2026 Jochen Topf <jochen@topf.org> and others (see README).
//
// Distributed under the Boost Software License, Version 1.0.
// The full text is in LICENSE.txt.
//
// The unpacking follows inflate.c, inftrees.c and gzread.c of zlib 1.3.
// This is an altered version.
//
// Copyright (C) 1995-2023 Jean-loup Gailly and Mark Adler
//
// This software is provided 'as-is', without any express or implied
// warranty. In no event will the authors be held liable for any damages
// arising from the use of this software.
//
// Permission is granted to anyone to use this software for any purpose,
// including commercial applications, and to alter it and redistribute it
// freely, subject to the following restrictions:
//
// 1. The origin of this software must not be misrepresented; you must not
//    claim that you wrote the original software. If you use this software
//    in a product, an acknowledgment in the product documentation would be
//    appreciated but is not required.
// 2. Altered source versions must be plainly marked as such, and must not be
//    misrepresented as being the original software.
// 3. This notice may not be removed or altered from any source distribution.
//! Files in the gzip format and blocks in the zlib format.
//!
//! The messages are those of zlib.

use crate::crc::Crc32;
use crate::deflate::{Deflate, adler32};
use crate::error::{Error, Result};
use std::io::{self, Read};
use std::sync::{Arc, LazyLock};

const WINDOW: usize = 32 * 1024;
/// How much is unpacked at once.
const STEP: usize = 64 * 1024;

/// Reads single bits. The first one is the lowest in a byte.
struct Bits<R> {
    input: R,
    buffer: Vec<u8>,
    at: usize,
    length: usize,
    hold: u64,
    count: u32,
    /// The bytes taken from the input.
    offset: u64,
    error: Option<io::Error>,
    /// How much of the input was needed for the last byte of the output.
    mark: u64,
}

/// What stops the reading of a stream.
enum Stop {
    /// The input is not complete.
    End,
    Data(&'static str),
}

impl<R: Read> Bits<R> {
    fn new(input: R) -> Self {
        Self {
            input,
            buffer: vec![0; STEP],
            at: 0,
            length: 0,
            hold: 0,
            count: 0,
            offset: 0,
            error: None,
            mark: 0,
        }
    }

    /// The number of bytes that were used, without the last `count` bits.
    fn position(&self, count: u32) -> u64 {
        self.offset - (self.length - self.at) as u64 - u64::from((self.count + count) / 8)
    }

    /// Gets more input. Returns false at the end of it.
    fn refill(&mut self) -> bool {
        if self.error.is_some() {
            return false;
        }
        loop {
            match self.input.read(&mut self.buffer) {
                Ok(length) => {
                    self.at = 0;
                    self.length = length;
                    self.offset += length as u64;
                    return length > 0;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => {
                    self.at = 0;
                    self.length = 0;
                    self.error = Some(e);
                    return false;
                }
            }
        }
    }

    /// Makes at least 56 bits available if the input has them.
    #[inline]
    fn fill(&mut self) {
        let rest = &self.buffer[self.at..self.length];
        if let Some(bytes) = rest.first_chunk() {
            if self.count < 56 {
                self.hold |= u64::from_le_bytes(*bytes) << self.count;
                self.at += (63 - self.count) as usize / 8;
                self.count |= 56;
                self.hold &= (1 << self.count) - 1;
            }
            return;
        }
        self.fill_slowly();
    }

    #[cold]
    fn fill_slowly(&mut self) {
        while self.count < 56 {
            if self.at == self.length && !self.refill() {
                return;
            }
            self.hold |= u64::from(self.buffer[self.at]) << self.count;
            self.at += 1;
            self.count += 8;
        }
    }

    #[inline]
    fn drop(&mut self, count: u32) {
        self.hold >>= count;
        self.count -= count;
    }

    #[inline]
    fn take(&mut self, count: u32) -> std::result::Result<u32, Stop> {
        if self.count < count {
            self.fill();
            if self.count < count {
                return Err(Stop::End);
            }
        }
        let value = self.hold & ((1 << count) - 1);
        self.drop(count);
        Ok(value as u32)
    }

    fn align(&mut self) {
        self.drop(self.count % 8);
    }

    /// Appends up to `count` whole bytes. Returns how many there were.
    fn bytes(&mut self, out: &mut Vec<u8>, count: usize) -> std::result::Result<usize, Stop> {
        if self.count >= 8 {
            out.push(self.take(8)? as u8);
            return Ok(1);
        }
        if self.at == self.length && !self.refill() {
            return Err(Stop::End);
        }
        let count = count.min(self.length - self.at);
        out.extend_from_slice(&self.buffer[self.at..self.at + count]);
        self.at += count;
        Ok(count)
    }
}

/// The codes of a tree. `SIZE` is a power of two.
struct Codes<const SIZE: usize> {
    /// What the next bits mean, or 0 when they need `read`. The lowest
    /// 6 bits are the length of the code with its extra bits, the next 6 bits
    /// the length of the code. The value starts at bit 16.
    fast: Box<[u32; SIZE]>,
    count: [u16; 16],
    symbols: Vec<u16>,
}

type Literals = Codes<{ 1 << 11 }>;
type Distances = Codes<{ 1 << 9 }>;

/// Marks literals in `fast`.
const LITERAL: u32 = 1 << 15;

/// These functions return the entry of a symbol without the length of its code.
fn literal(symbol: usize) -> u32 {
    match symbol {
        0..=255 => (symbol as u32) << 16 | LITERAL,
        257..=285 => {
            let extra = LENGTH_EXTRA[symbol - 257];
            u32::from(LENGTH_BASE[symbol - 257]) << 16 | u32::from(extra)
        }
        _ => 0,
    }
}

fn distance(symbol: usize) -> u32 {
    match symbol as u32 {
        symbol @ 0..=3 => (symbol + 1) << 16,
        symbol @ 4..=29 => {
            let extra = symbol / 2 - 1;
            (((2 + (symbol & 1)) << extra) + 1) << 16 | extra
        }
        _ => 0,
    }
}

enum Shape {
    Complete,
    Incomplete,
    TooMany,
}

impl<const SIZE: usize> Codes<SIZE> {
    fn new(lengths: &[u8], entry: fn(usize) -> u32) -> (Self, Shape) {
        let mut count = [0u16; 16];
        for &length in lengths {
            count[usize::from(length)] += 1;
        }
        let used = lengths.len() - usize::from(count[0]);
        count[0] = 0;
        let mut left = 1i32;
        let mut offsets = [0u16; 16];
        let mut next = [0u16; 16];
        let mut code = 0;
        for bits in 1..16 {
            left = left * 2 - i32::from(count[bits]);
            if left < 0 {
                break;
            }
            offsets[bits] = offsets[bits - 1] + count[bits - 1];
            code = (code + count[bits - 1]) << 1;
            next[bits] = code;
        }
        let mut codes = Self {
            fast: Box::new([0; SIZE]),
            count,
            symbols: vec![0; used],
        };
        if left < 0 {
            return (codes, Shape::TooMany);
        }
        for (symbol, &length) in lengths.iter().enumerate() {
            let bits = usize::from(length);
            if bits == 0 {
                continue;
            }
            codes.symbols[usize::from(offsets[bits])] = symbol as u16;
            offsets[bits] += 1;
            let code = next[bits];
            next[bits] += 1;
            let entry = entry(symbol);
            if 1 << bits <= SIZE && entry != 0 {
                let start = usize::from(code.reverse_bits() >> (16 - bits));
                let entry = entry + u32::from(length) * 0x41;
                for place in codes.fast[start..].iter_mut().step_by(1 << bits) {
                    *place = entry;
                }
            }
        }
        let shape = match (left, used) {
            (0, _) | (_, 0) => Shape::Complete,
            _ => Shape::Incomplete,
        };
        (codes, shape)
    }

    /// The length of the code of a symbol that has been read.
    fn length(&self, symbol: usize) -> u32 {
        let place = self.symbols.iter().position(|&s| usize::from(s) == symbol);
        let mut left = place.unwrap_or(0);
        for (length, &count) in (0..).zip(&self.count) {
            match left.checked_sub(usize::from(count)) {
                Some(rest) => left = rest,
                None => return length,
            }
        }
        0
    }

    /// Returns the next symbol, or `None` for bits without a meaning.
    fn read<R: Read>(&self, bits: &mut Bits<R>) -> std::result::Result<Option<usize>, Stop> {
        if bits.count < 15 {
            bits.fill();
        }
        let (mut code, mut first, mut index) = (0u32, 0u32, 0u32);
        for length in 1..16 {
            if length > bits.count {
                return Err(Stop::End);
            }
            code |= (bits.hold >> (length - 1)) as u32 & 1;
            let count = u32::from(self.count[length as usize]);
            if code < first + count {
                bits.drop(length);
                let symbol = self.symbols[(index + code - first) as usize];
                return Ok(Some(usize::from(symbol)));
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        // The original reads one bit before it sees that there is no such code.
        bits.drop(1);
        Ok(None)
    }
}

enum State {
    Head,
    Stored(usize),
    Codes(Arc<(Literals, Distances)>),
    Done,
}

/// Unpacks a deflate stream.
struct Inflate {
    state: State,
    last: bool,
    out: Vec<u8>,
}

const LENGTH_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LENGTH_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const LENGTH_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

fn read_codes<R: Read>(bits: &mut Bits<R>) -> std::result::Result<(Literals, Distances), Stop> {
    let literals = bits.take(5)? as usize + 257;
    let distances = bits.take(5)? as usize + 1;
    let count = bits.take(4)? as usize + 4;
    if literals > 286 || distances > 30 {
        return Err(Stop::Data("too many length or distance symbols"));
    }
    let mut lengths = [0u8; 19];
    for &symbol in &LENGTH_ORDER[..count] {
        lengths[symbol] = bits.take(3)? as u8;
    }
    let (codes, shape) = Codes::<1>::new(&lengths, |_| 0);
    if !matches!(shape, Shape::Complete) {
        return Err(Stop::Data("invalid code lengths set"));
    }
    let mut lengths = Vec::with_capacity(320);
    while lengths.len() < literals + distances {
        // Without any codes zlib reads a zero from every bit.
        let symbol = if codes.symbols.is_empty() {
            bits.take(1)?;
            0
        } else {
            codes.read(bits)?.unwrap_or(0)
        };
        let (value, repeat) = match symbol {
            0..=15 => (symbol as u8, 1),
            16 => {
                let repeat = bits.take(2)? + 3;
                match lengths.last() {
                    Some(&value) => (value, repeat),
                    None => return Err(Stop::Data("invalid bit length repeat")),
                }
            }
            17 => (0, bits.take(3)? + 3),
            _ => (0, bits.take(7)? + 11),
        };
        let length = lengths.len() + repeat as usize;
        if length > literals + distances {
            return Err(Stop::Data("invalid bit length repeat"));
        }
        lengths.resize(length, value);
    }
    if lengths[256] == 0 {
        return Err(Stop::Data("invalid code -- missing end-of-block"));
    }
    let (lengths, distances) = lengths.split_at(literals);
    Ok((
        check(Codes::new(lengths, literal), "invalid literal/lengths set")?,
        check(Codes::new(distances, distance), "invalid distances set")?,
    ))
}

/// Only a single code of one bit may be incomplete.
fn check<const SIZE: usize>(
    (codes, shape): (Codes<SIZE>, Shape),
    message: &'static str,
) -> std::result::Result<Codes<SIZE>, Stop> {
    match shape {
        Shape::Complete => Ok(codes),
        Shape::Incomplete if codes.count[1] == 1 && codes.symbols.len() == 1 => Ok(codes),
        _ => Err(Stop::Data(message)),
    }
}

/// Made only once, since a file can have many small blocks that use them.
static FIXED_CODES: LazyLock<Arc<(Literals, Distances)>> = LazyLock::new(|| {
    let mut lengths = [8; 288];
    lengths[144..256].fill(9);
    lengths[256..280].fill(7);
    Arc::new((
        Codes::new(&lengths, literal).0,
        Codes::new(&[5; 32], distance).0,
    ))
});

impl Inflate {
    fn new() -> Self {
        Self {
            state: State::Head,
            last: false,
            out: Vec::new(),
        }
    }

    /// Continues until the output has the length or the stream ends. The output
    /// can get a little longer.
    fn run<R: Read>(&mut self, bits: &mut Bits<R>, length: usize) -> std::result::Result<(), Stop> {
        while self.out.len() < length {
            match &mut self.state {
                State::Done => break,
                State::Head if self.last => {
                    bits.align();
                    self.state = State::Done;
                }
                State::Head => {
                    self.last = bits.take(1)? == 1;
                    self.state = match bits.take(2)? {
                        0 => {
                            bits.align();
                            let (count, check) = (bits.take(16)?, bits.take(16)?);
                            if count != check ^ 0xffff {
                                return Err(Stop::Data("invalid stored block lengths"));
                            }
                            State::Stored(count as usize)
                        }
                        1 => State::Codes(FIXED_CODES.clone()),
                        2 => State::Codes(Arc::new(read_codes(bits)?)),
                        _ => return Err(Stop::Data("invalid block type")),
                    };
                }
                State::Stored(0) => self.state = State::Head,
                State::Stored(left) => {
                    *left -= bits.bytes(&mut self.out, *left)?;
                    bits.mark = bits.position(0);
                }
                State::Codes(codes) => {
                    if Self::block(&mut self.out, bits, codes, length)? {
                        self.state = State::Head;
                    }
                }
            }
        }
        Ok(())
    }

    /// Returns true at the end of the block.
    fn block<R: Read>(
        out: &mut Vec<u8>,
        bits: &mut Bits<R>,
        codes: &(Literals, Distances),
        length: usize,
    ) -> std::result::Result<bool, Stop> {
        while out.len() < length {
            let mut at = out.len();
            let end = length.min(at + CHUNK);
            out.resize(end + ROOM, 0);
            let start = at;
            let mut unused = 0;
            let result = Self::symbols(out, &mut at, end, bits, codes, &mut unused);
            out.truncate(at);
            if at > start {
                bits.mark = bits.position(unused);
            }
            if result? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Does the same as `symbols`, but stops before everything that is unusual.
    #[inline(never)]
    fn usual_symbols<R: Read>(
        out: &mut [u8],
        place: &mut usize,
        end: usize,
        bits: &mut Bits<R>,
        (literals, distances): &(Literals, Distances),
    ) {
        // `fill` does not get more input when there is this much of it.
        if bits.length - bits.at < 8 {
            return;
        }
        bits.fill();
        let mut input = &bits.buffer[bits.at..bits.length];
        // Only the lowest 6 bits of `count` are right in the loop.
        let (mut hold, mut count) = (bits.hold, bits.count);
        let mut to = *place;
        let literal = |hold: u64| literals.fast[hold as usize % literals.fast.len()];
        let mut entry = literal(hold);
        while to < end {
            let Some(bytes) = input.first_chunk() else {
                break;
            };
            // The bits after the first `count` are already right.
            hold |= u64::from_le_bytes(*bytes) << (count & 63);
            input = &input[(!count >> 3 & 7) as usize..];
            count |= 56;
            if entry & LITERAL != 0 {
                for _ in 0..4 {
                    out[to] = (entry >> 16) as u8;
                    to += 1;
                    hold >>= entry & 63;
                    count = count.wrapping_sub(entry);
                    entry = literal(hold);
                    if entry & LITERAL == 0 {
                        break;
                    }
                }
                continue;
            }
            // Returns the value and the rest of the bits.
            let value = |entry: u32, hold: u64| {
                let extra = (hold & !(u64::MAX << (entry & 63))) >> (entry >> 6 & 63);
                (
                    (entry >> 16) as usize + extra as usize,
                    hold >> (entry & 63),
                )
            };
            let (size, rest) = value(entry, hold);
            let next = distances.fast[rest as usize % distances.fast.len()];
            if entry == 0 || next == 0 {
                break;
            }
            let (distance, rest) = value(next, rest);
            let Some(from) = to.checked_sub(distance) else {
                break;
            };
            hold = rest;
            count = count.wrapping_sub(entry).wrapping_sub(next);
            entry = literal(hold);
            if distance >= STRIDE && size <= STRIDE {
                out.copy_within(from..from + STRIDE, to);
            } else {
                copy(out, from, to, size);
            }
            to += size;
        }
        *place = to;
        bits.at = bits.length - input.len();
        bits.count = count & 63;
        bits.hold = hold & ((1 << bits.count) - 1);
    }

    /// Writes from `place` until `end` is reached or the block ends. There is
    /// space for `ROOM` more bytes. `unused` gets the number of bits that were
    /// read after the last output.
    fn symbols<R: Read>(
        out: &mut [u8],
        place: &mut usize,
        end: usize,
        bits: &mut Bits<R>,
        codes: &(Literals, Distances),
        unused: &mut u32,
    ) -> std::result::Result<bool, Stop> {
        loop {
            Self::usual_symbols(out, place, end, bits, codes);
            let at = *place;
            if at >= end {
                return Ok(false);
            }
            let symbol = match codes.0.read(bits)? {
                Some(symbol @ 0..=255) => {
                    out[at] = symbol as u8;
                    *place = at + 1;
                    continue;
                }
                Some(256) => {
                    *unused = codes.0.length(256);
                    return Ok(true);
                }
                Some(symbol @ 257..=285) => symbol - 257,
                other => {
                    *unused = other.map_or(1, |symbol| codes.0.length(symbol));
                    return Err(Stop::Data("invalid literal/length code"));
                }
            };
            let extra = u32::from(LENGTH_EXTRA[symbol]);
            let count = usize::from(LENGTH_BASE[symbol]) + bits.take(extra)? as usize;
            let code = codes.1.read(bits)?;
            let distance = match code {
                Some(symbol @ 0..=3) => symbol + 1,
                Some(symbol @ 4..=29) => {
                    let extra = symbol as u32 / 2 - 1;
                    ((2 + (symbol & 1)) << extra) + 1 + bits.take(extra)? as usize
                }
                _ => {
                    *unused = codes.0.length(symbol + 257) + extra;
                    *unused += code.map_or(1, |symbol| codes.1.length(symbol));
                    return Err(Stop::Data("invalid distance code"));
                }
            };
            let Some(start) = at.checked_sub(distance) else {
                *unused = codes.0.length(symbol + 257) + extra;
                if let Some(code) = code {
                    *unused += codes.1.length(code) + (code as u32 / 2).saturating_sub(1);
                }
                return Err(Stop::Data(TOO_FAR));
            };
            copy(out, start, at, count);
            *place = at + count;
        }
    }
}

/// Copies `count` bytes inside of `out`. The places can overlap, and more bytes
/// than needed can be written after them.
#[inline(never)]
fn copy(out: &mut [u8], mut from: usize, mut to: usize, count: usize) {
    let end = to + count;
    let distance = to - from;
    if distance == 1 {
        let byte = out[from];
        out[to..end].fill(byte);
        return;
    }
    if distance < STRIDE {
        for step in 0..count.min(STRIDE) {
            out[to + step] = out[from + step];
        }
        // The bytes repeat, so the next ones are also further back.
        to += STRIDE;
        from = to - STRIDE.next_multiple_of(distance);
    }
    while to < end {
        out.copy_within(from..from + STRIDE, to);
        from += STRIDE;
        to += STRIDE;
    }
}

/// The original unpacks this much at once when a new part of a file starts.
const FIRST: usize = 16 * 1024;
/// The original reads the file in parts of this size.
const INPUT: u64 = 8 * 1024;

/// How much the output grows at once.
const CHUNK: usize = 16 * 1024;
/// Matches are copied in steps of this size.
const STRIDE: usize = 16;
/// Space for the longest match in whole steps.
const ROOM: usize = 258 + STRIDE;

const TOO_FAR: &str = "invalid distance too far back";

/// Unpacks data in the zlib format. The result always has the given length and
/// is filled up with zeros. Fails when there is more data.
pub(crate) fn zlib_uncompress(data: &[u8], length: usize) -> Result<Vec<u8>> {
    let mut inflate = Inflate::new();
    let result = zlib_run(&mut inflate, data, length);
    let mut out = inflate.out;
    let full = out.len() >= length;
    let message = match result {
        Ok(()) if out.len() > length => "buffer error",
        Ok(()) => {
            out.resize(length, 0);
            return Ok(out);
        }
        Err(Stop::End) if full => "buffer error",
        // The distance only matters when there is space for the bytes.
        Err(Stop::Data(TOO_FAR)) if full => "buffer error",
        Err(_) => "data error",
    };
    Err(Error::new(format!("failed to uncompress data: {message}")))
}

fn zlib_run(inflate: &mut Inflate, data: &[u8], length: usize) -> std::result::Result<(), Stop> {
    let mut bits = Bits::new(data);
    let (method, flags) = (bits.take(8)?, bits.take(8)?);
    let is_known = method & 15 == 8 && method >> 4 <= 7 && flags & 0x20 == 0;
    if (method << 8 | flags) % 31 != 0 || !is_known {
        return Err(Stop::Data("incorrect header check"));
    }
    inflate.run(&mut bits, length + 1)?;
    if inflate.out.len() > length {
        return Ok(());
    }
    let mut check = 0;
    for _ in 0..4 {
        check = check << 8 | bits.take(8)?;
    }
    if check != adler32(&inflate.out) {
        return Err(Stop::Data("incorrect data check"));
    }
    Ok(())
}

/// A file with compressed data.
pub(crate) trait Unpack: Send {
    /// Appends the next part, at most `limit` bytes. Returns whether there
    /// can be more.
    fn read(&mut self, out: &mut Vec<u8>, limit: usize) -> Result<bool>;

    /// The bytes read from the file.
    fn offset(&self) -> u64;
}

enum Part {
    /// Before the header of a part of the file.
    Header,
    Data,
    /// The file is not compressed, which is allowed.
    Plain,
    End,
}

pub(crate) struct GzipReader<R> {
    /// The number of the open file, which is part of the messages.
    descriptor: u32,
    bits: Bits<R>,
    part: Part,
    is_first: bool,
    is_truncated: bool,
    inflate: Inflate,
    /// Nothing of the current part has been used.
    is_new: bool,
    /// How much the original still takes from what it unpacked last.
    ready: usize,
    /// The checksum and the length of the current part were right.
    is_checked: bool,
    /// The end or the error that follows the output so far.
    stop: Option<Stop>,
    /// Where the reading of the original ends in its buffer, see `edge`.
    shift: u64,
    /// The end of the output that has been used.
    at: usize,
    crc: Crc32,
    size: u32,
}

impl<R: Read> GzipReader<R> {
    pub fn new(input: R, descriptor: u32) -> Self {
        Self {
            descriptor,
            bits: Bits::new(input),
            part: Part::Header,
            is_first: true,
            is_truncated: false,
            inflate: Inflate::new(),
            is_new: false,
            ready: 0,
            is_checked: false,
            stop: None,
            shift: 0,
            at: 0,
            crc: Crc32::default(),
            size: 0,
        }
    }

    fn header(&mut self) -> std::result::Result<Part, Stop> {
        self.bits.fill();
        if self.bits.count == 0 {
            return Ok(Part::End);
        }
        // The original moves a single byte to the start of its buffer.
        let position = self.bits.position(0);
        if self.edge(position) == position + 1 {
            self.shift += 1;
        }
        if self.bits.count < 16 || self.bits.hold & 0xffff != 0x8b1f {
            // Other data after the last part has no effect.
            return Ok(if self.is_first {
                Part::Plain
            } else {
                Part::End
            });
        }
        self.is_first = false;
        let mut crc = Crc32::default();
        let mut byte = |bits: &mut Bits<R>| -> std::result::Result<u8, Stop> {
            let byte = bits.take(8)? as u8;
            crc.update(&[byte]);
            Ok(byte)
        };
        let bits = &mut self.bits;
        let mut start = [0; 4];
        for place in &mut start {
            *place = byte(bits)?;
        }
        let flags = start[3];
        if start[2] != 8 {
            return Err(Stop::Data("unknown compression method"));
        }
        if flags & 0xe0 != 0 {
            return Err(Stop::Data("unknown header flags set"));
        }
        for _ in 0..6 {
            byte(bits)?;
        }
        if flags & 4 != 0 {
            let length = u16::from_le_bytes([byte(bits)?, byte(bits)?]);
            for _ in 0..length {
                byte(bits)?;
            }
        }
        for flag in [8, 16] {
            if flags & flag != 0 {
                while byte(bits)? != 0 {}
            }
        }
        if flags & 2 != 0 && bits.take(16)? != crc.checksum() & 0xffff {
            return Err(Stop::Data("header crc mismatch"));
        }
        self.inflate = Inflate::new();
        self.is_new = true;
        self.ready = 0;
        self.is_checked = false;
        self.at = 0;
        self.crc = Crc32::default();
        self.size = 0;
        Ok(Part::Data)
    }

    fn step(&mut self, out: &mut Vec<u8>, limit: usize) -> std::result::Result<(), Stop> {
        match self.part {
            Part::End => {}
            Part::Header => self.part = self.header()?,
            Part::Plain => {
                if self.bits.bytes(out, limit).is_err() {
                    self.part = Part::End;
                }
            }
            Part::Data => {
                if self.ready == 0 {
                    // Small reads and the first one go through a buffer.
                    self.ready = if std::mem::take(&mut self.is_new) || limit < FIRST {
                        self.look_ahead(FIRST)?;
                        FIRST
                    } else {
                        limit
                    };
                }
                if self.at == self.inflate.out.len() {
                    if self.is_checked {
                        self.part = Part::Header;
                        return Ok(());
                    }
                    self.unpack(STEP);
                    if self.at == self.inflate.out.len() {
                        return self.stop.take().map_or(Ok(()), Err);
                    }
                }
                let new = &self.inflate.out[self.at..];
                let new = &new[..new.len().min(limit).min(self.ready)];
                out.extend_from_slice(new);
                self.at += new.len();
                self.ready -= new.len();
                if new.len() == limit {
                    self.look_ahead(0)?;
                }
            }
        }
        Ok(())
    }

    /// Unpacks until `count` bytes are ready, if nothing stops it.
    fn unpack(&mut self, count: usize) {
        if self.stop.is_some() || self.is_checked {
            return;
        }
        if self.at == self.inflate.out.len() && self.at > WINDOW {
            self.inflate.out.drain(..self.at - WINDOW);
            self.at = WINDOW;
        }
        let start = self.inflate.out.len();
        let result = self.inflate.run(&mut self.bits, self.at + count);
        let new = &self.inflate.out[start..];
        self.crc.update(new);
        self.size = self.size.wrapping_add(new.len() as u32);
        let is_done = matches!(self.inflate.state, State::Done);
        let result = result.and_then(|()| if is_done { self.check() } else { Ok(()) });
        self.stop = result.err();
    }

    /// Reads the checksum and the length after the data.
    fn check(&mut self) -> std::result::Result<(), Stop> {
        let check = self.bits.take(16)? | self.bits.take(16)? << 16;
        if check != self.crc.checksum() {
            return Err(Stop::Data("incorrect data check"));
        }
        let size = self.bits.take(16)? | self.bits.take(16)? << 16;
        if size != self.size {
            return Err(Stop::Data("incorrect length check"));
        }
        self.is_checked = true;
        Ok(())
    }

    /// The end of the part of the file that the original has in its buffer
    /// after it has used `position` bytes.
    fn edge(&self, position: u64) -> u64 {
        (position + self.shift).next_multiple_of(INPUT) - self.shift
    }

    /// Fails when there is an error in the next bytes or directly after them.
    /// The original finds it when it unpacks them. It does not get more input
    /// when it has all the output.
    fn look_ahead(&mut self, count: usize) -> std::result::Result<(), Stop> {
        if self.inflate.out.len() <= self.at + count {
            self.unpack(count + 1);
        }
        let left = self.inflate.out.len() - self.at;
        match self.stop {
            // The distance only matters when there is space for the bytes.
            Some(Stop::Data(TOO_FAR)) if left >= count => Ok(()),
            Some(Stop::Data(_))
                if left == count && self.bits.position(0) > self.edge(self.bits.mark) =>
            {
                Ok(())
            }
            Some(Stop::Data(message)) if left <= count => Err(Stop::Data(message)),
            _ => Ok(()),
        }
    }
}

impl<R: Read + Send> Unpack for GzipReader<R> {
    fn read(&mut self, out: &mut Vec<u8>, limit: usize) -> Result<bool> {
        let end = out.len() + limit;
        while out.len() < end && !self.is_truncated && !matches!(self.part, Part::End) {
            let message = match self.step(out, end - out.len()) {
                Err(Stop::Data(message)) => message.to_string(),
                Err(Stop::End) => {
                    self.is_truncated = true;
                    String::new()
                }
                Ok(()) => String::new(),
            };
            let message = match self.bits.error.take() {
                Some(error) => Error::system("", &error).to_string()[2..].to_string(),
                None => message,
            };
            if !message.is_empty() {
                let fd = self.descriptor;
                let text = format!("gzip error: read failed: <fd:{fd}>: {message}");
                return Err(Error::new(text));
            }
        }
        if out.len() + limit == end && self.is_truncated {
            return Err(Error::new("gzip error: read close failed"));
        }
        Ok(self.is_truncated || !matches!(self.part, Part::End))
    }

    fn offset(&self) -> u64 {
        self.bits.offset
    }
}

/// Compresses like `gzwrite` with its default level.
pub(crate) struct GzipWriter {
    deflate: Deflate,
    crc: Crc32,
    size: u32,
    has_header: bool,
}

impl GzipWriter {
    pub fn new() -> Self {
        Self {
            deflate: Deflate::new(6),
            crc: Crc32::default(),
            size: 0,
            has_header: false,
        }
    }

    pub fn write(&mut self, data: &[u8], last: bool, out: &mut Vec<u8>) {
        if !self.has_header {
            self.has_header = true;
            out.extend_from_slice(&[0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 3]);
        }
        self.crc.update(data);
        self.size = self.size.wrapping_add(data.len() as u32);
        self.deflate.write(data, last, out);
        if last {
            out.extend_from_slice(&self.crc.checksum().to_le_bytes());
            out.extend_from_slice(&self.size.to_le_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deflate::zlib_compress;

    #[test]
    fn copies_at_any_distance() {
        for distance in 1..=40 {
            for count in 3..=258 {
                let mut expected: Vec<u8> = (1..=distance as u8).collect();
                let mut out = expected.clone();
                out.resize(distance + count + ROOM, 0);
                copy(&mut out, 0, distance, count);
                expected.extend_from_within(..count.min(distance));
                while expected.len() < distance + count {
                    expected.push(expected[expected.len() - distance]);
                }
                assert!(out.starts_with(&expected), "{distance} {count}");
            }
        }
    }

    /// Gives single bytes, so nothing is done by `usual_symbols`.
    struct Slowly<'a>(&'a [u8]);

    impl Read for Slowly<'_> {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            let length = self.0.len().min(1);
            self.0.read(&mut out[..length])
        }
    }

    fn unpack(input: impl Read) -> (String, Vec<u8>, u64, u64) {
        let mut inflate = Inflate::new();
        let mut bits = Bits::new(input);
        let message = match inflate.run(&mut bits, 200_000) {
            Ok(()) => "",
            Err(Stop::End) => "end",
            Err(Stop::Data(message)) => message,
        };
        let position = bits.position(0);
        (message.to_string(), inflate.out, bits.mark, position)
    }

    /// Both ways must have the same output, errors and places of them.
    #[test]
    fn usual_symbols_give_the_same() {
        let mut state = 1u32;
        let mut random = move |limit: usize| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as usize % limit
        };
        let mut messages = std::collections::BTreeSet::new();
        for round in 0..6000 {
            let mut data = Vec::new();
            let size = if round % 200 == 0 {
                100_000
            } else {
                random(3000)
            };
            while data.len() < size {
                match random(4) {
                    0 => data.push(random(256) as u8),
                    1 => data.extend(b"<nd ref=\"12\"/>"),
                    2 => data.extend(format!("{} ", random(100)).bytes()),
                    _ if data.is_empty() => {}
                    _ => {
                        let start = random(data.len());
                        for at in start..start + random(300) {
                            data.push(data[at]);
                        }
                    }
                }
            }
            let mut packed = zlib_compress(&data, (round % 10) as u8).split_off(2);
            let damage = round % 4;
            for _ in 0..damage {
                let at = random(packed.len());
                match random(6) {
                    0 => packed.truncate(at + 1),
                    1 => packed[at] = random(256) as u8,
                    _ => packed[at] ^= 1 << random(8),
                }
            }
            let result = unpack(&packed[..]);
            assert!(result == unpack(Slowly(&packed)), "round {round}");
            assert!(damage > 0 || result.0.is_empty() && result.1 == data);
            messages.insert(result.0);
        }
        // All that can happen, see `Stop`.
        assert_eq!(messages.len(), 13, "{messages:?}");
    }
}
