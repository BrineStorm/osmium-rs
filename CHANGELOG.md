# Changelog

## 0.1.2

- The program is now called `osmium-rs`, and as a copy or link named `osmium` it replaces osmium-tool in scripts
- `apply-changes --copy-blocks` copies PBF blocks without changes as they are, which is faster when the changes are in few blocks
- `extract --max-extracts` cuts out up to 65535 regions in one run, while the default limit stays at 500
- With `--overwrite` a command refuses to write over the OSM file that it reads

## 0.1.1

- The program and the library build with Rust 1.88 and newer

## 0.1.0

A port of osmium-tool 1.19.1 and libosmium 2.23.1 to Rust.

- All commands of osmium-tool with the same options, messages and exit codes
- Reads PBF, XML, OPL and O5M, and writes PBF, XML and OPL
- `extract` skips the objects of PBF files that no region needs, and cuts out many regions in one run
- `export` writes GeoJSON, GeoJSON sequences, text and data for PostgreSQL
- gzip, bzip2 and LZ4 work without C libraries
- Reads and writes PBF and bzip2 with up to 8 threads, and `OSMIUM_POOL_THREADS` changes the number
- The library `osmium-oxide` reads, writes and processes OpenStreetMap data in Rust
