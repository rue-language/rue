# Local MCP server

Rue provides a local stdio Model Context Protocol server for coding agents. It
is a thin adapter over the compiler's existing machine-readable interfaces: it
runs the real filesystem driver with `--error-format json`, reads explanations
and error metadata from `rue-error`, and runs the schema-v1 specification index
producer. Its program-aware tools (below) hold a retained compiler host per
root in process. It does not host a daemon or add another compiler frontend.

Run it through Buck so the canonical producer binaries, standard library, and
specification inputs are supplied explicitly:

```console
./buck2 run //crates/rue-mcp:server --target-platforms //platforms:release
```

The release platform matters for the program-aware tools: an unoptimized build
analyses a large program about ten times more slowly.

The Buck target supplies the repository's `//std:std` directory as
`RUE_STD_PATH`, so standard-library imports work without ambient configuration.

Configure an MCP client with that command, the repository root as its working
directory, and stdio transport. The server implements MCP revision
`2026-07-28`; clients may start with `server/discover` and then use
`tools/list` and `tools/call`. Every request must carry that version and client
capabilities in `params._meta` as required by that revision.

The tools are:

- `compile`: compile exactly one root module to a new explicit output path.
- `check`: run the same complete compiler path and remove its temporary
  executable, retaining only the result and canonical diagnostics.
- `explain-error`: query a compiler-owned structured E-code explanation.
- `error-metadata`: query the complete compiler-owned error inventory.
- `spec`: query the canonical schema-v1 specification index. With no
  argument it returns a short index (sections with titles and rule counts,
  error codes with titles); `section`, `specId` and `errorCode` filter it (a
  rule filter also narrows the errors to those related to the matched rules),
  and `full: true` returns the complete index.
- `definition`, `references`: where a name is declared and every use of it.
- `rename`: rename a function, method, field, variant, local, parameter,
  struct, enum or module binding everywhere it is used. Named constants
  (inlined by analysis) and match-pattern bindings have no recorded uses or
  declaration site and are refused.
- `change-signature`: reorder, add or remove function parameters and rewrite
  every call site. An added parameter's `default` is inserted as text at each
  call site and evaluated there, so its names resolve in each caller's scope
  (`default: "scenario"` passes each caller's own `scenario`). The result's
  `behaviour` list notes this for a default that names anything, with how many
  sites resolve those names differently from the first or to nothing
  recorded, and counts call sites that move or drop an argument that is not a
  literal, name or field path.
- `find`, `rewrite`: structural search and rewrite with `$hole` patterns.
- `outline`: the program as a map of handle, kind and one-line signature per
  declaration, grouped by module. Use it instead of reading files.
- `show`: read declarations by handle, as exact source or comment-free
  `form: "dense"` tokens, with use counts and callees.
- `edit`: replace, replace-body, insert and delete declarations by handle in
  one transaction, leading with a `behaviour` receipt.

Compilation tools accept an optional `sourceManifest`. Agents operating in a
bounded build environment should always pass it. Module discovery remains the
driver's root-transitive `@import` traversal: additional positional sources are
not accepted, and the server has no peer project-loading policy. Both tools pin
the canonical internal linker. They compile into an atomically created private
directory owned by the server; only a successful `compile` publishes the
executable, by staging it in the destination directory and using an atomic
no-clobber persist. Copying, permissions, and file synchronization happen before the
cancellation/response claim; only the atomic no-clobber publication is inside
that boundary. Existing destinations are rejected. This keeps compiler
`PendingOutput` files and interrupted output away from caller paths, and the
private directory is removed on every result path.

On Unix, each producer runs in its own process group, so cancellation and EOF
terminate the producer and any descendants (including platform signing tools)
before the request worker is reaped. On non-Unix hosts, Rust's portable process
API can guarantee termination only of the direct producer; Rue MCP does not
claim descendant-tree cleanup there.

Tool results contain both `structuredContent` and an equivalent serialized JSON
text content block for client compatibility. A rejected Rue program is a normal
tool result with `success: false` and the diagnostic objects from
[`--error-format json`](diagnostics.md) preserved. Tool-origin failures use
`isError: true`; protocol errors use JSON-RPC errors. Closing stdin terminates
in-flight compiler children. `notifications/cancelled` terminates the child for
its `requestId` and, as required by MCP 2026-07-28, suppresses its response.
The server accepts at most eight in-flight requests, one MiB per incoming
newline-delimited message, and eight MiB for each producer output stream.
Producer output is drained concurrently from pipes into fixed-cap buffers. On
Unix, descendant teardown closes inherited writers before the readers finish;
on other hosts, reader supervision times out rather than hanging if a
descendant retains a writer. Requests over those bounds fail deterministically
instead of accumulating unbounded memory or process handles.

## Program-aware tools

`definition`, `references`, `rename`, `change-signature`, `find`, `rewrite`,
`outline`, `show` and `edit` (ADR-0099) take the program's `root` and work on the module closure the
driver would compile. The server keeps one `FilesystemCompilerHost` per root,
so a call after the first re-observes the files and reuses the session's
memoized work; each result reports its latency in `time`.

Every fact comes from the compiler:

- Which declaration a use resolves to comes from
  `rue_compiler::unstable::resolved_uses`, a projection of the analysed bodies
  of the executable roots (`main` and exports) and the test roots. It covers
  calls, function references, struct literals and their field initialisers,
  field reads and writes, enum-variant construction and match-arm variants,
  locals and parameters. Type names come from the resolved types of
  signatures, fields, enum payloads, constants (including a type alias's
  value and the generic arguments written in those positions) and annotated
  locals. Type names in casts, generic arguments written inside bodies,
  positions with no written type, and members of structs built by type
  functions are not resolved. Module-binding qualifiers (`m.f`)
  count when the qualified name resolved into the module the binding imports,
  and the enum qualifier of a variant path (`Shape.Circle`) counts as a use of
  the enum.
- Where a declaration is written comes from the parser's declaration locator.
- The lossless syntax tree only narrows a use to its name token and checks
  that a written name is the declaration's own.

Uses the compiler does not record are never reported as references. Same-named
identifier tokens in positions where a use of the target could be written, but
that the compiler did not resolve (bodies no root reaches, named constants,
casts, and inside analysed bodies, branches a comptime condition pruned,
`comptime` blocks, array lengths and type positions), are listed separately
as `unverified`. Strings and comments are never
matched. `rename` and `change-signature` refuse when any unverified site
exists; `rename` alone accepts `unverified: "include"` (rename them too) or
`"skip"` (leave them). A token that reaches the declaration under another
name, such as a call through an alias, a named constant inlined at its use, or
a variant qualified through an alias (`const Shape = geo.Shape;` then
`Shape.Box`), is reported as `throughOtherNames` and is never renamed. Only a
direct alias is recognised: a variant reached through a re-exported alias
(`mid.Shape.Dot`) or an alias of an alias is still taken as a direct use, and a
rename that would rewrite it is refused.

Edits are checked before anything is written. A dry run (the default) applies
them to a private copy of the program's own files, analyses the executable and
test roots there, and reports only the diagnostics the change introduces, with
the changed lines (or the full diff on request). `commit: true` writes the
files, each through a temporary file and a rename, only when no new
diagnostic appears and no file changed since the analysis. When the edited
program compiles, `rename` and `change-signature` also refuse as `capture` an
edit after which a resolved use resolves to a different declaration, or whose
new name could capture a same-named token with no recorded meaning (a named
constant's use, a pattern binding, a body no root reaches); an edit that
breaks compilation is reported by its diagnostics instead. When a root
already fails to analyse, its errors can hide what the edit breaks: the result
reports `checked: "partial"` (otherwise `"full"`), and a commit is refused as
`baseline-errors` unless the caller passes `allowUnchecked: true`. A commit of
exactly the edits the previous dry run checked, to files that have not
changed, reuses that check (`reusedCheck: true`). A request cancelled before
its write writes nothing. Every refusal is a
normal result with a `refused` code, a `message` and, where useful, `detail`.

A `find`/`rewrite` pattern is a Rue snippet with `$name` holes. Matching
compares tokens, so layout and comments are ignored; the whole match and every
hole capture must each be exactly one syntax node, and a repeated hole must
capture the same token sequence. A match inside another match's hole capture is
rewritten inside that capture. A capture or replacement that is not atomic (or
that starts with a block) is parenthesised when an operator or postfix next to
it could bind into it. Every replacement is re-parsed and must stay one piece
of code in the place of what it replaces, in the same role (a statement stays
a statement, a block's value stays its value), or the rewrite is refused as
`bad-rewrite`; an empty replacement may only delete a whole statement or
item. `paths` limits `find` and `rewrite` to files whose path ends
with one of the given paths, and `exclude` skips such files; both compare
whole path components, relative or absolute (`model.rue` selects `src/model.rue`, never
`src/bigmodel.rue`). An entry that matches no file of the program, an empty
entry, and an empty `paths` list are refused.

### Handles: `outline`, `show`, `edit`

A handle names a declaration with the syntax the `name` argument of
`definition`, `references` and `rename` already takes: `f`, `Type::method`,
`Type.field`, `Enum::Variant`, or `file.rue::f` when a plain name is ambiguous.
`outline` always prints the shortest form that resolves to one declaration, so
every handle it returns works in `show`, `edit` and those tools. Handles are
names: they stay valid across every edit that does not rename. Standard-library
declarations are left out unless `includeStd: true`, and `edit` never changes
them. Tests and destructors have no handle.

`outline` rows are `[handle, kind, signature]`, one list per module; the
signature is the declaration's header with comments dropped and trivia
collapsed. `module` filters by path or suffix, comparing whole path components
like `paths` does for `find`; an empty or unmatched `module` is refused
(`bad-arguments`, `no-such-path`). `references: true` adds a use count (`null`
for constants, whose uses the compiler inlines). `outline`, `show` and `edit`
refuse unknown arguments like the other tools.

`edit` takes `ops`, applied as one transaction through the same checked path
as `rename`: a dry run by default, new diagnostics only, `commit: true` writes
atomically. The result reports `checked` and `reusedCheck` as the other writing
tools do.

- `replace {handle, source}`: `source` must re-parse as exactly one declaration
  of the same kind and name, or the edit is refused as `bad-rewrite` (a
  different name is refused with `use-rename`, which points at `rename`).
  Leading comments directly above the declaration are part of it.
- `replace-body {handle, body}`: `body` is one block, braces included.
- `insert {source, after}` or `{source, module}`: after a declaration, inside
  the same type for a method, or appended to a module; indentation is matched
  and one blank line separates.
- `delete {handle}`: removes the declaration, its leading comments and one
  adjacent blank line. Refused with `still-referenced`, listing up to 20 sites
  as the enclosing declaration's handle and `file:line`, while the compiler
  records uses from text the transaction neither deletes nor rewrites. As with
  `rename`, same-named tokens the compiler does not resolve (constants, some
  type positions, bodies no root reaches, programs with errors) refuse with
  `unverified-sites` unless `unverified: "skip"` ignores them or `"include"`
  counts them as uses.

Snippets are parsed with the real parser before anything is applied, and
overlapping ops are refused (`overlap`). Snippets are re-indented onto the
declaration they replace or follow, so copying `show` output back works.

The result leads with `behaviour` and `changes`. `behaviour` is `unchanged`
only when every touched declaration has the same token stream (ignoring
comments and whitespace) before and after, and `may-change` otherwise.
`changes` has one `{handle, change}` per declaration: `added`, `removed`,
`signature` (header tokens changed), `body` (only body tokens changed) or
`layout-only`. `behaviour` is judged on every touched file: its declarations'
tokens are compared before and after, so a token lost or merged anywhere (a
neighbour swallowed by a trailing comment, say) is never `unchanged`, and
unreported neighbours that changed appear in `changes`. `unchanged` ignores
source locations, so line numbers in diagnostics can still shift. Any refused result of a
check carries the same receipt in `detail`.

The compiler type-checks only functions a root reaches (`main`, exports,
tests), so an inserted or edited function nothing calls would pass unchecked.
`edit` lists those in `unchecked` and reports `checked: "partial"` (otherwise
`"full"`); every partial result carries `partialBecause`, a list of
`baseline-errors` (a root already fails to analyse) and `unreached`. The two
causes have separate flags. `allowUnchecked: true` means what it means for
`rename` and lifts only `baseline-errors`; `allowUnreached: true` lifts only
`unreached`, the refusal for edited functions no root reaches (their handles
are in `detail.unchecked`). A `baseline-errors` refusal names the unreached
handles too, so unreached code is never committed without `allowUnreached`.
Declarations in files outside the root's directory are never edited
(`outside-project`, and a name prefers the program's own declarations over
them); the standard library is `standard-library`. A file that changed since
the analysis is `stale`, and declarations the locator cannot place are
`no-declaration-site`. A type whose only change is inside its methods has no
row of its own in `changes`. Inserted text keeps the file's line ending and tab
indentation, and a snippet ending in a `//` comment is put on its own line.
Module arguments match whole path components. `Type.name` selects a field and
`Type::name` a method, so a field and a method may share a name; variants take
either form.

These tools add no work to compilation: the projection runs only when a tool
asks for it.

