// Ported from util/progress_bar.hpp of libosmium.
//
// Copyright 2013-2026 Jochen Topf <jochen@topf.org> and others (see README).
//
// Distributed under the Boost Software License, Version 1.0.
// The full text is in LICENSE.txt.
//! The progress bar on the standard error output.

use std::io::Write;

const LENGTH: u64 = 70;

pub struct ProgressBar {
    size: u64,
    done: u64,
    current: u64,
    last_percent: Option<u64>,
    enabled: bool,
}

fn print(text: &str) {
    // An error of the error output cannot be reported anywhere.
    let _ = std::io::stderr().write_all(text.as_bytes());
}

impl ProgressBar {
    pub fn new(size: u64, enabled: bool) -> Self {
        Self {
            size,
            done: 0,
            current: 0,
            last_percent: None,
            enabled: enabled && size > 0,
        }
    }

    fn line(percent: u64) -> String {
        // With the rounding of the original.
        let length = (percent as f64 * (LENGTH as f64 / 100.0)) as u64;
        let bar = "=".repeat(length.min(LENGTH) as usize);
        let rest = if length >= LENGTH {
            String::new()
        } else {
            format!(">{}", " ".repeat((LENGTH - length - 1) as usize))
        };
        format!("[{bar}{rest}] {percent:3}% \r")
    }

    fn display(&mut self) {
        let done = u128::from(self.done) + u128::from(self.current);
        let percent = 100 * done / u128::from(self.size.max(1));
        let percent = u64::try_from(percent).unwrap_or(u64::MAX);
        if self.last_percent != Some(percent) {
            self.last_percent = Some(percent);
            print(&Self::line(percent));
        }
    }

    /// Sets how much of the current file is done.
    pub fn update(&mut self, current: u64) {
        if self.enabled {
            self.current = current;
            self.display();
        }
    }

    pub fn file_done(&mut self, size: u64) {
        if self.enabled {
            self.done += size;
            self.current = 0;
            self.display();
        }
    }

    pub fn done(&mut self) {
        if self.enabled {
            self.done = self.size;
            self.current = 0;
            self.display();
            print("\n");
            self.enabled = false;
        }
    }

    /// Makes space for other output.
    pub fn remove(&mut self) {
        if self.enabled {
            print(&format!("{}\r", " ".repeat(78)));
            self.last_percent = None;
        }
    }
}

impl Drop for ProgressBar {
    fn drop(&mut self) {
        self.done();
    }
}

#[test]
fn bars() {
    let half = format!("[{}>{}]  50% \r", "=".repeat(35), " ".repeat(34));
    assert_eq!(ProgressBar::line(50), half);
    assert_eq!(
        ProgressBar::line(100),
        format!("[{}] 100% \r", "=".repeat(70))
    );
}
