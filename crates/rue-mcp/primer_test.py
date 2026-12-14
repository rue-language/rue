#!/usr/bin/env python3
"""Compile and run every Rue code block of the agents' primer."""

import os
import pathlib
import re
import subprocess
import tempfile

# The exit status of each primer example, in order. A panic or a wrong
# answer fails the test, not just a crash.
EXPECTED_EXITS = [12, 3, 12]

# Rust habits the primer says Rue rejects, each with a fragment of the
# diagnostic it must fail with, so the primer cannot drift from the language.
MUST_NOT_COMPILE = {
    "path separator": ("enum C { A }\nfn main() -> i32 { let c = C::A; 0 }", "found '::'"),
    "struct variant": ("enum S { R { w: i32 } }\nfn main() -> i32 { 0 }", "found '{'"),
    "impl block": ("struct P { x: i32 }\nimpl P { fn get(borrow self) -> i32 { self.x } }\nfn main() -> i32 { 0 }", "found 'impl'"),
    "as cast": ("fn main() -> i32 { let x: i64 = 3; x as i32 }", "no 'as' cast"),
    "tuple": ("fn main() -> i32 { let t = (1, 2); 0 }", "found ','"),
    "range": ("fn main() -> i32 { let mut s = 0; for x in 0..3 { s += x; } s }", "E0011"),
    "angle generics": ("fn id<T>(x: T) -> T { x }\nfn main() -> i32 { id(1) }", "found '<'"),
    "closure": ("fn main() -> i32 { let f = |x: i32| x + 1; 0 }", "found '|'"),
    "if let": ("enum O { S(i32), N }\nfn main() -> i32 { let o = O.S(1); if let O.S(v) = o { v } else { 0 } }", "found 'let'"),
    "or-pattern": ("enum C { A, B }\nfn main() -> i32 { match C.A { C.A | C.B => 1 } }", "found '|'"),
    "method before field": ("struct P { fn get(borrow self) -> i32 { self.x } x: i32 }\nfn main() -> i32 { 0 }", "fields must precede methods"),
    "semicolon after item": ("struct P { x: i32 };\nfn main() -> i32 { 0 }", "found ';'"),
    "reference": ("fn f(x: &i32) -> i32 { 0 }\nfn main() -> i32 { 0 }", "found '&'"),
    "reserved word": ("fn main() -> i32 { let type = 1; type }", "found type 'type'"),
}


def main():
    primer = pathlib.Path(os.environ["RUE_PRIMER"]).read_text(encoding="utf-8")
    blocks = re.findall(r"```rue\n(.*?)```", primer, re.S)
    assert len(blocks) == len(EXPECTED_EXITS), "update EXPECTED_EXITS: the primer has {} rue blocks".format(len(blocks))
    rue = os.environ["RUE_BINARY"]
    with tempfile.TemporaryDirectory(prefix="rue-primer-") as directory:
        for index, block in enumerate(blocks):
            source = pathlib.Path(directory) / "example{}.rue".format(index)
            source.write_text(block, encoding="utf-8")
            output = source.with_suffix("")
            built = subprocess.run([rue, str(source), "-o", str(output)], capture_output=True, text=True)
            assert built.returncode == 0, "primer example {} does not compile:\n{}\n{}".format(index, block, built.stderr)
            ran = subprocess.run([str(output)], capture_output=True, text=True)
            assert ran.returncode == EXPECTED_EXITS[index], "primer example {} exited {}, expected {}:\n{}".format(
                index, ran.returncode, EXPECTED_EXITS[index], ran.stderr)
            if 'test "' in block:
                tested = subprocess.run([rue, "test", str(source)], capture_output=True, text=True)
                assert tested.returncode == 0, "primer example {} tests fail:\n{}{}".format(index, tested.stdout, tested.stderr)
        for habit, (source_text, expected) in MUST_NOT_COMPILE.items():
            source = pathlib.Path(directory) / "rejected.rue"
            source.write_text(source_text + "\n", encoding="utf-8")
            built = subprocess.run([rue, str(source), "-o", str(source.with_suffix(""))], capture_output=True, text=True)
            # The expected diagnostic, so a snippet cannot fail for an
            # unrelated reason and still pass.
            assert built.returncode != 0 and expected in built.stderr, "{} did not fail with {!r}:\n{}\n{}".format(
                habit, expected, source_text, built.stderr)


if __name__ == "__main__":
    main()
