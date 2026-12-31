// Ported from io/reader.hpp and io/detail/input_format.hpp of libosmium.
//
// Copyright 2013-2026 Jochen Topf <jochen@topf.org> and others (see README).
//
// Distributed under the Boost Software License, Version 1.0.
// The full text is in LICENSE.txt.
//! Reads OSM files.

use crate::buffer::Buffer;
use crate::bzip2::Bzip2Reader;
use crate::error::{Error, Result};
use crate::file::{self, Compression, File, Format};
use crate::gzip::{GzipReader, Unpack};
use crate::header::Header;
use crate::location::Location;
use crate::o5m_input::O5mParser;
use crate::object::{Entity, NodeRef};
use crate::opl_input::OplParser;
use crate::parallel::{self, Task};
use crate::pbf_block::{Keep, PbfBlock, Piece};
use crate::pbf_input::PbfParser;
use crate::types::{EntityBits, ItemType};
use crate::xml_input::XmlParser;
use std::collections::VecDeque;
use std::io::{self, Read};
use std::process::Child;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::{self, JoinHandle};

const BUFFER_SIZE: usize = 1024 * 1024;
const INPUT_SIZE: usize = 1024 * 1024;
/// The blocks of a PBF file need a lot of memory, so fewer are read at once.
const PBF_INPUT_SIZE: usize = 256 * 1024;
/// More items can wait while they are smaller than this.
const SMALL_ITEM_SIZE: usize = 128 * 1024;

/// Turns the bytes of a file into entities.
pub(crate) trait Parser: Send {
    /// Gets the next part of the file. `last` is set for the last one.
    fn feed(&mut self, data: &[u8], last: bool, out: &mut Output) -> Result<()>;
}

/// What a parser has found so far.
pub(crate) struct Output {
    buffer: Buffer,
    full: VecDeque<Item>,
    header: Option<Header>,
    types: EntityBits,
    separate: bool,
    last_type: ItemType,
}

impl Output {
    pub fn new(types: EntityBits, separate: bool) -> Self {
        Self {
            buffer: Buffer::new(BUFFER_SIZE),
            full: VecDeque::new(),
            header: None,
            types,
            separate,
            last_type: ItemType::Undefined,
        }
    }

    pub fn types(&self) -> EntityBits {
        self.types
    }

    /// Only the first call has an effect.
    pub fn set_header(&mut self, header: &Header) {
        if self.header.is_none() {
            self.header = Some(header.clone());
        }
    }

    /// Starts a new buffer when the type changes and the caller wants that.
    pub fn start(&mut self, item_type: ItemType) {
        let last = std::mem::replace(&mut self.last_type, item_type);
        if self.separate
            && last != item_type
            && last != ItemType::Undefined
            && !self.buffer.is_empty()
        {
            let new = Buffer::new(BUFFER_SIZE);
            self.full
                .push_back(Item::Buffer(std::mem::replace(&mut self.buffer, new)));
        }
    }

    pub fn push(&mut self, entity: Entity) {
        let full = self.buffer.push(entity);
        self.full.extend(full.map(Item::Buffer));
    }

    /// Like `push` with more bytes that belong to the entity.
    pub fn push_with(&mut self, entity: Entity, extra: usize) {
        let full = self.buffer.push_with(entity, extra);
        self.full.extend(full.map(Item::Buffer));
    }

    /// Adds a job that makes buffers in another thread.
    pub fn push_job(&mut self, job: Job) {
        self.full.push_back(Item::Job(job));
    }

    /// The last buffer when it is not empty.
    pub fn finish(&mut self) -> Option<Buffer> {
        (!self.buffer.is_empty()).then(|| self.buffer.take())
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ReaderOptions {
    pub types: EntityBits,
    /// Whether every buffer should have entities of one type.
    pub separate: bool,
    /// Whether PBF files are read with versions, times, changesets and users.
    /// Files with several versions of objects always are.
    pub metadata: bool,
    /// Whether objects without tags are needed. PBF files are read faster
    /// without them, other files can still give them.
    pub untagged: bool,
    /// The types for which tags are needed. PBF files are read faster without
    /// them, other files can still give them. The sizes of the buffers do not
    /// change if there is no filter.
    pub tags: EntityBits,
    /// The same for the nodes of ways and the members of relations.
    pub members: bool,
}

impl ReaderOptions {
    pub fn without_metadata(types: EntityBits) -> Self {
        Self {
            types,
            metadata: false,
            ..Self::default()
        }
    }
}

impl Default for ReaderOptions {
    fn default() -> Self {
        Self {
            types: EntityBits::ALL,
            separate: false,
            metadata: true,
            untagged: true,
            tags: EntityBits::ALL,
            members: true,
        }
    }
}

impl From<EntityBits> for ReaderOptions {
    fn from(types: EntityBits) -> Self {
        Self {
            types,
            ..Self::default()
        }
    }
}

/// Tells the threads that decode a PBF file which objects the caller needs, so
/// the others take little time. Files in other formats still give all objects.
///
/// Some objects of every block are given in any case, so the caller sees how
/// much of the file is done and can check the order of the blocks.
#[derive(Clone)]
pub struct Filter {
    needs: Arc<Needs>,
    pub(crate) is_sorted: bool,
}

type Needs = dyn Fn(&Candidate) -> bool + Send + Sync;

/// What a filter knows about an object.
#[derive(Clone, Copy, Debug)]
pub struct Candidate<'a> {
    pub item_type: ItemType,
    pub id: i64,
    /// Where a node is.
    pub location: Location,
    /// The nodes of a way.
    pub nodes: &'a [NodeRef],
}

impl Filter {
    pub fn new(needs: impl Fn(&Candidate) -> bool + Send + Sync + 'static) -> Self {
        Self {
            needs: Arc::new(needs),
            is_sorted: false,
        }
    }

    /// For a caller that checks the order. It gets all objects of a block that
    /// is not sorted. The last object of a sorted block always comes. When it is
    /// not needed, it has only its type and id.
    pub fn for_sorted(needs: impl Fn(&Candidate) -> bool + Send + Sync + 'static) -> Self {
        Self {
            is_sorted: true,
            ..Self::new(needs)
        }
    }

    pub(crate) fn needs(&self, object: &Candidate) -> bool {
        (self.needs)(object)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Status {
    Okay,
    Error,
    Eof,
}

/// The result of a job.
#[derive(Default)]
pub(crate) struct Decoded {
    pub buffers: Vec<Buffer>,
    /// A block that was not decoded. Then there are no buffers.
    pub block: Option<PbfBlock>,
}

impl From<Vec<Buffer>> for Decoded {
    fn from(buffers: Vec<Buffer>) -> Self {
        Self {
            buffers,
            block: None,
        }
    }
}

type Job = Box<dyn FnOnce() -> Result<Decoded> + Send>;

/// A part of the contents, maybe one that another thread still works on.
pub(crate) enum Item {
    Buffer(Buffer),
    /// Not started yet. The results can be much larger than the file, so
    /// only a few jobs run ahead.
    Job(Job),
    Task(Task<Result<Decoded>>),
}

impl Item {
    fn start(self) -> Self {
        match self {
            Self::Job(job) => Self::Task(parallel::run(job)),
            other => other,
        }
    }

    fn wait(self) -> Result<Decoded> {
        match self {
            Self::Job(job) => job(),
            Self::Buffer(buffer) => Ok(vec![buffer].into()),
            Self::Task(task) => task.wait(),
        }
    }
}

enum Input {
    Plain(Box<dyn Read + Send>),
    Packed(Box<dyn Unpack>),
}

/// The file and its parser.
struct Source {
    input: Input,
    parser: Box<dyn Parser>,
    output: Output,
    offset: u64,
    done: bool,
    /// An error, which is returned after the items found before it.
    error: Option<Error>,
    chunk: Vec<u8>,
    /// The number of bytes that are read at once.
    chunk_size: usize,
    /// Set when the rest of the file is not needed.
    stop: Arc<AtomicBool>,
}

/// The next item and the offset in the file after it.
type Message = (Result<Item>, u64);

/// A source that another thread reads.
struct Remote {
    messages: Receiver<Message>,
    /// The thread sends one item for each permit.
    permits: Sender<()>,
    /// How many items the thread can still send.
    expected: usize,
    thread: JoinHandle<()>,
    stop: Arc<AtomicBool>,
}

pub struct Reader {
    /// The start of the file is read here, the rest by a thread.
    source: Option<Box<Source>>,
    remote: Option<Remote>,
    child: Option<Child>,
    types: EntityBits,
    header: Option<Header>,
    buffers: std::vec::IntoIter<Buffer>,
    block: Option<PbfBlock>,
    file_size: u64,
    offset: u64,
    status: Status,
    /// How many items can wait.
    queue: usize,
    /// How many more can wait now, and how many at most.
    more: usize,
    most_more: usize,
}

#[cfg(unix)]
fn open_url(url: &[u8]) -> Result<(Box<dyn Read + Send>, Option<Child>)> {
    use std::process::{Command, Stdio};
    let child = Command::new("curl")
        .arg("-g")
        .arg(file::path(url))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let mut child = child.map_err(|e| Error::system("subprocess returned error", &e))?;
    let input: Box<dyn Read + Send> = match child.stdout.take() {
        Some(output) => Box::new(output),
        None => Box::new(io::empty()),
    };
    Ok((input, Some(child)))
}

#[cfg(not(unix))]
fn open_url(_url: &[u8]) -> Result<(Box<dyn Read + Send>, Option<Child>)> {
    Err(Error::new(
        "Reading OSM files from the network currently not supported on Windows.",
    ))
}

/// Whether a reader has used stdin, which can be read only once.
static STDIN_IS_USED: AtomicBool = AtomicBool::new(false);

struct ClosedInput;

impl Read for ClosedInput {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::other("Bad file descriptor"))
    }
}

impl Reader {
    pub fn new(file: &File, options: impl Into<ReaderOptions>) -> Result<Self> {
        Self::open(file, options.into(), None, None)
    }

    pub fn with_filter(
        file: &File,
        options: impl Into<ReaderOptions>,
        filter: Filter,
    ) -> Result<Self> {
        Self::open(file, options.into(), Some(filter), None)
    }

    /// Leaves blocks packed that `keep` accepts. Only `read_piece` returns them.
    pub(crate) fn with_blocks(
        file: &File,
        options: ReaderOptions,
        keep: Arc<Keep>,
    ) -> Result<Self> {
        Self::open(file, options, None, Some(keep))
    }

    fn open(
        file: &File,
        options: ReaderOptions,
        filter: Option<Filter>,
        keep: Option<Arc<Keep>>,
    ) -> Result<Self> {
        file.check()?;
        let mut output = Output::new(options.types, options.separate);
        let has_filter = filter.is_some() || keep.is_some();
        let parser: Box<dyn Parser> = match file.format {
            Format::Xml => Box::new(XmlParser::new(options.types)),
            Format::Opl => {
                output.set_header(&Header::default());
                Box::new(OplParser::default())
            }
            Format::Pbf => {
                let metadata = options.metadata || file.has_multiple_object_versions;
                let options = ReaderOptions {
                    metadata,
                    ..options
                };
                let mut parser = PbfParser::new(options);
                parser.filter = filter;
                parser.keep = keep;
                Box::new(parser)
            }
            Format::O5m => Box::new(O5mParser::default()),
            _ => return Err(file.unsupported("reading")),
        };
        let mut file_size = 0;
        let mut child = None;
        let input: Box<dyn Read + Send> = if file.filename.is_empty() {
            if STDIN_IS_USED.swap(true, Ordering::Relaxed) {
                if file.compression == Compression::Bzip2 && !matches!(file.format, Format::Pbf) {
                    return Err(Error::new("fdopen failed: Bad file descriptor"));
                }
                Box::new(ClosedInput)
            } else {
                Box::new(io::stdin())
            }
        } else if matches!(file.protocol(), b"http" | b"https" | b"ftp" | b"file") {
            let (input, process) = open_url(&file.filename)?;
            child = process;
            input
        } else {
            let opened = std::fs::File::open(file::path(&file.filename)).map_err(|e| {
                Error::system(
                    [b"Open failed for '", &file.filename[..], b"'"].concat(),
                    &e,
                )
            })?;
            let metadata = opened.metadata();
            let metadata = metadata.map_err(|e| Error::system("Could not get file size", &e))?;
            file_size = metadata.len();
            Box::new(opened)
        };
        // The file is usually the first one that the program opens.
        let descriptor = if file.filename.is_empty() { 0 } else { 3 };
        // PBF files are never packed as a whole.
        let compression = match file.format {
            Format::Pbf => Compression::None,
            _ => file.compression,
        };
        let input = match compression {
            Compression::None => Input::Plain(input),
            Compression::Gzip => Input::Packed(Box::new(GzipReader::new(input, descriptor))),
            Compression::Bzip2 => Input::Packed(Box::new(Bzip2Reader::new(input))),
        };
        let threads = parallel::threads();
        let queue = match file.format {
            // Two more are at the ends of the queue, so every thread has work.
            Format::Pbf => threads.saturating_sub(2).max(1),
            _ => 2,
        };
        // A slow block delays all that follow it. The filter leaves little of
        // most blocks, so more of them can wait.
        let most_more = match file.format {
            Format::Pbf if has_filter => (threads * 3 / 2).saturating_sub(queue),
            _ => 0,
        };
        // Compressed files are read in parts of the size that the original
        // uses. A part with an error is lost as a whole.
        let chunk_size = match file.format {
            Format::Pbf => PBF_INPUT_SIZE,
            _ => INPUT_SIZE,
        };
        let source = Source {
            input,
            parser,
            output,
            offset: 0,
            done: false,
            error: None,
            chunk: Vec::with_capacity(chunk_size),
            chunk_size,
            stop: Arc::default(),
        };
        Ok(Self {
            source: Some(Box::new(source)),
            remote: None,
            child,
            types: options.types,
            header: None,
            buffers: Vec::new().into_iter(),
            block: None,
            file_size,
            offset: 0,
            status: Status::Okay,
            queue,
            more: 0,
            most_more,
        })
    }

    /// The header. Reads the file up to the first entity if needed.
    pub fn header(&mut self) -> Result<Header> {
        if let Some(source) = &mut self.source {
            while source.output.header.is_none() && !source.done {
                source.advance();
            }
            self.header.clone_from(&source.output.header);
            self.offset = source.offset;
            if self.header.is_none()
                && let Some(error) = source.error.take()
            {
                self.status = Status::Error;
                return Err(error);
            }
        }
        self.header
            .clone()
            .ok_or_else(|| Error::new("Can not get header from reader when in status 'error'"))
    }

    /// The next item, `None` at the end of the file.
    fn next_item(&mut self) -> Result<Option<Item>> {
        while let Some(source) = &mut self.source {
            self.offset = source.offset;
            let full = &mut source.output.full;
            if let Some(item) = full.pop_front() {
                // The next ones can start already.
                let count = full.len().min(self.queue);
                let next: Vec<_> = full.drain(..count).map(Item::start).collect();
                for item in next.into_iter().rev() {
                    full.push_front(item);
                }
                return Ok(Some(item));
            }
            if let Some(error) = source.error.take() {
                return Err(error);
            }
            if source.done {
                return Ok(None);
            }
            if source.offset == 0 || source.output.header.is_none() {
                source.advance();
            } else {
                self.start_thread();
            }
        }
        let Some(remote) = &mut self.remote else {
            return Ok(None);
        };
        if let Ok((item, offset)) = remote.messages.recv() {
            self.offset = offset;
            remote.expected -= 1;
            remote.permit(self.queue + self.more);
            return item.map(Some);
        }
        self.stop_thread();
        Ok(None)
    }

    /// Lets a thread read the rest of the file. If no thread can be started,
    /// the file is read here.
    fn start_thread(&mut self) {
        let (sender, messages) = channel();
        let (permits, permitted) = channel();
        let (start, source) = channel::<Box<Source>>();
        let work = move || {
            if let Ok(source) = source.recv() {
                source.send_all(&permitted, &sender);
            }
        };
        let thread = thread::Builder::new().spawn(work);
        let Some(source) = self.source.take() else {
            return;
        };
        match thread {
            Ok(thread) => {
                self.header.clone_from(&source.output.header);
                let stop = Arc::clone(&source.stop);
                // The thread waits for it.
                let _ = start.send(source);
                let mut remote = Remote {
                    messages,
                    permits,
                    expected: 0,
                    thread,
                    stop,
                };
                remote.permit(self.queue);
                self.remote = Some(remote);
            }
            Err(_) => {
                self.source = Some(source);
                if let Some(source) = &mut self.source {
                    source.advance();
                }
            }
        }
    }

    /// Waits until the thread has closed the file.
    fn stop_thread(&mut self) {
        if let Some(remote) = self.remote.take() {
            let Remote {
                messages,
                permits,
                thread,
                stop,
                ..
            } = remote;
            stop.store(true, Ordering::Relaxed);
            drop((messages, permits));
            if let Err(panic) = thread.join() {
                std::panic::resume_unwind(panic);
            }
        }
    }

    /// The next entities, `None` at the end of the file.
    pub fn read(&mut self) -> Result<Option<Buffer>> {
        loop {
            match self.read_piece()? {
                Some(Piece::Buffer(buffer)) => return Ok(Some(buffer)),
                Some(Piece::Block(_)) => {}
                None => return Ok(None),
            }
        }
    }

    pub(crate) fn read_piece(&mut self) -> Result<Option<Piece>> {
        if self.status != Status::Okay {
            return Err(Error::new(
                "Can not read from reader when in status 'closed', 'eof', or 'error'",
            ));
        }
        if self.types == EntityBits::NOTHING {
            self.status = Status::Eof;
            return Ok(None);
        }
        loop {
            if let Some(buffer) = self.buffers.find(|buffer| !buffer.is_empty()) {
                return Ok(Some(Piece::Buffer(buffer)));
            }
            if let Some(block) = self.block.take() {
                return Ok(Some(Piece::Block(block)));
            }
            let item = self.next_item();
            match item.and_then(|item| item.map(Item::wait).transpose()) {
                Ok(Some(Decoded { buffers, block })) => {
                    self.block = block;
                    let size: usize = buffers.iter().map(|buffer| buffer.size).sum();
                    self.more = if size < SMALL_ITEM_SIZE {
                        self.most_more.min(self.more + 1)
                    } else {
                        0
                    };
                    self.buffers = buffers.into_iter();
                }
                Ok(None) => {
                    self.status = Status::Eof;
                    return Ok(None);
                }
                Err(error) => {
                    self.status = Status::Error;
                    return Err(error);
                }
            }
        }
    }

    /// The size of the file, 0 when it is unknown.
    pub fn file_size(&self) -> u64 {
        self.file_size
    }

    /// The bytes read so far.
    pub fn offset(&self) -> u64 {
        self.offset
    }

    pub fn close(mut self) -> Result<()> {
        // Closes the pipe, so that the other program does not wait for a
        // reader.
        self.source = None;
        let Some(mut child) = self.child.take() else {
            return Ok(());
        };
        self.stop_thread();
        match child.wait() {
            Ok(status) if status.success() => Ok(()),
            Ok(_) => Err(Error::new("subprocess returned error: Success")),
            Err(e) => Err(Error::system("subprocess returned error", &e)),
        }
    }
}

impl Remote {
    /// Lets the thread go on until this many items wait. One more is ready to
    /// follow them.
    fn permit(&mut self, waiting: usize) {
        while self.expected <= waiting {
            // The thread has ended when nobody gets it.
            let _ = self.permits.send(());
            self.expected += 1;
        }
    }
}

impl Source {
    /// Reads and parses the next part of the file.
    fn advance(&mut self) {
        self.chunk.clear();
        let result = match &mut self.input {
            Input::Plain(input) => {
                let result = input
                    .take(self.chunk_size as u64)
                    .read_to_end(&mut self.chunk);
                self.offset += self.chunk.len() as u64;
                result
                    .map(|length| length == self.chunk_size)
                    .map_err(|e| Error::system("Read failed", &e))
            }
            Input::Packed(input) => {
                let result = input.read(&mut self.chunk, self.chunk_size);
                self.offset = input.offset();
                result
            }
        };
        match result {
            Ok(has_more) => self.done = !has_more,
            Err(error) => {
                self.error = Some(error);
                self.done = true;
                return;
            }
        }
        let parser = &mut self.parser;
        match parser.feed(&self.chunk, self.done, &mut self.output) {
            Ok(()) if self.done => {
                let last = self.output.finish();
                self.output.full.extend(last.map(Item::Buffer));
            }
            Ok(()) => {}
            Err(error) => {
                self.error = Some(error);
                self.done = true;
            }
        }
    }

    /// Reads the file to the end or until the rest is not needed.
    fn send_all(mut self, permits: &Receiver<()>, sender: &Sender<Message>) {
        loop {
            while let Some(item) = self.output.full.pop_front() {
                if permits.recv().is_err() || sender.send((Ok(item.start()), self.offset)).is_err()
                {
                    return;
                }
            }
            if let Some(error) = self.error.take() {
                let _ = sender.send((Err(error), self.offset));
                return;
            }
            if self.done || self.stop.load(Ordering::Relaxed) {
                return;
            }
            self.advance();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::{Data, Object};
    use crate::output;

    const OPL: &str = "n1 v2 dD c3 t2015-01-01T00:00:00Z i4 ua%20%b Tk=v,a%3d%b= x1.5e1 y-2\n\
                       w1 v1 dV c1 t i0 u T Nn1x1y2,n-2x3y4\r\n\
                       r1 v1 dV c1 t i0 u T Mn1@,w2@in%2c%ner,r3@x\n\
                       c1 k2 s2015-01-01T00:00:00Z e d3 i4 uu x1 y2 X3 Y4 Ta=b\n";
    const XML: &str = "<?xml version='1.0' encoding='UTF-8'?><!DOCTYPE osm [<!ELEMENT a ANY>]>\n\
                       <osmChange version=\"0.6\"><bounds minlon='1' minlat='1' maxlon='2' maxlat='2'/>\
                       <!-- c --><create><node id='1' version='1' lat='1.5' lon='2'>\
                       <tag k='a&amp;&#228;' v='\u{e4}'/></node></create><delete>\
                       <way id='-1' visible='true'><nd ref='1'/></way><relation id='3'>\
                       <member type='way' ref='1' role=''/></relation></delete>\
                       <changeset id='1' created_at='2015-01-01T00:00:00Z' comments_count='1'>\
                       <discussion><comment uid='1' user='u' date='2015-01-01T00:00:00Z'>\
                       <text><![CDATA[x]]> y</text></comment></discussion></changeset></osmChange>";

    /// Reads damaged files and writes what is left. Nothing may panic.
    #[test]
    fn damaged_files() {
        let formats = [
            "opl",
            "osc",
            "osh",
            "debug,color=true,add_crc32=true",
            "ids",
            "pbf,pbf_compression=none",
            "osh.pbf,pbf_dense_nodes=false,locations_on_ways=true",
        ];
        let mut formats = formats.map(|f| output::create(&File::new(b"", f.as_bytes())).unwrap());
        let mut state = 1u32;
        let mut random = |limit: usize| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as usize % limit
        };
        for round in 0..20_000 {
            let is_xml = round % 2 == 0;
            let mut data = if is_xml { XML } else { OPL }.as_bytes().to_vec();
            let changes = if round < 2 { 0 } else { random(4) };
            for _ in 0..changes {
                let at = random(data.len());
                match random(4) {
                    0 => data[at] = random(256) as u8,
                    1 => data[at] = b"<>&;'\"%=,- 9]\n"[random(14)],
                    2 => {
                        data.remove(at);
                    }
                    _ => {
                        let part = data[at..data.len().min(at + 1 + random(30))].to_vec();
                        let to = random(data.len());
                        data.splice(to..to, part);
                    }
                }
            }
            let types = EntityBits::ALL;
            let mut out = Output::new(types, round % 3 == 2);
            let mut parser: Box<dyn Parser> = if is_xml {
                Box::new(XmlParser::new(types))
            } else {
                Box::new(OplParser::default())
            };
            let middle = random(data.len());
            let _ = parser
                .feed(&data[..middle], false, &mut out)
                .and_then(|()| parser.feed(&data[middle..], true, &mut out));
            if round < 2 {
                assert_eq!(out.buffer.entities.len(), 4);
            }
            let last = out.finish().map(Item::Buffer);
            for buffer in out
                .full
                .into_iter()
                .chain(last)
                .flat_map(|i| i.wait().unwrap().buffers)
            {
                for format in &mut formats {
                    let _ = format.buffer(&buffer, &mut Vec::new());
                }
            }
        }
    }

    /// The file data-n5w1r3.osm.o5m of the original.
    const O5M: &[u8] = &[
        0xff, 0xe0, 0x04, 0x6f, 0x35, 0x6d, 0x32, 0xff, 0x10, 0x18, 0x14, 0x01, 0x80, 0xea, 0x9a,
        0xac, 0x0a, 0x02, 0x00, 0x01, 0x00, 0x74, 0x65, 0x73, 0x74, 0x00, 0x80, 0xda, 0xc4, 0x09,
        0x80, 0xda, 0xc4, 0x09, 0x10, 0x09, 0x02, 0x01, 0x00, 0x00, 0x01, 0x80, 0x89, 0x7a, 0x00,
        0x10, 0x09, 0x02, 0x01, 0x00, 0x00, 0x01, 0x80, 0x89, 0x7a, 0x00, 0x10, 0x09, 0x02, 0x01,
        0x00, 0x00, 0x01, 0x80, 0x89, 0x7a, 0x00, 0x10, 0x09, 0x02, 0x01, 0x00, 0x00, 0x01, 0x80,
        0x89, 0x7a, 0x00, 0xff, 0x11, 0x24, 0x28, 0x01, 0x80, 0xea, 0x9a, 0xac, 0x0a, 0x02, 0x00,
        0x01, 0x00, 0x74, 0x65, 0x73, 0x74, 0x00, 0x02, 0x14, 0x02, 0x00, 0x68, 0x69, 0x67, 0x68,
        0x77, 0x61, 0x79, 0x00, 0x70, 0x72, 0x69, 0x6d, 0x61, 0x72, 0x79, 0x00, 0xff, 0x12, 0x24,
        0x3c, 0x01, 0x80, 0xea, 0x9a, 0xac, 0x0a, 0x02, 0x00, 0x01, 0x00, 0x74, 0x65, 0x73, 0x74,
        0x00, 0x08, 0x14, 0x00, 0x30, 0x6e, 0x6f, 0x6e, 0x65, 0x00, 0x00, 0x74, 0x79, 0x70, 0x65,
        0x00, 0x74, 0x65, 0x73, 0x74, 0x00, 0x12, 0x2d, 0x02, 0x01, 0x00, 0x00, 0x03, 0x15, 0x28,
        0x00, 0x31, 0x66, 0x72, 0x6f, 0x6d, 0x00, 0x02, 0x00, 0x30, 0x76, 0x69, 0x61, 0x00, 0x04,
        0x00, 0x31, 0x74, 0x6f, 0x00, 0x00, 0x74, 0x79, 0x70, 0x65, 0x00, 0x72, 0x65, 0x73, 0x74,
        0x72, 0x69, 0x63, 0x74, 0x69, 0x6f, 0x6e, 0x00, 0x12, 0x1d, 0x02, 0x01, 0x00, 0x00, 0x07,
        0x08, 0x3c, 0x00, 0x32, 0x6e, 0x6f, 0x6e, 0x65, 0x00, 0x00, 0x74, 0x65, 0x73, 0x74, 0x00,
        0x72, 0x65, 0x6c, 0x69, 0x6e, 0x72, 0x65, 0x6c, 0x00, 0xfe,
    ];
    /// 30 lines with a node and one with a way.
    const BZIP2: &[u8] = &[
        0x42, 0x5a, 0x68, 0x39, 0x31, 0x41, 0x59, 0x26, 0x53, 0x59, 0x1f, 0xf8, 0xd2, 0x43, 0x00,
        0x00, 0x7c, 0x5d, 0x80, 0x00, 0x10, 0x40, 0x04, 0x20, 0x00, 0x00, 0x01, 0x00, 0x01, 0x01,
        0xe0, 0x20, 0x00, 0x54, 0x40, 0x0c, 0x06, 0xf5, 0x54, 0xf4, 0x26, 0xc9, 0xa2, 0x0e, 0x64,
        0x17, 0x50, 0x5c, 0x19, 0x05, 0x76, 0xee, 0x0c, 0xd4, 0x15, 0xf4, 0x81, 0x8b, 0xb9, 0x22,
        0x9c, 0x28, 0x48, 0x0f, 0xfc, 0x69, 0x21, 0x80,
    ];

    fn unpack(mut input: impl Unpack) -> Result<Vec<u8>> {
        let mut data = Vec::new();
        while input.read(&mut data, 100)? {}
        Ok(data)
    }

    fn parse(parser: &mut dyn Parser, data: &[u8], middle: usize) -> Result<Vec<Entity>> {
        let mut out = Output::new(EntityBits::ALL, false);
        parser.feed(&data[..middle], false, &mut out)?;
        parser.feed(&data[middle..], true, &mut out)?;
        let last = out.finish().map(Item::Buffer);
        let mut entities = Vec::new();
        for item in out.full.into_iter().chain(last) {
            entities.extend(item.wait()?.buffers.into_iter().flat_map(|b| b.entities));
        }
        Ok(entities)
    }

    fn pbf(format: &[u8], entities: &[Entity]) -> Vec<u8> {
        let mut buffer = Buffer::new(BUFFER_SIZE);
        buffer.entities = entities.to_vec();
        let mut format = output::create(&File::new(b"", format)).unwrap();
        let mut data = Vec::new();
        format.header(&Header::default(), &mut data).unwrap();
        format.buffer(&buffer, &mut data).unwrap();
        format.end(&mut data).unwrap();
        data
    }

    #[test]
    fn contents_that_are_not_needed_still_count() {
        let entities = parse(&mut OplParser::default(), OPL.as_bytes(), 0).unwrap();
        let data = pbf(b"pbf", &entities[..3]);
        let read = |options| {
            let mut out = Output::new(EntityBits::ALL, false);
            let mut parser = PbfParser::new(options);
            parser.feed(&data, true, &mut out).unwrap();
            let items = out.full.into_iter();
            let mut buffers: Vec<_> = items
                .flat_map(|item| item.wait().unwrap().buffers)
                .collect();
            buffers.retain(|buffer| !buffer.is_empty());
            buffers
        };
        let all = read(ReaderOptions::default());
        let few = read(ReaderOptions {
            tags: EntityBits::NOTHING,
            members: false,
            ..ReaderOptions::default()
        });
        assert_eq!(all.len(), few.len());
        let mut changed = 0;
        for (all, few) in all.iter().zip(&few) {
            assert_eq!((all.size, all.capacity), (few.size, few.capacity));
            for (all, few) in all.entities.iter().zip(&few.entities) {
                let Entity::Object(mut expected) = all.clone() else {
                    panic!("no object");
                };
                expected.tags.clear();
                match &mut expected.data {
                    Data::Node(_) => {}
                    Data::Way(nodes) => **nodes = Vec::new(),
                    Data::Relation(members) => **members = Vec::new(),
                }
                let expected = Entity::Object(expected);
                assert_eq!(&expected, few);
                changed += usize::from(&expected != all);
            }
        }
        // Every object has tags or members.
        assert_eq!(changed, 3);
    }

    #[test]
    fn a_filter_keeps_the_ends_of_a_block() {
        let read = |ids: &[i64], filter: &Filter| -> Vec<(i64, bool)> {
            let line = |id| format!("n{id} v1 dV c1 t i0 u Ta=b x1 y{id}\n");
            let text: String = ids.iter().map(line).collect();
            let entities = parse(&mut OplParser::default(), text.as_bytes(), 0).unwrap();
            let mut parser = PbfParser::new(ReaderOptions::default());
            parser.filter = Some(filter.clone());
            let found = parse(&mut parser, &pbf(b"pbf", &entities), 0).unwrap();
            // The id and whether all the contents are there.
            let object = |entity: &Entity| match entity {
                Entity::Object(object) => (object.id, entities.contains(entity)),
                _ => panic!("no object"),
            };
            found.iter().map(object).collect()
        };
        let is_needed = |object: &Candidate| object.location.y == 40_000_000;
        let (any, sorted) = (Filter::new(is_needed), Filter::for_sorted(is_needed));
        let ids = [1, 2, 3, 4, 5];
        assert_eq!(read(&ids, &any), [(1, true), (4, true)]);
        assert_eq!(read(&ids, &sorted), [(1, true), (4, true), (5, false)]);
        assert_eq!(read(&ids[..4], &sorted), [(1, true), (4, true)]);
        let ids = [1, 3, 2, 4, 5];
        assert_eq!(read(&ids, &any), [(1, true), (4, true)]);
        assert_eq!(read(&ids, &sorted), ids.map(|id| (id, true)));
    }

    /// Every other group of three blocks becomes small, so the number of those
    /// that wait changes.
    #[test]
    fn blocks_keep_their_order() {
        let is_needed = |id: i64| id % 8000 == 1 || (id - 1) / 24_000 % 2 == 1;
        let open = |data: &[u8]| {
            let mut parser = PbfParser::new(ReaderOptions::default());
            parser.filter = Some(Filter::new(move |object| is_needed(object.id)));
            let source = Source {
                input: Input::Plain(Box::new(io::Cursor::new(data.to_vec()))),
                parser: Box::new(parser),
                output: Output::new(EntityBits::ALL, false),
                offset: 0,
                done: false,
                error: None,
                chunk: Vec::new(),
                chunk_size: 1000,
                stop: Arc::default(),
            };
            Reader {
                source: Some(Box::new(source)),
                remote: None,
                child: None,
                types: EntityBits::ALL,
                header: None,
                buffers: Vec::new().into_iter(),
                block: None,
                file_size: 0,
                offset: 0,
                status: Status::Okay,
                queue: 1,
                more: 0,
                most_more: 5,
            }
        };
        let read_all = |mut reader: Reader| {
            let mut ids = Vec::new();
            loop {
                match reader.read() {
                    Ok(Some(buffer)) => ids.extend(buffer.entities.iter().map(|entity| {
                        let Entity::Object(object) = entity else {
                            panic!("no object");
                        };
                        object.id
                    })),
                    Ok(None) => return (ids, String::new()),
                    Err(error) => return (ids, error.to_string()),
                }
            }
        };
        let node = |id| {
            let mut object = Object::new(Data::Node(Location { x: 1, y: 2 }));
            object.id = id;
            Entity::Object(object)
        };
        let entities: Vec<_> = (1..=100_000).map(node).collect();
        let data = pbf(b"pbf,pbf_compression=none", &entities);
        let needed = |last| (1..=last).filter(|&id| is_needed(id)).collect::<Vec<_>>();
        assert_eq!(read_all(open(&data)), (needed(100_000), String::new()));
        // An error comes after the blocks before it.
        let (ids, error) = read_all(open(&data[..data.len() - 1]));
        assert_eq!(ids, needed(96_000));
        assert_eq!(error, "PBF error: unexpected EOF");
        // The thread ends when nobody needs the rest.
        let mut reader = open(&data);
        reader.read().unwrap();
        reader.stop_thread();
    }

    /// An error at the end of a read belongs to this read, a later one to the
    /// next read.
    #[test]
    fn errors_at_the_end_of_a_read() {
        let mut gzip = Vec::new();
        crate::gzip::GzipWriter::new().write(O5M, true, &mut gzip);
        let last = gzip.len() - 1;
        gzip[last] ^= 1;
        let mut bzip2 = BZIP2.to_vec();
        // The checksum of the block.
        bzip2[10] ^= 1;
        // A block with 40,000 bytes and one of an unknown type.
        let mut long = vec![31, 139, 8, 0, 0, 0, 0, 0, 0, 3, 0, 0x40, 0x9c, 0xbf, 0x63];
        long.resize(long.len() + 40_000, b'a');
        long.push(7);
        let first = |mut input: Box<dyn Unpack>, limit| {
            let mut data = Vec::new();
            input.read(&mut data, limit).map(|_| data.len()).ok()
        };
        let (o5m, text) = (O5M.len(), 370);
        // The original unpacks the first 16 KiB at once.
        for (limit, expected) in [(o5m - 1, None), (o5m, None)] {
            let input = GzipReader::new(io::Cursor::new(gzip.clone()), 3);
            assert_eq!(first(Box::new(input), limit), expected);
        }
        for (limit, expected) in [(text - 1, Some(text - 1)), (text, None)] {
            let input = Bzip2Reader::new(io::Cursor::new(bzip2.clone()));
            assert_eq!(first(Box::new(input), limit), expected);
        }
        for (limit, expected) in [
            (30_000, Some(30_000)),
            (39_999, Some(39_999)),
            (40_000, None),
        ] {
            let input = GzipReader::new(io::Cursor::new(long.clone()), 3);
            assert_eq!(first(Box::new(input), limit), expected);
        }
    }

    /// The same as `damaged_files` for the binary formats.
    #[test]
    fn damaged_binary_files() {
        let entities = parse(&mut O5mParser::default(), O5M, 50).unwrap();
        assert_eq!(entities.len(), 9);
        let mut files = vec![O5M.to_vec(), BZIP2.to_vec(), Vec::new()];
        crate::gzip::GzipWriter::new().write(O5M, true, &mut files[2]);
        for format in [
            &b"osh.pbf,pbf_compression=none"[..],
            b"osh.pbf,pbf_compression=none,pbf_dense_nodes=false",
            b"pbf",
        ] {
            let data = pbf(format, &entities);
            let mut parser = PbfParser::new(ReaderOptions::default());
            assert_eq!(parse(&mut parser, &data, 30).unwrap(), entities);
            files.push(data);
        }
        assert_eq!(unpack(Bzip2Reader::new(BZIP2)).unwrap().len(), 370);
        assert_eq!(unpack(GzipReader::new(&files[2][..], 3)).unwrap(), O5M);
        let mut state = 1u32;
        let mut random = |limit: usize| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as usize % limit
        };
        for round in 0..60_000 {
            let kind = round % files.len();
            let mut data = files[kind].clone();
            for _ in 0..=random(3) {
                let at = random(data.len());
                match random(5) {
                    0 => data[at] = random(256) as u8,
                    1 => data[at] ^= 1 << random(8),
                    2 => data.truncate(at + 1),
                    3 => data[at] = [0, 1, 0x7f, 0x80, 0xff][random(5)],
                    _ => {
                        data.remove(at);
                        data.push(0);
                    }
                }
            }
            let middle = random(data.len());
            let _ = match kind {
                0 => parse(&mut O5mParser::default(), &data, middle).map(|_| ()),
                1 => unpack(Bzip2Reader::new(&data[..])).map(|_| ()),
                2 => unpack(GzipReader::new(&data[..], 3)).map(|_| ()),
                _ => {
                    let read = |filter| {
                        let mut parser = PbfParser::new(ReaderOptions::default());
                        parser.filter = filter;
                        let result = parse(&mut parser, &data, middle);
                        result.map_or_else(|e| e.to_string(), |_| String::new())
                    };
                    // Errors in objects that are not needed count as well.
                    let expected = read(None);
                    assert_eq!(read(Some(Filter::new(|_| false))), expected);
                    assert_eq!(read(Some(Filter::for_sorted(|_| false))), expected);
                    Ok(())
                }
            };
        }
    }
}
