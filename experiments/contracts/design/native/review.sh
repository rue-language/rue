#!/bin/sh
# Rebuild the native experiment and replay both backends against the oracles.
set -eu
if [ "$#" != 1 ]; then
    echo 'usage: sh design/native/review.sh /absolute/path/to/stage3' >&2
    exit 2
fi
case $1 in /*) stage=$1;; *) stage=$PWD/$1;; esac
cd "$(dirname "$0")"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
RUE_TEST=1 sh build.sh "$work/ruec"
sh build.sh "$work/second"
cmp "$work/ruec" "$work/second"
echo "PASS compiler rebuilds identically across independent temporary directories"
sh test_runtime.sh "$work/runtime"
sh proof/audit.sh
sh producer/build.sh "$stage" "$work/choosec"
sh producer/test.sh "$work/choosec"
sh producer/mutate.sh "$stage" "$PWD/proof/.lake/build/bin/rue-validate"
for name in distance rank pairs; do
    "$work/choosec" < "examples/$name.ruex" > "$work/$name.bin"
    if [ "$name" != rank ]; then
        sh proof/replay.sh "examples/$name.ruex" "$work/$name.bin"
    fi
done
cmp examples/rank.bin "$work/rank.bin"
"$work/ruec" build --kernel "choose=$work/rank.bin" \
    ../examples/tracks/midi.ruex ../examples/tracks/audition.ruex -o "$work/audition"
sh proof/replay.sh --midi examples/rank.ruex "$work/rank.bin" "$work/audition"
sh tests/memory.sh "$work/audition" "$PWD/proof/.lake/build/bin/rue-memory"
(cd ../formal && lake build)
sh proof/compare.sh
cd ../..
python3 -m unittest design.test_enums
python3 -m design.native.audit "$work/ruec" --with-c
python3 -m design.native.kernels "$work/ruec" "$work/choosec"
python3 -m design.native.tests.ownership_trial "$work/ruec"
python3 -m design.native.tests.enum_trial "$work/ruec"
python3 -m design.native.tests.diagnostics "$work/ruec"
