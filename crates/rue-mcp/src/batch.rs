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

/// What a step's result is cut to at least, so that a refusal's reason
/// survives long results beside it.
const LEAST_BYTES: usize = 160;

/// Left out of a cut result: places named, and the length of each.
const SHOWN_OMITTED: usize = 3;
const OMITTED_BYTES: usize = 60;

/// Room for a cut step's `truncated` field.
const MARKER_BYTES: usize = 240;

/// The line a script process prints before it writes, and the answer that
/// lets it.
const READY: &str = "{\"ready\":true}";
const GO: &str = "go";

/// Run a script that only reads. None once the request is cancelled.
pub(crate) fn read(
    steps: &[Step],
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
        if reports.len() < SHOWN_STEPS {
            reports.push(report(position, step, ok, outcome));
        }
    }
    let mut result = json!({"ok": failed.is_empty(), "steps": reports});
    if !failed.is_empty() {
        let shown = failed.iter().take(SHOWN_STEPS).collect::<Vec<_>>();
        result["failed"] = json!({"count": failed.len(), "steps": shown});
    }
    if steps.len() > SHOWN_STEPS {
        result["moreSteps"] = json!(steps.len() - SHOWN_STEPS);
    }
    result["time"] = json!({"ms": started.elapsed().as_millis()});
    fit_steps(&mut result);
    Some(result)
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
/// [`RESULT_BYTES`]. A cut step says what is missing under `truncated`.
pub(crate) fn fit_steps(result: &mut Value) {
    let total = size(result);
    if total <= RESULT_BYTES {
        return;
    }
    let note = "some results are cut (truncated): run those steps alone, or narrow them";
    result["more"] = json!(note);
    let total = size(result);
    let Some(steps) = result["steps"].as_array_mut() else {
        return;
    };
    let sizes = steps
        .iter()
        .map(|step| size(&step["result"]))
        .collect::<Vec<_>>();
    let around = total - sizes.iter().sum::<usize>();
    let share = shares(&sizes, RESULT_BYTES.saturating_sub(around));
    for (step, bytes) in steps.iter_mut().zip(sizes) {
        if bytes <= share {
            continue;
        }
        let mut omitted = Vec::new();
        let budget = share.saturating_sub(MARKER_BYTES).max(LEAST_BYTES);
        step["result"] = fit(&step["result"], budget, "", &mut omitted);
        let shown = omitted
            .iter()
            .take(SHOWN_OMITTED)
            .map(|place| clipped(place))
            .collect::<Vec<_>>();
        let mut truncated = json!({"bytes": bytes, "omitted": shown});
        if omitted.len() > SHOWN_OMITTED {
            truncated["moreOmitted"] = json!(omitted.len() - SHOWN_OMITTED);
        }
        step["truncated"] = truncated;
    }
}

/// The end of a long place, which says what is missing.
fn clipped(text: &str) -> String {
    let count = text.chars().count();
    if count <= OMITTED_BYTES {
        return text.to_owned();
    }
    let end = text.chars().skip(count - OMITTED_BYTES).collect::<String>();
    format!("…{end}")
}

/// `value` in at most `budget` bytes of JSON: an object keeps every short
/// field, a list its first items and a text its first lines. What is left
/// out is named in `omitted`.
fn fit(value: &Value, budget: usize, at: &str, omitted: &mut Vec<String>) -> Value {
    if size(value) <= budget {
        return value.clone();
    }
    let place = |key: &str| {
        if at.is_empty() {
            key.to_owned()
        } else {
            format!("{at}.{key}")
        }
    };
    let here = if at.is_empty() { "the result" } else { at };
    match value {
        Value::Object(object) => {
            let frame = |key: &str| size(&json!(key)) + 2;
            let sizes = object
                .iter()
                .map(|(key, field)| frame(key) + size(field))
                .collect::<Vec<_>>();
            let share = shares(&sizes, budget.saturating_sub(2));
            let mut out = Map::new();
            let mut dropped = 0;
            for ((key, field), bytes) in object.iter().zip(sizes) {
                if bytes <= share {
                    out.insert(key.clone(), field.clone());
                } else if share < frame(key) + 24 || !holds_parts(field) {
                    dropped += 1;
                } else {
                    let cut = fit(field, share - frame(key), &place(key), omitted);
                    out.insert(key.clone(), cut);
                }
            }
            if dropped > 0 {
                omitted.push(format!("{here}: {dropped} of {} fields", object.len()));
            }
            Value::Object(out)
        }
        Value::Array(items) => {
            let mut out = Vec::new();
            let mut left = budget.saturating_sub(2);
            for (index, item) in items.iter().enumerate() {
                let bytes = size(item) + 1;
                if bytes <= left {
                    left -= bytes;
                    out.push(item.clone());
                    continue;
                }
                let mut missing = items.len() - index;
                // Part of the first item, or of one that fills the list.
                if holds_parts(item) && left >= LEAST_BYTES {
                    out.push(fit(item, left - 1, &format!("{at}[{index}]"), omitted));
                    missing -= 1;
                }
                if missing > 0 {
                    omitted.push(format!("{here}: {missing} of {} items", items.len()));
                }
                break;
            }
            Value::Array(out)
        }
        Value::String(text) => {
            let mut left = budget.saturating_sub(2);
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
            omitted.push(format!(
                "{here}: {} of {} bytes",
                text.len() - end,
                text.len()
            ));
            json!(&text[..end])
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
    if let Some(index) = steps.iter().position(|step| {
        step.arguments
            .get("root")
            .is_some_and(|other| other.as_str() != root)
    }) {
        return Err(format!("steps[{index}]: every step uses the script's root"));
    }
    Ok(steps)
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
        return read(&steps, control, shutting_down).map_or(Value::Null, crate::tool_success);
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
    let directory = tempfile::tempdir().map_err(failed)?;
    let (script, errors) = (
        directory.path().join("steps.jsonl"),
        directory.path().join("stderr"),
    );
    let mut lines = String::new();
    for step in steps {
        let mut line = step.arguments.clone();
        line.insert("tool".to_owned(), json!(step.tool));
        lines.push_str(&Value::Object(line).to_string());
        lines.push('\n');
    }
    std::fs::write(&script, lines).map_err(failed)?;
    let mut command = Command::new(std::env::current_exe().map_err(failed)?);
    let root = arguments.get("root").and_then(Value::as_str);
    command
        .arg("script")
        .arg(&script)
        .arg(format!("--root={}", root.unwrap_or_default()))
        .arg("--results")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(std::fs::File::create(&errors).map_err(failed)?);
    if arguments.get("commit") == Some(&json!(true)) {
        command.args(["--commit", "--confirm"]);
    }
    // A signal meant for the server does not reach the script: the server
    // ends it, or it finds its input closed.
    crate::configure_process_group(&mut command);
    let mut child = command.spawn().map_err(failed)?;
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
    let mut ended = false;
    loop {
        if !ended && stopped(control, shutting_down) {
            // The script removes its copy on this signal, or finishes what
            // it was about to ask.
            ended = true;
            answer = None;
            crate::commit::interrupt(child.id());
        }
        match receiver.recv_timeout(Duration::from_millis(20)) {
            // From here on the request is answered, not cancelled.
            Ok(line) if line == READY => {
                if !ended && claim_response_for_dispatch(control) {
                    if let Some(answer) = &mut answer {
                        let _ = writeln!(answer, "{GO}");
                    }
                } else {
                    answer = None;
                }
            }
            Ok(line) => last = line,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    child.wait().map_err(failed)?;
    if ended {
        return Ok(None);
    }
    serde_json::from_str(&last).map(Some).map_err(|_| {
        let reason = std::fs::read_to_string(&errors).unwrap_or_default();
        let reason = reason.lines().next().unwrap_or("it ended early");
        format!("the script gave no result: {}", clipped(reason))
    })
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
