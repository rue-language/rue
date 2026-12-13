# RUE-2676 parser-built lossless syntax tree measurement

This note measures what a parser-built lossless syntax tree costs on the
compile path. It was written before ADR-0099 is accepted so that the ADR's
open question 1 can be decided on numbers: does the tree fit inside the
ADR-0071 gate, does a fallback fit, or is an explicit exception needed?

The prototype is on branch `RUE-2676`. It is a measurement artifact and must
not merge until ADR-0099 is accepted and the gate question is ruled on.
Every number below comes from the run described under Method. Each sample,
tagged with the binary and mode that produced it, is in
[`rue-2676-lossless-syntax-tree-measurement.json`](rue-2676-lossless-syntax-tree-measurement.json).

## Conclusion

On this machine a full parser-built tree adds about 4 ms to Lattice's
source-and-parse band at one worker. That is +5.1% of the band, but +85% of
parser time and +48% of lex-and-parse time. Peak memory rises by about 12
MiB (+2.6%). The structure is retained state, not churn: deterministic
compiler work and output executables are unchanged.

Half of the memory is layout. A compact tree costs about the same time and
cuts the peak rise to about 5 MiB. Dropping the nodes saves about a third of
the structure-build time.

A trivia-only table is the narrowest form of ADR-0099's fallback: it keeps
neither tokens nor nodes. It is the cheapest structure measured, at 2.0 ms of
build time and about 2.4 MiB of peak. That figure excludes what its
consumers must pay: a tool needs tokens and nodes, so it re-lexes (3.9 ms for
all of Lattice) and re-parses on demand, and that cost was not measured.

On Lattice at one worker, every structure-building mode raises peak memory
reproducibly. That needs a maintainer ruling under ADR-0071 section 4,
whatever the time verdict.

At automatic workers, which is ADR-0071's target, the picture differs. I ran
the committed binary with the real flag in rotated order (16 samples per
mode); the changes against `off` were:

| Mode | Peak change vs `off` |
| --- | ---: |
| tree | +10.20 MiB |
| side-table | +7.06 MiB |
| tree-compact | +2.38 MiB |
| side-table-compact | +1.62 MiB |
| trivia-only | −0.20 MiB, no measurable rise |

That `off` sits +5.02 MiB above trunk in the same runs, and that offset is
not explained (see "What remains unresolved"). The parser instrumentation also costs +0.1 to +0.2 ms of grammar
time with the feature off (at 0.1 ms resolution, roughly 4 to 6%).
Whether that is acceptable, or must compile out, is a second question for
the maintainers.

None of this is the CI reference regime.

## What was built

The parser records one node per grammar production that builds an AST node:

- items, directives, parameters, fields, variants and methods;
- types and every expression form;
- statements, patterns, match arms and argument lists;
- error nodes for item and statement recovery.

Each record is a half-open range of token indices, kept in completion order.
After the grammar runs, one stack pass folds the records into an arena.

The fold fails closed. If two sibling records overlap, or the file has too
many tokens to index beside the packed node/token tag bit, nothing is
retained and the parser's completion event counts a
`syntax_build_failures`. One Lattice compile per mode recorded zero (the
per-mode sums are in the JSON), and the round-trip test fails on any source
whose structure was dropped.

The token layer is the lexer's lossless partition (RUE-2124), generalised to
`rue_lexer::lossless_fragments`, which validates the spans it is given.
Trivia belongs to the token that follows it.

The mode is fixed for a session. It is chosen by
`rue_compiler::unstable::with_lossless_syntax` or the unstable
`--lossless-syntax` flag. The flag rejects unknown values and is refused
together with `--daemon`, whose service has no such setting.

| Mode | Retained beside the AST |
| --- | --- |
| `off` (default) | nothing; the parser records nothing |
| `side-table` | every token with its trivia (wide layout) |
| `tree` | the full tree (wide layout) |
| `side-table-compact`, `tree-compact` | the same two in the compact layout |
| `trivia-only` | only trivia, keyed by the index of the token it precedes; no tokens, no nodes. A consumer re-lexes the shared source for tokens. |

The layouts:

- **Wide:** a private copy of the source. Each token entry is 32 bytes and
  holds the lexer's 16-byte `TokenKind`, both ends and its trivia range.
- **Compact:** shares the snapshot's source. Each token stores only its
  start, its first trivia piece and a one-byte kind tag. Every end is
  derived from the next start.

The `side-table` modes retain every token, and the wide one also copies the
source. They are therefore an upper bound on ADR-0099's fallback ("trivia in
a side table keyed by token, with the full tree materialized on demand").
`trivia-only` is that fallback's narrowest form.

The structure is retained in `Ast::syntax` and charged in the parsed
module's retained-charge accounting. Nothing downstream reads it.

## Round trip

`//crates/rue-parser:syntax-round-trip-test` reads its corpus as Buck
inputs: per-package filegroups of every directory holding `.rue` files, plus
the spec, UI and CLI case directories, whose TOML it parses for every
`source`, `main` and `aux_files` string. It checks that all five structures
write back byte for byte.

| Population | Sources | Clean | Lexer diagnostics | Parser diagnostics | No AST |
| --- | ---: | ---: | ---: | ---: | ---: |
| Repository `.rue` files | 1,962 | 1,962 | 0 | 0 | 0 |
| Sources embedded in case files | 9,303 | 8,789 | 149 | 358 | 7 |

The test fails if:

- any repository source has no structure;
- any directory cannot be read;
- the corpus falls below `MIN_REPOSITORY_SOURCES` (1,900) files or
  `MIN_CASE_SOURCES` (9,000) case sources. These floors leave slack below
  today's counts so that deleting a file does not fail an unrelated change;
- more than `MAX_NESTING_REJECTED_CASES` (7) case sources have no AST. Those
  are rejected by the nesting pre-scan before the grammar runs.

Each failure message names the constant to change.

For the wide tree, the test also walks the tree and checks that the parser's
records nest. For the shared-text modes (both compact layouts and
trivia-only), writing back proves only that the stored token and gap
boundaries tile the source text in order. It would not catch a trivia piece
given the wrong kind, or a wrong token tag.

## Method

Everything ran on one machine on 2026-12-13: an Apple M1 Max (10 cores, 32
GiB), macOS 27.0.1, target `aarch64-macos`.

**This is not the ADR-0071 reference regime.** That regime is x86-64 Linux
on GitHub-hosted `ubuntu-24.04`, and only CI collects it. The 250 ms target
and the 25 ms lex-and-parse planning budget belong to it, so any share of
them below is a local proportion, not a gate reading.

**Sources.**

- trunk: `e99413a99ec14745f91d9dac317dffb1da29851a`, crates tree
  `bea7b218d9f6b01d2a21544fd048c79cf55013d9`.
- branch: `cad66e7651bb34e4c0a0b2cc5b1ec60f75595ba7`, crates tree
  `6603f6695d1a82bf411897bfab63906a5423262f`. Every measured binary was
  built from this commit. Later commits change tests, one guard's signature
  (a refactor), and `--help` text; none of these touches the compile path.

All binaries were built with `--target-platforms //platforms:release`
(ThinLTO). The JSON lists their SHA-256.

| Binary | Built from | Used by |
| --- | --- | --- |
| `rue-trunk` | trunk `//crates/rue:rue` | the trunk row of every instrument except allocations |
| `rue-branch` | branch `//crates/rue:rue`, mode chosen with `--lossless-syntax` | instructions, footprint, fingerprints, spans, retained bytes |
| `rue-benchmark-trunk`, `rue-benchmark-branch` | `//crates/rue:rue-benchmark` (`--cfg=rue_benchmark_allocations`), with `--lossless-syntax` on the branch | allocation counts and work-counter digests |
| `rue-branch-env` | the branch plus the uncommitted patch below; mode from `RUE_MEASURE_LOSSLESS_SYNTAX` | the scaling runner only, which admits no compiler arguments |

The `rue-branch-env` patch, verbatim:

```diff
-    let mut lossless_syntax = rue_compiler::unstable::LosslessSyntaxMode::Off;
+    let mut lossless_syntax = std::env::var("RUE_MEASURE_LOSSLESS_SYNTAX").map_or(rue_compiler::unstable::LosslessSyntaxMode::Off, |value| value.parse().expect("valid measurement mode"));
```

**Instruments.**

1. **ADR-0071 scaling runner.** `rue-bench scaling` with
   `performance/scaling.toml`, changing only `target`. That covers the whole
   `fresh_source_to_native_v1` boundary at `-O3` for five workloads at every
   worker row. It ran in four rounds; each round runs every variant in turn,
   3 samples each, in the same fixed order every round (trunk, off,
   side-table, tree, side-table-compact, tree-compact, trivia-only). Order
   effects are therefore not controlled here; the peak-memory experiment
   below rotates the order. Deltas are taken within a round against `off` (the same
   binary with nothing built) and then summarised as the median of the four
   round deltas, with their range.
2. **Retired instructions, peak footprint and output SHA-256.**
   `/usr/bin/time -l rue --jobs 1 -O3`, 3 interleaved runs per cell.
3. **Span times.** `--time-passes`, 5 runs per cell.
4. **Allocations and work.** Allocation calls and requested bytes over the
   compile root, plus a SHA-256 of the full `compiler_work` object, from 2
   runs per cell. Allocation figures below are the median of the two runs.

**Load** (one-minute average):

| Phase | Load |
| --- | --- |
| Instruction runs | fell from 13.9 to 4.6 |
| Span runs | 1.7 to 4.6 |
| Allocation runs | started at 1.9 |
| Scaling rounds | 1.45 to 5.27 at the start of each pass (in the run log in the JSON) |

Retired instructions do not depend on load.

The first version of this note claimed that "the slow trunk samples were
the loaded first pass". That was wrong: in that run the slow trunk round was
the second. It is superseded by the four-round run here. In this run, round
4's trunk pass is 1.7 to 1.8 ms slower than its other rounds, so paired
deltas against `off` are used throughout.

**Correctness.**

- **Executables:** byte-identical SHA-256 across all seven variants, for all
  five workloads, in the two instruments that hash the output. Instrument 2
  hashed them itself, and the scaling runner recorded and verified
  `output_sha256` per sample; so did the peak-memory experiment below. The
  span and allocation runs do not record an output hash.
- **Work counters:** the `compiler_work` digest is the same for all seven
  variants and both runs of every workload in instrument 4, and for every
  one-worker sample in the runner.

## Results

### Lattice, one worker: source-and-parse band (ms)

| Variant | Round 1 | Round 2 | Round 3 | Round 4 | Pooled (12) ± MAD | Paired Δ vs `off`: median (range) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| trunk | 78.47 | 78.59 | 78.48 | 80.27 | 78.54 ± 0.10 | −0.10 (−0.41 … +1.41) |
| off | 78.88 | 78.65 | 78.61 | 78.85 | 78.77 ± 0.21 | — |
| side-table | 80.94 | 81.33 | 81.10 | 81.23 | 81.17 ± 0.22 | +2.43 (+2.06 … +2.67) |
| tree | 82.77 | 82.71 | 82.73 | 82.50 | 82.72 ± 0.24 | +3.98 (+3.64 … +4.12) |
| side-table-compact | 82.25 | 82.19 | 81.04 | 80.95 | 81.62 ± 0.70 | +2.90 (+2.09 … +3.54) |
| tree-compact | 82.57 | 82.15 | 83.14 | 82.38 | 82.48 ± 0.43 | +3.61 (+3.50 … +4.53) |
| trivia-only | 81.30 | 82.38 | 82.21 | 80.83 | 81.53 ± 0.83 | +3.01 (+1.98 … +3.73) |

The tree and the wide side table are stable across rounds (ranges of 0.27
and 0.39 ms); the other three modes vary by up to 1.55 ms between rounds. The span data below is tighter
(MAD at most 0.1 ms) and ranks the build costs differently from this band
for those three modes. Use it for comparisons between modes.

### Lattice, one worker: everything else

| Variant | Structure build (span) | Whole parser (span) | Retired instructions Δ vs `off` / vs trunk | Allocation calls Δ vs trunk | Requested bytes Δ vs trunk | Peak RSS Δ vs `off` (runner, paired) | Peak footprint Δ vs `off` (`time -l`) | Retained |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| trunk | — | 4.8 ms | −12.7M / — | — | — | +0.32 (+0.05 … +0.84) MiB | −2.28 MiB | 0 |
| off | — | 5.0 ms | — / +12.7M | +18 | −0.01 MB | — | — | 0 |
| side-table | 2.4 ms | 7.5 ms | +29.5M / +16.8M (+0.13%) | +1,168 | +8.96 MB (+0.46%) | +9.90 (+8.45 … +10.34) MiB | +8.69 MiB | 7.24 MiB |
| tree | 3.7 ms | 8.9 ms | +42.0M / +29.3M (+0.22%) | +2,425 | +13.52 MB (+0.69%) | +11.95 (+10.72 … +13.59) MiB | +11.14 MiB | 9.36 MiB |
| side-table-compact | 2.2 ms | 7.3 ms | +31.3M / +18.6M (+0.14%) | +1,738 | +2.61 MB (+0.13%) | +2.85 (+2.23 … +4.16) MiB | +1.49 MiB | 1.92 MiB |
| tree-compact | 3.4 ms | 8.6 ms | +45.5M / +32.8M (+0.25%) | +2,866 | +5.70 MB (+0.29%) | +5.42 (+2.70 … +7.70) MiB | +4.24 MiB | 3.41 MiB |
| trivia-only | 2.0 ms | 7.1 ms | +27.3M / +14.6M (+0.11%) | +1,910 | +2.42 MB (+0.12%) | +2.41 (+1.64 … +3.02) MiB | +1.81 MiB | 1.09 MiB |

Notes on the table:

- **Spans** are summed across the 165 files; every MAD is 0.1 ms or less.
- **Instructions** are medians of 3 runs, MAD at most 2.4 million on Lattice.
- **Allocations** are the median of 2 runs; runs within a cell differ by at
  most 275 calls across all workloads.
- **Retained** is the sum of `syntax_retained_bytes` over the 165 files, by
  capacity. Compact modes exclude the shared source, which the snapshot
  already owns.
- **Peak footprint** comes from `time -l`. At one worker, `off` and trunk
  differ by up to 3.1 MiB depending on the binary and instrument:
  - `time -l` with the committed binary: `off` is 2.28 MiB above trunk.
  - The runner with the environment-patched binary: `off` is 0.32 MiB below
    trunk.
  - The peak-memory experiment: the committed binary in `off` is +3.1 MiB
    above trunk, the environment-patched binary −0.3 MiB.

  These are one-worker figures. Differences of a few MiB between builds are
  not attributable to the source; see the peak-memory experiment.

### What the band contains, and the cost both ways

On Lattice, trunk's source-and-parse band (78.3 ms in `--time-passes`) is
mostly import discovery: reading files (39.3 ms), planning (26.8 ms) and
staging (16.5 ms); these spans nest. Lexing and parsing themselves are
`Parse_file`: 8.8 ms, of which 3.9 ms is the lexer and 4.8 ms the parser.

The full tree moves that band by +3.98 ms paired (+5.1%). Measured against
the parse itself it is much larger:

- **Whole parser:** 4.8 → 8.9 ms (+85%).
- **Lex and parse:** 8.8 → 13.0 ms (+48%).

The 25 ms planning budget is for lex and parse in the reference regime.
Locally, lex and parse is 8.8 ms on trunk and 13.0 ms with the tree.

### Instrumentation with the feature off

`off` builds nothing, yet its grammar time is above trunk on every workload:

| Workload | Grammar, trunk → off (ms) |
| --- | --- |
| Ruelex | 1.6 → 1.7 |
| Mosaic | 2.2 → 2.3 |
| Gazette | 2.7 → 2.8 |
| Harbor | 2.8 → 2.9 |
| Lattice | 3.5 → 3.7 |

That is +0.1 to +0.2 ms at the spans' 0.1 ms resolution, roughly 4 to 6% of
grammar time and up to 5% of parser time. Grammar time rises another 0.1 ms
with the tree on, from recording the nodes. Over the same runs, `off` retires 0.2 to 12.7 million *fewer*
instructions than trunk. The cause of a slower grammar with fewer retired
instructions was not isolated. In the band, `off` is within 0.4 ms of trunk
in three of four rounds; the trunk − `off` row above has a median of
−0.10 ms.

So `off` matches trunk for output and work, but not exactly for parser
time. Whether ~5% of grammar time with the feature off is acceptable, or the
instrumentation must compile out, is a question for the maintainers.

### Side table, tree and the compact layout

The build spans separate the modes cleanly. They are summed per workload,
and every MAD is 0.1 ms or less.

| Workload | side-table | tree | side-table-compact | tree-compact | trivia-only |
| --- | ---: | ---: | ---: | ---: | ---: |
| Ruelex | 1.1 | 1.7 | 1.0 | 1.5 | 1.0 |
| Mosaic | 1.5 | 2.3 | 1.4 | 2.1 | 1.3 |
| Gazette | 1.8 | 2.9 | 1.7 | 2.6 | 1.6 |
| Harbor | 1.9 | 3.0 | 1.7 | 2.7 | 1.6 |
| Lattice | 2.4 | 3.7 | 2.2 | 3.4 | 2.0 |

On every workload the side table costs 62 to 65% of the tree's build time.
Dropping the nodes therefore saves about a third of the build. The paired
band deltas for the two wide modes agree:

| Workload | side-table | tree | Ratio |
| --- | ---: | ---: | ---: |
| Ruelex | +1.18 ms | +1.87 ms | 0.63 |
| Mosaic | +1.59 ms | +2.73 ms | 0.58 |
| Gazette | +1.92 ms | +3.12 ms | 0.62 |
| Harbor | +2.02 ms | +3.23 ms | 0.63 |
| Lattice | +2.43 ms | +3.98 ms | 0.61 |

The compact layout saves another 0.1 to 0.3 ms of build, because it copies
no text. Trivia-only is the cheapest build on every workload (tied with
the compact side table on Ruelex).

### Scale curve (one worker; paired Δ vs `off`, median of four rounds)

Parse band, ms:

| Workload | Tokens | trunk band | tree | side-table | tree-compact | side-table-compact | trivia-only |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Ruelex | 69,254 | 24.27 | +1.87 | +1.18 | +1.64 | +1.10 | +1.15 |
| Mosaic | 97,879 | 40.77 | +2.73 | +1.59 | +2.45 | +1.42 | +1.44 |
| Gazette | 121,845 | 38.43 | +3.12 | +1.92 | +2.83 | +1.82 | +1.59 |
| Harbor | 132,291 | 51.64 | +3.23 | +2.02 | +2.77 | +1.78 | +1.56 |
| Lattice | 172,971 | 78.54 | +3.98 | +2.43 | +3.61 | +2.90 | +3.01 |

Peak RSS, MiB:

| Workload | tree | side-table | tree-compact | side-table-compact | trivia-only |
| --- | ---: | ---: | ---: | ---: | ---: |
| Ruelex | +4.60 | +3.30 | +1.48 | +0.72 | +0.66 |
| Mosaic | +6.10 | +5.52 | +2.22 | +1.91 | +0.87 |
| Gazette | +7.47 | +5.98 | +3.24 | +1.50 | +1.56 |
| Harbor | +7.32 | +6.04 | +2.30 | +1.60 | +1.10 |
| Lattice | +11.95 | +9.90 | +5.42 | +2.85 | +2.41 |

Retired instructions for the tree, against trunk, rise by +16.5 million
(Ruelex, +0.67%) to +36.0 million (Harbor, +0.32%):

| Workload | Tree vs trunk |
| --- | --- |
| Ruelex | +16.5M (+0.67%) |
| Mosaic | +23.3M (+0.41%) |
| Gazette | +35.8M (+0.44%) |
| Harbor | +36.0M (+0.32%) |
| Lattice | +29.3M (+0.22%) |

Requested bytes for the tree rise by +0.61% (Harbor) to +1.59% (Ruelex). For
the compact tree they rise by +0.26% (Harbor) to +0.68% (Ruelex).

### Whole-process time and automatic workers

Paired whole-process deltas against `off` are below this machine's noise
at both one and automatic workers. For Lattice at one worker, the four round
deltas for the tree are +2.19 to +5.64 ms. For trivia-only, one round is
+32.91 ms, from a single slow pass. Trunk − `off` itself ranges from −0.33
to +10.09 ms.

At automatic workers (10 here), Lattice's paired parse-band deltas are:

| Mode | Δ vs `off` |
| --- | --- |
| tree | +4.76 ms |
| tree-compact | +3.73 ms |
| side-table-compact | +2.94 ms |
| side-table | +2.87 ms |
| trivia-only | +2.40 ms |

### Peak memory at two or more workers

In the four-round run, every multi-worker Lattice sample from the
environment-patched binary sat at 462 to 490 MiB in every mode, `off`
included. Trunk sat mostly at 438 to 451 MiB, with occasional samples near
466 to 478 MiB. Paired `off` − trunk was therefore +23 to +29 MiB at 4, 8
and automatic workers. That is larger than the tree's own one-worker rise,
and Gazette and Harbor showed nothing like it.

A follow-up experiment found the cause. It used Lattice only, every worker
row, and 6 rounds of 4 samples per variant, with the variant order rotated
each round. Variants:

- **trunk.**
- **committed-off:** the committed branch binary, whose default is `off`.
- **env-off:** the environment-patched binary from the four-round run, set
  to `off`.
- **old-env-off:** the earlier environment-patched build from `d388a84c9`.

| Workers | trunk | committed-off | env-off | old-env-off |
| --- | --- | --- | --- | --- |
| one | 451.8 (0/24) | 454.9 (1/24) | 451.5 (0/24) | 453.7 (0/24) |
| two | 442.1 (4/24) | 445.7 (0/24) | 466.0 (24/24) | 438.9 (2/24) |
| four | 443.3 (5/24) | 446.3 (0/24) | 468.1 (24/24) | 443.5 (6/24) |
| eight | 448.5 (4/24) | 451.1 (0/24) | 473.2 (24/24) | 446.4 (1/24) |
| automatic | 447.4 (1/24) | 452.2 (0/24) | 472.7 (24/24) | 449.4 (3/24) |

Each cell is the median peak RSS in MiB, with the count of samples above 458
MiB in brackets. Every sample produced the same output executable. The
one-worker work digests were identical within each variant. At two or more
workers nearly every sample's digest differs (env-off: 95 distinct of 96),
because those counters depend on scheduling, as the runner documents.

The high band is a property of that one environment-patched build, not of
`off` mode:

- The committed binary has the same source minus one driver line. Run in
  `off`, it never entered the high band at two or more workers (0 of 96).
- The older environment-patched build entered it about as often as trunk:
  12 of 96 samples, against trunk's 14.

How often a build enters the high band varies by build: never for the
committed binary, about 13% of samples for trunk and the older build, and
every sample for the affected build.

Multi-worker peak RSS on this machine is therefore build-dependent:

- one build can sit about 25 MiB higher in every sample;
- among builds that do not, medians still spread from −3.2 to +4.8 MiB
  around trunk.

So multi-worker Lattice peak deltas against trunk from the four-round run
are not attributable to the source.

The four-round run's multi-worker mode deltas all come from the affected
build. At automatic workers, paired against `off`, they were:

| Mode | Median change vs `off` (range over rounds) |
| --- | --- |
| tree | +7.31 MiB |
| side-table | +5.67 MiB |
| side-table-compact | +2.91 MiB |
| tree-compact | +0.26 MiB (−2.1 … +4.3) |
| trivia-only | −1.53 MiB (−2.6 … +1.9) |

Whether those comparisons are valid when every sample sits in the high band
was not tested, so they should not be relied on. On Mosaic, automatic-worker
trivia-only is −0.02 MiB.

A cleaner automatic-worker reading comes from the committed binary run with
the real `--lossless-syntax` flag through `/usr/bin/time -l` instead of the
runner. That run used no `--jobs`, so automatic workers; 16 rounds; variant
order rotated each round; load 1.9 to 4.9; every output byte-identical.

| Variant | Median max RSS (range) | Change vs `off` | Change vs trunk |
| --- | --- | --- | --- |
| trunk | 446.4 (443–475) MiB | −5.02 | — |
| off | 451.4 (447–454) MiB | — | +5.02 |
| side-table | 458.5 (455–462) MiB | +7.06 | +12.08 |
| tree | 461.6 (457–465) MiB | +10.20 | +15.21 |
| side-table-compact | 453.0 (449–456) MiB | +1.62 | +6.63 |
| tree-compact | 453.8 (450–457) MiB | +2.38 | +7.39 |
| trivia-only | 451.2 (449–454) MiB | −0.20 | +4.82 |

This is a single build, measured outside the ADR-0071 runner. The +5.02 MiB
`off` − trunk offset matches the committed binary's offset in the rotation
experiment (+4.8 MiB at automatic workers). It lies within the spread
between builds observed above, and is not explained.

On the smaller programs, the four-round run's automatic-worker tree deltas
against `off` are +5.03 to +9.37 MiB.

### Retained-charge accounting

The structure is charged with its parsed module. A unit test
(`retained_syntax_is_charged_with_its_parsed_module`) pins the delta for
every mode.

The module reaches its one AST through two fields, and existing policy
charges aliases once per reachable field. The structure is therefore charged
twice, exactly as the AST's items are: about twice the retained bytes above
plus a per-file constant. For Lattice that is 18.7 MiB with the tree, 6.8
MiB with the compact tree and 2.2 MiB with trivia-only.

In a one-shot compile this charge never reaches a retention budget; the
identical work-counter digests include the retention counters. Under the
daemon, where parsed modules stay resident, it would count against the
retained-byte budget. That was not measured.

## ADR-0071 section 10 statement

- **Input dimensions:**
  - source bytes, from trivia classification and, in the wide layout, the
    copy;
  - tokens, from the token table and child references;
  - recorded productions, from nodes.

  On Lattice that is 0.95 MB, 172,971 tokens, 95,824 nodes and 89,035
  trivia pieces.
- **Time:** linear. Each record is pushed and popped once in the fold, each
  gap byte is scanned once, and span validation is one pass over the tokens.
- **Space per element:**

  | Element | Wide | Compact |
  | --- | ---: | ---: |
  | Token (entry plus its child reference) | 36 bytes (32 + 4) | 13 bytes (9 + 4) |
  | Node (record plus its child reference) | 16 bytes (12 + 4) | 9 bytes (5 + 4) |
  | Trivia piece | 12 bytes | 5 bytes |
  | Source text | a 1-byte-per-byte copy | shared |

  The side table drops the child reference and the nodes. Trivia-only
  retains 8 bytes per gap and 5 per piece.
- **Worst-case space shape:** a file made entirely of one-byte tokens with
  no trivia.

  | Structure | Retained size |
  | --- | --- |
  | Wide tree | about 37× the file, up to about 53× if every token were also a node |
  | Compact tree | about 13× (up to about 22×) |
  | Side table | 33× (wide) or 9× (compact) |
  | Trivia-only | close to zero, since there is no trivia |

  For trivia-only the adversary is the opposite shape: alternating one-byte
  tokens and one-byte gaps cost about 13 bytes per two source bytes.
- **Canonical owner:** the existing parse query (`compiler.parse-module`,
  via `syntax::parse_file`). The structure lives as long as the parsed
  module. There is no new query and no peer path.
- **Invalidation:** per file, the same as the parse. The mode is immutable
  session configuration, and a staged discovery parse is reused only under
  the same mode.
- **Whole-program scan or peer computation path:** neither for the tree,
  side tables or compact layouts. For trivia-only, `TriviaOnlyTable::write_text`
  re-lexes the shared source outside the parse query to recover tokens. That
  is a second lexing path, and any tool built on trivia-only would add
  re-lexing and re-parsing on demand.
- **Adversarial shapes:**
  - comment-heavy and whitespace-heavy files;
  - long left-deep operator chains: one node per operator. The write-back
    walk is iterative.
- **Counters:** each per-file parser completion event carries the mode,
  `syntax_nodes`, `syntax_trivia`, `syntax_retained_bytes` and
  `syntax_build_failures`. They are not in the benchmark JSON schema.
- **Expected effects:** cold, warm edit, memory and codegen, as in the
  tables above. Warm-edit cost is the edited file's share, by per-file
  ownership; it was not measured. Codegen: none.
  For trivia-only, add the consumer's on-demand re-lex (3.9 ms on Lattice
  if every file is re-lexed) and re-parse, which were not measured.

## Findings for the maintainers

- **Instrumentation with the feature off.** Grammar time rises by +0.1 to
  +0.2 ms (roughly 4 to 6%) with the instrumentation compiled in and nothing
  built. Is that
  acceptable, or must the instrumentation compile out?
- **`{ x, }` as a block body.** Trunk accepts `{ x, }` as the body of a bare
  `if`, `while` or `for` head, as in `if S { x, }`, because the reclaim rule
  also fires for a single shorthand field with a trailing comma. This
  prototype does not change which programs parse.
- **Alias charging.** The retained-charge alias policy charges the AST, and
  now the structure, twice per module.

## What remains unresolved

- **The reference regime.** None of these numbers comes from it. The runner
  needs an admitted mode argument or a build-time default to measure modes
  in CI.
- **Daemon residency and warm edits.** Neither was measured. The driver
  refuses `--lossless-syntax` with `--daemon`.
- **Compact-layout API.** Only the wide tree has a borrowed node and token
  API.
- **Corpus completeness.** The round-trip corpus is a hand-maintained list
  of filegroups. The test enforces floors, not completeness; this run
  covered all 1,962 repository files.
- **Automatic-worker peak memory in the ADR-0071 regime.** For the modes,
  the only runner reading at two or more workers on Lattice comes from the
  affected build. The single-build `time -l` reading above is the only clean
  one. Neither is a regime reading.
- **The committed binary's `off` offset.** Its peak at automatic workers is
  4.8 to 5.0 MiB above trunk's. Whether that is the source or build
  variation was not isolated.
- **Build-dependent peak memory.** One build of identical source sat about
  25 MiB higher at two or more workers in every sample, and builds also
  differ by a few MiB at one worker. Why was not isolated. Small multi-worker
  peak deltas against trunk need several builds to read.
- **Trivia-only consumers.** The cost of re-lexing and re-parsing for a
  consumer of the trivia-only table was not measured.
- **Raw runner data.** The raw run objects (about 2.5 MB each) are kept
  locally. The JSON lists their SHA-256 digests and every extracted sample.
