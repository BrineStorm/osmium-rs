# osmium-oxide

Reads, writes and processes OpenStreetMap files. It is a port of [libosmium](https://github.com/osmcode/libosmium) 2.23.1 to Rust.

The crate has no dependencies and forbids `unsafe` code.

It reads PBF, XML, OPL and O5M and writes PBF, XML and OPL. Files can be compressed with gzip or bzip2, and PBF files with zlib or LZ4. Several threads read PBF and bzip2 files, and pack them when writing.

The command line program is in the crate `osmium-rs`.

## Example

This copies all ways with the tag `highway` to a new file. The formats come from the names of the files.

```rust,no_run
use osmium_oxide::Result;
use osmium_oxide::file::File;
use osmium_oxide::object::Entity;
use osmium_oxide::object_reader::ObjectReader;
use osmium_oxide::types::EntityBits;
use osmium_oxide::writer::{Writer, WriterOptions};

fn main() -> Result<()> {
    let input = File::new(b"map.osm.pbf", b"");
    let output = File::new(b"roads.osm.bz2", b"");
    let mut reader = ObjectReader::new(&input, EntityBits::WAY, false)?;
    let header = reader.header()?;
    let mut writer = Writer::new(&output, header, WriterOptions::default())?;
    while let Some(way) = reader.take_next()? {
        if way.tags.get(b"highway").is_some() {
            writer.write_entity(Entity::Object(way))?;
        }
    }
    writer.close()?;
    reader.close()
}
```

`Reader` returns whole blocks of objects, which is faster. Names and tags are bytes, since files can contain text that is not valid UTF-8.

The version 0.1 follows the needs of the program, and the API can change in 0.2.

## License

libosmium was ported to Rust in 2026. The library is under BSL-1.0, like libosmium. Its compression code is under the licenses of zlib, bzip2 and LZ4, which are at the start of these modules.
