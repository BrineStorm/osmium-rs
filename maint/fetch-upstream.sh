#!/bin/sh
# Downloads the originals into upstream/, where the tests look for them.
set -eu
cd "$(dirname "$0")/.."

fetch() {
    dir=upstream/$1 url=$2 tag=$3 commit=$4
    if [ ! -e "$dir" ]; then
        git -c core.autocrlf=false -c advice.detachedHead=false \
            clone --quiet --depth 1 --branch "$tag" "$url" "$dir"
    fi
    found=$(git -C "$dir" rev-parse HEAD)
    if [ "$found" != "$commit" ]; then
        echo "$dir is at $found instead of $commit" >&2
        exit 1
    fi
}

mkdir -p upstream
fetch osmium-tool https://github.com/osmcode/osmium-tool v1.19.1 18ac055a71ffebefb3b7407c0d324e2532770a79
fetch libosmium https://github.com/osmcode/libosmium v2.23.1 97dccf105391d410701ae8bd52170dc0ee041373
fetch protozero https://github.com/mapbox/protozero v1.8.2 af2f6e274e0a873a00e34d8c9ab99fca76898047
