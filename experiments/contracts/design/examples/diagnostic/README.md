# Which MIDI track failed?

Two files are each 161 bytes long. One is missing the final byte of its fifth chunk. The other has a complete fifth chunk but stops halfway through an event. The [decoder](midi.ruex) gives them different errors, with different cleanup histories.

```rue
pub enum DecodeResult {
    Success(Song),
    InvalidHeader,
    Truncated(u64),
    InvalidTrack(u64),
    TrailingBytes(u64),
    TooLarge(u64),
}
```

A `Song` contains the timing resolution and a buffer of tracks. Each track owns its notes. The [reporter](report.ruex) can access the song only inside the `Success(song)` arm. A malformed input returns a normal Rue value and releases any partial work. No error arm needs to construct an empty buffer.

## Run the three files

From `experiments/contracts` on x86-64 Linux, use the [native compiler](../../native/README.md). The second and third commands after the build create the two 161-byte inputs. Python supplies the malformed-event fixture.

```sh
d=design/examples/diagnostic
sample=design/examples/tracks/audition.mid
out=$(mktemp -d)
sh design/native/build.sh "$out/ruec"
"$out/ruec" build "$d/midi.ruex" "$d/report.ruex" -o "$out/report"
"$out/report" < "$sample"
head -c 161 "$sample" | "$out/report"
python3 -c 'from design.examples.tracks.reference import LATE_ERROR
import sys
sys.stdout.buffer.write(LATE_ERROR)' | "$out/report"
```

The complete file prints `480` ticks per quarter note and `5` tracks. The following values appear one per line in file order. Channel numbers start at 1, with 0 reserved for a silent track.

| Track | Channel | Attacks | Velocity sum |
| ---: | ---: | ---: | ---: |
| 1 | 0 | 0 | 0 |
| 2 | 2 | 4 | 400 |
| 3 | 1 | 3 | 268 |
| 4 | 3 | 2 | 160 |
| 5 | 2 | 2 | 160 |

Every run prints its Rue result and release trace on stderr. In the shortened file the body of the last chunk is incomplete, so the decoder never begins the fifth track. In the malformed-event file it has allocated a buffer and stored two attacks before reading the broken event. That partial buffer is released first. Both error paths then release the four completed tracks in reverse order and finally their container.

| Input | Value returned by decoder | Release IDs in order |
| --- | --- | --- |
| Complete | `Success(song)` | 5, 4, 3, 2, 1, 0 |
| Shortened | `Truncated(161)` | 4, 3, 2, 1, 0 |
| Malformed event | `InvalidTrack(5)` | 5, 4, 3, 2, 1, 0 |

## Read other reports

The [input contract](../tracks/README.md#input-contract) is the same as the earlier audition example. This program reports every track and performs no ranking. It prints the error payload when present. Byte offsets start at zero.

| Rue result | Meaning of the output |
| ---: | --- |
| 0 | Resolution, track count and four values per track |
| 1 | Invalid header, no output |
| 2 | Offset of the first missing file byte |
| 3 | One-based number of the track with an invalid chunk signature or malformed events |
| 4 | Offset of the first trailing byte |
| 5 | Actual file size, over 8,192 bytes |

To compare with the executable ownership model and the C implementation, run these commands on any of the same inputs. This checks the trace for that file. The decoder as a whole has no general proof of MIDI correctness.

```sh
(cd design/formal && lake build)
python3 -m design run --lean "$d/midi.ruex" "$d/report.ruex" < "$sample"
```
