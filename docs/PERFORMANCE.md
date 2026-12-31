# Performance

osmium-rs compared with osmium-tool 1.19.1 on a map of Luxembourg from Geofabrik. The map is a PBF file of 48 MB with 4.3 million nodes, 616,000 ways and 7,300 relations. The output of both programs was the same in every row.

- **At least 24% less time with all threads:** `extract`, `getid`, `getparents`, `check-refs`, `tags-filter`, `sort`, `export`, writing OPL and XML, PBF with LZ4, reading and writing bzip2.
- **11 to 12% less time:** `cat` from PBF to PBF, gzip input, `add-locations-to-ways` and `apply-changes`.
- **About the same time:** `fileinfo -e`, `tags-count` and `renumber`.
- **Memory of `extract` and `getid`:** 73 to 100 MB, while the original needs 2.0 to 3.9 GB.
- **Other memory:** lower in most rows. `sort` needs a little more, and so does writing bzip2, which works on several blocks at once.

## All threads

| Command | Original | Port | Memory, original | Memory, port |
|---|--:|--:|--:|--:|
| `fileinfo -e map.osm.pbf` | 0.16 s | 0.17 s | 71 MB | 30 MB |
| `cat map.osm.pbf -f pbf` | 0.73 s | 0.64 s | 105 MB | 73 MB |
| `cat map.osm.pbf -f pbf,pbf_compression=lz4` | 0.57 s | 0.43 s | 105 MB | 71 MB |
| `cat map.osm.pbf -f opl` | 1.23 s | 0.81 s | 89 MB | 56 MB |
| `cat map.osm.pbf -f osm` | 1.27 s | 0.78 s | 90 MB | 57 MB |
| `cat map.osm.gz -f pbf` | 6.35 s | 5.61 s | 74 MB | 32 MB |
| `cat map.osm.pbf -f osm.bz2` | 47.25 s | 10.38 s | 107 MB | 116 MB |
| `cat map.osm.bz2 -f pbf` | 9.06 s | 5.65 s | 54 MB | 49 MB |
| `tags-count map.osm.pbf` | 0.19 s | 0.19 s | 89 MB | 38 MB |
| `tags-filter map.osm.pbf w/highway -f pbf` | 1.44 s | 0.65 s | 2037 MB | 132 MB |
| `check-refs -r map.osm.pbf` | 1.12 s | 0.35 s | 1959 MB | 112 MB |
| `sort map.osm.pbf -f pbf` | 1.32 s | 0.98 s | 556 MB | 579 MB |
| `renumber map.osm.pbf -f pbf` | 1.44 s | 1.42 s | 186 MB | 108 MB |
| `add-locations-to-ways map.osm.pbf -f pbf` | 1.40 s | 1.24 s | 256 MB | 197 MB |
| `apply-changes map.osm.pbf changes.osc.gz -f pbf` | 1.02 s | 0.90 s | 176 MB | 158 MB |
| `extract -b 6.05,49.55,6.20,49.65 -s simple map.osm.pbf -f pbf` | 1.17 s | 0.23 s | 2030 MB | 79 MB |
| `extract -b 6.05,49.55,6.20,49.65 -s complete_ways map.osm.pbf -f pbf` | 3.31 s * | 0.34 s | 3742 MB * | 80 MB |
| `extract -b 6.05,49.55,6.20,49.65 -s smart map.osm.pbf -f pbf` | 3.84 s * | 0.46 s | 3939 MB * | 84 MB |
| `getid map.osm.pbf -i ids.txt -f pbf` | 3.27 s * | 0.28 s | 3824 MB * | 73 MB |
| `getid -r map.osm.pbf -i ids.txt -f pbf` | 3.57 s * | 0.56 s | 3897 MB * | 100 MB |
| `getparents map.osm.pbf -i ids.txt -f pbf` | 0.91 s | 0.23 s | 1981 MB | 71 MB |
| `export map.osm.pbf -f geojsonseq` | 6.51 s | 4.21 s | 223 MB | 179 MB |

\* The machine had 4 GB of memory, so the original also used swap in these rows, and its time includes the swapping. Its memory here is resident memory plus swap, from two separate runs.

## One processor

Both programs run on one logical processor. The two commands for bzip2 and the four rows with swap are left out.

| Command | Original | Port | Memory, original | Memory, port |
|---|--:|--:|--:|--:|
| `fileinfo -e map.osm.pbf` | 0.88 s | 0.72 s | 73 MB | 14 MB |
| `cat map.osm.pbf -f pbf` | 3.47 s | 2.99 s | 113 MB | 36 MB |
| `cat map.osm.pbf -f pbf,pbf_compression=lz4` | 1.51 s | 1.17 s | 103 MB | 35 MB |
| `cat map.osm.pbf -f opl` | 2.40 s | 1.38 s | 99 MB | 30 MB |
| `cat map.osm.pbf -f osm` | 2.79 s | 1.28 s | 103 MB | 30 MB |
| `cat map.osm.gz -f pbf` | 9.57 s | 7.58 s | 72 MB | 22 MB |
| `tags-count map.osm.pbf` | 0.80 s | 0.62 s | 93 MB | 16 MB |
| `tags-filter map.osm.pbf w/highway -f pbf` | 3.47 s | 1.97 s | 2057 MB | 97 MB |
| `check-refs -r map.osm.pbf` | 1.80 s | 0.83 s | 1960 MB | 83 MB |
| `sort map.osm.pbf -f pbf` | 3.92 s | 3.16 s | 563 MB | 568 MB |
| `renumber map.osm.pbf -f pbf` | 4.16 s | 3.79 s | 193 MB | 45 MB |
| `add-locations-to-ways map.osm.pbf -f pbf` | 3.78 s | 3.65 s | 257 MB | 118 MB |
| `apply-changes map.osm.pbf changes.osc.gz -f pbf` | 3.44 s | 3.01 s | 197 MB | 97 MB |
| `extract -b 6.05,49.55,6.20,49.65 -s simple map.osm.pbf -f pbf` | 2.53 s | 1.07 s | 2052 MB | 43 MB |
| `getparents map.osm.pbf -i ids.txt -f pbf` | 1.73 s | 0.62 s | 1985 MB | 38 MB |
| `export map.osm.pbf -f geojsonseq` | 7.19 s | 5.37 s | 224 MB | 109 MB |

## Regions of Estonia

The map is `estonia-260101.osm.pbf` from Geofabrik, 118 MB. The files of both programs were the same.

| Task | Original | Port | Memory, original | Memory, port |
|---|--:|--:|--:|--:|
| Tartu, `extract -b 26.3,58.2,27.0,58.55 -s smart -S types=restriction` | 3.81 s * | 0.77 s | 3659 MB * | 78 MB |
| 25 regions, one run for each | 42.2 s | 13.3 s | 3391 MB | 76 MB |

\* With swap, as above.

The regions are cells of a grid of 10 by 10 over the country, cut out with the default strategy. `extract --config` cuts out many of them in one run. This was measured only for the port, since the machine has 4 GB of memory.

| Regions in one run of the port | Time | Memory |
|--:|--:|--:|
| 1 | 0.52 s | 59 MB |
| 8 | 0.79 s | 94 MB |
| 25 | 1.16 s | 127 MB |
| 100 | 3.82 s | 329 MB |

## Copied blocks

`apply-changes --copy-blocks` compared with the usual run of the port, on the map of Luxembourg. The result had the same objects. This was measured on Windows 11, with real files on the disk and medians of five runs.

| Changes | Time with `--copy-blocks` |
|---|---|
| 200 objects all over the map | about half |
| 7,000 new objects at the end of the nodes, ways and relations | a quarter or less |
| 20,000 objects all over the map | about the same |

## How it was measured

- Intel Core Ultra 7 155H with 22 threads, a laptop on mains power, Ubuntu 24.04 in WSL 2.
- The original was built with GCC 13.3 and `-O3 -DNDEBUG`, with the zlib, bzip2, Expat and LZ4 libraries of Ubuntu, Boost 1.83 and nlohmann/json 3.11.3. The port was built with Rust 1.100 and `cargo build --release`.
- The numbers are medians of five runs with all threads and of three runs on one processor. Writing bzip2 has three runs. The two programs take turns.
- Under "All threads" each program uses its default number of threads, see [STATUS.md](STATUS.md).
- The files are in memory and the output is thrown away, so the speed of the disk has no influence. Only the copied blocks were measured on a disk.
- Memory is the peak of the resident memory, except in the rows with a star.
- `changes.osc.gz` has a new version of every hundredth object, and a tenth of them are deleted.
- `ids.txt` has the ID of every thousandth object. `extract` cuts out the city of Luxembourg.

The first two tables come from `maint/performance.py`:

```sh
python3 maint/performance.py ORIGINAL PORT MAP.osm.pbf --runs 5
python3 maint/performance.py ORIGINAL PORT MAP.osm.pbf --runs 3 --core 4
```

Both programs must be built first, see `.github/workflows/fuzz.yml`.
