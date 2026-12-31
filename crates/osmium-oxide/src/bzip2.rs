// Ported from io/bzip2_compression.hpp of libosmium.
//
// Copyright 2013-2026 Jochen Topf <jochen@topf.org> and others (see README).
//
// Distributed under the Boost Software License, Version 1.0.
// The full text is in LICENSE.txt.
//
// The unpacking follows decompress.c, huffman.c, crctable.c and bzlib.c of
// bzip2 1.0.8. This is an altered version.
//
// Copyright (C) 1996-2019 Julian R Seward. All rights reserved.
//
// Redistribution and use in source and binary forms, with or without
// modification, are permitted provided that the following conditions
// are met:
//
// 1. Redistributions of source code must retain the above copyright
//    notice, this list of conditions and the following disclaimer.
//
// 2. The origin of this software must not be misrepresented; you must
//    not claim that you wrote the original software. If you use this
//    software in a product, an acknowledgment in the product
//    documentation would be appreciated but is not required.
//
// 3. Altered source versions must be plainly marked as such, and must
//    not be misrepresented as being the original software.
//
// 4. The name of the author may not be used to endorse or promote
//    products derived from this software without specific prior written
//    permission.
//
// THIS SOFTWARE IS PROVIDED BY THE AUTHOR ``AS IS'' AND ANY EXPRESS
// OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED
// WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE
// ARE DISCLAIMED. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR ANY
// DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL
// DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE
// GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS
// INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY,
// WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING
// NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS
// SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
//! Reads files in the bzip2 format.

use crate::bzip2_random::Mask;
use crate::error::{Error, Result};
use crate::gzip::Unpack;
use crate::parallel::{self, Task};
use std::collections::VecDeque;
use std::io::Read;

/// The codes are those of the bzip2 library.
#[derive(Clone, Copy)]
enum Stop {
    Data = -4,
    Magic = -5,
    Io = -6,
    End = -7,
    /// More input is needed than a look ahead can use.
    Wait = 0,
}

type Step<T> = std::result::Result<T, Stop>;

/// The library reads the file in parts of this size.
const PART_SIZE: usize = 5000;
const BUFFER_SIZE: usize = 13 * PART_SIZE;
/// Reading ahead stops when this many bytes wait for the reader.
const AHEAD_SIZE: usize = 8_000_000;
/// A thread unpacks at most this much of a block, the reader does the rest. Few
/// blocks are longer.
const READY_SIZE: usize = 2_000_000;
/// Blocks with fewer bytes are not worth a thread. The tests use small ones.
const SMALL_SIZE: usize = if cfg!(test) { 1 } else { 2000 };
/// Codes up to this length are found in a table.
const FAST_BITS: u32 = 10;
pub(crate) const GROUP_SIZE: usize = 50;
const MAX_LENGTH: usize = 20;
pub(crate) const BLOCK_MAGIC: u64 = 0x3141_5926_5359;
pub(crate) const END_MAGIC: u64 = 0x1772_4538_5090;

pub(crate) const CRC_TABLE: [u32; 256] = {
    let mut table = [0; 256];
    let mut i = 0;
    while i < 256 {
        let mut value = (i as u32) << 24;
        let mut bit = 0;
        while bit < 8 {
            value = (value << 1) ^ if value >> 31 == 1 { 0x04c1_1db7 } else { 0 };
            bit += 1;
        }
        table[i] = value;
        i += 1;
    }
    table
};

/// The parts of a file.
trait Source {
    /// Replaces the buffer with the next part, which is never empty.
    fn next(&mut self, buffer: &mut Vec<u8>) -> Step<()>;
}

/// Has nothing after the first buffer.
struct Nothing;

impl Source for Nothing {
    fn next(&mut self, _: &mut Vec<u8>) -> Step<()> {
        Err(Stop::End)
    }
}

/// Reads single bits. The first one is the highest in a byte.
struct Bits<S> {
    source: S,
    buffer: Vec<u8>,
    at: usize,
    length: usize,
    hold: u64,
    count: u32,
    offset: u64,
    is_ahead: bool,
}

impl<S: Source> Bits<S> {
    fn new(source: S, buffer: Vec<u8>) -> Self {
        Self {
            source,
            at: 0,
            length: buffer.len(),
            hold: 0,
            count: 0,
            offset: buffer.len() as u64,
            buffer,
            is_ahead: false,
        }
    }

    /// Makes sure that there is a byte.
    fn fill(&mut self) -> Step<()> {
        if self.at == self.length {
            if self.is_ahead {
                return Err(Stop::Wait);
            }
            self.source.next(&mut self.buffer)?;
            self.at = 0;
            self.length = self.buffer.len();
            self.offset += self.length as u64;
        }
        Ok(())
    }

    fn byte(&mut self) -> Step<u8> {
        self.fill()?;
        self.at += 1;
        Ok(self.buffer[self.at - 1])
    }

    /// The number of bits before the next one.
    fn position(&self) -> u64 {
        let behind = self.buffer.len() - self.at;
        (self.offset - behind as u64) * 8 - u64::from(self.count)
    }

    /// Skips this many bits.
    fn skip(&mut self, bits: u64) -> Step<()> {
        let Some(bits) = bits.checked_sub(u64::from(self.count)) else {
            self.count -= bits as u32;
            return Ok(());
        };
        self.count = 0;
        let mut bytes = bits / 8;
        while bytes > 0 {
            self.fill()?;
            let step = bytes.min((self.length - self.at) as u64);
            self.at += step as usize;
            bytes -= step;
        }
        self.take((bits % 8) as u32)?;
        Ok(())
    }

    /// Reads up to 32 bits.
    fn take(&mut self, count: u32) -> Step<u32> {
        while self.count < count {
            self.hold = self.hold << 8 | u64::from(self.byte()?);
            self.count += 8;
        }
        self.count -= count;
        Ok((self.hold >> self.count & ((1 << count) - 1)) as u32)
    }

    /// The next `FAST_BITS` bits if the buffer contains them. They are not used
    /// up.
    fn peek(&self) -> Option<usize> {
        let (mut hold, mut count) = (self.hold, self.count);
        if count < FAST_BITS {
            let next = self.buffer[self.at..self.length].first_chunk::<2>()?;
            hold = hold << 16 | u64::from(u16::from_be_bytes(*next));
            count += 16;
        }
        Some((hold >> (count - FAST_BITS)) as usize & ((1 << FAST_BITS) - 1))
    }

    fn flag(&mut self) -> Step<bool> {
        Ok(self.take(1)? == 1)
    }
}

/// The codes of a tree.
struct Codes {
    count: [u32; MAX_LENGTH + 1],
    symbols: Vec<u16>,
    /// For every value of the next bits the symbol and, in the low four bits,
    /// the length of the code. Zero when the code is longer or invalid.
    fast: Vec<u16>,
}

impl Codes {
    fn new(lengths: &[u8]) -> Self {
        let mut count = [0; MAX_LENGTH + 1];
        for &length in lengths {
            count[usize::from(length)] += 1;
        }
        let mut symbols: Vec<u16> = (0..lengths.len() as u16).collect();
        symbols.sort_by_key(|&symbol| lengths[usize::from(symbol)]);
        let mut codes = Self {
            count,
            symbols,
            fast: Vec::new(),
        };
        let entry = |next: u32| {
            let mut length = 0;
            let symbol = codes.find(FAST_BITS as usize, || {
                length += 1;
                Ok(next >> (FAST_BITS - length) & 1)
            });
            symbol.map_or(0, |symbol| symbol << 4 | length as u16)
        };
        codes.fast = (0..1 << FAST_BITS).map(entry).collect();
        codes
    }

    fn read<S: Source>(&self, bits: &mut Bits<S>) -> Step<usize> {
        if let Some(next) = bits.peek() {
            let entry = self.fast[next];
            if entry != 0 {
                bits.take(u32::from(entry & 15))?;
                return Ok(usize::from(entry >> 4));
            }
        }
        self.find(MAX_LENGTH, || bits.take(1)).map(usize::from)
    }

    /// Finds the symbol of a code with at most `longest` bits.
    fn find(&self, longest: usize, mut bit: impl FnMut() -> Step<u32>) -> Step<u16> {
        let (mut code, mut first, mut index) = (0i64, 0i64, 0i64);
        for &count in &self.count[1..=longest] {
            code = code << 1 | i64::from(bit()?);
            let count = i64::from(count);
            if code < first + count {
                // Trees with too many codes have places without a symbol.
                let place = usize::try_from(index + code - first).map_err(|_| Stop::Data)?;
                return self.symbols.get(place).copied().ok_or(Stop::Data);
            }
            index += count;
            first = (first + count) << 1;
        }
        Err(Stop::Data)
    }
}

/// A mask for every value of a byte that is followed by `skipped` bits. Bit n
/// of the mask is set if the byte can be part of a magic number that ends n
/// bits before the last of these bits.
const fn magic_bytes(skipped: u32) -> [u8; 256] {
    let mut table = [0; 256];
    let mut shift = 0;
    while shift < 8 {
        let place = skipped - shift;
        table[(BLOCK_MAGIC >> place & 0xff) as usize] |= 1 << shift;
        table[(END_MAGIC >> place & 0xff) as usize] |= 1 << shift;
        shift += 1;
    }
    table
}

static LAST_BYTES: [u8; 256] = magic_bytes(8);
static MIDDLE_BYTES: [u8; 256] = magic_bytes(16);

/// The data between two magic numbers, most likely a block.
struct Segment {
    /// The position after the first number, in bits.
    start: u64,
    /// This many bits of the first byte belong to the number.
    skipped: u32,
    data: Vec<u8>,
}

/// A block that a thread has read.
struct Ready {
    block: Block,
    /// The number of bits in the file.
    length: u64,
}

impl Segment {
    /// Returns `None` if there is an error. The reader finds it again when it
    /// gets there.
    fn unpack(self, block_size: usize) -> Option<Ready> {
        let mut bits = Bits::new(Nothing, self.data);
        bits.take(self.skipped).ok()?;
        let mut block = Block::read(&mut bits, block_size).ok()?;
        let length = bits.position() - u64::from(self.skipped);
        let mut ready = Vec::with_capacity(block.left.min(READY_SIZE));
        if block.unpack(&mut ready, READY_SIZE).ok()? {
            block.links = Vec::new();
        }
        block.ready = ready;
        Some(Ready { block, length })
    }
}

enum Job {
    Running(Task<Option<Ready>>),
    Done(Option<Ready>),
}

/// A file whose next blocks are unpacked by other threads. The start of a block
/// is a guess, so the reader uses the result only if it gets to the same
/// position.
struct Ahead<R> {
    input: R,
    parts: VecDeque<Vec<u8>>,
    /// The size of all parts.
    waiting: usize,
    /// The number of bytes read.
    offset: u64,
    /// The reason why there are no more parts.
    end: Option<Stop>,
    /// The last bytes that `find` has seen.
    hold: u64,
    segment: Option<Segment>,
    segments: VecDeque<Segment>,
    /// The positions of blocks and the block sizes used for them.
    jobs: VecDeque<(u64, usize, Job)>,
    /// The largest number of jobs. If it is 0, the reader does all the work.
    limit: usize,
}

impl<R: Read> Ahead<R> {
    fn load(&mut self) -> Step<()> {
        if let Some(stop) = self.end {
            return Err(stop);
        }
        // A pipe can give fewer bytes, but the look ahead needs whole parts.
        let mut part = Vec::with_capacity(BUFFER_SIZE);
        let mut input = self.input.by_ref().take(BUFFER_SIZE as u64);
        let stop = match input.read_to_end(&mut part) {
            Ok(BUFFER_SIZE) => None,
            Ok(_) => Some(Stop::End),
            Err(_) => Some(Stop::Io),
        };
        let length = part.len();
        if length > 0 {
            if self.limit > 0 {
                self.find(&part);
            }
            self.offset += length as u64;
            self.waiting += length;
            self.parts.push_back(part);
        }
        if stop.is_some() {
            self.end = stop;
            self.segments.extend(self.segment.take());
        }
        stop.filter(|_| length == 0).map_or(Ok(()), Err)
    }

    /// Looks for magic numbers, which can start at any bit.
    fn find(&mut self, part: &[u8]) {
        let mut from = 0;
        for (at, &byte) in part.iter().enumerate() {
            self.hold = self.hold << 8 | u64::from(byte);
            let shifts = LAST_BYTES[(self.hold >> 8 & 0xff) as usize]
                & MIDDLE_BYTES[(self.hold >> 16 & 0xff) as usize];
            if shifts == 0 {
                continue;
            }
            for shift in (0..8).filter(|shift| shifts >> shift & 1 == 1) {
                let magic = self.hold >> shift & 0xffff_ffff_ffff;
                if magic != BLOCK_MAGIC && magic != END_MAGIC {
                    continue;
                }
                if let Some(mut segment) = self.segment.take() {
                    segment.data.extend_from_slice(&part[from..=at]);
                    self.segments.push_back(segment);
                }
                if magic == BLOCK_MAGIC {
                    from = at;
                    self.segment = Some(Segment {
                        start: (self.offset + at as u64 + 1) * 8 - shift,
                        skipped: 8 - shift as u32,
                        data: Vec::new(),
                    });
                }
            }
        }
        if let Some(segment) = &mut self.segment {
            segment.data.extend_from_slice(&part[from..]);
        }
    }

    /// The block at this position if a thread has read it.
    fn block(&mut self, position: u64, block_size: usize) -> Option<Ready> {
        if self.limit == 0 {
            return None;
        }
        while self.jobs.front().is_some_and(|job| job.0 < position) {
            self.jobs.pop_front();
        }
        loop {
            while self.jobs.len() < self.limit
                && let Some(segment) = self.segments.pop_front()
            {
                let start = segment.start;
                if start >= position && segment.data.len() >= SMALL_SIZE {
                    let task = parallel::run(move || segment.unpack(block_size));
                    self.jobs.push_back((start, block_size, Job::Running(task)));
                }
            }
            if self.jobs.len() >= self.limit || self.waiting >= AHEAD_SIZE || self.end.is_some() {
                break;
            }
            // The reader gets the error after the last part.
            let _ = self.load();
        }
        if self.jobs.front()?.0 != position {
            return None;
        }
        let job = self.jobs.pop_front()?;
        match job.2 {
            _ if job.1 != block_size => None,
            Job::Running(task) => task.wait(),
            Job::Done(ready) => ready,
        }
    }
}

impl<R: Read> Source for Ahead<R> {
    fn next(&mut self, buffer: &mut Vec<u8>) -> Step<()> {
        if self.parts.is_empty() {
            self.load()?;
        }
        *buffer = self.parts.pop_front().ok_or(Stop::End)?;
        self.waiting -= buffer.len();
        Ok(())
    }
}

/// The text of a block in the order of the transformation.
#[derive(Default)]
struct Block {
    /// The byte in the lowest 8 bits, above them the place of the next one.
    links: Vec<u32>,
    place: u32,
    left: usize,
    mask: Option<Mask>,
    /// The byte before and how often it came in a row.
    last: Option<u8>,
    run: u8,
    repeat: u8,
    crc: u32,
    expected: u32,
    /// The start of the text if a thread has unpacked it.
    ready: Vec<u8>,
    ready_at: usize,
}

impl Block {
    /// Reads a block from the checksum on.
    fn read<S: Source>(bits: &mut Bits<S>, block_size: usize) -> Step<Self> {
        let expected = bits.take(32)?;
        let randomised = bits.flag()?;
        let origin = bits.take(24)? as usize;
        if origin > block_size + 10 {
            return Err(Stop::Data);
        }
        let groups = bits.take(16)?;
        let mut bytes = Vec::with_capacity(256);
        for group in (0..16).filter(|i| groups >> (15 - i) & 1 == 1) {
            let used = bits.take(16)?;
            bytes.extend(
                (0..16u8)
                    .filter(|i| used >> (15 - i) & 1 == 1)
                    .map(|i| group * 16 + i),
            );
        }
        if bytes.is_empty() {
            return Err(Stop::Data);
        }
        let symbols = bytes.len() + 2;
        let trees = bits.take(3)? as usize;
        if !(2..=6).contains(&trees) {
            return Err(Stop::Data);
        }
        let selector_count = bits.take(15)? as usize;
        if selector_count == 0 {
            return Err(Stop::Data);
        }
        let mut order: Vec<usize> = (0..trees).collect();
        let mut selectors = Vec::with_capacity(selector_count);
        for _ in 0..selector_count {
            let mut at = 0;
            while bits.flag()? {
                at += 1;
                if at >= trees {
                    return Err(Stop::Data);
                }
            }
            order[..=at].rotate_right(1);
            selectors.push(order[0]);
        }
        let mut codes = Vec::with_capacity(trees);
        for _ in 0..trees {
            let mut length = bits.take(5)?;
            let mut lengths = Vec::with_capacity(symbols);
            for _ in 0..symbols {
                loop {
                    if !(1..=MAX_LENGTH as u32).contains(&length) {
                        return Err(Stop::Data);
                    }
                    if !bits.flag()? {
                        break;
                    }
                    length = if bits.flag()? { length - 1 } else { length + 1 };
                }
                lengths.push(length as u8);
            }
            codes.push(Codes::new(&lengths));
        }
        let mut links: Vec<u32> = Vec::new();
        let (mut run, mut weight) = (0usize, 1usize);
        'groups: for &selector in &selectors {
            for _ in 0..GROUP_SIZE {
                let symbol = codes[selector].read(bits)?;
                if symbol < 2 {
                    // The length of a run is a number in bijective base 2.
                    if weight >= 2 * 1024 * 1024 {
                        return Err(Stop::Data);
                    }
                    run += weight << symbol;
                    weight *= 2;
                    continue;
                }
                if run > 0 {
                    if links.len() + run > block_size {
                        return Err(Stop::Data);
                    }
                    links.resize(links.len() + run, u32::from(bytes[0]));
                    (run, weight) = (0, 1);
                }
                if symbol == symbols - 1 {
                    weight = 0;
                    break 'groups;
                }
                if links.len() >= block_size {
                    return Err(Stop::Data);
                }
                bytes[..symbol].rotate_right(1);
                links.push(u32::from(bytes[0]));
            }
        }
        if weight != 0 || origin >= links.len() {
            return Err(Stop::Data);
        }
        let mut starts = [0u32; 256];
        for link in &links {
            starts[*link as usize] += 1;
        }
        let mut sum = 0;
        for start in &mut starts {
            sum += std::mem::replace(start, sum);
        }
        for at in 0..links.len() {
            let start = &mut starts[(links[at] & 0xff) as usize];
            links[*start as usize] |= (at as u32) << 8;
            *start += 1;
        }
        Ok(Self {
            place: links[origin] >> 8,
            left: links.len(),
            links,
            mask: randomised.then(Mask::default),
            crc: u32::MAX,
            expected,
            ..Self::default()
        })
    }

    fn next(&mut self) -> Option<u8> {
        self.left = self.left.checked_sub(1)?;
        let link = self.links[self.place as usize];
        self.place = link >> 8;
        let mask = self.mask.as_mut().map_or(0, Mask::next);
        Some(link as u8 ^ mask)
    }

    /// Appends up to `limit` bytes. Returns true at the end of the block.
    fn write(&mut self, out: &mut Vec<u8>, limit: usize) -> Step<bool> {
        let ready = &self.ready[self.ready_at..];
        let length = ready.len().min(limit);
        out.extend_from_slice(&ready[..length]);
        self.ready_at += length;
        if self.ready_at < self.ready.len() {
            return Ok(false);
        }
        self.unpack(out, limit - length)
    }

    fn unpack(&mut self, out: &mut Vec<u8>, limit: usize) -> Step<bool> {
        let end = out.len() + limit;
        while out.len() < end {
            let byte = match (self.repeat, self.last) {
                (1.., Some(last)) => {
                    self.repeat -= 1;
                    last
                }
                _ => {
                    let Some(byte) = self.next() else {
                        return Ok(true);
                    };
                    self.run = if self.last == Some(byte) {
                        self.run + 1
                    } else {
                        1
                    };
                    self.last = Some(byte);
                    if self.run == 4 {
                        // Four equal bytes are followed by the number of
                        // repeats.
                        self.repeat = self.next().ok_or(Stop::Data)?;
                        self.run = 0;
                    }
                    byte
                }
            };
            self.crc = self.crc << 8 ^ CRC_TABLE[(self.crc >> 24) as usize ^ usize::from(byte)];
            out.push(byte);
        }
        Ok(self.left == 0 && self.repeat == 0)
    }
}

enum State {
    Header,
    BlockStart,
    Data,
    Done,
}

pub(crate) struct Bzip2Reader<R> {
    bits: Bits<Ahead<R>>,
    state: State,
    is_first: bool,
    block_size: usize,
    block: Block,
    crc: u32,
}

impl<R: Read> Bzip2Reader<R> {
    pub fn new(input: R) -> Self {
        // With one thread the reader does all the work.
        let threads = parallel::threads();
        Self::with_jobs(input, if threads > 1 { threads } else { 0 })
    }

    fn with_jobs(input: R, limit: usize) -> Self {
        let source = Ahead {
            input,
            parts: VecDeque::new(),
            waiting: 0,
            offset: 0,
            end: None,
            hold: 0,
            segment: None,
            segments: VecDeque::new(),
            jobs: VecDeque::new(),
            limit,
        };
        Self {
            bits: Bits::new(source, Vec::new()),
            state: State::Header,
            is_first: true,
            block_size: 0,
            block: Block::default(),
            crc: 0,
        }
    }

    fn header(&mut self) -> Step<State> {
        for expected in *b"BZh" {
            match self.bits.take(8) {
                Ok(byte) if byte == u32::from(expected) => {}
                // Other data after the last stream has no effect.
                Ok(_) | Err(Stop::End) if !self.is_first => return Ok(State::Done),
                Ok(_) => return Err(Stop::Magic),
                Err(stop) => return Err(stop),
            }
        }
        let level = self.bits.take(8)?;
        if !(0x31..=0x39).contains(&level) {
            return Err(Stop::Magic);
        }
        self.is_first = false;
        self.block_size = (level as usize - 0x30) * 100_000;
        self.crc = 0;
        Ok(State::BlockStart)
    }

    fn block_start(&mut self) -> Step<State> {
        let mut magic = 0;
        for shift in (0..48).step_by(8).rev() {
            magic = magic << 8 | u64::from(self.bits.take(8)?);
            if magic != BLOCK_MAGIC >> shift && magic != END_MAGIC >> shift {
                return Err(Stop::Data);
            }
        }
        if magic == END_MAGIC {
            let expected = self.bits.take(32)?;
            if expected != self.crc {
                return Err(Stop::Data);
            }
            self.bits.count -= self.bits.count % 8;
            return Ok(State::Header);
        }
        let position = self.bits.position();
        let ready = self.bits.source.block(position, self.block_size);
        let Some(ready) = ready else {
            self.block = Block::read(&mut self.bits, self.block_size)?;
            return Ok(State::Data);
        };
        if let Err(stop) = self.bits.skip(ready.length) {
            // A look ahead can end before the block does.
            let job = (position, self.block_size, Job::Done(Some(ready)));
            self.bits.source.jobs.push_front(job);
            return Err(stop);
        }
        self.block = ready.block;
        Ok(State::Data)
    }

    fn step(&mut self, out: &mut Vec<u8>, limit: usize) -> Step<()> {
        match self.state {
            State::Header => self.state = self.header()?,
            State::BlockStart => self.state = self.block_start()?,
            State::Data => {
                if self.block.write(out, limit)? {
                    let crc = !self.block.crc;
                    if crc != self.block.expected {
                        return Err(Stop::Data);
                    }
                    self.crc = self.crc.rotate_left(1) ^ crc;
                    self.state = State::BlockStart;
                }
            }
            State::Done => {}
        }
        Ok(())
    }

    /// If a block ends where the output is full, the library still reads on
    /// until it needs the next part of the file.
    fn look_ahead(&mut self) -> Step<()> {
        if !matches!(self.state, State::BlockStart) {
            return Ok(());
        }
        let bits = &mut self.bits;
        let (at, length, hold, count) = (bits.at, bits.length, bits.hold, bits.count);
        bits.length = at.next_multiple_of(PART_SIZE).min(length);
        bits.is_ahead = true;
        let result = self.block_start();
        let bits = &mut self.bits;
        bits.length = length;
        bits.is_ahead = false;
        match result {
            Ok(state) => self.state = state,
            Err(Stop::Wait) => (bits.at, bits.hold, bits.count) = (at, hold, count),
            Err(stop) => return Err(stop),
        }
        Ok(())
    }
}

impl<R: Read + Send> Unpack for Bzip2Reader<R> {
    fn read(&mut self, out: &mut Vec<u8>, limit: usize) -> Result<bool> {
        let start = out.len();
        let end = start + limit;
        let error = |stop| Error::new(format!("bzip2 error: read failed: {}", stop as i32));
        while out.len() < end && !matches!(self.state, State::Done) {
            self.step(out, end - out.len()).map_err(error)?;
            // A read of the library ends with the stream.
            if matches!(self.state, State::Header) && out.len() > start {
                break;
            }
        }
        self.look_ahead().map_err(error)?;
        Ok(!matches!(self.state, State::Done))
    }

    fn offset(&self) -> u64 {
        self.bits.offset
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Made by hand and checked with the bzip2 library.
    const RANDOMISED: &[u8] = &[
        0x42, 0x5a, 0x68, 0x36, 0x31, 0x41, 0x59, 0x26, 0x53, 0x59, 0x6e, 0x7b, 0x09, 0x00, 0x80,
        0x02, 0x91, 0x59, 0x00, 0x00, 0x10, 0x58, 0x00, 0xe0, 0x07, 0x06, 0x21, 0xa0, 0x00, 0x92,
        0x05, 0x2a, 0x40, 0x00, 0x05, 0x29, 0x44, 0x36, 0xa6, 0xd4, 0x1e, 0xc4, 0x5b, 0x11, 0x6a,
        0x03, 0x59, 0x21, 0xdd, 0x42, 0xcc, 0xea, 0x03, 0x58, 0xa2, 0x66, 0x54, 0x5d, 0x08, 0xb6,
        0x22, 0xec, 0x45, 0xf0, 0x45, 0xfa, 0xaa, 0xbe, 0xc5, 0x4b, 0x18, 0x0d, 0x04, 0x5e, 0x88,
        0xb3, 0x7c, 0x22, 0xc2, 0x85, 0xf8, 0xbb, 0x92, 0x29, 0xc2, 0x84, 0x83, 0x73, 0xd8, 0x48,
        0x00,
    ];

    fn generator(mut state: u32) -> impl FnMut(usize) -> usize {
        move |limit| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as usize % limit
        }
    }

    /// Gives a few bytes at a time like a pipe.
    struct Drip<'a, F>(&'a [u8], F);

    impl<F: FnMut(usize) -> usize> Read for Drip<'_, F> {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            let length = buffer.len().min((self.1)(9000) + 1);
            self.0.read(&mut buffer[..length])
        }
    }

    #[test]
    fn a_read_ends_with_the_stream() {
        let mut file = Vec::new();
        for text in [b"first", b"other"] {
            crate::bzip2_output::Bzip2Writer::new().write(text, true, &mut file);
        }
        let mut reader = Bzip2Reader::new(&file[..]);
        let mut out = Vec::new();
        assert!(reader.read(&mut out, 100).unwrap());
        assert_eq!(out, b"first");
        while reader.read(&mut out, 100).unwrap() {}
        assert_eq!(out, b"firstother");
    }

    /// Every read gives the same with and without other threads, also for
    /// damaged files.
    #[test]
    fn threads_change_nothing() {
        let mut random = generator(1);
        let mut file = Vec::new();
        for size in [0, 10, 3000, 40_000, 7, 20_000, 900, 5000] {
            let text: Vec<u8> = (0..size).map(|_| b'a' + random(9) as u8).collect();
            let mut writer = crate::bzip2_output::Bzip2Writer::new();
            writer.write(&text, true, &mut file);
            file.extend_from_slice(RANDOMISED);
        }
        // Many bytes from a small block, more than a thread unpacks.
        let mut writer = crate::bzip2_output::Bzip2Writer::new();
        let mut long = file.clone();
        writer.write(&vec![b'z'; READY_SIZE * 2], true, &mut long);
        let read = |data: &[u8], jobs, limit| {
            let input = Drip(data, generator(jobs as u32 + 1));
            let mut reader = Bzip2Reader::with_jobs(input, jobs);
            let (mut all, mut steps) = (Vec::new(), Vec::new());
            loop {
                let result = reader.read(&mut all, limit).map_err(|e| e.to_string());
                let is_last = result != Ok(true);
                steps.push((all.len(), reader.offset(), result));
                if is_last {
                    return (all, steps);
                }
            }
        };
        let (file, long, read) = (&file, &long, &read);
        std::thread::scope(|scope| {
            for part in 0..4 {
                scope.spawn(move || {
                    let mut random = generator(part as u32 + 2);
                    for round in (part..300).step_by(4) {
                        // The long file takes much more time.
                        let mut data = if round % 25 == 0 { long } else { file }.clone();
                        for _ in 0..round / 2 % 4 {
                            let at = random(data.len());
                            match random(4) {
                                0 => data[at] ^= 1 << random(8),
                                1 => data.truncate(at + 1),
                                2 => data.insert(at, 0),
                                _ => {
                                    let magic = BLOCK_MAGIC.to_be_bytes();
                                    data.splice(at..at, magic[2..].iter().copied());
                                }
                            }
                        }
                        let limit = [100_000, 5000, 1_000_000, 777][random(4)];
                        let expected = read(&data, 0, limit);
                        for jobs in [1, 3, 8] {
                            assert!(read(&data, jobs, limit) == expected, "{round} {jobs}");
                        }
                    }
                });
            }
        });
    }

    #[test]
    fn randomised_block() {
        let mut reader = Bzip2Reader::new(RANDOMISED);
        let mut out = Vec::new();
        while reader.read(&mut out, 100).unwrap() {}
        let expected = b"<node id=\"1\"/>\n".repeat(200);
        assert!(out == expected[..3000]);
    }
}
