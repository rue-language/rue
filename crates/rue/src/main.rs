use std::env;
use std::fmt::Write as _;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;
#[cfg(test)]
use std::{fs, sync::Arc};

use ahash::AHashMap;
use tracing::Level;
use tracing_subscriber::fmt::format::FmtSpan;
use tracing_subscriber::{EnvFilter, Layer as _, fmt};

#[cfg(rue_benchmark_allocations)]
mod allocation;
mod compile;
#[cfg(not(rue_benchmark_allocations))]
mod compiler_allocator;
mod daemon_cli;
mod daemon_client;
mod daemon_service;
mod emit;
mod output;
mod platform_signing;
mod test_mode;
mod timing;
mod watch;

use emit::EmitStage;
#[cfg(test)]
use emit::{EmitFrontendRoute, build_emit_frontend, emit_frontend_route, emit_requires_semantic};
use rue_compiler::unstable::{
    ColorChoice, JsonDiagnostic, MultiFileFormatter, MultiFileJsonFormatter, SourceInfo,
};
#[cfg(test)]
use rue_compiler::unstable::{Span, update_for_presentation};
use rue_driver::{
    FilesystemCompilerHost, HostOpenRequest, HostPathContext, SourceLoadError,
    ToolchainIntegrityError, WatchInput, with_import_migration_helps,
};

use rue_compiler::{
    CompileErrors, CompileOptions, CompileWarning, CompilerSessionConfig, FileId, LinkerMode,
    MAX_QUERY_WORKERS, OptLevel, PreviewFeature, PreviewFeatures,
};
#[cfg(test)]
use rue_compiler::{CompilerSession, SourceMetadata, SourceSnapshot};
use rue_error::{
    CompileError, DiagnosticWrapper, ErrorCode, ErrorCodeExplanation, error_code_explanation,
};
use rue_perf_schema::{
    ArtifactHitEvidence, BenchmarkReport, BuildBoundary, CompilerBoundaryEvidence,
    CompilerBuildProfile, CompilerConfigurationEvidence, CompilerCriticalPathEvidence,
    CompilerInputClass, CompilerInputEvidence, CompilerPipeline, CompilerStage, EmbeddedAssetClass,
    EmbeddedAssetEvidence, EmittedOutput, LinkPolicy, OptimizationLevel, OutputKind, WorkerSetting,
    WorkloadShape,
};
use rue_target::Target;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum LogLevel {
    /// No logging output (default).
    #[default]
    Off,
    /// Only errors.
    Error,
    /// Errors and warnings.
    Warn,
    /// Errors, warnings, and info.
    Info,
    /// Errors, warnings, info, and debug.
    Debug,
    /// All logging including trace.
    Trace,
}

/// Error returned when parsing a log level fails.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ParseLogLevelError(String);

impl std::fmt::Display for ParseLogLevelError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "unknown log level '{}'", self.0)
    }
}

impl std::error::Error for ParseLogLevelError {}

impl std::str::FromStr for LogLevel {
    type Err = ParseLogLevelError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "off" => Ok(LogLevel::Off),
            "error" => Ok(LogLevel::Error),
            "warn" => Ok(LogLevel::Warn),
            "info" => Ok(LogLevel::Info),
            "debug" => Ok(LogLevel::Debug),
            "trace" => Ok(LogLevel::Trace),
            _ => Err(ParseLogLevelError(s.to_string())),
        }
    }
}

impl LogLevel {
    fn all_names() -> &'static str {
        "off, error, warn, info, debug, trace"
    }

    /// Convert to tracing Level, returns None for Off.
    fn to_tracing_level(self) -> Option<Level> {
        match self {
            LogLevel::Off => None,
            LogLevel::Error => Some(Level::ERROR),
            LogLevel::Warn => Some(Level::WARN),
            LogLevel::Info => Some(Level::INFO),
            LogLevel::Debug => Some(Level::DEBUG),
            LogLevel::Trace => Some(Level::TRACE),
        }
    }
}

/// Log format for tracing output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum LogFormat {
    /// Human-readable text format (default).
    #[default]
    Text,
    /// Machine-readable JSON format.
    Json,
}

/// Error returned when parsing a log format fails.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ParseLogFormatError(String);

impl std::fmt::Display for ParseLogFormatError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "unknown log format '{}'", self.0)
    }
}

impl std::error::Error for ParseLogFormatError {}

impl std::str::FromStr for LogFormat {
    type Err = ParseLogFormatError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "text" => Ok(LogFormat::Text),
            "json" => Ok(LogFormat::Json),
            _ => Err(ParseLogFormatError(s.to_string())),
        }
    }
}

impl LogFormat {
    fn all_names() -> &'static str {
        "text, json"
    }
}

/// Format for compiler diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum ErrorFormat {
    /// Human-readable diagnostics with source snippets.
    #[default]
    Text,
    /// Machine-readable JSON diagnostics.
    Json,
}

/// Error returned when parsing a diagnostic format fails.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ParseErrorFormatError(String);

impl std::fmt::Display for ParseErrorFormatError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "unknown error format '{}'", self.0)
    }
}

impl std::error::Error for ParseErrorFormatError {}

impl std::str::FromStr for ErrorFormat {
    type Err = ParseErrorFormatError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "text" => Ok(ErrorFormat::Text),
            "json" => Ok(ErrorFormat::Json),
            _ => Err(ParseErrorFormatError(s.to_string())),
        }
    }
}

impl ErrorFormat {
    fn all_names() -> &'static str {
        "text, json"
    }
}

struct Options {
    /// The single root source file named positionally on the command line. The
    /// compiler builds exactly one root module; every other file is reached
    /// through its `@import` graph. The legacy flat-mode surface, where extra
    /// positional paths seeded a shared namespace, was removed (ADR-0046 /
    /// RUE-767) — the driver now refuses additional positional sources.
    source_path: String,
    /// Optional build-system-facing manifest of source files the compiler may
    /// read while resolving the root module's import graph.
    source_manifest_path: Option<String>,
    /// Opt-in closed module graph supplied by a build system.
    module_manifest_path: Option<String>,
    /// Independently supplied trusted standard-library root for manifest mode.
    manifest_std_root: Option<String>,
    /// Optional build-system-facing list of files a target declared, used to
    /// report test files nothing imports (ADR-0083 §1). Declaring a candidate
    /// grants no read of it as a source: candidates never join the module
    /// closure, and `--source-manifest` remains the sole source read policy.
    test_candidates_path: Option<String>,
    output_path: String,
    emit_stages: Vec<EmitStage>,
    target: Target,
    linker: LinkerMode,
    opt_level: OptLevel,
    preview_features: PreviewFeatures,
    /// Static archives (`.a`) supplied with `--link-archive`, resolved for
    /// undefined `extern "C"` symbols at link time (ADR-0064 C FFI).
    link_archives: Vec<std::path::PathBuf>,
    log_level: LogLevel,
    log_format: LogFormat,
    error_format: ErrorFormat,
    time_passes: bool,
    benchmark_json: bool,
    /// Optional explicit performance sidecar. It never changes the ordinary
    /// diagnostic or program output streams.
    daemon_performance_json: Option<String>,
    watch: bool,
    /// Number of parallel jobs (0 = auto-detect, use all cores).
    jobs: usize,
    /// The lossless syntax structure every parse builds (measurement only).
    lossless_syntax: rue_compiler::unstable::LosslessSyntaxMode,
    /// Which subcommand the command line selected (ADR-0083 §2). Test mode is
    /// the driver's first subcommand, so it is a mode rather than another
    /// boolean beside `watch`: the modes are mutually exclusive by
    /// construction, which is what `validate_mode_combinations` then only has
    /// to state for the flags.
    mode: DriverMode,
    /// The test-mode flags. Parsed in every mode so an unsupported combination
    /// is reported as such rather than as an unknown option, and rejected
    /// outside test mode by `validate_mode_combinations`.
    test: test_mode::TestOptions,
    /// Whether a test-only flag appeared at all, which is what lets compile
    /// mode reject one by name instead of ignoring it.
    test_flags_given: Vec<&'static str>,
    /// Whether `-o`/`--output` named the output explicitly. Compile mode warns
    /// when `--emit` ignores it; test mode refuses it outright.
    explicit_output: bool,
    /// Whether to compile through the local compiler service (ADR-0085 §2).
    daemon: daemon_client::DaemonMode,
    /// `--daemon-scope`: the service scope directory as written; the default
    /// is the root source's parent directory.
    daemon_scope: Option<String>,
    /// `--daemon-isolation`: the service isolation name.
    daemon_isolation: Option<String>,
}

/// Version string for the rue compiler (single-sourced from rue-error so the
/// `--version` banner and ICE reports can never drift apart).
const VERSION: &str = rue_compiler::VERSION;

/// Highest explicit `-j`/`--jobs` value accepted by the CLI.
///
/// `0` still means auto-detect. A fixed generous ceiling catches accidental
/// values like `-j 100000` before the compiler schedules an impractical number
/// of workers, while still leaving ample room above current CI and
/// workstation core counts.
const MAX_EXPLICIT_JOBS: usize = MAX_QUERY_WORKERS;

fn print_version() {
    println!("rue {}", VERSION);
}

/// Render the usage/help text. Kept as a builder so the caller picks the
/// stream: an explicit `--help` request writes to stdout (normal CLI
/// convention, like `--version`), while usage attached to an argument error
/// writes to stderr (RUE-518).
fn usage_text() -> String {
    format!(
        "\
Usage: rue [options] <root.rue> [output]
       rue [options] <root.rue> -o <output>
       rue test [options] <root.rue>
       rue explain <E####>
       rue daemon <start|status|stop> [--scope <dir>] [--isolation <name>]

The compiler takes exactly one root source file and discovers every other
file through its @import graph; pass build-system inputs with --source-manifest.
An ordinary internal-linker build, `rue test`, or `--emit air` can run through
the local compiler service with --daemon=auto or --daemon=required
(ADR-0085); the default is off.

Commands:
  explain <E####>      Show the compiler-owned explanation for an error code
  test <root.rue>      Build the root's test image and run its tests
  daemon <command>     Control the local compiler service (ADR-0085): `start`
                       uses or launches the service for a scope, `status`
                       reports it, `stop` ends it; neither `status` nor `stop`
                       starts one. The scope is a directory (--scope, default
                       the current directory) plus an optional --isolation name;
                       it groups processes and never changes what a program
                       imports. --idle-timeout-ms bounds a started service's
                       idle life; `status --json` reports one JSON object.

`rue test` options (see docs/process/test-events.md for the event schema):
  --list               List the inventory; no codegen, no linking, no execution
  --filter <pattern>   Run only tests whose stable id contains <pattern>
                       Can be repeated; repeated filters union
  --exact              Match --filter values against complete stable ids
  --format <fmt>       Report as human text or as the NDJSON event stream
                       Formats: human, json (default: human)
  --timeout-ms <N>     Per-test wall-clock budget (default: {default_timeout})
  --shard <K/N>        Run shard K of N, partitioned by stable-id hash
  --seed <N>           Seed the run-order shuffle (default: fresh and reported)
  --test-candidates <path>
                       Report declared test files nothing imports
  Test mode reuses --target, -O<n>, --preview, --jobs, --source-manifest,
  --link-archive, --error-format, --watch, and the logging options. There
  --jobs bounds concurrent test processes only; compilation uses auto-detected
  parallelism. It cannot be combined with --emit, --benchmark-json,
  --time-passes, or -o; --watch additionally excludes --list.
  With --watch, one test cycle runs per accepted source revision on one
  retained compiler, so a cycle pays for what the edit changed rather than for
  a whole recompile. Each cycle publishes its own run_started/run_finished
  pair; an edit landing mid-run kills the tests and ends the cycle with
  run_canceled. The exit status is produced only on SIGINT/SIGTERM and is the
  last COMPLETED cycle's: 0 all passed, 1 otherwise, 2 if none completed.
  Exit codes: 0 all passed, 1 failures, 2 compilation or runner error,
  3 empty selection.
  A root module actually named `test` is spelled `./test`.

Options:
  -o, --output <path>  Set output path
  --source-manifest <path>
                       Restrict source imports to a line-oriented manifest
  --test-candidates <path>
                       Declare the files a build target owns, one project-root-
                       relative path per line, so test files nothing imports can
                       be reported (ADR-0083); never a source read policy
  --link-archive <path>
                       Link a static archive (.a) resolving extern \"C\" symbols
                       (ADR-0064 C FFI); can be repeated
  --target <target>    Set compilation target (default: host)
                       Valid targets: {targets}
  --linker <linker>    Set linker to use (default: auto)
                       Use 'auto' to select from reached runtime helpers,
                       'internal' for the built-in linker, or a command
                       like 'clang', 'gcc', or 'ld' for system linker
                       Hosted runtime helpers use the native C driver under
                       'auto'; foreign targets need an explicit driver
                       A system linker keeps function symbols for native
                       profilers (see docs/process/profiling.md)
  -O<level>            Set optimization level (default: -O0)
                       Levels: {opt_levels}
  -j, --jobs <N>       Set number of parallel jobs (default: 0 = auto; max: {MAX_EXPLICIT_JOBS})
                       Use -j1 for single-threaded compilation
  --lossless-syntax <mode>
                       Unstable measurement switch (ADR-0099 prototype): build
                       a lossless syntax structure beside every parse
                       Modes: off (default), side-table, tree,
                       side-table-compact, tree-compact, trivia-only
  --emit <stage>       Emit intermediate representation and exit
                       Can be specified multiple times for multiple outputs
                       Stages: {emit_stages}
  --module-manifest <path>
                       Load an explicit build-system module manifest
  --manifest-std-root <path>
                       Trusted standard-library root for manifest mode
  --preview <feature>  Enable a preview feature (can be repeated)
                       Features: {preview_features}
  --log-level <level>  Set logging level (default: off)
                       Levels: {log_levels}
                       Can also use RUST_LOG environment variable
  --log-format <fmt>   Set logging format (default: text)
                       Formats: {log_formats}
  --error-format <fmt> Set diagnostic format (default: text)
                       Formats: {error_formats}
                       'json' writes one JSON array of diagnostic objects per
                       stderr line, compiler panics (ICEs) included
                       (schema: docs/process/diagnostics.md)
  --time-passes        Show timing for each compilation pass
  --benchmark-json     Output timing as JSON (for benchmarking)
  --daemon-performance-json <path>
                       Write one daemon performance invocation sidecar
  --daemon <mode>      off (default): compile in this process; auto: use or
                       start the compiler service for supported requests and
                       compile directly otherwise; required: the service must
                       run it. Supported: ordinary internal-linker builds,
                       rue test, rue test --list, --watch, and any --emit
                       stage or combination. --linker, --module-manifest,
                       --time-passes, --benchmark-json, and compiler tracing
                       (--log-level or RUST_LOG) run directly under auto and
                       are refused under required (table: docs/development.md).
  --daemon-scope <dir> The service scope directory (default: the root source's
                       directory); --daemon-isolation <name> selects a
                       separate service within it. Both match `rue daemon`.
  --watch              Recompile when the accepted source closure changes
                       With `rue test`, re-run the tests instead
  --version            Show version information
  --help               Show this help message",
        targets = Target::all_names(),
        opt_levels = OptLevel::all_names(),
        emit_stages = EmitStage::all_names(),
        preview_features = PreviewFeature::all_names(),
        log_levels = LogLevel::all_names(),
        log_formats = LogFormat::all_names(),
        error_formats = ErrorFormat::all_names(),
        default_timeout = test_mode::DEFAULT_TIMEOUT_MS,
    )
}

// CAUTION: `rue_test_runner::ice_message` treats the substring
// "internal compiler error" anywhere on the compiler's stderr as proof the
// compiler crashed, and usage text goes to stderr on an argument error. Never
// spell that phrase out in this help text — an ordinary `rue --bogus-flag`
// would then be reported as an ICE and fail every case that pins it.
//
/// Write usage to stderr, for the argument-error paths.
fn print_usage() {
    eprintln!("{}", usage_text());
}

/// Write help to stdout, for an explicit successful `--help` request (RUE-518).
fn print_help() {
    println!("{}", usage_text());
}

/// Result of parsing command-line arguments.
enum ParseResult {
    /// Successfully parsed options (boxed: Options dwarfs the other variants).
    Options(Box<Options>),
    /// Show compiler-owned information without entering the compile path.
    Explain(ErrorCode),
    /// Control the local compiler service (ADR-0085); never compiles.
    Daemon(daemon_cli::DaemonInvocation),
    /// Parsing failed with an error.
    Error,
    /// User requested help or version (already printed, should exit 0).
    Exit,
}

fn parse_jobs_value(jobs_str: &str) -> Option<usize> {
    let jobs = match jobs_str.parse::<usize>() {
        Ok(jobs) => jobs,
        Err(_) => {
            eprintln!("Error: --jobs value must be a non-negative integer");
            return None;
        }
    };

    if jobs > MAX_EXPLICIT_JOBS {
        eprintln!(
            "Error: --jobs value {jobs} is too large; maximum explicit value is {MAX_EXPLICIT_JOBS} (use 0 for auto-detect)"
        );
        return None;
    }

    Some(jobs)
}

/// The sole accepted positional source: the root module. Returns `None` when
/// the caller passed additional positional source files — the removed flat-mode
/// input surface (ADR-0046 / RUE-767) — so the caller can emit the migration
/// diagnostic. `positional` is never empty at the call sites (checked earlier).
fn single_root_source(positional: &[String]) -> Option<String> {
    match positional {
        [root] => Some(root.clone()),
        _ => None,
    }
}

/// The migration diagnostic for the removed flat-mode positional input surface.
/// The compiler builds exactly one root module and reaches every other file
/// through its `@import` graph; a build system that needs to bound the readable
/// file set passes `--source-manifest` (ADR-0046 / RUE-767). Names the first
/// offending extra argument and points at the single-root invocation. Kept pure
/// (returns the text) so its exact wording can be pinned by a unit test.
fn extra_positional_sources_diagnostic(root: &str, extra: &str) -> String {
    format!(
        "Error: unexpected extra source file '{extra}': the compiler builds one root module and its @import graph\n\
         Compile the root source only; reach helper modules with @import, or list build inputs with --source-manifest:\n\
         \x20      rue {root} -o <output>"
    )
}

/// Emit the removed-flat-mode migration diagnostic for `positional`, whose first
/// element is the root source and whose second is the first offending extra.
fn refuse_extra_positional_sources(positional: &[String]) {
    eprintln!(
        "{}",
        extra_positional_sources_diagnostic(&positional[0], &positional[1])
    );
}

/// Options that consume the argument after them.
///
/// Anything scanning the command line without `parse_args_from`'s own state —
/// the subcommand scan below, argument classification, a shell completion — has
/// to skip a value-taking option's value, or `rue --preview x prog.rue` reads
/// `x` as a word of its own. This is that inventory, kept beside the arms that
/// consume those values; a unit test holds it, the parser, and the help text in
/// agreement.
const VALUE_TAKING_OPTIONS: &[&str] = &[
    "--emit",
    "--target",
    "--linker",
    "--preview",
    "--log-level",
    "--log-format",
    "--error-format",
    "--jobs",
    "-j",
    "--lossless-syntax",
    "-o",
    "--output",
    "--source-manifest",
    "--module-manifest",
    "--manifest-std-root",
    "--daemon",
    "--daemon-scope",
    "--daemon-isolation",
    "--daemon-performance-json",
    "--link-archive",
    "--test-candidates",
    "--filter",
    "--format",
    "--timeout-ms",
    "--shard",
    "--seed",
];

/// The driver's subcommand, decided before anything else is parsed.
///
/// ADR-0083 §2's dispatch rule: the driver enters test mode when the first
/// argument that is neither a flag nor a flag's value is exactly `test`. The
/// scan has to be value-aware because eleven existing options take a following
/// value — without that, `rue -o test prog.rue` would stop meaning "output
/// named `test`", silently turning an ordinary build into a test run. A root
/// module literally named `test` is spelled `./test`, which is the same
/// disambiguation every subcommand-bearing CLI uses.
///
/// Returns the index of the `test` token so the caller can drop it before the
/// ordinary parse, which then needs no knowledge of subcommands at all.
fn test_subcommand_index(args: &[&str]) -> Option<usize> {
    let mut index = 0;
    while index < args.len() {
        let arg = args[index];
        if VALUE_TAKING_OPTIONS.contains(&arg) {
            // Skip the option AND its value. A missing value is a parse error
            // the ordinary loop reports; here it simply ends the scan.
            index += 2;
            continue;
        }
        if arg.starts_with('-') {
            index += 1;
            continue;
        }
        return (arg == "test").then_some(index);
    }
    None
}

/// Which driver mode the command line selected.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
enum DriverMode {
    /// Compile a root module to an executable (or an `--emit` artifact).
    #[default]
    Compile,
    /// `rue test`: build the test image and run its tests (ADR-0083 §2).
    Test,
}

/// The exit status a driver failure reports when it stops the run before it
/// began.
///
/// `rue test` gives every "the run did not happen" reason one status — a bad
/// flag combination, an unreadable root or candidate inventory, a program that
/// will not compile — so an agent branching on the exit code never has to also
/// parse stderr to tell them apart (ADR-0083 §2). Compile mode's own failure
/// status is `1` and stays that way. Every such site maps through here rather
/// than repeating the match, so the two modes cannot drift apart one site at a
/// time.
pub(crate) fn driver_failure_exit_code(mode: &DriverMode) -> i32 {
    match mode {
        DriverMode::Test => test_mode::TestExitCode::RunnerError.code(),
        DriverMode::Compile => 1,
    }
}

/// Parse arguments from a slice of strings (for testing).
fn parse_args_from(args: &[&str]) -> ParseResult {
    if args.is_empty() {
        print_usage();
        return ParseResult::Error;
    }

    if args[0] == "explain" {
        let [_, code_text] = args else {
            eprintln!("Error: `rue explain` requires exactly one error code");
            eprintln!("Usage: rue explain <E####>");
            return ParseResult::Error;
        };
        let code = match code_text.parse::<ErrorCode>() {
            Ok(code) => code,
            Err(error) => {
                eprintln!("Error: {error}");
                return ParseResult::Error;
            }
        };
        if error_code_explanation(code).is_none() {
            eprintln!("Error: no detailed explanation is available yet for {code}");
            return ParseResult::Error;
        }
        return ParseResult::Explain(code);
    }

    if args[0] == "daemon" {
        return match daemon_cli::parse_daemon_args(&args[1..]) {
            Ok(invocation) => ParseResult::Daemon(invocation),
            Err(message) => {
                eprintln!("Error: {message}");
                ParseResult::Error
            }
        };
    }

    // Decide the subcommand first and drop its token, so the option loop below
    // parses one flat command line in either mode (ADR-0083 §2).
    let without_subcommand: Vec<&str>;
    let (mode, args) = match test_subcommand_index(args) {
        Some(index) => {
            without_subcommand = args
                .iter()
                .enumerate()
                .filter_map(|(position, arg)| (position != index).then_some(*arg))
                .collect();
            (DriverMode::Test, without_subcommand.as_slice())
        }
        None => (DriverMode::Compile, args),
    };

    let mut emit_stages = Vec::new();
    let mut target: Option<Target> = None;
    let mut linker: Option<LinkerMode> = None;
    let mut opt_level: Option<OptLevel> = None;
    let mut preview_features = PreviewFeatures::new();
    let mut log_level: Option<LogLevel> = None;
    let mut log_format: Option<LogFormat> = None;
    let mut error_format: Option<ErrorFormat> = None;
    let mut time_passes = false;
    let mut benchmark_json = false;
    let mut daemon_performance_json: Option<String> = None;
    let mut watch = false;
    let mut jobs: Option<usize> = None;
    let mut lossless_syntax = rue_compiler::unstable::LosslessSyntaxMode::Off;
    let mut lossless_syntax_given = false;
    let mut source_manifest_path: Option<String> = None;
    let mut module_manifest_path: Option<String> = None;
    let mut manifest_std_root: Option<String> = None;
    let mut test_candidates_path: Option<String> = None;
    let mut output_path: Option<String> = None;
    let mut link_archives: Vec<std::path::PathBuf> = Vec::new();
    let mut test = test_mode::TestOptions::default();
    let mut test_flags_given: Vec<&'static str> = Vec::new();
    let mut daemon: Option<daemon_client::DaemonMode> = None;
    let mut daemon_scope: Option<String> = None;
    let mut daemon_isolation: Option<String> = None;
    let mut positional = Vec::new();
    let mut args_iter = args.iter().peekable();

    while let Some(arg) = args_iter.next() {
        match *arg {
            "--emit" => {
                let Some(stage_str) = args_iter.next() else {
                    eprintln!("Error: --emit requires a value");
                    eprintln!("Valid stages: {}", EmitStage::all_names());
                    return ParseResult::Error;
                };
                match stage_str.parse::<EmitStage>() {
                    Ok(stage) => emit_stages.push(stage),
                    Err(e) => {
                        eprintln!("Error: {}", e);
                        eprintln!("Valid stages: {}", EmitStage::all_names());
                        return ParseResult::Error;
                    }
                }
            }
            "--target" => {
                let Some(target_str) = args_iter.next() else {
                    eprintln!("Error: --target requires a value");
                    eprintln!("Valid targets: {}", Target::all_names());
                    return ParseResult::Error;
                };
                match target_str.parse::<Target>() {
                    Ok(t) => target = Some(t),
                    Err(e) => {
                        eprintln!("Error: {}", e);
                        return ParseResult::Error;
                    }
                }
            }
            "--linker" => {
                let Some(linker_str) = args_iter.next() else {
                    eprintln!("Error: --linker requires a value");
                    eprintln!("Use 'auto', 'internal', or a system linker command like 'clang'");
                    return ParseResult::Error;
                };
                linker = Some(match &**linker_str {
                    "auto" => LinkerMode::Auto,
                    "internal" => LinkerMode::Internal,
                    _ => LinkerMode::System(linker_str.to_string()),
                });
            }
            "--preview" => {
                let Some(feature_str) = args_iter.next() else {
                    eprintln!("Error: --preview requires a feature name");
                    eprintln!("Available features: {}", PreviewFeature::all_names());
                    return ParseResult::Error;
                };
                match feature_str.parse::<PreviewFeature>() {
                    Ok(feature) => {
                        preview_features.insert(feature);
                    }
                    Err(e) => {
                        eprintln!("Error: {}", e);
                        eprintln!("Available features: {}", PreviewFeature::all_names());
                        return ParseResult::Error;
                    }
                }
            }
            "--log-level" => {
                let Some(level_str) = args_iter.next() else {
                    eprintln!("Error: --log-level requires a value");
                    eprintln!("Valid levels: {}", LogLevel::all_names());
                    return ParseResult::Error;
                };
                match level_str.parse::<LogLevel>() {
                    Ok(level) => log_level = Some(level),
                    Err(e) => {
                        eprintln!("Error: {}", e);
                        eprintln!("Valid levels: {}", LogLevel::all_names());
                        return ParseResult::Error;
                    }
                }
            }
            "--log-format" => {
                let Some(format_str) = args_iter.next() else {
                    eprintln!("Error: --log-format requires a value");
                    eprintln!("Valid formats: {}", LogFormat::all_names());
                    return ParseResult::Error;
                };
                match format_str.parse::<LogFormat>() {
                    Ok(format) => log_format = Some(format),
                    Err(e) => {
                        eprintln!("Error: {}", e);
                        eprintln!("Valid formats: {}", LogFormat::all_names());
                        return ParseResult::Error;
                    }
                }
            }
            "--error-format" => {
                let Some(format_str) = args_iter.next() else {
                    eprintln!("Error: --error-format requires a value");
                    eprintln!("Valid formats: {}", ErrorFormat::all_names());
                    return ParseResult::Error;
                };
                match format_str.parse::<ErrorFormat>() {
                    Ok(format) => error_format = Some(format),
                    Err(e) => {
                        eprintln!("Error: {}", e);
                        eprintln!("Valid formats: {}", ErrorFormat::all_names());
                        return ParseResult::Error;
                    }
                }
            }
            "--jobs" | "-j" => {
                let Some(jobs_str) = args_iter.next() else {
                    eprintln!("Error: --jobs requires a value");
                    return ParseResult::Error;
                };
                let Some(parsed_jobs) = parse_jobs_value(jobs_str) else {
                    return ParseResult::Error;
                };
                jobs = Some(parsed_jobs);
            }
            "--lossless-syntax" => {
                let Some(value) = args_iter.next() else {
                    eprintln!("Error: --lossless-syntax requires a value");
                    return ParseResult::Error;
                };
                let Ok(mode) = value.parse() else {
                    let modes =
                        rue_compiler::unstable::LosslessSyntaxMode::ALL.map(|mode| mode.name());
                    eprintln!(
                        "Error: unknown --lossless-syntax value '{value}'; expected one of: {}",
                        modes.join(", ")
                    );
                    return ParseResult::Error;
                };
                lossless_syntax = mode;
                lossless_syntax_given = true;
            }
            "-o" | "--output" => {
                let Some(out_str) = args_iter.next() else {
                    eprintln!("Error: -o requires an output path");
                    return ParseResult::Error;
                };
                output_path = Some(out_str.to_string());
            }
            "--source-manifest" => {
                let Some(path) = args_iter.next() else {
                    eprintln!("Error: --source-manifest requires a path");
                    return ParseResult::Error;
                };
                source_manifest_path = Some(path.to_string());
            }
            "--module-manifest" => {
                let Some(path) = args_iter.next() else {
                    eprintln!("Error: --module-manifest requires a path");
                    return ParseResult::Error;
                };
                if module_manifest_path.replace(path.to_string()).is_some() {
                    eprintln!("Error: --module-manifest may be given at most once");
                    return ParseResult::Error;
                }
            }
            "--manifest-std-root" => {
                let Some(path) = args_iter.next() else {
                    eprintln!("Error: --manifest-std-root requires a path");
                    return ParseResult::Error;
                };
                if manifest_std_root.replace(path.to_string()).is_some() {
                    eprintln!("Error: --manifest-std-root may be given at most once");
                    return ParseResult::Error;
                }
            }
            "--test-candidates" => {
                let Some(path) = args_iter.next() else {
                    eprintln!("Error: --test-candidates requires a path");
                    return ParseResult::Error;
                };
                // Unlike the repeatable flags, a second list is refused rather
                // than silently winning: two declared candidate sets describe
                // two different build targets, and quietly reporting against
                // one of them would be worse than saying so.
                if test_candidates_path.is_some() {
                    eprintln!("Error: --test-candidates may be given at most once");
                    return ParseResult::Error;
                }
                test_candidates_path = Some(path.to_string());
            }
            "--link-archive" => {
                let Some(path) = args_iter.next() else {
                    eprintln!("Error: --link-archive requires a path");
                    return ParseResult::Error;
                };
                link_archives.push(std::path::PathBuf::from(path));
            }
            "--list" => {
                test.list = true;
                test_flags_given.push("--list");
            }
            "--filter" => {
                let Some(pattern) = args_iter.next() else {
                    eprintln!("Error: --filter requires a pattern");
                    return ParseResult::Error;
                };
                // Repeatable and unioned: narrowing a run to two unrelated
                // areas is the ordinary case, and a second --filter replacing
                // the first would make that impossible to spell.
                test.filters.push((*pattern).to_string());
                test_flags_given.push("--filter");
            }
            "--exact" => {
                test.exact = true;
                test_flags_given.push("--exact");
            }
            "--format" => {
                let Some(format_str) = args_iter.next() else {
                    eprintln!("Error: --format requires a value");
                    eprintln!("Valid formats: human, json");
                    return ParseResult::Error;
                };
                match format_str.parse::<test_mode::OutputFormat>() {
                    Ok(format) => test.format = format,
                    Err(error) => {
                        eprintln!("Error: {error}");
                        return ParseResult::Error;
                    }
                }
                test_flags_given.push("--format");
            }
            "--timeout-ms" => {
                let Some(value) = args_iter.next() else {
                    eprintln!("Error: --timeout-ms requires a value");
                    return ParseResult::Error;
                };
                match value.parse::<u64>() {
                    Ok(0) => {
                        eprintln!("Error: --timeout-ms must be at least 1");
                        return ParseResult::Error;
                    }
                    Ok(millis) => test.timeout_ms = millis,
                    Err(_) => {
                        eprintln!("Error: --timeout-ms value must be a positive integer");
                        return ParseResult::Error;
                    }
                }
                test_flags_given.push("--timeout-ms");
            }
            "--shard" => {
                let Some(value) = args_iter.next() else {
                    eprintln!("Error: --shard requires a K/N value");
                    return ParseResult::Error;
                };
                match test_mode::selection::Shard::parse(value) {
                    Ok(shard) => test.shard = Some(shard),
                    Err(error) => {
                        eprintln!("Error: {error}");
                        return ParseResult::Error;
                    }
                }
                test_flags_given.push("--shard");
            }
            "--seed" => {
                let Some(value) = args_iter.next() else {
                    eprintln!("Error: --seed requires a value");
                    return ParseResult::Error;
                };
                match value.parse::<u64>() {
                    Ok(seed) => test.seed = Some(seed),
                    Err(_) => {
                        eprintln!("Error: --seed value must be an unsigned 64-bit integer");
                        return ParseResult::Error;
                    }
                }
                test_flags_given.push("--seed");
            }
            "--time-passes" => {
                time_passes = true;
            }
            "--benchmark-json" => {
                benchmark_json = true;
            }
            "--daemon-performance-json" => {
                let Some(path) = args_iter.next() else {
                    eprintln!("Error: --daemon-performance-json requires a path");
                    return ParseResult::Error;
                };
                if daemon_performance_json.replace(path.to_string()).is_some() {
                    eprintln!("Error: --daemon-performance-json may be given at most once");
                    return ParseResult::Error;
                }
            }
            "--watch" => {
                watch = true;
            }
            "--daemon" => {
                let Some(mode_str) = args_iter.next() else {
                    eprintln!("Error: --daemon requires a value");
                    eprintln!("Valid modes: {}", daemon_client::DaemonMode::all_names());
                    return ParseResult::Error;
                };
                match mode_str.parse::<daemon_client::DaemonMode>() {
                    Ok(mode) => daemon = Some(mode),
                    Err(error) => {
                        eprintln!("Error: {error}");
                        return ParseResult::Error;
                    }
                }
            }
            "--daemon-scope" => {
                let Some(dir) = args_iter.next() else {
                    eprintln!("Error: --daemon-scope requires a directory");
                    return ParseResult::Error;
                };
                daemon_scope = Some((*dir).to_owned());
            }
            "--daemon-isolation" => {
                let Some(name) = args_iter.next() else {
                    eprintln!("Error: --daemon-isolation requires a name");
                    return ParseResult::Error;
                };
                daemon_isolation = Some((*name).to_owned());
            }
            _ if arg.starts_with("--daemon=") => {
                match arg["--daemon=".len()..].parse::<daemon_client::DaemonMode>() {
                    Ok(mode) => daemon = Some(mode),
                    Err(error) => {
                        eprintln!("Error: {error}");
                        return ParseResult::Error;
                    }
                }
            }
            "--help" | "-h" => {
                // Explicit help request: success, so write to stdout (RUE-518).
                print_help();
                return ParseResult::Exit;
            }
            "--version" | "-V" => {
                print_version();
                return ParseResult::Exit;
            }
            _ if arg.starts_with("-O") => {
                // Parse -O0, -O1, -O2, -O3
                let level_str = &arg[2..];
                match level_str.parse::<OptLevel>() {
                    Ok(level) => opt_level = Some(level),
                    Err(e) => {
                        eprintln!("Error: {}", e);
                        eprintln!("Valid levels: {}", OptLevel::all_names());
                        return ParseResult::Error;
                    }
                }
            }
            _ if arg.starts_with("-j") && arg.len() > 2 => {
                // Parse -j1, -j4, etc. (attached form)
                let jobs_str = &arg[2..];
                let Some(parsed_jobs) = parse_jobs_value(jobs_str) else {
                    return ParseResult::Error;
                };
                jobs = Some(parsed_jobs);
            }
            _ if arg.starts_with('-') => {
                eprintln!("Unknown option: {}", arg);
                print_usage();
                return ParseResult::Error;
            }
            _ => positional.push(arg.to_string()),
        }
    }

    if positional.is_empty() {
        // Name the form the user actually invoked. `rue test` with no root
        // reached the compile-mode wording, so the error and the usage text
        // that follows it both described a command the user had not typed.
        match mode {
            DriverMode::Test => eprintln!("Error: rue test needs a root source file"),
            DriverMode::Compile => eprintln!("Error: No source file specified"),
        }
        print_usage();
        return ParseResult::Error;
    }

    // Determine the single root source and output path from the positional
    // args and the -o flag. Every driver form accepts exactly one positional
    // source: the compiler builds one root module and reaches the rest through
    // @import (ADR-0046 / RUE-767). Additional positional .rue arguments are
    // the removed flat-mode input surface and are refused.
    let explicit_output = output_path.is_some();
    let (source_path, final_output_path) = if mode == DriverMode::Test {
        // Test mode publishes no executable at the user's path — the image is
        // the runner's own artifact — so there is no output positional and
        // every positional is a source. Exactly one root, as everywhere else.
        match single_root_source(&positional) {
            Some(root) => (root, "a.out".to_string()),
            None => {
                refuse_extra_positional_sources(&positional);
                return ParseResult::Error;
            }
        }
    } else if let Some(out) = output_path {
        // -o names the output explicitly, so every positional is a source.
        match single_root_source(&positional) {
            Some(root) => (root, out),
            None => {
                refuse_extra_positional_sources(&positional);
                return ParseResult::Error;
            }
        }
    } else if !emit_stages.is_empty() {
        // --emit produces no executable, so there is no output positional:
        // every positional is a source file.
        match single_root_source(&positional) {
            Some(root) => (root, "a.out".to_string()),
            None => {
                refuse_extra_positional_sources(&positional);
                return ParseResult::Error;
            }
        }
    } else if positional.len() == 1 {
        // Single source file, no -o: default output to a.out.
        (positional.into_iter().next().unwrap(), "a.out".to_string())
    } else if positional.len() == 2 {
        // Two positional args, no -o: the backwards-compatible
        // `rue <source> <output>` form. First is source, second is output —
        // but NEVER treat a .rue file as the output. Refusing `rue a.rue b.rue`
        // protects the second source from being overwritten by the compiled
        // binary (RUE-130); helper modules are reached through @import, never a
        // second positional source (RUE-767).
        if positional[1].ends_with(".rue") {
            eprintln!(
                "Error: refusing to use '{}' as the output path: it looks like a source file",
                positional[1]
            );
            eprintln!("Compile the root source and import helper modules with @import:");
            eprintln!("       rue {} -o <output>", positional[0]);
            return ParseResult::Error;
        }
        let mut pos = positional;
        let out = pos.pop().unwrap();
        (pos.pop().unwrap(), out)
    } else {
        // Three or more positional args without -o: the extra sources are the
        // removed flat-mode input surface (RUE-767).
        refuse_extra_positional_sources(&positional);
        return ParseResult::Error;
    };

    if !emit_stages.is_empty() {
        // --emit prints IR to stdout and never writes the output path, so the
        // clobber guard below does not apply (nothing can be clobbered) — but
        // an explicit -o deserves a warning, since it is silently ignored.
        if explicit_output {
            eprintln!("Warning: -o is ignored with --emit; IR goes to stdout");
        }
    }

    if log_format.is_some() && log_level.is_none() {
        eprintln!(
            "Warning: --log-format has no effect without --log-level (logging is off by default)"
        );
    }

    let daemon = daemon.unwrap_or_default();
    if lossless_syntax_given && daemon != daemon_client::DaemonMode::Off {
        // The service builds its own session configuration and has no
        // lossless-syntax setting, so the flag would be silently ignored.
        eprintln!(
            "Error: --lossless-syntax is not supported with --daemon=auto or --daemon=required"
        );
        return ParseResult::Error;
    }
    if daemon == daemon_client::DaemonMode::Off {
        if let Some(flag) = [
            daemon_scope.as_ref().map(|_| "--daemon-scope"),
            daemon_isolation.as_ref().map(|_| "--daemon-isolation"),
        ]
        .into_iter()
        .flatten()
        .next()
        {
            eprintln!("Error: {flag} requires --daemon=auto or --daemon=required");
            return ParseResult::Error;
        }
    }

    let Some(final_target) = target.or_else(Target::host) else {
        eprintln!(
            "Error: no --target specified and this host ({}) is not a supported Rue target",
            Target::host_description()
        );
        eprintln!("Specify an explicit target with --target <target>.");
        eprintln!("Valid targets: {}", Target::all_names());
        return ParseResult::Error;
    };
    if manifest_std_root.is_some() && module_manifest_path.is_none() {
        eprintln!("Error: --manifest-std-root requires --module-manifest");
        return ParseResult::Error;
    }

    ParseResult::Options(Box::new(Options {
        daemon,
        daemon_scope,
        daemon_isolation,
        source_path,
        source_manifest_path,
        module_manifest_path,
        manifest_std_root,
        test_candidates_path,
        output_path: final_output_path,
        emit_stages,
        target: final_target,
        linker: linker.unwrap_or_default(),
        opt_level: opt_level.unwrap_or_default(),
        preview_features,
        link_archives,
        log_level: log_level.unwrap_or_default(),
        log_format: log_format.unwrap_or_default(),
        error_format: error_format.unwrap_or_default(),
        time_passes,
        benchmark_json,
        daemon_performance_json,
        watch,
        jobs: jobs.unwrap_or(0),
        lossless_syntax,
        mode,
        test,
        test_flags_given,
        explicit_output,
    }))
}

/// Reject the flag combinations the driver's modes cannot honor.
///
/// Test mode joins the same validation path `--watch` uses (ADR-0083 §2). Each
/// refusal is a real conflict over one resource rather than a taste: `--emit`
/// and `--benchmark-json` own stdout, which is the event stream's; `-o` names
/// an executable destination a test run never publishes to; and
/// `--time-passes` writes an unstructured timing report into the same stream.
/// `--watch` is not among them: a watcher and a run share the process's
/// lifetime rather than compete for it, and running the cycle on the retained
/// host is what removes the per-run recompile (RUE-2023). Only `--list` is
/// refused with it, because a listing is an inventory of one revision.
///
/// The reverse direction matters just as much: a test-only flag in compile
/// mode is refused by name. Silently ignoring `rue --filter x main.rue` would
/// let a mistyped invocation look like it worked.
fn validate_mode_combinations(options: &Options) -> Result<(), String> {
    if options.mode != DriverMode::Test {
        if let Some(flag) = options.test_flags_given.first() {
            return Err(format!(
                "Error: {flag} is only valid with the `rue test` subcommand"
            ));
        }
        return Ok(());
    }
    if options.watch && options.test.list {
        // A listing is an inventory of one revision, and a watcher has no one
        // revision. There is no useful "watch the listing" behavior to define
        // and every other test-mode flag combines with `--watch` (RUE-2023).
        return Err("Error: `rue test --watch` cannot be combined with --list".to_owned());
    }
    let conflict = if !options.emit_stages.is_empty() {
        Some("--emit")
    } else if options.benchmark_json {
        Some("--benchmark-json")
    } else if options.time_passes {
        Some("--time-passes")
    } else if options.explicit_output {
        Some("-o/--output")
    } else {
        None
    };
    match conflict {
        Some(flag) => Err(format!("Error: `rue test` cannot be combined with {flag}")),
        None => Ok(()),
    }
}

/// Worker count for a test run.
///
/// `--jobs` is shared with compilation and keeps its spelling, but its zero
/// default means something different here: compilation reads it as "use the
/// shared query budget's own auto-detection", while a test run has to name a
/// concrete number of concurrent processes. ADR-0083 §3's default is every
/// test in parallel, so zero resolves to available parallelism.
pub(crate) fn test_mode_jobs(jobs: usize) -> usize {
    if jobs > 0 {
        return jobs;
    }
    std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(1)
}

/// The worker count the compiler's shared query pool is configured with.
///
/// Compile mode reads `--jobs` as that pool's budget. Test mode does not:
/// ADR-0083 §3 defines `--jobs` there as a bound on concurrent test processes
/// alone, so the compilation that builds the image keeps the pool's own
/// auto-detection. Without this, `rue test --jobs 1` — the way to isolate a
/// test that interferes with its neighbors — would also single-thread a
/// compilation the isolation question says nothing about.
pub(crate) fn compile_pool_jobs(mode: &DriverMode, jobs: usize) -> usize {
    match mode {
        DriverMode::Test => 0,
        DriverMode::Compile => jobs,
    }
}

/// The compile-mode flags a repro argv repeats (ADR-0083 §3).
///
/// A repro must reconstruct the same image, so the target, optimization level,
/// preview set, per-test budget, and any build-system inputs travel with it.
/// The target and opt level are emitted even when they were defaulted: a repro
/// is run later, possibly elsewhere, and "whatever the host was" is not a
/// reproduction. `--filter`, `--exact`, and `--seed` are added by the runner,
/// which owns the identity being reproduced.
pub(crate) fn test_repro_flags(options: &Options, path_context: &HostPathContext) -> Vec<String> {
    let mut flags = vec![
        "--target".to_string(),
        options.target.to_string(),
        format!("-{}", options.opt_level.name()),
    ];
    for feature in options.preview_features.iter() {
        flags.push("--preview".to_string());
        flags.push(feature.to_string());
    }
    flags.push("--timeout-ms".to_string());
    flags.push(options.test.timeout_ms.to_string());
    // The build-system inputs are absolutized like the root, and for the same
    // reason: the `rue_test` rule spells its manifest as a project-relative
    // buck-out path, so a repro that repeated it verbatim died with "Error
    // reading source manifest" anywhere but the directory it was produced in
    // (RUE-2020).
    if let Some(manifest) = &options.source_manifest_path {
        flags.push("--source-manifest".to_string());
        flags.push(test_mode::absolute_spelling_at(
            Path::new(manifest),
            path_context.working_directory(),
        ));
    }
    if let Some(manifest) = &options.module_manifest_path {
        flags.push("--module-manifest".to_string());
        flags.push(test_mode::absolute_spelling_at(
            Path::new(manifest),
            path_context.working_directory(),
        ));
    }
    if let Some(std_root) = &options.manifest_std_root {
        flags.push("--manifest-std-root".to_string());
        // An empty spelling means "no explicit std root" to the loader; do
        // not turn it into the invocation directory while reconstructing a
        // test failure.
        flags.push(if std_root.is_empty() {
            String::new()
        } else {
            test_mode::absolute_spelling_at(Path::new(std_root), path_context.working_directory())
        });
    }
    for archive in &options.link_archives {
        flags.push("--link-archive".to_string());
        flags.push(test_mode::absolute_spelling_at(
            archive,
            path_context.working_directory(),
        ));
    }
    flags
}

/// The environment a repro must be run under (ADR-0083 §3).
///
/// Environment is not argv, so a run whose standard library was found through
/// `RUE_STD_PATH` would otherwise publish a reproduction that dies with E0705
/// in any shell that does not happen to have the variable set (RUE-2020). It
/// travels absolute for the same reason the root does: a repro is run later,
/// possibly from somewhere else.
///
/// The CLI's empty spelling means "no toolchain std is configured" and is
/// carried verbatim — absolutizing it would silently turn that into the
/// current directory, which is a different run.
pub(crate) fn test_repro_env(std_root: Option<&Path>) -> Vec<(String, String)> {
    let Some(std_root) = std_root else {
        return Vec::new();
    };
    let value = if std_root.as_os_str().is_empty() {
        String::new()
    } else {
        // Canonical, not lexical: this is a toolchain location, and
        // `source_loader::capture_std_root` resolves it the same way.
        test_mode::std_root_spelling(std_root)
    };
    vec![("RUE_STD_PATH".to_string(), value)]
}

fn parse_args() -> ParseResult {
    let args: Vec<String> = env::args().skip(1).collect();
    let args_refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();

    parse_args_from(&args_refs)
}

fn render_error_code_explanation(explanation: &ErrorCodeExplanation) -> String {
    let metadata = explanation.metadata;
    let mut output = format!(
        "{}: {}\n\n{}\n",
        metadata.code, metadata.title, explanation.explanation
    );
    writeln!(output, "\nLikely cause:\n{}", explanation.likely_cause)
        .expect("writing to a String cannot fail");
    // A diagnostic that no Rue program can produce — E1001's unservable
    // target — declares no examples, so the heading is omitted rather than
    // printed empty.
    if !explanation.examples.is_empty() {
        output.push_str("\nExamples:\n");
        for example in explanation.examples {
            // An example of a feature still behind a preview gate reproduces
            // only with that gate open, so the flags travel with the title
            // rather than leaving a reader to hit the gate diagnostic.
            match example.preview_flags() {
                Some(flags) => writeln!(output, "\n{} (requires {flags}):", example.title),
                None => writeln!(output, "\n{}:", example.title),
            }
            .expect("writing to a String cannot fail");
            for line in example.source.lines() {
                writeln!(output, "    {line}").expect("writing to a String cannot fail");
            }
        }
    }
    output.push_str("\nReferences:\n");
    for reference in explanation.references {
        match reference.rule {
            Some(rule) => writeln!(
                output,
                "- {}: {} (spec rule {rule})",
                reference.title, reference.path
            ),
            None => writeln!(output, "- {}: {}", reference.title, reference.path),
        }
        .expect("writing to a String cannot fail");
    }
    output
}

fn validate_watch_modes(options: &Options) -> Result<(), &'static str> {
    if options.watch && options.module_manifest_path.is_some() {
        Err("Error: --watch does not support --module-manifest; use the retained host API")
    } else if options.watch
        && (!options.emit_stages.is_empty() || options.benchmark_json || options.time_passes)
    {
        Err("Error: --watch cannot be combined with --emit, --benchmark-json, or --time-passes")
    } else {
        Ok(())
    }
}

struct DiagnosticOutput<'a> {
    format: ErrorFormat,
    /// The path each file is known by, used to put a batch of diagnostics into
    /// source order before it reaches a formatter.
    paths: AHashMap<FileId, &'a str>,
    /// The sources the renderer was built over, retained so a consumer that
    /// needs the JSON shape of a diagnostic under `--error-format text` can
    /// build a second formatter over exactly the same files. `rue test` is the
    /// one such consumer: a `compile_error` event carries JSON diagnostics on
    /// stdout while stderr keeps the run's chosen format (ADR-0083 §3).
    sources: Vec<(FileId, SourceInfo<'a>)>,
    renderer: DiagnosticRenderer<'a>,
}

enum DiagnosticRenderer<'a> {
    Text(MultiFileFormatter<'a>),
    Json(MultiFileJsonFormatter<'a>),
}

impl<'a> DiagnosticOutput<'a> {
    fn new(format: ErrorFormat, sources: Vec<(FileId, SourceInfo<'a>)>) -> Self {
        Self::with_color(format, sources, ColorChoice::Auto)
    }

    /// An output whose text rendering follows an explicit color policy
    /// instead of asking whether this process's stderr is a terminal. The
    /// compiler service renders for a client whose terminal it cannot see
    /// (ADR-0085 §5).
    pub(crate) fn with_color(
        format: ErrorFormat,
        sources: Vec<(FileId, SourceInfo<'a>)>,
        color: ColorChoice,
    ) -> Self {
        let paths = sources
            .iter()
            .map(|(file_id, info)| (*file_id, info.path))
            .collect();
        let renderer = match format {
            ErrorFormat::Text => DiagnosticRenderer::Text(MultiFileFormatter::with_color_choice(
                sources.iter().cloned(),
                color,
            )),
            ErrorFormat::Json => {
                DiagnosticRenderer::Json(MultiFileJsonFormatter::new(sources.iter().cloned()))
            }
        };
        Self {
            format,
            paths,
            sources,
            renderer,
        }
    }

    pub(crate) fn format(&self) -> ErrorFormat {
        self.format
    }

    /// The same JSON objects `--error-format json` publishes for each batch of
    /// diagnostics, in the same source order, whatever format this output was
    /// built for.
    ///
    /// Every batch shares one formatter because they share one program: a
    /// `compile_error` verdict embeds the diagnostics that excluded its test
    /// (ADR-0083 §3), and building the per-file coordinate index once per
    /// failing test would rescan the whole program for each of them.
    ///
    /// The objects come from the diagnostic formatter's own serializer rather
    /// than from a second rendering here, so an event's copy and the
    /// `--error-format json` line on stderr can never disagree about a field.
    pub(crate) fn json_prepared_diagnostic_batches(
        &self,
        batches: &[&CompileErrors],
    ) -> Vec<Vec<serde_json::Value>> {
        let formatter = MultiFileJsonFormatter::new(self.sources.iter().cloned());
        batches
            .iter()
            .map(|errors| {
                self.in_source_order(errors.as_slice())
                    .into_iter()
                    .map(|error| {
                        serde_json::from_str(&formatter.format_error(error).to_json())
                            .expect("a rendered JSON diagnostic is JSON")
                    })
                    .collect()
            })
            .collect()
    }

    /// Order a batch of diagnostics the way a reader walks the program: by the
    /// path of the file each one lands in, then by byte offset within it.
    ///
    /// Two pressures decide diagnostic order, and only one of them is served by
    /// the order the pipeline happens to publish in. Reproducibility is why an
    /// order is defined at all -- two runs over the same inputs owe a consumer
    /// byte-identical output, whatever `-j` was -- but reproducibility is
    /// satisfied by *any* fixed order and so cannot pick one. Usefulness picks
    /// it: a person reads a program top to bottom, and wants the first
    /// complaint about it first.
    ///
    /// ADR-0063 already asks for exactly this -- "execution order never
    /// determines presentation order", with batches sorted by stable source
    /// identity, current source position, and producer order -- and this is
    /// where that becomes true rather than incidental.
    ///
    /// It sorts at the render boundary rather than upstream on purpose. The
    /// query engine's canonical ordering answers a different question -- which
    /// diagnostics are the same diagnostic, for red/green identity -- and the
    /// same ADR keeps current locations out of that comparison, as "a
    /// separately stamped presentation projection". Sorting by position there
    /// would couple a cursor's position back into the equality that decides
    /// stamp reuse, invalidating the world every time a line moved. Here,
    /// downstream of every stamp, position is free.
    ///
    /// The sort is stable, so diagnostics sharing a location keep the
    /// publication order upstream has already fixed, and the result stays as
    /// reproducible as its input. Spanless diagnostics belong to the
    /// compilation rather than to any one line, so they precede it
    /// (`None` sorts before `Some`).
    fn in_source_order<'d, K>(
        &self,
        diagnostics: &'d [DiagnosticWrapper<K>],
    ) -> Vec<&'d DiagnosticWrapper<K>> {
        let mut ordered: Vec<&'d DiagnosticWrapper<K>> = diagnostics.iter().collect();
        ordered.sort_by_key(|diagnostic| {
            let span = diagnostic.span()?;
            // The file id trails the path so that a file the caller never
            // described still lands in one fixed place instead of tying with
            // every other undescribed file.
            Some((
                self.paths.get(&span.file_id).copied().unwrap_or(""),
                span.file_id.index(),
                span.start,
                span.end,
            ))
        });
        ordered
    }

    /// Render one error. Under `--error-format json` a lone error is still
    /// wrapped in a one-element array: every JSON diagnostic line the CLI
    /// writes is an array of diagnostic objects, so a consumer parses one
    /// shape rather than switching on object-vs-array (RUE-436). The
    /// single-error paths (output publication, watch-cycle publication) used
    /// to emit a bare object here while every batch path emitted an array.
    pub(crate) fn render_error(&self, error: &CompileError) -> String {
        match self.format {
            ErrorFormat::Text => match &self.renderer {
                DiagnosticRenderer::Text(formatter) => formatter.format_error(error),
                DiagnosticRenderer::Json(_) => unreachable!("renderer format mismatch"),
            },
            ErrorFormat::Json => match &self.renderer {
                DiagnosticRenderer::Json(formatter) => {
                    format!("[{}]", formatter.format_error(error).to_json())
                }
                DiagnosticRenderer::Text(_) => unreachable!("renderer format mismatch"),
            },
        }
    }

    pub(crate) fn render_errors(&self, errors: &CompileErrors) -> String {
        let errors = with_import_migration_helps(errors);
        self.render_prepared_errors(&errors)
    }

    pub(crate) fn render_prepared_errors(&self, errors: &CompileErrors) -> String {
        let errors = CompileErrors::from(
            self.in_source_order(errors.as_slice())
                .into_iter()
                .cloned()
                .collect::<Vec<_>>(),
        );
        match self.format {
            ErrorFormat::Text => match &self.renderer {
                DiagnosticRenderer::Text(formatter) => formatter.format_errors(&errors),
                DiagnosticRenderer::Json(_) => unreachable!("renderer format mismatch"),
            },
            ErrorFormat::Json => match &self.renderer {
                DiagnosticRenderer::Json(formatter) => formatter.format_errors(&errors),
                DiagnosticRenderer::Text(_) => unreachable!("renderer format mismatch"),
            },
        }
    }

    pub(crate) fn render_warnings(&self, warnings: &[CompileWarning]) -> String {
        let warnings: Vec<CompileWarning> = self
            .in_source_order(warnings)
            .into_iter()
            .cloned()
            .collect();
        match self.format {
            ErrorFormat::Text => match &self.renderer {
                DiagnosticRenderer::Text(formatter) => formatter.format_warnings(&warnings),
                DiagnosticRenderer::Json(_) => unreachable!("renderer format mismatch"),
            },
            ErrorFormat::Json => match &self.renderer {
                DiagnosticRenderer::Json(formatter) => formatter.format_warnings(&warnings),
                DiagnosticRenderer::Text(_) => unreachable!("renderer format mismatch"),
            },
        }
    }

    fn print_error(&self, error: &CompileError) {
        eprintln!("{}", self.render_error(error));
    }

    fn print_errors(&self, errors: &CompileErrors) {
        eprintln!("{}", self.render_errors(errors));
    }

    pub(crate) fn print_prepared_errors(&self, errors: &CompileErrors) {
        eprintln!("{}", self.render_prepared_errors(errors));
    }

    fn print_warnings(&self, warnings: &[CompileWarning]) {
        if warnings.is_empty() {
            return;
        }

        eprintln!("{}", self.render_warnings(warnings));
    }
}

/// Initialize the tracing subscriber based on CLI options and RUST_LOG.
///
/// Priority: RUST_LOG environment variable takes precedence over --log-level flag.
/// If neither is set and log_level is Off, no subscriber is installed (unless
/// `time_passes` or `benchmark_json` is true, in which case a timing-only subscriber is installed).
///
/// Returns `Some(TimingData)` if `time_passes` or `benchmark_json` is true, which can be used to
/// retrieve the timing report after compilation completes.
fn init_tracing(
    log_level: LogLevel,
    log_format: LogFormat,
    time_passes: bool,
    benchmark_json: bool,
) -> Option<timing::TimingData> {
    use tracing_subscriber::layer::SubscriberExt;

    // Check if RUST_LOG is set - it takes priority
    let rust_log = env::var("RUST_LOG").ok();

    // Determine if we should enable logging
    let effective_level = if rust_log.is_some() {
        // RUST_LOG is set, we'll use it for filtering
        Some(Level::TRACE) // Allow all, let EnvFilter handle it
    } else {
        log_level.to_tracing_level()
    };

    let logging_enabled = effective_level.is_some();

    // Need timing data if either --time-passes or --benchmark-json is specified
    let needs_timing = time_passes || benchmark_json;

    // If neither logging nor timing is enabled, don't install a subscriber
    if !logging_enabled && !needs_timing {
        return None;
    }

    // Create timing data if timing is needed
    let timing_data = if needs_timing {
        Some(timing::TimingData::new())
    } else {
        None
    };

    // Build the filter (only used if logging is enabled)
    let filter = if logging_enabled {
        let f = if let Some(rust_log) = rust_log {
            // Use RUST_LOG value
            EnvFilter::try_new(rust_log).unwrap_or_else(|e| {
                eprintln!("Warning: invalid RUST_LOG value, using default: {}", e);
                EnvFilter::new(format!(
                    "{}",
                    log_level.to_tracing_level().unwrap_or(Level::INFO)
                ))
            })
        } else {
            // Use --log-level value
            EnvFilter::new(format!(
                "{}",
                log_level.to_tracing_level().unwrap_or(Level::INFO)
            ))
        };
        Some(f)
    } else {
        None
    };

    // Build and install the subscriber
    // We need to handle all combinations of timing + logging
    match (needs_timing, logging_enabled, log_format) {
        // Timing only (no logging)
        (true, false, _) => {
            let timing_layer = timing::TimingLayer::new(timing_data.clone().unwrap());
            let subscriber = tracing_subscriber::registry().with(timing_layer);
            tracing::subscriber::set_global_default(subscriber)
                .expect("failed to set tracing subscriber");
        }

        // Timing + text logging
        (true, true, LogFormat::Text) => {
            let timing_layer = timing::TimingLayer::new(timing_data.clone().unwrap());
            let subscriber = tracing_subscriber::registry().with(timing_layer).with(
                fmt::layer()
                    .with_target(true)
                    .with_span_events(FmtSpan::CLOSE)
                    .with_writer(std::io::stderr)
                    .with_filter(filter.unwrap()),
            );
            tracing::subscriber::set_global_default(subscriber)
                .expect("failed to set tracing subscriber");
        }

        // Timing + JSON logging
        (true, true, LogFormat::Json) => {
            let timing_layer = timing::TimingLayer::new(timing_data.clone().unwrap());
            let subscriber = tracing_subscriber::registry().with(timing_layer).with(
                fmt::layer()
                    .json()
                    .with_target(true)
                    .with_span_events(FmtSpan::CLOSE)
                    .with_writer(std::io::stderr)
                    .with_filter(filter.unwrap()),
            );
            tracing::subscriber::set_global_default(subscriber)
                .expect("failed to set tracing subscriber");
        }

        // Text logging only (no timing)
        (false, true, LogFormat::Text) => {
            let subscriber = tracing_subscriber::registry().with(
                fmt::layer()
                    .with_target(true)
                    .with_span_events(FmtSpan::CLOSE)
                    .with_writer(std::io::stderr)
                    .with_filter(filter.unwrap()),
            );
            tracing::subscriber::set_global_default(subscriber)
                .expect("failed to set tracing subscriber");
        }

        // JSON logging only (no timing)
        (false, true, LogFormat::Json) => {
            let subscriber = tracing_subscriber::registry().with(
                fmt::layer()
                    .json()
                    .with_target(true)
                    .with_span_events(FmtSpan::CLOSE)
                    .with_writer(std::io::stderr)
                    .with_filter(filter.unwrap()),
            );
            tracing::subscriber::set_global_default(subscriber)
                .expect("failed to set tracing subscriber");
        }

        // Neither timing nor logging - already handled above
        (false, false, _) => unreachable!(),
    }

    timing_data
}

/// Print timing output based on CLI flags.
///
/// The two surfaces are exclusive: `--benchmark-json` owns stdout and prints
/// the assembled envelope, `--time-passes` prints the human report on stderr.
/// A caller with no benchmark report to publish passes `None` and gets the
/// human report if it asked for one.
fn print_timing_output(
    timing_data: &Option<timing::TimingData>,
    time_passes: bool,
    benchmark_report: Option<&BenchmarkReport>,
) {
    if let Some(report) = benchmark_report {
        match report.to_wire_json() {
            Ok(json) => println!("{json}"),
            Err(error) => {
                eprintln!("Error: benchmark timing could not be rendered as JSON: {error}");
                std::process::exit(1);
            }
        }
    } else if time_passes {
        if let Some(timing) = timing_data {
            // Human-readable output goes to stderr.
            eprintln!("{}", timing.report());
        }
    }
}

/// Assemble the `--benchmark-json` envelope for a completed compilation.
///
/// Everything the report can carry is filled in here, once: the timing module
/// contributes the two timing models and the metadata, and this function adds
/// the evidence only the driver knows. `emitted_output` identifies the
/// published artifact and is digested by its caller, so the boundary evidence
/// and the envelope's own section report the same digest without hashing the
/// bytes twice.
fn benchmark_report(
    timing: &timing::TimingData,
    options: &Options,
    resolved_workers: usize,
    resolved_link: rue_compiler::unstable::ResolvedLink,
    source_snapshot: &rue_compiler::SourceSnapshot,
    metrics: rue_compiler::unstable::OneShotMetrics,
    emitted_output: EmittedOutput,
) -> BenchmarkReport {
    let source_metrics = WorkloadShape {
        files: metrics.files as u64,
        // Every accepted source file is one module in the canonical import
        // graph. Query-work counters do not include the root module, so
        // `files` is the exact one-shot module count rather than a work
        // estimate.
        modules: metrics.files as u64,
        bytes: metrics.bytes as u64,
        lines: metrics.lines as u64,
        tokens: metrics.tokens as u64,
        functions: metrics.semantic.cfg.functions_considered as u64,
    };
    let mut compiler_work = benchmark_compiler_work(metrics);
    compiler_work.semantic_analysis_structure = benchmark_semantic_analysis_structure(timing);

    let mut report = timing.to_benchmark_report(
        &options.target.to_string(),
        VERSION,
        Some(source_metrics),
        Some(compiler_work),
        get_peak_memory_bytes(),
    );
    report.compiler_boundary = compiler_boundary_evidence(
        options,
        resolved_workers,
        resolved_link,
        source_snapshot,
        emitted_output.clone(),
    );
    report.critical_path = Some(compiler_critical_path_evidence(timing, metrics));
    report.emitted_output = Some(emitted_output);
    #[cfg(rue_benchmark_allocations)]
    {
        let allocations = allocation::snapshot();
        report.compiler_allocations =
            Some(rue_perf_schema::CompilerAllocations::over_compile_root(
                allocations.allocations,
                allocations.allocated_bytes,
            ));
    }
    report
}

/// Finish a successful one-shot native compile after every observable
/// commitment has completed. The compiler host owns only retained query and
/// source state at this point; publication's temporary guard and all output
/// reads have already completed. `std::process::exit` preserves the platform
/// atexit path while avoiding a second full destruction walk of that retained
/// state. This is deliberately not used for watch, emit, or any failure path.
pub(crate) fn exit_successful_native_compile() -> ! {
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
    std::process::exit(0);
}

fn compiler_build_profile() -> CompilerBuildProfile {
    #[cfg(rue_release_build)]
    {
        CompilerBuildProfile::ReleaseThinLto
    }
    #[cfg(not(rue_release_build))]
    {
        CompilerBuildProfile::Debug
    }
}

/// Serialize the source closure already admitted by this compiler cycle for
/// the optional daemon-performance sidecar.  This deliberately consumes the
/// owned snapshot rather than rereading paths after compilation, so the
/// identity describes the request that actually produced the answer.
fn daemon_input_evidence(inputs: &[WatchInput]) -> String {
    daemon_client::watch_inputs_identity(inputs)
}

fn compiler_boundary_evidence(
    options: &Options,
    resolved_workers: usize,
    resolved_link: rue_compiler::unstable::ResolvedLink,
    snapshot: &rue_compiler::SourceSnapshot,
    emitted_output: EmittedOutput,
) -> Option<CompilerBoundaryEvidence> {
    let requested_workers = WorkerSetting::from_jobs(options.jobs)?;
    let mut accepted_inputs = snapshot
        .files()
        .map(|source| {
            use sha2::{Digest, Sha256};
            let module = snapshot
                .module_id(source.file_id)
                .expect("source views originate from this snapshot");
            CompilerInputEvidence {
                class: if module.is_trusted_standard_library() {
                    CompilerInputClass::TrustedStandardLibrarySource
                } else {
                    CompilerInputClass::WorkloadSource
                },
                logical_identity: module.as_str().to_owned(),
                sha256: format!("{:x}", Sha256::digest(source.source.as_bytes())),
            }
        })
        .collect::<Vec<_>>();
    accepted_inputs.sort_by(|left, right| {
        (&left.class, left.logical_identity.as_str())
            .cmp(&(&right.class, right.logical_identity.as_str()))
    });

    Some(CompilerBoundaryEvidence {
        boundary: BuildBoundary::FreshSourceToNativeV1,
        pipeline: CompilerPipeline::CanonicalRootedQueryGraphV1,
        session_count: 1,
        root_request_count: 1,
        configuration: CompilerConfigurationEvidence {
            target: options.target.to_string(),
            compiler_build_profile: compiler_build_profile(),
            optimization: match options.opt_level {
                OptLevel::O0 => OptimizationLevel::O0,
                OptLevel::O1 => OptimizationLevel::O1,
                OptLevel::O2 => OptimizationLevel::O2,
                OptLevel::O3 => OptimizationLevel::O3,
            },
            // The boundary records the link implementation that ran, not the
            // mode the driver was asked for: `--linker auto` resolves during
            // the link, and ADR-0071 evidence describes executed work.
            linker: match resolved_link {
                rue_compiler::unstable::ResolvedLink::Internal => LinkPolicy::Internal,
                rue_compiler::unstable::ResolvedLink::System => LinkPolicy::System,
            },
            output_kind: OutputKind::NativeExecutable,
            requested_workers,
            resolved_workers: u32::try_from(resolved_workers).unwrap_or(u32::MAX),
            preview_features: {
                let mut features = options
                    .preview_features
                    .iter()
                    .map(|feature| feature.name().to_owned())
                    .collect::<Vec<_>>();
                features.sort();
                features
            },
            external_link_archives: u32::try_from(options.link_archives.len()).unwrap_or(u32::MAX),
        },
        completed_stages: CompilerStage::FRESH_SOURCE_TO_NATIVE_V1.to_vec(),
        accepted_inputs,
        embedded_assets: vec![EmbeddedAssetEvidence {
            class: EmbeddedAssetClass::BundledRuntimeArchive,
            logical_identity: "rue-runtime".to_string(),
            target: options.target.to_string(),
        }],
        artifact_hits: ArtifactHitEvidence::default(),
        emitted_output_sha256: emitted_output.sha256,
        emitted_output_size_bytes: emitted_output.size_bytes,
    })
}

fn compiler_critical_path_evidence(
    timing: &timing::TimingData,
    metrics: rue_compiler::unstable::OneShotMetrics,
) -> CompilerCriticalPathEvidence {
    let runtime = metrics.query_runtime;
    CompilerCriticalPathEvidence {
        query_worker_active_ns: runtime.query_worker_active_ns,
        batch_worker_slots_requested: runtime.batch_worker_slots_requested,
        batch_worker_slots_granted: runtime.batch_worker_slots_granted,
        batch_worker_lanes_entered: runtime.batch_worker_lanes_entered,
        batch_worker_thread_births: runtime.batch_worker_thread_births,
        batch_worker_coordinator_residual_ns: runtime.batch_worker_coordinator_residual_ns,
        ready_items: runtime.ready_items,
        ready_wait_ns: runtime.ready_wait_ns,
        max_ready_wait_ns: runtime.max_ready_wait_ns,
        longest_query_dependency_chain: runtime.longest_query_dependency_chain,
        peak_query_workers: runtime.peak_query_workers,
        toolchain_acquisition_ns: timing.pass_total_ns("toolchain_acquisition"),
        semantic_bodies: timing.pass_duration_distribution("body_analysis"),
        semantic_prerequisite_bodies: timing.pass_duration_distribution("body_query_prerequisites"),
        semantic_declaration_graph: timing
            .pass_duration_distribution("declaration_graph_collection"),
        semantic_declaration_occurrence_indexes: timing
            .pass_duration_distribution("declaration_occurrence_index"),
        semantic_declaration_nuclei: timing.pass_duration_distribution("declaration_nucleus"),
        semantic_declaration_signature_parsing: timing
            .pass_duration_distribution("declaration_signature_parsing"),
        semantic_declaration_signature_projection: timing
            .pass_duration_distribution("declaration_signature_projection"),
        semantic_body_closure: timing.pass_duration_distribution("body_closure_collection"),
        semantic_body_graph_projection: timing.pass_duration_distribution("body_graph_projection"),
        semantic_body_input_lowering: timing.pass_duration_distribution("body_input_lowering"),
        semantic_body_input_attributed_total: timing
            .pass_duration_distribution("semantic_body_input_attributed_total"),
        semantic_body_input_assembly_snapshot: timing
            .pass_duration_distribution("semantic_body_input_assembly_snapshot"),
        semantic_body_input_lex_parse: timing
            .pass_duration_distribution("semantic_body_input_lex_parse"),
        semantic_body_input_rir_lower: timing
            .pass_duration_distribution("semantic_body_input_rir_lower"),
        semantic_body_input_span_remap_validation: timing
            .pass_duration_distribution("semantic_body_input_span_remap_validation"),
        semantic_body_input_rir_index: timing
            .pass_duration_distribution("semantic_body_input_rir_index"),
        semantic_provider_analysis: timing.pass_duration_distribution("semantic_provider_analysis"),
        semantic_provider_host_setup: timing
            .pass_duration_distribution("semantic_provider_host_setup"),
        semantic_provider_expression_engine: timing
            .pass_duration_distribution("semantic_provider_expression_engine"),
        semantic_expression_setup: timing.pass_duration_distribution("semantic_expression_setup"),
        semantic_inference_precompute: timing
            .pass_duration_distribution("semantic_inference_precompute"),
        semantic_inference_precompute_structural: timing
            .pass_duration_distribution("semantic_inference_precompute_structural"),
        semantic_inference_precompute_eval_provider: timing
            .pass_duration_distribution("semantic_inference_precompute_eval_provider"),
        semantic_constraint_generation: timing
            .pass_duration_distribution("semantic_constraint_generation"),
        semantic_unification_resolution: timing
            .pass_duration_distribution("semantic_unification_resolution"),
        semantic_air_emission_validation: timing
            .pass_duration_distribution("semantic_air_emission_validation"),
        semantic_provider_specialization_selection: timing
            .pass_duration_distribution("semantic_provider_specialization_selection"),
        semantic_provider_body_export: timing
            .pass_duration_distribution("semantic_provider_body_export"),
        semantic_provider_result_projection: timing
            .pass_duration_distribution("semantic_provider_result_projection"),
        cfg_input_preparation_bodies: timing.pass_duration_distribution("cfg_input_preparation"),
        semantic_materialization_bodies: timing
            .pass_duration_distribution("semantic_materialization"),
        cfg_domain_prerequisite_bodies: timing
            .pass_duration_distribution("cfg_domain_prerequisites"),
        cfg_domain_projection_bodies: timing.pass_duration_distribution("cfg_domain_projection"),
        cfg_prerequisite_collection_bodies: timing
            .pass_duration_distribution("cfg_prerequisite_collection"),
        cfg_prerequisite_query_bodies: timing
            .pass_duration_distribution("cfg_prerequisite_queries"),
        cfg_builder_bodies: timing.pass_duration_distribution("cfg_builder"),
        cfg_publication_bodies: timing.pass_duration_distribution("cfg_publication"),
        cfg_construction_bodies: timing.pass_duration_distribution("cfg_construction"),
        cfg_optimization_bodies: timing.pass_duration_distribution("cfg_optimization"),
        joins: runtime.joins,
        declined_joins: runtime.declined_joins,
        donated_permits: runtime.donated_permits,
    }
}

fn benchmark_compiler_work(
    metrics: rue_compiler::unstable::OneShotMetrics,
) -> rue_perf_schema::CompilerWork {
    let runtime = metrics.query_runtime;
    let validation = runtime.validation;
    let reachability = metrics.semantic_reachability;
    let provider = metrics.provider_observations;
    rue_perf_schema::CompilerWork {
        legacy_v2_semantic_body_structure: None,
        semantic_analysis_structure: rue_perf_schema::SemanticAnalysisStructureWork::default(),
        semantic_provider: rue_perf_schema::SemanticProviderWork {
            name_lookups: provider.name_lookups,
            import_lookups: provider.import_lookups,
            method_candidates: provider.method_candidates,
            operator_candidates: provider.operator_candidates,
            declaration_facts: provider.declaration_facts,
            identity_facts: provider.identity_facts,
            signature_facts: provider.signature_facts,
            type_facts: provider.type_facts,
            const_facts: provider.const_facts,
            materializations: provider.materializations,
            shared_payload_materializations: provider.shared_payload_materializations,
            owned_payload_materializations: provider.owned_payload_materializations,
            const_materializations: provider.const_materializations,
            nominal_materializations: provider.nominal_materializations,
            function_materializations: provider.function_materializations,
            method_materializations: provider.method_materializations,
            nominal_materialization_reuses: provider.nominal_materialization_reuses,
            function_materialization_reuses: provider.function_materialization_reuses,
            anonymous_facts: provider.anonymous_facts,
            producer_facts: provider.producer_facts,
            toolchain_facts: provider.toolchain_facts,
            import_nominal_registration_requests: provider.import_nominal_registration_requests,
            import_nominal_type_visits: provider.import_nominal_type_visits,
            import_named_nominal_probes: provider.import_named_nominal_probes,
            import_named_nominal_complete_hits: provider.import_named_nominal_complete_hits,
            import_named_nominal_cycle_hits: provider.import_named_nominal_cycle_hits,
            import_named_nominals_registered: provider.import_named_nominals_registered,
            import_nominal_type_edges_traversed: provider.import_nominal_type_edges_traversed,
            import_anonymous_nominals_registered: provider.import_anonymous_nominals_registered,
        },
        semantic_reachability: rue_perf_schema::SemanticReachabilityWork {
            frontier_scans: reachability.frontier_scans,
            frontier_scan_keys: reachability.frontier_scan_keys,
            frontier_batches: reachability.frontier_batches,
            frontier_keys: reachability.frontier_keys,
            frontier_width_one: reachability.frontier_width_one,
            frontier_width_two_to_three: reachability.frontier_width_two_to_three,
            frontier_width_four_to_seven: reachability.frontier_width_four_to_seven,
            frontier_width_eight_or_more: reachability.frontier_width_eight_or_more,
            transactions_prefetched: reachability.transactions_prefetched,
            transactions_serial: reachability.transactions_serial,
        },
        candidate_body_plan_construction: rue_perf_schema::CandidateBodyPlanWork {
            computed: metrics.semantic.candidate_body_plan_construction.computed as u64,
            reused: metrics.semantic.candidate_body_plan_construction.reused as u64,
            instructions_produced: metrics
                .semantic
                .candidate_body_plan_construction
                .instructions_produced as u64,
            payload_words_produced: metrics
                .semantic
                .candidate_body_plan_construction
                .payload_words_produced as u64,
        },
        candidate_body_plan_materialization: rue_perf_schema::CandidateBodyPlanWork {
            computed: metrics
                .semantic
                .candidate_body_plan_materialization
                .computed as u64,
            reused: metrics.semantic.candidate_body_plan_materialization.reused as u64,
            instructions_produced: metrics
                .semantic
                .candidate_body_plan_materialization
                .instructions_produced as u64,
            payload_words_produced: metrics
                .semantic
                .candidate_body_plan_materialization
                .payload_words_produced as u64,
        },
        canonical_rir_presentation: rue_perf_schema::CanonicalRirPresentationWork {
            requests_computed: metrics.canonical_rir_presentation.requests_computed as u64,
            modules_projected: metrics.canonical_rir_presentation.modules_projected as u64,
            instructions_produced: metrics.canonical_rir_presentation.instructions_produced as u64,
            payload_words_produced: metrics.canonical_rir_presentation.payload_words_produced
                as u64,
        },
        cfg_materialization: rue_perf_schema::CfgMaterializationWork {
            index_builds: metrics.semantic.cfg.materialization_index_builds as u64,
            declarations_scanned: metrics.semantic.cfg.materialization_declarations_scanned as u64,
            anonymous_nominals_scanned: metrics
                .semantic
                .cfg
                .materialization_anonymous_nominals_scanned
                as u64,
            type_nodes_scanned: metrics.semantic.cfg.materialization_type_nodes_scanned as u64,
            fact_selections: metrics.semantic.cfg.materialization_fact_selections as u64,
            fact_closures_allocated: metrics.semantic.cfg.materialization_fact_closures_allocated
                as u64,
            fact_closures_reused: metrics.semantic.cfg.materialization_fact_closures_reused as u64,
            declarations_selected: metrics.semantic.cfg.materialization_declarations_selected
                as u64,
            anonymous_nominals_selected: metrics
                .semantic
                .cfg
                .materialization_anonymous_nominals_selected
                as u64,
            callables_selected: metrics.semantic.cfg.materialization_callables_selected as u64,
            nominal_metadata_selected: metrics
                .semantic
                .cfg
                .materialization_nominal_metadata_selected
                as u64,
            modules_selected: metrics.semantic.cfg.materialization_modules_selected as u64,
            builtin_nominals_selected: metrics
                .semantic
                .cfg
                .materialization_builtin_nominals_selected
                as u64,
            required_types_selected: metrics.semantic.cfg.materialization_required_types_selected
                as u64,
        },
        cfg_prerequisites: rue_perf_schema::CfgPrerequisiteWork {
            stable_types_scanned: metrics.semantic.cfg.prerequisite_stable_types_scanned as u64,
            layout_requests: metrics.semantic.cfg.prerequisite_layout_requests as u64,
            // Retired: the duplicate top-level TypeFacts request was removed
            // when drop-glue terminals took ownership of the exact type-fact
            // dependency, so nothing records this work item any more. The
            // schema field survives for stored-report compatibility and is
            // always zero.
            type_fact_requests: 0,
            drop_glue_requests: metrics.semantic.cfg.prerequisite_drop_glue_requests as u64,
        },
        cfg_retained_charge: rue_perf_schema::CfgRetainedChargeWork {
            interner_scans: metrics.semantic.cfg.retained_interner_charge_scans as u64,
            interner_entries_scanned: metrics.semantic.cfg.retained_interner_entries_scanned as u64,
            interner_utf8_bytes_scanned: metrics.semantic.cfg.retained_interner_utf8_bytes_scanned
                as u64,
        },
        cfg_local_epoch: rue_perf_schema::CfgLocalEpochWork {
            epochs: metrics.semantic.cfg.local_epochs as u64,
            air_instructions: metrics.semantic.cfg.local_air_instructions as u64,
            air_payload_bytes: metrics.semantic.cfg.local_air_payload_bytes as u64,
            type_entries: metrics.semantic.cfg.local_type_entries as u64,
            aggregate_type_aliases: metrics.semantic.cfg.local_aggregate_type_aliases as u64,
            materialized_type_handles: metrics.semantic.cfg.local_materialized_type_handles as u64,
            interner_entries: metrics.semantic.cfg.local_interner_entries as u64,
            interner_utf8_bytes: metrics.semantic.cfg.local_interner_utf8_bytes as u64,
            strings: metrics.semantic.cfg.local_strings as u64,
            local_atoms: metrics.semantic.cfg.local_atoms as u64,
        },
        cfg_optimization: {
            let work = metrics.semantic.cfg.optimization_passes;
            rue_perf_schema::CfgOptimizationWork {
                constopt_fold_attempts: work.constopt_fold_attempts as u64,
                constopt_folded: work.constopt_folded as u64,
                constopt_loads_rewritten: work.constopt_loads_rewritten as u64,
                peephole_divmods_reduced: work.peephole_divmods_reduced as u64,
                peephole_identities_rewired: work.peephole_identities_rewired as u64,
                simplify_blocks_scanned: work.simplify_blocks_scanned as u64,
                simplify_branches_folded: work.simplify_branches_folded as u64,
                simplify_switches_folded: work.simplify_switches_folded as u64,
                simplify_edges_threaded: work.simplify_edges_threaded as u64,
                simplify_forwarders_resolved: work.simplify_forwarders_resolved as u64,
                simplify_blocks_merged: work.simplify_blocks_merged as u64,
                dce_instructions_removed: work.dce_instructions_removed as u64,
                dce_blocks_removed: work.dce_blocks_removed as u64,
                forward_insts_scanned: work.forward_insts_scanned as u64,
                forward_loads_single_write: work.forward_loads_single_write as u64,
                forward_loads_block_local: work.forward_loads_block_local as u64,
                forward_rule1_dominance_pairs_checked: work.forward_rule1_dominance_pairs_checked
                    as u64,
                forward_dominator_computations: work.forward_dominator_computations as u64,
                cse_insts_scanned: work.cse_insts_scanned as u64,
                cse_duplicates_replaced: work.cse_duplicates_replaced as u64,
                cse_max_table_entries_sum: work.cse_max_table_entries_sum as u64,
                cse_dominator_computations: work.cse_dominator_computations as u64,
                preheader_normalization_forest_computations: work
                    .preheader_normalization_forest_computations
                    as u64,
                preheader_normalization_loops_examined: work.preheader_normalization_loops_examined
                    as u64,
                preheader_normalization_preheaders_materialized: work
                    .preheader_normalization_preheaders_materialized
                    as u64,
                preheader_normalization_verifier_dominator_computations: work
                    .preheader_normalization_verifier_dominator_computations
                    as u64,
                licm_forest_computations: work.licm_forest_computations as u64,
                licm_def_block_scans: work.licm_def_block_scans as u64,
                licm_loops_analyzed: work.licm_loops_analyzed as u64,
                licm_instructions_examined: work.licm_instructions_examined as u64,
                licm_slot_fact_instructions_scanned: work.licm_slot_fact_instructions_scanned
                    as u64,
                licm_slot_fact_entries_initialized: work.licm_slot_fact_entries_initialized as u64,
                licm_slot_fact_workspace_growths: work.licm_slot_fact_workspace_growths as u64,
                licm_use_index_users_visited: work.licm_use_index_users_visited as u64,
                licm_use_index_edges_visited: work.licm_use_index_edges_visited as u64,
                licm_use_index_domain_entries_initialized: work
                    .licm_use_index_domain_entries_initialized
                    as u64,
                licm_candidate_dependencies: work.licm_candidate_dependencies as u64,
                licm_worklist_pops: work.licm_worklist_pops as u64,
                licm_invariants_hoisted: work.licm_invariants_hoisted as u64,
                licm_hoist_workspace_growths: work.licm_hoist_workspace_growths as u64,
                unroll_forest_computations: work.unroll_forest_computations as u64,
                unroll_loops_analyzed: work.unroll_loops_analyzed as u64,
                unroll_loops_unrolled: work.unroll_loops_unrolled as u64,
                unroll_budget_refusals: work.unroll_budget_refusals as u64,
                unroll_shape_refusals: work.unroll_shape_refusals as u64,
                unroll_blocks_cloned: work.unroll_blocks_cloned as u64,
                unroll_values_cloned: work.unroll_values_cloned as u64,
                unroll_instructions_cloned: work.unroll_instructions_cloned as u64,
                publication_verifier_dominator_computations: work
                    .publication_verifier_dominator_computations
                    as u64,
                accessor_splice_imported_callee_verifier_dominator_computations: work
                    .accessor_splice_imported_callee_verifier_dominator_computations
                    as u64,
                accessor_splice_preoptimization_verifier_dominator_computations: work
                    .accessor_splice_preoptimization_verifier_dominator_computations
                    as u64,
                general_inline_splice_imported_callee_verifier_dominator_computations: work
                    .general_inline_splice_imported_callee_verifier_dominator_computations
                    as u64,
                inline_splice_pre_reoptimization_verifier_dominator_computations: work
                    .inline_splice_pre_reoptimization_verifier_dominator_computations
                    as u64,
            }
        },
        publication: rue_perf_schema::PublicationWork {
            cone_retention_failures: metrics.publication.cone_retention_failures,
        },
        query_runtime: rue_perf_schema::QueryRuntimeWork {
            claims: runtime.claims,
            reuses: runtime.reuses,
            joins: runtime.joins,
            declined_joins: runtime.declined_joins,
            body_completions: runtime.body_completions,
            red_publications: runtime.red_publications,
            green_publications: runtime.green_publications,
            cancellations: runtime.cancellations,
            cycles: runtime.cycles,
            validation: rue_perf_schema::ValidationWork {
                traversals: validation.traversals,
                successful_traversals: validation.successful_traversals,
                dirty_traversals: validation.dirty_traversals,
                aborted_traversals: validation.aborted_traversals,
                input_observations: validation.input_observations,
                dependency_observations: validation.dependency_observations,
                registry_probes: validation.registry_probes,
                registry_index_lookups: validation.registry_index_lookups,
                registry_misses: validation.registry_misses,
                node_visits: validation.node_visits,
                active_cycle_prunes: validation.active_cycle_prunes,
                memo_hits: validation.memo_hits,
                memo_misses: validation.memo_misses,
                certificate_misses: validation.certificate_misses,
                proof_reacquisition_misses: validation.proof_reacquisition_misses,
                endorsement_probes: validation.endorsement_probes,
                endorsement_hits: validation.endorsement_hits,
                terminal_lease_observations: validation.terminal_lease_observations,
                duplicate_terminal_lease_observations: validation
                    .duplicate_terminal_lease_observations,
                demands: validation.demands,
                demand_reuses: validation.demand_reuses,
                demand_computes: validation.demand_computes,
                demand_joins: validation.demand_joins,
                demand_aborts: validation.demand_aborts,
                superseded: validation.superseded,
                certificates_published: validation.certificates_published,
            },
            display_identities: rue_perf_schema::DisplayIdentityWork {
                memo_node_materializations: runtime.display_identities.memo_node_materializations,
                memo_node_bytes: runtime.display_identities.memo_node_bytes,
                structured_wait_materializations: runtime
                    .display_identities
                    .structured_wait_materializations,
                structured_wait_bytes: runtime.display_identities.structured_wait_bytes,
                abort_fallback_materializations: runtime
                    .display_identities
                    .abort_fallback_materializations,
                abort_fallback_bytes: runtime.display_identities.abort_fallback_bytes,
            },
            retention_enforcements: runtime.retention_enforcements,
            retention_scan_entries: runtime.retention_scan_entries,
        },
    }
}

/// Preserve the independent inference/precompute and staged-selector counters
/// in the benchmark schema. Candidate-plan construction and materialization
/// are query-native and are populated exclusively by `benchmark_compiler_work`;
/// timing events do not project those structural quantities.
fn benchmark_semantic_analysis_structure(
    timing: &timing::TimingData,
) -> rue_perf_schema::SemanticAnalysisStructureWork {
    rue_perf_schema::SemanticAnalysisStructureWork {
        precompute_bodies: timing.counter_total("precompute_bodies"),
        precompute_alias_nodes_visited: timing.counter_total("precompute_alias_nodes_visited"),
        precompute_alias_block_statements: timing
            .counter_total("precompute_alias_block_statements"),
        precompute_alias_allocations_examined: timing
            .counter_total("precompute_alias_allocations_examined"),
        precompute_alias_filter_accepts: timing.counter_total("precompute_alias_filter_accepts"),
        precompute_alias_filter_skips: timing.counter_total("precompute_alias_filter_skips"),
        precompute_alias_eval_attempts: timing.counter_total("precompute_alias_eval_attempts"),
        precompute_alias_type_successes: timing.counter_total("precompute_alias_type_successes"),
        precompute_inline_scan_pops: timing.counter_total("precompute_inline_scan_pops"),
        precompute_inline_scan_child_edges: timing
            .counter_total("precompute_inline_scan_child_edges"),
        precompute_inline_scan_bodies: timing.counter_total("precompute_inline_scan_bodies"),
        precompute_inline_raw_candidates: timing.counter_total("precompute_inline_raw_candidates"),
        precompute_inline_final_candidates: timing
            .counter_total("precompute_inline_final_candidates"),
        precompute_inline_eval_attempts: timing.counter_total("precompute_inline_eval_attempts"),
        precompute_inline_type_successes: timing.counter_total("precompute_inline_type_successes"),
        staged_resolved_instructions: timing.counter_total("staged_frontier_instructions"),
        staged_constraints_generated: timing.counter_total("staged_constraints_generated"),
        staged_fact_nodes: timing.counter_total("staged_fact_nodes"),
        staged_canonical_evaluations: timing.counter_total("staged_canonical_evaluations"),
        staged_binding_scope_nodes: timing.counter_total("staged_binding_scope_nodes"),
        staged_binding_materializations: timing.counter_total("staged_binding_materializations"),
        staged_binding_trie_updates: timing.counter_total("staged_binding_trie_updates"),
        staged_binding_trie_lookups: timing.counter_total("staged_binding_trie_lookups"),
        staged_probe_nodes: timing.counter_total("staged_probe_nodes"),
        staged_precompute_nodes: timing.counter_total("staged_precompute_nodes"),
    }
}

/// Get peak memory usage in bytes (platform-specific).
///
/// Returns None if memory usage cannot be determined.
fn get_peak_memory_bytes() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        // On Linux, read from /proc/self/status
        if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
            for line in status.lines() {
                if line.starts_with("VmHWM:") {
                    // VmHWM is "high water mark" - peak resident set size
                    // Format: "VmHWM:     12345 kB"
                    let parts: Vec<&str> = line.split_whitespace().collect();
                    if parts.len() >= 2 {
                        if let Ok(kb) = parts[1].parse::<u64>() {
                            return Some(kb * 1024);
                        }
                    }
                }
            }
        }
        None
    }

    #[cfg(target_os = "macos")]
    {
        // On macOS, use rusage
        use std::mem::MaybeUninit;
        let mut rusage = MaybeUninit::uninit();
        // SAFETY: rusage is properly aligned and getrusage is a standard POSIX call
        let result = unsafe { libc::getrusage(libc::RUSAGE_SELF, rusage.as_mut_ptr()) };
        if result == 0 {
            // SAFETY: getrusage succeeded, so rusage is initialized
            let rusage = unsafe { rusage.assume_init() };
            // ru_maxrss is in bytes on macOS (unlike Linux where it's in KB)
            Some(rusage.ru_maxrss as u64)
        } else {
            None
        }
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        None
    }
}

/// Render a source-loading failure through the same one-line diagnostic
/// contract used by the one-shot and watch consumers. Driver failures have no
/// source location, so their structured representation uses an empty `spans`
/// array and no suggestions, notes, or helps. The text arms intentionally keep
/// the established message byte-for-byte unchanged.
pub(crate) fn render_source_load_error(
    error: SourceLoadError,
    error_format: ErrorFormat,
) -> String {
    render_source_load_error_with_color(error, error_format, ColorChoice::Auto)
}

pub(crate) fn render_source_load_error_with_color(
    error: SourceLoadError,
    error_format: ErrorFormat,
    color: ColorChoice,
) -> String {
    match error {
        SourceLoadError::Message(message) => {
            render_driver_error(ErrorCode::DRIVER_SOURCE_LOAD, message, error_format)
        }
        SourceLoadError::Toolchain(error) => match error {
            internal @ ToolchainIntegrityError::UnsatisfiedAfterPublish { .. } => {
                render_internal_error(error_format, internal.to_string())
            }
            error => render_driver_error(
                ErrorCode::DRIVER_TOOLCHAIN_INTEGRITY,
                error.to_string(),
                error_format,
            ),
        },
        SourceLoadError::HermeticDenial(error) => render_driver_error(
            ErrorCode::DRIVER_HERMETIC_DENIAL,
            error.to_string(),
            error_format,
        ),
        // Watch supersession never surfaces as a user-facing failure: the
        // watch loop consumes it and restarts from the newest bytes
        // (RUE-1830). This rendering exists only for an unexpected escape.
        SourceLoadError::Superseded => render_driver_error(
            ErrorCode::DRIVER_SOURCE_LOAD,
            "source observation superseded by a newer revision".to_owned(),
            error_format,
        ),
        SourceLoadError::Compiler { snapshot, errors } => {
            let infos = snapshot
                .as_ref()
                .map(|snapshot| {
                    snapshot
                        .files()
                        .map(|source| (source.file_id, SourceInfo::new(source.source, source.path)))
                        .collect()
                })
                .unwrap_or_default();
            let diagnostics = DiagnosticOutput::with_color(error_format, infos, color);
            if errors.is_empty() {
                render_internal_error(
                    error_format,
                    "source loader produced an empty compiler diagnostic batch",
                )
            } else {
                diagnostics.render_prepared_errors(&errors)
            }
        }
    }
}

pub(crate) fn render_driver_error(code: ErrorCode, message: String, format: ErrorFormat) -> String {
    match format {
        ErrorFormat::Text => message,
        ErrorFormat::Json => {
            let diagnostic = JsonDiagnostic {
                code: code.to_string(),
                message,
                severity: "error",
                spans: Vec::new(),
                suggestions: Vec::new(),
                notes: Vec::new(),
                helps: Vec::new(),
            };
            format!("[{}]", diagnostic.to_json())
        }
    }
}

pub(crate) fn render_internal_error(format: ErrorFormat, message: impl Into<String>) -> String {
    let diagnostics = DiagnosticOutput::new(format, Vec::new());
    diagnostics.render_error(&rue_error::ice_error!(message.into()))
}

/// Present a source-loading failure and exit. The four classes carry disjoint
/// presentations: an ordinary message; a broken-toolchain (environmental) error;
/// a hermetic build-configuration denial (distinct from a broken toolchain — the
/// remedy is the source manifest, not the installation); and program diagnostics
/// rendered against the failing snapshot's source views.
fn report_source_load_error(
    error: SourceLoadError,
    error_format: ErrorFormat,
    mode: &DriverMode,
) -> ! {
    eprintln!("{}", render_source_load_error(error, error_format));
    std::process::exit(driver_failure_exit_code(mode));
}

/// Diagnostic format the ICE panic hook renders with.
///
/// The hook is installed before `--error-format` has been parsed (so a panic
/// inside argument parsing is still an ICE report rather than a raw Rust
/// backtrace), and a `&'static` panic hook cannot borrow the parsed options.
/// The driver publishes the chosen format here exactly once, immediately after
/// parsing; `false` — the initial value — means the `text` default.
static ICE_FORMAT_IS_JSON: AtomicBool = AtomicBool::new(false);

/// Publish the diagnostic format the ICE panic hook must render with.
fn set_ice_error_format(format: ErrorFormat) {
    ICE_FORMAT_IS_JSON.store(format == ErrorFormat::Json, Ordering::Relaxed);
}

/// The diagnostic format the ICE panic hook renders with. `Text` until the
/// driver publishes a parsed `--error-format`.
fn ice_error_format() -> ErrorFormat {
    if ICE_FORMAT_IS_JSON.load(Ordering::Relaxed) {
        ErrorFormat::Json
    } else {
        ErrorFormat::Text
    }
}

/// Render a compiler panic as a structured diagnostic.
///
/// A thin adapter over [`ice_diagnostic`] and [`panic_payload_message`]: this
/// crate is compiled with `panic = "abort"` (see `toolchains/rust/defs.bzl`),
/// so no test can raise a catchable panic to obtain a real `PanicHookInfo`.
/// Splitting the two testable halves out keeps everything but this three-line
/// projection under unit test.
fn ice_panic_diagnostic(info: &std::panic::PanicHookInfo<'_>) -> JsonDiagnostic {
    ice_diagnostic(
        &panic_payload_message(info.payload()),
        info.location().map(|location| location.to_string()),
    )
}

/// Build the structured diagnostic for a compiler panic.
///
/// The code is [`ErrorCode::INTERNAL_ERROR`] (`E9000`) — the same code a
/// graceful `ice_error!` ICE carries — so a consumer filters both halves of
/// the ICE surface on one code. The diagnostic has no spans: a panic has no
/// source location in the *user's* program, and inventing one would be a lie.
pub(crate) fn ice_diagnostic(payload: &str, panic_site: Option<String>) -> JsonDiagnostic {
    let mut notes = vec![format!("rue version {VERSION}")];
    if let Some(site) = panic_site {
        notes.push(format!("panic at {site}"));
    }
    // `Backtrace::capture` is a no-op unless RUST_BACKTRACE is set, matching
    // the text hook's behavior — the JSON report is not more verbose by
    // default, it is only parseable.
    let backtrace = std::backtrace::Backtrace::capture();
    if backtrace.status() == std::backtrace::BacktraceStatus::Captured {
        notes.push(format!("backtrace:\n{backtrace}"));
    }

    JsonDiagnostic {
        code: ErrorCode::INTERNAL_ERROR.to_string(),
        message: format!(
            "internal compiler error: the compiler panicked; this is a bug in rue: {payload}"
        ),
        severity: "error",
        spans: Vec::new(),
        suggestions: Vec::new(),
        notes,
        helps: vec![
            "please report this at https://github.com/rue-language/rue/issues".to_string(),
            "re-run with RUST_BACKTRACE=1 for a backtrace".to_string(),
        ],
    }
}

/// Extract a panic's message payload. `panic!` produces either a `&'static str`
/// (a literal) or a formatted `String`; anything else is an opaque payload.
fn panic_payload_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_string()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "panic with a non-string payload".to_string()
    }
}

fn main() {
    // Rust's startup ignores SIGPIPE, so a write to a closed pipe
    // (`rue --emit tokens x.rue | head`) returns EPIPE and `println!` panics
    // — which the ICE hook below then mislabels as a compiler bug asking the
    // user to file an issue. Restore the conventional Unix behavior: die
    // silently with SIGPIPE (exit 141), like every other CLI in a pipeline.
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }

    // Present compiler panics as internal compiler errors with a report
    // banner instead of a raw Rust backtrace pointer (RUE-130). The default
    // hook still runs first so RUST_BACKTRACE=1 output is preserved.
    //
    // Under `--error-format json` the same ICE is instead published as an
    // ordinary structured diagnostic (RUE-436): a machine consumer that asked
    // for JSON must be able to parse EVERY line the compiler writes to stderr,
    // and the default hook's `thread 'main' panicked at ...` banner is not
    // JSON. Nothing is lost — the panic payload, panic location, and (when
    // `RUST_BACKTRACE` is set) the backtrace all move into the diagnostic's
    // notes. Graceful ICEs (`ice_error!` -> `ErrorKind::InternalError`) are
    // ordinary `CompileError`s and already travel the normal JSON path; this
    // closes the panic half of the same surface.
    let default_panic_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if ice_error_format() == ErrorFormat::Json {
            eprintln!("[{}]", ice_panic_diagnostic(info).to_json());
            return;
        }
        default_panic_hook(info);
        eprintln!();
        eprintln!("error: internal compiler error: the compiler panicked; this is a bug in rue");
        eprintln!("note: rue version {}", VERSION);
        eprintln!("note: please report this at https://github.com/rue-language/rue/issues");
        eprintln!("note: re-run with RUST_BACKTRACE=1 for a backtrace");
    }));

    let options = match parse_args() {
        ParseResult::Options(options) => *options,
        ParseResult::Explain(code) => {
            let explanation = error_code_explanation(code)
                .expect("argument parsing only accepts codes with explanations");
            print!("{}", render_error_code_explanation(explanation));
            return;
        }
        // Service controls run before tracing, worker pools, or any source
        // I/O exist: a service inherits none of a client's global setup, and a
        // control never compiles (ADR-0085 §5).
        ParseResult::Daemon(invocation) => std::process::exit(daemon_cli::run(&invocation)),
        ParseResult::Error => std::process::exit(1),
        ParseResult::Exit => return,
    };

    // The hook above is installed BEFORE argument parsing, so a panic inside
    // the parser is still reported as an ICE. Publish the requested format now
    // that it is known; until this point the hook uses the `text` default.
    set_ice_error_format(options.error_format);
    let invocation_started = Instant::now();

    // Reject incompatible output modes before any tracing, thread-pool, manifest,
    // or source I/O work. This is a pure options check, so surfacing it first
    // keeps an options error from being masked by — or nondeterministically
    // ordered behind — an unrelated missing-file or manifest failure (RUE-798).
    if let Err(message) = emit::validate_output_modes(&options.emit_stages, options.benchmark_json)
    {
        eprintln!("{message}");
        std::process::exit(1);
    }
    if let Err(message) = emit::validate_module_manifest_modes(
        options.module_manifest_path.is_some(),
        options.benchmark_json,
    ) {
        eprintln!("{message}");
        std::process::exit(1);
    }
    if let Err(message) = validate_watch_modes(&options) {
        eprintln!("{message}");
        // A refused `rue test --watch` combination is still "the run did not
        // happen", which is the status an agent branches on (ADR-0083 §2).
        std::process::exit(driver_failure_exit_code(&options.mode));
    }
    // A `rue test` invocation that cannot run reports the runner-error status
    // rather than the compile-mode argument status, so an agent branching on
    // the exit code sees "the run did not happen" for every reason it did not
    // (ADR-0083 §2). Compile mode's own argument errors keep exiting `1`.
    if let Err(message) = validate_mode_combinations(&options) {
        eprintln!("{message}");
        std::process::exit(driver_failure_exit_code(&options.mode));
    }

    // Capture the invocation directory before any request-relative input is
    // read. Retained and watch paths must keep referring to this request even
    // if a client changes the process cwd later.
    let path_context = HostPathContext::capture().unwrap_or_else(|error| {
        eprintln!("Error: {error}");
        std::process::exit(driver_failure_exit_code(&options.mode));
    });
    if let Err(message) = daemon_client::validate_performance_options(&options, &path_context) {
        eprintln!("{message}");
        std::process::exit(driver_failure_exit_code(&options.mode));
    }
    if options.daemon_performance_json.is_some() {
        test_mode::enable_performance_capture(invocation_started);
    }

    // Initialize tracing based on CLI options
    // Returns timing data if --time-passes or --benchmark-json was specified
    let timing_data = init_tracing(
        options.log_level,
        options.log_format,
        options.time_passes,
        options.benchmark_json,
    );

    // A declared candidate list is accepted in every mode and read in every
    // mode, so a build rule that writes a broken list fails the build it broke
    // rather than only the `rue test` invocation that would have consumed it.
    // Reporting against the list is `rue test`'s job (ADR-0083 §1); an ordinary
    // build validates the input and carries it no further.
    let declared_test_candidates = match options.test_candidates_path.as_deref() {
        Some(path) => {
            match rue_driver::load_declared_candidates_with_context(path, &path_context) {
                Ok(candidates) => {
                    tracing::debug!(
                        path,
                        declared_candidates = candidates.len(),
                        "test candidate inventory declared"
                    );
                    Some(candidates)
                }
                Err(message) => {
                    eprintln!("{message}");
                    std::process::exit(driver_failure_exit_code(&options.mode));
                }
            }
        }
        None => None,
    };

    // A supported request under `--daemon=auto|required` runs through the
    // local compiler service from here: every argument and declared-input
    // check above has run, and nothing below has opened a host, a worker
    // pool, or a source file (ADR-0085 §2, §3). Under `auto` a request the
    // service rejects before any work began falls through to the direct
    // path; under `required` it is an error.
    if options.module_manifest_path.is_some()
        && options.daemon == daemon_client::DaemonMode::Required
    {
        eprintln!(
            "Error: --daemon=required does not support --module-manifest; use the direct compiler"
        );
        std::process::exit(driver_failure_exit_code(&options.mode));
    }
    if options.daemon != daemon_client::DaemonMode::Off && options.module_manifest_path.is_none() {
        match daemon_client::run(&options, &path_context) {
            daemon_client::Outcome::Exit(code) => {
                let _ = std::io::stdout().flush();
                let _ = std::io::stderr().flush();
                std::process::exit(code);
            }
            daemon_client::Outcome::Direct => {}
        }
    }

    // Build the immutable compiler resource configuration before opening the
    // filesystem host. In test mode `--jobs` bounds test processes instead,
    // so the compiler configuration keeps automatic worker selection.
    let compiler_config =
        CompilerSessionConfig::with_workers(compile_pool_jobs(&options.mode, options.jobs))
            .expect("CLI job validation must agree with compiler configuration");
    let compiler_config =
        rue_compiler::unstable::with_lossless_syntax(compiler_config, options.lossless_syntax);
    let resolved_workers = compiler_config.workers();
    // Discover and load @import-ed modules from disk, transitively. Sema
    // resolves imports only against already-loaded files, so without this
    // step `const utils = @import("utils")` fails with E0704 unless the
    // user hand-lists every module on the command line (RUE-14).
    // Capture environment-derived resolution context exactly once for this
    // discovery epoch. Every compiler plan and identity decision receives this
    // immutable value; no discovery iteration rereads the environment.
    // One root spans the disjoint intervals that perform canonical compiler
    // work. RUE-890 made discovery's exact parse publishable, so a
    // compiler-owned `compile` span (as `compile_snapshot` opens) would
    // incorrectly report the discovery parse as a second timing root; the
    // driver owns the root and compiles through the compile-scope adapter.
    let compile_span = tracing::info_span!("compile", target = %options.target);
    // Explicit manifests carry no ambient authority. Their trusted std root
    // is a separate invocation input; legacy discovery retains RUE_STD_PATH.
    let captured_std_root = options
        .module_manifest_path
        .is_none()
        .then(|| env::var_os("RUE_STD_PATH").map(PathBuf::from))
        .flatten();
    let captured_manifest_std_root = options
        .manifest_std_root
        .as_deref()
        .filter(|path| !path.is_empty())
        .map(|path| path_context.anchor(Path::new(path)));
    #[cfg(rue_benchmark_allocations)]
    if options.benchmark_json {
        allocation::begin();
    }
    let mut compiler_host = {
        let _compile = compile_span.enter();
        let request = HostOpenRequest {
            root_source: &options.source_path,
            source_manifest_path: options.source_manifest_path.as_deref(),
            std_root: captured_std_root.as_deref(),
            compiler_config,
            path_context: &path_context,
        };
        let opened = match options.module_manifest_path.as_deref() {
            Some(manifest) => FilesystemCompilerHost::open_explicit_manifest(
                request,
                manifest,
                captured_manifest_std_root.as_deref(),
            ),
            None => FilesystemCompilerHost::open(request),
        };
        match opened {
            Ok(result) => result,
            Err(error) => report_source_load_error(error, options.error_format, &options.mode),
        }
    };

    let compile_options = CompileOptions {
        target: options.target,
        linker: options.linker.clone(),
        opt_level: options.opt_level,
        preview_features: options.preview_features.clone(),
        link_archives: options
            .link_archives
            .iter()
            .map(|path| path_context.anchor(path))
            .collect(),
        // A test request roots every test item in the closure; an executable
        // request roots none of them (ADR-0083 §1). This is the only place the
        // two differ, so `rue test` is one root set away from an ordinary
        // build all the way down.
        root_selection: match options.mode {
            DriverMode::Test => rue_compiler::RootSelection::Tests,
            DriverMode::Compile => rue_compiler::RootSelection::Executable,
        },
    };

    // Acquire any trusted toolchain modules a reached fallible intrinsic requires
    // but no `@import` pulled — the compiler-rooted std `Option` for a fallible
    // intrinsic, plus std `StrBuf` for `@read_line`'s `Option(StrBuf)` payload.
    // This runs the rooted, park-aware semantic attempt and satisfies exactly the
    // demands it parks on, so an unreachable helper never forces a std read; a
    // reached-body demand a broken or policy-denied toolchain cannot satisfy
    // surfaces as its own environmental / build-configuration error. Host
    // filesystem access lives outside the compiler's snapshot/query evaluation,
    // which is why the driver owns this loop rather than the session.
    //
    // INVARIANT: acquisition runs only when the run will analyze bodies — a normal
    // compile, or an `--emit` of a semantic stage (AIR and later). The park is
    // raised only by reached-body semantic analysis, so a pre-semantic `--emit`
    // (tokens/ast/rir/deps) presents its artifact without ever parking; gating the
    // loop out keeps such an emit at ZERO std reads even for a reached fallible
    // intrinsic with a broken std on disk. When it does run, it runs before both
    // emit and compile, matching the acquire-before-everything ordering.
    if options.emit_stages.is_empty()
        || emit::emit_requires_semantic(&options.emit_stages)
        || options.emit_stages.contains(&EmitStage::ModuleManifest)
    {
        let _compile = compile_span.enter();
        if let Err(error) = compiler_host.acquire_reached_toolchain_modules(&compile_options) {
            report_source_load_error(error, options.error_format, &options.mode);
        }
    }

    if options.watch {
        // Both watch modes drive the same loop over the same retained host;
        // only the cycle body differs (RUE-2023). Test mode's per-cycle
        // configuration is assembled here, where the parsed options still
        // exist, because the loop never returns.
        let mode = match options.mode {
            DriverMode::Test => watch::WatchMode::Test(Box::new(watch::TestWatch {
                repro_flags: test_repro_flags(&options, &path_context),
                repro_root: test_mode::absolute_spelling_at(
                    Path::new(&options.source_path),
                    path_context.working_directory(),
                ),
                repro_env: test_repro_env(captured_std_root.as_deref()),
                jobs: test_mode_jobs(options.jobs),
                target: options.target,
                opt_level: options.opt_level,
                test_candidates_path: options
                    .test_candidates_path
                    .as_deref()
                    .map(|path| path_context.anchor(Path::new(path)).display().to_string()),
                test_candidates_display_path: options.test_candidates_path.clone(),
                // Derived once for the process: consecutive cycles then
                // shuffle the same way, and a difference between two of them
                // is attributable to the edit rather than to the order.
                seed: options.test.seed.unwrap_or_else(test_mode::fresh_seed),
                options: options.test.clone(),
            })),
            DriverMode::Compile => watch::WatchMode::Executable {
                output_path: options.output_path,
            },
        };
        watch::run(watch::WatchRequest {
            host: compiler_host,
            compile_options,
            source_path: options.source_path,
            error_format: options.error_format,
            mode,
        });
    }

    #[cfg(rue_benchmark_allocations)]
    if options.benchmark_json {
        allocation::pause();
    }
    let source_snapshot = compiler_host.source_snapshot().clone();
    tracing::debug!(
        root = %compiler_host.root_path().display(),
        project_root = compiler_host.discovery_context().project_root(),
        std_root = compiler_host.discovery_context().std_root(),
        read_policy_revision = compiler_host.discovery_context().read_policy_revision(),
        accepted_reads = compiler_host.accepted_reads().len(),
        "source loading complete"
    );

    // Create multi-file diagnostic formatters from the snapshot's borrowed
    // views so diagnostics and compilation necessarily observe the same input.
    let source_infos = source_snapshot
        .files()
        .map(|source| (source.file_id, SourceInfo::new(source.source, source.path)))
        .collect();
    let diagnostics = DiagnosticOutput::new(options.error_format, source_infos);

    // Acquire the declared inventory under the host's read policy so a test
    // request can report against it (ADR-0083 §1). `rue test` is the consumer;
    // an ordinary build validates the input and carries it no further, so a
    // build rule writing a broken list fails the build it broke rather than
    // only the test run that would have read it.
    let test_candidate_inventory = match declared_test_candidates.as_deref() {
        Some(declared) => match compiler_host.acquire_test_candidates(declared) {
            Ok(inventory) => {
                tracing::debug!(
                    acquired_candidates = inventory.len(),
                    "test candidate inventory acquired"
                );
                Some(inventory)
            }
            Err(errors) => {
                diagnostics.print_errors(&errors);
                std::process::exit(driver_failure_exit_code(&options.mode));
            }
        },
        None => None,
    };

    // Output-mode compatibility (including `--emit` + `--benchmark-json`) was
    // already validated before any I/O by `emit::validate_output_modes` (RUE-798).

    // Handle emit modes with multi-file support
    if !options.emit_stages.is_empty() {
        {
            let _compile = compile_span.enter();
            if let Err(()) = emit::execute(emit::EmitRequest {
                host: &mut compiler_host,
                stages: &options.emit_stages,
                compile_options: compile_options.clone(),
                diagnostics: &diagnostics,
            }) {
                let accepted_inputs = options
                    .daemon_performance_json
                    .as_ref()
                    .map(|_| daemon_input_evidence(&compiler_host.watch_inputs()));
                daemon_client::write_performance_sidecar(
                    &options,
                    &path_context,
                    daemon_client::PerformanceObservation {
                        artifact: rue_driver::daemon::BuildKind::Analysis,
                        path: rue_perf_schema::ExecutionPath::DirectFresh,
                        service: None,
                        measurement: None,
                        direct_workers: Some(resolved_workers as u32),
                        accepted_input_identity: accepted_inputs.as_deref(),
                        transfer_ns: None,
                    },
                );
                std::process::exit(1);
            }
        }
        let accepted_inputs = options
            .daemon_performance_json
            .as_ref()
            .map(|_| daemon_input_evidence(&compiler_host.watch_inputs()));
        daemon_client::write_performance_sidecar(
            &options,
            &path_context,
            daemon_client::PerformanceObservation {
                artifact: rue_driver::daemon::BuildKind::Analysis,
                path: rue_perf_schema::ExecutionPath::DirectFresh,
                service: None,
                measurement: None,
                direct_workers: Some(resolved_workers as u32),
                accepted_input_identity: accepted_inputs.as_deref(),
                transfer_ns: None,
            },
        );
        drop(compile_span);
        // `--emit` and `--benchmark-json` both want stdout, so
        // `validate_output_modes` already refused the combination: this path
        // has no benchmark envelope to publish, only the human report.
        print_timing_output(&timing_data, options.time_passes, None);
        return;
    }

    // An import graph that did not close valid never reaches the compiler:
    // every compile-scope entry point of the host refuses it and publishes
    // discovery's own diagnostics instead. Compile mode reports that as its
    // ordinary rejected-program status `1`; `rue test` reports it as a runner
    // error, because ADR-0083 §2 gives a program that will not compile the same
    // status as a link failure — the run could not be performed — so an agent
    // branching on the exit status never has to also parse stderr.

    // `rue test` owns the rest of this process: it links the test image, runs
    // one process per selected test, and publishes the event stream on stdout
    // (ADR-0083 §2). It is placed after toolchain acquisition and before the
    // `--emit` and executable paths because it shares every step above and
    // none below — in particular it publishes no executable to the user's
    // output path, so the destination preflight below does not apply to it.
    if options.mode == DriverMode::Test {
        let exit = {
            let _compile = compile_span.enter();
            test_mode::run(test_mode::TestRequest {
                host: &mut compiler_host,
                compile_options: compile_options.clone(),
                options: options.test.clone(),
                diagnostics: &diagnostics,
                root: options.source_path.clone(),
                repro_flags: test_repro_flags(&options, &path_context),
                repro_root: test_mode::absolute_spelling_at(
                    Path::new(&options.source_path),
                    path_context.working_directory(),
                ),
                repro_env: test_repro_env(captured_std_root.as_deref()),
                jobs: test_mode_jobs(options.jobs),
                target: options.target,
                opt_level: options.opt_level,
                candidates: test_candidate_inventory,
            })
        };
        let accepted_inputs = options
            .daemon_performance_json
            .as_ref()
            .map(|_| daemon_input_evidence(&compiler_host.watch_inputs()));
        daemon_client::write_performance_sidecar(
            &options,
            &path_context,
            daemon_client::PerformanceObservation {
                artifact: rue_driver::daemon::BuildKind::TestImage,
                path: rue_perf_schema::ExecutionPath::DirectFresh,
                service: None,
                measurement: None,
                direct_workers: Some(resolved_workers as u32),
                accepted_input_identity: accepted_inputs.as_deref(),
                transfer_ns: None,
            },
        );
        let _ = std::io::stdout().flush();
        std::process::exit(exit.code());
    }

    // One shared cycle drives the destination preflight, the compile, the
    // publication, and the success line; `watch::run` drives the same one per
    // revision (RUE-1969).
    #[cfg(rue_benchmark_allocations)]
    if options.benchmark_json {
        allocation::resume();
    }
    let report = {
        let _compile = compile_span.enter();
        compile::drive_cycle(compile::CycleRequest {
            host: &mut compiler_host,
            options: &compile_options,
            diagnostics: &diagnostics,
            source_path: &options.source_path,
            output_path: &options.output_path,
            observation: compile::CycleObservation::OneShot,
            // `--benchmark-json` owns stdout, so the human success line would
            // corrupt the envelope a consumer is parsing.
            announcement: if options.benchmark_json {
                compile::Announcement::Silent
            } else {
                compile::Announcement::Completed
            },
        })
    };
    drop(compile_span);
    #[cfg(rue_benchmark_allocations)]
    if options.benchmark_json {
        allocation::finish();
    }
    let compile::CycleReport::Published(output) = report else {
        // Every diagnostic is already on the diagnostic stream. A one-shot
        // cycle is never canceled and never superseded, so the only remaining
        // outcome is a rejected program or a refused publication.
        let accepted_inputs = options
            .daemon_performance_json
            .as_ref()
            .map(|_| daemon_input_evidence(&compiler_host.watch_inputs()));
        daemon_client::write_performance_sidecar(
            &options,
            &path_context,
            daemon_client::PerformanceObservation {
                artifact: rue_driver::daemon::BuildKind::Executable,
                path: rue_perf_schema::ExecutionPath::DirectFresh,
                service: None,
                measurement: None,
                direct_workers: Some(resolved_workers as u32),
                accepted_input_identity: accepted_inputs.as_deref(),
                transfer_ns: None,
            },
        );
        std::process::exit(1);
    };
    let accepted_inputs = options
        .daemon_performance_json
        .as_ref()
        .map(|_| daemon_input_evidence(&compiler_host.watch_inputs()));
    daemon_client::write_performance_sidecar(
        &options,
        &path_context,
        daemon_client::PerformanceObservation {
            artifact: rue_driver::daemon::BuildKind::Executable,
            path: rue_perf_schema::ExecutionPath::DirectFresh,
            service: None,
            measurement: None,
            direct_workers: Some(resolved_workers as u32),
            accepted_input_identity: accepted_inputs.as_deref(),
            transfer_ns: None,
        },
    );

    // Publication may perform target-specific finalization (notably ad-hoc
    // Mach-O signing) after the linker produced its byte buffer. Benchmark
    // evidence must describe the artifact users can actually execute, so both
    // compiler and runner hash the published file rather than the
    // pre-publication linker buffer.
    let benchmark_emitted_output = if options.benchmark_json {
        let published_output_path = path_context.anchor(Path::new(&options.output_path));
        match std::fs::read(&published_output_path) {
            Ok(bytes) => Some(EmittedOutput::of(&bytes)),
            Err(error) => {
                eprintln!(
                    "Error: could not verify published benchmark output '{}': {error}",
                    published_output_path.display()
                );
                std::process::exit(1);
            }
        }
    } else {
        None
    };

    let report = match (timing_data.as_ref(), benchmark_emitted_output) {
        (Some(timing), Some(emitted_output)) => Some(benchmark_report(
            timing,
            &options,
            resolved_workers,
            output.unstable_resolved_link(),
            &source_snapshot,
            output.unstable_metrics(),
            emitted_output,
        )),
        _ => None,
    };
    print_timing_output(&timing_data, options.time_passes, report.as_ref());
    exit_successful_native_compile();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn benchmark_work_projection_preserves_structural_counters() {
        let metrics = rue_compiler::unstable::OneShotMetrics {
            provider_observations: rue_compiler::unstable::ProviderObservationMetrics {
                name_lookups: 2,
                import_lookups: 3,
                method_candidates: 5,
                operator_candidates: 7,
                identity_facts: 11,
                signature_facts: 13,
                type_facts: 17,
                const_facts: 19,
                materializations: 23,
                shared_payload_materializations: 3,
                owned_payload_materializations: 20,
                const_materializations: 2,
                nominal_materializations: 3,
                function_materializations: 11,
                method_materializations: 7,
                nominal_materialization_reuses: 8,
                function_materialization_reuses: 10,
                anonymous_facts: 29,
                producer_facts: 31,
                toolchain_facts: 37,
                declaration_facts: 60,
                import_nominal_registration_requests: 41,
                import_nominal_type_visits: 43,
                import_named_nominal_probes: 47,
                import_named_nominal_complete_hits: 53,
                import_named_nominal_cycle_hits: 59,
                import_named_nominals_registered: 61,
                import_nominal_type_edges_traversed: 67,
                import_anonymous_nominals_registered: 71,
                ..Default::default()
            },
            semantic: rue_compiler::unstable::SemanticMetrics {
                cfg: rue_compiler::unstable::SemanticCfgMetrics {
                    materialization_index_builds: 1,
                    materialization_declarations_scanned: 31,
                    materialization_anonymous_nominals_scanned: 7,
                    materialization_type_nodes_scanned: 47,
                    materialization_fact_selections: 11,
                    materialization_declarations_selected: 13,
                    materialization_anonymous_nominals_selected: 17,
                    materialization_callables_selected: 19,
                    materialization_nominal_metadata_selected: 21,
                    materialization_modules_selected: 23,
                    materialization_builtin_nominals_selected: 29,
                    materialization_required_types_selected: 31,
                    prerequisite_stable_types_scanned: 37,
                    prerequisite_layout_requests: 41,
                    prerequisite_drop_glue_requests: 47,
                    optimization_passes: rue_compiler::unstable::CfgOptimizationMetrics {
                        dce_instructions_removed: 51,
                        dce_blocks_removed: 52,
                        forward_dominator_computations: 53,
                        cse_dominator_computations: 59,
                        licm_forest_computations: 61,
                        licm_hoist_workspace_growths: 67,
                        licm_use_index_users_visited: 68,
                        licm_use_index_edges_visited: 69,
                        licm_use_index_domain_entries_initialized: 70,
                        unroll_forest_computations: 71,
                        preheader_normalization_verifier_dominator_computations: 73,
                        publication_verifier_dominator_computations: 79,
                        accessor_splice_imported_callee_verifier_dominator_computations: 81,
                        accessor_splice_preoptimization_verifier_dominator_computations: 83,
                        general_inline_splice_imported_callee_verifier_dominator_computations: 87,
                        inline_splice_pre_reoptimization_verifier_dominator_computations: 89,
                        ..Default::default()
                    },
                    ..Default::default()
                },
                ..Default::default()
            },
            query_runtime: rue_compiler::unstable::QueryRuntimeMetrics {
                claims: 41,
                reuses: 43,
                joins: 47,
                declined_joins: 2,
                body_completions: 53,
                red_publications: 59,
                green_publications: 61,
                cancellations: 67,
                cycles: 71,
                validation: rue_compiler::unstable::QueryValidationMetrics {
                    traversals: 3,
                    dependency_observations: 11,
                    memo_hits: 7,
                    memo_misses: 2,
                    duplicate_terminal_lease_observations: 5,
                    ..Default::default()
                },
                display_identities: rue_compiler::unstable::QueryDisplayIdentityMetrics {
                    memo_node_materializations: 19,
                    memo_node_bytes: 113,
                    structured_wait_materializations: 23,
                    structured_wait_bytes: 211,
                    abort_fallback_materializations: 2,
                    abort_fallback_bytes: 17,
                },
                retention_enforcements: 13,
                retention_scan_entries: 17,
                ..Default::default()
            },
            ..Default::default()
        };
        let projected = benchmark_compiler_work(metrics);
        assert_eq!(projected.semantic_provider.name_lookups, 2);
        assert_eq!(projected.semantic_provider.import_lookups, 3);
        assert_eq!(projected.semantic_provider.method_candidates, 5);
        assert_eq!(projected.semantic_provider.operator_candidates, 7);
        assert_eq!(projected.semantic_provider.declaration_facts, 60);
        assert_eq!(projected.semantic_provider.identity_facts, 11);
        assert_eq!(projected.semantic_provider.signature_facts, 13);
        assert_eq!(projected.semantic_provider.type_facts, 17);
        assert_eq!(projected.semantic_provider.const_facts, 19);
        assert_eq!(
            projected.semantic_provider.declaration_facts,
            projected.semantic_provider.identity_facts
                + projected.semantic_provider.signature_facts
                + projected.semantic_provider.type_facts
                + projected.semantic_provider.const_facts
        );
        assert_eq!(projected.semantic_provider.materializations, 23);
        assert_eq!(
            projected.semantic_provider.materializations,
            projected.semantic_provider.shared_payload_materializations
                + projected.semantic_provider.owned_payload_materializations
        );
        assert_eq!(projected.semantic_provider.const_materializations, 2);
        assert_eq!(projected.semantic_provider.nominal_materializations, 3);
        assert_eq!(projected.semantic_provider.function_materializations, 11);
        assert_eq!(projected.semantic_provider.method_materializations, 7);
        assert_eq!(
            projected.semantic_provider.nominal_materialization_reuses,
            8
        );
        assert_eq!(
            projected.semantic_provider.function_materialization_reuses,
            10
        );
        assert_eq!(
            projected.semantic_provider.materializations,
            projected.semantic_provider.const_materializations
                + projected.semantic_provider.nominal_materializations
                + projected.semantic_provider.function_materializations
                + projected.semantic_provider.method_materializations
        );
        assert_eq!(projected.semantic_provider.anonymous_facts, 29);
        assert_eq!(projected.semantic_provider.producer_facts, 31);
        assert_eq!(projected.semantic_provider.toolchain_facts, 37);
        assert_eq!(
            projected
                .semantic_provider
                .import_nominal_registration_requests,
            41
        );
        assert_eq!(projected.semantic_provider.import_nominal_type_visits, 43);
        assert_eq!(projected.semantic_provider.import_named_nominal_probes, 47);
        assert_eq!(
            projected
                .semantic_provider
                .import_named_nominal_complete_hits,
            53
        );
        assert_eq!(
            projected.semantic_provider.import_named_nominal_cycle_hits,
            59
        );
        assert_eq!(
            projected.semantic_provider.import_named_nominals_registered,
            61
        );
        assert_eq!(
            projected
                .semantic_provider
                .import_nominal_type_edges_traversed,
            67
        );
        assert_eq!(
            projected
                .semantic_provider
                .import_anonymous_nominals_registered,
            71
        );
        assert_eq!(projected.cfg_materialization.index_builds, 1);
        assert_eq!(projected.cfg_materialization.declarations_scanned, 31);
        assert_eq!(projected.cfg_materialization.anonymous_nominals_scanned, 7);
        assert_eq!(projected.cfg_materialization.type_nodes_scanned, 47);
        assert_eq!(projected.cfg_materialization.fact_selections, 11);
        assert_eq!(projected.cfg_materialization.declarations_selected, 13);
        assert_eq!(
            projected.cfg_materialization.anonymous_nominals_selected,
            17
        );
        assert_eq!(projected.cfg_materialization.callables_selected, 19);
        assert_eq!(projected.cfg_materialization.nominal_metadata_selected, 21);
        assert_eq!(projected.cfg_materialization.modules_selected, 23);
        assert_eq!(projected.cfg_materialization.builtin_nominals_selected, 29);
        assert_eq!(projected.cfg_materialization.required_types_selected, 31);
        assert_eq!(projected.cfg_prerequisites.stable_types_scanned, 37);
        assert_eq!(projected.cfg_prerequisites.layout_requests, 41);
        assert_eq!(projected.cfg_prerequisites.type_fact_requests, 0);
        assert_eq!(projected.cfg_prerequisites.drop_glue_requests, 47);
        assert_eq!(projected.cfg_optimization.dce_instructions_removed, 51);
        assert_eq!(projected.cfg_optimization.dce_blocks_removed, 52);
        assert_eq!(
            projected.cfg_optimization.forward_dominator_computations,
            53
        );
        assert_eq!(projected.cfg_optimization.cse_dominator_computations, 59);
        assert_eq!(projected.cfg_optimization.licm_forest_computations, 61);
        assert_eq!(projected.cfg_optimization.licm_hoist_workspace_growths, 67);
        assert_eq!(projected.cfg_optimization.licm_use_index_users_visited, 68);
        assert_eq!(projected.cfg_optimization.licm_use_index_edges_visited, 69);
        assert_eq!(
            projected
                .cfg_optimization
                .licm_use_index_domain_entries_initialized,
            70
        );
        assert_eq!(projected.cfg_optimization.unroll_forest_computations, 71);
        assert_eq!(
            projected
                .cfg_optimization
                .preheader_normalization_verifier_dominator_computations,
            73
        );
        assert_eq!(
            projected
                .cfg_optimization
                .publication_verifier_dominator_computations,
            79
        );
        assert_eq!(
            projected
                .cfg_optimization
                .accessor_splice_imported_callee_verifier_dominator_computations,
            81
        );
        assert_eq!(
            projected
                .cfg_optimization
                .accessor_splice_preoptimization_verifier_dominator_computations,
            83
        );
        assert_eq!(
            projected
                .cfg_optimization
                .general_inline_splice_imported_callee_verifier_dominator_computations,
            87
        );
        assert_eq!(
            projected
                .cfg_optimization
                .inline_splice_pre_reoptimization_verifier_dominator_computations,
            89
        );
        let runtime = projected.query_runtime;
        assert_eq!(runtime.claims, 41);
        assert_eq!(runtime.reuses, 43);
        assert_eq!(runtime.joins, 47);
        assert_eq!(runtime.declined_joins, 2);
        assert_eq!(runtime.body_completions, 53);
        assert_eq!(runtime.red_publications, 59);
        assert_eq!(runtime.green_publications, 61);
        assert_eq!(runtime.cancellations, 67);
        assert_eq!(runtime.cycles, 71);
        assert_eq!(runtime.validation.traversals, 3);
        assert_eq!(runtime.validation.dependency_observations, 11);
        assert_eq!(runtime.validation.memo_hits, 7);
        assert_eq!(runtime.validation.memo_misses, 2);
        assert_eq!(runtime.validation.duplicate_terminal_lease_observations, 5);
        assert_eq!(runtime.retention_enforcements, 13);
        assert_eq!(runtime.retention_scan_entries, 17);
        assert_eq!(runtime.display_identities.memo_node_materializations, 19);
        assert_eq!(runtime.display_identities.memo_node_bytes, 113);
        assert_eq!(
            runtime.display_identities.structured_wait_materializations,
            23
        );
        assert_eq!(runtime.display_identities.structured_wait_bytes, 211);
        assert_eq!(
            runtime.display_identities.abort_fallback_materializations,
            2
        );
        assert_eq!(runtime.display_identities.abort_fallback_bytes, 17);
    }
    use tracing_subscriber::layer::SubscriberExt as _;

    fn test_snapshot(root: FileId, sources: &[(FileId, &str, &str, &str)]) -> SourceSnapshot {
        let physical_paths = sources
            .iter()
            .map(|(file_id, physical, _, _)| (*file_id, (*physical).to_owned()))
            .collect();
        let logical_paths = sources
            .iter()
            .map(|(file_id, _, logical, _)| (*file_id, (*logical).to_owned()))
            .collect();
        let contents = sources
            .iter()
            .map(|(file_id, _, _, source)| (*file_id, Arc::new((*source).to_owned())))
            .collect();
        let metadata = SourceMetadata::new(root, physical_paths, logical_paths).unwrap();
        SourceSnapshot::new(metadata, contents).unwrap()
    }

    struct TestDir {
        path: PathBuf,
    }

    impl TestDir {
        fn new(name: &str) -> Self {
            let unique = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path =
                std::env::temp_dir().join(format!("rue-{name}-{}-{unique}", std::process::id()));
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }

        fn write(&self, relative: &str, content: &str) -> PathBuf {
            let path = self.path.join(relative);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(&path, content).unwrap();
            path
        }
    }

    #[test]
    fn toolchain_acquisition_timing_excludes_the_semantic_probe() {
        let project = TestDir::new("toolchain-timing-project");
        let stdlib = TestDir::new("toolchain-timing-std");
        let plain = project.write("plain.rue", "fn main() -> i32 { 0 }");
        let fallible = project.write(
            "fallible.rue",
            "fn main() -> i32 { let _ = @parse_i64(\"1\"); 0 }",
        );
        stdlib.write(
            "option.rue",
            "pub fn Option(comptime T: type) -> type { enum { Some(T), None } }",
        );
        let std_root = fs::canonicalize(&stdlib.path).unwrap();

        let measure = |root: &Path| {
            let data = timing::TimingData::new();
            let subscriber =
                tracing_subscriber::registry().with(timing::TimingLayer::new(data.clone()));
            tracing::subscriber::with_default(subscriber, || {
                let mut host = FilesystemCompilerHost::open(HostOpenRequest {
                    root_source: root.to_string_lossy().as_ref(),
                    source_manifest_path: None,
                    std_root: Some(&std_root),
                    compiler_config: CompilerSessionConfig::default(),
                    path_context: &HostPathContext::capture().unwrap(),
                })
                .unwrap();
                host.acquire_reached_toolchain_modules(&CompileOptions::default())
                    .unwrap();
            });
            data.pass_duration_distribution("toolchain_acquisition")
                .count
        };

        assert_eq!(
            measure(&plain),
            0,
            "a semantic readiness probe with no park is not acquisition work"
        );
        assert_eq!(
            measure(&fallible),
            1,
            "one parked trusted-module acquisition owns one timing span"
        );
    }

    #[test]
    fn discovery_parse_and_pipeline_share_the_cli_compile_root() {
        let dir = TestDir::new("timed-discovery-root");
        let main = dir.write(
            "main.rue",
            "const helper = @import(\"helper.rue\");\nfn main() -> i32 { helper.value() }\n",
        );
        dir.write("helper.rue", "pub fn value() -> i32 { 0 }\n");
        let root_source = main.to_string_lossy().into_owned();
        let data = timing::TimingData::new();
        let subscriber =
            tracing_subscriber::registry().with(timing::TimingLayer::new(data.clone()));

        tracing::subscriber::with_default(subscriber, || {
            let compile_span = tracing::info_span!("compile", target = "test");
            let mut host = {
                let _compile = compile_span.enter();
                FilesystemCompilerHost::open(HostOpenRequest {
                    root_source: &root_source,
                    source_manifest_path: None,
                    std_root: None,
                    compiler_config: CompilerSessionConfig::default(),
                    path_context: &HostPathContext::capture().unwrap(),
                })
                .unwrap()
            };
            assert_eq!(host.source_snapshot().len(), 2);
            assert_eq!(host.accepted_reads().len(), 2);
            assert_eq!(host.root_path(), main);
            assert_eq!(
                host.discovery_context().project_root(),
                dir.path.to_string_lossy().as_ref()
            );
            {
                let _compile = compile_span.enter();
                host.executable_in_compile_scope(&CompileOptions::default())
                    .unwrap();
            }
            drop(compile_span);
        });

        let edges = data.parent_edges();
        // Discovery parsing now sits under the driver's own source-loading
        // phases (RUE-786) rather than directly under the root, so assert the
        // whole chain: the parse must still reach `compile`, and each link
        // names the phase that owns that share of discovery time.
        for expected in [
            ("compile", "source_loading"),
            ("source_loading", "import_discovery_round"),
            ("import_discovery_round", "import_plan"),
            ("import_plan", "import_stage"),
            ("import_stage", "import_parse_staging"),
            ("import_parse_staging", "parse_program"),
            ("parse_program", "parse_file"),
        ] {
            assert!(
                edges.contains(&(expected.0.to_owned(), expected.1.to_owned())),
                "discovery parse escaped the compile root at {expected:?}: {edges:?}"
            );
        }
        assert!(
            edges.contains(&("compile".to_owned(), "compile_pipeline".to_owned())),
            "post-discovery pipeline escaped the compile root: {edges:?}"
        );
        let timing = data.to_benchmark_report("test", "test", None, None, None);
        for pass in &timing.passes {
            if pass.name == "compile" {
                assert_eq!(pass.invocations, 1);
                assert_eq!(pass.root_invocations, 1);
                assert_eq!(pass.leaf_invocations, 0);
            } else {
                assert_eq!(pass.root_invocations, 0, "{}", pass.name);
            }
        }
    }

    #[test]
    fn watch_cycle_preserves_last_good_output_across_error_and_fix() {
        let dir = TestDir::new("watch-error-fix");
        let main = dir.write("main.rue", "fn main() -> i32 { 1 }\n");
        let destination = dir.path.join("program");
        let mut host = FilesystemCompilerHost::open(HostOpenRequest {
            root_source: main.to_str().unwrap(),
            source_manifest_path: None,
            std_root: None,
            compiler_config: CompilerSessionConfig::default(),
            path_context: &HostPathContext::capture().unwrap(),
        })
        .unwrap();
        let options = CompileOptions::default();

        // The watch loop's own cycle, minus the monitor: nothing supersedes it,
        // so every outcome is the cycle's own.
        let compile_cycle = |host: &mut FilesystemCompilerHost| {
            let snapshot = host.source_snapshot().clone();
            let source_infos = snapshot
                .files()
                .map(|source| (source.file_id, SourceInfo::new(source.source, source.path)))
                .collect();
            let diagnostics = DiagnosticOutput::new(ErrorFormat::Text, source_infos);
            let inputs = host.watch_inputs();
            let settled = || false;
            matches!(
                compile::drive_cycle(compile::CycleRequest {
                    host,
                    options: &options,
                    diagnostics: &diagnostics,
                    source_path: "main.rue",
                    output_path: destination.to_str().unwrap(),
                    observation: compile::CycleObservation::Watch {
                        inputs,
                        cancellation: rue_compiler::unstable::CompilationCancellation::new(),
                        superseded: &settled,
                    },
                    announcement: compile::Announcement::Silent,
                }),
                compile::CycleReport::Published(_)
            )
        };

        assert!(compile_cycle(&mut host), "initial watch cycle must publish");
        let first = fs::read(&destination).unwrap();

        fs::write(&main, "fn main() -> i32 { missing }\n").unwrap();
        host.reobserve().unwrap();
        assert!(
            !compile_cycle(&mut host),
            "a rejected program must not publish"
        );
        assert_eq!(fs::read(&destination).unwrap(), first);

        fs::write(&main, "fn main() -> i32 { 2 }\n").unwrap();
        host.reobserve().unwrap();
        assert!(compile_cycle(&mut host), "fixed watch cycle must publish");
        assert_ne!(fs::read(&destination).unwrap(), first);
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    /// Helper to extract Options from ParseResult, panicking if not Options.
    fn unwrap_options(result: ParseResult) -> Options {
        match result {
            ParseResult::Options(opts) => *opts,
            ParseResult::Error => panic!("Expected Options, got Error"),
            ParseResult::Exit => panic!("Expected Options, got Exit"),
            ParseResult::Explain(_) => panic!("Expected Options, got Explain"),
            ParseResult::Daemon(_) => panic!("Expected Options, got Daemon"),
        }
    }

    /// Helper to check if result is an error.
    fn is_error(result: &ParseResult) -> bool {
        matches!(result, ParseResult::Error)
    }

    /// Helper to check if result is an exit.
    fn is_exit(result: &ParseResult) -> bool {
        matches!(result, ParseResult::Exit)
    }

    // ========== Basic parsing tests ==========

    #[test]
    fn parse_source_file_only() {
        let opts = unwrap_options(parse_args_from(&["source.rue"]));
        assert_eq!(opts.source_path, "source.rue");
        assert_eq!(opts.output_path, "a.out");
    }

    #[test]
    fn parse_source_and_output() {
        let opts = unwrap_options(parse_args_from(&["source.rue", "output"]));
        assert_eq!(opts.source_path, "source.rue");
        assert_eq!(opts.output_path, "output");
    }

    #[test]
    fn parse_source_manifest() {
        let opts = unwrap_options(parse_args_from(&[
            "--source-manifest",
            "sources.manifest",
            "source.rue",
        ]));
        assert_eq!(opts.source_path, "source.rue");
        assert_eq!(
            opts.source_manifest_path.as_deref(),
            Some("sources.manifest")
        );
    }

    #[test]
    fn parse_source_manifest_missing_value() {
        assert!(is_error(&parse_args_from(&[
            "source.rue",
            "--source-manifest",
        ])));
    }

    #[test]
    fn parse_explicit_module_manifest_and_std_root() {
        let opts = unwrap_options(parse_args_from(&[
            "--module-manifest",
            "modules.json",
            "--manifest-std-root",
            "std",
            "source.rue",
        ]));
        assert_eq!(opts.module_manifest_path.as_deref(), Some("modules.json"));
        assert_eq!(opts.manifest_std_root.as_deref(), Some("std"));
    }

    #[test]
    fn manifest_std_root_requires_manifest() {
        assert!(is_error(&parse_args_from(&[
            "--manifest-std-root",
            "std",
            "source.rue",
        ])));
    }

    #[test]
    fn parse_test_candidates() {
        let opts = unwrap_options(parse_args_from(&[
            "--test-candidates",
            "test-candidates.list",
            "source.rue",
        ]));
        assert_eq!(opts.source_path, "source.rue");
        assert_eq!(
            opts.test_candidates_path.as_deref(),
            Some("test-candidates.list")
        );
    }

    #[test]
    fn parse_test_candidates_missing_value() {
        assert!(is_error(&parse_args_from(&[
            "source.rue",
            "--test-candidates"
        ])));
    }

    /// Two declared candidate sets describe two build targets. Last-wins would
    /// silently report against one of them, so a repeat is refused.
    #[test]
    fn parse_test_candidates_rejects_a_repeat() {
        assert!(is_error(&parse_args_from(&[
            "--test-candidates",
            "one.list",
            "--test-candidates",
            "two.list",
            "source.rue",
        ])));
    }

    /// A candidate list is inert outside test mode: it neither becomes a source
    /// nor changes the compiled root or output.
    #[test]
    fn parse_test_candidates_leaves_the_rest_of_the_request_alone() {
        let opts = unwrap_options(parse_args_from(&[
            "--test-candidates",
            "test-candidates.list",
            "-o",
            "prog",
            "source.rue",
        ]));
        assert_eq!(opts.source_path, "source.rue");
        assert_eq!(opts.output_path, "prog");
        assert!(opts.emit_stages.is_empty());
    }

    #[test]
    fn every_value_taking_option_is_documented_and_demands_a_value() {
        let help = usage_text();
        for option in VALUE_TAKING_OPTIONS {
            assert!(
                help.contains(option),
                "value-taking option {option} is missing from the help text"
            );
            assert!(
                is_error(&parse_args_from(&["source.rue", option])),
                "value-taking option {option} accepted a missing value"
            );
        }
    }

    #[test]
    fn parse_no_args_returns_error() {
        assert!(is_error(&parse_args_from(&[])));
    }

    // ========== `rue test` subcommand dispatch (ADR-0083 §2) ==========
    //
    // The dispatch rule is "the first argument that is neither a flag nor a
    // flag's value is exactly `test`". Every case below is one way that scan
    // can go wrong, and the value-aware half is what keeps an ordinary build
    // from silently becoming a test run.

    #[test]
    fn test_is_the_subcommand_when_it_leads_the_command_line() {
        assert_eq!(test_subcommand_index(&["test", "main.rue"]), Some(0));
        let options = unwrap_options(parse_args_from(&["test", "main.rue"]));
        assert_eq!(options.mode, DriverMode::Test);
        assert_eq!(options.source_path, "main.rue");
    }

    /// Flags may precede the subcommand: `rue --preview x test main.rue` is a
    /// test run, and `x` is the preview's value rather than a word of its own.
    #[test]
    fn lossless_syntax_accepts_every_mode_and_defaults_to_off() {
        use rue_compiler::unstable::LosslessSyntaxMode;
        let options = unwrap_options(parse_args_from(&["source.rue"]));
        assert_eq!(options.lossless_syntax, LosslessSyntaxMode::Off);
        for mode in LosslessSyntaxMode::ALL {
            let options = unwrap_options(parse_args_from(&[
                "--lossless-syntax",
                mode.name(),
                "source.rue",
            ]));
            assert_eq!(options.lossless_syntax, mode);
        }
    }

    #[test]
    fn lossless_syntax_rejects_unknown_values_a_missing_value_and_the_daemon() {
        for args in [
            &["--lossless-syntax", "full", "source.rue"][..],
            &["--lossless-syntax", "Tree", "source.rue"][..],
            &["source.rue", "--lossless-syntax"][..],
            &[
                "--daemon",
                "required",
                "--lossless-syntax",
                "tree",
                "source.rue",
            ][..],
            &["--daemon", "auto", "--lossless-syntax", "off", "source.rue"][..],
        ] {
            assert!(
                matches!(parse_args_from(args), ParseResult::Error),
                "{args:?} must be rejected"
            );
        }
    }

    #[test]
    fn flags_before_the_subcommand_do_not_hide_it() {
        assert_eq!(
            test_subcommand_index(&["--preview", "test_infra", "test", "main.rue"]),
            Some(2)
        );
        let options = unwrap_options(parse_args_from(&[
            "--preview",
            "test_infra",
            "-O2",
            "--jobs",
            "3",
            "test",
            "main.rue",
        ]));
        assert_eq!(options.mode, DriverMode::Test);
        assert_eq!(options.source_path, "main.rue");
        assert_eq!(options.jobs, 3);
        assert_eq!(options.opt_level, OptLevel::O2);
    }

    #[test]
    fn flags_after_the_subcommand_parse_as_usual() {
        let options = unwrap_options(parse_args_from(&[
            "test",
            "main.rue",
            "--filter",
            "parse",
            "--exact",
            "--filter",
            "lex",
            "--format",
            "json",
            "--seed",
            "417",
            "--timeout-ms",
            "500",
            "--shard",
            "1/4",
            "--list",
        ]));
        assert_eq!(options.mode, DriverMode::Test);
        assert_eq!(options.test.filters, vec!["parse", "lex"]);
        assert!(options.test.exact);
        assert_eq!(options.test.format, test_mode::OutputFormat::Json);
        assert_eq!(options.test.seed, Some(417));
        assert_eq!(options.test.timeout_ms, 500);
        assert_eq!(
            options.test.shard,
            Some(test_mode::selection::Shard { index: 1, count: 4 })
        );
        assert!(options.test.list);
    }

    /// The reason the scan has to be value-aware at all: `-o` takes a value,
    /// so `test` here is an output name and the invocation stays an ordinary
    /// build.
    #[test]
    fn an_output_named_test_is_not_the_subcommand() {
        assert_eq!(test_subcommand_index(&["-o", "test", "prog.rue"]), None);
        let options = unwrap_options(parse_args_from(&["-o", "test", "prog.rue"]));
        assert_eq!(options.mode, DriverMode::Compile);
        assert_eq!(options.output_path, "test");
        assert_eq!(options.source_path, "prog.rue");
    }

    #[test]
    fn performance_sidecar_values_do_not_select_or_hide_test_mode() {
        let ordinary = unwrap_options(parse_args_from(&[
            "--daemon-performance-json",
            "test",
            "prog.rue",
        ]));
        assert_eq!(ordinary.mode, DriverMode::Compile);
        assert_eq!(ordinary.daemon_performance_json.as_deref(), Some("test"));
        let tests = unwrap_options(parse_args_from(&[
            "--daemon",
            "required",
            "--daemon-performance-json",
            "report.json",
            "test",
            "prog.rue",
        ]));
        assert_eq!(tests.mode, DriverMode::Test);
        assert_eq!(tests.daemon, daemon_client::DaemonMode::Required);
    }

    /// The same trap for every other value-taking option, checked
    /// mechanically so a new one cannot be added without joining the scan.
    #[test]
    fn no_value_taking_option_lets_its_value_become_the_subcommand() {
        for option in VALUE_TAKING_OPTIONS {
            assert_eq!(
                test_subcommand_index(&[option, "test", "prog.rue"]),
                None,
                "{option}'s value was read as the subcommand"
            );
        }
    }

    /// A root module actually named `test` is spelled `./test`, which the scan
    /// does not match because it compares the whole argument.
    #[test]
    fn a_root_named_test_is_reachable_as_a_relative_path() {
        assert_eq!(test_subcommand_index(&["./test"]), None);
        let options = unwrap_options(parse_args_from(&["./test"]));
        assert_eq!(options.mode, DriverMode::Compile);
        assert_eq!(options.source_path, "./test");

        assert_eq!(test_subcommand_index(&["test", "./test"]), Some(0));
        let options = unwrap_options(parse_args_from(&["test", "./test"]));
        assert_eq!(options.mode, DriverMode::Test);
        assert_eq!(options.source_path, "./test");
    }

    /// `test` only dispatches in first position among non-flags: a second
    /// positional is an extra source, which the one-root rule refuses.
    #[test]
    fn test_after_another_positional_is_not_the_subcommand() {
        assert_eq!(test_subcommand_index(&["main.rue", "test"]), None);
        assert!(is_error(&parse_args_from(&["main.rue", "test", "extra"])));
    }

    #[test]
    fn a_test_run_takes_exactly_one_root_source() {
        assert!(is_error(&parse_args_from(&["test"])));
        assert!(is_error(&parse_args_from(&["test", "a.rue", "b.rue"])));
    }

    #[test]
    fn test_mode_defaults_match_the_documented_ones() {
        let options = unwrap_options(parse_args_from(&["test", "main.rue"]));
        assert!(!options.test.list);
        assert!(options.test.filters.is_empty());
        assert!(!options.test.exact);
        assert_eq!(options.test.format, test_mode::OutputFormat::Human);
        assert_eq!(options.test.timeout_ms, test_mode::DEFAULT_TIMEOUT_MS);
        assert_eq!(options.test.shard, None);
        // No seed until the run derives and reports one.
        assert_eq!(options.test.seed, None);
    }

    /// Test mode joins the driver's mode validation rather than growing its
    /// own; every conflict is over one resource the two modes both want.
    #[test]
    fn test_mode_refuses_every_incompatible_flag() {
        let conflicts: &[(&[&str], &str)] = &[
            (&["test", "main.rue", "--emit", "ast"], "--emit"),
            (
                &["test", "main.rue", "--benchmark-json"],
                "--benchmark-json",
            ),
            (&["test", "main.rue", "--time-passes"], "--time-passes"),
            (&["test", "main.rue", "-o", "prog"], "-o/--output"),
            (&["test", "main.rue", "--output", "prog"], "-o/--output"),
            // `--watch` is not one of them, but a listing is: an inventory is
            // an inventory of one revision, and a watcher has no one revision
            // (RUE-2023).
            (&["test", "main.rue", "--watch", "--list"], "--list"),
        ];
        for (args, flag) in conflicts {
            let options = unwrap_options(parse_args_from(args));
            let error = validate_mode_combinations(&options)
                .expect_err(&format!("{flag} must conflict with `rue test`"));
            assert!(error.contains(flag), "{error}");
        }
    }

    /// `rue test --watch` is the whole point of RUE-2023: one retained
    /// compiler running one cycle per accepted source revision, rather than a
    /// combination the driver refuses.
    #[test]
    fn test_mode_accepts_watch_with_every_other_test_flag() {
        let options = unwrap_options(parse_args_from(&[
            "test",
            "main.rue",
            "--watch",
            "--filter",
            "x",
            "--format",
            "json",
            "--timeout-ms",
            "10",
            "--shard",
            "1/2",
            "--seed",
            "1",
            "-j2",
        ]));
        assert!(options.watch);
        assert_eq!(options.mode, DriverMode::Test);
        assert!(validate_mode_combinations(&options).is_ok());
        assert!(validate_watch_modes(&options).is_ok());
    }

    /// The reverse direction: a test-only flag outside test mode is refused by
    /// name. Ignoring it would let a mistyped invocation look like it worked.
    #[test]
    fn compile_mode_refuses_a_test_only_flag_by_name() {
        for flag in [
            vec!["--list"],
            vec!["--filter", "x"],
            vec!["--exact"],
            vec!["--format", "json"],
            vec!["--timeout-ms", "10"],
            vec!["--shard", "1/2"],
            vec!["--seed", "1"],
        ] {
            let mut args = vec!["main.rue"];
            args.extend(flag.iter().copied());
            let options = unwrap_options(parse_args_from(&args));
            let error = validate_mode_combinations(&options)
                .expect_err(&format!("{:?} must be test-only", flag[0]));
            assert!(error.contains(flag[0]), "{error}");
            assert!(error.contains("rue test"), "{error}");
        }
    }

    /// `--test-candidates` is not test-only: an ordinary build validates the
    /// list so a broken build rule fails the build it broke (ADR-0083 §1).
    #[test]
    fn test_candidates_stays_valid_outside_test_mode() {
        let options = unwrap_options(parse_args_from(&[
            "--test-candidates",
            "c.list",
            "main.rue",
        ]));
        assert!(validate_mode_combinations(&options).is_ok());
    }

    #[test]
    fn a_valid_test_invocation_passes_mode_validation() {
        let options = unwrap_options(parse_args_from(&[
            "test",
            "main.rue",
            "--preview",
            "test_infra",
            "--target",
            "x86-64-linux",
            "-O1",
            "--jobs",
            "2",
            "--error-format",
            "json",
        ]));
        assert!(validate_mode_combinations(&options).is_ok());
    }

    #[test]
    fn malformed_test_flag_values_are_rejected() {
        assert!(is_error(&parse_args_from(&[
            "test", "main.rue", "--format", "ndjson"
        ])));
        assert!(is_error(&parse_args_from(&[
            "test",
            "main.rue",
            "--timeout-ms",
            "0"
        ])));
        assert!(is_error(&parse_args_from(&[
            "test",
            "main.rue",
            "--timeout-ms",
            "soon"
        ])));
        assert!(is_error(&parse_args_from(&[
            "test", "main.rue", "--seed", "-1"
        ])));
        assert!(is_error(&parse_args_from(&[
            "test", "main.rue", "--shard", "3/2"
        ])));
    }

    /// A test request roots the closure's test items; an executable request
    /// roots none of them. This is the only place the two differ.
    #[test]
    fn the_repro_flags_reconstruct_the_image_configuration() {
        let options = unwrap_options(parse_args_from(&[
            "test",
            "main.rue",
            "--target",
            "x86-64-linux",
            "-O2",
            "--preview",
            "test_infra",
            "--timeout-ms",
            "500",
            "--source-manifest",
            "sources.manifest",
            "--module-manifest",
            "modules.json",
            "--manifest-std-root",
            "std",
        ]));
        let context = HostPathContext::capture().unwrap();
        let flags = test_repro_flags(&options, &context);
        // The manifest is absolutized rather than repeated: the `rue_test`
        // rule spells it as a project-relative buck-out path, and a repro is
        // run from somewhere else (RUE-2020).
        let manifest = test_mode::absolute_spelling_at(
            Path::new("sources.manifest"),
            context.working_directory(),
        );
        assert!(Path::new(&manifest).is_absolute(), "{manifest}");
        assert!(manifest.ends_with("/sources.manifest"), "{manifest}");
        assert_eq!(
            flags,
            vec![
                "--target",
                "x86-64-linux",
                "-O2",
                "--preview",
                "test_infra",
                "--timeout-ms",
                "500",
                "--source-manifest",
                manifest.as_str(),
                "--module-manifest",
                test_mode::absolute_spelling_at(
                    Path::new("modules.json"),
                    context.working_directory(),
                )
                .as_str(),
                "--manifest-std-root",
                test_mode::absolute_spelling_at(Path::new("std"), context.working_directory())
                    .as_str(),
            ]
        );
    }

    #[test]
    fn the_repro_flags_preserve_an_empty_explicit_std_root() {
        let options = unwrap_options(parse_args_from(&[
            "test",
            "main.rue",
            "--module-manifest",
            "modules.json",
            "--manifest-std-root",
            "",
        ]));
        let context = HostPathContext::capture().unwrap();
        let flags = test_repro_flags(&options, &context);
        assert_eq!(
            &flags[flags.len() - 2..],
            &["--manifest-std-root".to_owned(), String::new()]
        );
    }

    /// The standard library reached a run through the environment, so it
    /// travels with the repro — absolute, since a repro is run from somewhere
    /// else (RUE-2020).
    #[test]
    fn the_repro_environment_carries_an_absolute_std_path() {
        assert_eq!(test_repro_env(None), Vec::new());

        // The std root is a toolchain location, so it is canonicalized the way
        // `source_loader::capture_std_root` canonicalizes it: a real symlinked
        // prefix resolves to its target, which is the spelling that compares
        // against the paths discovery actually reads.
        let temporary = tempfile::tempdir().expect("a temp directory");
        let real = temporary.path().join("real-std");
        let linked = temporary.path().join("linked-std");
        std::fs::create_dir_all(&real).expect("create real-std/");
        std::os::unix::fs::symlink(&real, &linked).expect("symlink the std root");
        assert_eq!(
            test_repro_env(Some(&linked)),
            vec![(
                "RUE_STD_PATH".to_string(),
                std::fs::canonicalize(&real)
                    .expect("the std root canonicalizes")
                    .display()
                    .to_string()
            )]
        );

        // A root the filesystem cannot answer for keeps the lexical absolute
        // spelling rather than becoming relative again.
        let directory = std::env::current_dir().expect("a test process has a working directory");
        assert_eq!(
            test_repro_env(Some(Path::new("no-such-std-root"))),
            vec![(
                "RUE_STD_PATH".to_string(),
                directory.join("no-such-std-root").display().to_string()
            )]
        );

        // The empty spelling means "no toolchain std is configured";
        // absolutizing it would silently name the current directory instead.
        assert_eq!(
            test_repro_env(Some(Path::new(""))),
            vec![("RUE_STD_PATH".to_string(), String::new())]
        );
    }

    /// `--jobs 0` means "auto" in both modes, but a test run needs a concrete
    /// process count rather than the query budget's own auto-detection.
    #[test]
    fn test_mode_jobs_resolves_auto_to_available_parallelism() {
        assert_eq!(test_mode_jobs(4), 4);
        assert!(test_mode_jobs(0) >= 1);
    }

    /// ADR-0083 §3 scopes test mode's `--jobs` to concurrent test processes, so
    /// it must not also shrink the compile that builds the image: `rue test
    /// --jobs 1` is how a suite isolates an interfering test, not a request to
    /// compile single-threaded. Compile mode still passes the value through.
    #[test]
    fn test_mode_leaves_the_compile_pool_on_auto_detection() {
        assert_eq!(compile_pool_jobs(&DriverMode::Test, 1), 0);
        assert_eq!(compile_pool_jobs(&DriverMode::Test, 0), 0);
        assert_eq!(compile_pool_jobs(&DriverMode::Compile, 1), 1);
        assert_eq!(compile_pool_jobs(&DriverMode::Compile, 0), 0);
    }

    /// Every reason a run never happened reports one status per mode, and the
    /// two modes disagree: compile mode's argument/IO failure is `1`, and
    /// `rue test` reports the runner-error code (ADR-0083 §2).
    #[test]
    fn a_stopped_run_reports_the_mode_s_failure_status() {
        assert_eq!(driver_failure_exit_code(&DriverMode::Compile), 1);
        assert_eq!(
            driver_failure_exit_code(&DriverMode::Test),
            test_mode::TestExitCode::RunnerError.code()
        );
    }

    // ========== Positional source acceptance tests ==========
    //
    // The flat-mode multi-positional input surface was removed (ADR-0046 /
    // RUE-767): every driver form accepts exactly one root source and refuses
    // additional positional .rue arguments.

    #[test]
    fn parse_extra_source_with_output_flag_refused() {
        // -o names the output, so a second positional is an extra source and
        // is refused (RUE-767); before, both were accepted as flat inputs.
        assert!(is_error(&parse_args_from(&[
            "a.rue", "b.rue", "-o", "output"
        ])));
    }

    #[test]
    fn parse_extra_source_with_output_long_flag_refused() {
        assert!(is_error(&parse_args_from(&[
            "a.rue", "b.rue", "--output", "out",
        ])));
    }

    #[test]
    fn parse_multi_file_without_output_flag_error() {
        // Three positional args without -o should error (RUE-767).
        assert!(is_error(&parse_args_from(&["a.rue", "b.rue", "c.rue"])));
    }

    #[test]
    fn extra_positional_sources_diagnostic_exact_wording() {
        // Pin the exact migration diagnostic (RUE-767). The CLI/UI harnesses can
        // only substring-match, so this golden lives here.
        assert_eq!(
            extra_positional_sources_diagnostic("main.rue", "helper.rue"),
            "Error: unexpected extra source file 'helper.rue': the compiler builds one root module and its @import graph\n\
             Compile the root source only; reach helper modules with @import, or list build inputs with --source-manifest:\n\
             \x20      rue main.rue -o <output>"
        );
    }

    #[test]
    fn parse_defers_extensionless_output_identity_check() {
        // RUE-351 remains enforced after closed discovery, when canonical
        // import diagnostics have already received precedence.
        assert!(matches!(
            parse_args_from(&["prog", "-o", "prog"]),
            ParseResult::Options(_)
        ));
    }

    #[test]
    fn parse_defers_different_spelling_output_identity_check() {
        // The post-discovery guard still compares resolved path spellings.
        assert!(matches!(
            parse_args_from(&["./prog", "-o", "prog"]),
            ParseResult::Options(_)
        ));
    }

    #[test]
    fn parse_distinct_output_and_input_ok() {
        // A genuinely different output path must still be accepted.
        let opts = unwrap_options(parse_args_from(&["prog.rue", "-o", "prog"]));
        assert_eq!(opts.source_path, "prog.rue");
        assert_eq!(opts.output_path, "prog");
    }

    #[test]
    fn parse_multi_file_with_options_refused() {
        // Options interleaved with three positional sources still refuse the
        // extras (RUE-767).
        assert!(is_error(&parse_args_from(&[
            "-O2",
            "main.rue",
            "utils.rue",
            "lib.rue",
            "-o",
            "program",
        ])));
    }

    #[test]
    fn parse_extra_source_before_output_flag_refused() {
        // The extra positional is refused regardless of where -o appears.
        assert!(is_error(&parse_args_from(&[
            "-o", "output", "a.rue", "b.rue",
        ])));
    }

    #[test]
    fn parse_single_file_with_output_flag() {
        // Even single file can use -o explicitly
        let opts = unwrap_options(parse_args_from(&["source.rue", "-o", "myprogram"]));
        assert_eq!(opts.source_path, "source.rue");
        assert_eq!(opts.output_path, "myprogram");
    }

    #[test]
    fn parse_output_flag_missing_value() {
        assert!(is_error(&parse_args_from(&["source.rue", "-o"])));
    }

    #[test]
    fn parse_output_long_flag_missing_value() {
        assert!(is_error(&parse_args_from(&["source.rue", "--output"])));
    }

    // ========== --emit tests ==========

    #[test]
    fn semantic_emits_share_the_canonical_frontend_route_but_rir_is_pre_semantic() {
        // AIR and later stages require semantic body analysis and share the
        // session-query frontend.
        for stage in [
            EmitStage::Air,
            EmitStage::Cfg,
            EmitStage::Lowering,
            EmitStage::Mir,
            EmitStage::Liveness,
            EmitStage::RegAlloc,
            EmitStage::Asm,
            EmitStage::StackFrame,
            EmitStage::Abi,
        ] {
            assert!(emit_requires_semantic(&[stage]));
            assert_eq!(
                emit_frontend_route(&[stage]),
                EmitFrontendRoute::SessionQuery
            );
        }
        // RIR is a pre-semantic presentation: it lowers but never analyzes bodies,
        // so it routes away from the semantic frontend and requires no semantics.
        assert!(!emit_requires_semantic(&[EmitStage::Rir]));
        assert_eq!(
            emit_frontend_route(&[EmitStage::Rir]),
            EmitFrontendRoute::RirOnly
        );
        // A mixed emit that includes any semantic stage still requires semantics
        // (and so acquisition), regardless of the pre-semantic stages alongside it.
        assert!(emit_requires_semantic(&[EmitStage::Ast, EmitStage::Air]));
        assert_eq!(
            emit_frontend_route(&[EmitStage::Ast, EmitStage::Air]),
            EmitFrontendRoute::SessionQuery
        );
        assert!(emit_requires_semantic(&[EmitStage::Rir, EmitStage::Air]));
        assert_eq!(
            emit_frontend_route(&[EmitStage::Rir, EmitStage::Air]),
            EmitFrontendRoute::SessionQuery
        );
        // Pure pre-semantic emits require no semantics.
        assert!(!emit_requires_semantic(&[EmitStage::Ast]));
        assert_eq!(
            emit_frontend_route(&[EmitStage::Ast]),
            EmitFrontendRoute::AstOnlySyntax
        );
        assert!(!emit_requires_semantic(&[EmitStage::Tokens]));
        assert_eq!(
            emit_frontend_route(&[EmitStage::Tokens]),
            EmitFrontendRoute::None
        );
    }

    #[test]
    fn session_emit_frontend_projects_rooted_query_work() {
        let root = FileId::new(9);
        let helper = FileId::new(2);
        let snapshot = test_snapshot(
            root,
            &[
                (
                    root,
                    "/checkout/main.rue",
                    "main.rue",
                    "fn main() -> i32 { 0 }",
                ),
                (
                    helper,
                    "/checkout/helper.rue",
                    "helper.rue",
                    "pub fn answer() -> i32 { 42 }",
                ),
            ],
        );
        let frontend = build_emit_frontend(&snapshot, CompileOptions::default()).unwrap();
        let work = frontend.work;

        assert_eq!(work.parsed.lexer_invocations, 2);
        assert_eq!(work.parsed.parser_invocations, 2);
        assert!(work.canonical_rir_presentation.requests_computed > 0);
        assert!(
            work.semantic.candidate_body_plan_construction.computed > 0
                || work.semantic.candidate_body_plan_construction.reused > 0
        );
        assert!(work.semantic.candidate_body_plan_materialization.computed > 0);
        assert_eq!(work.semantic.binding.bind_invocations, 0);
        assert_eq!(work.semantic.manifest.build_invocations, 0);
        assert_eq!(work.semantic.cfg.cfg_builds_attempted, 1);
        assert_eq!(work.semantic.cfg.cfg_builds_succeeded, 1);
        assert_eq!(work.semantic.cfg.cfg_builds_failed, 0);
        let session_work = &frontend.session_work;
        assert_eq!(session_work.updates(), 1);
        assert_eq!(work.semantic.body.analyses_computed, 1);

        let mut presentation_session = CompilerSession::new();
        let presentation = update_for_presentation(&mut presentation_session, &snapshot);
        let ast_work = presentation.unstable_metrics();
        presentation.into_result().unwrap();
        let syntax = presentation_session.published().unwrap();
        assert_eq!(
            snapshot
                .files()
                .map(|source| {
                    let module = syntax
                        .modules()
                        .find(|module| module.file_id() == source.file_id)
                        .unwrap();
                    (module.path().to_owned(), module.item_count())
                })
                .collect::<Vec<_>>(),
            [
                ("/checkout/main.rue".to_owned(), 1),
                ("/checkout/helper.rue".to_owned(), 1)
            ]
        );
        assert_eq!(ast_work.parser_invocations, 2);
        let presentation_work = presentation_session.unstable_metrics();
        assert_eq!(presentation_work.merge().executions, 0);
        assert_eq!(presentation_work.rir().executions, 0);
        assert_eq!(
            presentation_work.semantic_reachability(),
            rue_compiler::unstable::SemanticReachabilityMetrics::default()
        );
    }

    #[test]
    fn session_emit_frontend_preserves_discovery_order_for_multifile_errors() {
        let root = FileId::new(9);
        let helper = FileId::new(2);
        let snapshot = test_snapshot(
            root,
            &[
                (
                    root,
                    "/checkout/z-root.rue",
                    "z-root.rue",
                    "fn main() { let # = 1; }",
                ),
                (
                    helper,
                    "/checkout/a-helper.rue",
                    "a-helper.rue",
                    "fn helper() { let # = 2; }",
                ),
            ],
        );

        let errors = match build_emit_frontend(&snapshot, CompileOptions::default()) {
            Err(errors) => errors,
            Ok(_) => panic!("invalid sources unexpectedly produced emit artifacts"),
        };
        let mut files = errors
            .iter()
            .filter_map(|error| error.span().map(|span| span.file_id))
            .collect::<Vec<_>>();
        files.dedup();
        assert_eq!(files, [root, helper]);
    }

    #[test]
    fn ast_presentation_prints_duplicates_without_merging() {
        let snapshot =
            SourceSnapshot::single("main.rue", "fn duplicate() {} fn duplicate() {}").unwrap();
        let mut session = CompilerSession::new();
        update_for_presentation(&mut session, &snapshot)
            .into_result()
            .unwrap();
        assert_eq!(
            session
                .published()
                .unwrap()
                .modules()
                .next()
                .unwrap()
                .item_count(),
            2
        );
        assert_eq!(session.unstable_metrics().merge().executions, 0);
    }

    #[test]
    fn parse_emit_tokens() {
        let opts = unwrap_options(parse_args_from(&["--emit", "tokens", "source.rue"]));
        assert_eq!(opts.emit_stages, vec![EmitStage::Tokens]);
    }

    #[test]
    fn emit_mode_skips_output_clobber_guard() {
        // --emit writes nothing to the output path, so -o naming a source
        // file is NOT a clobber (it is merely ignored, with a warning); the
        // executable mode defers the guard until import discovery has closed.
        let opts = unwrap_options(parse_args_from(&["--emit", "ast", "x.rue", "-o", "x.rue"]));
        assert_eq!(opts.emit_stages, vec![EmitStage::Ast]);
        assert!(matches!(
            parse_args_from(&["x.rue", "-o", "x.rue"]),
            ParseResult::Options(_)
        ));
    }

    #[test]
    fn parse_emit_ast() {
        let opts = unwrap_options(parse_args_from(&["--emit", "ast", "source.rue"]));
        assert_eq!(opts.emit_stages, vec![EmitStage::Ast]);
    }

    #[test]
    fn parse_emit_rir() {
        let opts = unwrap_options(parse_args_from(&["--emit", "rir", "source.rue"]));
        assert_eq!(opts.emit_stages, vec![EmitStage::Rir]);
    }

    #[test]
    fn parse_emit_air() {
        let opts = unwrap_options(parse_args_from(&["--emit", "air", "source.rue"]));
        assert_eq!(opts.emit_stages, vec![EmitStage::Air]);
    }

    #[test]
    fn parse_emit_cfg() {
        let opts = unwrap_options(parse_args_from(&["--emit", "cfg", "source.rue"]));
        assert_eq!(opts.emit_stages, vec![EmitStage::Cfg]);
    }

    #[test]
    fn parse_emit_mir() {
        let opts = unwrap_options(parse_args_from(&["--emit", "mir", "source.rue"]));
        assert_eq!(opts.emit_stages, vec![EmitStage::Mir]);
    }

    #[test]
    fn parse_emit_asm() {
        let opts = unwrap_options(parse_args_from(&["--emit", "asm", "source.rue"]));
        assert_eq!(opts.emit_stages, vec![EmitStage::Asm]);
    }

    #[test]
    fn parse_emit_deps() {
        let opts = unwrap_options(parse_args_from(&["--emit", "deps", "source.rue"]));
        assert_eq!(opts.emit_stages, vec![EmitStage::Deps]);
    }

    #[test]
    fn parse_multiple_emit_stages() {
        let opts = unwrap_options(parse_args_from(&[
            "--emit",
            "tokens",
            "--emit",
            "ast",
            "--emit",
            "air",
            "source.rue",
        ]));
        assert_eq!(
            opts.emit_stages,
            vec![EmitStage::Tokens, EmitStage::Ast, EmitStage::Air]
        );
    }

    #[test]
    fn parse_emit_missing_value() {
        assert!(is_error(&parse_args_from(&["source.rue", "--emit"])));
    }

    #[test]
    fn parse_emit_invalid_stage() {
        assert!(is_error(&parse_args_from(&[
            "--emit",
            "invalid",
            "source.rue"
        ])));
    }

    // ========== --target tests ==========

    #[test]
    fn parse_target_x86_64_linux() {
        let opts = unwrap_options(parse_args_from(&["--target", "x86_64-linux", "source.rue"]));
        assert_eq!(opts.target, Target::X86_64Linux);
    }

    #[test]
    fn parse_target_aarch64_macos() {
        let opts = unwrap_options(parse_args_from(&[
            "--target",
            "aarch64-macos",
            "source.rue",
        ]));
        assert_eq!(opts.target, Target::Aarch64Macos);
    }

    #[test]
    fn parse_target_missing_value() {
        assert!(is_error(&parse_args_from(&["source.rue", "--target"])));
    }

    #[test]
    fn parse_target_invalid() {
        assert!(is_error(&parse_args_from(&[
            "--target",
            "invalid",
            "source.rue"
        ])));
    }

    // ========== --linker tests ==========

    #[test]
    fn parse_linker_internal() {
        let opts = unwrap_options(parse_args_from(&["--linker", "internal", "source.rue"]));
        assert_eq!(opts.linker, LinkerMode::Internal);
    }

    #[test]
    fn parse_linker_auto() {
        let opts = unwrap_options(parse_args_from(&["--linker", "auto", "source.rue"]));
        assert_eq!(opts.linker, LinkerMode::Auto);
    }

    #[test]
    fn parse_linker_system_clang() {
        let opts = unwrap_options(parse_args_from(&["--linker", "clang", "source.rue"]));
        assert_eq!(opts.linker, LinkerMode::System("clang".to_string()));
    }

    #[test]
    fn parse_linker_system_gcc() {
        let opts = unwrap_options(parse_args_from(&["--linker", "gcc", "source.rue"]));
        assert_eq!(opts.linker, LinkerMode::System("gcc".to_string()));
    }

    #[test]
    fn parse_linker_missing_value() {
        assert!(is_error(&parse_args_from(&["source.rue", "--linker"])));
    }

    // ========== Optimization level tests ==========

    #[test]
    fn parse_opt_level_0() {
        let opts = unwrap_options(parse_args_from(&["-O0", "source.rue"]));
        assert_eq!(opts.opt_level, OptLevel::O0);
    }

    #[test]
    fn parse_opt_level_1() {
        let opts = unwrap_options(parse_args_from(&["-O1", "source.rue"]));
        assert_eq!(opts.opt_level, OptLevel::O1);
    }

    #[test]
    fn parse_opt_level_2() {
        let opts = unwrap_options(parse_args_from(&["-O2", "source.rue"]));
        assert_eq!(opts.opt_level, OptLevel::O2);
    }

    #[test]
    fn parse_opt_level_3() {
        let opts = unwrap_options(parse_args_from(&["-O3", "source.rue"]));
        assert_eq!(opts.opt_level, OptLevel::O3);
    }

    #[test]
    fn parse_opt_level_invalid() {
        assert!(is_error(&parse_args_from(&["-O9", "source.rue"])));
    }

    // ========== --preview tests ==========

    #[test]
    fn parse_preview_valid_feature() {
        let opts = unwrap_options(parse_args_from(&["--preview", "test_infra", "source.rue"]));
        assert!(opts.preview_features.contains(&PreviewFeature::TestInfra));
    }

    #[test]
    fn parse_preview_multiple_flags() {
        // Test that --preview can be specified multiple times
        // (currently only one feature exists, but the flag can still be repeated)
        let opts = unwrap_options(parse_args_from(&[
            "--preview",
            "test_infra",
            "--preview",
            "test_infra",
            "source.rue",
        ]));
        assert!(opts.preview_features.contains(&PreviewFeature::TestInfra));
        assert_eq!(opts.preview_features.len(), 1);
    }

    #[test]
    fn parse_preview_missing_value() {
        assert!(is_error(&parse_args_from(&["source.rue", "--preview"])));
    }

    #[test]
    fn parse_preview_invalid_feature() {
        assert!(is_error(&parse_args_from(&[
            "--preview",
            "nonexistent",
            "source.rue"
        ])));
    }

    // ========== --log-level tests ==========

    #[test]
    fn parse_log_level_off() {
        let opts = unwrap_options(parse_args_from(&["--log-level", "off", "source.rue"]));
        assert_eq!(opts.log_level, LogLevel::Off);
    }

    #[test]
    fn parse_log_level_error() {
        let opts = unwrap_options(parse_args_from(&["--log-level", "error", "source.rue"]));
        assert_eq!(opts.log_level, LogLevel::Error);
    }

    #[test]
    fn parse_log_level_warn() {
        let opts = unwrap_options(parse_args_from(&["--log-level", "warn", "source.rue"]));
        assert_eq!(opts.log_level, LogLevel::Warn);
    }

    #[test]
    fn parse_log_level_info() {
        let opts = unwrap_options(parse_args_from(&["--log-level", "info", "source.rue"]));
        assert_eq!(opts.log_level, LogLevel::Info);
    }

    #[test]
    fn parse_log_level_debug() {
        let opts = unwrap_options(parse_args_from(&["--log-level", "debug", "source.rue"]));
        assert_eq!(opts.log_level, LogLevel::Debug);
    }

    #[test]
    fn parse_log_level_trace() {
        let opts = unwrap_options(parse_args_from(&["--log-level", "trace", "source.rue"]));
        assert_eq!(opts.log_level, LogLevel::Trace);
    }

    #[test]
    fn parse_log_level_missing_value() {
        assert!(is_error(&parse_args_from(&["source.rue", "--log-level"])));
    }

    #[test]
    fn parse_log_level_invalid() {
        assert!(is_error(&parse_args_from(&[
            "--log-level",
            "invalid",
            "source.rue"
        ])));
    }

    // ========== --log-format tests ==========

    #[test]
    fn parse_log_format_text() {
        let opts = unwrap_options(parse_args_from(&["--log-format", "text", "source.rue"]));
        assert_eq!(opts.log_format, LogFormat::Text);
    }

    #[test]
    fn parse_log_format_json() {
        let opts = unwrap_options(parse_args_from(&["--log-format", "json", "source.rue"]));
        assert_eq!(opts.log_format, LogFormat::Json);
    }

    #[test]
    fn parse_log_format_missing_value() {
        assert!(is_error(&parse_args_from(&["source.rue", "--log-format"])));
    }

    #[test]
    fn parse_log_format_invalid() {
        assert!(is_error(&parse_args_from(&[
            "--log-format",
            "invalid",
            "source.rue"
        ])));
    }

    // ========== --error-format tests ==========

    #[test]
    fn parse_error_format_text() {
        let opts = unwrap_options(parse_args_from(&["--error-format", "text", "source.rue"]));
        assert_eq!(opts.error_format, ErrorFormat::Text);
    }

    #[test]
    fn parse_error_format_json() {
        let opts = unwrap_options(parse_args_from(&["--error-format", "json", "source.rue"]));
        assert_eq!(opts.error_format, ErrorFormat::Json);
    }

    #[test]
    fn parse_error_format_missing_value() {
        assert!(is_error(&parse_args_from(&[
            "source.rue",
            "--error-format"
        ])));
    }

    #[test]
    fn parse_error_format_invalid() {
        assert!(is_error(&parse_args_from(&[
            "--error-format",
            "invalid",
            "source.rue"
        ])));
    }

    // ========== --error-format json surface tests (RUE-436) ==========

    /// A diagnostic rendering fixture over one in-memory file.
    fn json_output(source: &str) -> DiagnosticOutput<'_> {
        DiagnosticOutput::new(
            ErrorFormat::Json,
            vec![(FileId::DEFAULT, SourceInfo::new(source, "main.rue"))],
        )
    }

    /// Every JSON line the CLI writes is an ARRAY of diagnostics, including the
    /// single-error driver paths (output publication, watch-cycle publication)
    /// that used to emit a bare object. A consumer parses one shape.
    #[test]
    fn json_single_error_is_wrapped_in_an_array() {
        let source = "fn main() -> i32 { 0 }\n";
        let error = CompileError::without_span(rue_error::ErrorKind::InternalError(
            "publication exploded".to_string(),
        ));
        let rendered = json_output(source).render_error(&error);

        let batch: serde_json::Value = serde_json::from_str(&rendered).expect("valid JSON");
        let batch = batch.as_array().expect("a JSON array, not a bare object");
        assert_eq!(batch.len(), 1);
        assert_eq!(batch[0]["severity"], "error");
    }

    #[test]
    fn diagnostic_output_constructs_only_the_selected_renderer() {
        let source = "fn main() -> i32 { 0 }\n";
        let text = DiagnosticOutput::new(
            ErrorFormat::Text,
            vec![(FileId::DEFAULT, SourceInfo::new(source, "main.rue"))],
        );
        assert!(matches!(text.renderer, DiagnosticRenderer::Text(_)));

        let json = DiagnosticOutput::new(
            ErrorFormat::Json,
            vec![(FileId::DEFAULT, SourceInfo::new(source, "main.rue"))],
        );
        assert!(matches!(json.renderer, DiagnosticRenderer::Json(_)));
    }

    /// The renderer a format selects is constructed once, in one `match`.
    ///
    /// `json_diagnostic_batches` builds a second JSON formatter, and it is
    /// deliberately spelled off `self.sources` rather than the constructor's
    /// `sources`: it is the on-demand JSON *view* a text-format run needs for a
    /// `compile_error` event's `diagnostics` (ADR-0083 §3), not a second
    /// renderer selection. Distinguishing them by spelling is what keeps this
    /// assertion about selection.
    #[test]
    fn diagnostic_output_source_selects_one_renderer_construction() {
        let source = include_str!("main.rs");
        let production = source
            .rsplit_once("#[cfg(test)]\nmod tests")
            .map(|(production, _)| production)
            .expect("main tests marker");

        assert!(production.contains("enum DiagnosticRenderer"));
        assert!(production.contains("match format"));
        assert_eq!(
            production
                .matches("MultiFileFormatter::with_color_choice(\n                sources.iter().cloned(),")
                .count(),
            1,
            "text formatter construction must be selected, not duplicated"
        );
        assert_eq!(
            production
                .matches("MultiFileJsonFormatter::new(sources.iter().cloned())")
                .count(),
            1,
            "JSON formatter construction must be selected, not duplicated"
        );
        assert_eq!(
            production
                .matches("MultiFileJsonFormatter::new(self.sources.iter().cloned())")
                .count(),
            1,
            "the on-demand JSON view is one function's, not a second renderer"
        );
        assert!(!production.contains("sources.clone()"));
    }

    #[test]
    fn source_load_errors_use_stable_driver_codes_in_json() {
        let message = "Error reading missing.rue: No such file or directory";
        let rendered = render_source_load_error(
            SourceLoadError::Message(message.to_owned()),
            ErrorFormat::Json,
        );
        let batch: serde_json::Value = serde_json::from_str(&rendered).expect("valid JSON");
        let diagnostic = &batch[0];
        assert_eq!(
            diagnostic["code"],
            ErrorCode::DRIVER_SOURCE_LOAD.to_string()
        );
        assert_eq!(diagnostic["message"], message);
        assert_eq!(diagnostic["severity"], "error");
        assert_eq!(diagnostic["spans"], serde_json::json!([]));
        assert_eq!(diagnostic["suggestions"], serde_json::json!([]));
        assert_eq!(diagnostic["notes"], serde_json::json!([]));
        assert_eq!(diagnostic["helps"], serde_json::json!([]));
    }

    #[test]
    fn source_load_text_rendering_preserves_message() {
        let message = "Error reading missing.rue: No such file or directory";
        assert_eq!(
            render_source_load_error(
                SourceLoadError::Message(message.to_owned()),
                ErrorFormat::Text,
            ),
            message
        );
    }

    #[test]
    fn source_load_internal_paths_use_ice_code_in_json() {
        let rendered = [
            render_internal_error(
                ErrorFormat::Json,
                "a reached-body toolchain park issued no authorizing continuation",
            ),
            render_source_load_error(
                SourceLoadError::Toolchain(ToolchainIntegrityError::UnsatisfiedAfterPublish {
                    logical_path: "internal-test".to_owned(),
                }),
                ErrorFormat::Json,
            ),
        ];
        for rendered in rendered {
            let batch: serde_json::Value = if let Ok(batch) = serde_json::from_str(&rendered) {
                batch
            } else {
                panic!("expected valid JSON: {rendered}")
            };
            assert_eq!(batch[0]["code"], "E9000");
            assert_ne!(batch[0]["code"], "E1500");
            assert_ne!(batch[0]["code"], "E1501");
            assert_eq!(batch[0]["spans"], serde_json::json!([]));
        }
    }

    #[test]
    fn empty_source_load_compiler_batch_is_a_graceful_ice() {
        let rendered = render_source_load_error(
            SourceLoadError::Compiler {
                snapshot: None,
                errors: CompileErrors::new(),
            },
            ErrorFormat::Json,
        );
        let batch: serde_json::Value = serde_json::from_str(&rendered).expect("valid JSON");
        assert_eq!(batch[0]["code"], "E9000");
        assert_eq!(batch[0]["spans"], serde_json::json!([]));
    }

    /// Two pressures decide diagnostic order, and only one of them picks a
    /// specific order. Reproducibility is why one is fixed at all -- two runs
    /// over the same inputs owe a consumer byte-identical output -- but *any*
    /// fixed order satisfies that. Usefulness picks which: a reader walks a
    /// program top to bottom and wants its first complaint first. So a batch
    /// published in some other order comes out sorted by path and then by
    /// offset, with the spanless diagnostics -- which belong to the compilation
    /// rather than to a line -- ahead of it.
    #[test]
    fn json_batch_is_rendered_in_source_order() {
        let main_source = "fn main() -> i32 { true }\n";
        let helper_source = "pub fn helper() -> i32 { false }\n";
        let helper = FileId::new(1);
        let output = DiagnosticOutput::new(
            ErrorFormat::Json,
            vec![
                (FileId::DEFAULT, SourceInfo::new(main_source, "main.rue")),
                (helper, SourceInfo::new(helper_source, "helper.rue")),
            ],
        );

        let at = |span| {
            CompileError::new(
                rue_error::ErrorKind::InternalError("located".to_string()),
                span,
            )
        };
        // Back to front and file-interleaved: no prefix of this input is
        // already in the order a reader wants.
        let errors = CompileErrors::from(vec![
            at(Span::with_file(helper, 25, 30)),
            at(Span::with_file(FileId::DEFAULT, 19, 23)),
            at(Span::with_file(FileId::DEFAULT, 3, 7)),
            CompileError::without_span(rue_error::ErrorKind::InternalError(
                "no line to blame".to_string(),
            )),
        ]);

        let rendered = output.render_errors(&errors);
        let batch: serde_json::Value = serde_json::from_str(&rendered).expect("valid JSON");
        let locations: Vec<String> = batch
            .as_array()
            .expect("a JSON array")
            .iter()
            .map(|diagnostic| {
                match diagnostic["spans"]
                    .as_array()
                    .and_then(|spans| spans.first())
                {
                    Some(primary) => format!(
                        "{}:{}:{}",
                        primary["file"].as_str().expect("a span file"),
                        primary["line"],
                        primary["column"]
                    ),
                    None => "-".to_string(),
                }
            })
            .collect();

        assert_eq!(
            locations,
            ["-", "helper.rue:1:26", "main.rue:1:4", "main.rue:1:20"]
        );
    }

    /// A graceful ICE (`ice_error!` -> `ErrorKind::InternalError`) is an
    /// ordinary `CompileError`, so it travels the SAME structured path as any
    /// user-facing diagnostic and carries the E9000 internal-error code.
    #[test]
    fn json_graceful_ice_routes_through_the_structured_surface() {
        let source = "fn main() -> i32 { 0 }\n";
        let errors = CompileErrors::from(vec![CompileError::without_span(
            rue_error::ErrorKind::InternalError("did not resolve type".to_string()),
        )]);
        let rendered = json_output(source).render_errors(&errors);

        let batch: serde_json::Value = serde_json::from_str(&rendered).expect("valid JSON");
        let batch = batch.as_array().expect("a JSON array");
        assert_eq!(batch.len(), 1);
        assert_eq!(batch[0]["code"], ErrorCode::INTERNAL_ERROR.to_string());
        assert_eq!(batch[0]["severity"], "error");
    }

    /// The ICE panic hook renders text until the driver publishes a parsed
    /// `--error-format`, so a panic *inside* argument parsing still gets the
    /// human banner rather than JSON nobody asked for.
    #[test]
    fn ice_error_format_defaults_to_text() {
        // The published format is process-global; assert the default only
        // through a fresh read of the initial value's meaning.
        assert_eq!(
            if ICE_FORMAT_IS_JSON.load(Ordering::Relaxed) {
                ErrorFormat::Json
            } else {
                ErrorFormat::Text
            },
            ice_error_format()
        );
        assert_eq!(ErrorFormat::default(), ErrorFormat::Text);
    }

    /// A compiler panic under `--error-format json` becomes an ordinary
    /// structured diagnostic: E9000, no spans (a panic has no location in the
    /// *user's* program), the panic payload in the message, and the panic site
    /// and compiler version preserved in notes.
    ///
    /// This surface has no end-to-end test on either side of the fence, which
    /// is why the rendering is pinned this precisely. A CLI case cannot host
    /// it — `rue_test_runner::ice_message` fails ANY case whose compiler
    /// panicked, by design, so a crash never satisfies a `compile_fail`. Nor
    /// can a unit test raise a real panic and read the hook's output: the
    /// crate is built with `panic = "abort"` (`toolchains/rust/defs.bzl`), so
    /// `catch_unwind` cannot catch and the panicking process dies. The hook
    /// itself is therefore a three-line projection onto this function.
    #[test]
    fn ice_panic_is_published_as_a_json_diagnostic() {
        let rendered = ice_diagnostic(
            "cfg edge 7 exploded",
            Some("crates/rue-cfg/src/build.rs:118:9".to_string()),
        )
        .to_json();
        let diagnostic: serde_json::Value = serde_json::from_str(&rendered).expect("valid JSON");

        assert_eq!(diagnostic["severity"], "error");
        assert_eq!(diagnostic["code"], ErrorCode::INTERNAL_ERROR.to_string());
        assert_eq!(
            diagnostic["spans"].as_array().expect("spans array").len(),
            0
        );
        let message = diagnostic["message"].as_str().expect("message string");
        assert!(
            message.contains("internal compiler error"),
            "the ICE marker the harness detector greps for is missing: {message}"
        );
        assert!(
            message.contains("cfg edge 7 exploded"),
            "the panic payload was dropped: {message}"
        );

        let notes: Vec<&str> = diagnostic["notes"]
            .as_array()
            .expect("notes array")
            .iter()
            .map(|note| note.as_str().expect("note string"))
            .collect();
        assert!(
            notes.iter().any(|note| note.contains(VERSION)),
            "the compiler version note was dropped: {notes:?}"
        );
        assert!(
            notes
                .iter()
                .any(|note| *note == "panic at crates/rue-cfg/src/build.rs:118:9"),
            "the panic site note was dropped: {notes:?}"
        );

        let helps: Vec<&str> = diagnostic["helps"]
            .as_array()
            .expect("helps array")
            .iter()
            .map(|help| help.as_str().expect("help string"))
            .collect();
        assert!(
            helps.iter().any(|help| help.contains("issues")),
            "the report-this-bug help was dropped: {helps:?}"
        );
    }

    /// A panic with no recorded location (possible for a panic raised outside
    /// Rust's `#[track_caller]` machinery) still renders a valid diagnostic —
    /// it simply omits the site note rather than emitting a hole.
    #[test]
    fn ice_diagnostic_without_a_panic_site_is_still_valid() {
        let rendered = ice_diagnostic("no location", None).to_json();
        let diagnostic: serde_json::Value = serde_json::from_str(&rendered).expect("valid JSON");
        let notes: Vec<&str> = diagnostic["notes"]
            .as_array()
            .expect("notes array")
            .iter()
            .map(|note| note.as_str().expect("note string"))
            .collect();
        assert!(
            !notes.iter().any(|note| note.starts_with("panic at ")),
            "an absent panic site must be omitted, not rendered empty: {notes:?}"
        );
    }

    /// `panic!` hands the hook either a `&'static str` (a literal) or a
    /// `String` (a formatted message); anything else is opaque. All three
    /// produce a usable message rather than an empty one.
    #[test]
    fn panic_payloads_of_every_shape_produce_a_message() {
        let literal: Box<dyn std::any::Any + Send> = Box::new("cfg edge exploded");
        assert_eq!(panic_payload_message(literal.as_ref()), "cfg edge exploded");

        let formatted: Box<dyn std::any::Any + Send> = Box::new("cfg edge 7 exploded".to_string());
        assert_eq!(
            panic_payload_message(formatted.as_ref()),
            "cfg edge 7 exploded"
        );

        let opaque: Box<dyn std::any::Any + Send> = Box::new(42u32);
        assert_eq!(
            panic_payload_message(opaque.as_ref()),
            "panic with a non-string payload"
        );
    }

    // ========== --help and --version tests ==========

    #[test]
    fn parse_help_long() {
        assert!(is_exit(&parse_args_from(&["--help"])));
    }

    #[test]
    fn parse_help_short() {
        assert!(is_exit(&parse_args_from(&["-h"])));
    }

    #[test]
    fn parse_version_long() {
        assert!(is_exit(&parse_args_from(&["--version"])));
    }

    #[test]
    fn parse_version_short() {
        assert!(is_exit(&parse_args_from(&["-V"])));
    }

    #[test]
    fn parse_daemon_dispatches_before_the_ordinary_option_loop() {
        let ParseResult::Daemon(invocation) =
            parse_args_from(&["daemon", "status", "--scope", "proj", "--json"])
        else {
            panic!("expected a daemon control");
        };
        assert_eq!(invocation.command, daemon_cli::DaemonCommand::Status);
        assert_eq!(invocation.scope.as_deref(), Some("proj"));
        assert!(invocation.json);
        // A malformed control is an argument error, never a compile.
        assert!(is_error(&parse_args_from(&["daemon"])));
        assert!(is_error(&parse_args_from(&["daemon", "restart"])));
        // `daemon` is a command only in first position; a root module of that
        // name is still a source.
        let options = unwrap_options(parse_args_from(&["./daemon"]));
        assert_eq!(options.source_path, "./daemon");
    }

    #[test]
    fn parse_explain_uses_the_compiler_owned_error_code() {
        let ParseResult::Explain(code) = parse_args_from(&["explain", "E0201"]) else {
            panic!("expected explain command");
        };
        assert_eq!(code, ErrorCode::UNDEFINED_VARIABLE);
        let explanation = error_code_explanation(code).expect("E0201 explanation");
        let rendered = render_error_code_explanation(explanation);
        assert!(rendered.starts_with("E0201: Undefined variable\n"));
        assert!(rendered.contains("Likely cause:"));
        assert!(rendered.contains("docs/spec/src/10-modules/03-visibility.md"));
        assert!(rendered.contains("spec rule 10.3:8"));
    }

    #[test]
    fn parse_explain_rejects_bad_unknown_retired_and_uncovered_codes() {
        for args in [
            &["explain"][..],
            &["explain", "E0201", "extra"][..],
            &["explain", "0201"][..],
            &["explain", "E9999"][..],
            &["explain", "E0005"][..],
            &["explain", "E0250"][..],
        ] {
            assert!(is_error(&parse_args_from(args)), "accepted {args:?}");
        }
    }

    // ========== Unknown option tests ==========

    #[test]
    fn parse_unknown_option() {
        assert!(is_error(&parse_args_from(&["--unknown", "source.rue"])));
    }

    #[test]
    fn parse_unknown_short_option() {
        assert!(is_error(&parse_args_from(&["-x", "source.rue"])));
    }

    // ========== Combined options tests ==========

    #[test]
    fn parse_all_options_combined() {
        // --emit produces no executable, so every positional is a source. Only
        // the single root source is accepted; a second positional is refused
        // (RUE-767).
        let opts = unwrap_options(parse_args_from(&[
            "--target",
            "x86_64-linux",
            "--linker",
            "clang",
            "-O2",
            "--emit",
            "air",
            "source.rue",
        ]));
        assert_eq!(opts.source_path, "source.rue");
        assert_eq!(opts.target, Target::X86_64Linux);
        assert_eq!(opts.linker, LinkerMode::System("clang".to_string()));
        assert_eq!(opts.opt_level, OptLevel::O2);
        assert_eq!(opts.emit_stages, vec![EmitStage::Air]);
    }

    #[test]
    fn parse_emit_with_extra_source_refused() {
        // The dropped second positional above is refused on its own (RUE-767).
        assert!(is_error(&parse_args_from(&[
            "--emit",
            "air",
            "source.rue",
            "other.rue",
        ])));
    }

    #[test]
    fn parse_options_after_source() {
        // Options can appear after the source file
        let opts = unwrap_options(parse_args_from(&["source.rue", "-O1"]));
        assert_eq!(opts.source_path, "source.rue");
        assert_eq!(opts.opt_level, OptLevel::O1);
    }

    #[test]
    fn parse_mixed_option_positions() {
        let opts = unwrap_options(parse_args_from(&[
            "-O1",
            "source.rue",
            "--target",
            "x86_64-linux",
            "output",
        ]));
        assert_eq!(opts.source_path, "source.rue");
        assert_eq!(opts.output_path, "output");
        assert_eq!(opts.opt_level, OptLevel::O1);
        assert_eq!(opts.target, Target::X86_64Linux);
    }

    // ========== Default values tests ==========

    #[test]
    fn parse_defaults_output_path() {
        let opts = unwrap_options(parse_args_from(&["source.rue"]));
        assert_eq!(opts.output_path, "a.out");
    }

    #[test]
    fn parse_defaults_opt_level() {
        let opts = unwrap_options(parse_args_from(&["source.rue"]));
        assert_eq!(opts.opt_level, OptLevel::O0);
    }

    #[test]
    fn parse_defaults_linker() {
        let opts = unwrap_options(parse_args_from(&["source.rue"]));
        assert_eq!(opts.linker, LinkerMode::Auto);
    }

    #[test]
    fn parse_defaults_emit_stages_empty() {
        let opts = unwrap_options(parse_args_from(&["source.rue"]));
        assert!(opts.emit_stages.is_empty());
    }

    #[test]
    fn parse_defaults_log_level() {
        let opts = unwrap_options(parse_args_from(&["source.rue"]));
        assert_eq!(opts.log_level, LogLevel::Off);
    }

    #[test]
    fn parse_defaults_log_format() {
        let opts = unwrap_options(parse_args_from(&["source.rue"]));
        assert_eq!(opts.log_format, LogFormat::Text);
    }

    #[test]
    fn parse_defaults_error_format() {
        let opts = unwrap_options(parse_args_from(&["source.rue"]));
        assert_eq!(opts.error_format, ErrorFormat::Text);
    }

    #[test]
    fn parse_defaults_time_passes() {
        let opts = unwrap_options(parse_args_from(&["source.rue"]));
        assert!(!opts.time_passes);
    }

    // ========== --time-passes tests ==========

    #[test]
    fn parse_time_passes() {
        let opts = unwrap_options(parse_args_from(&["--time-passes", "source.rue"]));
        assert!(opts.time_passes);
    }

    #[test]
    fn parse_time_passes_with_other_options() {
        let opts = unwrap_options(parse_args_from(&[
            "--time-passes",
            "-O2",
            "--target",
            "x86_64-linux",
            "source.rue",
        ]));
        assert!(opts.time_passes);
        assert_eq!(opts.opt_level, OptLevel::O2);
        assert_eq!(opts.target, Target::X86_64Linux);
    }

    // ========== --benchmark-json tests ==========

    #[test]
    fn parse_benchmark_json() {
        let opts = unwrap_options(parse_args_from(&["--benchmark-json", "source.rue"]));
        assert!(opts.benchmark_json);
    }

    #[test]
    fn parse_benchmark_json_with_other_options() {
        let opts = unwrap_options(parse_args_from(&[
            "--benchmark-json",
            "-O2",
            "--target",
            "x86_64-linux",
            "source.rue",
        ]));
        assert!(opts.benchmark_json);
        assert_eq!(opts.opt_level, OptLevel::O2);
        assert_eq!(opts.target, Target::X86_64Linux);
    }

    #[test]
    fn parse_defaults_benchmark_json() {
        let opts = unwrap_options(parse_args_from(&["source.rue"]));
        assert!(!opts.benchmark_json);
    }

    #[test]
    fn parse_both_time_passes_and_benchmark_json() {
        // When both are specified, benchmark_json takes precedence (JSON output)
        let opts = unwrap_options(parse_args_from(&[
            "--time-passes",
            "--benchmark-json",
            "source.rue",
        ]));
        assert!(opts.time_passes);
        assert!(opts.benchmark_json);
    }

    // ========== --watch tests ==========

    #[test]
    fn parse_watch() {
        let opts = unwrap_options(parse_args_from(&["--watch", "source.rue"]));
        assert!(opts.watch);
        assert!(validate_watch_modes(&opts).is_ok());
    }

    #[test]
    fn watch_rejects_presentation_and_benchmark_modes() {
        for args in [
            &["--watch", "--emit", "air", "source.rue"][..],
            &["--watch", "--benchmark-json", "source.rue"][..],
            &["--watch", "--time-passes", "source.rue"][..],
        ] {
            let opts = unwrap_options(parse_args_from(args));
            assert!(validate_watch_modes(&opts).is_err(), "{args:?}");
        }
    }

    #[test]
    fn watch_rejects_explicit_manifest_mode() {
        let opts = unwrap_options(parse_args_from(&[
            "--watch",
            "--module-manifest",
            "modules.json",
            "source.rue",
        ]));
        assert!(validate_watch_modes(&opts).is_err());
    }

    #[test]
    fn watch_is_disabled_by_default() {
        let opts = unwrap_options(parse_args_from(&["source.rue"]));
        assert!(!opts.watch);
    }

    // ========== --jobs tests ==========

    #[test]
    fn parse_jobs_long_form() {
        let opts = unwrap_options(parse_args_from(&["--jobs", "4", "source.rue"]));
        assert_eq!(opts.jobs, 4);
    }

    #[test]
    fn parse_jobs_short_form() {
        let opts = unwrap_options(parse_args_from(&["-j", "4", "source.rue"]));
        assert_eq!(opts.jobs, 4);
    }

    #[test]
    fn parse_jobs_attached_form() {
        let opts = unwrap_options(parse_args_from(&["-j4", "source.rue"]));
        assert_eq!(opts.jobs, 4);
    }

    #[test]
    fn parse_jobs_single_thread() {
        let opts = unwrap_options(parse_args_from(&["-j1", "source.rue"]));
        assert_eq!(opts.jobs, 1);
    }

    #[test]
    fn parse_jobs_auto_detect() {
        let opts = unwrap_options(parse_args_from(&["--jobs", "0", "source.rue"]));
        assert_eq!(opts.jobs, 0);
    }

    #[test]
    fn parse_jobs_accepts_max_explicit_value() {
        let max_jobs = MAX_EXPLICIT_JOBS.to_string();
        let opts = unwrap_options(parse_args_from(&["--jobs", &max_jobs, "source.rue"]));
        assert_eq!(opts.jobs, MAX_EXPLICIT_JOBS);
    }

    #[test]
    fn parse_jobs_missing_value() {
        assert!(is_error(&parse_args_from(&["source.rue", "--jobs"])));
    }

    #[test]
    fn parse_jobs_missing_value_short() {
        assert!(is_error(&parse_args_from(&["source.rue", "-j"])));
    }

    #[test]
    fn parse_jobs_invalid_value() {
        assert!(is_error(&parse_args_from(&["--jobs", "abc", "source.rue"])));
    }

    #[test]
    fn parse_jobs_negative_value() {
        // Negative values should fail to parse as usize
        assert!(is_error(&parse_args_from(&["--jobs", "-1", "source.rue"])));
    }

    #[test]
    fn parse_jobs_rejects_excessive_value() {
        let excessive = (MAX_EXPLICIT_JOBS + 1).to_string();
        assert!(is_error(&parse_args_from(&[
            "--jobs",
            &excessive,
            "source.rue"
        ])));
    }

    #[test]
    fn parse_jobs_rejects_excessive_attached_value() {
        let excessive = format!("-j{}", MAX_EXPLICIT_JOBS + 1);
        assert!(is_error(&parse_args_from(&[&excessive, "source.rue"])));
    }

    #[test]
    fn parse_jobs_with_other_options() {
        let opts = unwrap_options(parse_args_from(&[
            "-j4",
            "-O2",
            "--target",
            "x86_64-linux",
            "source.rue",
        ]));
        assert_eq!(opts.jobs, 4);
        assert_eq!(opts.opt_level, OptLevel::O2);
        assert_eq!(opts.target, Target::X86_64Linux);
    }

    #[test]
    fn parse_defaults_jobs() {
        let opts = unwrap_options(parse_args_from(&["source.rue"]));
        assert_eq!(opts.jobs, 0);
    }

    // ========== EmitStage FromStr tests ==========

    #[test]
    fn emit_stage_from_str_all_valid() {
        assert_eq!("tokens".parse::<EmitStage>().unwrap(), EmitStage::Tokens);
        assert_eq!("ast".parse::<EmitStage>().unwrap(), EmitStage::Ast);
        assert_eq!("rir".parse::<EmitStage>().unwrap(), EmitStage::Rir);
        assert_eq!("air".parse::<EmitStage>().unwrap(), EmitStage::Air);
        assert_eq!("cfg".parse::<EmitStage>().unwrap(), EmitStage::Cfg);
        assert_eq!(
            "lowering".parse::<EmitStage>().unwrap(),
            EmitStage::Lowering
        );
        assert_eq!("mir".parse::<EmitStage>().unwrap(), EmitStage::Mir);
        assert_eq!(
            "liveness".parse::<EmitStage>().unwrap(),
            EmitStage::Liveness
        );
        assert_eq!(
            "regalloc".parse::<EmitStage>().unwrap(),
            EmitStage::RegAlloc
        );
        assert_eq!("asm".parse::<EmitStage>().unwrap(), EmitStage::Asm);
        assert_eq!(
            "stackframe".parse::<EmitStage>().unwrap(),
            EmitStage::StackFrame
        );
        assert_eq!("abi".parse::<EmitStage>().unwrap(), EmitStage::Abi);
        assert_eq!("deps".parse::<EmitStage>().unwrap(), EmitStage::Deps);
        assert_eq!(
            "module-manifest".parse::<EmitStage>().unwrap(),
            EmitStage::ModuleManifest
        );
    }

    #[test]
    fn emit_stage_from_str_invalid() {
        let err = "invalid".parse::<EmitStage>().unwrap_err();
        assert_eq!(err.to_string(), "unknown emit stage 'invalid'");
    }

    #[test]
    fn emit_stage_all_names() {
        assert_eq!(
            EmitStage::all_names(),
            "tokens, ast, rir, air, cfg, lowering, mir, liveness, regalloc, asm, stackframe, \
             abi, deps, module-manifest"
        );
    }

    #[test]
    fn parse_emit_lowering() {
        let opts = unwrap_options(parse_args_from(&["--emit", "lowering", "source.rue"]));
        assert_eq!(opts.emit_stages, vec![EmitStage::Lowering]);
    }

    #[test]
    fn parse_emit_regalloc() {
        let opts = unwrap_options(parse_args_from(&["--emit", "regalloc", "source.rue"]));
        assert_eq!(opts.emit_stages, vec![EmitStage::RegAlloc]);
    }

    #[test]
    fn parse_emit_stackframe() {
        let opts = unwrap_options(parse_args_from(&["--emit", "stackframe", "source.rue"]));
        assert_eq!(opts.emit_stages, vec![EmitStage::StackFrame]);
    }

    #[test]
    fn parse_emit_abi() {
        let opts = unwrap_options(parse_args_from(&["--emit", "abi", "source.rue"]));
        assert_eq!(opts.emit_stages, vec![EmitStage::Abi]);
    }

    #[test]
    fn parse_emit_liveness() {
        let opts = unwrap_options(parse_args_from(&["--emit", "liveness", "source.rue"]));
        assert_eq!(opts.emit_stages, vec![EmitStage::Liveness]);
    }

    // ========== LogLevel FromStr tests ==========

    #[test]
    fn log_level_from_str_all_valid() {
        assert_eq!("off".parse::<LogLevel>().unwrap(), LogLevel::Off);
        assert_eq!("error".parse::<LogLevel>().unwrap(), LogLevel::Error);
        assert_eq!("warn".parse::<LogLevel>().unwrap(), LogLevel::Warn);
        assert_eq!("info".parse::<LogLevel>().unwrap(), LogLevel::Info);
        assert_eq!("debug".parse::<LogLevel>().unwrap(), LogLevel::Debug);
        assert_eq!("trace".parse::<LogLevel>().unwrap(), LogLevel::Trace);
    }

    #[test]
    fn log_level_from_str_invalid() {
        let err = "invalid".parse::<LogLevel>().unwrap_err();
        assert_eq!(err.to_string(), "unknown log level 'invalid'");
    }

    #[test]
    fn log_level_all_names() {
        assert_eq!(
            LogLevel::all_names(),
            "off, error, warn, info, debug, trace"
        );
    }

    #[test]
    fn log_level_to_tracing_level() {
        assert!(LogLevel::Off.to_tracing_level().is_none());
        assert_eq!(LogLevel::Error.to_tracing_level(), Some(Level::ERROR));
        assert_eq!(LogLevel::Warn.to_tracing_level(), Some(Level::WARN));
        assert_eq!(LogLevel::Info.to_tracing_level(), Some(Level::INFO));
        assert_eq!(LogLevel::Debug.to_tracing_level(), Some(Level::DEBUG));
        assert_eq!(LogLevel::Trace.to_tracing_level(), Some(Level::TRACE));
    }

    // ========== LogFormat FromStr tests ==========

    #[test]
    fn log_format_from_str_all_valid() {
        assert_eq!("text".parse::<LogFormat>().unwrap(), LogFormat::Text);
        assert_eq!("json".parse::<LogFormat>().unwrap(), LogFormat::Json);
    }

    #[test]
    fn log_format_from_str_invalid() {
        let err = "invalid".parse::<LogFormat>().unwrap_err();
        assert_eq!(err.to_string(), "unknown log format 'invalid'");
    }

    #[test]
    fn log_format_all_names() {
        assert_eq!(LogFormat::all_names(), "text, json");
    }
}
