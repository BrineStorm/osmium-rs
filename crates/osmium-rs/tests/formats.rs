//! Commands give the same output for the same data in every input format.

use std::fmt::Write;
use std::fs;
use std::path::Path;
use std::process::Command;

const INPUT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../upstream/osmium-tool/test/extract/input1.osm"
);

fn osmium(args: &[&str]) -> (Option<i32>, Vec<u8>) {
    let output = Command::new(env!("CARGO_BIN_EXE_osmium-rs"))
        .args(args)
        .output()
        .unwrap();
    (output.status.code(), output.stdout)
}

#[test]
fn same_output_for_all_formats() {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let formats = [
        ("a.opl", "opl"),
        ("a.pbf", "pbf"),
        ("b.pbf", "pbf,pbf_dense_nodes=false,pbf_compression=lz4"),
        ("a.osm.gz", "osm.gz"),
        ("a.osm.bz2", "osm.bz2"),
    ];
    let files = formats.map(|(name, format)| {
        let name = folder.join(name).to_str().unwrap().to_string();
        osmium(&["cat", INPUT, "-O", "-f", format, "-o", &name]);
        name
    });
    // The suffixes `gz` and `bz2` have no effect on the format PBF.
    for format in ["pbf.gz", "pbf.bz2"] {
        let run = |file| osmium(&["cat", file, "-F", format, "-f", "opl"]);
        assert!(run(&files[1]) == osmium(&["cat", INPUT, "-f", "opl"]));
        assert_eq!(run(&files[3]), (Some(1), Vec::new()));
    }
    let area = ["-b", "0,0,1.5,10", "-f", "opl"];
    let opl = ["-f", "opl"];
    let commands: [(&str, &[&str]); 12] = [
        ("cat", &opl),
        ("sort", &opl),
        ("renumber", &opl),
        ("getid", &["w20", "r30", "-r", "-t", "-f", "opl"]),
        ("add-locations-to-ways", &opl),
        ("tags-filter", &["foo", "r/*", "-f", "opl"]),
        ("tags-filter", &["-R", "foo", "r/*", "-f", "opl"]),
        ("tags-count", &[]),
        ("extract", &[&area[..], &["-s", "simple"]].concat()),
        ("extract", &[&area[..], &["-s", "smart"]].concat()),
        ("extract", &area),
        ("extract", &[&area[..], &["-H"]].concat()),
    ];
    for (command, args) in commands {
        let run = |file| osmium(&[&[command, file], args].concat());
        let expected = run(INPUT);
        assert!(!expected.1.is_empty(), "{command}");
        for file in &files {
            assert!(run(file) == expected, "{command} {args:?} {file}");
        }
    }
    let attributes = [
        "-f",
        "text",
        "-a",
        "id,version,changeset,uid,user,timestamp",
    ];
    let run = |file| osmium(&[&["export", file, "-n"], &attributes[..]].concat());
    for file in &files {
        assert!(run(file) == run(INPUT), "export {file}");
    }
}

#[test]
fn skipped_objects_take_no_space() {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let relation = "<relation id='1'><member type='way' ref='1' role=''/></relation>";
    let way = "<way id='1'><tag k='a' v='b'/><nd ref='1'/><tag k='c' v='d'/></way>";
    let sizes = [String::new(), way.repeat(5)].map(|ways| {
        let name = folder.join(format!("skipped{}.osm", ways.len()));
        let text = format!("<osm version='0.6'>{ways}{relation}</osm>");
        std::fs::write(&name, text).unwrap();
        let args = [
            "fileinfo",
            "-e",
            "-t",
            "relation",
            "-g",
            "data.buffers.size",
        ];
        let (code, out) = osmium(&[&args[..], &[name.to_str().unwrap()]].concat());
        assert_eq!(code, Some(0));
        out
    });
    assert_eq!(sizes[0], sizes[1]);
}

#[test]
fn no_output_for_changesets_with_an_error_at_the_start() {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let input = folder.join("changesets-bad.osm");
    let output = folder.join("changesets-out.osm");
    let (input, output) = (input.to_str().unwrap(), output.to_str().unwrap());
    fs::write(input, "<osm version=\"0.6\"></x>").unwrap();
    fs::write(output, "old").unwrap();
    let args = ["changeset-filter", "--open", input, "-O", "-o", output];
    assert_eq!(osmium(&args), (Some(1), Vec::new()));
    assert_eq!(fs::read(output).unwrap(), b"old");
}

#[test]
fn stdin_is_read_only_once() {
    for args in [
        "renumber - -F opl -f opl",
        "add-locations-to-ways --keep-member-nodes - -F opl -f opl",
        "apply-changes - - -F opl --change-file-format=osc.opl -f opl",
    ] {
        let args: Vec<_> = args.split(' ').collect();
        assert_eq!(osmium(&args), (Some(1), Vec::new()), "{args:?}");
    }
    // Without relations the input is read only once.
    let args = ["renumber", "-", "-F", "opl", "-f", "opl", "-t", "node"];
    assert_eq!(osmium(&args), (Some(0), Vec::new()));
}

#[test]
fn blocks_can_have_more_than_16_megabytes() {
    // Every reference takes ten bytes, because the differences are large.
    let nodes = "n1,n4611686018427387905,".repeat(30_000);
    let nodes = nodes.trim_end_matches(',');
    let mut text = String::new();
    for way in 1..=32 {
        text += &format!("w{way} v1 N{nodes}\n");
    }
    let name = Path::new(env!("CARGO_TARGET_TMPDIR")).join("large.opl");
    fs::write(&name, text).unwrap();
    let format = "pbf,pbf_compression=none";
    let (code, output) = osmium(&["cat", name.to_str().unwrap(), "-f", format]);
    assert_eq!(code, Some(0));
    // A single block with all ways.
    assert_eq!(output.windows(7).filter(|w| w == b"OSMData").count(), 1);
}

#[test]
fn joined_files_are_read_to_the_end() {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let twice = osmium(&["cat", INPUT, "-f", "opl"]).1.repeat(2);
    for format in ["opl.gz", "opl.bz2"] {
        let packed = osmium(&["cat", INPUT, "-f", format]).1;
        let name = folder.join(format!("joined.{format}"));
        fs::write(&name, packed.repeat(2)).unwrap();
        let output = osmium(&["cat", name.to_str().unwrap(), "-f", "opl"]);
        assert!(output == (Some(0), twice.clone()), "{format}");
    }
}

/// The original finds these errors only after it has read one more part of the
/// file, so it writes the objects in front of them.
#[test]
fn objects_before_an_error_in_gzip_are_written() {
    let tails: [(&str, &[u8]); 3] = [
        ("literal", b"\x04\xe0\x21\x09\0\0\0\0\x20\xfc\x7f\xad\x01"),
        ("distance", b"\x0c\xc0\x21\x09\0\0\0\0\xa0\xff\xaf\xd5\x01"),
        ("repeat", b"\x04\0\xa6\x65\x03"),
    ];
    let name = "abcdefghij".repeat(6);
    let lines = (1..12_000).map(|id| format!("n{id} v1 dV c1 t i1 ua Tname={name} x1 y1\n"));
    let mut text = lines.collect::<String>().into_bytes();
    text.truncate(1 << 20);
    for (error, tail) in tails {
        let blocks = text.chunks(60_000);
        let size = 11 + text.len() + 5 * blocks.len() + tail.len() - 1;
        // The last byte of `tail` is the first of a new part of 8192 bytes.
        let mut file = b"\x1f\x8b\x08\x08\0\0\0\0\0\x03".to_vec();
        file.resize(file.len() + size.next_multiple_of(8192) - size, b'n');
        file.push(0);
        for block in blocks {
            let length = block.len() as u16;
            file.push(0);
            file.extend(length.to_le_bytes());
            file.extend((!length).to_le_bytes());
            file.extend(block);
        }
        file.extend(tail);
        file.extend([0xff; 12]);
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{error}.opl.gz"));
        fs::write(&path, file).unwrap();
        let (code, output) = osmium(&["cat", path.to_str().unwrap(), "-f", "opl"]);
        let lines = output.iter().filter(|byte| **byte == b'\n').count();
        assert_eq!((code, lines), (Some(1), 8192), "{error}");
    }
}

/// The buffer of an output file does not grow in the original.
#[test]
fn extract_stops_at_a_large_object() {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let [input, output] = ["large-way.opl", "large-way-out.opl"].map(|name| folder.join(name));
    let nodes = vec!["n1"; 700_000].join(",");
    fs::write(&input, format!("n1 x1 y1\nw1 N{nodes}\nw2 Nn1\n")).unwrap();
    let [input, name] = [&input, &output].map(|path| path.to_str().unwrap());
    let run = osmium(&[
        "extract", input, "-b", "0,0,2,2", "-s", "simple", "-O", "-o", name,
    ]);
    assert_eq!(run.0, Some(1));
    let text = fs::read_to_string(output).unwrap();
    assert!(text.starts_with("n1 ") && text.lines().count() == 1);
}

#[test]
fn dense_index_with_the_largest_ids() {
    let file = Path::new(env!("CARGO_TARGET_TMPDIR")).join("ids.opl");
    let nodes = "n-9223372036854775807 x1 y1\nn9223372036854775806 x1 y1\n";
    fs::write(&file, nodes).unwrap();
    let file = file.to_str().unwrap();
    for index in ["dense_mem_array", "flex_mem"] {
        let args = [
            "add-locations-to-ways",
            "-i",
            index,
            file,
            "-n",
            "-f",
            "opl",
        ];
        let (code, out) = osmium(&args);
        assert_eq!((code, out.split(|&c| c == b'\n').count()), (Some(0), 3));
    }
    for index in ["dense_mem_array", "dense_mmap_array", "flex_mem"] {
        assert_eq!(
            osmium(&["export", file, "-i", index, "-f", "text"]).0,
            Some(0)
        );
    }
}

/// Only errors of the file itself contain its name. Errors in values do not.
#[test]
fn errors_in_osm_files_with_polygons() {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let long = format!("w1 Ta={} Nn1,n1", "x".repeat(1025));
    let node = |rest| format!("<osm version=\"0.6\"><node lat=\"1\" lon=\"1\" {rest}/></osm>");
    for (name, data, text) in [
        ("id.osm", node("id=\"abc\""), "illegal id: 'abc'"),
        (
            "time.osm",
            node("id=\"1\" timestamp=\"yesterday\""),
            "can not parse timestamp: 'yesterday'",
        ),
        ("long.osm.opl", long, "OSM tag value is too long"),
        (
            "element.osm",
            "<x/>".to_string(),
            "Unknown top-level element: x",
        ),
        (
            "none.osm.opl",
            "n1 x1 y1".to_string(),
            "No areas found in the OSM file.",
        ),
    ] {
        let file = folder.join(name);
        fs::write(&file, data).unwrap();
        let file = file.to_str().unwrap().replace('\\', "/");
        let config = folder.join("polygon.json");
        let polygon = format!(r#"{{"file_name": "{file}", "file_type": "osm"}}"#);
        let extracts = format!(r#"{{"extracts": [{{"output": "x.osm", "polygon": {polygon}}}]}}"#);
        fs::write(&config, extracts).unwrap();
        let run = |args: &[&str]| {
            let mut command = Command::new(env!("CARGO_BIN_EXE_osmium-rs"));
            let output = command.arg("extract").args(args).output().unwrap();
            String::from_utf8(output.stderr)
                .unwrap()
                .replace("\r\n", "\n")
        };
        let has_name = name.starts_with(['e', 'n']);
        let from_option = run(&["-p", &file, INPUT, "-O", "-o", "x.osm"]);
        let from_config = run(&["-c", config.to_str().unwrap(), INPUT, "-O"]);
        for (found, is_config) in [(from_option, false), (from_config, true)] {
            assert!(found.trim_end().ends_with(text), "{found}");
            assert_eq!(found.contains("While reading file '"), has_name, "{found}");
            let has_number = found.contains("Error while reading OSM file for extract 1");
            assert_eq!(has_number, has_name && is_config, "{found}");
        }
    }
}

#[cfg(unix)]
#[test]
fn index_file_that_is_too_large_for_the_disk() {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let [input, index] = ["large-id.opl", "large-id.idx"].map(|name| folder.join(name));
    fs::write(&input, "n1 x1 y1\nn17592186044416 x1 y1\n").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_osmium-rs"))
        .args(["create-locations-index", "--update", "-i"])
        .args([&index, &input])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let text = String::from_utf8(output.stderr).unwrap();
    assert!(text.contains("Could not resize file: Not enough space on filesystem"));
    assert!(fs::metadata(&index).unwrap().len() < 100_000_000);
}

#[cfg(unix)]
#[test]
fn exit_code_with_a_pager() {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let input = folder.join("pager.opl");
    fs::write(&input, "n1 x1 y1\n".repeat(200_000)).unwrap();
    // The pager `true` ends without reading anything.
    for (pager, code) in [("true", 141), ("wc", 0)] {
        let status = Command::new(env!("CARGO_BIN_EXE_osmium-rs"))
            .arg("show")
            .arg(&input)
            .env("OSMIUM_PAGER", pager)
            .output()
            .unwrap()
            .status;
        assert_eq!(status.code(), Some(code), "{pager}");
    }
}

// The test `same-id` of the original, see
// https://github.com/osmcode/osmium-tool/issues/318.
#[test]
fn apply_changes_with_the_same_id() {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let input = r#"<osm version="0.6">
    <node id="1" version="1" lon="-90" lat="45"/>
    <node id="2" version="1" lon="90" lat="45"/>
    <way id="1" version="1">
        <nd ref="1"/>
        <nd ref="2"/>
    </way>
    <relation id="1" version="1">
        <member type="way" ref="1"/>
    </relation>
</osm>
"#;
    let changes = r#"<osmChange version="0.6">
    <modify>
        <relation id="1" version="2">
            <member type="way" ref="1" role=""/>
            <tag k="hello" v="world"/>
        </relation>
    </modify>
</osmChange>
"#;
    let expected = r#"<?xml version='1.0' encoding='UTF-8'?>
<osm version="0.6" generator="test">
  <node id="1" version="1" lat="45" lon="-90"/>
  <node id="2" version="1" lat="45" lon="90"/>
  <way id="1" version="1">
    <nd ref="1"/>
    <nd ref="2"/>
  </way>
  <relation id="1" version="2">
    <member type="way" ref="1" role=""/>
    <tag k="hello" v="world"/>
  </relation>
</osm>
"#;
    let files = [("same-id.osm", input), ("same-id.osc", changes)].map(|(name, text)| {
        let name = folder.join(name);
        fs::write(&name, text).unwrap();
        name.to_str().unwrap().to_string()
    });
    let args = ["--generator=test", "-f", "osm"];
    let (code, out) = osmium(&[&["apply-changes", &files[0], &files[1]], &args[..]].concat());
    assert_eq!(code, Some(0));
    assert_eq!(String::from_utf8(out).unwrap(), expected);
}

#[test]
fn long_user_names_in_xml() {
    let file = Path::new(env!("CARGO_TARGET_TMPDIR")).join("user.osm");
    for (size, expected) in [
        (65_534, 65_534),
        (65_535, 65_535),
        (65_536, 0),
        (70_000, 4_464),
    ] {
        let user = "a".repeat(size);
        let text = format!("<osm version='0.6'><node id='1' version='1' user='{user}'/></osm>");
        fs::write(&file, text).unwrap();
        let (code, out) = osmium(&["cat", file.to_str().unwrap(), "-f", "opl"]);
        assert_eq!(code, Some(0));
        let out = String::from_utf8(out).unwrap();
        let user = out.split(' ').find_map(|part| part.strip_prefix('u'));
        assert_eq!(user.map(str::len), Some(expected));
    }
}

/// Only PBF files are filtered while they are read. With one thread this always
/// includes the ways from the third block on.
#[test]
fn extract_from_many_blocks() {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let run = |threads: &str, args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_osmium-rs"))
            .env("OSMIUM_POOL_THREADS", threads)
            .args(args)
            .output()
            .unwrap();
        (output.status.code(), output.stdout, output.stderr)
    };
    // The second file has two ways with the same id on both sides of a border
    // between blocks, the third one a wrong order.
    for (name, code, id_after_border) in [
        ("sorted", 0, 40_001),
        ("twice", 1, 40_000),
        ("order", 1, 39_999),
    ] {
        let mut opl = String::new();
        for id in 1..=9000 {
            writeln!(opl, "n{id} v1 x{} y{}", id % 100, id / 100).unwrap();
        }
        for number in 1..=50_000 {
            let id = if number == 40_001 {
                id_after_border
            } else {
                number
            };
            let node = number * 7 % 8999 + 1;
            writeln!(opl, "w{id} v1 Nn{node},n{}", node + 1).unwrap();
        }
        for id in 1..=100 {
            let (a, b) = (id * 450, id * 77);
            writeln!(opl, "r{id} v1 Ttype=multipolygon Mw{a}@outer,w{b}@").unwrap();
        }
        let [input, packed] = ["opl", "pbf"].map(|format| {
            let path = folder.join(format!("blocks-{name}.{format}"));
            path.to_str().unwrap().to_string()
        });
        fs::write(&input, opl).unwrap();
        assert_eq!(run("0", &["cat", &input, "-O", "-o", &packed]).0, Some(0));
        for options in [&["-s", "simple"][..], &[], &["-s", "smart"], &["-H"]] {
            let args = |file| {
                [
                    &["extract", file, "-b", "0,0,9.5,9.5", "-f", "opl"],
                    options,
                ]
                .concat()
            };
            let expected = run("1", &args(&input));
            // The order is not checked for files with history.
            let code = if options == ["-H"] { 0 } else { code };
            assert_eq!(expected.0, Some(code), "{name} {options:?}");
            for threads in ["1", "32"] {
                let found = run(threads, &args(&packed));
                assert_eq!(
                    (found.0, &found.2),
                    (expected.0, &expected.2),
                    "{name} {options:?}"
                );
                assert!(code == 1 || found.1 == expected.1, "{name} {options:?}");
            }
        }
    }
}

#[test]
fn same_output_with_any_number_of_threads() {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let path = |name: &str| folder.join(name).to_str().unwrap().to_string();
    // Several blocks of PBF and bzip2.
    let mut opl = String::new();
    for id in 1..=9000 {
        let (x, y) = (id % 173, id % 89);
        writeln!(
            opl,
            "n{id} v1 dV c{id} t i{y} uuser{x} Tk{x}=v{id} x{x}.{id} y{y}.{id}"
        )
        .unwrap();
    }
    for id in 1..=1000 {
        let (a, b, c) = (id, id + 1, id + 2);
        writeln!(
            opl,
            "w{id} v1 dV c1 t i0 u Tbuilding=yes Nn{a},n{b},n{c},n{a}"
        )
        .unwrap();
    }
    let input = path("threads.opl");
    fs::write(&input, opl).unwrap();
    let run = |threads: &str, args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_osmium-rs"))
            .env("OSMIUM_POOL_THREADS", threads)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{threads} {args:?}");
        output.stdout
    };
    let packed = ["pbf", "osm.bz2"].map(|format| {
        let name = path(&format!("threads.{format}"));
        run("0", &["cat", &input, "-O", "-o", &name]);
        (format, name)
    });
    for (format, name) in &packed {
        let commands: [&[&str]; 3] = [
            &["cat", &input, "-f", format],
            &["cat", name, "-f", "opl"],
            &["export", name, "-f", "text"],
        ];
        for command in commands {
            let expected = run("0", command);
            assert!(!expected.is_empty());
            for threads in ["1", "32", "-1"] {
                assert!(run(threads, command) == expected, "{threads} {command:?}");
            }
        }
    }
}

#[test]
fn output_file_that_is_also_an_input_file() {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join("same-file");
    fs::create_dir_all(folder.join("sub")).unwrap();
    let data = "n1 v1 dV c1 t i0 u Ta=b x1 y1\n";
    let polygon = "a\n1\n0 0\n0 2\n2 2\n2 0\n0 0\nEND\nEND\n";
    let change = data.replace("v1", "v2");
    let extracts = r#"{"extracts": [{"output": "OUT", "output_format": "opl",
        "polygon": {"file_name": "area.poly", "file_type": "poly"}}]}"#;
    let files = [
        ("in.opl", data.to_string()),
        ("other.opl", data.to_string()),
        ("ids.txt", "n1\n".to_string()),
        ("area.poly", polygon.to_string()),
        ("input.json", extracts.replace("OUT", "in.opl")),
        ("change.opl", change),
        ("tags.txt", "n/a=b\n".to_string()),
        ("settings.json", "{}".to_string()),
        ("other.json", extracts.replace("OUT", "other.opl")),
    ];
    for (name, text) in &files {
        fs::write(folder.join(name), text).unwrap();
    }
    let run = |args: &str| {
        let output = Command::new(env!("CARGO_BIN_EXE_osmium-rs"))
            .current_dir(&folder)
            .args(args.split(' '))
            .output()
            .unwrap();
        let error = String::from_utf8(output.stderr).unwrap();
        (output.status.code(), error)
    };
    for (args, code) in [
        ("cat in.opl -O -o in.opl", 2),
        ("sort other.opl in.opl -O -o sub/../in.opl", 2),
        ("getid in.opl n1 -O -o in.opl", 2),
        ("apply-changes in.opl change.opl -O -o in.opl", 2),
        ("apply-changes in.opl change.opl -O -o change.opl", 2),
        ("tags-count in.opl -O -o in.opl", 2),
        ("export in.opl -f geojson -O -o in.opl", 2),
        ("extract -b 0,0,2,2 in.opl -O -o in.opl", 2),
        ("extract -c input.json in.opl -O", 1),
        ("create-locations-index -u -i in.opl in.opl", 2),
    ] {
        let (found, error) = run(args);
        assert_eq!(found, Some(code), "{args}: {error}");
        assert!(
            error.contains("' is also an input file."),
            "{args}: {error}"
        );
        for (name, text) in &files {
            assert_eq!(
                &fs::read_to_string(folder.join(name)).unwrap(),
                text,
                "{args}"
            );
        }
    }
    let index = folder.join("index.dat");
    let _ = fs::remove_file(&index);
    let (code, error) = run("create-locations-index -i index.dat in.opl");
    assert_eq!(code, Some(0), "{error}");
    let before = fs::read(&index).unwrap();
    let (code, error) = run("query-locations-index -i index.dat --dump -O -o index.dat");
    assert_eq!(code, Some(2), "{error}");
    assert!(fs::read(&index).unwrap() == before);
    #[cfg(unix)]
    {
        let link = folder.join("link.opl");
        let _ = fs::remove_file(&link);
        fs::hard_link(folder.join("in.opl"), &link).unwrap();
        assert_eq!(run("cat in.opl -O -o link.opl").0, Some(2));
    }
    // Without the option the message is that of an existing file.
    let (code, error) = run("cat in.opl -o in.opl");
    assert_eq!(code, Some(1));
    assert!(!error.contains("also an input"), "{error}");
    // Another file is written over, also one that was read before.
    for args in [
        "cat in.opl -O -o other.opl",
        "extract -c other.json in.opl -O",
        // The option --output has no effect with a config file.
        "extract -c other.json in.opl -O -o in.opl",
        "getid in.opl -i ids.txt -f opl -O -o ids.txt",
        "getid in.opl -I other.opl -O -o other.opl",
        "tags-filter in.opl -e tags.txt -f opl -O -o tags.txt",
        "export in.opl -c settings.json -f geojson -O -o settings.json",
        "extract -p area.poly in.opl -f opl -O -o area.poly",
    ] {
        let output = args
            .rsplit_once(" -o ")
            .filter(|_| !args.contains(".json in"));
        if let Some((start, _)) = output {
            let (code, error) = run(&format!("{start} -o expected.opl"));
            assert_eq!(code, Some(0), "{args}: {error}");
        }
        let (code, error) = run(args);
        assert_eq!(code, Some(0), "{args}: {error}");
        if let Some((_, name)) = output {
            let expected = fs::read(folder.join("expected.opl")).unwrap();
            assert!(!expected.is_empty(), "{args}");
            assert!(fs::read(folder.join(name)).unwrap() == expected, "{args}");
        }
    }
}

#[test]
fn usage_texts_have_the_name_of_the_program() {
    let run = |args: &[&str]| {
        let program = env!("CARGO_BIN_EXE_osmium-rs");
        let output = Command::new(program).args(args).output().unwrap();
        String::from_utf8(output.stdout).unwrap()
    };
    let help = run(&["help"]);
    let list = help.split("COMMANDS:\n").nth(1).unwrap();
    let commands = list.lines().take_while(|line| !line.is_empty());
    let commands: Vec<_> = commands
        .filter_map(|line| line.split_whitespace().next())
        .collect();
    assert!(commands.len() > 20, "{help}");
    for command in commands.into_iter().filter(|name| *name != "help") {
        let text = run(&[command, "-h"]);
        let usage: Vec<_> = text.lines().take_while(|line| !line.is_empty()).collect();
        assert!(!usage.is_empty(), "{command}");
        for line in usage {
            let line = line.trim_start_matches("Usage:").trim_start();
            assert!(line.starts_with(&format!("osmium-rs {command} ")), "{line}");
        }
    }
}
