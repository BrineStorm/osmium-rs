// Written for this library, libosmium uses Expat here.
//
// Distributed under the Boost Software License, Version 1.0.
// The full text is in LICENSE.txt.
//! A parser for XML that gets the document in parts.
//!
//! It reports the errors of Expat with their positions. The encodings are
//! UTF-8, UTF-16, ISO-8859-1 and US-ASCII. A document type is only skipped.

use crate::error::{Error, Result};
use crate::string_util::append_codepoint;
use crate::xml_names;
use std::collections::HashSet;
use std::ops::{Deref, Range};

/// Gets the contents of the document.
pub(crate) trait Handler {
    fn start_element(&mut self, name: &[u8], attributes: &Attributes) -> Result<()>;
    fn end_element(&mut self) -> Result<()>;
    fn text(&mut self, text: &[u8]);
}

/// The attributes of an element with their final values.
#[derive(Default)]
pub(crate) struct Attributes {
    data: Vec<u8>,
    /// The ends of the name and the value in the data.
    ends: Vec<(usize, usize)>,
}

impl Attributes {
    pub fn iter(&self) -> impl Iterator<Item = (&[u8], &[u8])> {
        let mut start = 0;
        self.ends.iter().map(move |&(name, value)| {
            let item = (&self.data[start..name], &self.data[name..value]);
            start = value;
            item
        })
    }
}

const NO_ELEMENT: &str = "no element found";
const INVALID_TOKEN: &str = "not well-formed (invalid token)";
const UNCLOSED_TOKEN: &str = "unclosed token";
const PARTIAL_CHARACTER: &str = "partial character";
const MISPLACED_DECLARATION: &str = "XML or text declaration not at start of entity";
const UNDEFINED_ENTITY: &str = "undefined entity";
const BAD_REFERENCE: &str = "reference to invalid character number";
const BAD_DECLARATION: &str = "XML declaration not well-formed";

/// Why a token cannot be read.
enum Stop {
    /// The document ends inside of the token.
    Partial,
    PartialCharacter,
    /// The document can end here, but the token can also go on.
    Open,
    /// There is an error at the offset.
    At(usize, &'static str),
    Other(Error),
}

type Scan<T> = std::result::Result<T, Stop>;

fn invalid<T>(at: usize) -> Scan<T> {
    Err(Stop::At(at, INVALID_TOKEN))
}

/// A part of the document in UTF-8.
struct Text<'a> {
    bytes: &'a [u8],
    /// Whether the document itself has this encoding.
    is_utf8: bool,
}

impl Deref for Text<'_> {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        self.bytes
    }
}

/// Returns the length of the character at the offset.
fn char_length(data: &[u8], at: usize) -> Scan<usize> {
    let Some(&first) = data.get(at) else {
        return Err(Stop::Partial);
    };
    let length = match first {
        b'\t' | b'\n' | b'\r' | 0x20..0x80 => return Ok(1),
        0xc2..0xe0 => 2,
        0xe0..0xf0 => 3,
        0xf0..0xf5 => 4,
        _ => return invalid(at),
    };
    let Some(bytes) = data.get(at..at + length) else {
        return Err(Stop::PartialCharacter);
    };
    match std::str::from_utf8(bytes) {
        Ok("\u{fffe}" | "\u{ffff}") | Err(_) => invalid(at),
        Ok(_) => Ok(length),
    }
}

fn byte(data: &[u8], at: usize) -> Scan<u8> {
    char_length(data, at)?;
    Ok(data[at])
}

fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | b'\r')
}

fn skip_space(data: &[u8], mut at: usize) -> Scan<usize> {
    while is_space(byte(data, at)?) {
        at += 1;
    }
    Ok(at)
}

/// Whether a name can have the character at the offset.
fn is_name(data: &Text, at: usize, start: bool) -> Scan<bool> {
    let length = char_length(data, at)?;
    if length == 1 {
        let c = data[at];
        return Ok(c.is_ascii_alphabetic()
            || matches!(c, b'_' | b':')
            || (!start && (c.is_ascii_digit() || matches!(c, b'-' | b'.'))));
    }
    let text = std::str::from_utf8(&data[at..at + length]).unwrap_or_default();
    Ok(text.chars().all(|c| {
        // Expat has another table for these in documents that are not UTF-8.
        if !data.is_utf8 && matches!(c, '\u{aa}' | '\u{b5}' | '\u{ba}') {
            true
        } else if start {
            xml_names::is_name_start(c)
        } else {
            xml_names::is_name(c)
        }
    }))
}

/// Returns the end of the name that starts at the offset.
fn name(data: &Text, mut at: usize) -> Scan<usize> {
    if !is_name(data, at, true)? {
        return invalid(at);
    }
    while is_name(data, at, false)? {
        at += char_length(data, at)?;
    }
    Ok(at)
}

/// Checks that the text is at the offset and returns its end.
fn expect(data: &[u8], at: usize, text: &[u8]) -> Scan<usize> {
    for (i, &c) in text.iter().enumerate() {
        if byte(data, at + i)? != c {
            return invalid(at + i);
        }
    }
    Ok(at + text.len())
}

/// Returns the end of a comment. The offset is after its `<!-`.
fn comment(data: &[u8], at: usize) -> Scan<usize> {
    let mut at = expect(data, at, b"-")?;
    loop {
        let length = char_length(data, at)?;
        if data[at] == b'-' && byte(data, at + 1)? == b'-' {
            return expect(data, at + 2, b">");
        }
        at += length;
    }
}

/// Returns the end of a processing instruction, which starts with `<?`.
fn instruction(data: &Text) -> Scan<usize> {
    let mut at = name(data, 2)?;
    let target = &data[2..at];
    let c = byte(data, at)?;
    let is_reserved = target != b"xml" && target.eq_ignore_ascii_case(b"xml");
    if is_reserved || !(c == b'?' || is_space(c)) {
        return invalid(at);
    }
    if c == b'?' {
        at = expect(data, at + 1, b">")?;
    } else {
        loop {
            at += char_length(data, at)?;
            if byte(data, at)? == b'?' && byte(data, at + 1)? == b'>' {
                at += 2;
                break;
            }
        }
    }
    if target == b"xml" {
        return Err(Stop::At(0, MISPLACED_DECLARATION));
    }
    Ok(at)
}

/// Returns the end of the name in a declaration, which starts with `<!`.
fn declaration_name(data: &[u8]) -> Scan<usize> {
    let mut at = 2;
    loop {
        match byte(data, at)? {
            b'a'..=b'z' | b'A'..=b'Z' | b'_' | b':' => at += 1,
            c if at > 2 && is_space(c) => return Ok(at),
            b'%' if at > 2 => {
                let next = byte(data, at + 1)?;
                if is_space(next) || next == b'%' {
                    return invalid(at);
                }
                return Ok(at);
            }
            _ => return invalid(at),
        }
    }
}

/// Reads a token that can only be inside of a document type. Fails when the
/// token itself is wrong. Returns whether it refers to a parameter entity.
fn stray_token(data: &Text) -> Scan<bool> {
    let first = byte(data, 0)?;
    let mut at = 1;
    let after: &[u8] = match first {
        b'"' | b'\'' => {
            while byte(data, at)? != first {
                at += char_length(data, at)?;
            }
            at += 1;
            b">%["
        }
        b'%' => {
            let next = byte(data, 1)?;
            if is_space(next) || next == b'%' {
                return Ok(false);
            }
            at = name(data, 1)?;
            expect(data, at, b";")?;
            return Ok(true);
        }
        b'#' => {
            at = name_end(data, 1, true)?;
            b")>%|"
        }
        b')' => b"*?+>,|)",
        b']' if data.len() == 1 => return Err(Stop::Open),
        // This could become the end of a section.
        b']' if data[1..] == *b"]" => return Err(Stop::Partial),
        b',' | b'[' | b']' | b'(' | b'|' | b'>' => return Ok(false),
        _ => {
            let is_start = is_name(data, 0, true)?;
            at = name_end(data, 0, false)?;
            if is_start { b">),|[%?*+" } else { b">),|[%" }
        }
    };
    if at == data.len() {
        return Err(Stop::Open);
    }
    let next = byte(data, at)?;
    if is_space(next) || after.contains(&next) {
        Ok(false)
    } else {
        invalid(at)
    }
}

/// Returns the end of a name which can be the last thing in the document.
fn name_end(data: &Text, mut at: usize, start: bool) -> Scan<usize> {
    if !is_name(data, at, start)? {
        return invalid(at);
    }
    while at < data.len() && is_name(data, at, false)? {
        at += char_length(data, at)?;
    }
    Ok(at)
}

/// Returns the end of a reference, which starts with `&`.
fn reference(data: &Text, start: usize) -> Scan<usize> {
    let mut at = start + 1;
    if byte(data, at)? != b'#' {
        at = name(data, at)?;
        return expect(data, at, b";");
    }
    at += 1;
    let is_hex = byte(data, at)? == b'x';
    if is_hex {
        at += 1;
    }
    let first = at;
    loop {
        let c = byte(data, at)?;
        let fits = if is_hex {
            c.is_ascii_hexdigit()
        } else {
            c.is_ascii_digit()
        };
        if !fits {
            break;
        }
        at += 1;
    }
    if at == first {
        return invalid(at);
    }
    expect(data, at, b";")
}

/// Adds what a reference stands for. Unknown entities are an error, or have no
/// effect with `skip`.
fn resolve(
    reference: &[u8],
    skip: bool,
    out: &mut Vec<u8>,
) -> std::result::Result<(), &'static str> {
    let name = &reference[1..reference.len() - 1];
    if let Some(number) = name.strip_prefix(b"#") {
        let (digits, radix) = match number.strip_prefix(b"x") {
            Some(digits) => (digits, 16),
            None => (number, 10),
        };
        let value = digits.iter().fold(0u32, |value, &c| {
            let digit = char::from(c).to_digit(radix).unwrap_or(0);
            value.saturating_mul(radix).saturating_add(digit)
        });
        let is_control = value < 0x20 && !matches!(value, 9 | 10 | 13);
        if char::from_u32(value).is_none() || is_control || matches!(value, 0xfffe | 0xffff) {
            return Err(BAD_REFERENCE);
        }
        append_codepoint(out, value);
        return Ok(());
    }
    out.push(match name {
        b"lt" => b'<',
        b"gt" => b'>',
        b"amp" => b'&',
        b"apos" => b'\'',
        b"quot" => b'"',
        _ if skip => return Ok(()),
        _ => return Err(UNDEFINED_ENTITY),
    });
    Ok(())
}

/// The parts of a start tag as offsets.
struct StartTag {
    name: usize,
    /// Start and end of the name, start and end of the value.
    attributes: Vec<[usize; 4]>,
    is_empty: bool,
    end: usize,
}

fn start_tag(data: &Text) -> Scan<StartTag> {
    let mut at = name(data, 1)?;
    let mut tag = StartTag {
        name: at,
        attributes: Vec::new(),
        is_empty: false,
        end: 0,
    };
    loop {
        let next = skip_space(data, at)?;
        match data[next] {
            b'>' => {
                tag.end = next + 1;
                return Ok(tag);
            }
            b'/' => {
                tag.is_empty = true;
                tag.end = expect(data, next + 1, b">")?;
                return Ok(tag);
            }
            _ if next == at => return invalid(at),
            _ => {}
        }
        let name_end = name(data, next)?;
        at = skip_space(data, name_end)?;
        at = expect(data, at, b"=")?;
        at = skip_space(data, at)?;
        let quote = data[at];
        if !matches!(quote, b'"' | b'\'') {
            return invalid(at);
        }
        at += 1;
        let value = at;
        loop {
            let length = char_length(data, at)?;
            match data[at] {
                c if c == quote => break,
                b'<' => return invalid(at),
                b'&' => at = reference(data, at)?,
                _ => at += length,
            }
        }
        tag.attributes.push([next, name_end, value, at]);
        at += 1;
    }
}

/// Fills in the attributes. Errors contain their offset.
fn attributes(data: &Text, tag: &StartTag, skip: bool, out: &mut Attributes) -> Scan<()> {
    out.data.clear();
    out.ends.clear();
    let mut names = HashSet::new();
    for (i, &[name, name_end, value, value_end]) in tag.attributes.iter().enumerate() {
        let text = &data[name..name_end];
        let known = |a: &[usize; 4]| &data[a[0]..a[1]] == text;
        // A set only pays off for many attributes.
        let is_double = if tag.attributes.len() > 32 {
            !names.insert(text)
        } else {
            tag.attributes[..i].iter().any(known)
        };
        if is_double {
            return Err(Stop::At(name, "duplicate attribute"));
        }
        out.data.extend_from_slice(text);
        let end = out.data.len();
        let mut at = value;
        while at < value_end {
            match data[at] {
                b'&' => {
                    let end = reference(data, at)?;
                    // Expat shows the start of the tag for unknown entities.
                    resolve(&data[at..end], skip, &mut out.data)
                        .map_err(|e| Stop::At(if e == UNDEFINED_ENTITY { 0 } else { at }, e))?;
                    at = end;
                    continue;
                }
                b'\r' if data[at + 1] == b'\n' => {}
                c if is_space(c) => out.data.push(b' '),
                c => out.data.push(c),
            }
            at += 1;
        }
        out.ends.push((end, out.data.len()));
    }
    Ok(())
}

/// Skips a document type. Returns its end and whether entities can be
/// defined somewhere else.
fn document_type(data: &Text) -> Scan<(usize, bool)> {
    let mut at = declaration_name(data)?;
    if &data[2..at] != b"DOCTYPE" {
        return Err(Stop::At(0, "syntax error"));
    }
    let mut external = false;
    let mut subset = false;
    let mut declaration = false;
    loop {
        let length = char_length(data, at)?;
        match data[at] {
            quote @ (b'"' | b'\'') => {
                external |= !subset;
                at += 1;
                while byte(data, at)? != quote {
                    at += char_length(data, at)?;
                }
            }
            b'[' if !subset => subset = true,
            b']' if subset && !declaration => subset = false,
            b'%' if subset && !declaration => external = true,
            b'<' if subset && !declaration => match byte(data, at + 1)? {
                b'?' => {
                    let rest = Text {
                        bytes: &data[at..],
                        is_utf8: data.is_utf8,
                    };
                    let end = instruction(&rest).map_err(|stop| match stop {
                        Stop::At(offset, error) => Stop::At(at + offset, error),
                        other => other,
                    })?;
                    at += end;
                    continue;
                }
                b'!' if byte(data, at + 2)? == b'-' => {
                    at = comment(data, at + 3)?;
                    continue;
                }
                b'!' => {
                    let end = name(data, at + 2)?;
                    if &data[at + 2..end] == b"ENTITY" {
                        let error = Error::new("XML entities are not supported");
                        return Err(Stop::Other(error));
                    }
                    declaration = true;
                    at = end;
                    continue;
                }
                _ => return invalid(at + 1),
            },
            b'>' if declaration => declaration = false,
            b'>' if !subset => return Ok((at + 1, external)),
            _ => {}
        }
        at += length;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Encoding {
    Utf8,
    /// Whether the high byte comes first.
    Utf16(bool),
    Latin1,
    Ascii,
}

/// Reads a name and its value from an XML declaration like
/// `parsePseudoAttribute`. Returns `None` at the end.
fn declared(data: &[u8], at: &mut usize) -> Scan<Option<(Range<usize>, Range<usize>)>> {
    let bad = |at| Err(Stop::At(at, BAD_DECLARATION));
    let get = |at: usize| data.get(at).copied().filter(u8::is_ascii);
    let skip = |mut at: usize| {
        while get(at).is_some_and(is_space) {
            at += 1;
        }
        at
    };
    if *at == data.len() {
        return Ok(None);
    }
    let start = skip(*at);
    if start == *at {
        return bad(start);
    }
    if start == data.len() {
        return Ok(None);
    }
    let mut end = start;
    while let Some(c) = get(end)
        && c != b'='
        && !is_space(c)
    {
        end += 1;
    }
    let equal = skip(end);
    if get(equal) != Some(b'=') || equal == start {
        return bad(equal);
    }
    let open = skip(equal + 1);
    let quote = get(open);
    if !matches!(quote, Some(b'"' | b'\'')) {
        return bad(open);
    }
    let value = open + 1;
    let mut close = value;
    while get(close) != quote {
        let is_plain = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_');
        if !get(close).is_some_and(is_plain) {
            return bad(close);
        }
        close += 1;
    }
    *at = close + 1;
    Ok(Some((start..end, value..close)))
}

struct Declaration {
    end: usize,
    /// The place of the name of the encoding.
    encoding: Option<Range<usize>>,
    is_standalone: bool,
}

/// Reads the XML declaration.
fn declaration(data: &[u8]) -> Scan<Declaration> {
    let bad = |at| Err(Stop::At(at, BAD_DECLARATION));
    // The first `?>` is the end, even inside of a value.
    let mut end = 5;
    while !(byte(data, end)? == b'?' && byte(data, end + 1)? == b'>') {
        end += char_length(data, end)?;
    }
    let data = &data[..end];
    let mut at = 5;
    match declared(data, &mut at)? {
        None => return bad(at),
        Some((name, _)) if &data[name.clone()] != b"version" => return bad(name.start),
        Some(_) => {}
    }
    let mut encoding = None;
    let mut is_standalone = false;
    let mut next = declared(data, &mut at)?;
    if let Some((name, value)) = &next
        && &data[name.clone()] == b"encoding"
    {
        if !data[value.start].is_ascii_alphabetic() {
            return bad(value.start);
        }
        encoding = Some(value.clone());
        next = declared(data, &mut at)?;
    }
    if let Some((name, value)) = next {
        if &data[name.clone()] != b"standalone" {
            return bad(name.start);
        }
        if !matches!(&data[value.clone()], b"yes" | b"no") {
            return bad(value.start);
        }
        is_standalone = &data[value] == b"yes";
        while data.get(at).copied().is_some_and(is_space) {
            at += 1;
        }
        if at != end {
            return bad(at);
        }
    }
    Ok(Declaration {
        end: end + 2,
        encoding,
        is_standalone,
    })
}

/// Counts lines and characters.
#[derive(Clone, Copy)]
struct Position {
    line: u64,
    column: u64,
    after_return: bool,
}

impl Position {
    fn advance(&mut self, data: &[u8]) {
        for &c in data {
            let after_return = std::mem::replace(&mut self.after_return, c == b'\r');
            match c {
                b'\n' if after_return => {}
                b'\n' | b'\r' => {
                    self.line += 1;
                    self.column = 0;
                }
                0x80..0xc0 => {}
                _ => self.column += 1,
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    /// Nothing is known, not even the encoding.
    Start,
    Prolog,
    Content,
    Cdata,
    /// After the root element.
    Epilog,
}

pub(crate) struct Parser {
    /// The part of the document that is not parsed yet, in UTF-8.
    data: Vec<u8>,
    /// Nothing is parsed before there is this much data. Otherwise a long token
    /// would be read from its start again with every part.
    wanted: usize,
    /// Bytes that do not make a character yet.
    raw: Vec<u8>,
    encoding: Encoding,
    state: State,
    position: Position,
    /// Whether a declaration is still possible.
    is_first: bool,
    is_standalone: bool,
    has_type: bool,
    skip_entities: bool,
    /// The names of the open elements.
    open: Vec<Vec<u8>>,
    attributes: Attributes,
    text: Vec<u8>,
}

impl Parser {
    pub fn new() -> Self {
        Self {
            data: Vec::new(),
            wanted: 0,
            raw: Vec::new(),
            encoding: Encoding::Utf8,
            state: State::Start,
            position: Position {
                line: 1,
                column: 0,
                after_return: false,
            },
            is_first: true,
            is_standalone: false,
            has_type: false,
            skip_entities: false,
            open: Vec::new(),
            attributes: Attributes::default(),
            text: Vec::new(),
        }
    }

    /// Adds bytes as UTF-8. Invalid bytes are replaced by one that is not
    /// allowed in XML.
    fn decode(&mut self, bytes: &[u8]) {
        const WRONG: u8 = 1;
        match self.encoding {
            Encoding::Utf8 => self.data.extend_from_slice(bytes),
            Encoding::Ascii => {
                let ascii = bytes.iter().map(|&c| if c < 0x80 { c } else { WRONG });
                self.data.extend(ascii);
            }
            Encoding::Latin1 => {
                for &c in bytes {
                    append_codepoint(&mut self.data, u32::from(c));
                }
            }
            Encoding::Utf16(big) => {
                self.raw.extend_from_slice(bytes);
                let unit = |c: &[u8; 2]| {
                    if big {
                        u16::from_be_bytes(*c)
                    } else {
                        u16::from_le_bytes(*c)
                    }
                };
                let mut units: Vec<u16> = self.raw.as_chunks().0.iter().map(unit).collect();
                // The other half of the last character can still come.
                if units.last().is_some_and(|u| (0xd800..0xdc00).contains(u)) {
                    units.pop();
                }
                self.raw.drain(..units.len() * 2);
                for c in char::decode_utf16(units) {
                    match c {
                        Ok(c) => append_codepoint(&mut self.data, u32::from(c)),
                        Err(_) => self.data.push(WRONG),
                    }
                }
            }
        }
    }

    /// Finds the encoding from the first bytes and decodes them.
    fn start(&mut self, last: bool) -> Scan<usize> {
        let bytes = std::mem::take(&mut self.raw);
        if bytes.len() < 4 && !last {
            self.raw = bytes;
            return Err(Stop::Partial);
        }
        let (encoding, skip) = match bytes.as_slice() {
            [0xef, 0xbb, 0xbf, ..] => (Encoding::Utf8, 3),
            [0xfe, 0xff, ..] => (Encoding::Utf16(true), 2),
            [0xff, 0xfe, ..] => (Encoding::Utf16(false), 2),
            [0 | 0xef | 0xfe | 0xff] | [0xef, 0xbb] => return Err(Stop::Partial),
            [0, ..] => (Encoding::Utf16(true), 0),
            [_, 0, ..] => (Encoding::Utf16(false), 0),
            _ => (Encoding::Utf8, 0),
        };
        self.encoding = encoding;
        // The byte order mark counts as a character.
        self.position.column = u64::from(skip > 0);
        self.decode(&bytes[skip..]);
        self.state = State::Prolog;
        Ok(0)
    }

    /// Reads a declaration when there is one.
    fn first_token(&mut self) -> Scan<usize> {
        let start = b"<?xml";
        let count = start.len().min(self.data.len());
        if count == 0 || self.data[..count] != start[..count] {
            return Ok(0);
        }
        if self.data.len() <= start.len() {
            return Err(Stop::Partial);
        }
        if self.data[start.len()..] == *b"?" {
            return Err(Stop::Partial);
        }
        if !is_space(self.data[start.len()]) && !self.data[start.len()..].starts_with(b"?>") {
            return Ok(0);
        }
        let Declaration {
            end,
            encoding,
            is_standalone,
        } = declaration(&self.data)?;
        self.is_standalone = is_standalone;
        let is_wide = |e| matches!(e, Encoding::Utf16(_));
        let Some(place) = encoding else {
            return Ok(end);
        };
        let at = place.start;
        let new = match self.data[place].to_ascii_uppercase().as_slice() {
            b"UTF-8" => Encoding::Utf8,
            b"ISO-8859-1" => Encoding::Latin1,
            b"US-ASCII" => Encoding::Ascii,
            b"UTF-16" if is_wide(self.encoding) => self.encoding,
            b"UTF-16" | b"UTF-16BE" => Encoding::Utf16(true),
            b"UTF-16LE" => Encoding::Utf16(false),
            _ => return Err(Stop::At(at, "unknown encoding")),
        };
        if new != self.encoding {
            if is_wide(new) || is_wide(self.encoding) {
                let error = "encoding specified in XML declaration is incorrect";
                return Err(Stop::At(at, error));
            }
            self.encoding = new;
            // Now every byte of the mark counts as a character.
            if self.position.column > 0 {
                self.position.column = 3;
            }
            let rest = self.data.split_off(end);
            self.decode(&rest);
        }
        Ok(end)
    }

    /// The error for a token in the wrong place.
    fn junk(&self) -> &'static str {
        if self.state == State::Epilog {
            "junk after document element"
        } else {
            "syntax error"
        }
    }

    /// Reads a token outside of the root element. Returns 0 at its start.
    fn outside(&mut self, data: &Text) -> Scan<usize> {
        let c = byte(data, 0)?;
        if is_space(c) {
            let is_other = |&c: &u8| !is_space(c);
            return Ok(data.iter().position(is_other).unwrap_or(data.len()));
        }
        let junk = Err(Stop::At(0, self.junk()));
        if c != b'<' {
            let is_parameter = stray_token(data)?;
            if is_parameter && self.state == State::Prolog {
                return Err(Stop::At(0, "illegal parameter entity reference"));
            }
            return junk;
        }
        // The first byte of a long character is enough to recognize a tag.
        let is_long = matches!(data.get(1), Some(0xc2..0xf5));
        if is_long && self.state == State::Epilog {
            return junk;
        }
        match byte(data, 1)? {
            b'?' => match instruction(data) {
                Err(Stop::At(0, _)) if self.state == State::Epilog => junk,
                result => result,
            },
            b'!' => match byte(data, 2)? {
                b'-' => comment(data, 3),
                b'[' => junk,
                _ if self.state == State::Epilog || self.has_type => {
                    declaration_name(data)?;
                    junk
                }
                _ => {
                    let (end, external) = document_type(data)?;
                    self.has_type = true;
                    self.skip_entities = external && !self.is_standalone;
                    Ok(end)
                }
            },
            _ if !is_name(data, 1, true)? => invalid(1),
            _ if self.state == State::Epilog => junk,
            _ => {
                self.state = State::Content;
                Ok(0)
            }
        }
    }

    /// Passes text on with `\n` for every line break.
    fn send_text(&mut self, text: &[u8], handler: &mut dyn Handler) {
        if !text.contains(&b'\r') {
            handler.text(text);
            return;
        }
        self.text.clear();
        for (i, &c) in text.iter().enumerate() {
            match c {
                b'\r' => self.text.push(b'\n'),
                b'\n' if i > 0 && text[i - 1] == b'\r' => {}
                _ => self.text.push(c),
            }
        }
        handler.text(&self.text);
    }

    /// Reads text up to the next markup, or up to `]]>` in a section.
    fn characters(&mut self, data: &[u8], last: bool, handler: &mut dyn Handler) -> Scan<usize> {
        let in_section = self.state == State::Cdata;
        let mut at = 0;
        let mut stop = None;
        while at < data.len() {
            let c = data[at];
            if !in_section && matches!(c, b'<' | b'&') {
                break;
            }
            if c == b']' && data[at..].starts_with(b"]]>") {
                if !in_section {
                    stop = Some(Stop::At(at + 2, INVALID_TOKEN));
                }
                break;
            }
            match char_length(data, at) {
                Ok(length) => at += length,
                Err(error) => {
                    stop = Some(error);
                    break;
                }
            }
        }
        if at == data.len() && !last {
            // The next part can change what these mean.
            let start = at.saturating_sub(2);
            let is_open = |&c: &u8| matches!(c, b']' | b'\r');
            if let Some(offset) = data[start..].iter().position(is_open) {
                at = start + offset;
            }
        }
        if at == 0 {
            return Err(stop.unwrap_or(Stop::Partial));
        }
        self.send_text(&data[..at], handler);
        Ok(at)
    }

    fn close(&mut self, handler: &mut dyn Handler) -> Scan<()> {
        handler.end_element().map_err(Stop::Other)?;
        self.open.pop();
        if self.open.is_empty() {
            self.state = State::Epilog;
        }
        Ok(())
    }

    /// Reads a token inside of the root element.
    fn inside(&mut self, data: &Text, last: bool, handler: &mut dyn Handler) -> Scan<usize> {
        if self.state == State::Cdata {
            if data.starts_with(b"]]>") {
                self.state = State::Content;
                return Ok(3);
            }
            return self.characters(data, last, handler);
        }
        match byte(data, 0)? {
            b'&' => {
                let end = reference(data, 0)?;
                let mut text = Vec::new();
                resolve(&data[..end], self.skip_entities, &mut text).map_err(|e| Stop::At(0, e))?;
                handler.text(&text);
                Ok(end)
            }
            b'<' => match byte(data, 1)? {
                b'/' => {
                    let name_end = name(data, 2)?;
                    let end = expect(data, skip_space(data, name_end)?, b">")?;
                    if self.open.last().map(Vec::as_slice) != Some(&data[2..name_end]) {
                        return Err(Stop::At(2, "mismatched tag"));
                    }
                    self.close(handler)?;
                    Ok(end)
                }
                b'?' => instruction(data),
                b'!' if byte(data, 2)? == b'-' => comment(data, 3),
                b'!' => {
                    // Like Expat, asks for six units of the encoding first.
                    // These are at most 18 bytes in UTF-8.
                    let units = |&c: &u8| match c {
                        _ if data.is_utf8 => 1,
                        0x80..0xc0 => 0,
                        0xf0.. => 2,
                        _ => 1,
                    };
                    if data[2] == b'[' && data[3..].iter().take(18).map(units).sum::<usize>() < 6 {
                        return Err(Stop::Partial);
                    }
                    let end = expect(data, 2, b"[CDATA[")?;
                    self.state = State::Cdata;
                    Ok(end)
                }
                _ => {
                    let tag = start_tag(data)?;
                    attributes(data, &tag, self.skip_entities, &mut self.attributes)?;
                    let name = &data[1..tag.name];
                    handler
                        .start_element(name, &self.attributes)
                        .map_err(Stop::Other)?;
                    self.open.push(name.to_vec());
                    if tag.is_empty {
                        self.close(handler)?;
                    }
                    Ok(tag.end)
                }
            },
            _ => self.characters(data, last, handler),
        }
    }

    fn error(&mut self, parsed: &[u8], message: &str) -> Error {
        self.position.advance(parsed);
        Error::new(format!(
            "XML parsing error at line {}, column {}: {message}",
            self.position.line, self.position.column
        ))
    }

    /// Parses the next part of the document. The last one can be empty.
    pub fn feed(&mut self, bytes: &[u8], last: bool, handler: &mut dyn Handler) -> Result<()> {
        let mut at = 0;
        if self.state == State::Start {
            self.raw.extend_from_slice(bytes);
            if self.start(last).is_err() {
                return if last {
                    Err(self.error(&[], UNCLOSED_TOKEN))
                } else {
                    Ok(())
                };
            }
        } else {
            self.decode(bytes);
        }
        if self.data.len() < self.wanted && !last {
            return Ok(());
        }
        // A declaration is only possible at the very start.
        let mut stop = None;
        if self.is_first && !self.data.is_empty() {
            match self.first_token() {
                Ok(end) => {
                    self.is_first = false;
                    at = end;
                }
                Err(error) => stop = Some(error),
            }
        }
        let data = std::mem::take(&mut self.data);
        while stop.is_none() && at < data.len() {
            let rest = &Text {
                bytes: &data[at..],
                is_utf8: self.encoding == Encoding::Utf8,
            };
            let result = match self.state {
                State::Content | State::Cdata => self.inside(rest, last, handler),
                _ => self.outside(rest),
            };
            match result {
                Ok(length) => at += length,
                Err(error) => stop = Some(error),
            }
        }
        let (offset, message) = match stop {
            Some(Stop::Other(error)) => return Err(error),
            Some(Stop::At(offset, message)) => (at + offset, message),
            Some(Stop::Partial | Stop::PartialCharacter | Stop::Open) | None if !last => {
                self.position.advance(&data[..at]);
                self.data = data;
                self.data.drain(..at);
                self.wanted = self.data.len() * 2;
                return Ok(());
            }
            Some(Stop::Partial) if self.state == State::Cdata => (at, "unclosed CDATA section"),
            Some(Stop::Partial) if self.raw.len() > 1 => (at, PARTIAL_CHARACTER),
            Some(Stop::Partial) => (at, UNCLOSED_TOKEN),
            Some(Stop::Open) => (at, self.junk()),
            Some(Stop::PartialCharacter) => (at, PARTIAL_CHARACTER),
            None if self.is_cut(&data) => {
                let is_byte = self.raw.len() == 1;
                (
                    at,
                    [PARTIAL_CHARACTER, UNCLOSED_TOKEN][usize::from(is_byte)],
                )
            }
            None if self.state == State::Epilog => return Ok(()),
            None if self.state == State::Cdata => {
                // The end of the section or a line break may have begun.
                let ends: [&[u8]; 3] = [b"]]", b"]", b"\r"];
                let open = ends.iter().find(|end| data.ends_with(end));
                (
                    at - open.map_or(0, |end| end.len()),
                    "unclosed CDATA section",
                )
            }
            None if self.state == State::Content && data.ends_with(b"\r") => (at - 1, NO_ELEMENT),
            None => (at, NO_ELEMENT),
        };
        Err(self.error(&data[..offset.min(data.len())], message))
    }

    /// Whether the end of the last character in UTF-16 is missing and no
    /// other error comes first.
    fn is_cut(&self, data: &[u8]) -> bool {
        match self.state {
            State::Cdata => self.raw.len() > 1,
            // A line break or the end of a section could begin there.
            State::Content if self.raw.len() == 1 => {
                !data.ends_with(b"\r") && !data.ends_with(b"]")
            }
            _ => !self.raw.is_empty(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Log(String);

    impl Handler for Log {
        fn start_element(&mut self, name: &[u8], attributes: &Attributes) -> Result<()> {
            self.0 += &format!("<{}", String::from_utf8_lossy(name));
            for (name, value) in attributes.iter() {
                let text = [name, b"=", value].concat();
                self.0 += &format!(" {:?}", String::from_utf8_lossy(&text));
            }
            self.0 += ">";
            Ok(())
        }

        fn end_element(&mut self) -> Result<()> {
            self.0 += "</>";
            Ok(())
        }

        fn text(&mut self, text: &[u8]) {
            self.0 += &String::from_utf8_lossy(text);
        }
    }

    /// Parses with parts of every size and checks that they all agree.
    fn parse(document: &[u8]) -> String {
        let run = |size: usize| {
            let mut parser = Parser::new();
            let mut log = Log::default();
            let parts = document.chunks(size).map(|part| (part, false));
            for (part, last) in parts.chain([(&b""[..], true)]) {
                if let Err(error) = parser.feed(part, last, &mut log) {
                    return error.to_string();
                }
            }
            log.0
        };
        let whole = run(document.len().max(1));
        for size in 1..document.len() {
            assert_eq!(run(size), whole, "parts of {size}");
        }
        whole
    }

    #[test]
    fn documents() {
        for (document, expected) in [
            ("<a/>", "<a></>"),
            ("\u{feff}<?xml version='1.0'?>\n<a></a>\n", "<a></>"),
            ("<!-- x - y --><?pi x?><a>t<!--c--></a><!--d-->", "<a>t</>"),
            ("<a b='1' c = \"2'\"/>", "<a \"b=1\" \"c=2'\"></>"),
            ("<a b='&lt;&#65;&#x42;\n&amp;\r\n'/>", "<a \"b=<AB & \"></>"),
            ("<a>&quot;x&apos;&gt;</a >", "<a>\"x'></>"),
            ("<a>1\r\n2\r3\n4</a>", "<a>1\n2\n3\n4</>"),
            ("<a><![CDATA[<b>]]]]></a>", "<a><b>]]</>"),
            ("<a>]] ></a>", "<a>]] ></>"),
            ("<!DOCTYPE a [<!ELEMENT a ANY> <!--'-->]><a/>", "<a></>"),
            ("<!DOCTYPE a SYSTEM 'x'><a>&b;</a>", "<a></>"),
            ("<?xml version='1.0' encoding='utf-8'?><a>ä</a>", "<a>ä</>"),
        ] {
            assert_eq!(parse(document.as_bytes()), expected, "{document}");
        }
    }

    #[test]
    fn names() {
        // A name can contain the dot, but not at the start. The other two
        // characters are not allowed.
        for (document, column) in [
            ("<ä·λ漢/>", None),
            ("<·/>", Some(1)),
            ("<a\u{2076}/>", Some(2)),
            ("<a\u{132}/>", Some(2)),
        ] {
            let text = parse(document.as_bytes());
            match column {
                None => assert_eq!(text, "<ä·λ漢></>"),
                Some(at) => {
                    let end = format!("line 1, column {at}: {INVALID_TOKEN}");
                    assert!(text.ends_with(&end), "{text}");
                }
            }
        }
    }

    #[test]
    fn encodings() {
        let latin1 = b"<?xml version='1.0' encoding='iso-8859-1'?><a>\xe4</a>";
        assert_eq!(parse(latin1), "<a>ä</>");
        // The mark is three characters in this encoding.
        let marked = b"\xef\xbb\xbf<?xml version='1.0' encoding='iso-8859-1'?><a b=1/>";
        assert!(parse(marked).contains("line 1, column 51:"));
        // Expat takes these letters in names, but not in UTF-8.
        let names = b"<?xml version='1.0' encoding='iso-8859-1'?><\xb5 a\xaa\xba='1'/>";
        assert_eq!(parse(names), "<\u{b5} \"a\u{aa}\u{ba}=1\"></>");
        let names = "\u{feff}<!DOCTYPE a [<?\u{b5}?>]><a\u{b5}/>";
        let wide: Vec<u8> = names.encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(parse(&wide), "<a\u{b5}></>");
        assert!(parse("<a\u{b5}/>".as_bytes()).contains("line 1, column 2:"));
        let ascii = b"<?xml version='1.0' encoding='us-ascii'?><a>\xe4</a>";
        assert!(parse(ascii).ends_with("not well-formed (invalid token)"));
        let text = "\u{feff}<a>ä\u{1f6eb}</a>";
        let big: Vec<u8> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
        let little: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(parse(&big), "<a>ä\u{1f6eb}</>");
        assert_eq!(parse(&little), "<a>ä\u{1f6eb}</>");
        let text = " \n<a>b</a>";
        let big: Vec<u8> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
        let little: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(parse(&big), "<a>b</>");
        assert_eq!(parse(&little), "<a>b</>");
        for start in [&b"\0"[..], b"\xff", b"\xfe", b"\xef", b"\xef\xbb"] {
            assert!(parse(start).ends_with(UNCLOSED_TOKEN));
        }
    }

    #[test]
    fn errors() {
        for (document, line, column, message) in [
            ("", 1, 0, NO_ELEMENT),
            (" \n ", 2, 1, NO_ELEMENT),
            ("<a>", 1, 3, NO_ELEMENT),
            ("<a><b></b>\r\n", 2, 0, NO_ELEMENT),
            ("<a", 1, 0, UNCLOSED_TOKEN),
            ("<a>ä<b c='", 1, 4, UNCLOSED_TOKEN),
            ("text", 1, 0, "syntax error"),
            ("<a/>text", 1, 4, "junk after document element"),
            ("<a/><b/>", 1, 4, "junk after document element"),
            ("<a>\n</b>", 2, 2, "mismatched tag"),
            (
                "<a/><?xml version='1.0'?>",
                1,
                4,
                "junk after document element",
            ),
            ("<a/><?XML ?>", 1, 9, INVALID_TOKEN),
            ("<a/><?xml", 1, 4, UNCLOSED_TOKEN),
            ("<a/>00Z\"/>", 1, 7, INVALID_TOKEN),
            ("<a/>\"/>\n", 1, 4, UNCLOSED_TOKEN),
            ("<a/>'x' ", 1, 4, "junk after document element"),
            ("<a/>'x'y", 1, 7, INVALID_TOKEN),
            ("<a/>%x", 1, 4, UNCLOSED_TOKEN),
            ("<a/>)x", 1, 5, INVALID_TOKEN),
            ("<a/><!x1 >", 1, 7, INVALID_TOKEN),
            ("<a/><!x >", 1, 4, "junk after document element"),
            (":?xml", 1, 0, "syntax error"),
            ("1?xml", 1, 1, INVALID_TOKEN),
            ("<?xml(version='1.0'?><a/>", 1, 5, INVALID_TOKEN),
            ("%a;b", 1, 0, "illegal parameter entity reference"),
            ("<a/>%a;", 1, 4, "junk after document element"),
            ("]]", 1, 0, UNCLOSED_TOKEN),
            ("<a/>]", 1, 4, "junk after document element"),
            ("<a/>]] ", 1, 4, "junk after document element"),
            ("<a/><€>", 1, 4, "junk after document element"),
            ("\u{feff}<a b=1/>", 1, 6, INVALID_TOKEN),
            (
                "\u{feff}<?xml version='1.0' encoding='x'?>",
                1,
                31,
                "unknown encoding",
            ),
            (
                "\u{feff}<a/><?xml version='1.0'?>",
                1,
                5,
                "junk after document element",
            ),
            ("<a>b\r", 1, 4, NO_ELEMENT),
            ("<a><![cd", 1, 3, UNCLOSED_TOKEN),
            ("<a><![CDATx", 1, 3, UNCLOSED_TOKEN),
            ("<a><![abcdef", 1, 6, INVALID_TOKEN),
            ("<a><![CDATA[x]]", 1, 13, "unclosed CDATA section"),
            ("<a><![CDATA[x]", 1, 13, "unclosed CDATA section"),
            ("<a><![CDATA[x\r", 1, 13, "unclosed CDATA section"),
            (
                "<?xml version='1.0' standalone='yes'?><!DOCTYPE a SYSTEM 'x'><a>&b;</a>",
                1,
                64,
                UNDEFINED_ENTITY,
            ),
            ("<a b=1/>", 1, 5, INVALID_TOKEN),
            ("<a b='<'/>", 1, 6, INVALID_TOKEN),
            ("<a b='1'c='2'/>", 1, 8, INVALID_TOKEN),
            ("<a>]]></a>", 1, 5, INVALID_TOKEN),
            ("<a>\u{1}</a>", 1, 3, INVALID_TOKEN),
            ("<a>&x y;</a>", 1, 5, INVALID_TOKEN),
            ("<a b='1' b='2'/>", 1, 9, "duplicate attribute"),
            ("<a>&x;</a>", 1, 3, UNDEFINED_ENTITY),
            ("<a><b c='&x;'/></a>", 1, 3, UNDEFINED_ENTITY),
            ("<a><b c='&#0;'/></a>", 1, 9, BAD_REFERENCE),
            ("<a>&#0;</a>", 1, 3, BAD_REFERENCE),
            ("<a><![CDATA[x", 1, 13, "unclosed CDATA section"),
            (
                "<?xml version='1.0' encoding='x'?><a/>",
                1,
                30,
                "unknown encoding",
            ),
            ("<?xml encoding='UTF-8'?><a/>", 1, 6, BAD_DECLARATION),
            ("<?xml version=?><a/>", 1, 14, BAD_DECLARATION),
            ("<?xml version= ?><a/>", 1, 15, BAD_DECLARATION),
            ("<?xml version=1.0?><a/>", 1, 14, BAD_DECLARATION),
            ("<?xml?><a/>", 1, 5, BAD_DECLARATION),
            ("<?xml ?><a/>", 1, 5, BAD_DECLARATION),
            ("<?xml version='1.0' x?><a/>", 1, 21, BAD_DECLARATION),
            (
                "<?xml version='1.0' encoding=''?><a/>",
                1,
                30,
                BAD_DECLARATION,
            ),
            (
                "<?xml version='1.0' encoding='UTF-16'?><a/>",
                1,
                30,
                "encoding specified in XML declaration is incorrect",
            ),
            (
                " <?xml version='1.0'?><a/>",
                1,
                1,
                "XML or text declaration not at start of entity",
            ),
        ] {
            let expected = format!("XML parsing error at line {line}, column {column}: {message}");
            assert_eq!(parse(document.as_bytes()), expected, "{document}");
        }
        let entity = "<!DOCTYPE a [<!ENTITY x 'y'>]><a/>";
        assert_eq!(parse(entity.as_bytes()), "XML entities are not supported");
        assert!(parse(b"<a>\xc3").ends_with(PARTIAL_CHARACTER));
        for (end, message) in [
            (&b"\n"[..], UNCLOSED_TOKEN),
            (b"\x3d\xd8", PARTIAL_CHARACTER),
            (b"\x3d\xd8\0", PARTIAL_CHARACTER),
        ] {
            let mut wide: Vec<u8> = "<a/>\n".encode_utf16().flat_map(u16::to_le_bytes).collect();
            wide.extend_from_slice(end);
            let expected = format!("XML parsing error at line 2, column 0: {message}");
            assert_eq!(parse(&wide), expected);
        }
        // Characters above U+FFFF are two units in UTF-16.
        for (end, column, message) in [
            ("😀😀", 4, UNCLOSED_TOKEN),
            ("😀😀😀", 7, INVALID_TOKEN),
            ("😀😀CD", 7, INVALID_TOKEN),
            ("CDAT😀", 11, INVALID_TOKEN),
        ] {
            let text = format!("\u{feff}<a><![{end}");
            let wide: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
            let expected = format!("XML parsing error at line 1, column {column}: {message}");
            assert_eq!(parse(&wide), expected, "{end}");
        }
    }
}
