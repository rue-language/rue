#!/bin/sh
# Executes x86-64 slices of the trusted MIDI image from this experiment.
# Run after the --midi proof replay. Never pass an untrusted executable.
set -eu
if [ "$#" != 2 ]; then
    echo "usage: sh tests/memory.sh /path/to/trusted/audition /path/to/lean-checker" >&2
    exit 2
fi
checker=$(realpath -- "$2")
test -x "$checker" || { echo "missing Lean snapshot checker" >&2; exit 1; }
here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cp -- "$1" "$work/audition"
cd "$work"
# Refuse a stale or different layout before copying instructions at fixed
# offsets. The probe uses helpers outside the range covered by Lean, too.
echo "2a801d56405f6f0bf38a0741e6e0cfeb2b64aad5b360b98d3945f1956da7d777  audition" | sha256sum --check --status || {
    echo "memory probe requires the reviewed MIDI executable" >&2
    exit 1
}
rustc --edition 2021 -O -C panic=abort -C relocation-model=static -C linker=ld \
    -C link-arg=--section-start=.counters=0x20000000 -C link-arg=--undefined=counters \
    "$here/memory.rs" -o probe
./probe >out 2>err
test "$(wc -c <out)" -eq 5408
"$checker" audition out
cat >want <<'TRACE'
drop 9
drop 8
drop 7
drop 6
drop 4
drop 3
drop 0
drop 2
drop 10
drop 5
drop 1
created 11
result 5600
TRACE
cmp want err
echo "PASS 5600 indexed removals over 10 widths, including stale tail and disjoint output"
echo "PASS 40965 score decisions at every length from 0 to 8192"
echo "PASS nested owner transfer, source release, child reads, reverse drops and mapping balance"
printf 'created 0\ntrap\n' >want
for mode in a0 a1 a2 a3 t0 t1 t2 t3; do
    status=0
    ./probe "$mode" >out 2>err || status=$?
    test "$status" = 101 && test ! -s out || {
        echo "unexpected bounds outcome for $mode (exit $status)" >&2
        exit 1
    }
    cmp want err
done
echo "PASS 8 bounds traps, including zero length and high-bit indices on read-only memory"
