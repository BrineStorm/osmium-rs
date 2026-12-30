#!/usr/bin/env python3
"""Compares the port with the original on a real map.

    python3 maint/compare-map.py ORIGINAL PORT MAP.osm.pbf

Both programs run with the same arguments. The table has the seconds and the
peak memory in MB of both. The exit code is 1 when any result is different.
"""

import hashlib
import json
import os
import subprocess
import sys
import tempfile
import time

LIMIT = 300


def commands(name, box):
    west, south, east, north = box
    x, y = (east - west) / 4, (north - south) / 4
    middle = f"{west + x:.5f},{south + y:.5f},{east - x:.5f},{north - y:.5f}"
    yield from (["cat", name, "-f", f] for f in ("opl", "osm", "pbf", "osm.gz", "osm.bz2"))
    yield ["cat", name, "-f", "pbf,pbf_compression=lz4"]
    yield ["cat", name, "-f", "pbf,pbf_dense_nodes=false,pbf_compression=none"]
    yield ["fileinfo", "-e", "-j", name]
    yield ["check-refs", "-r", name]
    yield ["tags-count", name]
    yield ["sort", name, "-f", "pbf"]
    yield ["renumber", name, "-f", "pbf"]
    yield ["add-locations-to-ways", name, "-f", "pbf"]
    yield ["tags-filter", name, "w/highway", "r/type=multipolygon", "-f", "opl"]
    yield ["tags-filter", name, "-R", "amenity", "-f", "opl"]
    for strategy in ("simple", "complete_ways", "smart"):
        yield ["extract", name, "-b", middle, "-s", strategy, "-f", "opl"]
    for form in ("geojson", "geojsonseq", "text", "pg"):
        yield ["export", name, "-f", form, "-u", "type_id"]
    yield ["export", name, "-n", "-a", "id,version,timestamp", "-f", "text"]


def run(program, arguments, errors):
    """Returns the result to compare, the seconds and the memory."""
    start = time.monotonic()
    digest = hashlib.sha256()
    size = 0
    errors.seek(0)
    errors.truncate()
    limited = ["timeout", str(LIMIT), "/usr/bin/time", "-f", "%M", "-o", "/dev/fd/3"]
    reader, writer = os.pipe()
    command = ["sh", "-c", f'exec 3>&{writer}; exec "$@"', "sh", *limited, program, *arguments]
    with subprocess.Popen(
        command, stdout=subprocess.PIPE, stderr=errors, pass_fds=[writer]
    ) as child:
        os.close(writer)
        while data := child.stdout.read(1 << 20):
            digest.update(data)
            size += len(data)
    seconds = time.monotonic() - start
    with os.fdopen(reader) as pipe:
        lines = pipe.read().split()
    memory = int(lines[-1]) // 1024 if lines else 0
    errors.seek(0)
    result = (child.returncode, size, digest.hexdigest(), errors.read())
    return result, seconds, memory


def main():
    original, port = map(os.path.abspath, sys.argv[1:3])
    folder, name = os.path.split(os.path.abspath(sys.argv[3]))
    os.chdir(folder)
    info = json.loads(subprocess.check_output([original, "fileinfo", "-e", "-j", name]))
    different = 0
    print("| command | original | port | |\n|---|---|---|---|")
    with tempfile.TemporaryFile() as errors:
        for arguments in commands(name, info["data"]["bbox"]):
            expected, *old = run(original, arguments, errors)
            result, *new = run(port, arguments, errors)
            same = result == expected
            different += not same
            numbers = [f"{seconds:.1f} s, {memory} MB" for seconds, memory in (old, new)]
            text = " ".join(arguments)
            note = "same" if same else "DIFFERENT"
            print(f"| `{text}` | {numbers[0]} | {numbers[1]} | {note} |", flush=True)
            if not same:
                print(expected, result, sep="\n", file=sys.stderr)
    sys.exit(different > 0)


main()
