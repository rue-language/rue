#!/bin/sh
# Generate a position-independent runtime once at compiler build time.
# The finished compiler embeds the bytes. It never invokes binutils.
set -eu
export LC_ALL=C

if [ "$#" != 1 ] || [ -z "$1" ]; then
    echo "usage: sh runtime.sh OUT_DIR" >&2
    exit 2
fi
dir=$1
mkdir -p "$dir"
obj=$dir/runtime.o
as --64 --fatal-warnings -o "$obj" "$(dirname "$0")/runtime.S"
# Copying .text without applying relocations would silently point at the
# wrong instruction. Inspect the object before extracting any bytes.
relocations=$(readelf -rW "$obj")
if [ "$(echo "$relocations" | sed "/^$/d")" != "There are no relocations in this file." ]; then
    echo "unexpected runtime relocations" >&2
    echo "$relocations" >&2
    exit 1
fi
objcopy -O binary --only-section=.text "$obj" "$dir/runtime.bin"
nm -P -g -n -t d "$obj" > "$dir/runtime.sym"
awk '
BEGIN {
    print "pub static CODE: &[u8] = include_bytes!(\"runtime.bin\");"
    print "pub fn symbol(name: &str) -> usize {"
    print "    match name {"
}
$2 != "T" { exit 1 }
{ printf "        \"%s\" => %s,\n", $1, $3 }
END {
    print "        _ => panic!(\"unknown runtime symbol {name}\"),"
    print "    }"
    print "}"
}
' "$dir/runtime.sym" > "$dir/runtime.rs"
