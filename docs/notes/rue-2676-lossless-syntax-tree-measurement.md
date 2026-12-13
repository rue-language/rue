# RUE-2676 parser-built lossless syntax tree measurement

This note records what a parser-built lossless syntax tree costs on the
compile path. It was measured before ADR-0099 is accepted so that the ADR's
open question 1 can be decided on numbers. That question asks whether the
tree fits inside the ADR-0071 gate, whether the side-table fallback does, or
whether an explicit exception is needed. The prototype is on branch
`RUE-2676`. It is a measurement artifact and is not meant to merge until
ADR-0099 is accepted and the gate question is ruled on. Every number below
is from the run described under Method. The extracted samples are in
[`rue-2676-lossless-syntax-tree-measurement.json`](rue-2676-lossless-syntax-tree-measurement.json).

## What was built

The parser records one node per grammar production that builds an AST node:

- items, directives, parameters, fields, variants and methods;
- types and every expression form;
- statements, patterns, match arms and argument lists;
- error nodes for item and statement recovery.

Each record is a half-open range of token indices, kept in completion order.
After the grammar runs, the records are folded into an arena with one stack
pass: the children of a record are the topmost stack entries that start
inside it. The arena holds:

- nodes;
- a flat child list of packed node and token references;
- every token;
- classified trivia pieces: whitespace, line comments, a byte-order mark,
  and text the recovering lexer could not classify.

Trivia belongs to the token that follows it. Text after the last token
belongs to the zero-width end-of-file token. The token layer is the lexer's
lossless partition (`LexedSource::fragments`, RUE-2124). It is generalised to
`rue_lexer::lossless_fragments`, which validates the spans it is given, so
that it also runs over the recovering lexer's tokens. A character the lexer
drops lands in a trivia piece, so files with lexer diagnostics are lossless
too.

The session chooses what to build, through `CompilerSessionConfig::with_lossless_syntax`
and the unstable `--lossless-syntax` flag:

| Mode | Structure |
| --- | --- |
| `off` (default) | Nothing; the parser records nothing |
| `side-table` | The RUE-2681 fallback: the token and trivia table only, no parser records, no nodes |
| `tree` | The full tree |
| `side-table-compact`, `tree-compact` | The same two structures in a compact layout |

The mode is fixed for the session, so every memoized parse agrees with it;
the parse kernel reads no environment variable. The parser's completion
event records the mode.

The two layouts differ as follows:

- **Wide.** A private copy of the source. Each token entry is 32 bytes and
  carries the lexer's full 16-byte `TokenKind`, both ends, and its trivia
  range.
- **Compact.** Shares the snapshot's source buffer. Each token stores only
  its start, its first trivia piece and a one-byte kind tag, and each end is
  derived from the next start.

The structure is retained in `Ast::syntax` and charged in the parsed
module's retained-charge accounting. Nothing downstream reads it, and AST
equality ignores it.

## Round trip

`//crates/rue-parser:syntax-round-trip-test` runs
`syntax_round_trip_of_every_corpus_source`. The test checks that the wide
tree, the side table and both compact structures each write back to the
original bytes. The corpus is declared as Buck inputs, so an edit to any of
it re-runs the test: per-package filegroups for every directory holding
`.rue` files, plus the spec, UI and CLI case directories. The test parses the
case TOML files itself and takes every `source`, `main` and `aux_files`
string.

| Population | Sources | Clean | Lexer diagnostics | Parser diagnostics | No AST |
| --- | ---: | ---: | ---: | ---: | ---: |
| Repository `.rue` files | 1,962 | 1,962 | 0 | 0 | 0 |
| Sources embedded in case files | 9,303 | 8,789 | 149 | 358 | 7 |

The test fails on any repository source without a tree, on any unreadable
directory, and when fewer than 1,900 files or 9,000 case sources are found.
The only case sources allowed to have no tree are those the parser's nesting
pre-scan rejects before the grammar runs (`NestingLimitExceeded`). There are
7, and they have no AST to retain a tree in.

The repository files hold 2,237,540 tokens, 1,310,465 nodes and 1,139,185
trivia pieces in 9,424,624 bytes.

## Method

Everything ran on one machine on 2026-12-13: an Apple M1 Max (10 cores, 32
GiB) on macOS 27.0.1, target `aarch64-macos`. **This is not the ADR-0071
reference regime**, which is x86-64 Linux on GitHub-hosted `ubuntu-24.04`
and is collected only by CI. The ADR's 250 ms target and its 25 ms lex+parse
planning budget belong to that regime. Any share of them quoted below is a
local proportion, not a gate reading.

Every compiler was built with `--target-platforms //platforms:release`
(ThinLTO):

- **trunk:** trunk at `e99413a99`.
- **branch:** this branch on top of that trunk.
- **branch-env:** the branch with one uncommitted, measurement-only line
  that reads the `--lossless-syntax` default from `RUE_MEASURE_LOSSLESS_SYNTAX`.
  The ADR-0071 scaling runner admits no extra compiler arguments, so this is
  the only way to drive the five modes through it.

Each mode below is the branch binary run in that mode. **off** is the
same-binary control: it pays for the parser instrumentation and builds
nothing.

Four instruments were used:

1. **ADR-0071 scaling runner.** `rue-bench scaling` with
   `performance/scaling.toml`, changing only `target`. That is the whole
   `fresh_source_to_native_v1` boundary at `-O3` for Ruelex, Mosaic, Gazette,
   Harbor and Lattice at every worker row. It ran in two rounds, each running
   every variant in turn, with 3 samples each, so each cell is the median ±
   MAD of 6 fresh processes. "Parse" is the compiler's
   `source_discovery_and_parsing` band, which also includes source loading
   and import discovery.
2. **Retired instructions and peak footprint.** `/usr/bin/time -l` on
   `rue --jobs 1 -O3`, 3 interleaved runs per cell. The SHA-256 of every
   output executable was recorded.
3. **Span times.** `--time-passes`, 5 runs per cell. These separate the
   lexer, the grammar, and the structure build (`Parser_syntax_build`).
4. **Allocations.** The `rue-benchmark` build (`--cfg=rue_benchmark_allocations`)
   with `--benchmark-json --jobs 1 -O3`, 2 runs per cell. It counts calls and
   requested bytes over the compile root.

**Load.** The machine was shared with other work:

- During the scaling runs, the one-minute load average was 9.3 at the first
  trunk pass and between 2.0 and 5.0 for the rest.
- During the instruction runs, it fell from 21.7 to 7.0.
- During the span runs, it fell from 7.0 to 2.4.

Retired instructions are insensitive to load; their MAD was at most 2.5
million. In the scaling data, whole-process medians still move by up to
±26 ms between variants that do identical work: trunk's Lattice cell has a
±26.5 ms MAD from its loaded first pass. The parse band (MAD at most 0.9 ms)
and the one-worker peak RSS (MAD at most 1.7 MiB; one automatic-worker
outlier is noted below) are readable.

**Correctness.** For every workload, the output executables have identical
SHA-256 across all six variants and every run. The deterministic
compiler-work counters in `--benchmark-json` are also identical across all
six variants.

## Results

### Lattice, one worker (the ADR-0071 primary row)

| Metric | trunk | off | side-table | tree | side-table-compact | tree-compact |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Parse band ms | 79.31 ± 0.80 | 79.15 (−0.16) | 81.67 (+2.36, +3.0%) | 83.06 (+3.75, +4.7%) | 81.65 (+2.34, +3.0%) | 82.41 (+3.10, +3.9%) |
| Process ms | 1345.0 ± 26.5 | 1318.9 | 1318.4 | 1330.4 | 1334.7 | 1323.9 |
| Peak RSS MiB (runner) | 453.86 ± 1.73 | −0.46 | +8.67 (+1.9%) | +11.53 (+2.5%) | +2.35 (+0.5%) | +4.41 (+1.0%) |
| Peak footprint MiB (`time -l`) | 430.7 | +1.16 | +10.52 | +10.86 | +2.50 | +3.94 |
| Retired instructions, millions | 13,384.9 | −12.8 (−0.10%) | +20.5 (+0.15%) | +38.3 (+0.29%) | +15.6 (+0.12%) | +36.9 (+0.28%) |
| Allocation calls | 12,095,959 | −34 | +1,415 | +2,435 | +1,755 | +2,927 |
| Requested bytes | 1,963.5 MB | +0.03 MB | +9.0 MB (+0.46%) | +13.5 MB (+0.69%) | +2.6 MB (+0.13%) | +5.7 MB (+0.29%) |
| Retained structure MiB | 0 | 0 | 7.24 | 9.36 | 1.92 | 3.41 |

Notes on the table:

- **Process times:** the deltas are within the noise described under
  Method. They show no regression; they are not readings.
- **Retained structure:** the sum of `syntax_retained_bytes` over the 165
  parsed files, by capacity. The compact figures exclude the shared source,
  which the snapshot already owns.
- **Allocation calls:** the two runs of each cell differ by at most 163
  calls.

At automatic workers (10 here), Lattice's parse band rises by:

- 3.89 ms (+5.2%) with the tree;
- 3.55 ms (+4.7%) with the compact tree;
- 1.83 ms (+2.4%) with the side table;
- 2.40 ms (+3.2%) with the compact side table.

`off` is +0.52 ms. Peak RSS rises by +10.51 MiB (tree), +6.70 MiB (side
table) and +3.27 MiB (compact side table). The compact tree's
automatic-worker peak is +17.13 ± 12.84 MiB, which is an outlier: its
one-worker and `time -l` figures are +4.41 and +3.94 MiB.

### Where the parse time goes (Lattice, `--time-passes`, ms)

| Span | trunk | off | side-table | tree | side-table-compact | tree-compact |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Lexer | 3.9 | 3.9 | 3.9 | 3.9 | 3.9 | 3.9 |
| Grammar | 3.5 | 3.8 | 3.9 | 3.9 | 3.7 | 3.8 |
| Structure build | — | — | 2.4 | 3.7 | 2.2 | 3.4 |
| Whole parser | 4.8 | 5.1 | 7.6 | 9.0 | 7.3 | 8.6 |

These are summed across files, and every MAD is 0.1 ms or less. What they
show:

- **Instrumentation.** The parser instrumentation present in every mode
  costs about 0.3 ms of grammar time, and no retired instructions: `off` runs
  12.8 million fewer than trunk, a difference of code layout, not work. The
  first measurement of this prototype showed `off` 4.5 ms above trunk in the
  parse band. That was load noise: in the quieter run above, `off` is 0.16 ms
  below trunk.
- **Side table versus tree.** Building the table takes 2.4 ms. Folding the
  records into nodes adds 1.3 ms on top. The side table therefore avoids
  about a third of the tree's parse cost: 2.36 against 3.75 ms in the band,
  and 2.4 against 3.7 ms in the build span. The first version of this note
  said the fallback "buys little", from a run where the two looked equal. On
  these numbers that was wrong.
- **What the table costs.** It is a pass over every token and every gap byte
  through `lossless_fragments`, including its span validation. The compact
  layout saves about 0.2 to 0.3 ms of it, because it copies no text.

### Scale curve (one worker)

| Workload | Tokens | Parse trunk ms | tree / side / tree-compact / side-compact Δ ms | Peak RSS tree / side / tree-compact / side-compact Δ MiB |
| --- | ---: | ---: | --- | --- |
| Ruelex | 69,254 | 24.42 | +1.87 / +1.28 / +1.60 / +0.95 | +4.83 / +3.74 / +1.84 / +1.23 |
| Mosaic | 97,879 | 40.87 | +2.49 / +1.71 / +2.53 / +1.91 | +7.73 / +6.57 / +4.51 / +2.43 |
| Gazette | 121,845 | 38.57 | +3.33 / +1.92 / +2.84 / +2.09 | +7.24 / +5.44 / +3.22 / +1.52 |
| Harbor | 132,291 | 51.61 | +3.60 / +2.31 / +3.40 / +2.50 | +8.77 / +7.20 / +3.82 / +2.34 |
| Lattice | 172,971 | 79.31 | +3.75 / +2.36 / +3.10 / +2.34 | +11.53 / +8.67 / +4.41 / +2.35 |

`off` stays within −0.16 to +0.15 ms of trunk's parse band on every
workload. Retired-instruction deltas for the tree range from +21.5 million
(Mosaic, +0.38%) to +38.3 million (Lattice, +0.29%). Requested-byte deltas
range from +0.61% (Harbor) to +1.58% (Ruelex) for the tree, and from +0.26%
to +0.63% for the compact tree (Harbor +0.26%, Ruelex +0.63%).

### Memory

Peak memory rises reproducibly in every structure-building mode, and the
rise is mostly retained state. The tables above give three readings of it:
the runner's peak RSS, `time -l`'s peak footprint, and the retained bytes
the structures report. On Lattice they range as follows:

| Structure | Peak RSS rise (runner, one worker / automatic) | Peak footprint rise (`time -l`) | Retained |
| --- | --- | ---: | ---: |
| Tree | +11.53 / +10.51 MiB | +10.86 MiB | 9.36 MiB |
| Side table | +8.67 / +6.70 MiB | +10.52 MiB | 7.24 MiB |
| Compact tree | +4.41 MiB (automatic is an outlier) | +3.94 MiB | 3.41 MiB |
| Compact side table | +2.35 / +3.27 MiB | +2.50 MiB | 1.92 MiB |

The peak readings sit above the retained figures by up to 3.3 MiB. The
difference is transient build memory: the parser's record buffer and vector
growth. It varies with the allocator's high-water mark, so a single
"matches" claim is not supported. `off` moves peak RSS by −0.46 to +1.16
MiB, which is the noise floor of these readings.

Most of the wide layout's memory is the layout itself: the compact layout
cuts the tree's retained bytes from 56.7 to 20.7 per token on Lattice. Even
so, every mode raises Lattice's peak by at least about 0.5% (one-worker RSS)
or 2.35 MiB.

### Retained-charge accounting

The structure is now charged with its parsed module. A unit test
(`retained_syntax_is_charged_with_its_parsed_module`) pins the charge delta
for every mode. The module reaches its one AST through two fields, and the
existing policy charges aliases once per reachable field, so the structure
is charged twice, exactly as the AST's own items are. The charge delta per
parse is therefore twice the retained bytes plus a per-file constant: about
18.7 MiB for Lattice with the tree and 6.8 MiB with the compact tree. In a
fresh one-shot compile this charge never reaches a retention budget. The
deterministic counters, retention enforcement and scan counts included, are
identical with and without it. Under the daemon, where parsed modules stay
resident, it would count against the retained-byte budget. That was not
measured.

## ADR-0071 section 10 statement

- **Input dimensions:**
  - source bytes, from trivia classification and, in the wide layout, the
    text copy;
  - token count, from the token table and child references;
  - recorded productions, from nodes.

  On Lattice that is 0.95 MB, 172,971 tokens, 95,824 nodes and 89,035 trivia
  pieces.
- **Time:** linear. Each record is pushed and popped once in the fold, each
  gap byte is scanned once, and span validation is one pass over the tokens.
- **Space per element:**

  | Element | Wide | Compact |
  | --- | ---: | ---: |
  | Token (entry plus its child reference) | 36 bytes (32 + 4) | 13 bytes (9 + 4) |
  | Node (record plus its child reference) | 16 bytes (12 + 4) | 9 bytes (5 + 4) |
  | Trivia piece | 12 bytes | 5 bytes |
  | Source text | a 1-byte-per-byte copy | shared |

  The side table drops the 4-byte child reference and has no nodes.
- **Worst-case space shape:** a file made entirely of one-byte tokens with
  no trivia between them.

  | Structure | Retained size |
  | --- | --- |
  | Wide tree | about 37× the file (36 bytes per token plus the copied byte), up to about 53× if every token were also its own node |
  | Compact tree | about 13× (up to about 22×) |
  | Side table | about 33× (wide) or 9× (compact) |

  The write-back walk is iterative, so its depth is not bounded by stack
  size.
- **Canonical owner:** the existing parse query
  (`compiler.parse-module`, through `syntax::parse_file`). The structure
  lives exactly as long as the parsed module. There is no new query and no
  peer path, and nothing downstream reads it.
- **Invalidation:** per file, the same as the parse. The mode is part of the
  immutable session configuration. A staged discovery parse is reused only
  under the same mode.
- **Whole-program scan or peer computation path:** neither.
- **Adversarial shapes:**
  - comment-heavy and whitespace-heavy files: one trivia piece per comment
    and per whitespace run;
  - long left-deep operator chains: one node per operator. The nesting
    pre-scan bounds bracket depth, not chain length.
- **Counters:** each per-file parser completion event carries the mode,
  `syntax_nodes`, `syntax_trivia` and `syntax_retained_bytes`. They are not
  in the benchmark JSON schema; adding them there is a schema revision for
  the ADR's acceptance.
- **Expected effects:**
  - Cold, Lattice, one worker: the parse band rises by 3.75 ms (tree), 3.10
    ms (compact tree), 2.36 ms (side table) or 2.34 ms (compact side table).
    Whole-process changes stay below this machine's noise.
  - Warm edit: the edited file's share of that cost. It follows from
    per-file ownership and was not measured.
  - Memory, Lattice, one-worker peak RSS: +11.5 MiB (tree), +4.4 MiB
    (compact tree), +8.7 MiB (side table) or +2.4 MiB (compact side table).
  - Codegen: none. Output executables are byte-identical.

## Findings for the maintainers

- The reclaim rule that turns a struct-literal-shaped brace group after a
  bare condition head into the body also fires on a single shorthand field
  with a trailing comma. Trunk therefore accepts `if S { x, }`,
  `while a < S { x, }` and `for i in m.f() { x, }` with `{ x, }` as the
  block body. The prototype's first version panicked on these in debug
  builds and mis-shaped them in release builds. It now handles them and has
  tests. Whether `{ x, }` should be accepted as a block is a language
  question this note does not decide.
- The retained-charge alias policy charges the AST, and now the structure,
  twice per module.

## What remains unresolved

- **Reference regime.** No number here comes from it. A CI scaling run of
  this branch with each mode is needed before any reading counts against the
  gate. The runner would need either an admitted mode argument or a
  build-time default.
- **Uninstrumented side-table binary.** None was built. The same-binary
  control puts the instrumentation at about 0.3 ms of grammar time and no
  retired instructions, so a side table without parser instrumentation
  would cost about 0.3 ms less than the side-table column.
- **Daemon and warm edits.** Daemon residency and warm-edit cost were not
  measured.
- **Compact-layout API.** The compact layout is measured but has no borrowed
  node or token API; only the wide tree's API exists.
- **Corpus completeness.** The round-trip corpus is a hand-maintained list
  of filegroups. The test checks a floor of 1,900 files, not that every
  repository `.rue` file is covered; this run did cover all 1,962.
- **Raw data.** The raw runner run objects are kept locally (about 2.5 MB
  each); the evidence file lists their SHA-256 digests and carries every
  extracted sample.
