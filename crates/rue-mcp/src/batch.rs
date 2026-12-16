//! Several tool calls in one: the `script` tool, and what it shares with
//! `rue-tool script`.
//!
//! A script with no editing step only reads, so it needs no private copy:
//! its steps run here, against the retained analysis, and one that fails
//! does not stop the others. A script with an editing step is all or
//! nothing. The server runs it as a `rue-tool script` process, because the
//! copy changes the working directory and environment, which the server's
//! other requests share; the process asks before it writes, so a cancelled
//! request writes nothing.

use crate::cli::{Step, dispatch_with, refused, step};
use crate::{INVALID_PARAMS, RequestControl, claim_response_for_dispatch, rpc_error, tool_error};
use serde_json::{Map, Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

/// The most a script's result takes, in bytes. Each step's result is whole
/// when they all fit; otherwise the longest are cut, each saying so.
pub(crate) const RESULT_BYTES: usize = 24 * 1024;

/// Steps a script result lists; the rest are counted.
pub(crate) const SHOWN_STEPS: usize = 50;

/// The steps that failed past those, whose reasons are listed too.
const SHOWN_FAILURES: usize = 10;

/// The least a cut result, or part of a list's item, is worth giving.
const LEAST_BYTES: usize = 160;

/// Starts what stands for a part left out, where it was.
const CUT: &str = "…cut: ";
/// Room for it, with the numbers after it.
const CUT_BYTES: usize = 48;

/// How long a script that edits may run, in seconds, unless
/// `RUE_SCRIPT_TIMEOUT` says.
const TIMEOUT_SECONDS: u64 = 900;

/// How long a script process told to end may take before it is killed.
const END_GRACE: Duration = Duration::from_secs(3);

/// How long the files may take to be written once the server has agreed.
const WRITE_GRACE: Duration = Duration::from_secs(60);

/// The line a script process prints before it writes, and the answer that
/// lets it.
const READY: &str = "{\"ready\":true}";
const GO: &str = "go";

/// Run a script that only reads. None once the request is cancelled.
pub(crate) fn read(
    steps: &[Step],
    commit: bool,
    control: &Arc<RequestControl>,
    shutting_down: &AtomicBool,
) -> Option<Value> {
    let started = Instant::now();
    let mut reports = Vec::new();
    let mut failed = Vec::new();
    for (position, step) in steps.iter().enumerate() {
        let outcome = dispatch_with(&step.tool, step.arguments.clone(), control, shutting_down);
        if stopped(control, shutting_down) {
            return None;
        }
        let ok = matches!(&outcome, Ok(value) if !refused(value));
        if !ok {
            failed.push(position);
        }
        if position < SHOWN_STEPS || (!ok && reports.len() < SHOWN_STEPS + SHOWN_FAILURES) {
            reports.push(report(position, step, ok, outcome));
        }
    }
    let shown = reports.len();
    let mut result = json!({"ok": failed.is_empty(), "committed": false, "steps": reports});
    if !failed.is_empty() {
        result["failed"] = failures(&failed);
    }
    if steps.len() > shown {
        result["moreSteps"] = json!(steps.len() - shown);
    }
    if commit {
        result["message"] = json!("no step edits, so there was nothing to commit");
    }
    result["time"] = json!({"ms": started.elapsed().as_millis()});
    fit_steps(&mut result);
    Some(result)
}

/// The steps that failed, as every script reports them.
pub(crate) fn failures(steps: &[usize]) -> Value {
    let shown = steps.iter().take(SHOWN_STEPS).collect::<Vec<_>>();
    json!({"count": steps.len(), "steps": shown})
}

/// One step's entry: the result its tool gives when called alone.
pub(crate) fn report(
    position: usize,
    step: &Step,
    ok: bool,
    outcome: Result<Value, String>,
) -> Value {
    let mut result =
        outcome.unwrap_or_else(|message| json!({"refused": "bad-arguments", "message": message}));
    if let Some(object) = result.as_object_mut() {
        object.remove("isError");
        // An editing step commits to the script's copy; whether the program
        // was written is the script's to say.
        object.remove("committed");
    }
    let mut entry = json!({"step": position, "tool": step.tool, "ok": ok, "result": result});
    // In a file with comments or blank lines, the line finds the step.
    if step.line != position + 1 {
        entry["line"] = json!(step.line);
    }
    entry
}

// --- Bounds ------------------------------------------------------------

fn size(value: &Value) -> usize {
    serde_json::to_string(value).map_or(0, |text| text.len())
}

/// The most each of `sizes` may take of `budget`: the small ones whole, and
/// what they leave shared evenly by the rest.
fn shares(sizes: &[usize], budget: usize) -> usize {
    let mut sorted = sizes.to_vec();
    sorted.sort_unstable();
    let mut left = budget;
    for (index, size) in sorted.iter().enumerate() {
        let each = left / (sorted.len() - index);
        if *size > each {
            return each;
        }
        left -= size;
    }
    usize::MAX
}

/// Cut the steps' results so that the whole result keeps to
/// [`RESULT_BYTES`], filling it as far as it can: what is cut leaves gaps,
/// so a larger share is tried until the result no longer fits.
pub(crate) fn fit_steps(result: &mut Value) {
    if size(result) <= RESULT_BYTES {
        return;
    }
    result["more"] = json!(
        "some results are cut, where it says \u{2026}cut: run those steps alone, or narrow them"
    );
    let (mut low, mut high) = (RESULT_BYTES, 3 * RESULT_BYTES);
    let mut best = cut_to(result, low);
    for _ in 0..6 {
        let middle = (low + high) / 2;
        let tried = cut_to(result, middle);
        if size(&tried) <= RESULT_BYTES {
            (low, best) = (middle, tried);
        } else {
            high = middle;
        }
    }
    *result = best;
}

/// `result` with its longest steps cut to an equal share of `budget`.
fn cut_to(result: &Value, budget: usize) -> Value {
    let mut result = result.clone();
    let total = size(&result);
    let Some(steps) = result["steps"].as_array_mut() else {
        return result;
    };
    let sizes = steps
        .iter()
        .map(|step| size(&step["result"]))
        .collect::<Vec<_>>();
    let around = total - sizes.iter().sum::<usize>();
    let share = shares(&sizes, budget.saturating_sub(around));
    for (step, bytes) in steps.iter_mut().zip(sizes) {
        if bytes <= share {
            continue;
        }
        step["truncated"] = json!({"bytes": bytes});
        step["result"] = fit(&step["result"], share.saturating_sub(CUT_BYTES));
    }
    result
}

/// `value` in about `budget` bytes of JSON: an object keeps every short
/// field, a list its first items and a text its first lines. Where a part is
/// left out stands [`CUT`] and how much, so that nothing cut reads as empty
/// or as complete.
fn fit(value: &Value, budget: usize) -> Value {
    if size(value) <= budget {
        return value.clone();
    }
    let room = budget.saturating_sub(CUT_BYTES);
    match value {
        Value::Object(object) => {
            let frame = |key: &str| size(&json!(key)) + 2;
            let sizes = object
                .iter()
                .map(|(key, field)| frame(key) + size(field))
                .collect::<Vec<_>>();
            let even = shares(&sizes, room);
            let short = sizes.iter().filter(|bytes| **bytes <= even);
            let mut left = room - short.sum::<usize>();
            // Where an even share is too small to hold anything, the first
            // fields get enough and the others none.
            let share = even.max(LEAST_BYTES);
            let mut out = Map::new();
            for ((key, field), bytes) in object.iter().zip(sizes) {
                if bytes <= even {
                    out.insert(key.clone(), field.clone());
                } else if bytes <= share && bytes <= left {
                    left -= bytes;
                    out.insert(key.clone(), field.clone());
                } else if share <= left && share >= frame(key) + CUT_BYTES && holds_parts(field) {
                    left -= share;
                    out.insert(key.clone(), fit(field, share - frame(key)));
                }
            }
            let left_out = object.len() - out.len();
            if left_out > 0 {
                let what = format!("{left_out} of {} fields", object.len());
                out.insert(CUT.trim_end_matches(": ").to_owned(), json!(what));
            }
            Value::Object(out)
        }
        Value::Array(items) => {
            let mut out = Vec::new();
            let mut left = room;
            for item in items {
                let bytes = size(item) + 1;
                if bytes <= left {
                    left -= bytes;
                    out.push(item.clone());
                    continue;
                }
                if holds_parts(item) && left >= LEAST_BYTES {
                    out.push(fit(item, left - 1));
                }
                break;
            }
            let left_out = items.len() - out.len();
            if left_out > 0 {
                out.push(json!(format!("{CUT}{left_out} of {} items", items.len())));
            }
            Value::Array(out)
        }
        Value::String(text) => {
            let mut left = room;
            let mut end = 0;
            for (start, c) in text.char_indices() {
                let bytes = size(&json!(c.to_string())) - 2;
                if bytes > left {
                    break;
                }
                left -= bytes;
                end = start + c.len_utf8();
            }
            // Whole lines, when there are any.
            let end = text[..end].rfind('\n').map_or(end, |line| line + 1);
            let left_out = text.len() - end;
            json!(format!(
                "{}{CUT}{left_out} of {} bytes",
                &text[..end],
                text.len()
            ))
        }
        other => other.clone(),
    }
}

fn holds_parts(value: &Value) -> bool {
    value.is_object() || value.is_array() || value.is_string()
}

// --- The `script` tool -------------------------------------------------

/// The steps of a `script` call, or why it is not one.
fn steps(arguments: &Map<String, Value>) -> Result<Vec<Step>, String> {
    let root = arguments.get("root").and_then(Value::as_str);
    let steps = arguments
        .get("steps")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
        .map(|(index, entry)| {
            let object = entry.as_object().cloned().unwrap_or_default();
            step(object, index + 1, root).map_err(|message| format!("steps[{index}]: {message}"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    if steps.is_empty() {
        return Err("steps must hold at least one step".to_owned());
    }
    let mut steps = steps;
    for (index, step) in steps.iter_mut().enumerate() {
        let (Some(other), Some(root)) = (step.arguments.get("root"), root) else {
            continue;
        };
        if !other.as_str().is_some_and(|other| same_file(other, root)) {
            return Err(format!("steps[{index}]: every step uses the script's root"));
        }
        step.arguments.insert("root".to_owned(), json!(root));
    }
    Ok(steps)
}

/// Whether two paths, however they are written, name one file.
pub(crate) fn same_file(one: &str, other: &str) -> bool {
    one == other
        || matches!(
            (std::fs::canonicalize(one), std::fs::canonicalize(other)),
            (Ok(one), Ok(other)) if one == other
        )
}

pub(crate) fn script_tool(
    id: &Value,
    arguments: &Map<String, Value>,
    control: &Arc<RequestControl>,
    shutting_down: &AtomicBool,
) -> Value {
    let steps = match crate::validate_arguments("script", arguments).and_then(|()| steps(arguments))
    {
        Ok(steps) => steps,
        Err(message) => return rpc_error(id.clone(), INVALID_PARAMS, message),
    };
    if !steps.iter().any(Step::edits) {
        let commit = arguments.get("commit") == Some(&json!(true));
        return read(&steps, commit, control, shutting_down)
            .map_or(Value::Null, crate::tool_success);
    }
    match run(&steps, arguments, control, shutting_down) {
        Ok(Some(value)) => crate::tool_success(value),
        Ok(None) => Value::Null,
        Err(message) => tool_error(message),
    }
}

/// Whether the request was cancelled or the server is ending.
fn stopped(control: &RequestControl, shutting_down: &AtomicBool) -> bool {
    if shutting_down.load(Ordering::Relaxed) {
        crate::cancel_control(control);
    }
    crate::is_cancelled(control)
}

/// Run a script that edits, as a `rue-tool script` process: its result, or
/// None when the request was cancelled.
fn run(
    steps: &[Step],
    arguments: &Map<String, Value>,
    control: &Arc<RequestControl>,
    shutting_down: &AtomicBool,
) -> Result<Option<Value>, String> {
    let failed = |error: std::io::Error| format!("running the script: {error}");
    let limit = std::env::var("RUE_SCRIPT_TIMEOUT")
        .ok()
        .and_then(|seconds| seconds.parse().ok())
        .unwrap_or(TIMEOUT_SECONDS);
    // The steps and the script's private copy: for this user only, and gone
    // when this returns or a signal ends the server.
    let directory = private_directory("rue-script-").map_err(failed)?;
    let (script, errors) = (
        directory.path().join("steps.jsonl"),
        directory.path().join("stderr"),
    );
    let plans = directory.path().join("plans");
    let mut lines = String::new();
    for step in steps {
        let mut line = step.arguments.clone();
        line.insert("tool".to_owned(), json!(step.tool));
        lines.push_str(&Value::Object(line).to_string());
        lines.push('\n');
    }
    std::fs::write(&script, lines).map_err(failed)?;
    let program = std::env::current_exe().map_err(failed)?;
    let mut command = Command::new(&program);
    let root = arguments.get("root").and_then(Value::as_str);
    command
        .arg("script")
        .arg(&script)
        .arg(format!("--root={}", root.unwrap_or_default()))
        .arg("--results")
        .env("TMPDIR", directory.path())
        .env(crate::plans::DIRECTORY, &plans)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(std::fs::File::create(&errors).map_err(failed)?);
    if arguments.get("commit") == Some(&json!(true)) {
        command.args(["--commit", "--confirm"]);
    }
    // A signal meant for the server does not reach the script: the server
    // passes it on.
    crate::configure_process_group(&mut command);
    let mut child = command.spawn().map_err(|error| {
        if program.exists() {
            failed(error)
        } else {
            format!(
                "a script that edits runs {} again, and that file is gone; restart the server. Single calls and scripts that only read still work",
                program.display()
            )
        }
    })?;
    let running = crate::commit::end_on_signal(child.id(), directory.path());
    let mut answer = child.stdin.take();
    let (sender, receiver) = mpsc::channel();
    let output = child.stdout.take().expect("piped script stdout missing");
    std::thread::spawn(move || {
        let reader = BufReader::new(output.take(crate::MAX_PRODUCER_STREAM_BYTES as u64));
        for line in reader.lines().map_while(Result::ok) {
            if sender.send(line).is_err() {
                return;
            }
        }
    });
    let mut last = String::new();
    let mut deadline = Instant::now() + Duration::from_secs(limit);
    let mut state = Run::Steps;
    // Held while the files are written: a signal waits for the result.
    let mut writing = None;
    loop {
        if state == Run::Steps && stopped(control, shutting_down) {
            state = Run::Cancelled;
        } else if state == Run::Steps && Instant::now() >= deadline {
            state = Run::TimedOut;
        } else if state != Run::Steps && Instant::now() >= deadline {
            crate::terminate_child(&mut child);
            break;
        }
        if answer.is_some() && matches!(state, Run::Cancelled | Run::TimedOut) {
            // It stops at once, or finds that it may not write.
            answer = None;
            crate::commit::interrupt(child.id());
            deadline = Instant::now() + END_GRACE;
        }
        match receiver.recv_timeout(Duration::from_millis(20)) {
            // From here on the request is answered, not cancelled.
            Ok(line) if line == READY => {
                if state == Run::Steps && claim_response_for_dispatch(control) {
                    writing = Some(crate::commit::defer_signals());
                    state = Run::Writing;
                    deadline = Instant::now() + WRITE_GRACE;
                    if let Some(answer) = &mut answer {
                        let _ = writeln!(answer, "{GO}");
                    }
                }
            }
            Ok(line) => last = line,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    let _ = child.wait();
    drop(running);
    drop(writing);
    crate::plans::adopt(&plans);
    match state {
        Run::Cancelled => return Ok(None),
        Run::TimedOut => {
            return Err(format!(
                "the script ran for {limit} seconds and was stopped; nothing was written. Split it, or set RUE_SCRIPT_TIMEOUT (seconds) for the server"
            ));
        }
        Run::Steps | Run::Writing => {}
    }
    serde_json::from_str(&last).map(Some).map_err(|_| {
        if state == Run::Writing {
            return "the script ended while it was writing the files; some may be changed: check them"
                .to_owned();
        }
        let reason = std::fs::read_to_string(&errors).unwrap_or_default();
        let reason = reason.lines().next().unwrap_or("it ended early");
        let reason = reason.chars().take(200).collect::<String>();
        format!("the script gave no result: {reason}")
    })
}

/// How far a script process has come.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Run {
    Steps,
    Writing,
    Cancelled,
    TimedOut,
}

/// A temporary directory that only this user can open.
pub(crate) fn private_directory(prefix: &str) -> std::io::Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix(prefix);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    builder.tempdir()
}

/// In the script process, before it writes: whether the server still wants
/// the result.
pub(crate) fn confirmed() -> bool {
    let mut out = std::io::stdout().lock();
    if writeln!(out, "{READY}").and_then(|()| out.flush()).is_err() {
        return false;
    }
    drop(out);
    let mut line = String::new();
    let _ = std::io::stdin().lock().read_line(&mut line);
    line.trim_end() == GO
}
