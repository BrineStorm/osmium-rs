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
//! Reads JSON files.
//!
//! The errors have the texts of the library that the original uses, JSON for
//! Modern C++.

use crate::json::Json;
use osmium_oxide::Error;
use osmium_oxide::string_util::append_codepoint;
use std::collections::BTreeMap;

/// Deeper values are an error.
const MAX_DEPTH: usize = 500;

#[derive(Debug)]
pub enum JsonError {
    /// A syntax error with the number of bytes read before it.
    Syntax(usize, Vec<u8>),
    Other(Error),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Token {
    True,
    False,
    Null,
    String,
    Number,
    BeginArray,
    BeginObject,
    EndArray,
    EndObject,
    NameSeparator,
    ValueSeparator,
    EndOfInput,
}

impl Token {
    fn name(self) -> &'static str {
        match self {
            Self::True => "true literal",
            Self::False => "false literal",
            Self::Null => "null literal",
            Self::String => "string literal",
            Self::Number => "number literal",
            Self::BeginArray => "'['",
            Self::BeginObject => "'{'",
            Self::EndArray => "']'",
            Self::EndObject => "'}'",
            Self::NameSeparator => "':'",
            Self::ValueSeparator => "','",
            Self::EndOfInput => "end of input",
        }
    }
}

const VALUE: &str = "'[', '{', or a literal";

const CONTROL_NAMES: [&str; 32] = [
    "NUL", "SOH", "STX", "ETX", "EOT", "ENQ", "ACK", "BEL", "BS", "HT", "LF", "VT", "FF", "CR",
    "SO", "SI", "DLE", "DC1", "DC2", "DC3", "DC4", "NAK", "SYN", "ETB", "CAN", "EM", "SUB", "ESC",
    "FS", "GS", "RS", "US",
];

struct Parser<'a> {
    text: &'a [u8],
    /// The number of characters read. The end counts as one.
    read: usize,
    /// Where the last token starts.
    start: usize,
    /// Where the last string or number starts. Errors show the text from here.
    shown: usize,
    /// The contents of the last string.
    string: Vec<u8>,
    token: Token,
    token_end: usize,
    /// Whether only the end can follow.
    is_complete: bool,
}

type Parsed<T> = Result<T, JsonError>;

/// Parses a whole text.
pub fn parse(text: &[u8]) -> Parsed<Json> {
    let mut parser = Parser {
        text,
        read: 0,
        start: 0,
        shown: 0,
        string: Vec::new(),
        token: Token::EndOfInput,
        token_end: 0,
        is_complete: false,
    };
    parser.skip_byte_order_mark()?;
    parser.next("value")?;
    if parser.token == Token::EndOfInput && parser.read == 1 {
        return Err(parser.error(
            "attempting to parse an empty input; \
             check that your input string or stream contains the expected JSON",
        ));
    }
    let value = parser.value(0)?;
    parser.is_complete = true;
    parser.next("value")?;
    if parser.token != Token::EndOfInput {
        return Err(parser.unexpected("value", Token::EndOfInput.name()));
    }
    Ok(value)
}

impl Parser<'_> {
    fn error(&self, what: impl Into<Vec<u8>>) -> JsonError {
        let read = &self.text[..self.read.min(self.text.len())];
        let lines = read.iter().filter(|&&c| c == b'\n').count();
        let line_start = read
            .iter()
            .rposition(|&c| c == b'\n')
            .map_or(0, |at| at + 1);
        let line = lines + 1;
        // The column is 0 when a number ends with the line, as in version
        // 3.12.0 of the library. Version 3.13.0 has another one, see
        // https://github.com/nlohmann/json/pull/6089.
        let is_number = self.token == Token::Number && self.read == self.token_end;
        let column = if is_number && self.text.get(self.read) == Some(&b'\n') {
            0
        } else {
            self.read - line_start
        };
        let place = format!(
            "[json.exception.parse_error.101] parse error at line {line}, column {column}: "
        );
        let mut message = place.into_bytes();
        message.extend(what.into());
        JsonError::Syntax(self.read, message)
    }

    /// The error for a token that is not allowed here.
    fn unexpected(&self, context: &str, expected: &str) -> JsonError {
        let token = self.token.name();
        self.error(format!(
            "syntax error while parsing {context} - unexpected {token}; expected {expected}"
        ))
    }

    /// The error for text that is not a token.
    fn wrong(&self, context: &str, what: &str) -> JsonError {
        let start = format!("syntax error while parsing {context} - {what}; last read: '");
        let mut message = start.into_bytes();
        for &c in &self.text[self.shown..self.read.min(self.text.len())] {
            if c < 0x20 {
                message.extend_from_slice(format!("<U+{c:04X}>").as_bytes());
            } else {
                message.push(c);
            }
        }
        message.push(b'\'');
        let expected = match context {
            "array" => Token::EndArray,
            "object" => Token::EndObject,
            "object key" => Token::String,
            "object separator" => Token::NameSeparator,
            _ if self.is_complete => Token::EndOfInput,
            _ => return self.error(message),
        };
        message.extend_from_slice(format!("; expected {}", expected.name()).as_bytes());
        self.error(message)
    }

    fn get(&mut self) -> Option<u8> {
        let c = self.text.get(self.read).copied();
        self.read += 1;
        c
    }

    fn skip_byte_order_mark(&mut self) -> Parsed<()> {
        if self.text.first() != Some(&0xef) {
            return Ok(());
        }
        self.read = 1;
        for expected in [0xbb, 0xbf] {
            if self.get() != Some(expected) {
                return Err(self.wrong("value", "invalid BOM; must be 0xEF 0xBB 0xBF if given"));
            }
        }
        Ok(())
    }

    /// Reads the next token.
    fn next(&mut self, context: &str) -> Parsed<()> {
        while let Some(b' ' | b'\t' | b'\n' | b'\r') = self.text.get(self.read) {
            self.read += 1;
        }
        self.start = self.read;
        self.token = match self.get() {
            Some(b'[') => Token::BeginArray,
            Some(b'{') => Token::BeginObject,
            Some(b']') => Token::EndArray,
            Some(b'}') => Token::EndObject,
            Some(b':') => Token::NameSeparator,
            Some(b',') => Token::ValueSeparator,
            Some(b't') => self.literal(context, b"rue", Token::True)?,
            Some(b'f') => self.literal(context, b"alse", Token::False)?,
            Some(b'n') => self.literal(context, b"ull", Token::Null)?,
            Some(b'"') => {
                self.shown = self.start;
                self.read_string().map_err(|e| self.wrong(context, &e))?;
                Token::String
            }
            Some(b'-' | b'0'..=b'9') => {
                self.read = self.start;
                self.shown = self.start;
                self.read_number().map_err(|e| self.wrong(context, e))?;
                Token::Number
            }
            None | Some(0) => Token::EndOfInput,
            Some(_) => return Err(self.wrong(context, "invalid literal")),
        };
        self.token_end = self.read;
        Ok(())
    }

    fn literal(&mut self, context: &str, rest: &[u8], token: Token) -> Parsed<Token> {
        for &expected in rest {
            if self.get() != Some(expected) {
                return Err(self.wrong(context, "invalid literal"));
            }
        }
        Ok(token)
    }

    fn digits(&mut self) -> usize {
        let start = self.read;
        while self.text.get(self.read).is_some_and(u8::is_ascii_digit) {
            self.read += 1;
        }
        self.read - start
    }

    fn read_number(&mut self) -> Result<(), &'static str> {
        // An error also shows the wrong character.
        let need = |parser: &mut Self, what: &'static str| {
            if parser.digits() == 0 {
                parser.read += 1;
                return Err(what);
            }
            Ok(())
        };
        if self.text[self.read] == b'-' {
            self.read += 1;
        }
        if self.text.get(self.read) == Some(&b'0') {
            self.read += 1;
        } else {
            need(self, "invalid number; expected digit after '-'")?;
        }
        if self.text.get(self.read) == Some(&b'.') {
            self.read += 1;
            need(self, "invalid number; expected digit after '.'")?;
        }
        if let Some(b'e' | b'E') = self.text.get(self.read) {
            self.read += 1;
            if let Some(b'+' | b'-') = self.text.get(self.read) {
                self.read += 1;
                need(self, "invalid number; expected digit after exponent sign")?;
            } else {
                need(
                    self,
                    "invalid number; expected '+', '-', or digit after exponent",
                )?;
            }
        }
        Ok(())
    }

    /// Reads the four digits after `\u`.
    fn hex(&mut self) -> Result<u32, String> {
        let mut value = 0;
        for _ in 0..4 {
            let digit = self.get().and_then(|c| char::from(c).to_digit(16));
            let digit = digit.ok_or("invalid string: '\\u' must be followed by 4 hex digits")?;
            value = value * 16 + digit;
        }
        Ok(value)
    }

    fn escape(&mut self) -> Result<(), String> {
        let c = match self.get() {
            Some(c @ (b'"' | b'\\' | b'/')) => c,
            Some(b'b') => 8,
            Some(b'f') => 12,
            Some(b'n') => b'\n',
            Some(b'r') => b'\r',
            Some(b't') => b'\t',
            Some(b'u') => {
                let mut codepoint = self.hex()?;
                if (0xd800..0xdc00).contains(&codepoint) {
                    let error = "invalid string: surrogate U+D800..U+DBFF must be followed by \
                                 U+DC00..U+DFFF";
                    if self.get() != Some(b'\\') || self.get() != Some(b'u') {
                        return Err(error.into());
                    }
                    let low = self.hex()?;
                    if !(0xdc00..0xe000).contains(&low) {
                        return Err(error.into());
                    }
                    codepoint = 0x10000 + ((codepoint - 0xd800) << 10) + (low - 0xdc00);
                } else if (0xdc00..0xe000).contains(&codepoint) {
                    return Err("invalid string: surrogate U+DC00..U+DFFF must follow \
                                U+D800..U+DBFF"
                        .into());
                }
                append_codepoint(&mut self.string, codepoint);
                return Ok(());
            }
            _ => return Err("invalid string: forbidden character after backslash".into()),
        };
        self.string.push(c);
        Ok(())
    }

    fn read_string(&mut self) -> Result<(), String> {
        self.string.clear();
        loop {
            let Some(c) = self.get() else {
                return Err("invalid string: missing closing quote".into());
            };
            match c {
                b'"' => return Ok(()),
                b'\\' => self.escape()?,
                0..0x20 => {
                    let short = match c {
                        8 => " or \\b",
                        9 => " or \\t",
                        10 => " or \\n",
                        12 => " or \\f",
                        13 => " or \\r",
                        _ => "",
                    };
                    let name = CONTROL_NAMES[usize::from(c)];
                    return Err(format!(
                        "invalid string: control character U+{c:04X} ({name}) \
                         must be escaped to \\u{c:04X}{short}"
                    ));
                }
                0x20..0x80 => self.string.push(c),
                _ => self.multibyte(c)?,
            }
        }
    }

    /// Reads the other bytes of a character.
    fn multibyte(&mut self, first: u8) -> Result<(), String> {
        // The range of the second byte and the number of bytes after it.
        let (mut range, more) = match first {
            0xc2..=0xdf => (0x80..=0xbf, 0),
            0xe0 => (0xa0..=0xbf, 1),
            0xe1..=0xec | 0xee | 0xef => (0x80..=0xbf, 1),
            0xed => (0x80..=0x9f, 1),
            0xf0 => (0x90..=0xbf, 2),
            0xf1..=0xf3 => (0x80..=0xbf, 2),
            0xf4 => (0x80..=0x8f, 2),
            _ => return Err("invalid string: ill-formed UTF-8 byte".into()),
        };
        self.string.push(first);
        for _ in 0..=more {
            match self.get() {
                Some(c) if range.contains(&c) => self.string.push(c),
                _ => return Err("invalid string: ill-formed UTF-8 byte".into()),
            }
            range = 0x80..=0xbf;
        }
        Ok(())
    }

    fn number(&self) -> Parsed<Json> {
        let text = &self.text[self.start..self.read];
        let text = std::str::from_utf8(text).unwrap_or_default();
        let whole = text.parse::<i128>().ok();
        let range = i128::from(i64::MIN)..=i128::from(u64::MAX);
        if let Some(value) = whole.filter(|value| range.contains(value)) {
            return Ok(Json::Int(value));
        }
        let value = text.parse().unwrap_or(f64::INFINITY);
        if value.is_finite() {
            return Ok(Json::Float(value));
        }
        Err(JsonError::Other(Error::new(format!(
            "[json.exception.out_of_range.406] number overflow parsing '{text}'"
        ))))
    }

    /// Makes a value from the last token and the ones after it.
    fn value(&mut self, depth: usize) -> Parsed<Json> {
        if depth > MAX_DEPTH {
            return Err(self.error("the values are nested too deeply"));
        }
        match self.token {
            Token::True => Ok(Json::Bool(true)),
            Token::False => Ok(Json::Bool(false)),
            Token::Null => Ok(Json::Null),
            Token::String => Ok(Json::String(std::mem::take(&mut self.string))),
            Token::Number => self.number(),
            Token::BeginArray => self.array(depth),
            Token::BeginObject => self.object(depth),
            _ => Err(self.unexpected("value", VALUE)),
        }
    }

    fn array(&mut self, depth: usize) -> Parsed<Json> {
        let mut items = Vec::new();
        self.next("value")?;
        if self.token == Token::EndArray {
            return Ok(Json::Array(items));
        }
        loop {
            items.push(self.value(depth + 1)?);
            self.next("array")?;
            match self.token {
                Token::ValueSeparator => self.next("value")?,
                Token::EndArray => return Ok(Json::Array(items)),
                _ => return Err(self.unexpected("array", Token::EndArray.name())),
            }
        }
    }

    fn object(&mut self, depth: usize) -> Parsed<Json> {
        // Sorted by name. Of several members with the same name the last one is
        // used.
        let mut members = BTreeMap::new();
        self.next("object key")?;
        while self.token != Token::EndObject {
            if self.token != Token::String {
                return Err(self.unexpected("object key", Token::String.name()));
            }
            let name = std::mem::take(&mut self.string);
            self.next("object separator")?;
            if self.token != Token::NameSeparator {
                return Err(self.unexpected("object separator", Token::NameSeparator.name()));
            }
            self.next("value")?;
            members.insert(name, self.value(depth + 1)?);
            self.next("object")?;
            match self.token {
                Token::ValueSeparator => {
                    self.next("object key")?;
                    if self.token == Token::EndObject {
                        return Err(self.unexpected("object key", Token::String.name()));
                    }
                }
                Token::EndObject => {}
                _ => return Err(self.unexpected("object", Token::EndObject.name())),
            }
        }
        Ok(Json::Object(members.into_iter().collect()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn error(text: &str) -> (usize, String) {
        match parse(text.as_bytes()) {
            Err(JsonError::Syntax(at, what)) => {
                let what = String::from_utf8(what).unwrap();
                let start = "[json.exception.parse_error.101] parse error at ";
                (at, what.strip_prefix(start).unwrap().to_string())
            }
            Err(JsonError::Other(error)) => (0, error.to_string()),
            Ok(_) => (0, String::new()),
        }
    }

    #[test]
    fn values() {
        let text = br#" {"b": [1, -2.5e1, true, null], "a": "x\n\u00e4\ud83d\ude00", "b": []} "#;
        let Json::Object(members) = parse(text).unwrap() else {
            panic!("no object");
        };
        assert_eq!(members[0].0, b"a");
        let Json::String(text) = &members[0].1 else {
            panic!("no string");
        };
        assert_eq!(text, "x\n\u{e4}\u{1f600}".as_bytes());
        assert!(matches!(&members[1].1, Json::Array(items) if items.is_empty()));
        assert!(matches!(parse(b"\xef\xbb\xbf-25"), Ok(Json::Int(-25))));
        assert!(matches!(parse(b"1e2"), Ok(Json::Float(value)) if value == 100.0));
    }

    #[test]
    fn errors() {
        for (text, at, what) in [
            (
                "",
                1,
                "line 1, column 1: attempting to parse an empty input; check that your input \
                 string or stream contains the expected JSON",
            ),
            (
                "FOO",
                1,
                "line 1, column 1: syntax error while parsing value - invalid literal; \
                 last read: 'F'",
            ),
            (
                "{\n\"a\" 1}",
                7,
                "line 2, column 5: syntax error while parsing object separator - \
                 unexpected number literal; expected ':'",
            ),
            (
                "[1",
                3,
                "line 1, column 3: syntax error while parsing array - unexpected end of input; \
                 expected ']'",
            ),
            (
                "{\"a\":1,}",
                8,
                "line 1, column 8: syntax error while parsing object key - unexpected '}'; \
                 expected string literal",
            ),
            (
                "[1,]",
                4,
                "line 1, column 4: syntax error while parsing value - unexpected ']'; \
                 expected '[', '{', or a literal",
            ),
            (
                "[\"a\", falsd",
                11,
                "line 1, column 11: syntax error while parsing value - invalid literal; \
                 last read: '\"a\", falsd'",
            ),
            (
                "{\"a\":1 x",
                8,
                "line 1, column 8: syntax error while parsing object - invalid literal; \
                 last read: '1 x'; expected '}'",
            ),
            (
                "1 x",
                3,
                "line 1, column 3: syntax error while parsing value - invalid literal; \
                 last read: '1 x'; expected end of input",
            ),
            (
                "[01\n]",
                3,
                "line 1, column 0: syntax error while parsing array - \
                 unexpected number literal; expected ']'",
            ),
            (
                "1.x",
                3,
                "line 1, column 3: syntax error while parsing value - invalid number; \
                 expected digit after '.'; last read: '1.x'",
            ),
            (
                "\"a\tb\"",
                3,
                "line 1, column 3: syntax error while parsing value - invalid string: control \
                 character U+0009 (HT) must be escaped to \\u0009 or \\t; last read: '\"a<U+0009>'",
            ),
        ] {
            assert_eq!(error(text), (at, what.to_string()), "{text}");
        }
        let text = "[json.exception.out_of_range.406] number overflow parsing '1e999'";
        assert_eq!(error("1e999").1, text);
        assert!(!error(&"[".repeat(100_000)).1.is_empty());
    }
}
