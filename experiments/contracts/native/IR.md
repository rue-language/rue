# Native compiler representation

[The build script](../rebuild.py) lists modules in source order. All types precede the first function. Each pass shares the same arena of fixed-width nodes, so a reference to a declaration, binding or expression fits in one index. Growing the arena preserves those indexes. Scope and refinement paths are persistent lists. Sibling branches can start from the same scope without copying a symbol table.

All function bodies, including the compiler's own functions, share the usual 256-node and depth-64 limits.

## Storage

`source:[u64]` is UTF-8 bytes. `tokens:[Token]` and `pairs:[u64]` are zero indexed. `kind(borrow tokens, i)` returns zero beyond EOF. `word(borrow source, borrow tokens, i)` returns a big-endian ASCII keyword packed into u64 up to 8 bytes, 0 otherwise. `partner(borrow pairs, i)` returns the index AFTER a matched delimiter, 0 for unpaired tokens. `defs:[Declaration]` is the existing outline. The shared `db:Buffer<Node>` is indexed by node ID. Read via `borrow db:[Node]`. No separate pointer storage.

`struct Node { op:u64, at:u64, x:u64, y:u64, z:u64, ty:u64, lo:u64, hi:u64, aux:u64, extra:u64, other:u64, prev:u64 }`. Meaning depends on op. `at` is a token index for diagnostics, usually the spelling of the declaration, operation or binding. `lo,hi` are inclusive, default 0..18446744073709551615. Zero node ID is absent unless referring to the module header. Types are u64 = 0, nominal type = declaration ID, opaque generic parameter = 10000000, no payload = 10000001, bool = 10000002, u8 = 10000003, u16 = 10000004, u32 = 10000005. A scalar takes one machine word at a call and its declared byte width in a collection. Slice = 100000000 + element type, Buffer = 200000000 + element type, individual loan expression = 300000000 + element type. Console is erased. The [arena module](arena.ruex) supplies the following helpers.

```rue
fn node(op:u64, at:u64, x:u64, y:u64, z:u64, ty:u64)->Node
fn full_node(op:u64, at:u64, x:u64, y:u64, z:u64, ty:u64, lo:u64, hi:u64, aux:u64, extra:u64, other:u64, prev:u64)->Node
fn typed(n:Node, ty:u64)->Node
fn linked(n:Node, x:u64, y:u64, z:u64)->Node
fn append!(inout db:Buffer<Node>, n:Node)->u64   // returns id
fn invalid!(inout db:Buffer<Node>, at:u64, code:u64)->u64 // sets first error in db[0], returns 0
fn identical(borrow source:[u64], borrow tokens:[Token], a:u64, b:u64)->u64 // 1 for same spelling
fn lookup(borrow source:[u64], borrow tokens:[Token], borrow db:[Node], at:u64)->u64 // decl ID or 0
fn member(borrow source:[u64], borrow tokens:[Token], borrow db:[Node], ty:u64, at:u64)->u64 // field or variant ID or 0
fn binding(borrow source:[u64], borrow tokens:[Token], borrow db:[Node], scope:u64, at:u64)->u64 // slot ID or 0
fn width(borrow db:[Node], ty:u64)->u64 // generic counts 1, no payload 0, slice 2, buffer param 1
fn identifier(borrow source:[u64], borrow tokens:[Token], at:u64)->u64 // 1 for legal nonreserved name
fn decimal(borrow source:[u64], borrow tokens:[Token], at:u64)->DecimalValue // .ok 1 or 0, .value
```

## Headers and bindings

* `db[0]` stores the module. x counts production declarations, y is the main ID or 0 and z is the first body node ID. On failure op stores the first error code and at identifies its token. The [module pass](module.ruex) preallocates declaration entries 1 through x. Declaration i in defs has ID i+1. Spec blocks follow ordinary declarations and have independent arenas.
* 8 stores the global name index after the declaration slots. Each node packs one bucket head in x and one collision link in y. Module aux indicates whether the index is ready. Name comparisons always verify the complete spelling. Member and parameter lists come after the index.
* 1 struct or 2 enum. x first contiguous member, y count, z logical width in words (struct sum or enum tag plus widest payload), at name token. extra is the packed stride, prev the maximum named depth and other the vector of byte widths in little-endian base 9. Each digit is 1, 2, 4 or 8. At most 17 digits fit comfortably in a u64.
* 5 member, at field or variant token, ty scalar / record / enum / absent, lo..hi refinement. A struct member's x gives the starting logical slot in the containing struct. A field expression still uses a declaration ordinal. [layout_field](layout.ruex) maps it to the slot before a copy or a proof lookup.
* 3 function, at name token, x first contiguous parameter node, y arity excluding Console, z body node ID initially 0. ty result type, lo..hi ensures. aux flags add 1 for bang, 2 for no_panic, 4 for generic, 8 for inout. extra Console name token or 0. other generic name token or 0. prev length guarantee parameter slot ID or 0.
* 6 parameter, at name, ty, lo..hi requires, x previous parameter slot or 0 (not Console). For an individual borrowed parameter aux is 1 and ty is the underlying value type.
* 7 local slot, at name, x previous slot in scope or 0, y array extent, aux flavor, ty concrete if known. For aux=0 simple let, z initializer ID (typed later). For aux=1 array or 2 buffer, ty slice or buffer, z 0. For aux=3 count_where, z owner slot ID. For aux=4 match payload, z variant member ID, ty and lo..hi from variant. For aux=5 mutable scalar, z initializer ID and lo..hi declared invariant. For aux=6 immutable range index, z start expression and other exclusive end expression. Bindings only appear after their initializer and before uses in db. Sibling scopes reuse no IDs. Parser resolves names with `binding`, rejects duplicate bindings including Console, and records each slot's x. Last signature parameter slot is x+y-1 if y>0, otherwise 0.

## Body nodes

The parser processes one function at a time in declaration order. Children precede expressions, and arguments and arms appear in source order. ARG and ARM list links can point forward. The final node is the root and its ID goes in function.z. The type pass fills each expression's ty and resolves fields, generic call substitutions and local types.

| op | meaning | x | y | z | additional |
| --- | --- | --- | --- | --- | --- |
| 10 | literal | value | | | ty u64, bool (0 or 1) or u8 (byte in a literal array) |
| 11 | variable | slot | | | |
| 12 | field | base expr | zero-based field index set by typing | | at field name |
| 13 | record | declaration ID | first ARG | | |
| 14 | enum | declaration ID | zero-based tag | payload or 0 | |
| 15 | call | function ID | first ARG | generic argument type filled by typing | aux bang 0/1, extra console token or 0 |
| 16 | ARG | expr | next ARG | | at field name in record |
| 17 | if including return guard | Boolean expression | yes | no | includes short-circuit lowering |
| 18 | match | subject | first ARM | enum ID | |
| 19 | ARM | binding slot or 0 | body | next ARM | aux zero-based tag |
| 20 | let | slot | initializer | continuation | |
| 21 | array | slot | first ARG | continuation | |
| 22 | empty buffer | slot | | continuation | |
| 23 | push | slot | value | continuation | |
| 24 | set | slot | pair node op 16, x index expr and y value expr | continuation | |
| 25 | borrow | root slot | place expression (11, 28 or 12), or 0 for a slice | | |
| 26 | inout | slot | | | |
| 27 | len | slot | | | |
| 28 | index | slot | index expr | | |
| 29 | count_where | slot | element slot | Boolean predicate | |
| 30 | print decimal | expr | continuation | | at console token |
| 31 | write byte | expr | continuation | | at console token |
| 32 | write literal | string token index | continuation | | at console token |
| 33 | checked unsigned conversion | operand | | | ty destination |
| 34 | assignment | slot | value | continuation | |
| 35 | half-open loop | index slot | body | continuation | body yields implicit 0 |
| 37,42,43,45,47 | %,*,+,-,/ | lhs | rhs | | |
| 60,62,260,261,262,263 | <,>,==,!=,<=,>= | lhs | rhs | | |

## Physical storage

[Layout computation](layout.ruex) visits completed declarations in order. Concatenate field vectors for structs. For enums prepend a one-byte tag to the position-wise maximum of payload vectors. The addressing rule for a packed collection is `end - (index + 1) * stride + slot_offset`. Slot offsets are prefix sums of byte widths. Keep the existing slice base convention, where the base points to `end - 8`. A copy between a collection and the operand stack widens or narrows one slot at a time. [Executable definitions and proofs](../formal/data/README.md) specify exactly which bytes to expect.

An individual loan occupies one word. The handle is either the address of packed byte zero or the bitwise complement of the address of logical stack slot zero. Its high bit distinguishes the two on Linux x86-64. To project a field, add its byte offset in packed storage or eight times its logical slot offset for the complemented address. A tail jump must preserve the storage behind every live handle. See [the calling convention and address proofs](../formal/data/LOANS.md).

## Typed program export

`layout FILE` reports the checked `types` and their `layouts` as parallel arrays. Each type is `[kind,name,members]`. Members are `[name,type,lo,hi]` with `null` for a missing payload. `data FILE` adds monomorphic function bodies and uses names for references to earlier types. [The data exporter](data.ruex) represents a record by its ordered fields, a projection by its field name, a variant by name and optional payload, and a match by its subject, type and arms in source order. The [Lean decoder](../formal/data/RueData/Wire.lean) reconstructs the terms. The model computes layouts independently. An individual borrowed parameter has the form `["p","&T"]`. Plain loans and slice arguments use `["borrow","name"]`. A projected argument uses `["loan",expr]`.

`scan-plan FILE NAME` produces a binary artifact for a recognized short-circuit search. [The instruction interpreter and checker](../formal/data/RueData/Scan.lean) define its own 11-byte format separately from the scalar word code.

`flow FILE` checks the whole file and emits an object with one `functions` array in declaration order. The [exporter](flow.ruex) checks the supported fragment before writing any JSON. Unsupported forms give diagnostic 109. [The decoder](../formal/flow/Main.lean) reads declared types and interval bounds, Boolean and numeric terms, lexical blocks and assignments. The compiler represents short circuits as conditionals and byte literals as arrays. [Independent normalization](../formal/flow/check.py) checks these choices. This is an interpreter input format. The older word-code exporters retain their separate `u64` restrictions.

## Checked scalar export

`core FILE NAME` checks the whole file and then [exports one body](core.ruex). The output is a compact UTF-8 JSON object followed by a newline. Fields in order are `function`, `no_panic`, `requires`, `ensures` and `body`. The input intervals follow declaration order. Every interval is an inclusive pair of decimal u64 integers. The [Lean encoder](../formal/RueGold/Wire.lean) reproduces this representation from a proof term.

| Checked node | Export |
| --- | --- |
| Literal (10), binding use (11) | `["lit",n]` or `["var",slot]` |
| Arithmetic | `["bin",op,left,right]` with the original operator spelling |
| Conditional or return guard (17) | `["if",comparison,left,right,yes,no]` |
| Local binding (20) | `["let",initializer,body]` |

Parameters begin at slot zero. A let initializer uses the surrounding scope. Its body places the new binding at slot zero, shifting the rest by one. Export visits both branches even if the checker knows one is unreachable. Missing names, unsupported signatures and unsupported bodies fail before serialization. The target has pure u64 parameters and result, with no calls, effects or type parameters. The `no_panic` marker is optional.

## Word code

The [plan emitter](plan.ruex) runs after the same validation as `core`. Its stdout is binary. Only use it on success. An unmarked function can produce a candidate even if some inputs panic. The [consumer](../formal/CARRY.md) requires a proof for the whole domain before it can omit runtime checks.

| Decimal opcode | Operation |
| --- | --- |
| 0 | End the current block. Branch arms and the top-level program each have their own terminator. |
| 1, 2 | Push a literal or load a slot. An eight-byte little-endian unsigned operand follows. |
| 3, 4 | Pop an operand into a new slot zero, or remove the newest slot while preserving the result. |
| 16, 17, 18, 19, 20 | Add, subtract, multiply, divide or take the remainder. Pop right and then left. |
| 32, 33, 34, 35, 36, 37 | Compare two words using `==`, `!=`, `<`, `<=`, `>` or `>=`. Only the selected arm executes. |

The encoding of a branch is the opcode followed by the full yes block, the full no block and the enclosing continuation. The program starts with the parameter slots in declaration order and an empty operand stack. The contract travels separately from the bytes. See [Plan.lean](../formal/RueGold/Plan.lean) for the executable decoder, machine and round-trip theorem.

## Calls in word code

`call-core FILE NAME` extends the scalar export with `["call", target, [arg, …]]`. Number the production functions from zero in declaration order, counting unexported functions too. Type declarations and definitions inside `spec` blocks do not count. Forward references and repeated edges use the same index. The selected function and referenced signatures must be pure `no_panic` scalar functions. The command stops at each callee's signature.

`call-plan FILE NAME` emits the arguments left to right followed by byte 5, the target index and argument count, each operand an eight-byte little-endian unsigned integer. A call consumes exactly those operands from the stack, preserving earlier values. It runs the callee with fresh parameter slots in declaration order and an empty operand stack, then pushes its single result. No arguments means no pops. The [machine proof](../formal/link/RueLink/Machine.lean) covers the encoding, decoding and execution of these bytes.

A single export cannot establish that dependencies are safe or that there is no cycle. [Linking](../formal/link/README.md) checks the entire reachable graph, including edges in dead branches. The existing `core` and `plan` modes still reject calls.

## Pass entry points

Each checking pass returns 1 for success and 0 after recording the first error via `invalid!(inout db, at, code)`. [Diagnostic messages](diagnostic.ruex) group errors by pass. Codes 100–199 cover declarations, 200–299 parsing, 300–399 types and effects, 400–499 contracts, 500 specialization limits and 600–699 specifications.

```rue
fn signature!(borrow source:[u64], borrow tokens:[Token], borrow pairs:[u64], inout db:Buffer<Node>, d:Declaration, id:u64)->u64
fn body!(borrow source:[u64], borrow tokens:[Token], borrow pairs:[u64], inout db:Buffer<Node>, d:Declaration, id:u64)->u64
fn resolve!(borrow source:[u64], borrow tokens:[Token], inout db:Buffer<Node>, id:u64, start:u64)->u64
fn verify!(inout db:Buffer<Node>, id:u64, start:u64)->u64
fn assembly!(borrow out:Console, borrow source:[u64], borrow tokens:[Token], borrow db:[Node])->u64
```

`start` is the first node of the current function body. The module pass parses a body, resolves its types and checks its contracts before moving to the next one. A call may refer to a later signature without a body. Assembly runs once on the whole checked program, returning process status 0 on success and using GNU assembler AT&T syntax on x86-64 Linux. A stream program exports `rue_stream` for stream.c. An ordinary program exports `main` printing its decimal result including newline.
