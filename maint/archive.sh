#!/bin/sh
# Packs the program built for TARGET with its licenses, unpacks the archive again
# and tries the program from it.
#
#   cargo build --release -p osmium-rs --target TARGET
#   sh maint/archive.sh TARGET DIRECTORY
#
# TARGET_DIR is the build directory when it is not target. With RUN=no the
# program is not tried, for targets that this computer cannot run.
set -eu
cd "$(dirname "$0")/.."
target=$1
mkdir -p "$2"
out=$(cd "$2" && pwd)
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)
name="osmium-rs-$version-$target"
if [ -e "$out/$name" ]; then
  echo "$out/$name exists already" >&2
  exit 1
fi
# On Windows python3 can be a program that only shows a message.
python=python3
"$python" -c "" 2> /dev/null || python=python

case "$target" in
  *windows*) exe=osmium-rs.exe file="$name.zip" ;;
  *) exe=osmium-rs file="$name.tar.gz" ;;
esac
mkdir "$out/$name"
cp "${TARGET_DIR:-target}/$target/release/$exe" LICENSE.txt README.md CHANGELOG.md "$out/$name/"
"$python" -I maint/notices.py "$out/$name/NOTICES.txt"
cp "$(rustc --print sysroot)/share/doc/rust/COPYRIGHT-library.html" "$out/$name/"

"$python" -I - "$out" "$name" "$file" "$exe" <<'END'
import hashlib
import pathlib
import sys
import tarfile
import zipfile

out, name, file, exe = pathlib.Path(sys.argv[1]), *sys.argv[2:]
paths = sorted((out / name).iterdir())
if file.endswith(".zip"):
    with zipfile.ZipFile(out / file, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as archive:
        for path in paths:
            archive.write(path, f"{name}/{path.name}")
else:

    def entry(info):
        info.uid = info.gid = 0
        info.uname = info.gname = ""
        info.mode = 0o755 if info.name.endswith("/" + exe) else 0o644
        return info

    with tarfile.open(out / file, "w:gz") as archive:
        for path in paths:
            archive.add(path, f"{name}/{path.name}", filter=entry)
data = (out / file).read_bytes()
(out / f"{file}.sha256").write_bytes(f"{hashlib.sha256(data).hexdigest()}  {file}\n".encode())
print(f"{file}: {len(data)} bytes")
END

if [ "${RUN:-yes}" = yes ]; then
  "$python" -I maint/try-archive.py "$out/$file"
fi
