#!/bin/sh
# Both independent Lake projects must be built before this cross-check.
set -eu
cd "$(dirname "$0")"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
export LEAN_PATH="$tmp:$PWD/.lake/build/lib/lean:$PWD/../../formal/.lake/build/lib/lean"
lean -DwarningAsError=true -o "$tmp/Correspondence.olean" Correspondence.lean > "$tmp/log" || {
    cat "$tmp/log" >&2
    exit 1
}
cat "$tmp/log"
for theorem in remove_agrees trap_agrees track_ids buffer_ids drop_agrees drop_after_remove remove_then_drop; do
    grep -Eq "^'Kernel.Buffer.Model.$theorem' depends on axioms: \[(propext|Classical.choice|Quot.sound)(, (propext|Classical.choice|Quot.sound))*\]$" "$tmp/log"
done
leanchecker -v Correspondence
echo "PASS native removal and bounds trap agree with the ownership interpreter"
echo "PASS native destruction releases the exact interpreter IDs in order and skips the transferred track"
