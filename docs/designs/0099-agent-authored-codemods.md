---
id: 0099
title: "Agent-authored codemods: compiler primitives, Rue-first authoring, and a refactoring library"
status: proposal
tags: [tooling, compiler, architecture, agents, refactoring]
feature-flag: null
created: 2026-12-13
accepted:
implemented:
spec-sections: []
superseded-by:
relates: ["RUE-2673", "RUE-505", "RUE-2118", "RUE-2124", "RUE-648", "ADR-0061", "ADR-0063", "ADR-0071", "ADR-0074", "ADR-0083", "ADR-0085", "ADR-0086", "ADR-0087", "ADR-0090", "ADR-0092", "ADR-0093", "ADR-0096"]
---

# ADR-0099: Agent-authored codemods: compiler primitives, Rue-first authoring, and a refactoring library

## Status

Proposal. This is a tooling and compiler-architecture design. It adds no
language semantics and no preview feature. The positions under
[Decision](#decision) are the current direction; the items under
[Open Questions](#open-questions) are undecided and several are
language-design questions for the maintainers. Phase 2 (the parser-built
lossless tree) is being implemented ahead of acceptance so that its
performance impact can be measured rather than estimated.

Tracked by the Linear project **Agent-authored codemods** under the RUE-2673
epic. It ratifies the direction captured in RUE-505.

## Summary

Rue will not ship a fixed menu of refactorings. It will expose its compiler as
a queryable, forkable, self-checking database of program facts, through twelve
primitives in four layers (See, Change, Check, Share). Agents write the exact
codemod a task needs as an ordinary Rue program against those primitives. The
toolchain ships the classic refactorings as annotated Rue source built on the
same public primitives, and `rue test` is both the fixture format for codemods
and the execution tier that decides whether a change preserved behaviour.
Agent-written codemods are untrusted; the compiler checks them, and only
checked changes reach disk.

## Context

### Why

The goal is highly effective and efficient agentic programming in Rue. Agents
will write and change most Rue code, so the language and its tooling are a
core part of the agent harness, not an accessory to it.

Today an agent changes code the way a person with only a text editor would. It
reads files, edits text, and re-runs the compiler to find out what broke. That
is slow, it spends context on reading, and it scales badly: a change that
touches 200 call sites is 200 chances to miss one or to edit the wrong `open`.
An agent is good at describing a change precisely. What it lacks is something
that knows the program exactly and can carry the change out.

A compiler is the one component that can give an agent these three things:

- **Exact knowledge.** What each name refers to, what type each expression
  has, where each value is moved and dropped. The agent asks; it does not
  reconstruct the answer from text.
- **Leverage.** One short program that changes a thousand sites, in place of a
  thousand edits.
- **Evidence.** A checked statement of what changed and what did not, so the
  agent and its human reviewer can trust a result without rereading every
  line.

### Why Rue is well placed

- **The language rules favour tools.** No macros, and name resolution depends
  on syntax alone (ADR-0086). No overloading (ADR-0087). No implicit
  conversions (ADR-0090). No configuration declarations (ADR-0092).
  Order-independent program meaning (ADR-0093). Every name has one meaning
  that syntax alone determines, and all code is visible to a tool.
- **The compiler is already a query database.** The revisioned, memoized,
  parallel query graph (ADR-0063), `StableDefinitionKey` with separate
  declaration, signature, and body fingerprints, `CompilerSession` over an
  immutable `SourceSnapshot` (ADR-0061), the persistent daemon (ADR-0085), and
  `rue-mcp` all exist.
- **Rue already invests in evidence.** The specification index, the
  independent oracle, differential fuzzing, planted-miscompile tests, the test
  runner (ADR-0083), and the mechanized core (ADR-0097) can be pointed at a
  change to ask whether behaviour was preserved.

### What exists and what is missing

| Layer | Exists | Missing |
| --- | --- | --- |
| Syntax | A lexer with a lossless view that keeps trivia (RUE-2124); an abstract AST with spans, published as a generic `SyntaxView` | A lossless tree that the parser produces and tools can edit. The AST drops comments and layout. |
| Semantics | RIR, AIR, CFG with drop insertion; ownership and exclusivity analysis | A supported way to ask semantic questions about a source location. |
| Identity | `StableDefinitionKey` for declarations | Stable identity below the declaration: expressions, locals, call sites. |
| Incrementality | Revisioned query graph with exact dependency tracking | Speculative revisions: queries against a proposed edit that is not committed. |
| Hosting | Daemon; `rue-mcp` with `compile`, `check`, `explain-error`, `error-metadata`, `spec` | Query and edit operations on the daemon and MCP surface. |
| Fixes | JSON diagnostics carry suggestions with applicability levels | A command that applies them; a way for authors to ship their own. |
| Tests | `rue test` with a versioned NDJSON event stream | Change-based test selection, which ADR-0083 defers. |

There is no formatter for Rue source (RUE-2118 is open). A language server is
proposed in pull request #3429. It resolves names inside the server because
the compiler offers no semantic queries, and it has no overlay for unsaved
buffers. Fact relations (P3) and speculative revisions (P8) below are the
compiler-side answers to both.

### Prior art

The ideas taken from existing tools, and the limits this design avoids:

| Tool family | Idea taken | Limit avoided |
| --- | --- | --- |
| Roslyn, rust-analyzer, OpenRewrite | A lossless, immutable tree with types and resolved symbols reachable from every node | Large imperative APIs and a slow authoring loop |
| ast-grep, Comby, Semgrep, GritQL | Patterns written as code snippets with metavariables | Syntax-only matching that cannot tell one `open` from another |
| rust-analyzer SSR, Refaster | Snippet patterns resolved and typed by the real compiler | Expression-level only |
| Coccinelle | Patterns over control-flow paths | A separate frontend that drifts from the compiler |
| CodeQL, Glean, Datalog analyses | The program as relations | Stale batch databases that cannot make changes |
| Go `//go:fix inline`, Dart data-driven fixes, `cargo fix` | The author of a change ships its migration; one careful source-level inliner | Limited to what forwarding can express |
| Schäfer's refactoring work, reference synthesis | Correctness as invariant preservation: lock references, transform, re-synthesize spellings | An inverse name lookup that is hard in languages with rich scoping |
| Unison, Lean | Identity is not text | Giving up plain files; tooling that runs inside elaboration |
| ClangMR and Rosie, OpenRewrite recipes | Large changes as shardable, idempotent, replayable recipes with tests | Monorepo-scale infrastructure |
| LSP | A neutral edit format | Position-based addressing and a fixed menu |

## Decision

### Principles

1. **One authority.** Every fact a tool sees is a projection of the query
   graph that compiles the program. There is no second frontend and no peer
   semantic facade (ADR-0061).
2. **Handles, not positions.** Tools refer to code by stable identity. Line
   and column are presentation.
3. **Compose, do not enumerate.** Rue ships a small algebra. The agent writes
   the refactoring it needs.
4. **Rue first.** Codemods and the refactoring library are written in Rue.
   This dogfoods the language and tests its completeness. A protocol
   underneath serves other languages.
5. **Codemods are untrusted; the compiler checks.** An agent may propose any
   edit. Only checked changes reach disk.
6. **Speculate before committing.** Every change is evaluated in a fork of
   the snapshot first.
7. **Behaviour changes are allowed and loud.** A codemod may change what a
   program does. When it does, that is declared in the codemod and impossible
   to miss in its output.
8. **Tooling never runs during compilation.** Codemods act on a program from
   outside. Nothing here lets a program transform its own syntax, so ADR-0086
   stands.
9. **Every refusal explains itself.** A failed match, a rejected edit, and a
   broken invariant all return structured reasons.
10. **Deterministic and idempotent.** The same codemod on the same revision
    gives the same changeset, and applying it twice changes nothing the
    second time.

### The primitives

Twelve primitives in four layers sit between a codemod and the compiler.

**See: read the program**

- **P1 Lossless tree.** A syntax tree, built by the parser, in which every
  byte of a file belongs to exactly one node. Printing the tree reproduces the
  file. Typed accessors sit on top, and it tolerates syntax errors.
- **P2 Stable handles.** An opaque identity for every declaration and every
  node inside one. A handle from one revision resolves in the next to the same
  node, a moved node, or "gone". ADR-0074's structural identity is the
  precedent.
- **P3 Fact relations.** Relations over handles: parent and child,
  resolves-to, type-of, calls, parameter mode, moves and drops, CFG edges,
  imports, governing specification paragraph. Each relation projects an
  existing query family, is queried on demand, and cannot disagree with the
  compiler.
- **P4 Semantic patterns.** Rue snippets with metavariables, such as
  `$x.len() == 0` where `$x: String`. Names in a pattern resolve like real
  code. Holes take constraints on type, mode, or any P3 relation.

**Change: propose an edit**

- **P5 Structured edits.** Replace, insert, delete, wrap, and move, addressed
  by handle and built from templates with typed holes. Edits collect into a
  changeset; overlaps are detected structurally; untouched bytes are preserved
  exactly.
- **P6 Reference synthesis.** An edit names a declaration by handle instead
  of by spelling. At commit the compiler writes the shortest path that
  resolves to it from that position, adds the import if needed, or refuses.
- **P7 Kernel moves.** The few meaning-preserving transformations that need
  compiler-internal care, implemented once. Inlining and parameter-mode
  changes are the likely members: they must preserve evaluation order, move
  points, drop order, and exclusivity.

**Check: prove it safe**

- **P8 Speculative revisions.** Fork the snapshot, apply a changeset, and
  query the fork as if it were on disk. Diff any fact between base and fork.
  Discard or commit.
- **P9 Invariant checks.** Named assertions over a base and a fork: no new
  diagnostics; bindings preserved; types preserved; public signatures
  unchanged; bodies equal modulo a rename map; drop order unchanged; affected
  tests give the same verdicts. Each returns pass or the exact places it
  failed. The results form an evidence record attached to the change.
- **P10 Explanations.** Every "no" is structured: which constraint stopped a
  pattern matching at a node, why an edit was refused, which invariant broke
  and where. Dry runs return counts and sample matches.

**Share: reuse it**

- **P11 Recipes.** A codemod packaged for reuse: the Rue program, its
  declared behaviour deltas, and its tests. It replays on a later revision,
  composes, shards by module, and is idempotent by check.
- **P12 Shipped migrations.** The author of a breaking change ships the
  recipe that migrates its users. A `rue fix` command applies shipped recipes
  and the compiler's machine-applicable suggestions.

### Authoring codemods in Rue

A codemod is an ordinary Rue program. It imports the refactoring module,
compiles to a native executable, and runs as a typed client of the compiler
daemon's protocol against a snapshot of the target program. It runs outside
compilation. The same protocol is exposed through MCP, which is the priority
interface for agents, and is available to other languages.

The sketch below shows the intended shape. The module name `refactor` and
every function in it are illustrative; nothing here is an API commitment, and
the code has not been compiled.

```rue
const std = @import("std");
const rf = @import("refactor");

// Replace integer mode literals passed to std.fs.open with Mode variants.
fn run(inout s: rf.Session) -> rf.Outcome {
    let open = s.decl("std.fs.open")?;
    let mode = s.decl("std.fs.Mode")?;
    let calls = s.find("$f($path, $n)")?;            // P4

    let mut edits = rf.Changeset.new();
    let mut i = 0;
    while i < calls.len() {
        let m = calls.get(i);
        // P3: this open, not another, and only literal modes
        if s.resolves_to(m.hole("f"), open) && s.is_int_literal(m.hole("n")) {
            let variant = variant_for(s.int_value(m.hole("n")));
            edits.replace(m.hole("n"), rf.path(mode, variant));   // P5, P6
        }
        i += 1;
    }

    let fork = s.fork(edits)?;                         // P8
    let evidence = fork.check(rf.checks.standard())?;  // P9
    s.commit(fork, evidence)                           // needs evidence
}

test "literal modes become variants" {
    rf.expect_rewrite(run, "fixtures/open_before.rue", "fixtures/open_after.rue");
}
```

Rue's own rules do real work in this API:

- **Affine ownership.** A changeset is consumed when it is forked, and a fork
  is consumed by commit or discard. Applying an edit twice or leaking a fork
  is a compile error in the codemod.
- **Evidence as a type.** `commit` takes a value that only `check` can
  produce, so the rule that only checked changes reach disk is enforced by
  Rue's type checker.
- **Must-check results.** A failed lookup, match, or check cannot be silently
  ignored.
- **Tests beside the code.** A codemod's fixtures are `test` declarations in
  the same file.
- **No closures.** Callbacks are second-class (ADR-0096), so the API is
  queries that return collections and plain loops, not visitors with captured
  state.

Patterns are strings checked when the codemod runs. Patterns checked when the
codemod compiles are a planned follow-up, subject to the open question on
ADR-0086 below; the pattern type is designed to allow it.

**Behaviour-changing codemods.** A behaviour-preserving codemod and a
behaviour-changing one take different paths through the API. The changing
path requires the author to declare each delta it accepts, such as a moved
drop point or a changed test verdict. The check compares what actually changed
against what was declared and refuses anything undeclared. The evidence
record, the dry-run output, and the test event stream all lead with the fact
that behaviour changed and list the declared deltas by location.

**Defaults.** A codemod is a dry run by default; committing to disk is an
explicit step. The fact relations and the Rue module are an unstable preview
while the design settles.

### The refactoring library

The toolchain ships the classic refactorings as annotated Rue source, in a
toolchain module separate from `std`, written against the same public
primitives any codemod uses. Each entry states its purpose, its preconditions
as queries, its edits, the invariants it checks, and its tests. An agent can
call an entry, read it as a worked example, or copy it and change one step.

The library has no privileged access. If a classic refactoring cannot be
written with the public primitives, a primitive is missing. The library is
therefore the completeness test for the primitives, and for Rue as a language
for building tools.

| Refactoring | Built from | Rue-specific care |
| --- | --- | --- |
| Rename a declaration, local, field, or module | P3, P5, P6 | Shadowing; bodies equal modulo the rename map |
| Extract function | P3, P5 | Parameter modes inferred from use: moved, `borrow`, or `inout` |
| Inline function, local, or constant | P7 | Evaluation order, move points, drop order |
| Extract local variable | P3, P5 | A value used twice needs a borrow or a copy |
| Change signature | P3, P7 | Call-site mode markers change with the signature |
| Move declaration between modules | P5, P6 | Imports synthesized on both sides; visibility |
| Introduce accessor for a field | P4, P5 | Value-returning or place-returning (ADR-0062) |
| Introduce parameter object | P4, P5 | Ownership of the grouped values at each call |
| Replace literal with named constant | P4, P6 | The constant's type must match every use |
| Convert an `if` chain to `match` | P4, P3 | Exhaustiveness over the enum's variants |
| Remove dead declaration | P3 | Tests are roots; code used only by tests is not dead |
| Migrate a deprecated API | P7, P12 | The deprecated function's body is the migration |

The aim is for every entry to be plain Rue. An entry that has to be
implemented inside the compiler becomes a kernel move (P7) and marks a place
where the public primitives are not yet expressive enough.

### The test runner

`rue test` is the fixture format for codemods and the execution tier of the
Check layer.

- **Fixtures are tests.** Before and after cases are `test` declarations. A
  wrong rewrite fails with the runner's structured left and right payload and
  machine-computed diff.
- **Tests are code.** Test declarations are demand-driven roots in the same
  query graph, so references inside tests are found and rewritten like any
  other code, and reachability queries count tests as roots.
- **A tests invariant.** A check can build the fork's test image and run it.
  The evidence record stores per-test verdicts from the event stream.
- **Before and after comparison.** The same tests run on base and fork, and
  verdicts and attributed output are compared.
- **Change-based selection.** The query graph knows which tests reach an
  edited declaration, so a check runs only those. This is a concrete first
  customer for the selection work ADR-0083 defers.
- **Evidence in the stream.** A codemod run emits its evidence record in the
  same versioned NDJSON form.

### Positions taken

| Question | Position |
| --- | --- |
| Authoring language | Rue first; a protocol underneath serves other languages |
| How a codemod executes | A native program that is a typed client of the daemon protocol. Running codemods in the comptime evaluator is a possible later option if shipped migrations need a sandbox |
| Interface priority | MCP first. The language server becomes another client of the same facts later |
| Syntax tree | The parser builds the full lossless tree, always, measured in the ADR-0071 regime. Trivia in a side table keyed by token, with the full tree materialized on demand, is the fallback if that is too slow |
| Query power | Patterns plus loops in Rue. Recursive, Datalog-style queries only when a library entry needs them |
| Patterns | Run-time strings to start; compile-time-checked patterns follow |
| Behaviour | Codemods may change behaviour, through declared deltas and output that leads with the change |
| Stability | Unstable preview; stability is not a concern at this stage |
| Trust | Dry run by default, with an explicit commit |
| Library | Ships with the toolchain as annotated Rue source, separate from `std`, with no privileged access |
| Tests | `rue test` is the fixture format and the execution tier of checking |

## Implementation Phases

Each phase ends in a gate the existing test machinery can check. Phases 2 and
3 can overlap.

- [ ] **Phase 1: `rue fix` applies machine-applicable suggestions** - RUE-2675.
  Gate: `rue fix` is idempotent on every `.rue` file in the repository.
- [ ] **Phase 2: Parser-built lossless tree (P1)** - RUE-2676. Gate: parse
  and print round-trips every `.rue` file in the repository byte for byte,
  and the agreed performance threshold holds in the ADR-0071 regime. The
  canonical printer is RUE-2118.
- [ ] **Phase 3: Handles, facts, and patterns, read-only (P2 to P4, P10)** -
  RUE-2677. Exposed through the Rue module and `rue-mcp`. Gate: a Rue program
  and an agent over MCP can each answer "who calls this", "where is this
  value moved", and "which calls match this pattern" with no text search, and
  every non-match can be explained.
- [ ] **Phase 4: Edits, forks, checks, and the test runner (P5, P6, P8, P9)** -
  RUE-2678. Gate: rename, written in Rue, passes its own tests, and random
  renames across the corpus leave bodies equal modulo the rename map with the
  same test verdicts before and after.
- [ ] **Phase 5: The refactoring library and kernel moves (P7)** - RUE-2679.
  Gate: every library entry is Rue source with tests, and random applications
  preserve oracle behaviour under differential fuzzing. Entries that needed
  compiler help are listed.
- [ ] **Phase 6: Recipes and shipped migrations (P11, P12)** - RUE-2680.
  Gate: one real breaking change to Rue lands with a codemod that migrates
  `std/` and `examples/` unaided.

## Consequences

### Positive

- An agent's cost for a large change becomes proportional to the description
  of the change, not to the size of the codebase.
- Changes carry evidence: what was checked, at which tier, and what was
  declared to change.
- Breaking changes to Rue itself can ship with their migration, which lowers
  the cost of evolving the language before 1.0.
- The library is a standing dogfood of Rue as a tool-building language and a
  completeness test for the primitives.
- A refactoring that must preserve behaviour is a metamorphic test of the
  compiler, so the harness that validates the library also looks for
  miscompiles.
- The language server and a formatter become clients of the same tree and
  facts rather than separate frontends.

### Negative

- **Parser performance.** The lossless tree sits on the compile path that the
  ADR-0071 target measures. The side-table fallback exists for this reason.
- **Retention cost.** Forks and identity below declarations add retained
  state to a daemon whose memory budget is carefully managed. Fork lifetime
  and count need explicit bounds.
- **A new surface to maintain.** Every relation exposed is something the
  compiler must keep answering. The unstable-preview position and projecting
  only from existing query families limit this, but do not remove it.
- **False confidence.** An evidence record says what was checked, not that a
  change is correct. It must name its tier plainly, and "no check ran" must
  be distinguishable from "all checks passed".
- **Comment and layout edge cases.** Deciding which node owns a comment is
  where lossless trees get hard.
- **Rue as a tool-building language.** No closures, and interfaces still in
  preview, may make parts of the API awkward.

### Neutral

- This is not a macro system, not a multi-language tool, and not an IDE.
  Editors are one client of these primitives, after agents.

## Open Questions

1. **The performance threshold for the lossless tree.** What regression
   counts as too slow, as a number in the ADR-0071 regime.
2. **The default check tier.** Which checks gate a behaviour-preserving
   commit by default: static facts and fingerprints only, or affected tests
   as well. Where oracle runs and mechanized equivalence for the core
   calculus fit.
3. **Checked patterns and ADR-0086.** Validating a pattern when a codemod
   compiles means comptime parses a string into a pattern value. That
   computes a value and does not transform syntax, but it needs a ruling
   against the no-macros principle before the pattern type is fixed.
4. **Identity below declarations.** Structural path within a body, content
   hash, or spans re-mapped across edits.
5. **Formatting.** One canonical formatter with no options, applied only to
   touched nodes, or style-preserving edits only.
6. **How migrations are shipped.** A directive on declarations is a
   language-specification change that has to sit with ADR-0086 and ADR-0092.
   Recipes in a conventional directory keep the language untouched.
7. **The shape of the Rue API.** How much type-state to use beyond evidence
   tokens and consumed changesets, and whether the API waits for interfaces
   to leave preview.
8. **The kernel boundary.** Which library entries can be plain Rue and which
   need compiler-implemented moves.
9. **Convergence of the language server.** When the server in pull request
   #3429 replaces its own name resolver with the fact relations and uses
   forks as its unsaved-buffer overlay.

## Future Work

- A control-flow ellipsis in patterns, matched against the CFG.
- Recursive queries over the fact relations.
- Running shipped migrations in a sandbox.
- A codebase representation in which rename is a metadata change. Stable
  identity and structural edits make it possible; nothing here requires it.
- Mechanized equivalence checks for refactorings within the core calculus.

## References

- RUE-505: First-class code mods (design capture)
- RUE-2118: Canonical Rue printer; RUE-2124: lossless source fragments
- Pull request #3429: language server
- [ADR-0061: Supported compiler facade](0061-supported-compiler-facade.md)
- [ADR-0063: Parallel demand-driven incremental compilation](0063-parallel-demand-driven-incremental-compilation.md)
- [ADR-0071: Release-quality compiler performance contract](0071-release-quality-compiler-performance-contract.md)
- [ADR-0074: Structural node identity](0074-structural-node-identity.md)
- [ADR-0083: `rue test` MVP](0083-rue-test-mvp.md)
- [ADR-0085: Persistent compiler daemon](0085-persistent-compiler-daemon.md)
- [ADR-0086: No macros](0086-no-macros-metaprogramming-never-runs-on-syntax.md)
- [ADR-0096: Second-class function parameters](0096-second-class-function-parameters.md)
- [The Go source-level inliner](https://go.dev/blog/inliner)
- [OpenRewrite lossless semantic trees](https://docs.openrewrite.org/concepts-and-explanations/lossless-semantic-trees)
- [rust-analyzer structural search and replace](https://rust-lang.github.io/rust-analyzer/ide_ssr/index.html)
- [Language-parametric reference synthesis](https://arxiv.org/abs/2502.19143)
- [Refaster templates](https://errorprone.info/docs/refaster)
- [Large-scale automated refactoring using ClangMR](https://research.google/pubs/large-scale-automated-refactoring-using-clangmr/)
