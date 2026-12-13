#!/bin/sh
# Fault injection at three boundaries. Run only with your own trusted
# stage3 and validator. No generated function is executed here.
set -eu
if [ "$#" -ne 2 ]; then
    echo "usage: sh producer/mutate.sh /path/to/stage3 /path/to/rue-validate" >&2
    exit 2
fi
stage=$1
validator=$2
here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
source=$here/../examples/distance.ruex
t=$(mktemp -d)
trap 'rm -rf "$t"' EXIT

alter() {
    sed "$1" "$here/choosec.ruex" > "$t/altered.ruex"
    if cmp -s "$t/altered.ruex" "$here/choosec.ruex"; then
        echo 'mutation did not apply' >&2
        exit 1
    fi
}

compile_bad() {
    alter "$1"
    if sh "$here/build.sh" "$stage" "$t/should-not-build" "$t/altered.ruex" 2> "$t/reject"; then
        echo "stage3 accepted a missing safety guard" >&2
        exit 1
    fi
    grep "^error $2 " "$t/reject"
}

mismatch() {
    status=0
    "$validator" "$1" "$2" > "$t/log" 2>&1 || status=$?
    if [ "$status" != 1 ]; then
        cat "$t/log" >&2
        echo "expected validation mismatch, got $status" >&2
        exit 1
    fi
}

# Establish the good case first so a failing tool cannot pass a negative test.
sh "$here/build.sh" "$stage" "$t/choosec"
"$t/choosec" < "$source" > "$t/good.bin"
"$validator" "$source" "$t/good.bin"

# These bugs would let the producer itself panic. Both must fail to build.
compile_bad '/if skip > 127 { return 0; }/d' 411
compile_bad '/if end >= tokens.len() { return 0; }/d' 400
echo 'PASS self-hosted Rue rejected two unsafe edits to the producer'

# Negate a conditional jump (JAE -> JB). Even with the wrong instruction,
# every producer function still passes the compiler's no_panic checks.
alter 's/if op == 60 { return 115; }/if op == 60 { return 114; }/'
sh "$here/build.sh" "$stage" "$t/reversed" "$t/altered.ruex"
"$t/reversed" < "$source" > "$t/wrong.bin"
test "$(od -An -j3 -N1 -tu1 "$t/wrong.bin" | tr -d ' ')" = 114
mismatch "$source" "$t/wrong.bin"
echo 'PASS validator caught an incorrect jump emitted by a non-panicking producer'

# JAE -> JA changes only the equality case, where both subtractions are
# zero. The validator still demands the specified translation of this source.
alter 's/if op == 60 { return 115; }/if op == 60 { return 119; }/'
sh "$here/build.sh" "$stage" "$t/equivalent" "$t/altered.ruex"
"$t/equivalent" < "$source" > "$t/equal.bin"
mismatch "$source" "$t/equal.bin"
sed 's/if a < b {/if a <= b {/' "$source" > "$t/equal.ruex"
"$t/choosec" < "$t/equal.ruex" > "$t/expected.bin"
cmp "$t/expected.bin" "$t/equal.bin"
"$validator" "$t/equal.ruex" "$t/equal.bin"
echo 'PASS equivalent code accepted only with the corresponding modified source'

# Finally break the guest's arithmetic proof. This output implements the
# requested operations exactly, but one subtraction can underflow.
sed 's/return b - a;/return a - b;/' "$source" > "$t/unsafe.ruex"
status=0
"$t/choosec" < "$t/unsafe.ruex" > "$t/denied" 2> "$t/err" || status=$?
test "$status" = 2 && test ! -s "$t/denied" || exit 1
alter '/if !known(facts, left, right) { return 0; }/d'
sh "$here/build.sh" "$stage" "$t/unchecked" "$t/altered.ruex"
"$t/unchecked" < "$t/unsafe.ruex" > "$t/unsafe.bin"
test -s "$t/unsafe.bin"
mismatch "$t/unsafe.ruex" "$t/unsafe.bin"
echo 'PASS validator rejected the guest underflow after disabling the producer check'
