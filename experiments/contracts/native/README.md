# Native compiler in experimental Rue

[Rebuild the compiler](../README.md#rebuild-the-compiler) from `experiments/contracts`. The native compiler accepts a complete experimental Rue file. It parses, type checks, verifies contracts, specializes generic functions and emits GNU assembly. It can compile its own [combined source](../rebuild.py) or any sample with a checked entry point.

```sh
python3 rebuild.py --frontend /tmp/ruex --out /tmp/rue-native
/tmp/rue-native/stage3 check samples/divide.ruex
/tmp/rue-native/stage3 contracts samples/divide.ruex
/tmp/rue-native/stage3 asm samples/divide.ruex > /tmp/divide.s
cc /tmp/divide.s stream.c -o /tmp/divide
printf '84/2' | /tmp/divide
```

The command prints 42. A non-stream program supplies its own main and links without `stream.c`. Check the translation status before assembling its output. A failed translation writes a diagnostic to stdout and exits 1. For instance, `check samples/rejected.ruex` reports `error 402 at byte 52, divisor may be zero`. The offset is zero-based.

### What rebuild means

1. The seed compiles the checked experimental source to assembly. The system toolchain assembles it and links a [file and argument adapter](frontend.c). This produces stage 1.
2. Stage 1 reads the same source through stdin and emits assembly with its own backend. That assembly and the same adapter produce stage 2. Stage 2 then builds stage 3.
3. All three native generations must emit identical assembly. The last two executables must be byte-identical. The build also checks the public contracts for every compiler function against the input compiler. `report.json` contains the sizes, hashes, stage timings and result.
4. [Tests](../test_rebuild.py) translate the compiler with an empty PATH, start another rebuild from stage 3 and change the text of one diagnostic in the compiler source. Only the rebuilt program should report the changed wording.

With no arguments, the compiler reads source from stdin. File modes are `check`, `contracts`, `specs`, `instances`, `asm` and `export FILE NAME`. The last exports a checked scalar function for the sweep harness. The adapter supplies the file bytes in the stream ABI with a mode word above 255, an export-name length and optional name bytes before the source. The input limit is 16 MiB. The adapter contains no language parser, verifier or code generator.

### How the passes fit

[The driver](driver.ruex) obtains tokens and declaration spans as described below. [module.ruex](module.ruex) builds the name index, parses signatures and checks one body at a time. [body.ruex](body.ruex) builds a [postorder tree](IR.md), [resolve.ruex](resolve.ruex) checks nominal types, effects and access conflicts, and [verify.ruex](verify.ruex) applies interval and path proofs. [specs.ruex](specs.ruex) checks each isolated reference program. The self-built compiler exposes the byte ranges, contracts and native entry points that the Python verification driver uses to run the actual comparisons.

The [specialization plan](asm_plan.ruex) counts nominal instantiations and then shares equal native layouts. [assembly.ruex](assembly.ruex) drives stack-based code generation, the C ABI entry points and the [runtime printer](asm_runtime.ruex). Executables retain arithmetic checks. The panic path flushes previous output, reports the failure and exits 101 without unwinding.

**Trust and limits.** The native compiler depends on the initial seed or a prior executable, the file adapter, assembler, linker, libc and operating system. The rebuild script orders modules, compares artifacts and invokes tools. It never lowers Rue expressions. C remains in the file and stream adapters and verification harnesses. No C program is generated along the native path. The compiler itself contains unmarked functions which can trap on a compiler bug. It is single-file, single-threaded and targets Linux x86-64. A fixed point alone cannot detect a shared compiler error. See [conformance testing](../evals/README.md#native-compiler-conformance) for the independent checks.

## Scanner and declaration index

The first executable was an outline tool. It uses the new scanner and first parsing pass to list declarations in order. Run these commands from `experiments/contracts`, with the frontend from the [guide](../README.md).

```sh
python3 native.py --frontend /tmp/ruex -o /tmp/rue-outline
/tmp/rue-outline < samples/outdegree.ruex
```

This prints `struct Edge`, `fn outdegree` and `fn main` on successive lines. A lexical error, unmatched delimiter or invalid declaration header stops the command with exit 1 and a zero-based byte position. No partial outline is printed. The tool discovers boundaries and checks header shape. The standalone outline skips body validation. The full compiler performs it after indexing.

[The driver](../native.py) concatenates the sources in order and invokes the full frontend. The language code performs all source processing.

1. [scan.ruex](scan.ruex) reads a borrowed input byte slice, appending tokens to a caller-owned buffer. Each token has a kind and a half-open byte span. Reallocation preserves offsets, and no token stores a pointer into the input.
2. [delimiters.ruex](delimiters.ruex) receives read-only tokens and an exclusive pairing buffer. Open delimiters form a stack through their entries. A matching closer replaces the previous link with a permanent pairing and receives the matching open position. This pass handles nested parentheses, brackets and braces without allocating a frame per delimiter.
3. [declarations.ruex](declarations.ruex) borrows the tokens and completed pairs. It recognizes struct, enum and function declarations, finds each signature and skips the corresponding body in constant time using the pair at the opening brace. It appends [declaration spans](model.ruex) to a third buffer.
4. [index.ruex](index.ruex) owns all three buffers and displays the result through borrowed views. Every function in the standalone outline declares `no_panic`. The scanner returns `Lex.Done`, `Lex.InvalidByte(at)`, `Lex.InvalidEscape(at)` or `Lex.Unterminated(at)`, with zero-based byte positions. The delimiter and declaration passes return `Pairing` and `Indexing` with zero-based token positions on failure. The command resolves those positions to byte offsets for display.

The tests compare the tool's outline of itself with the definitions recognized by the full frontend. They also compare malformed input behavior on host Rue, x64 and the independent interpreter. The [scanner evaluation](../evals/scanner.py) compares every token and first diagnostic against an independent Python lexer.
