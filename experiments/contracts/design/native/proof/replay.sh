#!/bin/sh
# Replay the exact raw bytes, independently of the producing compiler.
set -eu
midi=no
if [ "$#" = 4 ] && [ "$1" = "--midi" ]; then
    shift
    midi=yes
fi
if [ "$#" -lt 2 ] || [ "$#" -gt 3 ]; then
    echo "usage: sh proof/replay.sh [--midi] SOURCE.ruex FUNCTION.bin [EXECUTABLE]" >&2
    exit 2
fi
here=$(CDPATH='' cd -- "$(dirname "$0")" && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cp -- "$1" "$tmp/source.ruex"
cp -- "$2" "$tmp/code.bin"
# Keep literal reduction small. The compiled validator accepts larger
# trees. A validation run alone must never be reported as a kernel replay.
if [ "$(wc -c < "$tmp/source.ruex")" -gt 4096 ] || [ "$(wc -c < "$tmp/code.bin")" -gt 512 ]; then
    echo 'Kernel replay budget exceeded (4096 source bytes, 512 function bytes).' >&2
    exit 1
fi
cp "$here/Replay.lean.in" "$tmp/Replay.lean"
if [ "$#" = 3 ]; then
    cp -- "$3" "$tmp/image"
    dd if="$tmp/image" of="$tmp/headers.bin" bs=1 count=232 status=none
    cat "$here/Layout.lean.in" >> "$tmp/Replay.lean"
    if [ "$midi" = yes ]; then
        "$here/.lake/build/bin/rue-validate" --midi "$tmp/source.ruex" "$tmp/code.bin" "$tmp/image"
        dd if="$tmp/image" of="$tmp/caller.bin" bs=1 skip=13270 count=40 status=none
        dd if="$tmp/image" of="$tmp/energy.bin" bs=1 skip=12604 count=278 status=none
        dd if="$tmp/image" of="$tmp/prepare.bin" bs=1 skip=13167 count=103 status=none
        dd if="$tmp/image" of="$tmp/lookup.bin" bs=1 skip=15659 count=22 status=none
        dd if="$tmp/image" of="$tmp/take.bin" bs=1 skip=15731 count=51 status=none
        dd if="$tmp/image" of="$tmp/pick.bin" bs=1 skip=14328 count=26 status=none
        dd if="$tmp/image" of="$tmp/drop.bin" bs=1 skip=15782 count=122 status=none
        dd if="$tmp/image" of="$tmp/track.bin" bs=1 skip=4201 count=18 status=none
        dd if="$tmp/image" of="$tmp/unmap.bin" bs=1 skip=15437 count=32 status=none
        dd if="$tmp/image" of="$tmp/prefix.bin" bs=1 skip=16348 count=5 status=none
        cat "$here/Midi.lean.in" >> "$tmp/Replay.lean"
    else
        "$here/.lake/build/bin/rue-validate" "$tmp/source.ruex" "$tmp/code.bin" "$tmp/image"
    fi
    dd if="$tmp/image" of="$tmp/installed.bin" bs=1 skip=4096 count="$(wc -c < "$tmp/code.bin")" status=none
    cmp "$tmp/installed.bin" "$tmp/code.bin"
else
    "$here/.lake/build/bin/rue-validate" "$tmp/source.ruex" "$tmp/code.bin"
fi
cd "$here"
lake env lean -DwarningAsError=true "$tmp/Replay.lean"
echo 'PASS kernel replay for the supplied source and function bytes'
