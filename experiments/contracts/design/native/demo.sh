#!/bin/sh
# Build, validate and exercise a real use of the certified ranking function.
# Accept a trusted stage3 to regenerate the included 39-byte proposal in Rue.
set -eu
if [ "$#" -lt 1 ] || [ "$#" -gt 2 ]; then
    echo 'usage: sh demo.sh NEW_DIRECTORY [STAGE3]' >&2
    exit 2
fi
here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
mkdir -m 700 -- "$1"
out=$(CDPATH='' cd -- "$1" && pwd)
sh "$here/build.sh" "$out/ruec"
cp "$here/examples/rank.ruex" "$out/rank.ruex"
if [ "$#" = 2 ]; then
    sh "$here/producer/build.sh" "$2" "$out/choosec"
    "$out/choosec" < "$out/rank.ruex" > "$out/rank.bin"
    cmp "$out/rank.bin" "$here/examples/rank.bin"
else
    cp "$here/examples/rank.bin" "$out/rank.bin"
fi
cd "$here"
(cd proof && lake build)
tracks=../examples/tracks
"$out/ruec" build --kernel "choose=$out/rank.bin" "$tracks/midi.ruex" "$tracks/audition.ruex" -o "$out/audition"
sh proof/replay.sh --midi "$out/rank.ruex" "$out/rank.bin" "$out/audition"
sh tests/memory.sh "$out/audition" "$here/proof/.lake/build/bin/rue-memory"
sh tests/variants.sh "$out"
"$out/audition" < "$tracks/audition.mid" > "$out/report.txt" 2> "$out/trace.txt"
cat "$out/trace.txt"
awk 'NR==3 {first=$1} NR==10 {second=$1} END {
    if (NR != 16 || first != 3 || second != 5) exit 1
    print "Selected tracks",first,"and",second
}' "$out/report.txt"
