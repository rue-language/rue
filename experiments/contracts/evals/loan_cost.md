# What does a loan cost?

From `experiments/contracts` on x86-64 Linux, use a loan-capable frontend with GNU `objdump`, `cc` and a linker supporting `--wrap`. Omit `--keep` for a temporary build.

```sh
python3 evals/loan_cost.py --frontend /tmp/rue-native/stage3 --samples 9 --keep /tmp/loan-cost
objdump -d -Mintel /tmp/loan-cost/obj-Reading-loan.o
```

Each program fills a buffer with 32,761 sensor readings, then traverses the same slice 64 times. The 16 fields occupy 51 packed bytes. The sum uses only `sensor: u16` and `energy: u32`. Compare `score(xs[i])`, `score(borrow xs[i])` and the same calculation directly on `xs[i]`. A second workload scores a single `u8` with `fn score(r:u8)->u64 { u64(r) }` or its borrowed equivalent.

The script checks every checksum against Python. It disassembles both emitted objects, checking stride, load widths, call target, argument pushes and stack cleanup. The loan caller must pass the address directly. The packed path in the callee must read only the projected fields. These checks depend on the current private ABI, registers and function order. An intentional code generation change may require updating them.

| Element | Mode | Bytes read from slice per row | Argument bytes per call | `total` + `score` code bytes, obj / x64 |
|---|---|---:|---:|---:|
| Reading | Value | 51 | 128 | 217 / 217 |
| Reading | Loan | 6 | 8 | 204 / 183 |
| Reading | Direct | 6 | — | 154 / 147 |
| u8 | Value | 1 | 8 | 130 / 123 |
| u8 | Loan | 1 | 8 | 160 / 145 |
| u8 | Direct | 1 | — | 110 / 103 |

One byte in a buffer still takes a full argument word when passed by value. A loan saves no argument space for this case. Argument counts exclude the return address, frame and expression temporaries. Slice reads count operand widths, which differ from cache traffic.

The script prints one JSON row per variant. `text_bytes` covers the full object text section, including initialization and runtime. `total_bytes` and `score_bytes` measure the two functions individually. CPU times are medians after one warmup, with variants interleaved in a seeded order. `emit_us` covers the frontend invocation and output collection. `to_object_us` also includes writing the object or running the assembler for x64. Both include process startup and Python driver work. Linking is separate. `ns_per_row` measures traversal between two intercepted output markers, excluding setup, allocation, printing and teardown.

On one Xeon Platinum 8573C run with GCC 14.2 and nine samples, the value, loan and direct reading variants took **7.52, 4.56 and 3.32 ns/row** on obj and **8.94, 4.42 and 3.59 ns/row** on x64. Compiling through object generation took 2.17, 2.38 and 2.46 ms on obj and 8.81, 9.30 and 8.55 ms on x64. Timings vary by host. This workload gives little evidence for a compile-time advantage or a speedup on a single byte.
