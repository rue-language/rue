#!/usr/bin/env python3
"""Compile and run every Rue code block of the agents' primer."""

import os
import pathlib
import re
import subprocess
import tempfile


def main():
    primer = pathlib.Path(os.environ["RUE_PRIMER"]).read_text(encoding="utf-8")
    blocks = re.findall(r"```rue\n(.*?)```", primer, re.S)
    assert blocks, "the primer has no rue code blocks"
    rue = os.environ["RUE_BINARY"]
    with tempfile.TemporaryDirectory(prefix="rue-primer-") as directory:
        for index, block in enumerate(blocks):
            source = pathlib.Path(directory) / "example{}.rue".format(index)
            source.write_text(block, encoding="utf-8")
            output = source.with_suffix("")
            built = subprocess.run([rue, str(source), "-o", str(output)], capture_output=True, text=True)
            assert built.returncode == 0, "primer example {} does not compile:\n{}\n{}".format(index, block, built.stderr)
            ran = subprocess.run([str(output)], capture_output=True, text=True)
            assert ran.returncode >= 0, "primer example {} crashed".format(index)
            if 'test "' in block:
                tested = subprocess.run([rue, "test", str(source)], capture_output=True, text=True)
                assert tested.returncode == 0, "primer example {} tests fail:\n{}{}".format(index, tested.stdout, tested.stderr)


if __name__ == "__main__":
    main()
