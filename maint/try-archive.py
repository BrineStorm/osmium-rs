#!/usr/bin/env python3
"""Unpacks an archive of a release into a temporary directory and tries the
program with the formats that it writes.

    python maint/try-archive.py ARCHIVE
"""

import pathlib
import shutil
import subprocess
import sys
import tempfile

FILES = {"CHANGELOG.md", "COPYRIGHT-library.html", "LICENSE.txt", "NOTICES.txt", "README.md"}
DATA = b"""n1 v1 dV c1 t2020-01-01T00:00:00Z i1 ua Tname=a x1.5 y2.5
n2 v1 dV c1 t2020-01-01T00:00:00Z i1 ua T x1.6 y2.6
w1 v1 dV c1 t2020-01-01T00:00:00Z i1 ua Thighway=path Nn1,n2
r1 v1 dV c1 t2020-01-01T00:00:00Z i1 ua Ttype=route Mw1@
"""


def main():
    archive = pathlib.Path(sys.argv[1]).resolve()
    with tempfile.TemporaryDirectory(dir=archive.parent, ignore_cleanup_errors=True) as directory:
        directory = pathlib.Path(directory)
        shutil.unpack_archive(archive, directory)
        (root,) = directory.iterdir()
        names = {path.name for path in root.iterdir()}
        (name,) = names - FILES
        assert names - {name} == FILES, names
        program = root / name

        def osmium(*args):
            done = subprocess.run([program, *args], cwd=directory, capture_output=True)
            assert done.returncode == 0, (args, done.stderr)
            return done.stdout

        version = osmium("--version").splitlines()
        assert version[0] == b"osmium version 1.19.1"
        assert archive.name.startswith(version[-1].decode().replace(" ", "-") + "-"), version
        (directory / "0.opl").write_bytes(DATA)
        formats = ["osm", "osm.gz", "osm.bz2", "pbf", "pbf,pbf_compression=lz4", "opl"]
        for number, format in enumerate(formats):
            before = f"{number}.{formats[number - 1].partition(',')[0]}" if number else "0.opl"
            after = f"{number + 1}.{format.partition(',')[0]}"
            osmium("cat", before, "-o", after, "-f", format)
        assert (directory / after).read_bytes() == DATA
        osmium("extract", "-b", "1,2,2,3", after, "-o", "extract.pbf")
        assert osmium("cat", "extract.pbf", "-f", "opl") == DATA
    print(f"{archive.name} works")


main()
