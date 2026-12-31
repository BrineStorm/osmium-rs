# Architecture

How the port maps onto osmium-tool 1.19.1 and libosmium 2.23.1. Most modules have the name of the C++ file that they follow, so a change in a new version of the original is easy to place. The first line of a module names its source.

## Main differences

In the port column green is the same as the original, and yellow gives the same results with another design inside. [STATUS.md](STATUS.md) lists the cases where the results differ.

```mermaid
flowchart LR
  subgraph C["Original, C++"]
    o1["Commands, messages and exit codes"]
    o2["Strategies of extract, export and the other commands"]
    o3["Boost.Program_options"]
    o4["Objects as raw bytes in buffers"]
    o5["Expat, zlib, bzip2 and LZ4 as C libraries"]
    o6["JSON for Modern C++"]
    o7["Index files through mmap"]
    o8["A pool with two threads fewer than processors"]
  end
  subgraph R["Port, Rust"]
    p1["The same commands, messages and exit codes"]
    p2["The same strategies in the same order"]
    p3["Its own parser with the same rules and help layout"]
    p4["Typed objects, with the sizes of the original counted"]
    p5["Its own modules, with the same bytes in the output"]
    p6["Its own reader and writer with the same layout"]
    p7["Index files through normal reads and writes"]
    p8["A pool with up to 8 threads by default"]
  end
  o1 -- "command line" --> p1
  o2 -- "commands" --> p2
  o3 -- "options" --> p3
  o4 -- "objects" --> p4
  o5 -- "XML, compression" --> p5
  o6 -- "JSON" --> p6
  o7 -- "locations" --> p7
  o8 -- "threads" --> p8
  classDef c fill:#e8edff,stroke:#3d5bd9,color:#1b2230
  classDef same fill:#e2f4e9,stroke:#1f8a4c,color:#1b2230
  classDef other fill:#fbf0d6,stroke:#9a6a00,color:#1b2230
  class o1,o2,o3,o4,o5,o6,o7,o8 c
  class p1,p2 same
  class p3,p4,p5,p6,p7,p8 other
```

## Crates

| Crate | Folder | License | Role |
|---|---|---|---|
| `osmium-oxide` | `crates/osmium-oxide` | BSL-1.0, with parts from zlib, bzip2 and LZ4 under their own | The library, ported from libosmium |
| `osmium-rs` | `crates/osmium-rs` | GPL-3.0-or-later | The program `osmium-rs`, ported from osmium-tool |

Neither has external dependencies or `unsafe` code. Code from osmium-tool stays in the program, since it is under the GPL.

## From file to file

```mermaid
flowchart LR
  input["Input file"] --> unpack["gzip.rs, bzip2.rs<br>unpack"]
  unpack --> parse["*_input.rs<br>objects"]
  parse -- "buffers" --> command["command_*.rs"]
  command --> format["*_output.rs<br>text or PBF blocks"]
  format --> pack["gzip.rs, bzip2_output.rs<br>compress"]
  pack --> output["Output file"]
  index["location_index.rs, id_set.rs"] <--> command
```

| Stage | Original | Port |
|---|---|---|
| Options of a command | setup() in command_*.cpp | setup() in command_*.rs, program_options.rs |
| Format from the file name | io/file.hpp | file.rs |
| Reading | io/reader.hpp | reader.rs, with the trait `Parser` for each format |
| Groups of objects | memory/buffer.hpp | buffer.rs, object.rs |
| The work of the command | run() in command_*.cpp | run() in command_*.rs |
| Writing | io/writer.hpp | writer.rs, with the trait `OutputFormat` in output.rs |

## Threads

| Thread | Work |
|---|---|
| Main | Reads the start of the file, runs the command and formats the output |
| Reader | Reads the rest of the file, unpacks gzip, and parses XML, OPL and O5M |
| Packer | Compresses gzip while the command goes on |
| Pool in parallel.rs | Blocks of PBF and bzip2 in both directions, and the areas of multipolygons |

The results of the pool are used in the order of the file, so the output is the same with any number of threads. The default is at most 8 to save memory. The environment variable `OSMIUM_POOL_THREADS` sets another number.

## Formats

| Format | Original, io/detail/ | Port, crates/osmium-oxide/src/ |
|---|---|---|
| XML | xml_input_format.hpp, xml_output_format.hpp | xml_input.rs, xml_output.rs, with the parser in xml.rs |
| PBF | pbf_decoder.hpp, pbf_input_format.hpp, pbf_output_format.hpp, protozero | pbf_input.rs, pbf_output.rs, protobuf.rs |
| O5M, only reading | o5m_input_format.hpp | o5m_input.rs |
| OPL | opl_parser_functions.hpp, opl_output_format.hpp | opl_input.rs, opl_output.rs |
| Debug and ids, only writing | debug_output_format.hpp, ids_output_format.hpp | debug_output.rs, ids_output.rs |

| Compression | Original | Port, crates/osmium-oxide/src/ |
|---|---|---|
| gzip and zlib | zlib 1.3 | gzip.rs for reading, deflate.rs for writing |
| bzip2 | bzip2 1.0.8 | bzip2.rs and bzip2_random.rs for reading, bzip2_output.rs and bzip2_sort.rs for writing |
| LZ4 in PBF files | LZ4 1.9.4 | lz4.rs |

## Memory

- `id_set.rs` keeps a bit for each id. Its parts are small and exist only where there are ids. `IdSets` has the ids of all regions of `extract` together and finds the regions of an id at once.
- `extract` adds objects to the blocks of PBF files right away. For other formats `compact.rs` packs the objects that wait for their output.
- `ReaderOptions` leaves out what a command does not need, such as metadata, tags or members. The sizes that `fileinfo` shows stay the same.
- `Filter` in `reader.rs` answers whether an object is needed. The pool asks it while it reads the blocks of a PBF file and makes only these objects. `extract` finds the nodes in its regions this way. The other formats make all objects.
- `location_index.rs` has the index types of the original by name, in memory or in a file.

## Errors

- An error goes up through `?` as the type `Error` with the message of the original. `main.rs` prints it and chooses the exit code.
- Names, tags and messages are bytes, because a file can contain anything.
- No input should cause a panic, and the fuzzer reports every panic as a finding.

## Files of the original

| Original, libosmium | Port, crates/osmium-oxide/src/ |
|---|---|
| osm/object.hpp, node.hpp, way.hpp, relation.hpp, changeset.hpp, tag.hpp | object.rs |
| osm/location.hpp, box.hpp, timestamp.hpp, types.hpp | location.rs, bounds.rs, timestamp.rs, types.rs |
| osm/crc.hpp, crc_zlib.hpp, metadata_options.hpp | crc.rs, metadata.rs |
| io/header.hpp, error.hpp, input_iterator.hpp, detail/string_util.hpp | header.rs, error.rs, object_reader.rs, string_util.rs |
| index/map/, index/detail/, handler/node_locations_for_ways.hpp | location_index.rs |
| index/id_set.hpp, nwr_array.hpp, relations_map.hpp | id_set.rs, relations_map.rs |
| area/, relations/ | area.rs, multipolygon.rs |
| geom/factory.hpp, wkb.hpp, wkt.hpp | geometry.rs |
| tags/, util/string_matcher.hpp | tags_filter.rs |
| handler/check_order.hpp | check_order.rs |
| util/options.hpp, progress_bar.hpp, verbose_output.hpp | options.rs, progress_bar.rs, verbose_output.rs |
| thread/ | parallel.rs, with its own design |
| | compact.rs, pbf_block.rs, xml.rs and xml_names.rs, only in the port |

| Original, osmium-tool src/ | Port, crates/osmium-rs/src/ |
|---|---|
| main.cpp, commands.cpp, cmd_factory.cpp | main.rs, commands.rs |
| cmd.cpp, io.cpp, util.cpp, id_file.cpp, option_clean.cpp | cmd.rs, util.rs, id_file.rs, option_clean.rs |
| command_*.cpp | command_*.rs, one module each |
| extract/extract*.cpp | extract.rs, with a grid that finds the regions near a node |
| extract/strategy_*.cpp | extract_strategy.rs |
| extract/*_file_parser.cpp, geometry_util.cpp | polygon_file.rs |
| export/ | exporter.rs |
| Boost.Program_options | program_options.rs |
| JSON for Modern C++ | json.rs, json_parser.rs, grisu.rs |

## Checks

| What | Where |
|---|---|
| The tests of osmium-tool | tests/CHECKS.txt lists all, tests/PASSING.txt those that pass, and the driver is crates/osmium-rs/tests/regress |
| Small odd files | crates/osmium-rs/tests/samples.txt, with results from osmium-tool 1.19.1 |
| The same data in every input format | crates/osmium-rs/tests/formats.rs |
| Compressed data | Tests in deflate.rs, bzip2_output.rs and lz4.rs, with values that maint/\*-checksums.py prints |
| Damaged files and real maps | The workflow `Fuzz` builds the original and runs maint/fuzz.py or maint/compare-map.py |
| Speed with larger files | maint/growth.py |
| Archives of a release | The workflow `Binaries` packs them with maint/archive.sh, and maint/try-archive.py runs the program from each |

CI runs the tests on Linux, Windows and macOS, on x86-64 and ARM.
