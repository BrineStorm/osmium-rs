# osmium-rs

The program `osmium-rs` converts, filters, sorts and compares OpenStreetMap files and cuts regions out of them. It is a port of [osmium-tool](https://osmcode.org/osmium-tool/) 1.19.1 to Rust with the same commands, options, messages and exit codes. It needs no C or C++ libraries.

```sh
cargo install osmium-rs
```

This needs Rust 1.88 or newer. The [releases](https://github.com/BrineStorm/osmium-rs/releases) have the program for Windows, Linux and macOS. A copy or link of it named `osmium` replaces osmium-tool in existing scripts.

```sh
# Keep only the roads
osmium-rs tags-filter map.osm.pbf w/highway -o roads.osm.pbf

# Cut out a rectangle
osmium-rs extract -b 6.05,49.55,6.20,49.65 map.osm.pbf -o city.osm.pbf
```

`osmium-rs help` lists all commands. The [project page](https://github.com/BrineStorm/osmium-rs) has more examples and measurements.

The library for reading and writing the files is the crate `osmium-oxide`.

## License

osmium-tool was ported to Rust in 2026. The program is under GPL-3.0-or-later, like osmium-tool. Parts of it are under BSL-1.0 and MIT, which the start of these modules says.
