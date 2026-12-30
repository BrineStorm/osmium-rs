// Ported from compress.c, huffman.c and bzlib.c of bzip2 1.0.8.
// This is an altered version.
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
//! Compression with the same output as the bzip2 library.

use crate::bzip2::{BLOCK_MAGIC, CRC_TABLE, END_MAGIC, GROUP_SIZE};
use crate::bzip2_sort::sort_rotations;
use crate::parallel::{self, Task};
use std::collections::VecDeque;

/// The level that libosmium uses.
const LEVEL: u8 = 6;
const MAX_BLOCK: usize = LEVEL as usize * 100_000 - 19;
const MAX_TREES: usize = 6;
const MAX_CODE_LENGTH: u8 = 17;
const ITERATIONS: usize = 4;

/// Writes single bits. The first one is the highest in a byte.
#[derive(Default)]
struct BitWriter {
    hold: u64,
    count: u32,
}

impl BitWriter {
    /// Writes up to 32 bits.
    fn put(&mut self, out: &mut Vec<u8>, count: u32, value: u32) {
        self.hold = self.hold << count | u64::from(value);
        self.count += count;
        while self.count >= 8 {
            self.count -= 8;
            out.push((self.hold >> self.count) as u8);
        }
    }

    fn put_magic(&mut self, out: &mut Vec<u8>, magic: u64) {
        self.put(out, 24, (magic >> 24) as u32);
        self.put(out, 24, magic as u32 & 0xff_ffff);
    }
}

pub(crate) struct Bzip2Writer {
    bits: BitWriter,
    has_header: bool,
    /// The text after the first run length coding.
    block: Vec<u8>,
    last: Option<u8>,
    run: usize,
    block_crc: u32,
    crc: u32,
    /// The blocks that are not in the output yet, each with its last bits.
    tasks: VecDeque<Task<(Vec<u8>, BitWriter)>>,
}

impl Bzip2Writer {
    pub fn new() -> Self {
        Self {
            bits: BitWriter::default(),
            has_header: false,
            block: Vec::new(),
            last: None,
            run: 0,
            block_crc: u32::MAX,
            crc: 0,
            tasks: VecDeque::new(),
        }
    }

    /// Some blocks can be missing in the output until the last call.
    pub fn write(&mut self, data: &[u8], last: bool, out: &mut Vec<u8>) {
        for &byte in data {
            if self.last != Some(byte) || self.run == 255 {
                self.end_run();
                self.last = Some(byte);
            }
            self.run += 1;
            // A run that is still open belongs to the next block.
            if self.block.len() >= MAX_BLOCK {
                self.end_block(out);
            }
        }
        if last {
            self.end_run();
            self.end_block(out);
            while !self.tasks.is_empty() {
                self.finish_block(out);
            }
            self.header(out);
            self.bits.put_magic(out, END_MAGIC);
            self.bits.put(out, 32, self.crc);
            let missing = (8 - self.bits.count) % 8;
            self.bits.put(out, missing, 0);
        }
    }

    fn end_run(&mut self) {
        let Some(byte) = self.last.take() else {
            return;
        };
        for _ in 0..self.run {
            let at = (self.block_crc >> 24) as usize ^ usize::from(byte);
            self.block_crc = self.block_crc << 8 ^ CRC_TABLE[at];
        }
        self.block
            .extend(std::iter::repeat_n(byte, self.run.min(4)));
        if self.run >= 4 {
            self.block.push((self.run - 4) as u8);
        }
        self.run = 0;
    }

    fn header(&mut self, out: &mut Vec<u8>) {
        if !self.has_header {
            self.has_header = true;
            out.extend_from_slice(&[b'B', b'Z', b'h', b'0' + LEVEL]);
        }
    }

    /// Another thread compresses the block.
    fn end_block(&mut self, out: &mut Vec<u8>) {
        if self.block.is_empty() {
            return;
        }
        self.header(out);
        let crc = !std::mem::replace(&mut self.block_crc, u32::MAX);
        self.crc = self.crc.rotate_left(1) ^ crc;
        let block = std::mem::take(&mut self.block);
        self.tasks.push_back(parallel::run(move || {
            let (mut bits, mut out) = (BitWriter::default(), Vec::new());
            bits.put_block(&mut out, &block, crc);
            (out, bits)
        }));
        while self.tasks.len() > parallel::threads() {
            self.finish_block(out);
        }
    }

    /// Appends the first block that is not there yet.
    fn finish_block(&mut self, out: &mut Vec<u8>) {
        if let Some(task) = self.tasks.pop_front() {
            let (block, rest) = task.wait();
            for byte in block {
                self.bits.put(out, 8, byte.into());
            }
            let value = rest.hold & ((1 << rest.count) - 1);
            self.bits.put(out, rest.count, value as u32);
        }
    }
}

impl BitWriter {
    fn put_block(&mut self, out: &mut Vec<u8>, block: &[u8], crc: u32) {
        let order = sort_rotations(block);
        let origin = order.iter().position(|&start| start == 0).unwrap_or(0);
        self.put_magic(out, BLOCK_MAGIC);
        self.put(out, 32, crc);
        self.put(out, 1, 0);
        self.put(out, 24, origin as u32);

        let mut used = [false; 256];
        for &byte in block {
            used[usize::from(byte)] = true;
        }
        let groups = used.chunks(16);
        for group in groups.clone() {
            self.put(out, 1, group.contains(&true).into());
        }
        for group in groups.filter(|group| group.contains(&true)) {
            for &is_used in group {
                self.put(out, 1, is_used.into());
            }
        }
        let (symbols, frequencies) = move_to_front(block, &order, &used);
        self.send(&symbols, &frequencies, out);
    }

    /// Writes the symbols with the best of several trees for every group.
    fn send(&mut self, symbols: &[u16], frequencies: &[u32], out: &mut Vec<u8>) {
        let mut trees = first_trees(symbols.len(), frequencies);
        let mut selectors = Vec::new();
        for _ in 0..ITERATIONS {
            let mut counts = vec![vec![0u32; frequencies.len()]; trees.len()];
            // The lengths of a symbol in all trees are next to each other.
            let mut lengths = vec![[u16::MAX / GROUP_SIZE as u16; 8]; frequencies.len()];
            for (at, tree) in trees.iter().enumerate() {
                for (lengths, &length) in lengths.iter_mut().zip(tree) {
                    lengths[at] = length.into();
                }
            }
            selectors.clear();
            for group in symbols.chunks(GROUP_SIZE) {
                let mut costs = [0u16; 8];
                for &symbol in group {
                    for (cost, length) in costs.iter_mut().zip(&lengths[usize::from(symbol)]) {
                        *cost += length;
                    }
                }
                let mut best = 0;
                for at in 1..trees.len() {
                    if costs[at] < costs[best] {
                        best = at;
                    }
                }
                selectors.push(best);
                let counts = &mut counts[best];
                for &symbol in group {
                    counts[usize::from(symbol)] += 1;
                }
            }
            for (tree, counts) in trees.iter_mut().zip(&counts) {
                *tree = code_lengths(counts);
            }
        }

        self.put(out, 3, trees.len() as u32);
        self.put(out, 15, selectors.len() as u32);
        let mut order: Vec<usize> = (0..trees.len()).collect();
        for selector in &selectors {
            let at = order.iter().position(|tree| tree == selector).unwrap_or(0);
            order[..=at].rotate_right(1);
            self.put(out, at as u32 + 1, (1 << (at + 1)) - 2);
        }
        for tree in &trees {
            let mut current = tree[0];
            self.put(out, 5, current.into());
            for &length in tree {
                while current != length {
                    let is_less = length < current;
                    self.put(out, 2, 2 | u32::from(is_less));
                    current = if is_less { current - 1 } else { current + 1 };
                }
                self.put(out, 1, 0);
            }
        }
        let codes: Vec<Vec<u32>> = trees.iter().map(|tree| assign_codes(tree)).collect();
        for (group, &selector) in symbols.chunks(GROUP_SIZE).zip(&selectors) {
            for &symbol in group {
                let symbol = usize::from(symbol);
                let length = trees[selector][symbol];
                self.put(out, length.into(), codes[selector][symbol]);
            }
        }
    }
}

/// Codes the last column of the sorted rotations. Every byte is replaced by its
/// place in a list, where it then moves to the front. Runs of the first place
/// are replaced by numbers. Also returns how often every symbol occurs.
fn move_to_front(block: &[u8], order: &[u32], used: &[bool; 256]) -> (Vec<u16>, Vec<u32>) {
    fn end_run(symbols: &mut Vec<u16>, run: &mut usize) {
        // The length of a run is a number in bijective base 2.
        while *run > 0 {
            *run -= 1;
            symbols.push((*run & 1) as u16);
            *run /= 2;
        }
    }
    let mut list: Vec<u8> = (0..=255).filter(|&b| used[usize::from(b)]).collect();
    let end = list.len() + 1;
    let mut symbols = Vec::with_capacity(block.len() + 1);
    let mut run = 0;
    for &start in order {
        let before = (start as usize).checked_sub(1).unwrap_or(block.len() - 1);
        let byte = block[before];
        if list[0] == byte {
            run += 1;
            continue;
        }
        end_run(&mut symbols, &mut run);
        // Every byte moves on by one place until the wanted one is found.
        let mut moved = byte;
        for (at, place) in list.iter_mut().enumerate() {
            std::mem::swap(place, &mut moved);
            if moved == byte {
                symbols.push(at as u16 + 1);
                break;
            }
        }
    }
    end_run(&mut symbols, &mut run);
    symbols.push(end as u16);
    let mut frequencies = vec![0; end + 1];
    for &symbol in &symbols {
        frequencies[usize::from(symbol)] += 1;
    }
    (symbols, frequencies)
}

/// Trees that each prefer a range of the symbols.
fn first_trees(symbols: usize, frequencies: &[u32]) -> Vec<Vec<u8>> {
    let count = match symbols {
        0..200 => 2,
        200..600 => 3,
        600..1200 => 4,
        1200..2400 => 5,
        _ => MAX_TREES,
    };
    let mut trees = vec![vec![15; frequencies.len()]; count];
    let mut left = symbols;
    let mut start = 0;
    for part in (1..=count).rev() {
        let wanted = left / part;
        let (mut end, mut sum) = (start, 0);
        while sum < wanted && end < frequencies.len() {
            sum += frequencies[end] as usize;
            end += 1;
        }
        if end > start + 1 && part != count && part != 1 && (count - part) % 2 == 1 {
            end -= 1;
            sum -= frequencies[end] as usize;
        }
        trees[part - 1][start..end].fill(0);
        start = end;
        left -= sum;
    }
    trees
}

/// A heap that returns nodes of equal weight in the order of the bzip2 library.
/// The first place is a node that is lighter than all others.
struct Heap {
    nodes: Vec<usize>,
}

impl Heap {
    fn push(&mut self, node: usize, weights: &[u32]) {
        let mut at = self.nodes.len();
        self.nodes.push(node);
        while weights[node] < weights[self.nodes[at >> 1]] {
            self.nodes[at] = self.nodes[at >> 1];
            at >>= 1;
        }
        self.nodes[at] = node;
    }

    /// There must be a node besides the first place.
    fn pop(&mut self, weights: &[u32]) -> usize {
        let top = self.nodes.swap_remove(1);
        let Some(&node) = self.nodes.get(1) else {
            return top;
        };
        let mut at = 1;
        loop {
            let mut next = at << 1;
            if next >= self.nodes.len() {
                break;
            }
            if next + 1 < self.nodes.len()
                && weights[self.nodes[next + 1]] < weights[self.nodes[next]]
            {
                next += 1;
            }
            if weights[node] < weights[self.nodes[next]] {
                break;
            }
            self.nodes[at] = self.nodes[next];
            at = next;
        }
        self.nodes[at] = node;
        top
    }
}

/// The weight is in the upper 24 bits, below it the depth of the tree.
fn add_weights(a: u32, b: u32) -> u32 {
    ((a & !0xff) + (b & !0xff)) | (1 + (a & 0xff).max(b & 0xff))
}

fn code_lengths(frequencies: &[u32]) -> Vec<u8> {
    let count = frequencies.len();
    let mut leaves: Vec<u32> = frequencies.iter().map(|&f| f.max(1) << 8).collect();
    loop {
        let mut weights = vec![0];
        weights.extend_from_slice(&leaves);
        let mut parents = vec![0; 2 * count];
        let mut heap = Heap { nodes: vec![0] };
        for node in 1..=count {
            heap.push(node, &weights);
        }
        while heap.nodes.len() > 2 {
            let (a, b) = (heap.pop(&weights), heap.pop(&weights));
            let node = weights.len();
            parents[a] = node;
            parents[b] = node;
            weights.push(add_weights(weights[a], weights[b]));
            heap.push(node, &weights);
        }
        let mut depths = vec![0u8; weights.len()];
        for node in (1..weights.len() - 1).rev() {
            depths[node] = depths[parents[node]].saturating_add(1);
        }
        let lengths = &depths[1..=count];
        if lengths.iter().all(|&length| length <= MAX_CODE_LENGTH) {
            return lengths.to_vec();
        }
        for leaf in &mut leaves {
            *leaf = (1 + (*leaf >> 8) / 2) << 8;
        }
    }
}

fn assign_codes(lengths: &[u8]) -> Vec<u32> {
    let mut codes = vec![0; lengths.len()];
    let mut next = 0;
    for length in 1..=MAX_CODE_LENGTH {
        for (code, _) in codes.iter_mut().zip(lengths).filter(|c| *c.1 == length) {
            *code = next;
            next += 1;
        }
        next <<= 1;
    }
    codes
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bzip2::Bzip2Reader;
    use crate::crc::Crc32;
    use crate::gzip::Unpack;

    fn compress(data: &[u8], part: usize) -> Vec<u8> {
        let mut writer = Bzip2Writer::new();
        let mut out = Vec::new();
        for part in data.chunks(part) {
            writer.write(part, false, &mut out);
        }
        writer.write(b"", true, &mut out);
        out
    }

    /// The same data as in maint/bzip2-checksums.py.
    fn sample(kind: u32, size: usize) -> Vec<u8> {
        if kind == 5 {
            // Rotations that are equal.
            return sample(2, size / 2).repeat(2);
        }
        let mut state = 1u32;
        let mut random = move || {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12345);
            state >> 16
        };
        let mut data = Vec::new();
        while data.len() < size {
            let n = random();
            match kind {
                0 => data.push(n as u8),
                1 => data.push(b"node way relation "[n as usize % 18]),
                2 => data.extend_from_slice(format!("<nd ref=\"{}\"/>\n", n % 5000).as_bytes()),
                3 => data.extend(std::iter::repeat_n(
                    b'a' + (n % 3) as u8,
                    n as usize / 3 % 700,
                )),
                _ => data.extend_from_slice(b"n1 v1 x1 y2\n"),
            }
        }
        data.truncate(size);
        data
    }

    /// A text of several blocks, written in one part and in many.
    #[test]
    fn parts_change_nothing() {
        let mut data = sample(2, 2_000_000);
        data.extend(sample(3, 900_000));
        let expected = compress(&data, 50_000);
        assert!(compress(&data, data.len()) == expected);
        let mut reader = Bzip2Reader::new(&expected[..]);
        let mut unpacked = Vec::new();
        while reader.read(&mut unpacked, 1 << 20).unwrap() {}
        assert!(unpacked == data);
    }

    #[test]
    fn same_as_bzip2() {
        assert_eq!(compress(b"", 1), b"BZh6\x17\x72\x45\x38\x50\x90\0\0\0\0");
        for (kind, expected) in EXPECTED.into_iter().enumerate() {
            let mut checksums = Vec::new();
            let mut crc = Crc32::default();
            for size in 0..400 {
                crc.update(&compress(&sample(kind as u32, size), 7));
            }
            checksums.push(crc.checksum());
            for size in [5000, 130_000, 700_000] {
                let data = sample(kind as u32, size);
                let packed = compress(&data, 100_000);
                let mut crc = Crc32::default();
                crc.update(&packed);
                checksums.push(crc.checksum());
                let mut reader = Bzip2Reader::new(&packed[..]);
                let mut unpacked = Vec::new();
                while reader.read(&mut unpacked, 1 << 20).unwrap() {}
                assert!(unpacked == data, "kind {kind} with {size} bytes");
            }
            assert_eq!(checksums, expected, "kind {kind}");
        }
    }

    const EXPECTED: [[u32; 4]; 6] = [
        [0x4525_bb53, 0xf38f_bc3a, 0xd7be_483a, 0xa4ae_cf8c],
        [0x8c3e_f92d, 0xf39b_5ab6, 0xb456_5987, 0x365e_9e51],
        [0xc2f4_9725, 0xa46f_7415, 0x44e1_38f3, 0x5730_e0e6],
        [0x03cc_d12a, 0x289c_a8f8, 0x0eba_ff1a, 0x33b9_9387],
        [0xe1f7_6cbb, 0x5c1e_06cb, 0xa434_dcb2, 0x285f_50a8],
        [0x409b_d36b, 0x176f_5547, 0xa5cf_2a2f, 0xc9cb_4789],
    ];
}
