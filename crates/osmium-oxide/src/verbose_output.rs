// Ported from util/verbose_output.hpp and util/memory.hpp of libosmium.
//
// Copyright 2013-2026 Jochen Topf <jochen@topf.org> and others (see README).
//
// Distributed under the Boost Software License, Version 1.0.
// The full text is in LICENSE.txt.
//! Messages with the time since the start of the program.

use std::io::Write;
use std::time::Instant;

pub struct VerboseOutput {
    start: Instant,
    pub verbose: bool,
}

impl Default for VerboseOutput {
    fn default() -> Self {
        Self {
            start: Instant::now(),
            verbose: false,
        }
    }
}

impl VerboseOutput {
    /// Writes a line from its parts.
    pub fn line(&self, parts: &[&[u8]]) {
        if !self.verbose {
            return;
        }
        let elapsed = self.start.elapsed().as_secs();
        let mut line = format!("[{:2}:{:02}] ", elapsed / 60, elapsed % 60).into_bytes();
        line.extend(parts.concat());
        line.push(b'\n');
        // An error of the error output cannot be reported anywhere.
        let _ = std::io::stderr().write_all(&line);
    }
}

/// The largest amount of virtual memory used so far in MBytes. Only known on
/// Linux.
pub fn peak_memory() -> Option<u64> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|line| line.starts_with("VmPeak"))?;
    let number = line.split_whitespace().nth(1)?;
    Some(number.parse::<u64>().ok()? / 1024)
}
