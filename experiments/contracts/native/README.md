# Native compiler in experimental Rue

[Rebuild the compiler](../README.md#rebuild-the-compiler) from `experiments/contracts`. The native compiler accepts a complete experimental Rue file. It parses, type checks, verifies contracts, specializes generic functions and emits ELF64 relocatable objects or GNU assembly. It can compile its own [combined source](../rebuild.py) or any sample with a checked entry point.

```sh
python3 rebuild.py --frontend /tmp/ruex --object --out /tmp/rue-native
/tmp/rue-native/stage3 check samples/divide.ruex
/tmp/rue-native/stage3 contracts samples/divide.ruex
/tmp/rue-native/stage3 obj samples/divide.ruex > /tmp/divide.o &&
    cc /tmp/divide.o stream.c -o /tmp/divide
printf '84/2' | /tmp/divide
```

The command prints 42. A non-stream program supplies its own main and links without `stream.c`. Check the translation status before using its output. A failed translation writes a diagnostic to stdout and exits 1. For instance, `check samples/rejected.ruex` reports `error 402 at byte 52, divisor may be zero`. The offset is zero-based.

### What rebuild means

1. The original Rue seed emits assembly for stage 1. The system toolchain assembles it and links a [file and argument adapter](frontend.c). A previous native compiler can also start a rebuild. With `--object-seed` it emits the first compiler object directly.
2. Each native generation reads the same source. With `--object` or `--object-seed` the compiler writes a relocatable object and the system toolchain links it with the same adapter. The default rebuild uses the assembly emitter and system assembler for every generation.
3. All three native compilers must emit identical code in the chosen format. The last two executables must be byte-identical. Each compiler must agree with its seed on its own public contracts. `report.json` records sizes, hashes, stage timings and the result.
4. The [assembly tests](../test_rebuild.py) and [object tests](../test_object.py) translate with an empty PATH, start another rebuild from stage 3 and change compiler source to test whether the changes take effect.

The language additions live in this compiler. Try `/tmp/rue-native/stage3 check applications/ppm/gray.ruex`, then `/tmp/rue-native/stage3 flow applications/ppm/gray.ruex`. The `flow FILE` mode [exports](flow.ruex) the checked program as normalized, typed JSON for [independent Lean execution](../formal/flow/README.md). Use the native compiler to check new programs. Its own source still fits the common bootstrap subset.

For [verified calls](../formal/link/README.md), use `call-core FILE NAME` for the checked body or `call-plan FILE NAME` for its candidate word code. Each command exports one pure `no_panic` function, leaving calls intact. The [linker](../formal/link/compose.py) collects dependencies and checks their definitions separately.

With no arguments the compiler reads stdin and writes assembly. File modes include `check`, `contracts`, `specs`, `instances`, `asm` and `obj`. The modes `export FILE NAME` and `export-obj FILE NAME` export a checked scalar signature for the verification harness. Use `core FILE NAME` to export a checked, call-free [scalar expression](IR.md#checked-scalar-export) for [Lean replay](../formal/README.md). The `plan FILE NAME` mode emits a raw [candidate word program](IR.md#word-code) for [independent proof replay](../formal/CARRY.md). Treat these bytes as untrusted until replay succeeds. The adapter supplies file bytes in the stream ABI, with a mode word above 255, an export-name length and optional name bytes before the source. The input limit is 16 MiB. The adapter contains no language parser, verifier or code generator.

### Nested data and layout inspection

Run `stage3 layout FILE` for a checked table of declarations and packed byte widths. `stage3 data FILE` also exports the body of each function in the [executable data subset](../formal/data/README.md). `stage3 scan-plan FILE NAME` emits the checked shape of a byte search for validation in Lean. Each command first checks the source.

[Layout](layout.ruex) caches two sizes per type. Value arguments copy logical words. A [scoped loan](../formal/data/LOANS.md) passes one private address word. Public C exports reject borrowed parameters. Arrays, slices and buffers use the packed byte stride. [The IR guide](IR.md#physical-storage) describes the address calculation. A whole value may have up to 17 logical slots across 32 levels of named types.

In `contracts` output, a borrowed value parameter wraps its type as `{"borrowed_value": …}`. A `u64` field keeps the original `[name,lo,hi]` representation. Other fields use `[name,type,lo,hi]`. A repeated nested declaration can use `{"ref":"Name"}` after the definition has appeared in that function's contract. This bounds output growth for shared payload trees. Standalone types and direct enum-to-record edges retain their seed-compatible forms.

### Direct objects

The [object driver](object.ruex) shares the checked tree, specialization planner and frame layout calculations with the assembly printer. The two paths implement expression lowering separately. The direct path never parses assembly. [Instructions](obj_code.ruex) become fragments of up to eight bytes. Forward branches retain the index of a displacement to fill when the destination becomes known. A second pass resolves calls against private labels and collects relocations. All fixups finish before the first byte of the ELF header is written.

[elf.ruex](elf.ruex) writes a little-endian x86-64 `ET_REL` file. The public wrapper at offset zero defines `main`, `rue_stream` or `rue_apply`. The generated [runtime](obj_runtime.ruex) contains private helpers for checked arithmetic, output and optional buffer allocation. Runtime messages follow their instructions in `.text`. String literals from the application go in `.rodata`. RIP-relative references use `R_X86_64_PC32`, external calls use `R_X86_64_PLT32`, and libc stream addresses use `R_X86_64_GOTPCREL`. The object requests a non-executable stack. Its symbol and section names share one string table.

```sh
readelf -W -h -S -r -s /tmp/divide.o
python3 bench.py --frontend /tmp/ruex --object
python3 evals/conformance.py --frontend /tmp/ruex --object
```

Code and literal data together must fit in 2,147,483,647 bytes. The fragment buffer and compiler arena can exhaust memory well before that limit. There is no linker, optimizer, debug information or cross-target support in this backend. Keep the assembly printer for inspection and behavioral comparisons.

### How the passes fit

[The driver](driver.ruex) obtains tokens and declaration spans as described below. [module.ruex](module.ruex) builds the name index, parses signatures and checks one body at a time. [body.ruex](body.ruex) builds a [postorder tree](IR.md), [resolve.ruex](resolve.ruex) checks nominal types, effects and access conflicts, and [verify.ruex](verify.ruex) applies interval and path proofs. [specs.ruex](specs.ruex) checks each isolated reference program. The self-built compiler exposes the byte ranges, contracts and native entry points that the Python verification driver uses to run the actual comparisons.

The [specialization plan](asm_plan.ruex) counts nominal instantiations and then shares equal native layouts. [assembly.ruex](assembly.ruex) drives stack-based code generation, the C ABI entry points and the [runtime printer](asm_runtime.ruex). Executables retain arithmetic checks. The panic path flushes previous output, reports the failure and exits 101 without unwinding.

**Trust and limits.** The native compiler depends on the initial seed or a prior executable, the file adapter, linker, libc and operating system. Building the adapter from C and translating generated assembly still require the system toolchain. The rebuild script orders modules, compares artifacts and invokes tools. It never lowers Rue expressions. C remains in the file and stream adapters and verification harnesses. No C program is generated along the native path. The [checked compiler passes](PANIC.md) include the contract verifier itself. Unmarked functions can still trap on a compiler bug. It is single-file, single-threaded and targets Linux x86-64. A fixed point alone cannot detect a shared compiler error. See [conformance testing](../evals/README.md#native-compiler-conformance) for the independent checks.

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
