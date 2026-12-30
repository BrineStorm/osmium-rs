// Ported from io/detail/xml_output_format.hpp of libosmium.
//
// Copyright 2013-2026 Jochen Topf <jochen@topf.org> and others (see README).
//
// Distributed under the Boost Software License, Version 1.0.
// The full text is in LICENSE.txt.
//! Writes XML files.

use crate::buffer::Buffer;
use crate::error::Result;
use crate::file::File;
use crate::header::Header;
use crate::location::{Location, append_coordinate};
use crate::metadata::Metadata;
use crate::object::{Changeset, Data, Entity, Object, Tags};
use crate::output::OutputFormat;
use crate::string_util::{append_int, append_xml};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Operation {
    None,
    Create,
    Modify,
    Delete,
}

impl Operation {
    fn of(object: &Object) -> Self {
        match (!object.visible(), object.version()) {
            (true, _) => Self::Delete,
            (false, 1) => Self::Create,
            (false, _) => Self::Modify,
        }
    }

    fn name(self) -> Option<&'static [u8]> {
        match self {
            Self::None => None,
            Self::Create => Some(b"create"),
            Self::Modify => Some(b"modify"),
            Self::Delete => Some(b"delete"),
        }
    }
}

pub(crate) struct XmlOutput {
    metadata: Metadata,
    visible_flag: bool,
    change_ops: bool,
    locations_on_ways: bool,
}

fn number(out: &mut Vec<u8>, name: &[u8], value: impl Into<i64>) {
    out.push(b' ');
    out.extend_from_slice(name);
    out.extend_from_slice(b"=\"");
    append_int(out, value.into());
    out.push(b'"');
}

fn text(out: &mut Vec<u8>, name: &[u8], value: &[u8]) {
    out.push(b' ');
    out.extend_from_slice(name);
    out.extend_from_slice(b"=\"");
    append_xml(out, value);
    out.push(b'"');
}

fn lat_lon(out: &mut Vec<u8>, lat: &[u8], lon: &[u8], location: Location) {
    for (name, value) in [(lat, location.y), (lon, location.x)] {
        out.push(b' ');
        out.extend_from_slice(name);
        out.extend_from_slice(b"=\"");
        append_coordinate(out, value);
        out.push(b'"');
    }
}

fn spaces(out: &mut Vec<u8>, count: usize) {
    out.resize(out.len() + count, b' ');
}

fn write_tags(out: &mut Vec<u8>, tags: &Tags, indent: usize) {
    for (key, value) in tags.iter() {
        spaces(out, indent);
        out.extend_from_slice(b"  <tag");
        text(out, b"k", key);
        text(out, b"v", value);
        out.extend_from_slice(b"/>\n");
    }
}

fn change_operation(out: &mut Vec<u8>, last: &mut Operation, operation: Operation) {
    if operation == *last {
        return;
    }
    for (start, operation) in [(&b"  </"[..], *last), (b"  <", operation)] {
        if let Some(name) = operation.name() {
            out.extend_from_slice(start);
            out.extend_from_slice(name);
            out.extend_from_slice(b">\n");
        }
    }
    *last = operation;
}

impl XmlOutput {
    pub fn from_file(file: &File) -> Result<Self> {
        let options = &file.options;
        let change_ops = options.is_true("xml_change_format");
        let with_visible =
            file.has_multiple_object_versions || options.is_true("force_visible_flag");
        Ok(Self {
            metadata: Metadata::parse(options.get("add_metadata"))?,
            visible_flag: with_visible && !change_ops,
            change_ops,
            locations_on_ways: options.is_true("locations_on_ways"),
        })
    }

    fn metadata(&self, object: &Object, out: &mut Vec<u8>) {
        number(out, b"id", object.id);
        if self.metadata.version && object.version() != 0 {
            number(out, b"version", object.version());
        }
        if self.metadata.timestamp && object.timestamp.valid() {
            out.extend_from_slice(b" timestamp=\"");
            object.timestamp.append_iso(out);
            out.push(b'"');
        }
        if self.metadata.uid && object.uid != 0 {
            number(out, b"uid", object.uid);
        }
        if self.metadata.user && !object.user.is_empty() {
            text(out, b"user", &object.user);
        }
        if self.metadata.changeset && object.changeset != 0 {
            number(out, b"changeset", object.changeset);
        }
        if self.visible_flag {
            let visible: &[u8] = if object.visible() { b"true" } else { b"false" };
            text(out, b"visible", visible);
        }
    }

    fn object(&self, object: &Object, out: &mut Vec<u8>) {
        let indent = if self.change_ops { 4 } else { 2 };
        let name = object.item_type().name().as_bytes();
        spaces(out, indent);
        out.push(b'<');
        out.extend_from_slice(name);
        self.metadata(object, out);
        let is_empty = match &object.data {
            Data::Node(location) => {
                if location.is_set() {
                    lat_lon(out, b"lat", b"lon", *location);
                }
                true
            }
            Data::Way(nodes) => nodes.is_empty(),
            Data::Relation(members) => members.is_empty(),
        };
        if is_empty && object.tags.is_empty() {
            out.extend_from_slice(b"/>\n");
            return;
        }
        out.extend_from_slice(b">\n");
        match &object.data {
            Data::Node(_) => {}
            Data::Way(nodes) => {
                for node in nodes.iter() {
                    spaces(out, indent);
                    out.extend_from_slice(b"  <nd");
                    number(out, b"ref", node.id);
                    if self.locations_on_ways && node.location.is_set() {
                        lat_lon(out, b"lat", b"lon", node.location);
                    }
                    out.extend_from_slice(b"/>\n");
                }
            }
            Data::Relation(members) => {
                for member in members.iter() {
                    spaces(out, indent);
                    out.extend_from_slice(b"  <member");
                    text(out, b"type", member.item_type.name().as_bytes());
                    number(out, b"ref", member.id);
                    text(out, b"role", &member.role);
                    out.extend_from_slice(b"/>\n");
                }
            }
        }
        write_tags(out, &object.tags, indent);
        spaces(out, indent);
        out.extend_from_slice(b"</");
        out.extend_from_slice(name);
        out.extend_from_slice(b">\n");
    }
}

fn write_changeset(changeset: &Changeset, out: &mut Vec<u8>) {
    out.extend_from_slice(b" <changeset");
    number(out, b"id", changeset.id);
    if changeset.created_at.valid() {
        out.extend_from_slice(b" created_at=\"");
        changeset.created_at.append_iso(out);
        out.push(b'"');
    }
    if changeset.is_open() {
        out.extend_from_slice(b" open=\"true\"");
    } else {
        out.extend_from_slice(b" closed_at=\"");
        changeset.closed_at.append_iso(out);
        out.extend_from_slice(b"\" open=\"false\"");
    }
    if changeset.uid != 0 {
        text(out, b"user", &changeset.user);
        number(out, b"uid", changeset.uid);
    }
    let (min, max) = (changeset.bounds.bottom_left, changeset.bounds.top_right);
    if !min.is_undefined() || !max.is_undefined() {
        lat_lon(out, b"min_lat", b"min_lon", min);
        lat_lon(out, b"max_lat", b"max_lon", max);
    }
    number(out, b"num_changes", changeset.num_changes);
    number(out, b"comments_count", changeset.num_comments);
    if changeset.tags.is_empty() && changeset.discussion.is_empty() {
        out.extend_from_slice(b"/>\n");
        return;
    }
    out.extend_from_slice(b">\n");
    write_tags(out, &changeset.tags, 0);
    if !changeset.discussion.is_empty() {
        out.extend_from_slice(b"  <discussion>\n");
        for comment in &changeset.discussion {
            out.extend_from_slice(b"   <comment");
            number(out, b"uid", comment.uid);
            text(out, b"user", &comment.user);
            out.extend_from_slice(b" date=\"");
            comment.date.append_iso_all(out);
            out.extend_from_slice(b"\">\n    <text>");
            append_xml(out, &comment.text);
            out.extend_from_slice(b"</text>\n   </comment>\n");
        }
        out.extend_from_slice(b"  </discussion>\n");
    }
    out.extend_from_slice(b" </changeset>\n");
}

impl OutputFormat for XmlOutput {
    fn header(&mut self, header: &Header, out: &mut Vec<u8>) -> Result<()> {
        out.extend_from_slice(b"<?xml version='1.0' encoding='UTF-8'?>\n");
        if self.change_ops {
            out.extend_from_slice(b"<osmChange version=\"0.6\"");
        } else {
            out.extend_from_slice(b"<osm version=\"0.6\"");
            let upload = header.options.get("xml_josm_upload");
            if matches!(upload, b"true" | b"false") {
                text(out, b"upload", upload);
            }
        }
        text(out, b"generator", header.options.get("generator"));
        out.extend_from_slice(b">\n");
        for bounds in &header.boxes {
            out.extend_from_slice(b"  <bounds");
            lat_lon(out, b"minlat", b"minlon", bounds.bottom_left);
            lat_lon(out, b"maxlat", b"maxlon", bounds.top_right);
            out.extend_from_slice(b"/>\n");
        }
        Ok(())
    }

    /// The sections of a change file end with the buffer.
    fn buffer(&mut self, buffer: &Buffer, out: &mut Vec<u8>) -> Result<()> {
        let mut last = Operation::None;
        for entity in &buffer.entities {
            match entity {
                Entity::Object(object) => {
                    if self.change_ops {
                        change_operation(out, &mut last, Operation::of(object));
                    }
                    self.object(object, out);
                }
                Entity::Changeset(changeset) => write_changeset(changeset, out),
            }
        }
        change_operation(out, &mut last, Operation::None);
        Ok(())
    }

    fn end(&mut self, out: &mut Vec<u8>) -> Result<()> {
        out.extend_from_slice(if self.change_ops {
            b"</osmChange>\n"
        } else {
            b"</osm>\n"
        });
        Ok(())
    }
}
