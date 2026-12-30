// Ported from command_changeset_filter.cpp.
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
//! The command `changeset-filter`.

use crate::cmd::{self, Command, Common, Inputs, Output, Setup};
use crate::program_options::{Group, Matches, Options, number, switch, value};
use crate::util;
use osmium_oxide::bounds::Bounds;
use osmium_oxide::object::{Changeset, Entity};
use osmium_oxide::progress_bar::ProgressBar;
use osmium_oxide::reader::Reader;
use osmium_oxide::timestamp::Timestamp;
use osmium_oxide::types::EntityBits;
use osmium_oxide::{Error, Result};
use std::io::Write;

/// What a changeset must be like. A choice that is not set has no effect.
struct Rules {
    discussion: Option<bool>,
    changes: Option<bool>,
    open: Option<bool>,
    uid: u32,
    user: Vec<u8>,
    after: Timestamp,
    before: Timestamp,
    bounds: Bounds,
}

struct ChangesetFilter {
    common: Common,
    inputs: Inputs,
    output: Output,
    rules: Rules,
}

pub fn setup(args: Vec<Vec<u8>>, out: &mut dyn Write) -> Setup {
    let options = Options {
        groups: vec![
            Group {
                caption: "COMMAND OPTIONS",
                options: vec![
                    switch(
                        "with-discussion,d",
                        "Changesets with discussions (comments)",
                    ),
                    switch(
                        "without-discussion,D",
                        "Changesets without discussions (no comments)",
                    ),
                    switch("with-changes,c", "Changesets with changes"),
                    switch("without-changes,C", "Changesets without any changes"),
                    switch("open", "Open changesets"),
                    switch("closed", "Closed changesets"),
                    value("user,u", "Changesets by given user"),
                    number("uid,U", "Changesets by given user ID"),
                    value("after,a", "Changesets opened after this time"),
                    value("before,b", "Changesets closed before this time"),
                    value("bbox,B", "Changesets overlapping this bounding box"),
                ],
            },
            cmd::common_options(true),
            cmd::input_options("Format of input file"),
            cmd::output_options(),
        ],
        positional: vec![value("input-filename", "OSM input file")],
        hidden: Vec::new(),
    };
    let usage = "[OPTIONS] OSM-CHANGESET-FILE";
    let parsed = Common::parse("changeset-filter", usage, &options, args, out)?;
    let Some((mut common, matches)) = parsed else {
        return Ok(None);
    };
    common.setup_progress(&matches)?;
    Ok(Some(Box::new(ChangesetFilter {
        common,
        inputs: Inputs::single(&matches)?,
        output: Output::new(&matches)?,
        rules: Rules::new(&matches)?,
    })))
}

fn choice(matches: &Matches, yes: &str, no: &str, names: &str) -> Result<Option<bool>> {
    match (matches.has(yes), matches.has(no)) {
        (true, true) => Err(Error::new(format!("You can not use {names} together."))),
        (false, false) => Ok(None),
        (yes, _) => Ok(Some(yes)),
    }
}

fn time(matches: &Matches, name: &str, names: &str, default: Timestamp) -> Result<Timestamp> {
    let Some(text) = matches.value(name) else {
        return Ok(default);
    };
    Timestamp::parse_start(text)
        .map(|(time, _)| time)
        .map_err(|_| {
            Error::new(format!(
                "Wrong format for {names} timestamp (use YYYY-MM-DDThh:mm:ssZ)."
            ))
        })
}

impl Rules {
    fn new(matches: &Matches) -> Result<Self> {
        let after = time(matches, "after", "--after/-a", Timestamp::START_OF_TIME)?;
        let before = time(matches, "before", "--before/-b", Timestamp::END_OF_TIME)?;
        let bounds = match matches.value("bbox") {
            Some(text) => util::parse_box(text, "--bbox/-B")?,
            None => Bounds::default(),
        };
        let rules = Self {
            discussion: choice(
                matches,
                "with-discussion",
                "without-discussion",
                "--with-discussion/-d and --without-discussion/-D",
            )?,
            changes: choice(
                matches,
                "with-changes",
                "without-changes",
                "--with-changes/-c and --without-changes/-C",
            )?,
            open: choice(matches, "open", "closed", "--open and --closed")?,
            uid: matches.number("uid").unwrap_or(0),
            user: matches.value("user").unwrap_or_default().to_vec(),
            after,
            before,
            bounds,
        };
        if after > before {
            return Err(Error::new("Timestamp 'after' is after 'before'."));
        }
        Ok(rules)
    }

    fn accept(&self, changeset: &Changeset) -> bool {
        let is = |choice: Option<bool>, value| choice.is_none_or(|choice| choice == value);
        is(self.discussion, changeset.num_comments > 0)
            && is(self.changes, changeset.num_changes > 0)
            && is(self.open, changeset.is_open())
            && (self.uid == 0 || changeset.uid == self.uid)
            && (self.user.is_empty() || changeset.user == self.user)
            && (changeset.is_open() || changeset.closed_at >= self.after)
            && changeset.created_at <= self.before
            && (!self.bounds.valid()
                || (changeset.bounds.valid() && changeset.bounds.overlaps(&self.bounds)))
    }
}

impl Command for ChangesetFilter {
    fn common(&self) -> &Common {
        &self.common
    }

    fn show_arguments(&self) {
        let verbose = &self.common.verbose;
        self.inputs.show_single(verbose);
        self.output.show(verbose);
        verbose.line(&[b"  other options:"]);
        verbose.line(&[b"    changesets must"]);
        let rules = &self.rules;
        for (choice, yes, no) in [
            (
                rules.discussion,
                "have a discussion",
                "not have a discussion",
            ),
            (
                rules.changes,
                "have at least one change",
                "not have any changes",
            ),
            (rules.open, "be open", "be closed"),
        ] {
            if let Some(choice) = choice {
                let text = if choice { yes } else { no };
                verbose.line(&[b"      - ", text.as_bytes()]);
            }
        }
        if rules.uid != 0 {
            verbose.line(&[b"      - be from uid ", rules.uid.to_string().as_bytes()]);
        }
        if !rules.user.is_empty() {
            verbose.line(&[b"      - be from user '", &rules.user, b"'"]);
        }
        let iso = |time: Timestamp| {
            let mut text = Vec::new();
            time.append_iso(&mut text);
            text
        };
        if rules.after > Timestamp::START_OF_TIME {
            let time = iso(rules.after);
            verbose.line(&[b"      - be closed after ", &time, b" or still open"]);
        }
        if rules.before < Timestamp::END_OF_TIME {
            verbose.line(&[b"      - be created before ", &iso(rules.before)]);
        }
    }

    fn run(&mut self, _out: &mut dyn Write) -> Result<bool> {
        let verbose = &self.common.verbose;
        verbose.line(&[b"Opening input file..."]);
        let mut reader = Reader::new(self.inputs.file(), EntityBits::CHANGESET)?;
        let mut header = reader.header()?;
        // The output is only created when the start of the input can be read.
        let mut next = reader.read()?;
        while next.as_ref().is_some_and(|b| b.entities.is_empty()) {
            next = reader.read()?;
        }
        self.output.setup_header(&mut header, None);
        verbose.line(&[b"Opening output file..."]);
        let mut writer = self.output.open(header)?;
        verbose.line(&[b"Filtering data..."]);
        let is_shown = self.common.display_progress(&self.inputs.files);
        let mut bar = ProgressBar::new(reader.file_size(), is_shown);
        while let Some(buffer) = next {
            bar.update(reader.offset());
            for entity in buffer.entities {
                if matches!(&entity, Entity::Changeset(c) if self.rules.accept(c)) {
                    writer.write_entity(entity)?;
                }
            }
            next = reader.read()?;
        }
        bar.done();
        writer.close()?;
        reader.close()?;
        self.common.show_memory_used();
        verbose.line(&[b"Done."]);
        Ok(true)
    }
}
