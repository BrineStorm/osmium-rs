//! Runs the test suite of osmium-tool against the program.
//!
//! `tests/CHECKS.txt` lists all checks as ctest names them.
//! `tests/PASSING.txt` lists the checks that pass, and a listed check that
//! fails breaks the test. The environment controls the run.
//!
//! - `REGRESS=sort` runs the checks whose names start with the text.
//! - `REGRESS_SHOW=5` sets the number of failures to print.
//! - `REGRESS_UPDATE=1` adds the new passing checks to the list.

mod cmake;
mod pattern;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Read, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

/// A command that runs longer than this is stopped and counts as failed.
const TIME_LIMIT: Duration = Duration::from_secs(30);

/// Exit code of commands that are not ported, `NOT_PORTED` in the program.
const NOT_PORTED: i32 = 99;

/// The unit tests in C++, the only entry of ctest that is not a check here.
const UNIT_TESTS: &str = "unit_tests";

#[derive(Debug)]
struct Check {
    name: String,
    /// The row in the table of results.
    group: String,
    kind: Kind,
}

#[derive(Debug)]
enum Kind {
    /// The work of run_test_compare_output.cmake.
    Compare {
        /// The arguments of the commands with the expected exit codes.
        commands: Vec<(Vec<String>, i32)>,
        /// A directory that is empty before the first command.
        tmpdir: Option<String>,
        reference: String,
        ignore_stderr: bool,
    },
    Succeeds(Vec<String>),
    Fails(Vec<String>),
    Prints(Vec<String>, String),
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn source() -> PathBuf {
    let path = root().join("upstream/osmium-tool");
    assert!(path.is_dir(), "run maint/fetch-upstream.sh first");
    path
}

/// Prints even when the test passes, which `eprintln!` does not.
fn report(text: &str) {
    let _ = writeln!(std::io::stderr(), "{text}");
}

/// Splits the command of a comparison and removes the name of the program.
fn split(command: &str) -> Vec<String> {
    let command = command.strip_prefix(cmake::PROGRAM);
    let command = command.expect("the command runs osmium");
    let words = command.split([' ', ';']).filter(|word| !word.is_empty());
    words.map(str::to_string).collect()
}

fn comparison(test: &cmake::Test) -> Kind {
    let mut values: BTreeMap<&str, &str> = BTreeMap::new();
    let mut args = test.command[1..].iter();
    while let Some(arg) = args.next() {
        let value = args.next().expect("the option has a value");
        match arg.as_str() {
            "-D" => {
                let (key, value) = value.split_once('=').expect("a definition");
                values.insert(key.split(':').next().unwrap(), value);
            }
            "-P" => assert!(value.ends_with("/run_test_compare_output.cmake"), "{value}"),
            _ => panic!("unknown option {arg}"),
        }
    }
    let ignore_stderr = match test.properties.get("ENVIRONMENT").map(String::as_str) {
        None => false,
        Some("osmium_cmake_stderr=ignore") => true,
        Some(other) => panic!("unknown environment {other}"),
    };
    assert_eq!(values["dir"], "../test");
    let status = values["return_code"].parse().unwrap();
    let mut commands = vec![(split(values["cmd"]), status)];
    commands.extend(values.get("cmd2").map(|command| (split(command), 0)));
    Kind::Compare {
        commands,
        tmpdir: values.get("tmpdir").map(|dir| dir.to_string()),
        reference: values["reference"].to_string(),
        ignore_stderr,
    }
}

fn all_checks() -> Vec<Check> {
    let build = env!("CARGO_TARGET_TMPDIR").replace('\\', "/");
    let tests = cmake::tests(&source(), &build);
    let tests = tests.into_iter().filter(|test| test.name != UNIT_TESTS);
    tests
        .map(|test| {
            let has = |name| test.properties.contains_key(name);
            let kind = match test.command[0].as_str() {
                "cmake" => {
                    assert!(!has("WILL_FAIL") && !has("PASS_REGULAR_EXPRESSION"));
                    comparison(&test)
                }
                "osmium" => {
                    let args = test.command[1..].to_vec();
                    match test.properties.get("PASS_REGULAR_EXPRESSION") {
                        Some(pattern) => Kind::Prints(args, pattern.clone()),
                        None if has("WILL_FAIL") => Kind::Fails(args),
                        None => Kind::Succeeds(args),
                    }
                }
                other => panic!("unknown program {other}"),
            };
            let group = if test.dir.is_empty() {
                "usage"
            } else {
                &test.dir
            };
            Check {
                name: test.name,
                group: group.to_string(),
                kind,
            }
        })
        .collect()
}

struct Output {
    status: i32,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

fn read_all(mut stream: impl Read) -> Vec<u8> {
    let mut data = Vec::new();
    stream.read_to_end(&mut data).expect("the pipe works");
    data
}

/// The program under the name of the original, which is in the help texts.
fn program() -> &'static Path {
    static PROGRAM: OnceLock<PathBuf> = OnceLock::new();
    PROGRAM.get_or_init(|| {
        let name = format!("osmium{}", std::env::consts::EXE_SUFFIX);
        let link = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        // The link of an earlier run can lead to an older program.
        let _ = fs::remove_file(&link);
        let original = env!("CARGO_BIN_EXE_osmium-rs");
        if fs::hard_link(original, &link).is_err() {
            fs::copy(original, &link).expect("the program can be copied");
        }
        link
    })
}

/// Runs the program in the directory `test` of the original.
fn osmium(args: &[String]) -> Result<Output, String> {
    let args = args.iter().map(|arg| match arg.as_str() {
        "/dev/null" if cfg!(windows) => "nul",
        arg => arg,
    });
    let mut child = Command::new(program())
        .args(args)
        .current_dir(source().join("test"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot start the program: {e}"))?;
    let (stdout, stderr) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
    let start = Instant::now();
    let (status, stdout, stderr) = thread::scope(|scope| {
        let stdout = scope.spawn(|| read_all(stdout));
        let stderr = scope.spawn(|| read_all(stderr));
        let status = loop {
            if let Some(status) = child.try_wait().expect("the program can be watched") {
                break Some(status);
            }
            if start.elapsed() > TIME_LIMIT {
                child.kill().expect("the program can be stopped");
                child.wait().expect("the program ends");
                break None;
            }
            thread::sleep(Duration::from_millis(2));
        };
        (status, stdout.join().unwrap(), stderr.join().unwrap())
    });
    let status = status.ok_or("does not end")?;
    let first = String::from_utf8_lossy(&stderr);
    let first = first.lines().next().unwrap_or_default();
    match status.code() {
        Some(NOT_PORTED) => Err("not ported".to_string()),
        // Other codes come from a panic or a signal.
        Some(status @ 0..=2) => Ok(Output {
            status,
            stdout,
            stderr,
        }),
        _ => Err(format!("{status}, {first}")),
    }
}

fn expect_status(expected: i32, output: &Output) -> Result<(), String> {
    if output.status == expected {
        return Ok(());
    }
    Err(format!(
        "exit code {} instead of {expected}, stderr \"{}\"",
        output.status,
        output.stderr.escape_ascii()
    ))
}

/// Describes the first line that differs.
fn compare(expected: &[u8], actual: &[u8]) -> Result<(), String> {
    if expected == actual {
        return Ok(());
    }
    let mut want = expected.split_inclusive(|&b| b == b'\n');
    let mut have = actual.split_inclusive(|&b| b == b'\n');
    let mut number = 1;
    loop {
        let (a, b) = (want.next(), have.next());
        if a != b {
            let show = |line: Option<&[u8]>| {
                line.map_or("end of output".to_string(), |line| {
                    format!("\"{}\"", line.escape_ascii())
                })
            };
            let (a, b) = (show(a), show(b));
            return Err(format!("line {number}\n    want {a}\n    have {b}"));
        }
        number += 1;
    }
}

fn run(check: &Check) -> Result<(), String> {
    match &check.kind {
        Kind::Compare {
            commands,
            tmpdir,
            reference,
            ignore_stderr,
        } => {
            if let Some(dir) = tmpdir {
                empty_dir(Path::new(dir)).map_err(|e| format!("{dir}: {e}"))?;
            }
            let mut stdout = Vec::new();
            for (args, status) in commands {
                let output = osmium(args)?;
                expect_status(*status, &output)?;
                if !ignore_stderr && !output.stderr.is_empty() {
                    return Err(format!("stderr \"{}\"", output.stderr.escape_ascii()));
                }
                stdout = output.stdout;
            }
            let path = source().join("test").join(reference);
            let expected = fs::read(path).map_err(|e| format!("{reference}: {e}"))?;
            compare(&expected, &stdout)
        }
        Kind::Succeeds(args) => expect_status(0, &osmium(args)?),
        Kind::Fails(args) => match osmium(args)?.status {
            0 => Err("exit code 0 instead of an error".to_string()),
            _ => Ok(()),
        },
        // As in ctest the exit code does not matter here.
        Kind::Prints(args, pattern) => {
            let output = osmium(args)?;
            let text = [output.stdout, output.stderr].concat();
            if pattern::is_match(pattern, &text) {
                return Ok(());
            }
            let text = text.escape_ascii();
            Err(format!("no match for {pattern:?} in \"{text}\""))
        }
    }
}

/// Creates the directory, or removes the files in it.
fn empty_dir(dir: &Path) -> std::io::Result<()> {
    assert!(dir.starts_with(env!("CARGO_TARGET_TMPDIR").replace('\\', "/")));
    fs::create_dir_all(dir)?;
    for entry in fs::read_dir(dir)? {
        fs::remove_file(entry?.path())?;
    }
    Ok(())
}

/// Runs the checks on several threads and returns the results in order.
fn run_all(checks: &[Check]) -> Vec<Result<(), String>> {
    let threads = std::env::var("RUST_TEST_THREADS")
        .ok()
        .and_then(|n| n.parse().ok())
        .or_else(|| thread::available_parallelism().ok().map(usize::from))
        .unwrap_or(1)
        .max(1);
    let next = AtomicUsize::new(0);
    let results = Mutex::new(vec![Ok(()); checks.len()]);
    thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                while let Some(index) = Some(next.fetch_add(1, Ordering::Relaxed))
                    && let Some(check) = checks.get(index)
                {
                    let result = run(check);
                    results.lock().unwrap()[index] = result;
                }
            });
        }
    });
    results.into_inner().unwrap()
}

/// Prints how many checks pass in every directory.
fn print_table(checks: &[Check], results: &[Result<(), String>]) {
    let mut groups: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
    let mut total = (0, 0);
    for (check, result) in checks.iter().zip(results) {
        for cell in [groups.entry(&check.group).or_default(), &mut total] {
            cell.0 += usize::from(result.is_ok());
            cell.1 += 1;
        }
    }
    let mut text = String::new();
    for (group, cell) in groups.into_iter().chain([("total", total)]) {
        text += &format!("\n{group:24}{:>4} of {:>3}", cell.0, cell.1);
    }
    report(&text);
}

fn names(file: &str) -> BTreeSet<String> {
    let text = fs::read_to_string(root().join("tests").join(file)).unwrap();
    text.lines().map(str::to_string).collect()
}

#[test]
fn cmake_files_list_the_checks_of_ctest() {
    let checks = all_checks();
    let mut found: BTreeSet<String> = checks.iter().map(|c| c.name.clone()).collect();
    assert_eq!(found.len(), checks.len(), "a check is listed twice");
    found.insert(UNIT_TESTS.to_string());
    let expected = names("CHECKS.txt");
    let missing: Vec<_> = expected.difference(&found).collect();
    let unknown: Vec<_> = found.difference(&expected).collect();
    assert!(
        missing.is_empty() && unknown.is_empty(),
        "missing {missing:?}, unknown {unknown:?}"
    );
}

#[test]
fn regress() {
    let var = |name| std::env::var(name).unwrap_or_default();
    let prefix = var("REGRESS");
    let all = all_checks();
    let mut passing = names("PASSING.txt");
    let known: BTreeSet<String> = all.iter().map(|c| c.name.clone()).collect();
    let unknown: Vec<_> = passing.difference(&known).collect();
    assert!(
        unknown.is_empty(),
        "unknown checks in PASSING.txt: {unknown:?}"
    );
    let checks: Vec<Check> = all
        .into_iter()
        .filter(|c| c.name.starts_with(&prefix))
        .collect();
    assert!(!checks.is_empty(), "no check matches the filter");

    let results = run_all(&checks);
    print_table(&checks, &results);

    // Lost checks are more important than those that never passed.
    let mut failed: Vec<(bool, &str, &String)> = checks
        .iter()
        .zip(&results)
        .filter_map(|(c, r)| {
            let error = r.as_ref().err()?;
            Some((!passing.contains(&c.name), c.name.as_str(), error))
        })
        .collect();
    failed.sort_by_key(|f| f.0);
    let lost = failed.iter().filter(|f| !f.0).count();
    let show = var("REGRESS_SHOW").parse().unwrap_or(5);
    for (new, name, error) in failed.iter().take(show) {
        report(&format!(
            "{}{name}: {error}",
            if *new { "" } else { "LOST " }
        ));
    }

    let before = passing.len();
    let passed = checks.iter().zip(&results).filter(|(_, r)| r.is_ok());
    passing.extend(passed.map(|(c, _)| c.name.clone()));
    let grown = passing.len() - before;
    if grown > 0 && var("REGRESS_UPDATE") == "1" {
        let text: String = passing.iter().map(|name| format!("{name}\n")).collect();
        fs::write(root().join("tests/PASSING.txt"), text).unwrap();
        report(&format!("{grown} checks added to PASSING.txt"));
    } else if grown > 0 {
        report(&format!(
            "{grown} new checks pass, REGRESS_UPDATE=1 adds them"
        ));
    }
    assert_eq!(lost, 0, "checks from PASSING.txt fail");
}
