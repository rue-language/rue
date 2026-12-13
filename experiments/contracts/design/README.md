# Who owns a value after a call?

[What justifies this division?](VERIFYING.md) Trace the path from an enum constructor to a checked division and compare a safe program with its behavioral specification.

**Two ways to run these programs.** [Compile directly to x86-64](native/README.md) with the standalone Rust compiler or use the Python reference and generated C below. `sh design/native/demo.sh /tmp/rue-demo` from `experiments/contracts` runs a MIDI example and checks the machine code of its ranking function with Lean. [Follow a move in memory](native/MEMORY.md) to see how a selected track keeps its notes.

[Owned enums](ENUMS.md) let a function return a complete song or a specific decoding error. The [smallest example](formal/payload.ruex) uses a consuming `match` to distinguish a buffer from a missing value. The demo checks the plan, the actual match instructions and the cleanup that follows.

Start with [a queue of tracks](COLLECTIONS.md). Every track owns its notes. Try moving the first track to another queue, then check the exact cleanup order in Lean. [The MIDI application](examples/tracks/README.md) uses the same operations to select two takes from five tracks.

Or try [the room booking program](examples/booking/README.md). The calendar module owns its buffers. The billing module knows how to request a summary and has no access to the representation. A caller can see the point where responsibility for both buffers changes hands.

```rue
pub fn main!(borrow input: [u64], using rate: Tariff, using out: Report) -> u64 {
    let day = decode(borrow input);
    let summary = tally(move day);
    return quote!(borrow summary, using rate, using out);
}
```

This is an isolated language experiment on `experiment/panic-contracts`. The [Python frontend](compiler.py) emits a structured plan with explicit cleanup. An [executable Lean model](formal/Machine.lean) and a [C11 emitter](emit.py) consume the same instructions. Keeping this frontend separate makes it cheap to try conflicting rules or delete them. The [self-hosted compiler](../native/README.md) still speaks the earlier dialect. Its assembly and object emitters have not changed.

## Try it

Start in `experiments/contracts`. The Python commands need Python 3.9 or newer. Checking the source alone requires no build. Running it needs `cc`. Add `--lean` after building the formal project with Lean 4.33.1 and Lake.

```sh
python3 -m design check design/examples/echo.ruex
python3 -m design run design/examples/echo.ruex
(cd design/formal && lake build)
python3 -m design run --lean design/examples/echo.ruex
python3 -m design plan --lean design/examples/echo.ruex
python3 -m design explain design/formal/divisor.ruex
```

The trace reports `result` 42, `created` 1 and `drops` [0]. Each buffer gets an ID when created, even if it stays empty. Printed numbers go to stdout. A run reports its result, trap status and cleanup trace on stderr. To build a standalone instrumented executable, use `build -o /tmp/echo` instead of `run`. Executables read raw bytes, return success at the process level on a normal Rue return, and exit 101 on a panic.

For a behavioral check, use the [sensor task](trials/task.txt). It removes invalid readings and collapses adjacent duplicates after filtering. The final number printed is the discard count. The function returns the number kept.

```sh
printf '\000\007\007\310\007\001\377' |
    python3 -m design run --lean design/trials/explicit.ruex
python3 -m design verify design/trials/explicit.ruex --against design/examples/sensor.spec
```

Expect 7, 1 and 5, with return value 2. Verification checks 1,555 inputs defined by the first line of [the specification](examples/sensor.spec). Both programs run separately in Lean. They must finish normally with equal output sequences and equal return values. Their resource traces may differ. Each must release every allocation exactly once. The verifier stops at the first mismatch in length and then alphabet order. An exhausted model returns an error. A domain is limited to 64 bytes and 100,000 inputs.

## Rules under test

### Transfer, loans and cleanup

A `Buffer<T>` owns its storage and every element in it. Elements may include records and other buffers. A record owns every buffer it contains, including through nested records. Unsigned scalars, Booleans and records with no owning fields copy implicitly. There is no implicit deep copy.

* An existing owner transfers with `move name` in an argument, binding, field initializer or return. Construction, removal and an owning call give fresh results. The new owner may be passed onward. The previous binding is dead. Moving a single field out of a record is illegal.
* A `borrow` parameter receives read access for this call. It can pass an element or field onward. Borrowed storage cannot escape. A scalar read gives an independent value. The source checker reserves all directly borrowed roots before checking any argument, including index expressions.
* Declare `let mut xs: Buffer<u64> = [];` to build a buffer. Use `xs.push!(n);` and `xs.set!(i,n);` on mutable owners. Fields are immutable. Construct the whole record once its invariants hold. Mutating borrowed storage and assigning over an owner are both forbidden.
* For owning elements `xs[i]` lends read access and `xs.remove!(i)` takes the element, preserving sibling order. `set!` releases the displaced subtree immediately. `for t in borrow xs` visits without moving. `for t in move xs` consumes the collection and makes each item available for transfer.
* On a normal exit, unused owners in that scope are dropped in reverse binding order. A record releases its fields in reverse declaration order, recursively. A buffer releases remaining elements in reverse slot order before its own storage. A transfer changes the responsible binding. An early return cleans up every enclosing scope in that function. A panic preserves prior output and completed drops and aborts without unwinding.
* Both continuing arms of an `if` must leave the same owners live at the join. When a final conditional exits a lexical block, each arm first cleans up that block's locals. A returning arm imposes no join obligation. A loop must preserve its incoming owners on each back edge. Its local owners are cleaned up on every iteration.

Read [Echo](examples/echo.ruex) alongside its [instruction plan](formal/echo.json). Replace `move first` with `first` to see the transfer diagnostic. The alternative `--implicit` mode accepts bare owner names and rejects the marker. [The trials](trials/README.md) explain why the default remains explicit.

### Enums and exhaustive matching

Use `enum Chunk { Data(Buffer<u64>), Missing }`. Construct a value with `Chunk::Data(move bytes)` or `Chunk::Missing`. A `match move chunk` statement has one arm per variant. The selected arm owns its payload and must transfer or release it. If any variant can own an allocation, every named value of that enum requires a move, including a missing value. [The rules and examples](ENUMS.md) cover joins, nested payloads and errors that own their evidence.

### Refinements and invariants

```rue
type Slot = u64 where 0 <= self <= 240;
struct Window { lo: Slot, hi: Slot, invariant lo < hi }

fn duration(w: Window) -> u64 no_panic {
    return w.hi - w.lo;
}
```

A range name denotes an inclusive refinement of `u64`. It can widen to `u64` and narrow again where the bounds follow from the path. Field, buffer, assignment, argument and return boundaries check narrowing. A record may declare comparisons between unsigned fields. Every constructor must establish them. A read can use the invariant even across a module boundary. In this example, reversing the subtraction fails `no_panic`.

Facts follow immutable values and projections. After a guard returns, its negation holds on the continuing path. Mutable scalar assignments and collection updates cannot reuse a fact about a stale value. Bind a snapshot first. A positive guard such as `if hi <= 240 && lo < hi { ... }` checks each condition using earlier facts and short-circuits. It lowers to nested branches. A conjunction with an `else` still requires explicit nesting.

Arithmetic is checked unsigned 64-bit arithmetic. `no_panic` checks arithmetic obligations and requires safe callees. The prototype conservatively rejects direct indexing, `remove!` and `set!` inside `no_panic` functions. Both traversal forms are allowed. Allocation failure, I/O, stack usage and termination are outside this guarantee. Functions end with explicit `return expression;` on every path.

### Modules and capabilities

List modules in dependency order. `use Calendar;` imports public declarations. `pub opaque struct Day` permits clients to own, lend and transfer a day while reserving field access and construction for Calendar. Functions must be declared before use. Global declaration names currently have to be unique across files, even for private declarations.

`Workspace` caches checked function plans in memory, keyed by source, transfer mode, provider signatures and imported interface digests. An interface includes the hashes of its imports so a transitive change in a range or owning field invalidates clients. A private body edit with the same interface allows downstream reuse. Files are still parsed on each build. The C translation is compiled as one unit.

The two forms of named capability each declare one operation.

```rue
pub capability Tariff { fn price(duration: u64) -> u64 }
pub capability Report { fn emit!(value: u64) }
```

A function with `using` parameters carries `!`. Each call explicitly delegates the required grants in order. A grant is separate from ordinary data and cannot be stored. Output grants write decimal lines. Query grants select a public pure `u64 -> u64` provider supplied before its callers. Change `--provide Tariff=graduated` to `--provide Tariff=free` to swap the pricing policy. Selection is static for the program. There is no effect inference, runtime handler stack or resumable effect machinery.

## Evidence and boundaries

```sh
python3 -m unittest design.test_design design.test_collections
python3 -m design.audit --lean-only
python3 -m design.audit
```

The full audit needs Linux, `cc` and a linker supporting GNU `--wrap`. It compares native executions with Lean, including release order. [A separate probe](balance.c) counts live physical allocations on normal runs. Empty buffers need no physical allocation. Reallocation changes capacity without changing the logical resource ID.

| Question | Executable evidence | Boundary |
| --- | --- | --- |
| Can a checked path lose an owner? | [Ownership](formal/Ownership.lean) proves every finite returning path through an accepted action tree balances issuance against transfers and releases. A consumed binding cannot be read again before reissuance. | [Projection](formal/OwnershipCheck.lean) reconstructs actions from typed instructions. The general theorem begins at the action tree. |
| Does destruction release the right fields? | [Machine](formal/Machine.lean) proves recursive drop succeeds exactly for distinct live resource IDs. The release log follows reverse field order. | Logical heap, no allocator addresses. |
| Does matching release the right payload? | [Enums](formal/Enums.lean) proves active-payload release and coverage. [Payload](formal/Payload.lean) checks both arms of a compiled example. | Ownership and cleanup start at the typed plan. The native comparison covers this fixture's installed blocks. |
| Can a returned track outlive the queue? | [Traversal](formal/Traversal.lean) covers discarded prefixes, early selection and filtering. [Handoff](formal/Handoff.lean) proves exact results and release orders for both selections over all pairs of 64-bit inputs. | General traversal proofs start at cleanup schedules. Handoff starts at the instruction plan. |
| Can the return value hide a leak? | [Echo](formal/Echo.lean) proves identity for all 64-bit inputs. Deleting one drop gives the same answer for every input while leaving a live allocation. [EchoCheck](formal/EchoCheck.lean) proves the validator accepts the original JSON and rejects this exact mutation. | The audit compares source compilation to the pinned JSON. The parser and lowering are trusted. |
| How is a narrowing justified? | [Certification](formal/Certification.lean) derives numeric obligations from the actual instructions. [Divisor](formal/Divisor.lean) checks the stale-evidence counterexample. | [Branch and arithmetic proofs](formal/Facts.lean) assume correct incoming facts. Preservation for arbitrary executions is open. |
| Who can authorize a query or output? | [Authority](formal/Authority.lean) recovers call paths and effects. Every reachable use requires a grant at the entry point. | The typed plan supplies grants and provider links. Source translation is trusted. |
| Can a safe division give the wrong answer? | [The monitor](VERIFYING.md#safety-and-intent) catches a wrong denominator. [Monitor](formal/Monitor.lean) proves the two mathematical algorithms agree on all lists. | The comparison of both actual plans covers 1,555 inputs. |
| Is the sensor algorithm correct? | [Sensor](formal/Sensor.lean) proves a one-pass algorithm equivalent to filtering then collapsing runs for every list. It also proves idempotence, range and accounting laws. | The two submitted Rue programs have bounded comparisons with that algorithm. |

The interpreter has a two-million-step budget and depth limit 256. A native execution has the host's resource limits. The C compiler and general native code generation remain outside these proofs. A [separate translation proof](native/proof/README.md) covers canonical decision functions and the MIDI ranking call. This prototype explores a deliberately small intersection of the language. It has no borrowed matching, mutable loans, user destructors, recursion, general generics, escaping views or separate native object files. The earlier experiments continue to test the wider copyable language.
