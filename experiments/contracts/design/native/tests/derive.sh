#!/bin/sh
# Exercise the standalone checker with Rust plans. No compiler policy,
# Python frontend, C backend, linker or edited executable is involved.
set -eu
out=$(realpath -- "$1")
compiler="$out/ruec"
cd "$(dirname "$0")/../../formal"
lake build rue-check Divisor
check=.lake/build/bin/rue-check
"$compiler" plan divisor.ruex > "$out/divisor.json"
cmp divisor.json "$out/divisor.json"
"$check" --require < "$out/divisor.json" > "$out/divisor.checked"
sed 's/\["lit","v0",2\]/["lit","v0",0]/' "$out/divisor.json" > "$out/zero.json"
if "$check" --require < "$out/zero.json" > "$out/zero.rejected"; then
    echo "checker accepted the zero divisor" >&2
    exit 1
fi
grep -Fq 'Divisor::Value(v0) needs Nonzero' "$out/zero.rejected"
cat "$out/zero.rejected"
echo 'PASS rejected the edited constructor with no policy or source comparison'
"$compiler" plan ../examples/monitor.ruex > "$out/monitor.json"
"$check" --require < "$out/monitor.json" > "$out/monitor.checked"
"$compiler" build ../examples/monitor.ruex -o "$out/monitor"
printf '\002\004\000\001\144' | "$out/monitor" > "$out/monitor.txt" 2> "$out/monitor.trace"
test ! -s "$out/monitor.txt"
printf 'drop 0\ncreated 1\nresult 9900\n' | cmp - "$out/monitor.trace"
echo 'PASS checked the monitor plan and observed a 9900% rise and one drop'
