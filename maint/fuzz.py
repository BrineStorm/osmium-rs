#!/usr/bin/env python3
"""Compares the port with the original on damaged and valid files.

    python3 maint/fuzz.py ORIGINAL PORT --minutes 10

Both programs run with the same arguments. The exit code must be the same and,
when the command succeeds, the output too. A panic of the port is always a
finding. Different error texts and different output before an error are counted
apart, because the original reads with several threads. Findings go into
target/fuzz with their input files.
"""

import argparse
import bz2
import collections
import concurrent.futures
import gzip
import json
import os
import pathlib
import random
import re
import shutil
import subprocess
import sys
import time
import zlib

import odd_pbf

ROOT = pathlib.Path(__file__).resolve().parent.parent
OUTPUT = ROOT / "target" / "fuzz"
TESTS = ROOT / "upstream" / "osmium-tool" / "test"
O5M = ROOT / "upstream" / "libosmium" / "test" / "t" / "io"
TIMEOUT = 10
MEMORY = 4 << 30
MAX_SEED = 200_000
# Every worker keeps only this many findings of the same kind.
KEEP = 3

# The text of the smallest number is not compared.
SMALLEST = b"-9223372036854775808"

OUTPUTS = [
    "opl",
    "osm",
    "osh",
    "osc",
    "debug",
    "ids",
    "pbf",
    "pbf,pbf_compression=none",
    "pbf,pbf_compression=lz4",
    "pbf,pbf_dense_nodes=false",
    "opl,add_metadata=false",
    "opl,locations_on_ways=true",
    "osm.gz",
    "opl.bz2",
    "osh.pbf",
    "pbf,pbf_compression_level=1",
    "pbf,pbf_compression_level=9",
    "pbf,locations_on_ways=true",
    "pbf,add_metadata=version+timestamp",
    "opl,add_metadata=uid+user",
]
# The name of the output file, for a part of the runs.
WRITTEN = "written.data"
BLOCKS = "blocks.pbf"

# Several regions for one run of extract. The first two are the same, the others
# overlap, have a hole or contain nothing.
EXTRACTS = "extracts.json"
HOLE = [[[0, 0], [8, 0], [8, 8], [0, 8], [0, 0]], [[1, 1], [1, 3], [3, 3], [3, 1], [1, 1]]]
REGIONS = {
    "region1.opl": {"bbox": [0, 0, 1.5, 10]},
    "region2.pbf": {"bbox": [0, 0, 1.5, 10]},
    "region3.opl": {"bbox": [1, 0, 20, 20]},
    "region4.pbf": {"polygon": HOLE},
    "region5.opl": {"bbox": [-170.2, -80.2, -170.1, -80.1]},
}

# IN is the first file and IN2 the second one.
COMMANDS = [
    ["cat", "IN", "-f", "OUT"],
    ["cat", "IN", "-f", "OUT"],
    ["cat", "IN", "IN2", "-f", "OUT"],
    ["cat", "IN", "-t", "way", "-f", "opl"],
    ["cat", "IN", "-c", "user", "-c", "timestamp", "-f", "OUT"],
    ["show", "IN", "--no-pager"],
    ["show", "IN", "--no-pager", "-f", "opl"],
    ["fileinfo", "-e", "IN", "-g", "data.crc32"],
    ["fileinfo", "-e", "IN", "-g", "data.count.nodes"],
    ["fileinfo", "-e", "-j", "IN"],
    ["fileinfo", "-e", "-t", "relation", "IN"],
    ["fileinfo", "-e", "-t", "way", "IN"],
    ["cat", "IN", "IN", "-f", "opl.bz2"],
    ["sort", "IN", "-f", "OUT"],
    ["sort", "-s", "multipass", "IN", "IN2", "-f", "opl"],
    ["renumber", "IN", "-f", "OUT"],
    ["check-refs", "-r", "-i", "IN"],
    ["getid", "IN", "n1", "w1", "r1", "n10", "w20", "r30", "-r", "-f", "OUT"],
    ["getid", "IN", "-I", "IDS", "-f", "opl"],
    ["getparents", "IN", "n1", "n10", "w20", "r30", "-s", "-f", "opl"],
    ["removeid", "IN", "n1", "w1", "r1", "n10", "-f", "OUT"],
    ["tags-count", "IN", "-t", "way"],
    ["tags-count", "IN", "-s", "name-asc"],
    ["tags-filter", "IN", "w/highway", "n/amenity=*a*", "r/type", "-f", "OUT"],
    ["tags-filter", "-R", "-i", "IN", "highway", "name", "-f", "opl"],
    ["tags-filter", "-R", "IN", "highway", "a/building", "r/type", "-f", "opl"],
    ["add-locations-to-ways", "IN", "-f", "OUT"],
    ["add-locations-to-ways", "--keep-member-nodes", "IN", "-f", "opl"],
    ["add-locations-to-ways", "-n", "--ignore-missing-nodes", "IN", "-f", "opl"],
    ["time-filter", "IN", "2015-01-01T01:00:00Z", "-f", "opl"],
    ["time-filter", "IN", "2015-01-01T01:00:00Z", "2016-01-01T00:00:00Z", "-f", "OUT"],
    ["changeset-filter", "IN", "--with-discussion", "-f", "opl"],
    ["changeset-filter", "IN", "--open", "-f", "osm"],
    ["diff", "IN", "IN2"],
    ["diff", "-c", "-s", "IN", "IN2", "-f", "opl"],
    ["derive-changes", "IN", "IN2", "-f", "osc"],
    ["merge", "IN", "IN2", "-f", "OUT"],
    ["merge-changes", "-s", "IN", "IN2", "-f", "osc"],
    ["merge-changes", "IN", "IN2", "-f", "osc"],
    ["apply-changes", "IN", "IN2", "-f", "OUT"],
    ["apply-changes", "-H", "IN", "IN2", "-f", "opl"],
    ["apply-changes", "IN", "IN", "-f", "opl"],
    ["extract", "IN", "-b", "0,0,1.5,10", "-s", "simple", "-f", "OUT"],
    ["extract", "IN", "-b", "0,0,1.5,10", "-f", "OUT"],
    ["extract", "IN", "-b", "0,0,1.5,10", "-s", "smart", "-f", "opl"],
    ["extract", "IN", "-b", "0,0,1.5,10", "-H", "-f", "opl"],
    ["extract", "IN", "-p", "POLYGON", "-f", "opl"],
    ["extract", "IN", "-c", EXTRACTS, "-O"],
    ["extract", "IN", "-c", EXTRACTS, "-O", "-s", "simple"],
    ["extract", "IN", "-c", EXTRACTS, "-O", "-s", "smart"],
    ["extract", "IN", "-c", EXTRACTS, "-O", "-H"],
    ["export", "IN", "-n", "-f", "geojson", "-a", "type,id,version,way_nodes"],
    ["export", "IN", "-u", "type_id", "-f", "geojsonseq", "-e"],
    ["export", "IN", "-f", "pg", "-a", "type,id,timestamp,user"],
    ["export", "IN", "-f", "text", "-E"],
    ["export", "IN", "-f", "text", "-c", "CONFIG"],
]

MESSAGES = (b"Summary:", b"There are", b"Did not find")
WRITE_ERRORS = (b"invalid Unicode codepoint", b"incomplete Unicode codepoint")

FORMATS = ["osm", "osh", "osc", "opl", "pbf", "o5m"]
INTERESTING = [b"\0", b"\xff", b"\x7f", b"\x80", b"\xff\xff\xff\xff\x0f"]
INTERESTING += [b"-", b"0", b"&#0;", b"%", b"\n", b"180.0000001", b"1e9"]
INTERESTING += [b"9223372036854775807", b"-9223372036854775808", b"4294967296"]
NUMBERS = [0, 1, 2, 10, 11, 1 << 31, 1 << 32, (1 << 63) - 1, 1 << 63]


def limit_memory():
    import resource

    resource.setrlimit(resource.RLIMIT_AS, (MEMORY, MEMORY))
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))


class Result:
    def __init__(self, program, arguments, folder):
        written = [WRITTEN] if WRITTEN in arguments else []
        if EXTRACTS in arguments:
            written += REGIONS
        for name in written:
            (folder / name).write_bytes(b"")
        # A run that reads from stdin has the name of the file after the
        # arguments.
        source = os.devnull
        if "-" in arguments:
            *arguments, source = arguments
        options = {"preexec_fn": limit_memory} if os.name == "posix" else {}
        try:
            with open(folder / source, "rb") as stdin:
                done = subprocess.run(
                    [str(program), *arguments],
                    cwd=folder,
                    stdin=stdin,
                    capture_output=True,
                    timeout=TIMEOUT,
                    **options,
                )
            self.code, self.out, self.err = done.returncode, done.stdout, done.stderr
        except subprocess.TimeoutExpired:
            self.code, self.out, self.err = "timeout", b"", b""
        for name in written:
            self.out += (folder / name).read_bytes()

    @property
    def crashed(self):
        return (
            self.code == "timeout"
            or self.code < 0
            or self.code > 2
            or self.err.startswith(b"Out of memory")
        )


def big_file():
    """An OPL file of a few megabytes, which is read and written in several parts."""
    rng = random.Random(1)
    meta = " v1 dV c{} t2020-01-01T00:00:{:02}Z i{} uuser{}"
    lines = []
    for kind, count in (("n", 24_000), ("w", 5_000), ("r", 1_000)):
        for number in range(1, count + 1):
            user = rng.randrange(1, 300)
            line = f"{kind}{number}" + meta.format(number, number % 60, user, user)
            line += rng.choice([" T", f" Thighway=x{user},name=Name%20%{number}"])
            nodes = [rng.randrange(1, 24_000) for _ in range(rng.randrange(2, 30))]
            if kind == "n":
                line += f" x{rng.uniform(-180, 180):.7f} y{rng.uniform(-90, 90):.7f}"
            elif kind == "w":
                line += " N" + ",".join(f"n{node}" for node in nodes)
            else:
                line += " M" + ",".join(f"n{node}@role{node % 9}" for node in nodes)
            lines.append(line)
    return ("\n".join(lines) + "\n").encode()


class Seeds:
    """The sample files by their format."""

    def __init__(self, original, folder):
        self.files = {name: [] for name in FORMATS}
        self.polygons, self.configs, self.ids = [], [], []
        for path in sorted(TESTS.rglob("*")):
            if not path.is_file() or path.stat().st_size > MAX_SEED:
                continue
            suffix = path.suffix[1:]
            if suffix in self.files:
                self.files[suffix].append(path.read_bytes())
            elif suffix == "poly" or (suffix == "geojson" and "extract" in path.parts):
                self.polygons.append((suffix, path.read_bytes()))
            elif suffix == "json" and "export" in path.parts:
                self.configs.append(path.read_bytes())
            elif suffix in ("id", "ids"):
                self.ids.append(path.read_bytes())
        self.files["o5m"] = [path.read_bytes() for path in sorted(O5M.glob("*.o5m"))]
        # Mostly PBF without compression. In compressed data the checksum of
        # zlib finds the damage before anything else is tested.
        for number, data in enumerate(self.files["osm"]):
            (folder / "seed.osm").write_bytes(data)
            output = "pbf,pbf_compression=none"
            if number % 3 == 0:
                output += ",pbf_dense_nodes=false"
            if number % 10 == 0:
                output = "pbf,pbf_compression=lz4"
            result = Result(original, ["cat", "seed.osm", "-f", output], folder)
            if result.code == 0:
                self.files["pbf"].append(result.out)
        o5m = max(self.files["o5m"], key=len, default=b"")
        self.big = {"o5m": o5m[:7] + o5m[7:].removesuffix(b"\xfe") * 10_000}
        (folder / "seed.opl").write_bytes(big_file())
        for name in ("osm", "opl", "pbf"):
            output = name + ",pbf_compression=none" * (name == "pbf")
            self.big[name] = Result(original, ["cat", "seed.opl", "-f", output], folder).out
        if min(map(len, self.big.values())) < 1_000_000:
            sys.exit("the big sample files are too small")
        if not all(self.files.values()):
            sys.exit("sample files are missing, run maint/fetch-upstream.sh")


def has_short_end(data):
    """Whether another bzip2 stream begins in the last 5000 bytes."""
    rest = data
    while True:
        stream = bz2.BZ2Decompressor()
        try:
            stream.decompress(rest)
        except (OSError, ValueError):
            return False
        if not stream.eof or not stream.unused_data.startswith(b"BZh"):
            return False
        rest = stream.unused_data
        if len(rest) <= 5000:
            return True


def damage(rng, data, others):
    for _ in range(rng.choice([1, 1, 1, 2, 4, 8])):
        at = rng.randrange(len(data) + 1)
        size = rng.choice([1, 2, 4, 16, 64, 256])
        before, part, after = data[:at], data[at : at + size], data[at + size :]
        kind = rng.randrange(8)
        if kind == 0 and part:
            data = before + bytes([part[0] ^ 1 << rng.randrange(8)]) + data[at + 1 :]
        elif kind == 1 and part:
            data = before + rng.randbytes(1) + data[at + 1 :]
        elif kind == 2:
            data = before + after
        elif kind == 3:
            data = before + part + part + after
        elif kind == 4:
            data = before + rng.choice(INTERESTING) + data[at + rng.randrange(3) :]
        elif kind == 5:
            other = rng.choice(others)
            start = rng.randrange(len(other) + 1)
            data = before + other[start : start + rng.choice([4, 32, 256])] + after
        elif kind == 6:
            # Replaces one of the numbers in the text.
            matches = list(re.finditer(rb"\d+", data))
            if matches:
                match = rng.choice(matches)
                number = str(rng.choice(NUMBERS)).encode()
                data = data[: match.start()] + number + data[match.end() :]
        elif rng.random() < 0.2:
            data = before
    return data


def shuffled(rng, data):
    """Leaves out, doubles or swaps lines, so many text files stay valid."""
    lines = data.split(b"\n")
    for _ in range(rng.choice([1, 2, 4])):
        a, b = rng.randrange(len(lines)), rng.randrange(len(lines))
        kind = rng.randrange(3)
        if kind == 0 and len(lines) > 1:
            lines.pop(a)
        elif kind == 1:
            lines.insert(b, lines[a])
        else:
            lines[a], lines[b] = lines[b], lines[a]
    return b"\n".join(lines)


def change(rng, data, others, is_text):
    kind = rng.random()
    if kind < 0.15:
        return data
    if is_text and kind < 0.6:
        return shuffled(rng, data)
    return damage(rng, data, others)


def make_case(rng, seeds, folder):
    """The command and whether the results of both programs are compared."""
    names = {}
    is_compared = True
    form = rng.choice(FORMATS)
    is_big = rng.random() < 0.02
    for name in ("IN", "IN2"):
        # Some commands expect a change file as the second one.
        chosen = form if name == "IN" else rng.choice([form, form, "osc", "opl"])
        files = seeds.files[chosen]
        if is_big and chosen in seeds.big:
            data = seeds.big[chosen]
            if rng.random() < 0.7:
                data = damage(rng, data, files)
        elif chosen == "pbf" and rng.random() < 0.4:
            data = odd_pbf.Gen(rng, rng.random() < 0.4).file()
        else:
            data = change(rng, rng.choice(files), files, chosen not in ("pbf", "o5m"))
        packed = rng.choice(["", "", "", "", "", ".gz", ".bz2"])
        if packed:
            # The original reads PBF as it is, also with such a name.
            is_plain = chosen == "pbf" and rng.random() < 0.5
            chosen += packed
            if not is_plain:
                data = gzip.compress(data, mtime=0) if packed == ".gz" else bz2.compress(data)
            if rng.random() < 0.3:
                data = damage(rng, data, [data])
                if packed == ".bz2" and not is_plain and has_short_end(data):
                    is_compared = False
        names[name] = f"{name.lower()}.{chosen}"
        (folder / names[name]).write_bytes(data)
    suffix, data = rng.choice(seeds.polygons)
    others = [polygon[1] for polygon in seeds.polygons]
    names["POLYGON"] = f"polygon.{suffix}"
    (folder / names["POLYGON"]).write_bytes(change(rng, data, others, True))
    for name, file, samples in [
        ("CONFIG", "config.json", seeds.configs),
        ("IDS", "ids.txt", seeds.ids),
    ]:
        names[name] = file
        (folder / file).write_bytes(change(rng, rng.choice(samples), samples, True))
    extracts = [{"output": name, **region} for name, region in REGIONS.items()]
    (folder / EXTRACTS).write_text(json.dumps({"extracts": extracts}))
    names["OUT"] = rng.choice(OUTPUTS)
    command = rng.choice(COMMANDS)
    is_written = "-f" in command and command[0] != "show" and rng.random() < 0.2
    # These commands refuse stdin, so there is nothing to compare.
    is_refused = command[0] in ("tags-filter", "getid") and not {"-R", "-I"} & set(command)
    is_refused = is_refused or command.count("IN") > 1 and command[0] == "cat"
    is_piped = "IN2" not in command and not is_refused
    is_piped = is_piped and rng.random() < 0.2
    source = names["IN"]
    if is_piped:
        names["IN"] = "-"
    command = [names.get(argument, argument) for argument in command]
    if is_written:
        command += ["-O", "-o", WRITTEN]
    if is_piped:
        kind = source.split(".", 1)[1]
        if command[0] == "apply-changes":
            command += ["--change-file-format", kind]
        command += ["-F", kind, source]
    return command, is_compared


def text(result):
    """The error text without the numbers of file descriptors."""
    return re.sub(rb"<fd:\d+>", b"<fd>", result.err)


def unpack(data):
    """The content of gzip or bzip2 output. Other output stays as it is."""
    try:
        if data.startswith(b"\x1f\x8b"):
            return gzip.decompress(data)
        if data.startswith(b"BZh"):
            return bz2.decompress(data)
    except (EOFError, OSError, ValueError, zlib.error):
        pass
    return data


def fields(data):
    """The numbers and values of the fields in a protobuf message, up to the first error."""
    at = 0

    def number():
        nonlocal at
        value = shift = 0
        while True:
            byte = data[at]
            at += 1
            value |= (byte & 127) << shift
            shift += 7
            if byte < 128:
                return value

    try:
        while at < len(data):
            key = number()
            if key & 7 == 0:
                yield key >> 3, number()
            elif key & 7 == 2:
                size = number()
                yield key >> 3, data[at:at + size]
                at += size
            else:
                at += {1: 8, 5: 4}[key & 7]
    except (IndexError, KeyError):
        pass


def has_zero_in_string(data):
    """Whether a string in the blocks of a PBF file has a zero byte."""
    at = 0
    while at + 4 <= len(data):
        size = int.from_bytes(data[at:at + 4], "big")
        header = data[at + 4:at + 4 + size]
        at += 4 + size
        length = [v for n, v in fields(header) if n == 3 and isinstance(v, int)]
        if not length:
            break
        blob = data[at:at + length[-1]]
        at += length[-1]
        for kind, block in fields(blob):
            if kind == 3 and isinstance(block, bytes):
                try:
                    block = zlib.decompress(block)
                except zlib.error:
                    continue
            elif kind != 1 or not isinstance(block, bytes):
                continue
            for number, table in fields(block):
                if number == 1 and isinstance(table, bytes):
                    if any(isinstance(v, bytes) and 0 in v for _, v in fields(table)):
                        return True
    return False


def same_output(original, port):
    if original.out == port.out:
        return True
    expected, out = unpack(original.out), unpack(port.out)
    if SMALLEST not in out:
        return False
    parts = [re.escape(part) for part in out.split(SMALLEST)]
    return re.fullmatch(rb"-[^\n]{1,19}".join(parts), expected) is not None


def has_only_same_ids(arguments, command, folder):
    """Whether the port writes all objects of the original and some more that have
    the id of an object of another type."""
    command = list(command)
    output = command.index("-f") + 1
    # Not all strings can be written as OPL.
    for command[output] in ("opl", "ids"):
        # With the history all versions are there, also the ones of deleted objects.
        results = [
            Result(arguments.original, command, folder),
            Result(arguments.port, command, folder),
            Result(arguments.port, [command[0], "-H", *command[1:]], folder),
        ]
        if all(result.code == 0 for result in results):
            break
    else:
        return False
    original, port, history = (result.out for result in results)
    if SMALLEST in history:
        return True
    return adds_only_same_ids(original.splitlines(), port.splitlines(), history.splitlines())


def adds_only_same_ids(original, port, history):
    types = collections.defaultdict(set)
    # The last version of every object. A list of ids has no versions.
    latest = {}
    for line in history:
        name, *version = line.split(b" ", 2)[:2]
        types[name[1:]].add(name[:1])
        latest[name] = version
    has_more = False
    at = 0
    last = (None, False)
    for line in port:
        name, *version = line.split(b" ", 2)[:2]
        is_more = at == len(original) or line != original[at]
        if is_more:
            has_same_id = len(types[name[1:]]) > 1 or name[1:] == b"0"
            if b" dD " in line or not has_same_id or latest.get(name) != version:
                return False
            has_more = True
        else:
            at += 1
        # Only one version of an object is written.
        if name == last[0] and (is_more or last[1]):
            return False
        last = (name, is_more)
    return has_more and at == len(original)


def copies_blocks(port, command, folder):
    """Whether apply-changes gives the same objects when it copies blocks."""
    names = [name for name in command if name.startswith(("in.", "in2."))]
    # The name of the file for stdin is the last argument.
    names.sort(key=lambda name: name.startswith("in2."))
    if command[0] != "apply-changes" or "-H" in command or len(names) != 2:
        return True
    if ".pbf" not in names[0]:
        return True
    outputs = []
    for options in ([], ["--copy-blocks"]):
        apply = ["apply-changes", *names, "-f", "pbf", "-O", "-o", BLOCKS, *options]
        result = Result(port, apply, folder)
        if result.code == 0:
            result = Result(port, ["cat", BLOCKS, "-F", "pbf", "-f", "opl"], folder)
        # Copied blocks are not checked completely.
        if result.code != 0 and not result.crashed and not options:
            return True
        outputs.append((result.code, result.out))
    return outputs[0] == outputs[1]


def failure(original, port):
    """How the port failed, or None."""
    if b"panicked at" in port.err:
        place = re.search(rb"panicked at ([^\n]*?):\d+:\r?\n", port.err)
        return "panic " + (place[1].decode(errors="replace") if place else "")
    if original.err.startswith(b"Out of memory"):
        return None
    if port.crashed and original.code != "timeout":
        return f"port ends with {port.code}"
    return None


def compare(command, original, port):
    """The kind of the finding, or None."""
    if kind := failure(original, port):
        return kind
    if original.crashed:
        return None
    # Errors when writing are not compared for diff.
    if command[0] == "diff" and any(run.err.strip() in WRITE_ERRORS for run in (original, port)):
        return None
    # Strings in PBF files end at a zero byte, see docs/STATUS.md.
    has_pbf = any(".pbf" in argument for argument in command)
    has_error = original.code == 1 and original.err.strip() in WRITE_ERRORS
    if has_pbf and port.code == 0 and has_error:
        return None
    if original.code != port.code:
        return f"exit code {original.code} against {port.code}"
    # The exit code 1 can be a result, for example of diff.
    has_messages = original.err.startswith(MESSAGES)
    if has_messages and original.err != port.err:
        return "messages"
    is_done = original.code == 0 or (original.code == 1 and (has_messages or not original.err))
    if is_done and not same_output(original, port):
        return "output"
    return None


def keep(folder, name, kind, command, original, port):
    target = OUTPUT / "findings" / name
    target.mkdir(parents=True, exist_ok=True)
    for argument in command:
        if (folder / argument).is_file():
            shutil.copy(folder / argument, target)
    text = f"{kind}\nosmium {' '.join(command)}\n"
    text += f"original {original.code}, port {port.code}\n"
    (target / "finding.txt").write_text(text, encoding="utf-8")
    for program, result in (("original", original), ("port", port)):
        (target / f"{program}.out").write_bytes(result.out[:100_000])
        (target / f"{program}.err").write_bytes(result.err[:10_000])


def work(arguments, seeds, number, end):
    seed = arguments.seed + number
    rng = random.Random(seed)
    counts = collections.Counter()
    texts = collections.Counter()
    # The next case writes over the files of the one before.
    folder = OUTPUT / f"work-{number}"
    folder.mkdir(exist_ok=True)
    while time.monotonic() < end:
        command, is_compared = make_case(rng, seeds, folder)
        original = Result(arguments.original, command, folder)
        port = Result(arguments.port, command, folder)
        same_error = is_compared and original.code == port.code != 0
        counts["runs"] += 1
        counts["runs that succeed"] += original.code == 0
        counts["runs that are not compared"] += original.crashed or not is_compared
        if same_error and text(original) != text(port):
            counts["other error text"] += 1
            texts[command[0]] += 1
            if texts[command[0]] <= KEEP:
                name = f"text-{seed}-{counts['runs']}"
                keep(folder, name, "error text", command, original, port)
        elif same_error and not original.crashed and not same_output(original, port):
            counts["other output before an error"] += 1
            texts["output"] += 1
            if texts["output"] <= KEEP:
                name = f"before-{seed}-{counts['runs']}"
                keep(folder, name, "output before an error", command, original, port)
        if is_compared:
            kind = compare(command, original, port)
        else:
            kind = failure(original, port)
        if kind is None and not copies_blocks(arguments.port, command, folder):
            kind = "copied blocks"
        if kind is None:
            continue
        # Strings in PBF files end at a zero byte, see docs/STATUS.md.
        if kind == "output" or kind.startswith("exit code"):
            names = [name for name in command if name.startswith("in") and ".pbf" in name]
            if any(has_zero_in_string(pathlib.Path(folder, name).read_bytes()) for name in names):
                counts["zero bytes in PBF strings"] += 1
                continue
        # The port compares the types of the objects, see docs/STATUS.md.
        if kind == "output" and command[0] == "apply-changes" and "-H" not in command:
            if has_only_same_ids(arguments, command, folder):
                counts["same id in apply-changes"] += 1
                continue
        counts["findings"] += 1
        kind = f"{command[0]}: {kind}"
        counts[kind] += 1
        if counts[kind] <= KEEP:
            keep(folder, f"{seed}-{counts['runs']}", kind, command, original, port)
    return counts


def main():
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawTextHelpFormatter
    )
    parser.add_argument("original", type=pathlib.Path)
    parser.add_argument("port", type=pathlib.Path)
    parser.add_argument("--minutes", type=float, default=1)
    parser.add_argument("--jobs", type=int, default=os.cpu_count())
    parser.add_argument("--seed", type=int, default=random.randrange(1 << 32))
    arguments = parser.parse_args()
    arguments.original = arguments.original.resolve()
    arguments.port = arguments.port.resolve()
    folder = OUTPUT / "seeds"
    folder.mkdir(parents=True, exist_ok=True)
    seeds = Seeds(arguments.original, folder)
    print(f"seed {arguments.seed}", flush=True)
    end = time.monotonic() + arguments.minutes * 60
    total = collections.Counter()
    # The threads only wait for the programs.
    with concurrent.futures.ThreadPoolExecutor(arguments.jobs) as pool:
        jobs = [
            pool.submit(work, arguments, seeds, number, end)
            for number in range(arguments.jobs)
        ]
        for job in jobs:
            total.update(job.result())
    lines = [f"{count:8} {name}" for name, count in total.most_common() if count]
    print("\n".join(lines))
    (OUTPUT / "summary.txt").write_text("\n".join(lines) + "\n", encoding="utf-8")
    sys.exit(1 if total["findings"] else 0)


if __name__ == "__main__":
    main()
