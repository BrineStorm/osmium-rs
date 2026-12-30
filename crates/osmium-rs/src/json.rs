// Written for this program, osmium-tool uses the JSON library by Niels
// Lohmann here.
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.
//
// This program is distributed in the hope that it will be useful,
// but WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
// GNU General Public License for more details.
//
// You should have received a copy of the GNU General Public License
// along with this program.  If not, see <https://www.gnu.org/licenses/>.
//! JSON output in the layout of the library that the original uses.

use crate::grisu;
use osmium_oxide::{Error, Result};

#[derive(Clone, Debug)]
pub enum Json {
    Null,
    Bool(bool),
    Int(i128),
    Float(f64),
    String(Vec<u8>),
    Array(Vec<Json>),
    Object(Vec<(Vec<u8>, Json)>),
}

impl Json {
    pub fn text(text: &[u8]) -> Self {
        Self::String(text.to_vec())
    }

    pub fn int(value: u64) -> Self {
        Self::Int(value.into())
    }

    pub fn object(members: Vec<(&'static str, Self)>) -> Self {
        let members = members.into_iter();
        Self::Object(members.map(|(name, value)| (name.into(), value)).collect())
    }

    /// Writes with an indentation of four spaces.
    pub fn pretty(&self) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        self.write(&mut out, 0)?;
        Ok(out)
    }

    fn write(&self, out: &mut Vec<u8>, indent: usize) -> Result<()> {
        match self {
            Self::Null => out.extend_from_slice(b"null"),
            Self::Bool(value) => out.extend_from_slice(value.to_string().as_bytes()),
            Self::Int(value) => out.extend_from_slice(value.to_string().as_bytes()),
            Self::Float(value) => out.extend_from_slice(grisu::to_text(*value).as_bytes()),
            Self::String(text) => append_string(text, out)?,
            Self::Array(items) if items.is_empty() => out.extend_from_slice(b"[]"),
            Self::Object(members) if members.is_empty() => out.extend_from_slice(b"{}"),
            Self::Array(items) => {
                let mut separator = b'[';
                for item in items {
                    new_line(out, separator, indent + 4);
                    item.write(out, indent + 4)?;
                    separator = b',';
                }
                new_line(out, b'\n', indent);
                out.push(b']');
            }
            Self::Object(members) => {
                let mut separator = b'{';
                for (name, value) in members {
                    new_line(out, separator, indent + 4);
                    append_string(name, out)?;
                    out.extend_from_slice(b": ");
                    value.write(out, indent + 4)?;
                    separator = b',';
                }
                new_line(out, b'\n', indent);
                out.push(b'}');
            }
        }
        Ok(())
    }
}

/// Ends the line after the separator, which can be the end itself.
fn new_line(out: &mut Vec<u8>, separator: u8, indent: usize) {
    out.push(separator);
    if separator != b'\n' {
        out.push(b'\n');
    }
    out.resize(out.len() + indent, b' ');
}

/// Writes a text with quotes and escapes.
pub fn append_string(text: &[u8], out: &mut Vec<u8>) -> Result<()> {
    if let Err(error) = std::str::from_utf8(text) {
        // The byte that does not fit, which can come after a valid start.
        let start = error.valid_up_to();
        let is_start = matches!(text[start], 0xc2..=0xf4);
        let what = match error.error_len() {
            None => format!(
                "incomplete UTF-8 string; last byte: 0x{:02X}",
                text[text.len() - 1]
            ),
            Some(length) => {
                let at = start + if is_start { length } else { 0 };
                format!("invalid UTF-8 byte at index {at}: 0x{:02X}", text[at])
            }
        };
        return Err(Error::new(format!(
            "[json.exception.type_error.316] {what}"
        )));
    }
    out.push(b'"');
    for &c in text {
        match c {
            b'"' => out.extend_from_slice(b"\\\""),
            b'\\' => out.extend_from_slice(b"\\\\"),
            8 => out.extend_from_slice(b"\\b"),
            9 => out.extend_from_slice(b"\\t"),
            10 => out.extend_from_slice(b"\\n"),
            12 => out.extend_from_slice(b"\\f"),
            13 => out.extend_from_slice(b"\\r"),
            0..0x20 => out.extend_from_slice(format!("\\u{c:04x}").as_bytes()),
            _ => out.push(c),
        }
    }
    out.push(b'"');
    Ok(())
}

#[test]
fn layout() {
    let json = Json::object(vec![
        ("a", Json::Array(vec![Json::Null, Json::Int(1)])),
        ("b\n", Json::Array(Vec::new())),
    ]);
    let text = "{\n    \"a\": [\n        null,\n        1\n    ],\n    \"b\\n\": []\n}";
    assert_eq!(json.pretty().unwrap(), text.as_bytes());
}

#[test]
fn wrong_texts() {
    for (text, expected) in [
        (&b"a\xff"[..], "invalid UTF-8 byte at index 1: 0xFF"),
        (b"a\xc3(", "invalid UTF-8 byte at index 2: 0x28"),
        (b"\xe2\x82", "incomplete UTF-8 string; last byte: 0x82"),
    ] {
        let error = append_string(text, &mut Vec::new()).unwrap_err();
        assert!(error.to_string().ends_with(expected), "{error}");
    }
}
