#!/usr/bin/env python3
"""Pin fuzz-failure reporting: fingerprinting, dedup, payloads, and fallback.

RUE-802 moved nightly fuzz crash tracking from GitHub Issues to Linear. Nothing
here can talk to Linear — CI has no key on a pull request, and a test that filed
real issues would be a menace — so every case drives the real client code
through the injected `Transport` seam with a mock. That covers exactly the parts
that decide whether a crash is reported once, twice, or not at all:

* the fingerprint is stable across run-to-run noise and distinguishes bugs;
* a fingerprint already tracked by an open issue produces a comment, not a
  second issue;
* the create payload carries the team, both labels, the title marker, and the
  fingerprint line the dedup search looks for;
* backend selection prefers Linear, falls back to GitHub, and fails loudly with
  no credentials at all — the "silently dropped failures" case;
* the workflow actually invokes the script, with the secret wired in.
"""

from __future__ import annotations

import os
import re
import shlex
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parent
SCRIPT = SCRIPTS / "fuzz-report-failure.py"

#: Root used for the workflow-contract cases. Buck hands the test a filegroup
#: directory; a direct run falls back to the repository checkout.
ROOT = Path(os.environ.get("RUE_FUZZ_REPORT_ROOT", SCRIPTS.parent))
NIGHTLY_MUTATION_TARGETS = (
    "lexer",
    "parser",
    "syntax_tree",
    "sema",
    "compiler",
    "warm_session",
    "compiler_aarch64",
    "compiler_x86_64_o1",
    "payload_schemas",
    "emitter",
    "emitter_aarch64",
    "emitter_sequence",
    "emitter_sequence_aarch64",
)

sys.path.insert(0, str(SCRIPTS))
from gatelib import load_script

fr = load_script("fuzz-report-failure.py", __file__)
fw = load_script("validate-fuzz-workflow.py", __file__)


def crash_dir_option(arguments: list[str]) -> str | None:
    for index, argument in enumerate(arguments):
        if argument.startswith("--crash-dir="):
            return argument.split("=", 1)[1]
        if argument == "--crash-dir" and index + 1 < len(arguments):
            return arguments[index + 1]
    return None


def workflow_crash_path_errors(workflow: str, targets: tuple[str, ...]) -> list[str]:
    """Check actual shell commands and artifact paths share one crash directory."""
    blocks = fw.step_blocks(workflow)
    errors = []
    producer_dirs = {}
    for target in targets:
        step_id = f"fuzz-{target.replace('_', '-')}"
        block = fw.matching_block(blocks, f"id: {step_id}")
        command_lines = (
            []
            if block is None
            else [line[len("        run: ") :] for line in block.splitlines() if line.startswith("        run: ")]
        )
        if len(command_lines) != 1:
            errors.append(f"{target}:mutation-command")
            continue
        producer_dirs[target] = crash_dir_option(shlex.split(command_lines[0]))
        if producer_dirs[target] is None:
            errors.append(f"{target}:crash-dir")

    differential = fw.matching_block(blocks, "id: fuzz-differential")
    differential_args = (
        [] if differential is None else shlex.split("\n".join(fw.scalar_lines(differential, "run")))
    )
    differential_dir = crash_dir_option(differential_args)
    if differential_dir is None:
        errors.append("differential:crash-dir")

    upload = fw.matching_block(blocks, "- name: Upload crash artifacts", 6)
    upload_paths = (
        []
        if upload is None
        else [line[len("          path: ") :] for line in upload.splitlines() if line.startswith("          path: ")]
    )
    upload_dir = upload_paths[0].rstrip("/") if len(upload_paths) == 1 else None
    if upload_dir is None:
        errors.append("upload:path")

    reporting = fw.matching_block(
        blocks, "- name: Report crashes (Linear, GitHub Issues fallback)", 6
    )
    report_args = (
        [] if reporting is None else shlex.split("\n".join(fw.scalar_lines(reporting, "run")))
    )
    report_dir = crash_dir_option(report_args)
    if report_dir is None:
        errors.append("report:crash-dir")

    if upload_dir is not None and report_dir is not None and upload_dir != report_dir:
        errors.append("upload/report:directory-mismatch")
    for target, crash_dir in producer_dirs.items():
        if crash_dir is not None and upload_dir is not None and crash_dir != upload_dir:
            errors.append(f"{target}:upload-directory-mismatch")
        if crash_dir is not None and report_dir is not None and crash_dir != report_dir:
            errors.append(f"{target}:report-directory-mismatch")
    for label, crash_dir in (("differential", differential_dir),):
        if crash_dir is not None and upload_dir is not None and crash_dir != upload_dir:
            errors.append(f"{label}:upload-directory-mismatch")
        if crash_dir is not None and report_dir is not None and crash_dir != report_dir:
            errors.append(f"{label}:report-directory-mismatch")
    return errors


class MockTransport(fr.Transport):
    """Scripted stand-in for the network.

    `responses` maps a GraphQL operation name (or `"<METHOD> <url-substring>"`
    for REST) to the decoded body to return. Every request is recorded so a test
    can assert on the payload that would have been sent.
    """

    def __init__(self, responses: dict | None = None) -> None:
        self.responses = responses or {}
        self.calls: list[tuple[str, str, dict | None]] = []

    def request(self, method, url, headers, payload):
        self.calls.append((method, url, payload))
        self.headers = headers
        operation = (payload or {}).get("operationName")
        if operation is not None:
            if operation not in self.responses:
                raise AssertionError(f"unscripted GraphQL operation: {operation}")
            return self.responses[operation]
        for key, value in self.responses.items():
            method_and_needle = key.split(" ", 1)
            if len(method_and_needle) == 2:
                want_method, needle = method_and_needle
                if want_method == method and needle in url:
                    return value
        return {}

    def operations(self) -> list[str]:
        return [(payload or {}).get("operationName") for _, _, payload in self.calls]

    def payload_for(self, operation: str) -> dict:
        for _, _, payload in self.calls:
            if (payload or {}).get("operationName") == operation:
                return payload
        raise AssertionError(f"{operation} was never sent")


TEAM_AND_LABELS = {
    "data": {
        "teams": {"nodes": [{"id": "team-rue", "key": "RUE"}]},
        "issueLabels": {
            "nodes": [
                {"id": "label-bug", "name": "Bug"},
                {"id": "label-auto", "name": "found-by:autonomous"},
                {"id": "label-other", "name": "chore"},
            ]
        },
    }
}

NO_MATCH = {"data": {"issues": {"nodes": []}}}

CREATED = {
    "data": {
        "issueCreate": {
            "success": True,
            "issue": {
                "id": "issue-1",
                "identifier": "RUE-900",
                "url": "https://linear.app/rue/issue/RUE-900",
            },
        }
    }
}

COMMENTED = {"data": {"commentCreate": {"success": True}}}


def crash(**overrides) -> "fr.Crash":
    fields = {
        "target": "compiler",
        "signature": "panic at crates/rue-sema/src/check.rs:120:9: unwrap on None",
        "outcome": "panic: unwrap on None",
        "repro": "crash-compiler-deadbeef-0123456789abcdef.txt",
    }
    fields.update(overrides)
    return fr.Crash(**fields)


class FingerprintTests(unittest.TestCase):
    def test_run_to_run_noise_does_not_change_the_fingerprint(self):
        """The same bug seen twice must dedup, or every night refiles it."""
        first = (
            "panic at /home/runner/work/rue/rue/crates/rue-sema/src/check.rs:120:9: "
            "index out of bounds at 0x7ffd41a2b0c8 (len 65536)"
        )
        second = (
            "panic at /tmp/build-9/crates/rue-sema/src/check.rs:134:11: "
            "index out of bounds at 0x55c19ab34210 (len 131072)"
        )
        self.assertEqual(
            fr.fingerprint("sema", first),
            fr.fingerprint("sema", second),
        )

    def test_generator_seed_is_erased(self):
        self.assertEqual(
            fr.fingerprint("differential", "oracle/compiled disagree, seed 4"),
            fr.fingerprint("differential", "oracle/compiled disagree, seed 918273"),
        )

    def test_same_basename_in_two_crates_is_not_one_bug(self):
        """Path normalization must not fold `rue-sema` and `rue-codegen`."""
        self.assertNotEqual(
            fr.fingerprint("sema", "panic at /w/rue/crates/rue-sema/src/check.rs:1:1"),
            fr.fingerprint(
                "sema", "panic at /w/rue/crates/rue-codegen/src/check.rs:1:1"
            ),
        )

    def test_relative_paths_are_left_alone(self):
        """A relative path is already run-stable; rewriting it only loses detail."""
        self.assertEqual(
            fr.normalize_signature("panic at crates/rue-sema/src/check.rs:9:1"),
            "panic at crates/rue-sema/src/check.rs:LINE",
        )

    def test_distinct_crashes_do_not_collide(self):
        self.assertNotEqual(
            fr.fingerprint("sema", "panic: unwrap on None"),
            fr.fingerprint("sema", "panic: division by zero"),
        )

    def test_same_signature_on_different_targets_is_a_different_bug(self):
        """A shared panic string in the lexer and the emitter is two bugs."""
        self.assertNotEqual(
            fr.fingerprint("lexer", "signal 11"),
            fr.fingerprint("emitter", "signal 11"),
        )

    def test_short_numbers_survive_normalization(self):
        """`signal 6` and `signal 11` must stay distinguishable."""
        self.assertNotEqual(
            fr.fingerprint("emitter", "killed by signal 6"),
            fr.fingerprint("emitter", "killed by signal 11"),
        )

    def test_fingerprint_is_a_short_stable_hex_string(self):
        value = fr.fingerprint("lexer", "panic: boom")
        self.assertEqual(len(value), 16)
        self.assertTrue(all(character in "0123456789abcdef" for character in value))


class CollectionTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.dir = Path(self.tmp.name)
        self.addCleanup(self.tmp.cleanup)

    def write_rue_fuzz_crash(self, target, sig_hash, input_hash, signature, outcome):
        path = self.dir / f"crash-{target}-{sig_hash}-{input_hash}.txt"
        path.write_text("fn main() { }")
        path.with_name(path.name + ".meta").write_text(
            f"target: {target}\nsignature: {signature}\noutcome: {outcome}\n"
        )
        return path

    def test_reads_rue_fuzz_reproducer_and_its_meta_sibling(self):
        self.write_rue_fuzz_crash(
            "sema", "aabbccdd", "0011223344556677", "panic:check.rs", "panic: boom"
        )
        [found] = fr.collect_crashes(self.dir)
        self.assertEqual(found.target, "sema")
        self.assertEqual(found.signature, "panic:check.rs")
        self.assertEqual(found.outcome, "panic: boom")

    def test_two_inputs_with_one_signature_report_once(self):
        """Otherwise a night that hit one bug 40 times files 40 issues."""
        self.write_rue_fuzz_crash(
            "sema", "aabbccdd", "0011223344556677", "panic:check.rs", "panic: boom"
        )
        self.write_rue_fuzz_crash(
            "sema", "aabbccdd", "ffeeddccbbaa9988", "panic:check.rs", "panic: boom"
        )
        self.assertEqual(len(fr.collect_crashes(self.dir)), 1)

    def test_missing_meta_still_reports_a_distinct_crash(self):
        (self.dir / "crash-lexer-12345678-0123456789abcdef.txt").write_text("\x00\x01")
        (self.dir / "crash-lexer-87654321-fedcba9876543210.txt").write_text("\x02")
        found = fr.collect_crashes(self.dir)
        self.assertEqual(len(found), 2)
        self.assertEqual({c.target for c in found}, {"lexer"})

    def test_oracle_diff_repro_is_recognized(self):
        (self.dir / "oracle-diff-seed-77.rue").write_text(
            "// rue-oracle-diff differential miscompile (seed 77)\n"
            "// reason: exit code differs: oracle=0 compiled=1\n"
            "// regenerate: rue-oracle-diff fuzz --start 77 --seeds 1\n"
            "\nfn main() {}\n"
        )
        [found] = fr.collect_crashes(self.dir)
        self.assertEqual(found.target, "differential")
        self.assertIn("exit code differs", found.signature)

    def test_two_seeds_of_one_disagreement_report_once(self):
        for seed in (77, 91):
            (self.dir / f"oracle-diff-seed-{seed}.rue").write_text(
                f"// rue-oracle-diff differential miscompile (seed {seed})\n"
                "// reason: exit code differs: oracle=0 compiled=1\n"
                "\nfn main() {}\n"
            )
        self.assertEqual(len(fr.collect_crashes(self.dir)), 1)

    def test_missing_directory_is_not_an_error(self):
        self.assertEqual(fr.collect_crashes(self.dir / "absent"), [])

    def test_failed_targets_synthesize_reports_when_no_repro_survives(self):
        """A wedged or timed-out step must still reach the tracker."""
        found = fr.crashes_from_failed_targets(["lexer", "emitter_aarch64"])
        self.assertEqual([c.target for c in found], ["lexer", "emitter_aarch64"])
        self.assertEqual(len({c.fingerprint for c in found}), 2)

    def test_job_level_failure_still_produces_one_report(self):
        self.assertEqual(len(fr.crashes_from_failed_targets([])), 1)


class PayloadTests(unittest.TestCase):
    def test_title_carries_marker_target_and_fingerprint(self):
        title = fr.issue_title(crash())
        self.assertTrue(title.startswith(fr.FUZZ_MARKER))
        self.assertIn("compiler", title)
        self.assertIn(crash().fingerprint, title)

    def test_body_carries_the_dedup_needle_verbatim(self):
        """The description must contain exactly what `find_open` searches for."""
        body = fr.issue_body(crash(), "https://ci/run/1")
        self.assertIn(fr.LinearTracker._needle(crash().fingerprint), body)

    def test_body_records_run_target_and_reproducer(self):
        body = fr.issue_body(crash(), "https://ci/run/1")
        self.assertIn("https://ci/run/1", body)
        self.assertIn("crash-compiler-deadbeef-0123456789abcdef.txt", body)
        self.assertIn("rue-fuzz", body)

    def test_github_fallback_body_says_it_is_a_fallback(self):
        body = fr.issue_body(
            crash(), "https://ci/run/1", fr.GitHubTracker.FALLBACK_NOTE
        )
        self.assertIn("LINEAR_API_KEY", body)
        self.assertIn("fallback", body.lower())


class LinearTrackerTests(unittest.TestCase):
    def test_new_crash_is_filed_with_team_labels_and_marker(self):
        transport = MockTransport(
            {
                "FuzzDedup": NO_MATCH,
                "FuzzTeamAndLabels": TEAM_AND_LABELS,
                "FuzzIssueCreate": CREATED,
            }
        )
        tracker = fr.LinearTracker(transport, "lin_api_test")
        result = fr.report(tracker, [crash()], "https://ci/run/1")

        self.assertEqual((result.created, result.recurrences), (1, 0))
        payload = transport.payload_for("FuzzIssueCreate")["variables"]["input"]
        self.assertEqual(payload["teamId"], "team-rue")
        self.assertEqual(sorted(payload["labelIds"]), ["label-auto", "label-bug"])
        self.assertIn(fr.FUZZ_MARKER, payload["title"])
        self.assertIn(fr.FINGERPRINT_FIELD, payload["description"])

    def test_known_crash_comments_instead_of_filing_again(self):
        transport = MockTransport(
            {
                "FuzzDedup": {
                    "data": {
                        "issues": {
                            "nodes": [{"id": "issue-7", "identifier": "RUE-801"}]
                        }
                    }
                },
                "FuzzCommentCreate": COMMENTED,
            }
        )
        result = fr.report(
            fr.LinearTracker(transport, "lin_api_test"), [crash()], "https://ci/run/2"
        )

        self.assertEqual((result.created, result.recurrences), (0, 1))
        self.assertNotIn("FuzzIssueCreate", transport.operations())
        comment = transport.payload_for("FuzzCommentCreate")["variables"]["input"]
        self.assertEqual(comment["issueId"], "issue-7")
        self.assertIn("https://ci/run/2", comment["body"])

    def test_dedup_searches_the_labelled_field_not_the_bare_hash(self):
        """A bare hash matches unrelated issues; the labelled field does not."""
        transport = MockTransport(
            {
                "FuzzDedup": NO_MATCH,
                "FuzzTeamAndLabels": TEAM_AND_LABELS,
                "FuzzIssueCreate": CREATED,
            }
        )
        fr.report(fr.LinearTracker(transport, "k"), [crash()], "u")
        needle = transport.payload_for("FuzzDedup")["variables"]["needle"]
        self.assertIn(fr.FINGERPRINT_FIELD, needle)
        self.assertIn(crash().fingerprint, needle)

    def test_dedup_query_excludes_closed_issues_and_other_teams(self):
        transport = MockTransport(
            {
                "FuzzDedup": NO_MATCH,
                "FuzzTeamAndLabels": TEAM_AND_LABELS,
                "FuzzIssueCreate": CREATED,
            }
        )
        fr.report(fr.LinearTracker(transport, "k"), [crash()], "u")
        sent = transport.payload_for("FuzzDedup")
        self.assertIn('nin: ["completed", "canceled"]', sent["query"])
        self.assertEqual(sent["variables"]["teamKey"], "RUE")

    def test_two_distinct_crashes_file_two_issues(self):
        transport = MockTransport(
            {
                "FuzzDedup": NO_MATCH,
                "FuzzTeamAndLabels": TEAM_AND_LABELS,
                "FuzzIssueCreate": CREATED,
            }
        )
        result = fr.report(
            fr.LinearTracker(transport, "k"),
            [crash(), crash(target="lexer", signature="panic: other")],
            "u",
        )
        self.assertEqual(result.created, 2)
        # Team/label resolution is cached, not repeated per crash.
        self.assertEqual(transport.operations().count("FuzzTeamAndLabels"), 1)

    def test_missing_label_warns_but_still_files(self):
        """Losing a label beats losing the crash report."""
        transport = MockTransport(
            {
                "FuzzDedup": NO_MATCH,
                "FuzzTeamAndLabels": {
                    "data": {
                        "teams": {"nodes": [{"id": "team-rue", "key": "RUE"}]},
                        "issueLabels": {"nodes": [{"id": "label-bug", "name": "Bug"}]},
                    }
                },
                "FuzzIssueCreate": CREATED,
            }
        )
        result = fr.report(fr.LinearTracker(transport, "k"), [crash()], "u")
        self.assertEqual(result.created, 1)
        payload = transport.payload_for("FuzzIssueCreate")["variables"]["input"]
        self.assertEqual(payload["labelIds"], ["label-bug"])

    def test_graphql_errors_are_surfaced(self):
        transport = MockTransport({"FuzzDedup": {"errors": [{"message": "nope"}]}})
        with self.assertRaises(fr.TransportError):
            fr.report(fr.LinearTracker(transport, "k"), [crash()], "u")

    def test_unsuccessful_create_is_an_error(self):
        transport = MockTransport(
            {
                "FuzzDedup": NO_MATCH,
                "FuzzTeamAndLabels": TEAM_AND_LABELS,
                "FuzzIssueCreate": {"data": {"issueCreate": {"success": False}}},
            }
        )
        with self.assertRaises(fr.TransportError):
            fr.report(fr.LinearTracker(transport, "k"), [crash()], "u")

    def test_personal_key_is_sent_raw_and_oauth_token_as_bearer(self):
        self.assertEqual(
            fr.LinearTracker(MockTransport(), "lin_api_abc")._headers()["Authorization"],
            "lin_api_abc",
        )
        self.assertEqual(
            fr.LinearTracker(MockTransport(), "lin_oauth_abc")._headers()[
                "Authorization"
            ],
            "Bearer lin_oauth_abc",
        )


class GitHubFallbackTests(unittest.TestCase):
    def test_fallback_dedups_per_fingerprint_not_per_label(self):
        """The pre-RUE-802 behavior folded every crash into one open issue."""
        existing = [
            {
                "number": 12,
                "body": "Fuzz-Fingerprint: `" + fr.fingerprint("lexer", "other") + "`",
            }
        ]
        transport = MockTransport({"GET /issues": existing})
        result = fr.report(
            fr.GitHubTracker(transport, "token", "rue-lang/rue"), [crash()], "u"
        )
        self.assertEqual((result.created, result.recurrences), (1, 0))

    def test_fallback_comments_on_a_matching_open_issue(self):
        existing = [
            {"number": 12, "body": fr.LinearTracker._needle(crash().fingerprint)}
        ]
        transport = MockTransport({"GET /issues": existing})
        result = fr.report(
            fr.GitHubTracker(transport, "token", "rue-lang/rue"), [crash()], "u"
        )
        self.assertEqual((result.created, result.recurrences), (0, 1))
        method, url, _ = transport.calls[-1]
        self.assertEqual(method, "POST")
        self.assertTrue(url.endswith("/issues/12/comments"))

    def test_fallback_issue_keeps_the_fuzz_crash_label(self):
        transport = MockTransport({"GET /issues": []})
        fr.report(fr.GitHubTracker(transport, "token", "rue-lang/rue"), [crash()], "u")
        _, _, payload = transport.calls[-1]
        self.assertIn("fuzz-crash", payload["labels"])
        self.assertIn("LINEAR_API_KEY", payload["body"])


class BackendSelectionTests(unittest.TestCase):
    def test_linear_is_preferred_when_the_key_is_present(self):
        tracker = fr.select_tracker(
            fr.Environment(linear_api_key="k", github_token="t", repo="a/b"),
            MockTransport(),
        )
        self.assertIsInstance(tracker, fr.LinearTracker)

    def test_github_is_used_when_the_key_is_absent(self):
        tracker = fr.select_tracker(
            fr.Environment(github_token="t", repo="a/b"), MockTransport()
        )
        self.assertIsInstance(tracker, fr.GitHubTracker)

    def test_no_credentials_fails_loudly(self):
        """Reporting nothing and exiting 0 is the failure mode RUE-802 fixes."""
        with self.assertRaises(fr.TransportError):
            fr.select_tracker(fr.Environment(), MockTransport())

    def test_explicit_linear_backend_does_not_silently_fall_back(self):
        with self.assertRaises(fr.TransportError):
            fr.select_tracker(
                fr.Environment(github_token="t", repo="a/b"),
                MockTransport(),
                backend="linear",
            )

    def test_environment_reads_the_documented_variable_names(self):
        environment = fr.Environment.from_os(
            {
                "LINEAR_API_KEY": " k ",
                "GITHUB_TOKEN": "t",
                "GITHUB_REPOSITORY": "rue-lang/rue",
            }
        )
        self.assertEqual(environment.linear_api_key, "k")
        self.assertEqual(environment.repo, "rue-lang/rue")


class EndToEndTests(unittest.TestCase):
    def test_dry_run_files_every_collected_crash(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "crash-sema-aabbccdd-0011223344556677.txt"
            path.write_text("fn main() {}")
            path.with_name(path.name + ".meta").write_text(
                "target: sema\nsignature: panic:check.rs\noutcome: panic: boom\n"
            )
            completed = subprocess.run(
                [
                    sys.executable,
                    str(SCRIPT),
                    "--dry-run",
                    "--crash-dir",
                    tmp,
                    "--run-url",
                    "https://ci/run/9",
                ],
                capture_output=True,
                text=True,
                env={**os.environ, "LINEAR_API_KEY": ""},
            )
        self.assertEqual(completed.returncode, 0, completed.stderr)
        self.assertIn("FuzzIssueCreate", completed.stdout)
        self.assertIn("1 issue(s) filed", completed.stdout)

    def test_dry_run_without_reproducers_reports_the_failed_targets(self):
        with tempfile.TemporaryDirectory() as tmp:
            completed = subprocess.run(
                [
                    sys.executable,
                    str(SCRIPT),
                    "--dry-run",
                    "--crash-dir",
                    tmp,
                    "--failed-targets",
                    "lexer,emitter_aarch64",
                ],
                capture_output=True,
                text=True,
            )
        self.assertEqual(completed.returncode, 0, completed.stderr)
        self.assertIn("2 issue(s) filed", completed.stdout)

    def test_timeout_reproducer_in_report_directory_is_reported_from_its_meta(self):
        """A saved timeout must win over the anonymous failed-step fallback."""
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "crash-sema-aabbccdd-0011223344556677.txt"
            path.write_text("fn main() { let x = 1; }\n")
            path.with_name(path.name + ".meta").write_text(
                "target: sema\nsignature: timeout: sema analysis exceeded budget\n"
                "outcome: timeout after 30 seconds\n"
            )
            completed = subprocess.run(
                [
                    sys.executable,
                    str(SCRIPT),
                    "--dry-run",
                    "--crash-dir",
                    tmp,
                    "--failed-targets",
                    "sema",
                    "--run-url",
                    "https://ci/run/timeout",
                ],
                capture_output=True,
                text=True,
            )
        self.assertEqual(completed.returncode, 0, completed.stderr)
        self.assertIn("crash-sema-aabbccdd-0011223344556677.txt", completed.stdout)
        self.assertIn("timeout after 30 seconds", completed.stdout)
        self.assertNotIn("No reproducer survived", completed.stdout)

    def test_missing_credentials_exits_non_zero(self):
        completed = subprocess.run(
            [sys.executable, str(SCRIPT), "--crash-dir", "/nonexistent"],
            capture_output=True,
            text=True,
            env={
                key: value
                for key, value in os.environ.items()
                if key not in ("LINEAR_API_KEY", "GITHUB_TOKEN", "GITHUB_REPOSITORY")
            },
        )
        self.assertEqual(completed.returncode, 1)
        self.assertIn("no usable issue tracker", completed.stderr)


class WorkflowContractTests(unittest.TestCase):
    """The script only helps if the nightly workflow actually runs it."""

    def setUp(self):
        self.workflow = (ROOT / ".github/workflows/fuzz.yml").read_text()

    def test_workflow_reports_through_the_script(self):
        self.assertIn("scripts/fuzz-report-failure.py", self.workflow)

    def test_workflow_passes_the_linear_secret_and_the_github_fallback_token(self):
        self.assertIn("LINEAR_API_KEY: ${{ secrets.LINEAR_API_KEY }}", self.workflow)
        self.assertIn("GITHUB_TOKEN:", self.workflow)

    def test_workflow_keeps_issues_write_for_the_fallback_path(self):
        self.assertIn("issues: write", self.workflow)

    def test_workflow_no_longer_files_issues_inline(self):
        """The inline github-script filing path is what RUE-802 replaced."""
        self.assertNotIn("github.rest.issues.create", self.workflow)
        self.assertNotIn("github.rest.issues.listForRepo", self.workflow)

    def test_reporting_runs_even_when_the_crash_upload_is_all_that_survived(self):
        self.assertIn("if: failure()", self.workflow)

    def test_evolved_corpus_uses_immutable_restore_and_save_keys(self):
        """Nightly persistence must survive failures without caching code."""
        self.assertIn("actions/cache/restore@v5", self.workflow)
        self.assertIn("actions/cache/save@v5", self.workflow)
        self.assertIn("if: always()", self.workflow)
        self.assertIn("group: fuzz-corpus-mutation", self.workflow)
        self.assertIn("cancel-in-progress: false", self.workflow)
        self.assertIn("rue-fuzz-corpus-v3-", self.workflow)
        self.assertNotIn("hashFiles('crates/rue-fuzz/src/**'", self.workflow)

    def test_each_registered_mutation_step_has_private_input_and_output(self):
        # Keep this inventory explicit: deriving it only from output paths
        # would let a newly registered target silently skip restore or save.
        targets = NIGHTLY_MUTATION_TARGETS
        for target in targets:
            self.assertEqual(fw.validate_target(self.workflow, target), [])
            self.assertIn(
                f"path: crates/rue-fuzz/nightly-restored/{target}", self.workflow
            )
            self.assertIn(
                f"restore-keys: rue-fuzz-corpus-v3-{target}-", self.workflow
            )
            self.assertIn(
                f"key: rue-fuzz-corpus-v3-{target}-${{{{ github.run_id }}}}-${{{{ github.run_attempt }}}}",
                self.workflow,
            )
            self.assertIn(
                f"--input-corpus=\"crates/rue-fuzz/nightly-input/$target\"",
                self.workflow,
            )
            self.assertIn(
                f"--output-corpus=\"crates/rue-fuzz/nightly-corpus/$target\"",
                self.workflow,
            )
            self.assertIn(
                f"path: crates/rue-fuzz/nightly-restored/{target}", self.workflow
            )
        self.assertEqual(self.workflow.count("actions/cache/restore@v5"), len(targets))
        self.assertEqual(self.workflow.count("actions/cache/save@v5"), len(targets))
        self.assertEqual(set(re.findall(r"--max-time=(\d+)", self.workflow)), {"300"})
        mutation_steps = re.findall(r"^\s+run: .*--max-time=300", self.workflow, re.MULTILINE)
        self.assertEqual(len(mutation_steps), len(targets))
        self.assertEqual(
            self.workflow.count(
                "if: always() && steps.publish_clean_corpus.outcome == 'success'"
            ),
            len(targets),
        )

    def test_all_crash_producers_upload_and_report_share_their_actual_directory(self):
        self.assertEqual(
            workflow_crash_path_errors(self.workflow, NIGHTLY_MUTATION_TARGETS), []
        )

    def test_each_mutation_lane_requires_its_explicit_crash_directory(self):
        for target in NIGHTLY_MUTATION_TARGETS:
            with self.subTest(target=target, change="remove"):
                lane = f"--crash-dir=crates/rue-fuzz/crashes "
                mutation = f"--evolve-corpus=crates/rue-fuzz/nightly-corpus/{target}"
                changed = self.workflow.replace(lane + mutation, mutation, 1)
                self.assertIn(
                    f"{target}:crash-dir",
                    workflow_crash_path_errors(changed, NIGHTLY_MUTATION_TARGETS),
                )
            with self.subTest(target=target, change="drift"):
                wrong = f"--crash-dir=crates/rue-fuzz/other-crashes "
                original = f"--crash-dir=crates/rue-fuzz/crashes "
                command_prefix = f"--evolve-corpus=crates/rue-fuzz/nightly-corpus/{target}"
                changed = self.workflow.replace(
                    original + command_prefix, wrong + command_prefix, 1
                )
                self.assertIn(
                    f"{target}:upload-directory-mismatch",
                    workflow_crash_path_errors(changed, NIGHTLY_MUTATION_TARGETS),
                )

    def test_upload_report_and_differential_path_drift_is_rejected(self):
        changed_upload = self.workflow.replace(
            "          path: crates/rue-fuzz/crashes/",
            "          path: crates/rue-fuzz/other-crashes/",
            1,
        )
        self.assertIn(
            "upload/report:directory-mismatch",
            workflow_crash_path_errors(changed_upload, NIGHTLY_MUTATION_TARGETS),
        )

        changed_report = self.workflow.replace(
            "            --crash-dir crates/rue-fuzz/crashes \\",
            "            --crash-dir crates/rue-fuzz/other-crashes \\",
            1,
        )
        self.assertIn(
            "upload/report:directory-mismatch",
            workflow_crash_path_errors(changed_report, NIGHTLY_MUTATION_TARGETS),
        )

        changed_differential = self.workflow.replace(
            "fuzz --seeds 500 --crash-dir crates/rue-fuzz/crashes",
            "fuzz --seeds 500 --crash-dir crates/rue-fuzz/other-crashes",
            1,
        )
        self.assertIn(
            "differential:upload-directory-mismatch",
            workflow_crash_path_errors(changed_differential, NIGHTLY_MUTATION_TARGETS),
        )

    def test_prepare_operation_is_the_only_corpus_assembly_path(self):
        self.assertIn("--prepare-corpus=", self.workflow)
        self.assertIn("--fresh-corpus=crates/rue-fuzz/spec-seeds", self.workflow)
        self.assertIn("--output-corpus=", self.workflow)
        self.assertIn("--publish-corpus=", self.workflow)
        self.assertIn("--cache-corpus=", self.workflow)
        self.assertIn(
            "if: always() && steps.publish_clean_corpus.outcome == 'success'",
            self.workflow,
        )

    def test_live_target_guard_checks_cache_wiring(self):
        guard = fw.matching_block(
            fw.step_blocks(self.workflow),
            "- name: Verify every registered fuzz target is scheduled",
            6,
        )
        self.assertIsNotNone(guard)
        self.assertIn(
            "python3 scripts/validate-fuzz-workflow.py", guard
        )
        self.assertNotIn(
            "${{ github.run_id }}", guard
        )
        self.assertNotIn(
            "${{ github.run_attempt }}", guard
        )
        self.assertIn(
            '.github/workflows/fuzz.yml "${scheduled[@]}"',
            guard,
        )
        self.assertNotRegex(self.workflow, r"\b(?:find|cp)\s+.*nightly-(?:restored|corpus)")

    def test_live_target_validator_rejects_expression_interpolation_drift(self):
        target = "lexer"
        generation_key = (
            f"key: rue-fuzz-corpus-v3-{target}-"
            "${{ github.run_id }}-${{ github.run_attempt }}"
        )
        drifted = self.workflow.replace(
            generation_key,
            f"key: rue-fuzz-corpus-v3-{target}-12345-1",
        )
        self.assertEqual(
            fw.validate_target(drifted, target),
            [
                "lexer:restore-generation-key",
                "lexer:save-generation-key",
            ],
        )

    def test_live_target_validator_rejects_a_missing_target_field(self):
        target = "lexer"
        missing_aggregation = self.workflow.replace(
            "steps.fuzz-lexer.outcome == 'failure' ||", "", 1
        )
        self.assertEqual(
            fw.validate_target(missing_aggregation, target),
            ["lexer:failure-aggregation"],
        )

    def test_live_target_validator_ignores_a_commented_out_mutation_command(self):
        target = "lexer"
        command = (
            "./buck2 run //crates/rue-fuzz:rue-fuzz -- --mutate --max-time=300 "
            "--crash-dir=crates/rue-fuzz/crashes "
            "--evolve-corpus=crates/rue-fuzz/nightly-corpus/lexer lexer "
            "crates/rue-fuzz/nightly-input/lexer"
        )
        commented = self.workflow.replace(
            f"        run: {command}",
            f"        run: |\n          # {command}",
        )
        self.assertEqual(
            fw.validate_target(commented, target),
            ["lexer:five-minute-step"],
        )

    def test_live_target_validator_ignores_aggregation_shell_comments(self):
        target = "lexer"
        camouflaged = self.workflow.replace(
            "          steps.fuzz-lexer.outcome == 'failure' ||\n", "", 1
        ).replace(
            '          echo "One or more fuzz targets found crashes (see step outcomes above)."',
            "          # steps.fuzz-lexer.outcome == 'failure'\n"
            '          echo "One or more fuzz targets found crashes (see step outcomes above)."',
            1,
        )
        self.assertEqual(
            fw.validate_target(camouflaged, target),
            ["lexer:failure-aggregation"],
        )

    def test_live_target_validator_rejects_a_disabled_mutation_step(self):
        disabled = self.workflow.replace(
            "        id: fuzz-lexer\n",
            "        id: fuzz-lexer\n        if: false\n",
            1,
        )
        self.assertEqual(
            fw.validate_target(disabled, "lexer"),
            ["lexer:five-minute-step"],
        )

    def test_live_target_validator_rejects_a_dead_aggregation_clause(self):
        dead_clause = self.workflow.replace(
            "          steps.fuzz-lexer.outcome == 'failure' ||",
            "          false && steps.fuzz-lexer.outcome == 'failure' ||",
            1,
        )
        self.assertEqual(
            fw.validate_target(dead_clause, "lexer"),
            ["lexer:failure-aggregation"],
        )

    def test_live_target_validator_rejects_a_folded_dead_aggregation_clause(self):
        dead_clause = self.workflow.replace(
            "          steps.fuzz-lexer.outcome == 'failure' ||",
            "          false &&\n          steps.fuzz-lexer.outcome == 'failure' ||",
            1,
        )
        self.assertEqual(
            fw.validate_target(dead_clause, "lexer"),
            ["lexer:failure-aggregation"],
        )

    def test_every_aggregated_target_is_also_named_to_the_reporter(self):
        """A target the reporter does not name degrades to `(job-level failure)`.

        The workflow already fails when a registered fuzz target has no
        `--max-time` step. This closes the other half: a target that runs and is
        aggregated, but was forgotten in the reporting step's `record` list,
        would still be reported — just anonymously, with no target to triage by.
        """
        aggregation, _, reporting = self.workflow.partition(
            "- name: Report crashes"
        )
        _, _, aggregation = aggregation.partition(
            "- name: Fail if any fuzz step found crashes"
        )
        pattern = re.compile(r"steps\.([\w-]+)\.outcome")
        aggregated = set(pattern.findall(aggregation))
        reported = set(pattern.findall(reporting))
        reported.discard("publish_clean_corpus")
        self.assertEqual(aggregated, reported)


if __name__ == "__main__":
    unittest.main()
