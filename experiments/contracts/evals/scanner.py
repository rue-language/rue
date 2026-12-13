"""Compare the Rue token buffer and first diagnostic with a Python lexer."""
import argparse
from itertools import zip_longest
from pathlib import Path
import random
import re
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from ruex import Compiler


# Read the buffer only after all growth, including when scanning fails.
DRIVER = r"""
fn dump!(borrow out: Console, borrow tokens: [Token], i: u64) -> u64 no_panic {
    if i >= tokens.len() { return i; }
    let token = tokens[i];
    out.print!(token.kind);
    out.print!(token.start);
    out.print!(token.end);
    dump!(borrow out, borrow tokens, i + 1)
}

fn main!(borrow out: Console, borrow source: [u64]) -> u64 no_panic {
    let mut tokens: Buffer<Token> = [];
    let result = tokenize!(borrow source, inout tokens);
    let count = dump!(borrow out, borrow tokens, 0);
    match result {
        Lex.Done => { out.write!("Done\n"); 0 },
        Lex.InvalidByte(at) => { out.write!("InvalidByte\n"); out.print!(at); 0 },
        Lex.InvalidEscape(at) => { out.write!("InvalidEscape\n"); out.print!(at); 0 },
        Lex.Unterminated(at) => { out.write!("Unterminated\n"); out.print!(at); 0 }
    }
}
"""
PAIRS = {b"->": 259, b"==": 260, b"!=": 261, b"<=": 262, b">=": 263, b"=>": 264,
         b"&&": 265, b"||": 266, b"..": 267}
SINGLE = b"[]{}(),;:<>.+-*/%=!|?"
TOKEN = re.compile(rb'(?P<skip>[ \t\r\n]+|//[^\n]*)|(?P<word>[a-zA-Z_]\w*)|(?P<number>\d+)'
                   rb'|(?P<pair>->|==|!=|<=|>=|=>|&&|\|\||\.\.)|(?P<quote>")|(?P<single>.)')
SPECIAL = re.compile(rb'["\\]|[^\x20-\x7e]')


def reference(data):
    """Return the valid token triples and the diagnostic with its zero-based offset."""
    result = []
    i = 0
    while i < len(data):
        token = TOKEN.match(data, i)
        start, i = token.span()
        if token.lastgroup == "skip":
            continue
        if token.lastgroup == "word":
            kind = 256
        elif token.lastgroup == "number":
            kind = 257
        elif token.lastgroup == "quote":
            kind = 258
            while True:
                special = SPECIAL.search(data, i)
                if not special:
                    return result, ("Unterminated", start)
                i = special.end()
                if special.group() == b'"':
                    break
                if special.group() != b'\\':
                    return result, ("InvalidByte", i - 1)
                if i == len(data):
                    return result, ("InvalidEscape", i - 1)
                if data[i] not in b'nrt"\\':
                    return result, ("InvalidEscape", i)
                i += 1
        elif token.lastgroup == "pair":
            kind = PAIRS[token.group()]
        elif data[start] in SINGLE:
            kind = data[start]
        else:
            return result, ("InvalidByte", start)
        result.extend((kind, start, i))
    return result, ("Done",)


def corpus():
    yield from (b"", b"//", b" a123=456u64", b'"\\n\\t\\r\\\\\\""',
                b'abc "unterminated', b'abc "dangling\\', b'abc "bad\\q"',
                b'ab"raw\r"cd', b"//\r still a comment\nfoo", b"2/ /3", b"-->> --> != = =")
    # An escaped backslash followed by a raw invalid byte differs from a
    # backslash introducing an invalid escape.
    yield b'"\\\\\n"'
    yield b'"\\\n"'
    for byte in range(256):
        yield bytes([byte])
        yield b'prefix "\\' + bytes([byte]) + b'"'
    for folder in ("samples", "evals", "bootstrap", "native"):
        for path in sorted((ROOT / folder).glob("*.ruex")):
            yield path.read_bytes()
    # Exercise both long token scans and many reallocations.
    yield b" " * 500_000 + b"a"
    yield b"//" + b"z" * 500_000 + b'\n""'
    yield b'"' + b"\\n" * 250_000 + b'"'
    yield b"9" * 500_000
    yield b"_" * 500_000
    yield b"x " * 32_768 + b"?"
    rng = random.Random(314159)
    items = [SINGLE, b"aa_1", b"_0", b"92", b"//abc\xff\rccc\n", b"[]()", b'"{}"',
             b'"ab//c"', b" ", b"\t", b"\r", b"\n", *PAIRS]
    for _ in range(500):
        data = b"".join(rng.choice(items) for _ in range(30))
        yield data + (rng.randbytes(8) if rng.randrange(2) else b"")


def trial(compiler, work):
    source, binary = work / "scan.ruex", work / "scan"
    source.write_text((ROOT / "native/scan.ruex").read_text(encoding="utf-8") + DRIVER,
                      encoding="utf-8")
    compiler.build(source, binary, backend="x64")
    failed = tokens = 0
    for number, data in enumerate(corpus(), 1):
        triples, diagnostic = reference(data)
        run = subprocess.run([binary], input=data, capture_output=True, timeout=10)
        if run.returncode:
            raise RuntimeError((number, data[:80], run.returncode, run.stderr))
        expected = map(str, (*triples, *diagnostic))
        actual = run.stdout.decode("ascii").splitlines()
        for index, (want, got) in enumerate(zip_longest(expected, actual)):
            if want != got:
                raise RuntimeError((number, data[:80], "output index", index, "expected", want, "got", got))
        tokens += len(triples) // 3
        failed += diagnostic[0] != "Done"
    print(f"Matched {tokens} tokens over {number} inputs including {failed} lexical errors.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--frontend", type=Path, help="reuse a built experimental frontend")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as directory:
        trial(Compiler(directory, args.frontend), Path(directory))
