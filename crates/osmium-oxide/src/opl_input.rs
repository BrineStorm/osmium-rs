// Ported from io/detail/opl_parser_functions.hpp and io/detail/opl_input_format.hpp of libosmium.
//
// Copyright 2013-2026 Jochen Topf <jochen@topf.org> and others (see README).
//
// Distributed under the Boost Software License, Version 1.0.
// The full text is in LICENSE.txt.
//! Reads OPL files, which have one object on every line.

use crate::error::{Error, Result};
use crate::location::{self, Location};
use crate::object::{
    Changeset, Data, Entity, Member, NodeRef, Object, Tags, TagsBuilder, c_str, user_name,
};
use crate::reader::{Output, Parser};
use crate::string_util::append_codepoint;
use crate::timestamp::Timestamp;
use crate::types::{EntityBits, ItemType};

/// An error in a line. Errors of the format get the position added.
#[derive(Debug)]
enum LineError {
    Opl(String, usize),
    Other(Error),
}

impl From<Error> for LineError {
    fn from(error: Error) -> Self {
        Self::Other(error)
    }
}

type LineResult<T> = std::result::Result<T, LineError>;

fn error<T>(message: impl Into<String>, at: usize) -> LineResult<T> {
    Err(LineError::Opl(message.into(), at))
}

fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t')
}

/// The attributes that were on the line already.
#[derive(Default)]
struct Seen(Vec<u8>);

impl Seen {
    fn check(&mut self, c: u8, name: &str) -> LineResult<()> {
        if self.0.contains(&c) {
            let text = format!("Duplicate attribute: {name} ({})", char::from(c));
            return error(text, 0);
        }
        self.0.push(c);
        Ok(())
    }
}

struct Line<'a> {
    data: &'a [u8],
    at: usize,
}

impl Line<'_> {
    /// The next byte, 0 at the end.
    fn peek(&self) -> u8 {
        self.data.get(self.at).copied().unwrap_or(0)
    }

    /// Whether something other than white space follows.
    fn non_empty(&self) -> bool {
        self.at < self.data.len() && !is_space(self.peek())
    }

    fn space(&mut self) -> LineResult<()> {
        if !is_space(self.peek()) {
            return error("expected space or tab character", self.at);
        }
        while is_space(self.peek()) {
            self.at += 1;
        }
        Ok(())
    }

    fn skip_section(&mut self) {
        while self.non_empty() {
            self.at += 1;
        }
    }

    /// Moves to the next attribute and returns its letter.
    fn attribute(&mut self) -> LineResult<Option<u8>> {
        if self.at >= self.data.len() {
            return Ok(None);
        }
        self.space()?;
        if self.at >= self.data.len() {
            return Ok(None);
        }
        self.at += 1;
        Ok(Some(self.data[self.at - 1]))
    }

    fn unknown_attribute<T>(&self) -> LineResult<T> {
        error("unknown attribute", self.at - 1)
    }

    fn escaped(&mut self, out: &mut Vec<u8>) -> LineResult<()> {
        let mut value = 0u32;
        for _ in 0..8 {
            if self.at >= self.data.len() {
                return error("eol", self.at);
            }
            let c = self.peek();
            if c == b'%' {
                self.at += 1;
                append_codepoint(out, if value == 0 { u32::from(b'%') } else { value });
                return Ok(());
            }
            let Some(digit) = char::from(c).to_digit(16) else {
                return error("not a hex char", self.at);
            };
            value = (value << 4) | digit;
            self.at += 1;
        }
        error("hex escape too long", self.at)
    }

    fn string(&mut self) -> LineResult<Vec<u8>> {
        let mut out = Vec::new();
        while self.non_empty() && !matches!(self.peek(), b',' | b'=') {
            let c = self.peek();
            self.at += 1;
            if c == b'%' {
                self.escaped(&mut out)?;
            } else {
                out.push(c);
            }
        }
        Ok(out)
    }

    fn int(&mut self, min: i64, max: i64) -> LineResult<i64> {
        let negative = self.peek() == b'-';
        if negative {
            self.at += 1;
        }
        if !self.peek().is_ascii_digit() {
            return error("expected integer", self.at);
        }
        // Negative because that range is larger by one.
        let mut value = 0i64;
        while self.peek().is_ascii_digit() {
            let digit = i64::from(self.peek() - b'0');
            let next = value.checked_mul(10).and_then(|v| v.checked_sub(digit));
            match next {
                Some(next) => value = next,
                None => return error("integer too long", self.at),
            }
            self.at += 1;
        }
        let value = if negative {
            Some(value)
        } else {
            value.checked_neg()
        };
        match value {
            Some(value) if (min..=max).contains(&value) => Ok(value),
            // A negative number is only too small when there is a sign.
            _ => error("integer too long", self.at),
        }
    }

    fn id(&mut self) -> LineResult<i64> {
        self.int(i64::MIN, i64::MAX)
    }

    fn number(&mut self) -> LineResult<u32> {
        let value = self.int(0, i64::from(u32::MAX))?;
        Ok(u32::try_from(value).unwrap_or(0))
    }

    fn visible(&mut self) -> LineResult<bool> {
        let visible = match self.peek() {
            b'V' => true,
            b'D' => false,
            _ => return error("invalid visible flag", self.at),
        };
        self.at += 1;
        Ok(visible)
    }

    fn timestamp(&mut self) -> LineResult<Timestamp> {
        if !self.non_empty() {
            return Ok(Timestamp::default());
        }
        let Ok((timestamp, _)) = Timestamp::parse_start(&self.data[self.at..]) else {
            return error("can not parse timestamp", self.at);
        };
        self.at += 20;
        Ok(timestamp)
    }

    fn char(&mut self, c: u8) -> LineResult<()> {
        if self.peek() != c {
            return error(format!("expected '{}'", char::from(c)), self.at);
        }
        self.at += 1;
        Ok(())
    }

    /// A coordinate, which can be missing.
    fn coordinate(&mut self, value: &mut i32) -> LineResult<()> {
        if self.non_empty() {
            *value = location::parse_coordinate(self.data, &mut self.at)?;
        }
        Ok(())
    }

    /// Skips a section and returns its start. It is parsed after all the
    /// attributes were found.
    fn section(&mut self) -> usize {
        let start = self.at;
        self.skip_section();
        start
    }

    fn tags(&mut self, start: Option<usize>) -> LineResult<Tags> {
        let mut tags = TagsBuilder::default();
        let Some(start) = start else {
            return Ok(Tags::default());
        };
        self.at = start;
        if !self.non_empty() {
            return Ok(Tags::default());
        }
        loop {
            let key = self.string()?;
            self.char(b'=')?;
            let value = self.string()?;
            tags.push(&key, &value)?;
            if !self.non_empty() {
                return Ok(tags.take());
            }
            self.char(b',')?;
        }
    }

    fn way_nodes(&mut self, start: usize) -> LineResult<Vec<NodeRef>> {
        let mut nodes = Vec::new();
        self.at = start;
        while self.non_empty() {
            self.char(b'n')?;
            let mut node = NodeRef {
                id: self.id()?,
                location: Location::default(),
            };
            if self.peek() == b'x' {
                self.at += 1;
                node.location.x = location::parse_coordinate(self.data, &mut self.at)?;
                if self.peek() == b'y' {
                    self.at += 1;
                    node.location.y = location::parse_coordinate(self.data, &mut self.at)?;
                }
            }
            nodes.push(node);
            if !self.non_empty() {
                break;
            }
            self.char(b',')?;
        }
        Ok(nodes)
    }

    fn members(&mut self, start: usize) -> LineResult<Vec<Member>> {
        let mut members = Vec::new();
        self.at = start;
        while self.non_empty() {
            let item_type = ItemType::from_char(self.peek());
            if !item_type.is_nwr() {
                return error("unknown object type", self.at);
            }
            self.at += 1;
            let id = self.id()?;
            self.char(b'@')?;
            let role = self.string()?;
            members.push(Member::new(item_type, id, &role)?);
            if !self.non_empty() {
                break;
            }
            self.char(b',')?;
        }
        Ok(members)
    }

    fn object(&mut self, item_type: ItemType) -> LineResult<Object> {
        let mut object = Object::new(Data::Node(Location::default()));
        object.id = self.id()?;
        let mut seen = Seen::default();
        let mut tags = None;
        let mut list = None;
        let mut location = Location::default();
        while let Some(c) = self.attribute()? {
            match (c, item_type) {
                (b'v', _) => {
                    seen.check(c, "version")?;
                    object.set_version(self.number()?);
                }
                (b'd', _) => {
                    seen.check(c, "visible")?;
                    object.set_deleted(!self.visible()?);
                }
                (b'c', _) => {
                    seen.check(c, "changeset_id")?;
                    object.changeset = self.number()?;
                }
                (b't', _) => {
                    seen.check(c, "timestamp")?;
                    object.timestamp = self.timestamp()?;
                }
                (b'i', _) => {
                    seen.check(c, "uid")?;
                    object.uid = self.number()?;
                }
                (b'u', _) => {
                    seen.check(c, "user")?;
                    object.user = user_name(&self.string()?).into();
                }
                (b'T', _) => {
                    seen.check(c, "tags")?;
                    tags = Some(self.section());
                }
                (b'x', ItemType::Node) => {
                    seen.check(c, "lon")?;
                    self.coordinate(&mut location.x)?;
                }
                (b'y', ItemType::Node) => {
                    seen.check(c, "lat")?;
                    self.coordinate(&mut location.y)?;
                }
                (b'N', ItemType::Way) => {
                    seen.check(c, "nodes")?;
                    list = Some(self.section());
                }
                (b'M', ItemType::Relation) => {
                    seen.check(c, "members")?;
                    list = Some(self.section());
                }
                _ => return self.unknown_attribute(),
            }
        }
        object.tags = self.tags(tags)?;
        let list = list.unwrap_or(self.data.len());
        object.data = match item_type {
            ItemType::Way => Data::Way(Box::new(self.way_nodes(list)?)),
            ItemType::Relation => Data::Relation(Box::new(self.members(list)?)),
            _ if location.valid() => Data::Node(location),
            _ => Data::Node(Location::default()),
        };
        Ok(object)
    }

    fn changeset(&mut self) -> LineResult<Changeset> {
        let mut changeset = Changeset {
            id: self.number()?,
            ..Changeset::default()
        };
        let mut seen = Seen::default();
        let mut tags = None;
        while let Some(c) = self.attribute()? {
            match c {
                b'k' => {
                    seen.check(c, "num_changes")?;
                    changeset.num_changes = self.number()?;
                }
                b's' => {
                    seen.check(c, "created_at")?;
                    changeset.created_at = self.timestamp()?;
                }
                b'e' => {
                    seen.check(c, "closed_at")?;
                    changeset.closed_at = self.timestamp()?;
                }
                b'd' => {
                    seen.check(c, "num_comments")?;
                    changeset.num_comments = self.number()?;
                }
                b'i' => {
                    seen.check(c, "uid")?;
                    changeset.uid = self.number()?;
                }
                b'u' => {
                    seen.check(c, "user")?;
                    changeset.user = user_name(&self.string()?).to_vec();
                }
                b'x' => {
                    seen.check(c, "min_x")?;
                    self.coordinate(&mut changeset.bounds.bottom_left.x)?;
                }
                b'y' => {
                    seen.check(c, "min_y")?;
                    self.coordinate(&mut changeset.bounds.bottom_left.y)?;
                }
                b'X' => {
                    seen.check(c, "max_x")?;
                    self.coordinate(&mut changeset.bounds.top_right.x)?;
                }
                b'Y' => {
                    seen.check(c, "max_y")?;
                    self.coordinate(&mut changeset.bounds.top_right.y)?;
                }
                b'T' => {
                    seen.check(c, "tags")?;
                    tags = Some(self.section());
                }
                _ => return self.unknown_attribute(),
            }
        }
        changeset.tags = self.tags(tags)?;
        Ok(changeset)
    }
}

/// Parses a line. Returns `None` for comments and types that are not read.
fn parse_line(data: &[u8], types: EntityBits) -> LineResult<Option<Entity>> {
    let mut line = Line { data, at: 1 };
    let item_type = match line.data.first() {
        None | Some(b'#') => return Ok(None),
        Some(&c @ (b'n' | b'w' | b'r' | b'c')) => ItemType::from_char(c),
        Some(_) => return error("unknown type", 0),
    };
    if !types.has_type(item_type) {
        return Ok(None);
    }
    Ok(Some(if item_type == ItemType::Changeset {
        Entity::Changeset(Box::new(line.changeset()?))
    } else {
        Entity::Object(line.object(item_type)?)
    }))
}

#[derive(Default)]
pub(crate) struct OplParser {
    /// The start of a line without its end.
    rest: Vec<u8>,
    count: u64,
}

impl OplParser {
    fn line(&mut self, line: &[u8], out: &mut Output) -> Result<()> {
        let line = c_str(line);
        match line.first() {
            None => return Ok(()),
            Some(b'n') => out.start(ItemType::Node),
            Some(b'w' | b'c') => out.start(ItemType::Way),
            Some(b'r') => out.start(ItemType::Relation),
            Some(_) => {}
        }
        match parse_line(line, out.types()) {
            Ok(Some(entity)) => out.push(entity),
            Ok(None) => {}
            Err(LineError::Other(error)) => return Err(error),
            Err(LineError::Opl(message, column)) => {
                return Err(Error::new(format!(
                    "OPL error: {message} on line {} column {column}",
                    self.count
                )));
            }
        }
        self.count += 1;
        Ok(())
    }
}

impl Parser for OplParser {
    fn feed(&mut self, mut data: &[u8], last: bool, out: &mut Output) -> Result<()> {
        let is_end = |c: &u8| matches!(c, b'\n' | b'\r');
        while let Some(end) = data.iter().position(is_end) {
            if self.rest.is_empty() {
                self.line(&data[..end], out)?;
            } else {
                let mut line = std::mem::take(&mut self.rest);
                line.extend_from_slice(&data[..end]);
                self.line(&line, out)?;
            }
            data = &data[end + 1..];
        }
        self.rest.extend_from_slice(data);
        if last {
            let line = std::mem::take(&mut self.rest);
            self.line(&line, out)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opl_output::OplOutput;
    use crate::output::OutputFormat;

    fn failure(line: &str) -> String {
        match parse_line(line.as_bytes(), EntityBits::ALL) {
            Err(LineError::Opl(message, column)) => format!("{message} {column}"),
            Err(LineError::Other(error)) => error.to_string(),
            Ok(_) => "no error".into(),
        }
    }

    // Some of the cases are based on test_opl_parser.cpp.
    #[test]
    fn errors() {
        for (line, expected) in [
            ("x", "unknown type 0"),
            ("n", "expected integer 1"),
            ("n1v2", "expected space or tab character 2"),
            ("n1 z", "unknown attribute 3"),
            ("n1 v", "expected integer 4"),
            ("n1 v-1", "integer too long 6"),
            ("n1 v4294967296", "integer too long 14"),
            ("n9223372036854775808", "integer too long 20"),
            ("n1 v1 v2", "Duplicate attribute: version (v) 0"),
            ("n1 dX", "invalid visible flag 4"),
            ("n1 tx", "can not parse timestamp 4"),
            ("n1 Tx", "expected '=' 5"),
            ("n1 Tx=y=z", "expected ',' 7"),
            ("n1 u%x%", "not a hex char 5"),
            ("n1 u%1234567", "eol 12"),
            ("n1 u%12345678%", "hex escape too long 13"),
            ("n1 xa", "wrong format for coordinate: 'a'"),
            ("n1 Nn1", "unknown attribute 3"),
            // A node of a way is written like this when its location is
            // missing.
            ("w1 Nn1xy", "wrong format for coordinate: 'y'"),
            ("w1 Nx1", "expected 'n' 4"),
            ("w1 Nn", "expected integer 5"),
            ("r1 Mx1@", "unknown object type 4"),
            ("r1 Mn1", "expected '@' 6"),
            ("c1 M", "unknown attribute 3"),
        ] {
            assert_eq!(failure(line), expected, "{line}");
        }
    }

    #[test]
    fn lines_survive_a_round_trip() {
        let mut output = OplOutput::new(&[("locations_on_ways", "true")]);
        for line in [
            "n-9223372036854775808 v0 dV c0 t i0 u T x y\n",
            "n1 v2 dD c3 t2015-01-01T00:00:00Z i4 ua%20%b Tk=v,a%3d%b= x1.5 y-2.0000001\n",
            "w1 v1 dV c1 t i0 u T Nn1x1y2,n-2x3y-4\n",
            "r1 v1 dV c1 t i0 u T Mn1@,w2@in%2c%ner,r3@x\n",
            "c1 k2 s2015-01-01T00:00:00Z e d3 i4 uu x1 y2 X3 Y4 Ta=b\n",
        ] {
            let mut entities = Output::new(EntityBits::ALL, false);
            let mut parser = OplParser::default();
            // Every split of the line has the same result.
            let (a, b) = line.as_bytes().split_at(line.len() / 2);
            parser.feed(a, false, &mut entities).unwrap();
            parser.feed(b, true, &mut entities).unwrap();
            let mut text = Vec::new();
            let buffer = entities.finish().unwrap();
            output.buffer(&buffer, &mut text).unwrap();
            assert_eq!(String::from_utf8(text).unwrap(), line);
        }
    }
}
