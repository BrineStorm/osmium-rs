//! Small files that need special care, with the results of osmium-tool 1.19.1.
//!
//! `samples.txt` has a line `file` for every input, then the commands with
//! their exit codes and everything they write. Lines without a result are
//! left out. Bytes are written as `\n` and `\x00`, `{3*ab}` is a repetition
//! and `#` in it the number of the round. Long results are only a size and a
//! CRC-32. Differences that `docs/STATUS.md` describes are not in the list.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

#[derive(Default)]
struct Run<'a> {
    file: &'a str,
    code: i32,
    args: &'a str,
    out: &'a str,
    err: &'a str,
    write: &'a str,
}

fn unescape(text: &str) -> Vec<u8> {
    let mut parts = text.split('\\');
    let mut bytes = parts.next().unwrap().as_bytes().to_vec();
    for part in parts {
        if let Some(rest) = part.strip_prefix('n') {
            bytes.push(b'\n');
            bytes.extend_from_slice(rest.as_bytes());
        } else {
            bytes.push(u8::from_str_radix(&part[1..3], 16).unwrap());
            bytes.extend_from_slice(&part.as_bytes()[3..]);
        }
    }
    bytes
}

fn decode(text: &str) -> Vec<u8> {
    let mut parts = text.split('{');
    let mut bytes = unescape(parts.next().unwrap());
    for part in parts {
        let (repeated, rest) = part.split_once('}').unwrap();
        let (count, body) = repeated.split_once('*').unwrap();
        let count: usize = count.parse().unwrap();
        if body.contains('#') {
            for n in 1..=count {
                bytes.extend(unescape(&body.replace('#', &n.to_string())));
            }
        } else {
            bytes.extend(unescape(body).repeat(count));
        }
        bytes.extend(unescape(rest));
    }
    bytes
}

fn crc32(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(!0, |crc, &c| {
        (0..8).fold(crc ^ u32::from(c), |crc, _| {
            (crc >> 1) ^ (0xedb8_8320 * (crc & 1))
        })
    })
}

fn is_same(expected: &str, bytes: &[u8]) -> bool {
    match expected.strip_prefix('#') {
        Some(sum) => sum == format!("{} {:08x}", bytes.len(), crc32(bytes)),
        None => decode(expected) == bytes,
    }
}

/// Replaces `<fd:3>` by `<fd>`, because the numbers depend on the system.
fn without_numbers(text: &[u8]) -> Vec<u8> {
    let text = String::from_utf8_lossy(text);
    let mut parts = text.split("<fd:");
    let mut result = parts.next().unwrap().to_string();
    for part in parts {
        result += "<fd";
        result += part.trim_start_matches(|c: char| c.is_ascii_digit());
    }
    result.into_bytes()
}

/// The differences from the expected results. Empty if there are none.
fn check(run: &Run, folder: &Path, output: &Path) -> String {
    let args = run.args.split(' ').map(|arg| match arg {
        "{i}" => run.file.as_ref(),
        "{o}" => output.as_os_str(),
        _ => arg.as_ref(),
    });
    let result = Command::new(env!("CARGO_BIN_EXE_osmium-rs"))
        .current_dir(folder)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let mut text = String::new();
    if result.status.code() != Some(run.code) {
        text += &format!(" {}, expected {}.", result.status, run.code);
    }
    let err = without_numbers(&result.stderr);
    if !is_same(run.err, &err) {
        let err = String::from_utf8_lossy(&err);
        text += &format!(" Error {err:?}, expected {:?}.", run.err);
    }
    if !is_same(run.out, &result.stdout) {
        text += " Other output.";
    }
    if run.args.contains("{o}") && !is_same(run.write, &fs::read(output).unwrap()) {
        text += " Other output file.";
    }
    if text.is_empty() {
        return text;
    }
    format!("{} with {}:{text}\n", run.args, run.file)
}

#[test]
fn same_results_as_the_original() {
    let folder = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("samples");
    fs::create_dir_all(&folder).unwrap();
    let mut runs: Vec<Run> = Vec::new();
    let mut file = "";
    for line in include_str!("samples.txt").lines() {
        let (kind, rest) = line.split_once(' ').unwrap();
        if kind == "file" {
            let (name, bytes) = rest.split_once(' ').unwrap();
            fs::write(folder.join(name), decode(bytes)).unwrap();
            file = name;
            continue;
        }
        if kind == "run" {
            let (code, args) = rest.split_once(' ').unwrap();
            let code = code.parse().unwrap();
            runs.push(Run {
                file,
                code,
                args,
                ..Run::default()
            });
            continue;
        }
        let run = runs.last_mut().unwrap();
        let place = match kind {
            "out" => &mut run.out,
            "err" => &mut run.err,
            "write" => &mut run.write,
            _ => panic!("unknown line {kind}"),
        };
        assert!(place.is_empty(), "{kind} twice for {}", run.args);
        *place = rest;
    }
    assert!(runs.len() > 1000);
    let next = AtomicUsize::new(0);
    let work = &|number: usize| {
        let output = folder.join(format!("output-{number}"));
        let mut text = String::new();
        while let Some(run) = runs.get(next.fetch_add(1, Ordering::Relaxed)) {
            if run.args.contains("{o}") && output.exists() {
                fs::remove_file(&output).unwrap();
            }
            text += &check(run, &folder, &output);
        }
        text
    };
    let differences: String = thread::scope(|scope| {
        let threads: Vec<_> = (0..4).map(|n| scope.spawn(move || work(n))).collect();
        threads.into_iter().map(|t| t.join().unwrap()).collect()
    });
    assert!(differences.is_empty(), "\n{differences}");
}
