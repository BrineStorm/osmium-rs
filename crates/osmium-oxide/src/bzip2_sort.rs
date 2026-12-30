// Ported from blocksort.c of bzip2 1.0.8.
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
//! Sorting for the writer of bzip2 files. The order of equal rotations is
//! visible in the output, so the steps are those of the bzip2 library.

/// Blocks of at least this size are first sorted with the main algorithm.
const MIN_MAIN_SORT: usize = 10000;
/// How much work the main algorithm may do for every byte.
const WORK: i32 = 9;
/// How far the main algorithm looks past the end of the block.
const OVERSHOOT: usize = 34;
const RADIX_DEPTH: usize = 2;
const MAX_QUICKSORT_DEPTH: usize = 14;
const DONE: u32 = 1 << 21;

/// Returns the starts of the rotations of the block in their order.
pub(crate) fn sort_rotations(block: &[u8]) -> Vec<u32> {
    if block.len() >= MIN_MAIN_SORT
        && let Some(order) = MainSort::new(block).run()
    {
        return order;
    }
    sort_by_doubling(block)
}

/// Sorts by the first two bytes, then sorts the buckets of every first byte and
/// derives the order of other buckets from them. The byte with the fewest
/// rotations comes first.
struct MainSort {
    count: usize,
    /// The block, followed by a copy of its start.
    block: Vec<u8>,
    /// Ranks of rotations with the same first byte, as far as they are known.
    ranks: Vec<u16>,
    order: Vec<u32>,
    budget: i32,
}

impl MainSort {
    fn new(block: &[u8]) -> Self {
        let count = block.len();
        let mut extended = block.to_vec();
        extended.extend_from_slice(&block[..OVERSHOOT]);
        Self {
            count,
            block: extended,
            ranks: vec![0; count + OVERSHOOT],
            order: vec![0; count],
            budget: count as i32 * WORK,
        }
    }

    /// Returns `None` when it is too much work.
    fn run(mut self) -> Option<Vec<u32>> {
        let mut table = self.radix_sort();
        let place = |entry: u32| (entry & !DONE) as usize;
        let mut is_done = [false; 256];
        for (number, first) in running_order(&table).into_iter().enumerate() {
            for second in (0..256).filter(|&second| second != first) {
                let bucket = first << 8 | second;
                if table[bucket] & DONE == 0 {
                    let (low, high) = (place(table[bucket]), place(table[bucket + 1]));
                    if high > low + 1 {
                        self.quicksort(low as isize, high as isize - 1);
                        if self.budget < 0 {
                            return None;
                        }
                    }
                }
                table[bucket] |= DONE;
            }

            // The rotations that start one byte before the sorted ones.
            let mut starts: Vec<usize> = Vec::with_capacity(256);
            let mut ends: Vec<usize> = Vec::with_capacity(256);
            for other in 0..256 {
                starts.push(place(table[other << 8 | first]));
                ends.push(place(table[(other << 8 | first) + 1]));
            }
            let (low, high) = (place(table[first << 8]), place(table[(first + 1) << 8]));
            let mut at = low;
            while at < starts[first] {
                let before = self.before(at);
                let byte = usize::from(self.block[before]);
                if !is_done[byte] {
                    self.order[starts[byte]] = before as u32;
                    starts[byte] += 1;
                }
                at += 1;
            }
            let mut at = high;
            while at > ends[first] {
                at -= 1;
                let before = self.before(at);
                let byte = usize::from(self.block[before]);
                if !is_done[byte] {
                    ends[byte] -= 1;
                    self.order[ends[byte]] = before as u32;
                }
            }
            for other in 0..256 {
                table[other << 8 | first] |= DONE;
            }
            is_done[first] = true;
            if number < 255 {
                self.rank(low, high);
            }
        }
        Some(self.order)
    }

    fn before(&self, at: usize) -> usize {
        let start = self.order[at] as usize;
        start.checked_sub(1).unwrap_or(self.count - 1)
    }

    fn rank(&mut self, low: usize, high: usize) {
        let mut shift = 0;
        while (high - low) >> shift > 65534 {
            shift += 1;
        }
        for at in (low..high).rev() {
            let start = self.order[at] as usize;
            let rank = ((at - low) >> shift) as u16;
            self.ranks[start] = rank;
            if start < OVERSHOOT {
                self.ranks[start + self.count] = rank;
            }
        }
    }

    /// Returns where the buckets for two bytes start.
    fn radix_sort(&mut self) -> Vec<u32> {
        let mut table = vec![0u32; 65537];
        let pair =
            |block: &[u8], at: usize| usize::from(block[at]) << 8 | usize::from(block[at + 1]);
        for at in 0..self.count {
            table[pair(&self.block, at)] += 1;
        }
        for at in 1..table.len() {
            table[at] += table[at - 1];
        }
        for at in (0..self.count).rev() {
            let end = &mut table[pair(&self.block, at)];
            *end -= 1;
            self.order[*end as usize] = at as u32;
        }
        table
    }

    fn eight_bytes(&self, at: usize) -> u64 {
        let mut bytes = [0; 8];
        bytes.copy_from_slice(&self.block[at..at + 8]);
        u64::from_be_bytes(bytes)
    }

    /// Whether the first rotation comes after the second one.
    fn is_greater(&mut self, mut a: usize, mut b: usize) -> bool {
        let (x, y) = (self.eight_bytes(a), self.eight_bytes(b));
        if x != y {
            return x > y;
        }
        // Four of these bytes are known to be equal.
        let (x, y) = (self.eight_bytes(a + 4), self.eight_bytes(b + 4));
        if x != y {
            return x > y;
        }
        a += 12;
        b += 12;
        for _ in 0..self.count / 8 + 2 {
            let (blocks, ranks) = (&self.block, &self.ranks);
            let first = blocks[a..a + 8].iter().zip(&ranks[a..a + 8]);
            let second = blocks[b..b + 8].iter().zip(&ranks[b..b + 8]);
            if let Some((x, y)) = first.zip(second).find(|(x, y)| x != y) {
                return x > y;
            }
            a += 8;
            b += 8;
            if a >= self.count {
                a -= self.count;
            }
            if b >= self.count {
                b -= self.count;
            }
            self.budget -= 1;
        }
        false
    }

    fn shell_sort(&mut self, low: isize, high: isize, depth: usize) {
        const STEPS: [isize; 14] = [
            1, 4, 13, 40, 121, 364, 1093, 3280, 9841, 29524, 88573, 265_720, 797_161, 2_391_484,
        ];
        let size = high - low + 1;
        if size < 2 {
            return;
        }
        for &step in STEPS.iter().rev().skip_while(|&&step| step >= size) {
            for (number, start) in (low + step..=high).enumerate() {
                let moved = self.order[start as usize];
                let mut at = start;
                while self.is_greater(
                    self.order[(at - step) as usize] as usize + depth,
                    moved as usize + depth,
                ) {
                    self.order[at as usize] = self.order[(at - step) as usize];
                    at -= step;
                    if at < low + step {
                        break;
                    }
                }
                self.order[at as usize] = moved;
                if number % 3 == 2 && self.budget < 0 {
                    return;
                }
            }
        }
    }

    /// The byte by which the rotation at a place is sorted.
    fn key(&self, at: isize, depth: usize) -> u8 {
        self.block[self.order[at as usize] as usize + depth]
    }

    fn swap(&mut self, a: isize, b: isize) {
        self.order.swap(a as usize, b as usize);
    }

    /// Sorts the places from `low` to `high`.
    fn quicksort(&mut self, low: isize, high: isize) {
        let mut stack = vec![(low, high, RADIX_DEPTH)];
        while let Some((low, high, depth)) = stack.pop() {
            if high - low < 20 || depth > MAX_QUICKSORT_DEPTH {
                self.shell_sort(low, high, depth);
                if self.budget < 0 {
                    return;
                }
                continue;
            }
            let mut keys = [low, high, (low + high) >> 1].map(|at| self.key(at, depth));
            keys.sort_unstable();
            let middle = keys[1];
            // The places before `equal_low` and after `equal_high` are equal to
            // the middle.
            let (mut left, mut equal_low) = (low, low);
            let (mut right, mut equal_high) = (high, high);
            loop {
                while left <= right && self.key(left, depth) <= middle {
                    if self.key(left, depth) == middle {
                        self.swap(left, equal_low);
                        equal_low += 1;
                    }
                    left += 1;
                }
                while left <= right && self.key(right, depth) >= middle {
                    if self.key(right, depth) == middle {
                        self.swap(right, equal_high);
                        equal_high -= 1;
                    }
                    right -= 1;
                }
                if left > right {
                    break;
                }
                self.swap(left, right);
                left += 1;
                right -= 1;
            }
            if equal_high < equal_low {
                stack.push((low, high, depth + 1));
                continue;
            }
            let size = (equal_low - low).min(left - equal_low);
            for at in 0..size {
                self.swap(low + at, left - size + at);
            }
            let size = (high - equal_high).min(equal_high - right);
            for at in 0..size {
                self.swap(left + at, high - size + 1 + at);
            }
            let less = low + left - equal_low - 1;
            let greater = high - (equal_high - right) + 1;
            let mut parts = [
                (low, less, depth),
                (greater, high, depth),
                (less + 1, greater - 1, depth + 1),
            ];
            let size = |part: (isize, isize, usize)| part.1 - part.0;
            for (a, b) in [(0, 1), (1, 2), (0, 1)] {
                if size(parts[a]) < size(parts[b]) {
                    parts.swap(a, b);
                }
            }
            stack.extend(parts);
        }
    }
}

/// All values of the first byte, the ones with the fewest rotations first.
fn running_order(table: &[u32]) -> Vec<usize> {
    let size = |byte: usize| table[(byte + 1) << 8] - table[byte << 8];
    let mut order: Vec<usize> = (0..256).collect();
    for step in [121, 40, 13, 4, 1] {
        for start in step..256 {
            let moved = order[start];
            let mut at = start;
            while size(order[at - step]) > size(moved) {
                order[at] = order[at - step];
                at -= step;
                if at < step {
                    break;
                }
            }
            order[at] = moved;
        }
    }
    order
}

/// Sorts the rotations of the block by doubling the length that is compared.
/// This is the method for small and for repetitive blocks.
fn sort_by_doubling(block: &[u8]) -> Vec<u32> {
    let count = block.len();
    let mut starts = [0usize; 257];
    for &byte in block {
        starts[usize::from(byte) + 1] += 1;
    }
    for at in 1..257 {
        starts[at] += starts[at - 1];
    }
    // Whether a bucket of equal rotations begins at a place.
    let mut is_start = vec![false; count];
    for &start in starts.iter().filter(|&&start| start < count) {
        is_start[start] = true;
    }
    let mut order = vec![0u32; count];
    let mut ends: Vec<usize> = starts[1..].to_vec();
    for (at, &byte) in block.iter().enumerate() {
        let end = &mut ends[usize::from(byte)];
        *end -= 1;
        order[*end] = at as u32;
    }
    let mut classes = vec![0u32; count];
    // Buckets with more than one rotation as pairs of start and end.
    let mut open: Vec<(usize, usize)> = buckets(&is_start, 0, count).collect();
    let mut depth = 1;
    loop {
        let mut start = 0;
        for (at, &rotation) in order.iter().enumerate() {
            if is_start[at] {
                start = at;
            }
            let rotation = rotation as usize;
            let before = match rotation.checked_sub(depth) {
                Some(before) => before,
                None => rotation + count - depth,
            };
            classes[before] = start as u32;
        }
        let mut next = Vec::new();
        for &(low, high) in &open {
            let bucket = &mut order[low..high];
            sort_bucket(bucket, &classes);
            let mut last = None;
            for (at, &rotation) in bucket.iter().enumerate() {
                let class = classes[rotation as usize];
                if last != Some(class) {
                    is_start[low + at] = true;
                    last = Some(class);
                }
            }
            next.extend(buckets(&is_start, low, high));
        }
        depth *= 2;
        if depth > count || open.is_empty() {
            return order;
        }
        open = next;
    }
}

/// The buckets with more than one rotation in a range.
fn buckets(is_start: &[bool], low: usize, high: usize) -> impl Iterator<Item = (usize, usize)> {
    let mut at = low;
    std::iter::from_fn(move || {
        while at < high {
            let start = at;
            at += 1;
            while at < high && !is_start[at] {
                at += 1;
            }
            if at - start > 1 {
                return Some((start, at));
            }
        }
        None
    })
}

fn insertion_sort(order: &mut [u32], classes: &[u32]) {
    let class = |rotation: u32| classes[rotation as usize];
    for step in [4, 1] {
        for start in (0..order.len().saturating_sub(step)).rev() {
            let moved = order[start];
            let mut at = start + step;
            while at < order.len() && class(moved) > class(order[at]) {
                order[at - step] = order[at];
                at += step;
            }
            order[at - step] = moved;
        }
    }
}

/// A quicksort with three parts.
fn sort_bucket(order: &mut [u32], classes: &[u32]) {
    let class = |rotation: u32| classes[rotation as usize];
    let mut random = 0u32;
    let mut stack = vec![(0, order.len())];
    while let Some((low, high)) = stack.pop() {
        if high - low <= 10 {
            insertion_sort(&mut order[low..high], classes);
            continue;
        }
        random = (random * 7621 + 1) % 32768;
        let middle = class(match random % 3 {
            0 => order[low],
            1 => order[(low + high - 1) / 2],
            _ => order[high - 1],
        });
        // The places from `low` to `equal_low` and from `equal_high` to `high`
        // are equal to the middle. Every end is the place after the last one.
        let (mut left, mut equal_low) = (low, low);
        let (mut right, mut equal_high) = (high, high);
        loop {
            while left < right && class(order[left]) <= middle {
                if class(order[left]) == middle {
                    order.swap(left, equal_low);
                    equal_low += 1;
                }
                left += 1;
            }
            while left < right && class(order[right - 1]) >= middle {
                if class(order[right - 1]) == middle {
                    equal_high -= 1;
                    order.swap(right - 1, equal_high);
                }
                right -= 1;
            }
            if left >= right {
                break;
            }
            order.swap(left, right - 1);
            left += 1;
            right -= 1;
        }
        if equal_high <= equal_low {
            continue;
        }
        let size = (equal_low - low).min(left - equal_low);
        for at in 0..size {
            order.swap(low + at, left - size + at);
        }
        let size = (high - equal_high).min(equal_high - right);
        for at in 0..size {
            order.swap(left + at, high - size + at);
        }
        let less = (low, low + left - equal_low);
        let greater = (high - (equal_high - right), high);
        if less.1 - less.0 > greater.1 - greater.0 {
            stack.extend([less, greater]);
        } else {
            stack.extend([greater, less]);
        }
    }
}
