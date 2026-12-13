#!/bin/sh
# After the native demo has built ruec, check the second Lean project,
# compare the pinned enum plan and exercise a real typed decoder.
set -eu
out=$(realpath -- "$1")
cd "$(dirname "$0")/../.."
compiler="$out/ruec"
sh native/tests/derive.sh "$out"
(
    cd formal
    "$compiler" plan payload.ruex > "$out/payload.json"
    cmp payload.json "$out/payload.json"
    lake build Payload
    lake env lean -DwarningAsError=true ./Payload.lean
    lake env leanchecker -v Payload Enums
    "$compiler" build payload.ruex -o "$out/payload"
)
sh native/proof/compare.sh
sh native/proof/chunk.sh "$out/payload"
"$out/payload" > "$out/payload.txt" 2> "$out/payload.trace"
test ! -s "$out/payload.txt"
printf 'drop 0\ncreated 1\nresult 1\n' | cmp - "$out/payload.trace"
echo 'PASS compiled Chunk plan matches the Lean fixture, Missing releases nothing and Data releases ID 0'

sample=examples/tracks/audition.mid
"$compiler" build examples/diagnostic/midi.ruex examples/diagnostic/report.ruex -o "$out/diagnose"
"$out/diagnose" < "$sample" > "$out/song.txt" 2> "$out/song.trace"
printf '%s\n' 480 5 1 0 0 0 2 2 4 400 3 1 3 268 4 3 2 160 5 2 2 160 | cmp - "$out/song.txt"
printf 'drop 5\ndrop 4\ndrop 3\ndrop 2\ndrop 1\ndrop 0\ncreated 6\nresult 0\n' | cmp - "$out/song.trace"
echo 'PASS Success(song) returned all five tracks, then released their notes and the queue'

# Shorten the file by one byte. For the other input, decrease the fifth
# chunk length and end its body with an incomplete Note On, as in LATE_ERROR.
head -c 161 "$sample" > "$out/short.mid"
cp "$out/short.mid" "$out/malformed.mid"
printf '\022' | dd of="$out/malformed.mid" bs=1 seek=142 conv=notrunc status=none
printf '\220\074' | dd of="$out/malformed.mid" bs=1 seek=159 conv=notrunc status=none
for name in short malformed; do
    "$out/diagnose" < "$out/$name.mid" > "$out/$name.txt" 2> "$out/$name.trace"
done
printf '161\n' | cmp - "$out/short.txt"
printf '5\n' | cmp - "$out/malformed.txt"
printf 'drop 4\ndrop 3\ndrop 2\ndrop 1\ndrop 0\ncreated 5\nresult 2\n' | cmp - "$out/short.trace"
printf 'drop 5\ndrop 4\ndrop 3\ndrop 2\ndrop 1\ndrop 0\ncreated 6\nresult 3\n' | cmp - "$out/malformed.trace"
echo 'PASS Truncated(161) released 4 3 2 1 0'
echo 'PASS InvalidTrack(5) released 5 4 3 2 1 0'
