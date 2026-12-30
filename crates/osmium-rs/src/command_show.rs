// Ported from command_show.cpp.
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
//! The command `show`.

use crate::cmd::{self, Command, Common, Inputs, Setup};
use crate::program_options::{Group, Options, switch, value, values};
use osmium_oxide::Result;
use osmium_oxide::file::File;
use osmium_oxide::reader::Reader;
use osmium_oxide::writer::{Writer, WriterOptions};
use std::io::Write;

struct Show {
    common: Common,
    inputs: Inputs,
    format: Vec<u8>,
    /// Empty for no pager.
    pager: Vec<u8>,
}

#[cfg(unix)]
fn pager_from_environment() -> Vec<u8> {
    let pager = std::env::var_os("OSMIUM_PAGER").or_else(|| std::env::var_os("PAGER"));
    let pager = pager.map_or(b"less".to_vec(), std::ffi::OsString::into_encoded_bytes);
    if pager == b"cat" { Vec::new() } else { pager }
}

#[cfg(not(unix))]
fn pager_from_environment() -> Vec<u8> {
    Vec::new()
}

pub fn setup(args: Vec<Vec<u8>>, out: &mut dyn Write) -> Setup {
    let mut own = vec![
        switch("format-debug,d", "Use debug format"),
        switch("format-opl,o", "Use OPL format"),
        switch("format-xml,x", "Use XML format"),
    ];
    if cfg!(unix) {
        own.push(switch("no-pager", "Do not run pager program"));
    }
    own.push(values(
        "object-type,t",
        "Read only objects of given type (node, way, relation, changeset)",
    ));
    own.push(value("output-format,f", "Format of output file"));
    let options = Options {
        groups: vec![
            Group {
                caption: "COMMAND OPTIONS",
                options: own,
            },
            cmd::common_options(false),
            cmd::input_options("Format of input file"),
        ],
        positional: vec![cmd::single_input()],
        hidden: Vec::new(),
    };
    let parsed = Common::parse("show", "[OPTIONS] OSM-FILE", &options, args, out)?;
    let Some((mut common, matches)) = parsed else {
        return Ok(None);
    };
    common.setup_object_types(&matches)?;
    let inputs = Inputs::single(&matches)?;
    let pager = if matches.has("no-pager") {
        Vec::new()
    } else {
        pager_from_environment()
    };
    let formats = ["output-format", "format-debug", "format-opl", "format-xml"];
    // Only all of them together are an error.
    if formats.iter().all(|name| matches.has(name)) {
        return Err(osmium_oxide::Error::new(
            "You can only use at most one of the following options: --output-format/-f, \
             --format-debug/-d, --format-opl/-o, and --format-xml/-x.",
        ));
    }
    let debug = b"debug,color=true".to_vec();
    let format = if let Some(format) = matches.value("output-format") {
        format.to_vec()
    } else if matches.has("format-debug") {
        debug
    } else if matches.has("format-opl") {
        b"opl".to_vec()
    } else if matches.has("format-xml") {
        b"xml".to_vec()
    } else {
        let format = std::env::var_os("OSMIUM_SHOW_FORMAT");
        format.map_or(debug, std::ffi::OsString::into_encoded_bytes)
    };
    Ok(Some(Box::new(Show {
        common,
        inputs,
        format,
        pager,
    })))
}

fn copy(reader: &mut Reader, mut writer: Writer) -> Result<()> {
    while let Some(buffer) = reader.read()? {
        writer.write(&buffer)?;
    }
    writer.close()?;
    Ok(())
}

impl Show {
    fn has_color(&self) -> bool {
        let color = b"color=true";
        self.format.windows(color.len()).any(|part| part == color)
    }

    #[cfg(unix)]
    fn run_pager(&self, reader: &mut Reader, file: &File) -> Result<()> {
        use osmium_oxide::{Error, ErrorKind};
        use std::process::{Command, Stdio};
        let header = reader.header()?;
        let failed = || Error::parts(&[b"Could not run pager '", &self.pager, b"'"]);
        let mut command = Command::new(osmium_oxide::file::path(&self.pager));
        if self.has_color() && self.pager.ends_with(b"less") {
            command.arg("-R");
        }
        let child = command.stdin(Stdio::piped()).spawn();
        let mut child = child.map_err(|_| failed())?;
        let input = child.stdin.take().ok_or_else(failed)?;
        let writer = Writer::to(file, header, Box::new(input))?;
        let result = copy(reader, writer);
        let broken = ErrorKind::System(std::io::ErrorKind::BrokenPipe);
        if result.as_ref().is_err_and(|error| error.kind != broken) {
            return result;
        }
        let status = child.wait();
        // An error here means that the pager was closed before the end of the
        // file.
        result?;
        let status = status.map_err(|e| Error::system("Could not run pager", &e))?;
        if status.code() == Some(1) {
            return Err(failed());
        }
        Ok(())
    }

    #[cfg(not(unix))]
    fn run_pager(&self, _reader: &mut Reader, _file: &File) -> Result<()> {
        Ok(())
    }
}

impl Command for Show {
    fn common(&self) -> &Common {
        &self.common
    }

    fn show_arguments(&self) {
        let verbose = &self.common.verbose;
        self.inputs.show_single(verbose);
        verbose.line(&[b"  other options:"]);
        verbose.line(&[b"    file format: ", &self.format]);
        verbose.line(&[b"    use color: ", cmd::yes_no(self.has_color())]);
        let pager = if self.pager.is_empty() {
            b"(no pager)"
        } else {
            self.pager.as_slice()
        };
        verbose.line(&[b"    use pager: ", pager]);
        self.common.show_object_types();
    }

    fn run(&mut self, _out: &mut dyn Write) -> Result<bool> {
        let file = File::new(b"-", &self.format);
        for input in &self.inputs.files {
            let mut reader = Reader::new(input, self.common.types)?;
            let header = reader.header()?;
            if self.pager.is_empty() {
                let writer = Writer::new(&file, header, WriterOptions::default())?;
                copy(&mut reader, writer)?;
            } else {
                self.run_pager(&mut reader, &file)?;
            }
            reader.close()?;
        }
        Ok(true)
    }
}
