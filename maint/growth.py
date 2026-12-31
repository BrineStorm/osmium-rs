#!/usr/bin/env python3
"""Finds commands whose time grows faster than their input.

    python maint/growth.py target/release/osmium-rs [objects]

Runs the commands with N, 2N and 4N objects in different orders. N is 20000
if it is not given. SLOW marks a command that needs more than 7 times as long
for 4 times as many objects, or more than 40 seconds. FAIL marks an error.
"""

import bz2
import gzip
import os
import struct
import subprocess
import sys
import tempfile
import time

LIMIT = 40
# These may end with 1. check-refs and getid do so when objects are missing.
SEARCHES = ("check-refs", "getid", "getparents")


def orders(count):
    ids = list(range(1, count + 1))
    yield "sorted", ids
    yield "last first", ids[1:] + ids[:1]
    yield "first last", ids[-1:] + ids[:-1]
    yield "reverse", ids[::-1]
    yield "halves", ids[count // 2 :] + ids[: count // 2]
    yield "mixed", [i * 7919 % count + 1 for i in range(count)] if count % 7919 else ids
    yield "same id", [1] * count


def node(id, version):
    return f"n{id} v{version} dV c1 t2020-01-01T00:00:00Z i1 ua Ta=b x1 y{id % 80}\n"


def objects(ids, is_same):
    lines = [node(id, at + 1 if is_same else 1) for at, id in enumerate(ids)]
    for id in ids[: len(ids) // 4]:
        lines.append(f"w{id} v1 dV c1 t2020-01-01T00:00:00Z i1 ua Thighway=a Nn{id},n{id + 1},n1\n")
    for id in ids[: len(ids) // 4]:
        lines.append(f"r{id} v1 dV c1 t2020-01-01T00:00:00Z i1 ua Tb=c Mw{id}@,n{id}@x,r{id + 1}@\n")
    return "".join(lines)


def commands(is_sorted):
    out = ["-f", "opl", "-O", "-o", os.devnull]
    yield ["sort", "in.opl", *out]
    yield ["sort", "-s", "multipass", "in.opl", *out]
    yield ["merge-changes", "in.opl", *out]
    yield ["apply-changes", "in.opl", "in.opl", *out]
    yield ["cat", "in.opl", "-f", "pbf", "-O", "-o", os.devnull]
    yield ["cat", "in.opl", "-f", "osm", "-O", "-o", os.devnull]
    yield ["fileinfo", "-e", "in.opl"]
    yield ["tags-count", "in.opl"]
    if is_sorted:
        yield ["renumber", "in.opl", *out]
        yield ["check-refs", "-r", "in.opl"]
        yield ["merge", "in.opl", "in.opl", *out]
        yield ["derive-changes", "in.opl", "in.opl", "-f", "osc", "-O", "-o", os.devnull]
        yield ["getid", "-r", "in.opl", "n1", "w5", "r1", *out]
        yield ["getparents", "in.opl", "n1", *out]
        yield ["tags-filter", "in.opl", "w/highway", "r/b", *out]
        yield ["add-locations-to-ways", "in.opl", *out]
        yield ["extract", "-b", "0,0,2,40", "-s", "smart", "in.opl", *out]
        yield ["export", "in.opl", "-f", "geojsonseq", "-O", "-o", os.devnull]


def field(number, data):
    return bytes([number << 3 | 2, len(data)]) + data


def blob(kind, data):
    data = field(1, data)
    header = field(1, kind) + bytes([3 << 3, len(data)])
    return struct.pack(">I", len(header)) + header + data


def parts(count):
    """Files with one long token and with very many tiny parts."""
    yield "long comment", "in.osm", b'<osm version="0.6"><!--' + b"x" * (count * 1600) + b"--></osm>"
    line = b"n1 v1 dV c1 t i1 ua T x1 y1\n"
    yield "tiny members", "in.opl.gz", gzip.compress(line, mtime=0) * count
    yield "empty members", "in.opl.gz", gzip.compress(b"", mtime=0) * count + gzip.compress(line)
    yield "tiny streams", "in.opl.bz2", bz2.compress(line) * count
    head = blob(b"OSMHeader", field(4, b"OsmSchema-V0.6"))
    # A block with an empty list of strings and nothing else.
    yield "tiny blocks", "in.osm.pbf", head + blob(b"OSMData", field(1, field(1, b""))) * (count * 4)
    yield "tiny tags", "in.osm", b'<osm version="0.6">' + b"<x/>" * (count * 50) + b"</osm>"


def measure(program, command, folder):
    """The seconds, or None at the time limit, and whether the program failed."""
    start = time.perf_counter()
    try:
        done = subprocess.run(
            [program, *command], cwd=folder, timeout=LIMIT,
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )
    except subprocess.TimeoutExpired:
        return None, False
    is_failed = done.returncode > (command[0] in SEARCHES) or done.returncode < 0
    return time.perf_counter() - start, is_failed


def main():
    if len(sys.argv) < 2 or sys.argv[1].startswith("-"):
        sys.exit(__doc__)
    program = os.path.abspath(sys.argv[1])
    count = int(sys.argv[2]) if len(sys.argv) > 2 else 20000
    is_slow = False
    times = {}
    failed = set()
    with tempfile.TemporaryDirectory(dir=os.path.dirname(program)) as folder:
        for size in (count, 2 * count, 4 * count):
            for order, ids in orders(size):
                with open(os.path.join(folder, "in.opl"), "w", newline="\n") as file:
                    file.write(objects(ids, order == "same id"))
                for command in commands(order == "sorted"):
                    name = order, " ".join(command).split(" -O")[0]
                    if None not in times.setdefault(name, []):
                        seconds, is_failed = measure(program, command, folder)
                        times[name].append(seconds)
                        if is_failed:
                            failed.add(name)
        for size in (count, 2 * count, 4 * count):
            for label, name, data in parts(size):
                with open(os.path.join(folder, name), "wb") as file:
                    file.write(data)
                seconds, is_failed = measure(program, ["cat", name, "-f", "opl"], folder)
                name = label, "cat " + name
                times.setdefault(name, []).append(seconds)
                if is_failed:
                    failed.add(name)
    for (order, command), values in times.items():
        is_failed = (order, command) in failed
        is_bad = None in values or (values[-1] > 0.3 and values[-1] > 7 * values[0])
        is_slow |= is_bad or is_failed
        text = " ".join("  long" if v is None else f"{v:6.2f}" for v in values)
        state = "FAIL" if is_failed else "SLOW" if is_bad else "ok  "
        print(f"{state} {text}  {order}: {command}")
    return is_slow


if __name__ == "__main__":
    sys.exit(main())
