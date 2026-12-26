#!/bin/sh
# Rebuilds the test libraries. Needs clang and lld.
set -eu
cd "$(dirname "$0")"
build() {
    output=$1 id=$2
    shift 2
    clang --target=aarch64-linux-android21 -O1 -shared -nostdlib -fuse-ld=lld \
        -ffile-compilation-dir=/project -Wl,--build-id="0x$id" "$@" -o "$output" crash.c
}
build dwarf4.so 4444444444444444444444444444444444444444 -gdwarf-4
build dwarf5.so 5555555555555555555555555555555555555555 -gdwarf-5 -gz=zlib
build stripped.so 4444444444444444444444444444444444444444 -g0
