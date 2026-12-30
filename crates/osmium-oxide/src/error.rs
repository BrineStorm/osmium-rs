// Ported from io/error.hpp of libosmium.
//
// Copyright 2013-2026 Jochen Topf <jochen@topf.org> and others (see README).
//
// Distributed under the Boost Software License, Version 1.0.
// The full text is in LICENSE.txt.
//! Errors with the messages of the original.

use std::fmt;
use std::io;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    /// `io_error`, `std::runtime_error` and similar exceptions.
    Other,
    /// `std::range_error`, `std::invalid_argument`, `std::length_error` and
    /// similar exceptions for a single value.
    Value,
    /// `std::system_error`.
    System(io::ErrorKind),
    /// `invalid_location`, a wrong coordinate.
    InvalidLocation,
    /// `geometry_error`, objects without a usable geometry.
    Geometry,
    /// `out_of_order_error`, the objects of a file are not sorted.
    OutOfOrder,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    pub kind: ErrorKind,
    /// Bytes because it can contain names of files and parts of the input.
    pub message: Vec<u8>,
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn new(message: impl Into<Vec<u8>>) -> Self {
        Self {
            kind: ErrorKind::Other,
            message: message.into(),
        }
    }

    pub fn value(message: impl Into<Vec<u8>>) -> Self {
        Self {
            kind: ErrorKind::Value,
            message: message.into(),
        }
    }

    pub fn location(message: impl Into<Vec<u8>>) -> Self {
        Self {
            kind: ErrorKind::InvalidLocation,
            message: message.into(),
        }
    }

    pub fn geometry(message: impl Into<Vec<u8>>) -> Self {
        Self {
            kind: ErrorKind::Geometry,
            message: message.into(),
        }
    }

    /// Joins the parts of a message.
    pub fn parts(parts: &[&[u8]]) -> Self {
        Self::new(parts.concat())
    }

    pub fn system(what: impl Into<Vec<u8>>, error: &io::Error) -> Self {
        let mut message = what.into();
        message.extend_from_slice(b": ");
        // The same text on every system for the usual errors.
        let text = match error.kind() {
            io::ErrorKind::NotFound => "No such file or directory".to_string(),
            io::ErrorKind::AlreadyExists => "File exists".to_string(),
            io::ErrorKind::PermissionDenied => "Permission denied".to_string(),
            io::ErrorKind::BrokenPipe => "Broken pipe".to_string(),
            _ => {
                let text = error.to_string();
                let end = text.find(" (os error").unwrap_or(text.len());
                text[..end].to_string()
            }
        };
        message.extend_from_slice(text.as_bytes());
        Self {
            kind: ErrorKind::System(error.kind()),
            message,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&String::from_utf8_lossy(&self.message))
    }
}

impl std::error::Error for Error {}
