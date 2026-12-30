//! Runs the CMake files of the original far enough to list its tests.
//!
//! Only what these files use is implemented. Anything else panics, so a new
//! version of the original cannot lose tests silently.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// The name of the program under test in `add_test` commands.
pub const PROGRAM: &str = "$<TARGET_FILE:osmium>";

/// A test as `add_test` and `set_tests_properties` describe it.
#[derive(Debug)]
pub struct Test {
    /// The directory of the CMake file, empty at the top.
    pub dir: String,
    pub name: String,
    pub command: Vec<String>,
    pub properties: HashMap<String, String>,
}

#[derive(Clone, Debug)]
struct Arg {
    text: String,
    quoted: bool,
}

#[derive(Clone, Debug)]
struct Command {
    name: String,
    args: Vec<Arg>,
}

/// Splits a file into commands. References and escapes stay as they are.
fn parse(text: &str) -> Vec<Command> {
    let mut commands = Vec::new();
    let mut chars = text.chars().peekable();
    let mut name = String::new();
    while let Some(c) = chars.next() {
        match c {
            '#' => while chars.next_if(|&c| c != '\n').is_some() {},
            '(' => {
                let args = parse_args(&mut chars);
                let name = std::mem::take(&mut name).to_lowercase();
                assert!(!name.is_empty(), "arguments without a command");
                commands.push(Command { name, args });
            }
            c if c.is_whitespace() => {}
            c if c.is_ascii_alphanumeric() || c == '_' => name.push(c),
            c => panic!("unexpected {c:?} after {name:?}"),
        }
    }
    assert!(name.is_empty(), "{name} has no arguments");
    commands
}

fn parse_args(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> Vec<Arg> {
    let mut args = Vec::new();
    loop {
        match chars.next().expect("the arguments end") {
            ')' => return args,
            '#' => while chars.next_if(|&c| c != '\n').is_some() {},
            '"' => {
                let mut text = String::new();
                loop {
                    match chars.next().expect("the string ends") {
                        '"' => break,
                        '\\' => {
                            text.push('\\');
                            text.push(chars.next().expect("the escape ends"));
                        }
                        c => text.push(c),
                    }
                }
                args.push(Arg { text, quoted: true });
            }
            c if c.is_whitespace() => {}
            '(' => panic!("nested parentheses"),
            c => {
                let mut text = String::from(c);
                while let Some(c) =
                    chars.next_if(|&c| !c.is_whitespace() && !matches!(c, '(' | ')' | '"' | '#'))
                {
                    text.push(c);
                }
                args.push(Arg {
                    text,
                    quoted: false,
                });
            }
        }
    }
}

struct Function {
    parameters: Vec<String>,
    body: Vec<Command>,
}

struct Interpreter {
    /// The directory `test` of the original.
    root: PathBuf,
    /// The directory of the current file below `root`.
    dir: String,
    /// The variables. The innermost scope is the last.
    scopes: Vec<HashMap<String, String>>,
    functions: HashMap<String, Rc<Function>>,
    tests: Vec<Test>,
}

impl Interpreter {
    fn get(&self, name: &str) -> &str {
        let mut scopes = self.scopes.iter().rev();
        scopes
            .find_map(|scope| scope.get(name))
            .map_or("", String::as_str)
    }

    fn set(&mut self, name: &str, value: String) {
        let scope = self.scopes.last_mut().expect("there is a scope");
        scope.insert(name.to_string(), value);
    }

    /// Replaces references to variables and escapes.
    fn expand(&self, text: &str) -> String {
        let mut result = String::new();
        let mut rest = text;
        while let Some(at) = rest.find(['$', '\\']) {
            result += &rest[..at];
            rest = &rest[at..];
            if let Some(reference) = rest.strip_prefix("${") {
                let (name, after) = reference.split_once('}').expect("the reference ends");
                assert!(!name.contains('$'), "nested reference in {text}");
                result += self.get(name);
                rest = after;
            } else if let Some(after) = rest.strip_prefix('$') {
                result.push('$');
                rest = after;
            } else {
                let escaped = rest[1..].chars().next().expect("the escape ends");
                result.push(match escaped {
                    'n' => '\n',
                    '"' | '\\' | ';' | '$' => escaped,
                    _ => panic!("unknown escape in {text}"),
                });
                rest = &rest[1 + escaped.len_utf8()..];
            }
        }
        result + rest
    }

    /// Unquoted arguments are lists, and empty elements vanish.
    fn expand_args(&self, args: &[Arg]) -> Vec<String> {
        let mut result = Vec::new();
        for arg in args {
            let text = self.expand(&arg.text);
            if arg.quoted {
                result.push(text);
            } else {
                let parts = text.split(';').filter(|part| !part.is_empty());
                result.extend(parts.map(str::to_string));
            }
        }
        result
    }

    fn is_true(&self, args: &[Arg]) -> bool {
        let args = self.expand_args(args);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        // The name of a variable stands for its value.
        let value = |name: &str| match self.get(name) {
            "" => name.to_string(),
            value => value.to_string(),
        };
        let version = |name: &str| -> Vec<u32> {
            let text = value(name);
            text.split('.').map(|n| n.parse().unwrap()).collect()
        };
        match args[..] {
            ["NOT", name] => !self.is_set(name),
            [name] => self.is_set(name),
            ["EXISTS", path] => self.root.join(path).exists(),
            [a, "GREATER", b] => {
                value(a).parse::<i64>().unwrap() > value(b).parse::<i64>().unwrap()
            }
            [a, "VERSION_GREATER_EQUAL", b] => version(a) >= version(b),
            _ => panic!("unknown condition {args:?}"),
        }
    }

    fn is_set(&self, name: &str) -> bool {
        match self.get(name) {
            "ON" => true,
            "" | "OFF" => false,
            value => panic!("{name} is {value} instead of ON or OFF"),
        }
    }

    fn run(&mut self, commands: &[Command]) {
        let mut at = 0;
        while let Some(command) = commands.get(at) {
            let args = &command.args;
            at += 1;
            match command.name.as_str() {
                "function" => {
                    let end = block_end(commands, at, "function");
                    let mut names = self.expand_args(args);
                    let name = names.remove(0).to_lowercase();
                    let function = Function {
                        parameters: names,
                        body: commands[at..end].to_vec(),
                    };
                    self.functions.insert(name, Rc::new(function));
                    at = end + 1;
                }
                "foreach" => {
                    let end = block_end(commands, at, "foreach");
                    let mut items = self.expand_args(args);
                    let name = items.remove(0);
                    if items.starts_with(&["IN".to_string(), "LISTS".to_string()]) {
                        assert_eq!(items.len(), 3, "one list");
                        items = self.get(&items[2]).split(';').map(String::from).collect();
                    }
                    for item in items {
                        self.set(&name, item);
                        self.run(&commands[at..end]);
                    }
                    at = end + 1;
                }
                "if" => {
                    let end = block_end(commands, at, "if");
                    let middle = else_of(&commands[at..end]).map(|i| at + i);
                    if self.is_true(args) {
                        self.run(&commands[at..middle.unwrap_or(end)]);
                    } else if let Some(middle) = middle {
                        self.run(&commands[middle + 1..end]);
                    }
                    at = end + 1;
                }
                name => {
                    let args = self.expand_args(args);
                    self.call(name, &args);
                }
            }
        }
    }

    fn call(&mut self, name: &str, args: &[String]) {
        match name {
            "set" => self.set(&args[0], args[1..].join(";")),
            "separate_arguments" => {
                assert_eq!(args.len(), 1, "separate_arguments has no mode");
                let list = self.get(&args[0]).replace(' ', ";");
                self.set(&args[0], list);
            }
            "add_subdirectory" => {
                assert!(self.dir.is_empty(), "directories are not nested");
                self.dir.clone_from(&args[0]);
                let current = format!("{}/{}", self.get("CMAKE_CURRENT_SOURCE_DIR"), self.dir);
                self.scopes.push(HashMap::new());
                self.set("CMAKE_CURRENT_SOURCE_DIR", current);
                self.run_file(&self.root.join(&self.dir).join("CMakeLists.txt"));
                self.scopes.pop();
                self.dir.clear();
            }
            "add_test" => self.add_test(args),
            "set_tests_properties" => {
                let split = args.iter().position(|a| a == "PROPERTIES").unwrap();
                for name in &args[..split] {
                    let mut tests = self.tests.iter_mut();
                    let test = tests
                        .find(|t| t.name == *name)
                        .unwrap_or_else(|| panic!("no test {name}"));
                    let (pairs, rest) = args[split + 1..].as_chunks::<2>();
                    assert!(rest.is_empty(), "a property of {name} has no value");
                    for [key, value] in pairs {
                        test.properties.insert(key.clone(), value.clone());
                    }
                }
            }
            // These build the program and its unit tests.
            "add_executable"
            | "configure_file"
            | "include_directories"
            | "list"
            | "message"
            | "set_pthread_on_target"
            | "target_link_libraries" => {}
            _ => {
                let function = self.functions.get(name).cloned();
                let function = function.unwrap_or_else(|| panic!("unknown command {name}"));
                assert!(args.len() >= function.parameters.len(), "{name} {args:?}");
                let mut scope: HashMap<String, String> = args
                    .iter()
                    .enumerate()
                    .map(|(i, arg)| (format!("ARGV{i}"), arg.clone()))
                    .collect();
                scope.insert("ARGC".to_string(), args.len().to_string());
                let parameters = function.parameters.iter().cloned();
                scope.extend(parameters.zip(args.iter().cloned()));
                self.scopes.push(scope);
                self.run(&function.body);
                self.scopes.pop();
            }
        }
    }

    fn add_test(&mut self, args: &[String]) {
        assert_eq!((args[0].as_str(), args[2].as_str()), ("NAME", "COMMAND"));
        let mut command = args[3..].to_vec();
        if let Some(end) = command.iter().position(|a| a == "WORKING_DIRECTORY") {
            command.truncate(end);
        }
        self.tests.push(Test {
            dir: self.dir.clone(),
            name: args[1].clone(),
            command,
            properties: HashMap::new(),
        });
    }

    fn run_file(&mut self, path: &Path) {
        self.run(&parse(&read(path)));
    }
}

/// The position of the command that ends the block starting at `start`.
fn block_end(commands: &[Command], start: usize, kind: &str) -> usize {
    let end = format!("end{kind}");
    let mut depth = 0;
    for (at, command) in commands.iter().enumerate().skip(start) {
        if command.name == kind {
            depth += 1;
        } else if command.name == end {
            if depth == 0 {
                return at;
            }
            depth -= 1;
        }
    }
    panic!("{kind} without {end}");
}

/// The position of the `else` that belongs to the block itself.
fn else_of(block: &[Command]) -> Option<usize> {
    let mut depth = 0;
    for (at, command) in block.iter().enumerate() {
        match command.name.as_str() {
            "if" => depth += 1,
            "endif" => depth -= 1,
            "else" if depth == 0 => return Some(at),
            "elseif" => panic!("elseif is not supported"),
            _ => {}
        }
    }
    None
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// Lists the tests in the source directory of osmium-tool. The paths in the
/// commands are relative to its directory `test`, except those of `build`.
pub fn tests(source: &Path, build: &str) -> Vec<Test> {
    let mut variables: HashMap<String, String> = [
        ("CMAKE_COMMAND", "cmake"),
        ("CMAKE_SOURCE_DIR", ".."),
        ("PROJECT_SOURCE_DIR", ".."),
        ("CMAKE_CURRENT_SOURCE_DIR", "../test"),
        ("PROJECT_BINARY_DIR", build),
        ("CMAKE_CURRENT_BINARY_DIR", build),
        ("RUN_TESTS_WITH_BINARY_COMPARE", "ON"),
        ("nlohmann_json_VERSION", "3.11.3"),
        // The original skips a few tests on Windows, the port does not.
        ("WIN32", "OFF"),
    ]
    .into_iter()
    .map(|(name, value)| (name.to_string(), value.to_string()))
    .collect();
    // The file at the top builds the program. Only two of its values are
    // needed.
    for command in parse(&read(&source.join("CMakeLists.txt"))) {
        let args: Vec<&str> = command.args.iter().map(|a| a.text.as_str()).collect();
        match (command.name.as_str(), &args[..]) {
            ("project", [_, "VERSION", version, ..]) => {
                variables.insert("PROJECT_VERSION".to_string(), version.to_string());
            }
            ("set", ["OSMIUM_COMMANDS", commands @ ..]) => {
                variables.insert("OSMIUM_COMMANDS".to_string(), commands.join(";"));
            }
            _ => {}
        }
    }
    let root = source.join("test");
    let mut interpreter = Interpreter {
        root: root.clone(),
        dir: String::new(),
        scopes: vec![variables],
        functions: HashMap::new(),
        tests: Vec::new(),
    };
    interpreter.run_file(&root.join("CMakeLists.txt"));
    interpreter.tests
}
