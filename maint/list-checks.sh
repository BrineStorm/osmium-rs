#!/bin/sh
# Prints the names of all tests ctest knows in osmium-tool, sorted. Needs
# cmake and a C++ compiler. tests/CHECKS.txt is the output of this script.
set -eu
cd "$(dirname "$0")/.."
build=target/ctest
cmake -S upstream/osmium-tool -B "$build" \
    -DCMAKE_PROJECT_INCLUDE="$PWD/maint/ctest-stubs.cmake" >&2
ctest --test-dir "$build" -N | sed -n 's/^ *Test *#[0-9]*: //p' | LC_ALL=C sort
