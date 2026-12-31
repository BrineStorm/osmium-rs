// Ported from cmd.hpp, cmd.cpp and io.cpp.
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
//! What the commands have in common.

use crate::program_options::{Group, Matches, Opt, Options, switch, value, values};
use crate::{commands, program_name, util};
use osmium_oxide::file::File;
use osmium_oxide::header::Header;
use osmium_oxide::reader::Reader;
use osmium_oxide::types::EntityBits;
use osmium_oxide::verbose_output::{VerboseOutput, peak_memory};
use osmium_oxide::writer::{Writer, WriterOptions};
use osmium_oxide::{Error, ErrorKind, Result};
use std::fmt;
use std::io::{self, IsTerminal, Write};

/// A command after its arguments are parsed.
pub trait Command {
    fn common(&self) -> &Common;
    fn show_arguments(&self);
    /// Returns false when the program should end with an error code.
    fn run(&mut self, out: &mut dyn Write) -> Result<bool>;
}

/// `None` when there is nothing to run, for example after the help text.
pub type Setup = Result<Option<Box<dyn Command>>>;

/// The arguments with the names of files that a command still reads when it
/// has begun to write. Files with ids, expressions, polygons and settings are
/// read before that.
const INPUTS: [&str; 4] = [
    "input-filename",
    "input-filenames",
    "change-filenames",
    "index-file",
];

/// The exit code that a shell shows for a program stopped by SIGPIPE. The
/// program ends with it when nobody reads its output.
pub const BROKEN_PIPE: u8 = 141;

/// Writes a line to stderr.
pub fn warn(text: fmt::Arguments) {
    if let Err(error) = writeln!(io::stderr(), "{text}")
        && error.kind() == io::ErrorKind::BrokenPipe
        && cfg!(unix)
    {
        std::process::exit(i32::from(BROKEN_PIPE));
    }
}

/// Writes the parts as a line to stderr, whatever bytes they contain.
pub fn warn_bytes(parts: &[&[u8]]) {
    let line = [&parts.concat(), &b"\n"[..]].concat();
    if let Err(error) = io::stderr().write_all(&line)
        && error.kind() == io::ErrorKind::BrokenPipe
        && cfg!(unix)
    {
        std::process::exit(i32::from(BROKEN_PIPE));
    }
}

pub fn output_error(error: io::Error) -> Error {
    Error::system("Write failed", &error)
}

pub fn yes_no(choice: bool) -> &'static [u8] {
    if choice { b"yes" } else { b"no" }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Progress {
    Never,
    OnTerminal,
    Always,
}

pub struct Common {
    pub verbose: VerboseOutput,
    pub types: EntityBits,
    progress: Progress,
}

pub fn common_options(with_progress: bool) -> Group {
    let mut options = vec![
        switch("help,h", "Show usage help"),
        switch("verbose,v", "Set verbose mode"),
    ];
    if with_progress {
        options.push(switch("progress", "Display progress bar"));
        options.push(switch("no-progress", "Suppress display of progress bar"));
    }
    Group {
        caption: "COMMON OPTIONS",
        options,
    }
}

impl Common {
    /// Parses the arguments. Shows the help text when it is requested.
    pub fn parse(
        name: &str,
        arguments: &str,
        options: &Options,
        args: Vec<Vec<u8>>,
        out: &mut dyn Write,
    ) -> Result<Option<(Self, Matches)>> {
        let matches = options.parse(args)?;
        Self::with_matches(name, arguments, options, matches, out)
    }

    /// Like `parse` for arguments that are parsed already.
    pub fn with_matches(
        name: &str,
        arguments: &str,
        options: &Options,
        matches: Matches,
        out: &mut dyn Write,
    ) -> Result<Option<(Self, Matches)>> {
        if matches.has("help") {
            let description = commands::description(name.as_bytes()).unwrap_or_default();
            let program = program_name();
            let arguments = arguments.replace("{program}", program);
            writeln!(out, "Usage: {program} {name} {arguments}\n\n{description}")
                .and_then(|()| options.print(out, program != "osmium"))
                .and_then(|()| {
                    writeln!(
                        out,
                        "\nUse '{program} help {name}' to display the manual page."
                    )
                })
                .map_err(output_error)?;
            return Ok(None);
        }
        // With a config file `extract` has other outputs and checks them later.
        let has_output = matches.has("overwrite") && !(name == "extract" && matches.has("config"));
        if let Some(output) = matches.value("output").filter(|_| has_output) {
            let inputs = INPUTS.iter().flat_map(|name| matches.values(name));
            util::check_outputs([output], inputs)?;
        }
        let mut common = Self {
            verbose: VerboseOutput::default(),
            types: EntityBits::ALL,
            progress: Progress::OnTerminal,
        };
        common.verbose.verbose = matches.has("verbose");
        Ok(Some((common, matches)))
    }

    pub fn setup_progress(&mut self, matches: &Matches) -> Result<()> {
        let (always, never) = (matches.has("progress"), matches.has("no-progress"));
        if always && never {
            return Err(Error::new(
                "Can not use --progress and --no-progress together.",
            ));
        }
        if always {
            self.progress = Progress::Always;
        }
        if never {
            self.progress = Progress::Never;
        }
        Ok(())
    }

    /// Reads the option `object-type`. Changesets are allowed.
    pub fn setup_object_types(&mut self, matches: &Matches) -> Result<()> {
        if !matches.has("object-type") {
            return Ok(());
        }
        self.types = EntityBits::NOTHING;
        for name in matches.values("object-type") {
            self.types |= match name.as_slice() {
                b"n" | b"node" => EntityBits::NODE,
                b"w" | b"way" => EntityBits::WAY,
                b"r" | b"relation" => EntityBits::RELATION,
                b"c" | b"changeset" => EntityBits::CHANGESET,
                _ => {
                    return Err(Error::parts(&[
                        b"Unknown object type '",
                        name,
                        b"' (Allowed are 'node', 'way', 'relation', and 'changeset').",
                    ]));
                }
            };
        }
        Ok(())
    }

    /// Like `setup_object_types`, but without changesets.
    pub fn setup_object_types_nwr(&mut self, matches: &Matches) -> Result<()> {
        self.types = EntityBits::NWR;
        if !matches.has("object-type") {
            return Ok(());
        }
        self.types = EntityBits::NOTHING;
        for name in matches.values("object-type") {
            self.types |= match name.as_slice() {
                b"n" | b"node" => EntityBits::NODE,
                b"w" | b"way" => EntityBits::WAY,
                b"r" | b"relation" => EntityBits::RELATION,
                _ => {
                    return Err(Error::parts(&[
                        b"Unknown object type '",
                        name,
                        b"' (Allowed are 'node', 'way', and 'relation').",
                    ]));
                }
            };
        }
        Ok(())
    }

    pub fn show_object_types(&self) {
        let mut line = b"    object types:".to_vec();
        for (bits, name) in [
            (EntityBits::NODE, " node"),
            (EntityBits::WAY, " way"),
            (EntityBits::RELATION, " relation"),
            (EntityBits::CHANGESET, " changeset"),
        ] {
            if self.types.has(bits) {
                line.extend_from_slice(name.as_bytes());
            }
        }
        self.verbose.line(&[&line]);
    }

    pub fn show_memory_used(&self) {
        if let Some(peak) = peak_memory() {
            let text = format!("Peak memory used: {peak} MBytes");
            self.verbose.line(&[text.as_bytes()]);
        }
    }

    pub fn display_progress(&self, inputs: &[File]) -> bool {
        let is_wanted = match self.progress {
            Progress::Never => false,
            Progress::OnTerminal => io::stdout().is_terminal() && io::stderr().is_terminal(),
            Progress::Always => true,
        };
        is_wanted && !inputs.iter().any(|file| file.filename.is_empty())
    }
}

/// The input files of a command.
pub struct Inputs {
    names: Vec<Vec<u8>>,
    format: Vec<u8>,
    pub files: Vec<File>,
}

pub fn input_options(description: &'static str) -> Group {
    Group {
        caption: "INPUT OPTIONS",
        options: vec![value("input-format,F", description)],
    }
}

pub fn single_input() -> Opt {
    value("input-filename", "Input file")
}

pub fn multiple_inputs() -> Opt {
    values("input-filenames", "Input files")
}

impl Inputs {
    fn new(names: Vec<Vec<u8>>, format: Vec<u8>) -> Self {
        let files = names.iter().map(|name| File::new(name, &format)).collect();
        Self {
            names,
            format,
            files,
        }
    }

    pub fn single(matches: &Matches) -> Result<Self> {
        let name = matches.value("input-filename").unwrap_or_default();
        let format = matches.value("input-format").unwrap_or_default();
        if format.is_empty() && name == b"-" {
            return Err(Error::new(
                "When reading from STDIN you need to use the --input-format/-F option\n\
                 to specify the file format.",
            ));
        }
        if format.is_empty() && name.is_empty() {
            return Err(Error::new(
                "Missing input file. Use '-' to read from STDIN and add the --input-format/-F\n\
                 option to specify the file format or specify the input file name.",
            ));
        }
        Ok(Self::new(vec![name.to_vec()], format.to_vec()))
    }

    /// The default is the standard input.
    pub fn multiple(matches: &Matches) -> Result<Self> {
        let mut names = matches.values("input-filenames").to_vec();
        if names.is_empty() {
            names.push(b"-".to_vec());
        }
        let stdin = names.iter().filter(|name| *name == b"-").count();
        if stdin > 1 {
            return Err(Error::new("Can read at most one file from STDIN."));
        }
        let format = matches.value("input-format").unwrap_or_default();
        if stdin > 0 && format.is_empty() {
            return Err(Error::new(
                "When reading from STDIN you need to use the --input-format/-F option\n\
                 to specify the file format. Or are you missing a file name argument?",
            ));
        }
        Ok(Self::new(names, format.to_vec()))
    }

    /// The name of the only file as it was given.
    pub fn name(&self) -> &[u8] {
        self.names.first().map_or(b"", Vec::as_slice)
    }

    /// The format as it was given.
    pub fn format(&self) -> &[u8] {
        &self.format
    }

    /// The sum of the sizes of all files.
    pub fn size(&self) -> Result<u64> {
        let mut size = 0;
        for file in &self.files {
            size += file.size()?;
        }
        Ok(size)
    }

    /// Fails when there are not two files.
    pub fn pair(&self) -> Result<(&File, &File)> {
        match self.files.as_slice() {
            [first, second] => Ok((first, second)),
            _ => Err(Error::new(
                "You need exactly two input files for this command.",
            )),
        }
    }

    /// Whether one of the files is the standard input.
    pub fn has_stdin(&self) -> bool {
        self.files.iter().any(|file| file.filename.is_empty())
    }

    /// The only file of commands with one input.
    pub fn file(&self) -> &File {
        &self.files[0]
    }

    pub fn show_single(&self, verbose: &VerboseOutput) {
        verbose.line(&[b"  input options:"]);
        verbose.line(&[b"    file name: ", self.name()]);
        verbose.line(&[b"    file format: ", &self.format]);
    }

    pub fn show_multiple(&self, verbose: &VerboseOutput) {
        verbose.line(&[b"  input options:"]);
        verbose.line(&[b"    file names: "]);
        for name in &self.names {
            verbose.line(&[b"      ", name]);
        }
        verbose.line(&[b"    file format: ", &self.format]);
    }

    /// Says which file is read now.
    pub fn report(verbose: &VerboseOutput, file: &File, reader: &Reader) {
        let name = &file.filename;
        let size = match reader.file_size() {
            0 if name.is_empty() => return verbose.line(&[b"Reading from stdin..."]),
            0 => String::new(),
            size => format!(" ({size} bytes)"),
        };
        verbose.line(&[b"Reading input file '", name, b"'", size.as_bytes(), b"..."]);
    }
}

/// The output file of a command.
pub struct Output {
    name: Vec<u8>,
    pub format: Vec<u8>,
    generator: Vec<u8>,
    headers: Vec<Vec<u8>>,
    options: WriterOptions,
    pub file: File,
}

pub fn output_options() -> Group {
    Group {
        caption: "OUTPUT OPTIONS",
        options: vec![
            value("output-format,f", "Format of output file"),
            switch("fsync", "Call fsync after writing file"),
            value("generator", "Generator setting for file header"),
            value("output,o", "Output file"),
            switch(
                "overwrite,O",
                "Allow existing output file to be overwritten",
            ),
            values("output-header", "Add output header"),
        ],
    }
}

impl Output {
    pub fn new(matches: &Matches) -> Result<Self> {
        let output = Self::without_check(matches);
        output.check()?;
        Ok(output)
    }

    /// Fails when there is no name or the format is unknown.
    pub fn check(&self) -> Result<()> {
        if self.format.is_empty() && self.name == b"-" {
            return Err(Error::new(
                "When writing to STDOUT you need to use the --output-format/-f\n\
                 option to specify the file format.",
            ));
        }
        if self.format.is_empty() && self.name.is_empty() {
            return Err(Error::new(
                "Missing output file. Set the output file with --output/-o and/or\n\
                 add the --output-format/-f option to specify the file format.",
            ));
        }
        self.file.check()
    }

    /// Like `new` for commands with their own rules.
    pub fn without_check(matches: &Matches) -> Self {
        let name = matches.value("output").unwrap_or_default();
        let format = matches.value("output-format").unwrap_or_default();
        let generator = matches.value("generator");
        let default = format!("osmium/{}", crate::VERSION);
        Self {
            name: name.to_vec(),
            format: format.to_vec(),
            generator: generator.unwrap_or(default.as_bytes()).to_vec(),
            headers: matches.values("output-header").to_vec(),
            options: WriterOptions {
                overwrite: matches.has("overwrite"),
                fsync: matches.has("fsync"),
            },
            file: File::new(name, format),
        }
    }

    /// For commands with their own kinds of output.
    pub fn with_file(file: File, name: &[u8], format: &[u8], overwrite: bool) -> Self {
        Self {
            name: name.to_vec(),
            format: format.to_vec(),
            generator: format!("osmium/{}", crate::VERSION).into_bytes(),
            headers: Vec::new(),
            options: WriterOptions {
                overwrite,
                fsync: false,
            },
            file,
        }
    }

    pub fn overwrites(&self) -> bool {
        self.options.overwrite
    }

    /// The name as it was given.
    pub fn name(&self) -> &[u8] {
        &self.name
    }

    pub fn show(&self, verbose: &VerboseOutput) {
        verbose.line(&[b"  output options:"]);
        verbose.line(&[b"    file name: ", &self.name]);
        verbose.line(&[b"    file format: ", &self.format]);
        verbose.line(&[b"    generator: ", &self.generator]);
        verbose.line(&[b"    overwrite: ", yes_no(self.options.overwrite)]);
        verbose.line(&[b"    fsync: ", yes_no(self.options.fsync)]);
        if !self.headers.is_empty() {
            verbose.line(&[b"    output header:"]);
            for header in &self.headers {
                verbose.line(&[b"      ", header]);
            }
        }
    }

    /// Sets the options of the header. With the header of an input file an
    /// option `name!` has the value from there.
    pub fn setup_header(&self, header: &mut Header, input: Option<&Header>) {
        header.options.set(b"generator", &self.generator);
        match input {
            Some(input) => set_header_options(header, input, &self.headers),
            None => {
                for option in &self.headers {
                    header.options.set_pair(option);
                }
            }
        }
    }

    /// Opens another file with the options for this one.
    pub fn open_file(&self, file: &File, header: Header) -> Result<Writer> {
        Writer::new(file, header, self.options)
    }

    /// Like `open_file` for a command with very many outputs.
    pub fn open_one_of_many(&self, file: &File, header: Header) -> Result<Writer> {
        Writer::one_of_many(file, header, self.options)
    }

    pub fn open(&self, header: Header) -> Result<Writer> {
        self.open_file(&self.file, header)
    }
}

/// Sets options of a header. An option `name!` has the value from the input.
pub fn set_header_options(header: &mut Header, input: &Header, options: &[Vec<u8>]) {
    for option in options {
        if let Some(name) = option.strip_suffix(b"!") {
            let value = input.options.get_bytes(name).to_vec();
            header.options.set(name, &value);
        } else {
            header.options.set_pair(option);
        }
    }
}

/// The text of an error up to the first zero byte.
pub fn error_text(error: &Error) -> &[u8] {
    let mut parts = error.message.split(|&c| c == 0);
    parts.next().unwrap_or_default()
}

/// The message for an error while a command runs.
pub fn explain(error: &Error) -> Vec<u8> {
    let mut text = error_text(error).to_vec();
    match error.kind {
        ErrorKind::System(io::ErrorKind::AlreadyExists) => text.extend_from_slice(
            b". Try using --overwrite if you are sure you want to overwrite the file.",
        ),
        ErrorKind::OutOfOrder => text.extend_from_slice(
            b"\nThis command expects the input file to be ordered: First nodes in order of ID,\n\
              then ways in order of ID, then relations in order of ID.",
        ),
        ErrorKind::InvalidLocation => {
            text = b"Geometry error: Invalid location. \
                     Usually this means a node was missing from the input data."
                .to_vec();
        }
        ErrorKind::Geometry => text = [b"Geometry error: ", &text[..]].concat(),
        ErrorKind::System(_) | ErrorKind::Other | ErrorKind::Value => {}
    }
    text.push(b'\n');
    text
}
