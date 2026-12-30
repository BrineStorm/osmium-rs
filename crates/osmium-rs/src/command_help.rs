// Ported from command_help.cpp.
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
//! The command `help`.

use crate::commands::{self, COMMANDS};
use crate::{ERROR, OKAY, message};
use std::io::{self, Write};

const TOPICS: &str = "
TOPICS:
  file-formats            File formats supported by Osmium
  index-types             Index types for storing node locations
  output-headers          Header options that can be set on output files

Use 'osmium COMMAND -h' for short usage information.
Use 'osmium help COMMAND' for detailed information on a specific command.
Use 'osmium help TOPIC' for detailed information on a specific topic.
";

/// Shows the manual page, or the short text where there is no `man`.
fn show_help(topic: &str, info: &str, out: &mut dyn Write) -> io::Result<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Returns only when the program cannot be started.
        let _ = std::process::Command::new("man")
            .arg(format!("osmium-{topic}"))
            .exec();
    }
    #[cfg(not(unix))]
    let _ = topic;
    writeln!(out, "{info}")?;
    out.write_all(b"You'll find more documentation at https://osmcode.org/osmium-tool/\n")?;
    Ok(OKAY)
}

pub fn run(topic: &[u8], out: &mut dyn Write) -> io::Result<u8> {
    if topic == b"help" {
        out.write_all(b"Usage: osmium COMMAND [ARG...]\n       osmium --version\n\nCOMMANDS:\n")?;
        let width = COMMANDS.iter().map(|c| c.0.len()).max().unwrap_or(0);
        for (name, description) in COMMANDS {
            writeln!(out, "  {name:width$}  {description}")?;
        }
        out.write_all(TOPICS.as_bytes())?;
        return Ok(OKAY);
    }
    if let Some(description) = commands::description(topic) {
        let name = String::from_utf8_lossy(topic);
        return show_help(&name, &format!("osmium {name}: {description}"), out);
    }
    match topic {
        b"file-formats" => show_help(
            "file-formats",
            "osmium file-formats: Supported formats are 'xml', 'pbf', and 'opl'.",
            out,
        ),
        b"index-types" => show_help("index-types", "", out),
        b"output-headers" => show_help("output-headers", "", out),
        _ => {
            message(&[b"Unknown help topic '", topic, b"'.\n"])?;
            Ok(ERROR)
        }
    }
}
