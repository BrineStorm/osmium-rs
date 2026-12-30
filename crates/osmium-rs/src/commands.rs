// Ported from commands.cpp and cmd_factory.cpp.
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
//! The list of commands.

/// The commands with their descriptions, ordered by name.
pub const COMMANDS: [(&str, &str); 24] = [
    ("add-locations-to-ways", "Add node locations to ways"),
    ("apply-changes", "Apply OSM change files to OSM data file"),
    (
        "cat",
        "Concatenate OSM files and convert to different formats",
    ),
    (
        "changeset-filter",
        "Filter OSM changesets by different criteria",
    ),
    ("check-refs", "Check referential integrity of an OSM file"),
    (
        "create-locations-index",
        "Create node locations index on disk",
    ),
    (
        "derive-changes",
        "Create OSM change files from two OSM data files",
    ),
    ("diff", "Display differences between OSM files"),
    ("export", "Export OSM data"),
    ("extract", "Create geographic extract"),
    ("fileinfo", "Show information about OSM file"),
    ("getid", "Get objects with given ID from OSM file"),
    ("getparents", "Get parents of objects from OSM file"),
    ("help", "Show osmium help"),
    ("merge", "Merge several sorted OSM files into one"),
    ("merge-changes", "Merge several OSM change files into one"),
    (
        "query-locations-index",
        "Query node locations index on disk",
    ),
    ("removeid", "Remove objects from OSM file by ID"),
    ("renumber", "Renumber IDs in OSM file"),
    ("show", "Show OSM file contents"),
    ("sort", "Sort OSM data files"),
    ("tags-count", "Count OSM tags"),
    ("tags-filter", "Filter OSM data based on tags"),
    (
        "time-filter",
        "Filter OSM data from a point in time or a time span out of a history file",
    ),
];

pub fn description(name: &[u8]) -> Option<&'static str> {
    COMMANDS
        .iter()
        .find(|(command, _)| command.as_bytes() == name)
        .map(|(_, description)| *description)
}
