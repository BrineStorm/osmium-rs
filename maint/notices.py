#!/usr/bin/env python3
"""Writes the licenses of the code in the program into one file for the archives
of a release. They are taken from the start of the modules and from the license
of the library.

    python maint/notices.py NOTICES.txt
"""

import pathlib
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
LIBRARY_LICENSE = ROOT / "crates/osmium-oxide/LICENSE.txt"
LINE = "\n\n" + "-" * 72 + "\n\n"


def notice(path):
    """The comments before the documentation and the code of a module."""
    lines = path.read_text(encoding="utf-8").splitlines()
    count = 0
    while count < len(lines) and lines[count].startswith("//") and lines[count][2:3] not in ("!", "/"):
        count += 1
    if any("Copyright" in line and line.lstrip().startswith("//") for line in lines[count:]):
        sys.exit(f"{path}: a notice is not at the start")
    return "\n".join(line[2:].removeprefix(" ").rstrip() for line in lines[:count]).strip()


def main():
    modules = {}
    for path in sorted(ROOT.glob("crates/*/src/**/*.rs")):
        text = notice(path).replace("full text is in LICENSE.txt", "full text is at the end of this file")
        origin, found, text = text.partition("Copyright")
        if found:
            name = path.relative_to(ROOT).as_posix()
            origin = " ".join(origin.split())
            modules.setdefault(found + text, []).append(f"{name}\n    {origin}" if origin else name)
    parts = ["osmium-rs contains modules with these notices. The text of the GNU General Public\nLicense is in LICENSE.txt. The Boost Software License is at the end of this file."]
    parts += ["\n".join(names) + "\n\n" + text for text, names in modules.items()]
    parts.append(LIBRARY_LICENSE.read_text(encoding="utf-8").strip())
    with open(sys.argv[1], "w", encoding="utf-8", newline="\n") as file:
        file.write(LINE.join(parts) + "\n")
    print(f"{len(modules)} notices of {sum(map(len, modules.values()))} modules")


main()
