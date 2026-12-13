"""Compile and execute ELF objects independently of the assembler path."""
from hashlib import sha256
from pathlib import Path
import platform
import shutil
import subprocess
import tempfile
import unittest

import evidence
import rebuild
from ruex import Compiler, HERE
from testing import compiler_for_tests


@unittest.skipUnless(platform.system() == "Linux" and platform.machine() == "x86_64"
                     and shutil.which("cc") and shutil.which("nm"), "requires Linux x64, cc and nm")
class ObjectCompiler(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        temp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(temp.cleanup)
        cls.work = Path(temp.name)
        cls.out = cls.work / "native"
        cls.seed = compiler_for_tests(cls.work)
        cls.report = rebuild.build(cls.seed, cls.out, objects=True)
        cls.compiler = Compiler(cls.work, cls.out / "stage3", verification_backend="obj")
        cls.source = cls.work / "source.ruex"

    def test_no_assembler_during_translation(self):
        source = self.out / "compiler.ruex"
        obj = (self.out / "stage2.o").read_bytes()
        self.assertEqual(sha256(obj).hexdigest(), self.report["object_sha256"])
        for n in (1, 2, 3):
            run = subprocess.run([self.out / f"stage{n}", "obj", source], cwd=self.work,
                                 env={"PATH": ""}, capture_output=True, timeout=10, check=True)
            self.assertEqual(run.stderr, b"")
            self.assertEqual(run.stdout, obj)
        again = rebuild.build(self.compiler, self.work / "again", object_seed=True)
        self.assertEqual(again["object_sha256"], self.report["object_sha256"])
        self.assertEqual(again["binary_sha256"], self.report["binary_sha256"])
        self.assertFalse(list((self.work / "again").glob("*.s")))
        with self.assertRaises(RuntimeError):
            rebuild.build(self.compiler, self.out, objects=True)

    def test_checked_frontier(self):
        contracts = self.compiler.interface(self.out / "compiler.ruex")
        for name in ("lookup", "decimal", "name_index", "verify", "proof_visit", "guard_from_end",
                     "proof_product", "proof_arith", "explain", "obj_here", "obj_patch",
                     "obj_runtime", "obj_finish", "elf_write", "elf_text"):
            self.assertTrue(contracts[name]["no_panic"], name)

    def test_encoder_defects_fail_before_emission(self):
        # Out-of-range opcodes and missing arithmetic guards are caught
        # when compiling the compiler, even in an unmarked caller.
        src = rebuild.source_bytes()
        for old, new, code in [
            (b"let prologue = x4!(inout code, 85,", b"let prologue = x4!(inout code, 256,", 405),
            (b"if x > 18446744073709551615 / y { return proof_error(at, 400); }", b"", 400),
        ]:
            self.assertEqual(src.count(old), 1)
            self.source.write_bytes(src.replace(old, new))
            for frontend in (self.seed.frontend, self.compiler.frontend):
                run = subprocess.run([frontend, "check", self.source], capture_output=True, timeout=10)
                self.assertEqual(run.returncode, 1)
                if frontend == self.compiler.frontend:
                    self.assertTrue(run.stdout.startswith(f"error {code} ".encode()), run.stdout[:200])

        # A missing target is a different kind of bug. The malformed
        # compiler builds, but must reject its unresolved output cleanly.
        marker = b"let result = obj_call!(inout code, id * 18);"
        self.assertEqual(src.count(marker), 1)
        self.source.write_bytes(src.replace(marker, b"let result = obj_call!(inout code, 999999);"))
        obj = self.work / "mutant.o"
        obj.write_bytes(self.compiler.object_bytes(self.source))
        mutant = self.work / "mutant"
        rebuild.link_object(obj, self.out / "adapter.o", mutant)
        run = subprocess.run([mutant, "obj", HERE / "samples/seconds.ruex"],
                             capture_output=True, timeout=10)
        self.assertEqual((run.returncode, run.stdout, run.stderr),
                         (1, b"error 501 at byte 0, cannot resolve object layout\n", b""))

    @unittest.skipUnless(shutil.which("readelf"), "needs binutils readelf")
    def test_elf_structure(self):
        obj = self.out / "stage3.o"
        report = subprocess.run(["readelf", "-W", "-hSrWs", obj], check=True,
                                capture_output=True, text=True, env={"LC_ALL": "C"})
        self.assertEqual(report.stderr, "")
        self.assertIn("REL (Relocatable file)", report.stdout)
        self.assertRegex(report.stdout, r"\.text +PROGBITS .* AX ")
        self.assertRegex(report.stdout, r"\.rodata +PROGBITS .* A ")
        self.assertRegex(report.stdout, r"FUNC +GLOBAL +DEFAULT +1 rue_stream")
        for detail in (".note.GNU-stack", "R_X86_64_PLT32", "R_X86_64_GOTPCREL", "R_X86_64_PC32"):
            self.assertIn(detail, report.stdout)
        segments = subprocess.check_output(["readelf", "-Wl", self.compiler.frontend], text=True)
        self.assertRegex(segments, r"GNU_STACK .* RW ")
        self.assertNotIn(" RWE ", segments)

    def compare(self, path, inputs):
        observations = []
        for backend in ("x64", "obj"):
            binary = self.work / backend
            self.compiler.build(path, binary, backend)
            for data in inputs:
                run = subprocess.run([binary], input=data, capture_output=True, timeout=8)
                self.assertGreaterEqual(run.returncode, 0)
                observations.append((run.returncode, run.stdout, run.stderr))
        self.assertEqual(observations[:len(inputs)], observations[len(inputs):])
        return observations[:len(inputs)]

    def test_samples(self):
        for path in sorted((HERE / "samples").glob("*.ruex")):
            if path.name == "rejected.ruex":
                continue
            with self.subTest(source=path.name):
                self.compare(path, [b"", b"84/2", b"%41\r\n\x80\0", bytes(range(256))])

    def test_errors_before_any_binary_output(self):
        for source in ("fn main()->u64 no_panic {1/0}", "fn library()->u64 {1}", "@"):
            self.source.write_text(source)
            for mode in ("obj", "asm"):
                run = subprocess.run([self.compiler.frontend, mode, self.source], capture_output=True)
                self.assertEqual(run.returncode, 1)
                self.assertRegex(run.stdout, rb"^error [0-9]+ at byte [0-9]+, .+\n$")
                if mode == "obj":
                    first = run.stdout
                else:
                    self.assertEqual(run.stdout, first)

    def test_binary_literals_and_panic_order(self):
        for expression, reason in [
            ("18446744073709551615 + 1", "integer overflow"), ("0 - 1", "integer overflow"),
            ("9223372036854775808 * 2", "integer overflow"), ("1 / 0", "division by zero"),
            ("1 % 0", "division by zero"), ("xs[18446744073709551615]", "index out of bounds")
        ]:
            with open(self.source, "w") as f:
                f.write(r'''fn main!(borrow out:Console)->u64 {
                    let xs:[u64] = [1];
                    out.write!(""); out.write!("A"); out.write!("B"); out.write!("C");
                    out.write!("\n\t\r\\\""); out.write!(0); out.write!(255);
                ''' + expression + " }")
            expected = (101, b'ABC\n\t\r\\"\0\xff', f"error: {reason}\n".encode())
            self.assertEqual(self.compare(self.source, [b""]), [expected])

    def test_wide_values_growth_and_count(self):
        fields = ", ".join(f"x{i}:u64 < 16" for i in range(16))
        values = ", ".join(f"x{i}:{i}" for i in range(16))
        self.source.write_text("struct Wide { " + fields + " }" + """
enum Tagged { Empty, Full(Wide) }
fn id<T>(x:T)->T no_panic { x }
fn grow!(inout xs:Buffer<Tagged>, value:Tagged, n:u64)->u64 no_panic {
    if n == 0 { return 0; }
    xs.push!(value);
    grow!(inout xs, value, n - 1)
}
fn main()->u64 no_panic {
    let mut xs:Buffer<Tagged> = [];
    let v = id(Tagged.Full(Wide { """ + values + """ }));
    let grown = grow!(inout xs, v, 100001);
    let n = xs.len();
    if n == 0 { return 0; }
    let last = n - 1;
    xs.push!(Tagged.Empty);
    xs.set!(last, v);
    let a:[u64] = [0, 1, 2, 3];
    match id(xs[last]) {
        Tagged.Empty => { 0 },
        Tagged.Full(w) => { id(w).x15 + a.count_where(|x| x > 1) }
    }
}
""")
        self.assertEqual(self.compare(self.source, [b""]), [(0, b"17\n", b"")])

    def test_spec_transcripts_and_mutation(self):
        specs = {}
        for source in (HERE / "samples/seconds.ruex", HERE / "samples/lines.ruex"):
            asm = evidence.run(Compiler(self.work, self.compiler.frontend), source)
            obj = evidence.run(self.compiler, source, asm["spec_set_sha256"])
            self.assertEqual(obj["status"], "equal")
            specs[source.name] = obj["spec_set_sha256"]
            self.assertEqual(obj["checks"][0]["backend"], "obj")
            self.assertEqual(obj["checks"][0]["actual_sha256"], asm["checks"][0]["actual_sha256"])
        lines = HERE / "samples/lines.ruex"
        self.source.write_text(lines.read_text().replace("i + 2", "i + 1"))
        bad = evidence.run(self.compiler, self.source, specs[lines.name])
        self.assertEqual(bad["status"], "different")
        self.assertEqual(bad["checks"][0]["first"]["input_hex"], "0d0a")
