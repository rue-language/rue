# Borrow one value for a call

A reader of a single event used to have two choices. It could take a copy of the event, or take the entire slice and an index. Now the caller can lend a specific element. The reader gets access to that value alone. The caller keeps ownership.

```rue
struct Sample { channel: u8, reading: u16 }
struct Readings { before: u16, after: u16 }

fn read(borrow n: u16) -> u16 no_panic { n }

fn inspect(borrow s: Sample) -> u16 no_panic {
    read(borrow s.reading)
}

fn observe(a: u16, b: u16) -> Readings no_panic {
    let mut log: Buffer<Sample> = [];
    log.push!(Sample { channel: u8(7), reading: a });
    let saved = inspect(borrow log[0]);
    log.set!(0, Sample { channel: u8(7), reading: b });
    Readings { before: saved, after: inspect(borrow log[0]) }
}
```

The [source](examples/observe.ruex) uses a reborrow of a small number to expose both address calculations. In everyday code `inspect` could just return `s.reading`.

Run from `experiments/contracts` with Lean 4.33.1 and Lake.

```sh
python3 formal/data/check_data.py formal/data/examples/observe.ruex \
    --entry observe --args '[65535,1]'
```

Expect `["record","Readings",[65535,1]]` and bytes `[255,255,1,0]`. Move the first read past the replacement by using `before: inspect(borrow log[0])` in a copy. It still type checks and both interpreters agree on `[1,1]`. [The audit](audit_data.py) makes that change and checks that the new body fails the match with the original theorem.

## Who owns the storage?

* A local array or buffer owns its elements. A parameter `borrow s: Sample` gives the callee read access to one existing value. The type must be concrete. Borrowing an opaque generic parameter would need additional layout information.
* Lend a local, parameter, array or buffer element, or a path through struct fields. `borrow frames[i].position.tick` is legal. A temporary such as `borrow make()` is rejected. Bind it first if it needs an address.
* A loan is a direct argument. It cannot be put in a field, assigned to a variable, captured in a buffer or returned. Using `s` in an ordinary value position copies the value, so `fn copy(borrow s: Sample) -> Sample { s }` is safe. `read(borrow s.reading)` forwards access to a field without copying the complete record.
* All direct loans reserve their roots before any argument is evaluated. Index expressions and other arguments then run once, left to right. An out-of-bounds index stops evaluation before the next argument. The [effect-order example](examples/order.ruex) prints 1, 2 and 3. Changing the first index to 1 leaves only the first print before the trap.
* Any number of readers can share the same root. The root stays read-only for the whole call, including nested calls. An unrelated buffer may still change. The restriction ends on return. There is no runtime borrow counter.

For example, suppose `grow!(inout log)` appends and returns an index. Reject both `combine(borrow log[0], grow!(inout log))` and `reverse(grow!(inout log), borrow log[0])`. Growth might relocate the data. Even replacement at another index is forbidden while a loan is active. This conservative rule keeps argument reordering from changing the permission check. To grow first, put that call in its own statement. To keep a snapshot, copy before growth.

## Why does a byte use eight argument bytes?

A `u8` has values 0 through 255. It occupies one byte in an array or buffer. The self-hosted x86-64 compiler currently uses a stack machine internally. Each scalar argument occupies a stack word, so ordinary parameter offsets and stack cleanup can count words. A scalar result comes back in `rax`. The compiler checks each operation against the language type even though the carrier is wider.

Here are the relevant instructions for `score(xs[i])` with a `[u8]` slice, taken from the direct object backend. The bounds check and address calculation precede these lines.

```asm
movzx eax, BYTE PTR [rcx+0x7]
push  rax
call  score
add   rsp, 0x8
```

The load reads one byte and zero-extends it. The push reserves eight stack bytes and the add releases them. Neither the processor nor Rue requires this argument convention. Passing the first few arguments in registers could remove that stack traffic. Packing separate scalar arguments into partial stack slots would complicate argument addressing and cleanup. The current experiment keeps the word convention and measures where copying costs the most.

| Input to the score helper | Bytes loaded from the slice | Stack argument bytes |
| --- | ---: | ---: |
| `u8` by value | 1 | 8 |
| `u8` borrowed | 1 | 8 |
| 16-field record by value | 51 | 128 |
| Same record borrowed, two fields used | 6 | 8 |

These figures count memory operand widths for one invocation, excluding call overhead. The [benchmark](../../evals/loan_cost.md) also compares reading the fields directly in the caller. Whole-record operations, including returning a copy and matching an enum, can still materialize multiple words. Prefer passing small scalars by value. Use a loan where sharing a large input serves the interface.

## A pointer to which representation?

The private calling convention uses one word for a loan. A positive address points to the first packed byte of an element. A word-layout loan uses the bitwise complement of the address of slot zero. Linux x86-64 user addresses have the high bit clear. This leaves that bit available even for unaligned single bytes. Only generated code interprets these handles. The C export wrapper rejects borrowed parameters, including a borrowed `u64`.

Packed fields advance by the sum of their predecessors' widths. Stack fields descend by eight bytes per preceding slot. Complementing makes reborrowing an addition in both representations. For `Sample.reading` the compiler adds one to a packed handle and eight to a word-layout handle. A reader decodes the representation and loads the requested slots. The compiler also prevents a tail jump from reusing a frame that backs a new loan. Forwarding an existing loan from the caller can still reuse the frame.

## Evidence and limits

| Claim | How to check it |
| --- | --- |
| The type rules reserve the correct owner. | [Typing](RueData/Typing.lean) and [Laws](RueData/Laws.lean) define and prove read-only access for a borrowed root, preservation through nested reservations and rejection of assignment, append and replacement at that root. Other owners keep their permissions. |
| The loan evaluates its place once. | [Eval](RueData/Eval.lean) and `loan_once` equate evaluation of a projected argument to one evaluation of its place after the wrapper tick. This includes effects and failure. |
| The first value survives replacement. | [Observe.snapshot](RueData/Observe.lean) runs the executable interpreter symbolically on all 2³² pairs of readings. `decoded` connects the [pinned JSON](examples/observe.json) to the program term. The audit checks the Python parse and native export against that term. |
| The encoded subloan addresses the right field. | [Handle](RueData/Handle.lean) proves round trips, address arithmetic, composition and reads for both representations under explicit address and packing assumptions. It gives a counterexample to reusing the packed offset on the stack. |
| The machine code actually avoids the copy. | [Object inspection](../../evals/loan_cost.py) checks caller pushes and field loads. A [guard-page probe](../../evals/loan_guard.c) makes neighboring fields inaccessible and exercises all 256 byte values on both backends. |
| Sharing also works in an application. | [MIDI note analysis](../../applications/midi/README.md#count-overlapping-notes-with-scoped-borrows) uses packed frames, reborrows and a second buffer. Its helper theorem proves the exact correspondence between channel/key pairs and counters. |

The interpreter models the observable contents of a checked loan. The separate address proofs model the representation. There is no general theorem connecting all well-typed programs to generated machine code. The compiler's interval analysis, source parsing, register use, stack lifetime, allocator and I/O remain outside these proofs. Generic functions and `inout` interactions have native and Python tests beyond the monomorphic model.

The current design has no references that outlive a call, writable references to individual values, heap-owning fields, moves or destructors. The existing `inout Buffer<T>` capability still controls mutation. Aggregate size, depth and recursion limits are unchanged.

## Reproduce

Run `python3 review.py` for a Python smoke test or `python3 review.py --lean` for proof replay. With the [native compiler](../../README.md#rebuild-the-compiler), x86-64 Linux, `cc` and GNU binutils, run these from `experiments/contracts`.

```sh
frontend=/tmp/rue-native/stage3
python3 formal/data/audit_data.py --frontend "$frontend"
python3 evals/loan_cost.py --frontend "$frontend" --samples 9
python3 applications/midi/polyphony.py --frontend "$frontend" --proof
```

The first command includes the note analysis and the guard-page test. The last command repeats just the application and its proof. Use `python3 review.py --full` to rebuild and replay the older compiler and language experiments as well.
