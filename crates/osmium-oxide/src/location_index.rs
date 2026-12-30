// Ported from index/map.hpp, index/map/*.hpp, index/detail/*.hpp and
// handler/node_locations_for_ways.hpp of libosmium.
//
// Copyright 2013-2026 Jochen Topf <jochen@topf.org> and others (see README).
//
// Distributed under the Boost Software License, Version 1.0.
// The full text is in LICENSE.txt.
//! Indexes for the locations of nodes, in memory or in a file.

use crate::error::{Error, Result};
use crate::file::path;
use crate::location::Location;
use crate::object::{Data, Object};
use std::collections::{BTreeMap, HashMap};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// The names of all types in alphabetic order.
pub const TYPES: [&str; 8] = [
    "dense_file_array",
    "dense_mem_array",
    "dense_mmap_array",
    "flex_mem",
    "sparse_file_array",
    "sparse_mem_array",
    "sparse_mem_map",
    "sparse_mmap_array",
];

const LOCATION_SIZE: u64 = 8;
const ENTRY_SIZE: u64 = 16;

/// Files grow by this many elements.
const INCREMENT: u64 = 1024 * 1024;

/// The number of locations in a block.
const BLOCK: u64 = 1 << 16;

/// The free space is checked before a file grows by more bytes than this.
const LARGE_STEP: u64 = 1 << 30;

/// The number of blocks of a file that are kept in memory.
const CACHED_BLOCKS: usize = 512;

fn decode(bytes: [u8; 8]) -> Location {
    let [x0, x1, x2, x3, y0, y1, y2, y3] = bytes;
    Location::new(
        i32::from_le_bytes([x0, x1, x2, x3]),
        i32::from_le_bytes([y0, y1, y2, y3]),
    )
}

fn encode(location: Location) -> [u8; 8] {
    let ([x0, x1, x2, x3], [y0, y1, y2, y3]) = (location.x.to_le_bytes(), location.y.to_le_bytes());
    [x0, x1, x2, x3, y0, y1, y2, y3]
}

fn not_found(id: u64) -> Error {
    Error::new(format!("id {id} not found"))
}

fn failed(what: &str) -> impl Fn(std::io::Error) -> Error {
    move |error| Error::system(what, &error)
}

fn place(id: u64) -> (u64, usize) {
    (id / BLOCK, (id % BLOCK) as usize)
}

/// The number of elements in an index file.
fn elements(file: &File, element_size: u64) -> Result<u64> {
    let metadata = file.metadata().map_err(failed("Could not get file size"))?;
    if metadata.len() % element_size != 0 {
        return Err(Error::new(format!(
            "Index file has wrong size (must be multiple of {element_size})."
        )));
    }
    Ok(metadata.len() / element_size)
}

/// The free bytes on the file system of a file, or `None` if they are unknown.
#[cfg(unix)]
fn available_space(name: &Path) -> Option<u64> {
    use std::process::{Command, Stdio};
    let mut command = Command::new("df");
    command.arg("-Pk").arg("--").arg(name).env("LC_ALL", "C");
    let output = command.stdin(Stdio::null()).stderr(Stdio::null()).output();
    free_space(&output.ok()?.stdout)
}

/// Windows reserves the space when the length of the file is set.
#[cfg(not(unix))]
fn available_space(_name: &Path) -> Option<u64> {
    None
}

/// Finds the free bytes in the output of `df -Pk`. The names in it can contain
/// spaces, so the column is the one before the percentage.
#[cfg(any(unix, test))]
fn free_space(text: &[u8]) -> Option<u64> {
    let text = String::from_utf8_lossy(text);
    let words: Vec<_> = text.lines().nth(1)?.split_whitespace().collect();
    let number = |word: &str| word.parse::<u64>().ok();
    let blocks = words.windows(4).find_map(|part| {
        number(part[0])?;
        number(part[1])?;
        let percent = part[3].strip_suffix('%')?;
        number(percent).and(number(part[2]))
    })?;
    blocks.checked_mul(1024).filter(|&bytes| bytes > 0)
}

fn no_space() -> Error {
    let kind = std::io::ErrorKind::StorageFull;
    Error {
        kind: crate::error::ErrorKind::System(kind),
        message: b"Could not resize file: Not enough space on filesystem: No space left on device"
            .to_vec(),
    }
}

/// Locations in blocks, so parts without nodes need no memory.
#[derive(Default)]
struct Blocks {
    blocks: HashMap<u64, Box<[Location]>>,
    /// The largest id plus one.
    size: u64,
}

impl Blocks {
    fn set(&mut self, id: u64, location: Location) {
        let (block, offset) = place(id);
        let empty = || vec![Location::default(); BLOCK as usize].into();
        self.blocks.entry(block).or_insert_with(empty)[offset] = location;
        self.size = self.size.max(id.saturating_add(1));
    }

    fn get(&self, id: u64) -> Location {
        let (block, offset) = place(id);
        let block = self.blocks.get(&block);
        block.map_or_else(Location::default, |block| block[offset])
    }
}

struct CachedBlock {
    data: Vec<u8>,
    changed: bool,
}

/// A file with the locations of all ids from 0, which is the format of
/// `create-locations-index`.
pub struct DenseFile {
    file: File,
    name: PathBuf,
    size: u64,
    capacity: u64,
    cache: HashMap<u64, CachedBlock>,
}

impl DenseFile {
    /// The file must be open for reading, and for writing when something is
    /// set or `finish` is called.
    pub fn new(file: File, name: &Path) -> Result<Self> {
        let capacity = elements(&file, LOCATION_SIZE)?;
        let mut index = Self {
            file,
            name: name.to_path_buf(),
            size: capacity,
            capacity,
            cache: HashMap::new(),
        };
        while index.size > 0 && index.get(index.size - 1)? == Location::default() {
            index.size -= 1;
        }
        Ok(index)
    }

    /// Makes the file larger and fills it with undefined locations.
    fn reserve(&mut self, capacity: u64) -> Result<()> {
        if capacity <= self.capacity {
            return Ok(());
        }
        // The last block in memory can be shorter than the others.
        self.flush()?;
        self.cache.clear();
        let old = self.capacity * LOCATION_SIZE;
        let result = self.fill(old, capacity);
        if result.is_err() {
            // The error of the first step is the one to show.
            let _ = self.file.set_len(old);
            return result;
        }
        self.capacity = capacity;
        Ok(())
    }

    fn fill(&mut self, start: u64, capacity: u64) -> Result<()> {
        let error = failed("Could not resize file");
        let end = capacity
            .checked_mul(LOCATION_SIZE)
            .filter(|&end| i64::try_from(end).is_ok())
            .ok_or_else(|| Error::new("Could not resize file: File too large"))?;
        if end - start > LARGE_STEP
            && available_space(&self.name).is_some_and(|free| free <= end - start)
        {
            return Err(no_space());
        }
        self.file.set_len(end).map_err(&error)?;
        self.file.seek(SeekFrom::Start(start)).map_err(&error)?;
        let empty = encode(Location::default()).repeat(BLOCK as usize);
        let mut left = end - start;
        while left > 0 {
            let part = left.min(empty.len() as u64);
            self.file
                .write_all(&empty[..part as usize])
                .map_err(&error)?;
            left -= part;
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        let mut blocks: Vec<_> = self.cache.iter_mut().filter(|b| b.1.changed).collect();
        blocks.sort_unstable_by_key(|block| *block.0);
        for (number, block) in blocks {
            let start = SeekFrom::Start(number * BLOCK * LOCATION_SIZE);
            self.file.seek(start).map_err(failed("Write failed"))?;
            let written = self.file.write_all(&block.data);
            written.map_err(failed("Write failed"))?;
            block.changed = false;
        }
        Ok(())
    }

    fn block(&mut self, number: u64) -> Result<&mut CachedBlock> {
        if !self.cache.contains_key(&number) && self.cache.len() >= CACHED_BLOCKS {
            self.flush()?;
            self.cache.clear();
        }
        match self.cache.entry(number) {
            std::collections::hash_map::Entry::Occupied(entry) => Ok(entry.into_mut()),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let error = failed("Read failed");
                let start = SeekFrom::Start(number * BLOCK * LOCATION_SIZE);
                self.file.seek(start).map_err(&error)?;
                let mut data = Vec::new();
                let mut part = (&mut self.file).take(BLOCK * LOCATION_SIZE);
                part.read_to_end(&mut data).map_err(&error)?;
                Ok(entry.insert(CachedBlock {
                    data,
                    changed: false,
                }))
            }
        }
    }

    pub fn set(&mut self, id: u64, location: Location) -> Result<()> {
        if self.size <= id {
            let size = id.saturating_add(1);
            self.reserve(INCREMENT)?;
            if size > self.capacity {
                self.reserve(size.saturating_add(INCREMENT))?;
            }
            self.size = size;
        }
        let (number, offset) = place(id);
        let block = self.block(number)?;
        if let Some(bytes) = block.data.as_chunks_mut().0.get_mut(offset) {
            *bytes = encode(location);
            block.changed = true;
        }
        Ok(())
    }

    /// The location is undefined when the id is not there.
    pub fn get(&mut self, id: u64) -> Result<Location> {
        if id >= self.size {
            return Ok(Location::default());
        }
        let (number, offset) = place(id);
        let bytes = self.block(number)?.data.as_chunks().0.get(offset).copied();
        Ok(bytes.map_or_else(Location::default, decode))
    }

    /// Fails when the id is not there.
    pub fn find(&mut self, id: u64) -> Result<Location> {
        let location = self.get(id)?;
        if location == Location::default() {
            return Err(not_found(id));
        }
        Ok(location)
    }

    /// The largest id plus one.
    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn used_memory(&self) -> u64 {
        self.size * LOCATION_SIZE
    }

    /// Writes everything to the file.
    pub fn finish(mut self) -> Result<()> {
        // Even an empty index has a file with some space.
        self.reserve(INCREMENT)?;
        self.flush()
    }
}

/// Ids and locations in the order in which they were set. The list is searched
/// as if it were sorted, also before it is sorted.
#[derive(Debug, Default)]
pub struct SparseIndex(Vec<(u64, Location)>);

impl SparseIndex {
    pub fn set(&mut self, id: u64, location: Location) {
        self.0.push((id, location));
    }

    /// The steps are those of `std::lower_bound`.
    pub fn get(&self, id: u64) -> Location {
        let (mut start, mut length) = (0, self.0.len());
        while length > 0 {
            let half = length / 2;
            if self.0[start + half].0 < id {
                start += half + 1;
                length -= half + 1;
            } else {
                length = half;
            }
        }
        let found = self.0.get(start).filter(|entry| entry.0 == id);
        found.map_or_else(Location::default, |entry| entry.1)
    }

    pub fn sort(&mut self) {
        let key = |entry: &(u64, Location)| (entry.0, entry.1.x, entry.1.y);
        self.0.sort_unstable_by_key(key);
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// A sparse index that is read from a file and written at the end.
struct SparseFile {
    index: SparseIndex,
    file: File,
    capacity: u64,
}

impl SparseFile {
    fn new(mut file: File) -> Result<Self> {
        let capacity = elements(&file, ENTRY_SIZE)?;
        let mut data = Vec::new();
        file.read_to_end(&mut data).map_err(failed("Read failed"))?;
        let entries = data.as_chunks::<16>().0.iter().map(|entry| {
            let [id, location] = [0, 8].map(|start| {
                let mut part = [0; 8];
                part.copy_from_slice(&entry[start..start + 8]);
                part
            });
            (u64::from_le_bytes(id), decode(location))
        });
        let mut index = SparseIndex(entries.collect());
        while index.0.last() == Some(&(0, Location::default())) {
            index.0.pop();
        }
        Ok(Self {
            index,
            file,
            capacity: capacity.max(INCREMENT),
        })
    }

    fn finish(mut self) -> Result<()> {
        let mut data = Vec::new();
        let empty = (0, Location::default());
        let size = self.index.0.len() as u64;
        // The file grows whenever the space is used up.
        while self.capacity < size {
            self.capacity += 1 + INCREMENT;
        }
        let rest = std::iter::repeat_n(&empty, (self.capacity - size) as usize);
        self.file.rewind().map_err(failed("Write failed"))?;
        for (id, location) in self.index.0.iter().chain(rest) {
            data.extend_from_slice(&id.to_le_bytes());
            data.extend_from_slice(&encode(*location));
            if data.len() >= 1 << 20 {
                self.file.write_all(&data).map_err(failed("Write failed"))?;
                data.clear();
            }
        }
        self.file.write_all(&data).map_err(failed("Write failed"))
    }
}

/// Starts as a sparse index and becomes a dense one when there are many
/// nodes.
#[derive(Default)]
struct FlexMem {
    sparse: SparseIndex,
    dense: Option<Blocks>,
    max_id: u64,
}

const MIN_DENSE_ENTRIES: u64 = 0xff_ffff;
const DENSITY_FACTOR: u64 = 3;

impl FlexMem {
    fn set(&mut self, id: u64, location: Location) {
        if let Some(dense) = &mut self.dense {
            return dense.set(id, location);
        }
        self.sparse.set(id, location);
        if id > self.max_id {
            self.max_id = id;
            let count = self.sparse.len() as u64;
            if count >= MIN_DENSE_ENTRIES && id < count * DENSITY_FACTOR {
                let mut dense = Blocks::default();
                for (id, location) in std::mem::take(&mut self.sparse.0) {
                    dense.set(id, location);
                }
                self.dense = Some(dense);
            }
        }
    }

    fn get(&self, id: u64) -> Location {
        match &self.dense {
            Some(dense) => dense.get(id),
            None => self.sparse.get(id),
        }
    }

    fn used_memory(&self) -> u64 {
        let blocks = self.dense.as_ref().map_or(0, |d| d.size.div_ceil(BLOCK));
        let sparse = self.sparse.len() as u64 * ENTRY_SIZE;
        blocks
            .saturating_mul(BLOCK * LOCATION_SIZE + 24)
            .saturating_add(72 + sparse)
    }
}

enum Kind {
    Dense(Blocks),
    DenseFile(DenseFile),
    Flex(FlexMem),
    Map(BTreeMap<u64, Location>),
    Sparse(SparseIndex),
    SparseFile(SparseFile),
}

/// An index of one of the types.
pub struct LocationIndex(Kind);

impl LocationIndex {
    /// Takes the name of a type. For the types with files, the name of a file
    /// can follow after a comma. Without it they are in memory.
    pub fn new(config: &[u8]) -> Result<Self> {
        let mut parts = config.split(|&c| c == b',');
        let name = parts.next().unwrap_or_default();
        let open = |name: &[u8]| {
            let mut options = OpenOptions::new();
            options.read(true).write(true).create(true).truncate(false);
            let what = [b"can't open file '", name, b"'"].concat();
            options
                .open(path(name))
                .map_err(|e| Error::system(what, &e))
        };
        Ok(Self(match (name, parts.next()) {
            (b"dense_file_array", Some(file)) => {
                Kind::DenseFile(DenseFile::new(open(file)?, &path(file))?)
            }
            (b"sparse_file_array", Some(file)) => Kind::SparseFile(SparseFile::new(open(file)?)?),
            (b"dense_file_array" | b"dense_mem_array" | b"dense_mmap_array", _) => {
                Kind::Dense(Blocks::default())
            }
            (b"sparse_file_array" | b"sparse_mem_array" | b"sparse_mmap_array", _) => {
                Kind::Sparse(SparseIndex::default())
            }
            (b"flex_mem", _) => Kind::Flex(FlexMem::default()),
            (b"sparse_mem_map", _) => Kind::Map(BTreeMap::new()),
            _ => {
                return Err(Error::parts(&[
                    b"Support for map type '",
                    name,
                    b"' not compiled into this binary",
                ]));
            }
        }))
    }

    pub fn set(&mut self, id: u64, location: Location) -> Result<()> {
        match &mut self.0 {
            Kind::Dense(blocks) => blocks.set(id, location),
            Kind::DenseFile(file) => return file.set(id, location),
            Kind::Flex(flex) => flex.set(id, location),
            Kind::Map(map) => {
                map.insert(id, location);
            }
            Kind::Sparse(sparse) => sparse.set(id, location),
            Kind::SparseFile(file) => file.index.set(id, location),
        }
        Ok(())
    }

    /// The location is undefined when the id is not there.
    pub fn get(&mut self, id: u64) -> Result<Location> {
        Ok(match &mut self.0 {
            Kind::Dense(blocks) => blocks.get(id),
            Kind::DenseFile(file) => return file.get(id),
            Kind::Flex(flex) => flex.get(id),
            Kind::Map(map) => map.get(&id).copied().unwrap_or_default(),
            Kind::Sparse(sparse) => sparse.get(id),
            Kind::SparseFile(file) => file.index.get(id),
        })
    }

    pub fn sort(&mut self) {
        match &mut self.0 {
            Kind::Dense(_) | Kind::DenseFile(_) | Kind::Map(_) => {}
            // Only the ids count here.
            Kind::Flex(flex) => flex.sparse.0.sort_by_key(|entry| entry.0),
            Kind::Sparse(sparse) => sparse.sort(),
            Kind::SparseFile(file) => file.index.sort(),
        }
    }

    /// The memory that the original needs for this index.
    pub fn used_memory(&self) -> u64 {
        match &self.0 {
            Kind::Dense(blocks) => blocks.size.saturating_mul(LOCATION_SIZE),
            Kind::DenseFile(file) => file.used_memory(),
            Kind::Flex(flex) => flex.used_memory(),
            Kind::Map(map) => map.len() as u64 * 48,
            Kind::Sparse(sparse) => sparse.len() as u64 * ENTRY_SIZE,
            Kind::SparseFile(file) => file.index.len() as u64 * ENTRY_SIZE,
        }
    }

    /// Writes everything to the file when there is one.
    pub fn finish(self) -> Result<()> {
        match self.0 {
            Kind::DenseFile(file) => file.finish(),
            Kind::SparseFile(file) => file.finish(),
            _ => Ok(()),
        }
    }
}

/// Remembers the locations of nodes and adds them to the ways that follow.
pub struct NodeLocationsForWays {
    pub positive: LocationIndex,
    pub negative: LocationIndex,
    last_id: u64,
    must_sort: bool,
    ignore_errors: bool,
}

impl NodeLocationsForWays {
    pub fn new(positive: LocationIndex, negative: LocationIndex, ignore_errors: bool) -> Self {
        Self {
            positive,
            negative,
            last_id: 0,
            must_sort: false,
            ignore_errors,
        }
    }

    fn index(&mut self, id: i64) -> &mut LocationIndex {
        if id >= 0 {
            &mut self.positive
        } else {
            &mut self.negative
        }
    }

    pub fn apply(&mut self, object: &mut Object) -> Result<()> {
        let id = object.id.unsigned_abs();
        match &mut object.data {
            Data::Node(location) => {
                self.must_sort |= id < self.last_id;
                self.last_id = id;
                self.index(object.id).set(id, *location)
            }
            Data::Way(nodes) => {
                if self.must_sort {
                    self.positive.sort();
                    self.negative.sort();
                    self.must_sort = false;
                    self.last_id = u64::MAX;
                }
                let mut is_complete = true;
                for node in nodes.iter_mut() {
                    node.location = self.index(node.id).get(node.id.unsigned_abs())?;
                    is_complete &= node.location.is_set();
                }
                if is_complete || self.ignore_errors {
                    return Ok(());
                }
                Err(Error::new(
                    "location for one or more nodes not found in node location index",
                ))
            }
            Data::Relation(_) => Ok(()),
        }
    }
}

#[test]
fn all_types_find_locations() -> Result<()> {
    for name in TYPES {
        let mut index = LocationIndex::new(name.as_bytes())?;
        for id in [5, 3, 1 << 40, 70_000] {
            index.set(id, Location::new(id as i32, 1))?;
        }
        index.sort();
        for id in [3, 5, 70_000] {
            assert_eq!(index.get(id)?, Location::new(id as i32, 1), "{name}");
        }
        assert_eq!(index.get(4)?, Location::default(), "{name}");
        assert_eq!(index.get(u64::MAX)?, Location::default(), "{name}");
    }
    assert!(LocationIndex::new(b"none").is_err());
    Ok(())
}

#[test]
fn free_space_from_df() {
    let head = "Filesystem     1024-blocks      Used Available Capacity Mounted on\n";
    for (line, free) in [
        ("/dev/sda1 1000 900 100 90% /", Some(102_400)),
        (
            "//server/a b 7 1000 900 100 90% /mnt/1 2 3 4%",
            Some(102_400),
        ),
        ("none 0 0 0 - /proc", None),
        ("/dev/sda1 1000 1000 0 100% /", None),
        ("/dev/sda1 1000 1100 -100 110% /", None),
        ("/dev/sda1 1 1 18446744073709551615 1% /", None),
        ("", None),
    ] {
        let text = format!("{head}{line}\n");
        assert_eq!(free_space(text.as_bytes()), free, "{line}");
    }
    assert_eq!(free_space(b""), None);
}
