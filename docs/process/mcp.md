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
directory, and stdio transport. `--root PATH`, or the variable `RUE_MCP_ROOT`,
names a program for the server to analyse as it starts; without it, the first
call that names one does. The server implements MCP revision
`2026-07-28`; clients may start with `server/discover` and then use
`tools/list` and `tools/call`. Every request must carry that version and client
capabilities in `params._meta` as required by that revision.

For agents:

- **Instructions.** `server/discover` returns short `instructions`: read the
  primer before writing Rue, and pick the tool that fits the job.
- **Primer.** [Rue for agents](rue-for-agents.md) is a primer for a model that
  knows Rust. It is served by the `primer` tool and as the resource
  `rue://primer` (`resources/list`, `resources/read`).
  `//crates/rue-mcp:primer-test` compiles and runs its examples.
- **Compact tool list.** `tools/list` is kept small: the `tools` array is
  about 7.4 KB, because a client re-sends it every turn. Each tool gets one
  line, and its listed schema keeps names, types, enums and required keys. A
  list of objects (`ops`, `sites`, `rules`, `changes`, `steps`) is one line
  that says what each must have. How a declaration is named is written once,
  at `show`. Options that most calls do not need, such as `path`, `kind`,
  `unverified` and `makePub` (`UNLISTED_OPTIONS` in `main.rs`), are accepted
  but not listed, and so is the tool `error-metadata`.
- **Nested arguments.** A list or an object may also be sent as its JSON text
  (`bindings: "{\"routing.rue\": \"r\"}"`), at any depth, which is what some
  clients do with an argument whose type they were not told. A boolean may be
  sent as `"true"` or `"false"` and an integer as its decimal text. Text that
  does not parse, or is of another kind, is refused with the shape that is
  wanted. An argument that takes text, such as a parameter's `default`, is
  never parsed.
- **Full docs.** `help {tool}` returns a tool's full description and
  documented schema, which the server validates every call against,
  including each alternative form (`anyOf`) and unknown keys in closed objects. `help`
  with no tool lists every tool with its required arguments and one line. An
  argument error (-32602) ends with `see help {tool}`.
- **Single-tool surface.** `--surface single` exposes one `rue` tool taking
  `{op, ...arguments}`, for comparing the two surfaces in evals. It carries the
  editing tools' annotations (not read-only, destructive, not idempotent).
  Only `rue` is callable there: calling another tool by name is refused with
  the `{op: ...}` form to use. A missing, non-string or unknown `op` is
  refused (`unknown op` for an unknown one), and argument errors end with
  `see {op: "help", tool: ...}` instead of `see help {tool}`.

The tools are:

- `compile`: compile exactly one root module to a new explicit output path.
- `check`: run the same complete compiler path and remove its temporary
  executable, retaining only the result and canonical diagnostics.
- `explain-error`: query a compiler-owned structured E-code explanation.
- `error-metadata`: query the complete compiler-owned error inventory.
- `spec`: query the canonical schema-v1 specification index. With no
  argument it returns a short index (sections with titles and rule counts, and
  the error codes); `section` (a chapter `4` or a section `4.2`), `specId`,
  `errorCode` and `query` (every word in an error's code, name or title, or a
  rule's id or title, in any case) filter it, and `full: true` returns the
  complete index. Filters combine: an error code, or a query that matches an
  error, selects the error's related rules (a query also selects rules by
  title), so with a section it gives those rules in that section, and a rule
  filter narrows the errors to those related to the matched rules. An unknown
  error code is an error, a query of only whitespace is an invalid argument,
  and an answer nothing matches, or an offset past its end, carries a `note`. Every answer
  is one page of about 7 KB at most; `next.offset` continues it, and an
  `offset` without a filter pages the complete index. A single entry larger
  than the page limit is still returned whole, as a page of its own.
- `definition`, `references`: where a name is declared and every use of it.
- `rename`: rename a function, method, field, variant, local, parameter,
  struct, enum or module binding everywhere it is used. Named constants
  (inlined by analysis) and match-pattern bindings have no recorded uses or
  declaration site and are refused.
- `change-signature {root, changes: [{name, params, remove}]}`: reorder, add
  or remove function parameters and rewrite every call. All the changes are
  made together and checked once. [A large change](#a-large-change-as-one-script)
  shows it on 384 functions.
  - **`name`** is one function, a glob over handles (`system_*.rue::evaluate`)
    or a list of either. Every function it names gets the same `params`.
    `matched` says how many functions each glob found; one that finds none is
    refused as `no-such-function`, and a function named by two changes as
    `duplicate-change`.
  - **An added parameter** is `{name, type, default}`, with the type and the
    default written as in the function's own module; the tool writes
    `model.defaults()` where another module needs it. `mode: "borrow"` or
    `"inout"` sets how it is passed, and the calls say `borrow` or `inout` to
    match. An `inout` default must be a place.
  - **The default** is evaluated at each call, which `behaviour` says when it
    is more than a literal or a constant. A name the function's module does
    not declare means what each caller means by it (`default: "scenario"`
    passes each caller's own `scenario`). A name that does not reach a call,
    or means something else there, is refused as `needs-decision`, listing
    those calls.
  - **`sites: [{in, value}]`** on an added parameter gives some calls another
    argument, written as at that call. It works as `add-field`'s does.
  - **`behaviour`** also counts the calls that move or drop an argument that
    is not a literal, name or field path.
  - **Comments** above an argument or parameter, or after it on its line, go
    where it goes. One that cannot, such as a comment on a line of several
    arguments, stays, and `behaviour` counts those lists.
  - **Destructors.** A function drops what is passed to it by value, its last
    parameter first. What a call builds only to lend it (`borrow D { n: 1 }`)
    or to read a field of it (`D { n: 1 }.n`) is dropped by the call. Adding
    an argument of either kind whose type has or holds a destructor, or
    reordering two, therefore starts `behaviour` with a
    `BEHAVIOUR CHANGE (requested):` line and sets `behaviourChanged`. Removing
    one is refused as `needs-decision` unless `allowDropChange: true`, as for
    `remove-field`. A destructor that runs inside an argument, as in
    `make().n` or `{ let d = D { n: 1 }; d.n }`, is not looked for: such an
    argument is counted with those that are not a literal, name or field path.
  - **`unverified`** is about calls in code the compiler cannot check (see
    "What is checked"): `refuse` them (the default), `include` those
    whose written name leads to the function, or `skip` them, where they no
    longer compile. What is left alone is listed under `possiblyAffected`,
    each as `path:line:column`.
  - A function used as a value (`apply(f)`, `const g = f;`) is refused as
    `function-reference`, since its type would change. A call in a generic's
    body that reaches two changed functions with different results is refused
    as `conflicting-calls`.
  - The result gives the number of `functions` and `calls`, and the first ten
    functions with their own counts under `changed` (`moreChanged` counts the
    rest).
- `change-return-type {root, name, type, wrap, call}`: give functions another
  return type, and say once what becomes of the values and of the calls. `name`
  is one function, a glob or a list, as for `change-signature`.
  - **`wrap`** is an expression with one `$value` (`Parsed { value: $value }`),
    put around each value returned: after each `return`, and at the end of the
    body in each branch of an `if` or `match` and in blocks. An expression that
    never ends, such as `@panic("..")`, stays as it is. A function that
    returned nothing returns `wrap` of `()` at each `return` and where it ends;
    its `wrap` needs no `$value`, so `wrap: "7"` makes it return 7. Text in a
    string or a comment is no hole.
  - **`call`** is an expression with one `$call` (`$call.value`), put around
    each call. `sites: [{in, value}]` gives some calls other text, written as
    at that call.
  - Without `wrap` or `call` the values or the calls stay as they are. The dry
    run's `newDiagnostics` then says which do not fit the new type.
  - **Names** in `type`, `wrap` and `call` are written as in the function's
    own module; a call elsewhere gets `model.value_of(..)`. A name that does
    not reach, or that a local hides, is refused as `needs-decision`.
  - **Numbers** take their type from the code around them, so `100 + 100` in a
    function that now returns a `u32` is no longer a sum of `u8`s, and neither
    is `f() + 200` where it is called. That is refused as `type-change`, with
    the place, unless `allowTypeChange: true`.
  - **`?`** returns what it finds as it is. `behaviour` counts those in a
    function whose values are wrapped.
  - Calls in code the compiler cannot check are `unverified`, as for
    `change-signature`. A function used as a value is refused as
    `function-reference`.
- `extract-struct {root, type, fields, into, name}`: move some fields of a
  struct into a new struct `into`, which the old one holds in the field `name`,
  where the first of them was.
  - **Uses.** `t.x` becomes `t.at.x` wherever it is read, written or lent. A
    literal gets `at: Point { .. }` around those fields, in its own layout. A
    literal that copies all of them from one variable, or a field of one, gets
    `at: t.at`, when the new struct can be copied. A struct pattern takes `at`, and a second `let`
    after it, or at the start of the match arm, takes that apart.
  - **The new struct** is declared in front of the old one, with the fields'
    comments. It is `pub` if the old one is, and `@copy` if the old one is or
    everything it holds can be copied, which `behaviour` says. Other files
    reach it as they reach the old one, and get an import of it where they
    import only that.
  - **Order.** Fields that are apart in a literal are put next to each other,
    so some are evaluated sooner. It is refused as `needs-decision` where that
    could show, and `behaviour` has a `MAY CHANGE:` line where it differs only
    when one of them stops the program: which of two traps comes first, or what
    has been done by then. The same line says when fields with
    destructors are dropped in another order, and when some code measures the
    layout. A failed `@assert_eq` of the struct prints its fields in their new
    place, which `behaviour` says where the program has one.
  - A field's comments, above it and at the end of its line, go with it in the
    declaration, a literal and a pattern.
  - `@offset_of` of a field that moves, generic code that reads a field of that
    name of several types, and a local that hides the name a literal would need
    are `needs-decision`. A struct with `@repr` is `not-supported`.
- `inline-struct {root, field}`: put the fields of a struct in the place of the
  one field that holds it, the reverse of `extract-struct`.
  - **Uses.** `t.at.x` becomes `t.x`. A literal's `at: Point { .. }` becomes
    those fields, in their order and with their comments; a comment behind a
    field stays behind it. Where the value is read whole, one is built from the
    fields if its struct is `@copy`: as a value, an intrinsic's argument
    (`@assert_eq(b.at, ..)`) or what a method that takes `self` by value is
    called on. Otherwise it is `needs-decision`, as is a method that borrows
    it or changes it, a loan of it, an assignment to it, a field value that is
    no literal (`at: mk()`) and a pattern that binds it.
  - The fields go where the one was, so nothing is evaluated or dropped in
    another order. `behaviour` has a `MAY CHANGE:` line when some code measures
    the layout. The inner struct stays declared.
  - `name-taken` says that both structs have a field of one name. A struct with
    `@repr`, a destructor of its own or `linear` is `not-supported`.
- `split-field {root, type, field, into, seeds, default, rest, constants, sites,
  keep}`: split a field that holds two kinds of value, such as a token's
  `value` that is a number or the id of a name, and move every use of one kind
  to the new field `into`.
  - **Which uses move.** `seeds` name what holds only the kind that moves, as
    for `introduce-newtype`. Values are followed from them both ways, through
    `@intCast`, parentheses and the elements of lists too. A write moves when
    its value comes from there, a read when its value goes there. A number
    that is calculated with, or is written or compared as one, stays. A
    constant says nothing, and stays. `moved`, `stayed` and `both` list the
    uses with the reason, `why` the chains back to a seed, the longest first.
  - **Tags.** A field beside the split one, such as `kind`, may tell the kinds
    apart. What is written with each of its values is worked out through
    variables, parameters and calls; `tags` says which field each is for. A
    read under `if t.kind == INT`, its `else`, a `match` on it, or after a
    branch that leaves, is given the field of the values that are left. The
    tag has to be set only where the struct is made. `expect(token.INT).value`
    is given the field of `INT` too, unless what is done with it says another,
    but that proves nothing.
  - **Parameters.** One that brings both kinds to the field, as in
    `push(kind, value)`, is split like the field: it gets a second one after
    it, and each call passes the value for one and a filler for the other.
    A copy of the field from one value to another copies both.
  - **Fillers.** `default` is what the new field gets where the value stays,
    `rest` what the old one gets where it moves (`default` if left out). Both
    are constant expressions, written as in the struct's module. `constants:
    {"0": "NO_NAME"}` declares a name for one beside the struct.
    Where a value that moves is a constant in another arm, or starts as one
    (`if word { intern(s) } else { 0 }`), that constant is a filler too when
    it has the value of `rest`, and becomes `default`; `fillers` lists each.
    It stays when the code also calculates with the variable or compares it
    with a constant.
  - **Refused.** `needs-decision` lists what is of both kinds (a variable, an
    `if` whose branches differ, the field of two values compared, a value that
    goes on to both) or has no sign of either (one that is only printed or
    compared with 0, or goes where it is not followed). Nothing is changed, and
    a read is never left on the old field without being listed. The refusal has
    `sites: [{in, line, value}]` with an entry for each line, with a `column`
    where a line uses the field more than once: set each `value` to a field and
    pass them back. `lines: [first, last]` takes a range, and an entry with
    neither a whole function. `keep` is a slot where values of
    another kind join, which is not followed. `nothing-moves` and `one-kind`
    say that the field does not hold two kinds by these seeds. The old field
    stays and would hide a use that was missed, so one in code that is not
    analysed is `unverified-sites`.
  - `behaviour` says whether a tag, or an answer in `sites`, proves that each
    read takes the field that was written. If not, its first line ends with
    how many uses are unproven, a `MAY CHANGE:` line says how many writes put
    a filler there, and `unproven` lists every read that is not proven. Those
    decided on weak evidence alone (what is done with the value, such as
    counting with it, comparing it or printing it, or the tag it was asked
    for with) come first, and `byUse` counts them. Where such a read meets a
    stronger sign, the declaration of its variable or a tag that may be one
    written only with the other field, it is `needs-decision` instead. To
    give the kind a type next, call `introduce-newtype` with the seed `T.into`.
- `convert-to-method {root, name, self}`: make a function a method of the
  struct that its parameter `self` is of (default the first such parameter),
  and every call `f(borrow x, a)` a call `x.f(a)`. `convert-to-function {root,
  name: "T.m"}` does the reverse.
  - The struct has to be in the function's own module: `other-module` names the
    `move` to do first. An enum has no methods in Rue.
  - A method that takes `borrow self` or `inout self` is called on a place
    (spec 6.4:27), so a call that lends a temporary is `needs-decision`. So is
    one where the argument was not the first and evaluating it before the
    others could show. Where that differs only when one of them stops the
    program, `behaviour` has a `MAY CHANGE:` line.
  - The comments directly above the function go with it, and one behind its
    `}`. Where a comment would be lost, in a call too, it is `needs-decision`.
  - A function with a type parameter is refused as `comptime-parameter`: the
    compiler cannot build a method with one of its own yet (RUE-2706).
  - A function used as a value is refused as `function-reference`. Constants
    that only give the function another name are removed and listed in
    `removedNames`.
  - The function is put after the struct, `pub` if the struct is. `self` names
    its first parameter and `newName` the function; `mut self` becomes a
    `let mut` at the start of the body.
  - A function drops its parameters last to first. `behaviour` has a
    `MAY CHANGE:` line when parameters with destructors are dropped in another
    order than before, or `mut self` before the others.
  - A call in generic code, on a value of one of its type parameters, is
    `needs-decision`: a function takes one type only. A method that an
    interface asks for, of a struct that is said to conform to one, is refused
    as `conformance`.
- `add-field {root, type, field, fieldType, default}`: add a field to a struct
  (last, or `after` / `before` another) and give every literal of it a value.
  - **Literals** are the ones the compiler resolves to the struct: by its
    name, `module.Name`, an alias or `Self`, inside other literals and in
    tests. The value goes in declaration order where the literal follows that
    order, otherwise last, on a line of its own where the others have one.
  - **`default`** is one expression, written as in the struct's own module;
    the tool writes `model.START` where another module needs it. It is
    evaluated at each literal, which `behaviour` says when it is more than a
    literal or a constant. A name that is private, not imported or means
    something else at a literal is refused as `needs-decision`, listing those
    literals.
  - **`sites: [{in, value}]`** gives some literals another value, written as at
    that literal. `in` is what they are written in: a function, `T.method`, a
    type, a module, a test written `test NAME` (`test main` is the test, `main`
    the function), or a glob over those (`*_tests.rue::*`, `test add*`). A
    glob selects tests only when it starts with `test ` or is `*` alone
    (`*`, `file.rue::*`). A file name takes everything in the file, tests too,
    also as a glob (`*.rue`). `\*` and `\?` stand for the characters
    themselves.
    The last entry that matches wins; one that matches nothing is refused as
    `no-such-site`.
  - **A value that names what you have still to add**, such as a parameter or
    a constant, is refused as `needs-decision`. `detail.script` is then the
    call to make instead: the arguments of a `script` that declares it and
    then adds the field, with `<type>` and `<value>` for you to fill in. Where
    it is a module of the program, the script imports it. The declaration is
    `pub` when a literal in another directory needs it, as private is per
    directory (spec 10.3:2).
  - **Copies carry the field.** A literal that copies another value field by
    field (`S { a: s.a, c: s.c }`) gets `b: s.b`, not the default, when it is
    clearly a copy: it copies every field, two or more, or, of six or more, all
    but a quarter, and takes nothing from a second value. The field's type must
    be one that can be copied: a number, a `bool`, a pointer, a `@copy`
    struct, or an enum that holds only those.
    `behaviour` says so first, `behaviourMayChange` is true and
    `sites.carriedAt` lists them. Those that copy half of the fields, such as
    a reset or a mix of two values, and copies for a type that moves, get the
    default and are listed in `sites.maybeCopies`. `copies: "carry"` carries
    the field at all of these; `copies: "default"` gives every literal the
    default and lists the copies under `review`. `remove-field` takes such
    copies out again.
  - **`review`** also lists functions that read all or nearly all of the
    fields one by one (an equality, a hash, a printer): they compile, but may
    need the new field.
  - **Layout.** `review` lists each `@size_of`, `@align_of` and `@offset_of` of
    the struct or of a type that holds one, such as another struct or an array,
    and those of a type parameter, which may be one. A pointer or a slice to it
    does not count. Where there are any, `behaviourMayChange` is true and
    `behaviour` says how many places measure the layout. `remove-field`,
    `add-variant` and `remove-variant` do the same.
  - A struct pattern, which must name every field, gets `field: _`, or
    `needs-decision` when the new field's type is linear. A field that is
    not Copy in a `@copy` struct is refused as `not-copy`. Fields have no
    visibility of their own.
  - The structs a type function builds (`fn Pair(comptime T: type)`) have no
    declaration the tool can change and are refused as `not-a-struct`.
  - A type that has a destructor (`drop fn`), or holds one in a field, an
    array, a variant or a generic's argument, changes what runs: `behaviour`
    then starts with a `BEHAVIOUR CHANGE (requested):` line and
    `behaviourChanged` is true. A type function of the program is looked
    through when its body ends in the struct or enum it builds; a type the
    tool cannot see into counts as having one. std's collections only release
    memory, so only what they hold counts.
- `remove-field {root, field: "T.field"}`: remove a field and its initializer
  in every literal. It is refused as `still-read` while anything reads or
  writes the field, and as `needs-decision` where an initializer does more
  than give a value, such as a call or arithmetic that can panic.
  - It is also refused as `needs-decision` when the field's type has or holds a
    destructor, as above: a value built for the field would no longer be
    dropped, and one moved into it would be dropped elsewhere.
    `allowDropChange: true` removes it anyway and says so first in
    `behaviour`.
  - `review` lists the comparisons (`==`, `!=`, `@assert_eq`, `@assert_ne`) of
    values that are, or hold, the struct. Two values that differ only in the
    removed field become equal. `add-field` lists them when its values differ.
    Where there are any, `behaviourMayChange` is true.
- `add-variant {root, type, variant}`: add a variant to an enum, written
  `Name` or `Name(T, U)` (last, or `after` / `before` another), and an arm in
  every `match` that needs one.
  - **A `match` needs an arm** when it names variants of the enum and has none
    for all other values. That includes one where the enum is inside another
    variant's payload: `Result.Err(E.A)` and `Result.Err(E.B)` gain
    `Result.Err(E.New)`. The arm follows the order of declaration where the
    others do, otherwise it goes last, and is spelled as its neighbours are.
  - **The arm's value** is `default`, written as in the enum's own module, or
    the one that `sites: [{in, value}]` gives for that `match`, both as for
    `add-field`. Without either, the call is refused as `needs-decision` and
    lists the matches, so a call without `default` asks which there are. So is
    a `match` whose arms tell apart other payload values as well, such as
    `P.Two(E.A, E.B)`, until `sites` gives it a value.
  - **`bind: ["w", "h"]`** names the payload's values. An arm binds those that
    its value uses and writes `_` for the rest.
  - **`review`** lists the matches whose `_` arm, or other arm for the rest,
    takes the new variant, since they compile unchanged and may be wrong.
    `sites` gives one an arm of its own, before that one. An arm that takes
    some of the new values is listed as well: `P.Two(E.A, x)` comes before a new
    `P.Two(_, E.New)`. So are comparisons with a variant of the enum
    (`e == E.A`) and the places that measure its layout, as for `add-field`.
  - An enum that a type function builds has no declaration the tool can change
    and is refused as `not-an-enum`.
- `remove-variant {root, variant: "E.Name"}`: remove a variant and every arm
  whose pattern names it. It is refused as `still-built` while anything uses
  the variant as a value, a comparison included; a script can change those
  first. The removed arms, which could not run, are listed under `review`.
- `set-visibility {root, name, pub}`: make functions, types and constants `pub`
  or private. `name` is a handle, a list, or a glob such as
  `geometry/*.rue::clip_*`. Visibility in Rue is per directory, not per file
  (spec 10.3), so `pub: false` is refused as `still-used-outside`, with the
  places, only while a file of another directory uses the declaration. Methods,
  fields and variants go with their type and cannot be changed on their own.
  `already` lists what was as asked.
- `move {root, name, to}`: move functions, types and constants to another file
  of the program, or to a new one in an existing directory of the project. A
  type takes its methods and its `drop fn` along, and everything its comments.
  - **Uses** are written for the new place everywhere: a bare name in the old
    file becomes `routing.route_cost`, another module's path changes its
    module, and a path in the target becomes bare. What moves gets the same
    treatment for what it leaves behind. The imports and aliases this needs are
    added (`imports.added`). None is removed: `imports.nowUnused` lists the
    ones the move left without a use.
  - **An import is named** after its file, or as `bindings: {"routing.rue":
    "r"}` says. When a local, a parameter or another declaration has the name,
    the call is refused as `needs-decision`. So is a use that can take no path:
    an array's length.
  - **`pub`**: a moved declaration becomes `pub` when a file of another
    directory uses it, as `madePub` lists. When it uses something that is
    private to a directory it leaves, the call is refused as `needs-pub`;
    `makePub: true` makes those `pub`, and `with: [..]` takes them along. The
    refusal suggests in `with` the ones nothing else uses.
  - **Place**: after the last item that is not a test, or `after` / `before`
    another.
  - **Refused** as well: an import or `main` (`not-movable`), a name that the
    target has (`name-taken`), a file that is there but not in the program
    (`file-exists`), a path outside the project, and the file `std/_std.rue`, which would be
    the standard library of the whole project (`outside-project`).
  - Modules may import each other in Rue (spec 10.2:4); `behaviour` says when
    the move makes two do so.
  - Moving back restores the text of the declarations and their uses. It leaves
    the added imports and the `pub`s, an emptied new file, a spelled-out
    `S { x: x }`, and one name for a module that was reached in several ways.
- `move-file {root, from, to}`: rename a module's file, or move it to another
  existing directory of the project, and write every `@import` for where it is.
  - **Imports** of the file change in every file the program reads, in code
    no root reaches too; files it does not read are below. A
    file that changes its directory has its own relative imports rewritten.
    The names that the imports are bound to stay; `rename` changes those.
  - **`pub`**: what the file and the directory it leaves use of each other and
    is private is refused as `needs-pub`; `makePub: true` makes it `pub`.
  - **Refused** as well: the program's root or a symbolic link (`not-movable`), a file that exists
    (`file-exists`), a directory that does not (`no-such-directory`).
  - The commit writes the new file and the importers first and removes the old
    file last. Build files and documents that name the file are not changed.
  - **Files the program does not read**, such as a test file that the root
    does not import, are not changed. Those under the root's directory whose
    text imports the file are listed in `notImported` as `path:line`.
- `extract-function {root, in, name}` with `snippet`, `from` and `to`, or
  `lines: [first, last]`: move statements, or one expression, of a function,
  method or test (`in: "test NAME"`) into a new function, and call that. The
  text moves as it is, comments included. A method of a type that a function
  builds is named by that function: `in: "Stack.push"` for
  `fn Stack(comptime T: type) -> type`. Comments and strings do not count when
  a snippet is looked for, unless it is in one.
  - **Parameters** are the locals the code uses, passed by what the compiler
    recorded of each use: by value when the code moves the local or it is a
    plain number or `bool`, `borrow` when it is only read, `inout` when it is
    changed. A constant or alias declared in the function is
    copied along.
  - **The result** is the last expression, or the local the code declares and
    the rest of the function uses. Two of those are refused as
    `several-results`.
  - **Place**: after the function. Code that uses `self`, `Self` or a type
    function's parameters becomes a method of the same type. For another
    module, follow with `move` in a script.
  - **`leaves-function`** lists each `return`, `?`, `break` and `continue` that
    would leave the new function instead of the old one. A `return` is fine
    when the selection runs to the end of the function.
  - **Drops**: a local with a destructor that the code declares and does not
    move is dropped when the new function returns, so earlier. `behaviour`
    names those, with `behaviourMayChange`.
  - **Types** that no text spells, such as those of a generic's local, are
    asked for as `needs-decision`: `types: {"x": "T", "result": "T"}`.
  - **Refused** as well: a place that is written to or lent (`not-a-value`),
    part of an expression or statement (`not-a-whole-part`), a name the module
    or the function has (`name-taken`), the address of a local
    (`not-supported`), and code the compiler cannot check (`not-analysed`).
- `inline-function {root, name}`: put a function's or method's body where it is
  called and remove the function when no call is left. `sites` limits it to the
  calls inside some declarations, named as for `add-field`.
  - **A function that stays**: one that is `pub`, since a program with another
    root may call it, or that a constant gives another name (`const f = lib.f;`).
    `keptBecause` says which. `keep: false` removes a `pub` one, and is refused
    as `function-reference` while a constant names it. `keep: true` keeps any.
  - **Arguments** are evaluated once and in the order they are written. A name
    or a constant goes where the parameter was, in parentheses where they are
    needed. Any other argument becomes a `let`, unless the body starts by using
    it.
  - **The call** becomes an `expression`, a `block`, or, when it was a whole
    statement, `statements` (`nothing` for an empty body); `sites` says which.
    It stays a block when a name of the body is used after it, or when the body
    owns something with a destructor, so that it is dropped when it was.
  - **Names**: what the body names is reached through the file's import of the
    function's module, or refused as `needs-import`. A local of the body gets
    another name (`t_2`) when an argument uses its name. A local at the call that hides a
    name of the body is refused as `capture`.
  - **`leaves-function`**: a body with an early `return` or `?` can only replace
    a call whose value the caller returns.
  - **Refused** as well: a function that calls itself (`recursive`) or is used
    as a value (`function-reference`), and as `not-supported` what has no
    text with the same effect, such as an `inout` argument whose index is
    computed (`a[i + 1]`), and a method of a type that a function builds.
  - **What an accessor lends** (`borrow xs.get_ref(i)`) cannot be kept in a
    variable, so the body looks it up at each use. That needs an argument that
    gives the same each time. Here and where a place such as `a[i]` is lent,
    `behaviour` says when an index out of bounds would trap later than it did,
    or not at all where the body does not use it.
  - A dry run whose check finds new errors is refused as `new-diagnostics`, as a
    commit is. `extract-function` does the same.
  - Calls in code the compiler cannot check are `unverified-sites`, as for
    `change-signature`.
- `extract-variable {root, in, snippet, name}`: bind one expression of a
  function, method or test with a `let` before its statement, and write the
  name in its place. In a match arm without a block the arm gets one.
  - **`all: true`** does so for each place that is written the same and has the
    same value: nothing the expression reads may change in between. `left` lists
    every other place with that text and the reason, such as that a name in it
    is another variable there.
  - **Effects** are looked up through calls, so `v.len()` is known to only read
    `v`. Where the compiler does not say which method a call means, the call is
    taken to do what any method of that name does.
  - **Moving it first** is refused where it would show: `order` (the statement
    does something before it that affects it, or the other way round),
    `not-always-evaluated` (it is after `&&`, and could trap or do something),
    `evaluated-again` (it is the condition of a loop that changes it).
  - **The type** is written only where the expression does not say it, as for a
    number that is not an `i32`. `type` gives one the tool cannot write.
  - **Several places** with that text are `ambiguous`: give `line`, or `all`.
- `inline-variable {root, in, name}`: put the value of a `let` where the
  variable is used, and remove the `let`. Its comments stay.
  - **Any number of uses** is fine for a value that only computes, while nothing
    it reads changes before them (`order`). One that does something, moves what
    it reads or has a destructor must be used once and always: `used-again`,
    `evaluated-again` and `not-always-evaluated` say why not.
  - **Refused** as well: a variable that gets another value or is lent `inout`
    (`assigned`), and a value with a name that is a different local at the use
    (`capture`). `not-a-place` is a value whose method borrows it, and
    `needs-type` one whose type only the `let` says.
  - A value that nothing uses goes. It stays as a statement when it does
    something, calls what may trap, or has a destructor. `behaviour` says so
    when arithmetic that goes might have trapped.
- Both compare the types of what is left in the function before and after the
  edit. A number is of the type that the code around it says, so
  `let d: u8 = 200; let e = d + d;` would become a sum of `i32`s: that is refused
  as `type-change`. Both say in `behaviour` when a trap or a destructor would
  come at another time.
- `find`, `rewrite`: structural search and rewrite with `$hole` patterns.
  `paths` and `exclude` choose files; `in` limits the matches to code inside
  some declarations, named as in `sites` above
  (`in: "system_*.rue::inspect_regions"`). An `in` that names nothing is
  refused as `no-such-scope`.
- `introduce-enum`: turn a family of integer constant functions
  (`pub fn MODE_COST() -> u64 { 1 }`, named by `constants` or `prefix`) into
  an enum declared where the first constant is, with variant names derived
  from the constant names (`MODE_COST` becomes `Cost`) unless `variants`
  names them. The values are followed through the compiler's resolved uses:
  a local, parameter, field or function result joins the family when a
  `let`, assignment, argument, field initializer, return or `==` comparison
  carries a constant's value into it. Each constant call becomes its variant,
  each family slot's written primitive type becomes the enum, an integer
  literal that equals a constant's value becomes its variant, and an
  `if`/`else if` chain of two or more tests of one place against the
  constants becomes a `match` (the final `else`, if any, becomes the `_`
  arm; an else after tests of every constant is dropped). A chain that also
  tests something else, or tests a literal, is left as `if`, since enum
  values compare with `==`. The constants are
  removed unless code the compiler did not analyse still names them; those
  uses are listed under `unanalysed` and the functions are kept. Rue has no
  conversion between an enum and an integer, so the tool refuses as
  `needs-decision`, listing each site with a reason, when a family value is
  used as a number (arithmetic, ordering, an index, an intrinsic, a method
  receiver), passed to a call it cannot follow, or flows into a file it
  cannot edit, and when a value of unknown origin flows into the family. A
  literal that equals no constant (a placeholder default) is such a site
  until `placeholder` names a new variant for it (`placeholder: "Unset"`).
  Literals compare by value (`0x2` equals `2`). The non-constant value
  becomes a variant of its own, as if the family had a constant for it, so
  comparisons still tell it apart, a chain's final `else` stays as the `_`
  arm, and nothing changes meaning. A new variant needs every non-constant
  literal in the family to have one value; with several, each is a site and the
  reason says to add constants for them. Naming an existing variant
  (`placeholder: "Distance"`) merges the value, or all of them when the
  family holds several (`0` and `7`), into that variant: an openly
  requested behaviour change, the same as rewriting those literals to the
  constant before converting. The tool does not try to prove the merge
  harmless; code can no longer tell the value from the variant, including
  in comparisons and equality of values that contain it. The result then
  carries `behaviourChanged: true` and, as its first `behaviour` entry, a
  note starting `BEHAVIOUR CHANGE (requested):` that lists every merged
  site (twenty, then a count). A literal the program compares directly with
  a family value (`m == 0`) is never merged; it stays a site. The refusal's
  message offers the choices in order: a new variant, an existing variant
  (a behaviour change), or editing the literals first. Each constant
  must be a function without parameters whose body is a single integer
  literal: a named `const` is inlined by analysis, so its uses cannot be
  followed. Other refusals: `not-a-family` (fewer than two constants, mixed
  modules, types or duplicate values), `not-a-constant` (a body that is not
  one integer literal), `not-a-call`, `name-taken` (also when a parameter,
  `let` or pattern binding in the enclosing function is named like the head
  of an inserted path, or an enclosing function's parameter is, such as a
  type function's comptime parameter, which would capture it), `capture` (the check found
  an inserted variant path or type resolving to anything but the new enum)
  and `bad-name`. Also needs-decision: a value stored into an array element
  or a field the tool cannot follow, and a value returned from `main`. The
  result lists the retyped slots by name (`retypedSlots`, thirty, then a
  count). Removal takes exactly the constant's own span: its `///` doc
  lines only when it is the first item on its line, a comment at the end of
  the line only when it is the last, and attribute and doc lines inside its
  span (all counted in `behaviour`); other items on the line and plain `//`
  comments stay, and removal leaves at most one blank line, none at the end
  of the file. The switch `RUE_MCP_TEST_SKIP_BINDING_CHECK` (debug builds)
  exists only for the protocol test of the resolution check.
  Inserted lines use the line ending of the line they go into. Functions no
  root reaches are converted and checked too, with `unverified` and
  `unreached` as for `introduce-newtype`. A constant also used where no code
  runs, as in an array's length, keeps its function and is listed under
  `unanalysed`.
  When more than thirty sites need a decision and one struct field or
  parameter that something other than the constants flows into (a literal
  that is none of them, or an untraced value, directly or through other
  slots) explains at least half of them (cutting it out of the value flow
  takes those sites out of the family), the refusal names it first under
  `mixedSlots` (`Expr.a (path:line): holds the constants' values and
  also other values; N of the sites go through it`, and the shortest chain of
  flows by which the constants get there), says to give the
  constants their own field or split the slot, and lists only five sample
  sites with the exact count. When the flood is numeric uses of a slot that
  holds only the constants, the message instead says the sites use the
  constants' values as numbers, mostly through that slot, with no advice to
  split it, and still lists under `mixedSlots` any mixed slot that explains
  at least a tenth of the sites (a site can pass through several slots, so
  the counts need not add up).
- `introduce-newtype`: wrap a primitive in a named single-field type,
  declared as `@copy struct Name { value: u64 }` (`field` names the field)
  before the item holding the first seed, and retype the slots its values
  flow into. Seeds are fields (`T.field`), functions (their result) or
  parameters (`f(param)`), all written as the same primitive. Values are
  followed forward only, through `let`, assignment, argument, field
  initializer and return: a slot joins when a wrapped value flows into it,
  and a plain value flowing into the family is wrapped where it enters
  (`Name { value: x }`) rather than pulling its source in. A wrapped value
  used as a number, compared with a plain value, or passed or stored where
  a plain value is expected is unwrapped (`x.value`); `==` between two
  wrapped values stays, since it compares the one field. Both keep the
  exact value, so what the program does never changes, unless `fallback`
  (below) asks for it. Slots it cannot retype (std, outside the root, a
  different written type such as a generic, `main`'s exit code) never
  join. A file that needs the type but does not import its module gets the
  import when the module's file name names nothing at its top level, and
  is a `needs-decision` site otherwise. A shorthand initializer of a retyped
  field is written out (`id: Id { value: id }`), and one that puts a retyped
  variable into a field kept plain too (`id: id.value`). Inserted types, constructions and field reads
  are checked to resolve to the new declaration, and a same-named binding
  in scope is refused up front as `name-taken`. The result lists retyped
  slots, wrap sites and unwrap sites with reasons (twenty each, then a
  count).

  A seed with `*` or `?` takes many slots at once: every parameter and result
  that is written as the seeds' type and whose name fits, as in `Pool.*`,
  `Pool.*(id)` or `pool.rue::*(id)`; `*.owner` takes fields. `seeded` lists
  what each took, and `keep` leaves some out. `advice` names those that the
  program calculates with or orders, ready to pass as `keep`. When all the
  seeds are globs and fit several integer types, name one slot by itself
  first. A generic function's slots are not taken. `split-field` takes the
  same globs.

  `likelyAlso` lists parameters that get the new type's values only through a
  cast, `pool.same(@intCast(v.data), ...)`, where the retyping stops, each
  with the place and what feeds it: add those that hold one to `seeds`. One
  that is calculated with, or also gets something else, is not listed.

  A list (`ArrayBuf(u64)` and other types with one type parameter) gets the
  type for its elements when every element that is put in is of it and all
  that is done with the list is followed. If its type is written through an
  alias, `const U64s = ArrayBuf(u64);`, a private alias that nothing else uses
  is renamed, and otherwise one is declared after it. A list that holds other
  values too, or goes where it is not followed, stays plain: `lists` says what
  else goes in, or what is not followed, and where.

  `constants: {"18446744073709551615": "NO_STR"}` names values that mean
  something of their own, several if wanted: each is declared beside the type
  (`const NO_STR: StrId = StrId { value: 18446744073709551615 };`) and its name
  is written at every place that would wrap that value or that compares a
  retyped one with it by `==` or `!=`. A place is judged by its value: a
  literal in any spelling, a named constant and a function that returns only a
  literal (`model.NONE()`) are the same. `constants` in the result counts each
  one's places; a value that no place holds is not declared, and the row says
  so. A name in `constants` is not a seed's alone: when it is written into a
  slot that only the spread reached, `advice` asks first whether that slot
  holds a count, with the `keep` to pass, until something is kept. Each name
  is a string. `fallback: "NO_STR"`, one of these names, is also written for another
  constant that is there only for want of a value: the default of
  `ids.get_or(i, 0)`, the other arm of `if found { id } else { 0 }`, what a
  variable starts as. Where that is read the program does something else, so
  `behaviour` has a `MAY CHANGE:` line and `fallbacks` the places; without
  `fallback` they stay as they are and `advice` mentions them, with the value
  that arithmetic on them would then see: the largest `u64` overflows when
  anything is added to it. `advice` is the first thing in a result: a question about one slot that
  may hold something else (below), while nothing is kept yet, and `constants`,
  ready to paste, for a value wrapped at three places or
  more, with the count and what holds that value now. `alsoConsider` lists up to
  eight fields, parameters and results that are still plain though everything
  they hold goes into a retyped slot, or is compared with a constant; adding
  them to `seeds` retypes them. It also lists a constant function that nothing
  uses any more, and it is left out while `advice` asks about a slot to keep. The tool does not retype these itself, since that moves the
  wrapping to their callers.

  When the type reaches slots outside the seeds' modules, `spread`
  says so: `slots` counts them by file, `why` has the shortest chain of flows
  from each back to a seed (`Pool.text_len(id) (pool.rue:5) <- links.rue:6
  e.value <- main.rue:8 id <- add_value`, twelve, nearest first, then a
  count), and `mixed` lists up to three slots that a value of another kind goes
  into too: one that is worked out or cast first, then a literal other than
  one that stands for none, then one out of a slot that is also used for other things. Each
  says how the type got there, what else goes in and where that comes from,
  and how many slots are left when it is kept plain. It is a question, not advice to follow: keep
  the slot only if it does not hold what the new type is for. Nothing is asked
  about a slot that only values of this kind go into, however far it is. A
  refusal starts with how far the type spread, before its own reason, and
  explains first the slots that caused it. `keep` lists slots that stay the
  plain type: `T.field`, `f` (its result), `f(x)` (a parameter or variable),
  a type, test or file for everything in it, or a glob over these (`Pool.*`,
  `pool.rue::*`); a glob passes over the seeds. The spread stops at a kept
  slot, and each value that crosses is wrapped or unwrapped, listed under
  `kept` with the selectors that stopped nothing, such as an enum, whose
  payloads are no slots. A function passed as a value (`apply(twice, 5)`)
  keeps its signature, which the parameter it goes to fixes: the type
  reaching it is refused as `function-value`, with the `keep` to pass. A kept variable passed
  `inout` to a retyped parameter is a `needs-decision` site that names the
  parameter to keep too. Also `needs-decision`: a plain variable passed `inout` to a
  retyped parameter (a `borrow` is wrapped, since the callee only reads it), a value to wrap inside a generic
  function (every specialization shares the body), and a type that would be
  declared in the program root while another file needs it (a library
  would import the root). Only a binding of a whole module
  (`const m = @import("m.rue");`) spells the type in another file; an item
  import (`const U = @import("m.rue").U;`) does not. A field read the
  compiler records no use for (on a temporary, `mk().a.id`) is followed
  through the written type of its base. The type is public when any
  inserted reference is in another file, and is declared above the seed's
  item and any comment lines directly above it, except a comment block that
  opens the file (a licence header), which stays at the top. Values are
  followed through every function of the program, whether or not `main` or a
  test reaches it. `unreached` counts the changed functions that no root
  reaches. A place in code the compiler cannot check that by
  its names and written types may use a retyped slot is refused as
  `unverified-sites`; `unverified: "skip"` leaves it as it is and lists it under
  `unverified`, which the first `behaviour` note names. Whenever a field,
  parameter or result is retyped, a note says that other programs, and test
  files the root does not import, were not checked. Other
  refusals: `bad-seed` (including `main`, whose result is the exit code),
  `bad-name` and `bad-arguments`.
- `primer`: the Rue primer for agents (plain markdown).
- `script`: many calls on one program in one. `steps` holds
  `{tool, ...that tool's arguments}`, run in order; `root` is given once and
  a step may not pass `commit`. It runs every tool but `compile`,
  `commit` (a script commits as a whole) and itself.
  - **Reads only.** When no step's tool takes `commit`, nothing can be
    written: the steps run in the server, on its retained analysis, with no
    private copy. Each step reports `{step, tool, ok, result}`, where
    `result` is what the tool returns when called alone. A step that fails
    does not stop the others. `commit: true` has nothing to write, and the
    result says so.
  - **With an editing step**, dry run or not, it is
    [`rue-tool script`](#command-line-and-scripts) with `--results`, run as
    its own process: a private copy, each step sees the edits before it, a
    failed step ends it, and the files are written once, only with
    `commit: true`. A request cancelled before the files are written writes
    nothing. So does one that runs longer than fifteen minutes, or than
    `RUE_SCRIPT_TIMEOUT` seconds in the server's environment; `rue-tool script`
    run by hand has no limit and does not read it. A process that
    does not end when told to is killed after three seconds. Its private
    directory is readable by its user only and is removed with it, also when
    a signal ends the server.
  - **Failures.** `failed: {count, steps}` gives the positions of the steps
    that failed, the same for both kinds.
  - **Bounds.** The whole result keeps to 24 KB. If the steps' results do not
    fit, the longest are cut to an equal share: a list keeps its first items,
    a text its first lines. Where something is left out, the result says
    `…cut: 12 of 40 items` in its place, so a cut list never reads as an
    empty or a complete one, and the step gets `truncated: {bytes}`, its full
    size. The first fifty steps are listed and up to ten later ones that
    failed, then `moreSteps`.

  Six outlines, four shows and two references on examples/harbor: 12 calls
  took 3.4 KB in, 37 KB out and 0.95 s from a cold start (0.50 s warm); one
  `script` call took 0.9 KB in, 25 KB out and 0.94 s (0.49 s warm), with the
  two longest of its 32 KB of results cut. The time is the tools' own; what
  it saves is eleven turns.
- `help`: one tool's full description and documented argument schema, or
  with no tool, every tool's usage.
- `impact {root, name}`: what a change to a declaration would touch, for one name
  or a list of up to 20, in one call instead of searches and file reads. A
  name is written as for `references`; one that means up to four declarations
  is answered for each.
  - **Each name** has `at`, its `source` (cut after 1,200 bytes, or 500 when
    several names share the call, with the lines left out in `sourceMore`),
    and its uses in groups. A row is `file:line` of the use, the declaration
    it is in, and the line of source. Code comes before tests.
  - **A struct**: `literals`, with the value that one copies its fields from,
    `patterns`, the functions that take it (`takes`) or return it (`returns`),
    the types that hold it (`holds`), `members` (`T.new(..)`), its `methods`,
    and in `fields` how often each field is read and written. `Self` in a
    signature counts as its name. **An enum**:
    `matches`, which say whether they have an arm for the rest, and in
    `variants` how often each one is built and has an arm. **A function or
    method**: `callers`, what it `calls`, and where it is used as a value
    (`values`). **A field**: `writes`, `reads` and `inits`. **A variant**:
    `builds` and `matches`. **A constant**: `uses`.
  - **What writes a field**: an assignment; `+=` and the like, which are among
    the `reads` too; `f.x = ..` and `f[i] = ..`, marked `a part of it` at `f`
    and a plain write at `x`; and an `inout` argument, a method that takes
    `inout self` and `@raw_mut`, marked `lent inout: may write` at the field
    and at what holds it. `references` gives these the roles `update`, `part`
    and `inout`, in place of `read`.
  - **`tests`** counts the tests that reach it through calls the compiler
    resolved, the nearest first, as names that `in` takes. A call of a method
    of a type that a function builds, and a destructor, are not followed.
  - **Size**: a group gives its `count`, the number of `files` and 8 rows
    (`limit`). Uses with the same source line are shown once, with where the
    others are (`also b.rue:98 push_route`); `more` counts the uses not shown.
    `role: "takes"` gives one group one by one, 40 at a time, from `offset`;
    `role: "tests"` does so for the tests. A result holds about 20 KB; the names
    that did not fit are in `more`.
  - **What is not certain** is marked: `not checked` is in a function that
    the compiler cannot check, and `unverified` lists names of a member that the compiler
    did not resolve. Constants that are other names for the declaration are in
    `alsoNamed`, and uses through them are included; one that is asked for
    beside its type only says `sameAs`. The compiler records no uses of a
    member of a type that a function builds (`Stack.push`): all of those are
    `unverified`, and tests are not looked for.
  - A name that cannot be answered is in `notShown` with its reason, and the
    others are still answered.
- `outline`: the program as a map of handle, kind and one-line signature per
  declaration, grouped by module; filtered by `name`, `kind` or `module`, or
  `terse` for handles alone. Use it instead of reading files.
- `show`: read declarations by handle, as exact source, some of its `lines`,
  its `signature` or comment-free `dense` tokens, with use counts and callees.
- `edit`: patch, replace, replace-body, insert and delete declarations by
  handle in one transaction, leading with a `behaviour` receipt.
- `commit {root, plan}`: write what a dry run checked, without repeating the
  call; see "Committing a dry run" below.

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

A tool result is one compact JSON text content block, with no
`structuredContent`. The tools declare no output schema, so the structured copy
is optional in MCP, and clients differ on which of the two copies they pass to
the model; every client shows text content, so one copy is sent. A rejected Rue program is a normal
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

## Command line and scripts

The same program is also a command-line tool, built as `rue-tool`
(`./buck2 build --target-platforms //platforms:release
//crates/rue-mcp:rue-tool`). Invoked as `rue-tool` it never starts the
server; `rue-mcp` with no mode is the server, and `rue-mcp <mode> ...`
behaves like `rue-tool <mode> ...`.

- `rue-tool call <tool> [--key value ...] [--json '{...}' | --json -]`, or
  just `rue-tool <tool> ...`, runs one tool. The flags are the tool's
  arguments, taken from the same schemas the server validates against:
  `--new-name` or `--newName` for `newName`, a boolean flag alone for
  `true`, an array argument by repeating its flag, and an object or
  alternative (a `rules` entry, a `params` item) as JSON. `--json` gives
  the whole argument object (`-` reads it from stdin); flags add to it.
  The output is the compact JSON the MCP tool returns. The exit status is
  0 when the tool ran, 1 when it refused (the refusal is still on stdout) or
  when a dry run's `newDiagnostics` say that the commit would be, and 2 for a usage error or an invalid argument, with the message on
  stderr, the same message an MCP client gets. A reader that closes the
  pipe early (`| head -1`) changes none of these; a result that cannot be
  written for another reason, such as a full disk, is status 3, and the
  message on stderr gives the status the tool itself had.
- `rue-tool script [FILE|-] [--root R] [--commit] [--results]` runs a JSON Lines
  script, one `{"tool": ..., ...arguments}` per line (blank lines, `#`
  lines and a leading byte-order mark are skipped), in one process. Every
  step works on one program (`--root`, or `root` in each step). A step may
  not pass `commit`: the script commits as a whole.

  A script with no editing step reads the program where it is and returns
  every step's result, as the `script` tool does (above); it exits 1 when a
  step failed. The rest of this section is about a script that edits.

  Such a script never writes the real tree before its commit. It first copies
  the program's sources into a private directory, laid out as they are
  around the working directory, and runs every step there, so paths are
  spelled as in the real tree and each step, a read included, sees the
  previous steps' edits. A program with a source reached through a
  symbolic link is refused as `symlinked-source`, because the copy could
  not reproduce the link. Each editing step commits to the copy after its
  own check, which re-analyses the copy with the retained analysis instead
  of a fresh one. Every step's check compares the errors with the state
  before it, so a script whose steps all pass ends with no error the
  program did not start with, and there is no separate final check.
  Warnings are not compared: an inserted function that nothing calls can
  add an `unused function` warning. A dry run, a failed step, SIGINT,
  SIGTERM, SIGHUP, a kill or a panic during the steps leave the real tree
  untouched; the three signals also remove the copy, while a SIGKILL or a
  panic can leave it in the temporary directory.

  With `--commit`, after every step succeeds, the files the script changed
  are written once, as "Commits" below describes, the ones a step created
  included. Files the script did not change are never written.

  A script runs every tool except `compile`, which writes a binary outside
  the program, `commit`, since a script commits as a whole, and `script`, and
  refuses the arguments `sourceManifest` and `output`.
  `check` runs the compiler on the copy.

  The result lists each step (`{step, line, tool, ok, ms, summary |
  refusal}`, the first fifty and one that failed, then `moreSteps`; with
  `--results`, each step's whole `result` instead, bounded as for the
  `script` tool), `failed` as for that tool, the files the script changes
  (fifty named, then a count; none when a step failed), the failing step's
  `newDiagnostics` (twenty, then a count), every step's `behaviour` notes
  with any behaviour change first and `behaviourChanged` or
  `behaviourMayChange`, a refused commit's reason under `commit`, and
  `time`. Exit status 0 when it succeeded (a dry run included), 1 when a
  step failed or the commit was refused.
- `rue-tool run SCRIPT.rue --root R [--commit] [-- ARGS...]` runs a codemod
  written in Rue; see "Codemods in Rue" below. `rue-tool codemod-lib DIR`
  writes the `codemod` module it imports and the annotated examples to `DIR`.
- `rue-tool tools`, `rue-tool help <tool>` (or `rue-tool <tool> --help`)
  and `rue-tool primer` print the tool list, a tool's full description and
  schema, and the primer.

A three-step script on examples/harbor, run from the repository root:

```text
# steps.jsonl
{"tool": "rename", "name": "routing.rue::edge_weight", "newName": "edge_cost"}
{"tool": "change-signature", "changes": [{"name": "routing.rue::edge_cost", "params": ["mode", "scenario", "route_index", "at"]}]}
{"tool": "references", "name": "routing.rue::edge_cost"}
```

```sh
rue-tool script steps.jsonl --root examples/harbor/main.rue            # dry run
rue-tool script steps.jsonl --root examples/harbor/main.rue --commit   # write
```

A shell loop that renames a family of functions, one call each:

```sh
for name in path_weight edge_weight shortest; do
  rue-tool rename --root examples/harbor/main.rue \
    --name "routing.rue::$name" --new-name "route_$name" --commit || break
done
```

The script form is the faster one for many edits (one retained
analysis, one process; three renames on examples/caldera take 21 s as a
script against 28 s as three calls) and the only one that writes nothing
when a later edit fails.

### A large change as one script

examples/caldera has 192 system modules with the same two functions, and
every one of them hard-codes the number of regions. This script gives them a
settings struct: it declares the struct, makes one value in
`system_suite.rue::run`, passes it to all 384 functions, and uses it in their
loops.

```text
# settings.jsonl
{"tool": "edit", "ops": [{"op": "insert", "after": "model.rue::new_world", "source": "// Settings shared by the simulation systems.\npub struct SystemSettings { region_count: u64 }\n\npub fn default_system_settings() -> SystemSettings { SystemSettings { region_count: 16 } }"}, {"op": "patch", "handle": "system_suite.rue::run", "before": "let mut out", "new": "let settings = model.default_system_settings();\n    "}]}
{"tool": "change-signature", "changes": [{"name": "system_*.rue::evaluate", "params": ["world", {"name": "settings", "mode": "borrow", "type": "model.SystemSettings", "default": "model.default_system_settings()", "sites": [{"in": "system_suite.rue::run", "value": "settings"}]}]}, {"name": "system_*.rue::inspect_regions", "params": ["out", "world", {"name": "settings", "mode": "borrow", "type": "model.SystemSettings", "default": "settings"}]}]}
{"tool": "rewrite", "in": "system_*.rue::inspect_regions", "rules": [{"pattern": "region < 16", "template": "region < settings.region_count"}]}
```

```sh
rue-tool script settings.jsonl --root examples/caldera/main.rue --commit
```

Three things in the second step carry the change:

- The two globs name every function, so no list of modules is needed.
- `sites` says that the calls in `system_suite.rue::run` pass the value made
  there. Every other call builds the default.
- `inspect_regions` takes `settings` by a name that only its callers know, the
  parameter that `evaluate` gains in the same step.

No root reaches the modules' `render` functions, which call `evaluate` too.
They are changed and type-checked like the rest.

The script is 1,037 bytes and its result 2.7 KB. It makes 1,346 edits in 194
files and takes 23 s in a release build on an Apple silicon Mac: 8 s for the
first step, which analyses the program, then 6.5 s and 5.6 s. The dry run
takes 22 s. The changed program's `demo`, `selftest`, `stress1` and
`benchmark` output is the same as before.

### Codemods in Rue

A JSON Lines script is a fixed list of calls. A codemod that has to look at
each site and decide (rename only the reads outside a module, delete only the
functions nothing calls) is a Rue program instead (unstable preview,
RUE-2704):

```sh
rue-tool codemod-lib /tmp/codemods          # the module and three examples
rue-tool run /tmp/codemods/examples/remove_dead_code.rue \
  --root examples/caldera/main.rue -- '*render*'            # dry run
rue-tool run /tmp/codemods/examples/remove_dead_code.rue \
  --root examples/caldera/main.rue --commit -- '*render*'   # write
```

The program imports the toolchain module `codemod` (`@import("codemod")`),
which is not part of std: `rue-tool run` stages it beside a copy of the
codemod's directory (its `.rue` files, so its own relative imports resolve;
a `codemod` directory there is replaced by the toolchain's) and compiles the
codemod with the compiler `RUE_BINARY` names. A codemod that does not compile
is refused as `codemod-does-not-compile` with the compiler's diagnostics, and
nothing runs. Arguments after `--` are the codemod's own (`std.env.arg`).

The codemod runs as a native process against a private copy of the program,
set up as for a script that edits (above), with its working directory inside
the copy. `codemod.Tool.open()` connects it; its calls are the tools agents
use, as typed Rue values:

- `references(name)` and `find(pattern)` / `find_in(pattern, scope)` return
  `codemod.Sites`: each `Site` has `path`, `line`, `column`, the byte range
  `start..end`, the `text` there, and `extra`: for a reference how it uses
  the name (`call`, `read`, `init`, ...; the declaration's name comes first,
  marked `definition`), for a match its holes (`site.hole("x")`, the whole
  text, not the short form `find` prints).
- `outline(name, kind)` returns `codemod.Decls`: handle, kind, module,
  signature and `uses`, the number of resolved uses (one call answers
  "what is dead").
- `show(handle)` returns a declaration's source.
- `rename`, `rewrite`, `patch`, `insert_after`, and `apply(edits)`, which
  sends a `codemod.Edits` batch (`replace(site, text)`, `insert_before`,
  `insert_after`, `splice`, or any `edit` op as JSON) as one `edit` call,
  return a `codemod.Outcome`: `ok`, `refused`, `message`, `files`, and the
  tool's whole result as `json`. `outcome.expect()` stops the codemod unless
  it succeeded.
- `call(tool, args, view)` and `json(tool, args)` reach any tool.

Every editing call is checked as a single call is, and lands in the copy only
when it adds no compile error, so later calls see it; a refused one is put
back and returned to the codemod as an outcome, not an end. Reads between
which no file of the copy changed reuse the retained analysis without reading
the files again (about 50 ms a `references` call on examples/caldera).

The changed files are written only when the codemod exits 0 and `--commit`
was given, once, as for a script ("Commits" below); any other exit status, a
`codemod.fail`, or a refused commit writes nothing. Files the codemod wrote
itself rather than through a tool are found at the end (`writtenDirectly`),
new modules the program now imports included, and the copy is checked once
more: if it does not compile, nothing is written. A write that compiles is
reported as `behaviourMayChange`, since nothing checked what it does. The
codemod's working directory is the copy's place for yours, so the paths
tools report open the copy's files; a program file is reached from the
directory of `RUE_TOOL_ROOT`, the root as the tools spell it. A file the
program does not import is not part of the change.

The codemod's own output (`println`, `eprintln`) goes to standard error;
standard output carries one JSON result: `ok`, `committed`, `exitCode`,
`calls`, the editing and refused `steps`, `files`, `output` (its first forty
lines), `behaviour` notes, and `message`. Exit status 0 when the codemod
succeeded (a dry run included), 1 otherwise.

The examples are classic refactorings, annotated as a starting point:

- `rename_family.rue OLD NEW`: every function whose name starts with OLD
  gets NEW instead, with every use, in one checked edit. On examples/caldera,
  `role_ part_` renames 128 functions (384 edits in 128 files).
- `encapsulate_field.rue TYPE.FIELD GETTER`: adds a getter and turns every
  read of the field outside its module into a call, leaving writes and
  literals alone.
- `remove_dead_code.rue GLOB`: deletes every matching function with no
  resolved use. On examples/caldera, `'*render*'` deletes 672 functions in
  672 files in one checked edit, in about 50 s.

The protocol under the module is internal: a request is a JSON object
`{tool, arguments, view}` on the codemod's standard output after the byte
0x1E, to the end of its line (what precedes the byte is output); the answer, on its standard input, is a line `ok N` or
`refused N` and N rows of tab-separated fields (`\\`, `\t`, `\n`, `\r`
escaped), shaped by the view: `json`, `sites`, `handles`, `text` or
`outcome`. A refused call's row is its kind, message and whole result.

### Commits

Scripts, single calls with `commit` and the MCP server write the real tree
the same way. An edit is checked against the program as it was read, so a
commit first verifies that this is still the program on disk:

1. It takes an exclusive advisory lock (`flock`) on the directory of the
   program's root. A commit that cannot have the lock within ten seconds is
   refused as `locked`.
2. It prepares every new file beside its target, as
   `.rue-tool-<pid>-<six letters or digits>.rue-tool-tmp`, with the target's
   mode and, where the process may set them, owner and group.
3. It compares every source of the program, edited or only read, with what
   was analysed (for a script, what it copied). If any differs or is gone,
   the commit is refused as `stale`, naming the files, and nothing is
   written. So of two overlapping commits to one program the later is
   refused even when they edit different files; run it again. The standard
   library is not compared.
   A file the edit creates must still not exist.
4. It renames the prepared files into place, doing nothing else in between.
   Files the edit creates go first, and never replace one that appeared there
   since: that is refused as `stale` too.

Two commits to programs rooted in one directory therefore never interleave.
The lock does not bind editors or other programs, nor a commit to a program
rooted in a different directory that shares files: a save by one of those is
noticed up to step 3, but one that lands while step 4 is renaming can be
overwritten.

Each file is replaced whole, but the set is not atomic. SIGINT, SIGTERM or
SIGHUP before step 4 removes the prepared files and writes nothing
(`interrupted`); once the renames have begun, they finish first. Either way
the result is still printed, or sent to the MCP client, and the process then
ends by the signal. SIGKILL or a power loss can leave some files replaced and
others not, and prepared files beside the sources. Those have no `.rue`
extension, so nothing reads them as sources, and the next commit that writes
in the same directory removes the ones that have exactly the name in step 2,
whose process no longer runs and that are over a minute old.

## Program-aware tools

`definition`, `references`, `rename`, `change-signature`, `add-field`,
`remove-field`, `add-variant`, `remove-variant`, `set-visibility`, `move`,
`move-file`,
`extract-function`, `inline-function`, `extract-variable`, `inline-variable`,
`change-return-type`, `extract-struct`, `convert-to-method`,
`convert-to-function`, `find`, `rewrite`, `outline`, `show` and `edit` (ADR-0099) take the program's `root` and work on the module closure the
driver would compile. The server keeps one `FilesystemCompilerHost` per root,
for the eight roots last asked for, so a call after the first re-observes the files and reuses the session's
memoized work; each result reports its latency in `time`. An edit's `time`
also says where it went, in milliseconds: `phases` is `read` (reading and
parsing the files, and waiting for an analysis that runs ahead), `analysis`,
`plan` (the tool's own work), `check` and `write`, which add up to `ms`, and
`checkAnalysisMs` is the part of `check` that analysed the edited program.

Four things keep the calls short:

- **Arguments first.** What is wrong with the arguments alone, such as a
  snippet that does not parse, is refused before the program is read. A
  script checks all its steps so before it runs the first.
- **`outline` only parses.** It needs no analysis, unless `references` or
  `includeStd` is given, so it also lists a program that has type errors,
  and does not mention them; `check` does.
- **The next call's analysis runs ahead.** After a call that names a root the
  server analyses that program in the background, if it has not yet. A call
  that comes before that is done waits for the rest of it. Nothing is assumed
  of the files: every call looks at them again. Each program has its own
  lock, so one that takes long does not hold up a call on another.
- **An edit is checked in the retained analysis.** The server analyses a
  private copy of the program, its mirror, which is removed when the server
  ends or no longer keeps the program. The check writes the edited files there and analyses again, so what
  the edit leaves alone is reused, and a commit's next call finds the edited
  program analysed. A program that reaches a file through a symbolic link or
  has a standard library of its own cannot be laid out elsewhere. It is
  analysed where it is and each edit is checked in a fresh copy, which takes
  about as long as the first analysis; so is every program when no temporary
  directory can be made.
  The copy holds only the program's own files, so an edit that imports a file
  which is on disk but not yet in the program is refused
  (`imports-unresolved`).

Every fact comes from the compiler:

- Which declaration a use resolves to comes from
  `rue_compiler::unstable::resolved_uses`, a projection of the analysed bodies
  of every function of the program that can be analysed by itself, whether or
  not `main`, an export or a test reaches it. It covers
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

Uses the compiler does not record are never reported as references. Tokens
spelled like the target's name, in positions where a use of it could be written, but
that the compiler did not resolve (bodies it cannot check, named constants,
casts, and inside analysed bodies, branches a comptime condition pruned,
`comptime` blocks, array lengths and type positions), are listed separately
as `unverified`. Strings and comments are never
matched. `rename` and `change-signature` refuse as `unverified-sites` when any
unverified site exists. `rename` accepts `unverified: "include"` (rename
them too) or `"skip"` (leave them). `change-signature`, `add-field`,
`remove-field`, `add-variant`, `remove-variant`, `move` and `inline-function` accept both as well, for
calls, literals, matches or paths in code the compiler cannot check: they are found by
following the written path through the modules' declarations, and what is left
alone is listed under `possiblyAffected` (`unverified` for `move`, and for
`set-visibility`, which accepts only `"skip"`). There, `ambiguous` counts the ones
left whatever the choice, because a local or parameter hides the first name of
the path. `unverified` concerns only these tokens of
the old name, never tokens of the new one. A token that reaches the declaration under another
name, such as a call through an alias, a named constant inlined at its use, or
a variant qualified through an alias (`const Shape = geo.Shape;` then
`Shape.Box`), is reported as `throughOtherNames` and is never renamed. Only a
direct alias is recognised: a variant reached through a re-exported alias
(`mid.Shape.Dot`) or an alias of an alias is still taken as a direct use, and a
rename that would rewrite it is refused.

#### What is checked

A build type-checks only what a root reaches: `main`, the exports and, for
`rue test`, the tests of the root's modules. These tools have the compiler
check every function of the program, so one that nothing calls is resolved,
changed and checked like the others, and an edit that breaks it is refused as
`new-diagnostics`. What cannot be checked is

- a generic function that nothing calls, since what it compiles to depends on
  its arguments: text written there is not type-checked;
- a function that has errors already. Where a root reaches it the program has
  errors (`baseline-errors`). Where none does the program builds, and the
  function may still have errors after the edit, but no others may;
- a file that the root does not import, test files included. `rue test` does
  not read those for this root either.

An error that belongs to no function, as in a constant, leaves only what the
roots reach to be checked, and an edit that brings one is refused.

Edits are checked before anything is written. A dry run (the default) applies
them to the private copy of the program's own files, analyses the program
there as before the edit, and reports only the diagnostics the change introduces, with
a bounded summary: edit and file counts, the changed lines of the first five
files (`moreFiles` gives the count of the rest and names up to fifty of
them; files with a new diagnostic are listed first; at most fifty lines per
file, with `moreLines` counting the rest), new diagnostics (the first twenty,
each `path:line:column: code: message`, with `moreDiagnostics` counting the
rest; a position in an edited file is in the edited text, which is not on
disk, so the entry quotes that line of it), `behaviour` notes and
`possibleCaptures`. A commit does not list the places again: it answers with
`editsPerFile`, the counts (a list of more than three places is its count),
`behaviour`, and in full what needs a look, such as `review`, `unverified`,
`possiblyAffected` and `possibleCaptures`. `verbose: true` lists them as the dry
run does. The steps of a script follow the script's own `commit`; a Rue codemod
always gets the whole result. `diff: true`
returns the full diff in place of the changed lines, cut at about 24 KB with
`diffTruncated` saying how much is left: the whole result keeps to that size. A commit refused as
`new-diagnostics` shows its change the same way. Paths are spelled as everywhere else: as the server's working directory
reaches them, which is also what `path` accepts. `commit: true` writes the
files, each through a temporary file and a rename, only when no new
diagnostic appears and no file changed since the analysis. When the edited
program compiles, `rename` and `change-signature` also refuse as `capture` an
edit after which a resolved use resolves to a different declaration, or whose
new name could capture a same-named token with no recorded meaning (a named
constant's use, a pattern binding, a body it cannot check). An edit that
breaks compilation skips that check and is reported by its new diagnostics:
a dry run lists them, and a commit is refused as `new-diagnostics`.

A new field, method or variant name is reached only through a receiver
(`x.name`) or a field label, so it can never capture a bare identifier, and
`rename` of a member ignores bare tokens spelled like the new name. A token in
member position (after `.`, or a field label) spelled like the new name that the
compiler records no resolution for (in a body it cannot check, say) has a
receiver type the tools cannot see. Only if that receiver is the member's own
type does the token start naming the renamed member, and the compiler never
checked that code before or after the rename. Such tokens never refuse: the
rename runs the normal check, and a dry run or commit reports them under
`possibleCaptures` (`count` is exact, `sites` lists at most 10 in the usual
grouped shape) with a `behaviour` note. The `new-diagnostics` and
`baseline-errors` refusals carry `possibleCaptures` in their detail, without
the note. A pattern
binder after a label (`Metric { value: digest }`) is a local, not a member
name. When a root
already fails to analyse, its errors can hide what the edit breaks: the result
reports `checked: "partial"` (otherwise `"full"`), and a commit is refused as
`baseline-errors` unless the caller passes `allowUnchecked: true`. A commit of
exactly the edits the previous dry run checked, to files that have not
changed, reuses that check (`reusedCheck: true`). A request cancelled before
its write writes nothing. Every refusal is a
normal result with a `refused` code, a `message` and, where useful, `detail`.

#### Committing a dry run

A dry run that a commit would write has a `plan`, such as `p3k8x2qa`, and
`commit {root, plan}` writes exactly its edits. Nothing is checked again, so
it takes a fraction of a second. It compares every source of the program with
what was checked, the standard library and the files no edit is in included,
and is refused as `stale`, with the files, when one was changed, added or
removed. A script's dry run has one plan for all its steps. A dry run that
brings new diagnostics has none. The 8 newest of each program are kept, each
until it is written: by the server in memory, and for `rue-tool`, whose calls
are processes of their own, for a day in a directory under the temporary one
that only this user can read. Any other is `no-such-plan`: repeat the call
itself with `commit: true`. `commit` is not a step of a script.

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
`definition`, `references` and `rename` already takes: `f`, `Type.method`,
`Type.field`, `Enum.Variant`, or `file.rue::f` when a plain name is ambiguous.
`outline` always prints the shortest form that resolves to one declaration, so
every handle it returns works in `show`, `edit` and those tools. `Type.name`
names a field or variant, and a method when no field or variant has the name;
when one does, the method is `Type::name`, which names methods and variants
only. Every tool also takes a name as code writes it, through a module:
`model.NONE`, `model.Type.method`, `model.f(param)`, in any argument that
names a declaration and in the steps of a script. The module is one that the
root imports under that name, an import inside such a module, or the file
`model.rue`; `sub.model.NONE` is also the file `sub/model.rue` when no
module `sub` holds `model`. A type of the program named `model` with that
member comes first, as before modules could be named: `model.two` is its
method `two`, and the module's is `model.rue::two`. Where the module reading
means more than one declaration, it is refused as `ambiguous` with the
handles to choose from. Results print the handle. Handles are names: they stay valid across every edit that does not
rename. Standard-library declarations are left out unless `includeStd: true`,
and `edit` never changes them. Tests and destructors have no handle.

`outline` rows are `[handle, kind, signature]`, one list per module; the
signature is the declaration's header with comments dropped and trivia
collapsed. `module` filters by path or suffix, comparing whole path components
like `paths` does for `find`; an empty or unmatched `module` is refused
(`bad-arguments`, `no-such-path`). `references: true` adds a use count (`null`
for constants, whose uses the compiler inlines). `outline`, `show` and `edit`
refuse unknown arguments like the other tools.

A whole program's outline is large (about 120 KB for examples/harbor), so
narrow it. `name` keeps the declarations whose name, `Type.method` included,
contains it, ignoring case; with `*` (any text) or `?` (one character) the
name must match it whole, as in `Router.*`. A module in front, as in
`pool.rue::Pool.*`, looks only in the modules whose path ends so. `kind` is a
kind the rows name: `fn` (methods and associated functions included),
`method`, `assoc`, `struct`, `enum`, `type` (structs and enums), `const`,
`field`, `variant` or `mod` (an import). `terse: true` returns handles alone, `{module: {kind: [handle,
...]}}`; without `name` or `kind` it leaves out fields, variants and imports
and counts them in `omitted`. Without any of these arguments, an outline
over 8 KB is summed up instead: names with their lines, by module and kind,
and where that is too much as well, only counts for a kind or a module;
`terse: false` gives every row that fits. `limit` caps the rows (2000 by
default) and `more` counts the rest. No outline is over 24 KB: one that would
be is cut after the last row that fits, in module order, and says so in
`cut`; `offset` skips that many rows, for the next part, or narrow it with
`module`, `name` or `kind`. On the command line a
boolean is `--terse`, `--terse true` or `--terse false`.

`show` takes several `handles` in one call. `form: "signature"` gives headers
alone; `lines: [first, last]` gives part of one declaration, by the line
numbers of its file, which `at` and diagnostics use. One call returns at most
24,000 bytes of declarations, whole lines only: a declaration cut short has
`truncated`, which says the `lines` to ask for next, and the handles after it
are in `more`. Text is exactly the file's, so the pages join to the whole
declaration. A single line longer than that is shown in part: `truncated` says
which file has the rest of it and the `lines` that follow it.

`edit` takes `ops`, applied as one transaction through the same checked path
as `rename`: a dry run by default, new diagnostics only, `commit: true` writes
atomically. The result reports `checked` and `reusedCheck` as the other writing
tools do.

- `patch {handle, old, new, count?}`: replaces a snippet inside one
  declaration, so a one-line change costs about a line. `old` must occur once
  in the declaration (its leading comments included), or exactly `count`
  times, all of which change. It is looked for as written, then by its tokens
  and comments with any whitespace between them; a match never starts or ends
  inside a name, number or operator, though it may be some of the words of a
  comment or string. `new` is moved to the indentation of its place. An empty
  `new` removes the snippet, with its line when nothing else is on it.
  `after` or `before` in place of `old` puts `new` next to a snippet instead,
  on lines of its own when the snippet reaches that end of its line, else
  exactly there, with only the spaces `new` has. `new` cannot go behind the
  declaration's end. A `count` patch that changed code as well as words of
  comments or strings reports how many of each in `matched`. A
  snippet that is not there is `no-match`, with the `nearest` line and the
  snippet line that differs from it; one that occurs too often is
  `ambiguous`, with up to ten of the lines. All snippets of a transaction are
  found in the text before it, and each patched declaration is checked as the
  whole transaction leaves it: it must parse as one declaration of the same
  kind and name, as for `replace`. Fields and variants are changed by
  patching their type.
- `splice {path, start, end, old, new}`: replaces bytes `start..end` of the
  program file `path` (as tools print it) with `new`. The bytes must still
  read `old`, or the op is refused as `stale-splice` with what is `found`
  there; a file outside the program is `no-such-path`, the standard library
  `outside-project`. It is the op a program uses for edits it computed from
  the offsets `references` and `find` report: a Rue codemod collects many and
  checks them in one call. A splice is not limited to one declaration, so
  the result's `behaviour` is `may-change` unless only layout changed.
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
  type positions, bodies the compiler cannot check) refuse with
  `unverified-sites` unless `unverified: "skip"` ignores them or `"include"`
  counts them as uses.

Snippets are parsed with the real parser before anything is applied, and
overlapping ops are refused (`overlap`). Snippets are re-indented onto the
declaration they replace or follow, so copying `show` output back works.

The result, one compact JSON text like every tool's, leads with `behaviour`
and `changes` (the keys are written in sorted order, and these two sort
first). The rest is the shared bounded summary the other writing tools return. `behaviour` is `unchanged`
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

An inserted or edited function that cannot be checked, as a generic one that
nothing calls, would pass unchecked.
`edit` lists those in `unchecked` and reports `checked: "partial"` (otherwise
`"full"`); every partial result carries `partialBecause`, a list of
`baseline-errors` (a root already fails to analyse) and `unreached`. The two
causes have separate flags. `allowUnchecked: true` means what it means for
`rename` and lifts only `baseline-errors`; `allowUnreached: true` lifts only
`unreached`, the refusal for those functions (their handles
are in `detail.unchecked`). A `baseline-errors` refusal names them
too, so unchecked code is never committed without `allowUnreached`.
Declarations in files outside the root's directory are never edited
(`outside-project`, and a name prefers the program's own declarations over
them); the standard library is `standard-library`. A source that
changed since the analysis is `stale`, and declarations the locator cannot place are
`no-declaration-site`. A type whose only change is inside its methods has no
row of its own in `changes`. Inserted text keeps the file's line ending and tab
indentation, and a snippet ending in a `//` comment is put on its own line.
Module arguments match whole path components.

These tools add no work to compilation: the projection runs only when a tool
asks for it.

