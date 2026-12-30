// Ported from deflate.c, trees.c and adler32.c of zlib 1.3. This is an altered version.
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
//! Compression with the same output as zlib.
//!
//! The window has 32 KiB and the memory level is 8, the defaults of zlib.

const MIN_MATCH: usize = 3;
const MAX_MATCH: usize = 258;
const W_SIZE: usize = 1 << 15;
const W_MASK: usize = W_SIZE - 1;
const MIN_LOOKAHEAD: usize = MAX_MATCH + MIN_MATCH + 1;
const MAX_DIST: usize = W_SIZE - MIN_LOOKAHEAD;
const HASH_SIZE: usize = 1 << 15;
/// Matches of the minimal length are not used when they are further away than
/// this.
const TOO_FAR: usize = 4096;
/// The number of symbols that end a block.
const BLOCK_SYMBOLS: usize = (1 << 14) - 1;
const MAX_STORED: usize = 65535;

const MAX_BITS: usize = 15;
const LENGTH_CODES: usize = 29;
const LITERALS: usize = 256;
const L_CODES: usize = LITERALS + 1 + LENGTH_CODES;
const D_CODES: usize = 30;
const BL_CODES: usize = 19;
const HEAP_SIZE: usize = 2 * L_CODES + 1;
const END_BLOCK: usize = 256;
const REP_3_6: usize = 16;
const REPZ_3_10: usize = 17;
const REPZ_11_138: usize = 18;

const EXTRA_LBITS: [u8; LENGTH_CODES] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const EXTRA_DBITS: [u8; D_CODES] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];
const EXTRA_BLBITS: [u8; BL_CODES] = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 3, 7];
const BL_ORDER: [usize; BL_CODES] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

/// Code or frequency, then length or parent.
type Node = (u16, u16);

struct Tables {
    ltree: [Node; L_CODES + 2],
    dtree: [Node; D_CODES],
    /// The codes for the distances - 1. The second half is for large ones,
    /// divided by 128.
    dist_code: [u8; 512],
    length_code: [u8; MAX_MATCH - MIN_MATCH + 1],
    base_length: [u16; LENGTH_CODES],
    base_dist: [u16; D_CODES],
}

static TABLES: Tables = tables();

const fn reverse(code: u16, length: u16) -> u16 {
    if length == 0 {
        return 0;
    }
    code.reverse_bits() >> (16 - length)
}

const fn tables() -> Tables {
    let mut t = Tables {
        ltree: [(0, 0); L_CODES + 2],
        dtree: [(0, 5); D_CODES],
        dist_code: [0; 512],
        length_code: [0; MAX_MATCH - MIN_MATCH + 1],
        base_length: [0; LENGTH_CODES],
        base_dist: [0; D_CODES],
    };
    let mut length = 0;
    let mut code = 0;
    while code < LENGTH_CODES - 1 {
        t.base_length[code] = length as u16;
        let mut n = 0;
        while n < 1 << EXTRA_LBITS[code] {
            t.length_code[length] = code as u8;
            length += 1;
            n += 1;
        }
        code += 1;
    }
    // Length 258 has a code of its own.
    t.length_code[length - 1] = code as u8;
    let mut dist = 0;
    code = 0;
    while code < 16 {
        t.base_dist[code] = dist as u16;
        let mut n = 0;
        while n < 1 << EXTRA_DBITS[code] {
            t.dist_code[dist] = code as u8;
            dist += 1;
            n += 1;
        }
        code += 1;
    }
    dist >>= 7;
    while code < D_CODES {
        t.base_dist[code] = (dist << 7) as u16;
        let mut n = 0;
        while n < 1 << (EXTRA_DBITS[code] - 7) {
            t.dist_code[256 + dist] = code as u8;
            dist += 1;
            n += 1;
        }
        code += 1;
    }
    let mut n = 0;
    while n < L_CODES + 2 {
        let (first, start, bits) = match n {
            0..=143 => (0, 0x30, 8),
            144..=255 => (144, 0x190, 9),
            256..=279 => (256, 0, 7),
            _ => (280, 0xc0, 8),
        };
        t.ltree[n] = (reverse((start + n - first) as u16, bits), bits);
        n += 1;
    }
    n = 0;
    while n < D_CODES {
        t.dtree[n].0 = reverse(n as u16, 5);
        n += 1;
    }
    t
}

fn d_code(dist: usize) -> usize {
    let index = if dist < 256 { dist } else { 256 + (dist >> 7) };
    usize::from(TABLES.dist_code[index])
}

/// What all trees of one kind have in common.
struct Kind {
    static_tree: Option<&'static [Node]>,
    extra: &'static [u8],
    extra_base: usize,
    codes: usize,
    max_length: usize,
}

static L_KIND: Kind = Kind {
    static_tree: Some(&TABLES.ltree),
    extra: &EXTRA_LBITS,
    extra_base: LITERALS + 1,
    codes: L_CODES,
    max_length: MAX_BITS,
};
static D_KIND: Kind = Kind {
    static_tree: Some(&TABLES.dtree),
    extra: &EXTRA_DBITS,
    extra_base: 0,
    codes: D_CODES,
    max_length: MAX_BITS,
};
static BL_KIND: Kind = Kind {
    static_tree: None,
    extra: &EXTRA_BLBITS,
    extra_base: 0,
    codes: BL_CODES,
    max_length: 7,
};

/// Finds the best code for the frequencies in a tree. The arrays are the ones
/// of zlib, because the order of equal elements has an effect on the output.
struct Builder<'a> {
    tree: &'a mut [Node],
    heap: [usize; HEAP_SIZE],
    heap_len: usize,
    heap_max: usize,
    depth: [u8; HEAP_SIZE],
}

impl Builder<'_> {
    fn smaller(&self, n: usize, m: usize) -> bool {
        (self.tree[n].0, self.depth[n]) < (self.tree[m].0, self.depth[m])
            || (self.tree[n].0 == self.tree[m].0 && self.depth[n] == self.depth[m])
    }

    /// Restores the order of the heap by moving down the element at `k`.
    fn down(&mut self, mut k: usize) {
        let v = self.heap[k];
        let mut j = k * 2;
        while j <= self.heap_len {
            if j < self.heap_len && self.smaller(self.heap[j + 1], self.heap[j]) {
                j += 1;
            }
            if self.smaller(v, self.heap[j]) {
                break;
            }
            self.heap[k] = self.heap[j];
            k = j;
            j *= 2;
        }
        self.heap[k] = v;
    }

    /// Computes the best lengths, which may not be longer than the maximum.
    /// Changes the total lengths of the block.
    fn lengths(&mut self, kind: &Kind, max_code: usize, totals: &mut Totals) -> [u16; 16] {
        let mut count = [0u16; MAX_BITS + 1];
        self.tree[self.heap[self.heap_max]].1 = 0;
        let mut overflow = 0i32;
        for h in self.heap_max + 1..HEAP_SIZE {
            let n = self.heap[h];
            let mut bits = usize::from(self.tree[usize::from(self.tree[n].1)].1) + 1;
            if bits > kind.max_length {
                bits = kind.max_length;
                overflow += 1;
            }
            self.tree[n].1 = bits as u16;
            if n > max_code {
                continue;
            }
            count[bits] += 1;
            let extra = match n.checked_sub(kind.extra_base) {
                Some(at) => usize::from(kind.extra[at]),
                None => 0,
            };
            let frequency = i64::from(self.tree[n].0);
            totals.optimal += frequency * (bits + extra) as i64;
            if let Some(tree) = kind.static_tree {
                totals.fixed += frequency * (i64::from(tree[n].1) + extra as i64);
            }
        }
        if overflow == 0 {
            return count;
        }
        while overflow > 0 {
            let mut bits = kind.max_length - 1;
            while count[bits] == 0 {
                bits -= 1;
            }
            count[bits] -= 1;
            count[bits + 1] += 2;
            count[kind.max_length] -= 1;
            overflow -= 2;
        }
        let mut h = HEAP_SIZE;
        for bits in (1..=kind.max_length).rev() {
            let mut n = count[bits];
            while n != 0 {
                h -= 1;
                let m = self.heap[h];
                if m > max_code {
                    continue;
                }
                let longer = bits as i64 - i64::from(self.tree[m].1);
                totals.optimal += longer * i64::from(self.tree[m].0);
                self.tree[m].1 = bits as u16;
                n -= 1;
            }
        }
        count
    }
}

#[derive(Default)]
struct Totals {
    /// The bits of the block with its own trees.
    optimal: i64,
    /// The bits with the fixed trees.
    fixed: i64,
}

/// Replaces the frequencies by codes. Returns the largest code in use.
fn build_tree(tree: &mut [Node], kind: &Kind, totals: &mut Totals) -> usize {
    let mut b = Builder {
        tree,
        heap: [0; HEAP_SIZE],
        heap_len: 0,
        heap_max: HEAP_SIZE,
        depth: [0; HEAP_SIZE],
    };
    let mut max_code = None;
    for n in 0..kind.codes {
        if b.tree[n].0 == 0 {
            b.tree[n].1 = 0;
        } else {
            b.heap_len += 1;
            b.heap[b.heap_len] = n;
            max_code = Some(n);
        }
    }
    // There must be at least two codes.
    while b.heap_len < 2 {
        let node = match max_code {
            Some(code) if code >= 2 => 0,
            Some(code) => code + 1,
            None => 0,
        };
        if max_code.is_none_or(|code| code < 2) {
            max_code = Some(node);
        }
        b.heap_len += 1;
        b.heap[b.heap_len] = node;
        b.tree[node].0 = 1;
        totals.optimal -= 1;
        if let Some(tree) = kind.static_tree {
            totals.fixed -= i64::from(tree[node].1);
        }
    }
    let max_code = max_code.unwrap_or(0);
    for n in (1..=b.heap_len / 2).rev() {
        b.down(n);
    }
    let mut node = kind.codes;
    loop {
        let n = b.heap[1];
        b.heap[1] = b.heap[b.heap_len];
        b.heap_len -= 1;
        b.down(1);
        let m = b.heap[1];
        b.heap[b.heap_max - 1] = n;
        b.heap[b.heap_max - 2] = m;
        b.heap_max -= 2;
        b.tree[node].0 = b.tree[n].0.wrapping_add(b.tree[m].0);
        b.depth[node] = b.depth[n].max(b.depth[m]) + 1;
        b.tree[n].1 = node as u16;
        b.tree[m].1 = node as u16;
        b.heap[1] = node;
        node += 1;
        b.down(1);
        if b.heap_len < 2 {
            break;
        }
    }
    b.heap_max -= 1;
    b.heap[b.heap_max] = b.heap[1];
    let count = b.lengths(kind, max_code, totals);
    let mut next = [0u16; MAX_BITS + 1];
    let mut code = 0u16;
    for bits in 1..=MAX_BITS {
        code = code.wrapping_add(count[bits - 1]) << 1;
        next[bits] = code;
    }
    for node in &mut tree[..=max_code] {
        if node.1 != 0 {
            let next = &mut next[usize::from(node.1)];
            node.0 = reverse(*next, node.1);
            *next = next.wrapping_add(1);
        }
    }
    max_code
}

/// Calls the function with every symbol of the compressed form of the
/// lengths in a tree and with the number of repetitions that belongs to it.
fn scan_tree(tree: &[Node], mut symbol: impl FnMut(usize, usize)) {
    let mut at = 0;
    let mut previous = None;
    while at < tree.len() {
        let length = usize::from(tree[at].1);
        // After a change of the length one symbol is written as it is.
        let max = match (length, previous == Some(length)) {
            (0, _) => 138,
            (_, true) => 6,
            (_, false) => 7,
        };
        let same = tree[at..].iter().take(max);
        let count = same.take_while(|n| usize::from(n.1) == length).count();
        let min = if length != 0 && previous != Some(length) {
            4
        } else {
            3
        };
        if count < min {
            (0..count).for_each(|_| symbol(length, 0));
        } else if length != 0 {
            let mut count = count;
            if previous != Some(length) {
                symbol(length, 0);
                count -= 1;
            }
            symbol(REP_3_6, count - 3);
        } else if count <= 10 {
            symbol(REPZ_3_10, count - 3);
        } else {
            symbol(REPZ_11_138, count - 11);
        }
        at += count;
        previous = Some(length);
    }
}

/// Collects bits, the first one in the lowest place.
#[derive(Default)]
struct BitWriter {
    hold: u64,
    count: u32,
}

impl BitWriter {
    fn put(&mut self, out: &mut Vec<u8>, value: usize, length: u16) {
        self.hold |= (value as u64) << self.count;
        self.count += u32::from(length);
        while self.count >= 32 {
            out.extend_from_slice(&(self.hold as u32).to_le_bytes());
            self.hold >>= 32;
            self.count -= 32;
        }
    }

    fn code(&mut self, out: &mut Vec<u8>, node: Node) {
        self.put(out, usize::from(node.0), node.1);
    }

    /// Fills the last byte.
    fn align(&mut self, out: &mut Vec<u8>) {
        while self.count > 0 {
            out.push(self.hold as u8);
            self.hold >>= 8;
            self.count = self.count.saturating_sub(8);
        }
        self.hold = 0;
    }

    fn stored(&mut self, out: &mut Vec<u8>, data: &[u8], last: bool) {
        self.put(out, usize::from(last), 3);
        self.align(out);
        let length = data.len() as u16;
        out.extend_from_slice(&length.to_le_bytes());
        out.extend_from_slice(&(!length).to_le_bytes());
        out.extend_from_slice(data);
    }
}

/// How hard to look for matches.
struct Config {
    good_length: usize,
    max_lazy: usize,
    nice_length: usize,
    max_chain: usize,
    lazy: bool,
}

const fn config(level: u8) -> Config {
    let (good_length, max_lazy, nice_length, max_chain) = match level {
        1 => (4, 4, 8, 4),
        2 => (4, 5, 16, 8),
        3 => (4, 6, 32, 32),
        4 => (4, 4, 16, 16),
        5 => (8, 16, 32, 32),
        6 => (8, 16, 128, 128),
        7 => (8, 32, 128, 256),
        8 => (32, 128, 258, 1024),
        _ => (32, 258, 258, 4096),
    };
    Config {
        good_length,
        max_lazy,
        nice_length,
        max_chain,
        lazy: level > 3,
    }
}

/// Writes a deflate stream without a header.
pub(crate) struct Deflate {
    level: u8,
    config: Config,
    window: Vec<u8>,
    prev: Box<[u16; W_SIZE]>,
    head: Box<[u16; HASH_SIZE]>,
    /// The start of the block. Negative when it is no longer in the window.
    block_start: isize,
    start: usize,
    lookahead: usize,
    match_start: usize,
    match_length: usize,
    match_available: bool,
    /// The distance 0 and a literal, or the distance and the length - 3.
    symbols: Vec<(u16, u8)>,
    ltree: [Node; HEAP_SIZE],
    dtree: [Node; 2 * D_CODES + 1],
    bits: BitWriter,
}

impl Deflate {
    /// Level 0 only stores the data and needs all of it in one call.
    pub fn new(level: u8) -> Self {
        let mut deflate = Self {
            level,
            config: config(level),
            window: vec![0; 2 * W_SIZE],
            prev: Box::new([0; W_SIZE]),
            head: Box::new([0; HASH_SIZE]),
            block_start: 0,
            start: 0,
            lookahead: 0,
            match_start: 0,
            match_length: MIN_MATCH - 1,
            match_available: false,
            symbols: Vec::with_capacity(BLOCK_SYMBOLS),
            ltree: [(0, 0); HEAP_SIZE],
            dtree: [(0, 0); 2 * D_CODES + 1],
            bits: BitWriter::default(),
        };
        deflate.init_block();
        deflate
    }

    /// Compresses data. The end of it can stay in the window until the last
    /// call.
    pub fn write(&mut self, mut data: &[u8], last: bool, out: &mut Vec<u8>) {
        if self.level == 0 {
            self.store(data, last, out);
        } else if self.config.lazy {
            self.slow(&mut data, last, out);
        } else {
            self.fast(&mut data, last, out);
        }
        if last {
            self.bits.align(out);
        }
    }

    fn store(&mut self, data: &[u8], last: bool, out: &mut Vec<u8>) {
        let mut blocks = data.chunks(MAX_STORED).peekable();
        if blocks.peek().is_none() && last {
            self.bits.stored(out, &[], true);
        }
        while let Some(block) = blocks.next() {
            self.bits
                .stored(out, block, last && blocks.peek().is_none());
        }
    }

    fn fill_window(&mut self, data: &mut &[u8]) {
        while self.lookahead < MIN_LOOKAHEAD {
            if self.start >= W_SIZE + MAX_DIST {
                self.window.copy_within(W_SIZE.., 0);
                // Can get below zero, only the distance to it is used.
                self.match_start = self.match_start.wrapping_sub(W_SIZE);
                self.start -= W_SIZE;
                self.block_start -= W_SIZE as isize;
                for entry in self.head.iter_mut().chain(self.prev.iter_mut()) {
                    *entry = entry.saturating_sub(W_SIZE as u16);
                }
            }
            if data.is_empty() {
                break;
            }
            let end = self.start + self.lookahead;
            let count = data.len().min(self.window.len() - end);
            let (now, later) = data.split_at(count);
            self.window[end..end + count].copy_from_slice(now);
            *data = later;
            self.lookahead += count;
        }
    }

    /// Adds the string at the position to the hash table. Returns the previous
    /// one with the same hash.
    fn insert(&mut self, at: usize) -> usize {
        let text: [u8; MIN_MATCH] = self.window[at..].first_chunk().copied().unwrap_or_default();
        let [a, b, c] = text.map(usize::from);
        let hash = a << 10 ^ b << 5 ^ c;
        let head = &mut self.head[hash & (HASH_SIZE - 1)];
        let before = std::mem::replace(head, at as u16);
        self.prev[at & W_MASK] = before;
        usize::from(before)
    }

    /// Returns the length of the best match, or `best` when none is longer.
    fn longest_match(&mut self, mut candidate: usize, mut best: usize) -> usize {
        let mut chain = self.config.max_chain;
        if best >= self.config.good_length {
            chain >>= 2;
        }
        let nice = self.config.nice_length.min(self.lookahead);
        let limit = self.start.saturating_sub(MAX_DIST);
        let window = &self.window[..];
        let scan = &window[self.start..self.start + MAX_MATCH];
        let prev = &self.prev;
        // A longer match has the same bytes up to `best`, which is 2 to 257 here.
        // The last four of them are compared first.
        let four = |at: usize| {
            let bytes = window[at..].first_chunk().copied();
            u32::from_le_bytes(bytes.unwrap_or_default())
        };
        let end_of = |best: usize| match best {
            0..3 => (0, 0x00ff_ffff),
            _ => (best - 3, u32::MAX),
        };
        let (mut offset, mut mask) = end_of(best);
        let mut end = four(self.start + offset);
        loop {
            if (four(candidate + offset) ^ end) & mask == 0 {
                let length = common(&window[candidate..candidate + MAX_MATCH], scan);
                if length > best {
                    self.match_start = candidate;
                    best = length;
                    if length >= nice {
                        break;
                    }
                    (offset, mask) = end_of(best);
                    end = four(self.start + offset);
                }
            }
            candidate = usize::from(prev[candidate & W_MASK]);
            chain -= 1;
            if candidate <= limit || chain == 0 {
                break;
            }
        }
        best.min(self.lookahead)
    }

    fn fast(&mut self, data: &mut &[u8], last: bool, out: &mut Vec<u8>) {
        loop {
            if self.lookahead < MIN_LOOKAHEAD {
                self.fill_window(data);
                if self.lookahead < MIN_LOOKAHEAD && !last {
                    return;
                }
                if self.lookahead == 0 {
                    break;
                }
            }
            let mut before = 0;
            if self.lookahead >= MIN_MATCH {
                before = self.insert(self.start);
            }
            let mut length = 0;
            if before != 0 && self.start - before <= MAX_DIST {
                length = self.longest_match(before, MIN_MATCH - 1);
            }
            let full = if length >= MIN_MATCH {
                let full = self.tally_match(self.start - self.match_start, length);
                self.lookahead -= length;
                // Here `max_lazy` is the longest match of which all strings are
                // inserted.
                if length <= self.config.max_lazy && self.lookahead >= MIN_MATCH {
                    for at in self.start + 1..self.start + length {
                        self.insert(at);
                    }
                }
                self.start += length;
                full
            } else {
                self.lookahead -= 1;
                self.start += 1;
                self.tally_literal(self.start - 1)
            };
            if full {
                self.flush_block(false, out);
            }
        }
        self.flush_block(true, out);
    }

    fn slow(&mut self, data: &mut &[u8], last: bool, out: &mut Vec<u8>) {
        loop {
            if self.lookahead < MIN_LOOKAHEAD {
                self.fill_window(data);
                if self.lookahead < MIN_LOOKAHEAD && !last {
                    return;
                }
                if self.lookahead == 0 {
                    break;
                }
            }
            let mut before = 0;
            if self.lookahead >= MIN_MATCH {
                before = self.insert(self.start);
            }
            let previous_length = self.match_length;
            let previous_match = self.match_start;
            self.match_length = MIN_MATCH - 1;
            if before != 0
                && previous_length < self.config.max_lazy
                && self.start - before <= MAX_DIST
            {
                self.match_length = self.longest_match(before, previous_length);
                if self.match_length == MIN_MATCH
                    && self.start.wrapping_sub(self.match_start) > TOO_FAR
                {
                    self.match_length = MIN_MATCH - 1;
                }
            }
            if previous_length >= MIN_MATCH && self.match_length <= previous_length {
                let max_insert = self.start + self.lookahead - MIN_MATCH;
                let distance = (self.start - 1).wrapping_sub(previous_match);
                let full = self.tally_match(distance, previous_length);
                self.lookahead -= previous_length - 1;
                let end = self.start + previous_length - 1;
                for at in self.start + 1..end {
                    if at <= max_insert {
                        self.insert(at);
                    }
                }
                self.start = end;
                self.match_available = false;
                self.match_length = MIN_MATCH - 1;
                if full {
                    self.flush_block(false, out);
                }
            } else {
                if self.match_available && self.tally_literal(self.start - 1) {
                    self.flush_block(false, out);
                }
                self.match_available = true;
                self.start += 1;
                self.lookahead -= 1;
            }
        }
        if self.match_available {
            self.tally_literal(self.start - 1);
            self.match_available = false;
        }
        self.flush_block(true, out);
    }

    fn init_block(&mut self) {
        self.ltree = [(0, 0); HEAP_SIZE];
        self.dtree = [(0, 0); 2 * D_CODES + 1];
        self.ltree[END_BLOCK].0 = 1;
        self.symbols.clear();
    }

    /// Returns whether the block is full.
    fn tally_literal(&mut self, at: usize) -> bool {
        let literal = self.window[at];
        self.symbols.push((0, literal));
        self.ltree[usize::from(literal)].0 += 1;
        self.symbols.len() == BLOCK_SYMBOLS
    }

    fn tally_match(&mut self, distance: usize, length: usize) -> bool {
        let length = length - MIN_MATCH;
        self.symbols.push((distance as u16, length as u8));
        let code = usize::from(TABLES.length_code[length]);
        self.ltree[code + LITERALS + 1].0 += 1;
        self.dtree[d_code(distance - 1)].0 += 1;
        self.symbols.len() == BLOCK_SYMBOLS
    }

    fn flush_block(&mut self, last: bool, out: &mut Vec<u8>) {
        let start = self.block_start;
        let stored = (self.start as isize - start) as i64;
        self.block_start = self.start as isize;
        let mut totals = Totals::default();
        let l_max = build_tree(&mut self.ltree, &L_KIND, &mut totals);
        let d_max = build_tree(&mut self.dtree, &D_KIND, &mut totals);
        let mut bl_tree = [(0, 0); 2 * BL_CODES + 1];
        for tree in [&self.ltree[..=l_max], &self.dtree[..=d_max]] {
            scan_tree(tree, |symbol, _| bl_tree[symbol].0 += 1);
        }
        build_tree(&mut bl_tree, &BL_KIND, &mut totals);
        let bl_max = (3..BL_CODES).rev().find(|&i| bl_tree[BL_ORDER[i]].1 != 0);
        let bl_max = bl_max.unwrap_or(2);
        totals.optimal += 3 * (bl_max as i64 + 1) + 5 + 5 + 4;
        let fixed = (totals.fixed + 3 + 7) >> 3;
        let optimal = ((totals.optimal + 3 + 7) >> 3).min(fixed);
        let kind = usize::from(last);
        if stored + 4 <= optimal && start >= 0 {
            let data = &self.window[start as usize..self.start];
            self.bits.stored(out, data, last);
        } else if fixed == optimal {
            self.bits.put(out, (1 << 1) + kind, 3);
            compress_block(
                &mut self.bits,
                &self.symbols,
                &TABLES.ltree,
                &TABLES.dtree,
                out,
            );
        } else {
            self.bits.put(out, (2 << 1) + kind, 3);
            self.bits.put(out, l_max + 1 - 257, 5);
            self.bits.put(out, d_max, 5);
            self.bits.put(out, bl_max + 1 - 4, 4);
            for &symbol in &BL_ORDER[..=bl_max] {
                self.bits.put(out, usize::from(bl_tree[symbol].1), 3);
            }
            for tree in [&self.ltree[..=l_max], &self.dtree[..=d_max]] {
                scan_tree(tree, |symbol, repeat| {
                    self.bits.code(out, bl_tree[symbol]);
                    let extra = u16::from(EXTRA_BLBITS[symbol]);
                    self.bits.put(out, repeat, extra);
                });
            }
            compress_block(&mut self.bits, &self.symbols, &self.ltree, &self.dtree, out);
        }
        self.init_block();
    }
}

fn compress_block(
    bits: &mut BitWriter,
    symbols: &[(u16, u8)],
    ltree: &[Node],
    dtree: &[Node],
    out: &mut Vec<u8>,
) {
    for &(distance, value) in symbols {
        let value = usize::from(value);
        if distance == 0 {
            bits.code(out, ltree[value]);
            continue;
        }
        let code = usize::from(TABLES.length_code[value]);
        bits.code(out, ltree[code + LITERALS + 1]);
        let extra = u16::from(EXTRA_LBITS[code]);
        if extra != 0 {
            bits.put(out, value - usize::from(TABLES.base_length[code]), extra);
        }
        let distance = usize::from(distance) - 1;
        let code = d_code(distance);
        bits.code(out, dtree[code]);
        let extra = u16::from(EXTRA_DBITS[code]);
        bits.put(out, distance - usize::from(TABLES.base_dist[code]), extra);
    }
    bits.code(out, ltree[END_BLOCK]);
}

/// The number of equal bytes at the start.
fn common(a: &[u8], b: &[u8]) -> usize {
    let (a_words, _) = a.as_chunks::<8>();
    let (b_words, _) = b.as_chunks::<8>();
    let mut length = 0;
    for (a, b) in a_words.iter().zip(b_words) {
        let difference = u64::from_le_bytes(*a) ^ u64::from_le_bytes(*b);
        if difference != 0 {
            return length + difference.trailing_zeros() as usize / 8;
        }
        length += 8;
    }
    let rest = a[length..].iter().zip(&b[length..]);
    length + rest.take_while(|(a, b)| a == b).count()
}

pub(crate) fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    // The sums of up to 5552 bytes fit into 32 bits.
    for part in data.chunks(21 * 256) {
        let (squares, rest) = part.as_chunks::<256>();
        for square in squares {
            // For every column of 16 rows the sums fit into 16 bits.
            let (mut sums, mut weighted) = ([0u16; 16], [0u16; 16]);
            for row in square.as_chunks::<16>().0 {
                for ((sum, weighted), &byte) in sums.iter_mut().zip(&mut weighted).zip(row) {
                    *sum += u16::from(byte);
                    *weighted += *sum;
                }
            }
            b += 256 * a;
            for ((column, &sum), &weighted) in (0..).zip(&sums).zip(&weighted) {
                a += u32::from(sum);
                b += 16 * u32::from(weighted) - column * u32::from(sum);
            }
        }
        for &byte in rest {
            a += u32::from(byte);
            b += a;
        }
        a %= 65521;
        b %= 65521;
    }
    b << 16 | a
}

/// Returns data in the zlib format, like `compress2`.
pub(crate) fn zlib_compress(data: &[u8], level: u8) -> Vec<u8> {
    let mut out = vec![
        0x78,
        match level {
            0 | 1 => 0x01,
            2..=5 => 0x5e,
            6 => 0x9c,
            _ => 0xda,
        },
    ];
    Deflate::new(level).write(data, true, &mut out);
    out.extend_from_slice(&adler32(data).to_be_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crc::Crc32;
    use crate::gzip::zlib_uncompress;

    /// The sums are from zlib.
    #[test]
    fn sums_of_any_length() {
        let data: Vec<u8> = (0..20000u32).map(|i| (i * i % 251) as u8).collect();
        for (length, crc, adler) in [
            (0, 0, 1),
            (1, 0xd202_ef8d, 0x0001_0001),
            (15, 0x1378_757a, 0x1077_03f8),
            (16, 0xb5cc_dd34, 0x1550_04d9),
            (17, 0x8369_236a, 0x1a2e_04de),
            (100, 0xec9e_e3fe, 0x353b_2d45),
            (5553, 0x0e07_91d7, 0xa2f5_fd45),
            (20000, 0x8159_3cd8, 0x6f1f_05b5),
        ] {
            let mut sum = Crc32::default();
            let (start, end) = data[..length].split_at(length / 3);
            sum.update(start);
            sum.update(end);
            assert_eq!((sum.checksum(), adler32(&data[..length])), (crc, adler));
        }
        assert_eq!(adler32(&[255; 5552]), 0xf18f_9b8c);
    }

    /// The same data as in maint/zlib-checksums.py.
    fn sample(kind: usize, size: usize) -> Vec<u8> {
        let mut state = 1u32;
        let mut data = Vec::new();
        while data.len() < size {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12345);
            let n = state >> 16;
            let length = data.len();
            match kind {
                0 => data.push(n as u8),
                1 => data.push(b"node way relation "[n as usize % 18]),
                2 if length >= 777 && n % 256 < 250 => data.push(data[length - 777]),
                2 => data.push(n as u8),
                3 => data.extend_from_slice(format!("<nd ref=\"{}\"/>\n", n % 5000).as_bytes()),
                _ if length / 40000 % 2 == 0 => data.push(n as u8),
                _ => data.push(0),
            }
        }
        data.truncate(size);
        data
    }

    fn crc(data: &[u8]) -> u32 {
        let mut crc = Crc32::default();
        crc.update(data);
        crc.checksum()
    }

    #[test]
    fn same_output_as_zlib() {
        #[rustfmt::skip]
        let expected: [[u32; 10]; 5] = [
            [0xc7ef83ef, 0xe0d448b4, 0xd8e65bbe, 0xd8e65bbe, 0x2bcaabe8, 0x2bcaabe8, 0x0b9a6447, 0x88702c3f, 0x88702c3f, 0x88702c3f],
            [0x24277872, 0xc8511c27, 0x155048a9, 0xa7663ecf, 0xbb82fb6b, 0x06309642, 0xb0c05ec5, 0x82af85f9, 0x82af85f9, 0x82af85f9],
            [0xaf37fef8, 0x3921df4f, 0xf2b929e1, 0xa0e20431, 0x97fb8cdc, 0xcc5cc3f9, 0x6d7ee550, 0x0abecd87, 0x7b6e5ed2, 0x7b6e5ed2],
            [0x5cb8e0d5, 0xca70a287, 0x6182031e, 0x09ed2d21, 0x5064f236, 0xbdb752b4, 0x8682bb59, 0xf46a5b92, 0x3ff0f414, 0xe2bd45d5],
            [0x85070642, 0xd93c4ba9, 0x34c872fe, 0x34c872fe, 0xd940bbc0, 0xd940bbc0, 0xbac25768, 0xcc7f4ae3, 0xcc7f4ae3, 0xcc7f4ae3],
        ];
        for (kind, checks) in expected.iter().enumerate() {
            let data = sample(kind, 300_000);
            for (level, &check) in (0..).zip(checks) {
                let packed = zlib_compress(&data, level);
                assert_eq!(crc(&packed), check, "data {kind}, level {level}");
                assert!(zlib_uncompress(&packed, data.len()).unwrap() == data);
            }
        }
    }

    #[test]
    fn same_output_as_zlib_for_short_data() {
        let expected = [
            0x9bee6e70,
            0x173c850e,
            0x9bee6e70,
            0x72778970,
            0x9bee6e70u32,
        ];
        for (kind, check) in expected.into_iter().enumerate() {
            let data = sample(kind, 700);
            let mut crc = Crc32::default();
            for size in 0..=700 {
                for level in [1, 6, 9] {
                    let packed = zlib_compress(&data[..size], level);
                    crc.update(&packed);
                    assert!(zlib_uncompress(&packed, size).unwrap() == data[..size]);
                }
            }
            assert_eq!(crc.checksum(), check, "data {kind}");
        }
    }

    /// A match at the largest distance is found right before the window moves.
    #[test]
    fn largest_distance_when_the_window_moves() {
        let word: Vec<u8> = (1..=24).collect();
        for size in 65_500..65_540 {
            let mut data = vec![0; size];
            for at in [W_SIZE - 1, W_SIZE - 1 + MAX_DIST] {
                data[at..at + word.len()].copy_from_slice(&word);
            }
            for level in 1..=9 {
                let packed = zlib_compress(&data, level);
                let unpacked = zlib_uncompress(&packed, size);
                assert!(
                    unpacked.is_ok_and(|found| found == data),
                    "{size}, level {level}"
                );
            }
        }
    }

    #[test]
    fn parts_give_the_same_output() {
        let data = sample(3, 300_000);
        for size in [1, 1000, 70_000] {
            let mut out = Vec::new();
            let mut deflate = Deflate::new(6);
            for part in data.chunks(size) {
                deflate.write(part, false, &mut out);
            }
            deflate.write(&[], true, &mut out);
            assert!(out == zlib_compress(&data, 6)[2..2 + out.len()]);
        }
    }
}
