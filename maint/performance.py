#!/usr/bin/env python3
"""Measures the port and the original on a real map.

    python3 maint/performance.py ORIGINAL PORT MAP.osm.pbf --runs 5
    python3 maint/performance.py ORIGINAL PORT MAP.osm.pbf --runs 3 --core 4

The files are kept in /dev/shm, so the disk is not measured, and the output is
thrown away. Both programs take turns. The table has the medians of the
seconds, of the processor time and of the peak memory in MB. With --core both
programs run on this one core only. Before the runs the output of both programs
is compared. The exit code is 1 when any output is different.
"""

import argparse
import hashlib
import os
import shutil
import statistics
import subprocess
import sys
import tempfile
import time

LIMIT = "300"

# A slow command gets at least three runs and no new one after this many seconds.
ENOUGH = 60


def commands(one_core, box):
    yield ["fileinfo", "-e", "map.osm.pbf"]
    yield ["cat", "map.osm.pbf", "-f", "pbf"]
    yield ["cat", "map.osm.pbf", "-f", "pbf,pbf_compression=lz4"]
    yield ["cat", "map.osm.pbf", "-f", "opl"]
    yield ["cat", "map.osm.pbf", "-f", "osm"]
    yield ["cat", "map.osm.gz", "-f", "pbf"]
    if not one_core:
        yield ["cat", "map.osm.pbf", "-f", "osm.bz2"]
        yield ["cat", "map.osm.bz2", "-f", "pbf"]
    yield ["tags-count", "map.osm.pbf"]
    yield ["tags-filter", "map.osm.pbf", "w/highway", "-f", "pbf"]
    yield ["check-refs", "-r", "map.osm.pbf"]
    yield ["sort", "map.osm.pbf", "-f", "pbf"]
    yield ["renumber", "map.osm.pbf", "-f", "pbf"]
    yield ["add-locations-to-ways", "map.osm.pbf", "-f", "pbf"]
    yield ["apply-changes", "map.osm.pbf", "changes.osc.gz", "-f", "pbf"]
    for strategy in ("simple", "complete_ways", "smart"):
        yield ["extract", "-b", box, "-s", strategy, "map.osm.pbf", "-f", "pbf"]
    yield ["getid", "map.osm.pbf", "-i", "ids.txt", "-f", "pbf"]
    yield ["getid", "-r", "map.osm.pbf", "-i", "ids.txt", "-f", "pbf"]
    yield ["getparents", "map.osm.pbf", "-i", "ids.txt", "-f", "pbf"]
    yield ["export", "map.osm.pbf", "-f", "geojsonseq"]


def write_changes(original):
    """Writes a new version of every hundredth object. A tenth of them are deleted.

    The IDs of every thousandth object are written to ids.txt.
    """
    with (
        subprocess.Popen(
            [original, "cat", "map.osm.pbf", "-f", "opl"], stdout=subprocess.PIPE
        ) as child,
        open("changes.opl", "wb") as file,
        open("ids.txt", "wb") as ids,
    ):
        for number, line in enumerate(child.stdout):
            if number % 100:
                continue
            name, version, visible, rest = line.split(b" ", 3)
            version = b"v%d" % (int(version[1:]) + 1)
            if number % 1000 == 0:
                visible = b"dD"
                ids.write(name + b"\n")
            file.write(b" ".join([name, version, visible, rest]))
    subprocess.check_call([original, "cat", "changes.opl", "-o", "changes.osc.gz"])


def digest(program, arguments):
    """The exit code and a hash of the output."""
    result = hashlib.sha256()
    with subprocess.Popen(
        ["timeout", LIMIT, program, *arguments],
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
    ) as child:
        while data := child.stdout.read(1 << 20):
            result.update(data)
    return child.returncode, result.hexdigest()


def measure(program, arguments, core):
    pinned = [] if core is None else ["taskset", "-c", str(core)]
    timed = ["/usr/bin/time", "-o", "time.txt", "-f", "%U %S %M"]
    command = ["timeout", LIMIT, *pinned, *timed, program, *arguments]
    start = time.monotonic()
    subprocess.call(command, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    seconds = time.monotonic() - start
    # The first line is about the exit code when it is not zero.
    with open("time.txt", encoding="ascii") as file:
        user, system, memory = file.read().split()[-3:]
    return seconds, float(user) + float(system), int(memory) / 1024


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("original")
    parser.add_argument("port")
    parser.add_argument("map")
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--core", type=int)
    parser.add_argument("--box", default="6.05,49.55,6.20,49.65", help="for extract")
    parser.add_argument("--only", nargs="+", help="names of the commands to measure")
    options = parser.parse_args()
    different = False
    with tempfile.TemporaryDirectory(dir="/dev/shm") as folder:
        programs = []
        for name in ("original", "port"):
            # The name of the program must be osmium.
            os.mkdir(os.path.join(folder, name))
            programs.append(os.path.join(folder, name, "osmium"))
            shutil.copy(getattr(options, name), programs[-1])
        shutil.copy(options.map, os.path.join(folder, "map.osm.pbf"))
        os.chdir(folder)
        write_changes(programs[0])
        packed = ("map.osm.gz", "map.osm.bz2")[: 1 if options.core is not None else 2]
        for name in packed if not options.only or "cat" in options.only else ():
            subprocess.check_call([programs[0], "cat", "map.osm.pbf", "-o", name])
        print("| command | seconds | processor time | memory, MB | spread | runs | output |")
        print("|---|---|---|---|---|---|---|")
        for arguments in commands(options.core is not None, options.box):
            if options.only and arguments[0] not in options.only:
                continue
            same = digest(programs[0], arguments) == digest(programs[1], arguments)
            different |= not same
            runs = ([], [])
            start = time.monotonic()
            for number in range(options.runs):
                if number >= 3 and time.monotonic() - start > ENOUGH:
                    break
                # The program that starts changes every time.
                for at in (0, 1) if number % 2 else (1, 0):
                    runs[at].append(measure(programs[at], arguments, options.core))
                    time.sleep(0.2)
            cells = []
            for part, form in enumerate(("{:.2f}", "{:.2f}", "{:.0f}")):
                old, new = (statistics.median(run[part] for run in side) for side in runs)
                cells.append(f"{form.format(old)} → {form.format(new)}")
            spread = [
                f"{min(run[0] for run in side):.2f}–{max(run[0] for run in side):.2f}"
                for side in runs
            ]
            text = " ".join(arguments)
            note = "same" if same else "DIFFERENT"
            cells += [", ".join(spread), str(len(runs[0])), note]
            print(f"| `{text}` | {' | '.join(cells)} |", flush=True)
    sys.exit(different)


main()
