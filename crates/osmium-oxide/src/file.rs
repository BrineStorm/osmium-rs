// Ported from io/file.hpp, io/file_format.hpp and io/file_compression.hpp of libosmium.
//
// Copyright 2013-2026 Jochen Topf <jochen@topf.org> and others (see README).
//
// Distributed under the Boost Software License, Version 1.0.
// The full text is in LICENSE.txt.
//! Names of files and what they say about the format.

use crate::error::{Error, Result};
use crate::options::Options;
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Format {
    #[default]
    Unknown,
    Xml,
    Pbf,
    Opl,
    Json,
    O5m,
    Debug,
    Blackhole,
    Ids,
}

impl Format {
    pub fn name(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Xml => "XML",
            Self::Pbf => "PBF",
            Self::Opl => "OPL",
            Self::Json => "JSON",
            Self::O5m => "O5M",
            Self::Debug => "DEBUG",
            Self::Blackhole => "BLACKHOLE",
            Self::Ids => "IDS",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Compression {
    #[default]
    None,
    Gzip,
    Bzip2,
}

impl Compression {
    pub fn name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Gzip => "gzip",
            Self::Bzip2 => "bzip2",
        }
    }
}

/// The name of a file on this system.
pub fn path(name: &[u8]) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        std::ffi::OsStr::from_bytes(name).into()
    }
    #[cfg(not(unix))]
    String::from_utf8_lossy(name).into_owned().into()
}

#[derive(Clone, Debug, Default)]
pub struct File {
    /// Empty for the standard streams.
    pub filename: Vec<u8>,
    pub options: Options,
    pub format: Format,
    pub compression: Compression,
    pub has_multiple_object_versions: bool,
    format_string: Vec<u8>,
}

/// Splits like `std::getline`, which ignores an empty part at the end.
fn split(text: &[u8], separator: u8) -> Vec<&[u8]> {
    let mut parts: Vec<&[u8]> = text.split(|&c| c == separator).collect();
    if parts.last().is_some_and(|part| part.is_empty()) {
        parts.pop();
    }
    parts
}

impl File {
    /// The format comes from the name when the second argument is empty.
    pub fn new(filename: &[u8], format: &[u8]) -> Self {
        let mut file = Self {
            filename: if filename == b"-" { b"" } else { filename }.to_vec(),
            format_string: format.to_vec(),
            ..Self::default()
        };
        if matches!(file.protocol(), b"http" | b"https") {
            file.format = Format::Xml;
        }
        if format.is_empty() {
            file.detect_format(filename);
        } else {
            file.parse_format(format);
        }
        file
    }

    /// The part of the name before the first colon.
    pub(crate) fn protocol(&self) -> &[u8] {
        let mut parts = self.filename.split(|&c| c == b':');
        parts.next().unwrap_or_default()
    }

    fn parse_format(&mut self, format: &[u8]) {
        let mut options = split(format, b',');
        if let Some(first) = options.first()
            && !first.contains(&b'=')
        {
            self.detect_format(first);
            options.remove(0);
        }
        for option in options {
            self.options.set_pair(option);
        }
        match self.options.get("history") {
            b"true" => self.has_multiple_object_versions = true,
            b"false" => self.has_multiple_object_versions = false,
            _ => {}
        }
    }

    fn detect_format(&mut self, name: &[u8]) {
        let mut suffixes = split(name, b'.');
        self.compression = match suffixes.last() {
            Some(&b"gz") => Compression::Gzip,
            Some(&b"bz2") => Compression::Bzip2,
            _ => self.compression,
        };
        if matches!(suffixes.last(), Some(&(b"gz" | b"bz2"))) {
            suffixes.pop();
        }
        let format = match suffixes.last() {
            Some(&b"pbf") => Format::Pbf,
            Some(&b"xml") => Format::Xml,
            Some(&b"opl") => Format::Opl,
            Some(&b"json") => Format::Json,
            Some(&(b"o5m" | b"o5c")) => Format::O5m,
            Some(&b"debug") => Format::Debug,
            Some(&b"blackhole") => Format::Blackhole,
            Some(&b"ids") => Format::Ids,
            _ => Format::Unknown,
        };
        if format != Format::Unknown {
            self.format = format;
            if suffixes.pop() == Some(b"o5c") {
                self.has_multiple_object_versions = true;
                self.options.set(b"o5c_change_format", b"true");
            }
        }
        let last = suffixes.last().copied().unwrap_or_default();
        if matches!(last, b"osm" | b"osh" | b"osc") {
            if self.format == Format::Unknown {
                self.format = Format::Xml;
            }
            if last != b"osm" {
                self.has_multiple_object_versions = true;
            }
            if last == b"osc" {
                self.options.set(b"xml_change_format", b"true");
            }
        }
    }

    /// Fails when the format is unknown.
    pub fn check(&self) -> Result<()> {
        if self.format != Format::Unknown {
            return Ok(());
        }
        let mut message = b"Could not detect file format".to_vec();
        if !self.format_string.is_empty() {
            message.extend_from_slice(b" from format string '");
            message.extend_from_slice(&self.format_string);
            message.push(b'\'');
        }
        if self.filename.is_empty() {
            message.extend_from_slice(b" for stdin/stdout");
        } else {
            message.extend_from_slice(b" for filename '");
            message.extend_from_slice(&self.filename);
            message.push(b'\'');
        }
        message.push(b'.');
        Err(Error::new(message))
    }

    /// The error for a format that cannot be read or written.
    pub(crate) fn unsupported(&self, action: &str) -> Error {
        Error::parts(&[
            b"Can not open file '",
            &self.filename,
            b"' with type '",
            self.format.name().as_bytes(),
            b"'. No support for ",
            action.as_bytes(),
            b" this format in this program.",
        ])
    }

    /// The size on disk, 0 for the standard streams.
    pub fn size(&self) -> Result<u64> {
        if self.filename.is_empty() {
            return Ok(0);
        }
        let metadata = std::fs::metadata(path(&self.filename));
        metadata.map(|m| m.len()).map_err(|e| {
            let what = [
                b"Could not get file size of file '",
                &self.filename[..],
                b"'",
            ];
            Error::system(what.concat(), &e)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The cases are based on test_file_formats.cpp.
    #[test]
    fn formats() {
        let check = |name: &str, format: &str, expected: Format, compression, multiple| {
            let file = File::new(name.as_bytes(), format.as_bytes());
            assert_eq!(file.format, expected, "{name} {format}");
            assert_eq!(file.compression, compression, "{name} {format}");
            assert_eq!(file.has_multiple_object_versions, multiple);
        };
        let none = Compression::None;
        check("", "", Format::Unknown, none, false);
        check("-", "osm", Format::Xml, none, false);
        check("test.osm", "", Format::Xml, none, false);
        check("test.osm.bz2", "", Format::Xml, Compression::Bzip2, false);
        check("test.osc.gz", "", Format::Xml, Compression::Gzip, true);
        check("test.osm.pbf", "", Format::Pbf, none, false);
        check("test.osh.pbf", "", Format::Pbf, none, true);
        check("test.osm", "opl.gz", Format::Opl, Compression::Gzip, false);
        check("test", "pbf,history=true", Format::Pbf, none, true);
        check("test.osh", "osh,history=false", Format::Xml, none, false);
        check("test.o5c", "", Format::O5m, none, true);
        check("test.foo", "", Format::Unknown, none, false);
        check("http://example.com/map", "", Format::Xml, none, false);
    }

    #[test]
    fn options_of_the_format() {
        let file = File::new(b"x", b"pbf,pbf_dense_nodes=false,foo");
        assert!(file.options.is_false("pbf_dense_nodes"));
        assert!(file.options.is_true("foo"));
        let error = File::new(b"x.foo", b"").check().unwrap_err();
        let text = "Could not detect file format for filename 'x.foo'.";
        assert_eq!(error.to_string(), text);
    }
}
