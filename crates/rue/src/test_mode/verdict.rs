//! The verdict taxonomy and its one classification function (ADR-0083 §2).
//!
//! Every published verdict is decided here, from an observation of one finished
//! test process: its exit status, its stderr, the frames it wrote on the §5.1
//! failure channel, and whether the runner killed it. Keeping the decision in
//! one total function is what makes the taxonomy testable without spawning
//! anything, and what keeps the human renderer and the event stream from
//! disagreeing — both read the same `Verdict`.
//!
//! One verdict is decided without a process at all: `compile_error`, for a
//! test whose closure failed to analyze (ADR-0083 §3). It is classified by the
//! compiler rather than by an observation, which is why it is the one verdict
//! `classify` never returns.
//!
//! Reserved and unproduced in this version, per ADR-0083 §6: the `skipped`
//! verdict (settled OUT of the v1 taxonomy — filtering removes tests from the
//! selection rather than reporting them, and `@skip` is deferred with directive
//! grammar), the `cached_pass` verdict, and the `ice` failure kind.
//! `docs/process/test-events.md` documents each as reserved.

use std::fmt;

/// The pinned stderr message of a runtime trap, and the `trap:<class>` name the
/// event stream publishes for it.
///
/// The messages are the ones `crates/rue-runtime/src/error.rs` and
/// `entry.rs` write byte-by-byte before `exit(101)`. They are a contract with
/// the runtime, not a heuristic: `cases/rue_test.toml` runs real programs that
/// take each of these paths through the real runtime, so a runtime that
/// reworded one fails those cases rather than silently reclassifying a trap as
/// a bare `exit`.
const TRAP_MESSAGES: &[(&str, &str)] = &[
    // `__rue_panic_no_msg`. The message-carrying `__rue_panic` writes
    // `panic: <msg>`, which is one of the prefixes below.
    ("panic", "panic"),
    ("error: division by zero", "div_by_zero"),
    ("error: integer overflow", "overflow"),
    ("error: integer cast overflow", "intcast_overflow"),
    ("error: index out of bounds", "bounds_check"),
    ("error: invalid UTF-8", "invalid_utf8"),
    ("error: read of uninhabited type", "uninhabited_read"),
    ("stack overflow", "stack_overflow"),
];

/// The traps whose pinned message carries a payload after a fixed prefix, and
/// the `trap:<class>` name the event stream publishes for each.
///
/// A prefix is matched only at the start of the last stderr line, so these are
/// as exact as the whole-line matches above: the runtime owns the prefix, and
/// only the text after it varies.
const TRAP_PREFIXES: &[(&str, &str)] = &[
    // `__rue_panic`, ahead of the user's message text.
    ("panic: ", "panic"),
    // The SIGSEGV handler's non-overflow message, ahead of the faulting address
    // in hex (RUE-2163).
    ("segmentation fault at 0x", "segfault"),
];

/// `__rue_assert_failed`'s pinned message.
const ASSERT_MESSAGE: &str = "assertion failed";

/// The `trap:` namespace a runtime trap's own failure frame reports under.
const TRAP_PREFIX: &str = "trap:";

/// The trap class this name identifies, or `None` when the taxonomy has no such
/// class — a producer other than the runtime, whose kind is published verbatim.
fn trap_class(name: &str) -> Option<&'static str> {
    TRAP_MESSAGES
        .iter()
        .chain(TRAP_PREFIXES)
        .map(|(_, class)| *class)
        .find(|class| *class == name)
}

/// The runtime's abort status. Every trap, `@panic`, and failed `@assert`
/// exits with it (ADR-0083 Context: the failure model is abort-only).
const RUNTIME_ERROR_EXIT_CODE: i32 = rue_test_runner::RUNTIME_ERROR_EXIT_CODE;

/// Why a test failed.
///
/// `Reported` carries a kind a failure frame supplied verbatim. ADR-0083 §5.1
/// makes the channel an open protocol — user assertion libraries emit the same
/// records as the built-ins — so a kind the runner does not recognize is
/// published rather than flattened into `exit`. The built-in producers use
/// `unhandled_error`, which is normalized to its own variant on construction so
/// there is exactly one spelling of it in the taxonomy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FailureKind {
    /// Exit 0 with no completion record: the body called `std.exit(0)` before
    /// reaching the dispatcher's epilogue (ADR-0083 §3).
    Incomplete,
    /// A failed `@assert(cond)`.
    Assert,
    /// A failed `@assert_eq(left, right)` (ADR-0083 Phase 2.5). Its frame is
    /// the one that carries `left` and `right`.
    AssertEq,
    /// A failed `@assert_ne(left, right)`, whose frame carries the two values
    /// the assertion demanded be different.
    AssertNe,
    /// A runtime trap, named by its class.
    Trap(&'static str),
    /// A `?` in a test body whose failure arm reported through the channel.
    UnhandledError,
    /// Any other nonzero exit.
    Exit,
    /// A capture budget was exhausted and the process group was killed. It
    /// carries which capture overflowed and the budget that was exceeded,
    /// because the three budgets differ and a message naming the wrong one
    /// sends a reader to the wrong flag.
    OutputOverflow(Overflow),
    /// A kind a failure frame supplied verbatim (ADR-0083 §5.1).
    Reported(String),
    /// The test's closure failed to analyze, so it was excluded from the image
    /// (ADR-0083 §3). No process ran, and the record carries the compiler's
    /// diagnostics instead of a runtime observation.
    CompileError,
}

impl FailureKind {
    /// Build the kind a failure frame named, normalizing the built-in spelling.
    pub(crate) fn reported(kind: &str) -> Self {
        match kind {
            "unhandled_error" => Self::UnhandledError,
            "assert" => Self::Assert,
            "assert_eq" => Self::AssertEq,
            "assert_ne" => Self::AssertNe,
            other => match other.strip_prefix(TRAP_PREFIX).and_then(trap_class) {
                // A trap that reported its own site (RUE-2019) names the same
                // `trap:<class>` the stderr classification below produces, so
                // the two routes to one trap reach one variant rather than
                // publishing the same spelling from two.
                Some(class) => Self::Trap(class),
                None => Self::Reported(other.to_owned()),
            },
        }
    }
}

impl fmt::Display for FailureKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Incomplete => f.write_str("incomplete"),
            Self::Assert => f.write_str("assert"),
            Self::AssertEq => f.write_str("assert_eq"),
            Self::AssertNe => f.write_str("assert_ne"),
            Self::Trap(class) => write!(f, "trap:{class}"),
            Self::UnhandledError => f.write_str("unhandled_error"),
            Self::Exit => f.write_str("exit"),
            // The published kind names the class, not which capture produced
            // it: the stream is presentation, and a consumer branching on
            // `kind` must not have to enumerate three spellings.
            Self::OutputOverflow(_) => f.write_str("output_overflow"),
            Self::Reported(kind) => f.write_str(kind),
            Self::CompileError => f.write_str("compile_error"),
        }
    }
}

/// What one test process produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Verdict {
    Pass,
    Fail(FailureKind),
    /// The per-test wall-clock budget expired and the process group was killed.
    Timeout,
    /// Killed by a signal, SIGPIPE included.
    Crash(i32),
    /// The test's closure failed to analyze (ADR-0083 §3). It is a failed test
    /// rather than a failed run: every other test in the closure still linked
    /// and ran, and this one is excluded from the image.
    CompileError,
}

impl Verdict {
    /// The `verdict` field's published value.
    pub(crate) fn as_str(&self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail(_) => "fail",
            Self::Timeout => "timeout",
            Self::Crash(_) => "crash",
            Self::CompileError => "compile_error",
        }
    }

    pub(crate) fn is_pass(&self) -> bool {
        matches!(self, Self::Pass)
    }
}

/// An applicable known-bug marker changes the published outcome while the
/// original verdict and failure evidence remain available to the runner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TestExpectation {
    Xfail,
    Xpass,
}

impl TestExpectation {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Xfail => "xfail",
            Self::Xpass => "xpass",
        }
    }
}

/// One frame read from the failure channel.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct FailureFrame {
    pub(crate) kind: String,
    pub(crate) message: String,
    pub(crate) file: String,
    pub(crate) line: u32,
    pub(crate) column: u32,
    pub(crate) payload: String,
    /// The left operand of a comparison assertion, rendered (ADR-0083 Phase
    /// 2.5). `None` when the frame carried no `left` field at all, which is
    /// what every non-comparison producer writes.
    ///
    /// Empty is a value, not an absence: `@assert_eq` over two empty strings
    /// fails with two empty renderings, and dropping them would leave a
    /// consumer unable to tell that case from an `@assert`.
    pub(crate) left: Option<String>,
    /// The right operand, rendered. Present exactly when `left` is.
    pub(crate) right: Option<String>,
}

/// What the channel carried, as the classifier needs it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ChannelFrames {
    /// The dispatcher's terminal completion record was observed.
    pub(crate) complete: bool,
    /// The first well-formed `failure` frame. Later ones are additional
    /// reports from the same aborting process; the first is the one that
    /// caused the abort.
    pub(crate) failure: Option<FailureFrame>,
    /// A line on the channel that was not a well-formed frame, with the reason.
    ///
    /// Never discarded: a channel the runner cannot read is a runner defect,
    /// and swallowing it would turn a broken failure report into a bare exit.
    pub(crate) malformed: Option<String>,
}

/// Parse the bytes drained from the failure channel.
///
/// The channel is newline-delimited JSON. A line that is not valid JSON, or
/// carries no known `record`, is recorded as malformed rather than skipped.
pub(crate) fn parse_channel(bytes: &[u8]) -> ChannelFrames {
    let mut frames = ChannelFrames::default();
    for line in bytes.split(|byte| *byte == b'\n') {
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let text = match std::str::from_utf8(line) {
            Ok(text) => text,
            Err(_) => {
                note_malformed(&mut frames, "a channel line was not valid UTF-8");
                continue;
            }
        };
        let value: serde_json::Value = match serde_json::from_str(text) {
            Ok(value) => value,
            Err(error) => {
                note_malformed(
                    &mut frames,
                    &format!("a channel line was not JSON: {error}"),
                );
                continue;
            }
        };
        match value.get("record").and_then(serde_json::Value::as_str) {
            Some("complete") => frames.complete = true,
            Some("failure") => {
                if frames.failure.is_none() {
                    frames.failure = Some(FailureFrame {
                        kind: string_field(&value, "kind"),
                        message: string_field(&value, "message"),
                        file: value
                            .get("location")
                            .map(|location| string_field(location, "file"))
                            .unwrap_or_default(),
                        line: location_number(&value, "line"),
                        column: location_number(&value, "column"),
                        payload: string_field(&value, "payload"),
                        left: optional_string_field(&value, "left"),
                        right: optional_string_field(&value, "right"),
                    });
                }
            }
            Some(other) => note_malformed(
                &mut frames,
                &format!("a channel line named an unknown record '{other}'"),
            ),
            None => note_malformed(&mut frames, "a channel line carried no 'record' field"),
        }
    }
    frames
}

fn note_malformed(frames: &mut ChannelFrames, reason: &str) {
    if frames.malformed.is_none() {
        frames.malformed = Some(reason.to_owned());
    }
}

fn string_field(value: &serde_json::Value, key: &str) -> String {
    value
        .get(key)
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

/// A string field that may be absent, keeping absence distinct from empty.
fn optional_string_field(value: &serde_json::Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
}

fn location_number(value: &serde_json::Value, key: &str) -> u32 {
    value
        .get("location")
        .and_then(|location| location.get(key))
        .and_then(serde_json::Value::as_u64)
        .and_then(|number| u32::try_from(number).ok())
        .unwrap_or(0)
}

/// One of the three captures a test process feeds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CaptureStream {
    Stdout,
    Stderr,
    /// The §5.1 failure channel on descriptor 3.
    Channel,
}

impl CaptureStream {
    /// How a failure message names this capture to a person.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Stdout => "stdout",
            Self::Stderr => "stderr",
            Self::Channel => "the failure channel",
        }
    }
}

/// A capture that outgrew its retention budget.
///
/// The budget travels with the stream because the channel's is a quarter of a
/// stream's (ADR-0083 §2): a message that always quoted the stream budget would
/// misreport the channel by a factor of four.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Overflow {
    pub(crate) stream: CaptureStream,
    pub(crate) budget: usize,
}

impl Overflow {
    /// The one sentence the runner publishes about a flood, whether as the
    /// failure's message or as the note beside a frame that outranked it.
    pub(crate) fn describe(self) -> String {
        format!(
            "{} exceeded its {}-byte retention budget; the process group was killed",
            self.stream.name(),
            self.budget
        )
    }

    /// Whether a failure frame read from the channel can still be trusted
    /// after this flood. A flooded stream says nothing about the channel; a
    /// flooded channel was cut mid-record, so nothing read from it can vouch
    /// for the test's own account of its failure.
    fn leaves_channel_intact(self) -> bool {
        self.stream != CaptureStream::Channel
    }
}

/// How the runner's own supervision ended a test, before its exit status is
/// consulted at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Supervision {
    /// The process exited on its own.
    Exited,
    /// The wall-clock budget expired; the group was killed.
    TimedOut,
    /// A capture budget was exhausted; the group was killed.
    OutputOverflow(Overflow),
}

/// Everything the classifier reads about one finished test process.
#[derive(Debug, Clone)]
pub(crate) struct Observation<'a> {
    pub(crate) supervision: Supervision,
    /// `Ok(code)` for an ordinary exit, `Err(signal)` for a signal death.
    pub(crate) status: Result<i32, i32>,
    pub(crate) stderr: &'a [u8],
    pub(crate) frames: &'a ChannelFrames,
}

/// The verdict, and the runner's own note when it has one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Classification {
    pub(crate) verdict: Verdict,
    /// A runner-level explanation attached to the failure record. Present when
    /// the runner itself could not trust what it read.
    pub(crate) runner_note: Option<String>,
}

/// Decide one test's verdict.
///
/// The order of the arms is the taxonomy's precedence and is deliberate.
/// Supervision outcomes come first because the runner's own kill is what
/// produced the signal death that would otherwise read as a crash. A malformed
/// channel is next: an unreadable failure report must never be reported as a
/// pass or as a bare exit with no explanation. Only then is the process's own
/// account of itself consulted — a failure frame ahead of the exit status,
/// since the frame carries structure the status cannot.
///
/// One supervision outcome yields to that account: a flooded stdout or stderr
/// beside a well-formed failure frame (RUE-2083). The frame already says why
/// the test failed — a `@panic` whose message outgrew stderr's budget is
/// still a `trap:panic` at a site with an exit status — and the flood is a
/// fact about the capture, published as the record's `runner_note`, not a
/// second classification of the same failure. A flooded channel gets no such
/// deference: it was cut mid-record, so it cannot vouch for its own frames.
pub(crate) fn classify(observation: Observation<'_>) -> Classification {
    let frames = observation.frames;
    match observation.supervision {
        Supervision::TimedOut => {
            return Classification {
                verdict: Verdict::Timeout,
                runner_note: None,
            };
        }
        Supervision::OutputOverflow(overflow) => {
            if overflow.leaves_channel_intact() && frames.malformed.is_none() {
                if let Some(failure) = &frames.failure {
                    return Classification {
                        verdict: Verdict::Fail(FailureKind::reported(&failure.kind)),
                        runner_note: Some(overflow.describe()),
                    };
                }
            }
            return Classification {
                verdict: Verdict::Fail(FailureKind::OutputOverflow(overflow)),
                runner_note: None,
            };
        }
        Supervision::Exited => {}
    }

    if let Some(reason) = &frames.malformed {
        return Classification {
            verdict: Verdict::Fail(FailureKind::Exit),
            runner_note: Some(format!(
                "the test failure channel could not be read: {reason}"
            )),
        };
    }

    if let Some(failure) = &frames.failure {
        return Classification {
            verdict: Verdict::Fail(FailureKind::reported(&failure.kind)),
            runner_note: None,
        };
    }

    let code = match observation.status {
        Ok(code) => code,
        Err(signal) => {
            return Classification {
                verdict: Verdict::Crash(signal),
                runner_note: None,
            };
        }
    };

    if code == 0 {
        return if frames.complete {
            Classification {
                verdict: Verdict::Pass,
                runner_note: None,
            }
        } else {
            Classification {
                verdict: Verdict::Fail(FailureKind::Incomplete),
                runner_note: None,
            }
        };
    }

    if code == RUNTIME_ERROR_EXIT_CODE {
        if let Some(kind) = classify_runtime_message(observation.stderr) {
            return Classification {
                verdict: Verdict::Fail(kind),
                runner_note: None,
            };
        }
    }

    Classification {
        verdict: Verdict::Fail(FailureKind::Exit),
        runner_note: None,
    }
}

/// Recognize a pinned runtime abort message on a trapping process's stderr.
///
/// The last non-empty line is what is matched, not the whole stream: a test
/// that printed diagnostics of its own before tripping an assertion still
/// trapped, and classifying it as a bare `exit` because it was chatty would
/// lose the one piece of structure the abort-only runtime gives us. The match
/// against that line is exact (or, for the two messages that carry a payload —
/// `@panic("msg")` and the segmentation fault's address — exact on the pinned
/// prefix), so a reworded runtime message is a failed CLI case rather than a
/// silent reclassification.
fn classify_runtime_message(stderr: &[u8]) -> Option<FailureKind> {
    let text = String::from_utf8_lossy(stderr);
    let last = text.lines().rev().find(|line| !line.trim().is_empty())?;
    let last = last.trim_end();
    if last == ASSERT_MESSAGE {
        return Some(FailureKind::Assert);
    }
    if let Some(class) = TRAP_PREFIXES
        .iter()
        .find(|(prefix, _)| last.starts_with(prefix))
        .map(|(_, class)| *class)
    {
        return Some(FailureKind::Trap(class));
    }
    TRAP_MESSAGES
        .iter()
        .find(|(message, _)| *message == last)
        .map(|(_, class)| FailureKind::Trap(class))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn observe(status: Result<i32, i32>, stderr: &str, frames: &ChannelFrames) -> Classification {
        classify(Observation {
            supervision: Supervision::Exited,
            status,
            stderr: stderr.as_bytes(),
            frames,
        })
    }

    fn complete() -> ChannelFrames {
        ChannelFrames {
            complete: true,
            ..ChannelFrames::default()
        }
    }

    #[test]
    fn exit_zero_with_a_completion_record_passes() {
        assert_eq!(observe(Ok(0), "", &complete()).verdict, Verdict::Pass);
    }

    /// The `std.exit(0)`-before-the-epilogue case: a clean exit that never
    /// reached the dispatcher's completion record is false evidence, not a
    /// pass (ADR-0083 §3).
    #[test]
    fn exit_zero_without_a_completion_record_is_incomplete() {
        assert_eq!(
            observe(Ok(0), "", &ChannelFrames::default()).verdict,
            Verdict::Fail(FailureKind::Incomplete)
        );
    }

    #[test]
    fn a_failed_assert_is_classified_from_its_pinned_message() {
        assert_eq!(
            observe(Ok(101), "assertion failed\n", &ChannelFrames::default()).verdict,
            Verdict::Fail(FailureKind::Assert)
        );
    }

    #[test]
    fn every_pinned_trap_message_names_its_class() {
        let expected = [
            ("panic\n", "panic"),
            ("panic: boom\n", "panic"),
            ("error: division by zero\n", "div_by_zero"),
            ("error: integer overflow\n", "overflow"),
            ("error: integer cast overflow\n", "intcast_overflow"),
            ("error: index out of bounds\n", "bounds_check"),
            ("error: invalid UTF-8\n", "invalid_utf8"),
            ("error: read of uninhabited type\n", "uninhabited_read"),
            ("stack overflow\n", "stack_overflow"),
            ("segmentation fault at 0x0\n", "segfault"),
            ("segmentation fault at 0xdead0000\n", "segfault"),
        ];
        for (stderr, class) in expected {
            assert_eq!(
                observe(Ok(101), stderr, &ChannelFrames::default()).verdict,
                Verdict::Fail(FailureKind::Trap(class)),
                "stderr {stderr:?}"
            );
        }
    }

    /// The two SIGSEGV outcomes are separate classes, not one (RUE-2163): a
    /// wild pointer write used to reach `trap:stack_overflow` because the
    /// runtime reported every fault as a blown stack.
    #[test]
    fn a_segmentation_fault_is_not_a_stack_overflow() {
        assert_eq!(
            observe(
                Ok(101),
                "segmentation fault at 0x0\n",
                &ChannelFrames::default()
            )
            .verdict,
            Verdict::Fail(FailureKind::Trap("segfault"))
        );
    }

    /// A frame naming `trap:segfault` reaches the same kind the stderr match
    /// produces, so one trap has one spelling however the runner learned of it.
    #[test]
    fn a_reported_segfault_frame_names_the_same_class() {
        assert_eq!(
            FailureKind::reported("trap:segfault"),
            FailureKind::Trap("segfault")
        );
        assert_eq!(FailureKind::Trap("segfault").to_string(), "trap:segfault");
    }

    /// A test that printed before it trapped still trapped.
    #[test]
    fn output_before_a_trap_does_not_hide_its_class() {
        assert_eq!(
            observe(
                Ok(101),
                "checking the parser\nassertion failed\n",
                &ChannelFrames::default()
            )
            .verdict,
            Verdict::Fail(FailureKind::Assert)
        );
    }

    /// Exit 101 is not enough on its own: an unrecognized message is an
    /// ordinary nonzero exit, never a fabricated trap class.
    #[test]
    fn an_unrecognized_message_at_the_runtime_status_is_an_exit() {
        assert_eq!(
            observe(
                Ok(101),
                "something else entirely\n",
                &ChannelFrames::default()
            )
            .verdict,
            Verdict::Fail(FailureKind::Exit)
        );
    }

    #[test]
    fn any_other_nonzero_exit_is_an_exit_failure() {
        assert_eq!(
            observe(Ok(3), "", &ChannelFrames::default()).verdict,
            Verdict::Fail(FailureKind::Exit)
        );
    }

    #[test]
    fn a_signal_death_is_a_crash_carrying_its_signal() {
        assert_eq!(
            observe(Err(13), "", &ChannelFrames::default()).verdict,
            Verdict::Crash(13)
        );
    }

    /// A failure frame outranks the exit status: it carries structure the
    /// status cannot, and the abort path behind it is the same 101.
    #[test]
    fn a_failure_frame_outranks_the_exit_classification() {
        let frames = ChannelFrames {
            failure: Some(FailureFrame {
                kind: "unhandled_error".to_owned(),
                message: "Err(NotFound)".to_owned(),
                file: "app/tests.rue".to_owned(),
                line: 7,
                column: 5,
                payload: String::new(),
                left: None,
                right: None,
            }),
            ..ChannelFrames::default()
        };
        assert_eq!(
            observe(Ok(101), "panic: unhandled error\n", &frames).verdict,
            Verdict::Fail(FailureKind::UnhandledError)
        );
    }

    /// A trap that reported its own site names its class in the frame, and that
    /// reaches the same variant the stderr classification produces — so one
    /// trap has one spelling however the runner learned of it (RUE-2019).
    #[test]
    fn a_reported_trap_class_normalizes_to_the_taxonomy_variant() {
        assert_eq!(
            FailureKind::reported("trap:panic"),
            FailureKind::Trap("panic")
        );
        assert_eq!(
            FailureKind::reported("trap:bounds_check"),
            FailureKind::Trap("bounds_check")
        );
        // Only the classes the taxonomy names; anything else stays verbatim.
        assert_eq!(
            FailureKind::reported("trap:nonesuch"),
            FailureKind::Reported("trap:nonesuch".to_owned())
        );
    }

    /// ADR-0083 §5.1 makes the channel an open protocol, so a kind the runner
    /// does not know is published verbatim rather than flattened.
    #[test]
    fn a_library_supplied_kind_is_published_verbatim() {
        let frames = ChannelFrames {
            failure: Some(FailureFrame {
                kind: "expect_eq".to_owned(),
                ..FailureFrame::default()
            }),
            ..ChannelFrames::default()
        };
        let verdict = observe(Ok(101), "", &frames).verdict;
        assert_eq!(
            verdict,
            Verdict::Fail(FailureKind::Reported("expect_eq".to_owned()))
        );
        let Verdict::Fail(kind) = verdict else {
            unreachable!()
        };
        assert_eq!(kind.to_string(), "expect_eq");
    }

    #[test]
    fn supervision_outcomes_precede_the_exit_status() {
        let timed_out = classify(Observation {
            supervision: Supervision::TimedOut,
            status: Err(9),
            stderr: b"",
            frames: &ChannelFrames::default(),
        });
        assert_eq!(timed_out.verdict, Verdict::Timeout);

        let overflow = Overflow {
            stream: CaptureStream::Stdout,
            budget: 1024,
        };
        let overflowed = classify(Observation {
            supervision: Supervision::OutputOverflow(overflow),
            status: Err(9),
            stderr: b"",
            frames: &ChannelFrames::default(),
        });
        assert_eq!(
            overflowed.verdict,
            Verdict::Fail(FailureKind::OutputOverflow(overflow))
        );
    }

    /// A channel that outgrew its budget is the same supervision outcome as a
    /// flooded stream — the group is killed and the verdict is a failure —
    /// but it carries its own, smaller budget so the message names that one.
    #[test]
    fn an_overflow_carries_the_capture_that_produced_it() {
        let overflow = Overflow {
            stream: CaptureStream::Channel,
            budget: 256 * 1024,
        };
        let classified = classify(Observation {
            supervision: Supervision::OutputOverflow(overflow),
            status: Err(9),
            stderr: b"",
            frames: &ChannelFrames::default(),
        });
        let Verdict::Fail(FailureKind::OutputOverflow(reported)) = classified.verdict else {
            panic!("a channel overflow is an output_overflow failure");
        };
        assert_eq!(reported.stream, CaptureStream::Channel);
        assert_eq!(reported.budget, 256 * 1024);
        assert_eq!(CaptureStream::Stdout.name(), "stdout");
        assert_eq!(CaptureStream::Stderr.name(), "stderr");
        assert_eq!(CaptureStream::Channel.name(), "the failure channel");
    }

    /// RUE-2083: a `@panic` whose message outgrows stderr's budget still wrote
    /// a complete frame to the channel, and that frame is the failure. The
    /// flood is published beside it as the runner's note rather than as a
    /// second, disagreeing classification.
    #[test]
    fn a_flooded_stream_yields_to_a_complete_failure_frame() {
        let overflow = Overflow {
            stream: CaptureStream::Stderr,
            budget: 1024 * 1024,
        };
        let frames = ChannelFrames {
            failure: Some(FailureFrame {
                kind: "trap:panic".to_owned(),
                message: "panic: HEAD".to_owned(),
                ..FailureFrame::default()
            }),
            ..ChannelFrames::default()
        };
        let classified = classify(Observation {
            supervision: Supervision::OutputOverflow(overflow),
            status: Ok(101),
            stderr: b"panic: HEAD",
            frames: &frames,
        });
        assert_eq!(
            classified.verdict,
            Verdict::Fail(FailureKind::Trap("panic"))
        );
        assert_eq!(
            classified.runner_note.as_deref(),
            Some("stderr exceeded its 1048576-byte retention budget; the process group was killed")
        );
    }

    /// The deference is to a frame the runner can trust. A flooded channel was
    /// cut mid-record, and a malformed channel could not be read at all, so
    /// neither lets a frame outrank the overflow.
    #[test]
    fn a_flooded_or_unreadable_channel_still_reports_the_overflow() {
        let frame = FailureFrame {
            kind: "trap:panic".to_owned(),
            ..FailureFrame::default()
        };
        let channel = Overflow {
            stream: CaptureStream::Channel,
            budget: 256 * 1024,
        };
        let flooded_channel = classify(Observation {
            supervision: Supervision::OutputOverflow(channel),
            status: Err(9),
            stderr: b"",
            frames: &ChannelFrames {
                failure: Some(frame.clone()),
                ..ChannelFrames::default()
            },
        });
        assert_eq!(
            flooded_channel.verdict,
            Verdict::Fail(FailureKind::OutputOverflow(channel))
        );
        assert_eq!(flooded_channel.runner_note, None);

        let stdout = Overflow {
            stream: CaptureStream::Stdout,
            budget: 1024 * 1024,
        };
        let malformed = classify(Observation {
            supervision: Supervision::OutputOverflow(stdout),
            status: Err(9),
            stderr: b"",
            frames: &ChannelFrames {
                failure: Some(frame),
                malformed: Some("not JSON".to_owned()),
                ..ChannelFrames::default()
            },
        });
        assert_eq!(
            malformed.verdict,
            Verdict::Fail(FailureKind::OutputOverflow(stdout))
        );
        assert_eq!(malformed.runner_note, None);
    }

    /// A channel the runner could not read is never silently ignored — least
    /// of all when the process otherwise looks like a pass.
    #[test]
    fn a_malformed_frame_fails_the_test_with_a_runner_note() {
        let frames = parse_channel(b"{\"record\":\"complete\"\n");
        assert!(frames.malformed.is_some());
        let classification = observe(Ok(0), "", &frames);
        assert_eq!(classification.verdict, Verdict::Fail(FailureKind::Exit));
        let note = classification.runner_note.expect("a note is required");
        assert!(note.contains("failure channel"), "{note}");
    }

    #[test]
    fn a_line_with_no_record_field_is_malformed() {
        let frames = parse_channel(b"{\"schema\":\"1.0\"}\n");
        assert!(
            frames
                .malformed
                .as_deref()
                .is_some_and(|note| note.contains("no 'record' field")),
            "{frames:?}"
        );
    }

    #[test]
    fn frames_parse_completion_and_failure_records() {
        let bytes = concat!(
            "{\"record\":\"failure\",\"schema\":\"1.0\",\"kind\":\"unhandled_error\",",
            "\"message\":\"Err(NotFound)\",\"location\":{\"file\":\"a.rue\",\"line\":3,",
            "\"column\":9},\"payload\":\"\"}\n",
            "{\"record\":\"complete\",\"schema\":\"1.0\"}\n",
        );
        let frames = parse_channel(bytes.as_bytes());
        assert!(frames.complete);
        assert!(frames.malformed.is_none());
        let failure = frames.failure.expect("a failure frame");
        assert_eq!(failure.kind, "unhandled_error");
        assert_eq!(failure.message, "Err(NotFound)");
        assert_eq!(failure.file, "a.rue");
        assert_eq!(failure.line, 3);
        assert_eq!(failure.column, 9);
        assert_eq!(failure.left, None);
        assert_eq!(failure.right, None);
    }

    /// A comparison frame carries `left` and `right` and no payload
    /// (ADR-0083 Phase 2.5), and its kind is one the taxonomy names rather than
    /// a verbatim one.
    #[test]
    fn a_comparison_frame_parses_its_two_operands() {
        let bytes = concat!(
            "{\"record\":\"failure\",\"schema\":\"1.0\",\"kind\":\"assert_eq\",",
            "\"message\":\"assertion failed: left == right\",",
            "\"location\":{\"file\":\"a.rue\",\"line\":3,\"column\":5},",
            "\"left\":\"41\",\"right\":\"42\"}\n",
        );
        let frames = parse_channel(bytes.as_bytes());
        assert!(frames.malformed.is_none());
        let failure = frames.failure.expect("a failure frame");
        assert_eq!(failure.left.as_deref(), Some("41"));
        assert_eq!(failure.right.as_deref(), Some("42"));
        assert_eq!(failure.payload, "");
        assert_eq!(
            FailureKind::reported(&failure.kind),
            FailureKind::AssertEq,
            "a built-in producer's kind is normalized, not published verbatim"
        );
    }

    /// Empty is a value, not an absence: `@assert_eq` over two empty renderings
    /// must still publish both sides, or a consumer cannot tell that failure
    /// from a bare `@assert`.
    #[test]
    fn empty_operands_stay_distinct_from_absent_ones() {
        let bytes = concat!(
            "{\"record\":\"failure\",\"schema\":\"1.0\",\"kind\":\"assert_ne\",",
            "\"message\":\"assertion failed: left != right\",",
            "\"location\":{\"file\":\"a.rue\",\"line\":1,\"column\":1},",
            "\"left\":\"\",\"right\":\"\"}\n",
        );
        let failure = parse_channel(bytes.as_bytes())
            .failure
            .expect("a failure frame");
        assert_eq!(failure.left.as_deref(), Some(""));
        assert_eq!(failure.right.as_deref(), Some(""));
    }

    /// A rendering that is not valid UTF-8 never becomes a frame at all: the
    /// whole channel line is rejected upstream, and the verdict carries the
    /// runner's note rather than a re-encoded operand. That is what keeps the
    /// diff's inputs `str` all the way down, with no second encoding tag.
    #[test]
    fn a_non_utf8_channel_line_is_malformed_rather_than_re_encoded() {
        let mut bytes = b"{\"record\":\"failure\",\"kind\":\"assert_eq\",\"left\":\"".to_vec();
        bytes.extend_from_slice(&[0xff, 0xfe]);
        bytes.extend_from_slice(b"\",\"right\":\"\"}\n");
        let frames = parse_channel(&bytes);
        assert!(frames.failure.is_none());
        assert_eq!(
            frames.malformed.as_deref(),
            Some("a channel line was not valid UTF-8")
        );
        let classified = classify(Observation {
            supervision: Supervision::Exited,
            status: Ok(101),
            stderr: b"",
            frames: &frames,
        });
        assert_eq!(classified.verdict, Verdict::Fail(FailureKind::Exit));
        assert!(classified.runner_note.is_some());
    }

    /// A blank channel is the ordinary shape for a test image run with no
    /// descriptor 3 at all, and must not be mistaken for a broken one.
    #[test]
    fn an_empty_channel_is_not_malformed() {
        let frames = parse_channel(b"");
        assert_eq!(frames, ChannelFrames::default());
        assert_eq!(parse_channel(b"\n\n"), ChannelFrames::default());
    }

    #[test]
    fn failure_kinds_render_their_published_spelling() {
        assert_eq!(FailureKind::Incomplete.to_string(), "incomplete");
        assert_eq!(FailureKind::Assert.to_string(), "assert");
        assert_eq!(FailureKind::AssertEq.to_string(), "assert_eq");
        assert_eq!(FailureKind::AssertNe.to_string(), "assert_ne");
        assert_eq!(FailureKind::Trap("panic").to_string(), "trap:panic");
        assert_eq!(FailureKind::UnhandledError.to_string(), "unhandled_error");
        assert_eq!(FailureKind::Exit.to_string(), "exit");
        // The kind is one published spelling whichever capture overflowed.
        for stream in [
            CaptureStream::Stdout,
            CaptureStream::Stderr,
            CaptureStream::Channel,
        ] {
            let kind = FailureKind::OutputOverflow(Overflow { stream, budget: 7 });
            assert_eq!(kind.to_string(), "output_overflow");
        }
    }

    #[test]
    fn verdicts_render_their_published_spelling() {
        assert_eq!(Verdict::Pass.as_str(), "pass");
        assert_eq!(Verdict::Fail(FailureKind::Exit).as_str(), "fail");
        assert_eq!(Verdict::Timeout.as_str(), "timeout");
        assert_eq!(Verdict::Crash(11).as_str(), "crash");
        assert_eq!(Verdict::CompileError.as_str(), "compile_error");
        assert_eq!(FailureKind::CompileError.to_string(), "compile_error");
    }

    /// `compile_error` is decided by the compiler, never by an observation of a
    /// process, so no classification can produce it (ADR-0083 §3).
    #[test]
    fn no_observation_classifies_as_a_compile_error() {
        for (supervision, status, stderr, channel) in [
            (
                Supervision::Exited,
                Ok(0),
                &b""[..],
                "{\"record\":\"complete\",\"schema\":\"1.0\"}",
            ),
            (Supervision::Exited, Ok(0), &b""[..], ""),
            (Supervision::Exited, Ok(1), &b""[..], ""),
            (Supervision::Exited, Ok(101), &b"assertion failed"[..], ""),
            (Supervision::Exited, Err(9), &b""[..], ""),
            (Supervision::TimedOut, Err(9), &b""[..], ""),
        ] {
            let classification = classify(Observation {
                supervision,
                status,
                stderr,
                frames: &parse_channel(channel.as_bytes()),
            });
            assert_ne!(
                classification.verdict,
                Verdict::CompileError,
                "{status:?} must not classify as a compile error"
            );
        }
    }
}
