#!/bin/sh
# Accept only a locally built payload example. No input bytes are executed.
set -eu
case $1 in /*) image=$1;; *) image=$PWD/$1;; esac
cd "$(dirname "$0")"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cp Chunk.lean.in "$tmp/InstalledChunk.lean"
cp "$image" "$tmp/image"
slice() {
    dd if="$tmp/image" of="$tmp/$1.bin" bs=1 skip="$2" count="$3" status=none
}
slice callback 4129 29
slice body 4201 155
slice storage 5011 122
slice unmap 4666 32
slice label 5577 5
export LEAN_PATH="$tmp:$PWD/.lake/build/lib/lean:$PWD/../../formal/.lake/build/lib/lean"
cd "$tmp"
lean -DwarningAsError=true -o "$tmp/InstalledChunk.olean" "$tmp/InstalledChunk.lean" >"$tmp/log" || {
    cat "$tmp/log" >&2
    exit 1
}
cat "$tmp/log"
for theorem in data missing; do
    grep -Eq "^'InstalledChunk.$theorem' depends on axioms: \[(propext|Classical.choice|Quot.sound)(, (propext|Classical.choice|Quot.sound))*\]$" "$tmp/log"
done
leanchecker -v InstalledChunk
echo 'PASS installed Chunk match and cleanup agree with Lean for any valid data length and for Missing'
