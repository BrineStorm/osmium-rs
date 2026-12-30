// Ported from io/detail/debug_output_format.hpp of libosmium.
//
// Copyright 2013-2026 Jochen Topf <jochen@topf.org> and others (see README).
//
// Distributed under the Boost Software License, Version 1.0.
// The full text is in LICENSE.txt.
//! Writes the debug format, which is made for people.

use crate::bounds::Bounds;
use crate::buffer::Buffer;
use crate::crc::Crc32;
use crate::error::Result;
use crate::file::File;
use crate::header::Header;
use crate::location::Location;
use crate::metadata::Metadata;
use crate::object::{Changeset, Data, Diff, Entity, Object, Tags};
use crate::output::OutputFormat;
use crate::string_util::{append_debug, append_int};
use crate::timestamp::Timestamp;
use crate::types::ItemType;
use std::io::Write;

const BOLD: &str = "\x1b[1m";
const RED: &str = "\x1b[31m";
const BLUE: &str = "\x1b[34m";
const CYAN: &str = "\x1b[36m";
const WHITE: &str = "\x1b[37m";
const BACKGROUND_RED: &str = "\x1b[41m";
const BACKGROUND_GREEN: &str = "\x1b[42m";
const RESET: &str = "\x1b[0m";

#[derive(Clone, Copy)]
pub(crate) struct DebugOutput {
    metadata: Metadata,
    color: bool,
    crc: bool,
    diff: bool,
}

/// The number of digits of the largest index in a list with this length.
fn print_width(count: usize) -> usize {
    count.saturating_sub(1).max(1).ilog10() as usize + 1
}

struct Block<'a> {
    options: DebugOutput,
    out: &'a mut Vec<u8>,
    /// The sign of the current object. Changesets keep that of the last object.
    diff: Option<u8>,
}

impl Block<'_> {
    fn text(&mut self, text: &str) {
        self.out.extend_from_slice(text.as_bytes());
    }

    fn int(&mut self, value: impl Into<i64>) {
        append_int(self.out, value.into());
    }

    fn count(&mut self, value: usize) {
        self.text(&value.to_string());
    }

    fn color(&mut self, color: &str) {
        if self.options.color {
            self.text(color);
        }
    }

    fn colored(&mut self, color: &str, text: &str) {
        self.color(color);
        self.text(text);
        self.color(RESET);
    }

    fn sign(&mut self) {
        let Some(sign) = self.diff else {
            return;
        };
        let background = match sign {
            b'-' => BACKGROUND_RED,
            b'+' => BACKGROUND_GREEN,
            _ => "",
        };
        if self.options.color && !background.is_empty() {
            self.text(background);
            self.text(WHITE);
            self.text(BOLD);
            self.out.push(sign);
            self.text(RESET);
        } else {
            self.out.push(sign);
        }
    }

    fn string(&mut self, text: &[u8]) -> Result<()> {
        self.out.push(b'"');
        self.color(BLUE);
        let (prefix, suffix) = if self.options.color {
            (RED, BLUE)
        } else {
            ("", "")
        };
        append_debug(self.out, text, prefix, suffix)?;
        self.color(RESET);
        self.out.push(b'"');
        Ok(())
    }

    fn object_type(&mut self, item_type: ItemType, visible: bool) {
        self.sign();
        self.colored(if visible { BOLD } else { WHITE }, item_type.name());
        self.out.push(b' ');
    }

    fn field(&mut self, name: &str) {
        self.sign();
        self.text("  ");
        self.comment_field(name);
    }

    fn comment_field(&mut self, name: &str) {
        self.colored(CYAN, name);
        self.text(": ");
    }

    fn counter(&mut self, width: usize, n: usize) {
        self.colored(WHITE, &format!("    {n:0width$}: "));
    }

    fn error(&mut self, text: &str) {
        self.colored(RED, text);
    }

    fn timestamp(&mut self, timestamp: Timestamp) {
        if timestamp.valid() {
            timestamp.append_iso(self.out);
            self.text(" (");
            self.int(timestamp.0);
            self.out.push(b')');
        } else {
            self.error("NOT SET");
        }
        self.out.push(b'\n');
    }

    fn metadata(&mut self, object: &Object) -> Result<()> {
        let metadata = self.options.metadata;
        self.int(object.id);
        if object.visible() {
            self.text(" visible\n");
        } else {
            self.error(" deleted\n");
        }
        if metadata.version {
            self.field("version");
            self.text("  ");
            self.int(object.version());
            self.out.push(b'\n');
        }
        if metadata.changeset {
            self.field("changeset");
            self.int(object.changeset);
            self.out.push(b'\n');
        }
        if metadata.timestamp {
            self.field("timestamp");
            self.timestamp(object.timestamp);
        }
        if metadata.user || metadata.uid {
            self.field("user");
            self.text("     ");
            if metadata.uid {
                self.int(object.uid);
                self.out.push(b' ');
            }
            if metadata.user {
                self.string(&object.user)?;
            }
            self.out.push(b'\n');
        }
        Ok(())
    }

    fn tags(&mut self, tags: &Tags, padding: &str) -> Result<()> {
        if tags.is_empty() {
            return Ok(());
        }
        self.field("tags");
        self.text(padding);
        self.text("     ");
        self.count(tags.len());
        self.out.push(b'\n');
        let width = tags.iter().map(|tag| tag.0.len()).max().unwrap_or(0);
        for (key, value) in tags.iter() {
            self.sign();
            self.text("    ");
            self.string(key)?;
            self.text(&" ".repeat(width - key.len()));
            self.text(" = ");
            self.string(value)?;
            self.out.push(b'\n');
        }
        Ok(())
    }

    fn location(&mut self, location: Location) {
        self.field("lon/lat");
        self.text("  ");
        location.append_without_check(self.out, b',');
        if !location.valid() {
            self.error(" INVALID LOCATION!");
        }
        self.out.push(b'\n');
    }

    fn bounds(&mut self, bounds: &Bounds) {
        self.field("box l/b/r/t");
        if bounds.bottom_left.is_undefined() && bounds.top_right.is_undefined() {
            self.error("BOX NOT SET!\n");
            return;
        }
        bounds.bottom_left.append_without_check(self.out, b',');
        self.out.push(b' ');
        bounds.top_right.append_without_check(self.out, b',');
        if !bounds.valid() {
            self.error(" INVALID BOX!");
        }
        self.out.push(b'\n');
    }

    fn crc(&mut self, padding: &str, crc: Crc32) {
        self.field("crc32");
        self.text(&format!("{padding}{:x}\n", crc.checksum()));
    }

    fn object(&mut self, object: &Object, diff: Diff) -> Result<()> {
        self.diff = self.options.diff.then(|| diff.to_char());
        self.object_type(object.item_type(), object.visible());
        self.metadata(object)?;
        if let Data::Node(location) = object.data
            && object.visible()
        {
            self.location(location);
        }
        self.tags(&object.tags, "")?;
        match &object.data {
            Data::Node(_) => {}
            Data::Way(nodes) => {
                self.field("nodes");
                self.text("    ");
                self.count(nodes.len());
                match nodes.as_slice() {
                    [] | [_] => self.error(" LESS THAN 2 NODES!\n"),
                    all if all.len() > 2000 => self.error(" MORE THAN 2000 NODES!\n"),
                    [first, .., last] if first.id == last.id => self.text(" (closed)\n"),
                    _ => self.text(" (open)\n"),
                }
                let width = print_width(nodes.len());
                for (n, node) in nodes.iter().enumerate() {
                    self.sign();
                    self.counter(width, n);
                    self.text(&format!("{:10}", node.id));
                    if node.location.valid() {
                        self.text(" (");
                        node.location.append_without_check(self.out, b',');
                        self.out.push(b')');
                    }
                    self.out.push(b'\n');
                }
            }
            Data::Relation(members) => {
                self.field("members");
                self.text("  ");
                self.count(members.len());
                self.out.push(b'\n');
                let width = print_width(members.len());
                for (n, member) in members.iter().enumerate() {
                    self.sign();
                    self.counter(width, n);
                    let name = match member.item_type {
                        ItemType::Way => "way ",
                        ItemType::Relation => "rel ",
                        _ => "node",
                    };
                    self.text(&format!("{name} {:10} ", member.id));
                    self.string(&member.role)?;
                    self.out.push(b'\n');
                }
            }
        }
        if self.options.crc {
            let mut crc = Crc32::default();
            crc.update_object(object);
            self.crc("    ", crc);
        }
        self.out.push(b'\n');
        Ok(())
    }

    fn changeset(&mut self, changeset: &Changeset) -> Result<()> {
        self.object_type(ItemType::Changeset, true);
        self.int(changeset.id);
        self.out.push(b'\n');
        self.field("num changes");
        self.int(changeset.num_changes);
        if changeset.num_changes == 0 {
            self.error(" NO CHANGES!");
        }
        self.out.push(b'\n');
        self.field("created at");
        self.out.push(b' ');
        self.timestamp(changeset.created_at);
        self.field("closed at");
        self.text("  ");
        if changeset.is_open() {
            self.error("OPEN!\n");
        } else {
            self.timestamp(changeset.closed_at);
        }
        self.field("user");
        self.text("       ");
        self.int(changeset.uid);
        self.out.push(b' ');
        self.string(&changeset.user)?;
        self.out.push(b'\n');
        self.bounds(&changeset.bounds);
        self.tags(&changeset.tags, "  ")?;
        if changeset.num_comments > 0 {
            self.field("comments");
            self.text("   ");
            self.int(changeset.num_comments);
            self.out.push(b'\n');
            let width = print_width(changeset.num_comments as usize);
            let indent = " ".repeat(6 + width);
            for (n, comment) in changeset.discussion.iter().enumerate() {
                self.counter(width, n);
                self.comment_field("date");
                self.timestamp(comment.date);
                self.text(&indent);
                self.comment_field("user");
                self.int(comment.uid);
                self.out.push(b' ');
                self.string(&comment.user)?;
                self.out.push(b'\n');
                self.text(&indent);
                self.comment_field("text");
                self.string(&comment.text)?;
                self.out.push(b'\n');
            }
        }
        if self.options.crc {
            let mut crc = Crc32::default();
            crc.update_changeset(changeset);
            self.crc("      ", crc);
        }
        self.out.push(b'\n');
        Ok(())
    }
}

impl DebugOutput {
    pub fn from_file(file: &File) -> Result<Self> {
        let options = &file.options;
        Ok(Self {
            metadata: Metadata::parse(options.get("add_metadata"))?,
            color: options.is_true("color"),
            crc: options.is_true("add_crc32"),
            diff: options.is_true("diff"),
        })
    }

    fn block<'a>(&self, out: &'a mut Vec<u8>) -> Block<'a> {
        Block {
            options: *self,
            out,
            diff: None,
        }
    }
}

impl OutputFormat for DebugOutput {
    fn header(&mut self, header: &Header, out: &mut Vec<u8>) -> Result<()> {
        if self.diff {
            return Ok(());
        }
        let mut block = self.block(out);
        block.colored(BOLD, "header\n");
        block.field("multiple object versions");
        block.text(if header.has_multiple_object_versions {
            "yes\n"
        } else {
            "no\n"
        });
        block.field("bounding boxes");
        block.text("\n");
        for bounds in &header.boxes {
            block.text("    ");
            bounds.bottom_left.append(block.out, b',')?;
            block.text(" ");
            bounds.top_right.append(block.out, b',')?;
            block.text("\n");
        }
        block.field("options");
        block.text("\n");
        for (key, value) in header.options.iter() {
            block
                .out
                .extend([b"    ", &key[..], b" = ", value, b"\n"].concat());
        }
        // Writing to a vector does not fail.
        let _ = write!(block.out, "\n{}\n\n", "=".repeat(45));
        Ok(())
    }

    fn buffer(&mut self, buffer: &Buffer, out: &mut Vec<u8>) -> Result<()> {
        let mut block = self.block(out);
        for (entity, diff) in buffer.compared() {
            match entity {
                Entity::Object(object) => block.object(object, diff)?,
                Entity::Changeset(changeset) => block.changeset(changeset)?,
            }
        }
        Ok(())
    }
}

#[test]
fn width_of_counters() {
    let cases = [(0, 1), (1, 1), (10, 1), (11, 2), (100, 2), (101, 3)];
    for (count, width) in cases {
        assert_eq!(print_width(count), width, "{count}");
    }
}
