# Repo-root test-suite targets (RUE-144 / RUE-132).
#
# Each suite ties a test-harness binary to the rue compiler and the on-disk
# inputs it actually reads (cases/, std/, examples/, docs/), so Buck owns the binary
# handoff and keys each suite on its real inputs:
#
#   buck2 test //...        # runs unit tests + spec/UI/CLI suites + repo gates
#
# An edit under crates/rue-spec/cases/ re-runs only the spec suite; an edit
# under std/ re-runs the CLI and spec suites (std/ MUST be a declared input here
# or either suite could get false cache hits on standard-library changes).
#
# RUE-1118: the heavy corpora run through `cached_corpus_suite` rather than a
# bare sh_test. buck2 re-executes every test invocation — test executions are
# not actions and never reach the action cache — so a plain sh_test re-ran the
# whole corpus on each merge even when the merge commit's tree was byte-identical
# to the tree the PR run had just validated. The macro moves the harness into a
# cacheable build action and leaves a thin sh_test asserting its stamp, so the
# suite keeps its name, labels, and result line. See corpus.bzl for the input
# contract this makes load-bearing.
#
# Mechanics: the harness binaries already locate everything via env vars
# (rue-test-runner's find_rue_binary / find_dir), and a filegroup's output
# directory is named after the rule and contains its srcs at package-relative
# paths, hence the `$(location ...)/cases` shape. In an sh_test those macros
# expand to absolute paths and the test runs from the project root; in a
# genrule they are relative to the action's working directory, which is why
# cached_corpus_suite routes them through scripts/corpus-action.
#
# These suites live at the repo root rather than in the harness crates' BUCK
# files so that `buck2 test //crates/...` (quick-test.sh, test.sh's filtered
# path) still means "unit tests only".

load("//:test_defs.bzl", "rue_forward_test", "rue_sh_test", "rue_test_suite", "rue_tool_test")

load(":corpus.bzl", "cached_corpus_suite")
load("@toolchains//lean:defs.bzl", "lean_package")

rue_sh_test(
    name = "compiler-allocator-policy-validation",
    test = "scripts/check-compiler-allocator-policy.sh",
    env = {
        "RUE_ALLOCATOR_CRATE_ROOT": "$(location //crates/rue:allocator-policy-inputs)",
        "RUE_ALLOCATOR_POLICY_NOTE": "$(location //docs:adr-0071-phase-3-note)",
        "RUE_ALLOCATOR_THIRD_PARTY_ROOT": "$(location //third-party:allocator-policy-inputs)",
        "RUE_ALLOCATOR_ZIG_ROOT": "$(location toolchains//zig:policy-inputs)",
    },
)

# Versioned configuration anchors for the repository's Rust quality gates.
# Both files are intentionally policy-neutral today; exporting them makes
# future configuration changes explicit Buck inputs rather than cwd-dependent
# tool discovery.
export_file(
    name = "clippy-config",
    src = "clippy.toml",
    visibility = ["PUBLIC"],
)

export_file(
    name = "website-config",
    src = "website/config.toml",
    visibility = ["PUBLIC"],
)

export_file(
    name = "spec-rule-template",
    src = "website/templates/shortcodes/rule.html",
    visibility = ["PUBLIC"],
)

export_file(
    name = "spec-route-root",
    src = "website/spec-route-root.txt",
    visibility = ["PUBLIC"],
)

export_file(
    name = "error-page-template",
    src = "website/templates/errors/section.html",
    visibility = ["PUBLIC"],
)

export_file(
    name = "website-build-script",
    src = "website/build.sh",
    visibility = ["PUBLIC"],
)

filegroup(
    name = "rustfmt-config",
    srcs = [".rustfmt.toml"],
    visibility = ["PUBLIC"],
)

# The per-crate debug-assertion checks emitted by rue_crate/rue_binary
# (RUE-1525) address the gate script and its gatelib helpers cross-package
# through these targets. `mode = "reference"` is load-bearing: the script
# resolves `from gatelib import ...` relative to its own location, so it must
# execute in place under scripts/ rather than as an isolated buck-out copy.
# The gatelib filegroup exists so the emitting macro can declare the helpers
# as resources — a gatelib edit re-runs every crate's check instead of
# serving a stale pass.
export_file(
    name = "debug-assert-policy-script",
    src = "scripts/validate-debug-assert-policy.py",
    mode = "reference",
    visibility = ["PUBLIC"],
)

filegroup(
    name = "gatelib-sources",
    srcs = glob(["scripts/gatelib/*.py"]),
    visibility = ["PUBLIC"],
)

# The two halves of a cached corpus suite: the action wrapper that runs a
# harness and writes its stamp, and the thin check that asserts the stamp.
sh_binary(
    name = "corpus-action",
    main = "scripts/corpus-action",
    # RUE-1163: corpora outside the root package (the RUE-205/RUE-204 oracle
    # differentials) run through the same wrapper.
    visibility = ["PUBLIC"],
)

python_bootstrap_binary(
    name = "corpus-timeout-runner",
    main = "scripts/corpus-timeout.py",
    # This is a declared input of every cacheable corpus action.  Do not
    # replace it with a timeout binary discovered from the host PATH.
    visibility = ["PUBLIC"],
)

sh_binary(
    name = "corpus-stamp-check",
    main = "scripts/corpus-stamp-check",
    visibility = ["PUBLIC"],
)

# The rue_program tool surface (ADR-0070 / RUE-1404): the scan wrapper, the
# manifest derivation script that owns the declared-boundary check, the two
# advisory precision reports, the scenario runner, and `rue_test`'s `rue test`
# supervisor (ADR-0083 / RUE-2004). rue_rules.bzl reaches them by default attr,
# so they are PUBLIC.
sh_binary(
    name = "rue-program-scan",
    main = "scripts/rue-program-scan",
    visibility = ["PUBLIC"],
)

# The Python tools run inside cacheable actions that upload their results
# (`allow_cache_upload` in rue_rules.bzl), so the interpreter is a
# toolchain-level decision rather than an undeclared `$PATH` lookup inside a
# cache-keyed action.
[
    python_bootstrap_binary(
        name = _tool,
        main = "scripts/{}".format(_main),
        visibility = ["PUBLIC"],
    )
    for _tool, _main in [
        ("rue-program-derive-manifest", "rue-program-derive-manifest.py"),
        ("rue-program-srcs-precision", "rue-program-srcs-precision.py"),
        ("rue-program-family-report", "rue-program-family-report.py"),
        ("rue-program-test-runner", "rue-program-test-runner.py"),
        ("rue-test-supervisor", "rue-test-supervisor.py"),
    ]
]

# The formatting and lint gates are per-crate, not here. A `fmt-check` sh_test
# used to sit at this spot, taking its file list from `glob(["crates/**/*.rs"])`.
# A Buck glob does not descend into subpackages, and every crate owning a BUCK
# file is a subpackage -- so the list resolved to the single source under
# crates/rue-runtime-asan/ (the one crate without a BUCK file). The gate ran
# rustfmt over 1 file of 281 and reported a pass for the other 280 (RUE-1152).
#
# The replacement does not glob across packages at all: rue_crate/rue_binary
# emit a `<name>-fmt-check` and a `<name>-clippy` per crate from the same
# package-local srcs the library compiles (RUE-1153). Coverage is structural --
# a crate is checked because it declares the targets, not because discovery
# reached it.
#
# crates/rue-runtime-asan/ is the one deliberate exception: the cargo-built
# ASan harness (RUE-560) has no BUCK file, so no macro emits its gates. Its
# clippy runs as a dedicated `cargo clippy -D warnings` step in the CI asan
# job; its format check lives here, where the root package can still name its
# sources, so the file the old gate DID cover keeps its coverage. The same
# sources feed its explicit debug-assert check below.
_ASAN_GATE_SRCS = glob(["crates/rue-runtime-asan/src/**/*.rs"])

rue_sh_test(
    name = "rue-runtime-asan-fmt-check",
    test = "toolchains//rust:rustfmt",
    args = [
        "--config-path",
        "$(location :rustfmt-config)",
        "--edition",
        "2024",
        "--check",
    ] + _ASAN_GATE_SRCS,
    resources = _ASAN_GATE_SRCS + [":rustfmt-config"],
    # Excluded from quick iteration like every per-crate gate, so
    # `scripts/rue quick` keeps meaning "unit tests only".
    labels = ["rue_not_quick"],
)

# The same exception for the per-crate debug-assertion checks (RUE-1525): no
# BUCK file means no macro emits `rue-runtime-asan-debug-assert-check`, so the
# root package, which can still name the sources, declares it explicitly.
rue_sh_test(
    name = "rue-runtime-asan-debug-assert-check",
    test = "scripts/validate-debug-assert-policy.py",
    args = [
        "--crate",
        "rue-runtime-asan",
        "--sources",
        "crates/rue-runtime-asan/src",
    ],
    resources = _ASAN_GATE_SRCS + [":gatelib-sources"],
    # Excluded from quick iteration like every per-crate gate, so
    # `scripts/rue quick` keeps meaning "unit tests only".
    labels = ["rue_not_quick"],
)

# Syntax-valid, checked-in Rue programs compared by the independent stage-1
# frontend differential. Keeping the selection explicit excludes intentionally
# malformed UI/spec/CLI fixtures without a filename heuristic.
# `examples/` and `std/` are their own packages, so a root glob cannot reach
# them; each tree is mounted at its directory key instead, which keeps the
# corpus manifest's `examples/<...>.rue` and `std/<file>.rue` paths unchanged.
# The harness follows the directory symlinks.
filegroup(
    name = "frontend-diff-corpus",
    srcs = dict([(path, path) for path in glob([
        "reproducibility/**/*.rue",
    ])]) | {
        "examples": "//examples:rue-sources",
        "std": "//std:std",
    },
    visibility = ["PUBLIC"],
)

# Checked-in repo-relative source_path fixtures for the CLI integration tests.
filegroup(
    name = "cli-test-fixtures",
    srcs = glob(["cli-test-fixtures/**"]),
    # RUE-1163: also reached by the //crates/rue-cli-tests:cli developer entry
    # point, which carries the corpus's declared inputs so a filtered run needs
    # no shell to plumb them.
    visibility = ["PUBLIC"],
)

# A deliberately adversarial multi-module project used to assert that Rue's
# complete native output is byte-reproducible across relocated source roots and
# scheduling/environment perturbations (RUE-616).
filegroup(
    name = "reproducibility-fixture",
    srcs = glob(["reproducibility/fixture/**"]),
)

# Tutorial markdown is an input to the snippet checker. Every `rue` fence
# carries a marker (`check`, `run`, `compile-fail`, `file=`, or `skip`) that
# says how it is verified; `run` fences also execute and compare output.
filegroup(
    name = "tutorial",
    srcs = glob(["website/content/tutorial/**"]),
)

filegroup(
    name = "tutorial-snippet-tool-inputs",
    srcs = [
        # RUE-1163: BUCK is an input because the gate membership the tool test
        # checks lives in //:repository-quality-gates now, not in a bash array.
        "BUCK",
        "scripts/check-tutorial-snippets.py",
        "test.sh",
    ],
)

# Required pull-request and merge-group CI must not execute a moving container
# tag. Keep this list explicit so the policy follows branch-protection scope
# rather than accidentally treating an unrelated maintenance workflow as a
# required check.
filegroup(
    name = "required-ci-workflows",
    srcs = [".github/workflows/ci.yml"],
)

# RUE-1163: `rue_ci_dedicated_lane` marks a corpus that required CI schedules in
# its own platform-corpus job, so the linux-premerge job's ./test.sh must not
# also run it. It replaces the RUE_CI_DEFER_HEAVY_SUITES environment protocol,
# which named the same two targets in ci.yml and made test.sh re-derive and
# cross-check them against a label query in bash. The set is a Buck fact now,
# and scripts/validate-ci-gate.py fails if it and the workflow's matrix disagree
# — in either direction, so a corpus given the label without a job would be
# caught as surely as one dropped from the matrix.
cached_corpus_suite(
    name = "spec-tests",
    labels = ["rue_heavy_suite", "rue_ci_dedicated_lane"],
    harness = "//crates/rue-spec:rue-spec",
    args = ["--quiet"],
    env = {
        "RUE_BINARY": "$(exe_target //crates/rue:rue)",
        "RUE_REAL_STD_PATH": "$(location //std:std)",
        "RUE_SPEC_CASES": "$(location //crates/rue-spec:cases)/cases",
    },
    absolutize = [
        "RUE_BINARY",
        "RUE_REAL_STD_PATH",
        "RUE_SPEC_CASES",
    ],
)

# RUE-1741: invoke every real test-harness entry point with a filtered,
# duplicate corpus. The duplicate validator must reject the complete corpus
# before platform filtering and before libtest2's concurrent scheduler sees a
# passing case. The CLI fixture also collides with an automatically discovered
# example, covering both Trial-producing populations.
rue_sh_test(
    name = "test-harness-duplicate-names",
    test = "scripts/test-harness-duplicate-names.sh",
    env = {
        "RUE_BINARY": "$(exe_target //crates/rue:rue)",
        "RUE_CLI_HARNESS": "$(exe_target //crates/rue-cli-tests:rue-cli-tests)",
        "RUE_SPEC_HARNESS": "$(exe_target //crates/rue-spec:rue-spec)",
        "RUE_UI_HARNESS": "$(exe_target //crates/rue-ui-tests:rue-ui-tests)",
    },
    resources = ["scripts/test-harness-duplicate-names.sh"],
)

rue_sh_test(
    name = "spec-traceability",
    test = "//crates/rue-spec:rue-spec",
    args = ["--traceability"],
    env = {
        "RUE_SPEC_CASES": "$(location //crates/rue-spec:cases)/cases",
        "RUE_SPEC_DIR": "$(location //docs:spec-src)",
    },
)

rue_sh_test(
    name = "compiler-spec-machine-index",
    test = "//crates/rue-spec:rue-spec",
    args = ["--check-machine-index"],
    env = {
        "RUE_SPEC_CASES": "$(location //crates/rue-spec:cases)/cases",
        "RUE_SPEC_DIR": "$(location //docs:spec-src)",
    },
)

# RUE-1118: RUE_REAL_STD_PATH was missing here. Cases marked `real_std` compile
# against the standard library, and rue-test-runner resolves it through that
# variable with a cwd-relative fallback ("std", "../std", ...). Under the old
# sh_test, which ran from the project root, the fallback silently found the real
# std/ and the suite passed against an input Buck did not know about — the exact
# false-hit hazard this file's header warns about. Declaring it makes std/ a
# tracked input of the UI corpus.
cached_corpus_suite(
    name = "ui-tests",
    labels = ["rue_heavy_suite"],
    harness = "//crates/rue-ui-tests:rue-ui-tests",
    args = ["--quiet"],
    env = {
        "RUE_BINARY": "$(exe_target //crates/rue:rue)",
        "RUE_REAL_STD_PATH": "$(location //std:std)",
        "RUE_UI_CASES": "$(location //crates/rue-ui-tests:cases)/cases",
    },
    absolutize = [
        "RUE_BINARY",
        "RUE_REAL_STD_PATH",
        "RUE_UI_CASES",
    ],
)

# Shared verbatim by //:cli-tests and its shards so a slice runs exactly the
# same cases the monolithic target would. What the two skips exclude is the
# automatic RUE-48 smoke over each large application's full root, which still
# COMPILES that root in the harness and cannot fit a per-case budget on a cold
# runner (linux-arm64 killed the meridian one at 300.022s/300s). Reduced
# canaries exercise both applications' core compiler/runtime paths pre-merge,
# and the real roots compile and run in the explicit slow tier.
#
# `cli.examples_meridian` — the six declarative scenarios, not the smoke — is
# no longer skipped. RUE-1083 disabled it because each of its cases paid a full
# 80.7s compile of the same root; they share one staged executable now, so what
# the corpus pays is six runtime scenarios.
_CLI_TEST_ARGS = [
    "--quiet",
    "--skip", "cli.examples::caldera::main",
    "--skip", "cli.examples::meridian::main",
]

_CLI_TEST_BASE_ENV = {
    "RUE_BINARY": "$(exe_target //crates/rue:rue)",
    "RUE_CLI_CASES": "$(location //crates/rue-cli-tests:cases)/cases",
    "RUE_EXAMPLES_DIR": "$(location //examples:examples)",
    "RUE_REPO_DIR": "$(location :cli-test-fixtures)",
    "RUE_STD_DIR": "$(location //std:std)",
}

# The staged-program directory, carried by every corpus target whose inventory
# can contain a case that names one of the ten roots. //:release-smoke is
# deliberately not one of them: it runs the `differential_opt` filter, whose
# cases compile four times each at runner-driven opt levels and so can never
# consume a staged artifact. Declaring it there would add ten
# release-configured program compiles to a deliberately bounded lane (RUE-1129)
# in exchange for nothing.
_CLI_STAGED_PROGRAMS_ENV = {
    "RUE_CLI_STAGED_PROGRAMS": "$(location //examples:cli-staged-programs)",
}

_CLI_TEST_ENV = dict(
    _CLI_TEST_BASE_ENV.items() +
    _CLI_STAGED_PROGRAMS_ENV.items() + [
        ("RUE_CLI_CASE_TIER", "premerge"),
    ],
)

# Every _CLI_TEST_ENV entry is a path the harness hands to a compiler spawned
# with a case's temp directory as cwd, so all of them must be absolute (see
# corpus.bzl). The harness's find_dir fallbacks would otherwise resolve against
# the action's working directory and silently miss the real corpus. The staged
# directory needs it for the same reason one step later: a case runs its
# prebuilt program from that case's temp directory.
_CLI_TEST_BASE_ABSOLUTIZE = [
    "RUE_BINARY",
    "RUE_CLI_CASES",
    "RUE_EXAMPLES_DIR",
    "RUE_REPO_DIR",
    "RUE_STD_DIR",
]

_CLI_TEST_ABSOLUTIZE = _CLI_TEST_BASE_ABSOLUTIZE + ["RUE_CLI_STAGED_PROGRAMS"]

# RUE-1083 recalibrated several per-case heavyweight compile budgets upward, so
# the serialized aggregate can exceed a short outer bound. These replace the
# test executor's timeout, which scripts/ci-heavy-suite used to pass and a build
# action does not get; the per-case contracts in execution_contracts.toml remain
# the honest gates. Re-tighten when the per-case budgets come back down.
#
# RUE-1163: these must cover the correctness deadline
# scripts/cli-timeout-policy.py derives from the same measured weights, on every
# platform in shard-weights.json — an action bound that cuts inside it kills
# healthy runs. //:cli-tests sat at 1800s against a 3600s derived deadline (and
# a 2203s measured expected cost) until //:cli-timeout-policy-validation started
# comparing the two.
#
# Raised 3700 -> 3800 when RUE-1777's three new `cli.slices` cases pushed the
# derived deadline to 3701 and the validation failed by one second. The bound
# is a single global that every case addition pushes on, and trunk had grown
# flush against it, so restoring the ~100s of headroom 3700 was originally
# chosen with is what keeps the next case addition from re-failing. Raising it
# only to the derived value would spend that headroom immediately.
#
# Raised 3800 -> 3900 after later corpus growth pushed the linux-arm64 derived
# deadline to 3805, preserving that same headroom policy.
#
# Raised 3900 -> 4000 and the shared shard bound 1200 -> 1300 when RUE-437's
# CLI command cases pushed their derived deadlines to 3903s and 1201s.
#
# POLICY, after four bumps of ~100s in as many weeks: these bounds exist only
# to stop a WEDGED harness, so their exact value is not a correctness
# statement and a small margin buys nothing but churn. Keep each at least 25%
# above the derived deadline the validator reports, and when it fails, raise
# the bound to the next round number 25% above the new deadline rather than
# restoring a fixed 100s. At 5015s and 1201s derived, that is 6300 and 1600.
#
# Raised the shared shard bound 1600 -> 2100 when RUE-2221's differential std
# accessor cases pushed the linux-arm64 shard deadline to 1601s.
_CLI_TESTS_TIMEOUT_SECONDS = 6300
_CLI_SHARD_TIMEOUT_SECONDS = 2100

# The bounded premerge CLI corpus in one invocation: the canonical target that a
# local `./test.sh` full run executes and that the RUE-924 corpus-omission audit
# tracks (REQUIRED_CORPUS_HARNESSES in test.sh). Explicit slow sections and
# automatic examples are registered by //:cli-tests-slow instead.
cached_corpus_suite(
    name = "cli-tests",
    labels = ["rue_heavy_suite", "rue_ci_dedicated_lane"],
    harness = "//crates/rue-cli-tests:rue-cli-tests",
    args = _CLI_TEST_ARGS,
    env = _CLI_TEST_ENV,
    absolutize = _CLI_TEST_ABSOLUTIZE,
    timeout_seconds = _CLI_TESTS_TIMEOUT_SECONDS,
)

# Exhaustive behavior for declarative `tier = "slow"` CLI sections. This is a
# separate real Buck target, not a skipped body: standard/full local runs and
# scheduled release coverage execute it, while required premerge shards do not.
# RUE-1163: the last corpus still carrying a test-executor timeout. Its bound
# came from `scripts/cli-timeout-policy.py` invoked at run time inside
# scripts/ci-heavy-suite; for this target the tool returns a fixed slow-suite
# guard rather than a weight-derived value, so stating it here loses no
# derivation and removes the last per-target branch from that script. The
# per-case budgets in execution_contracts.toml remain the honest gates.
cached_corpus_suite(
    name = "cli-tests-slow",
    tier = "slow",
    labels = ["rue_heavy_suite"],
    harness = "//crates/rue-cli-tests:rue-cli-tests",
    args = ["--quiet"],
    env = dict(
        _CLI_TEST_BASE_ENV.items() +
        _CLI_STAGED_PROGRAMS_ENV.items() + [
            ("RUE_CLI_CASE_TIER", "slow"),
        ],
    ),
    absolutize = _CLI_TEST_ABSOLUTIZE,
    timeout_seconds = 7200,
)

# Required release coverage is deliberately bounded: compile the real driver
# and CLI harness under //platforms:release, then run the representative
# differential-opt corpus through that release-built compiler. The scheduled
# full-release workflow owns exhaustive //... coverage off the PR critical
# path (RUE-1129).
cached_corpus_suite(
    name = "release-smoke",
    labels = ["rue_ci_dedicated_lane"],
    harness = "//crates/rue-cli-tests:rue-cli-tests",
    args = ["--quiet", "differential_opt"],
    env = dict(_CLI_TEST_BASE_ENV.items() + [
        ("RUE_CLI_CASE_TIER", "premerge"),
    ]),
    absolutize = _CLI_TEST_BASE_ABSOLUTIZE,
)

# RUE-1116: parallel CI shards of the CLI corpus. Same harness and declared
# inputs as //:cli-tests, but each sets RUE_CLI_TEST_SHARD=k/N so it runs one
# deterministic cost-balanced slice; the shards' union is the full premerge
# inventory. They carry BOTH labels deliberately:
#   * rue_heavy_suite — scripts/ci-heavy-suite accepts them unchanged, and the
#     broad `buck2 test //... --exclude rue_heavy_suite` pass skips them;
#   * rue_cli_shard — a local `./test.sh` full run runs the premerge
#     //:cli-tests exactly once instead of re-running every slice (test.sh
#     subtracts rue_cli_shard from its heavy-suite discovery).
# scripts/plan-cli-shards.py derives the required workflow matrix from these
# live labels and fails unless their exhaustive union matches the runner count
# derived from ci/cli-shard-planning.json.
# The maximum measured unsharded wall (1,098s), conservatively inflated by the
# 25% observed-skew allowance, needs four lanes to stay under the 407s measured
# native-linux-arm64 floor: three project to 457.5s; four project to 343.125s.
# ci/cli-shard-planning.json is the machine-readable evidence and the planner
# rechecks this constant indirectly by requiring exactly four live shard labels.
CLI_TEST_SHARD_COUNT = 4

[
    cached_corpus_suite(
        name = "cli-tests-shard-{}".format(_shard),
        labels = ["rue_heavy_suite", "rue_cli_shard"],
        harness = "//crates/rue-cli-tests:rue-cli-tests",
        args = _CLI_TEST_ARGS,
        env = dict(_CLI_TEST_ENV.items() + [
            ("RUE_CLI_TEST_SHARD", "{}/{}".format(_shard, CLI_TEST_SHARD_COUNT)),
            ("RUE_CLI_SHARD_WEIGHTS", "$(location //crates/rue-cli-tests:shard-weights)"),
        ]),
        absolutize = _CLI_TEST_ABSOLUTIZE,
        timeout_seconds = _CLI_SHARD_TIMEOUT_SECONDS,
        # RUE-1158 rebalances the shards from measured per-case cost. The
        # measurements are a declared output of the action rather than an
        # executor --env path, so they survive a replayed run instead of
        # vanishing with it. RUE-1222: what a hit replays is still the run that
        # wrote the entry, so the weekly cache-free repetitions are where these
        # are actually re-measured. See cached_corpus_suite's case_timings doc.
        case_timings = True,
    )
    for _shard in range(CLI_TEST_SHARD_COUNT)
]

# RUE-1083: `examples/` is a declared input because this suite now also checks a
# real maintained program (rill) for byte-stable output, not just the
# purpose-built fixture. An edit under examples/ must therefore re-run it.
#
# RUE-1163: converted to a cached action. RUE-1118 left it out on the grounds
# that it "reads repository paths directly rather than through declared env
# inputs"; that is no longer true of the current script, which guards all four
# of its inputs with `${VAR:?}` and reads nothing else from the checkout. Its
# only relative path (`../sources.manifest`) resolves inside the temporary copy
# of RUE_REPRO_FIXTURE.
#
# Caching a suite whose subject IS determinism deserves a note: a cache hit
# replays a proof rather than re-running it, so a compiler that became
# nondeterministic only intermittently would not be caught by a replayed run.
# That is the same bargain every corpus here takes, and RUE-1159's repetition
# workflow — which exists for exactly that class — already runs cache-free.
sh_binary(
    name = "reproducible-programs-harness",
    main = "scripts/test-reproducible-output.sh",
)

cached_corpus_suite(
    name = "reproducible-programs",
    labels = ["rue_heavy_suite"],
    harness = ":reproducible-programs-harness",
    env = {
        "RUE_BINARY": "$(exe_target //crates/rue:rue)",
        "RUE_EXAMPLES_DIR": "$(location //examples:examples)",
        "RUE_REPRO_FIXTURE": "$(location :reproducibility-fixture)/reproducibility/fixture",
        "RUE_STD_DIR": "$(location //std:std)",
    },
    absolutize = [
        "RUE_BINARY",
        "RUE_EXAMPLES_DIR",
        "RUE_REPRO_FIXTURE",
        "RUE_STD_DIR",
    ],
    timeout_seconds = 1800,
)

# The independent stage-1 frontend differential: compile `examples/ruelex` with
# the production compiler, then diff its token dump and AST shape against the
# production lexer/parser for every corpus file.
#
# RUE-1154 moved this here from crates/rue-frontend-diff/BUCK and labeled it.
# It is a corpus-scale harness — one ruelex compile plus two child processes per
# corpus file, ~2900 in all, about a minute of wall clock — so leaving it in the
# crate package had it running inside `buck2 test //crates/...` (contradicting
# that pattern's unit-only contract, and quick-test.sh's advertised few seconds)
# and inside the broad `--exclude rue_heavy_suite` pass, contending with every
# other test on the runner. Heavy-labeled at the root, it runs alone through
# scripts/ci-heavy-suite like every peer corpus harness.
# RUE-1163: converted to a cached action. Every path this harness reads arrives
# through a declared env input (`RUE_BINARY`, `RUE_FRONTEND_DIFF_CORPUS`,
# `RUE_STD_PATH`); the source-relative fallbacks in its `main` apply only when a
# variable is unset, which cannot happen here. The corpus filegroup enumerates
# its members explicitly, so a new corpus file changes the action's digest.
cached_corpus_suite(
    name = "frontend-diff-test",
    labels = ["rue_heavy_suite"],
    harness = "//crates/rue-frontend-diff:rue-frontend-diff",
    env = {
        "RUE_BINARY": "$(exe_target //crates/rue:rue)",
        "RUE_FRONTEND_DIFF_CORPUS": "$(location :frontend-diff-corpus)",
        "RUE_STD_PATH": "$(location //std:std)",
    },
    absolutize = [
        "RUE_BINARY",
        "RUE_FRONTEND_DIFF_CORPUS",
        "RUE_STD_PATH",
    ],
    timeout_seconds = 900,
)

# A fixed generated differential corpus in every full test run. The generator
# unit contract pins that seeds 0..63 retain every required fragile source
# shape; this target then compiles and runs those programs through both the
# reference oracle and native codegen. It lives at the root so full/no-argument
# `test.sh` and CI include it while `quick-test.sh` remains unit-only.
sh_binary(
    name = "oracle-diff-generated-smoke-harness",
    main = "scripts/oracle-diff-generated-smoke.sh",
)

# RUE-1163: a cached action. Both binaries arrive through declared `$(exe_target
# ...)` inputs and the script reads nothing else; the seed range is fixed, so
# the run is a pure function of its inputs. Caching also stops the fixed
# two-second per-child budget from being re-rolled on every invocation — a
# timeout-only flake under parallel load no longer recurs once the tree has
# passed (docs/process/testing.md documents that failure mode).
cached_corpus_suite(
    name = "oracle-diff-generated-smoke",
    labels = ["rue_heavy_suite"],
    harness = ":oracle-diff-generated-smoke-harness",
    env = {
        "RUE_BINARY": "$(exe_target //crates/rue:rue)",
        "RUE_ORACLE_DIFF_BINARY": "$(exe_target //crates/rue-oracle-diff:rue-oracle-diff)",
    },
    absolutize = [
        "RUE_BINARY",
        "RUE_ORACLE_DIFF_BINARY",
    ],
    # Preserve enough outer margin for the harness to print all structured
    # findings even if every compiler and native phase consumes its 2s budget.
    timeout_seconds = 600,
)

rue_sh_test(
    name = "tutorial-snippet-tests",
    test = "scripts/check-tutorial-snippets.py",
    args = [
        "--quiet",
        "$(location :tutorial)/website/content/tutorial",
    ],
    env = {
        "RUE_BINARY": "$(exe_target //crates/rue:rue)",
        "RUE_STD_PATH": "$(location //std:std)",
    },
)

rue_tool_test(
    name = "tutorial-snippet-tool-tests",
    test = "scripts/test-tutorial-snippets.py",
    env = {
        "RUE_TUTORIAL_TEST_ROOT": "$(location :tutorial-snippet-tool-inputs)",
    },
    gatelib = False,
)

# RUE-621: unit coverage for the opt-in graph-scoped compiler metadata
# diagnostic. The diagnostic itself cannot be a Buck test because it starts two
# isolated nested Buck daemons; this target tests its inventory and comparison
# policy without turning the diagnostic into a required final-artifact gate.
rue_sh_test(
    name = "reproducible-build-metadata-tool-tests",
    test = "scripts/test-check-reproducible-build-metadata.py",
    resources = ["scripts/check-reproducible-build-metadata.py"],
    env = {
        "PYTHONDONTWRITEBYTECODE": "1",
    },
)

# RUE-1163: the lightweight repository gates a filtered `./test.sh <pattern>`
# run executes after the corpora. This used to be a bash array of four target
# names; as a test_suite the membership is a Buck fact, and adding a gate here
# reaches every caller without editing a script.
# RUE-1107 (spec A.2): both frontends parse generated programs for every
# grammar decision point at two sizes, and the larger may cost only a fixed
# multiple of the smaller. The compiler is driven through `--emit ast` and the
# Rue-hosted frontend through its `--ast-shape` dump, so the gate holds the
# parsers to the linear-time criterion from the outside, whatever their
# implementation. ruelex is compiled from the examples source tree the same
# way the frontend differential compiles it.
rue_sh_test(
    name = "parser-complexity-gates",
    test = "scripts/check-parser-complexity.py",
    args = ["--quiet"],
    env = {
        "RUE_BINARY": "$(exe_target //crates/rue:rue)",
        "RUE_RUELEX_ROOT": "$(location //examples:rue-sources)/ruelex/main.rue",
        "RUE_STD_PATH": "$(location //std:std)",
    },
)

rue_test_suite(
    name = "repository-quality-gates",
    tests = [
        ":adr-registry-validation",
        ":compiler-spec-machine-index",
        ":parser-complexity-gates",
        ":rustc-first-party-unused-deps-wrapper-tests",
        ":spec-traceability",
        ":tutorial-snippet-tests",
        ":tutorial-snippet-tool-tests",
    ],
)

python_bootstrap_binary(
    name = "rustc-first-party-unused-deps-wrapper",
    main = "scripts/rustc-first-party-unused-deps.py",
    visibility = ["PUBLIC"],
)

rue_tool_test(
    name = "rustc-first-party-unused-deps-wrapper-tests",
    test = "scripts/test-rustc-first-party-unused-deps.py",
    resources = [
        "scripts/rustc-first-party-unused-deps.py",
        "toolchains//:rust-toolchain-registration-source",
        "toolchains//rust:rust-toolchain-declarations-source",
        "toolchains//rust:rust-toolchain-rule-source",
    ],
    env = {
        "RUE_RUST_TOOLCHAIN_DECLARATIONS": "$(location toolchains//rust:rust-toolchain-declarations-source)",
        "RUE_RUST_TOOLCHAIN_REGISTRATION": "$(location toolchains//:rust-toolchain-registration-source)",
        "RUE_RUST_TOOLCHAIN_RULE": "$(location toolchains//rust:rust-toolchain-rule-source)",
    },
)

# ADR-0097: the mechanized formal core builds against the SHA-pinned Lean
# distribution (toolchains//:lean-distribution) and reports on itself: the
# build log, the toolchain's own leanchecker re-check of every module in the
# import closure of the library and executable roots outside the toolchain
# (`ruecore-layers --closure`, walked from the .olean headers; RUE-2457;
# Init, Std, Lean and Lake are trusted as the toolchain), and the `#print axioms`
# listing for the theorems named in `trust`, which fails the build if any
# theorem depends on an axiom beyond propext and Quot.sound. It also runs the
# package's own reports (RUE-2247): `digest.md`, every theorem's statement,
# and `trust.md`, every theorem's axioms, which fails the build on a proof
# outside the policy whether or not `trust` names it; `lint.txt`, the
# trusted-base lint (RUE-2457), which fails the build on any axiom outside
# propext and Quot.sound in any declaration (a tooling definition's
# Classical.choice, which Lean's own library brings, is listed), on `unsafe`, `partial`,
# `implemented_by`, `extern` or `opaque` in the syntax, definition and proof
# layers, and on `debug.skipKernelTC`, a macro-named option or an unbounded
# `maxHeartbeats` in a scan of the sources (a courtesy: the leanchecker
# re-check is what guarantees the kernel checked every declaration); and
# `layers.txt`, the layering audit (RUE-2456), which fails the build on an
# import from a higher layer, or on a module in the roots' import closure that
# is neither the package's nor the toolchain's; and `spine.md`, the Spec layer's statements
# (RUE-2460), which fails the build when a headline theorem is not stated word for word as its
# Spec statement. The lint and the audit read every executable's compiled modules,
# so `extra_exes` builds them all before any report runs. Deliberately not a test
# target: no tier applies, so no CI lane requests it until the ADR's gate is
# met (RUE-2241). `scripts/rue lean` builds it and prints the trust report.
lean_package(
    name = "lean-ruecore",
    srcs = "//docs:formal-lean",
    toolchain = "toolchains//:lean-distribution",
    module = "RueCore",
    corpus_exe = "ruecore-corpus",
    closure_exe = ["ruecore-layers", "--closure"],
    extra_exes = ["ruecore-explain", "ruecore-digest", "ruecore-layers", "ruecore-lint"],
    report_exes = {
        "digest.md": ["ruecore-digest"],
        "trust.md": ["ruecore-digest", "--trust"],
        "lint.txt": ["ruecore-lint"],
        "layers.txt": ["ruecore-layers"],
        "spine.md": ["ruecore-digest", "--spine"],
        "spine-fingerprints.txt": ["ruecore-digest", "--fingerprint"],
    },
    trust = [
        "RueCore.soundness",
        "RueCore.run_safe",
        "RueCore.no_use_after_move",
        "RueCore.no_use_after_drop",
        "RueCore.no_linear_leak",
        "RueCore.no_linear_overwrite",
        "RueCore.no_linear_discard",
        "RueCore.no_double_free",
        "RueCore.freed_once",
        "RueCore.dtor_once",
        "RueCore.eval_conserves",
        "RueCore.dupProgram_step_double_free",
        "RueCore.drop_exactly_once",
        "RueCore.eval_exact",
        "RueCore.eval_quiet",
        "RueCore.pendingSafe_needed",
        "RueCore.rest_exactly_once",
        "RueCore.rest_step",
        "RueCore.eval_tidy",
        "RueCore.orphan_rejected",
        "RueCore.letDropDeleted_rejected",
        "RueCore.seqDropDeleted_rejected",
        "RueCore.breakLeak_rejected",
        "RueCore.drop_order",
        "RueCore.drop_glue_order",
        "RueCore.whole_program_exactly_once",
        "RueCore.step_no_double_free",
        "RueCore.step_no_use_after_drop",
        "RueCore.run_no_use_after_drop",
        "RueCore.no_refusal",
        "RueCore.run_ne_returned",
        "RueCore.run_refused_of_step_stuck",
        "RueCore.Config.stuck_iff",
        "RueCore.run_blocks",
        "RueCore.eval_glue_blocks",
        "RueCore.dropContents_eq",
        "RueCore.reachable_ordered",
        "RueCore.step_drop_order",
        "RueCore.reachable_drop_order",
        "RueCore.fieldsSwapped_rejected",
        "RueCore.returnPastAffine_strictStackOrder",
        "RueCore.unorderedRecord_rejected",
        "RueCore.Blocks.not_dtor",
        "RueCore.step_blocks",
        "RueCore.reachable_nested",
        "RueCore.step_nested",
        "RueCore.reachable_stackDiscipline",
        "RueCore.step_stackDiscipline",
        "RueCore.StackDiscipline.newer",
        "RueCore.swappedMarkers_rejected",
        "RueCore.eval_big_to_small",
        "RueCore.eval_sim",
        "RueCore.run_sim",
        "RueCore.eval_small_to_big",
        "RueCore.run_small_to_big",
        "RueCore.never_refused_iff",
        "RueCore.step_never_stuck_of_run",
        "RueCore.eval_diverges_iff",
        "RueCore.eval_steps_of_outOfFuel",
        "RueCore.step_progress",
        "RueCore.step_safeAt",
        "RueCore.step_value_typed",
        "RueCore.step_type_safety",
        "RueCore.init_safeAt",
        "RueCore.affineScopeDrop_both_ways",
        "RueCore.ContentsTy.copyContained",
        "RueCore.fuel_mono",
        "RueCore.no_masking",
        "RueCore.check_sound",
        "RueCore.checkProgram_sound",
        "RueCore.checkDecls_sound",
        "RueCore.checkStructs_sound",
        "RueCore.checkEnums_sound",
        "RueCore.checkNoCycle_sound",
        "RueCore.checkArms_sound",
        "RueCore.qual_unique",
        "RueCore.struct_qual_unique",
        "RueCore.enum_qual_unique",
        "RueCore.struct_carriesLinear_iff",
        "RueCore.enum_carriesLinear_iff",
        "RueCore.exhaustive_arm_exists",
        "RueCore.dropContents_order",
        "RueCore.dropContents_struct_events",
        "RueCore.dropContents_enum_events",
        "RueCore.StoreTyping.joinAll",
        "RueCore.OwnSt.join_assoc",
        "RueCore.Ctx.join_assoc",
        "RueCore.Ctx.joinAll_perm",
        "RueCore.OwnSt.setAt_wf",
        "RueCore.Ctx.joinAll_wf",
        "RueCore.StoreTyping.unwindPrefix",
        "RueCore.dropContents_array_events",
        "RueCore.ContentsTy.array_shape",
        "RueCore.ContentsOwnTyping.residualLinear_false",
        "RueCore.ContentsOwnTyping.getAt",
        "RueCore.ContentsOwnTyping.setAt",
        "RueCore.ContentsOwnTyping.declaredPlan_eq",
        "RueCore.declaredPrefix_split",
        "RueCore.declaredPrefix_declaredLinear",
        "RueCore.splitResidue_ok",
        "RueCore.dropResidue_events",
        "RueCore.destructure_ok",
        "RueCore.valOf_inBounds",
        "RueCore.binOpInt_res",
        "RueCore.evalUnOp_int_res",
        "RueCore.evalIntCast_res",
        "RueCore.floatToInt_partition",
        "RueCore.binOpFloat_res",
        "RueCore.evalFintrin_float_res",
        "RueCore.roundOp_wf",
        "RueCore.FloatLaws.cast_nan",
        "RueCore.Explain.explain_result",
        "RueCore.Explain.traceEval_res",
        "RueCore.Step.det",
        "RueCore.Step.terminal",
        "RueCore.step_iff",
        "RueCore.Config.trichotomy",
        "RueCore.step_stuck_isStuckState",
        "RueCore.unwindLocs_plain",
        "RueCore.destructure_plain",
    ],
)

# ADR-0097's differential bridge (RUE-2228): the Lean corpus against the three
# implementation views. `buck2 run //:lean-bridge -- [--case NAME]`.
#
# Deliberately NOT a test target, for the same reason //:lean-ruecore is not:
# no tier applies until the ADR's gate is met (RUE-2241). The corpus arrives
# as the Lean package's own output, so running it needs neither `lake` nor
# `elan` (ADR-0097 decision 1). Inputs are declared here and absolutized by
# the script, the way the cached corpus suites do it.
sh_binary(
    name = "lean-bridge-harness",
    main = "scripts/lean-bridge.sh",
)

command_alias(
    name = "lean-bridge",
    exe = ":lean-bridge-harness",
    env = {
        "RUE_BINARY": "$(exe_target //crates/rue:rue)",
        "RUE_LEAN_CORPUS": "$(location :lean-ruecore)/corpus.json",
        "RUE_ORACLE_DIFF_BINARY": "$(exe_target //crates/rue-oracle-diff:rue-oracle-diff)",
        "RUE_ORACLE_DIFF_STD": "$(location //std:std)",
    },
)

# The Buck pin (toolchains/lean/defs.bzl) and the file `lake` and the editor
# read (docs/formal/lean/lean-toolchain) name the same Lean release.
rue_sh_test(
    name = "lean-toolchain-pin-validation",
    test = "scripts/validate-lean-toolchain-pin.py",
    args = [
        "--lean-toolchain",
        "$(location //docs:formal-lean)/lean-toolchain",
        "--buck-defs",
        "$(location toolchains//lean:defs)",
    ],
)

rue_tool_test(
    name = "lean-toolchain-pin-tool-tests",
    test = "scripts/test-validate-lean-toolchain-pin.py",
    resources = ["scripts/validate-lean-toolchain-pin.py"],
    gatelib = False,
)

# `:lean-ruecore`'s hand-kept trust list names only theorems the package
# declares (TRUST.md), and every spine theorem (RueCore/Spec.lean). The target
# itself is built by no CI lane (RUE-2241), so a renamed theorem once left it
# broken on trunk unnoticed (RUE-2525); this gate is where CI sees the list.
rue_sh_test(
    name = "lean-trust-list-validation",
    test = "scripts/validate-lean-trust-list.py",
    args = [
        "--buck",
        "$(location :root-buck-file)/BUCK",
        "--lean-dir",
        "$(location //docs:formal-lean)",
    ],
)

rue_tool_test(
    name = "lean-trust-list-tool-tests",
    test = "scripts/test-validate-lean-trust-list.py",
    resources = ["scripts/validate-lean-trust-list.py"],
    gatelib = False,
)

# RUE-2245: the mechanization's doc-comments cite the calculus, and
# docs/formal/lean/INDEX.md is generated from them. The gate fails when a
# rule-bearing declaration is uncited, cites a rule label the calculus does
# not define, cites a prose-specification paragraph docs/spec/src does not
# declare (RUE-2494), or the committed index is stale (`--write` regenerates
# it).
rue_sh_test(
    name = "lean-xref-index-validation",
    test = "scripts/validate-lean-xref-index.py",
    args = [
        "--lean-dir",
        "$(location //docs:formal-lean)",
        "--calculus",
        "$(location //docs:formal-core-calculus)",
        "--spec-dir",
        "$(location //docs:spec-src)",
    ],
    resources = [":gatelib-sources"],
)

rue_tool_test(
    name = "lean-xref-index-tool-tests",
    test = "scripts/test-validate-lean-xref-index.py",
    resources = ["scripts/validate-lean-xref-index.py"],
)

# RUE-2461: docs/formal/GLOSSARY.md lists every bold or italic term, non-ASCII
# symbol and L0/L1 Lean name the formal core's documents use. The gate fails
# on one without a row, on a stale First use column (`--write` regenerates
# it), and when it cannot read the layer table or finds no L0/L1 name.
rue_sh_test(
    name = "formal-glossary-validation",
    test = "scripts/glossary-check.py",
    args = [
        "--formal",
        "$(location //docs:formal)",
    ],
    resources = [
        ":gatelib-sources",
        "scripts/validate-lean-xref-index.py",
    ],
)

rue_tool_test(
    name = "formal-glossary-tool-tests",
    test = "scripts/test-glossary-check.py",
    resources = [
        "scripts/glossary-check.py",
        "scripts/validate-lean-xref-index.py",
    ],
)

rue_sh_test(
    name = "adr-registry-validation",
    test = "scripts/validate-adrs.py",
    args = [
        "--adr-dir",
        "$(location //docs:designs)",
    ],
)

rue_tool_test(
    name = "adr-registry-tool-tests",
    test = "scripts/test-validate-adrs.py",
    resources = ["scripts/validate-adrs.py"],
)

# RUE-1531: the notes index (docs/notes/README.md) must list every note, and
# every relative link or bare docs/crates/scripts path reference under
# docs/**/*.md must name a real file. The docs tree is a declared resource so
# a docs edit re-runs the gate instead of being served a stale pass; `docs/`
# is its own package, so the tree arrives through its filegroup.
rue_sh_test(
    name = "doc-link-validation",
    test = "scripts/validate-doc-links.py",
    resources = [":gatelib-sources", "//docs:all"],
)

rue_tool_test(
    name = "doc-link-tool-tests",
    test = "scripts/test-validate-doc-links.py",
    resources = ["scripts/validate-doc-links.py"],
)

rue_sh_test(
    name = "required-ci-container-pin-validation",
    test = "scripts/validate-required-ci-container-pins.py",
    args = [
        "$(location :required-ci-workflows)/.github/workflows/ci.yml",
        # The remote executor's worker image is required CI's other container
        # (RUE-1165): the merge-group canary runs the compiler build on it. It
        # must carry an immutable digest, not merely avoid a `latest` tag.
        "--digest-pinned",
        "$(location //platforms:remote-execution-platforms)/remote_cache.bzl",
    ],
)

rue_tool_test(
    name = "required-ci-container-pin-tool-tests",
    test = "scripts/test-required-ci-container-pins.py",
    resources = ["scripts/validate-required-ci-container-pins.py"],
)

# RUE-1854: `buck2` is a wrapper script; the DotSlash manifest carrying the
# pinned release digests is `buck2-bin`. A dotslash cache key hashing the
# wrapper does not move when the pin is bumped, so actions/cache reports an
# exact hit on a store without the new binary and never saves the downloaded
# one back — every job re-downloads it on every run, silently, because
# dotslash succeeds either way. The glob matches the validator's own default
# discovery so a newly added workflow is covered the day it lands.
#
# RUE-1825 moved the cache step itself into the composite action, so the
# sources are the whole `.github` tree and the gate below walks it: the
# workflows are where an install may not appear, the action is where the one
# surviving key lives.
filegroup(
    name = "dotslash-github-sources",
    srcs = glob([
        ".github/workflows/*.yml",
        ".github/workflows/*.yaml",
        ".github/actions/**/*.yml",
        ".github/actions/**/*.yaml",
    ]),
)

# RUE-1825: installing dotslash and caching the binary it downloads is one
# operation, and copies of it drifted until eight install sites had lost the
# cache half entirely. `.github/actions/bootstrap-dotslash` owns the pairing;
# this gate keeps it the only owner, and fails if the action stops doing
# either half rather than passing vacuously over conforming callers. It also
# holds the Buck/Buck+BTD keys to the RUE-1854 rule: hash the pinned
# `buck2-bin` manifest, never the `buck2` wrapper. Opt-in peer and website
# caches have separate identities hashed from their own tool manifests.
rue_sh_test(
    name = "dotslash-bootstrap-validation",
    test = "scripts/validate-dotslash-bootstrap.py",
    args = ["$(location :dotslash-github-sources)/.github"],
    resources = [":gatelib-sources", "scripts/warm-dotslash-tools.sh"],
)

rue_tool_test(
    name = "dotslash-bootstrap-tool-tests",
    test = "scripts/test-dotslash-bootstrap.py",
    resources = [
        "scripts/validate-dotslash-bootstrap.py",
        "scripts/warm-dotslash-tools.sh",
    ],
)

# The structural complement of the per-crate debug-assertion checks
# (RUE-1525): those run only for crates that emit them, so deleting a crate
# would leave its ledger entries permanently unchecked. This gate fails when
# any ledger entry names a crate rust-project.json no longer lists.
rue_sh_test(
    name = "debug-assert-ledger-check",
    test = "scripts/validate-debug-assert-policy.py",
    args = [
        "--ledger-crates",
        "rust-project.json",
    ],
    resources = ["rust-project.json"] + [":gatelib-sources"],
)

rue_tool_test(
    name = "debug-assert-policy-tool-tests",
    test = "scripts/test-debug-assert-policy.py",
    resources = ["scripts/validate-debug-assert-policy.py"],
)

rue_tool_test(
    name = "shell-pipefail-pipeline-tool-tests",
    test = "scripts/test-validate-shell-pipefail-pipelines.py",
    resources = ["scripts/validate-shell-pipefail-pipelines.py"],
)

rue_tool_test(
    name = "shell-bash-baseline-tool-tests",
    test = "scripts/test-validate-shell-bash-baseline.py",
    resources = ["scripts/validate-shell-bash-baseline.py"],
)

# RUE-1816's historical-defect plants are source patches compiled only inside
# an archived temporary source tree. This structural gate proves each patch is
# restricted to its one reviewed compiler file and that no activation marker
# enters the ordinary Rue compiler targets.
rue_sh_test(
    name = "planted-miscompile-isolation-validation",
    test = "scripts/planted-miscompile-study.py",
    args = ["--verify-layout", "--self-test"],
    resources = [
        "//crates/rue-planted-miscompiles:lab-inputs",
        "//crates/rue:allocator-policy-inputs",
        "//crates/rue:rue-sources",
        "//crates/rue-cfg:rue-cfg-sources",
        "//crates/rue-codegen:rue-codegen-sources",
        "//crates/rue-compiler:rue-compiler-sources",
    ],
    env = {
        "PYTHONDONTWRITEBYTECODE": "1",
    },
)

rue_tool_test(
    name = "release-configuration-tool-tests",
    test = "scripts/test-release-configuration.py",
    resources = ["scripts/validate-release-configuration.py"],
)

# RUE-1264: the scaling probes' committed sources are generator output, and
# their single-axis property lives in the generators. This gate re-runs each
# generator's `--check` so a hand edit to one size fails the pull request
# rather than silently turning a between-sizes ratio into a comparison of two
# different programs. The probe sources are declared inputs so a source edit
# can never be served a cached pass.
#
# They are declared through `//performance:scale-probe-sources`, not a glob
# here: `performance/` is its own package, and a root glob into it matches
# nothing (RUE-1152's shape). This gate carried exactly that glob and so had
# no declared inputs at all until the graph diff for this change showed it.
rue_tool_test(
    name = "scale-probe-generator-check",
    test = "scripts/test-scale-probe-generators.py",
    resources = ["//performance:scale-probe-sources"],
    gatelib = False,
)

# Shared plumbing for the validate-* gates (RUE-1522): the Rust masker,
# walker prune policy, workflow job splitter, gate skeleton, and the tool
# tests' script loader. The masker tests are the single place the
# lifetime-vs-char-literal contract is pinned.
rue_tool_test(
    name = "gatelib-tests",
    test = "scripts/test-gatelib.py",
    resources = ["scripts/validate-adrs.py"],
)

# Same drift contract for the Caldera capacity corpus: the committed
# examples/caldera is generator output, the generator writes in place, and
# nothing else compares the two (RUE-1521 found a 782-file divergence that
# had accrued silently).
rue_tool_test(
    name = "caldera-generator-check",
    test = "scripts/test-caldera-generator.py",
    resources = ["scripts/generate-caldera.py", "//examples:caldera-sources"],
    gatelib = False,
)

# The root BUCK file is a declared input to policy gates that inspect corpus
# action bounds.
filegroup(
    name = "root-buck-file",
    srcs = ["BUCK"],
)

rue_tool_test(
    name = "cli-shard-plan-tool-tests",
    test = "scripts/test-plan-cli-shards.py",
    resources = [
        "ci/cli-shard-planning.json",
        "scripts/plan-cli-shards.py",
    ],
)

# RUE-1265 / ADR-0069 §2. The duplication gate itself needs the live Buck graph
# and every test binary, so it runs as a step in the premerge lane rather than
# as a target inside the graph it interrogates. What belongs here is its
# decision logic, pinned the way //:cli-shard-plan-tool-tests pins the
# shard gate: the RUE-1262 superset shape is checked in as a fixture, and the
# gate must fail on it and name both owning targets.
#
# `scripts/affected-targets` is a declared resource because the gate reads its
# corpus and lane inventories rather than keeping a second copy — a lane added
# there must be classified here or the gate refuses to run.
rue_tool_test(
    name = "test-duplication-tool-tests",
    test = "scripts/test-validate-test-duplication.py",
    resources = [
        "scripts/affected-targets",
        "scripts/validate-test-duplication.py",
    ],
)

# RUE-1117: the declared inputs of the tier CI-selector gate. The tier
# vocabulary and every workflow that is registered as deliberately selecting a
# tier are inputs, so an edit to any of them re-runs the gate.
filegroup(
    name = "tier-ci-selector-inputs",
    srcs = [
        ".github/workflows/ci.yml",
        ".github/workflows/release.yml",
        "scripts/affected-targets",
        "test_defs.bzl",
        "test_tiers.bxl",
    ],
)

# RUE-1117: `//test_tiers.bxl:validate` proves every test target owns exactly one
# tier; it cannot prove any CI job runs that tier. This gate requires each tier
# to be selected by a *named* job, so a target moved into a tier nothing selects
# fails the build instead of quietly leaving required CI — the way the
# RUE-205/RUE-204 codegen differential did.
rue_sh_test(
    name = "tier-ci-selector-validation",
    test = "scripts/validate-tier-ci-selectors.py",
    resources = [":gatelib-sources"],
    args = [
        "--test-defs",
        "$(location :tier-ci-selector-inputs)/test_defs.bzl",
        "--test-tiers-bxl",
        "$(location :tier-ci-selector-inputs)/test_tiers.bxl",
        "--affected-targets",
        "$(location :tier-ci-selector-inputs)/scripts/affected-targets",
        "--workflow",
        "$(location :tier-ci-selector-inputs)/.github/workflows/ci.yml",
        "--workflow",
        "$(location :tier-ci-selector-inputs)/.github/workflows/release.yml",
    ],
)

rue_tool_test(
    name = "tier-ci-selector-tool-tests",
    test = "scripts/test-validate-tier-ci-selectors.py",
    resources = ["scripts/validate-tier-ci-selectors.py"],
    env = {
        "RUE_TIER_VALIDATION_ROOT": "$(location :tier-ci-selector-inputs)",
    },
)

rue_tool_test(
    name = "ci-required-results-tool-tests",
    test = "scripts/test-ci-required-results.py",
    resources = ["scripts/ci-required-results.py"],
)

rue_sh_test(
    name = "ci-gate-validation",
    test = "scripts/validate-ci-gate.py",
    args = [
        "$(location :required-ci-workflows)/.github/workflows/ci.yml",
        # RUE-1161: the harness's declared platform responsibility matrix is a
        # real input, so a lane added to (or removed from) either side without
        # the other fails here instead of silently crediting specification
        # coverage to cases no lane executes.
        "--test-runner-source",
        "$(location //crates/rue-test-runner:platform-responsibility-source)/src/lib.rs",
        # RUE-1163: which corpora own a required-CI job is a BUCK label now, so
        # the gate reads BUCK to prove each labeled corpus is actually run by a
        # platform-corpus entry.
        "--buck",
        "$(location :root-buck-file)/BUCK",
        # This target runs inside Buck; a nested `buck2 uquery` would contend
        # with its own daemon. The required GitHub invocation omits this flag
        # and performs live graph ownership validation.
        "--structural-only",
    ],
    resources = [
        "scripts/affected-targets",
        "scripts/run-native-platform-corpus.sh",
        # RUE-1265: NATIVE_CLI_INVOCATIONS is imported from here, so the two gates
        # cannot disagree about which `scripts/rue cli` steps the native lanes
        # run.
        "scripts/validate-test-duplication.py",
    ] + [":gatelib-sources"],
)

# RUE-1258: the staleness rule, exercised without a repository or a data
# branch. This gate fails every pull request while the series is stalled and
# has no bypass, so what "stalled" means — and that an empty dashboard is not
# stalled — is load-bearing rather than incidental.
rue_tool_test(
    name = "performance-stall-validator-tool-tests",
    test = "scripts/test-validate-performance-stall.py",
    resources = ["scripts/validate-performance-stall.py"],
)

# RUE-1261: the homepage Field Report asserts that this project can be checked
# rather than trusted, so a fabricated figure on it is a counterexample, not a
# placeholder. These tests pin the two properties that failed before: a ratio
# carries both of its sides, and a figure that cannot be computed is absent
# rather than defaulted.
rue_tool_test(
    name = "site-status-tool-tests",
    test = "scripts/test-generate-site-status.py",
    resources = ["scripts/generate-site-status.py"],
)

# RUE-1495: the runtime page publishes excerpts of the template ports the
# benchmark actually runs, so the property worth a test is that a declaration
# which has stopped describing its source FAILS rather than rendering something
# else — a wrong excerpt looks exactly like a right one. The last two cases run
# against the real ports in the tree, so the shipped declarations are checked
# here rather than only when the site is built.
rue_tool_test(
    name = "source-excerpt-tool-tests",
    test = "scripts/test-extract-source-excerpts.py",
    resources = ["scripts/extract-source-excerpts.py"],
)

# Exercise the real Gazette executable against small production-shaped sites:
# routing, template data, pagination, feeds, highlighting and minification.
rue_sh_test(
    name = "gazette-production-tests",
    test = "scripts/test-gazette-production.py",
    args = ["$(location //examples:gazette)"],
)

rue_tool_test(
    name = "website-preview-tool-tests",
    test = "scripts/test-serve-website.py",
    resources = ["scripts/serve-website.py"],
    gatelib = False,
)

# RUE-1194: the §11 tooltip needs a commit's subject and its distance from the
# previous measurement, neither of which a run object carries. The ordinal
# follows trunk's first parents, so these tests pin the one property that makes
# subtracting two of them meaningful: a merged topic branch is not a run of
# skipped trunk commits.
rue_tool_test(
    name = "performance-commit-annotation-tool-tests",
    test = "scripts/test-annotate-performance-commits.py",
    resources = ["scripts/annotate-performance-commits.py"],
)

rue_tool_test(
    name = "ci-gate-validator-tool-tests",
    test = "scripts/test-validate-ci-gate.py",
    resources = [
        "scripts/affected-targets",
        "scripts/run-native-platform-corpus.sh",
        "scripts/validate-ci-gate.py",
        "scripts/validate-test-duplication.py",
    ],
    env = {
        "RUE_CI_WORKFLOW": "$(location :required-ci-workflows)/.github/workflows/ci.yml",
        "RUE_TEST_RUNNER_SOURCE": "$(location //crates/rue-test-runner:platform-responsibility-source)/src/lib.rs",
        "RUE_ROOT_BUCK": "$(location :root-buck-file)/BUCK",
    },
)

rue_tool_test(
    name = "valgrind-installer-tool-tests",
    test = "scripts/test-install-valgrind.py",
    resources = ["scripts/install-valgrind"],
    gatelib = False,
)

rue_sh_test(
    name = "cli-shard-weights-validation",
    test = "scripts/generate-cli-shard-weights.py",
    args = [
        "--check",
        "--output",
        "$(location //crates/rue-cli-tests:shard-weights)",
    ],
)

rue_tool_test(
    name = "cli-shard-weight-tool-tests",
    test = "scripts/test-cli-shard-weights.py",
    resources = ["scripts/generate-cli-shard-weights.py"],
)

# JSON twin of the TOML-authored policy input, so the Python gate runs on the
# repository's 3.9 floor without `tomllib` (RUE-1524). The TOML stays the
# authored source of truth next to the CLI cases; this artifact is derived
# every build and carries no independent content.
genrule(
    name = "cli-execution-contracts-json",
    out = "execution_contracts.json",
    cmd = "$(exe //crates/rue-toml2json:rue-toml2json) " +
        "$(location //crates/rue-cli-tests:cases)/cases/execution_contracts.toml > $OUT",
)

# RUE-1530: the packing authority for CLI shard deadlines. The harness's emit
# mode performs the same case discovery the //:cli-tests-shard-* targets
# perform (premerge tier, default all-platform selection) and packs it with
# the same runtime LPT rule, once per platform modeled in shard-weights.json.
# scripts/cli-timeout-policy.py applies its policy arithmetic to these
# reported loads instead of reimplementing the packing; the declared inputs
# (cases, examples, weights, harness) re-derive the report whenever the
# corpus population or its measured costs change.
genrule(
    name = "cli-shard-loads-json",
    out = "shard-loads.json",
    cmd = "env " +
        "RUE_CLI_EMIT_SHARD_LOADS={} ".format(CLI_TEST_SHARD_COUNT) +
        "RUE_CLI_CASE_TIER=premerge " +
        "RUE_CLI_CASES=$(location //crates/rue-cli-tests:cases)/cases " +
        "RUE_EXAMPLES_DIR=$(location //examples:examples) " +
        "RUE_CLI_SHARD_WEIGHTS=$(location //crates/rue-cli-tests:shard-weights) " +
        "$(exe //crates/rue-cli-tests:rue-cli-tests) > $OUT",
)

rue_sh_test(
    name = "cli-timeout-policy-validation",
    test = "scripts/cli-timeout-policy.py",
    args = [
        "--policy",
        "$(location :cli-execution-contracts-json)",
        "--shard-loads",
        "$(location :cli-shard-loads-json)",
        # RUE-1163: a corpus action gets no test-executor timeout, so the
        # `timeout_seconds` spelled here is the only bound on a wedged harness.
        # Declaring this file as an input makes the two sources of truth fail
        # closed when they disagree, instead of a static number silently
        # tightening below the deadline the policy derives.
        "--buck",
        "$(location :root-buck-file)/BUCK",
    ],
)

# RUE-1743/RUE-1764: known_bug metadata is an executable xfail contract. Keep
# its canonical marker spelling and platform vocabulary enforced by the real
# CLI corpus loader, not only by parser helper unit tests, so malformed
# metadata cannot silently absorb a failure in a filtered or cached corpus
# action.
rue_sh_test(
    name = "cli-known-bug-marker-validation",
    test = "scripts/test-cli-known-bug-markers.sh",
    env = {
        "RUE_CLI_HARNESS": "$(exe_target //crates/rue-cli-tests:rue-cli-tests)",
        "RUE_BINARY": "$(exe_target //crates/rue:rue)",
        "RUE_EXAMPLES_DIR": "$(location //examples:examples)",
        "RUE_REPO_DIR": "$(location :cli-test-fixtures)",
        "RUE_STD_DIR": "$(location //std:std)",
    },
)

rue_tool_test(
    name = "cli-timeout-policy-tool-tests",
    test = "scripts/test-cli-timeout-policy.py",
    resources = ["scripts/cli-timeout-policy.py"],
)

rue_sh_test(
    name = "correctness-repetition-script-tests",
    test = "scripts/test-ci-repeat-correctness.sh",
    resources = ["scripts/ci-repeat-correctness"],
)

filegroup(
    name = "timeout-workflow-test-inputs",
    srcs = [
        ".github/workflows/ci.yml",
        ".github/workflows/correctness-repetitions.yml",
        "scripts/ci-repeat-correctness",
    ],
)

rue_tool_test(
    name = "timeout-workflow-contract-tests",
    test = "scripts/test-timeout-workflow-contracts.py",
    env = {
        "RUE_TIMEOUT_WORKFLOW_ROOT": "$(location :timeout-workflow-test-inputs)",
    },
    gatelib = False,
)

# RUE-802: the nightly fuzz workflow files crashes into Linear. The reporting
# logic that decides whether a crash is filed once, filed twice, or lost — crash
# fingerprinting, dedup against open issues, payload construction, and the
# GitHub fallback when LINEAR_API_KEY is missing — cannot be exercised in CI
# against the real API, so it is driven through its injected transport with a
# mock. The workflow file is an input as well, so deleting the reporting step
# fails this test instead of quietly restoring the silence.
filegroup(
    name = "fuzz-report-test-inputs",
    srcs = [".github/workflows/fuzz.yml"],
)

rue_tool_test(
    name = "fuzz-report-tool-tests",
    test = "scripts/test-fuzz-report-failure.py",
    resources = [
        "scripts/fuzz-report-failure.py",
        "scripts/validate-fuzz-workflow.py",
    ],
    env = {
        "RUE_FUZZ_REPORT_ROOT": "$(location :fuzz-report-test-inputs)",
    },
)

# RUE-1507: the health check that notices a scheduled workflow which has never
# succeeded. It runs in required CI, so both of its ways of being wrong are
# expensive — a false red blocks every pull request, and a false green restores
# the silence that let a weekly safeguard fail for its entire existence. The
# run-history API cannot be reached from a test, so the classifier is driven
# through its injected transport with a mock. The real workflow directory is an
# input as well: discovery is by `schedule:` trigger rather than a list, so a
# parser that stops recognizing how the workflows are actually written would
# otherwise report a clean audit of nothing.
filegroup(
    name = "scheduled-workflow-test-inputs",
    # StoreTyping the script's own `*.y*ml` discovery. A narrower glob here would
    # leave a `.yaml` workflow live in CI but invisible to these tests.
    srcs = glob([".github/workflows/*.yml", ".github/workflows/*.yaml"]),
)

rue_tool_test(
    name = "scheduled-workflow-tool-tests",
    test = "scripts/test-check-scheduled-workflows.py",
    resources = ["scripts/check-scheduled-workflows.py"],
    env = {
        "RUE_SCHEDULED_WORKFLOWS_ROOT": "$(location :scheduled-workflow-test-inputs)",
    },
)

# RUE-1119: pin the deterministic, coverage-deciding logic of the affected-
# corpus selection — the out-of-graph force-full matcher in
# scripts/affected-targets and the fail-open gate in scripts/ci-corpus-selected.
# The test uses local stubs for the BTD/Buck contract, so it proves a selective
# decision without requiring a network download or a real Buck graph.
#
# `platform = "native"` on this and the other fake-tool shell suites below
# (RUE-1936): they run in seconds and exercise scripts that developer Macs and
# the macos-15 runner execute with Bash 3.2, so the native lanes run them on
# that interpreter instead of leaving Bash 4 constructs to a Linux-only pass
# (RUE-1506).
filegroup(
    name = "affected-targets-rule-inputs",
    srcs = ["rue_rules.bzl"],
)

rue_sh_test(
    name = "affected-targets-tool-tests",
    test = "scripts/test-affected-targets.sh",
    platform = "native",
    env = {
        "RUE_AFFECTED_RULES": "$(location :affected-targets-rule-inputs)/rue_rules.bzl",
    },
    resources = [
        ":affected-targets-rule-inputs",
        "scripts/affected-targets",
        "scripts/ci-clippy",
        "scripts/ci-corpus-selected",
        "scripts/parse-btd-impacted.py",
        "test.sh",
    ],
)

rue_sh_test(
    name = "runtime-abi-inventory-validation",
    test = "scripts/validate-runtime-abi-inventory.py",
    resources = [":gatelib-sources"],
    args = [
        "--source", "rue-air=$(location //crates/rue-air:rue-air-sources)",
        "--source", "rue-builtins=$(location //crates/rue-builtins:rue-builtins-sources)",
        "--source", "rue-cfg=$(location //crates/rue-cfg:rue-cfg-sources)",
        "--source", "rue-codegen=$(location //crates/rue-codegen:rue-codegen-sources)",
        "--source", "rue-compiler=$(location //crates/rue-compiler:rue-compiler-sources)",
        "--source", "rue-linker=$(location //crates/rue-linker:rue-linker-sources)",
        "--source", "rue-oracle=$(location //crates/rue-oracle:rue-oracle-sources)",
    ],
)

rue_tool_test(
    name = "runtime-abi-inventory-tool-tests",
    test = "scripts/test-runtime-abi-inventory.py",
    resources = ["scripts/validate-runtime-abi-inventory.py"],
)

rue_sh_test(
    name = "type-architecture-inventory-validation",
    test = "scripts/validate-type-architecture.py",
    resources = [":gatelib-sources"],
    args = [
        "--source", "rue-air=$(location //crates/rue-air:rue-air-sources)",
        "--source", "rue-cfg=$(location //crates/rue-cfg:rue-cfg-sources)",
        "--source", "rue-codegen=$(location //crates/rue-codegen:rue-codegen-sources)",
        "--source", "rue-compiler=$(location //crates/rue-compiler:rue-compiler-sources)",
        "--source", "rue-oracle=$(location //crates/rue-oracle:rue-oracle-sources)",
    ],
)

rue_tool_test(
    name = "type-architecture-inventory-tool-tests",
    test = "scripts/test-type-architecture.py",
    resources = ["scripts/validate-type-architecture.py"],
)

rue_sh_test(
    name = "payload-ownership-inventory-validation",
    test = "scripts/validate-payload-ownership.py",
    resources = [":gatelib-sources"],
    args = [
        "--source", "rue-rir=$(location //crates/rue-rir:rue-rir-sources)",
        "--source", "rue-air=$(location //crates/rue-air:rue-air-sources)",
        "--source", "rue-cfg=$(location //crates/rue-cfg:rue-cfg-sources)",
        "--source", "rue-codegen=$(location //crates/rue-codegen:rue-codegen-sources)",
    ],
)

rue_tool_test(
    name = "payload-ownership-inventory-tool-tests",
    test = "scripts/test-payload-ownership.py",
    resources = ["scripts/validate-payload-ownership.py"],
)

rue_sh_test(
    name = "body-analysis-capability-inventory-validation",
    test = "scripts/validate-body-analysis-capabilities.py",
    resources = [":gatelib-sources"],
    args = [
        "--source", "rue-air=$(location //crates/rue-air:rue-air-sources)",
        "--source", "rue-compiler=$(location //crates/rue-compiler:rue-compiler-sources)",
    ],
)

rue_forward_test(
    name = "payload-ownership-compile-fail-tests",
    test = "//crates/rue-rir:rue-rir[doc]",
)

rue_tool_test(
    name = "body-analysis-capability-inventory-tool-tests",
    test = "scripts/test-body-analysis-capabilities.py",
    resources = ["scripts/validate-body-analysis-capabilities.py"],
)

# Maintenance scripts with deletion behavior, plus the ./buck2 wrapper's
# free-space floor. Their fail-closed contracts are pinned by
# scripts/test-cleanup-scripts.sh (RUE-567, RUE-1225, RUE-1934), which runs
# copies against fake tools — no real repo, remote, or Buck output is touched.
filegroup(
    name = "cleanup-script-inputs",
    srcs = [
        "buck2",
        "buck2-bin",
        "scripts/jj-tidy",
        "scripts/rue-storage",
    ],
)

rue_sh_test(
    name = "cleanup-script-tests",
    platform = "native",
    test = "scripts/test-cleanup-scripts.sh",
    env = {
        "RUE_CLEANUP_SCRIPTS_ROOT": "$(location :cleanup-script-inputs)",
    },
)

# The developer wrapper scripts. scripts/test-wrapper-scripts.sh (RUE-537,
# RUE-549, RUE-550, RUE-590, RUE-2298) runs copies of them against fake tools —
# no real build — to pin that resolver failures are surfaced (not swallowed), that
# run/exec resolve relative paths from the caller's cwd, that filtered CLI
# examples stay repository-anchored across per-case cwd changes, and that the
# sanitizer gives examples the bundled standard library. The filegroup
# materializes these at package-relative paths, matching the layout expected
# under RUE_WRAPPER_ROOT.
# Dict form because crates/clippy-gate.sh lives across the crates/BUCK package
# boundary: the root package cannot name it as a plain source, so its exported
# target stands in, keyed by the package-relative path the tests expect.
filegroup(
    name = "wrapper-script-inputs",
    srcs = {
        "crates/clippy-gate.sh": "//crates:clippy-gate",
        "fmt.sh": "fmt.sh",
        "quick-test.sh": "quick-test.sh",
        "scripts/ci-corpus-inventory": "scripts/ci-corpus-inventory",
        "scripts/ci-heavy-suite": "scripts/ci-heavy-suite",
        "scripts/ci-timed": "scripts/ci-timed",
        "scripts/check-cache-probe": "scripts/check-cache-probe",
        "scripts/check-rue-program-digests.sh": "scripts/check-rue-program-digests.sh",
        "scripts/rue": "scripts/rue",
        "scripts/rue-bin": "scripts/rue-bin",
        "scripts/rue-storage": "scripts/rue-storage",
        "scripts/provision-build-cache": "scripts/provision-build-cache",
        "scripts/run-sanitizer.sh": "scripts/run-sanitizer.sh",
        "test.sh": "test.sh",
    },
)

rue_sh_test(
    name = "wrapper-script-tests",
    platform = "native",
    test = "scripts/test-wrapper-scripts.sh",
    env = {
        "RUE_WRAPPER_ROOT": "$(location :wrapper-script-inputs)",
    },
)

# Every corpus harness must reject an explicit name filter that selects no
# cases. Keep this as a real subprocess test for all three binaries so a
# wrapper or harness can’t hide a zero-test pass behind a helper-level check.
rue_sh_test(
    name = "zero-filter-harness-tests",
    test = "scripts/test-zero-filter-harness.sh",
    env = {
        "RUE_BINARY": "$(exe_target //crates/rue:rue)",
        "RUE_SPEC_HARNESS": "$(exe_target //crates/rue-spec:rue-spec)",
        "RUE_SPEC_CASES": "$(location //crates/rue-spec:cases)/cases",
        "RUE_UI_HARNESS": "$(exe_target //crates/rue-ui-tests:rue-ui-tests)",
        "RUE_UI_CASES": "$(location //crates/rue-ui-tests:cases)/cases",
        "RUE_CLI_HARNESS": "$(exe_target //crates/rue-cli-tests:rue-cli-tests)",
        "RUE_CLI_CASES": "$(location //crates/rue-cli-tests:cases)/cases",
        "RUE_EXAMPLES_DIR": "$(location //examples:examples)",
        "RUE_REPO_DIR": "$(location root//:cli-test-fixtures)",
        "RUE_STD_DIR": "$(location //std:std)",
    },
)

# RUE-1118: corpus-action decides whether a corpus suite's result is written to
# the action cache, so its stamp-only-on-success and absolutization contracts
# are pinned independently of any corpus actually running.
filegroup(
    name = "corpus-script-inputs",
    srcs = [
        "scripts/corpus-action",
        "scripts/corpus-timeout.py",
        "scripts/test-corpus-timeout.py",
        "scripts/corpus-stamp-check",
    ],
)

rue_sh_test(
    name = "corpus-action-tests",
    platform = "native",
    test = "scripts/test-corpus-action.sh",
    env = {
        "RUE_CORPUS_SCRIPTS_ROOT": "$(location :corpus-script-inputs)",
    },
)

# RUE-1404: the derive script owns rue_program's declared-boundary check and
# machine-stable re-anchoring, so its set arithmetic is pinned by unit tests
# independently of any fixture building — the fixtures cannot distinguish
# "boundary enforced" from "boundary accidentally never violated".
filegroup(
    name = "rue-program-derive-inputs",
    srcs = ["scripts/rue-program-derive-manifest.py"],
)

rue_sh_test(
    name = "rue-program-derive-manifest-tests",
    test = "scripts/test-rue-program-derive-manifest.py",
    resources = [":rue-program-derive-inputs"],
)

filegroup(
    name = "build-sharing-test-inputs",
    srcs = [
        "buck2",
        "buck2-bin",
        "scripts/ci-heavy-suite",
        "scripts/provision-build-cache",
        "test.sh",
    ],
)

rue_sh_test(
    name = "build-sharing-tests",
    platform = "native",
    test = "scripts/test-build-sharing.sh",
    env = {
        "RUE_BUILD_SHARING_ROOT": "$(location :build-sharing-test-inputs)",
    },
)

# Every Rue source in this package, as an input of the parser's lossless
# round-trip test (//crates/rue-parser:syntax-round-trip-test, RUE-2676). A
# glob in another package cannot descend into this one.
filegroup(
    name = "syntax-round-trip-sources",
    srcs = glob(["cli-test-fixtures/**/*.rue", "reproducibility/**/*.rue"]),
    visibility = ["//crates/rue-parser:"],
)
