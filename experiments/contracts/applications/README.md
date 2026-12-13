# CSV to JSON Lines in experimental Rue

The [MIDI decoder](midi/README.md) uses nested structs and enums to turn a binary track into a CSV timeline. Its proof covers all pitch-bend positions.

Other applications include the [grayscale converter](ppm/README.md) using checked integers and iteration and the [Gregorian calendar](calendar/README.md) using verified calls.

[**csvjson.ruex**](csvjson.ruex) turns the first record into JSON keys and each following record into one compact object. All fields stay strings, including empty values, identifiers with leading zeros and text that looks like a number or boolean.

Run from `experiments/contracts` on x86-64 Linux with a [native compiler](../native/README.md) that supports object output. The assembly backend also works with the seed frontend.

```sh
frontend=/tmp/rue-native/stage3
python3 ruex.py --frontend "$frontend" build applications/csvjson.ruex --backend obj -o /tmp/csvjson
printf 'id,note\r\n007,"Rue, ""hello"""\r\n008,"a\nb"\r\n' | /tmp/csvjson
```

```jsonl
{"id":"007","note":"Rue, \"hello\""}
{"id":"008","note":"a\nb"}
```

The command validates the entire table before writing JSON. Try a file with a valid first row and a short second row.

```sh
printf 'id,note\n1,ok\n2\n' | /tmp/csvjson
```

The only output is `missing field at byte 14`. Exit status 4 tells the caller to discard stdout. The experimental Console exposes a single output channel, so **check the exit status before consuming stdout as JSON Lines**.

## Format and diagnostics

* Use UTF-8. An optional initial UTF-8 BOM is skipped. Whitespace, embedded control characters and later U+FEFF characters are data. Unicode normalization and case folding are never applied.
* Use comma separators and CRLF, LF or CR record endings. A final record ending is optional. A blank record is one empty field. A trailing comma adds an empty field.
* A quoted field may contain commas and line endings. Double a quote to embed it. A quote inside plain text is an error, as is any text between a closing quote and the next separator.
* The header must contain at least one name. All names must be nonempty and distinct after unquoting. A table with only a header succeeds with empty output. Every data record must have the header's width.
* Output preserves header order and UTF-8, with JSON escaping for quotes, backslashes and U+0000 through U+001F. Each object ends with a single LF.

All diagnostics use zero-based byte offsets in the original input, including the BOM. EOF has offset equal to the input length. UTF-8 validation runs first, then header syntax and empties, then duplicate detection. The final validation pass checks the remaining fields left to right.

| Exit | Meaning | Offset |
| ---: | --- | --- |
| 0 | Complete JSON Lines output | — |
| 1 | Runtime, I/O or internal failure | No application guarantee |
| 2 | Invalid quoting | Offending quote, first byte after the closing quote, or EOF for an unclosed quote |
| 3 | Empty or repeated header | Beginning of the offending field |
| 4 | Missing or extra field | Record ending or EOF for a missing field, start of the first extra field otherwise |
| 5 | Invalid UTF-8 | Start of the malformed sequence |
| 6 | Output exceeds 64 MiB | Start of the first field that would put output over budget |

## How it works

All 21 production functions declare `no_panic`. The checker covers modeled arithmetic and indexing traps and checks the callees. Input, allocation and output can still fail. The native stream adapter reads at most 16 MiB into memory. The filter borrows that slice and retains two buffers proportional to the header width. Each header points to a byte range in the original input. Its precomputed cost includes the exact JSON escape length and punctuation. Repeating one long key on many short rows can amplify a small file enormously, so validation counts the exact serialized size up to 64 MiB.

An open-addressed index compares header bytes on every collision. Stripping outer quotes suffices for equality because each embedded quote has one legal spelling. Hash collisions affect performance, never equality. Many collisions can make insertion quadratic. The filter replays the field scanner on validated data to emit records without buffering the rows or JSON. The native backends reuse stack frames for the loops written as tail calls.

## Reproduce the checks

```sh
python3 -m unittest -v applications.test_csvjson
python3 ruex.py --frontend "$frontend" verify applications/csvjson.ruex --backend obj \
    --expect-spec d95bac9a4980a242fbb12d98278e874f2b472cd0422d0a2009ebf8969b8ca4ad
python3 applications/evaluate.py --frontend "$frontend" --stress
python3 applications/evaluate.py --binary /tmp/csvjson --stress
```

The unit tests run the interpreter against 37 examples, check the exact escaped size at a reduced budget and pin the reviewed specification set. Use `--backend x64` on `verify` to repeat the four embedded comparisons with assembly. Each backend compares the implementation and reference and checks both against the independent interpreter.

| Embedded reference | Input domain | Cases |
| --- | --- | ---: |
| Unicode scalar reconstruction | All pairs of first and second bytes | 65,536 |
| CSV transition table | Four parser states × every byte and EOF | 1,028 |
| JSON escaping table | Every byte | 256 |
| Whole filter using line splitting | Strings of length 0 through 5 over NUL, tab, LF, A and backslash | 3,906 |
| **Total** | | **70,726** |

The whole-filter reference covers single-column tables only. [evaluate.py](evaluate.py) exercises the actual CLI with broader inputs. It compares stdout bytes and process status and requires empty stderr. Python's `csv.reader`, UTF-8 decoder and `json.dumps` supply independent results. Explicit expectations cover stricter quoting, header policy, width errors and the output limit. The `--frontend` path checks every function's panic promise and builds via x64. The `--binary` path tests an existing executable.

The default run checks 2,597 inputs, including 2,048 UTF-8 probes, 256 seeded tables and a malformed version of each table. With `--stress`, six more inputs cover 50,000 rows, a 1 MiB field, 16,384 columns, a late duplicate key, exactly 64 MiB of output and one byte over. The last two checks need temporary disk space for 64 MiB. Both native backends matched all 2,603 cases. These finite checks leave other input combinations unproved.

For a separate timing comparison, run `python3 applications/benchmark.py --frontend "$frontend"`. It uses the same cached stream adapter on both paths and checks output on every run. See the [measurements](../EXPERIMENTS.md#application-check).

For an application with a mathematical proof across function calls, see [the Gregorian calendar](calendar/README.md).
