// Ported from io/writer.hpp of libosmium.
//
// Copyright 2013-2026 Jochen Topf <jochen@topf.org> and others (see README).
//
// Distributed under the Boost Software License, Version 1.0.
// The full text is in LICENSE.txt.
//! Writes OSM files.

use crate::buffer::Buffer;
use crate::bzip2_output::Bzip2Writer;
use crate::error::{Error, Result};
use crate::file::{self, Compression, File};
use crate::gzip::GzipWriter;
use crate::header::Header;
use crate::object::{Diff, Entity, Object};
use crate::output::{self, OutputFormat};
use crate::parallel::{Pool, Task};
use crate::pbf_block::PbfBlock;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

const BUFFER_SIZE: usize = 10 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Default)]
pub struct WriterOptions {
    /// Allows replacing a file.
    pub overwrite: bool,
    /// Waits until the file is on the disk.
    pub fsync: bool,
}

enum Compressor {
    None,
    Gzip(Box<GzipWriter>),
    Bzip2(Box<Bzip2Writer>),
}

impl Compressor {
    fn new(compression: Compression) -> Self {
        match compression {
            Compression::None => Self::None,
            Compression::Gzip => Self::Gzip(Box::new(GzipWriter::new())),
            Compression::Bzip2 => Self::Bzip2(Box::new(Bzip2Writer::new())),
        }
    }

    /// Returns the compressed text.
    fn pack(&mut self, text: Vec<u8>, last: bool) -> Vec<u8> {
        let mut packed = Vec::new();
        match self {
            Self::None => return text,
            Self::Gzip(gzip) => gzip.write(&text, last, &mut packed),
            Self::Bzip2(bzip2) => bzip2.write(&text, last, &mut packed),
        }
        packed
    }
}

/// Compresses a part of the file while the next one is prepared.
struct Packer {
    /// Without one the parts are compressed at once.
    thread: Option<Pool>,
    /// Missing while a task has it.
    compressor: Option<Compressor>,
    task: Option<Task<(Compressor, Vec<u8>)>>,
    /// The previous part when there is no thread.
    packed: Vec<u8>,
}

impl Packer {
    fn new(compressor: Compressor, thread: Option<Pool>) -> Self {
        Self {
            thread,
            compressor: Some(compressor),
            task: None,
            packed: Vec::new(),
        }
    }

    /// Waits for the previous part and returns it.
    fn wait(&mut self) -> Vec<u8> {
        let Some(task) = self.task.take() else {
            return std::mem::take(&mut self.packed);
        };
        let (compressor, packed) = task.wait();
        self.compressor = Some(compressor);
        packed
    }

    fn start(&mut self, text: Vec<u8>, last: bool) {
        let Some(mut compressor) = self.compressor.take() else {
            return;
        };
        let Some(thread) = &self.thread else {
            self.packed = compressor.pack(text, last);
            self.compressor = Some(compressor);
            return;
        };
        self.task = Some(thread.run(move || {
            let packed = compressor.pack(text, last);
            (compressor, packed)
        }));
    }
}

/// Opens a file for writing.
pub fn create_file(name: &[u8], overwrite: bool) -> Result<fs::File> {
    let mut open = fs::OpenOptions::new();
    open.write(true);
    if overwrite {
        open.create(true).truncate(true);
    } else {
        open.create_new(true);
    }
    let opened = open.open(file::path(name));
    opened.map_err(|e| Error::system([b"Open failed for '", name, b"'"].concat(), &e))
}

/// Opens a file again to write at its end.
fn reopen(path: &Path) -> io::Result<fs::File> {
    fs::OpenOptions::new().append(true).open(path)
}

enum Sink {
    File(fs::File),
    /// A file that is open only while something is written.
    Closed(PathBuf),
    Other(Box<dyn Write>),
}

impl Sink {
    fn write(&mut self, data: &[u8]) -> Result<()> {
        let result = match self {
            Self::File(file) => file.write_all(data),
            Self::Closed(_) if data.is_empty() => Ok(()),
            Self::Closed(path) => reopen(path).and_then(|mut file| file.write_all(data)),
            Self::Other(other) => other.write_all(data),
        };
        result.map_err(|e| Error::system("Write failed", &e))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Status {
    Okay,
    Error,
    Closed,
}

/// Closes the file when it is dropped, but then errors get lost.
pub struct Writer {
    format: Box<dyn OutputFormat>,
    /// Missing for files without compression and when nothing more can be
    /// written.
    packer: Option<Packer>,
    sink: Sink,
    /// Writing has failed.
    is_broken: bool,
    /// An error in the text of a block. It is returned with the next block or
    /// at the end.
    failed: Option<Error>,
    fsync: bool,
    header: Header,
    header_written: bool,
    buffer: Buffer,
    text: Vec<u8>,
    written: u64,
    status: Status,
}

impl Writer {
    pub fn new(file: &File, header: Header, options: WriterOptions) -> Result<Self> {
        Self::open(file, header, options, false)
    }

    /// Like `new`, but the file is open only while something is written, and
    /// no thread is used for its compression. This allows more files than a
    /// process can have open at the same time.
    pub fn one_of_many(file: &File, header: Header, options: WriterOptions) -> Result<Self> {
        Self::open(file, header, options, true)
    }

    fn open(file: &File, header: Header, options: WriterOptions, is_closed: bool) -> Result<Self> {
        file.check()?;
        let format = output::create(file)?;
        let compressor = Compressor::new(file.compression);
        let sink = if file.filename.is_empty() {
            Sink::Other(Box::new(io::stdout()))
        } else {
            let created = create_file(&file.filename, options.overwrite)?;
            if is_closed {
                Sink::Closed(file::path(&file.filename))
            } else {
                Sink::File(created)
            }
        };
        Ok(Self::with_sink(
            format,
            compressor,
            sink,
            header,
            options.fsync,
        ))
    }

    /// Writes to `output`. Only the format is taken from the file.
    pub fn to(file: &File, header: Header, output: Box<dyn Write>) -> Result<Self> {
        file.check()?;
        let format = output::create(file)?;
        let sink = Sink::Other(output);
        let compressor = Compressor::new(file.compression);
        Ok(Self::with_sink(format, compressor, sink, header, false))
    }

    fn with_sink(
        format: Box<dyn OutputFormat>,
        compressor: Compressor,
        sink: Sink,
        header: Header,
        fsync: bool,
    ) -> Self {
        Self {
            format,
            packer: match compressor {
                Compressor::None => None,
                _ => {
                    let has_thread = !matches!(sink, Sink::Closed(_));
                    Some(Packer::new(compressor, has_thread.then(|| Pool::new(1))))
                }
            },
            sink,
            is_broken: false,
            failed: None,
            fsync,
            header,
            header_written: false,
            buffer: Buffer::new(BUFFER_SIZE),
            text: Vec::new(),
            written: 0,
            status: Status::Okay,
        }
    }

    /// Replaces the header. Has no effect after the first data.
    pub fn set_header(&mut self, header: Header) {
        self.header = header;
    }

    /// Runs a step. After an error nothing more is written.
    fn step(&mut self, step: impl FnOnce(&mut Self) -> Result<()>) -> Result<()> {
        if self.status != Status::Okay {
            return Err(Error::new(
                "Can not write to writer when in status 'closed' or 'error'",
            ));
        }
        let result = step(self);
        if result.is_err() {
            self.status = Status::Error;
            self.give_up();
        }
        result
    }

    /// What came before an error is still written.
    fn give_up(&mut self) {
        self.format.give_up(&mut self.text);
        let _ = self.send(true);
    }

    /// Returns the error of an earlier block.
    fn check(&mut self) -> Result<()> {
        self.failed.take().map_or(Ok(()), Err)
    }

    fn send(&mut self, last: bool) -> Result<()> {
        if self.is_broken {
            return Ok(());
        }
        let Some(packer) = &mut self.packer else {
            let result = self.sink.write(&self.text);
            self.is_broken = result.is_err();
            self.written += self.text.len() as u64;
            self.text.clear();
            return result;
        };
        let mut packed = packer.wait();
        packer.start(std::mem::take(&mut self.text), last);
        if last {
            packed.extend(packer.wait());
        }
        let result = self.sink.write(&packed);
        self.is_broken = result.is_err();
        if last || self.is_broken {
            self.packer = None;
        }
        self.written += packed.len() as u64;
        result
    }

    fn write_header(&mut self) -> Result<()> {
        if self.header_written {
            return Ok(());
        }
        if self.header.options.get("generator").is_empty() {
            let generator = format!("libosmium/{}", crate::LIBOSMIUM_VERSION);
            self.header.options.set(b"generator", generator.as_bytes());
        }
        self.header_written = true;
        self.format.header(&self.header, &mut self.text)?;
        self.send(false)
    }

    fn write_entities(&mut self, buffer: &Buffer) -> Result<()> {
        if self.failed.is_some() {
            return Ok(());
        }
        if let Err(error) = self.format.buffer(buffer, &mut self.text) {
            self.give_up();
            self.is_broken = true;
            self.failed = Some(error);
            return Ok(());
        }
        self.send(false)
    }

    fn do_flush(&mut self) -> Result<()> {
        self.write_header()?;
        self.check()?;
        if self.buffer.is_empty() {
            return Ok(());
        }
        let buffer = self.buffer.take();
        self.write_entities(&buffer)
    }

    /// Writes the single entities that still wait, then the buffer. An error in
    /// the text of the buffer is returned by the next call or by `close`.
    pub fn write(&mut self, buffer: &Buffer) -> Result<()> {
        self.step(|writer| {
            writer.do_flush()?;
            writer.write_entities(buffer)
        })
    }

    /// Whether `write_object` can be used.
    pub fn takes_objects(&self) -> bool {
        self.format.takes_objects()
    }

    /// Writes an object without a copy of it. Only some formats can do this.
    pub fn write_object(&mut self, object: &Object) -> Result<()> {
        self.step(|writer| {
            writer.do_flush()?;
            writer.format.add_object(object, &mut writer.text);
            if writer.text.is_empty() {
                return Ok(());
            }
            writer.send(false)?;
            writer.free_memory();
            Ok(())
        })
    }

    /// Writes a block as it is in another PBF file. The caller must know that
    /// the options for the output fit its contents.
    pub fn write_block(&mut self, block: &PbfBlock) -> Result<()> {
        self.step(|writer| {
            writer.do_flush()?;
            writer.check()?;
            if !writer.format.add_blob(&block.blob, &mut writer.text) {
                return Err(Error::new("Only PBF files have blocks"));
            }
            writer.send(false)
        })
    }

    /// Starts to pack the last objects, so that `close` has less to wait for.
    /// Writes nothing.
    pub fn prepare_close(&mut self) {
        if self.status == Status::Okay {
            self.format.prepare_end(&mut self.text);
        }
    }

    /// Frees memory that is only kept to make the next `write` faster.
    pub fn free_memory(&mut self) {
        if self.text.is_empty() {
            self.text = Vec::new();
        }
    }

    /// Writes a single entity, usually later together with others.
    pub fn write_entity(&mut self, entity: Entity) -> Result<()> {
        self.write_with(entity, None)
    }

    /// Like `write_entity` with the difference to another file. Either all
    /// entities of a file have one or none of them do.
    pub fn write_compared(&mut self, entity: Entity, diff: Diff) -> Result<()> {
        self.write_with(entity, Some(diff))
    }

    fn write_with(&mut self, entity: Entity, diff: Option<Diff>) -> Result<()> {
        self.step(|writer| {
            if entity.buffer_size() > BUFFER_SIZE {
                writer.do_flush()?;
                return Err(Error::new("Osmium buffer is full"));
            }
            let full = writer.buffer.push(entity);
            writer.buffer.diffs.extend(diff);
            let Some(full) = full else {
                return Ok(());
            };
            writer.write_header()?;
            writer.check()?;
            writer.write_entities(&full)
        })
    }

    fn finish(&mut self) -> Result<()> {
        self.step(|writer| {
            writer.do_flush()?;
            writer.check()?;
            writer.format.end(&mut writer.text)?;
            writer.send(true)?;
            match &mut writer.sink {
                Sink::File(file) if writer.fsync => file
                    .sync_all()
                    .map_err(|e| Error::system("Fsync failed", &e)),
                Sink::Closed(path) if writer.fsync => reopen(path)
                    .and_then(|file| file.sync_all())
                    .map_err(|e| Error::system("Fsync failed", &e)),
                Sink::File(_) | Sink::Closed(_) => Ok(()),
                Sink::Other(other) => other.flush().map_err(|e| Error::system("Write failed", &e)),
            }
        })?;
        self.status = Status::Closed;
        Ok(())
    }

    /// Finishes the file and returns the number of bytes in it.
    pub fn close(mut self) -> Result<u64> {
        self.finish()?;
        Ok(self.written)
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        if self.status == Status::Okay {
            let _ = self.finish();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bzip2::Bzip2Reader;
    use crate::gzip::{GzipReader, Unpack};
    use crate::location::Location;
    use crate::object::{Data, NodeRef, Object};
    use std::cell::RefCell;
    use std::rc::Rc;

    struct Shared(Rc<RefCell<Vec<u8>>>);

    impl Write for Shared {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            self.0.borrow_mut().extend_from_slice(data);
            Ok(data.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn node(id: i64, user: &[u8]) -> Entity {
        let mut object = Object::new(Data::Node(Location::default()));
        object.id = id;
        object.user = user.into();
        Entity::Object(object)
    }

    fn is_text_error<T>(result: Result<T>) -> bool {
        result.is_err_and(|error| error.message.ends_with(b"Unicode codepoint"))
    }

    #[test]
    fn everything_before_an_error_is_written() {
        let buffer = |id, user: &[u8]| {
            let mut buffer = Buffer::new(BUFFER_SIZE);
            assert!(buffer.push(node(id, user)).is_none());
            buffer
        };
        for (format, end) in ["opl", "opl.gz", "opl.bz2"]
            .into_iter()
            .flat_map(|format| ["write", "close", "drop"].map(|end| (format, end)))
        {
            let out = Rc::new(RefCell::new(Vec::new()));
            let file = File::new(b"", format.as_bytes());
            let output = Box::new(Shared(out.clone()));
            let mut writer = Writer::to(&file, Header::default(), output).unwrap();
            writer.write(&buffer(1, b"a")).unwrap();
            writer.write(&buffer(2, b"b")).unwrap();
            // The next step returns the error.
            writer.write(&buffer(3, b"\xff")).unwrap();
            match end {
                "write" => {
                    assert!(is_text_error(writer.write(&buffer(4, b"d"))));
                    let closed = writer.write(&buffer(5, b"e")).unwrap_err();
                    assert!(closed.message.starts_with(b"Can not write to writer"));
                }
                "close" => assert!(is_text_error(writer.close())),
                _ => drop(writer),
            }
            let written = out.take();
            let mut text = Vec::new();
            let has_more = match format {
                "opl.gz" => GzipReader::new(&written[..], 3).read(&mut text, 1000),
                "opl.bz2" => {
                    let mut reader = Bzip2Reader::new(&written[..]);
                    // The second read finds the end of the file.
                    assert!(reader.read(&mut text, 1000).unwrap());
                    reader.read(&mut text, 1000)
                }
                _ => {
                    text = written;
                    Ok(false)
                }
            };
            assert!(!has_more.unwrap());
            let lines: Vec<_> = text.split(|&c| c == b'\n').collect();
            let is_same = lines.len() == 3 && lines[1].starts_with(b"n2 ");
            assert!(is_same, "{format} {end}");
        }
    }

    #[test]
    fn single_objects_give_the_same_file_as_a_buffer() {
        let write = |write: &dyn Fn(&mut Writer, &Buffer)| {
            let out = Rc::new(RefCell::new(Vec::new()));
            let file = File::new(b"", b"pbf");
            let output = Box::new(Shared(out.clone()));
            let mut writer = Writer::to(&file, Header::default(), output).unwrap();
            assert!(writer.takes_objects());
            let mut buffer = Buffer::new(BUFFER_SIZE);
            for id in 1..=20_000 {
                assert!(buffer.push(node(id, b"user")).is_none());
            }
            write(&mut writer, &buffer);
            assert_eq!(writer.close().unwrap(), out.borrow().len() as u64);
            out.take()
        };
        let one_by_one = write(&|writer, buffer| {
            for entity in &buffer.entities {
                if let Entity::Object(object) = entity {
                    writer.write_object(object).unwrap();
                }
            }
            writer.prepare_close();
        });
        assert!(one_by_one == write(&|writer, buffer| writer.write(buffer).unwrap()));
    }

    #[test]
    fn single_entities_have_errors_with_the_next_full_buffer() {
        // Only one of them fits into a buffer.
        let large = |id| node(id, &vec![0xff; BUFFER_SIZE * 2 / 3]);
        for count in 1..=3 {
            let file = File::new(b"", b"opl");
            let output = Box::new(Shared(Rc::default()));
            let mut writer = Writer::to(&file, Header::default(), output).unwrap();
            for id in 1..=count.min(2) {
                writer.write_entity(large(id)).unwrap();
            }
            if count == 3 {
                assert!(is_text_error(writer.write_entity(large(3))));
            } else {
                assert!(is_text_error(writer.close()));
            }
        }
    }

    #[test]
    fn finished_blocks_are_written_after_an_error() {
        let out = Rc::new(RefCell::new(Vec::new()));
        let file = File::new(b"", b"pbf");
        let output = Box::new(Shared(out.clone()));
        let mut writer = Writer::to(&file, Header::default(), output).unwrap();
        // A block has 8,000 objects.
        for id in 1..=20_000 {
            let mut object = Object::new(Data::Node(Location::default()));
            object.id = id;
            writer.write_entity(Entity::Object(object)).unwrap();
        }
        let mut large = Object::new(Data::Way(vec![NodeRef::default(); 1_000_000].into()));
        large.id = 1;
        assert!(writer.write_entity(Entity::Object(large)).is_err());
        drop(writer);
        let written = out.take();
        let blocks = written.windows(7).filter(|text| text == b"OSMData");
        assert_eq!(blocks.count(), 2);
    }
}
