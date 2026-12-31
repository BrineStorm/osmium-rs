# Status

A port of osmium-tool 1.19.1 and libosmium 2.23.1 to Rust. The test suite of the original decides what is correct.

All commands and formats are ported, and 374 of 374 checks pass. [ARCHITECTURE.md](ARCHITECTURE.md) describes the crates and their modules.

## Tests

`sh maint/fetch-upstream.sh` downloads the originals, then `cargo test` runs the 374 checks of osmium-tool and prints how many pass. `tests/PASSING.txt` lists the checks that pass. The variables that select checks are described in `crates/osmium-rs/tests/regress/mod.rs`. `crates/osmium-rs/tests/samples.txt` has small odd files with the results of the original.

`python maint/growth.py target/release/osmium-rs` finds commands that get slow with larger or oddly ordered files.

`tests/CHECKS.txt` is the list of checks from ctest, printed by `sh maint/list-checks.sh`. Its entry `unit_tests` is a C++ program, and most of its test cases are ported as Rust unit tests.

## Differences from the original

- Errors in gzip files name the file descriptor 3, or 0 for stdin. The original can have a higher number when a command opens several files.
- Damaged O5M files can give another error text.
- The thread pool has up to 8 threads by default. In the original it has two fewer than there are processors. `OSMIUM_POOL_THREADS` sets a number up to 32 in both, and a negative one leaves that many processors unused.
- The variables `OSMIUM_MAX_*_QUEUE_SIZE`, `OSMIUM_USE_POOL_THREADS_FOR_PBF_PARSING` and `OSMIUM_CLEAN_PAGE_CACHE_AFTER_READ` have no effect.
- The memory for indexes that `-v` shows is the number of the original. `check-refs` needs less.
- The XML parser skips a document type. Default values for attributes in it have no effect, and errors in it are not reported. The text or place of an error can be another one when the file ends inside of a document type or in the middle of a character.
- The index type `flex_mem` takes the first location when unsorted input has a node several times.
- The buffer sizes in `fileinfo` include only the first discussion of a changeset.
- Strings in PBF files end at a zero byte.
- An error in the text of an object, such as invalid UTF-8, is reported with the next block of objects or at the end of the file. When reading fails as well, the port can report the other of the two errors.
- After an error in `extract`, the unfinished PBF files can contain other objects. When the input is damaged and the output cannot be written, the port can report the other of the two errors.
- When compressed output cannot be written, the error is `Write failed`, as for other files.
- On Linux a closed stdin is an empty file and output to a closed stdout is lost without an error. The original reports `Bad file descriptor`.
- Before an index file grows by more than 1 GiB on Unix, the port asks the program `df` for the free space. Without `df` the file grows until the disk is full.
- Index files are read and written without `mmap`. The type `sparse_file_array` keeps its data in memory and writes the file at the end. File types without a file name stay in memory too.
- `extract` needs little memory for negative node ids. In the original [one such node can fill the memory](https://github.com/osmcode/osmium-tool/issues/258).
- `apply-changes` compares the types and the ids of objects, like the [newer code](https://github.com/osmcode/osmium-tool/commit/f8ba3b3dd6) of the original. Version 1.19.1 compares the ids and can lose objects, see [issue 318](https://github.com/osmcode/osmium-tool/issues/318).
- A user name in XML can have 65535 bytes, see [libosmium issue 410](https://github.com/osmcode/libosmium/issues/410). Longer user names in XML are cut without an error, as in the original.
- JSON nested deeper than 500 levels is an error.
- The help texts name the program `osmium-rs`. When it is started under the name `osmium`, they are the same as in the original.

## More options

The help shows these options only under the name `osmium-rs`. They need their full names.

- `extract --max-extracts N` allows more than 500 extracts in a config file, up to 65535. With more than 500 of them the output files are opened again for every write, so the limit of open files does not matter. The names of the output files must be different then. The memory grows with the number of extracts.
- `apply-changes --copy-blocks` copies the blocks of a PBF file in which no object changes. The objects in the output are the same as without the option, but the blocks can have other sizes. Copied blocks keep their compression and are not checked completely, so errors in them are not reported and the exit code can be 0. Blocks are decoded as usual when they use LZ4, are not sorted, or have negative ids, several versions of an object, visible flags or locations in ways.

## Output files

With `--overwrite` a command ends with an error when its output file is also an OSM file or a change file that it reads. The same applies to the index files of `query-locations-index` and `create-locations-index --update`. On Windows hard links are not recognized. Files with ids, expressions, polygons and settings are read first and can be written over.

## Next

Speed and memory on larger maps.
