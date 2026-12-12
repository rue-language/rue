"""Share one freshly bootstrapped frontend per test process, never test outputs."""
import atexit
from functools import cache
import tempfile

from ruex import Compiler


@cache
def frontend():
    work = tempfile.TemporaryDirectory(prefix="ruex-test-frontend-")
    atexit.register(work.cleanup)
    return Compiler(work.name).frontend


def compiler_for_tests(work):
    return Compiler(work, frontend=frontend())
