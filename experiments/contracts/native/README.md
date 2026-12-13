# Native compiler in experimental Rue

The first executable is an outline tool. It uses the new scanner and first parsing pass to list declarations in order. Run these commands from `experiments/contracts`, with the frontend from the [guide](../README.md).

```sh
python3 native.py --frontend /tmp/ruex -o /tmp/rue-outline
/tmp/rue-outline < samples/outdegree.ruex
```

This prints `struct Edge`, `fn outdegree` and `fn main` on successive lines. A lexical error, unmatched delimiter or invalid declaration header stops the command with exit 1 and a zero-based byte position. No partial outline is printed. The tool discovers boundaries and checks header shape. Type checking and validation of body expressions still belong to the seed frontend.

[The driver](../native.py) concatenates the sources in order and invokes the full frontend. The language code performs all source processing.

1. [scan.ruex](scan.ruex) reads a borrowed input byte slice, appending tokens to a caller-owned buffer. Each token has a kind and a half-open byte span. Reallocation preserves offsets, and no token stores a pointer into the input.
2. [delimiters.ruex](delimiters.ruex) receives read-only tokens and an exclusive pairing buffer. Open delimiters form a stack through their entries. A matching closer replaces the previous link with a permanent pairing and receives the matching open position. This pass handles nested parentheses, brackets and braces without allocating a frame per delimiter.
3. [declarations.ruex](declarations.ruex) borrows the tokens and completed pairs. It recognizes struct, enum and function declarations, finds each signature and skips the corresponding body in constant time using the pair at the opening brace. It appends [declaration spans](model.ruex) to a third buffer.
4. [index.ruex](index.ruex) owns all three buffers and displays the result through borrowed views. Every function declares `no_panic`. The scanner returns `Lex.Done`, `Lex.InvalidByte(at)`, `Lex.InvalidEscape(at)` or `Lex.Unterminated(at)`, with zero-based byte positions. The delimiter and declaration passes return `Pairing` and `Indexing` with zero-based token positions on failure. The command resolves those positions to byte offsets for display.

The tests compare the tool's outline of itself with the definitions recognized by the full frontend. They also compare malformed input behavior on host Rue, x64 and the independent interpreter. The [scanner evaluation](../evals/scanner.py) compares every token and first diagnostic against an independent Python lexer.
