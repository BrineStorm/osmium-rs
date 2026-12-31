// Ported from main.cpp.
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
//! The `osmium` program, a port of osmium-tool 1.19.1 to Rust.
#![forbid(unsafe_code)]

/// Like `eprintln`, but without a panic when nobody reads the output.
macro_rules! warn {
    ($($text:tt)*) => {
        crate::cmd::warn(format_args!($($text)*))
    };
}

mod cmd;
mod command_add_locations_to_ways;
mod command_apply_changes;
mod command_cat;
mod command_changeset_filter;
mod command_check_refs;
mod command_create_locations_index;
mod command_derive_changes;
mod command_diff;
mod command_export;
mod command_extract;
mod command_fileinfo;
mod command_getid;
mod command_getparents;
mod command_help;
mod command_merge;
mod command_merge_changes;
mod command_query_locations_index;
mod command_removeid;
mod command_renumber;
mod command_show;
mod command_sort;
mod command_tags_count;
mod command_tags_filter;
mod command_time_filter;
mod commands;
mod exporter;
mod extract;
mod extract_strategy;
mod grisu;
mod id_file;
mod json;
mod json_parser;
mod option_clean;
mod polygon_file;
mod program_options;
mod util;

use osmium_oxide::ErrorKind;
use std::io::{self, BufWriter, Write};
use std::process::ExitCode;
use std::sync::OnceLock;

/// The exit codes of main.cpp.
const OKAY: u8 = 0;
const ERROR: u8 = 1;
const FATAL: u8 = 2;

/// The exit code for a command without a port. No command needs it now. The
/// original never returns it, so the tests cannot mistake it for an expected
/// error.
const NOT_PORTED: u8 = 99;

const VERSION: &str = "1.19.1";

/// The name of the program in help texts. With the name of the original they
/// are the same as there.
static PROGRAM: OnceLock<&str> = OnceLock::new();

fn program_name() -> &'static str {
    PROGRAM.get().copied().unwrap_or("osmium-rs")
}

/// The name without the directory.
fn base_name(program: &[u8]) -> &[u8] {
    // Backslash for Windows, slash for everybody else.
    program
        .rsplit(|b| matches!(b, b'/' | b'\\'))
        .next()
        .unwrap_or_default()
}

/// Finds the command in the name of the program and its arguments, and
/// removes it from the arguments.
fn split_command(program: &[u8], args: &mut Vec<Vec<u8>>) -> Vec<u8> {
    let name = base_name(program);
    let own_names: [&[u8]; 4] = [b"osmium-rs", b"osmium-rs.exe", b"osmium", b"osmium.exe"];
    if !own_names.contains(&name) {
        return name.strip_prefix(b"osmium-").unwrap_or(name).to_vec();
    }
    if args.is_empty() {
        return b"help".to_vec();
    }
    let first = args.remove(0);
    match first.as_slice() {
        b"--help" | b"-h" => b"help".to_vec(),
        b"--version" => b"version".to_vec(),
        _ => first,
    }
}

fn print_version(out: &mut dyn Write) -> io::Result<()> {
    write!(
        out,
        "osmium version {VERSION}\n\
         libosmium version {}\n\
         Supported PBF compression types: none zlib lz4\n\
         \n\
         Copyright (C) 2013-2026  Jochen Topf <jochen@topf.org>\n\
         License: GNU GENERAL PUBLIC LICENSE Version 3 <https://gnu.org/licenses/gpl.html>.\n\
         This is free software: you are free to change and redistribute it.\n\
         There is NO WARRANTY, to the extent permitted by law.\n\
         \n\
         osmium-rs {}\n",
        osmium_oxide::LIBOSMIUM_VERSION,
        env!("CARGO_PKG_VERSION")
    )
}

/// Writes the parts as one message, whatever bytes they contain.
fn message(parts: &[&[u8]]) -> io::Result<()> {
    io::stderr().write_all(&parts.concat())
}

fn run(program: &[u8], mut args: Vec<Vec<u8>>, out: &mut dyn Write) -> io::Result<u8> {
    let command = split_command(program, &mut args);
    if command == b"version" {
        print_version(out)?;
        return Ok(OKAY);
    }
    if commands::description(&command).is_none() {
        message(&[
            b"Unknown command or option '",
            &command,
            b"'. Try '",
            program_name().as_bytes(),
            b" help'.\n",
        ])?;
        return Ok(FATAL);
    }
    if command == b"help" {
        return command_help::run(args.first().map_or(b"help", Vec::as_slice), out);
    }
    let setup = match command.as_slice() {
        b"add-locations-to-ways" => command_add_locations_to_ways::setup(args, out),
        b"apply-changes" => command_apply_changes::setup(args, out),
        b"cat" => command_cat::setup(args, out),
        b"changeset-filter" => command_changeset_filter::setup(args, out),
        b"check-refs" => command_check_refs::setup(args, out),
        b"create-locations-index" => command_create_locations_index::setup(args, out),
        b"derive-changes" => command_derive_changes::setup(args, out),
        b"diff" => command_diff::setup(args, out),
        b"export" => command_export::setup(args, out),
        b"extract" => command_extract::setup(args, out),
        b"fileinfo" => command_fileinfo::setup(args, out),
        b"getid" => command_getid::setup(args, out),
        b"getparents" => command_getparents::setup(args, out),
        b"merge" => command_merge::setup(args, out),
        b"merge-changes" => command_merge_changes::setup(args, out),
        b"query-locations-index" => command_query_locations_index::setup(args, out),
        b"removeid" => command_removeid::setup(args, out),
        b"renumber" => command_renumber::setup(args, out),
        b"show" => command_show::setup(args, out),
        b"sort" => command_sort::setup(args, out),
        b"tags-count" => command_tags_count::setup(args, out),
        b"tags-filter" => command_tags_filter::setup(args, out),
        b"time-filter" => command_time_filter::setup(args, out),
        _ => {
            message(&[b"The command '", &command, b"' is not ported yet.\n"])?;
            return Ok(NOT_PORTED);
        }
    };
    let mut ready = match setup {
        Ok(Some(ready)) => ready,
        Ok(None) => return Ok(OKAY),
        Err(error) => {
            if error.kind == ErrorKind::System(io::ErrorKind::BrokenPipe) && cfg!(unix) {
                return Ok(cmd::BROKEN_PIPE);
            }
            message(&[cmd::error_text(&error), b"\n"])?;
            return Ok(FATAL);
        }
    };
    print_arguments(&command, ready.as_ref());
    match ready.run(out) {
        Ok(true) => Ok(OKAY),
        Ok(false) => Ok(ERROR),
        Err(error) => {
            if error.kind == ErrorKind::System(io::ErrorKind::BrokenPipe) && cfg!(unix) {
                return Ok(cmd::BROKEN_PIPE);
            }
            message(&[&cmd::explain(&error)])?;
            Ok(ERROR)
        }
    }
}

/// Shows the arguments in the verbose mode.
fn print_arguments(name: &[u8], command: &dyn cmd::Command) {
    let verbose = &command.common().verbose;
    let library = osmium_oxide::LIBOSMIUM_VERSION.as_bytes();
    verbose.line(&[b"Started osmium ", name]);
    verbose.line(&[b"  osmium version ", VERSION.as_bytes()]);
    verbose.line(&[b"  libosmium version ", library]);
    verbose.line(&[b"Command line options and default settings:"]);
    command.show_arguments();
}

fn main() -> ExitCode {
    let mut args = std::env::args_os().map(|arg| arg.into_encoded_bytes());
    let program = args.next().unwrap_or_else(|| b"osmium-rs".to_vec());
    if !base_name(&program).starts_with(b"osmium-rs") {
        PROGRAM.get_or_init(|| "osmium");
    }
    let mut out = BufWriter::new(io::stdout().lock());
    let status = run(&program, args.collect(), &mut out);
    match status.and_then(|code| out.flush().map(|()| code)) {
        Ok(code) => ExitCode::from(code),
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe && cfg!(unix) => {
            ExitCode::from(cmd::BROKEN_PIPE)
        }
        Err(_) => ExitCode::from(ERROR),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(program: &str, args: &[&str]) -> (String, usize) {
        let mut args: Vec<Vec<u8>> = args.iter().map(|a| a.as_bytes().to_vec()).collect();
        let command = split_command(program.as_bytes(), &mut args);
        (String::from_utf8(command).unwrap(), args.len())
    }

    #[test]
    fn command_comes_from_arguments_or_program_name() {
        assert_eq!(split("/usr/bin/osmium", &[]), ("help".into(), 0));
        assert_eq!(split("osmium", &["-h", "x"]), ("help".into(), 1));
        assert_eq!(split("C:\\osmium.exe", &["cat", "x"]), ("cat".into(), 1));
        assert_eq!(split("bin/osmium-cat", &["x"]), ("cat".into(), 1));
        assert_eq!(split("osmium", &["--version"]), ("version".into(), 0));
        assert_eq!(split("bin/osmium-rs", &["cat", "x"]), ("cat".into(), 1));
        assert_eq!(split("C:\\osmium-rs.exe", &[]), ("help".into(), 0));
    }

    fn is_ok(setup: fn(Vec<Vec<u8>>, &mut dyn Write) -> cmd::Setup, args: &str) -> bool {
        let args = args.split_whitespace().map(|arg| arg.into()).collect();
        setup(args, &mut Vec::new()).is_ok()
    }

    // The cases are those of test_setup.cpp in test/cat, test/diff and
    // test/time-filter.
    #[test]
    fn setup_of_commands() {
        for args in [
            "",
            "in.osm -o out.osm -t foo",
            "in.osm -o out.osm --object-type foo",
            "in.foo",
            "in.osm -F foo",
            "in.osm -o foo.bar",
            "in.osm -o foo.foo -f bar",
            "in.osm -o foo.pbf -f bar",
        ] {
            assert!(!is_ok(command_cat::setup, args), "cat {args}");
        }
        for args in [
            "-F osm -f pbf",
            "-o output -O -f opl -t way a.osm.bz2 b.pbf",
        ] {
            assert!(is_ok(command_cat::setup, args), "cat {args}");
        }
        for args in [
            "",
            "x",
            "x y z",
            "-q -o file",
            "-q -f opl",
            "--fsync",
            "-q -O",
        ] {
            assert!(!is_ok(command_diff::setup, args), "diff {args}");
        }
        assert!(!is_ok(command_time_filter::setup, ""));
    }
}
