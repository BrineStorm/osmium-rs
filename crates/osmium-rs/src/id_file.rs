// Ported from id_file.cpp and the parts that the commands with ids share.
//
// Copyright (C) 2013-2026  Jochen Topf <jochen@topf.org>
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
//! Lists of ids from the command line and from files.

use crate::cmd::Inputs;
use crate::program_options::{Matches, Opt, value, values};
use crate::util;
use osmium_oxide::file::File;
use osmium_oxide::id_set::{IdSet, NwrArray};
use osmium_oxide::object::{Entity, NodeRef};
use osmium_oxide::reader::Reader;
use osmium_oxide::types::{EntityBits, ItemType, string_to_object_id};
use osmium_oxide::verbose_output::VerboseOutput;
use osmium_oxide::{Error, Result};
use std::io::Read;

pub type Ids = NwrArray<IdSet>;

const TYPES: [(ItemType, &str); 3] = [
    (ItemType::Node, "node"),
    (ItemType::Way, "way"),
    (ItemType::Relation, "relation"),
];

/// The options that select ids.
pub fn options() -> Vec<Opt> {
    vec![
        value("default-type", "Default item type").with_default("node"),
        values("id-file,i", "Read OSM IDs from text file"),
        values("id-osm-file,I", "Read OSM IDs from OSM file"),
    ]
}

pub fn positional() -> Vec<Opt> {
    vec![
        value("input-filename", "OSM input file"),
        values("ids", "OSM IDs"),
    ]
}

pub fn default_type(matches: &Matches) -> Result<ItemType> {
    util::parse_item_type(matches.value("default-type").unwrap_or(b"node"))
}

pub fn add_nodes(nodes: &[NodeRef], ids: &mut Ids) {
    for node in nodes {
        ids.get_mut(ItemType::Node).insert(node.id.unsigned_abs());
    }
}

/// Parses an id that can have the letter of its type in front.
pub fn parse_id(text: &[u8], types: EntityBits, default: ItemType) -> Result<(ItemType, i64)> {
    let (item_type, number) = match text {
        [c, ..] if c.is_ascii_digit() => (default, text),
        [c, rest @ ..] if types.has_type(ItemType::from_char(*c)) => {
            (ItemType::from_char(*c), rest)
        }
        _ => return Err(Error::parts(&[b"not a valid id: '", text, b"'"])),
    };
    Ok((item_type, string_to_object_id(number)?))
}

fn add_id(text: &[u8], default_type: ItemType, ids: &mut Ids) -> Result<()> {
    let (item_type, id) = parse_id(text, EntityBits::NWR, default_type)?;
    let id = u64::try_from(id)
        .map_err(|_| Error::new("This command does not work with negative IDs"))?;
    ids.get_mut(item_type).insert(id);
    Ok(())
}

fn add_lines(text: &[u8], default_type: ItemType, ids: &mut Ids) -> Result<()> {
    for line in util::lines(text) {
        let line = util::strip_spaces(line);
        let end = line.iter().position(|c| matches!(c, b' ' | b'#'));
        let line = &line[..end.unwrap_or(line.len())];
        if !line.is_empty() {
            add_id(line, default_type, ids)?;
        }
    }
    Ok(())
}

fn add_osm_file(name: &[u8], ids: &mut Ids) -> Result<()> {
    let mut reader = Reader::new(&File::new(name, b""), EntityBits::NWR)?;
    while let Some(buffer) = reader.read()? {
        for entity in &buffer.entities {
            if let Entity::Object(object) = entity {
                let ids = ids.get_mut(object.item_type());
                ids.insert(object.id.unsigned_abs());
            }
        }
    }
    reader.close()
}

/// Collects the ids from all places. It is an error when there are none.
pub fn read(matches: &Matches, inputs: &Inputs, verbose: &VerboseOutput) -> Result<Ids> {
    let default_type = default_type(matches)?;
    let mut ids = Ids::default();
    for name in matches.values("id-file") {
        let text = if name == b"-" {
            if inputs.has_stdin() {
                return Err(Error::new(
                    "Can not read OSM input and IDs both from STDIN.",
                ));
            }
            verbose.line(&[b"Reading IDs from STDIN..."]);
            let mut text = Vec::new();
            let _ = std::io::stdin().read_to_end(&mut text);
            text
        } else {
            let text = util::read_file(name)?;
            verbose.line(&[b"Reading ID file..."]);
            text
        };
        add_lines(&text, default_type, &mut ids)?;
    }
    for name in matches.values("id-osm-file") {
        verbose.line(&[b"Reading OSM ID file..."]);
        add_osm_file(name, &mut ids)?;
    }
    for text in matches.values("ids") {
        let parts = text.split(|c| b"\t ;,/|".contains(c));
        for part in parts.filter(|part| !part.is_empty()) {
            add_id(part, default_type, &mut ids)?;
        }
    }
    if are_empty(&ids) {
        return Err(Error::new(
            "Please specify IDs to look for on command line or with option --id-file/-i or --id-osm-file/-I.",
        ));
    }
    Ok(ids)
}

pub fn are_empty(ids: &Ids) -> bool {
    ids.iter().all(IdSet::is_empty)
}

/// Shows the ids or their number.
pub fn show(ids: &Ids, all: bool, action: &str, verbose: &VerboseOutput) {
    if !all {
        let [nodes, ways, relations] = TYPES.map(|(item_type, _)| ids.get(item_type).len());
        let line = format!(
            "    {action} {nodes} node ID(s), {ways} way ID(s), and {relations} relation ID(s)"
        );
        verbose.line(&[line.as_bytes()]);
        return;
    }
    verbose.line(&[b"    looking for these ids:"]);
    for (item_type, name) in TYPES {
        let mut line = format!("      {name}s:");
        for id in ids.get(item_type).iter() {
            line += &format!(" {id}");
        }
        verbose.line(&[line.as_bytes()]);
    }
}

/// Writes the ids that were not found to the standard error.
pub fn print_missing(ids: &Ids) {
    for (item_type, name) in TYPES {
        let ids = ids.get(item_type);
        if !ids.is_empty() {
            let ids: Vec<String> = ids.iter().map(|id| id.to_string()).collect();
            warn!("Missing {name} IDs: {}", ids.join(" "));
        }
    }
}
