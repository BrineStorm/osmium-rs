// Ported from lz4.c of LZ4 1.9.4.
//
// Copyright (C) 2011-2020, Yann Collet.
//
// BSD 2-Clause License (http://www.opensource.org/licenses/bsd-license.php)
//
// Redistribution and use in source and binary forms, with or without
// modification, are permitted provided that the following conditions are
// met:
//
//     * Redistributions of source code must retain the above copyright
// notice, this list of conditions and the following disclaimer.
//     * Redistributions in binary form must reproduce the above
// copyright notice, this list of conditions and the following disclaimer
// in the documentation and/or other materials provided with the
// distribution.
//
// THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS
// "AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT
// LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR
// A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT
// OWNER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL,
// SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT
// LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE,
// DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY
// THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT
// (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
// OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
//! Blocks in the LZ4 format, with the same output as the LZ4 library on 64-bit
//! computers.

use crate::error::{Error, Result};

const MIN_MATCH: usize = 4;
/// The last bytes are never part of a match.
const LAST_LITERALS: usize = 5;
/// No match starts in the last bytes.
const MATCH_LIMIT: usize = 12;
const MAX_DISTANCE: usize = 65535;
/// Smaller inputs use the whole table.
const SMALL_INPUT: usize = 65536 + MATCH_LIMIT - 1;
const SKIP_TRIGGER: u32 = 6;

/// Up to this many bytes are copied in one step.
const SHORT: usize = 16;
const TABLE_SIZE: usize = 1 << 13;

fn read4(data: &[u8], at: usize) -> u32 {
    data[at..]
        .first_chunk()
        .map_or(0, |bytes| u32::from_le_bytes(*bytes))
}

fn read8(data: &[u8], at: usize) -> u64 {
    data[at..]
        .first_chunk()
        .map_or(0, |bytes| u64::from_le_bytes(*bytes))
}

/// How many bytes are the same at the start.
fn count_same(a: &[u8], b: &[u8]) -> usize {
    let mut count = 0;
    while let (Some(x), Some(y)) = (a[count..].first_chunk(), b[count..].first_chunk()) {
        let difference = u64::from_le_bytes(*x) ^ u64::from_le_bytes(*y);
        if difference != 0 {
            return count + difference.trailing_zeros() as usize / 8;
        }
        count += 8;
    }
    let rest = a[count..].iter().zip(&b[count..]);
    count + rest.take_while(|(x, y)| x == y).count()
}

/// Adds the bytes from `at` to `end`.
fn put_bytes(out: &mut Vec<u8>, data: &[u8], at: usize, end: usize) {
    match data[at..].first_chunk::<SHORT>() {
        Some(bytes) if end - at <= SHORT => {
            let length = out.len() + end - at;
            out.extend_from_slice(bytes);
            out.truncate(length);
        }
        _ => out.extend_from_slice(&data[at..end]),
    }
}

struct Table<const IS_SMALL: bool>([u32; TABLE_SIZE]);

impl<const IS_SMALL: bool> Table<IS_SMALL> {
    fn hash(data: &[u8], at: usize) -> usize {
        let hash = if IS_SMALL {
            u64::from(read4(data, at).wrapping_mul(2_654_435_761) >> 19)
        } else {
            // The hash of five bytes. It uses half of the table.
            (read8(data, at) << 24).wrapping_mul(889_523_592_379) >> 52
        };
        hash as usize % TABLE_SIZE
    }

    /// Puts a position into the table and returns a match for it.
    fn exchange(&mut self, data: &[u8], at: usize) -> Option<usize> {
        let place = &mut self.0[Self::hash(data, at)];
        let before = std::mem::replace(place, at as u32) as usize;
        let is_match = before + MAX_DISTANCE >= at && read4(data, before) == read4(data, at);
        is_match.then_some(before)
    }
}

/// Writes the rest of a length that does not fit into the token.
fn put_length(out: &mut Vec<u8>, length: usize) {
    if let Some(rest) = length.checked_sub(15) {
        out.resize(out.len() + rest / 255, 255);
        out.push((rest % 255) as u8);
    }
}

fn put_literals(out: &mut Vec<u8>, data: &[u8], at: usize, end: usize) {
    out.push(((end - at).min(15) as u8) << 4);
    put_length(out, end - at);
    put_bytes(out, data, at, end);
}

pub(crate) fn compress(data: &[u8], acceleration: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() / 2);
    let anchor = match data.len() {
        0..=MATCH_LIMIT => 0,
        length if length < SMALL_INPUT => compress_matches::<true>(data, acceleration, &mut out),
        _ => compress_matches::<false>(data, acceleration, &mut out),
    };
    put_literals(&mut out, data, anchor, data.len());
    out
}

/// Returns the start of the last literals.
fn compress_matches<const IS_SMALL: bool>(
    data: &[u8],
    acceleration: u32,
    out: &mut Vec<u8>,
) -> usize {
    // Matches start before this.
    let start_limit = data.len() - MATCH_LIMIT + 1;
    let match_limit = data.len() - LAST_LITERALS;
    let mut table = Table::<IS_SMALL>([0; TABLE_SIZE]);
    let mut anchor = 0;
    let mut at = 1;
    loop {
        // Finds the next match with steps that get longer.
        let mut next = at;
        let mut step = 1;
        let mut attempts = acceleration << SKIP_TRIGGER;
        let mut found = loop {
            at = next;
            next += step;
            step = (attempts >> SKIP_TRIGGER) as usize;
            attempts += 1;
            if next > start_limit {
                return anchor;
            }
            if let Some(found) = table.exchange(data, at) {
                break found;
            }
        };
        while at > anchor && found > 0 && data[at - 1] == data[found - 1] {
            at -= 1;
            found -= 1;
        }
        let mut token = out.len();
        put_literals(out, data, anchor, at);
        loop {
            out.extend_from_slice(&((at - found) as u16).to_le_bytes());
            let start = at + MIN_MATCH;
            let same = count_same(&data[start..match_limit], &data[found + MIN_MATCH..]);
            out[token] |= same.min(15) as u8;
            put_length(out, same);
            at = start + same;
            anchor = at;
            if at >= start_limit {
                return anchor;
            }
            table.0[Table::<IS_SMALL>::hash(data, at - 2)] = (at - 2) as u32;
            match table.exchange(data, at) {
                Some(next) => found = next,
                None => break,
            }
            token = out.len();
            out.push(0);
        }
        at += 1;
    }
}

/// The size must be the exact size of the result.
pub(crate) fn uncompress(data: &[u8], size: usize) -> Result<Vec<u8>> {
    let out = uncompress_block(data, size)
        .ok_or_else(|| Error::new("LZ4 decompression failed: invalid block"))?;
    if out.len() != size {
        return Err(Error::new(
            "LZ4 decompression failed: data size does not match",
        ));
    }
    Ok(out)
}

/// Reads the rest of a length that does not fit into the token.
fn read_length(data: &[u8], at: &mut usize, limit: Option<usize>) -> Option<usize> {
    let mut length = 15usize;
    loop {
        let byte = *data.get(*at)?;
        *at += 1;
        length = length.checked_add(usize::from(byte))?;
        if *at > limit? {
            return None;
        }
        if byte != 255 {
            return Some(length);
        }
    }
}

/// Follows the steps of `LZ4_decompress_generic`. It has several ways through a
/// block with different checks, so the result for a damaged block depends on
/// the one that is taken.
fn uncompress_block(data: &[u8], size: usize) -> Option<Vec<u8>> {
    const FAST_DISTANCE: usize = 64;
    if size == 0 {
        return (data == [0]).then(Vec::new);
    }
    let end = data.len();
    let literal_limit = end.checked_sub(15);
    let match_limit = end.checked_sub(4);
    // A byte gives at most 255 bytes, so a wrong size does not take much
    // memory.
    let most = size.min(end.saturating_mul(255));
    let mut out: Vec<u8> = Vec::with_capacity(most + 2 * SHORT);
    let mut at = 0;
    let mut is_fast = size >= FAST_DISTANCE;
    loop {
        let token = *data.get(at)?;
        at += 1;
        let mut length = usize::from(token >> 4);
        let is_short = length < 15;
        if !is_short {
            if at >= literal_limit? {
                return None;
            }
            length = read_length(data, &mut at, literal_limit)?;
        }
        let next = at.checked_add(length)?;
        let filled = out.len().checked_add(length)?;
        // The short way for the literals.
        let is_direct = match (is_fast, is_short) {
            (true, true) => at + 17 <= end,
            (true, false) => filled + 32 <= size && next.checked_add(32)? <= end,
            (false, true) => at + 16 < end && out.len() + 32 <= size,
            (false, false) => false,
        };
        let is_shortcut = is_direct && !is_fast;
        is_fast &= is_direct;
        if !is_direct && (filled.checked_add(12)? > size || next.checked_add(8)? > end) {
            // The last part has only literals and nothing may follow it.
            if next != end || filled > size {
                return None;
            }
            out.extend_from_slice(data.get(at..next)?);
            return Some(out);
        }
        if next > end {
            return None;
        }
        put_bytes(&mut out, data, at, next);
        at = next;
        let offset = usize::from(*data.get(at)?) | usize::from(*data.get(at + 1)?) << 8;
        at += 2;
        let mut length = usize::from(token & 15);
        let is_short = length < 15;
        if !is_short {
            length = read_length(data, &mut at, match_limit)?;
        }
        length = length.checked_add(MIN_MATCH)?;
        if offset > out.len() {
            return None;
        }
        let filled = out.len().checked_add(length)?;
        if is_fast {
            is_fast = filled.checked_add(FAST_DISTANCE)? < size;
        }
        let is_unchecked = is_fast || (is_shortcut && is_short && offset >= 8);
        if !is_unchecked && filled.checked_add(LAST_LITERALS)? > size {
            return None;
        }
        if offset == 0 {
            out.resize(filled, 0);
            continue;
        }
        let mut start = out.len() - offset;
        if offset >= SHORT && length <= 2 * SHORT {
            while out.len() < filled
                && let Some(bytes) = out[start..].first_chunk::<SHORT>().copied()
            {
                out.extend_from_slice(&bytes);
                start += SHORT;
            }
            out.truncate(filled);
            continue;
        }
        // The bytes so far repeat, so each step can copy twice as much.
        while out.len() < filled {
            let count = (out.len() - start).min(filled - out.len());
            out.extend_from_within(start..start + count);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crc::Crc32;

    /// The same data as in maint/lz4-checksums.py.
    fn sample(kind: u32, size: usize) -> Vec<u8> {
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

    #[test]
    fn same_as_lz4() {
        for (kind, expected) in EXPECTED.into_iter().enumerate() {
            let mut checksums = Vec::new();
            let mut crc = Crc32::default();
            for size in 0..400 {
                let data = sample(kind as u32, size);
                let packed = compress(&data, 1);
                crc.update(&packed);
                assert!(uncompress(&packed, size).unwrap() == data);
            }
            checksums.push(crc.checksum());
            for size in [5000, 65546, 65547, 300_000] {
                let mut crc = Crc32::default();
                let data = sample(kind as u32, size);
                for acceleration in [1, 7] {
                    let packed = compress(&data, acceleration);
                    crc.update(&packed);
                    assert!(uncompress(&packed, size).unwrap() == data);
                }
                checksums.push(crc.checksum());
            }
            assert_eq!(checksums, expected, "kind {kind}");
        }
    }

    const EXPECTED: [[u32; 5]; 5] = [
        [
            0x4118_a83e,
            0xecd8_87c1,
            0xda3e_eb82,
            0xe6e1_00e6,
            0x829f_f112,
        ],
        [
            0xe08f_6299,
            0xba19_9c43,
            0x850c_1bc1,
            0xce6a_0e67,
            0x863a_cd25,
        ],
        [
            0x9d5a_eb7e,
            0x47c8_4191,
            0xb5eb_3a2d,
            0xee83_3e22,
            0x18a5_9987,
        ],
        [
            0x9116_7428,
            0x10c8_fb39,
            0xbb9a_a658,
            0xa262_530c,
            0xb46a_4639,
        ],
        [
            0x64e3_ecbd,
            0xb013_2dba,
            0x3c37_7d28,
            0x7afe_b2af,
            0x1fb6_8f53,
        ],
    ];

    /// Blocks that a packer does not write.
    #[test]
    fn odd_blocks() {
        // The offset 0 gives zeros, see https://github.com/lz4/lz4/issues/1631.
        let zeros = b"\x1f\x9c\x00\x00\x01\xf0\x01\xe0\xc7\x34\x3e\x21\x0c\x09\x99\x27\x82\xeb\x39\xae\x89\xf7\xa2";
        let out = uncompress(zeros, 37).unwrap();
        assert_eq!(out[0], 0x9c);
        assert_eq!(out[1..21], [0; 20]);
        assert_eq!(out[21..], zeros[7..]);
        let late = b"\xce\x3b\xcc\x21\xd5\x68\x57\x6e\xf6\x0c\x23\x3a\x5d\x09\x00\x21\xf7\x46";
        assert_eq!(uncompress(late, 32).unwrap().len(), 32);
        let tail = b"\x1f\x41\x01\x00\xff\xff\x00\x20\x42\x43";
        let error = uncompress(tail, 535).unwrap_err().to_string();
        assert!(error.ends_with("invalid block"));
    }

    #[test]
    fn damaged_blocks() {
        let data = sample(2, 600);
        let packed = compress(&data, 1);
        assert!(uncompress(&packed, 599).is_err());
        assert!(uncompress(&packed, 601).is_err());
        assert!(uncompress(b"", 1).is_err());
        for at in 0..packed.len() {
            assert!(uncompress(&packed[..at], 600).is_err());
            for bit in 0..8 {
                let mut damaged = packed.clone();
                damaged[at] ^= 1 << bit;
                let _ = uncompress(&damaged, 600);
            }
        }
    }
}
