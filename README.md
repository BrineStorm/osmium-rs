<div align="center">

# osmium-rs

**osmium-tool for OpenStreetMap files, ported to pure Rust**

[![CI](https://github.com/BrineStorm/osmium-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/BrineStorm/osmium-rs/actions/workflows/ci.yml) [![osmium-tool 1.19.1](https://img.shields.io/badge/osmium--tool-1.19.1-informational)](https://github.com/osmcode/osmium-tool/releases/tag/v1.19.1) [![Rust 1.88+](https://img.shields.io/badge/rust-1.88%2B-orange?logo=rust)](https://www.rust-lang.org/) [![License](https://img.shields.io/badge/license-GPL--3.0--or--later-blue)](LICENSE.txt)

All commands of osmium-tool · 374 of 374 checks of its test suite pass · No C or C++ libraries

[Architecture](docs/ARCHITECTURE.md) · [Performance](docs/PERFORMANCE.md) · [Status](docs/STATUS.md) · [Changelog](CHANGELOG.md) · [AI disclosure](AI-disclosure.md)

</div>

osmium-rs is a command line program that converts, filters, sorts and compares OpenStreetMap files and cuts regions out of them. It is a port of [osmium-tool](https://osmcode.org/osmium-tool/) 1.19.1 to Rust with the same commands, options, messages and exit codes.

## Install

The [releases](https://github.com/BrineStorm/osmium-rs/releases) have the program for Windows, Linux and macOS. The archives have signed provenance, and `gh attestation verify FILE --repo BrineStorm/osmium-rs` checks it.

With Rust 1.88 or newer, Cargo builds and installs it.

```sh
cargo install osmium-rs
```

The program is called `osmium-rs` and can be installed next to osmium-tool. A copy or link of it named `osmium` replaces osmium-tool in existing scripts.

## Examples

```sh
# Convert PBF to XML with bzip2
osmium-rs cat map.osm.pbf -o map.osm.bz2

# Keep only the roads
osmium-rs tags-filter map.osm.pbf w/highway -o roads.osm.pbf

# Cut out a rectangle
osmium-rs extract -b 6.05,49.55,6.20,49.65 map.osm.pbf -o city.osm.pbf

# Export to GeoJSON
osmium-rs export city.osm.pbf -o city.geojson

# Update a map with a change file
osmium-rs apply-changes map.osm.pbf changes.osc.gz -o new.osm.pbf
```

`osmium-rs help` lists all commands, and `osmium-rs COMMAND --help` shows the options of one. The [manual](https://osmcode.org/osmium-tool/manual.html) of osmium-tool explains them. Options that only the port has are under `MORE OPTIONS`.

## Formats

| Format | Read | Write |
|---|---|---|
| PBF, also with LZ4 | yes | yes |
| XML and OPL, also with gzip and bzip2 | yes | yes |
| O5M | yes | no |
| GeoJSON, GeoJSON sequences, text and PostgreSQL | no | with `export` |

## Speed

Time and peak memory on a map of Luxembourg, measured on a laptop with 22 threads.

| Command | osmium-tool | osmium-rs |
|---|--:|--:|
| `cat` from PBF to XML with bzip2 | 47.3 s, 107 MB | 10.4 s, 116 MB |
| `extract -s simple` of a city | 1.17 s, 2030 MB | 0.23 s, 79 MB |
| `check-refs -r` | 1.12 s, 1959 MB | 0.35 s, 112 MB |
| `tags-filter w/highway` | 1.44 s, 2037 MB | 0.65 s, 132 MB |
| `cat` from PBF to PBF | 0.73 s, 105 MB | 0.64 s, 73 MB |
| `renumber` | 1.44 s, 186 MB | 1.42 s, 108 MB |

The default strategy of `extract` peaks at 80 MB, and `getid` at 73 MB. osmium-tool needs 3.7 and 3.8 GB for them.

[PERFORMANCE.md](docs/PERFORMANCE.md) lists more commands and describes how they were measured.

## How the port is checked

- `sh maint/fetch-upstream.sh` downloads osmium-tool, and `cargo test` runs the 374 checks of its test suite.
- More than 1300 runs on small odd files give the results of osmium-tool.
- A fuzzer compares both programs on damaged and valid files.
- A script compares their output on the map of a whole country.

[STATUS.md](docs/STATUS.md) lists the known differences.

## Crates

- `osmium-rs` is the program, ported from osmium-tool.
- [`osmium-oxide`](crates/osmium-oxide/README.md) is the library, ported from libosmium.

Neither crate has external dependencies or `unsafe` code.

## Authors

The port is made by [BrineStorm](https://github.com/BrineStorm). [osmium-tool](https://github.com/osmcode/osmium-tool) and [libosmium](https://github.com/osmcode/libosmium) are the work of Jochen Topf and other contributors.

## License

osmium-tool and libosmium were ported to Rust in 2026. The program is under GPL-3.0-or-later, like osmium-tool. The library is under BSL-1.0, like libosmium, and its compression code is under the licenses of zlib, bzip2 and LZ4.
