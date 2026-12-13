#!/bin/sh
# Build with an existing self-hosted Rue compiler. The scanner uses Token
# offsets into the same borrowed bytes as the parser.
set -eu
if [ "$#" -lt 2 ] || [ "$#" -gt 3 ]; then
    echo "usage: sh producer/build.sh /path/to/stage3 /path/to/choosec [producer-source.ruex]" >&2
    exit 2
fi
here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
contracts=$here/../../..
temp=$(mktemp -d)
trap 'rm -rf "$temp"' EXIT
cat "$contracts/native/scan.ruex" "${3:-$here/choosec.ruex}" > "$temp/compiler.ruex"
if ! "$1" obj "$temp/compiler.ruex" > "$temp/compiler.o"; then
    cat "$temp/compiler.o" >&2
    exit 1
fi
# Every producer function, including the scanner, promises no_panic.
"$1" contracts "$temp/compiler.ruex" > "$temp/contracts"
if ! awk '
    !/"no_panic":true/ { bad = 1 }
    END { exit (NR == 0 || bad) }
' "$temp/contracts"; then
    echo "choosec: missing no_panic guarantee" >&2
    exit 1
fi
as --64 "$here/stream.S" -o "$temp/stream.o"
ld -m elf_x86_64 -z noexecstack --defsym=printf=unsupported_output --defsym=fwrite=unsupported_output \
    "$temp/stream.o" "$temp/compiler.o" -o "$2"
