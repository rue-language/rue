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
    -C link-arg=-Ttext=0x410000 -C link-arg=--section-start=.audition=0x400000 \
    -C link-arg=--section-start=.counters=0x20000000 -C link-arg=--undefined=counters \
    "$here/memory.rs" -o probe
objcopy -O binary -j .audition probe loaded
cmp audition loaded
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

# A second run drops the shortened queue immediately after the removal.
# The checker sees the actual runtime log for this pair of snapshots.
./probe r >out 2>err
test "$(wc -c <out)" -eq 5408
cat >want <<'TRACE'
drop 10
drop 9
drop 8
drop 7
drop 6
drop 4
drop 3
drop 2
drop 0
drop 5
drop 1
created 11
result 0
TRACE
cmp want err
"$checker" --release audition out err
echo "PASS mincore observed the source and eight children disappear while the selected child survived"

# Change only the evidence. A correct count alone would accept either swap.
reject_trace() {
    status=0
    "$checker" --release audition "$1" "$2" >log 2>&1 || status=$?
    test "$status" = 1 || {
        echo "unexpected checker status $status for $3" >&2
        cat log >&2
        exit 1
    }
}
sed '1s/10/9/;2s/9/10/' err >wrong
reject_trace out wrong 'reversed siblings'
sed '1s/10/5/;10s/5/10/' err >wrong
reject_trace out wrong 'premature release of survivor'
sed '9d' err >wrong
reject_trace out wrong 'missing queue release'
echo "PASS rejected three altered runtime release logs"

# Corrupt both copies of the callback word. Merely comparing memory
# before and after remove would accept the forged value unchanged.
forge_callback() {
    cp out bad
    for frame in 0 2704; do
        printf '\001' | dd of=bad bs=1 seek="$((frame + $1))" conv=notrunc status=none
    done
    reject_trace bad err "$2"
}
forge_callback $((16 + 24)) 'queue callback'
forge_callback $((472 + 8 + 24)) 'remaining child callback'
forge_callback $((472 + 3 * 248 + 8 + 24)) 'transferred child callback'
echo "PASS rejected forged queue, sibling and transferred child callbacks"

# IDs start at zero. Allocate the queue first, then one ID per child.
# Transfer the last child out, free the others in reverse, release the
# queue itself, then free that final child through the generated callback.
./probe m >out 2>err
test ! -s out
awk 'BEGIN {
    count = split("0 1 8 9 257", sizes)
    base = 0
    for (i = 1; i <= count; i++) {
        n = sizes[i]
        for (k = n - 1; k >= 1; k--) print "drop", base + k
        print "drop", base
        if (n > 0) print "drop", base + n
        base += n + 1
    }
    print "created", base
    print "result 0"
}' >want
cmp want err
echo "PASS 280 releases in exact order, checking every descriptor and capacity page with mincore"
