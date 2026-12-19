#!/usr/bin/env python3
"""Black-box MCP stdio tests against real and controllable Rue producers."""

import fcntl
import itertools
import json
import os
import pathlib
import re
import select
import shutil
import signal
import stat
import subprocess
import tempfile
import threading
import time

VERSION = "2026-07-28"


def request(request_id, method, params=None):
    params = dict(params or {})
    params["_meta"] = {
        "io.modelcontextprotocol/protocolVersion": VERSION,
        "io.modelcontextprotocol/clientCapabilities": {},
    }
    return {"jsonrpc": "2.0", "id": request_id, "method": method, "params": params}


def send(process, message):
    process.stdin.write(json.dumps(message, separators=(",", ":")) + "\n")
    process.stdin.flush()


def receive(process, timeout=10):
    ready, _, _ = select.select([process.stdout], [], [], timeout)
    if not ready:
        raise AssertionError("MCP server did not respond before the timeout")
    line = process.stdout.readline()
    if not line:
        raise AssertionError("MCP server closed stdout before responding")
    return json.loads(line)


def receive_id(process, request_id, timeout=10):
    response = receive(process, timeout)
    if response.get("id") != request_id:
        raise AssertionError("unexpected response while awaiting {!r}: {!r}".format(request_id, response))
    return response


def server(extra_env=None, cwd=None, extra_args=None):
    environment = os.environ.copy()
    environment.update(extra_env or {})
    return subprocess.Popen(
        [environment["RUE_MCP_BINARY"]] + (extra_args or []), stdin=subprocess.PIPE, stdout=subprocess.PIPE,
        stderr=subprocess.PIPE, text=True, env=environment, cwd=cwd,
    )


def close(process):
    process.stdin.close()
    process.wait(timeout=10)
    stderr = process.stderr.read()
    if process.returncode != 0 or stderr:
        raise AssertionError("MCP server failed: status={} stderr={!r}".format(process.returncode, stderr))


def assert_tool_views(response):
    result = response["result"]
    # One compact JSON text block: no second, structured copy.
    assert "structuredContent" not in result and len(result["content"]) == 1, result
    return json.loads(result["content"][0]["text"])


def assert_rpc_error(response, code):
    assert response["error"]["code"] == code, response
    assert "_meta" not in response


def wait_marker(path, timeout=5):
    """Wait for a producer's readiness marker and return its parsed content.

    A marker that is absent, empty, or not yet valid JSON is simply not ready:
    the writers rename a complete file into place, so anything else is a read
    that arrived first rather than a producer that misbehaved.
    """
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            text = path.read_text(encoding="utf-8")
        except FileNotFoundError:
            text = ""
        if text:
            try:
                return json.loads(text)
            except json.JSONDecodeError:
                pass
        time.sleep(0.01)
    raise AssertionError("producer did not write synchronization marker {}".format(path))


def process_is_alive(pid):
    try:
        os.kill(pid, 0)
        return True
    except ProcessLookupError:
        return False


def wait_dead(pid, timeout=5):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if not process_is_alive(pid):
            return
        time.sleep(0.01)
    raise AssertionError("descendant process {} survived cancellation".format(pid))


def wait_absent(path, timeout=5):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if not path.exists():
            return
        time.sleep(0.01)
    raise AssertionError("owned temporary path survived cleanup: {}".format(path))


def tool_call(request_id, name, arguments):
    return request(request_id, "tools/call", {"name": name, "arguments": arguments})


def protocol_and_real_producer_tests():
    std_path = pathlib.Path(os.environ["RUE_STD_PATH"])
    assert std_path.is_dir(), "Buck must provide the canonical standard library directory"
    process = server()
    send(process, request("discover", "server/discover"))
    discover = receive_id(process, "discover")["result"]
    assert discover["supportedVersions"] == [VERSION]
    assert discover["resultType"] == "complete"
    assert discover["ttlMs"] > 0 and discover["cacheScope"] == "public"
    assert discover["_meta"]["io.modelcontextprotocol/serverInfo"]["name"] == "rue-mcp"

    send(process, request("tools", "tools/list"))
    tools = receive_id(process, "tools")["result"]
    assert tools["ttlMs"] > 0 and tools["cacheScope"] == "public"
    compile_entry = next(tool for tool in tools["tools"] if tool["name"] == "compile")
    # Hints equal to MCP's defaults are left out, so read them with those
    # defaults (not read-only, destructive, not idempotent, open-world).
    def hint(entry, name, default):
        return entry["annotations"].get(name, default)
    assert hint(compile_entry, "readOnlyHint", False) is False
    assert hint(compile_entry, "destructiveHint", True) is False
    assert hint(compile_entry, "idempotentHint", False) is True
    for entry in tools["tools"]:
        assert hint(entry, "openWorldHint", True) is False, entry
        if entry["name"] in ("rename", "change-signature", "add-field", "remove-field", "add-variant", "remove-variant", "set-visibility", "move", "move-file", "extract-function", "inline-function", "extract-variable", "inline-variable", "extract-struct", "inline-struct", "split-field", "convert-to-method", "convert-to-function", "change-return-type", "rewrite", "edit", "script"):
            assert hint(entry, "readOnlyHint", False) is False, entry
            assert hint(entry, "destructiveHint", True) is True, entry
            assert hint(entry, "idempotentHint", False) is False, entry
        elif entry["name"] in ("definition", "references", "find", "primer", "help", "outline", "show", "impact"):
            assert hint(entry, "readOnlyHint", False) is True, entry
    # The list is re-sent to the model every turn, so it is kept compact.
    listed = len(json.dumps(tools["tools"], separators=(",", ":")))
    assert listed <= 12110, listed
    # An argument a call must have is never left out of the listed schema.
    for entry in tools["tools"]:
        schema = entry["inputSchema"]
        assert set(schema.get("required", [])) <= set(schema["properties"]), entry

    extended = request("extended", "tools/list", {"cursor": "next", "extension": True})
    extended["params"]["_meta"].update({
        "io.modelcontextprotocol/clientInfo": {
            "name": "protocol-test", "version": "1", "extension": True,
            "icons": [{"src": "data:image/png;base64,AA==", "sizes": ["16x16"], "theme": "light", "extension": True}],
        },
        "progressToken": 4.5,
        "extension": True,
    })
    extended["params"]["_meta"]["io.modelcontextprotocol/clientCapabilities"] = {
        "roots": {}, "sampling": {"tools": {}}, "custom.example/capability": True,
    }
    send(process, extended)
    assert receive_id(process, "extended")["result"]["tools"]
    send(process, request(1.5, "tools/list"))
    assert receive_id(process, 1.5)["result"]["tools"]

    input_response = request("input-responses", "tools/call", {
        "name": "error-metadata",
        "inputResponses": {
            "roots": {"roots": [{"uri": "file:///workspace", "extension": True}]},
            "elicitation": {"action": "accept", "content": {"answer": "yes", "score": 1.5, "choices": ["a", "b"]}},
            "sampling": {"content": {"type": "text", "text": "ok"}, "model": "m", "role": "assistant"},
            "tool-result": {
                "content": {
                    "type": "tool_result", "toolUseId": "call-1", "content": [
                        {
                            "type": "resource_link", "name": "source", "title": "Source",
                            "uri": "file:///workspace/main.rue", "description": "root module",
                            "mimeType": "text/plain", "size": 12.5,
                            "icons": [{"src": "data:image/png;base64,AA==", "theme": "dark"}],
                            "annotations": {"priority": 0.5}, "_meta": {"example/key": True},
                        },
                        {
                            "type": "resource",
                            "resource": {
                                "uri": "file:///workspace/main.rue", "mimeType": "text/plain",
                                "text": "fn main() {}", "_meta": {"example/key": True},
                            },
                        },
                    ],
                },
                "model": "m", "role": "assistant",
            },
        },
    })
    send(process, input_response)
    assert assert_tool_views(receive_id(process, "input-responses"))["errors"]

    bad = request("bad-version", "tools/list")
    bad["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"] = "2025-11-25"
    send(process, bad)
    response = receive_id(process, "bad-version")
    assert_rpc_error(response, -32022)
    assert response["error"]["data"] == {"supported": [VERSION], "requested": "2025-11-25"}
    missing = request("missing-version", "tools/list")
    missing["params"]["_meta"].pop("io.modelcontextprotocol/protocolVersion")
    send(process, missing)
    assert_rpc_error(receive_id(process, "missing-version"), -32602)
    wrong = request("wrong-version-type", "tools/list")
    wrong["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"] = 7
    send(process, wrong)
    assert_rpc_error(receive_id(process, "wrong-version-type"), -32602)

    for malformed in ([], {}, {"jsonrpc": "2.0", "id": 1}):
        send(process, malformed)
        assert_rpc_error(receive(process), -32600)
    process.stdin.write("{not-json}\n")
    process.stdin.flush()
    assert_rpc_error(receive(process), -32700)
    for notification in (
        {"jsonrpc": "2.0", "method": "notifications/unknown", "params": {}},
        {"jsonrpc": "1.0", "method": "notifications/unknown", "params": []},
        {"jsonrpc": "2.0", "method": 7, "params": {}},
    ):
        send(process, notification)
    send(process, request("after-notification", "tools/list"))
    assert receive_id(process, "after-notification")["result"]["tools"]

    invalid_requests = []
    for request_id, field, value in (
        ("cursor-type", "cursor", 3),
        ("request-state-type", "requestState", 3),
        ("input-responses-type", "inputResponses", []),
        ("input-response-value", "inputResponses", {"key": 3}),
        ("input-response-shape", "inputResponses", {"key": {}}),
        ("input-response-nested-shape", "inputResponses", {
            "key": {"content": {"type": "tool_result", "toolUseId": "call-1"}, "model": "m", "role": "assistant"},
        }),
        ("input-response-root-scheme", "inputResponses", {
            "key": {"roots": [{"uri": "https://example.com"}]},
        }),
        ("input-response-root-meta", "inputResponses", {
            "key": {"roots": [{"uri": "file:///workspace", "_meta": 7}]},
        }),
        ("input-response-resource-meta", "inputResponses", {
            "key": {
                "content": {
                    "type": "tool_result", "toolUseId": "call-1", "content": [
                        {"type": "resource", "resource": {"uri": "file:///x", "text": "x", "_meta": 7}},
                    ],
                },
                "model": "m", "role": "assistant",
            },
        }),
        ("input-response-resource-link-icon", "inputResponses", {
            "key": {
                "content": {
                    "type": "tool_result", "toolUseId": "call-1", "content": [
                        {"type": "resource_link", "name": "x", "uri": "file:///x", "icons": [{"src": 7}]},
                    ],
                },
                "model": "m", "role": "assistant",
            },
        }),
    ):
        item = request(request_id, "tools/list" if field == "cursor" else "tools/call")
        item["params"][field] = value
        if item["method"] == "tools/call":
            item["params"]["name"] = "error-metadata"
        invalid_requests.append(item)
    for request_id, meta_key, value in (
        ("client-info-type", "io.modelcontextprotocol/clientInfo", {}),
        ("capability-type", "io.modelcontextprotocol/clientCapabilities", {"sampling": {"tools": True}}),
        ("progress-token-type", "progressToken", True),
        ("client-icon-shape", "io.modelcontextprotocol/clientInfo", {"name": "x", "version": "1", "icons": [{}]}),
    ):
        item = request(request_id, "server/discover")
        item["params"]["_meta"][meta_key] = value
        invalid_requests.append(item)
    for item in invalid_requests:
        send(process, item)
        assert_rpc_error(receive_id(process, item["id"]), -32602)

    invalid_calls = [
        tool_call("unknown-tool", "unknown", {}),
        tool_call("extra", "check", {"root": "main.rue", "extra": True}),
        tool_call("root-type", "check", {"root": 4}),
        tool_call("root-option", "check", {"root": "--help"}),
        tool_call("manifest-option", "check", {"root": "main.rue", "sourceManifest": "--help"}),
        tool_call("output-option", "compile", {"root": "main.rue", "output": "--help"}),
        tool_call("target-option", "check", {"root": "main.rue", "target": "--help"}),
        tool_call("optimization", "check", {"root": "main.rue", "optimization": 4}),
        tool_call("optimization-float", "check", {"root": "main.rue", "optimization": 1.5}),
        tool_call("preview-type", "check", {"root": "main.rue", "preview": "x"}),
        tool_call("preview-duplicate", "check", {"root": "main.rue", "preview": ["x", "x"]}),
        tool_call("preview-option", "check", {"root": "main.rue", "preview": ["--help"]}),
        tool_call("error-pattern", "spec", {"errorCode": "E12"}),
        tool_call("explain-pattern", "explain-error", {"code": "E12"}),
        tool_call("metadata-extra", "error-metadata", {"x": 1}),
    ]
    for item in invalid_calls:
        send(process, item)
        assert_rpc_error(receive_id(process, item["id"]), -32602)

    with tempfile.TemporaryDirectory(prefix="rue-mcp-protocol-") as directory:
        root = pathlib.Path(directory) / "main.rue"
        root.write_text("fn main() -> i32 { missing }\n", encoding="utf-8")
        send(process, tool_call("check", "check", {"root": str(root)}))
        checked = assert_tool_views(receive_id(process, "check"))
        assert checked["success"] is False
        assert checked["diagnosticSchema"] == "docs/process/diagnostics.md"
        assert checked["diagnostics"][0]["code"] == "E0201"
        assert checked["diagnostics"][0]["spans"][0]["file"].endswith("main.rue")

        helper = pathlib.Path(directory) / "helper.rue"
        helper.write_text("pub fn value() -> i32 { 7 }\n", encoding="utf-8")
        root.write_text('const helper = @import("helper.rue");\nfn main() -> i32 { helper.value() }\n', encoding="utf-8")
        manifest = pathlib.Path(directory) / "sources.manifest"
        manifest.write_text("main.rue\n", encoding="utf-8")
        send(process, tool_call("bounded-check", "check", {"root": str(root), "sourceManifest": str(manifest)}))
        bounded = assert_tool_views(receive_id(process, "bounded-check"))
        assert bounded["success"] is False and bounded["diagnostics"]

        root.write_text(
            'const std = @import("std");\n'
            'fn main() -> i32 { if std.ascii.is_digit(48) { 0 } else { 1 } }\n',
            encoding="utf-8",
        )
        executable = pathlib.Path(directory) / "program"
        send(process, tool_call("compile", "compile", {"root": str(root), "output": str(executable)}))
        compiled = assert_tool_views(receive_id(process, "compile"))
        assert compiled["success"] is True and compiled["diagnostics"] == []
        assert compiled["output"] == str(executable) and executable.is_file()
        assert executable.stat().st_mode & stat.S_IXUSR

        send(process, tool_call("no-clobber", "compile", {"root": str(root), "output": str(executable)}))
        no_clobber = receive_id(process, "no-clobber")["result"]
        assert no_clobber["isError"] is True
        assert "refusing to replace" in json.loads(no_clobber["content"][0]["text"])["error"]
        assert not list(pathlib.Path(directory).glob(".rue-mcp-publish-*"))

    send(process, tool_call("spec", "spec", {"errorCode": "E0201"}))
    index = assert_tool_views(receive_id(process, "spec"))
    assert index["schema_version"] == 1
    assert index["errors"][0]["code"] == "E0201"
    assert all(item["error_code"] == "E0201" for item in index["error_spec_relationships"])

    # Without a filter the answer is a short index, not the complete one.
    send(process, tool_call("spec-index", "spec", {}))
    short = assert_tool_views(receive_id(process, "spec-index"))
    assert short["sections"] and short["errors"] and "usage" in short
    assert len(json.dumps(short)) < 64 * 1024
    send(process, tool_call("spec-section", "spec", {"section": "4.2"}))
    section = assert_tool_views(receive_id(process, "spec-section"))
    assert section["spec_rules"]
    assert all(rule["id"].startswith("4.2:") for rule in section["spec_rules"])
    # The errors and relationships are narrowed to the section's rules too.
    assert all(item["spec_id"].startswith("4.2:") for item in section["error_spec_relationships"])
    related = {item["error_code"] for item in section["error_spec_relationships"]}
    assert related and {error["code"] for error in section["errors"]} == related, section["errors"]
    assert len(section["errors"]) < len(short["errors"].split())
    # A chapter selects its sections' rules; an error code alone selects the
    # rules related to it, not the whole index.
    send(process, tool_call("spec-chapter", "spec", {"section": "4"}))
    chapter = assert_tool_views(receive_id(process, "spec-chapter"))
    assert chapter["spec_rules"] and all(rule["id"].startswith("4.") for rule in chapter["spec_rules"])
    send(process, tool_call("spec-code-rules", "spec", {"errorCode": "E0201"}))
    code_rules = assert_tool_views(receive_id(process, "spec-code-rules"))
    related = {item["spec_id"] for item in code_rules["error_spec_relationships"]}
    assert {rule["id"] for rule in code_rules["spec_rules"]} <= related
    # An error code and a section intersect: the code's rules in that section.
    chapters = {rule.split(".")[0] for rule in related}
    chapter = sorted(chapters)[0]
    send(process, tool_call("spec-code-section", "spec", {"errorCode": "E0201", "section": chapter}))
    both = assert_tool_views(receive_id(process, "spec-code-section"))
    ids = {rule["id"] for rule in both["spec_rules"]}
    assert ids and ids <= related and all(rule.startswith(chapter + ".") for rule in ids), both
    elsewhere = next(str(n) for n in range(1, 30) if str(n) not in chapters)
    send(process, tool_call("spec-code-elsewhere", "spec", {"errorCode": "E0201", "section": elsewhere}))
    none = assert_tool_views(receive_id(process, "spec-code-elsewhere"))
    assert not none["spec_rules"] and not none["errors"] and "drop one" in none["note"], none
    # An unknown code says so instead of answering with an empty page.
    send(process, tool_call("spec-unknown-code", "spec", {"errorCode": "E9999"}))
    unknown = receive_id(process, "spec-unknown-code")["result"]
    assert unknown["isError"] is True and "no error code E9999" in unknown["content"][0]["text"], unknown
    # Errors are findable by title words.
    send(process, tool_call("spec-query", "spec", {"query": "Unexpected CHARACTER"}))
    found = assert_tool_views(receive_id(process, "spec-query"))
    assert [error["code"] for error in found["errors"]] == ["E0001"], found
    # A query matching an error selects its related rules, as errorCode
    # does, and a section then narrows them.
    send(process, tool_call("spec-query-code", "spec", {"query": "E0201"}))
    by_query = assert_tool_views(receive_id(process, "spec-query-code"))
    assert {rule["id"] for rule in by_query["spec_rules"]} == {rule["id"] for rule in code_rules["spec_rules"]}, by_query
    send(process, tool_call("spec-query-section", "spec", {"query": "E0201", "section": chapter}))
    narrowed = assert_tool_views(receive_id(process, "spec-query-section"))
    assert {rule["id"] for rule in narrowed["spec_rules"]} == ids, narrowed
    send(process, tool_call("spec-query-blank", "spec", {"query": "   "}))
    assert_rpc_error(receive_id(process, "spec-query-blank"), -32602)
    send(process, tool_call("spec-offset-past", "spec", {"errorCode": "E0201", "offset": 10000}))
    past = assert_tool_views(receive_id(process, "spec-offset-past"))
    assert "past the end" in past["note"], past
    # An offset alone pages the full index rather than being ignored.
    send(process, tool_call("spec-offset", "spec", {"offset": 1}))
    paged = assert_tool_views(receive_id(process, "spec-offset"))
    assert paged["errors"][0]["code"] == "E0002" and "sections" not in paged, paged
    # Every answer is one bounded page with a continuation.
    send(process, tool_call("spec-full", "spec", {"full": True}))
    first = receive_id(process, "spec-full")
    page = assert_tool_views(first)
    assert len(first["result"]["content"][0]["text"]) <= 8 * 1024 and page["next"]["offset"] > 0
    send(process, tool_call("spec-next", "spec", {"full": True, "offset": page["next"]["offset"]}))
    second = assert_tool_views(receive_id(process, "spec-next"))
    assert second["errors"] != page["errors"] or second["spec_rules"] != page["spec_rules"]

    process.stdin.write(" " * (1024 * 1024 + 1) + "\n")
    process.stdin.flush()
    assert_rpc_error(receive(process), -32600)
    send(process, request("after-limit", "tools/list"))
    assert receive_id(process, "after-limit")["result"]["tools"]
    close(process)


# Every stub producer signals readiness through the same MCP_STARTED marker.
# Writing that file in place would leave it observable as an empty stub between
# its creation and its content, so the state is staged beside the marker and
# renamed onto it: a reader sees the marker absent or complete, never partial.
MARKER_WRITER = """
def write_marker(state):
    marker = pathlib.Path(os.environ['MCP_STARTED'])
    staging = marker.with_name(marker.name + '.staging')
    staging.write_text(json.dumps(state), encoding='utf-8')
    os.replace(staging, marker)
"""

# Stays alive until cancelled, leaving a descendant and a half-built output
# tree behind for the server to reclaim.
OWNED_PRODUCER = "#!/usr/bin/env python3\nimport json, os, pathlib, subprocess, sys, time\n" + MARKER_WRITER + """
output = pathlib.Path(sys.argv[sys.argv.index('-o') + 1])
output.with_suffix('.pending').write_text('pending', encoding='utf-8')
child = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(30)'])
write_marker({'producer': os.getpid(), 'descendant': child.pid, 'output': str(output)})
time.sleep(30)
"""

# Exits as soon as it has published its output, while its descendant retains
# the inherited output handles.
INHERITED_PRODUCER = "#!/usr/bin/env python3\nimport json, os, pathlib, subprocess, sys\n" + MARKER_WRITER + """
output = pathlib.Path(sys.argv[sys.argv.index('-o') + 1])
output.write_bytes(b'executable')
output.chmod(0o700)
child = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(30)'])
write_marker({'descendant': child.pid})
"""


def write_producer(path, source):
    path.write_text(source, encoding="utf-8")
    path.chmod(path.stat().st_mode | stat.S_IXUSR)


def id_reuse_tests():
    """An id is free once its response can be read, whatever the response is."""
    with tempfile.TemporaryDirectory(prefix="rue-mcp-ids-") as directory:
        root = pathlib.Path(directory) / "main.rue"
        root.write_text("fn main() -> i32 { 0 }\n")
        root = str(root)
        calls = [
            (tool_call("same", "add-variant", {"root": root, "type": "E", "variant": "C", "value": "0"}), lambda r: r["error"]["code"] == -32602),
            (tool_call("same", "show", {"root": root, "handles": ["main"]}), lambda r: "declarations" in r["result"]["content"][0]["text"]),
            (tool_call("same", "show", {"root": root, "handles": ["nothing"]}), lambda r: "not-found" in r["result"]["content"][0]["text"]),
            (tool_call("same", "check", {"root": root, "unknown": 1}), lambda r: r["error"]["code"] == -32602),
            (tool_call("same", "nothing", {}), lambda r: r["error"]["code"] == -32602),
            (request("same", "tools/nothing"), lambda r: r["error"]["code"] == -32601),
            (request("same", "server/discover"), lambda r: r["result"]["supportedVersions"]),
            ({"jsonrpc": "2.0", "id": "same", "method": "tools/list", "params": {}}, lambda r: r["error"]["code"] == -32602),
        ]
        lines = [((json.dumps(message) + "\n").encode(), answered) for message, answered in calls]
        failures = []

        # The answer is read and the next request sent at once, by several
        # clients so that the servers' threads are often interrupted.
        def client():
            process = server()
            try:
                read, write = process.stdout.buffer, process.stdin.fileno()
                for number in range(REUSED_ID_ROUNDS):
                    line, answered = lines[number % len(lines)]
                    os.write(write, line)
                    response = json.loads(read.readline())
                    try:
                        right = response["id"] == "same" and answered(response)
                    except KeyError:
                        right = False
                    if not right:
                        failures.append((number, response))
                        return
            except Exception as error:
                failures.append(repr(error))
            finally:
                close(process)

        clients = [threading.Thread(target=client) for _ in range(REUSED_ID_CLIENTS)]
        for thread in clients:
            thread.start()
        for thread in clients:
            thread.join()
        assert not failures, failures[:3]


# A server that frees an id after it writes the response fails some of these
# runs; the unit test of `dispatch` fails each time.
REUSED_ID_ROUNDS = 1500
REUSED_ID_CLIENTS = 8


def cancellation_and_cleanup_tests():
    if os.name != "posix":
        return
    with tempfile.TemporaryDirectory(prefix="rue-mcp-cancel-") as directory:
        directory = pathlib.Path(directory)
        producer = directory / "slow-rue"
        write_producer(producer, OWNED_PRODUCER)

        marker = directory / "limits.json"
        process = server({"RUE_BINARY": str(producer), "MCP_STARTED": str(marker)})
        for number in range(8):
            send(process, tool_call("busy-{}".format(number), "check", {"root": "unused.rue"}))
        send(process, tool_call("too-busy", "check", {"root": "unused.rue"}))
        assert_rpc_error(receive_id(process, "too-busy"), -32000)
        for number in range(8):
            send(process, {"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": "busy-{}".format(number)}})
        close(process)

        marker = directory / "immediate.json"
        process = server({"RUE_BINARY": str(producer), "MCP_STARTED": str(marker)})
        send(process, tool_call("cancel-immediate", "check", {"root": "unused.rue"}))
        send(process, tool_call("cancel-immediate", "check", {"root": "unused.rue"}))
        assert_rpc_error(receive_id(process, "cancel-immediate"), -32600)
        send(process, {"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": "cancel-immediate"}})
        send(process, request("after-immediate", "tools/list"))
        assert receive_id(process, "after-immediate")["result"]["tools"]
        close(process)

        marker = directory / "cancel.json"
        process = server({"RUE_BINARY": str(producer), "MCP_STARTED": str(marker)})
        send(process, tool_call("cancel-spawned", "check", {"root": "unused.rue"}))
        state = wait_marker(marker)
        send(process, {"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": {"bad": True}}})
        send(process, request("after-malformed-cancel", "tools/list"))
        assert receive_id(process, "after-malformed-cancel")["result"]["tools"]
        assert process_is_alive(state["producer"])
        send(process, {"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": "cancel-spawned"}})
        send(process, request("after-cancel", "tools/list"))
        assert receive_id(process, "after-cancel")["result"]["tools"]
        wait_dead(state["descendant"])
        wait_absent(pathlib.Path(state["output"]).parent)
        close(process)

        # A signal takes the build's directory and the compiler with it.
        temporary = directory / "temporary"
        temporary.mkdir()
        for number, delay in enumerate([None, 0.0, 0.01, 0.03, 0.06, 0.1]):
            marker = directory / "signal-{}.json".format(number)
            process = server({"RUE_BINARY": str(producer), "MCP_STARTED": str(marker), "TMPDIR": str(temporary)})
            send(process, request("ready", "tools/list"))
            receive_id(process, "ready")
            send(process, tool_call("signalled", "check", {"root": "unused.rue"}))
            state = wait_marker(marker) if delay is None else time.sleep(delay)
            process.send_signal(signal.SIGTERM)
            assert process.wait(timeout=10) == -signal.SIGTERM
            assert list(temporary.iterdir()) == [], delay
            if state:
                wait_dead(state["producer"])
                wait_dead(state["descendant"])

        # A producer that exits while its descendant retains inherited output
        # handles must still complete promptly; the owned group is terminated
        # before the leader is reaped and its PID can be reused.
        inherited = directory / "inherited-rue"
        marker = directory / "inherited.json"
        write_producer(inherited, INHERITED_PRODUCER)
        process = server({"RUE_BINARY": str(inherited), "MCP_STARTED": str(marker)})
        send(process, tool_call("inherited-pipe", "check", {"root": "unused.rue"}))
        result = assert_tool_views(receive_id(process, "inherited-pipe", timeout=5))
        assert result["success"] is True
        wait_dead(wait_marker(marker)["descendant"])
        close(process)

        marker = directory / "eof.json"
        process = server({"RUE_BINARY": str(producer), "MCP_STARTED": str(marker)})
        send(process, tool_call("eof-spawned", "check", {"root": "unused.rue"}))
        state = wait_marker(marker)
        started = time.monotonic()
        close(process)
        assert time.monotonic() - started < 5
        wait_dead(state["descendant"])
        wait_absent(pathlib.Path(state["output"]).parent)


def output_limit_test():
    with tempfile.TemporaryDirectory(prefix="rue-mcp-output-limit-") as directory:
        producer = pathlib.Path(directory) / "noisy-rue"
        producer.write_text("#!/usr/bin/env python3\nimport os\nos.write(1, b'x' * (8 * 1024 * 1024 + 1))\n", encoding="utf-8")
        producer.chmod(producer.stat().st_mode | stat.S_IXUSR)
        process = server({"RUE_BINARY": str(producer)})
        send(process, tool_call("noisy", "check", {"root": "unused.rue"}))
        result = receive_id(process, "noisy", timeout=20)["result"]
        assert result["isError"] is True
        assert "stream limit" in json.loads(result["content"][0]["text"])["error"]
        close(process)

        empty = pathlib.Path(directory) / "empty-rue"
        empty.write_text("#!/usr/bin/env python3\n", encoding="utf-8")
        empty.chmod(empty.stat().st_mode | stat.S_IXUSR)
        process = server({"RUE_BINARY": str(empty)})
        destination = pathlib.Path(directory) / "must-not-exist"
        send(process, tool_call("missing-artifact", "compile", {"root": "main.rue", "output": str(destination)}))
        result = receive_id(process, "missing-artifact")["result"]
        assert result["isError"] is True
        assert "without creating" in json.loads(result["content"][0]["text"])["error"]
        assert not destination.exists()
        close(process)

MAIN_RUE = """const util = @import("util.rue");

struct Counter {
    n: i32,

    // Reads the count.
    fn get(borrow self) -> i32 { self.n }

    fn bump(borrow self, by: i32) -> i32 {
        self.n + by
    }
}

fn helper() -> i32 { 1 }

fn caller() -> i32 { helper() + util.helper() }

fn main() -> i32 {
    let c = Counter { n: 1 };
    caller() + c.bump(2) + c.get() - 5
}
"""
UTIL_RUE = "pub fn helper() -> i32 { 2 }\n"


HANDLE_CALLS = itertools.count()


def handle_call(process, name, arguments):
    # A fresh id per call: the server writes a response before it releases the
    # request's id, so reusing the id at once can race into "duplicate
    # in-flight request id" on a slow machine.
    request_id = "{}-{}".format(name, next(HANDLE_CALLS))
    send(process, tool_call(request_id, name, arguments))
    response = receive_id(process, request_id, timeout=60)
    if "result" not in response:
        raise AssertionError("{} returned no result: {!r}".format(name, response))
    # The one text block is the result; its key order puts the receipt first.
    structured = assert_tool_views(response)
    return structured, list(structured)


def handle_tools_tests():
    with tempfile.TemporaryDirectory() as directory:
        main = pathlib.Path(directory) / "main.rue"
        util = pathlib.Path(directory) / "util.rue"
        main.write_text(MAIN_RUE, encoding="utf-8")
        util.write_text(UTIL_RUE, encoding="utf-8")
        root = str(main)
        process = server()

        # outline: handles are the shortest unambiguous names.
        outline, _ = handle_call(process, "outline", {"root": root})
        assert outline["columns"] == ["handle", "kind", "signature"]
        rows = {row[0]: row for modules in outline["modules"].values() for row in modules}
        assert rows["Counter"][1] == "struct" and rows["Counter"][2] == "struct Counter"
        assert rows["Counter.n"][1] == "field"
        assert rows["Counter.bump"][2] == "fn bump(borrow self, by: i32) -> i32"
        assert "main.rue::helper" in rows and "util.rue::helper" in rows and "helper" not in rows
        assert "caller" in rows and "main" in rows
        assert not any("//" in row[2] for row in rows.values())
        assert len(outline["modules"]) == 2
        only_util, _ = handle_call(process, "outline", {"root": root, "module": "util.rue", "references": True})
        assert list(only_util["modules"]) == [str(util)] or len(only_util["modules"]) == 1
        assert only_util["columns"][-1] == "uses" and only_util["count"] == 1
        with_uses, _ = handle_call(process, "outline", {"root": root, "references": True})
        uses = {row[0]: row[3] for modules in with_uses["modules"].values() for row in modules}
        assert uses["Counter.bump"] == 1 and uses["main.rue::helper"] == 1

        # Every handle round-trips into show.
        shown, _ = handle_call(process, "show", {"root": root, "handles": sorted(rows)})
        assert sorted(entry["handle"] for entry in shown["declarations"]) == sorted(rows)

        # ... and into rename.
        renamed, _ = handle_call(process, "rename", {"root": root, "name": "Counter.get", "newName": "read"})
        assert renamed["committed"] is False and renamed["newDiagnostics"] == [], renamed
        renamed, _ = handle_call(process, "rename", {"root": root, "name": "util.rue::helper", "newName": "two"})
        assert renamed["committed"] is False and renamed["newDiagnostics"] == [], renamed
        ambiguous, _ = handle_call(process, "references", {"root": root, "name": "helper"})
        assert ambiguous["refused"] == "ambiguous"

        # show: exact source keeps the comment; dense drops it and the layout.
        source, _ = handle_call(process, "show", {"root": root, "handles": ["Counter.get", "main"]})
        get, main_entry = source["declarations"]
        assert get["source"] == "// Reads the count.\n    fn get(borrow self) -> i32 { self.n }"
        assert get["uses"] == 1 and main_entry["calls"] == ["Counter.bump", "Counter.get", "caller"]
        dense, _ = handle_call(process, "show", {"root": root, "handles": ["Counter.get"], "form": "dense"})
        assert dense["declarations"][0]["dense"] == "fn get(borrow self)->i32{\nself.n}"
        missing, _ = handle_call(process, "show", {"root": root, "handles": ["nothing"]})
        assert missing["refused"] == "not-found"

        # edit: replace-body is a dry run that reports a body change first.
        body = {"op": "replace-body", "handle": "Counter.bump", "body": "{ self.n - by }"}
        edited, keys = handle_call(process, "edit", {"root": root, "ops": [body], "diff": True})
        assert keys[:2] == ["behaviour", "changes"], keys
        assert edited["behaviour"] == "may-change"
        assert edited["changes"] == [{"handle": "Counter.bump", "change": "body"}]
        assert edited["committed"] is False and edited["newDiagnostics"] == []
        assert "self.n - by" in edited["diff"]
        assert main.read_text(encoding="utf-8") == MAIN_RUE, "a dry run writes nothing"

        # A replacement that changes only a comment changes no behaviour.
        comment = {"op": "replace", "handle": "Counter.get", "source": "// The count.\nfn get(borrow self) -> i32 { self.n }"}
        edited, _ = handle_call(process, "edit", {"root": root, "ops": [comment]})
        assert edited["behaviour"] == "unchanged"
        assert edited["changes"] == [{"handle": "Counter.get", "change": "layout-only"}]
        signature = {"op": "replace", "handle": "Counter.get", "source": "fn get(borrow self) -> i64 { 0 }"}
        edited, _ = handle_call(process, "edit", {"root": root, "ops": [signature]})
        assert edited["changes"] == [{"handle": "Counter.get", "change": "signature"}]
        assert edited["newDiagnostics"], "a changed return type must surface the diagnostics it causes"

        # A different name is a rename, not a replace.
        renamed_source = {"op": "replace", "handle": "caller", "source": "fn caller2() -> i32 { 0 }"}
        refused, _ = handle_call(process, "edit", {"root": root, "ops": [renamed_source]})
        assert refused["refused"] == "use-rename" and "rename" in refused["message"]
        wrong_kind = {"op": "replace", "handle": "caller", "source": "struct caller { x: i32 }"}
        refused, _ = handle_call(process, "edit", {"root": root, "ops": [wrong_kind]})
        assert refused["refused"] == "bad-rewrite"
        garbage = {"op": "replace", "handle": "caller", "source": "fn caller( {"}
        refused, _ = handle_call(process, "edit", {"root": root, "ops": [garbage]})
        assert refused["refused"] == "bad-rewrite"

        # Overlapping ops are refused.
        refused, _ = handle_call(process, "edit", {"root": root, "ops": [body, comment | {"handle": "Counter.bump", "source": "fn bump(borrow self, by: i32) -> i32 { 0 }"}]})
        assert refused["refused"] == "overlap"

        # insert after a method lands inside the struct and compiles; commit writes.
        method = "fn reset(borrow self) -> i32 {\n    0\n}"
        insert = {"op": "insert", "after": "Counter.bump", "source": method}
        edited, _ = handle_call(process, "edit", {"root": root, "ops": [insert]})
        assert edited["changes"] == [{"handle": "Counter.reset", "change": "added"}]
        assert edited["behaviour"] == "may-change" and edited["newDiagnostics"] == []
        # Nothing calls reset, and the compiler type-checks it all the same.
        assert edited["checked"] == "full" and "unchecked" not in edited, edited
        # Not so a generic function: loud, and no commit.
        generic = {"op": "insert", "after": "main.rue::helper", "source": "fn any(comptime T: type, x: T) -> T { x }"}
        edited, _ = handle_call(process, "edit", {"root": root, "ops": [generic]})
        assert edited["unchecked"] == ["any"], edited
        assert main.read_text(encoding="utf-8") == MAIN_RUE
        refused, _ = handle_call(process, "edit", {"root": root, "ops": [generic], "commit": True})
        assert refused["refused"] == "unreached" and refused["detail"]["unchecked"] == ["any"]
        assert refused["detail"]["behaviour"] == "may-change"
        assert main.read_text(encoding="utf-8") == MAIN_RUE
        edited, _ = handle_call(process, "edit", {"root": root, "ops": [insert], "commit": True})
        assert edited["committed"] is True
        text = main.read_text(encoding="utf-8")
        assert "        self.n + by\n    }\n\n    fn reset(borrow self) -> i32 {\n        0\n    }\n}" in text, text
        outline, _ = handle_call(process, "outline", {"root": root})
        assert any(row[0] == "Counter.reset" for row in outline["modules"][next(iter(outline["modules"]))]) or "Counter.reset" in json.dumps(outline)

        # insert into a module appends with one blank line.
        extra = {"op": "insert", "module": "util.rue", "source": "pub fn extra() -> i32 { 3 }"}
        edited, _ = handle_call(process, "edit", {"root": root, "ops": [extra], "commit": True})
        assert edited["changes"] == [{"handle": "extra", "change": "added"}] and edited["committed"] is True
        assert util.read_text(encoding="utf-8") == UTIL_RUE + "\npub fn extra() -> i32 { 3 }\n"

        # delete is refused while uses remain outside the deleted text.
        refused, _ = handle_call(process, "edit", {"root": root, "ops": [{"op": "delete", "handle": "main.rue::helper"}]})
        assert refused["refused"] == "still-referenced", refused
        assert refused["detail"]["sites"][0]["in"] == "caller" and refused["detail"]["sites"][0]["uses"] == "main.rue::helper"
        assert ":" in refused["detail"]["sites"][0]["at"]

        # ... and accepted when the referencing code goes in the same transaction.
        before = main.read_text(encoding="utf-8")
        ops = [
            {"op": "delete", "handle": "main.rue::helper"},
            {"op": "delete", "handle": "caller"},
            {"op": "replace-body", "handle": "main", "body": "{\n    let c = Counter { n: 1 };\n    c.bump(2) + c.get() - 2\n}"},
        ]
        edited, keys = handle_call(process, "edit", {"root": root, "ops": ops})
        assert keys[:2] == ["behaviour", "changes"], edited
        assert edited["newDiagnostics"] == [], edited
        assert {(row["handle"], row["change"]) for row in edited["changes"]} == {
            ("main.rue::helper", "removed"), ("caller", "removed"), ("main", "body")}
        assert main.read_text(encoding="utf-8") == before
        edited, _ = handle_call(process, "edit", {"root": root, "ops": ops, "commit": True})
        assert edited["committed"] is True
        text = main.read_text(encoding="utf-8")
        assert "fn helper" not in text and "fn caller" not in text and "\n\n\n" not in text, text
        outline, _ = handle_call(process, "outline", {"root": root})
        names = {row[0] for modules in outline["modules"].values() for row in modules}
        assert "helper" in names and "caller" not in names, names

        refused, _ = handle_call(process, "edit", {"root": root, "ops": []})
        assert refused["refused"] == "bad-arguments"
        close(process)



CAPTURE_SOURCE = """enum E { A, B(i32, i32) }

fn f(n: i32) -> i32 {
    let m = 2;
    let k = 10;
    {
        let j = 100;
        n + m + k + j
    }
}

fn g(e: E, x: i32) -> i32 {
    match e {
        E.A => x,
        E.B(p, q) => p + q + x,
    }
}

fn main() -> i32 {
    let r = f(1) + g(E.B(1, 2), 3);
    let out: i32 = r % 7;
    out
}
"""


def program_call(process, request_id, name, arguments, timeout=60):
    send(process, tool_call(request_id, name, arguments))
    return assert_tool_views(receive_id(process, request_id, timeout=timeout))


def rename_capture_tests(process, directory):
    """A rename whose new name another declaration already binds at a use is refused."""
    main = pathlib.Path(directory) / "capture" / "main.rue"
    main.parent.mkdir()
    main.write_text(CAPTURE_SOURCE, encoding="utf-8")

    def rename(request_id, line, column, new_name):
        return program_call(process, request_id, "rename", {
            "root": str(main), "path": str(main), "line": line, "column": column, "newName": new_name,
        })

    # `k` -> `j`: the inner `j` would capture the renamed `k` in `n + m + k + j`.
    # `m` -> `n` and `n` -> `m`: the parameter and the local swap identities.
    for request_id, line, column, new_name in [
        ("capture-inner", 5, 9, "j"), ("capture-param", 4, 9, "n"), ("capture-local", 3, 6, "m"),
    ]:
        result = rename(request_id, line, column, new_name)
        assert result["refused"] == "capture", result
        assert pathlib.Path(result["detail"]["path"]).resolve() == main.resolve(), result
    # A variant-pattern binding has no declaration site the projection reports.
    result = rename("payload-binding", 15, 22, "x")
    assert result["refused"] == "no-declaration-site", result
    # The same local under a fresh name is accepted, and the dry run writes nothing.
    result = rename("fresh-name", 5, 9, "kk")
    assert "refused" not in result, result
    assert main.read_text(encoding="utf-8") == CAPTURE_SOURCE


def write_program(directory, name, files):
    base = pathlib.Path(directory) / name
    for relative, text in files.items():
        path = base / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")
    return base


def only_path(rows):
    """The single file a grouped result lists, resolved."""
    assert len(rows) == 1, rows
    return pathlib.Path(next(iter(rows))).resolve()


CHOOSE = "if a < b { a } else { b }"
CHOOSE_PATTERN = "if $c { $a } else { $b }"


def foreign_file_tests(process, directory):
    """Tools never match in or write to std or files outside the root's directory."""
    # A symlinked directory satisfies the compiler's lexical import check but
    # resolves outside the root's directory.
    project = write_program(directory, "outside", {
        "lib/util.rue": "pub fn pick(a: i32, b: i32) -> i32 {\n    " + CHOOSE + "\n}\n",
        "app/main.rue": (
            'const util = @import("lib/util.rue");\n\n'
            "fn local(a: i32, b: i32) -> i32 {\n    " + CHOOSE + "\n}\n\n"
            "fn main() -> i32 {\n    util.pick(1, 2) + local(3, 4)\n}\n"
        ),
    })
    (project / "app" / "lib").symlink_to(project / "lib", target_is_directory=True)
    root = str(project / "app" / "main.rue")
    result = program_call(process, "outside-rename", "rename", {"root": root, "name": "pick", "newName": "choose"})
    assert result["refused"] == "outside-project", result
    result = program_call(process, "outside-find", "find", {"root": root, "rules": [{"pattern": CHOOSE_PATTERN}]})
    assert result["count"] == 1 and only_path(result["matches"]) == pathlib.Path(root).resolve(), result

    # With baseline errors no root analyses, so the projection lists no
    # modules; std must still be recognised from its path.
    broken = write_program(directory, "broken", {"main.rue": (
        'const std = @import("std");\n\n'
        "fn least(a: i32, b: i32) -> i32 {\n    " + CHOOSE + "\n}\n\n"
        "fn main() -> i32 {\n    let wrong: bool = 3;\n    least(1, std.cmp.min(i32, 2, 3))\n}\n"
    )})
    root = str(broken / "main.rue")
    result = program_call(process, "broken-find", "find", {"root": root, "rules": [{"pattern": CHOOSE_PATTERN}]})
    assert result["count"] == 1 and only_path(result["matches"]) == pathlib.Path(root).resolve(), result
    # std's own `min` has the same shape, and its methods read `self.len`.
    result = program_call(process, "broken-std", "rewrite", {
        "root": root, "rules": [{"pattern": "self.len", "template": "self.len_renamed"}], "commit": True,
    })
    assert result["refused"] == "no-matches", result

    clean = write_program(directory, "clean", {"main.rue": (
        'const std = @import("std");\n\n'
        "fn main() -> i32 {\n    std.cmp.min(i32, 2, 3)\n}\n"
    )})
    root = str(clean / "main.rue")
    result = program_call(process, "std-rename", "rename", {
        "root": root, "path": root, "line": 4, "column": 13, "newName": "smallest",
    })
    assert result["refused"] == "standard-library", result


BOTH_ROOTS_FAIL = """const std = @import("std");

fn helper() -> u64 {
    let mut xs = std.arraybuf.ArrayBuf(i32).new();
    xs.push(1);
    undefined_name(xs.len())
}

fn main() -> i32 {
    helper();
    0
}

test "t" {
    helper();
}
"""


def std_copy_tests(directory):
    """With both roots failing, a std copy's files are still never matched or written.

    The standard library is a copy at RUE_STD_PATH, once beside the project
    and once inside the root's directory: std by path wins over being under
    the root.
    """
    for name, inside in [("std-beside", False), ("std-inside", True)]:
        base = pathlib.Path(directory) / name
        project = base / "project"
        project.mkdir(parents=True)
        std_copy = (project if inside else base) / "stdcopy"
        shutil.copytree(os.environ["RUE_STD_PATH"], std_copy)
        (project / "m.rue").write_text(BOTH_ROOTS_FAIL, encoding="utf-8")
        before = (std_copy / "arraybuf.rue").read_text(encoding="utf-8")
        process = server({"RUE_STD_PATH": str(std_copy)}, cwd=project)
        result = program_call(process, name, "rewrite", {
            "root": "m.rue", "rules": [{"pattern": "self.len", "template": "self.len_renamed"}], "commit": True,
        })
        assert result["refused"] == "no-matches", result
        assert (std_copy / "arraybuf.rue").read_text(encoding="utf-8") == before
        close(process)


UNRESOLVED_SOURCE = """fn trace(a: i32, b: i32) -> i32 {
    a * 10 + b
}

fn run(comptime k: i32, v: i32) -> i32 {
    if k == 1 { trace(v, 1) } else { trace(1, v) }
}

fn mix(comptime a: i32, comptime b: i32) -> i32 {
    a - b
}

fn inc(comptime n: i32) -> i32 {
    n + 1
}

struct R { a: i32, b: i32 }

fn main() -> i32 {
    let c = comptime { mix(10, 4) };
    let xs: [i32; inc(2)] = [1, 2, 3];
    let mut r = R { a: 0, b: 0 };
    r.b = 2;
    run(1, 5) + c + xs[0] + r.b
}
"""


def unverified_reasons(result):
    return [row[-1] for rows in result.get("unverified", {}).get("sites", {}).values() for row in rows]


def unresolved_position_tests(process, directory):
    """Same-named tokens analysis never resolved, even inside an analysed body, are unverified."""
    root = str(write_program(directory, "unresolved", {"main.rue": UNRESOLVED_SOURCE}) / "main.rue")
    # The pruned `else` branch of `run` (instantiated only with k = 1), a
    # `comptime` block, an array length, and a parameter in the pruned branch.
    for request_id, selector, sites in [
        ("pruned-branch", {"name": "trace"}, 1),
        ("comptime-block", {"name": "mix"}, 0),
        ("array-length", {"name": "inc"}, 0),
        ("pruned-param", {"path": root, "line": 5, "column": 25}, 1),
    ]:
        result = program_call(process, request_id, "references", dict(root=root, **selector))
        assert result["count"] == sites and unverified_reasons(result) == ["unresolved"], result
    result = program_call(process, "pruned-rename", "rename", {"root": root, "name": "trace", "newName": "trace2"})
    assert result["refused"] == "unverified-sites", result
    result = program_call(process, "comptime-signature", "change-signature", {
        "root": root, "changes": [{"name": "mix", "params": ["b", "a"]}], "commit": True,
    })
    assert result["refused"] == "unverified-sites", result
    assert pathlib.Path(root).read_text(encoding="utf-8") == UNRESOLVED_SOURCE
    # A field assignment is a resolved write of the field's own name token.
    result = program_call(process, "field-write", "references", {"root": root, "name": "R.b"})
    assert unverified_reasons(result) == [], result
    rows = next(iter(result["sites"].values()))
    assert [row[:2] + row[-1:] for row in rows] == [[22, 27, "init"], [23, 7, "write"], [24, 31, "read"]], rows


PARTIAL_SOURCE = """fn least(a: i32, b: i32) -> i32 {
    if a < b { a } else { b }
}

fn main() -> i32 {
    least(1, 2)
}

test "broken" {
    let wrong: bool = 3;
}
"""


def baseline_error_tests(process, directory):
    """With a root that does not analyse, the check is partial and commit needs allowUnchecked."""
    root = write_program(directory, "partial", {"main.rue": PARTIAL_SOURCE}) / "main.rue"
    arguments = {"root": str(root), "name": "least", "newName": "smallest"}
    result = program_call(process, "partial-dry-run", "rename", arguments)
    assert result["checked"] == "partial" and result["committed"] is False, result
    result = program_call(process, "partial-commit", "rename", dict(arguments, commit=True))
    assert result["refused"] == "baseline-errors", result
    assert result["detail"]["rejected"][0]["roots"] == "tests", result
    result = program_call(process, "partial-rewrite", "rewrite", {
        "root": str(root), "rules": [{"pattern": CHOOSE_PATTERN, "template": "if !($c) { $b } else { $a }"}],
        "commit": True,
    })
    assert result["refused"] == "baseline-errors", result
    assert root.read_text(encoding="utf-8") == PARTIAL_SOURCE
    result = program_call(process, "partial-allowed", "rename", dict(arguments, commit=True, allowUnchecked=True))
    assert result["checked"] == "partial" and result["committed"] is True, result
    assert root.read_text(encoding="utf-8") == PARTIAL_SOURCE.replace("least", "smallest")

    clean = write_program(directory, "full", {"main.rue": PARTIAL_SOURCE.split("test")[0]}) / "main.rue"
    result = program_call(process, "full-commit", "rename", {
        "root": str(clean), "name": "least", "newName": "smallest", "commit": True,
    })
    assert result["checked"] == "full" and result["committed"] is True, result


PATTERN_SOURCE = """fn wrap(x: i32) -> i32 {
    x + 1
}

fn main() -> i32 {
    let a = 2;
    let __rue_hole_0 = 3;
    wrap(a) + wrap(__rue_hole_0) + a + __rue_hole_0
}
"""


def pattern_tests(process, directory):
    """find/rewrite pattern parsing and rendering edge cases."""
    root = str(write_program(directory, "patterns", {"main.rue": PATTERN_SOURCE}) / "main.rue")

    def find(request_id, pattern):
        return program_call(process, request_id, "find", {"root": root, "rules": [{"pattern": pattern}]})

    # The placeholder spelling written in a pattern is ordinary text: it
    # neither panics the server nor stands for a hole.
    result = find("placeholder-out-of-range", "wrap(__rue_hole_7)")
    assert result["count"] == 0, result
    result = find("placeholder-literal", "wrap(__rue_hole_0)")
    assert result["count"] == 1, result
    result = find("placeholder-with-hole", "$x + __rue_hole_0")
    assert result["count"] == 1, result
    holes = next(iter(result["matches"].values()))[0][-1]
    assert holes == {"x": "wrap(a) + wrap(__rue_hole_0) + a"}, holes


REPEATED_HOLE_SOURCE = """fn same(x: i32, y: i32) -> i32 {
    x - y
}

fn main() -> i32 {
    let a = 1;
    let b = 2;
    same(a+b, a + b) + same(a // sum
        + b, a + b) + same(a + b, a - b)
}
"""


def repeated_hole_tests(process, directory):
    """A repeated hole compares token sequences, not text."""
    root = str(write_program(directory, "repeated", {"main.rue": REPEATED_HOLE_SOURCE}) / "main.rue")
    result = program_call(process, "repeated-hole", "find", {"root": root, "rules": [{"pattern": "same($x, $x)"}]})
    assert result["count"] == 2, result
    rows = next(iter(result["matches"].values()))
    assert [row[0:2] for row in rows] == [[8, 5], [8, 24]], rows


PRECEDENCE_SOURCE = """fn inc(x: i32) -> i32 {
    x + 1
}

fn double(x: i32) -> i32 {
    x * 2
}

fn keep(x: i32) -> i32 {
    x
}

fn main() -> i32 {
    let a = 1;
    let b = 2;
    let c = double(a + b);
    let d = inc(a) * 3;
    let e = inc(inc(b)) * 3;
    keep(inc(a)) + c + d + e
}
"""


def precedence_tests(process, directory):
    """Captures and replacements keep their meaning where they are placed."""
    root = write_program(directory, "precedence", {"main.rue": PRECEDENCE_SOURCE}) / "main.rue"
    result = program_call(process, "precedence", "rewrite", {
        "root": str(root),
        "rules": [{"pattern": "double($x)", "template": "$x * 2"}, {"pattern": "inc($x)", "template": "$x + 1"}],
        "commit": True,
    })
    assert result["committed"] is True, result
    text = root.read_text(encoding="utf-8")
    # A capture in an operator position, a replacement in one, a nested
    # replacement, and a delimited slot that needs no parentheses.
    for line in [
        "    let c = (a + b) * 2;",
        "    let d = (a + 1) * 3;",
        "    let e = ((b + 1) + 1) * 3;",
        "    keep(a + 1) + c + d + e",
    ]:
        assert line in text.splitlines(), text


def argument_validation_tests(process, directory):
    """Program tools check argument types, bounds and path components."""
    root = write_program(directory, "arguments", {
        "main.rue": 'const m = @import("model.rue");\nconst b = @import("bigmodel.rue");\n\nfn main() -> i32 { m.one() + b.one() }\n',
        "model.rue": "pub fn one() -> i32 { 1 }\n",
        "bigmodel.rue": "pub fn one() -> i32 { 1 }\n",
    }) / "main.rue"
    for request_id, name, arguments in [
        ("line-type", "definition", {"root": str(root), "path": str(root), "line": "four"}),
        ("offset-range", "definition", {"root": str(root), "path": str(root), "offset": 2 ** 32}),
        ("negative-line", "references", {"root": str(root), "path": str(root), "line": -1}),
        ("rules-type", "find", {"root": str(root), "rules": "one()"}),
        ("rule-pattern-type", "find", {"root": str(root), "rules": [{"pattern": 3}]}),
        ("unknown-argument", "rename", {"root": str(root), "name": "one", "newName": "two", "force": True}),
        ("unverified-enum", "rename", {"root": str(root), "name": "one", "newName": "two", "unverified": "maybe"}),
    ]:
        send(process, tool_call(request_id, name, arguments))
        assert_rpc_error(receive_id(process, request_id), -32602)
    result = program_call(process, "path-components", "find", {
        "root": str(root), "rules": [{"pattern": "pub fn one() -> i32 { 1 }"}], "paths": ["model.rue"],
    })
    assert result["count"] == 1 and only_path(result["matches"]).name == "model.rue", result
    result = program_call(process, "exclude-components", "find", {
        "root": str(root), "rules": [{"pattern": "pub fn one() -> i32 { 1 }"}], "exclude": ["model.rue"],
    })
    assert result["count"] == 1 and only_path(result["matches"]).name == "bigmodel.rue", result
    # An entry that selects nothing, or an empty one, is refused.
    for request_id, key, entry, reason in [
        ("paths-unmatched", "paths", "submodel.rue", "no-such-path"),
        ("exclude-unmatched", "exclude", "nothing.rue", "no-such-path"),
        ("paths-empty", "paths", "", "bad-arguments"),
    ]:
        result = program_call(process, request_id, "find", {
            "root": str(root), "rules": [{"pattern": "pub fn one() -> i32 { 1 }"}], key: [entry],
        })
        assert result["refused"] == reason, result
    # From the project directory paths display relative, and an absolute
    # entry still names the same file.
    local = server(cwd=root.parent)
    result = program_call(local, "paths-absolute", "find", {
        "root": "main.rue", "rules": [{"pattern": "pub fn one() -> i32 { 1 }"}], "paths": [str(root.parent / "model.rue")],
    })
    assert result["count"] == 1 and list(result["matches"]) == ["model.rue"], result
    result = program_call(local, "exclude-absolute", "find", {
        "root": "main.rue", "rules": [{"pattern": "pub fn one() -> i32 { 1 }"}], "exclude": [str(root.parent / "model.rue")],
    })
    assert result["count"] == 1 and list(result["matches"]) == ["bigmodel.rue"], result
    close(local)
    result = program_call(process, "paths-empty-list", "find", {
        "root": str(root), "rules": [{"pattern": "pub fn one() -> i32 { 1 }"}], "paths": [],
    })
    assert result["refused"] == "bad-arguments", result


def write_lifecycle_tests(directory):
    """Overlays never outlive a check, a commit reuses its dry run, and a
    cancelled commit writes nothing."""
    temporary = pathlib.Path(directory) / "server-tmp"
    temporary.mkdir()
    process = server({"TMPDIR": str(temporary)})
    root = write_program(directory, "lifecycle", {"main.rue": PARTIAL_SOURCE.split("test")[0]}) / "main.rue"
    capture = write_program(directory, "lifecycle-capture", {"main.rue": CAPTURE_SOURCE}) / "main.rue"
    original = root.read_text(encoding="utf-8")

    def no_overlay_left(programs=1):
        # One copy of each program is kept, for as long as the server runs.
        left = [path.name.startswith("rue-mcp-program-") for path in temporary.iterdir()]
        assert left == [True] * programs, list(temporary.iterdir())

    arguments = {"root": str(root), "name": "least", "newName": "smallest"}
    result = program_call(process, "reuse-dry-run", "rename", arguments)
    assert result["reusedCheck"] is False, result
    no_overlay_left()
    # A different edit set is checked afresh.
    result = program_call(process, "reuse-other", "rename", dict(arguments, newName="tiniest"))
    assert result["reusedCheck"] is False, result
    result = program_call(process, "reuse-commit-other", "rename", dict(arguments, newName="tiniest", commit=True))
    assert result["reusedCheck"] is True and result["committed"] is True, result
    root.write_text(original, encoding="utf-8")
    # Refusals after an overlay was made clean it up too.
    result = program_call(process, "cleanup-capture", "rename", {
        "root": str(capture), "path": str(capture), "line": 5, "column": 9, "newName": "j",
    })
    assert result["refused"] == "capture", result
    no_overlay_left(2)
    result = program_call(process, "cleanup-diagnostics", "rewrite", {
        "root": str(root), "rules": [{"pattern": "least(1, 2)", "template": "least(1)"}], "commit": True,
    })
    assert result["refused"] == "new-diagnostics", result
    no_overlay_left(2)

    # Cancelled while its check runs: the commit writes nothing and the
    # request gets no response.
    send(process, tool_call("cancelled-commit", "rename", dict(arguments, commit=True)))
    send(process, {"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": "cancelled-commit"}})
    send(process, request("after-cancel", "tools/list"))
    assert receive_id(process, "after-cancel", timeout=60)["result"]["tools"]
    result = program_call(process, "after-cancel-call", "references", {"root": str(root), "name": "least"})
    assert result["count"] == 1, result
    assert root.read_text(encoding="utf-8") == original
    no_overlay_left(2)
    close(process)
    assert list(temporary.iterdir()) == []


def alias_name_tests(process, directory):
    """A token that reaches a declaration under another name is not a use of it."""
    root = write_program(directory, "alias", {
        "main.rue": (
            'const util = @import("util.rue");\nconst choose = util.pick;\n\n'
            "enum Mode { A, B }\n\nconst MODE: Mode = Mode.B;\n\n"
            "fn main() -> i32 {\n    let m = match MODE {\n        Mode.A => 1,\n        Mode.B => 2,\n    };\n"
            "    choose(1, 2) + util.pick(3, 4) + m\n}\n"
        ),
        "util.rue": "pub fn pick(a: i32, b: i32) -> i32 { a + b }\n",
    }) / "main.rue"
    # `match MODE` constructs `Mode.B` through the inlined constant; it is
    # reported separately, never listed as a use of the variant.
    result = program_call(process, "alias-variant", "references", {"root": str(root), "name": "Mode.B"})
    assert [row[:2] for row in next(iter(result["sites"].values()))] == [[11, 14]], result
    assert [row[1][:2] for row in result["coverage"]["throughOtherNames"]] == [[9, 19]], result
    # The call through `choose` resolves to `pick`, but renaming `pick`
    # must not rewrite the `choose` token; the alias's own `util.pick` is an
    # unverified same-named token the caller can include.
    result = program_call(process, "alias-rename", "rename", {
        "root": str(root), "name": "util.rue::pick", "newName": "chosen", "unverified": "include", "commit": True,
    })
    assert result["committed"] is True, result
    text = root.read_text(encoding="utf-8")
    assert "const choose = util.chosen;" in text and "choose(1, 2) + util.chosen(3, 4)" in text, text


SIGNATURE_SOURCE = """struct Holder {
    v: i32,
    fn get(borrow self, a: i32) -> i32 { self.v + a }
    fn size(borrow self) -> i32 { self.v }
}

fn two(
    a: i32,
    b: i32,
) -> i32 {
    3
}

fn main() -> i32 {
    let x = Holder { v: 1 };
    two(
        1,
        2,
    ) + x.get(5) + x.size()
}
"""


def change_signature_tests(process, directory):
    """Removing every parameter leaves no stray comma, and `self` stays first."""
    root = write_program(directory, "signature", {"main.rue": SIGNATURE_SOURCE.replace(" + a }", " }")}) / "main.rue"
    result = program_call(process, "signature", "change-signature", {
        "root": str(root),
        "changes": [
            {"name": "two", "params": [], "remove": ["a", "b"]},
            {"name": "Holder::get", "params": [], "remove": ["a"]},
            {"name": "Holder::size", "params": [{"name": "z", "type": "i32", "default": "0"}]},
        ],
        "commit": True,
    })
    assert result["committed"] is True, result
    lines = root.read_text(encoding="utf-8").splitlines()
    for line in [
        "    fn get(borrow self) -> i32 { self.v }",
        "    fn size(borrow self, z: i32) -> i32 { self.v }",
        "fn two() -> i32 {",
        "    two() + x.get() + x.size(0)",
    ]:
        assert line in lines, lines
    # A parameter the body still reads cannot be dropped.
    used = write_program(directory, "signature-used", {"main.rue": SIGNATURE_SOURCE}) / "main.rue"
    result = program_call(process, "signature-used", "change-signature", {
        "root": str(used), "changes": [{"name": "Holder::get", "params": [], "remove": ["a"]}],
    })
    # It breaks compilation, which is what the result reports.
    assert "refused" not in result and any("E0" in line for line in result["newDiagnostics"]), result


def definition_tests(process, directory):
    """definition by name and by position, across modules."""
    root = write_program(directory, "definition", {
        "main.rue": 'const util = @import("util.rue");\n\nfn main() -> i32 {\n    util.pick(3, 4)\n}\n',
        "util.rue": "pub fn pick(a: i32, b: i32) -> i32 { a + b }\n",
    }) / "main.rue"
    util = root.parent / "util.rue"

    def definition(request_id, **selector):
        return program_call(process, request_id, "definition", dict(root=str(root), **selector))

    result = definition("definition-name", name="pick")
    assert result["target"] == {"kind": "function", "module": "util.rue", "name": "pick"}, result
    assert pathlib.Path(result["definition"]["path"]).resolve() == util.resolve(), result
    assert result["definition"]["line"] == 1 and result["definition"]["column"] == 8, result
    # The cursor on the call's name, and on the module qualifier.
    result = definition("definition-call", path=str(root), line=4, column=10)
    assert result["target"]["name"] == "pick", result
    result = definition("definition-module", path=str(root), line=4, column=5)
    assert result["target"] == {"kind": "module", "module": "main.rue", "name": "util"}, result
    assert result["definition"]["line"] == 1 and result["definition"]["column"] == 7, result
    result = definition("definition-missing", name="nothing")
    assert result["refused"] == "not-found", result


CONSTANT_CAPTURE_SOURCE = """const LIMIT: i32 = 10;

const K: i32 = 5;

fn h(p: i32) -> i32 {
    let a = 1;
    a + LIMIT + p
}

fn f(a: i32) -> i32 {
    a + K
}

fn main() -> i32 {
    h(2) + f(3)
}
"""


def unknowable_capture_tests(process, directory):
    """A new binding that could capture a token with no resolved meaning is refused."""
    root = write_program(directory, "constant-capture", {"main.rue": CONSTANT_CAPTURE_SOURCE}) / "main.rue"
    # Uses of a named constant are inlined, so no site records them: renaming
    # a local or a parameter to the constant's name would capture them.
    for request_id, line, column in [("capture-constant-local", 6, 9), ("capture-constant-param", 5, 6)]:
        result = program_call(process, request_id, "rename", {
            "root": str(root), "path": str(root), "line": line, "column": column, "newName": "LIMIT", "commit": True,
        })
        assert result["refused"] == "capture", result
        assert [token["line"] for token in result["detail"]["tokens"]] == [7], result
    # An added parameter is a new binding in the function's body too.
    result = program_call(process, "capture-added-param", "change-signature", {
        "root": str(root), "changes": [{"name": "f", "params": ["a", {"name": "K", "type": "i32", "default": "0"}]}],
        "commit": True,
    })
    assert result["refused"] == "capture", result
    assert [token["line"] for token in result["detail"]["tokens"]] == [11], result
    assert root.read_text(encoding="utf-8") == CONSTANT_CAPTURE_SOURCE
    # A name nothing in the scope spells is still accepted.
    result = program_call(process, "constant-fresh", "rename", {
        "root": str(root), "path": str(root), "line": 6, "column": 9, "newName": "base",
    })
    assert "refused" not in result, result


PATTERN_BINDING_SOURCE = """enum O { Some(i32), None }

fn g(o: O) -> i32 {
    let k = 5;
    match o {
        O.Some(p) => k + p,
        O.None => k,
    }
}

fn main() -> i32 {
    g(O.Some(1)) + g(O.None)
}
"""


def binding_identity_tests(process, directory):
    """A use that would resolve to a binding with no declaration site is refused."""
    root = write_program(directory, "binding-identity", {"main.rue": PATTERN_BINDING_SOURCE}) / "main.rue"
    # `k` -> `p` would make `k + p` read the pattern binding twice.
    result = program_call(process, "pattern-binding-capture", "rename", {
        "root": str(root), "path": str(root), "line": 4, "column": 9, "newName": "p", "commit": True,
    })
    assert result["refused"] == "capture", result
    assert root.read_text(encoding="utf-8") == PATTERN_BINDING_SOURCE
    # A fresh name keeps every use's identity and is accepted.
    result = program_call(process, "pattern-binding-fresh", "rename", {
        "root": str(root), "path": str(root), "line": 4, "column": 9, "newName": "base", "commit": True,
    })
    assert result["committed"] is True, result
    assert "O.Some(p) => base + p," in root.read_text(encoding="utf-8")


def reused_check_dependency_tests(process, directory):
    """A dry run's check is not reused once any source it read has changed."""
    root = write_program(directory, "reuse-dependency", {
        "main.rue": 'const u = @import("u.rue");\n\nfn main() -> i32 {\n    u.scale(3)\n}\n',
        "u.rue": "pub fn scale(x: i32) -> i32 { x * 3 }\n\npub fn triple(x: i32) -> i32 { x * 3 }\n",
    }) / "main.rue"
    original = root.read_text(encoding="utf-8")
    arguments = {"root": str(root), "rules": [{"pattern": "u.scale($x)", "template": "u.triple($x)"}]}
    result = program_call(process, "reuse-dependency-dry-run", "rewrite", arguments)
    assert result["newDiagnostics"] == [] and "refused" not in result, result
    # Only main.rue is edited, but the check also read u.rue, which now
    # drops the function the edit calls; the unedited program still builds.
    (root.parent / "u.rue").write_text("pub fn scale(x: i32) -> i32 { x * 3 }\n", encoding="utf-8")
    result = program_call(process, "reuse-dependency-commit", "rewrite", dict(arguments, commit=True))
    assert result["refused"] == "new-diagnostics", result
    assert root.read_text(encoding="utf-8") == original


GROUPING_SOURCE = """fn id(x: i32) -> i32 { x }

fn main() -> i32 {
    let a = 1;
    let b = 2;
    let r1 = 2 * // scale it;
        id(a + b);
    let n = id(a) * 2;
    let mut m = 0;
    m = b;
    r1 + n + m
}
"""


def grouping_context_tests(process, directory):
    """Parentheses depend on the neighbouring tokens, never on comment text,
    and statement- or item-level rewrites are never wrapped."""
    root = write_program(directory, "grouping", {"main.rue": GROUPING_SOURCE}) / "main.rue"
    for request_id, pattern, template in [
        ("rewrite-let", "let $n = id($v) * 2;", "let $n = $v * 2;"),
        ("rewrite-assign", "m = $v;", "m = $v + 1;"),
        ("rewrite-item", "fn id($p) -> i32 { $b }", "fn id($p) -> i32 { $b + 0 }"),
    ]:
        result = program_call(process, request_id, "rewrite", {
            "root": str(root), "rules": [{"pattern": pattern, "template": template}],
        })
        assert result["count"] == 1 and result["newDiagnostics"] == [], result
    # The match follows `*` across a comment that ends in `;`.
    result = program_call(process, "rewrite-after-comment", "rewrite", {
        "root": str(root), "rules": [{"pattern": "id($x)", "template": "$x"}], "commit": True,
    })
    assert result["committed"] is True, result
    lines = root.read_text(encoding="utf-8").splitlines()
    assert "        (a + b);" in lines and "    let n = a * 2;" in lines, lines


def edit_fault_tests(process, directory):
    """An edit that breaks the program reports its own diagnostics."""
    root = write_program(directory, "edit-fault", {"main.rue": GROUPING_SOURCE}) / "main.rue"
    # The rewrite leaves the file unparseable: the result names where.
    result = program_call(process, "edit-unparseable", "rewrite", {
        "root": str(root), "rules": [{"pattern": "m = $v;", "template": "m = = $v;"}],
    })
    assert len(result["newDiagnostics"]) >= 1, result
    assert result["newDiagnostics"][0].split(":")[1:3] == ["10", "9"], result
    result = program_call(process, "edit-unparseable-commit", "rewrite", {
        "root": str(root), "rules": [{"pattern": "m = $v;", "template": "m = = $v;"}], "commit": True,
    })
    assert result["refused"] == "new-diagnostics" and list(result["detail"]["lines"].values()) == [[10]], result
    assert root.read_text(encoding="utf-8") == GROUPING_SOURCE
    result = program_call(process, "rename-wildcard", "rename", {"root": str(root), "name": "id", "newName": "_"})
    assert result["refused"] == "bad-name", result


def enum_rename_tests(process, directory):
    """An enum rename updates every `Enum.Variant` qualifier in one call."""
    root = write_program(directory, "enum-rename", {"main.rue": PATTERN_BINDING_SOURCE}) / "main.rue"
    result = program_call(process, "enum-references", "references", {"root": str(root), "name": "O"})
    assert "unverified" not in result, result
    result = program_call(process, "enum-rename", "rename", {"root": str(root), "name": "O", "newName": "Opt", "commit": True})
    assert result["committed"] is True, result
    text = root.read_text(encoding="utf-8")
    assert "O." not in text.replace("Opt.", "") and "fn g(o: Opt) -> i32 {" in text, text
    assert "Opt.Some(p) => k + p," in text and "g(Opt.Some(1)) + g(Opt.None)" in text, text


MOVED_ARGUMENT_SOURCE = """const K: i32 = 10;

fn g(a: i32, b: i32) -> i32 { a + b }

fn f(a: i32, b: i32) -> i32 {
    if a <= 0 { b } else { f(a - 1, K) + g(a, K) }
}

struct S {
    v: i32,
    fn rec(borrow self, a: i32, b: i32) -> i32 { if a <= 0 { b } else { self.rec(a - 1, K) } }
}

fn main() -> i32 {
    let s = S { v: 1 };
    f(1, 2) + g(1, 2) + s.rec(1, 2)
}
"""


def moved_argument_capture_tests(process, directory):
    """An added parameter may not capture a token inside a rewritten argument list."""
    root = write_program(directory, "moved-arguments", {"main.rue": MOVED_ARGUMENT_SOURCE}) / "main.rue"
    added = {"name": "K", "type": "i32", "default": "0"}
    for request_id, changes in [
        ("moved-recursive", [{"name": "f", "params": ["a", "b", added]}]),
        ("moved-method", [{"name": "S::rec", "params": ["a", "b", added]}]),
        ("moved-reorder", [{"name": "f", "params": ["b", "a", added]}]),
        ("moved-two-changes", [{"name": "f", "params": ["a", "b", added]}, {"name": "g", "params": ["b", "a"]}]),
    ]:
        result = program_call(process, request_id, "change-signature", {"root": str(root), "changes": changes, "commit": True})
        assert result["refused"] == "capture", result
    assert root.read_text(encoding="utf-8") == MOVED_ARGUMENT_SOURCE
    # Moving arguments with no new binding to capture them is still accepted.
    result = program_call(process, "moved-fresh", "change-signature", {
        "root": str(root), "changes": [{"name": "f", "params": ["b", "a", {"name": "z", "type": "i32", "default": "0"}]}],
    })
    assert "refused" not in result and result["newDiagnostics"] == [], result


SIGNATURE_SCOPE_SOURCE = """const LEN: i32 = 2;

fn first(comptime n: i32, a: [i32; LEN]) -> i32 {
    a[0] + n
}

fn main() -> i32 {
    first(2, [1, 2])
}
"""


def parameter_scope_capture_tests(process, directory):
    """A renamed parameter's scope includes the rest of its signature."""
    root = write_program(directory, "parameter-scope", {"main.rue": SIGNATURE_SCOPE_SOURCE}) / "main.rue"
    # `n` -> `LEN` would make the array length read the parameter.
    result = program_call(process, "parameter-scope-capture", "rename", {
        "root": str(root), "path": str(root), "line": 3, "column": 19, "newName": "LEN", "commit": True,
    })
    assert result["refused"] == "capture", result
    assert [token["line"] for token in result["detail"]["tokens"]] == [3], result
    assert root.read_text(encoding="utf-8") == SIGNATURE_SCOPE_SOURCE


BLOCK_SOURCE = """fn id(x: i32) -> i32 { x }

fn two(a: i32, b: i32) -> i32 { a - b }

fn f() -> i32 {
    let q = 1;
    id({ 5 }) - q
}

fn g() -> i32 {
    two({ 5 }, 1)
}

fn main() -> i32 {
    f() + g() + id(two(4, 1))
}
"""


def block_rewrite_tests(process, directory):
    """A rewrite never changes how the code around a replacement parses."""
    root = write_program(directory, "block-rewrite", {"main.rue": BLOCK_SOURCE}) / "main.rue"
    # A block that would start a statement is parenthesised, whether it is
    # the whole replacement or a template's leading hole.
    result = program_call(process, "block-replacement", "rewrite", {
        "root": str(root), "rules": [{"pattern": "id($x)", "template": "$x"}], "diff": True,
    })
    assert "    ({ 5 }) - q" in result["diff"], result
    result = program_call(process, "block-leading-hole", "rewrite", {
        "root": str(root), "rules": [{"pattern": "two($p, $q)", "template": "$p - $q"}], "diff": True,
    })
    assert "    ({ 5 }) - 1" in result["diff"], result
    # A replacement that would parse as two arguments instead of one is refused.
    result = program_call(process, "split-replacement", "rewrite", {
        "root": str(root), "rules": [{"pattern": "two(4, $q)", "template": "4, $q"}],
    })
    assert result["refused"] == "bad-rewrite", result
    assert root.read_text(encoding="utf-8") == BLOCK_SOURCE


def deleted_dependency_tests(process, directory):
    """Deleting a file the check read stops a commit from reusing the check."""
    root = write_program(directory, "deleted-dependency", {
        "main.rue": 'const u = @import("u.rue");\n\nfn twice(x: i32) -> i32 {\n    u.scale(x) * 2\n}\n\nfn main() -> i32 {\n    twice(3)\n}\n',
        "u.rue": "pub fn scale(x: i32) -> i32 { x * 3 }\n",
    }) / "main.rue"
    original = root.read_text(encoding="utf-8")
    arguments = {"root": str(root), "name": "twice", "newName": "doubled"}
    result = program_call(process, "deleted-dependency-dry-run", "rename", arguments)
    assert result["newDiagnostics"] == [] and "refused" not in result, result
    (root.parent / "u.rue").unlink()
    result = program_call(process, "deleted-dependency-commit", "rename", dict(arguments, commit=True))
    assert result.get("committed") is not True and "refused" in result, result
    assert root.read_text(encoding="utf-8") == original


def alias_qualifier_tests(process, directory):
    """A variant qualified through an alias is a use under another name."""
    root = write_program(directory, "alias-qualifier", {
        "geo.rue": "pub enum Shape { Box(i32), Dot }\n\npub fn area(s: Shape) -> i32 {\n    match s {\n        Shape.Box(n) => n * n,\n        Shape.Dot => 0,\n    }\n}\n",
        "main.rue": 'const geo = @import("geo.rue");\nconst Shape = geo.Shape;\n\nfn main() -> i32 {\n    geo.area(Shape.Box(1)) + geo.area(geo.Shape.Dot)\n}\n',
    }) / "main.rue"
    result = program_call(process, "alias-qualifier-references", "references", {"root": str(root), "name": "geo.rue::Shape"})
    assert [row[1][:2] for row in result["coverage"]["throughOtherNames"]] == [[5, 14]], result
    result = program_call(process, "alias-qualifier-rename", "rename", {
        "root": str(root), "name": "geo.rue::Shape", "newName": "Form", "commit": True,
    })
    assert result["committed"] is True, result
    text = root.read_text(encoding="utf-8")
    assert "const Shape = geo.Form;" in text and "geo.area(Shape.Box(1)) + geo.area(geo.Form.Dot)" in text, text


STRUCTURE_SOURCE = """fn dbg(x: i32) -> i32 { x }

fn id(x: i32) -> i32 { x }

fn main() -> i32 {
    let a = 1;
    let b = 2;
    let c = 3;
    let unused = 9;
    let k = a + dbg(b) - c;
    { id(k) };
    k
}
"""


def rewrite_structure_tests(process, directory):
    """Deletions and statement/tail changes go through the structure check."""
    root = write_program(directory, "rewrite-structure", {"main.rue": STRUCTURE_SOURCE}) / "main.rue"
    # Deleting an expression would leave `a +  - c`.
    result = program_call(process, "delete-expression", "rewrite", {
        "root": str(root), "rules": [{"pattern": "dbg($x)", "template": ""}], "commit": True,
    })
    assert result["refused"] == "bad-rewrite", result
    # Turning a block's tail expression into a statement changes its value.
    result = program_call(process, "tail-to-statement", "rewrite", {
        "root": str(root), "rules": [{"pattern": "id($x)", "template": "$x;"}], "commit": True,
    })
    assert result["refused"] == "bad-rewrite", result
    assert root.read_text(encoding="utf-8") == STRUCTURE_SOURCE
    # Deleting a whole statement is a well-formed rewrite.
    result = program_call(process, "delete-statement", "rewrite", {
        "root": str(root), "rules": [{"pattern": "let unused = $v;", "template": ""}],
    })
    assert "refused" not in result and result["newDiagnostics"] == [], result


DEFAULT_SCOPE_SOURCE = """const limit: i32 = 100;

fn bump(inout c: i32) -> i32 {
    c = c + 1;
    c
}

fn f(a: i32) -> i32 { a }

fn g(a: i32, b: i32) -> i32 { a }

fn c1() -> i32 {
    let limit = 5;
    f(1) + limit
}

fn c2() -> i32 { f(2) }

fn main() -> i32 {
    let mut c = 0;
    c1() + c2() + g(1, bump(inout c)) + c
}
"""


def change_signature_behaviour_tests(process, directory):
    """change-signature says what runs differently at its call sites."""
    root = write_program(directory, "default-scope", {"main.rue": DEFAULT_SCOPE_SOURCE}) / "main.rue"
    # A default is written as in the function's own module: where c1's local
    # hides the constant it names, the call needs an argument of its own.
    limit = {"name": "f", "params": ["a", {"name": "x", "type": "i32", "default": "limit"}]}
    result = program_call(process, "default-hidden", "change-signature", {"root": str(root), "changes": [limit]})
    assert result["refused"] == "needs-decision" and "`limit` is the local" in result["detail"]["sites"][0]["reason"], result
    limit["params"][1]["sites"] = [{"in": "c1", "value": "limit"}]
    result = program_call(process, "default-per-site", "change-signature", {"root": str(root), "changes": [limit]})
    assert "refused" not in result and result["calls"] == 2 and "behaviour" not in result, result
    # A literal default needs no note.
    result = program_call(process, "default-literal", "change-signature", {
        "root": str(root), "changes": [{"name": "f", "params": ["a", {"name": "x", "type": "i32", "default": "0"}]}],
    })
    assert "behaviour" not in result, result
    # Dropping `bump(inout c)` removes its effect, and bump's only call: the
    # result says so instead of refusing over bump's now-unanalysed body.
    result = program_call(process, "drop-effect", "change-signature", {
        "root": str(root), "changes": [{"name": "g", "params": ["a"], "remove": ["b"]}],
    })
    assert "refused" not in result, result
    assert result["behaviour"] == ["1 call sites drop an argument that is not a literal, name or field path; it is no longer evaluated"], result


B1_SOURCE = """struct Snapshot { checksum: i32 }

struct Metric { digest: i32 }

struct Other { checksum: i32 }

fn old(comptime K: type, o: Other) -> i32 {
    o.checksum
}

fn stale(comptime K: type, s: Snapshot) -> i32 {
    s.digest
}

fn main() -> i32 {
    let s = Snapshot { checksum: 4 };
    s.checksum
}
"""

BARE_SOURCE = """struct Snapshot { checksum: i32 }

fn spare(digest: i32) -> i32 {
    let total = digest;
    total
}

fn main() -> i32 {
    let s = Snapshot { checksum: 4 };
    s.checksum
}
"""

METHOD_SOURCE = """struct Counter {
    n: i32,
    fn bump(borrow self) -> i32 { self.n + 1 }
}

struct Gauge {
    v: i32,
    fn tick(borrow self) -> i32 { self.v }
}

fn dead(comptime K: type, g: Gauge) -> i32 {
    g.tick()
}

fn main() -> i32 {
    let c = Counter { n: 1 };
    c.bump()
}
"""

VARIANT_SOURCE = """enum Mode { On, Off }

enum Light { Red, Dim }

fn dead(comptime K: type) -> Light {
    Light.Dim
}

fn main() -> i32 {
    match Mode.On {
        Mode.On => 1,
        Mode.Off => 0,
    }
}
"""

LABEL_SOURCE = """struct Snapshot { checksum: i32 }

struct Metric { value: i32, digest: i32 }

fn forms(m: Metric) -> i32 {
    let made = Metric { value: 1, digest: 2 };
    let Metric { value: digest, digest: other } = m;
    let Metric { digest, value: kept } = made;
    digest + other + kept
}

fn main() -> i32 {
    let s = Snapshot { checksum: 4 };
    s.checksum
}
"""

DUPLICATE_VARIANT_SOURCE = """enum Color { Red, Green, Blue }

fn other(comptime K: type) -> Color {
    Color.Blue
}

fn main() -> i32 {
    match Color.Red {
        Color.Red => 1,
        Color.Green => 2,
        Color.Blue => 3,
    }
}
"""


def possible_lines(result):
    return [row[0] for rows in result["possibleCaptures"]["sites"].values() for row in rows]


def member_capture_tests(process, directory):
    """A member rename never refuses over unchecked member accesses spelled
    like the new name; it reports them. Non-member renames still refuse."""
    def rename(fixture, source, request_id, **arguments):
        root = write_program(directory, fixture, {"main.rue": source}) / "main.rue"
        return root, program_call(process, request_id, "rename", dict(arguments, root=str(root)))

    # The reviewer's repro: `o.checksum` is an old-name token the compiler
    # cannot resolve (unverified, refused by default as on trunk); `s.digest`
    # is an unchecked access of the new name, reported with the commit.
    root, result = rename("member-b1", B1_SOURCE, "member-b1-default", name="Snapshot.checksum", newName="digest")
    assert result["refused"] == "unverified-sites" and "possibleCaptures" not in result["detail"], result
    result = program_call(process, "member-b1-commit", "rename", {
        "root": str(root), "name": "Snapshot.checksum", "newName": "digest", "unverified": "skip", "commit": True,
    })
    assert result["committed"] is True and result["possibleCaptures"]["count"] == 1, result
    assert possible_lines(result) == [12], result
    assert "receiver is `Snapshot`" in result["behaviour"][0], result

    # A bare local or parameter can never be captured by a field name.
    _, result = rename("member-bare", BARE_SOURCE, "member-bare", name="Snapshot.checksum", newName="digest")
    assert "refused" not in result and "possibleCaptures" not in result, result

    # A function that nothing calls is resolved like the rest: the other
    # struct's field is no use, and the new name is no such field's there.
    plain = B1_SOURCE.replace("comptime K: type, ", "").replace("fn stale(s: Snapshot) -> i32 {\n    s.digest", "fn stale(s: Snapshot) -> i32 {\n    s.checksum")
    _, result = rename("member-unreached", plain, "member-unreached", name="Snapshot.checksum", newName="digest")
    assert "refused" not in result and result["edits"] == 4 and "possibleCaptures" not in result, result

    # Method and variant renames proceed, counting the unchecked access.
    _, result = rename("member-method", METHOD_SOURCE, "member-method", name="Counter.bump", newName="tick")
    assert "refused" not in result and result["newDiagnostics"] == [], result
    assert possible_lines(result) == [12] and "receiver is `Counter`" in result["behaviour"][0], result
    _, result = rename("member-variant", VARIANT_SOURCE, "member-variant", name="Mode.On", newName="Dim")
    assert "refused" not in result and result["newDiagnostics"] == [], result
    assert possible_lines(result) == [6], result

    # Field labels in literals and patterns, and shorthand fields, count; a
    # pattern binder after a label is a local and does not.
    _, result = rename("member-labels", LABEL_SOURCE, "member-labels", name="Snapshot.checksum", newName="digest")
    assert "refused" not in result, result
    assert possible_lines(result) == [6, 7, 8], result

    # The rename runs the normal check: a duplicate variant is a diagnostic.
    _, result = rename("member-duplicate", DUPLICATE_VARIANT_SOURCE, "member-duplicate", name="Color.Red", newName="Blue")
    assert any("E0419" in line for line in result["newDiagnostics"]) and result["possibleCaptures"]["count"] == 1, result

    # A non-member rename still refuses capture, whatever `unverified` says.
    local = write_program(directory, "member-local-skip", {"main.rue": CONSTANT_CAPTURE_SOURCE}) / "main.rue"
    result = program_call(process, "member-local-skip", "rename", {
        "root": str(local), "path": str(local), "line": 6, "column": 9, "newName": "LIMIT", "unverified": "skip",
    })
    assert result["refused"] == "capture", result


def bounded_edit_result_tests(process, directory):
    """Edit results list a few files' changed lines unless the diff is asked for."""
    files = {"main.rue": "".join('const m{0} = @import("m{0}.rue");\n'.format(i) for i in range(7))
             + "\nfn main() -> i32 {\n    " + " + ".join("m{0}.use_it()".format(i) for i in range(7)) + "\n}\n",
             "lib.rue": "pub fn shared() -> i32 { 1 }\n"}
    for i in range(7):
        files["m{0}.rue".format(i)] = 'const lib = @import("lib.rue");\n\npub fn use_it() -> i32 { lib.shared() }\n'
    root = write_program(directory, "bounded-result", files) / "main.rue"
    arguments = {"root": str(root), "name": "lib.rue::shared", "newName": "common"}
    result = program_call(process, "bounded-default", "rename", arguments)
    assert result["files"] == 8 and len(result["lines"]) == 5 and result["moreFiles"]["count"] == 3, result
    named = {pathlib.Path(name).name for name in [*result["lines"], *result["moreFiles"]["names"]]}
    assert len(named) == 8 and "lib.rue" in named and "diff" not in result, result
    # `diff: true` returns the diff alone, as the changed lines are in it.
    result = program_call(process, "bounded-diff", "rename", dict(arguments, diff=True))
    assert "lines" not in result and "moreFiles" not in result and "+pub fn common()" in result["diff"], result
    # A refused commit shows its change bounded the same way.
    broken = {"root": str(root), "rules": [{"pattern": "lib.shared()", "template": "lib.shared(1)"}], "commit": True}
    result = program_call(process, "bounded-refused", "rewrite", broken)
    detail = result["detail"]
    assert result["refused"] == "new-diagnostics" and len(detail["lines"]) == 5, result
    assert detail["moreFiles"]["count"] == 2 and "diff" not in detail, result
    result = program_call(process, "bounded-refused-diff", "rewrite", dict(broken, diff=True))
    assert "lib.shared(1)" in result["detail"]["diff"] and "lines" not in result["detail"], result


def refused_diagnostics_tests(process, directory):
    """A refused commit lists located diagnostics, counts the ones it does
    not list, and shows the changed lines of the files that have them."""
    files = {"main.rue": "".join('const m{0} = @import("m{0}.rue");\n'.format(i) for i in range(6))
             + 'const z = @import("z.rue");\n\nfn main() -> i32 {\n    '
             + " + ".join("m{0}.use_it()".format(i) for i in range(6)) + " + z.use_it()\n}\n",
             "lib.rue": "pub fn shared() -> i32 { 1 }\npub fn shared2() -> i32 { 2 }\n",
             "other.rue": "pub fn shared() -> i32 { 1 }\n",
             "z.rue": 'const lib = @import("other.rue");\n\npub fn use_it() -> i32 { lib.shared() }\n'}
    for i in range(6):
        files["m{0}.rue".format(i)] = 'const lib = @import("lib.rue");\n\npub fn use_it() -> i32 { lib.shared() }\n'
    root = write_program(directory, "refused-diagnostics", files) / "main.rue"
    result = program_call(process, "refused-located", "rewrite", {
        "root": str(root), "rules": [{"pattern": "lib.shared()", "template": "lib.shared2()"}], "commit": True,
    })
    detail = result["detail"]
    assert result["refused"] == "new-diagnostics" and len(detail["newDiagnostics"]) == 1, result
    path, line, column = detail["newDiagnostics"][0].split(":")[:3]
    assert path.endswith("z.rue") and (line, column) == ("3", "26"), detail
    assert any(name.endswith("z.rue") for name in detail["lines"]), detail

    many = ("fn f() -> i32 { 1 }\n\n" + "".join("fn g{0}() -> i32 {{ f() }}\n".format(i) for i in range(25))
            + "\nfn main() -> i32 {\n    " + " + ".join("g{0}()".format(i) for i in range(25)) + "\n}\n")
    root = write_program(directory, "many-diagnostics", {"main.rue": many}) / "main.rue"
    result = program_call(process, "refused-many", "rewrite", {
        "root": str(root), "rules": [{"pattern": "f()", "template": "f(1)"}], "commit": True,
    })
    detail = result["detail"]
    assert len(detail["newDiagnostics"]) == 20 and detail["moreDiagnostics"] == 5, detail


FUNCTION_CAPTURE_SOURCE = """fn helper() -> i32 { 1 }

fn dead() -> i32 { total() }

fn main() -> i32 { helper() }
"""

ASSOCIATED_SOURCE = """struct Counter {
    n: i32,
    fn make() -> Counter { Counter { n: 0 } }
}

struct Gauge {
    v: i32,
    fn fresh() -> Gauge { Gauge { v: 1 } }
}

fn dead(comptime T: type) -> Gauge {
    Gauge.fresh()
}

fn main() -> i32 {
    let c = Counter.make();
    c.n
}
"""

MANY_SOURCE = """struct Snapshot { checksum: i32 }

struct Metric { digest: i32 }

fn report(comptime T: type, m: Metric) -> i32 {
    m.digest + m.digest + m.digest + m.digest + m.digest + m.digest + m.digest
        + m.digest + m.digest + m.digest + m.digest + m.digest + m.digest
}

fn main() -> i32 {
    let s = Snapshot { checksum: 4 };
    s.checksum
}
"""


def member_kind_tests(process, directory):
    """Which renames are member renames, and what every result path carries."""
    def write(fixture, source):
        return write_program(directory, fixture, {"main.rue": source}) / "main.rue"

    # A function is not a member: an unreached bare call spelled like the new
    # name could be captured, so the rename is refused.
    root = write("kind-function", FUNCTION_CAPTURE_SOURCE)
    result = program_call(process, "kind-function", "rename", {"root": str(root), "name": "helper", "newName": "total"})
    assert result["refused"] == "capture", result
    # A self-less associated function is a member, reached as `Type.name`.
    root = write("kind-associated", ASSOCIATED_SOURCE)
    result = program_call(process, "kind-associated", "rename", {"root": str(root), "name": "Counter.make", "newName": "fresh"})
    assert "refused" not in result and result["possibleCaptures"]["count"] == 1, result
    assert possible_lines(result) == [12], result
    # In a function that the compiler can check there is nothing to guess.
    root = write("kind-checked", ASSOCIATED_SOURCE.replace("comptime T: type", ""))
    result = program_call(process, "kind-checked", "rename", {"root": str(root), "name": "Counter.make", "newName": "fresh"})
    assert "refused" not in result and "possibleCaptures" not in result and result["checked"] == "full", result
    # The count is exact; the sample of sites is capped at ten.
    root = write("kind-many", MANY_SOURCE)
    result = program_call(process, "kind-many", "rename", {"root": str(root), "name": "Snapshot.checksum", "newName": "digest"})
    assert result["possibleCaptures"]["count"] == 13 and len(possible_lines(result)) == 10, result
    assert result["behaviour"][0].startswith("13 tokens spelled `digest` in member position"), result
    # Refusals that come after the check carry possibleCaptures too.
    root = write("kind-new-diagnostics", DUPLICATE_VARIANT_SOURCE)
    result = program_call(process, "kind-new-diagnostics", "rename", {
        "root": str(root), "name": "Color.Red", "newName": "Blue", "commit": True,
    })
    assert result["refused"] == "new-diagnostics" and result["detail"]["possibleCaptures"]["count"] == 1, result
    root = write("kind-baseline", MANY_SOURCE + '\ntest "broken" {\n    let wrong: bool = 3;\n}\n')
    result = program_call(process, "kind-baseline", "rename", {
        "root": str(root), "name": "Snapshot.checksum", "newName": "digest", "commit": True,
    })
    assert result["refused"] == "baseline-errors" and result["detail"]["possibleCaptures"]["count"] == 13, result


def path_round_trip_tests(directory):
    """A path an edit result names is the path the tools accept, spelled as
    references spells it, with the root in a subdirectory."""
    project = pathlib.Path(directory) / "round-trip"
    write_program(directory, "round-trip", {
        "app/main.rue": 'const a = @import("lib/a.rue");\n\nfn main() -> i32 {\n    a.helper()\n}\n',
        "app/lib/a.rue": "pub fn helper() -> i32 {\n    7\n}\n",
    })
    local = server(cwd=project)
    result = program_call(local, "round-trip-rename", "rename", {"root": "app/main.rue", "name": "a.rue::helper", "newName": "assist"})
    assert sorted(result["lines"]) == ["app/lib/a.rue", "app/main.rue"], result
    # The edit result's spelling is accepted as `path` ...
    result = program_call(local, "round-trip-definition", "definition", {
        "root": "app/main.rue", "path": "app/lib/a.rue", "line": 1, "column": 8,
    })
    assert result["target"]["name"] == "helper", result
    # ... and is the spelling references uses.
    result = program_call(local, "round-trip-references", "references", {"root": "app/main.rue", "name": "a.rue::helper"})
    assert list(result["sites"]) == ["app/main.rue"] and result["definition"]["path"] == "app/lib/a.rue", result
    close(local)


ENUM_LIB = """pub fn KIND_NEWS() -> u64 { 1 }
pub fn KIND_SPORT() -> u64 { 2 }
pub fn KIND_WEATHER() -> u64 { 3 }
pub fn LIMIT() -> u64 { 9 }
"""

ENUM_MAIN = """const lib = @import("lib.rue");

struct Story { kind: u64, words: u64 }

fn score(kind: u64) -> i32 {
    if kind == lib.KIND_NEWS() { 10 }
    else if kind == lib.KIND_SPORT() { 20 }
    else { 30 }
}

fn pick(first: bool) -> u64 {
    if first { lib.KIND_SPORT() } else { 3 }
}

fn main() -> i32 {
    let story = Story { kind: lib.KIND_WEATHER(), words: 4 };
    let mut best: u64 = 1;
    if story.kind != lib.KIND_NEWS() { best = story.kind; }
    score(best) + score(pick(true)) + score(pick(false)) + @intCast(story.words)
}
"""

ENUM_ARITHMETIC = """const lib = @import("lib.rue");

fn next(kind: u64) -> u64 { kind + 1 }

fn main() -> i32 {
    let k = next(lib.KIND_NEWS());
    if k == lib.KIND_SPORT() { 1 } else { 0 }
}
"""

ENUM_PLACEHOLDER = """const lib = @import("lib.rue");

struct Slot { kind: u64 }

fn main() -> i32 {
    let empty = Slot { kind: 0 };
    let full = Slot { kind: lib.KIND_SPORT() };
    if empty.kind == full.kind { 1 } else { 2 }
}
"""

ENUM_STD = """const lib = @import("lib.rue");
const std = @import("std");

fn main() -> i32 {
    let text = std.fmt.to_hex(lib.KIND_NEWS());
    @intCast(text.len())
}
"""

ENUM_UNANALYSED = """const lib = @import("lib.rue");

fn never_called(comptime T: type) -> u64 { lib.KIND_WEATHER() }

fn main() -> i32 {
    let k = lib.KIND_NEWS();
    if k == lib.KIND_SPORT() { 1 } else { 0 }
}
"""


def compile_and_run(process, request_id, root):
    output = root.parent / (request_id + "-bin")
    compiled = program_call(process, request_id, "compile", {"root": str(root), "output": str(output)})
    assert compiled["success"] is True, compiled
    return subprocess.run([str(output)], capture_output=True, text=True).returncode


def introduce_enum_tests(process, directory):
    """introduce-enum follows the constants' values, converts if-chains, and
    refuses where the values are used as numbers."""
    def program(name, main):
        return write_program(directory, name, {"main.rue": main, "lib.rue": ENUM_LIB}) / "main.rue"

    root = program("enum-happy", ENUM_MAIN)
    before = compile_and_run(process, "enum-before", root)
    arguments = {"root": str(root), "prefix": "KIND_", "name": "Kind"}
    result = program_call(process, "enum-dry", "introduce-enum", arguments)
    assert result["newDiagnostics"] == [] and result["committed"] is False, result
    assert [v["name"] for v in result["enum"]["variants"]] == ["News", "Sport", "Weather"], result
    # kind, Story.kind, best and pick's result hold kinds; first does not.
    assert result["retyped"] == 4 and result["matches"] == 1, result
    assert any("literals that equal a constant's value" in note for note in result["behaviour"]), result
    assert any("`_` arm is the old final else" in note for note in result["behaviour"]), result
    assert (root.parent / "lib.rue").read_text(encoding="utf-8") == ENUM_LIB
    result = program_call(process, "enum-commit", "introduce-enum", dict(arguments, commit=True))
    assert result["committed"] is True and result["reusedCheck"] is True, result
    lib = (root.parent / "lib.rue").read_text(encoding="utf-8")
    main = root.read_text(encoding="utf-8")
    assert "pub enum Kind { News, Sport, Weather }" in lib and "KIND_" not in lib + main, lib + main
    assert "LIMIT" in lib and "fn score(kind: lib.Kind) -> i32" in main, main
    assert "struct Story { kind: lib.Kind, words: u64 }" in main and "fn pick(first: bool) -> lib.Kind" in main, main
    assert "let mut best: lib.Kind = lib.Kind.News;" in main and "else { lib.Kind.Weather }" in main, main
    assert "match kind {" in main and "lib.Kind.Sport => { 20 }," in main and "_ => { 30 }," in main, main
    assert compile_and_run(process, "enum-after", root) == before

    # A value used as a number is refused, with where and why.
    root = program("enum-arithmetic", ENUM_ARITHMETIC)
    result = program_call(process, "enum-arithmetic", "introduce-enum", dict(arguments, root=str(root)))
    assert result["refused"] == "needs-decision", result
    rows = [row for rows in result["detail"]["needsDecision"].values() for row in rows]
    assert any(row[0] == 3 and row[2] == "kind" and "arithmetic with `+`" in row[3] for row in rows), rows
    assert (root.parent / "lib.rue").read_text(encoding="utf-8") == ENUM_LIB

    # A literal that is none of the constants is a decision until a
    # placeholder variant is named.
    root = program("enum-placeholder", ENUM_PLACEHOLDER)
    result = program_call(process, "enum-no-placeholder", "introduce-enum", dict(arguments, root=str(root)))
    rows = [row for rows in result["detail"]["needsDecision"].values() for row in rows]
    assert result["refused"] == "needs-decision" and rows[0][2] == "0" and "placeholder" in rows[0][3], result
    assert '(1) placeholder: "<NewName>" (none of News, Sport, Weather) adds a variant' in result["message"], result
    assert '(2) placeholder: "<ExistingVariant>" merges the value' in result["message"], result
    # A new variant for 0 keeps behaviour; merging it into an existing
    # variant is a flagged, requested behaviour change (dry run here).
    result = program_call(process, "enum-placeholder-existing", "introduce-enum", dict(arguments, root=str(root), placeholder="Weather"))
    assert result["behaviourChanged"] is True and result["behaviour"][0].startswith("BEHAVIOUR CHANGE (requested):"), result
    assert "merged into Kind.Weather" in result["behaviour"][0] and "main.rue:6:30 (`0`)" in result["behaviour"][0], result
    result = program_call(process, "enum-placeholder", "introduce-enum", dict(arguments, root=str(root), placeholder="Empty", commit=True))
    assert result["committed"] is True and "Slot { kind: lib.Kind.Empty }" in root.read_text(encoding="utf-8"), result
    assert result["behaviourChanged"] is False, result
    assert compile_and_run(process, "enum-placeholder-run", root) == 2

    # A value that flows into the standard library cannot be retyped, and
    # nothing is written there.
    root = program("enum-std", ENUM_STD)
    result = program_call(process, "enum-std", "introduce-enum", dict(arguments, root=str(root)))
    assert result["refused"] == "needs-decision", result
    reasons = [row[3] for rows in result["detail"]["needsDecision"].values() for row in rows]
    assert any("cannot be edited" in reason for reason in reasons), reasons

    # Uses in code the compiler cannot analyse are reported, and the constants
    # stay: a generic function that nothing calls.
    root = program("enum-unanalysed", ENUM_UNANALYSED)
    result = program_call(process, "enum-unanalysed", "introduce-enum", dict(arguments, root=str(root), commit=True))
    assert result["committed"] is True and result["constantsRemoved"] is False, result
    assert result["unanalysed"]["count"] == 1 and any("kept" in note for note in result["behaviour"]), result
    lib = (root.parent / "lib.rue").read_text(encoding="utf-8")
    assert "pub enum Kind { News, Sport, Weather }" in lib and "fn KIND_WEATHER()" in lib, lib
    assert "fn never_called(comptime T: type) -> u64 { lib.KIND_WEATHER() }" in root.read_text(encoding="utf-8")

    # Refusals.
    root = program("enum-refusals", ENUM_MAIN)
    for request_id, extra, reason in [
        ("enum-one", {"prefix": None, "constants": ["KIND_NEWS"]}, "not-a-family"),
        ("enum-both", {"constants": ["KIND_NEWS", "KIND_SPORT"]}, "bad-arguments"),
        ("enum-taken", {"name": "LIMIT"}, "name-taken"),
        ("enum-not-constant", {"prefix": None, "constants": ["KIND_NEWS", "score"]}, "not-a-constant"),
        ("enum-bad-variants", {"variants": ["A", "A", "B"]}, "bad-name"),
        ("enum-bad-placeholder", {"placeholder": "Nope"}, "bad-arguments"),
    ]:
        call = {key: value for key, value in dict(arguments, root=str(root), **extra).items() if value is not None}
        result = program_call(process, request_id, "introduce-enum", call)
        assert result.get("refused") == reason, (request_id, result)
    assert root.read_text(encoding="utf-8") == ENUM_MAIN


K3 = "fn MODE_COST() -> u64 { 1 }\nfn MODE_TIME() -> u64 { 2 }\nfn MODE_DISTANCE() -> u64 { 3 }\n"
K2 = "fn MODE_A() -> u64 { 1 }\nfn MODE_B() -> u64 { 2 }\n"
CHAIN3 = "fn f(m: u64) -> i32 { if m == MODE_COST() { 1 } else if m == MODE_TIME() { 2 } else { 3 } }\n"


def decision_rows(result):
    return [row for rows in result["detail"]["needsDecision"].values() for row in rows]


def introduce_enum_review_tests(process, directory):
    """The review's cases: capture, literal values, tested literals, each
    needs-decision reason, else handling."""
    counter = [0]

    def run(source, extra=None, files=None, commit=True):
        counter[0] += 1
        name = "enum-review-{}".format(counter[0])
        root = write_program(directory, name, dict(files or {}, **{"main.rue": source})) / "main.rue"
        arguments = dict({"root": str(root), "prefix": "MODE_", "name": "Mode", "commit": commit}, **(extra or {}))
        arguments = {key: value for key, value in arguments.items() if value is not None}
        return root, program_call(process, name, "introduce-enum", arguments)

    def refused_for(source, reason, extra=None, files=None):
        root, result = run(source, extra, files)
        assert result.get("refused") == "needs-decision", result
        rows = decision_rows(result)
        assert any(reason in row[3] for row in rows), rows
        assert root.read_text(encoding="utf-8") == source
        return rows

    # B1: a parameter named like the enum would capture `Mode.A`.
    source = K2 + "struct Cfg { A: u64 }\nfn g(Mode: Cfg, m: u64) -> i32 { if m == MODE_A() { 1 } else { 0 } }\nfn main() -> i32 { g(Cfg { A: MODE_B() }, MODE_A()) }\n"
    root, result = run(source)
    assert result.get("refused") == "name-taken", result
    assert result["detail"]["sites"][0]["binding"] == "Mode" and result["detail"]["sites"][0]["line"] == 4, result
    assert root.read_text(encoding="utf-8") == source

    # B2a: literals compare by value, whatever their spelling.
    source = K3 + CHAIN3 + "fn main() -> i32 { f(0x2) * 100 + f(0b11) * 10 + f(02) }\n"
    root, result = run(source)
    assert result["committed"] is True and "placeholder" not in json.dumps(result.get("behaviour")), result
    text = root.read_text(encoding="utf-8")
    assert "f(Mode.Time) * 100 + f(Mode.Distance) * 10 + f(Mode.Time)" in text, text
    assert compile_and_run(process, "enum-review-values", root) == (232 % 256)

    # B2b: `01` is the same value as `1`.
    root, result = run(K2.replace("{ 2 }", "{ 01 }") + "fn main() -> i32 { if MODE_A() == MODE_B() { 1 } else { 0 } }\n")
    assert result.get("refused") == "not-a-family" and "same value" in result["message"], result

    # B3: a literal the program tests for is not a placeholder candidate.
    for test in ["m == 0", "m != 0"]:
        source = K3 + "fn f(m: u64) -> i32 {{ if {} {{ 1 }} else if m == MODE_COST() {{ 2 }} else {{ 3 }} }}\nfn main() -> i32 {{ f(MODE_COST()) }}\n".format(test)
        root, result = run(source)
        assert result.get("refused") == "needs-decision", result
        assert any("tells that value apart" in row[3] for row in decision_rows(result)), result
        # Merging a directly compared literal would compare the variant
        # with itself: it stays a decision for an existing variant too.
        root, result = run(source, {"placeholder": "Cost"})
        assert result.get("refused") == "needs-decision" and any("tells that value apart" in row[3] for row in decision_rows(result)), result

    # Each needs-decision reason, as its own site.
    refused_for(K3 + "fn main() -> i32 { let m = MODE_TIME(); if m < MODE_DISTANCE() { 1 } else { 0 } }\n", "ordered with `<`")
    refused_for(K3 + "fn main() -> i32 { let m: i32 = @intCast(MODE_TIME()); m }\n", "passed to an intrinsic")
    refused_for(K3 + CHAIN3 + "fn main() -> i32 { let x: u64 = 1; f(x + 1) }\n", "cannot trace where it comes from")
    rows = refused_for('const lib = @import("lib.rue");\nconst a = @import("a.rue");\n\nfn main() -> i32 { a.show(lib.MODE_A()) }\n',
                       "does not import", files={"lib.rue": "pub " + K2.replace("\nfn", "\npub fn"), "a.rue": "pub fn show(k: u64) -> i32 { 1 }\n"})

    # A chain testing every constant drops its final else; one with no else
    # gets an empty `_` arm.
    source = K2 + "fn f(m: u64) -> i32 { if m == MODE_A() { 1 } else if m == MODE_B() { 2 } else { 3 } }\nfn main() -> i32 { f(MODE_B()) }\n"
    root, result = run(source)
    text = root.read_text(encoding="utf-8")
    assert "Mode.B => { 2 }," in text and "_ =>" not in text and "{ 3 }" not in text, text
    assert any("final else" in note and "dropped" in note for note in result["behaviour"]), result
    assert compile_and_run(process, "enum-review-drop", root) == 2
    source = K3 + "fn f(m: u64) -> i32 {\n    let mut x = 0;\n    if m == MODE_COST() { x = 1; } else if m == MODE_TIME() { x = 2; }\n    x\n}\nfn main() -> i32 { f(MODE_TIME()) + f(MODE_DISTANCE()) }\n"
    root, result = run(source)
    text = root.read_text(encoding="utf-8")
    assert "        _ => {}," in text and any("without an else" in note for note in result["behaviour"]), text
    assert compile_and_run(process, "enum-review-open", root) == 2

    # Several distinct non-constant values all merge into an existing
    # variant, named in source order; one site reads in the singular; the
    # merge note stays first among other notes.
    source = K3 + "struct S { k: u64 }\nfn f(m: u64) -> i32 { if m == MODE_COST() { 1 } else if m == MODE_TIME() { 2 } else { 3 } }\nfn main() -> i32 {\n    let b = S { k: 7 };\n    let a = S { k: 0 };\n    f(a.k) + f(b.k) + f(MODE_TIME())\n}\n"
    root, result = run(source, {"placeholder": "Cost"})
    note = result["behaviour"][0]
    assert note.startswith("BEHAVIOUR CHANGE (requested): the values 0, 7 are merged into Mode.Cost at 2 sites: "), note
    assert note.index(":7:") < note.index(":8:") and len(result["behaviour"]) > 1, result
    assert compile_and_run(process, "enum-review-merge-many", root) == 4
    source = K3 + "struct S { k: u64 }\nfn main() -> i32 { let a = S { k: 0 }; let c = S { k: MODE_TIME() }; if c.k == MODE_TIME() { 1 } else { 0 } }\n"
    root, result = run(source, {"placeholder": "Cost"})
    assert result["behaviour"][0].startswith("BEHAVIOUR CHANGE (requested): the value 0 is merged into Mode.Cost at 1 site: "), result

    # The behaviour-change note names twenty sites, then a count.
    source = K3 + "struct S { kind: u64 }\nfn main() -> i32 {\n" + "".join("    let s{0} = S {{ kind: 0 }};\n".format(i) for i in range(22)) + "    let t = S { kind: MODE_TIME() };\n    if t.kind == MODE_TIME() { 1 } else { 0 }\n}\n"
    root, result = run(source, {"placeholder": "Distance"})
    note = result["behaviour"][0]
    assert note.startswith("BEHAVIOUR CHANGE (requested):") and note.count("(`0`)") == 20 and "and 2 more" in note, note

    # Values that land where the tool cannot retype them are decisions, not
    # failed checks.
    refused_for(K3 + "fn main() -> i32 { let mut a: [u64; 2] = [0, 0]; a[0] = MODE_TIME(); 0 }\n", "stored into a place")
    refused_for("fn MODE_A() -> i32 { 1 }\nfn MODE_B() -> i32 { 2 }\nfn main() -> i32 { MODE_A() }\n", "returned from main")
    refused_for(K3 + "fn Box(comptime T: type) -> type { struct { v: T } }\nfn main() -> i32 { let b = Box(u64) { v: MODE_TIME() }; if b.v == MODE_TIME() { 1 } else { 0 } }\n", "field the tool cannot follow")

    # Removed constants take their doc comments; a CRLF file keeps CRLF;
    # retyped slots are listed by name; positions in edited text are quoted.
    source = "/// Cost.\r\nfn MODE_COST() -> u64 { 1 }\r\n/// Time.\r\nfn MODE_TIME() -> u64 { 2 }\r\n/// Distance.\r\nfn MODE_DISTANCE() -> u64 { 3 }\r\n" + CHAIN3.replace("\n", "\r\n") + "fn main() -> i32 { f(MODE_TIME()) }\r\n"
    root, result = run(source)
    text = root.read_bytes().decode("utf-8")
    assert "///" not in text and "\n" not in text.replace("\r\n", ""), repr(text)
    assert any("doc comments" in note for note in result["behaviour"]), result
    assert "main.rue:7 f(m)" in " ".join(result["retypedSlots"]), result
    assert compile_and_run(process, "enum-review-crlf", root) == 2
    files = {"main.rue": "fn f() -> i32 { 1 }\n\n\nfn main() -> i32 { f() }\n"}
    broken = write_program(directory, "enum-review-quote", files) / "main.rue"
    result = program_call(process, "enum-review-quote", "rewrite", {"root": str(broken), "rules": [{"pattern": "f()", "template": "f(1)"}]})
    assert any("(in the edited text, line 4 reads `fn main() -> i32 { f(1) }`)" in line for line in result["newDiagnostics"]), result

    # Clearer argument refusals.
    root, result = run(K2 + "fn main() -> i32 { 0 }\n", {"prefix": None})
    assert result.get("refused") == "bad-arguments" and "name the constants" in result["message"], result
    root, result = run(K2 + "fn main() -> i32 { 0 }\n", {"variants": ["Self", "B"]})
    assert result.get("refused") == "bad-name", result

    # A struct field shared by the constants and unrelated numbers is named
    # as the blocker, and the reply stays small.
    source = (K3 + "struct Cell { a: u64 }\nfn op_cell() -> Cell { Cell { a: MODE_COST() } }\nfn num_cell(n: u64) -> Cell { Cell { a: n } }\n"
              "fn main() -> i32 {\n    let c = op_cell();\n    let mut total: u64 = 0;\n"
              + "".join("    total = total + num_cell({0}).a;\n".format(i) for i in range(40))
              + "    if c.a == MODE_COST() { @intCast(total % 7) } else { 0 }\n}\n")
    root, result = run(source)
    assert result.get("refused") == "needs-decision" and result["detail"]["mixedSlots"][0].startswith("Cell.a ("), result
    assert result["message"].startswith("`Cell.a` mixes these constants with other values"), result
    why = result["detail"]["mixedSlots"][0].split("; the constants get there ")[1]
    assert why.startswith("<- ") and why.endswith(" MODE_COST() <- MODE_COST"), result
    assert len(json.dumps(result)) < 3000 and result["detail"]["count"] >= 40, result["detail"]["count"]

    # A slot that holds only the constants is not blamed for a flood of
    # numeric uses; the uses are named instead.
    source = (K3 + "struct Cell { a: u64 }\nfn main() -> i32 {\n    let c = Cell { a: MODE_COST() };\n    let mut total: u64 = 0;\n"
              + "".join("    total = total + c.a;\n" for i in range(40)) + "    @intCast(total % 7)\n}\n")
    root, result = run(source)
    assert result.get("refused") == "needs-decision" and "mixedSlots" not in result["detail"], result
    assert "mostly through Cell.a" in result["message"] and "split" not in result["message"], result
    # With a mixed field and a constants-only one, only the mixed one is named.
    source = (K3 + "struct Cell { a: u64, b: u64 }\nfn num_cell(n: u64) -> Cell { Cell { a: n, b: MODE_TIME() } }\n"
              "fn main() -> i32 {\n    let c = Cell { a: MODE_COST(), b: MODE_TIME() };\n    let mut total: u64 = 0;\n"
              + "".join("    total = total + num_cell({0}).a;\n".format(i + 10) for i in range(40))
              + "".join("    total = total + c.b;\n" for i in range(90))
              + "    if c.a == MODE_COST() { @intCast(total % 7) } else { 0 }\n}\n")
    root, result = run(source)
    mixed = result["detail"].get("mixedSlots", [])
    assert mixed and mixed[0].startswith("Cell.a (") and not any(slot.startswith("Cell.b") for slot in mixed), result
    # Both facts: the numeric uses lead, through the constants-only Cell.b,
    # and the mixed Cell.a is still named.
    assert "mostly through Cell.b" in result["message"] and "some perhaps also through another slot" in mixed[0], result

    # A constant used other than by a call.
    source = K2 + "fn call(f: fn() -> u64) -> u64 { f() }\nfn main() -> i32 { let v = call(MODE_A); if v == MODE_B() { 1 } else { 0 } }\n"
    root, result = run(source)
    assert result.get("refused") == "not-a-call", result


PLACEHOLDER_SLOT_CASES = [
    ("fn f(m: u64) -> i32 { let none = 0; if m == none { 1 } else if m == MODE_COST() { 2 } else { 3 } }\n", "f(MODE_COST())", 2),
    ("fn f(m: u64) -> i32 { let unset = 0; if m != unset { 1 } else { 2 } }\n", "f(MODE_COST())", 1),
    ("fn same(a: u64, b: u64) -> bool { a == b }\nfn f(m: u64) -> i32 { if same(m, 0) { 1 } else if m == MODE_COST() { 2 } else { 3 } }\n", "f(MODE_COST())", 2),
    ("fn dflt() -> u64 { 0 }\nfn f(m: u64) -> i32 { if m == dflt() { 1 } else if m == MODE_COST() { 2 } else { 3 } }\n", "f(MODE_COST())", 2),
    ("struct S { cur: u64, none: u64 }\nfn f(s: S) -> i32 { if s.cur == s.none { 1 } else { 2 } }\n", "f(S { cur: MODE_COST(), none: 0 })", 2),
    ("fn lookup(k: i32) -> u64 { if k == 1 { MODE_TIME() } else { 0 } }\nfn f(a: u64, b: u64) -> i32 { if a == b { 1 } else { 2 } }\n", "f(MODE_COST(), lookup(9))", 2),
    ("fn f(m: u64, cur: u64) -> i32 { if m == cur { 9 } else if m == MODE_COST() { 1 } else if m == MODE_TIME() { 2 } else { 3 } }\n", "f(MODE_COST(), 0)", 1),
]


def introduce_enum_round2_tests(process, directory):
    """A placeholder must name a new variant, which keeps behaviour. Removal keeps
    plain comments. An inserted path a binding captures is refused."""
    counter = [0]

    def run(source, extra=None, env_process=None):
        counter[0] += 1
        name = "enum-round2-{}".format(counter[0])
        root = write_program(directory, name, {"main.rue": source}) / "main.rue"
        arguments = dict({"root": str(root), "prefix": "MODE_", "name": "Mode", "commit": True}, **(extra or {}))
        return root, program_call(env_process or process, name, "introduce-enum", arguments)

    for index, (functions, call, expected) in enumerate(PLACEHOLDER_SLOT_CASES):
        source = K3 + functions + "fn main() -> i32 {{ {} }}\n".format(call)
        root, result = run(source, {"placeholder": "Cost"})
        assert result.get("committed") is True and result["behaviourChanged"] is True, (index, result)
        assert result["behaviour"][0].startswith("BEHAVIOUR CHANGE (requested): the value 0 is merged into Mode.Cost") and "(`0`)" in result["behaviour"][0], (index, result)
        root, result = run(source, {"placeholder": "Unset"})
        assert result.get("committed") is True, (index, result)
        assert "Mode { Cost, Time, Distance, Unset }" in root.read_text(encoding="utf-8"), root.read_text(encoding="utf-8")
        assert any("added the variant Unset for the value 0" in note for note in result["behaviour"]), result
        assert compile_and_run(process, "enum-round2-run-{}".format(index), root) == expected, (index, root.read_text(encoding="utf-8"))
    # A chain over every constant keeps its else when a new variant exists.
    source = K3 + "fn f(m: u64) -> i32 { if m == MODE_COST() { 1 } else if m == MODE_TIME() { 2 } else if m == MODE_DISTANCE() { 3 } else { 4 } }\nfn main() -> i32 { let unset: u64 = 0; f(unset) * 10 + f(MODE_TIME()) }\n"
    root, result = run(source, {"placeholder": "Unset"})
    assert "_ => { 4 }," in root.read_text(encoding="utf-8"), root.read_text(encoding="utf-8")
    assert compile_and_run(process, "enum-round2-keep-else", root) == 42
    # Several distinct non-constant values cannot share one new variant.
    _, result = run(K3 + "struct S { k: u64 }\nfn main() -> i32 { let a = S { k: 0 }; let b = S { k: 7 }; let c = S { k: MODE_TIME() }; if a.k == c.k { 1 } else { 0 } }\n", {"placeholder": "Unset"})
    assert result.get("refused") == "needs-decision" and "0, 7" in json.dumps(result), result

    # Plain comments stay; doc comments and trailing comments go with their
    # constant; removal leaves at most one blank line.
    source = ("// Licence header.\n\n// Routing modes.\n/// The cost mode.\nfn MODE_COST() -> u64 { 1 } // tail a\n\n"
              "/// The time mode.\nfn MODE_TIME() -> u64 { 2 } // tail b\n\n/// Distance.\nfn MODE_DISTANCE() -> u64 { 3 }\n\n"
              "fn main() -> i32 { if MODE_TIME() == MODE_COST() { 1 } else { 0 } }\n")
    root, result = run(source)
    text = root.read_text(encoding="utf-8")
    assert text.startswith("// Licence header.\n\n// Routing modes.\nenum Mode { Cost, Time, Distance }\n\nfn main()"), repr(text)
    assert any("3 doc comments" in note for note in result["behaviour"]) and any("2 comments at the end" in note for note in result["behaviour"]), result

    # A type function's comptime parameter named like the enum would capture
    # `Mode.A` in its method: refused up front, and, with that check off
    # (a test-only switch), by the resolution check in the edited program.
    # That check does not see paths inside rebuilt matches, so for bindings
    # around a converted chain the up-front check is the only defence.
    source = K2 + "enum Other { B, A }\nfn Make(comptime Mode: type) -> type { struct { x: i32, fn g(self) -> i32 { let m = MODE_A(); if m == MODE_B() { 1 } else { 0 } } } }\nfn main() -> i32 { let T = Make(Other); let s = T { x: 0 }; s.g() }\n"
    root, result = run(source)
    assert result.get("refused") == "name-taken", result
    unchecked = server({"RUE_MCP_TEST_SKIP_BINDING_CHECK": "1"})
    root, result = run(source, env_process=unchecked)
    close(unchecked)
    assert result.get("refused") == "capture" and result["detail"]["sites"][0]["inserted"] == "Mode.A", result
    assert root.read_text(encoding="utf-8") == source


P_STRUCT = "struct P { mode: u64, n: i32 }\n"
AGGREGATE_CASES = [
    (P_STRUCT + "fn f(a: P, b: P) -> i32 { if a == b { 1 } else { 2 } }\n", "f(P { mode: MODE_COST(), n: 1 }, P { mode: 0, n: 1 })", 2),
    (P_STRUCT + "fn f(a: P, b: P) -> i32 { if a != b { 1 } else { 2 } }\n", "f(P { mode: MODE_COST(), n: 1 }, P { mode: 0, n: 1 })", 1),
    (P_STRUCT + "fn f(a: P, b: P) -> i32 { @assert(a != b); 0 }\n", "f(P { mode: MODE_COST(), n: 1 }, P { mode: 0, n: 1 })", 0),
    (P_STRUCT + "struct Q { p: P, n: i32 }\nfn f(a: Q, b: Q) -> i32 { if a == b { 1 } else { 2 } }\n", "f(Q { p: P { mode: MODE_COST(), n: 1 }, n: 1 }, Q { p: P { mode: 0, n: 1 }, n: 1 })", 2),
    (P_STRUCT + "enum W { Some(P), None }\nfn f(a: W, b: W) -> i32 { if a == b { 1 } else { 2 } }\n", "f(W.Some(P { mode: MODE_COST(), n: 1 }), W.Some(P { mode: 0, n: 1 }))", 2),
    (P_STRUCT, "if [P { mode: MODE_COST(), n: 1 }] == [P { mode: 0, n: 1 }] { 1 } else { 2 }", 2),
    (P_STRUCT + "fn eq(comptime T: type, a: T, b: T) -> bool { a == b }\nfn f(a: P, b: P) -> i32 { if eq(P, a, b) { 1 } else { 2 } }\n", "f(P { mode: MODE_COST(), n: 1 }, P { mode: 0, n: 1 })", 2),
    # The equality intrinsics compare aggregates too.
    (P_STRUCT + "fn f(a: P, b: P) -> i32 { @assert_ne(a, b); 0 }\n", "f(P { mode: MODE_COST(), n: 1 }, P { mode: 0, n: 1 })", 0),
    (P_STRUCT, "let a = P { mode: MODE_COST(), n: 1 }; let b = P { mode: 0, n: 1 }; @assert_ne(a, b); 0", 0),
    (P_STRUCT, "@assert_ne(P { mode: MODE_COST(), n: 1 }, P { mode: 0, n: 1 }); 0", 0),
    (P_STRUCT + "fn f(a: P, b: P) -> i32 { @assert_eq(a, b); 0 }\n", "f(P { mode: MODE_COST(), n: 1 }, P { mode: 0, n: 1 })", 101),
    # Equality inside the standard library.
    (P_STRUCT, 'let std = @import("std"); let mut xs = std.arraybuf.ArrayBuf(P).new(); xs.push(P { mode: MODE_COST(), n: 1 }); if xs.contains(P { mode: 0, n: 1 }) { 1 } else { 2 }', 2),
]


def introduce_enum_round3_tests(process, directory):
    """Equality of aggregates keeps working with a new variant; removal
    touches only the constant's own span; every binding form is refused."""
    counter = [0]

    def run(source, extra=None):
        counter[0] += 1
        name = "enum-round3-{}".format(counter[0])
        root = write_program(directory, name, {"main.rue": source}) / "main.rue"
        arguments = dict({"root": str(root), "prefix": "MODE_", "name": "Mode", "commit": True}, **(extra or {}))
        return root, program_call(process, name, "introduce-enum", arguments)

    for index, (items, body, expected) in enumerate(AGGREGATE_CASES):
        source = K3 + items + "fn main() -> i32 {{ {} }}\n".format(body)
        root, result = run(source, {"placeholder": "Cost"})
        assert result.get("committed") is True and result["behaviourChanged"] is True, (index, result)
        assert result["behaviour"][0].startswith("BEHAVIOUR CHANGE (requested): the value 0 is merged into Mode.Cost") and "(`0`)" in result["behaviour"][0], (index, result)
        root, result = run(source, {"placeholder": "Unset"})
        assert result.get("committed") is True, (index, result)
        assert compile_and_run(process, "enum-round3-run-{}".format(index), root) == expected, (index, root.read_text(encoding="utf-8"))

    # Removal takes only the constant's own span.
    layouts = [
        ("fn MODE_A() -> u64 { 1 }\n/// exported for other programs\npub fn api() -> i32 { 3 } fn MODE_B() -> u64 { 2 }\n" + "fn main() -> i32 { let m = MODE_A(); if m == MODE_B() { 1 } else { 0 } }\n",
         "enum Mode { A, B }\n/// exported for other programs\npub fn api() -> i32 { 3 }\nfn main() -> i32 { let m = Mode.A; if m == Mode.B { 1 } else { 0 } }\n"),
        ("pub fn api() -> i32 { 3 } fn MODE_A() -> u64 { 1 }\nfn MODE_B() -> u64 { 2 }\nfn main() -> i32 { let m = MODE_A(); if m == MODE_B() { 1 } else { 0 } }\n",
         "pub fn api() -> i32 { 3 }\nenum Mode { A, B }\nfn main() -> i32 { let m = Mode.A; if m == Mode.B { 1 } else { 0 } }\n"),
        ("fn MODE_A() -> u64 { 1 }\n/// A point.\nstruct S { x: i32 } fn MODE_B() -> u64 { 2 }\nfn main() -> i32 { let m = MODE_A(); if m == MODE_B() { 1 } else { 0 } }\n",
         "enum Mode { A, B }\n/// A point.\nstruct S { x: i32 }\nfn main() -> i32 { let m = Mode.A; if m == Mode.B { 1 } else { 0 } }\n"),
        ("fn MODE_A() -> u64 { 1 } fn MODE_B() -> u64 { 2 }\n/// The entry point.\nfn main() -> i32 { let m = MODE_A(); if m == MODE_B() { 1 } else { 0 } }\n",
         "enum Mode { A, B }\n/// The entry point.\nfn main() -> i32 { let m = Mode.A; if m == Mode.B { 1 } else { 0 } }\n"),
        ("fn MODE_A() -> u64 { 1 }\nfn other() -> i32 { 4 } fn MODE_B() -> u64 { 2 }\nfn main() -> i32 { let m = MODE_A(); if m == MODE_B() { other() } else { 0 } }\n",
         "enum Mode { A, B }\nfn other() -> i32 { 4 }\nfn main() -> i32 { let m = Mode.A; if m == Mode.B { other() } else { 0 } }\n"),
        ("fn main() -> i32 { let m = MODE_A(); if m == MODE_B() { 1 } else { 0 } }\n\nfn MODE_A() -> u64 { 1 }\n\n@allow(unused_function)\n/// B.\nfn MODE_B() -> u64 { 2 }\n\n\n",
         "fn main() -> i32 { let m = Mode.A; if m == Mode.B { 1 } else { 0 } }\n\nenum Mode { A, B }\n"),
    ]
    for index, (source, expected) in enumerate(layouts):
        root, result = run(source)
        assert result.get("committed") is True, (index, result)
        assert root.read_text(encoding="utf-8") == expected, (index, repr(root.read_text(encoding="utf-8")))
    assert any("1 doc comments" in note for note in result["behaviour"]) and any("attribute lines" in note for note in result["behaviour"]), result

    # A new-variant placeholder that no followed literal needs reports why.
    root, result = run(K3 + "fn main() -> i32 { let a: [u64; 3] = [0, 0, 0]; let m = MODE_TIME(); if a[0] == m { 1 } else { 0 } }\n", {"placeholder": "Unset"})
    assert result.get("refused") == "needs-decision", result

    # Every binding form around an inserted path is refused up front.
    chain = "let m = MODE_A(); if m == MODE_B() { 1 } else { 0 }"
    for request, source in [
        ("for", K2 + "fn f() -> i32 {{ for Mode in [1, 2] {{ }} {} }}\nfn main() -> i32 {{ f() }}\n".format(chain)),
        ("let-arm", K2 + "enum W {{ Some(i32), None }}\nfn f(w: W) -> i32 {{ match w {{ W.Some(v) => {{ let Mode = v; Mode }}, W.None => {{ {} }} }} }}\nfn main() -> i32 {{ f(W.None) }}\n".format(chain)),
        ("let-block", K2 + "fn f() -> i32 {{ {{ let Mode = 3; }} {} }}\nfn main() -> i32 {{ f() }}\n".format(chain)),
        ("payload", K2 + "enum W {{ Some(i32), None }}\nfn f(w: W) -> i32 {{ match w {{ W.Some(Mode) => Mode, W.None => {{ {} }} }} }}\nfn main() -> i32 {{ f(W.None) }}\n".format(chain)),
        ("inout", K2 + "struct S {{ x: i32 }}\nfn f(inout Mode: S) -> i32 {{ {} }}\nfn main() -> i32 {{ let mut s = S {{ x: 1 }}; f(inout s) }}\n".format(chain)),
        ("method", K2 + "struct S {{ x: i32, fn g(self, Mode: i32) -> i32 {{ {} }} }}\nfn main() -> i32 {{ let s = S {{ x: 1 }}; s.g(2) }}\n".format(chain)),
    ]:
        root, result = run(source)
        assert result.get("refused") == "name-taken", (request, result)
        assert root.read_text(encoding="utf-8") == source, request


NEWTYPE_MAIN = """@copy
struct Item { id: u64, count: u64 }

fn make(id: u64) -> Item { Item { id: id, count: 1 } }

fn same(a: Item, b: Item) -> bool { a.id == b.id }

fn main() -> i32 {
    let a = make(7);
    let b = make(3 + 4);
    let other: u64 = 7;
    let total = a.id + a.count;
    if same(a, b) && a.id > 5 && a.id == other { @intCast(total) } else { 0 }
}
"""


def introduce_newtype_tests(process, directory):
    """introduce-newtype retypes the seeds' flow, wraps plain values flowing
    in and unwraps wrapped values used as plain ones, without changing what
    the program does; each refusal names its sites."""
    counter = [0]

    def run(files, extra=None, env_process=None, commit=True):
        counter[0] += 1
        name = "newtype-{}".format(counter[0])
        files = files if isinstance(files, dict) else {"main.rue": files}
        root = write_program(directory, name, files) / "main.rue"
        arguments = dict({"root": str(root), "name": "Id", "seeds": ["Item.id"], "commit": commit}, **(extra or {}))
        return root, program_call(env_process or process, name, "introduce-newtype", arguments)

    def before_and_after(files, extra=None):
        counter[0] += 1
        files = files if isinstance(files, dict) else {"main.rue": files}
        original = write_program(directory, "newtype-orig-{}".format(counter[0]), files) / "main.rue"
        expected = compile_and_run(process, "newtype-orig-run-{}".format(counter[0]), original)
        root, result = run(files, {**(extra or {}), "verbose": True})
        assert result.get("committed") is True and result["newDiagnostics"] == [], result
        assert compile_and_run(process, "newtype-run-{}".format(counter[0]), root) == expected, root.read_text(encoding="utf-8")
        return root, result

    # Happy path: literals and plain values are wrapped where they enter,
    # arithmetic, ordering and a comparison with a plain value unwrap, and
    # equality of two wrapped values stays as it is.
    root, result = before_and_after(NEWTYPE_MAIN)
    text = root.read_text(encoding="utf-8")
    assert text.startswith("@copy\nstruct Id {\n    value: u64,\n}\n\n@copy\nstruct Item { id: Id, count: u64 }"), text
    assert "Item { id: Id { value: id }, count: 1 }" in text and "a.id == b.id" in text, text
    assert "let total = a.id.value + a.count;" in text and "a.id.value > 5 && a.id.value == other" in text, text
    # The comparison with a plain local unwraps; it does not retype `other`.
    assert result["retypedSlots"] == [str(root) + ":2 Item.id"] or result["retyped"] == 1, result
    assert "let other: u64 = 7;" in text, text
    reasons = " ".join(result["unwrapped"]["sites"])
    assert "arithmetic with `+`" in reasons and "ordered with `>`" in reasons and "compared with a plain value" in reasons, result

    # Forward propagation: a wrapped value flowing into a local, a parameter
    # and a result retypes them, a std call and main's exit code unwrap.
    source = ('const std = @import("std");\n\n@copy\nstruct Item { id: i32, count: i32 }\n\n'
              "fn pass(x: i32) -> i32 { x }\n\nfn main() -> i32 {\n    let item = Item { id: 41, count: 1 };\n"
              "    let copy = pass(item.id);\n    let text = std.fmt.to_hex(@intCast(copy));\n    copy + item.count - @intCast(text.len()) + 2\n}\n")
    root, result = before_and_after(source)
    text = root.read_text(encoding="utf-8")
    assert "fn pass(x: Id) -> Id { x }" in text and "@intCast(copy.value)" in text and "copy.value + item.count" in text, text
    assert any("pass(x)" in slot for slot in result["retypedSlots"]) and any("let copy" in slot for slot in result["retypedSlots"]), result
    assert (pathlib.Path(os.environ["RUE_STD_PATH"]) / "fmt.rue").read_text(encoding="utf-8").count("Id {") == 0

    # A wrapped value passed straight to std is unwrapped; std is not edited.
    source = 'const std = @import("std");\n\n@copy\nstruct Item { id: u64 }\n\nfn main() -> i32 {\n    let item = Item { id: 255 };\n    let text = std.fmt.to_hex(item.id);\n    @intCast(text.len())\n}\n'
    root, result = before_and_after(source)
    assert "std.fmt.to_hex(item.id.value)" in root.read_text(encoding="utf-8"), root.read_text(encoding="utf-8")
    assert any("passed where a plain value is expected" in site for site in result["unwrapped"]["sites"]), result
    assert "Id" not in (pathlib.Path(os.environ["RUE_STD_PATH"]) / "fmt.rue").read_text(encoding="utf-8")

    # A file that needs the type but does not import its module gets the
    # import; another file's binding spells it.
    files = {"main.rue": 'const lib = @import("lib.rue");\nconst show = @import("show.rue");\n\nfn main() -> i32 { let item = lib.make(5); show.twice(item.id) }\n',
             "lib.rue": "pub struct Item { id: i32 }\n\npub fn make(id: i32) -> Item { Item { id: id } }\n",
             "show.rue": "pub fn twice(id: i32) -> i32 { id + id }\n"}
    root, result = before_and_after(files)
    show = (root.parent / "show.rue").read_text(encoding="utf-8")
    assert show.startswith('const lib = @import("lib.rue");\n\npub fn twice(id: lib.Id) -> i32 { id.value + id.value }'), show
    assert "pub struct Id" in (root.parent / "lib.rue").read_text(encoding="utf-8")
    assert any("added an import" in note for note in result["behaviour"]), result

    # Refusals, each with its code, and nothing written.
    for request, files, extra, reason in [
        ("no-seeds", NEWTYPE_MAIN, {"seeds": []}, "bad-arguments"),
        ("bad-seed", NEWTYPE_MAIN, {"seeds": ["make"]}, None),
        ("not-primitive", "struct P { x: i32 }\nstruct Item { id: P }\nfn main() -> i32 { let i = Item { id: P { x: 1 } }; i.id.x }\n", None, "bad-seed"),
        ("taken", "struct Id { x: i32 }\n" + NEWTYPE_MAIN, None, "name-taken"),
        ("binding", NEWTYPE_MAIN.replace("fn make(id: u64) -> Item { Item { id: id, count: 1 } }", "fn make(Id: u64) -> Item { Item { id: Id, count: 1 } }"), None, "name-taken"),
    ]:
        root, result = run(files, extra)
        if reason is None:
            # `make` is a function whose result is an Item, not a primitive.
            assert result.get("refused") == "bad-seed" and "same primitive type" in result["message"], (request, result)
        else:
            assert result.get("refused") == reason, (request, result)
        assert root.read_text(encoding="utf-8") == (files if isinstance(files, str) else files["main.rue"]), request
    # A file whose name for the module is taken cannot get the import.
    files = {"main.rue": 'const lib = @import("lib.rue");\nconst show = @import("show.rue");\n\nfn main() -> i32 { let item = lib.make(5); show.twice(item.id) }\n',
             "lib.rue": "pub struct Item { id: i32 }\n\npub fn make(id: i32) -> Item { Item { id: id } }\n",
             "show.rue": "fn lib() -> i32 { 1 }\n\npub fn twice(id: i32) -> i32 { id + id + lib() - 1 }\n"}
    root, result = run(files)
    assert result.get("refused") == "needs-decision" and "does not import" in json.dumps(result["detail"]), result

    # A local named like the module binding would capture `lib.Id`: refused
    # up front, and with that check off (test-only) by the check of the
    # edited program, which finds the construction resolving elsewhere.
    files = {"main.rue": 'const lib = @import("lib.rue");\nconst show = @import("show.rue");\n\nfn main() -> i32 { let item = lib.make(5); show.pick(item.id, 1) }\n',
             "lib.rue": "pub struct Item { id: i32 }\n\npub fn make(id: i32) -> Item { Item { id: id } }\n",
             "show.rue": 'const lib = @import("lib.rue");\n\npub fn pick(id: i32, flag: i32) -> i32 {\n    let lib = flag;\n    let local = if lib > 0 { id } else { 5 };\n    local.value\n}\n'.replace("local.value", "local")}
    root, result = run(files)
    assert result.get("refused") == "name-taken" and result["detail"]["sites"][0]["binding"] == "lib", result
    assert "named `lib`, which an inserted reference to Id starts with" in result["message"], result
    unchecked = server({"RUE_MCP_TEST_SKIP_BINDING_CHECK": "1"})
    root, result = run(files, env_process=unchecked)
    close(unchecked)
    assert result.get("refused") in ("capture", "new-diagnostics"), result
    assert (root.parent / "show.rue").read_text(encoding="utf-8") == files["show.rue"]



def introduce_newtype_review_tests(process, directory):
    """PR 3485 review round 1: the unreachable-code note, the generic
    boundary, and edits that used to fail the check."""
    counter = [0]

    def run(files, extra=None, commit=True):
        counter[0] += 1
        name = "newtype-review-{}".format(counter[0])
        files = files if isinstance(files, dict) else {"main.rue": files}
        root = write_program(directory, name, files) / "main.rue"
        arguments = dict({"root": str(root), "name": "Id", "seeds": ["U.id"], "commit": commit}, **(extra or {}))
        return root, program_call(process, name, "introduce-newtype", arguments)

    def runs_the_same(files, extra=None):
        counter[0] += 1
        files = files if isinstance(files, dict) else {"main.rue": files}
        original = write_program(directory, "newtype-review-orig-{}".format(counter[0]), files) / "main.rue"
        expected = compile_and_run(process, "newtype-review-orig-run-{}".format(counter[0]), original)
        root, result = run(files, extra)
        assert result.get("committed") is True and result["newDiagnostics"] == [], result
        assert compile_and_run(process, "newtype-review-run-{}".format(counter[0]), root) == expected, root.read_text(encoding="utf-8")
        return root, result

    note = "Every function of this program that can be checked was"
    # B2: a retyped field is visible to other programs, whatever the number
    # of files. Code no root reaches is retyped and checked with the rest.
    files = {"main.rue": 'const model = @import("model.rue");\n\nfn main() -> i32 { let u = model.U { id: 3 }; @intCast(u.id) }\n',
             "model.rue": "pub struct U { id: u64 }\n",
             "tool.rue": 'const model = @import("model.rue");\n\nfn main() -> i32 { let u = model.U { id: 4 }; @intCast(u.id + 1) }\n'}
    root, result = runs_the_same(files)
    assert any(line.startswith(note) for line in result["behaviour"]), result
    source = ("struct U { id: u64 }\nstruct V { id: u64 }\n\nfn dead(u: U) -> u64 { u.id + 1 }\n\nfn dead_builds() -> U { U { id: 9 } }\n\n"
              "fn other(v: V) -> u64 { v.id }\n\nfn twice_v(v: V) -> u64 { other(v) + 1 }\n\nfn main() -> i32 { let u = U { id: 3 }; @intCast(u.id) }\n")
    root, result = runs_the_same(source)
    assert any(line.startswith(note) for line in result["behaviour"]), result
    # The reader and the builder of U, not the reader of V's same-named field
    # or its caller.
    names = [entry.split(" ")[-1] for entry in result["unreached"]["functions"]]
    assert names == ["dead", "dead_builds"], result["unreached"]
    text = root.read_text(encoding="utf-8")
    assert "{ u.id.value + 1 }" in text and "U { id: Id { value: 9 } }" in text and "fn other(v: V) -> u64 { v.id }" in text, text

    # B3: a generic parameter never joins; the value is unwrapped into it.
    source = "@copy\nstruct U { id: u64 }\n\nfn idt(comptime T: type, x: T) -> T { x }\n\nfn main() -> i32 { let u = U { id: 3 }; @intCast(idt(u64, u.id)) }\n"
    root, result = runs_the_same(source)
    text = root.read_text(encoding="utf-8")
    assert "fn idt(comptime T: type, x: T) -> T { x }" in text and "idt(u64, u.id.value)" in text, text

    # A call-based field chain and an `if` of two wrapped values.
    source = ("@copy\nstruct U { id: u64 }\n@copy\nstruct O { a: U }\n\nfn mk() -> O { O { a: U { id: 2 } } }\n\n"
              "fn main() -> i32 {\n    let a = U { id: 3 };\n    let b = U { id: 4 };\n    let c = true;\n"
              "    let same = (if c { a.id } else { b.id }) == a.id;\n    @intCast(mk().a.id + 1) + if same { 10 } else { 0 }\n}\n")
    root, result = runs_the_same(source)
    text = root.read_text(encoding="utf-8")
    assert "mk().a.id.value + 1" in text and "(if c { a.id } else { b.id }) == a.id;" in text, text

    # A plain variable passed inout to a retyped parameter cannot be wrapped.
    source = ("@copy\nstruct U { id: u64 }\n\nfn fill(inout x: u64) { x = 5; }\n\n"
              "fn main() -> i32 {\n    let mut u = U { id: 3 };\n    fill(inout u.id);\n    let mut z: u64 = 1;\n    fill(inout z);\n    @intCast(u.id + z)\n}\n")
    root, result = run(source)
    assert result.get("refused") == "needs-decision", result
    rows = decision_rows(result)
    assert rows[0][0] == 10 and "passed inout to a retyped parameter" in rows[0][3], rows

    # The type is public when another directory only wraps.
    files = {"main.rue": 'const model = @import("model.rue");\nconst make = @import("lib/make.rue");\n\nfn main() -> i32 { let u = make.one(); @intCast(u.id) }\n',
             "model.rue": "pub struct U { id: u64 }\n",
             "lib/make.rue": 'const model = @import("../model.rue");\n\npub fn one() -> model.U { model.U { id: 1 } }\n'}
    root, result = runs_the_same(files)
    assert "pub struct Id" in (root.parent / "model.rue").read_text(encoding="utf-8")

    # An item import is not a module binding: the module is imported.
    files = {"main.rue": 'const U = @import("model.rue").U;\n\nfn main() -> i32 { let u = U { id: 3 }; @intCast(u.id) }\n',
             "model.rue": "pub struct U { id: u64 }\n"}
    root, result = runs_the_same(files)
    assert 'const model = @import("model.rue");' in root.read_text(encoding="utf-8"), root.read_text(encoding="utf-8")

    # main's result is the exit code.
    root, result = run("fn main() -> i32 { 0 }\n", {"seeds": ["main"]})
    assert result.get("refused") == "bad-seed" and "exit code" in result["message"], result

    # A type declared in the root would make a library import the root.
    files = {"main.rue": 'const lib = @import("lib.rue");\n\npub struct U { id: u64 }\n\nfn main() -> i32 { let u = U { id: 3 }; @intCast(lib.twice(u.id)) }\n',
             "lib.rue": "pub fn twice(x: u64) -> u64 { x + x }\n"}
    root, result = run(files)
    assert result.get("refused") == "needs-decision" and "program root" in json.dumps(result["detail"]), result

    # A value inside a generic function's body is a decision.
    source = ("@copy\nstruct U { id: u64 }\n@copy\nstruct V { id: u64 }\n\nfn first(comptime T: type, x: T) -> u64 { let y: u64 = 1; y }\n\n"
              "fn put(comptime T: type, inout u: U) { u.id = 4; }\n\n"
              "fn main() -> i32 { let mut u = U { id: 3 }; put(V, inout u); @intCast(u.id + first(V, V { id: 1 })) }\n")
    root, result = run(source)
    assert result.get("refused") == "needs-decision" and "generic function" in json.dumps(result["detail"]), result

    # A plain variable passed `borrow` is wrapped (the callee only reads it);
    # `inout` stays a decision (tested above).
    source = ("@copy\nstruct U { id: u64 }\n\nfn rd(borrow x: u64) -> u64 { x }\n\n"
              "fn main() -> i32 {\n    let u = U { id: 3 };\n    let y: u64 = 4;\n    @intCast(rd(borrow u.id) + rd(borrow y))\n}\n")
    root, result = runs_the_same(source)
    assert "rd(borrow Id { value: y })" in root.read_text(encoding="utf-8"), root.read_text(encoding="utf-8")

    # A licence header that opens the file stays at the top.
    source = "// Licence: MIT.\n// Copyright the authors.\n\n@copy\nstruct U { id: u64 }\n\nfn main() -> i32 { let u = U { id: 3 }; @intCast(u.id) }\n"
    root, result = runs_the_same(source)
    assert root.read_text(encoding="utf-8").startswith("// Licence: MIT.\n// Copyright the authors.\n\n@copy\nstruct Id {"), root.read_text(encoding="utf-8")

    # Two structs named U: the field of a read on a temporary is found through
    # the type the compiler resolved, never guessed by name.
    files = {"main.rue": ('const a = @import("a.rue");\nconst b = @import("b.rue");\n\n'
                          "fn main() -> i32 { @intCast(a.mk().inner.id * 10 + b.mk().inner.id) }\n"),
             "a.rue": "pub struct U { id: u64 }\npub struct O { inner: U }\n\npub fn mk() -> O { O { inner: U { id: 2 } } }\n",
             "b.rue": "pub struct U { id: u64 }\npub struct O { inner: U }\n\npub fn mk() -> O { O { inner: U { id: 3 } } }\n"}
    root, result = runs_the_same(files, {"seeds": ["a.rue::U.id"]})
    text = root.read_text(encoding="utf-8")
    assert "a.mk().inner.id.value * 10 + b.mk().inner.id)" in text, text

    # Plain comments stay with the item below them; the new type goes above.
    source = "fn one() -> i32 { 1 }\n\n// Users.\n@copy\nstruct U { id: u64 }\n\nfn main() -> i32 { let u = U { id: 3 }; @intCast(u.id) + one() }\n"
    root, result = runs_the_same(source)
    assert "fn one() -> i32 { 1 }\n\n@copy\nstruct Id {\n    value: u64,\n}\n\n// Users.\n@copy\nstruct U" in root.read_text(encoding="utf-8"), root.read_text(encoding="utf-8")


def program_tool_tests():
    process = server()
    with tempfile.TemporaryDirectory(prefix="rue-mcp-program-") as directory:
        definition_tests(process, directory)
        rename_capture_tests(process, directory)
        unknowable_capture_tests(process, directory)
        member_capture_tests(process, directory)
        member_kind_tests(process, directory)
        moved_argument_capture_tests(process, directory)
        parameter_scope_capture_tests(process, directory)
        binding_identity_tests(process, directory)
        enum_rename_tests(process, directory)
        alias_qualifier_tests(process, directory)
        reused_check_dependency_tests(process, directory)
        deleted_dependency_tests(process, directory)
        foreign_file_tests(process, directory)
        unresolved_position_tests(process, directory)
        baseline_error_tests(process, directory)
        pattern_tests(process, directory)
        repeated_hole_tests(process, directory)
        precedence_tests(process, directory)
        bounded_edit_result_tests(process, directory)
        refused_diagnostics_tests(process, directory)
        path_round_trip_tests(directory)
        grouping_context_tests(process, directory)
        block_rewrite_tests(process, directory)
        rewrite_structure_tests(process, directory)
        edit_fault_tests(process, directory)
        argument_validation_tests(process, directory)
        alias_name_tests(process, directory)
        change_signature_tests(process, directory)
        change_signature_behaviour_tests(process, directory)
        introduce_enum_tests(process, directory)
        introduce_enum_review_tests(process, directory)
        introduce_enum_round2_tests(process, directory)
        introduce_enum_round3_tests(process, directory)
        introduce_newtype_tests(process, directory)
        introduce_newtype_review_tests(process, directory)
        std_copy_tests(directory)
        write_lifecycle_tests(directory)
    close(process)


def deep_nesting_test():
    """Source nested as deep as the compiler accepts does not end the server.

    An unoptimised build needs more than a thread's usual 2 MiB for it."""
    process = server()
    deep = "fn f(a: i32) -> i32 { a }\nfn main() -> i32 { " + "f(" * 240 + "0" + ")" * 240 + " }\n"
    result, text = edit_case(process, {"main.rue": deep}, [{"op": "patch", "handle": "f", "old": "a }", "new": "a + 1 }"}], commit=True)
    assert result["committed"] is True and "{ a + 1 }" in text, result
    close(process)


def panic_response_test():
    """A panicking request is answered with an error before the server exits."""
    process = server({"RUE_MCP_TEST_PANIC_TOOL": "find"})
    send(process, tool_call("panics", "find", {"root": "unused.rue", "rules": [{"pattern": "f()"}]}))
    response = receive_id(process, "panics")
    assert_rpc_error(response, -32603)
    assert "panicked" in response["error"]["message"], response
    process.stdin.close()
    assert process.wait(timeout=10) != 0
    process.stderr.read()


UNLISTED_OPTIONS = {"after", "before", "bind", "copies", "role", "path", "line", "column", "in", "kind", "terse", "exclude", "form", "lines", "makePub", "paths", "placeholder", "diff", "offset", "field", "keep", "fallback", "variants", "query", "allowUnchecked", "allowUnreached", "allowDropChange", "allowTypeChange", "includeStd", "unverified", "with", "verbose", "limit", "full", "sourceManifest", "preview", "target", "optimization"}


def listed_schema_tests(process):
    """The list leaves out the documented unlisted options and no other
    argument; what an argument's description alone says, it says in full."""
    send(process, request("listed-schemas", "tools/list"))
    tools = receive_id(process, "listed-schemas")["result"]["tools"]
    send(process, tool_call("help-all", "help", {}))
    every = assert_tool_views(receive_id(process, "help-all"))["tools"]
    # Every tool but one is listed; the unlisted one is served all the same.
    assert set(every) - {tool["name"] for tool in tools} == {"error-metadata"}, every
    unlisted = set()
    for entry in tools:
        send(process, tool_call("help-" + entry["name"], "help", {"tool": entry["name"]}))
        full = assert_tool_views(receive_id(process, "help-" + entry["name"]))["inputSchema"]
        listed, required = entry["inputSchema"], full.get("required", [])
        missing = set(full["properties"]) - set(listed["properties"])
        assert missing <= UNLISTED_OPTIONS and not missing & set(required), (entry["name"], missing)
        assert listed.get("required", []) == required and set(listed["properties"]) <= set(full["properties"]), entry
        unlisted |= missing
        for name, shown in listed["properties"].items():
            forms = full["properties"][name].get("anyOf", [full["properties"][name]])
            assert shown.get("type") in [form.get("type") for form in forms] or "enum" in shown, (entry["name"], name)
            if shown.get("items") == {}:
                # A list of objects: one line says what each must have.
                rows = forms[-1]["items"]
                for key in rows.get("required", []):
                    assert key in shown["description"], (entry["name"], name, key)
            else:
                assert "description" not in json.dumps(shown) or entry["name"] == "show", (entry["name"], shown)
    assert unlisted == UNLISTED_OPTIONS, UNLISTED_OPTIONS ^ unlisted


def agent_surface_tests():
    """The primer, the instructions, help, and the single-tool surface."""
    process = server()
    send(process, request("discover-agent", "server/discover"))
    discovered = receive_id(process, "discover-agent")["result"]
    assert "primer" in discovered["instructions"] and len(discovered["instructions"]) <= 600
    assert "resources" in discovered["capabilities"]
    send(process, tool_call("primer", "primer", {}))
    primer = receive_id(process, "primer")["result"]["content"][0]["text"]
    assert primer.startswith("# Rue for agents") and "no `::`" in primer and len(primer) <= 4200
    send(process, request("resources", "resources/list"))
    listed_result = receive_id(process, "resources")["result"]
    listed = listed_result["resources"]
    # Both resource results are CacheableResult in 2026-07-28.
    assert listed_result["ttlMs"] >= 0 and listed_result["cacheScope"] == "public", listed_result
    assert [resource["uri"] for resource in listed] == ["rue://primer"]
    send(process, request("resource", "resources/read", {"uri": "rue://primer"}))
    read = receive_id(process, "resource")["result"]
    assert read["contents"][0]["text"] == primer and read["cacheScope"] == "public" and read["ttlMs"] >= 0, read
    send(process, request("resource-missing", "resources/read", {"uri": "rue://nothing"}))
    assert_rpc_error(receive_id(process, "resource-missing"), -32602)
    # help returns the long description and the documented schema.
    send(process, tool_call("help", "help", {"tool": "rename"}))
    helped = assert_tool_views(receive_id(process, "help"))
    assert "unverified" in helped["inputSchema"]["properties"] and len(helped["description"]) > 100
    # Without a tool, help lists every tool with its required arguments.
    send(process, tool_call("help-all", "help", {}))
    usage = assert_tool_views(receive_id(process, "help-all"))["tools"]
    assert usage["rename"].startswith("(root, newName) ") and "help" in usage, usage
    assert "path+line+column" in usage["definition"] and "path+line+column" in usage["references"], usage
    # An argument error points at the tool's documentation.
    send(process, tool_call("see-help", "rename", {"root": "main.rue", "newName": 3}))
    response = receive_id(process, "see-help")
    assert_rpc_error(response, -32602)
    assert response["error"]["message"].endswith("; see help rename"), response
    # An added parameter with an unknown key is rejected by the schema.
    send(process, tool_call("any-of", "change-signature", {
        "root": "main.rue", "changes": [{"name": "f", "params": ["a", {"name": "b", "type": "i32", "default": "1", "kind": "x"}]}],
    }))
    response = receive_id(process, "any-of")
    assert_rpc_error(response, -32602)
    assert "unknown argument: arguments.changes[0].params[1].kind" in response["error"]["message"] and response["error"]["message"].endswith("; see help change-signature"), response
    send(process, tool_call("any-of-type", "change-signature", {
        "root": "main.rue", "changes": [{"name": "f", "params": [3]}],
    }))
    assert_rpc_error(receive_id(process, "any-of-type"), -32602)
    send(process, tool_call("see-help-unknown", "renmae", {}))
    response = receive_id(process, "see-help-unknown")
    assert response["error"]["message"] == "unknown tool: renmae; see help for the list", response
    # The listed schemas say how a target and new parameters are written, the
    # first once; and that nothing is written unasked.
    send(process, request("hints", "tools/list"))
    tools = receive_id(process, "hints")["result"]["tools"]
    listed = {tool["name"]: tool["inputSchema"]["properties"] for tool in tools}
    assert "E.Variant" in listed["show"]["handles"]["items"]["description"], listed["show"]
    assert "{name, type, default}" in listed["change-signature"]["changes"]["description"]
    assert "unless commit: true" in next(tool["description"] for tool in tools if tool["name"] == "edit")
    listed_schema_tests(process)
    close(process)

    single = server(extra_args=["--surface", "single"])
    send(single, request("single-tools", "tools/list"))
    tools = receive_id(single, "single-tools")["result"]["tools"]
    assert [tool["name"] for tool in tools] == ["rue"] and "rename" in tools[0]["inputSchema"]["properties"]["op"]["enum"]
    # The one tool routes compile and committing edits, so it must not claim
    # to be read-only, non-destructive or idempotent.
    annotations = tools[0]["annotations"]
    assert annotations["readOnlyHint"] is False, annotations
    assert annotations["destructiveHint"] is True, annotations
    assert annotations["idempotentHint"] is False, annotations
    send(single, tool_call("single-primer", "rue", {"op": "primer"}))
    assert receive_id(single, "single-primer")["result"]["content"][0]["text"] == primer
    send(single, tool_call("single-help", "rue", {"op": "help", "tool": "find"}))
    assert assert_tool_views(receive_id(single, "single-help"))["tool"] == "find"
    send(single, tool_call("single-bad", "rue", {"op": "explain-error", "code": "nope"}))
    assert_rpc_error(receive_id(single, "single-bad"), -32602)
    send(single, tool_call("single-bad-suffix", "rue", {"op": "explain-error", "code": "nope"}))
    response = receive_id(single, "single-bad-suffix")
    assert response["error"]["message"].endswith('; see {op: "help", tool: "explain-error"}'), response
    send(single, tool_call("single-no-op", "rue", {"op": 3}))
    response = receive_id(single, "single-no-op")
    assert_rpc_error(response, -32602)
    assert response["error"]["message"].endswith('see {op: "help"} for the list'), response
    # Only the listed tool is callable on the single surface.
    send(single, tool_call("single-direct", "find", {"root": "main.rue", "rules": []}))
    response = receive_id(single, "single-direct")
    assert_rpc_error(response, -32602)
    assert 'call it with {op: "find", ...}' in response["error"]["message"], response
    send(single, tool_call("single-unknown", "rue", {"op": "renmae"}))
    response = receive_id(single, "single-unknown")
    assert_rpc_error(response, -32602)
    assert response["error"]["message"].startswith("unknown op: renmae;"), response
    close(single)

def edit_case(process, files, ops, **extra):
    """Run one edit against a throwaway program and return (result, root file text)."""
    with tempfile.TemporaryDirectory() as directory:
        for name, text in files.items():
            path = pathlib.Path(directory) / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(text.encode("utf-8"))
        root = str(pathlib.Path(directory) / "main.rue")
        arguments = {"root": root, "ops": ops}
        arguments.update(extra)
        result, _ = handle_call(process, "edit", arguments)
        return result, pathlib.Path(root).read_bytes().decode("utf-8")


def raw_call(process, name, arguments):
    """The whole response, for a call the argument check refuses."""
    request_id = "{}-{}".format(name, next(HANDLE_CALLS))
    send(process, tool_call(request_id, name, arguments))
    return receive_id(process, request_id, timeout=60)


PATCH_MAIN = """const other = @import("other.rue");
const A: i32 = 1; const B: i32 = 2;

struct S {
    n: i32,

    // Adds.
    fn add(borrow self, max: i32) -> i32 {
        let sum = self.n + max; // the sum
        if sum == 3 {
            return sum;
        }
        sum
    }
}

fn main() -> i32 {
    let s = S { n: 1 };
    s.add(2) + A + B + other.three()
}
"""
PATCH_OTHER = """pub fn three() -> i32 { 3 }
"""


def patch_tests():
    """edit's patch: a snippet inside one declaration, checked as a whole."""
    process = server()
    program = {"main.rue": PATCH_MAIN, "other.rue": PATCH_OTHER}

    def patch(*ops, commit=True, files=program, **extra):
        return edit_case(process, files, [dict({"op": "patch"}, **op) for op in ops], commit=commit, **extra)

    # A line of input for a line of change, with edit's receipt.
    result, text = patch({"handle": "S.add", "old": "self.n + max", "new": "self.n - max"})
    assert result["committed"] is True and result["checked"] == "full", result
    assert result["behaviour"] == "may-change" and result["changes"] == [{"handle": "S.add", "change": "body"}], result
    assert text == PATCH_MAIN.replace("self.n + max", "self.n - max"), text
    result, text = patch({"handle": "S.add", "old": "self.n + max", "new": "self.n - max"}, commit=False)
    assert result["committed"] is False and text == PATCH_MAIN, result
    # Its comments are part of it, and changing one changes no behaviour.
    result, text = patch({"handle": "S.add", "old": "// Adds.", "new": "// Adds, or not."})
    assert result["behaviour"] == "unchanged" and result["changes"] == [{"handle": "S.add", "change": "layout-only"}], result
    assert "    // Adds, or not.\n    fn add" in text, text
    # After and before a snippet.
    result, text = patch({"handle": "S.add", "after": "let sum = self.n + max;", "new": "let more = sum + 1;"},
                         {"handle": "S.add", "before": "if sum == 3", "new": "let most = more + 1;"},
                         {"handle": "main", "after": "s.add(", "new": "1 + "})
    assert "// the sum\n        let more = sum + 1;\n        let most = more + 1;\n        if sum" in text, (result, text)
    assert "s.add(1 + 2)" in text, text

    # Only the named declaration is searched; a bad snippet says where to look.
    result, text = patch({"handle": "main", "old": "self.n + max", "new": "0"})
    assert result["refused"] == "no-match" and "nearest" not in result.get("detail", {}), result
    result, text = patch({"handle": "S.add", "old": "let sum = self.n * max;", "new": "0"})
    assert result["refused"] == "no-match" and result["detail"]["nearest"] == {
        "line": 9, "text": "let sum = self.n + max; // the sum", "snippet": "let sum = self.n * max;"}, result
    result, text = patch({"handle": "S.add", "old": "sum", "new": "total"})
    assert result["refused"] == "ambiguous" and result["detail"]["matches"] == 5, result
    assert [line for line, _ in result["detail"]["lines"]] == [9, 9, 10, 11, 13], result
    result, text = patch({"handle": "S.add", "old": "sum", "new": "total", "count": 5})
    assert result["committed"] is True and "sum" not in text and "// the total" in text, (result, text)
    many = {"main.rue": "fn main() -> i32 {\n    let mut x = 0;\n" + "    x += 1; // " + "long " * 100 + "\n" + "    x += 1;\n" * 400 + "    x\n}\n"}
    result, text = patch({"handle": "main", "old": "x += 1;", "new": "x += 2;"}, files=many)
    assert result["detail"]["matches"] == 401 and len(json.dumps(result)) < 1000, len(json.dumps(result))

    # The declaration must stay one of the same kind and name.
    for op, reason in [
        ({"handle": "S.add", "old": "fn add", "new": "fn plus"}, "use-rename"),
        ({"handle": "S.add", "old": "if sum == 3 {", "new": "if sum == 3 {{"}, "bad-rewrite"),
        ({"handle": "S.add", "old": "        sum\n    }", "new": "        sum\n    }\n    fn more() {}"}, "bad-rewrite"),
        ({"handle": "main", "after": "other.three()\n}", "new": "fn more() {}"}, "bad-rewrite"),
        ({"handle": "A", "old": "const A: i32 = 1;", "new": "fn A() -> i32 { 1 }"}, "bad-rewrite"),
        ({"handle": "S.n", "old": "n", "new": "m"}, "unsupported"),
        ({"handle": "S.add", "old": "sum\n    }", "new": "true\n    }"}, "new-diagnostics"),
    ]:
        result, text = patch(op)
        assert result.get("refused") == reason and text == PATCH_MAIN, (op, result)
    for op in [{"handle": "main", "old": "s", "new": "s"}, {"handle": "main", "old": " ", "new": "s"},
               {"handle": "main", "new": "s"}, {"handle": "main", "old": "A", "after": "B", "new": "s"},
               {"handle": "main", "after": "A", "new": " "}]:
        result, text = patch(op)
        assert result.get("refused") == "bad-arguments", (op, result)
    for op in [{"handle": "main", "old": "A", "new": "B", "bogus": 1}, {"handle": "main", "old": "A", "new": "B", "count": 0},
               {"handle": "main", "old": 1, "new": "B"}]:
        response = raw_call(process, "edit", {"root": "main.rue", "ops": [dict(op, op="patch")]})
        assert_rpc_error(response, -32602)
    result, text = patch({"handle": "main", "old": "A", "new": "B", "source": "x"})
    assert result.get("refused") == "bad-arguments", result

    # Ops of one transaction find their snippets in the text before it, may
    # each be half of a change, and mix with the others.
    result, text = patch({"handle": "S.add", "old": "if sum == 3 {", "new": "if sum == 3 { if sum > 2 {"},
                         {"handle": "S.add", "old": "return sum;", "new": "return 4; }"})
    assert result["committed"] is True and "if sum > 2 {" in text, (result, text)
    result, text = patch({"handle": "S", "old": "n: i32,", "new": "n: i32,\n    m: i32,"},
                         {"handle": "main", "old": "n: 1", "new": "n: 1, m: 2"},
                         {"op": "replace-body", "handle": "S.add", "body": "{ self.n + self.m + max }"})
    assert result["committed"] is True, result
    assert result["changes"] == [{"handle": "S.add", "change": "body"}, {"handle": "S", "change": "signature"},
                                 {"handle": "main", "change": "body"}], result
    # A neighbour inserted right behind the patched declaration is not in it.
    result, text = patch({"handle": "S.add", "old": "self.n", "new": "self.n * 2"},
                         {"op": "insert", "after": "S.add", "source": "fn zero() -> i32 { 0 }"}, allowUnreached=True)
    assert result["committed"] is True and "fn zero()" in text, (result, text)
    result, text = patch({"handle": "A", "old": "1;", "new": "1; // one"})
    assert result["committed"] is True and "const A: i32 = 1; // one\nconst B: i32 = 2;" in text, (result, text)
    for other in [{"handle": "S.add", "old": "max; // the sum", "new": "max;"},
                  {"op": "replace-body", "handle": "S.add", "body": "{ 0 }"}, {"op": "delete", "handle": "S.add"}]:
        result, text = patch({"handle": "S.add", "old": "self.n + max", "new": ""}, other)
        assert result["refused"] == "overlap" and text == PATCH_MAIN, (other, result)
    # A patch that empties the end of a declaration is not a delete.
    result, text = patch({"handle": "main", "old": " + other.three()", "new": ""},
                         {"op": "insert", "module": "main.rue", "source": "fn z() -> i32 { 1 }"}, allowUnreached=True)
    assert result["committed"] is True and text.endswith("s.add(2) + A + B\n}\n\nfn z() -> i32 { 1 }\n"), (result, text)

    # The first line of an indented declaration goes, and the rest stays put;
    # so does the only statement of a body, or a line at its end.
    result, text = patch({"handle": "S.add", "old": "// Adds.", "new": ""})
    assert result["behaviour"] == "unchanged" and text == PATCH_MAIN.replace("    // Adds.\n", ""), (result, text)
    lines = {"main.rue": "struct S {\n    // One.\n    // Two.\n    fn m() -> i32 {\n        let _ = 1;\n    // End.\n        2\n    }\n\n    fn u() {\n        S.m();\n    }\n}\nfn main() -> i32 { S.u(); S.m() }\n"}
    for handle, old, gone in [("S.m", "// One.", "    // One.\n"), ("S.m", "// One.\n// Two.", "    // One.\n    // Two.\n"),
                              ("S.m", "// End.", "    // End.\n"), ("S.u", "S.m();", "        S.m();\n")]:
        result, text = patch({"handle": handle, "old": old, "new": ""}, files=lines)
        assert result["committed"] is True and text == lines["main.rue"].replace(gone, ""), (old, result, text)
    result, text = patch({"handle": "S.m", "old": "2\n    }", "new": ""}, files=lines)
    assert result["refused"] == "bad-rewrite" and text == lines["main.rue"], result
    # Text within a line goes in as given; none goes outside the declaration.
    result, text = patch({"handle": "S.add", "after": "max: i32", "new": ", by: i32"}, {"handle": "main", "after": "s.add(2", "new": ", 3"})
    assert "max: i32, by: i32)" in text and "s.add(2, 3)" in text, (result, text)
    for op in [{"handle": "S.add", "after": "sum\n    }", "new": "// after"}, {"handle": "B", "before": "const B", "new": "// b"}]:
        result, text = patch(op)
        assert result["refused"] == "bad-rewrite" and "outside the declaration" in result["message"] and text == PATCH_MAIN, (op, result)
    # A type's own patch is in the receipt beside its method's.
    noted = {"main.rue": PATCH_MAIN.replace("    n: i32,\n", "    n: i32, // count\n"), "other.rue": PATCH_OTHER}
    result, text = patch({"handle": "S", "old": "// count", "new": "// the count"}, {"handle": "S.add", "old": "self.n + max", "new": "max"}, files=noted)
    assert {"handle": "S", "change": "layout-only"} in result["changes"] and {"handle": "S.add", "change": "body"} in result["changes"], result
    result, text = patch({"handle": "S", "old": "self.n + max", "new": "max"})
    assert result["changes"] == [{"handle": "S.add", "change": "body"}], result
    # One snippet that changed code and words of comments or strings says so.
    result, text = patch({"handle": "S.add", "old": "sum", "new": "total", "count": 5})
    assert result["matched"] == [{"op": 0, "code": 4, "strings": 0, "comments": 1}], result
    result, text = patch({"handle": "S.add", "old": "self.n", "new": "0"})
    assert "matched" not in result, result
    response = raw_call(process, "edit", {"root": "main.rue", "ops": [{"op": "patch", "handle": "main", "old": "A", "new": "B", "count": 0}]})
    assert "must be at least 1" in response["error"]["message"], response

    # Never the standard library.
    with tempfile.TemporaryDirectory() as directory:
        root = str(write_program(directory, "p", {
            "main.rue": "const std = @import(\"std\");\nfn main() -> i32 { std.option.Option(i32).Some(1).unwrap_or(2) }\n"}) / "main.rue")
        outline, _ = handle_call(process, "outline", {"root": root, "includeStd": True, "kind": "fn", "name": "*::*"})
        handle = next(row[0] for rows in outline["modules"].values() for row in rows)
        result, _ = handle_call(process, "edit", {"root": root, "commit": True, "ops": [
            {"op": "patch", "handle": handle, "old": "fn", "new": "pub fn"}]})
        assert result["refused"] == "standard-library", (handle, result)
    close(process)


FIELD_MODEL = """const NONE_YET: u64 = 7;
pub const START: u64 = 5;
pub fn zero() -> u64 { 0 }

pub struct Car {
    id: u64,
    // Litres.
    fuel: u64,

    fn new(id: u64) -> Self {
        Self { id: id, fuel: 1 }
    }

    fn refuelled(borrow self) -> Car {
        Car { id: self.id, fuel: self.fuel + 1 }
    }
}

pub struct Box { car: Car, fuel: u64 }
"""
FIELD_MAIN = """const model = @import("model.rue");
const Auto = model.Car;

struct Car { id: u64 }

fn sum(borrow car: model.Car) -> u64 { car.id + car.fuel }

fn main() -> i32 {
    let other = Car { id: 1 };
    let alias = Auto { id: 2, fuel: 3 };
    let nested = model.Box {
        car: model.Car {
            id: 4,
            fuel: 5,
        },
        fuel: 6,
    };
    let backwards = model.Car { fuel: 1, id: 2 };
    let made = model.Car.new(1);
    let more = made.refuelled();
    if sum(borrow alias) + sum(borrow nested.car) + nested.fuel + sum(borrow backwards) + sum(borrow more) + other.id == 27 {
        27
    } else {
        1
    }
}

test "a car" {
    let car = Auto { id: 1, fuel: 2 };
    @assert(sum(borrow car) == 3);
}
"""


def run_on_files(process, tool, files, arguments, commit=True):
    """Run an editing tool on a program of its own: the result, and the files after it.

    A refusal or a dry run must leave them alone, and a commit must be clean."""
    files = files if isinstance(files, dict) else {"main.rue": files}
    with tempfile.TemporaryDirectory() as directory:
        base = pathlib.Path(directory)
        for name, text in files.items():
            (base / name).parent.mkdir(parents=True, exist_ok=True)
            (base / name).write_bytes(text.encode())
        root = str(base / "main.rue")
        result, _ = handle_call(process, tool, dict({"root": root}, **({} if tool in ("find", "references") else {"commit": commit}), **arguments))
        after = {name: (base / name).read_bytes().decode() for name in files}
        if not commit or "refused" in result:
            assert after == files, (arguments, result)
        else:
            # The caller says so where the program has errors the tool sees.
            allowed = arguments.get("allowUnchecked") or (arguments.get("allowUnreached") and "unchecked" in result)
            assert result["committed"] is True and result["checked"] == ("partial" if allowed else "full"), result
            assert result["newDiagnostics"] == [], result
        return result, after if len(files) > 1 else after["main.rue"]


# Every type name the compiler defines, and what holds only those.
BUILTIN_NAMES = ["i8", "i16", "i32", "i64", "u8", "u16", "u32", "u64", "usize", "isize", "f32", "f64", "bool", "()", "str", "Str(8)"]
BUILTIN_TYPES = BUILTIN_NAMES + ["[usize; 2]", "[[str; 2]; 3]", "[Str(8); 1]", "ptr const usize", "ptr mut D", "fn(usize, D) -> str", "Option(usize)", "Option(str)",
                                 "Option([usize; 2])", "Index", "Plain", "Choice", "Pair(usize)", "Pair(Plain)"]
DROPPED_TYPES = ["D", "[D; 2]", "Option(D)", "Alias", "Holds", "Maybe", "Pair(D)", "[Holds; 1]"]
BUILTIN_PRELUDE = """const std = @import("std");
const Option = std.option.Option;

const Index = i64;

struct Plain { n: usize, s: str, w: [isize; 2], t: Str(8), o: Option(usize) }

enum Choice { None, Some(usize, str), Other(Plain) }

struct D { n: usize }

drop fn D(self) { @dbg(1); }

const Alias = D;

struct Holds { n: usize, d: D }

enum Maybe { None, Some(str, Holds) }

fn Pair(comptime T: type) -> type { struct { a: T, n: usize } }

fn Number() -> type { i64 }

enum Counted { None, Some(Number()) }

"""


def destructor_type_tests():
    """Which types have or hold a destructor: none of the compiler's own do."""
    process = server()

    def parameters(types):
        return ", ".join(f"p{index}: {written}" for index, written in enumerate(types))

    def flagged(types, add, allowed=None):
        """The parameters of these types that are said to drop something."""
        source = BUILTIN_PRELUDE + f"fn f({'' if add else parameters(types)}) -> i32 {{ 0 }}\n\nfn main() -> i32 {{ 0 }}\n"
        names = [f"p{index}" for index in range(len(types))]
        change = {"name": "f", "params": [{"name": name, "type": written, "default": "0"} for name, written in zip(names, types)]} if add else {
            "name": "f", "params": [], "remove": names}
        result, _ = run_on_files(process, "change-signature", source, {"changes": [change]}, commit=False)
        if result.get("refused") == "needs-decision":
            return result["detail"]["count"]
        assert "refused" not in result and result["newDiagnostics"] == [], result
        return int(result.get("behaviourChanged", False))

    for add in (False, True):
        for written in BUILTIN_TYPES:
            assert flagged([written], add) == 0, (add, written)
        for written in DROPPED_TYPES:
            assert flagged([written], add) == 1, (add, written)
    assert flagged(BUILTIN_TYPES + DROPPED_TYPES, False) == len(DROPPED_TYPES)
    # Only the compiler can tell what these are.
    for written in ["Number()", "Counted", "[Number(); 2]"]:
        assert flagged([written], False) == 0, written
    for field, expected in [("n: i32", None), ("n: D", "`D` has a destructor")]:
        method = BUILTIN_PRELUDE + f"struct S {{\n    {field},\n\n    fn m(borrow self, other: Self) -> i32 {{ 0 }}\n}}\n\nfn main() -> i32 {{ 0 }}\n"
        result, _ = run_on_files(process, "change-signature", method, {"changes": [{"name": "S.m", "params": [], "remove": ["other"]}]}, commit=False)
        assert expected in result["detail"]["sites"][0] if expected else "refused" not in result, result

    # A field of such a type is dropped without a word. None is a function.
    for written in [written for written in BUILTIN_TYPES if not written.startswith("fn")]:
        source = BUILTIN_PRELUDE + f"struct S {{ a: i32, gone: {written} }}\n\nfn main() -> i32 {{ 0 }}\n"
        result, after = run_on_files(process, "remove-field", source, {"field": "S.gone"})
        assert "refused" not in result and not result.get("behaviourChanged") and "gone" not in after, (written, result)

    # Reordered and added beside others, at calls.
    calls = BUILTIN_PRELUDE + """fn g(w: i32, n: usize, label: str) -> i32 { w }

fn main() -> i32 {
    let k: usize = 3;
    g(1, k, "x")
}
"""
    count = {"name": "count", "type": "usize", "default": "4"}
    for params, remove, call in [(["w", "label"], ["n"], 'g(1, "x")'), (["w", "n"], ["label"], "g(1, k)"), (["label", "n", "w"], [], 'g("x", k, 1)'),
                                 (["w", count, "n", "label"], [], 'g(1, 4, k, "x")')]:
        result, after = run_on_files(process, "change-signature", calls, {"changes": [{"name": "g", "params": params, "remove": remove}]})
        assert "refused" not in result and "behaviour" not in result and call in after, (params, result)


# The example programs the corpus test reads. The two large ones take longer
# than a premerge test may.
CORPUS = ["harbor", "gazette"]


def destructor_corpus_tests(programs=None):
    """No parameter or field of the example programs whose type is only the
    compiler's own is said to have a destructor."""
    own = re.compile(r"(?:\[+)?(?:" + "|".join(re.escape(name) for name in BUILTIN_NAMES) + r")(?:; *\w+\])*")
    process = server()
    for program in programs or CORPUS:
        with tempfile.TemporaryDirectory() as directory:
            base = pathlib.Path(directory) / program
            shutil.copytree(pathlib.Path(os.environ["RUE_EXAMPLES"]) / program, base)
            changes, seen = [], 0
            for path in sorted(base.rglob("*.rue")):
                text = path.read_text()
                fields = {written for written in re.findall(r"^    (?:pub )?\w+: ([^,\n]+),$", text, re.M) if own.fullmatch(written)}
                if fields:
                    path.write_text(text + "\nfn zz_fields() -> i32 { 0 }\n")
                    changes.append({"name": f"{path.relative_to(base)}::zz_fields", "params": [
                        {"name": f"p{index}", "type": written, "default": "0"} for index, written in enumerate(sorted(fields))]})
                for name, listed in re.findall(r"^(?:pub )?fn (\w+)\(([^()]*)\)", text, re.M):
                    listed = [(entry.split(":")[0].split()[-1], entry.split(":", 1)[1].strip()) for entry in listed.split(",") if ":" in entry]
                    gone = [parameter for parameter, written in listed if own.fullmatch(written)]
                    if gone and name != "main":
                        changes.append({"name": f"{path.relative_to(base)}::{name}", "params": [parameter for parameter, _ in listed if parameter not in gone], "remove": gone})
                        seen += len(gone)
            assert seen > 50 and len(changes) > 50, (program, seen)
            # Leave out what is refused by name: functions used as values, and
            # those in files the program does not import.
            while True:
                result, _ = handle_call(process, "change-signature", {"root": str(base / "main.rue"), "unverified": "include", "changes": changes})
                if result.get("refused") not in ("function-reference", "not-found"):
                    break
                name = re.search(r"`([^`]+)`", result["message"]).group(1)
                module = name.split("::")[0] + "::" if result["refused"] == "not-found" else name
                left = [change for change in changes if not (change["name"] + " ").startswith(module) and not name.endswith(change["name"])]
                assert len(left) < len(changes), (name, result)
                changes = left
            assert len(changes) > 50 and "refused" not in result and not result.get("behaviourChanged"), (program, len(changes), result)


SIGNATURE_MAIN = """const a = @import("sys_a.rue");
const b = @import("sys_b.rue");
const model = @import("model.rue");
const other = @import("other.rue");
const short = a.evaluate;

fn unreached(comptime T: type, w: i32) -> i32 {
    short(w) + a.evaluate(w)
}

fn run(w: i32) -> i32 {
    let limit: i32 = 7;
    short(w) + b.evaluate(a.evaluate(w)) + other.evaluate(w) + limit
}

test "the first system" {
    let seven: i32 = 7;
    @assert(a.evaluate(1) + seven == 12);
}

fn main() -> i32 {
    run(1)
}
"""
SIGNATURE_A = """const model = @import("model.rue");

pub fn evaluate(w: i32) -> i32 {
    w + 4
}

fn render(comptime T: type) -> i32 {
    evaluate(2)
}
"""
SIGNATURE_OTHER = """pub fn evaluate(w: i32) -> i32 {
    w
}

fn local() -> i32 {
    evaluate(1)
}
"""
SIGNATURE_PROGRAM = {
    "main.rue": SIGNATURE_MAIN,
    "sys_a.rue": SIGNATURE_A,
    "sys_b.rue": SIGNATURE_A.replace("w + 4", "w * 3"),
    "other.rue": SIGNATURE_OTHER,
    "model.rue": "pub struct Settings { limit: i32 }\n\npub fn defaults() -> Settings { Settings { limit: 16 } }\n\npub const LIMIT: i32 = 16;\n\nconst HIDDEN: i32 = 1;\n\npub fn hidden(w: i32) -> i32 { w + HIDDEN }\n",
}


def signature_tests():
    """change-signature over many functions, with arguments chosen call by call."""
    process = server()

    def change(files, *changes, commit=True, **extra):
        return run_on_files(process, "change-signature", files, dict({"changes": list(changes)}, **extra), commit)

    def one(files, name, params, commit=True, remove=None, **extra):
        entry = {"name": name, "params": params}
        if remove:
            entry["remove"] = remove
        return change(files, entry, commit=commit, **extra)

    def refused(outcome, reason):
        result = outcome[0]
        assert result.get("refused") == reason, result
        detail = result.get("detail") or {}
        return dict(detail if isinstance(detail, dict) else {"at": detail}, message=result["message"])

    def added(default="0", name="x", type_name="i32", **extra):
        return dict({"name": name, "type": type_name, "default": default}, **extra)

    program = SIGNATURE_PROGRAM
    settings = added("model.defaults()", "settings", "model.Settings", mode="borrow")
    # Calls in generic functions that nothing calls, found by the written path,
    # an alias included; a function of the same name elsewhere is not one.
    glob = {"name": "sys_*.rue::evaluate", "params": ["w", settings]}
    detail = refused(change(program, glob), "unverified-sites")
    assert detail["count"] == 4 and detail["calls"] == 4 and "these 2 functions" in detail["message"], detail
    assert {path.rsplit("/")[-1]: [row[0] for row in rows] for path, rows in detail["sites"].items()} == {
        "main.rue": [8, 8], "sys_a.rue": [8], "sys_b.rue": [8]}, detail
    assert [row[-1] for rows in detail["sites"].values() for row in rows] == ["unanalysed"] * 4, detail

    # Both functions and every call, nested ones and the alias's included,
    # from one call with one check.
    result, after = change(program, glob, unverified="include")
    assert result["functions"] == 2 and result["calls"] == 8 and result["includedUnverified"] == 4, result
    assert result["matched"] == [{"name": "sys_*.rue::evaluate", "functions": 2}], result
    assert result["changed"] == [{"name": "sys_a.rue::evaluate", "calls": 6}, {"name": "sys_b.rue::evaluate", "calls": 2}], result
    assert any("evaluated at each call it is passed at (8)" in note for note in result["behaviour"]), result
    assert any(note.startswith("4 calls changed in code the compiler could not check") for note in result["behaviour"]), result
    passed = "borrow model.defaults()"
    main = after["main.rue"]
    assert f"short(w, {passed}) + a.evaluate(w, {passed})\n" in main, main
    assert f"short(w, {passed}) + b.evaluate(a.evaluate(w, {passed}), {passed}) + other.evaluate(w) + limit" in main, main
    assert "pub fn evaluate(w: i32, borrow settings: model.Settings) -> i32 {" in after["sys_b.rue"], after
    assert f"    evaluate(2, {passed})" in after["sys_a.rue"] and after["other.rue"] == program["other.rue"], after
    after_all = after
    # A list of names means the same.
    listed = {"name": ["sys_a.rue::evaluate", "sys_b.rue::evaluate", "sys_*.rue::evaluate"], "params": ["w", settings]}
    assert change(program, listed, unverified="include")[1] == after
    # skip leaves the calls the compiler did not resolve, and says where.
    result, after = change(program, glob, unverified="skip")
    assert result["calls"] == 4 and result["possiblyAffected"]["count"] == 4 and "includedUnverified" not in result, result
    assert any(row.endswith(":8:5 unreached") for row in result["possiblyAffected"]["sites"]), result
    assert "    short(w) + a.evaluate(w)\n" in after["main.rue"] and "    evaluate(2)\n" in after["sys_a.rue"], after
    assert "possiblyAffected" not in change(program, glob, unverified="include")[0]
    # What nothing calls is resolved like the rest if it is not generic.
    plain = {name: text.replace("comptime T: type, ", "").replace("comptime T: type", "") for name, text in program.items()}
    result, text = change(plain, glob)
    assert result["calls"] == 8 and "includedUnverified" not in result and not any("could not check" in note for note in result["behaviour"]), result
    assert text == {name: text.replace("comptime T: type, ", "").replace("comptime T: type", "") for name, text in after_all.items()}, text

    # Names that match nothing, or nothing that can change.
    assert "`nope_*.rue::evaluate`" in refused(one(program, "nope_*.rue::evaluate", ["w"]), "no-such-function")["message"]
    refused(one(program, "sys_*.rue", ["w"]), "bad-arguments")
    refused(one(program, "model.rue::Settings", ["w"]), "not-a-function")
    refused(one(program, "model.rue::Set*", ["w"]), "no-such-function")
    detail = refused(one(program, "*.rue::*", ["w"], unverified="include"), "unknown-parameter")
    assert detail["parameters"] == [], detail
    twice = refused(change(program, glob, {"name": "sys_a.rue::evaluate", "params": ["w"]}), "duplicate-change")
    assert "changes[0] and changes[1]" in twice["message"], twice
    refused(one(program, "sys_a.rue::evaluate", ["w", "w"]), "duplicate-parameter")
    refused(one(program, "sys_a.rue::evaluate", ["w", added(name="w")]), "duplicate-parameter")
    refused(one(program, "sys_a.rue::evaluate", ["w"], remove=["w"]), "bad-arguments")
    refused(one(program, "sys_a.rue::evaluate", ["w"], remove=["q"]), "unknown-parameter")
    assert "`w` of `sys_a.rue::evaluate`" in refused(one(program, "sys_a.rue::evaluate", []), "missing-parameter")["message"]

    # Another argument for the calls in some places: the last entry that
    # matches wins, and one that matches no call is a mistake.
    limit = added("model.LIMIT", "limit", sites=[
        {"in": "main.rue::*", "value": "limit"},
        {"in": "main.rue::test the first system", "value": "seven"},
        {"in": "main.rue::unreached", "value": "w"},
    ])
    result, after = one(program, "sys_*.rue::evaluate", ["w", limit], unverified="include")
    main = after["main.rue"]
    assert result["selected"] == 6 and result["calls"] == 8, result
    assert "short(w, w) + a.evaluate(w, w)" in main and "short(w, limit) + b.evaluate(a.evaluate(w, limit), limit)" in main, main
    assert "@assert(a.evaluate(1, seven) + seven == 12);" in main and "evaluate(2, model.LIMIT)" in after["sys_b.rue"], after
    # Neither a variable nor a constant costs anything to read.
    assert [note for note in result["behaviour"] if "evaluated at" in note] == [], result
    nowhere = dict(limit, sites=[{"in": "main", "value": "0"}])
    detail = refused(one(program, "sys_a.rue::evaluate", ["w", nowhere], unverified="skip"), "no-such-site")
    assert detail["calls"]["count"] == 3 and "`main`" in detail["message"], detail

    # The default is written as in the function's module. Where a local hides
    # the import's name, or a name there is private, the caller decides.
    hiding = dict(program, **{"main.rue": SIGNATURE_MAIN.replace("let limit: i32 = 7;", "let limit: i32 = 7;\n    let model: i32 = 0;").replace("+ limit", "+ limit + model")})
    detail = refused(one(hiding, "sys_a.rue::evaluate", ["w", settings], unverified="include"), "needs-decision")
    assert detail["count"] == 2 and all("`model` is the local declared on line 13" in row["reason"] for row in detail["sites"]), detail
    assert detail["sites"][0]["parameter"] == "settings" and detail["sites"][0]["site"].endswith(":14 run"), detail
    home = {"main.rue": "const m = @import(\"m.rue\");\n\nfn main() -> i32 {\n    m.f(1)\n}\n",
            "m.rue": "pub const ONE: i32 = 1;\nconst TWO: i32 = 2;\n\npub fn three() -> i32 { 1 + 2 }\n\npub fn f(w: i32) -> i32 {\n    if w > 3 { w } else { f(w + 1) }\n}\n"}
    result, after = one(home, "m.rue::f", ["w", added("three() + m.ONE")])
    assert "m.f(1, m.three() + m.ONE)" in after["main.rue"] and "f(w + 1, three() + ONE)" in after["m.rue"], after
    # A private one is in reach of the files of its directory.
    result, after = one(home, "m.rue::f", ["w", added("TWO")])
    assert "m.f(1, m.TWO)" in after["main.rue"] and "f(w + 1, TWO)" in after["m.rue"], after
    # In a recursive call the new parameter hides the constant it is named for.
    detail = refused(one(home, "m.rue::f", ["w", added("ONE", name="ONE")]), "needs-decision")
    assert detail["count"] == 1 and "`ONE` is a parameter being added here" in detail["sites"][0]["reason"], detail
    # A name that module does not declare is the caller's.
    result, after = one(home, "m.rue::f", ["w", added("w")], commit=False)
    detail = refused((result, after), "needs-decision")
    assert any("'w'" in line for line in detail["newDiagnostics"]), detail
    callers = {"main.rue": "const k: i32 = 5;\n\nfn f(a: i32) -> i32 { a }\n\nfn one(k: i32) -> i32 { f(k) }\n\nfn two() -> i32 {\n    let k2: i32 = 1;\n    f(k2)\n}\n\nfn main() -> i32 { one(1) + two() }\n"}
    assert "`k` is the local" in str(refused(one(callers, "f", ["a", added("k")]), "needs-decision")["sites"])

    # Modes, as Rue writes them at each end.
    modes = {"main.rue": "struct Log { n: i32 }\n\nstruct T {\n    v: i32,\n\n    fn add(borrow self) -> i32 {\n        self.v\n    }\n}\n\nfn step(a: i32) -> i32 { a }\n\nfn main() -> i32 {\n    let mut log = Log { n: 0 };\n    let t = T { v: 1 };\n    log.n = log.n + 1;\n    step(2) + t.add() + log.n\n}\n"}
    result, after = change(modes,
        {"name": "step", "params": [added("log", "log", "Log", mode="inout"), "a"]},
        {"name": "T.add", "params": [added("log", "log", "Log", mode="borrow"), added("3", "by")]})
    assert "fn step(inout log: Log, a: i32) -> i32 { a }" in after and "fn add(borrow self, borrow log: Log, by: i32) -> i32 {" in after, after
    assert "step(inout log, 2) + t.add(borrow log, 3) + log.n" in after, after
    assert "behaviour" not in result, result
    refused(one(modes, "step", ["a", added("Log { n: 0 }", "log", "Log", mode="inout")]), "bad-arguments")
    for bad in [added(name="borrow log"), added(type_name="borrow i32"), added("borrow log"), added("1, 2"), added("1 // one")]:
        refused(one(modes, "step", ["a", bad]), "bad-arguments")
    # A method's other callers are known only by their value's type.
    unknown = {"main.rue": modes["main.rue"] + "\nfn lost(comptime K: type, t: T) -> i32 {\n    t.add()\n}\n"}
    for policy in ("include", "skip"):
        result, after = one(unknown, "T.add", [added()], unverified=policy)
        assert result["possiblyAffected"]["sites"][0].endswith(" lost") and "    t.add()\n" in after, (result, after)
    detail = refused(one(unknown, "T.add", [added()]), "unverified-sites")
    assert detail["count"] == 1 and detail["calls"] == 0, detail

    # So with a receiver that is no name, and a parameter called like the function.
    for lost in ["make().add()", "T { v: 1 }.add()"]:
        unknown = {"main.rue": modes["main.rue"] + f"\nfn make() -> T {{ T {{ v: 1 }} }}\n\nfn lost(comptime K: type) -> i32 {{\n    {lost}\n}}\n"}
        result, after = one(unknown, "T.add", [added()], unverified="include")
        assert result["possiblyAffected"]["sites"][0].endswith(" lost") and f"    {lost}\n" in after, (result, after)
    unknown = {"main.rue": modes["main.rue"] + "\nfn lost(comptime K: type, step: fn(i32) -> i32) -> i32 {\n    step(1)\n}\n"}
    result, after = one(unknown, "step", ["a", added()], unverified="include")
    assert result["possiblyAffected"]["sites"][0].endswith(" lost") and "    step(1)\n" in after and "step(2, 0)" in after, (result, after)

    # A new parameter may not take over a constant that the body reads.
    reads = {"main.rue": "const LIMIT: i32 = 5;\n\nfn f(a: i32) -> i32 { a + LIMIT }\n\nfn main() -> i32 { f(1) }\n"}
    result = refused(one(reads, "f", ["a", {"name": "LIMIT", "type": "i32", "default": "0"}]), "capture")
    assert result["count"] == 1, result

    # A name moved inside a nested changed call still may not be captured.
    nested = {"main.rue": "const K: i32 = 10;\n\nfn size() -> i32 { 3 }\n\nfn g(a: i32, b: i32) -> i32 { a - b }\n\nfn f(a: i32) -> i32 {\n    g(g(a, size()), 1)\n}\n\nfn main() -> i32 { f(9) }\n"}
    result, after = change(nested, {"name": "g", "params": ["b", "a", added("2", "c")]})
    assert "g(1, g(size(), a, 2), 2)" in after and "fn g(b: i32, a: i32, c: i32)" in after, after
    assert result["behaviour"] == ["2 call sites move an argument that is not a literal, name or field path past another; its evaluation order changes"], result
    reads = {"main.rue": "fn one() -> i32 { 1 }\n\nfn two() -> i32 { 2 }\n\nfn g(a: i32, b: fn() -> i32) -> i32 { a - b() }\n\nfn f(a: i32) -> i32 {\n    g(g(a, one), two)\n}\n\nfn main() -> i32 { f(9) }\n"}
    for order in (["b", "a"], ["a", "b", added("2", "c")]):
        moved = {"name": "g", "params": order}
        refused(change(reads, moved, {"name": "f", "params": ["a", added("two", "one", "fn() -> i32")]}), "capture")
        assert "g(g(" in change(reads, moved, {"name": "f", "params": ["a", added("two", "fresh", "fn() -> i32")]})[1] or order[0] == "b"
    # Adding in front moves nothing past anything.
    result, after = one(nested, "g", [added("2", "c"), "a", "b"])
    assert "behaviour" not in result and "g(2, g(2, a, size()), 1)" in after, (result, after)
    # A dropped argument takes the changed call in it along.
    result, after = one(nested, "g", ["b"], remove=["a"], commit=False)
    assert any("no longer evaluated" in note for note in result["behaviour"]), result

    # The layout of the list stays, and comments go with what they are beside.
    laid = {"main.rue": "fn f(\n    a: i32, // first\n    b: i32,\n) -> i32 {\n    a - b\n}\n\nfn g() -> i32 { 1 }\n\nfn main() -> i32 {\n    f(\n        // one\n        1, // after\n        2,\n    ) + f(g(), g(),)\n}\n"}
    result, after = one(laid, "f", ["a", added("5", "m"), "b"])
    assert "    a: i32, // first\n    m: i32,\n    b: i32,\n)" in after, after
    assert "        // one\n        1, // after\n        5,\n        2,\n    ) + f(g(), 5, g(),)" in after, after
    result, after = change(laid, {"name": "g", "params": [added("5", "m")]}, {"name": "f", "params": ["b", "a"]})
    assert "f(g(5), g(5),)" in after and "fn g(m: i32) -> i32 { 1 }" in after and "        2,\n        // one\n        1, // after\n" in after, after

    # Where a name is written as a type or a length, it is called too.
    types = {"main.rue": "fn Pair(comptime T: type, comptime n: i32) -> type { struct { a: T, b: T } }\n\nconst P = Pair(i32, 1);\n\nfn size(comptime a: i32, comptime b: i32) -> i32 { a - b }\n\nfn mk(x: Pair(i32, 1)) -> i32 { x.a }\n\nfn main() -> i32 {\n    let xs: [i32; size(3, 1)] = [1, 2];\n    mk(P { a: 1, b: 2 }) + xs[0]\n}\n"}
    result, after = change(types, {"name": "Pair", "params": ["n", "T"]}, {"name": "size", "params": ["b", "a"]}, unverified="include")
    assert "const P = Pair(1, i32);" in after and "x: Pair(1, i32)" in after and "size(1, 3)]" in after, after
    # One call in a generic's body that is a call of two functions.
    generic = {"main.rue": "struct A {\n    v: i32,\n\n    fn get(borrow self) -> i32 { self.v }\n}\n\nstruct B {\n    v: i32,\n\n    fn get(borrow self) -> i32 { self.v }\n}\n\nfn show(comptime T: type, borrow x: T) -> i32 { x.get() }\n\nfn main() -> i32 {\n    show(A, borrow A { v: 1 }) + show(B, borrow B { v: 2 })\n}\n"}
    result, after = one(generic, ["A.get", "B.get"], [added("1", "k")])
    assert "{ x.get(1) }" in after and result["calls"] == 1, (result, after)
    both = refused(change(generic, {"name": "A.get", "params": [added("1", "k")]}, {"name": "B.get", "params": [added("2", "k")]}), "conflicting-calls")
    assert "B.get" in both["message"], both
    # Passed as a value, by its name or another.
    value = {"main.rue": "fn twice(a: i32) -> i32 { a * 2 }\n\nconst dup = twice;\n\nfn apply(f: fn(i32) -> i32, a: i32) -> i32 { f(a) }\n\nfn main() -> i32 { apply(twice, 1) + apply(dup, 2) }\n"}
    refused(one(value, "twice", ["a", added()]), "function-reference")
    refused(one({"main.rue": value["main.rue"].replace("apply(twice, 1) + ", "")}, "twice", ["a", added()]), "function-reference")
    # A function owns and drops what is passed by value, last to first, so a
    # removed, moved or added parameter with a destructor changes what runs.
    drops = {"main.rue": """struct D { n: i32 }

drop fn D(self) { println(if self.n == 1 { "one" } else { "two" }); }

struct Holds { d: D }

fn f(a: D, b: Holds, n: i32) -> i32 { println("body"); 0 }

fn lent(borrow a: D, n: i32, inout b: D) -> i32 { 0 }

fn main() -> i32 {
    let d = D { n: 1 };
    let r = f(d, Holds { d: D { n: 2 } }, 0);
    let e = D { n: 2 };
    let mut g = D { n: 1 };
    lent(borrow e, r, inout g)
}
"""}
    detail = refused(one(drops, "f", ["a", "n"], remove=["b"]), "needs-decision")
    assert "allowDropChange" in detail["message"] and detail["sites"] == ["`b` of `main.rue::f`: `D` has a destructor (`drop fn`)"], detail
    result, after = one(drops, "f", ["n"], remove=["a", "b"], allowDropChange=True)
    assert result["behaviourChanged"] is True and "(and 1 more)" in result["behaviour"][0], result
    assert result["behaviour"][0].startswith("BEHAVIOUR CHANGE (requested): `a` of `main.rue::f`: `D`"), result
    assert "    let r = f(0);" in after, after
    result, after = one(drops, "f", ["b", "n", "a"])
    assert result["behaviour"][0].startswith("BEHAVIOUR CHANGE (requested): `b` and `a` of `main.rue::f`; both have"), result
    result, after = one(drops, "f", ["a", "b", "n", added("D { n: 1 }", "more", "D")])
    assert result["behaviour"][0].startswith("BEHAVIOUR CHANGE (requested): `more` of `main.rue::f`: `D`"), result
    # Nothing else does: a plain value moved past them, or one only lent.
    for name, params, remove in [("f", ["n", "a", "b"], None), ("f", ["a", "b"], ["n"]), ("lent", ["b", "n", "a"], None),
                                 ("lent", ["n"], ["a", "b"]), ("lent", ["a", "n", "b", added("e", "more", "D", mode="borrow")], None)]:
        result, after = one(drops, name, params, remove=remove)
        assert "refused" not in result and "behaviourChanged" not in result, (name, params, result)
    # A type parameter's type may have one.
    generic = {"main.rue": "fn pick(comptime T: type, a: T, n: i32) -> i32 { n }\n\nfn main() -> i32 { pick(i32, 1, 0) }\n"}
    detail = refused(one(generic, "pick", ["T", "n"], remove=["a"]), "needs-decision")
    assert "`T` may hold" in detail["sites"][0], detail

    # What a call builds only to lend it is dropped after the call, and what it
    # takes a field of before it: the same changes run other destructors.
    builds = {"main.rue": """const std = @import("std");

struct D { n: i32 }

drop fn D(self) { @dbg(self.n); }

struct Holds { d: D, k: i32 }

struct Cell {
    d: D,

    fn made(borrow self) -> D { make(53) }

    fn place(borrow self) -> borrow D { yield self.d; }
}

fn make(n: i32) -> D { D { n: n } }

fn held() -> Holds { Holds { d: make(55), k: 0 } }

fn blend(borrow a: D, n: i32) -> i32 { @dbg(100); n }

fn lent(borrow a: D, n: i32, borrow b: Holds) -> i32 { @dbg(100); n }

fn mixed(borrow a: D, b: D) -> i32 { @dbg(100); 0 }

fn plain(a: i32, b: i32) -> i32 { @dbg(100); 0 }

fn places(borrow a: D, borrow b: D) -> i32 { @dbg(100); 0 }

fn any(comptime T: type, borrow a: T, n: i32) -> i32 { n }

fn main() -> i32 {
    let d = D { n: 50 };
    let h = Holds { d: D { n: 51 }, k: 0 };
    let c = Cell { d: D { n: 52 } };
    lent(borrow make(1), 0, borrow Holds { d: make(2), k: 0 });
    mixed(borrow make(1), make(2));
    plain(D { n: 1 }.n, (Holds { d: D { n: 2 }, k: 3 }).k);
    places(borrow h.d, borrow (d));
    blend(borrow make(1), D { n: 2 }.n);
    places(borrow c.place(), borrow d);
    let mut xs = std.arraybuf.ArrayBuf(D).new();
    xs.push(D { n: 54 });
    places(borrow xs.get_ref(0), borrow d);
    any(i32, borrow 40, 0)
}
"""}
    requested = "BEHAVIOUR CHANGE (requested): "
    def changed(name, params, remove=None, **extra):
        result, _ = one(builds, name, params, remove=remove, **extra)
        assert "refused" not in result, result
        assert result.get("behaviourChanged", False) is any(note.startswith(requested) for note in result.get("behaviour", [])), result
        return [note[len(requested):] for note in result.get("behaviour", []) if note.startswith(requested)]
    both = ["n", "a", "b"]
    for mode, value, type_name in [("borrow", "D { n: 9 }", "D"), ("borrow", "make(9)", "D"), ("borrow", "{ make(9) }", "D"), ("borrow", "c.made()", "D"), ("borrow", "held().d", "D"), ("borrow", "(Holds { d: make(9), k: 0 }).d", "D"),
                                   ("borrow", "Holds { d: make(9), k: 0 }", "Holds"), (None, "D { n: 9 }.n", "i32"), (None, "1 + (D { n: 9 }).n", "i32")]:
        for at_site in (False, True):
            extra = dict({"mode": mode} if mode else {}, **({"sites": [{"in": "main", "value": value}]} if at_site else {}))
            lines = changed("plain", ["a", "b", added("d" if at_site and mode else "0" if at_site else value, "e", type_name, **extra)])
            assert len(lines) == 1 and lines[0].startswith("`e` of `main.rue::plain`: `D` has a destructor") and "build" in lines[0], (mode, value, lines)
    owned = changed("plain", ["a", "b", added("D { n: 9 }", "e", "D")])
    assert len(owned) == 1 and "each call now also drops" in owned[0], owned
    result, _ = one(builds, "plain", ["a", "b", added("D { n: 9 }.n", "e")])
    assert any(note.startswith("`D { n: 9 }.n` is evaluated at each call") for note in result["behaviour"]), result
    # Nothing is built: a place, a literal, or a struct without a destructor.
    for mode, value, type_name in [("borrow", "d", "D"), ("borrow", "h.d", "D"), ("borrow", "c.place()", "D"), ("borrow", "(d)", "D"), ("borrow", "40", "i32"), (None, "h.d.n", "i32")]:
        assert changed("plain", ["a", "b", added(value, "e", type_name, **({"mode": mode} if mode else {}))]) == [], value

    for name, params, gone in [("lent", ["a", "n"], "b"), ("lent", ["n", "b"], "a"), ("plain", ["a"], "b"), ("plain", ["b"], "a"), ("mixed", ["b"], "a"), ("mixed", ["a"], "b")]:
        before = dict(builds)
        result, after = one(builds, name, params, remove=[gone])
        detail = refused((result, after), "needs-decision")
        assert detail["sites"] == [f"`{gone}` of `main.rue::{name}`: `D` has a destructor (`drop fn`)"] and "allowDropChange" in detail["message"], detail
        assert after == before["main.rue"], after
        lines = changed(name, params, remove=[gone], allowDropChange=True)
        assert len(lines) == 1 and "no longer built or dropped" in lines[0], lines
    for name, params, gone in [("places", ["a"], "b"), ("places", ["b"], "a"), ("any", ["T", "n"], "a")]:
        assert changed(name, params, remove=[gone]) == [], name

    for name, params, pair in [("lent", ["b", "n", "a"], "`b` and `a`"), ("plain", ["b", "a"], "`b` and `a`")]:
        lines = changed(name, params)
        assert len(lines) == 1 and lines[0].startswith(f"{pair} of `main.rue::{name}`; calls build and drop") and "another order" in lines[0], lines
    # A lent value is dropped after what the function owns, in any order.
    for name, params in [("lent", both), ("mixed", ["b", "a"]), ("places", ["b", "a"]), ("blend", ["n", "a"])]:
        assert changed(name, params) == [], name

    # A comment beside an argument or parameter goes where that goes.
    beside = """fn f(
    // the one
    a: i32, // first
    b: i32 // second
) -> i32 { a - b }

fn one() -> i32 { 1 }

fn main() -> i32 {
    f(
        one(), // first
        // the other
        2
    )
}
"""
    for end in ["\n", "\r\n"]:
        result, after = one({"main.rue": beside.replace("\n", end)}, "f", ["b", "a"])
        assert after == """fn f(
    b: i32, // second
    // the one
    a: i32 // first
) -> i32 { a - b }

fn one() -> i32 { 1 }

fn main() -> i32 {
    f(
        // the other
        2,
        one() // first
    )
}
""".replace("\n", end), after
        assert not any("comment" in note for note in result["behaviour"]), result
        result, after = one({"main.rue": beside.replace("\n", end)}, "f", [added("3", "c"), "b", "a"])
        assert "        3,\n        // the other\n        2,\n        one() // first\n    )".replace("\n", end) in after, after
    # One that cannot go along stays, and the result says so.
    for call, moved in [("f(one(), // first\n        2)", "f(2, // first\n        one())"),
                        ("f(\n        one(), 2, // both\n    )", "f(\n        2, one(), // both\n    )"),
                        ("f(one(),\n        // second\n        2)", "f(2,\n        // second\n        one())"),
                        ("f(one() // first\n        , 2)", "f(2 // first\n        , one())")]:
        source = beside.replace("f(\n        one(), // first\n        // the other\n        2\n    )", call)
        assert call in source
        result, after = one({"main.rue": source}, "f", ["b", "a"])
        assert moved in after and any(note.startswith("in 1 list a comment stayed") for note in result["behaviour"]), (result, after)
        result, after = one({"main.rue": source}, "f", ["a", "b", added()])
        assert not any("comment" in note for note in result.get("behaviour", [])), result

    row = {"main.rue": "fn f(a: i32, b: i32, c: i32) -> i32 { a - b - c }\n\nfn main() -> i32 {\n    f(\n        1, 2, // both\n        3, // three\n    )\n}\n"}
    result, after = one(row, "f", ["a", "c", "b"])
    assert "        1, 3, // both\n        2, // three\n" in after and any("comment stayed" in note for note in result["behaviour"]), (result, after)

    # A call that changes nothing says so.
    result, after = one({"main.rue": beside}, "f", ["a", "b"])
    assert result["note"].startswith("nothing to change") and result["edits"] == 0 and after == beside, result
    assert "note" not in one({"main.rue": beside}, "f", ["b", "a"])[0]

    # Places left alone are told apart on one line, and no changed call is one.
    line = {"main.rue": "fn f(a: i32) -> i32 { a }\n\nfn dead(x: i32) -> i32 { nope; x.f(1) + f(1) + x.f(1) }\n\nfn main() -> i32 { f(1) }\n"}
    result, after = one(line, "f", ["a", added()], unverified="include")
    assert [row.rsplit("/")[-1] for row in result["possiblyAffected"]["sites"]] == ["main.rue:3:34 dead", "main.rue:3:50 dead"] and "x.f(1) + f(1, 0) + x.f(1)" in after, (result, after)

    # The last entry of `sites` that matches decides; `*` takes tests too, as a
    # file name does, and other globs do not.
    chosen = {"main.rue": "fn f(a: i32) -> i32 { a }\n\ntest \"adds\" { @assert(f(1) == 1); }\n\nfn main() -> i32 { f(1) }\n"}
    for names, test, main in [(["*", "main"], 1, 2), (["main", "*"], 2, 2), (["*.rue::*"], 1, 1), (["*.rue"], 1, 1), (["*a*"], 0, 1), (["test a*"], 1, 0)]:
        result, after = one(chosen, "f", ["a", added(sites=[{"in": name, "value": str(index + 1)} for index, name in enumerate(names)])])
        assert f"@assert(f(1, {test}) == 1)" in after and f"{{ f(1, {main}) }}" in after, (names, after)

    # An argument of several lines is laid out where it goes.
    for end in ["\n", "\r\n"]:
        lines = {"main.rue": "struct V { x: i32, y: i32 }\n\nfn f(a: i32) -> i32 { a }\n\nfn main() -> i32 {\n    f(\n        1,\n    )\n}\n".replace("\n", end)}
        result, after = one(lines, "f", ["a", added("V {\n    x: 1,\n    y: 2,\n}", "v", "V")])
        assert "        1,\n        V {\n            x: 1,\n            y: 2,\n        },\n    )".replace("\n", end) in after, after

    # A misspelled key is refused, not ignored.
    for bad in ({"name": "twice", "params": ["a"], "removes": ["a"]}, {"name": "twice", "params": ["a", dict(added(), site=[])]},
                {"name": "twice", "params": ["a", dict(added(), sites=[{"in": "main", "value": "1", "by": 2}])]}):
        send(process, tool_call("unknown-key", "change-signature", {"root": "main.rue", "changes": [bad]}))
        assert_rpc_error(receive_id(process, "unknown-key"), -32602)
    # Never a file outside the root's directory.
    with tempfile.TemporaryDirectory() as directory:
        base = pathlib.Path(directory).resolve()
        (base / "app").mkdir()
        (base / "app" / "main.rue").write_text("const u = @import(\"u.rue\");\n\nfn main() -> i32 { u.f(1) }\n")
        (base / "u.rue").write_text("pub fn f(a: i32) -> i32 { a }\n")
        (base / "app" / "u.rue").symlink_to(base / "u.rue")
        for name, reason in [("u.rue::f", "outside-project"), ("*.rue::f", "no-such-function")]:
            result, _ = handle_call(process, "change-signature", {
                "root": str(base / "app" / "main.rue"), "changes": [{"name": name, "params": ["a", added()]}], "commit": True})
            assert result["refused"] == reason, result
        assert (base / "u.rue").read_text() == "pub fn f(a: i32) -> i32 { a }\n"
    std = {"main.rue": "const std = @import(\"std\");\n\nfn main() -> i32 { 0 }\n"}
    refused(one(std, "*.rue::with_capacity*", ["a"]), "no-such-function")
    library = {"main.rue": "const std = @import(\"std\");\nconst StrBuf = std.strbuf.StrBuf;\n\nfn main() -> i32 {\n    let s = StrBuf.new();\n    @intCast(s.len())\n}\n"}
    refused(one(library, "StrBuf.len", [added()]), "standard-library")

    # Many functions stay a short result.
    many = {"main.rue": "".join(f"const m{i} = @import(\"m{i}.rue\");\n" for i in range(60))
            + "\nfn main() -> i32 {\n    " + " + ".join(f"m{i}.f(1)" for i in range(60)) + "\n}\n"}
    many.update({f"m{i}.rue": "pub fn f(a: i32) -> i32 { a }\n" for i in range(60)})
    result, after = one(many, "m*.rue::f", ["a", added("2", "b")], verbose=True)
    assert result["functions"] == 60 and len(result["changed"]) == 10 and result["moreChanged"] == 50, result
    own = json.dumps({key: value for key, value in result.items() if key not in ("lines", "moreFiles")})
    assert len(own) < 1000 and "m59.f(1, 2)" in after["main.rue"], own
    close(process)


def scope_tests():
    """find and rewrite limited to what some handles name."""
    process = server()
    program = {
        "main.rue": "const a = @import(\"sys_a.rue\");\nconst b = @import(\"sys_b.rue\");\n\nfn main() -> i32 {\n    let x: i32 = 16;\n    a.f() + b.f() + b.g() + x\n}\n",
        "sys_a.rue": "pub fn f() -> i32 { 16 }\n",
        "sys_b.rue": "pub fn f() -> i32 { 16 }\n\npub fn g() -> i32 { 16 }\n",
    }

    def rewrite(scope, commit=True, **extra):
        return run_on_files(process, "rewrite", program, dict({"in": scope, "rules": [{"pattern": "16", "template": "17"}]}, **extra), commit)

    result, after = rewrite("sys_*.rue::f")
    assert result["count"] == 2 and result["files"] == 2, result
    assert after == dict(program, **{"sys_a.rue": "pub fn f() -> i32 { 17 }\n", "sys_b.rue": "pub fn f() -> i32 { 17 }\n\npub fn g() -> i32 { 16 }\n"}), after
    assert rewrite(["sys_*.rue::f", "main"])[0]["count"] == 3
    assert rewrite(["sys_*.rue::f"], exclude=["sys_a.rue"])[0]["count"] == 1
    result, _ = rewrite(["sys_a.rue::f", "sys_c.rue::f"])
    assert result["refused"] == "no-such-scope" and "`sys_c.rue::f`" in result["message"], result
    assert rewrite("a")[0]["refused"] == "no-matches"
    found, _ = run_on_files(process, "find", program, {"in": "g", "rules": [{"pattern": "16"}]}, False)
    assert found["count"] == 1, found
    close(process)


def field_tests():
    """add-field and remove-field: the struct and every place that builds or takes apart one."""
    process = server()

    def run(tool, files, arguments, commit=True):
        return run_on_files(process, tool, files, arguments, commit)

    def add(files, type_name="S", field="b", field_type="i32", default="0", commit=True, **extra):
        return run("add-field", files, dict(
            {"type": type_name, "field": field, "fieldType": field_type, "default": default}, **extra), commit)

    def remove(files, field="S.b", commit=True, **extra):
        return run("remove-field", files, dict({"field": field}, **extra), commit)

    def refused(outcome, reason):
        result = outcome[0]
        assert result.get("refused") == reason, result
        return dict(result.get("detail") or {}, message=result["message"])

    program = {"main.rue": FIELD_MAIN, "model.rue": FIELD_MODEL}
    # Every literal: Self, its own name, module.Name, an alias, inside another
    # literal and in a test; not the other struct named Car.
    result, after = add(program, "model.rue::Car", "trips", "u64", "0")
    assert result.get("field") == "Car.trips" and result["sites"]["literals"] == 6, result
    model, main = after["model.rue"], after["main.rue"]
    assert "    fuel: u64,\n    trips: u64,\n\n    fn new" in model, model
    assert "Self { id: id, fuel: 1, trips: 0 }" in model and "fuel: self.fuel + 1, trips: 0 }" in model, model
    assert "let other = Car { id: 1 };" in main and "struct Car { id: u64 }" in main, main
    assert "            fuel: 5,\n            trips: 0,\n        },\n        fuel: 6,\n    };" in main, main
    assert main.count("trips: 0") == 4 and "Car { fuel: 1, id: 2, trips: 0 }" in main, main
    # An alias names the same struct.
    assert add(program, "main.rue::Auto", "trips", "u64", "0")[1] == after
    # And back: the program it started from.
    back, undone = remove(after, "model.rue::Car.trips")
    assert back["sites"]["literals"] == 6 and undone == program, (back, undone)

    # In declaration order where the literal follows it, last where not.
    result, after = add(program, "model.rue::Car", "trips", "u64", "0", after="id")
    assert "    id: u64,\n    trips: u64,\n    // Litres.\n    fuel" in after["model.rue"], after["model.rue"]
    assert "{ id: 2, trips: 0, fuel: 3 }" in after["main.rue"] and "{ fuel: 1, id: 2, trips: 0 }" in after["main.rue"], after
    result, after = add(program, "model.rue::Car", "trips", "u64", "0", before="id")
    assert "{ trips: 0, id: 2, fuel: 3 }" in after["main.rue"] and "    trips: u64,\n    id: u64," in after["model.rue"], after
    assert "{ fuel: 1, id: 2, trips: 0 }" in after["main.rue"], after
    unknown = refused(add(program, "model.rue::Car", "trips", "u64", "0", after="nope"), "unknown-field")
    assert unknown["fields"] == ["id", "fuel"], unknown
    refused(add(program, "model.rue::Car", "trips", "u64", "0", after="id", before="id"), "bad-arguments")

    # A default is written as in the struct's module and reaches the others
    # through their import; written as from outside, it means the same.
    for default in ["START", "model.START"]:
        result, after = add(program, "model.rue::Car", "trips", "u64", default)
        assert after["model.rue"].count("trips: START") == 2 and after["main.rue"].count("trips: model.START") == 4, after
        assert not any("evaluated at each" in line for line in result["behaviour"]), result
    result, after = add(program, "model.rue::Car", "trips", "u64", "zero()")
    assert after["main.rue"].count("trips: model.zero()") == 4, after
    assert not any("evaluated at each" in line for line in result["behaviour"]), result
    result, after = add(program, "model.rue::Car", "trips", "u64", "zero() + 1")
    assert any("`zero() + 1` is evaluated at each literal it fills (6)" in line for line in result["behaviour"]), result
    # A private one is in reach of the files of its directory.
    result, after = add(program, "model.rue::Car", "trips", "u64", "NONE_YET")
    assert after["model.rue"].count("trips: NONE_YET") == 2 and after["main.rue"].count("trips: model.NONE_YET") == 4, after
    result, after = add(program, "model.rue::Car", "trips", "u64", "NONE_YET", sites=[{"in": "main.rue", "value": "9"}])
    assert after["model.rue"].count("trips: NONE_YET") == 2 and after["main.rue"].count("trips: 9") == 4, after
    assert result["sites"]["selected"] == 4, result
    assert any("differ between literals" in line for line in result["behaviour"]), result

    # sites: by function, method, type, test name, module or glob; later wins.
    for where, changed in [("main", 3), ("main.rue::main", 3), ("test a car", 1), ("test a*", 1), ("test *", 1), ("model.rue::Car.new", 1), ("model.rue::Car", 0),
                           ("Car.*", 2), ("model.rue::*", 2), ("*.rue::*", 6), ("*", 6)]:
        result, after = add(program, "model.rue::Car", "trips", "u64", "0", sites=[{"in": where, "value": "9"}])
        count = after["model.rue"].count("trips: 9") + after["main.rue"].count("trips: 9")
        assert count == (changed or 2) and result["sites"]["selected"] == count, (where, result, after)
    result, after = add(program, "model.rue::Car", "trips", "u64", "0",
                        sites=[{"in": "*", "value": "8"}, {"in": "Car.new", "value": "9"}])
    assert after["model.rue"].count("trips: 9") == 1 and after["model.rue"].count("trips: 8") == 1, after
    result = refused(add(program, "model.rue::Car", "trips", "u64", "0", sites=[{"in": "sum", "value": "9"}]), "no-such-site")
    assert result["literals"]["count"] == 6, result

    # Names that mean something else.
    shadow = {"model.rue": FIELD_MODEL, "main.rue": """const model = @import("model.rue");
const START: u64 = 100;
fn main() -> i32 {
    let car = model.Car { id: 1, fuel: 2 };
    if car.id == 1 { 0 } else { 1 }
}
"""}
    result, after = add(shadow, "model.rue::Car", "trips", "u64", "START", unverified="include")
    assert "trips: model.START" in after["main.rue"], after
    local = """const LIMIT: i32 = 3;
struct S { a: i32 }
fn make(LIMIT: i32) -> S { S { a: LIMIT } }
fn main() -> i32 { let s = make(0); s.a }
"""
    result = refused(add(local, default="LIMIT"), "needs-decision")
    assert "local" in result["sites"][0]["reason"], result
    result = refused(add("struct S { a: i32 }\nfn main() -> i32 { let s = S { a: 0 }; s.a }\n", default="nowhere"), "needs-decision")
    assert result["newDiagnostics"], result
    # A value, field, method or parameter named like the struct or the field.
    names = """struct S {
    a: i32,
    fn b(borrow self) -> i32 { self.a }
}
fn f(S: i32) -> i32 { S }
fn main() -> i32 { let b = 1; let s = S { a: b }; s.b() + f(0) - 1 }
"""
    result, after = add(names)
    assert result["sites"]["literals"] == 1 and "S { a: b, b: 0 }" in after, (result, after)

    # A literal that copies another value carries the field, unless told not to.
    copying = """struct S { a: i32, c: i32 }
fn next(borrow s: S) -> S { S { a: s.a, c: s.c + 1 } }
fn same(borrow s: S) -> S { S { a: s.a, c: s.c } }
fn main() -> i32 { let s = S { a: 0, c: 0 }; let t = same(borrow s); next(borrow t).a }
"""
    for arguments in ({}, {"copies": "carry"}):
        result, after = add(copying, **arguments)
        assert "S { a: s.a, c: s.c, b: s.b }" in after and after.count("b: 0") == 2 and "maybeCopies" not in result["sites"], (result, after)
        sites = result["sites"]
        assert (sites["carried"], sites["default"]) == (1, 2) and remove(after)[1] == copying and [at.endswith("main.rue:3 same: s.b") for at in sites["carriedAt"]] == [True], result
        assert "carried over by 1 literal" in result["behaviour"][0] and "the other 2 get `0`" in result["behaviour"][0], result
        # Nobody asked for it in the first case.
        assert result["behaviourMayChange"] is (arguments == {}), result
    result, after = add(copying, copies="default")
    assert after.count("b: 0") == 3 and "carried" not in result["sites"] and result["review"]["count"] == 2, (result, after)
    assert "same: copies 2 of 2 fields of `s`" in result["review"]["sites"][0], result
    assert any("copies: \"carry\"" in line for line in result["behaviour"]), result
    # All other fields but one, in a short literal, may be a reset, and half of
    # them or of two values may be anything: listed, and carried when asked. A
    # value that moves is never carried without being asked.
    partly = """struct S { a: i32, c: i32, d: i32, e: i32 }
fn step(borrow s: S) -> S { S { a: s.a, c: s.c, d: s.d, e: 9 } }
fn half(borrow s: S) -> S { S { a: s.a, c: s.c, d: 8, e: 9 } }
fn mixed(borrow s: S, borrow t: S) -> S { S { a: s.a, c: s.c, d: t.d, e: t.e } }
fn main() -> i32 { let s = S { a: 0, c: 0, d: 0, e: 0 }; let t = half(borrow s); step(borrow t).a + mixed(borrow s, borrow t).a }
"""
    result, after = add(partly)
    maybe = result["sites"]["maybeCopies"]
    assert after.count("b: 0") == 4 and "carried" not in result["sites"] and result["behaviourMayChange"] is False, (result, after)
    assert maybe["count"] == 3 and "step: copies 3 of 4 fields of `s`, and takes `b` from `0`" in maybe["sites"][0] and "carry" in maybe["hint"], maybe
    assert any("3 literals may be copies" in line for line in result["behaviour"]) and "review" not in result, result
    # One field is no pattern.
    result, after = add("struct S { a: i32 }\nfn same(borrow s: S) -> S { S { a: s.a } }\nfn main() -> i32 { let s = S { a: 0 }; same(borrow s).a }\n")
    assert after.count("b: 0") == 2 and result["sites"]["maybeCopies"]["count"] == 1, (result, after)
    # A longer struct: a quarter may differ, but not be another value's.
    for count, kept, other, carried in [(6, 5, "9", 1), (6, 4, "9", None), (5, 4, "9", None), (19, 14, "9", 1), (19, 13, "9", None), (8, 7, "t.NAME", None), (8, 7, "t.NAME + 1", None), (8, 7, "s.NAME + 1", 1)]:
        names = [f"f{n}" for n in range(count)]
        literal = ", ".join(f"{n}: s.{n}" if i < kept else f"{n}: {other}".replace("NAME", n) for i, n in enumerate(names))
        source = "struct S { " + ", ".join(f"{n}: i32" for n in names) + " }\nfn step(borrow s: S, borrow t: S) -> S { S { " + literal + " } }\nfn main() -> i32 { let s = S { " + ", ".join(f"{n}: 0" for n in names) + " }; step(borrow s, borrow s).f0 }\n"
        result, after = add(source)
        assert result["sites"].get("carried") == carried and ("maybeCopies" in result["sites"]) is (carried is None), (count, kept, other, result)
    result, after = add(partly, copies="carry")
    assert after.count("e: 9, b: s.b") == 2, (result, after)
    moves = "struct Name { n: i32 }\n" + copying.replace("borrow s: S) -> S { S { a: s.a, c: s.c }", "s: S) -> S { S { a: s.a, c: s.c }").replace("same(borrow s)", "same(s)")
    result, after = add(moves, field_type="Name", default="Name { n: 1 }")
    assert after.count("b: Name { n: 1 }") == 3 and result["sites"]["maybeCopies"]["count"] == 1, (result, after)
    result, after = add(moves, field_type="Name", default="Name { n: 1 }", copies="carry")
    assert "c: s.c, b: s.b }" in after, (result, after)
    for declared, carried in [("enum E { A, B(i32) }", 1), ("enum E { A, B(Name) }", None)]:
        result, after = add("struct Name { n: i32 }\n" + declared + "\n" + copying, field_type="E", default="E.A")
        assert result["sites"].get("carried") == carried and after.count("b: E.A") == 3 - (carried or 0), (result, after)
    result, after = add(moves, field_type="Name", default="Name { n: 1 }", copies="carry")
    assert "c: s.c, b: s.b }" in after, (result, after)
    # A function reading every field is for the caller to look at.
    reading = """struct S { a: i32, c: i32 }
fn equal(borrow s: S, borrow t: S) -> bool { s.a == t.a && s.c == t.c }
fn main() -> i32 {
    let s = S { a: 0, c: 0 };
    let t = S { a: 0, c: 0 };
    let size = @size_of(S);
    if equal(borrow s, borrow t) && size > 0 { 0 } else { 1 }
}
"""
    result, after = add(reading)
    assert result["review"]["count"] == 2, result
    assert "equal: reads 2 of 2 fields" in result["review"]["sites"][0], result
    assert "@size_of" in result["review"]["sites"][1], result

    # Patterns, still a preview so only in code not yet checked, name every
    # field: a plain type is ignored there, a linear one must be consumed.
    pattern = """linear struct Token { n: i32 }
struct S { a: i32 }
fn take(s: S) -> i32 { let S { a } = s; a }
fn main() -> i32 { let s = S { a: 0 }; s.a }
"""
    assert "take" in refused(add(pattern), "unverified-sites")["sites"][0]
    result, after = add(pattern, unverified="include")
    assert "let S { a, b: _ } = s;" in after and result["sites"]["patterns"] == 1, (result, after)
    result, undone = remove(after, unverified="include")
    assert undone == pattern and result["sites"]["patterns"] == 1, (result, undone)
    binding = after.replace("b: _", "b")
    assert "binds" in refused(remove(binding, unverified="include"), "needs-decision")["sites"][0]["reason"]
    result = refused(add(pattern, field_type="Token", default="Token { n: 1 }", unverified="include"), "needs-decision")
    assert "`Token` is linear" in result["sites"][0]["reason"], result
    # Linear makes the struct linear.
    linear = """linear struct Token { n: i32 }
struct S { a: i32 }
fn main() -> i32 { let s = S { a: 0 }; s.a }
"""
    result, _ = add(linear, field_type="Token", default="Token { n: 1 }", commit=False)
    assert any("linear" in line for line in result["behaviour"]) and result["newDiagnostics"], result

    # Copy.
    copy = """struct Name { n: i32 }
@copy
struct S { a: i32 }
fn main() -> i32 { let s = S { a: 0 }; let t = s; s.a + t.a }
"""
    refused(add(copy, field_type="Name", default="Name { n: 1 }"), "not-copy")
    result, after = add(copy)
    assert "struct S { a: i32, b: i32 }" in after, after

    # A constant's literal is changed where it is written, not where it is used.
    constant = """@copy
struct S { a: i32 }
@copy
struct Pair { one: S, two: S }
const ORIGIN: S = S { a: 1 };
const UNUSED: S = S { a: 2 };
fn main() -> i32 { let p = Pair { one: ORIGIN, two: S { a: ORIGIN.a } }; p.one.a - p.two.a }
"""
    result, after = add(constant, copies="carry")
    assert result["sites"]["literals"] == 3 and "S { a: 2, b: 0 };" in after, (result, after)
    assert "Pair { one: ORIGIN, two: S { a: ORIGIN.a, b: ORIGIN.b } }" in after, after
    assert remove(after)[1] == constant

    # Code the compiler cannot check: nothing without being told.
    unreached = """struct S { a: i32 }
fn unused(comptime T: type) -> S { S { a: 1 } }
fn main() -> i32 { let s = S { a: 0 }; s.a }
"""
    result = refused(add(unreached), "unverified-sites")
    assert result["count"] == 1 and "unused" in result["sites"][0], result
    result, after = add(unreached, unverified="include")
    assert result["sites"]["literals"] == 2 and "S { a: 1, b: 0 }" in after, (result, after)
    result, after = add(unreached, unverified="skip")
    assert "S { a: 1 }" in after and result["possiblyAffected"]["count"] == 1, (result, after)
    result, after = add(unreached.replace("comptime T: type", ""))
    assert result["sites"]["literals"] == 2 and "S { a: 1, b: 0 }" in after and "possiblyAffected" not in result, (result, after)

    # There the written name decides: the struct's, an alias or Self, but not
    # another struct or a type parameter called the same.
    written = {"main.rue": """const other = @import("other.rue");
const Same = S;
struct S {
    a: i32,
    fn make() -> Self { Self { a: 1 } }
}
fn alias() -> S { Same { a: 2 } }
fn far() -> other.S { other.S { a: 3 } }
fn generic(comptime S: type) -> S { S { a: 4 } }
fn main() -> i32 { let s = S { a: 0 }; s.a }
""", "other.rue": "pub struct S { a: i32 }\nfn near() -> S { S { a: 5 } }\n"}
    result, after = add(written, "main.rue::S", unverified="include")
    main = after["main.rue"]
    assert all("a: {}, b: 0".format(n) in main for n in (0, 1, 2)) and "a: 3 }" in main and "a: 4 }" in main, main
    assert after["other.rue"] == written["other.rue"] and result["possiblyAffected"]["count"] == 1, result

    # Not a struct declaration, or not this program's.
    other = """const std = @import("std");
enum E { A }
fn Pair(comptime T: type) -> type { struct { a: T } }
struct S { a: i32 }
fn main() -> i32 { let s = S { a: 0 }; let e = E.A; let p = Pair(i32) { a: 0 }; s.a + p.a }
"""
    refused(add(other, "E"), "not-a-struct")
    assert "function" in refused(add(other, "Pair"), "not-a-struct")["message"]
    refused(add(other, "S.a"), "not-a-struct")
    refused(add(other, field="a"), "name-taken")
    # Only the program's own files are written.
    library = """const std = @import("std");
const StrBuf = std.strbuf.StrBuf;
fn main() -> i32 { let s = StrBuf.new(); @intCast(s.len()) }
"""
    refused(add(library, "StrBuf"), "standard-library")
    refused(remove(library, field="StrBuf.len"), "standard-library")
    with tempfile.TemporaryDirectory() as directory:
        base = pathlib.Path(directory)
        (base / "app").mkdir()
        (base / "lib.rue").write_text("pub struct S { a: i32 }\npub fn make() -> S { S { a: 0 } }\n")
        (base / "app" / "lib.rue").symlink_to(base / "lib.rue")
        (base / "app" / "main.rue").write_text('const lib = @import("lib.rue");\nfn main() -> i32 { lib.make().a }\n')
        result, _ = handle_call(process, "add-field", {"root": str(base / "app" / "main.rue"), "type": "S", "field": "b", "fieldType": "i32",
                                                       "default": "0", "commit": True})
        assert result["refused"] == "outside-project" and "b:" not in (base / "lib.rue").read_text(), result
    for field, field_type, default in [("1b", "i32", "0"), ("if", "i32", "0"), ("b", "i32, c: i32", "0"), ("b", "", "0"), ("b", "i32", ""),
                                       ("b", "i32", "0 }"), ("b", "i32", "0; 1"), ("b", "i32", "0 // x"), ("b", "i32", "0, c: 1"), ("b", "i32", "0; const c: i32 = 1"),
                                       ("b", "i32", "// x\n0"),
                                       ("b", "i32 // x", "0")]:
        result, _ = add(other, "S", field, field_type, default)
        assert result.get("refused") == "bad-arguments", (field, field_type, default, result)
    # A value of the wrong type is the check's to refuse.
    result, _ = add("struct S { a: i32 }\nfn main() -> i32 { let s = S { a: 0 }; s.a }\n", default="true")
    assert result["refused"] == "new-diagnostics" or result["newDiagnostics"], result

    # remove-field.
    gone = """struct S { a: i32, b: i32 }
const ONE: i32 = 1;
fn one() -> i32 { 1 }
fn calls() -> i32 { let x = 1; x }
fn main() -> i32 { let s = S { a: 0, b: %s }; s.a%s }
"""
    for value in ["-(1)", "ONE", "one()"]:
        result, after = remove(gone % (value, ""))
        assert "struct S { a: i32 }" in after and "S { a: 0 };" in after, after
    result = refused(remove(gone % ("1", " + s.b - 1")), "still-read")
    assert result["count"] == 1 and "main: read" in result["sites"][0], result
    for value in ["calls()", "1 + 1", "{ 1 }"]:
        result = refused(remove(gone % (value, "")), "needs-decision")
        assert value in result["sites"][0]["reason"], result
    # Negating a variable can trap.
    result = refused(remove((gone % ("-k", "")).replace("let s =", "let k = 1; let s =")), "needs-decision")
    assert "-k" in result["sites"][0]["reason"], result
    refused(remove(gone % ("1", ""), field="S"), "not-a-field")
    hidden = (gone % ("1", "")) + "fn unused(comptime T: type, borrow s: S) -> i32 { s.b }\n"
    refused(remove(hidden.replace("comptime T: type, ", "")), "still-read")
    refused(remove(hidden), "unverified-sites")
    result, after = remove(hidden, unverified="skip")
    assert "struct S { a: i32 }" in after and result["unverified"]["count"] == 1, (result, after)
    written = """struct S { a: i32, b: i32 }
fn main() -> i32 { let mut s = S { a: 0, b: 1 }; s.b = 2; s.a }
"""
    assert "write" in refused(remove(written), "still-read")["sites"][0]
    for tool, arguments in [("add-field", {"root": "x", "type": "S", "field": "b", "fieldType": "i32", "default": "0", "visibility": "pub"}),
                            ("remove-field", {"root": "x", "field": "S.b", "type": "S"})]:
        assert "error" in raw_call(process, tool, arguments), tool
    close(process)


DESTRUCTOR = """struct D { n: i32 }

drop fn D(self) { println("drop"); }

struct P { a: i32, c: D }

fn eat(p: P) -> i32 { p.a }

fn main() -> i32 {
    let p = P { a: 1, c: D { n: 1 } };
    let r = eat(p);
    println("mid");
    r
}
"""


def field_effect_tests():
    """What add-field and remove-field say of destructors and comparisons, and how they write."""
    process = server()

    def add(files, commit=True, **extra):
        arguments = dict({"type": "P", "field": "b", "fieldType": "i32", "default": "0"}, **extra)
        return run_on_files(process, "add-field", files, arguments, commit)

    def remove(files, field="P.c", commit=True, **extra):
        return run_on_files(process, "remove-field", files, dict({"field": field}, **extra), commit)

    def refused(outcome, reason):
        assert outcome[0].get("refused") == reason, outcome[0]
        return outcome[0]

    def prints(source):
        with tempfile.TemporaryDirectory() as directory:
            base = pathlib.Path(directory)
            (base / "main.rue").write_text(source)
            subprocess.run([os.environ["RUE_BINARY"], str(base / "main.rue"), str(base / "out")], check=True, capture_output=True)
            return subprocess.run([str(base / "out")], capture_output=True, text=True).stdout.split()

    # Removing a field that has a destructor changes what the program does:
    # the value is not built, or is dropped by its old owner later.
    moved = DESTRUCTOR.replace("    let p = P { a: 1, c: D { n: 1 } };", "    let d = D { n: 1 };\n    let p = P { a: 1, c: d };")
    for source, printed in [(DESTRUCTOR, ["mid"]), (moved, ["mid", "drop"])]:
        assert prints(source) == ["drop", "mid"]
        result = refused(remove(source), "needs-decision")
        assert "`D` has a destructor" in result["message"] and "allowDropChange" in result["message"], result
        assert result["detail"]["literals"]["count"] == 1, result
        result, after = remove(source, allowDropChange=True)
        assert result["behaviour"][0].startswith("BEHAVIOUR CHANGE (requested): `D`") and result["behaviourChanged"] is True, result
        assert "c:" not in after and prints(after) == printed, after
        # Adding it back is allowed, and says the same.
        result, after = add(after, field="c", fieldType="D", default="D { n: 1 }")
        assert result["behaviour"][0].startswith("BEHAVIOUR CHANGE (requested): `D`") and result["behaviourChanged"] is True, result
        assert "other results stay the same" in result["behaviour"][1], result
        assert prints(after).count("drop") == printed.count("drop") + 1, after

    # Through whatever holds it; a type the tool cannot see into may hold one.
    holders = """const std = @import("std");
const Alias = D;
const List = std.arraybuf.ArrayBuf(D);
struct D { n: i32 }
drop fn D(self) { println("drop"); }
struct Within { inner: Deeper }
struct Deeper { d: D }
enum Either { Some(i32, D), None }
struct Refers { n: i32, to: ptr const D, call: i32 }
struct Plain { n: i32, next: [i32; 2] }
fn Holds(comptime T: type) -> type { struct { v: T } }
fn Twice(comptime T: type) -> type { struct { one: Holds(T), n: i32, fn get(borrow self) -> i32 { self.n } } }
fn Maybe(comptime T: type) -> type { enum { Some(T), None } }
fn Inner(comptime T: type) -> type { struct { v: T, d: D } }
fn Dropped(comptime T: type) -> type { struct { v: T, drop fn(self) { } } }
fn Chosen(comptime T: type) -> type { if true { struct { v: T } } else { struct { v: D } } }
struct P { a: i32, c: TYPE }
fn take(c: TYPE) -> i32 { let p = P { a: 1, c: c }; p.a }
fn main() -> i32 { 0 }
"""
    for written, why in [("D", "`D` has"), ("Alias", "`D` has"), ("List", "`D` has"), ("Within", "`D` has"), ("Either", "`D` has"),
                         ("[D; 2]", "`D` has"), ("std.option.Option(D)", "`D` has"), ("std.arraybuf.ArrayBuf([D; 2])", "`D` has"),
                         ("std.fs.File", "`File` has"), ("Holds(D)", "`D` has"), ("Twice(D)", "`D` has"), ("Maybe(D)", "`D` has"),
                         ("Inner(i32)", "`D` has"), ("Dropped(i32)", "`Dropped(i32)` may"), ("Chosen(i32)", "`Chosen(i32)` may"),
                         ("Holds(i32)", None), ("Twice(Holds(i32))", None), ("Maybe(Plain)", None),
                         ("i32", None), ("Plain", None), ("Refers", None), ("ptr const D", None), ("std.strbuf.StrBuf", None),
                         ("std.arraybuf.ArrayBuf(i32)", None), ("[std.option.Option(Plain); 2]", None)]:
        source = holders.replace("TYPE", written)
        outcome = remove(source, unverified="include", commit=False)
        if why:
            assert why in refused(outcome, "needs-decision")["message"], (written, outcome)
        else:
            assert "refused" not in outcome[0] and outcome[0]["behaviourChanged"] is False, (written, outcome)
        bare = source.replace(f", c: {written} }}", " }", 1).replace("a: 1, c: c", "a: 1")
        result, _ = add(bare, field="c", fieldType=written, default="c", sites=[{"in": "take", "value": "c"}], unverified="include", commit=False)
        assert result.get("behaviourChanged") is bool(why) and (why or "no existing") in result["behaviour"][0], (written, result)

    # Its size changes as well.
    sized = "struct P { a: i32, c: i32 }\nfn main() -> i32 { let p = P { a: 1, c: 1 }; if @size_of(P) > 4 { p.a } else { 0 } }\n"
    result, _ = remove(sized)
    assert result["review"]["count"] == 1 and "@size_of" in result["review"]["sites"][0], result

    # Comparing whole values sees every field.
    compared = """struct P { a: i32, c: i32 }
struct Q { p: P, n: i32 }
struct R { c: i32 }
fn make(c: i32) -> P { P { a: 1, c: c } }
fn same(borrow p: P, borrow q: P) -> bool { p == q }
fn main() -> i32 {
    let p = P { a: 1, c: 1 };
    let q = Q { p: P { a: 1, c: 2 }, n: 0 };
    let r = R { c: 3 };
    let mut n = 0;
    if p == make(2) { n = n + 1; }
    if q.p != p { n = n + 1; }
    if q == (Q { p: make(1), n: 0 }) { n = n + 1; }
    if r == (R { c: 3 }) && p.a == 1 { n = n + 1; }
    @assert_eq(same(borrow p, borrow p), true);
    @assert_ne(p, make(5));
    n
}
"""
    result, after = remove(compared)
    lines = [site.split(" ")[0].rsplit(":", 1)[1] for site in result["review"]["sites"]]
    assert lines == ["5", "11", "12", "13", "16"] and "c:" in after, result
    assert any("5 comparisons" in line and "become equal" in line for line in result["behaviour"]), result
    assert result["behaviourChanged"] is False and result["behaviourMayChange"] is True, result
    # An added field changes them only where its values differ.
    result, _ = add(compared)
    assert "review" not in result and not any("comparison" in line for line in result["behaviour"]), result
    assert result["behaviourMayChange"] is False, result
    result, _ = add(compared, sites=[{"in": "main", "value": "2"}])
    assert result["review"]["count"] == 5 and any("5 comparisons to check" in line for line in result["behaviour"]), result
    assert result["behaviourMayChange"] is True, result

    # In code not checked, a local hides a module: not this tool's to guess.
    hidden = {"main.rue": """const model = @import("model.rue");
const other = @import("other.rue");
fn unused(comptime T: type) -> i32 { let model = other; let p = model.P { a: 1, c: 2 }; p.a }
fn plain() -> i32 { let p = model.P { a: 1, c: 2 }; p.a }
fn main() -> i32 { let p = model.P { a: 1, c: 2 }; let q = other.P { a: 1, c: 2 }; p.a + q.a }
""", "model.rue": "pub struct P { a: i32, c: i32 }\n", "other.rue": "pub struct P { a: i32, c: i32 }\n"}
    result, after = add(hidden, type="model.rue::P", unverified="include")
    assert "let p = model.P { a: 1, c: 2 }; p.a }\nfn plain" in after["main.rue"] and after["main.rue"].count("b: 0") == 2, after
    assert result["possiblyAffected"]["ambiguous"] == 1 and "unused" in result["possiblyAffected"]["sites"][0], result
    assert any("other programs importing" in line and "model.rue" in line for line in result["behaviour"]), result
    result, _ = add("struct P { a: i32 }\nfn main() -> i32 { let p = P { a: 1 }; p.a }\n")
    assert len(result["behaviour"]) == 1, result

    # `main` is the function, `test main` the test.
    both = """struct P { a: i32 }
fn main() -> i32 { let p = P { a: 1 }; p.a }
test "main" { let p = P { a: 2 }; @assert(p.a == 2); }
"""
    assert "P { a: 1, b: 9 }" in add(both, sites=[{"in": "main", "value": "9"}])[1]
    result, after = add(both, sites=[{"in": "test main", "value": "9"}])
    assert "P { a: 1, b: 0 }" in after and "P { a: 2, b: 9 }" in after, after

    # A glob selects tests only when it is written as one; a `*` in a name is
    # itself after a backslash.
    several = """struct P { a: i32 }
fn take() -> i32 { let p = P { a: 1 }; p.a }
test "a*b" { let p = P { a: 2 }; @assert(p.a == 2); }
test "axb" { let p = P { a: 3 }; @assert(p.a == 3); }
fn main() -> i32 { take() }
"""
    for written, values in [("t*", "900"), ("test *", "099"), ("*", "999"), ("test a\\*b", "090"), ("test a*b", "099")]:
        result, after = add(several, sites=[{"in": written, "value": "9"}])
        assert re.findall(r"P { a: \d, b: (\d) }", after) == list(values), (written, after)

    # The layout comes back as it was, whatever ended the list.
    for source in ["struct P {\n    a: i32,\n    c: i32\n}\n\nfn main() -> i32 {\n    let p = P {\n        a: 1,\n        c: 2 // two\n    };\n    p.a\n}\n",
                   "struct P { fn n() -> i32 { 1 } }\n\nfn main() -> i32 { let p = P {}; P.n() }\n"]:
        for text in [source, source.replace("\n", "\r\n")]:
            result, after = add(text)
            assert "\r\n" in text or "\r" not in after, after
            assert after.count("\n") == after.count("\r\n") or "\r" not in text, after
            assert remove(after, field="P.b")[1] == text, after
    # So does a value of several lines, in the file's own line endings.
    lines = "struct P {\n    a: i32,\n}\n\nstruct V { x: i32, y: i32 }\n\nfn zero() -> i32 { 0 }\n\nfn main() -> i32 {\n    let p = P {\n        a: 1,\n    };\n    p.a\n}\n"
    value = "V {\n    x: 1,\n    y: zero(),\n}"
    want = "        a: 1,\n        b: V {\n            x: 1,\n            y: zero(),\n        },\n    };"
    for end in ["\n", "\r\n"]:
        for default in [value, value.replace("\n", "\r\n")]:
            result, after = add(lines.replace("\n", end), fieldType="V", default=default)
            assert want.replace("\n", end) in after, after

    # In a file indented with tabs, so is the value's own depth.
    tabbed = lines.replace("    ", "\t")
    result, after = add(tabbed, fieldType="V", default="V {\n    x: 1,\n    y: (\n        zero()\n    ),\n}")
    assert "\t\tb: V {\n\t\t\tx: 1,\n\t\t\ty: (\n\t\t\t\tzero()\n\t\t\t),\n\t\t},\n" in after, after
    # A name on a later line is looked for where it lands: not at `wrap`,
    # which is as far before `zero` as the two lines were indented.
    wrapped = lines.replace("fn main", "fn wrap(n: i32) -> i32 { n }\n\nfn main")
    result, after = add(wrapped, fieldType="V", default="V {\n    x: 1,\n    y: wrap(" + " " * 11 + "zero()),\n}")
    assert "zero())," in after, result
    # Nor, with tabs, at `two`, as far after `one` as the lines lost.
    wrapped = wrapped.replace("    ", "\t").replace("fn wrap", "fn one() -> i32 { 1 }\n\nfn two() -> i32 { 2 }\n\nfn wrap")
    result, after = add(wrapped, fieldType="V", default="V {\n    x: 1,\n    y: one()+two(),\n}")
    assert "\t\t\ty: one()+two(),\n" in after, result
    # A type function that builds itself is told, not followed for ever.
    endless = "fn Loop(comptime T: type) -> type { struct { n: i32, next: Loop(T) } }\nstruct P { a: i32 }\nfn take(c: i32) -> i32 { let p = P { a: 1 }; p.a }\nfn main() -> i32 { 0 }\n"
    result, _ = add(endless, fieldType="Loop(i32)", default="c", sites=[{"in": "take", "value": "c"}], unverified="include", commit=False)
    assert "cycle" in result["newDiagnostics"][0], result
    # A pattern's struct name binds nothing, its fields do (a preview, so in
    # a function nothing reaches).
    taken = "struct P { a: i32 }\nstruct V { x: i32, y: i32 }\nfn y() -> i32 { 4 }\nfn unused() -> i32 { let V { x, y } = V { x: 1, y: 2 }; let p = P { a: x + y }; p.a }\nfn main() -> i32 { let p = P { a: 1 }; p.a }\n"
    result, after = add(taken, fieldType="V", default="V { x: 1, y: 2 }", unverified="include")
    assert after.count(", b: V { x: 1, y: 2 }") == 2, (result, after)
    result = refused(add(taken, fieldType="V", default="V { x: 1, y: y() }", unverified="include"), "needs-decision")
    assert "`y` is the local" in result["detail"]["sites"][0]["reason"], result

    # A name inside a longer value is checked where it lands.
    made = """struct Item {
    a: i32,
    fn new() -> Item { Item { a: 3 } }
}
struct P { a: i32 }
fn main() -> i32 { let p = P { a: 1 }; p.a }
"""
    assert "P { a: 1, b: Item.new().a }" in add(made, default="Item.new().a")[1]

    # Why a name does not reach a file.
    reach = {"main.rue": "const make = @import(\"make.rue\");\nconst model = @import(\"model.rue\");\nfn main() -> i32 { let p = model.P { a: make.one() }; p.a }\n",
             "make.rue": "const P = @import(\"model.rue\").P;\npub fn one() -> i32 { let p = P { a: 1 }; p.a }\n",
             "model.rue": "pub struct P { a: i32 }\nconst HIDDEN: i32 = 1;\npub const SHOWN: i32 = 2;\n"}
    reasons = [site["reason"] for site in refused(add(reach, type="model.rue::P", default="HIDDEN"), "needs-decision")["detail"]["sites"]]
    assert len(reasons) == 1 and "which this file does not import" in reasons[0], reasons
    reasons = [site["reason"] for site in refused(add(reach, type="model.rue::P", default="SHOWN"), "needs-decision")["detail"]["sites"]]
    assert len(reasons) == 1 and "which this file does not import" in reasons[0], reasons
    # Two structs of that name.
    result = refused(add({"main.rue": "const a = @import(\"a.rue\");\nconst b = @import(\"b.rue\");\nfn main() -> i32 { let p = a.P { a: 1 }; let q = b.P { a: 1 }; p.a + q.a }\n",
                          "a.rue": "pub struct P { a: i32 }\n", "b.rue": "pub struct P { a: i32 }\n"}), "ambiguous")
    assert "a.rue" in json.dumps(result) and "b.rue" in json.dumps(result), result

    # A result quotes only part of a long line.
    filler = ", ".join(["1"] * 4000)
    for body in [f"let p = P {{ a: 1 }}; let x = [{filler}]; x[0] + p.a", f"let x = [{filler}]; let p = P {{ a: 1 }}; x[0] + p.a"]:
        result, _ = add(f"struct P {{ a: i32 }}\nfn main() -> i32 {{ {body} }}\n", default="true", commit=False)
        assert result["newDiagnostics"] and len(json.dumps(result)) < 2000 and "P { a: 1, b: true }" in result["newDiagnostics"][0], len(json.dumps(result))
    close(process)

    with tempfile.TemporaryDirectory(prefix="rue-cli-") as directory:
        base = pathlib.Path(directory)
        (base / "main.rue").write_text(DESTRUCTOR)
        # A dry run that a commit would refuse says so in its status.
        flags = ["add-field", "--root", "main.rue", "--type", "P", "--field", "b", "--field-type", "i32", "--default"]
        assert [cli(flags + [value], cwd=directory)[0] for value in ("0", "true")] == [0, 1]
        assert cli(flags + ["true", "--commit"], cwd=directory)[0] == 1
        # Both tools as steps of a script, whose result repeats the change.
        steps = [{"tool": "add-field", "type": "P", "field": "b", "fieldType": "i32", "default": "0"},
                 {"tool": "remove-field", "field": "P.c", "allowDropChange": True},
                 {"tool": "remove-field", "field": "P.b"}]
        (base / "steps.jsonl").write_text("".join(json.dumps(step) + "\n" for step in steps))
        status, output, error = cli(["script", "steps.jsonl", "--root", "main.rue", "--commit"], cwd=directory)
        assert status == 0 and output["behaviourChanged"] is True and output["behaviour"][0].startswith("BEHAVIOUR CHANGE"), (output, error)
        assert (base / "main.rue").read_text() == DESTRUCTOR.replace(", c: D }", " }").replace(", c: D { n: 1 } }", " }")


VARIANT_MAIN = """const geo = @import("geo.rue");
const S = geo.Shape;

enum Wrap { One(geo.Shape), Two(geo.Shape, bool), None }

fn name(s: geo.Shape) -> i32 {
    match s {
        geo.Shape.Circle(_) => 1,
        // Flat.
        geo.Shape.Empty => 2,
    }
}

fn short(s: S) -> i32 { match s { S.Circle(r) => r, S.Empty => 0 } }

fn wild(s: S) -> i32 {
    match s {
        S.Empty => 0,
        _ => 1,
    }
}

fn nested(w: Wrap) -> i32 {
    match w {
        Wrap.One(S.Circle(r)) => r,
        Wrap.One(S.Empty) => 0,
        Wrap.Two(_, b) => if b { 1 } else { 0 },
        Wrap.None => 3,
    }
}

test "a shape" {
    let s = S.Circle(1);
    let r = match s { S.Circle(r) => r, S.Empty => 0 };
    @assert(r == 1);
}

fn main() -> i32 {
    let e = S.Empty;
    let t = other();
    if e == S.Empty { name(e) + short(e) + wild(e) + nested(Wrap.One(e)) + geo.area(e) + t } else { 0 }
}

// Another enum of the same name.
enum Shape { Circle, Empty }

fn other() -> i32 { match Shape.Empty { Shape.Circle => 1, Shape.Empty => 0 } }
"""
VARIANT_GEO = """const ZERO: i32 = 0;
pub fn unit() -> i32 { 1 }
pub enum Shape {
    Circle(i32),
    // Nothing.
    Empty,
}

pub fn area(s: Shape) -> i32 {
    match s {
        Shape.Circle(r) => r * r,
        Shape.Empty => ZERO,
    }
}
"""


def layout_tests():
    """A place that measures a type holding the changed one sees its new layout."""
    process = server()
    rest = """struct W { c: T, k: i32 }
struct Far { w: [W; 2] }
struct Near { p: ptr const T, k: i32 }
struct Own { c: T, fn size() -> i32 { @intCast(@size_of(Self)) } }
struct Not { k: i32, fn size() -> i32 { @intCast(@size_of(Self)) } }
const Also = W;
fn Box(comptime U: type) -> type { struct { v: U } }
fn any(comptime U: type) -> i32 { @intCast(@size_of(U)) }
fn main() -> i32 {
    MEASURED
}
"""
    tools = [
        ("enum T { A, B }", "add-variant", {"type": "T", "variant": "C(i64, i64)"}),
        ("enum T { A, B, C(i64, i64) }", "remove-variant", {"variant": "T.C"}),
        ("struct T { a: i32 }", "add-field", {"type": "T", "field": "b", "fieldType": "i64", "default": "0"}),
        ("struct T { a: i32, b: i64 }", "remove-field", {"field": "T.b"}),
    ]
    generic = "any: `@size_of(U)` may measure it"
    own = "size: `@size_of(Self)`"
    cases = [(written, False) for written in ["@size_of(i32)", "@size_of(Near)", "@align_of(ptr const W)", "@size_of([i32; 3])", "@size_of(Not)"]]
    cases += [(written, True) for written in ["@size_of(T)", "@size_of(W)", "@align_of(W)", "@offset_of(W, k)", "@size_of(Far)", "@size_of([T; 3])", "@size_of(Also)", "@size_of(Box(T))"]]
    for declared, tool, arguments in tools:
        base = [line for line in rest.splitlines(True) if "comptime U: type) -> i32" not in line and "struct Own" not in line]
        for written, measures in cases:
            source = declared + "\n" + "".join(base).replace("MEASURED", f"@intCast({written})")
            result, after = run_on_files(process, tool, source, arguments, True)
            assert after != source, result
            rows = (result.get("review") or {}).get("sites", [])
            same = any("results stay the same" in line for line in result["behaviour"])
            said = any("the layout can change; 1 place measures it" in line for line in result["behaviour"])
            assert [row.split("main: ")[-1] for row in rows] == ([f"`{written}`"] if measures else []), (tool, written, result)
            assert result["behaviourMayChange"] == said == measures and same != measures, (tool, written, result)
            assert result["behaviourChanged"] is False, result
        # A type parameter may be the type, and `Self` is the one around it.
        source = declared + "\n" + rest.replace("MEASURED", "any(W) + Own.size() + Not.size()")
        result, _ = run_on_files(process, tool, source, arguments, True)
        rows = result["review"]["sites"]
        assert len(rows) == 2 and rows[0].endswith(own) and rows[1].endswith(generic), (tool, result)
        assert result["behaviourMayChange"] and any("2 places measure it" in line for line in result["behaviour"]), result
        # A name that a parameter hides may be another type, and so may one
        # that a function decides.
        for written, made in [("@size_of(Near)", "fn made(comptime Near: type) -> i32 { @intCast(@size_of(Near)) }"),
                              ("@size_of(Made())", "fn Made() -> type { if true { W } else { i32 } }\nfn made(comptime U: type) -> i32 { @intCast(@size_of(Made())) }")]:
            source = declared + "\n" + "".join(base).replace("MEASURED", "made(i32)") + made + "\n"
            result, _ = run_on_files(process, tool, source, arguments, True)
            rows = result["review"]["sites"]
            assert len(rows) == 1 and rows[0].endswith(f"made: `{written}` may measure it"), (tool, result)
    close(process)


def variant_tests():
    """add-variant and remove-variant: the enum and every match that names its variants."""
    process = server()

    def add(files, type_name="E", variant="C", commit=True, **extra):
        return run_on_files(process, "add-variant", files, dict({"type": type_name, "variant": variant}, **extra), commit)

    def remove(files, variant="E.C", commit=True, **extra):
        return run_on_files(process, "remove-variant", files, dict({"variant": variant}, **extra), commit)

    def refused(outcome, reason):
        result = outcome[0]
        assert result.get("refused") == reason, result
        return dict(result.get("detail") or {}, message=result["message"])

    def program(body, rest="", declared="enum E { A, B(i32) }"):
        return f"{declared}\n{rest}fn main() -> i32 {{ let e = E.B(3); {body} }}\n"

    files = {"main.rue": VARIANT_MAIN, "geo.rue": VARIANT_GEO}
    # An arm in every match that needs one, spelled as its neighbours, in
    # order; a match with an arm for the rest is listed.
    result, after = add(files, "geo.rue::Shape", "Rect(i32, i32)", bind=["w", "h"], default="w * unit()", after="Circle")
    main, geo = after["main.rue"], after["geo.rue"]
    assert result["variant"] == "Shape.Rect" and result["sites"] == {"arms": 5, "covered": 1, "review": 2}, result
    assert "    Circle(i32),\n    Rect(i32, i32),\n    // Nothing.\n    Empty,\n" in geo, geo
    assert "r * r,\n        Shape.Rect(w, _) => w * unit(),\n        Shape.Empty => ZERO" in geo, geo
    assert "(_) => 1,\n        geo.Shape.Rect(w, _) => w * geo.unit(),\n        // Flat.\n" in main, main
    assert main.count("S.Circle(r) => r, S.Rect(w, _) => w * geo.unit(), S.Empty => 0 }") == 2, main
    assert "        Wrap.One(S.Rect(w, _)) => w * geo.unit(),\n        Wrap.One(S.Empty)" in main and "Two(S" not in main, main
    assert main.split("// Another enum")[1] == VARIANT_MAIN.split("// Another enum")[1], main
    [wild, compared] = result["review"]["sites"]
    assert wild.endswith("main.rue:17 wild: `S.Rect` takes its `_` arm") and compared.endswith("main.rue:41 main: `==` with `Shape.Empty`"), result
    assert "no existing code builds `Shape.Rect`" in result["behaviour"][0] and "1 match gives it to an arm" in result["behaviour"][1], result
    assert any("other programs importing" in line for line in result["behaviour"]), result
    # And back: the program it started from, whichever arms were added.
    back, undone = remove(after, "geo.rue::Shape.Rect")
    assert undone == files and back["sites"] == {"arms": 5, "review": 5}, (back, undone)
    assert any(line.endswith("short: removed `S.Rect(w, _) => w * geo.unit()`") for line in back["review"]["sites"]), back
    assert "the 5 arms removed never ran" in back["behaviour"][0], back

    # sites gives some matches another value, written as it is there, and one
    # with an arm for the rest an arm of its own before that.
    block = "{\n    let a = h;\n    a + r\n}"
    result, after = add(files, "geo.rue::Shape", "Rect(i32, i32)", bind=["r", "h"], default="0",
                        sites=[{"in": "wild", "value": "h"}, {"in": "*.rue::area", "value": block}, {"in": "main.rue::n*", "value": "7"}])
    main, geo = after["main.rue"], after["geo.rue"]
    assert result["sites"] == {"arms": 6, "covered": 0, "review": 1, "selected": 4}, result
    assert "ZERO,\n        Shape.Rect(r, h) => {\n            let a = h;\n            a + r\n        },\n    }" in geo, geo
    assert "S.Empty => 0,\n        S.Rect(_, h) => h,\n        _ => 1," in main, main
    assert "geo.Shape.Rect(_, _) => 7," in main and "Wrap.One(S.Rect(_, _)) => 7," in main, main
    assert main.count("S.Empty => 0, S.Rect(_, _) => 0 }") == 2, main
    assert remove(after, "geo.rue::Shape.Rect")[1] == files
    # The last that selects a match wins.
    after = add(files, "geo.rue::Shape", "Flat", default="0", sites=[{"in": "wild", "value": "5"}, {"in": "w*", "value": "6"}])[1]
    assert "S.Flat => 6," in after["main.rue"] and "=> 5" not in after["main.rue"], after
    missing = refused(add(files, "geo.rue::Shape", "Flat", default="0", sites=[{"in": "other", "value": "1"}]), "no-such-site")
    assert missing["matches"]["count"] == 6, missing
    # Without a default, the matches that need a value are listed.
    asked = refused(add(files, "geo.rue::Shape", "Flat", sites=[{"in": "area", "value": "1"}]), "needs-decision")
    assert asked["count"] == 4 and "what `geo.Shape.Flat` gives here" in asked["sites"][0]["reason"] and "default" in asked["message"], asked
    # An alias names the same enum.
    assert add(files, "S", "Flat", default="0")[1] == add(files, "geo.rue::Shape", "Flat", default="0")[1]
    # A default that cannot reach a match is asked for there.
    assert add(files, "geo.rue::Shape", "Flat", default="ZERO")[1]["main.rue"].count(" => geo.ZERO") == 4
    apart = {"main.rue": VARIANT_MAIN.replace('"geo.rue"', '"sub/geo.rue"'), "sub/geo.rue": VARIANT_GEO}
    asked = refused(add(apart, "sub/geo.rue::Shape", "Flat", default="ZERO"), "needs-decision")
    assert asked["count"] == 4 and "private" in asked["sites"][0]["reason"] and "default" not in asked["message"], asked

    # Patterns around the enum: one arm for each set of them, none where
    # another arm takes the new variant.
    pair = """enum A { X, Y }
enum P { Two(A, A), None }
fn f(p: P) -> i32 {
    match p {
        P.Two(A.X, A.X) => 1,
        P.Two(A.X, A.Y) => 2,
        P.Two(A.Y, _) => 3,
        P.None => 4
    }
}
fn main() -> i32 { f(P.Two(A.X, A.X)) + f(P.None) + f(P.Two(A.Y, A.Y)) }
"""
    asked = refused(add(pair, "A", "Z", default="9"), "needs-decision")
    assert asked["count"] == 2 and "tell apart the other values around `P.Two(A.Z, _)`" in asked["sites"][0]["reason"], asked
    result, after = add(pair, "A", "Z", sites=[{"in": "f", "value": "9"}])
    assert after.count("P.Two(A.Z, _) => 9,") == 1 and after.count("P.Two(_, A.Z) => 9,") == 1, after
    assert remove(after, "A.Z")[1] == pair
    for covering in ["P.Two", "P.Two(_, _)", "P.Two(a, b)", "_"]:
        source = pair.replace("P.Two(A.Y, _)", covering)
        result, after = add(source, "A", "Z", default="9")
        assert result["sites"] == {"arms": 0, "covered": 2, "review": 2}, (covering, result)
        assert after == source.replace("X, Y }", "X, Y, Z }") and f"takes its `{covering}` arm" in result["review"]["sites"][0], result
    # An enum named in a generic enum's own arguments binds nothing.
    for head in ["std.result.Result(i32, E)", "Re(i32, E)", "R"]:
        source = f"""const std = @import("std");
const Re = std.result.Result;
const R = std.result.Result(i32, E);
enum E {{ A, B(i32) }}
fn k(r: R) -> i32 {{
    match r {{
        {head}.Err(E.A) => 1,
        {head}.Err(E.B(x)) => x,
        {head}.Ok(v) => v,
    }}
}}
fn main() -> i32 {{ k(R.Ok(1)) + k(R.Err(E.A)) }}
"""
        result, after = add(source, variant="C(i32)", bind=["x"], default="x")
        assert f"=> x,\n        {head}.Err(E.C(x)) => x,\n" in after, after
        assert remove(after)[1] == source
    # A struct pattern takes any struct.
    source = """struct T { v: i32 }
enum E { A(T), B }
enum W { O(E, T), N }
fn unused(w: W) -> i32 { match w { W.O(E.A(T { v }), T { v: u }) => v + u, W.O(E.B, _) => 0, W.N => 1 } }
fn main() -> i32 { match E.A(T { v: 1 }) { E.A(t) => t.v, E.B => 0 } }
"""
    result, after = add(source, default="5", unverified="include")
    assert "W.O(E.B, _) => 0, W.O(E.C, _) => 5, W.N => 1 }" in after and "E.B => 0, E.C => 5 }" in after, after

    # Order: after the variant declared before it when the arms follow the
    # declaration, else last of the group.
    three = "enum E { A, B(i32), D }"
    for arms, where, expected in [
        ("E.A => 0, E.B(x) => x, E.D => 2", {"before": "A"}, "E.C => 9, E.A => 0, E.B(x) => x, E.D => 2"),
        ("E.A => 0, E.B(x) => x, E.D => 2", {"after": "B"}, "E.A => 0, E.B(x) => x, E.C => 9, E.D => 2"),
        ("E.A => 0, E.B(x) => x, E.D => 2", {}, "E.A => 0, E.B(x) => x, E.D => 2, E.C => 9"),
        ("E.D => 2, E.A => 0, E.B(x) => x,", {"after": "A"}, "E.D => 2, E.A => 0, E.B(x) => x, E.C => 9,"),
    ]:
        source = program(f"match e {{ {arms} }}", declared=three)
        after = add(source, default="9", **where)[1]
        assert f"{{ {expected} }}" in after, after
        assert remove(after)[1] == source, after
    asked = refused(add(program("0"), after="Z", default="0"), "unknown-variant")
    assert asked["variants"] == ["A", "B"], asked
    refused(add(program("0"), after="A", before="B", default="0"), "bad-arguments")

    # Code the compiler cannot check, and then the same where it can.
    source = program("match e { E.A => 0, E.B(x) => x }", "fn idle(comptime T: type, e: E) -> i32 { match e { E.A => 0, E.B(x) => x } }\nfn open(e: E) -> i32 { match e { E.A => 0, _ => 1 } }\n")
    plain = source.replace("comptime T: type, ", "")
    result, after = add(plain, default="9")
    assert after.count("E.C => 9") == 2 and "possiblyAffected" not in result and remove(after)[1] == plain, (result, after)
    unsure = refused(add(source, default="9"), "unverified-sites")
    assert unsure["count"] == 1 and unsure["sites"][0].endswith("2 idle"), unsure
    result, after = add(source, default="9", unverified="include")
    assert after.count("E.C => 9") == 2 and result["sites"]["covered"] == 1 and "possiblyAffected" not in result, (result, after)
    assert refused(remove(after), "unverified-sites")["count"] == 1
    assert remove(after, unverified="include")[1] == source
    result, after = add(source, default="9", unverified="skip")
    assert after.count("E.C => 9") == 1 and result["possiblyAffected"]["count"] == 1, (result, after)
    # A name that may be another type is never changed.
    source = program("match e { E.A => 0, E.B(x) => x }", "fn gen(comptime E: type, e: E) -> i32 { match e { E.A => 0, E.B(x) => x } }\n")
    result, after = add(source, default="9", unverified="include")
    assert result["possiblyAffected"]["ambiguous"] == 1 and after.count("E.C => 9") == 1, (result, after)
    assert add(source, default="9")[1] == after
    source = program("match e { E.A => 0, E.B(x) => x }", "enum W { O(E) }\nfn gen(comptime E: type, w: W) -> i32 { match w { W.O(E.A) => 0, W.O(E.B(x)) => x } }\n")
    result, after = add(source, default="9", unverified="include")
    assert result["possiblyAffected"]["ambiguous"] == 1 and after.count("E.C => 9") == 1, (result, after)
    # Nor is one with such a name beside a sure one a reason to refuse.
    result, after = add(source.replace("W.O(E.A)", "W.O(Sure.A)").replace("enum W", "const Sure = E;\nenum W"), default="9")
    assert result["possiblyAffected"]["ambiguous"] == 1 and after.count("=> 9") == 1, (result, after)
    empty = "enum E {}\nfn none(comptime T: type, e: E) -> i32 { match e {} }\nfn main() -> i32 { 0 }\n"
    refused(add(empty.replace("comptime T: type, ", ""), default="9"), "new-diagnostics")
    result, after = add(empty, default="9")
    assert after.startswith("enum E { C }\n") and result["possiblyAffected"]["sites"][0].endswith("2 none"), (result, after)

    # A local of the default's name, and one that bind hides.
    source = program("let one = 5; one + match e { E.A => 0, E.B(x) => x }", "fn one() -> i32 { 1 }\n")
    asked = refused(add(source, default="one()"), "needs-decision")
    assert "`one` is the local declared on line 3" in asked["sites"][0]["reason"], asked
    result, after = add(source, variant="C(i32)", bind=["one"], default="{ let y = one; y }")
    assert "E.C(one) => { let y = one; y } }" in after, after

    # What the check finds is told, and nothing is written.
    source = program("match e { E.A => 0, E.B(x) => x }", "linear struct L { v: i32 }\n")
    assert "E0206" in refused(add(source, default="true"), "new-diagnostics")["newDiagnostics"][0]
    assert "E0204" in refused(add(source, variant="C(Nope)", default="1"), "new-diagnostics")["newDiagnostics"][0]
    assert "E0201" in refused(add(source, default="nope"), "needs-decision")["newDiagnostics"][0]
    assert "E0486" in refused(add(source, variant="C(L)", default="1"), "new-diagnostics")["newDiagnostics"][0]
    result, _ = add(source.replace("linear ", ""), variant="C(L)", default="1")
    assert not any("linear" in line for line in result["behaviour"]), result
    source = program("0", "linear struct L { v: i32 }\nfn use(l: L) -> i32 { l.v }\n").replace("let e = E.B(3); ", "")
    result, after = add(source, variant="C(L)", default="1")
    assert any("`L` is linear, so a `E` is now linear too" in line for line in result["behaviour"]), result
    assert any("`L` is linear, so without `C`" in line for line in remove(after)[0]["behaviour"]), after

    # Arguments.
    source = program("match e { E.A => 0, E.B(x) => x }", "struct T { v: i32 }\nfn f() -> i32 { 0 }\n")
    for wrong in ["C,D", "C(i32", "// x\nC", "C } fn x() {", "", "C()"]:
        assert "one variant" in refused(add(source, variant=wrong, default="0"), "bad-arguments")["message"]
    for names, message in [(["x"], "bind names 1 value, and `C(i32, i32)` has 2 values"), (["x", "x"], "twice"), (["x", "1"], "not a name")]:
        assert message in refused(add(source, variant="C(i32, i32)", bind=names, default="0"), "bad-arguments")["message"]
    refused(add(source, variant="B", default="0"), "name-taken")
    for wrong in ["T", "f", "E.A"]:
        refused(add(source, type_name=wrong, default="0"), "not-an-enum")
    for wrong in ["T.v", "f", "E"]:
        refused(remove(source, wrong), "not-a-variant")
    # std's are not the program's to change.
    outside = 'const std = @import("std");\nfn main() -> i32 { match std.cmp.Ordering.Less { std.cmp.Ordering.Less => 0, _ => 1 } }\n'
    for outcome in [add(outside, "cmp.rue::Ordering", default="0"), remove(outside, "cmp.rue::Ordering.Equal")]:
        refused(outcome, "standard-library")
    for tool, arguments in [("add-variant", {"root": "x", "type": "E", "variant": "C", "value": "0"}), ("remove-variant", {"root": "x", "variant": "E.C", "default": "0"})]:
        send(process, tool_call("unknown-" + tool, tool, arguments))
        assert_rpc_error(receive_id(process, "unknown-" + tool), -32602)

    # A variant that is a value somewhere stays.
    source = program("if e == E.A { 1 } else { match e { E.A => 0, E.B(x) => x } }", "const K = E;\nfn g() -> E { K.A }\n").replace("{ let e", "{ let g = g(); let e")
    built = refused(remove(source, "E.A"), "still-built")
    assert built["count"] == 2, built
    source = program("if e == K { 1 } else { 0 }", "const K: E = E.A;\n")
    built = refused(remove(source, "E.A"), "still-built")
    assert built["count"] == 1 and built["sites"][0].endswith("3 main: construct"), built
    source = program("match e { E.A => 0, E.B(x) => x }", "fn idle(comptime T: type) -> E { E.A }\n")
    assert refused(remove(source.replace("comptime T: type", ""), "E.A"), "still-built")["count"] == 1
    assert refused(remove(source, "E.A"), "unverified-sites")["sites"][0].endswith("2 idle: unanalysed")
    result, after = remove(source, "E.A", unverified="skip")
    assert "enum E { B(i32) }" in after and "match e { E.B(x) => x }" in after and result["unverified"]["count"] == 1, (result, after)
    # Neighbouring arms go together, with or without a comma at the end.
    for arms, kept in [
        ("E.C(1) => 1, E.C(_) => 2, E.A => 0, E.B(x) => x", "E.A => 0, E.B(x) => x"),
        ("E.A => 0, E.C(1) => 1, E.C(_) => 2, E.B(x) => x,", "E.A => 0, E.B(x) => x,"),
        ("\n        E.A => 0,\n        E.B(x) => x,\n        // Gone.\n        E.C(O.Y) => 1,\n        E.C(O.Z) => 2\n   ", "\n        E.A => 0,\n        E.B(x) => x\n   "),
    ]:
        declared = "enum O { Y, Z }\nenum E { A, B(i32), C(O) }"
        arms = arms.replace("E.C(1)", "E.C(O.Y)")
        source = program(f"match e {{ {arms} }}", declared=declared)
        result, after = remove(source)
        assert after == source.replace(arms, kept).replace(", C(O)", "") and result["sites"]["arms"] == 2, after

    # An enum may be left without variants.
    alone = "enum E { A }\nfn main() -> i32 { 0 }\n"
    result, after = remove(alone, "E.A")
    assert "enum E {}" in after and "`E` has no variants left" in result["behaviour"][1], (result, after)
    assert not any("no variants left" in line for line in remove(program("0"), "E.A")[0]["behaviour"])
    # A variant of another enum in code nothing calls is not in the way.
    source = program("match e { E.A => 0, E.B(x) => x }", "enum F { A, G }\nfn idle() -> F { F.A }\n")
    result, after = remove(source, "E.A")
    assert "enum E { B(i32) }" in after and "F.A" in after and "unverified" not in result, (result, after)
    for hidden in ["fn idle(comptime F: type) -> F { F.A }", "const G = E;\nfn idle(comptime T: type) -> G { G.A }", "fn idle() -> i32 { nope.A }"]:
        unsure = source.replace("fn idle() -> F { F.A }", hidden)
        assert refused(remove(unsure, "E.A"), "unverified-sites")["count"] == 1, hidden

    # An alias of the same enum elsewhere is not another one; a second enum is.
    aliased = {"main.rue": 'const geo = @import("geo.rue");\nconst Shape = geo.Shape;\nfn main() -> i32 { match Shape.A { Shape.A => 0 } }\n', "geo.rue": "pub enum Shape { A }\n"}
    assert add(aliased, "Shape", "Flat", default="1")[1]["geo.rue"] == "pub enum Shape { A, Flat }\n"
    two = {"main.rue": aliased["main.rue"].replace("const Shape = geo.Shape;", "enum Shape { A }").replace("{ match", "{ geo.u() + match"),
           "geo.rue": "pub enum Shape { A }\npub fn u() -> i32 { 0 }\n"}
    assert add(two, "Shape", "Flat", default="1")[0].get("refused") == "ambiguous"

    # A comma after the last type is not kept.
    source = program("match e { E.A => 0, E.B(x) => x }")
    result, after = add(source, variant="C(i32, bool,)", default="1")
    assert "B(i32), C(i32, bool) }" in after and "E.C(_, _) => 1" in after and result["variant"] == "E.C", after

    # An arm before the new one that takes some of its values.
    nested = """enum E { A, B }
enum P { Two(E, E), None }
fn f(p: P) -> i32 {
    match p {
        P.None => 0,
        P.Two(E.A, x) => 1,
        P.Two(_, E.A) => 2,
        P.Two(_, E.B) => 3,
        P.Two(E.B, _) => 4,
    }
}
fn main() -> i32 { f(P.Two(E.A, E.B)) + f(P.None) + f(P.Two(E.B, E.B)) }
"""
    result, after = add(nested, default="9")
    assert result["sites"] == {"arms": 2, "covered": 0, "review": 3}, (result, after)
    assert [line.split("4 f: some ")[1] for line in result["review"]["sites"]] == [
        "`P.Two(E.C, _)` take its `P.Two(_, E.A)` arm",
        "`P.Two(E.C, _)` take its `P.Two(_, E.B)` arm",
        "`P.Two(_, E.C)` take its `P.Two(E.A, x)` arm",
    ], result

    # Tabs and CRLF are kept.
    source = "enum E {\r\n\tA,\r\n}\r\nfn main() -> i32 {\r\n\tmatch E.A {\r\n\t\tE.A => 0,\r\n\t}\r\n}\r\n"
    result, after = add(source, default="{\n    1\n}")
    assert after == source.replace("\tA,\r\n", "\tA,\r\n\tC,\r\n").replace("=> 0,\r\n", "=> 0,\r\n\t\tE.C => {\r\n\t\t\t1\r\n\t\t},\r\n"), after
    assert remove(after)[1] == source
    close(process)

    # In a script: build the new variant once it is there, and the other way.
    with tempfile.TemporaryDirectory(prefix="rue-cli-") as directory:
        base = pathlib.Path(directory)
        source = program("match e { E.A => 0, E.B(x) => x }")
        (base / "main.rue").write_text(source)
        steps = [{"tool": "add-variant", "type": "E", "variant": "C(i32)", "bind": ["n"], "default": "n"},
                 {"tool": "rewrite", "rules": [{"pattern": "E.B(3)", "template": "E.C(3)"}]},
                 {"tool": "remove-variant", "variant": "E.B"}]
        (base / "steps.jsonl").write_text("".join(json.dumps(step) + "\n" for step in steps))
        status, output, error = cli(["script", "steps.jsonl", "--root", "main.rue", "--commit"], cwd=directory)
        assert status == 0, (output, error)
        after = (base / "main.rue").read_text()
        assert after == "enum E { A, C(i32) }\nfn main() -> i32 { let e = E.C(3); match e { E.A => 0, E.C(n) => n } }\n", after


def outline_show_tests():
    """Narrow outlines and bounded shows."""
    process = server()
    with tempfile.TemporaryDirectory() as directory:
        base = pathlib.Path(directory)
        long_body = "".join(f"    x += {index};\n" for index in range(3000))
        files = {
            "main.rue": """const lib = @import("lib.rue");
enum Route { Direct, Indirect(i32) }
struct Router {
    route_count: i32,
    fn route(borrow self, to: i32) -> i32 { self.route_count + to }
    fn cost(borrow self) -> i32 { 1 }
}
fn find_route() -> i32 { 1 }
fn main() -> i32 { let r = Router { route_count: 1 }; r.route(1) + r.cost() + find_route() + lib.long() + lib.reroute() }
""",
            "lib.rue": "const LIMIT: i32 = 1;\npub fn reroute() -> i32 { LIMIT }\npub fn long() -> i32 {\n    let mut x = 0;\n" + long_body + "    x\n}\n",
        }
        for name, text in files.items():
            (base / name).write_text(text)
        root = str(base / "main.rue")

        def outline(**arguments):
            return handle_call(process, "outline", dict(arguments, root=root))[0]

        def handles(**arguments):
            result = outline(**arguments)
            found = sorted(row[0] for rows in result["modules"].values() for row in rows)
            assert result["count"] == len(found), result
            return found

        # A name is part of the name, whatever the case; a glob is all of it.
        assert handles(name="ROUTE", kind="fn") == ["Router.cost", "Router.route", "find_route", "reroute"]
        assert handles(name="*route", kind="fn") == ["Router.route", "find_route", "reroute"]
        assert handles(name="?eroute") == ["reroute"] and handles(name="route?") == ["Router"]
        assert handles(name="Router.*") == ["Router.cost", "Router.route", "Router.route_count"]
        assert handles(name="Router::cost") == handles(name="main.rue::Router.cost") == ["Router.cost"]
        assert handles(name="*o*t*e", kind="type") == ["Route"] and handles(name="nothing") == []
        assert handles(kind="type") == ["Route", "Router"] and handles(kind="const") == ["LIMIT"]
        assert handles(kind="variant") == ["Route.Direct", "Route.Indirect"] and handles(kind="field") == ["Router.route_count"]
        assert handles(kind="mod") == ["lib"] and handles(name="l", kind="fn", module="lib.rue") == ["long"]
        # Terse: the same handles by module and kind, without members, which
        # are counted, unless something asks for them.
        terse = outline(terse=True)
        paths = sorted(terse["modules"])
        assert terse["modules"][paths[0]] == {"const": ["LIMIT"], "fn": ["reroute", "long"]}, terse
        assert terse["modules"][paths[1]] == {"enum": ["Route"], "struct": ["Router"], "method": ["Router.route", "Router.cost"],
                                              "fn": ["find_route", "main"]}, terse
        assert terse["omitted"] == {"field": 1, "mod": 1, "variant": 2} and terse["count"] == 9 and "columns" not in terse, terse
        terse = outline(terse=True, name="route_count")
        assert terse["modules"][paths[1]] == {"field": ["Router.route_count"]} and "omitted" not in terse, terse
        terse = outline(terse=True, limit=3)
        assert terse["count"] == 9 and terse["more"] == 6 and sum(len(names) for kinds in terse["modules"].values() for names in kinds.values()) == 3, terse
        assert outline(terse=True, references=True)["refused"] == "bad-arguments"
        assert outline(name="")["refused"] == "bad-arguments"
        assert handles(kind="method") == ["Router.cost", "Router.route"] and handles(kind="struct") == ["Router"]
        assert handles(kind="enum") == ["Route"] and handles(kind="assoc") == []
        for bad in [{"kind": "methods"}, {"kind": ["fn"]}, {"terse": "yes"}, {"names": "x"}]:
            assert_rpc_error(raw_call(process, "outline", dict(bad, root=root)), -32602)

        # A handle's module prefix is searched only for a name that has one.
        write_program(directory, "twice", {"main.rue": "const lib = @import(\"lib.rue\");\nfn f() -> i32 { 1 }\nfn main() -> i32 { f() + lib.f() }\n",
                                           "lib.rue": "pub fn f() -> i32 { 2 }\n"})
        for name, wanted in [("lib", []), ("lib.rue::f", ["lib.rue::f"]), ("*.rue::f", ["lib.rue::f", "main.rue::f"]), ("lib.rue::*", ["lib.rue::f"]),
                           ("main.rue::*", ["main.rue::f", "main"]), ("ib.rue::f", []), ("other.rue::*", [])]:
            result, _ = handle_call(process, "outline", {"root": str(base / "twice/main.rue"), "name": name, "kind": "fn"})
            assert [row[0] for rows in result["modules"].values() for row in rows] == wanted, (name, result)

        def show(*names, **arguments):
            return handle_call(process, "show", dict(arguments, root=root, handles=list(names)))[0]

        # The header alone; part of one declaration by file line.
        result = show("Router.route", "Route", form="signature")
        assert [entry["signature"] for entry in result["declarations"]] == ["fn route(borrow self, to: i32) -> i32", "enum Route"], result
        assert "source" not in result["declarations"][0] and "calls" not in result["declarations"][0], result
        entry = show("long", lines=[4, 6])["declarations"][0]
        assert entry["source"] == "    let mut x = 0;\n    x += 0;\n    x += 1;\n" and entry["lines"] == [4, 6], entry
        entry = show("long", lines=[1, 3])["declarations"][0]
        assert entry["source"] == "pub fn long() -> i32 {\n" and entry["lines"] == [3, 3], entry
        entry = show("long", lines=[3004, 9999])["declarations"][0]
        assert entry["source"] == "    x += 2999;\n    x\n}" and entry["lines"] == [3004, 3006], entry
        result = show("long", lines=[1, 2])
        assert result["refused"] == "bad-arguments" and "lines 3 to 3006" in result["message"], result
        for names, arguments in [(["reroute", "long"], {"lines": [2, 3]}), (["long"], {"lines": [5, 4]}), (["long"], {"lines": [5]}),
                                 (["long"], {"lines": [3, 4], "form": "dense"}), (["long"], {"lines": [3, 4], "form": "signature"})]:
            assert show(*names, **arguments)["refused"] == "bad-arguments", (names, arguments)
        assert_rpc_error(raw_call(process, "show", {"root": root, "handles": ["long"], "lines": [0, 4]}), -32602)
        # A long result ends at a whole line and says how to read on, which
        # reads all of it; what no longer fits is named.
        source = files["lib.rue"][files["lib.rue"].index("pub fn long"):].rstrip("\n")
        result = show("find_route", "long", "main", "Router")
        assert len(json.dumps(result)) < 40000, len(json.dumps(result))
        assert [entry["handle"] for entry in result["declarations"]] == ["find_route", "long"], result["declarations"][2:]
        assert result["more"] == {"count": 2, "handles": ["main", "Router"]}, result["more"]
        entry, read = result["declarations"][1], ""
        while "truncated" in entry:
            assert entry["source"].endswith("\n"), entry["source"][-20:]
            read += entry["source"]
            following = json.loads(entry["truncated"].split("lines: ")[1])
            entry = show("long", lines=following)["declarations"][0]
        assert read + entry["source"] == source
        # Pages the caller chooses join to the whole too.
        assert "".join(show("long", lines=page)["declarations"][0]["source"] for page in ([3, 999], [1000, 1999], [2000, 3006])) == source
        entry = show("long", form="dense")["declarations"][0]
        assert len(entry["dense"]) <= 24000 and "lines" in entry["truncated"], entry.keys()

        # A declaration that starts in the last of the room is left for the
        # next call whole, never cut inside a line; one long line is shown in
        # part, with what comes after it still within reach.
        big = "fn big() -> i32 {\n" + "    // filler filler filler\n" * 10
        big += "    // " + "x" * (23988 - len(big) - len("    // \n    1\n}")) + "\n    1\n}"
        wide = "fn wide() -> i32 {\n    // " + "é" * 13000 + "\n    1\n}"
        assert len(big) == 23988
        room = write_program(directory, "room", {"main.rue": big + "\nfn tiny() -> i32 { 2 }\nfn tiny2() -> i32 { 3 }\n" + wide
                             + "\nfn main() -> i32 { big() + tiny() + tiny2() + wide() }\n"}) / "main.rue"
        for form in ["source", "dense"]:
            names = ["big", "tiny", "main"] if form == "source" else ["wide", "tiny", "main"]
            result, _ = handle_call(process, "show", {"root": str(room), "handles": names, "form": form})
            if form == "source":
                assert [entry["source"] for entry in result["declarations"]] == [big], result["declarations"][1:]
                assert "truncated" not in result["declarations"][0] and result["more"] == {"count": 2, "handles": ["tiny", "main"]}, result["more"]
            else:
                assert len(result["declarations"]) == 3, result
        first = wide.index("é") and (big + "\n\n\n").count("\n") + 1
        result, _ = handle_call(process, "show", {"root": str(room), "handles": ["wide"]})
        entry = result["declarations"][0]
        assert entry["source"] == "fn wide() -> i32 {\n", entry["source"][:80]
        following = json.loads(entry["truncated"].split("lines: ")[1])
        assert following == [first + 1, first + 3], (entry["truncated"], first)
        result, _ = handle_call(process, "show", {"root": str(room), "handles": ["wide"], "lines": following})
        entry = result["declarations"][0]
        assert len(entry["source"].encode()) in (23999, 24000) and wide.split("\n")[1].startswith(entry["source"]), len(entry["source"])
        assert "of the 26008 bytes of line {}".format(first + 1) in entry["truncated"] and "main.rue" in entry["truncated"], entry["truncated"]
        following = json.loads(entry["truncated"].split("lines: ")[1])
        result, _ = handle_call(process, "show", {"root": str(room), "handles": ["wide"], "lines": following})
        assert result["declarations"][0]["source"] == "    1\n}", result
    close(process)


def edit_robustness_tests():
    process = server()
    commit = {"commit": True, "allowUnreached": True}

    # A rewrite dry run's cached check must not let an edit of the same text
    # past the unreached gate.
    with tempfile.TemporaryDirectory() as directory:
        root = pathlib.Path(directory) / "main.rue"
        original = "fn main() -> i32 { 0 }\n\nfn spare(comptime T: type) -> i32 { 1 }\n"
        root.write_text(original, encoding="utf-8")
        handle_call(process, "rewrite", {"root": str(root), "rules": [
            {"pattern": "{ 1 }", "template": "{ nothing(true) }"}]})
        result, _ = handle_call(process, "edit", {"root": str(root), "commit": True, "ops": [
            {"op": "replace-body", "handle": "spare", "body": "{ nothing(true) }"}]})
        assert result.get("refused") == "unreached", result
        assert root.read_text(encoding="utf-8") == original

    # A snippet ending in a line comment must not swallow code after it.
    two = "const A: i32 = 1; const B: i32 = 2;\n\nfn main() -> i32 {\n    A\n}\n"
    result, text = edit_case(process, {"main.rue": two}, [
        {"op": "replace", "handle": "A", "source": "const A: i32 = 1; // the A"}], **commit)
    assert result["committed"] is True and "const B: i32 = 2;" in text, text
    assert text.startswith("const A: i32 = 1; // the A\nconst B: i32 = 2;"), text
    result, text = edit_case(process, {"main.rue": two}, [
        {"op": "insert", "after": "A", "source": "const C: i32 = 3; // c"}], **commit)
    assert "// c\nconst B: i32 = 2;" in text, text
    # The receipt judges the files, not just the target: a lost neighbour is never "unchanged".
    result, _ = edit_case(process, {"main.rue": two}, [
        {"op": "replace", "handle": "A", "source": "const A: i32 = 1; // the A"}])
    assert result["behaviour"] == "unchanged"

    # Bare CR files: delete takes one declaration, not the rest of the file.
    cr = "fn main() -> i32 { 0 }\r\rfn h() -> i32 { 1 }\r// about k\rfn k() -> i32 { 2 }\r\rfn z() -> i32 { 3 }\r"
    result, text = edit_case(process, {"main.rue": cr}, [{"op": "delete", "handle": "h"}], **commit)
    assert text == "fn main() -> i32 { 0 }\r// about k\rfn k() -> i32 { 2 }\r\rfn z() -> i32 { 3 }\r", repr(text)

    # CRLF and tabs are kept for inserted text.
    crlf = "struct S {\r\n\tn: i32,\r\n\r\n\tfn a(borrow self) -> i32 {\r\n\t\t1\r\n\t}\r\n}\r\n\r\nfn main() -> i32 {\r\n\tlet s = S { n: 1 };\r\n\ts.a()\r\n}\r\n"
    result, text = edit_case(process, {"main.rue": crlf}, [
        {"op": "insert", "after": "S.a", "source": "fn b(borrow self) -> i32 {\n    2\n}"}], **commit)
    assert "\t}\r\n\r\n\tfn b(borrow self) -> i32 {\r\n\t\t2\r\n\t}\r\n}" in text, repr(text)
    assert "\r\n" not in text.replace("\r\n", "") and "\n" not in text.replace("\r\n", "")

    # Deleting one of two declarations on a line leaves no leading space.
    result, text = edit_case(process, {"main.rue": "fn h() -> i32 { 1 } fn k() -> i32 { 2 }\n\nfn main() -> i32 { 0 }\n"},
                             [{"op": "delete", "handle": "h"}], **commit)
    assert text.startswith("fn k()"), repr(text)
    # A BOM stays when the first declaration and its comment go.
    result, text = edit_case(process, {"main.rue": "\ufeff// doc\nfn h() -> i32 { 1 }\n\nfn main() -> i32 { 0 }\n"},
                             [{"op": "delete", "handle": "h"}], **commit)
    assert text == "\ufefffn main() -> i32 { 0 }\n", repr(text)
    # Deleting the last declaration while appending one is not an overlap.
    result, text = edit_case(process, {"main.rue": "fn main() -> i32 { 0 }\n\nfn h() -> i32 { 1 }\n"}, [
        {"op": "delete", "handle": "h"}, {"op": "insert", "module": "main.rue", "source": "fn z() -> i32 { 1 }"}], **commit)
    assert text == "fn main() -> i32 { 0 }\n\nfn z() -> i32 { 1 }\n", repr(text)

    # Module names match whole path components.
    result, _ = edit_case(process, {"main.rue": "const data = @import(\"data.rue\");\n\nfn main() -> i32 { data.f() }\n", "data.rue": "pub fn f() -> i32 { 0 }\n"},
                          [{"op": "insert", "module": "a.rue", "source": "pub fn g() -> i32 { 1 }"}])
    assert result["refused"] == "no-such-path", result

    # delete consults the unverified sites like rename does.
    broken = "fn broken() -> i32 { true }\n\nfn helper() -> i32 { 1 }\n\nfn main() -> i32 {\n    helper() + broken()\n}\n"
    result, _ = edit_case(process, {"main.rue": broken}, [{"op": "delete", "handle": "helper"}], **commit)
    assert result["refused"] == "still-referenced", result
    result, _ = edit_case(process, {"main.rue": broken.replace("broken()\n}", "true\n}")}, [{"op": "delete", "handle": "helper"}], **commit)
    assert result["refused"] == "unverified-sites", result
    old = "fn helper() -> i32 { 1 }\n\nfn old(comptime T: type) -> i32 { helper() + 1 }\n\nfn main() -> i32 { 0 }\n"
    result, text = edit_case(process, {"main.rue": old}, [{"op": "delete", "handle": "helper"}])
    assert result["refused"] == "unverified-sites", result
    result, _ = edit_case(process, {"main.rue": old}, [{"op": "delete", "handle": "helper"}], unverified="skip")
    assert "refused" not in result, result
    result, _ = edit_case(process, {"main.rue": old.replace("comptime T: type", "")}, [{"op": "delete", "handle": "helper"}], unverified="skip")
    assert result["refused"] == "still-referenced", result

    # An edited function that nothing calls is checked like any other. One that
    # cannot be, as a generic one, is reported, and refuses commit.
    spare = "fn main() -> i32 {\n    0\n}\n\nfn spare() -> i32 { 1 }\n"
    result, text = edit_case(process, {"main.rue": spare}, [
        {"op": "replace-body", "handle": "spare", "body": "{ undefined_fn(true) }"}], **commit)
    assert result["refused"] == "new-diagnostics" and len(result["detail"]["newDiagnostics"]) == 1, result
    spare = spare.replace("spare()", "spare(comptime T: type)")
    result, text = edit_case(process, {"main.rue": spare}, [
        {"op": "replace-body", "handle": "spare", "body": "{ undefined_fn(true) }"}], commit=True)
    assert result["refused"] == "unreached" and result["detail"]["unchecked"] == ["spare"], result
    assert text == spare

    # Methods inside a replaced or inserted type are checked like any function.
    typed = "struct S {\n    n: i32,\n\n    fn a(borrow self) -> i32 { self.n }\n}\n\nfn main() -> i32 {\n    let s = S { n: 0 };\n    s.n\n}\n"
    result, text = edit_case(process, {"main.rue": typed}, [
        {"op": "replace", "handle": "S", "source": "struct S {\n    n: i32,\n\n    fn a(borrow self) -> i32 { nothing(true) }\n}"}], commit=True)
    assert result["refused"] == "new-diagnostics" and "nothing" in result["detail"]["newDiagnostics"][0], result
    assert text == typed
    result, text = edit_case(process, {"main.rue": "fn main() -> i32 {\n    0\n}\n"}, [
        {"op": "insert", "after": "main", "source": "struct T {\n    n: i32,\n\n    fn bad(borrow self) -> i32 { nothing(true) }\n}"}], commit=True)
    assert result["refused"] == "new-diagnostics" and "nothing" in result["detail"]["newDiagnostics"][0], result
    result, text = edit_case(process, {"main.rue": "fn main() -> i32 {\n    0\n}\n"}, [
        {"op": "insert", "after": "main", "source": "struct T {\n    n: i32,\n\n    fn any(borrow self, comptime K: type) -> i32 { nothing(true) }\n}"}], commit=True)
    assert result["refused"] == "unreached" and result["detail"]["unchecked"] == ["T.any"], result
    assert {(row["handle"], row["change"]) for row in result["detail"]["changes"]} >= {("T.any", "added")}, result

    # A test named like a function does not make the function ambiguous.
    with_test = "fn main() -> i32 {\n    0\n}\n\nfn h() -> i32 { 1 }\n\ntest \"h\" {\n    @assert(h() == 1);\n}\n"
    with tempfile.TemporaryDirectory() as directory:
        root = pathlib.Path(directory) / "main.rue"
        root.write_text(with_test, encoding="utf-8")
        shown, _ = handle_call(process, "show", {"root": str(root), "handles": ["h"]})
        assert shown["declarations"][0]["handle"] == "h", shown
        found, _ = handle_call(process, "references", {"root": str(root), "name": "h"})
        assert "refused" not in found, found

    # Deleting neighbouring declarations together: no overlap, no stray blank lines.
    ends = "fn main() -> i32 {\n    0\n}\n\nfn a() -> i32 { 1 }\n\nfn b() -> i32 { 2 }\n"
    result, text = edit_case(process, {"main.rue": ends}, [
        {"op": "delete", "handle": "a"}, {"op": "delete", "handle": "b"}], **commit)
    assert result["committed"] is True and text == "fn main() -> i32 {\n    0\n}\n", repr(text)
    middle = ends + "\nfn c() -> i32 { 3 }\n"
    result, text = edit_case(process, {"main.rue": middle}, [
        {"op": "delete", "handle": "a"}, {"op": "delete", "handle": "b"}], **commit)
    assert text == "fn main() -> i32 {\n    0\n}\n\nfn c() -> i32 { 3 }\n", repr(text)
    members = "struct S {\n    n: i32,\n\n    fn a(borrow self) -> i32 { 1 }\n\n    fn b(borrow self) -> i32 { 2 }\n}\n\nfn main() -> i32 {\n    let s = S { n: 1 };\n    s.n\n}\n"
    result, text = edit_case(process, {"main.rue": members}, [
        {"op": "delete", "handle": "S.a"}, {"op": "delete", "handle": "S.b"}], **commit)
    assert result["committed"] is True and text.startswith("struct S {\n    n: i32,\n}\n"), repr(text)

    # Inserting after a final declaration without a trailing newline adds one.
    result, text = edit_case(process, {"main.rue": "fn main() -> i32 { 0 } // tail"}, [
        {"op": "insert", "after": "main", "source": "fn z() -> i32 { 1 }"}], **commit)
    assert text == "fn main() -> i32 { 0 } // tail\n\nfn z() -> i32 { 1 }\n", repr(text)

    # The base contract: allowUnchecked, `checked`, `reusedCheck`, strict schemas.
    spare = "fn main() -> i32 {\n    0\n}\n\nfn spare(comptime T: type) -> i32 { 1 }\n"
    with tempfile.TemporaryDirectory() as directory:
        root = pathlib.Path(directory) / "main.rue"
        root.write_text(spare, encoding="utf-8")
        ops = [{"op": "replace-body", "handle": "spare", "body": "{ 2 }"}]
        dry, _ = handle_call(process, "edit", {"root": str(root), "ops": ops})
        assert dry["checked"] == "partial" and dry["unchecked"] == ["spare"] and dry["reusedCheck"] is False, dry
        assert dry["partialBecause"] == ["unreached"], dry
        refused, _ = handle_call(process, "edit", {"root": str(root), "ops": ops, "commit": True})
        assert refused["refused"] == "unreached", refused
        handle_call(process, "edit", {"root": str(root), "ops": ops})
        done, _ = handle_call(process, "edit", {"root": str(root), "ops": ops, "commit": True, "allowUnreached": True})
        assert done["committed"] is True and done["reusedCheck"] is True and done["checked"] == "partial", done
        reached = [{"op": "replace-body", "handle": "main", "body": "{ 3 }"}]
        dry, _ = handle_call(process, "edit", {"root": str(root), "ops": reached})
        assert dry["checked"] == "full" and "unchecked" not in dry, dry
        done, _ = handle_call(process, "edit", {"root": str(root), "ops": reached, "commit": True})
        assert done["committed"] is True and done["reusedCheck"] is True, done
        # A program that already has errors: commit needs allowUnchecked, as in the other writing tools.
        root.write_text("fn broken() -> i32 { true }\n\nfn main() -> i32 {\n    broken()\n}\n", encoding="utf-8")
        fix = [{"op": "replace-body", "handle": "main", "body": "{ 0 }"}]
        refused, _ = handle_call(process, "edit", {"root": str(root), "ops": fix, "commit": True})
        assert refused["refused"] == "baseline-errors", refused
        # outline/show/edit refuse unknown arguments like every other tool.
        for tool, arguments in [("outline", {"root": str(root), "nope": 1}), ("show", {"root": str(root), "handles": ["main"], "nope": 1}),
                                ("edit", {"root": str(root), "ops": fix, "nope": 1}),
                                ("edit", {"root": str(root), "ops": [{"op": "delete", "handle": "main", "nope": 1}]})]:
            # A fresh id per call: see handle_call for the id-reuse race.
            request_id = "strict-{}".format(next(HANDLE_CALLS))
            send(process, tool_call(request_id, tool, arguments))
            assert_rpc_error(receive_id(process, request_id), -32602)
        # A module filter must name a file of the program, whole components only.
        for module in ["a.rue", "ain.rue"]:
            result, _ = handle_call(process, "outline", {"root": str(root), "module": module})
            assert result["refused"] == "no-such-path", result
        result, _ = handle_call(process, "outline", {"root": str(root), "module": ""})
        assert result["refused"] == "bad-arguments", result

    # Baseline errors plus an insert that cannot be checked: each flag lifts only its own refusal.
    with tempfile.TemporaryDirectory() as directory:
        root = pathlib.Path(directory) / "main.rue"
        root.write_text(broken, encoding="utf-8")
        ops = [{"op": "insert", "after": "main", "source": "fn extra(comptime T: type) -> i32 { 1 }"}]
        dry, _ = handle_call(process, "edit", {"root": str(root), "ops": ops})
        assert dry["checked"] == "partial" and dry["partialBecause"] == ["baseline-errors", "unreached"], dry
        refused, _ = handle_call(process, "edit", {"root": str(root), "ops": ops, "commit": True, "allowUnreached": True})
        assert refused["refused"] == "baseline-errors" and refused["detail"]["unchecked"] == ["extra"], refused
        assert "allowUnreached" in refused["message"] and "extra" in refused["message"], refused
        refused, _ = handle_call(process, "edit", {"root": str(root), "ops": ops, "commit": True, "allowUnchecked": True})
        assert refused["refused"] == "unreached" and refused["detail"]["unchecked"] == ["extra"], refused
        assert "fn extra" not in root.read_text(encoding="utf-8")
        done, _ = handle_call(process, "edit", {"root": str(root), "ops": ops, "commit": True, "allowUnchecked": True, "allowUnreached": True})
        assert done["committed"] is True and "fn extra" in root.read_text(encoding="utf-8"), done

    # A library file outside the root's directory (a symlink) is not std: handles still
    # round-trip, and editing it is outside-project, not "standard library".
    with tempfile.TemporaryDirectory() as directory:
        base = pathlib.Path(directory)
        (base / "app").mkdir()
        (base / "shared").mkdir()
        (base / "app" / "main.rue").write_text(
            'const x = @import("lib.rue");\n\nfn f() -> i32 { 1 }\n\nfn main() -> i32 {\n    f() + x.f() - 3\n}\n', encoding="utf-8")
        (base / "shared" / "lib.rue").write_text("pub fn f() -> i32 { 2 }\n\npub fn g() -> i32 { 3 }\n", encoding="utf-8")
        (base / "app" / "lib.rue").symlink_to(base / "shared" / "lib.rue")
        root = str(base / "app" / "main.rue")
        outline, _ = handle_call(process, "outline", {"root": root, "includeStd": True})
        rows = [row for modules in outline["modules"].values() for row in modules]
        shown, _ = handle_call(process, "show", {"root": root, "handles": [row[0] for row in rows], "includeStd": True})
        assert [(entry["handle"], entry["kind"]) for entry in shown["declarations"]] == [(row[0], row[1]) for row in rows], shown
        shown, _ = handle_call(process, "show", {"root": root, "handles": ["f"]})
        assert shown["declarations"][0]["at"].endswith("main.rue:3"), shown
        refused, _ = handle_call(process, "edit", {"root": root, "ops": [{"op": "replace-body", "handle": "lib.rue::g", "body": "{ 4 }"}]})
        assert refused["refused"] == "outside-project" and "standard" not in refused["message"], refused
        assert (base / "shared" / "lib.rue").read_text(encoding="utf-8").count("{ 3 }") == 1

    # The standard library: every handle round-trips to the same declaration and kind,
    # including a method that shares a field's name (StrBuf.len / StrBuf::len).
    with tempfile.TemporaryDirectory() as directory:
        root = pathlib.Path(directory) / "main.rue"
        root.write_text('const std = @import("std");\n\nfn main() -> i32 {\n    0\n}\n', encoding="utf-8")
        # An outline is cut at 24 KB, and offset pages through it.
        rows = []
        while True:
            outline, _ = handle_call(process, "outline", {"root": str(root), "includeStd": True, "limit": 100000, "offset": len(rows)})
            rows += [row for modules in outline["modules"].values() for row in modules]
            if "more" not in outline:
                break
            assert f"offset {len(rows)} " in outline["cut"], outline["cut"]
        # One show holds a bounded amount of text, so headers, some at a time.
        shown = []
        for start in range(0, len(rows), 100):
            result, _ = handle_call(process, "show", {"root": str(root), "handles": [row[0] for row in rows[start:start + 100]],
                                                      "includeStd": True, "form": "signature"})
            assert "more" not in result, result["more"]
            shown += result["declarations"]
        assert [(entry["handle"], entry["kind"]) for entry in shown] == [(row[0], row[1]) for row in rows]
        kinds = {row[0]: row[1] for row in rows}
        assert any(kind == "field" and handle.endswith("StrBuf.len") for handle, kind in kinds.items()), "no StrBuf.len field"
        assert any(kind == "method" and handle.endswith("StrBuf::len") for handle, kind in kinds.items()), "no StrBuf::len method"

    # A use through an alias is not edited by rename, but it is still a use: delete counts it.
    with tempfile.TemporaryDirectory() as directory:
        main = pathlib.Path(directory) / "main.rue"
        main.write_text('const util = @import("util.rue");\nconst choose = util.pick;\n\nfn main() -> i32 {\n    choose(1, 2)\n}\n', encoding="utf-8")
        (pathlib.Path(directory) / "util.rue").write_text("pub fn pick(a: i32, b: i32) -> i32 { a + b }\n", encoding="utf-8")
        result, _ = handle_call(process, "edit", {"root": str(main), "ops": [{"op": "delete", "handle": "util.rue::pick"}], "commit": True})
        assert result["refused"] in ("still-referenced", "unverified-sites"), result
        assert (pathlib.Path(directory) / "util.rue").read_text(encoding="utf-8").startswith("pub fn pick")

    # A field and a method with one name: `.` is the field, `::` the method.
    both = "struct Box {\n    len: i32,\n\n    fn len(borrow self) -> i32 { self.len }\n}\n\nfn main() -> i32 {\n    let b = Box { len: 3 };\n    b.len()\n}\n"
    with tempfile.TemporaryDirectory() as directory:
        root = pathlib.Path(directory) / "main.rue"
        root.write_text(both, encoding="utf-8")
        outline, _ = handle_call(process, "outline", {"root": str(root)})
        rows = {row[0]: row[1] for modules in outline["modules"].values() for row in modules}
        assert rows["Box.len"] == "field" and rows["Box::len"] == "method", rows
        shown, _ = handle_call(process, "show", {"root": str(root), "handles": ["Box.len", "Box::len"]})
        assert [entry["kind"] for entry in shown["declarations"]] == ["field", "method"]
        assert outline.get("warning") is None
    # The wrong separator for a member names the spelling that resolves.
    near = "struct P {\n    x: i32,\n\n    fn get(borrow self) -> i32 { self.x }\n}\n\nfn main() -> i32 {\n    let p = P { x: 3 };\n    p.get()\n}\n"
    with tempfile.TemporaryDirectory() as directory:
        root = pathlib.Path(directory) / "main.rue"
        root.write_text(near, encoding="utf-8")
        for wrong, right in (("P::x", "P.x"),):
            shown, _ = handle_call(process, "show", {"root": str(root), "handles": [wrong]})
            assert shown["refused"] == "not-found", shown
            assert shown["detail"]["didYouMean"] == right, shown
        # `T.method` is the documented form and resolves unless a field has the name.
        shown, _ = handle_call(process, "show", {"root": str(root), "handles": ["P.get"]})
        assert shown["declarations"][0]["kind"] == "method", shown
    # Programs with compile errors say their counts are incomplete.
    with tempfile.TemporaryDirectory() as directory:
        root = pathlib.Path(directory) / "main.rue"
        root.write_text(broken, encoding="utf-8")
        outline, _ = handle_call(process, "outline", {"root": str(root), "references": True})
        assert "compile errors" in outline["warning"]
    # edit is destructive and not idempotent.
    send(process, request("tools", "tools/list"))
    tools = receive_id(process, "tools")["result"]["tools"]
    annotations = next(tool for tool in tools if tool["name"] == "edit")["annotations"]
    # The list omits hints that equal MCP's defaults (destructive, not idempotent).
    assert annotations.get("destructiveHint", True) is True and annotations.get("idempotentHint", False) is False
    assert annotations.get("readOnlyHint", False) is False
    close(process)



# Pairs of concurrent commits each of the two kinds of race runs.
RACE_PAIRS = 60

CLI_MAIN = """const lib = @import("lib.rue");

fn main() -> i32 { lib.one() + lib.two() + lib.three() }
"""
COMMIT_MAIN = """const lib = @import("lib.rue");
const other = @import("other.rue");

fn main() -> i32 { lib.one() + lib.two() + other.three() }
"""
COMMIT_LIB = """const other = @import("other.rue");

pub fn one() -> i32 { other.four() - 3 }
pub fn two() -> i32 { 2 }
"""
COMMIT_OTHER = """pub fn three() -> i32 { 3 }
pub fn four() -> i32 { 4 }
"""
CLI_LIB = """pub fn one() -> i32 { 1 }
pub fn two() -> i32 { 2 }
pub fn three() -> i32 { 3 }
"""


def cli(arguments, cwd=None, stdin=None, extra_env=None):
    """Run the binary in a command-line mode: (status, stdout JSON or text, stderr)."""
    environment = dict(os.environ, **(extra_env or {}))
    done = subprocess.run([os.environ["RUE_MCP_BINARY"]] + arguments, cwd=cwd, input=stdin,
                          capture_output=True, text=True, env=environment, timeout=120)
    try:
        output = json.loads(done.stdout)
    except ValueError:
        output = done.stdout
    return done.returncode, output, done.stderr


class Committer:
    """One committing edit as a script, a single call or an MCP request:
    started first, given its input by `feed`, read by `result`."""

    def __init__(self, kind, root, cwd, **options):
        self.kind, self.root = kind, root
        arguments = {"script": ["script", "-", "--root", root, "--commit"],
                     "call": None, "mcp": []}[kind]
        self.arguments, self.options = arguments, dict(options, cwd=cwd)
        self.process = None if arguments is None else self.start(arguments)

    def start(self, arguments):
        return subprocess.Popen([os.environ["RUE_MCP_BINARY"]] + arguments, stdin=subprocess.PIPE,
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, **self.options)

    def write(self, tool, arguments):
        """Hand over the edit, all but the newline or end that starts it."""
        self.process = self.process or self.start([tool, "--json", "-"])
        if self.kind == "script":
            text = json.dumps(dict(arguments, tool=tool))
        else:
            arguments = dict(arguments, root=self.root, commit=True)
            text = json.dumps(arguments if self.kind == "call" else tool_call("commit", tool, arguments))
        self.process.stdin.write(text)
        self.process.stdin.flush()

    def go(self):
        self.process.stdin.write("\n")
        self.process.stdin.flush()
        if self.kind != "mcp":
            self.process.stdin.close()

    def wait_for_lock(self):
        """Return once the edit is analysed and checked and waits to commit."""
        line = self.process.stderr.readline()
        assert "waiting for another commit" in line, (self.kind, line)

    def result(self):
        """(committed, the refusal or None), leaving the process ended."""
        if self.kind == "mcp":
            output = assert_tool_views(receive_id(self.process, "commit", timeout=60))
        else:
            output = json.loads(self.process.stdout.read())
        refusal = output.get("commit") if self.kind == "script" else output if "refused" in output else None
        return output.get("committed", False), refusal

    def end(self):
        """The exit status, every pipe closed."""
        if not self.process.stdin.closed:
            self.process.stdin.close()
        status = self.process.wait(timeout=60)
        self.process.stdout.close()
        self.process.stderr.close()
        return status


class CommitLock:
    """Holds the commit lock of a directory, as another commit would."""

    def __init__(self, directory):
        self.directory = directory

    def __enter__(self):
        self.held = os.open(self.directory, os.O_RDONLY)
        fcntl.flock(self.held, fcntl.LOCK_EX)
        return self

    def __exit__(self, *_):
        if self.held is not None:
            os.close(self.held)
            self.held = None

    release = __exit__


def commit_tests():
    """Every commit, a script's, a single call's and the MCP server's,
    verifies the whole program it analysed and handles signals alike."""
    with tempfile.TemporaryDirectory(prefix="rue-commit-") as directory:
        base = pathlib.Path(directory)
        renames = [("rename", {"name": "lib.rue::one", "newName": "uno"}),
                   ("rename", {"name": "lib.rue::two", "newName": "dos"})]
        # The second edit only reads what the first changes: it makes lib.rue
        # call a function of other.rue that the first renames. They write no
        # common file, so only a check of every source notices.
        dependent = [("rename", {"name": "other.rue::three", "newName": "tres"}),
                     ("edit", {"ops": [{"op": "replace-body", "handle": "lib.rue::two", "body": "{ other.three() }"}]})]

        def program(name):
            write_program(directory, name, {"app/main.rue": COMMIT_MAIN, "app/lib.rue": COMMIT_LIB,
                                            "app/other.rue": COMMIT_OTHER})
            return name + "/app/main.rue"

        def files(name):
            return {path.name: path.read_bytes() for path in (base / name / "app").iterdir()}

        def compiles(root):
            status, output, error = cli(["check", "--root", root], cwd=directory)
            return status == 0 and output.get("success", output.get("ok")) is True, output, error

        pairings = [("script", "call"), ("call", "call"), ("mcp", "call"), ("call", "script"), ("call", "mcp")]
        # Both edits are analysed and checked before either commits: the test
        # holds the lock until both wait for it. Whichever commits first, the
        # other is refused as stale and writes nothing.
        for index, kinds in enumerate(pairings):
            name = f"dependent{index}"
            root = program(name)
            with CommitLock(base / name / "app") as lock:
                committers = [Committer(kind, root, directory) for kind in kinds]
                for committer, edit in zip(committers, dependent):
                    committer.write(*edit)
                    committer.go()
                for committer in committers:
                    committer.wait_for_lock()
                lock.release()
                results = [committer.result() for committer in committers]
                for committer in committers:
                    committer.end()
            assert sorted(committed for committed, _ in results) == [False, True], (kinds, results)
            refusal = next(refusal for committed, refusal in results if not committed)
            assert refusal["refused"] == "stale", (kinds, refusal)
            now = files(name)
            assert (b"tres" in now["other.rue"]) == results[0][0] and (b"other.three()" in now["lib.rue"]) == results[1][0], (kinds, now)
            ok, output, error = compiles(root)
            assert ok, (kinds, output, error, now)

        # The same for an unedited source that only an editor touched, or that
        # is gone, named in the refusal.
        for kind in ["script", "call", "mcp"]:
            for change in ["saved", "deleted"]:
                name = f"unedited-{kind}-{change}"
                root = program(name)
                other = base / name / "app/other.rue"
                with CommitLock(base / name / "app") as lock:
                    committer = Committer(kind, root, directory)
                    committer.write(*renames[0])
                    committer.go()
                    committer.wait_for_lock()
                    if change == "saved":
                        other.write_text(COMMIT_OTHER + "// saved\n")
                    else:
                        other.unlink()
                    before = files(name)
                    lock.release()
                    committed, refusal = committer.result()
                    committer.end()
                assert not committed and refusal["refused"] == "stale", (kind, change, refusal)
                assert refusal["detail"] == {"count": 1, "files": [f"{name}/app/other.rue"]}, (kind, change, refusal)
                assert files(name) == before, (kind, change)

        # A source the edit only reads is compared byte for byte, however it
        # is written.
        root = program("crlf")
        (base / "crlf/app/other.rue").write_bytes(COMMIT_OTHER.replace("\n", "\r\n").encode())
        status, output, error = cli(["rename", "--root", root, "--name", "lib.rue::one", "--new-name", "uno", "--commit"], cwd=directory)
        assert status == 0 and output["committed"] is True, (output, error)

        # A signal while a commit waits: the edit is reported as interrupted,
        # nothing is written or left behind, and the process, the server
        # included, ends by that signal. A second signal changes nothing.
        for kind in ["script", "call", "mcp"]:
            for signals in [[signal.SIGTERM], [signal.SIGINT, signal.SIGTERM, signal.SIGINT]]:
                name = f"signal-{kind}-{len(signals)}"
                root = program(name)
                before = files(name)
                with CommitLock(base / name / "app"):
                    committer = Committer(kind, root, directory)
                    committer.write(*renames[0])
                    committer.go()
                    committer.wait_for_lock()
                    for number in signals:
                        committer.process.send_signal(number)
                    committed, refusal = committer.result()
                    committer.process.wait(timeout=60)
                    status = committer.end()
                assert not committed and refusal["refused"] == "interrupted", (kind, refusal)
                assert -status in signals, (kind, status)
                assert files(name) == before, (kind, files(name).keys())
        # An idle server ends at once, and a signal ignored from the start
        # (`nohup`) stays ignored.
        process = server()
        send(process, request("idle", "tools/list"))
        receive_id(process, "idle")
        process.terminate()
        assert process.wait(timeout=10) == -signal.SIGTERM
        for pipe in [process.stdin, process.stdout, process.stderr]:
            pipe.close()
        root = program("nohup")
        with CommitLock(base / "nohup/app") as lock:
            committer = Committer("call", root, directory, preexec_fn=lambda: signal.signal(signal.SIGHUP, signal.SIG_IGN))
            committer.write(*renames[0])
            committer.go()
            committer.wait_for_lock()
            committer.process.send_signal(signal.SIGHUP)
            time.sleep(0.2)
            lock.release()
            assert committer.result() == (True, None)
            assert committer.end() == 0

        # A reader that has gone away: the commit stands and the exit status
        # says so, with no panic. A full disk is another status.
        for kind, arguments in [("call", ["rename", "--json", json.dumps(renames[0][1])]), ("script", ["script", "-"])]:
            for target in ["closed", "/dev/full"]:
                if target != "closed" and not os.path.exists(target):
                    continue
                name = f"unread-{kind}-{target.strip('/').replace('/', '-')}"
                root = program(name)
                if target == "closed":
                    read_end, write_end = os.pipe()
                    os.close(read_end)
                else:
                    write_end = os.open(target, os.O_WRONLY)
                done = subprocess.run([os.environ["RUE_MCP_BINARY"], *arguments, "--root", root, "--commit"], cwd=directory,
                                      input=json.dumps(dict(renames[0][1], tool="rename")), stdout=write_end,
                                      stderr=subprocess.PIPE, text=True, timeout=120)
                os.close(write_end)
                assert "panicked" not in done.stderr, done.stderr
                assert done.returncode == (0 if target == "closed" else 3), (name, done)
                assert b"fn uno" in files(name)["lib.rue"], name
        read_end, write_end = os.pipe()
        os.close(read_end)
        done = subprocess.run([os.environ["RUE_MCP_BINARY"], "no-such-tool"], stdout=write_end, stderr=write_end, timeout=60)
        os.close(write_end)
        assert done.returncode == 2, done.returncode

        # Concurrent commits never both win while one's edits are lost, nor
        # leave a program that neither checked: every process is started
        # first and then given its input together, so that they race. Without
        # the lock, pairs of renames started this way lost an update 377 to
        # 400 times in 400 on macOS, where syncing the new files is slow;
        # looser starts on Linux lost 15 in 300. Even at that 5%, all 120 such
        # pairs pass with probability 0.95 ** 120, about 0.2%.
        races = ([("renames", pair) for pair in [("script", "script"), ("script", "call")]] * RACE_PAIRS
                 + [("dependent", pair) for pair in pairings[:3]] * (RACE_PAIRS // 3))
        for index, (shape, kinds) in enumerate(races):
            name = f"race{index}"
            root = program(name)
            edits = renames if shape == "renames" else dependent
            committers = [Committer(kind, root, directory) for kind in kinds]
            for committer, edit in zip(committers, edits):
                committer.write(*edit)
            for committer in committers:
                committer.go()
            results = [committer.result() for committer in committers]
            for committer in committers:
                committer.end()
            committed = [won for won, _ in results]
            assert any(committed), (index, kinds, results)
            now = {name: text.decode() for name, text in files(name).items()}
            assert sorted(now) == ["lib.rue", "main.rue", "other.rue"], (index, kinds, sorted(now))
            if shape == "renames":
                for won, (_, rename) in zip(committed, edits):
                    old, new = rename["name"].split("::")[1], rename["newName"]
                    assert (f"fn {new}" in now["lib.rue"]) == won and (f"lib.{new}()" in now["main.rue"]) == won, (index, results, now)
                    assert (f"fn {old}" in now["lib.rue"]) != won and (f"lib.{old}()" in now["main.rue"]) != won, (index, results, now)
            else:
                assert ("fn tres" in now["other.rue"]) == committed[0] == ("other.tres()" in now["main.rue"]), (index, results, now)
                assert ("other.three()" in now["lib.rue"]) == committed[1], (index, results, now)
                assert committed != [True, True], (index, kinds, results, now)


def cli_tests():
    """rue-tool call and script: the tools' own vocabulary, exit statuses,
    and scripts that are atomic."""
    with tempfile.TemporaryDirectory(prefix="rue-cli-") as directory:
        base = pathlib.Path(directory)

        def program(name):
            write_program(directory, name, {"app/main.rue": CLI_MAIN, "app/lib.rue": CLI_LIB})
            return name + "/app/main.rue"

        def files(name):
            return {path.name: path.read_bytes() for path in (base / name / "app").iterdir()}

        # Every listed tool is reachable by name; none is unknown to the CLI.
        send_list = server()
        send(send_list, request("cli-tools", "tools/list"))
        listed = [tool["name"] for tool in receive_id(send_list, "cli-tools")["result"]["tools"]]
        close(send_list)
        for tool in listed:
            status, output, error = cli(["call", tool, "--json", "{}"], cwd=directory)
            assert "unknown mode or tool" not in error and "no tool named" not in error, (tool, error)
            assert status in (0, 1, 2), (tool, status)
        status, output, error = cli(["tools"], cwd=directory)
        assert status == 0 and all(tool in output for tool in listed), output

        root = program("call")
        # One call, flags from the schema, the tool's own JSON out.
        status, output, error = cli(["call", "references", "--root", root, "--name", "lib.rue::two"], cwd=directory)
        assert status == 0 and output["count"] == 1, (status, output, error)
        # A tool name alone works as `call`; a refusal is exit 1 on stdout.
        status, output, error = cli(["rename", "--root", root, "--name", "nope", "--new-name", "x"], cwd=directory)
        assert status == 1 and output["refused"] == "not-found", (status, output)
        # A missing `a.b` is retried once as `a::b` for a hint, not back and
        # forth until the stack runs out.
        for name in ["lib.rue", "lib.x", "lib::x"]:
            status, output, error = cli(["rename", "--root", root, "--name", name, "--new-name", "x"], cwd=directory)
            assert status == 1 and output["refused"] == "not-found", (name, status, output, error)
        # An unknown flag is refused like an unknown argument: exit 2, stderr.
        status, output, error = cli(["rename", "--root", root, "--name", "lib.rue::two", "--new-name", "x", "--bogus", "1"], cwd=directory)
        assert status == 2 and "unknown argument: bogus; see help rename" in error, (status, error)
        # Malformed input never panics.
        for arguments in [["call"], ["rename", "--"], ["rename", "--name"], ["rename", "loose"],
                          ["rename", "--json", "[1]"], ["rename", "--json", "{"], ["rename", "--name", "a", "--name", "b"],
                          # Linux caps one argument at 128 KiB.
                          ["rename", "--root", root, "--name", "x" * 100000, "--new-name", "y"], ["no-such-tool"], ["help"]]:
            status, output, error = cli(arguments, cwd=directory)
            assert status in (1, 2) and "panicked" not in error, (arguments[:3], status, error)
        done = subprocess.run([os.environ["RUE_MCP_BINARY"].encode(), b"rename", b"--name", b"\xff"], capture_output=True)
        assert done.returncode == 2 and b"UTF-8" in done.stderr, done.stderr
        # --json from stdin; booleans by flag; a dry run writes nothing.
        status, output, error = cli(["rename", "--json", "-"], cwd=directory,
                                    stdin=json.dumps({"root": root, "name": "lib.rue::two", "newName": "deux"}))
        assert status == 0 and output["committed"] is False and files("call")["lib.rue"] == CLI_LIB.encode(), output
        status, output, error = cli(["rename", "--root", root, "--name", "lib.rue::two", "--new-name", "deux", "--commit"], cwd=directory)
        assert status == 0 and output["committed"] is True and b"fn deux" in files("call")["lib.rue"], output
        # Help and the primer print what the server serves.
        status, output, error = cli(["help", "rename"], cwd=directory)
        assert status == 0 and output["tool"] == "rename" and "unverified" in output["inputSchema"]["properties"], output
        status, output, error = cli(["primer"], cwd=directory)
        assert status == 0 and output.startswith("# Rue for agents"), output[:40]

        # A value of megabytes goes through stdin.
        status, output, error = cli(["rename", "--json", "-"], cwd=directory,
                                    stdin=json.dumps({"root": root, "name": "x" * 3000000, "newName": "y"}))
        assert status == 1 and output["refused"] == "not-found", (status, error[:200])
        # A tool's --help is its help; the server's --surface means nothing here.
        for flag in ["--help", "-h"]:
            status, output, error = cli(["rename", flag], cwd=directory)
            assert status == 0 and output["tool"] == "rename", (flag, status, error)
        status, output, error = cli(["references", "--root", root, "--name", "lib.rue::one", "--surface", "single"], cwd=directory)
        assert status == 2 and "unknown argument: surface" in error, (status, error)
        # Only a binary named exactly rue-tool is the command line by name.
        links = base / "links"
        links.mkdir()
        for name in ["rue-tool", "rue-toolbox"]:
            (links / name).symlink_to(os.environ["RUE_MCP_BINARY"])
        done = subprocess.run([str(links / "rue-tool")], input="", capture_output=True, text=True, timeout=60)
        assert done.returncode == 2 and "a mode is needed" in done.stderr, done
        done = subprocess.run([str(links / "rue-toolbox")], input="", capture_output=True, text=True, timeout=60)
        assert "usage" not in done.stderr, done
        done = subprocess.run([str(links / "rue-tool"), "references", "--root", root, "--name", "lib.rue::one"],
                              cwd=directory, capture_output=True, text=True, timeout=60)
        assert done.returncode == 0 and json.loads(done.stdout)["count"] == 1, done

        def modes(name):
            return {path.name: stat.S_IMODE(path.stat().st_mode) for path in (base / name / "app").iterdir()}

        def script(name, steps, *flags, environment=None):
            text = "\n".join(step if isinstance(step, str) else json.dumps(step) for step in steps) + "\n"
            return cli(["script", "-", "--root", name + "/app/main.rue", *flags], cwd=directory,
                       stdin=text, extra_env=environment)

        # Scripts: each step, a read included, sees the last; paths as the
        # tools spell them; file modes survive every outcome.
        program("script")
        (base / "script/app/lib.rue").chmod(0o664)
        (base / "script/app/main.rue").chmod(0o755)
        steps = [
            "# rename, then edit by the new handle",
            {"tool": "rename", "name": "lib.rue::two", "newName": "deux"},
            "",
            {"tool": "edit", "ops": [{"op": "replace-body", "handle": "lib.rue::deux", "body": "{ 20 }"}]},
            {"tool": "references", "name": "lib.rue::deux"},
            {"tool": "find", "rules": [{"pattern": "pub fn deux() -> i32 { 20 }"}]},
        ]
        before, before_modes = files("script"), modes("script")
        status, output, error = script("script", steps)
        assert status == 0 and output["ok"] is True and output["committed"] is False, (status, output, error)
        assert [step["ok"] for step in output["steps"]] == [True] * 4, output
        assert output["steps"][2]["summary"]["count"] == 1 and output["steps"][3]["summary"]["count"] == 1, output
        assert output["files"]["names"] == ["script/app/lib.rue", "script/app/main.rue"], output
        assert files("script") == before and modes("script") == before_modes, "a dry run must write nothing"
        assert "rue-script" not in json.dumps(output) and "/tree/" not in json.dumps(output), output
        # A script starting with a byte-order mark reads the same.
        status, output, error = script("script", ["\ufeff" + json.dumps(steps[1])])
        assert status == 0 and output["ok"] is True, (status, output, error)
        status, output, error = script("script", steps, "--commit")
        assert status == 0 and output["committed"] is True, output
        assert b"pub fn deux() -> i32 { 20 }" in files("script")["lib.rue"], files("script")["lib.rue"]
        assert modes("script") == before_modes, (modes("script"), before_modes)

        # From outside the program's directory: an absolute path names the
        # real file going in, and the copy's files come out as the real ones.
        program("away")
        outside = base / "outside"
        outside.mkdir()
        lib = base / "away/app/lib.rue"
        status, output, error = cli(["script", "-", "--root", str(base / "away/app/main.rue")], cwd=outside,
                                    stdin=json.dumps({"tool": "references", "path": str(lib), "line": 2, "column": 8}) + "\n"
                                    + json.dumps({"tool": "rename", "name": "lib.rue::two", "newName": "deux"}) + "\n")
        assert status == 0 and output["steps"][0]["summary"]["count"] == 1, (status, output, error)
        names = output["files"]["names"]
        assert all(os.path.isabs(name) for name in names), names
        assert sorted(os.path.realpath(name) for name in names) == sorted(
            os.path.realpath(base / "away/app" / name) for name in ["lib.rue", "main.rue"]), names

        # An absolute path nested in an argument (`ops[].module`) is mapped too.
        status, output, error = cli(["script", "-", "--root", str(base / "away/app/main.rue")], cwd=outside,
                                    stdin=json.dumps({"tool": "edit", "allowUnreached": True, "ops": [
                                        {"op": "insert", "module": str(lib), "source": "pub fn four() -> i32 { 4 }"}]}) + "\n")
        assert status == 0 and output["steps"][0]["ok"] is True, (status, output, error)
        # A refusal that names a path names the real one, never the copy's.
        other = base / "away/app/other.rue"
        other.write_text("fn other() {}\n")
        missing = {"tool": "references", "path": str(other), "line": 1, "column": 4}
        renamed = {"tool": "rename", "name": "lib.rue::one", "newName": "uno"}
        # The same from the program itself, when no step edits.
        for steps, flags, key in [([renamed, missing], [], "refusal"), ([renamed, missing], ["--results"], "result"), ([missing], [], "result")]:
            status, output, error = cli(["script", "-", "--root", str(base / "away/app/main.rue"), *flags], cwd=outside,
                                        stdin="".join(json.dumps(step) + "\n" for step in steps))
            message = output["steps"][-1][key]["message"]
            assert status == 1 and (str(other) in message if len(steps) == 1 else os.path.realpath(other) in message), (status, output, error)
            assert "/tree/" not in json.dumps(output), output

        # From a directory inside the program, a script spells its files as a
        # single call does.
        program("inside")
        deep = base / "inside/app/deep"
        deep.mkdir()
        rename = {"name": "lib.rue::one", "newName": "uno"}
        for root_text in ["../main.rue", str(base / "inside/app/main.rue")]:
            status, single, error = cli(["rename", "--root", root_text, "--json", json.dumps(rename)], cwd=deep)
            assert status == 0, (single, error)
            status, output, error = cli(["script", "-", "--root", root_text], cwd=deep,
                                        stdin=json.dumps(dict(rename, tool="rename")) + "\n")
            assert status == 0 and output["files"]["names"] == sorted(single["lines"]), (root_text, output, single)
        # A source reached through a symbolic link is refused by name.
        program("linked")
        (base / "linked/app/lib.rue").rename(base / "linked/real.rue")
        (base / "linked/app/lib.rue").symlink_to(base / "linked/real.rue")
        status, output, error = cli(["script", "-", "--root", "linked/app/main.rue"], cwd=directory,
                                    stdin=json.dumps(dict(rename, tool="rename")) + "\n")
        assert status == 1 and output["refused"] == "symlinked-source" and "lib.rue" in output["message"], (output, error)

        # Atomic: step 3 of 4 refuses, so nothing is written, and the modes
        # stay, a read-only file's included.
        program("atomic")
        (base / "atomic/app/lib.rue").chmod(0o444)
        before, before_modes = files("atomic"), modes("atomic")
        steps = [
            {"tool": "rename", "name": "lib.rue::one", "newName": "uno"},
            {"tool": "rename", "name": "lib.rue::two", "newName": "dos"},
            {"tool": "rename", "name": "lib.rue::nope", "newName": "x"},
            {"tool": "rename", "name": "lib.rue::three", "newName": "tres"},
        ]
        status, output, error = script("atomic", steps, "--commit")
        assert status == 1 and output["failed"] == {"count": 1, "steps": [2]} and output["committed"] is False, output
        assert output["steps"][2]["refusal"]["refused"] == "not-found" and len(output["steps"]) == 3, output
        assert output["files"]["count"] == 0, output
        assert files("atomic") == before and modes("atomic") == before_modes, "a failed script must write nothing"
        # A step that breaks the program is refused with its diagnostics.
        status, output, error = script("atomic", [steps[0], {"tool": "edit", "ops": [
            {"op": "replace-body", "handle": "lib.rue::uno", "body": "{ true }"}]}], "--commit")
        assert status == 1 and output["failed"]["steps"] == [1] and output["newDiagnostics"], output
        assert files("atomic") == before, "edits that break the program must not be written"
        # The commit keeps a read-only file read-only.
        status, output, error = script("atomic", steps[:2], "--commit")
        assert status == 0 and output["committed"] is True and b"fn uno" in files("atomic")["lib.rue"], output
        assert modes("atomic") == before_modes, (modes("atomic"), before_modes)

        # A program with errors: each step must say allowUnchecked.
        write_program(directory, "broken", {"app/main.rue": CLI_MAIN.replace("lib.three()", "lib.three() + lib.bad()"),
                                             "app/lib.rue": CLI_LIB + "pub fn bad() -> i32 { true }\n"})
        before = files("broken")
        status, output, error = script("broken", [{"tool": "rename", "name": "lib.rue::one", "newName": "uno"}], "--commit")
        assert status == 1 and output["steps"][0]["refusal"]["refused"] == "baseline-errors", output
        assert files("broken") == before, "a refused script writes nothing"
        status, output, error = script("broken", [
            {"tool": "rename", "name": "lib.rue::one", "newName": "uno", "allowUnchecked": True},
            {"tool": "find", "rules": [{"pattern": "lib.uno()"}]},
        ], "--commit")
        assert status == 0 and output["committed"] is True and output["steps"][1]["summary"]["count"] == 1, output
        assert b"fn uno" in files("broken")["lib.rue"] and b"pub fn bad() -> i32 { true }" in files("broken")["lib.rue"]

        # `check` runs the compiler named by RUE_BINARY: a wrapper around it
        # acts while a script runs.
        def wrapper(name, action):
            path = base / name
            path.write_text("#!/bin/sh\n" + action + "\nexec \"$REAL_RUE_BINARY\" \"$@\"\n")
            path.chmod(0o755)
            return {"RUE_BINARY": str(path), "REAL_RUE_BINARY": os.environ["RUE_BINARY"]}

        # A file saved on disk while the script runs is never overwritten:
        # the commit is refused as stale.
        program("stale")
        saved = CLI_MAIN.replace("lib.one()", "lib.one() + 0")
        environment = wrapper("save.sh", f"printf '%s' '{saved}' > {base / 'stale/app/main.rue'}")
        status, output, error = script("stale", [steps[0], {"tool": "check"}], "--commit", environment=environment)
        assert status == 1 and output["commit"]["refused"] == "stale", (status, output, error)
        assert output["commit"]["detail"]["files"] == ["stale/app/main.rue"], output
        assert files("stale")["main.rue"] == saved.encode() and files("stale")["lib.rue"] == CLI_LIB.encode()

        # Overlapping scripts: a second script commits while the first runs,
        # so the first's commit is refused; dry runs inside dry runs leave
        # the tree as it was.
        program("overlap")
        inner = base / "inner.jsonl"
        inner.write_text(json.dumps({"tool": "rename", "name": "lib.rue::two", "newName": "dos"}) + "\n")
        binary = os.environ["RUE_MCP_BINARY"]
        environment = wrapper("nested.sh", f"cd {directory} && RUE_BINARY=$REAL_RUE_BINARY {binary} script {inner} --root overlap/app/main.rue $NESTED_COMMIT > /dev/null")
        before = files("overlap")
        status, output, error = script("overlap", [steps[0], {"tool": "check"}], environment=dict(environment, NESTED_COMMIT=""))
        assert status == 0 and output["committed"] is False and files("overlap") == before, (status, output, files("overlap"))
        status, output, error = script("overlap", [steps[0], {"tool": "check"}], "--commit", environment=dict(environment, NESTED_COMMIT="--commit"))
        assert status == 1 and output["commit"]["refused"] == "stale", (status, output, error)
        assert b"fn dos" in files("overlap")["lib.rue"] and b"fn uno" not in files("overlap")["lib.rue"], files("overlap")

        # SIGTERM in the middle of a script leaves the tree as it was.
        program("killed")
        (base / "killed/app/main.rue").chmod(0o750)
        before, before_modes = files("killed"), modes("killed")
        marker = base / "check-started"
        environment = wrapper("slow.sh", f"touch {marker}; sleep 3")
        text = "\n".join(json.dumps(step) for step in [steps[0], steps[1], {"tool": "check"}, steps[3]]) + "\n"
        scratch = base / "killed-tmp"
        scratch.mkdir()
        process = subprocess.Popen([binary, "script", "-", "--root", "killed/app/main.rue", "--commit"], cwd=directory,
                                   stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                   env=dict(os.environ, TMPDIR=str(scratch), **environment))
        process.stdin.write(text.encode())
        process.stdin.close()
        deadline = time.time() + 60
        while not marker.exists() and time.time() < deadline:
            time.sleep(0.05)
        assert marker.exists(), "the check step never started"
        process.terminate()
        assert process.wait(timeout=60) != 0
        process.stdout.close()
        process.stderr.close()
        assert files("killed") == before and modes("killed") == before_modes, "a killed script must write nothing"
        assert list(scratch.iterdir()) == [], ("a killed script removes its copy", list(scratch.iterdir()))

        # SIGTERM while a commit waits for the commit lock: nothing written,
        # no file left beside the sources, no copy left behind.
        program("waiting")
        app = base / "waiting/app"
        before, before_modes = files("waiting"), modes("waiting")
        scratch = base / "waiting-tmp"
        scratch.mkdir()
        held = os.open(app, os.O_RDONLY)
        fcntl.flock(held, fcntl.LOCK_EX)
        try:
            process = subprocess.Popen([binary, "script", "-", "--root", "waiting/app/main.rue", "--commit"], cwd=directory,
                                       stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                       env=dict(os.environ, TMPDIR=str(scratch)))
            process.stdin.write((json.dumps(steps[0]) + "\n").encode())
            process.stdin.close()
            # The script says when it starts to wait.
            line = process.stderr.readline().decode()
            assert "waiting for another commit" in line, line
            process.terminate()
            assert process.wait(timeout=60) == -15, process.returncode
            output = json.loads(process.stdout.read())
            assert output["commit"]["refused"] == "interrupted" and output["committed"] is False, output
            process.stdout.close()
            process.stderr.close()
        finally:
            os.close(held)
        assert files("waiting") == before and modes("waiting") == before_modes, "an interrupted commit writes nothing"
        assert sorted(path.name for path in app.iterdir()) == ["lib.rue", "main.rue"], list(app.iterdir())
        assert list(scratch.iterdir()) == [], list(scratch.iterdir())

        # Output stays bounded however many steps run.
        program("many")
        status, output, error = script("many", [{"tool": "references", "name": "lib.rue::one"}] * 55)
        assert status == 0 and len(output["steps"]) == 50 and output["moreSteps"] == 5, (status, error)
        # With an editing step too, where a step past them that failed is shown.
        read = {"tool": "references", "name": "lib.rue::one"}
        edit = {"tool": "rename", "name": "lib.rue::two", "newName": "deux"}
        status, output, error = script("many", [edit] + [read] * 54 + [{"tool": "references", "name": "nope"}, read])
        assert status == 1 and [step["step"] for step in output["steps"]] == list(range(50)) + [55], (status, error)
        assert output["moreSteps"] == 5 and output["failed"]["steps"] == [55], output

        # A step cannot commit; compile and its output are not for scripts;
        # a script needs one root.
        for step, needle in [({"tool": "rename", "name": "lib.rue::one", "newName": "u", "commit": True}, "cannot commit"),
                             ({"tool": "compile"}, "cannot run it"),
                             ({"tool": "script", "steps": []}, "cannot run another"),
                             ({"tool": "check", "sourceManifest": "m.toml"}, "cannot pass `sourceManifest`")]:
            status, output, error = script("many", [step])
            assert status == 2 and needle in error, (step, error)
        # What a step may change, the script may.
        (base / "compare.rue").write_text("struct P { a: i32, b: i32 }\nfn main() -> i32 { let p = P { a: 1, b: 2 }; if p == (P { a: 1, b: 2 }) { p.a } else { 0 } }\n")
        for step, expected in [({"tool": "remove-field", "field": "P.b"}, True), ({"tool": "rename", "name": "P.b", "newName": "c"}, False)]:
            status, output, error = cli(["script", "-", "--root", "compare.rue"], cwd=directory, stdin=json.dumps(step))
            assert status == 0 and output.get("behaviourMayChange", False) is expected, (output, error)

        # The steps' own roots may spell one file in two ways, not name two.
        for other, expected in [(str(base / "many/app/main.rue"), 0), ("many/app/../app/main.rue", 0), ("linked/app/main.rue", 2)]:
            asked = [{"tool": "outline", "terse": True, "root": root} for root in ("many/app/main.rue", other)]
            status, output, error = cli(["script", "-"], cwd=directory, stdin="".join(json.dumps(step) + "\n" for step in asked))
            assert status == expected and ("same root" in error) is (expected == 2), (other, output, error)
        status, output, error = cli(["script", "-"], cwd=directory, stdin=json.dumps({"tool": "references", "name": "x"}))
        assert status == 2 and "root" in error, error
        for bad in ["{", "[]", json.dumps({"name": "x"}), json.dumps({"tool": "nope"}), "", "\ufeff"]:
            status, output, error = cli(["script", "-", "--root", "many/app/main.rue"], cwd=directory, stdin=bad)
            assert status == 2 and "panicked" not in error, (bad, error)



def without_time(value):
    return {key: field for key, field in value.items() if key not in ("time", "checkMs")}


def script_tests():
    """Many calls in one: the `script` tool, and what rue-tool shares with it."""
    with tempfile.TemporaryDirectory(prefix="rue-script-") as directory:
        base = pathlib.Path(directory)
        wide = "pub struct Wide {\n" + "".join(f"    field_{index}: i32,\n" for index in range(1100)) + "}\n"
        main = CLI_MAIN.replace("\n\nfn", "\nconst wide = @import(\"wide.rue\");\n\nfn")

        def program(name):
            write_program(directory, name, {"app/main.rue": main, "app/lib.rue": CLI_LIB, "app/wide.rue": wide})
            return name + "/app/main.rue"

        def files(name):
            return {path.name: path.read_text() for path in (base / name / "app").iterdir()}

        def rejected(process, message, **arguments):
            send(process, tool_call("rejected", "script", arguments))
            response = receive_id(process, "rejected", timeout=60)
            assert_rpc_error(response, -32602)
            assert message in response["error"]["message"], response

        root = program("reads")
        # A script that only reads makes no copy: there is nowhere for one.
        nowhere = {"TMPDIR": str(base / "missing"), "RUE_SPEC_BINARY": str(base / "missing")}
        process = server(nowhere, cwd=directory)
        steps = [
            {"tool": "outline", "name": "t", "kind": "fn"},
            {"tool": "references", "name": "nope"},
            {"tool": "show", "handles": ["lib.rue::two"]},
            {"tool": "references"},
            {"tool": "explain-error", "code": "E0481"},
            {"tool": "find", "rules": [{"pattern": "lib.one()"}]},
        ]
        result, _ = handle_call(process, "script", {"root": root, "steps": steps})
        # Each step's result is the tool's own; one that fails stops nothing.
        assert [step["ok"] for step in result["steps"]] == [True, False, True, False, True, True], result
        assert result["ok"] is False and result["failed"] == {"count": 2, "steps": [1, 3]} and "message" not in result, result
        assert [(step["step"], step["tool"]) for step in result["steps"]] == [(index, step["tool"]) for index, step in enumerate(steps)], result
        for index in [0, 1, 2, 4, 5]:
            alone = {key: value for key, value in steps[index].items() if key != "tool"}
            if steps[index]["tool"] != "explain-error":
                alone["root"] = root
            alone, _ = handle_call(process, steps[index]["tool"], alone)
            assert without_time(result["steps"][index]["result"]) == without_time(alone), (index, result, alone)
        assert result["steps"][1]["result"]["refused"] == "not-found", result
        assert result["steps"][3]["result"]["refused"] == "bad-arguments", result
        assert "truncated" not in json.dumps(result) and "more" not in result, result
        result, _ = handle_call(process, "script", {"root": root, "steps": [steps[0]], "commit": True})
        assert result["ok"] is True and "failed" not in result, result
        assert result["committed"] is False and "nothing to commit" in result["message"], result
        # The first fifty are listed, and the first failures past them; all
        # are counted.
        result, _ = handle_call(process, "script", {"root": root, "steps": [steps[0]] * 52 + [steps[1]] * 12})
        assert [step["step"] for step in result["steps"]] == list(range(50)) + list(range(52, 62)) and result["moreSteps"] == 4, result
        assert result["steps"][-1]["result"]["refused"] == "not-found", result
        assert result["ok"] is False and result["failed"] == {"count": 12, "steps": list(range(52, 64))}, result
        # The root may be spelled another way in a step.
        result, _ = handle_call(process, "script", {"root": root, "steps": [dict(steps[0], root=str(base / root))]})
        assert result["ok"] is True, result

        # Together they keep to 24 KB and use nearly all of it: the longest
        # are cut and say so, the short ones and the refusals stay whole.
        def length(result):
            return len(json.dumps(result, separators=(",", ":"), ensure_ascii=False).encode())

        def emptied(value):
            """Whether a list or object in it is empty."""
            if isinstance(value, dict):
                return not value or any(map(emptied, value.values()))
            return isinstance(value, list) and (not value or any(map(emptied, value)))

        everything = {"tool": "show", "handles": ["Wide"]}
        fields = {"tool": "outline", "kind": "field"}
        result, _ = handle_call(process, "script", {"root": root, "steps": [everything, steps[1], fields, steps[2]]})
        assert 23000 < length(result) <= 24 * 1024, length(result)
        assert [bool(step.get("truncated")) for step in result["steps"]] == [True, False, True, False], result
        assert "\u2026cut" in result["more"] and result["steps"][1]["result"]["message"], result
        shown = json.dumps(result["steps"][0]["result"])
        assert "field_0: i32," in shown and "field_1099" not in shown, shown
        source = next(value for value in result["steps"][0]["result"]["declarations"][0].values() if isinstance(value, str) and "field_0" in value)
        kept, cut = source.split("\u2026cut: ")
        assert kept.endswith(",\n") and wide.startswith(kept), (kept[:80], kept[-80:], wide[:80])
        assert cut == f"{len(wide) - 1 - len(kept)} of {len(wide) - 1} bytes", (cut, len(kept), len(wide))
        assert result["steps"][0]["truncated"]["bytes"] > 20000, result
        rows = next(iter(result["steps"][2]["result"]["modules"].values()))
        # The outline cuts itself at 24 KB first, and the script cuts that.
        cut = re.fullmatch("\u2026cut: ([0-9]+) of ([0-9]+) items", rows[-1])
        assert cut and int(cut[1]) == int(cut[2]) - len(rows) + 1 and int(cut[2]) < 1100, rows[-2:]
        # However little room a step has, what is cut never reads as empty.
        for wanted in [everything, fields]:
            result, _ = handle_call(process, "script", {"root": root, "steps": [wanted, steps[1]] * 25})
            assert 20000 < length(result) <= 24 * 1024, length(result)
            assert all(step["result"]["refused"] == "not-found" and "truncated" not in step for step in result["steps"][1::2]), result
            for step in result["steps"][0::2]:
                assert step["truncated"]["bytes"] > 20000 and not emptied(step["result"]) and "\u2026cut" in json.dumps(step["result"], ensure_ascii=False), step
        many = base / "parts/app"
        write_program(directory, "parts", {"app/main.rue": "".join(f"const m{index} = @import(\"m{index}.rue\");\n" for index in range(40)) + "fn main() -> i32 { 0 }\n"})
        for index in range(40):
            (many / f"m{index}.rue").write_text("".join(f"pub const C{index}_{at}{'_long' * 30 * (index % 2)}: i32 = {at};\n" for at in range(60)))
        consts = {"tool": "outline", "kind": "const"}
        whole = len(handle_call(process, "outline", {"root": "parts/app/main.rue", "kind": "const"})[0]["modules"])
        for count in [1, 4, 20, 50]:
            result, _ = handle_call(process, "script", {"root": "parts/app/main.rue", "steps": [consts] * count})
            assert 20000 < length(result) <= 24 * 1024, (count, length(result))
            for step in result["steps"]:
                modules = step["result"]["modules"]
                left_out = whole - sum(name != "\u2026cut" for name in modules)
                assert left_out == 0 or modules.get("\u2026cut") == f"{left_out} of {whole} fields", (count, whole, list(modules))
                # An outline over 24 KB cuts its own last module, and says so.
                last = list(modules.values())[-1] if isinstance(modules, dict) and modules else None
                assert not emptied(step["result"]) and all(isinstance(modules, str) or isinstance(rows, str) or "\u2026cut" in rows[-1] or len(rows) == 60 or (rows is last and "cut" in step["result"]) for rows in (modules.values() if isinstance(modules, dict) else [])), (count, step)
        assert "\u2026cut" in json.dumps(result["steps"][0]["result"], ensure_ascii=False), result["steps"][0]
        # A tool's error reads like any other failure.
        result, _ = handle_call(process, "script", {"root": root, "steps": [{"tool": "spec"}]})
        assert result["ok"] is False and result["steps"][0]["ok"] is False and list(result["steps"][0]["result"]) == ["error"], result

        # What is not a script runs nothing.
        rename = {"tool": "rename", "name": "lib.rue::two", "newName": "deux"}
        for step, message in [({"tool": "nope"}, "steps[1]: no tool named `nope`"), ({"name": "x"}, "steps[1].tool is required"),
                              ({"tool": "compile"}, "cannot run it"), ({"tool": "script", "steps": []}, "cannot run another"),
                              (dict(rename, commit=True), "steps[1]: a step cannot commit"), ("outline", "steps[1] must be an object"),
                              (dict(steps[0], root="other.rue"), "steps[1]: every step uses the script's root"),
                              ({"tool": "check", "sourceManifest": "m"}, "cannot pass `sourceManifest`")]:
            rejected(process, message, root=root, steps=[steps[0], step])
        rejected(process, "at least one step", root=root, steps=[])
        rejected(process, "root is required", steps=[steps[0]])
        rejected(process, "unknown argument: dryRun; see help script", root=root, steps=[steps[0]], dryRun=True)
        # An editing step needs the copy.
        send(process, tool_call("no-copy", "script", {"root": root, "steps": [rename]}))
        refused = receive_id(process, "no-copy", timeout=60)["result"]
        assert refused["isError"] is True and "running the script" in refused["content"][0]["text"], refused
        close(process)
        # The command line reads the same way.
        text = "# a comment\n" + "".join(json.dumps(step) + "\n" for step in steps)
        status, output, error = cli(["script", "-", "--root", root], cwd=directory, stdin=text, extra_env=nowhere)
        assert status == 1 and output["failed"] == {"count": 2, "steps": [1, 3]}, (status, output, error)
        assert output["steps"][2]["line"] == 4 and "two() -> i32 { 2 }" in json.dumps(output["steps"][2]["result"]), output
        status, output, error = cli(["script", "-", "--root", root], cwd=directory, stdin=json.dumps(steps[0]), extra_env=nowhere)
        assert status == 0 and output["ok"] is True and "line" not in output["steps"][0], (status, output, error)

        # With an editing step, it is rue-tool's script: each step sees the
        # edits before it, and the files are written once or not at all.
        scratch = base / "scratch"
        scratch.mkdir()
        root = program("edits")
        before = files("edits")
        process = server({"TMPDIR": str(scratch)}, cwd=directory)
        edits = [rename, {"tool": "references", "name": "lib.rue::deux"}, {"tool": "explain-error", "code": "E0481"}]
        result, _ = handle_call(process, "script", {"root": root, "steps": edits})
        assert result["ok"] is True and result["committed"] is False and files("edits") == before, result
        assert result["files"]["names"] == ["edits/app/lib.rue", "edits/app/main.rue"], result
        renamed, uses = result["steps"][0]["result"], result["steps"][1]["result"]
        assert renamed["edits"] == 2 and "committed" not in renamed and uses["count"] == 1, result
        assert "edits/app/main.rue" in uses["sites"] and "/tree/" not in json.dumps(result), result
        # Under an absolute root, paths are the real ones too.
        absolute, _ = handle_call(process, "script", {"root": str(base / root), "steps": edits})
        assert absolute["ok"] is True and "/tree/" not in json.dumps(absolute) and str(scratch) not in json.dumps(absolute), absolute
        assert [path for path in absolute["steps"][1]["result"]["sites"] if path.endswith("edits/app/main.rue")], absolute
        # A step that fails ends it, with its whole refusal.
        breaking = {"tool": "edit", "ops": [{"op": "replace-body", "handle": "lib.rue::deux", "body": "{ true }"}]}
        result, _ = handle_call(process, "script", {"root": root, "steps": [rename, breaking, edits[1]], "commit": True})
        assert result["ok"] is False and result["failed"] == {"count": 1, "steps": [1]} and len(result["steps"]) == 2, result
        assert result["steps"][1]["result"]["detail"]["newDiagnostics"] and files("edits") == before, result
        # Bounded as well.
        result, _ = handle_call(process, "script", {"root": root, "steps": [rename, everything, fields]})
        assert len(json.dumps(result, separators=(",", ":"), ensure_ascii=False).encode()) <= 24 * 1024 and "truncated" in result["steps"][1], result
        result, _ = handle_call(process, "script", {"root": root, "steps": edits, "commit": True})
        assert result["committed"] is True and "fn deux" in files("edits")["lib.rue"] and "lib.deux()" in files("edits")["main.rue"], result
        # The server's own analysis follows.
        assert handle_call(process, "references", {"root": root, "name": "lib.rue::deux"})[0]["count"] == 1
        result, _ = handle_call(process, "script", {"root": "missing.rue", "steps": edits})
        assert result["refused"] == "io", result
        close(process)
        assert list(scratch.iterdir()) == [], list(scratch.iterdir())

        # A script that cannot start says why.
        gone = base / "gone"
        gone.mkdir()
        process = server(cwd=gone)
        gone.rmdir()
        send(process, tool_call("gone", "script", {"root": str(base / root), "steps": edits}))
        refused = receive_id(process, "gone", timeout=60)["result"]
        assert refused["isError"] is True and "working directory" in refused["content"][0]["text"], refused
        close(process)

        # rue-tool sums up each step unless asked for the results.
        root = program("tool")
        text = "".join(json.dumps(step) + "\n" for step in edits)
        status, output, error = cli(["script", "-", "--root", root], cwd=directory, stdin=text)
        assert status == 0 and output["steps"][1]["summary"] == {"count": 1}, (status, output, error)
        status, output, error = cli(["script", "-", "--root", root, "--results"], cwd=directory, stdin=text)
        assert status == 0 and output["steps"][1]["result"]["count"] == 1 and "summary" not in output["steps"][1], (status, output, error)
        # Asked to confirm, it writes only once answered.
        (base / "edits.jsonl").write_text(text)
        before = files("tool")
        for answer, committed in [("", False), ("no\n", False), ("go\n", True)]:
            done = subprocess.run([os.environ["RUE_MCP_BINARY"], "script", "edits.jsonl", "--root", root, "--commit", "--confirm"],
                                  cwd=directory, input=answer, capture_output=True, text=True, timeout=60)
            ready, result = done.stdout.splitlines()
            assert json.loads(ready) == {"ready": True} and json.loads(result)["committed"] is committed, done
            assert (files("tool") == before) is not committed, (answer, files("tool"))

        # As an op of the single tool.
        root = program("single")
        process = server(cwd=directory, extra_args=["--surface", "single"])
        for wanted in [steps[:1], edits]:
            result, _ = handle_call(process, "rue", {"op": "script", "root": root, "steps": wanted})
            assert result["ok"] is True and len(result["steps"]) == len(wanted), result
        close(process)

        # The server runs itself again for a script that edits.
        root = program("rebuilt")
        own = base / "own-rue-mcp"
        shutil.copy(os.environ["RUE_MCP_BINARY"], own)
        process = server({"RUE_MCP_BINARY": str(own)}, cwd=directory)
        assert handle_call(process, "script", {"root": root, "steps": steps[:1]})[0]["ok"] is True
        own.unlink()
        send(process, tool_call("gone", "script", {"root": root, "steps": edits}))
        refused = receive_id(process, "gone", timeout=60)["result"]
        assert refused["isError"] is True and "restart the server" in refused["content"][0]["text"], refused
        assert handle_call(process, "script", {"root": root, "steps": steps[:1]})[0]["ok"] is True
        close(process)

        def children(process):
            listed = subprocess.run(["ps", "-A", "-o", "pid=,ppid="], capture_output=True, text=True).stdout
            return [int(line.split()[0]) for line in listed.splitlines() if int(line.split()[1]) == process.pid]

        # A cancelled script ends, writes nothing and leaves no copy.
        # One that does not react, here stopped, is killed.
        for ending in ["cancel", "close", "timeout", "stopped", "stopped-close", "terminate"]:
            root = program(ending)
            before = files(ending)
            marker = base / (ending + "-started")
            slow = base / (ending + ".sh")
            slow.write_text(f"#!/bin/sh\ntouch {marker}\nsleep 12\nexec \"$REAL_RUE_BINARY\" \"$@\"\n")
            slow.chmod(0o755)
            limit = {"timeout": "4"}.get(ending, "900")
            process = server({"TMPDIR": str(scratch), "RUE_BINARY": str(slow), "REAL_RUE_BINARY": os.environ["RUE_BINARY"], "RUE_SCRIPT_TIMEOUT": limit}, cwd=directory)
            send(process, tool_call("slow", "script", {"root": root, "steps": [rename, {"tool": "check"}], "commit": True}))
            deadline = time.time() + 60
            while not marker.exists() and time.time() < deadline:
                if limit == "4" and select.select([process.stdout], [], [], 0)[0]:
                    break
                time.sleep(0.02)
            [private] = scratch.iterdir() if ending != "timeout" else [scratch]
            assert ending == "timeout" or (marker.exists() and stat.S_IMODE(private.stat().st_mode) == 0o700), (ending, oct(private.stat().st_mode))
            started = time.monotonic()
            if ending.startswith("stopped"):
                for child in children(process):
                    os.kill(child, signal.SIGSTOP)
            if ending == "timeout":
                refused = receive_id(process, "slow", timeout=60)["result"]
                assert refused["isError"] is True and "ran for 4 seconds" in refused["content"][0]["text"], refused
            elif ending in ("cancel", "stopped"):
                send(process, {"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": "slow"}})
                # The next response is the next request's.
                send(process, request("after", "tools/list"))
                assert receive_id(process, "after")["result"]["tools"]
            if ending == "terminate":
                scripts = children(process)
                process.terminate()
                assert process.wait(timeout=10) == -signal.SIGTERM
                # The script ends with the server.
                while scripts and time.monotonic() - started < 6:
                    running = subprocess.run(["ps", "-o", "pid=,stat=", "-p", ",".join(map(str, scripts))], capture_output=True, text=True).stdout
                    scripts = [line for line in running.splitlines() if "Z" not in line.split()[1]] and scripts
                    time.sleep(0.05)
                assert not scripts, scripts
                for stream in (process.stdin, process.stdout, process.stderr):
                    stream.close()
            else:
                close(process)
            # One that reacts ends when asked, before it would be killed.
            assert time.monotonic() - started < (2.9 if ending == "cancel" else 8), (ending, "the script must not run on")
            assert files(ending) == before and list(scratch.iterdir()) == [], (ending, files(ending), list(scratch.iterdir()))


def run_on_tree(process, tool, files, arguments, commit=True, extra=None):
    """Run an editing tool on a program of several files, `main.rue` the root, from
    its directory's parent: the result, and every .rue file after it.

    `extra` are files that are there but not part of the program. A refusal or a
    dry run must change nothing, and a commit must be clean."""
    with tempfile.TemporaryDirectory() as directory:
        base = pathlib.Path(directory)
        for name, text in {**files, **(extra or {})}.items():
            (base / name).parent.mkdir(parents=True, exist_ok=True)
            (base / name).write_bytes(text.encode())
        located = ("from", "to") if tool == "move-file" else ("to",)
        arguments = {key: str(base / value) if key in located else value for key, value in arguments.items()}
        result, _ = handle_call(process, tool, {"root": str(base / "main.rue"), "commit": commit, **arguments})
        result = json.loads(json.dumps(result).replace(directory + "/", "").replace(os.path.realpath(directory) + "/", ""))
        after = {str(path.relative_to(base)): path.read_bytes().decode() for path in base.rglob("*.rue")}
        if not commit or "refused" in result:
            assert after == {**files, **(extra or {})}, (arguments, result)
        elif not result.get("note", "").startswith("nothing"):
            assert result["committed"] is True and result["checked"] == "full", result
            assert result["newDiagnostics"] == [] and result["behaviourChanged"] is False, result
        return result, after


def refused_as(result, reason):
    """The detail of a refusal, which must be for `reason`."""
    result = result[0] if isinstance(result, tuple) else result
    assert result.get("refused") == reason, (reason, result)
    return result.get("detail")


VISIBLE = {
    "main.rue": """const geo = @import("geo");
const Alias = geo.Point;
const other = @import("other.rue");

fn main() -> i32 {
    let g = @import("geo/shape.rue");
    let p = Alias { x: 1 };
    let inner = geo.inner;
    p.x + g.area(2) + other.k() + geo.LIMIT + inner.deep()
}

fn idle(comptime T: type) -> i32 { @import("geo/shape.rue").hidden() }
""",
    "other.rue": "pub fn k() -> i32 { 1 }\nconst area: i32 = 3;\nfn own() -> i32 { area }\n",
    "geo/_geo.rue": """pub const inner = @import("shape.rue");
pub struct Point { x: i32 }
/// A limit.
pub const LIMIT: i32 = 4;
pub enum E { A, B }
pub fn make() -> Point { Point { x: LIMIT } }
""",
    "geo/shape.rue": """const f = @import("_geo.rue");
pub fn area(n: i32) -> i32 { n * f.LIMIT }
pub fn deep() -> i32 { helper() + only_here() }
pub fn hidden() -> i32 { 3 }
pub   fn only_here() -> i32 { 3 }
fn helper() -> i32 { 1 }
""",
}


def argument_order_tests():
    """What is wrong with the arguments alone is said before the program is
    loaded: here it cannot be, which is what is said of good arguments."""
    process = server()
    broken = {"main.rue": "fn main( -> i32 { 0 }\n"}
    value = [{"in": "f", "value": "x as u64"}]
    field = {"type": "T", "field": "f", "fieldType": "i32", "default": "0"}
    added = {"name": "a", "type": "i32", "default": "0"}
    good = {
        "add-field": [field, {**field, "after": "g"}],
        "add-variant": [{"type": "T", "variant": "V(i32)"}],
        "change-signature": [{"changes": [{"name": "m.rue::f*", "params": [added]}]}],
        "edit": [{"ops": [{"op": "replace", "handle": "f", "source": "fn f() {}"}, {"op": "insert", "after": "T.f", "source": "fn g(borrow self) {}"}, {"op": "insert", "module": "main.rue", "source": "fn g() {}"}, {"op": "replace-body", "handle": "f", "body": "{ }"}]}],
        "extract-function": [{"in": "f", "snippet": "a + b", "name": "g"}, {"in": "f", "from": "let a", "to": "b;", "name": "g", "types": {"a": "i32"}}, {"in": "test t", "lines": [1, 2], "name": "g"}],
        "extract-variable": [{"in": "f", "snippet": "a + b", "name": "c"}, {"in": "test t", "snippet": "a", "name": "c", "all": True, "line": 3, "type": "[i32; 2]"}],
        "inline-variable": [{"in": "T.f", "name": "c"}, {"in": "f", "name": "c", "line": 3}],
        "change-return-type": [{"name": "f*", "type": "T", "wrap": "T { v: $value }"}, {"name": ["f"], "type": "T", "call": "$call.v", "sites": [{"in": "f", "value": "$call.w"}]}],
        "convert-to-method": [{"name": "f"}, {"name": "m.rue::f", "self": "t", "unverified": "skip"}],
        "convert-to-function": [{"name": "T.f"}, {"name": "T.f", "self": "t", "newName": "g"}],
        "extract-struct": [{"type": "T", "fields": ["a", "b"], "into": "N", "name": "n"}],
        "inline-struct": [{"field": "T.a"}],
        "split-field": [{"type": "T", "field": "a", "into": "b", "seeds": ["f", "g(x)"], "default": "0", "keep": ["T.c"], "sites": [{"in": "f", "value": "a"}]}],
        "inline-function": [{"name": "m.rue::f", "sites": ["g", "test t"], "unverified": "skip"}, {"name": "T.f", "sites": "m.rue::*", "keep": True}],
        "introduce-enum": [{"name": "Mode", "prefix": "MODE_", "variants": ["A", "B"], "placeholder": "A"}],
        "move": [{"name": "m.rue::f*", "to": "b.rue", "with": ["g"], "after": "h"}],
        "move-file": [{"from": "a.rue", "to": "sub/b.rue", "makePub": True}],
        "rename": [{"name": "f", "newName": "g"}, {"path": "main.rue", "line": 1, "newName": "g"}],
        "set-visibility": [{"name": ["f", "T*"], "pub": True}],
        "definition": [{"path": "main.rue", "offset": 3}],
        "outline": [{}],
    }
    bad = {
        "add-field": [{**field, "sites": value}, {**field, "default": "x as u64"}, {**field, "after": "g", "before": "h"}],
        "convert-to-function": [{"name": "T.f", "self": "a b"}, {"name": "T.f", "newName": "fn"}],
        "extract-struct": [{"type": "T", "fields": [], "into": "N", "name": "n"}, {"type": "T", "fields": ["a", "a"], "into": "N", "name": "n"}, {"type": "T", "fields": ["a"], "into": "a b", "name": "n"}],
        "add-variant": [{"type": "T", "variant": "V(i32)", "after": "A", "before": "B"}, {"type": "T", "variant": "V(i32)", "sites": value}],
        "change-signature": [{"changes": [{"name": "m*.rue", "params": []}]}, {"changes": [{"name": "f", "params": [{**added, "sites": value}]}]}],
        "edit": [
            {"ops": [{"op": "delete", "handle": "f"}, op]}
            for op in [
                {"op": "replace", "handle": "f", "source": "fn f() { x as u64 }"},
                {"op": "replace", "handle": "f", "source": "fn f() {} fn g() {}"},
                {"op": "replace", "handle": "f", "source": ""},
                {"op": "replace-body", "handle": "f", "body": "{ } fn g() { }"},
                {"op": "insert", "after": "f", "source": "fn g( {}"},
                {"op": "insert", "after": "f", "source": "// nothing"},
                {"op": "insert", "after": "f", "module": "main.rue", "source": "fn g() {}"},
                {"op": "patch", "handle": "f", "old": "a", "new": "a"},
                {"op": "patch", "handle": "f", "new": "a"},
            ]
        ],
        "extract-function": [
            {"in": "f", "name": "g", **part}
            for part in [{}, {"snippet": "a", "lines": [1, 2]}, {"from": "a"}, {"to": "a"}, {"lines": [2, 1]}, {"lines": [1]}, {"snippet": ""}, {"snippet": "a", "types": {"a": "not a type"}}, {"snippet": "a", "name": "not one"}, {"snippet": "a", "in": "f*"}]
        ],
        "extract-variable": [{"in": "f*", "snippet": "a", "name": "c"}, {"in": "f", "snippet": " ", "name": "c"}, {"in": "f", "snippet": "a", "name": "not one"}, {"in": "f", "snippet": "a", "name": "c", "type": "not a type"}],
        "inline-variable": [{"in": "f*", "name": "c"}, {"in": "f", "name": "not one"}],
        "change-return-type": [{"name": "m*.rue", "type": "T"}, {"name": "f", "type": "T", "wrap": "$call"}, {"name": "f", "type": "T", "sites": value}],
        "inline-function": [{"name": "f*"}, {"name": "f", "sites": []}],
        "introduce-enum": [
            {"name": "Mode", "prefix": "MODE_", "variants": ["A", "A"]},
            {"name": "Mode", "prefix": "MODE_", "placeholder": "not one"},
            {"name": "Mode", "constants": ["A", "B"], "variants": ["A"]},
        ],
        "move": [
            {"name": "f", "to": "b.txt"},
            {"name": "m*.rue", "to": "b.rue"},
            {"name": "f", "with": ["m*.rue"], "to": "b.rue"},
            {"name": "f", "to": "b.rue", "after": "g", "before": "h"},
        ],
        "move-file": [{"from": "a.rue", "to": "b.txt"}, {"from": "a.rue", "to": "sub/"}],
        "rename": [{"newName": "g"}, {"name": "f", "newName": "not one"}, {"path": "main.rue", "newName": "g"}],
        "references": [{"path": "main.rue"}, {"offset": 3}],
        "set-visibility": [{"name": "m*.rue", "pub": True}],
        "definition": [{}],
    }
    for tools, early in [(good, False), (bad, True)]:
        for tool, calls in tools.items():
            for arguments in calls:
                if tool in ("definition", "references", "outline"):
                    with tempfile.TemporaryDirectory() as directory:
                        (pathlib.Path(directory) / "main.rue").write_text(broken["main.rue"])
                        result, _ = handle_call(process, tool, {"root": f"{directory}/main.rue", **arguments})
                else:
                    result, _ = run_on_tree(process, tool, broken, arguments)
                reason = result["refused"]
                assert (reason in ("bad-arguments", "bad-name", "bad-snippet", "bad-rewrite")) == early, (tool, arguments, result)
                assert early or reason == "does-not-parse", (tool, arguments, result)
    # With a name, whether the program has the file is said first.
    for path, reason in [("other.rue", "not-in-program"), ("main.rue", "bad-arguments")]:
        with tempfile.TemporaryDirectory() as directory:
            for name in ("main.rue", "other.rue"):
                (pathlib.Path(directory) / name).write_text("fn main() -> i32 { 0 }\n")
            for tool in ("definition", "references", "rename"):
                extra = {"newName": "g"} if tool == "rename" else {}
                result, _ = handle_call(process, tool, {"root": f"{directory}/main.rue", "name": "main", "path": f"{directory}/{path}", **extra})
                assert result["refused"] == reason, (tool, path, result)
    # What the text is judged as is what it replaces or follows.
    for handle in ["f", "T.f"]:
        result, _ = run_on_tree(process, "edit", broken, {"ops": [{"op": "replace", "handle": handle, "source": "fn f( {}"}]})
        assert result["message"] == "ops[0]: the snippet does not parse" and result["detail"], result
    close(process)
    # Nor does a script run a step when a later one cannot run.
    with tempfile.TemporaryDirectory(prefix="rue-cli-") as directory:
        (pathlib.Path(directory) / "main.rue").write_text("fn f() -> i32 { 1 }\nfn main() -> i32 { f() }\n")
        steps = [{"tool": "rename", "name": "f", "newName": "g"}, {"tool": "edit", "ops": [{"op": "replace", "handle": "g", "source": "fn g() { x as u64 }"}]}]
        script = "".join(json.dumps(step) + "\n" for step in steps)
        status, output, error = cli(["script", "-", "--root", "main.rue"], cwd=directory, stdin=script)
        assert status == 1 and [step["step"] for step in output["steps"]] == [1], (output, error)
        assert output["failed"] == {"count": 1, "steps": [1]} and "no step ran" in output["message"], output
        assert output["steps"][0]["refusal"]["refused"] == "bad-rewrite", output


def retained_program_tests():
    """One analysis follows the program, whatever changes it, and what it
    reads and writes on the way is never seen."""
    files = {
        "main.rue": 'const b = @import("sub/b.rue");\nconst again = b;\nconst k: i32 = b.K;\nfn unused() -> i32 { 1 }\nfn main() -> i32 { b.f() + k }\n',
        "sub/b.rue": "pub const K: i32 = 2;\npub fn f() -> i32 { g() }\nfn g() -> i32 { 1 }\npub struct T { n: i32 }\n",
    }
    with tempfile.TemporaryDirectory() as directory:
        top = pathlib.Path(directory).resolve()
        base, temporary = top / "w", top / "tmp"
        temporary.mkdir()

        def write(changes=files):
            for name, text in changes.items():
                (base / name).parent.mkdir(parents=True, exist_ok=True)
                (base / name).write_text(text)

        def start(**environment):
            return server({"TMPDIR": str(temporary), **environment}, cwd=base)

        def ask(tool, **arguments):
            result, _ = handle_call(process, tool, {"root": "main.rue", **arguments})
            assert "rue-mcp-program" not in json.dumps(result) and str(temporary) not in json.dumps(result), result
            return result

        def calls(name="main"):
            shown = ask("show", handles=[name])
            assert "declarations" in shown, shown
            return shown["declarations"][0].get("calls")

        def reused(result):
            return result["time"]["reusedAnalysis"]

        write()
        process = start()
        # The outline needs no analysis, so a program that has none has one.
        rows = lambda result: {row[0]: row[1] for module in result["modules"].values() for row in module}
        kinds = {"b": "mod", "again": "mod", "k": "const", "unused": "fn", "main": "fn", "K": "const", "f": "fn", "g": "fn", "T": "struct", "T.n": "field"}
        assert rows(ask("outline")) == kinds
        assert ask("outline")["time"]["analysisMs"] == 0
        write({"main.rue": files["main.rue"] + "fn wrong() -> i32 { true }\n"})
        assert rows(ask("outline")) == {**kinds, "wrong": "fn"}
        write()

        # An edit's check is the analysis of what it commits.
        assert calls() == ["f"]
        dry = ask("edit", ops=[{"op": "replace-body", "handle": "main", "body": "{ b.f() + unused() }"}])
        assert dry["newDiagnostics"] == [] and calls() == ["f"], dry
        done = ask("edit", ops=[{"op": "replace-body", "handle": "main", "body": "{ b.f() + unused() }"}], commit=True)
        assert done["committed"] is True and done["reusedCheck"] is True, done
        # An edit says where its time went, and no other call does.
        for edit, checked in [(dry, True), (done, False)]:
            time, phases = edit["time"], edit["time"]["phases"]
            assert sorted(phases) == ["analysis", "check", "plan", "read", "write"], time
            assert 0 <= time["ms"] - sum(phases.values()) <= len(phases), time
            assert phases["analysis"] == time["analysisMs"] and time["checkAnalysisMs"] <= phases["check"], time
            assert (time["checkAnalysisMs"] > 0) == checked and (phases["write"] > 0) <= edit["committed"], time
        shown = ask("show", handles=["main"])
        assert "phases" not in shown["time"], shown
        assert reused(shown) and shown["declarations"][0]["calls"] == ["f", "unused"], shown
        # What is wrong is said of the program's own files.
        bad = ask("edit", ops=[{"op": "insert", "module": "sub/b.rue", "source": "pub fn h() -> i32 { nothing }"}, {"op": "replace-body", "handle": "main", "body": "{ b.h() }"}])
        assert [line.split(":")[0] for line in bad["newDiagnostics"]] == ["sub/b.rue"], bad
        assert calls() == ["f", "unused"] and reused(ask("show", handles=["main"]))

        # Every change on disk is followed: a text, a file more, one less.
        write()
        assert calls() == ["f"]
        write({"main.rue": files["main.rue"].replace("b.f() + k", "c.z()") + 'const c = @import("c.rue");\n', "c.rue": "pub fn z() -> i32 { 3 }\n"})
        assert calls() == ["z"] and "z" in rows(ask("outline"))
        (base / "c.rue").unlink()
        for tool, arguments in [("outline", {}), ("show", {"handles": ["main"]})]:
            assert refused_as(ask(tool, **arguments), "imports-unresolved") is not None
        write()
        assert calls() == ["f"] and "z" not in rows(ask("outline"))
        # What stops an edit's check is said of the program's own files.
        for source in ['const q = @import("nowhere.rue");', 'const q = @import("main.rue/x.rue");']:
            stopped = ask("edit", ops=[{"op": "insert", "module": "main.rue", "source": source}])
            assert len(stopped["newDiagnostics"]) == 1, stopped
        # A file moved behind a link is the same text, and no longer ours.
        for name in ["sub/b.rue", "extra.rue"]:
            write({"extra.rue": "pub fn e() -> i32 { 1 }\n", "main.rue": files["main.rue"].replace("+ k", "+ extra.e()") + 'const extra = @import("extra.rue");\n'})
            assert calls() == ["e", "f"]
            (base / name).rename(top / "real.rue")
            (base / name).symlink_to(top / "real.rue")
            assert calls() == (["e"] if name == "sub/b.rue" else ["f"]), name
            detail = ask("rename", name="f" if name == "sub/b.rue" else "e", newName="renamed", commit=True)
            assert "refused" in detail and "renamed" not in (top / "real.rue").read_text(), detail
            # The second file follows the first behind a link.
            if name == "sub/b.rue":
                (base / "extra.rue").rename(top / "other.rue")
                (base / "extra.rue").symlink_to(top / "other.rue")
                assert calls() is None or calls() == [], calls()
                (base / "extra.rue").unlink()
            (base / name).unlink()
            write()
        # A standard library of the project's own is the one it imports.
        write({"main.rue": files["main.rue"].replace("+ k", "+ own()") + 'const std = @import("std");\nfn own() -> i32 { std.mine() }\n'})
        assert "calls" not in ask("show", handles=["own"])["declarations"][0]
        write({"std/_std.rue": "pub fn mine() -> i32 { 1 }\n"})
        own = ask("edit", ops=[{"op": "replace-body", "handle": "own", "body": "{ std.mine() + 1 }"}])
        assert own.get("checked") == "full" and own["newDiagnostics"] == [], own
        shutil.rmtree(base / "std")
        write({
            "std/_std.rue": 'pub const extra = @import("extra.rue");\n', "std/extra.rue": "pub fn mine() -> i32 { 1 }\n",
            "main.rue": files["main.rue"].replace("+ k", "+ own()") + 'const std = @import("std");\nfn own() -> i32 { std.extra.mine() }\n',
        })
        own = ask("edit", ops=[{"op": "replace-body", "handle": "own", "body": "{ std.extra.mine() + 1 }"}])
        assert own.get("checked") == "full" and own["newDiagnostics"] == [], own
        shutil.rmtree(base / "std")
        write()
        assert calls() == ["f"]
        # Every copy goes with the server, however that ends.
        assert list(temporary.iterdir()) != []
        close(process)
        assert list(temporary.iterdir()) == []
        process = start()
        assert calls() == ["f"] and len(list(temporary.iterdir())) == 1
        process.send_signal(signal.SIGTERM)
        process.wait(timeout=10)
        assert list(temporary.iterdir()) == []
        process.stderr.read()
        status, output, error = cli(["call", "show", "--json", json.dumps({"root": "main.rue", "handles": ["main"]})], cwd=base, extra_env={"TMPDIR": str(temporary)})
        assert status == 0 and list(temporary.iterdir()) == [], (output, error)

        # Reading needs no directory to put a copy in.
        process = start(TMPDIR=str(temporary / "missing"))
        assert calls() == ["f"] and reused(ask("show", handles=["main"]))
        write({"main.rue": files["main.rue"].replace("b.f() + k", "unused()")})
        assert calls() == ["unused"]
        close(process)


def background_analysis_tests():
    """The first call that names a program, or the server's own option, has
    it analysed for the next."""
    def analysed(process, directory, before=None, root="main.rue"):
        if before:
            handle_call(process, *before)
        # The copy is made with the program locked, for as long as it takes.
        deadline = time.monotonic() + 10
        while not list((directory / "tmp").iterdir()) and time.monotonic() < deadline:
            time.sleep(0.01)
        result, _ = handle_call(process, "show", {"root": root, "handles": ["main"]})
        assert result["declarations"][0]["calls"] == ["f"], result
        return result["time"]["reusedAnalysis"]

    cases = [
        (["--root", "main.rue"], {}, None),
        ([], {"RUE_MCP_ROOT": "main.rue"}, None),
        ([], {}, ("outline", {"root": "main.rue"})),
        ([], {}, ("check", {"root": "main.rue"})),
        ([], {}, ("rename", {"root": "main.rue", "name": "f", "newName": "not one"})),
    ]
    for arguments, environment, before in cases:
        with tempfile.TemporaryDirectory() as directory:
            directory = pathlib.Path(directory)
            (directory / "tmp").mkdir()
            (directory / "main.rue").write_text("fn f() -> i32 { 1 }\nfn main() -> i32 { f() }\n")
            process = server({"TMPDIR": str(directory / "tmp"), **environment}, cwd=directory, extra_args=arguments)
            assert analysed(process, directory, before), (arguments, environment, before)
            close(process)
            assert list((directory / "tmp").iterdir()) == []
    # It holds up no other program, and leaves nothing when it is cut off.
    with tempfile.TemporaryDirectory() as directory:
        base = pathlib.Path(directory)
        (base / "tmp").mkdir()
        many = "".join(f"fn step_{n}(a: i32) -> i32 {{ let b = a + {n}; if b > 3 {{ step_{n + 1}(b) }} else {{ b * 2 }} }}\n" for n in range(2000))
        (base / "big.rue").write_text(many + "fn step_2000(a: i32) -> i32 { a }\nfn main() -> i32 { step_0(1) }\n")
        (base / "main.rue").write_text("fn f() -> i32 { 1 }\nfn main() -> i32 { f() }\n")
        process = server({"TMPDIR": str(base / "tmp")}, cwd=base, extra_args=["--root", "big.rue"])
        deadline = time.monotonic() + 30
        while not list((base / "tmp").iterdir()):
            assert time.monotonic() < deadline
            time.sleep(0.001)
        send(process, tool_call("big", "show", {"root": "big.rue", "handles": ["main"]}))
        send(process, tool_call("small", "show", {"root": "main.rue", "handles": ["main"]}))
        assert receive(process, timeout=60)["id"] == "small"
        receive_id(process, "big", timeout=60)
        close(process)
        for wait in [0, 0.001, 0.002, 0.004, 0.008] * 8:
            process = server({"TMPDIR": str(base / "tmp")}, cwd=base)
            handle_call(process, "outline", {"root": "main.rue"})
            time.sleep(wait)
            close(process)
            assert list((base / "tmp").iterdir()) == [], wait
    # A root that is not there is for the call that names it.
    process = server(extra_args=["--root", "nowhere/main.rue"])
    assert "refused" in handle_call(process, "outline", {"root": "nowhere/main.rue"})[0]
    close(process)


def file_set_tests():
    """An edit that changes which files the program has is checked as a fresh
    analysis would: in a script, in the server's copy and on disk."""
    files = {
        "main.rue": 'const lib = @import("lib.rue");\nfn main() -> i32 { lib.one() }\nfn spare() -> i32 { 1 }\n',
        "lib.rue": "pub fn one() -> i32 { 1 }\npub fn two() -> i32 { 2 }\n",
        "extra.rue": "pub fn ex() -> i32 { 41 }\n",
    }
    process = server()
    add = {"op": "insert", "module": "main.rue", "source": 'const extra = @import("extra.rue");'}

    def body(text, handle="main"):
        return {"op": "replace-body", "handle": handle, "body": text}

    edit = lambda *ops: {"tool": "edit", "ops": list(ops), "allowUnreached": True}
    move = lambda name, to: {"tool": "move", "name": name, "to": to, "unverified": "include", "makePub": True}
    drop = {"op": "delete", "handle": "main.rue::lib"}
    moved = [move("two", "new.rue"), edit({"op": "insert", "module": "main.rue", "source": 'const fresh = @import("new.rue");'})]
    cases = [
        ([edit(add, body("{ lib.one() + true }"))], False),
        ([edit(add, body("{ extra.nope() }"))], False),
        ([edit(add), edit(body("{ extra.nope() }"))], False),
        ([edit(add), edit(body("{ lib.one() + true }"))], False),
        ([edit(body("{ true }"))], False),
        ([edit(body("{ 3 }"), drop)], True),
        ([edit(body("{ 3 }"), drop), edit(body("{ lib.one() }"))], False),
        ([edit(body("{ 3 }"), drop), edit(body("{ true }"))], False),
        ([edit(body("{ 3 }"), drop), edit(body("{ 4 }"))], True),
        ([move("two", "new.rue"), edit(body("{ lib.nope() }"))], False),
        ([*moved, edit(body("{ fresh.two() }"))], True),
        ([*moved, edit(body("{ fresh.nope() }"))], False),
        ([*moved, edit(body("{ lib.two() }"))], False),
        ([move("spare", "new.rue"), move("spare", "lib.rue"), edit(body("{ lib.spare() }"))], True),
        ([move("spare", "new.rue"), move("spare", "lib.rue"), edit(body("{ lib.spare() + true }"))], False),
    ]
    for steps, good in cases:
        for whole in (True, False):
            with tempfile.TemporaryDirectory() as directory:
                base = pathlib.Path(directory).resolve()
                for name, text in files.items():
                    (base / name).write_text(text)
                root = str(base / "main.rue")
                placed = json.loads(json.dumps(steps).replace('"to": "', f'"to": "{base}/'))
                if whole:
                    result, _ = handle_call(process, "script", {"root": root, "commit": True, "steps": placed})
                    committed = result["committed"]
                else:
                    for step in placed:
                        arguments = {key: value for key, value in step.items() if key != "tool"}
                        before = {path.name: path.read_text() for path in base.glob("*.rue")}
                        result, _ = handle_call(process, step["tool"], {"root": root, "commit": True, **arguments})
                        committed = result.get("committed", False)
                        if not committed:
                            break
                assert committed is good, (steps, whole, result)
                if not good:
                    said = result["steps"][-1]["result"] if whole else result
                    if whole:
                        of_script = re.sub(r"/\S*/", "", json.dumps(said["detail"]["newDiagnostics"]))
                    else:
                        # A process that has kept nothing says the same.
                        with tempfile.TemporaryDirectory() as copy:
                            for name, text in before.items():
                                (pathlib.Path(copy) / name).write_text(text)
                            again = server()
                            alone, _ = handle_call(again, step["tool"], {"root": f"{copy}/main.rue", "commit": True, **arguments})
                            close(again)
                        kept, alone = (re.sub(r"/\S*/", "", json.dumps(one["detail"]["newDiagnostics"])) for one in (said, alone))
                        assert of_script == kept == alone != "[]", (steps, of_script, kept, alone)
                # What is on disk is what the compiler takes, whole or not.
                send(process, tool_call("fresh", "check", {"root": root}))
                fresh = assert_tool_views(receive_id(process, "fresh", timeout=60))
                assert fresh["success"] is True, (steps, whole, fresh)
                if whole and not good:
                    assert {path.name: path.read_text() for path in base.glob("*.rue")} == files, (steps, result)
    close(process)


def add_field_first_tests():
    """add-field, with a value that names what is still to be added: the
    refusal is the script that adds both."""
    process = server()
    files = {
        "main.rue": 'const m = @import("m.rue");\nfn main() -> i32 {\n    let n = 1;\n    let p = m.P { a: n };\n    p.a + m.other().a\n}\n',
        "m.rue": "pub struct P { a: i32 }\npub fn other() -> P { P { a: 2 } }\n",
    }
    field = {"type": "P", "field": "b", "fieldType": "i32"}
    cases = [
        ({"default": "0", "sites": [{"in": "main", "value": "depth + 1"}]}, "depth",
         [{"op": "patch", "handle": "main.rue::main", "before": "let p = m.P { a: n };", "new": "let depth = <value>;"}]),
        ({"default": "0", "sites": [{"in": "main", "value": "depth(n)"}]}, "depth",
         [{"op": "insert", "module": "main.rue", "source": "fn depth(<parameters>) -> <type> { <body> }"}]),
        ({"default": "DEPTH"}, "DEPTH", [{"op": "insert", "module": "m.rue", "source": "const DEPTH: <type> = <value>;"}]),
    ]
    fill = {"<parameters>": "n: i32", "<type>": "i32", "<body>": "n", "<value>": "3"}
    for arguments, name, ops in cases:
        arguments = {**field, **arguments}
        if name == "DEPTH":
            arguments["sites"] = [{"in": "main", "value": "0"}]
        result, _ = run_on_tree(process, "add-field", files, arguments)
        detail = refused_as(result, "needs-decision")
        assert f"`{name}`" in result["message"] and "`script`" in result["message"], result
        script = detail["script"]
        for op in script["steps"][0]["ops"]:
            for key in ("handle", "module"):
                if key in op:
                    op[key] = op[key].split("/")[-1]
        assert script["steps"][0] == {"tool": "edit", "ops": ops, "allowUnreached": True}, script
        assert script["commit"] is True and script["steps"][1] == {"tool": "add-field", **arguments}, script
        # Filled in, it is a script that runs.
        text = json.dumps(script)
        for hole, value in fill.items():
            text = text.replace(hole, value)
        with tempfile.TemporaryDirectory() as directory:
            for file, source in files.items():
                (pathlib.Path(directory) / file).write_text(source)
            call = json.loads(text)
            for op in call["steps"][0]["ops"]:
                for key in ("handle", "module"):
                    if key in op:
                        op[key] = f"{directory}/{op[key]}" if key == "module" else op[key]
            result, _ = handle_call(process, "script", {**call, "root": f"{directory}/main.rue"})
            assert result["committed"] is True, result
            assert name in (pathlib.Path(directory) / ("m.rue" if name == "DEPTH" else "main.rue")).read_text()
    # What every literal can reach is what its directory can (spec 10.3:2):
    # the default's declaration is pub only for a literal in another one.
    program = {
        "model.rue": "pub struct P { a: i32 }\npub fn mk() -> P { P { a: 2 } }\n",
        "main.rue": 'const model = @import("DIR");\nfn main() -> i32 { let p = model.P { a: 1 }; p.a + model.mk().a }\n',
        "other.rue": "pub fn q() -> i32 { 1 }\n",
    }
    for home, public in [("model.rue", ""), ("sub/model.rue", "pub ")]:
        placed = {home: program["model.rue"], "main.rue": program["main.rue"].replace("DIR", home).replace("p.a +", "p.a + o.q() +") + 'const o = @import("other.rue");\n', "other.rue": program["other.rue"]}
        up = "../" if public else ""
        for default, source in [
            ("wanted", f"{public}const wanted: <type> = <value>;"),
            ("wanted()", f"{public}fn wanted(<parameters>) -> <type> {{ <body> }}"),
            ("LIMITS.x", f"{public}const LIMITS: <type> = <value>;"),
            ("other.q()", f'{public}const other = @import("{up}other.rue");'),
        ]:
            with tempfile.TemporaryDirectory() as directory:
                base = pathlib.Path(directory)
                for file, text in placed.items():
                    (base / file).parent.mkdir(exist_ok=True)
                    (base / file).write_text(text)
                result, _ = handle_call(process, "add-field", {"root": f"{directory}/main.rue", **field, "default": default, "commit": True})
                script = refused_as(result, "needs-decision")["script"]
                assert [op["source"] for op in script["steps"][0]["ops"]] == [source], (default, script)
                if default == "LIMITS.x":
                    continue
                filled = json.dumps(script).replace("<parameters>", "").replace("<type>", "i32").replace("<body>", "7").replace("<value>", "7")
                result, _ = handle_call(process, "script", json.loads(filled))
                assert result["ok"] is True and result["committed"] is True, (home, default, result)
    # One that cannot be reached is a decision for those sites only.
    apart = {"sub/model.rue": program["model.rue"] + "const NEAR: i32 = 1;\n", "main.rue": program["main.rue"].replace("DIR", "sub/model.rue")}
    result, _ = run_on_tree(process, "add-field", apart, {**field, "default": "NEAR"})
    detail = refused_as(result, "needs-decision")
    assert detail["count"] == 1 and "`NEAR` is private to the directory of" in detail["sites"][0]["reason"], result
    _, after = run_on_tree(process, "add-field", apart, {**field, "default": "NEAR", "sites": [{"in": "main.rue", "value": "9"}]})
    assert "b: NEAR" in after["sub/model.rue"] and "b: 9" in after["main.rue"], after
    # Of a module that the program does not have, nothing is known.
    apart = {"model.rue": program["model.rue"], "main.rue": program["main.rue"].replace("DIR", "model.rue")}
    result, _ = run_on_tree(process, "add-field", apart, {**field, "default": "nowhere.q()"})
    assert "script" not in refused_as(result, "needs-decision"), result
    # The same rule for the default of a new parameter.
    apart = {
        "model.rue": "const START: i32 = 1;\npub fn f() -> i32 { START }\npub fn g() -> i32 { f() }\n",
        "main.rue": 'const model = @import("model.rue");\nfn main() -> i32 { model.f() + model.g() }\n',
    }
    change = {"changes": [{"name": "f", "params": [{"name": "n", "type": "i32", "default": "START"}]}]}
    result, _ = run_on_tree(process, "change-signature", apart, {**change, "diff": True}, commit=False)
    assert "model.f(model.START)" in result["diff"], result
    apart = {"sub/model.rue": apart["model.rue"], "main.rue": apart["main.rue"].replace("model.rue", "sub/model.rue")}
    result, _ = run_on_tree(process, "change-signature", apart, change)
    assert "private to the directory of" in json.dumps(refused_as(result, "needs-decision")), result
    # A name that is there and not in reach is not one to add.
    result, _ = run_on_tree(process, "add-field", {**files, "m.rue": files["m.rue"] + "const depth: i32 = 1;\nfn u() -> i32 { depth }\n"}, {**field, "default": "0", "sites": [{"in": "main", "value": "depth"}]})
    assert "script" not in refused_as(result, "needs-decision"), result
    close(process)


def visibility_tests():
    """set-visibility: pub and private, which is per directory."""
    process = server()

    def change(name, pub, files=VISIBLE, **extra):
        return run_on_tree(process, "set-visibility", files, {"name": name, "pub": pub, **extra})

    # Private is refused where another directory uses it: by a path through the
    # facade, an inline import, a local that is a module, an alias.
    detail = refused_as(change(["geo/shape.rue::area", "LIMIT", "Point", "deep", "inner"], False), "still-used-outside")
    assert detail == {"count": 5, "sites": [
        "main.rue:2 Alias: Point", "main.rue:8 main: inner", "main.rue:9 main: geo/shape.rue::area", "main.rue:9 main: LIMIT", "main.rue:9 main: deep",
    ]}, detail
    # Or on the way to something else.
    through = {**VISIBLE, "main.rue": VISIBLE["main.rue"].replace("let inner = geo.inner;", "").replace("inner.deep()", "geo.inner.deep()")}
    assert refused_as(change("inner", False, through), "still-used-outside")["sites"] == ["main.rue:9 main: inner"]
    # In the same directory it can stay in use.
    result, after = change("only_here", False)
    assert after["geo/shape.rue"] == VISIBLE["geo/shape.rue"].replace("pub   fn only_here", "fn only_here"), after
    assert result["changed"] == ["only_here"] and "same directory" in result["behaviour"][1] and result["pub"] is False, result
    assert result["behaviourChanged"] is False and "other programs importing geo/shape.rue" in result["behaviour"][2], result
    # A use that the compiler cannot check.
    detail = refused_as(change("hidden", False), "unverified-sites")
    assert detail == {"count": 1, "sites": ["main.rue:12 idle: hidden"]}, detail
    result, after = change("hidden", False, unverified="skip")
    assert "\nfn hidden" in after["geo/shape.rue"] and result["unverified"]["count"] == 1, result

    # A glob, a list, a directive's and a comment's place; what is so already.
    result, after = change(["geo/*.rue::h*", "make", "LIMIT"], True)
    assert result["changed"] == ["helper"] and result["already"] == ["LIMIT", "make", "hidden"], result
    assert "\npub fn helper" in after["geo/shape.rue"], after
    copied = {"main.rue": "// A pair.\n@copy\nstruct P { x: i32 }\nfn main() -> i32 { P { x: 0 }.x }\n"}
    result, after = change("P", True, copied)
    assert after["main.rue"] == copied["main.rue"].replace("struct", "pub struct"), after
    assert change("P", False, after)[1] == copied
    # main and the imports are not a glob's, but can be named.
    result, after = change("main.rue::*", True)
    assert result["changed"] == ["Alias", "idle"], result
    assert change("other", True)[1]["main.rue"] == VISIBLE["main.rue"].replace("const other", "pub const other")
    result, after = change("make", True)
    assert after == VISIBLE and result["note"] == "nothing to change: every one is pub already" and "committed" not in result, result
    assert "private already" in change("helper", False)[0]["note"]

    # A local of the same name, and a module's own, are other things.
    assert change("geo/shape.rue::area", False, {**VISIBLE, "main.rue": VISIBLE["main.rue"].replace("g.area(2)", "other.own2()"),
                                  "other.rue": VISIBLE["other.rue"] + "pub fn own2() -> i32 { let g = 1; area + g }\n"})[0]["changed"] == ["geo/shape.rue::area"]

    # What has no visibility of its own.
    for name in ["Point.x", "E.A"]:
        refused_as(change(name, True), "not-a-module-item")
    refused_as(change("S.go", True, {"main.rue": "struct S { x: i32, fn go(self) -> i32 { self.x } }\nfn go() -> i32 { 1 }\nfn main() -> i32 { S { x: go() }.go() }\n"}), "not-a-module-item")
    refused_as(change("Sized", False, {"main.rue": "interface Sized { fn size(borrow self) -> i32; }\nfn main() -> i32 { 0 }\n"}), "not-supported")
    refused_as(change("nope", False), "not-found")
    refused_as(change("geo/*.rue::q*", False), "not-found")
    refused_as(change("geo/*.rue", False), "bad-arguments")
    refused_as(change(["main.rue::std.strbuf"], False, {"main.rue": 'const std = @import("std");\nfn main() -> i32 { 0 }\n'}), "not-found")
    strbuf = {"main.rue": 'const std = @import("std");\nconst StrBuf = std.strbuf.StrBuf;\nfn main() -> i32 { let s = StrBuf.new(); 0 }\n'}
    refused_as(change("strbuf.rue::StrBuf", False, strbuf), "standard-library")
    refused_as(change([], True), "bad-arguments")
    for index, arguments in enumerate([{"name": "f"}, {"name": "f", "pub": "yes"}, {"name": "f", "pub": False, "unverified": "include"}, {"name": "f", "pub": True, "force": True}]):
        # A fresh id each time: the server answers before it releases an id.
        send(process, tool_call("visible-{}".format(index), "set-visibility", {"root": "x", **arguments}))
        assert_rpc_error(receive_id(process, "visible-{}".format(index)), -32602)
    close(process)


MOVED = {
    "main.rue": """const std = @import("std");
const util = @import("util.rue");
const StrBuf = std.strbuf.StrBuf;

/// How far a route goes.
const REACH: i32 = 4;

struct Route { cost: i32, hops: i32 }  // a route

drop fn Route(self) { @dbg(self.cost); }

fn helper(n: i32) -> i32 { n + REACH }

// What it costs.
fn route_cost(borrow r: Route) -> i32 {
    util.twice(helper(r.cost)) + REACH
}

fn label() -> StrBuf { StrBuf.new() }

fn main() -> i32 {
    let r = Route { cost: 3, hops: 1 };
    let s = label();
    route_cost(borrow r)
}

test "cost" {
    let r = Route { cost: 1, hops: REACH };
    @assert_eq(route_cost(borrow r), 14);
}
""",
    "util.rue": """const start = @import("main.rue");

pub fn twice(n: i32) -> i32 { n * 2 }

fn idle(comptime T: type, borrow r: start.Route) -> i32 { start.route_cost(borrow r) }
""",
}


def move_tests():
    """move: declarations, what they use, what uses them, and the imports."""
    process = server()

    def move(name, to, files=MOVED, extra_files=None, **extra):
        return run_on_tree(process, "move", files, {"name": name, "to": to, **extra}, extra=extra_files)

    def small(body, other="pub fn o() -> i32 { 0 }\n", head=""):
        return {"main.rue": f'const a = @import("a.rue");\n{head}fn main() -> i32 {{ {body} }}\n', "a.rue": other}

    # To a new file: both modules import the other, and code that the compiler
    # cannot check is changed only when asked.
    detail = refused_as(move("route_cost", "routing.rue"), "unverified-sites")
    assert detail == {"count": 1, "sites": ["util.rue:5 idle"]}, detail
    result, after = move("route_cost", "routing.rue", unverified="include", verbose=True)
    assert after["routing.rue"] == """const main = @import("main.rue");
const util = @import("util.rue");

// What it costs.
fn route_cost(borrow r: main.Route) -> i32 {
    util.twice(main.helper(r.cost)) + main.REACH
}
""", after
    assert after["main.rue"] == MOVED["main.rue"].replace('"util.rue");\n', '"util.rue");\nconst routing = @import("routing.rue");\n').replace(
        """// What it costs.
fn route_cost(borrow r: Route) -> i32 {
    util.twice(helper(r.cost)) + REACH
}

""", "").replace("    route_cost(", "    routing.route_cost(").replace("eq(route_cost", "eq(routing.route_cost"), after["main.rue"]
    assert after["util.rue"] == MOVED["util.rue"].replace('"main.rue");\n', '"main.rue");\nconst routing = @import("routing.rue");\n').replace("start.route_cost", "routing.route_cost"), after
    assert result["created"] == ["routing.rue"] and result["uses"] == 3 and result["moved"] == ["function route_cost"], result
    assert result["imports"]["nowUnused"] == ["main.rue: util"] and len(result["imports"]["added"]) == 4, result
    assert "`helper`" in result["review"]["sites"][0] and "now import each other" in result["behaviour"][2], result
    assert "unverified" not in result and "madePub" not in result and "start.Route" in after["util.rue"], "a private item is its directory's"
    result, skipped = move("route_cost", "routing.rue", unverified="skip")
    assert skipped["util.rue"] == MOVED["util.rue"] and result["unverified"]["count"] == 1, result
    # What nothing calls is, when it is not generic.
    called = {**MOVED, "util.rue": MOVED["util.rue"].replace("comptime T: type, ", "")}
    result, moved = move("route_cost", "routing.rue", called)
    assert moved == {**after, "util.rue": after["util.rue"].replace("comptime T: type, ", "")} and result["uses"] == 3, (result, moved)

    # Into another directory, what is used across becomes pub, or is refused.
    detail = refused_as(move(["route_cost", "Route"], "sub/roads.rue", extra_files={"sub/x.rue": ""}, unverified="include"), "needs-pub")
    assert detail == {"private": ["REACH", "helper"], "with": ["helper"]}, detail
    result, after = move(["route_cost", "Route", "label"], "sub/roads.rue", extra_files={"sub/x.rue": ""}, unverified="include", makePub=True, verbose=True)
    assert after["sub/roads.rue"] == """const util = @import("../util.rue");
const main = @import("../main.rue");
const std = @import("std");
const StrBuf = std.strbuf.StrBuf;

pub struct Route { cost: i32, hops: i32 }  // a route

drop fn Route(self) { @dbg(self.cost); }

// What it costs.
pub fn route_cost(borrow r: Route) -> i32 {
    util.twice(main.helper(r.cost)) + main.REACH
}

pub fn label() -> StrBuf { StrBuf.new() }
""", after["sub/roads.rue"]
    assert sorted(result["madePub"]) == ["REACH", "Route", "helper", "label", "route_cost"], result
    assert "pub const REACH" in after["main.rue"] and "pub fn helper" in after["main.rue"], after
    assert result["imports"]["nowUnused"] == ["main.rue: util", "util.rue: start"], result

    # To a module of the program, with its helpers, after what is there; what
    # the target declares is bare there.
    result, after = move(["route_cost", "Route", "label"], "util.rue", unverified="include", verbose=True, **{"with": ["helper", "REACH"]})
    assert "created" not in result and result["moved"][0] == "constant REACH" and "review" not in result, result
    assert after["util.rue"] == """const start = @import("main.rue");
const std = @import("std");
const StrBuf = std.strbuf.StrBuf;

pub fn twice(n: i32) -> i32 { n * 2 }

fn idle(comptime T: type, borrow r: Route) -> i32 { route_cost(borrow r) }

/// How far a route goes.
const REACH: i32 = 4;

struct Route { cost: i32, hops: i32 }  // a route

drop fn Route(self) { @dbg(self.cost); }

fn helper(n: i32) -> i32 { n + REACH }

// What it costs.
fn route_cost(borrow r: Route) -> i32 {
    twice(helper(r.cost)) + REACH
}

fn label() -> StrBuf { StrBuf.new() }
""", after["util.rue"]
    assert "hops: util.REACH }" in after["main.rue"] and "util.Route { cost: 3" in after["main.rue"], after
    assert "now import" not in json.dumps(result["behaviour"]), "they already did"

    # And back, the bytes are those before but for the imports.
    result, back = move(["REACH", "Route", "helper", "route_cost", "label"], "main.rue", after, before="main", unverified="include")
    assert back["main.rue"] == MOVED["main.rue"], back["main.rue"]
    assert back["util.rue"] == MOVED["util.rue"].replace('"main.rue");\n', '"main.rue");\nconst std = @import("std");\nconst StrBuf = std.strbuf.StrBuf;\n'), back

    # Constructs that spell a moved name: patterns, literals, types, arrays,
    # generics, shorthand fields, aliases, inline and local imports.
    files = {
        "main.rue": """const a = @import("a.rue");
const b = @import("b.rue");
const Kind = a.Kind;
const pick = a.pick;

struct Holder { LIMIT: i32 }

fn main() -> i32 {
    let m = @import("a.rue");
    let n = a;
    let k: a.Kind = a.Kind.Two(1);
    let cells: [i32; 2] = [0, a.LIMIT];
    let p = a.P { x: cells[0] };
    let x = p.x;
    let v = match k {
        a.Kind.One => 0,
        a.Kind.Two(LIMIT) => LIMIT,
    };
    let w = match k { Kind.One => 1, Kind.Two(_) => m.pick(v) + n.pick(1) };
    v + w + pick(x) + @import("a.rue").pick(2) + b.f() + a.Box(i32) { v: 1 }.v
}
""",
        "a.rue": """const b = @import("b.rue");

pub enum Kind { One, Two(i32) }
pub const LIMIT: i32 = 2;
@copy
pub struct P {
    x: i32,
    fn twice(self) -> i32 { self.x * LIMIT }
}
pub fn pick(n: i32) -> i32 { if n > LIMIT { pick(n - 1) } else { P { x: n }.twice() } }
pub fn Box(comptime T: type) -> type { struct { v: T } }

struct S { LIMIT: i32 }
pub fn held() -> i32 { S { LIMIT }.LIMIT }
""",
        "b.rue": "pub fn f() -> i32 { @import(\"a.rue\").held() }\n",
    }
    result, after = move(["a.rue::Kind", "LIMIT", "P", "a.rue::pick", "Box"], "c.rue", files)
    assert after["c.rue"] == files["a.rue"].split("\n\n", 1)[1].split("\nstruct S")[0], after["c.rue"]
    assert after["a.rue"] == """const b = @import("b.rue");
const c = @import("c.rue");

struct S { LIMIT: i32 }
pub fn held() -> i32 { S { LIMIT: c.LIMIT }.LIMIT }
""", after["a.rue"]
    main = files["main.rue"].replace('const b = @import("b.rue");\n', 'const b = @import("b.rue");\nconst c = @import("c.rue");\n')
    main = main.replace("a.Kind", "c.Kind").replace("a.LIMIT", "c.LIMIT").replace("a.P", "c.P").replace("a.pick", "c.pick").replace("a.Box", "c.Box")
    main = main.replace("m.pick", "c.pick").replace("n.pick", "c.pick").replace('@import("a.rue").pick', '@import("c.rue").pick')
    assert after["main.rue"] == main, after["main.rue"]
    assert "now import each other" not in json.dumps(result["behaviour"]) and result["uses"] == 13, result
    # Back, over the imports that stay; the shorthand stays spelled out.
    result, back = move(["c.rue::Kind", "LIMIT", "P", "c.rue::pick", "Box"], "a.rue", after, before="S")
    assert back["a.rue"].replace('const c = @import("c.rue");\n', "").replace("LIMIT: LIMIT", "LIMIT") == files["a.rue"], back["a.rue"]
    assert back["c.rue"] == "" and back["main.rue"].replace('const c = @import("c.rue");\n', "").replace("a.pick(v) + a.pick(1)", "m.pick(v) + n.pick(1)") == files["main.rue"], back

    # What moved code uses: locals that are modules, inline imports and an
    # extensionless facade, from another directory.
    files = {
        "main.rue": """const geo = @import("geo");
const far = geo.far;
const span = geo.far.span;
fn f() -> i32 {
    let g = @import("geo");
    let t = far;
    g.near() + t.span() + @import("geo/far.rue").span() + span() + geo.far.span()
}
fn main() -> i32 { f() }
""",
        "geo/_geo.rue": 'pub const far = @import("far.rue");\npub fn near() -> i32 { 1 }\n',
        "geo/far.rue": "pub fn span() -> i32 { 2 }\n",
    }
    result, after = move("f", "sub/deep/n.rue", files, extra_files={"sub/deep/x.txt": ""})
    assert after["sub/deep/n.rue"] == """const geo = @import("../../geo");
const far = geo.far;
const span = geo.far.span;

pub fn f() -> i32 {
    let g = @import("../../geo");
    let t = far;
    g.near() + t.span() + @import("../../geo/far.rue").span() + span() + geo.far.span()
}
""", after["sub/deep/n.rue"]
    assert result["imports"]["nowUnused"] == ["main.rue: far"], "span is an alias through geo"
    result, after = move("f", "geo/far.rue", files)
    assert '@import("_geo.rue")' in after["geo/far.rue"] and "g.near() + span() + span() + span() + span()" in after["geo/far.rue"], after["geo/far.rue"]
    # So is an alias of what moves along.
    result, after = move(["f", "geo/far.rue::span"], "n.rue", files)
    assert "span() + geo" not in after["n.rue"] and "+ span() + span()" in after["n.rue"] and "const span" not in after["n.rue"], after["n.rue"]
    # A facade is imported by its directory.
    result, after = move("geo/far.rue::span", "geo/_geo.rue", {**files, "main.rue": 'fn main() -> i32 { let m = @import("geo/far.rue"); m.span() }\n',
                                                  "geo/far.rue": 'const geo = @import("_geo.rue");\npub fn span() -> i32 { geo.near() }\n'})
    assert after["main.rue"] == 'const geo = @import("geo");\n\nfn main() -> i32 { let m = @import("geo/far.rue"); geo.span() }\n', after
    assert after["geo/_geo.rue"].endswith("\n\npub fn span() -> i32 { near() }\n"), after

    # The target's alias of what moves is replaced, and stays pub.
    files = small("a.f() + g()", 'const start = @import("main.rue");\npub const g = start.g;\npub fn f() -> i32 { g() }\n', "fn g() -> i32 { 1 }\n")
    result, after = move("main.rue::g", "a.rue", files)
    assert after["a.rue"] == 'const start = @import("main.rue");\npub fn f() -> i32 { g() }\n\npub fn g() -> i32 { 1 }\n', after
    assert "the alias `g` there is replaced" in result["review"]["sites"][0] and result["imports"]["nowUnused"] == ["a.rue: start"], result

    # An alias the target has already is used; one it has otherwise is not.
    alias = 'const std = @import("std");\nconst StrBuf = std.strbuf.StrBuf;\n'
    use = "fn f() -> i32 { let s = StrBuf.new(); 1 }\n"
    result, after = move("f", "a.rue", small("f() + a.o()", alias + "pub fn o() -> i32 { let s = StrBuf.new(); 0 }\n", alias + use))
    assert after["a.rue"].count("StrBuf =") == 1 and result["imports"]["added"] == [], (result, after)
    result, after = move("f", "a.rue", small("f() + a.o()", "pub fn o() -> i32 { StrBuf {}.n() }\nstruct StrBuf { fn n(self) -> i32 { 0 } }\n", alias + use))
    assert "let s = main.StrBuf.new()" in after["a.rue"], after

    # A value that @assert_eq holds itself is not named by the call's first name.
    files = small("a.o()", head=alias + 'fn same(s: StrBuf) -> StrBuf { s }\ntest "t" { @assert_eq(same("a"), "a"); }\n')
    result, after = move("same", "b.rue", files)
    assert '@assert_eq(b.same("a"), "a")' in after["main.rue"] and result["uses"] == 1, (result, after)
    # An array's length takes no path.
    files = small("let c: [i32; N] = [0, 0]; c[0] + a.o()", head="const N: i32 = 2;\n")
    assert "an array's length" in refused_as(move("N", "a.rue", files), "needs-decision")["sites"][0]
    files = small("f() + N", head="const N: i32 = 2;\nfn f() -> i32 { let c = [0; N]; c[0] + a.o() }\n")
    assert "an array's length" in refused_as(move("f", "b.rue", files), "needs-decision")["sites"][0]
    assert "[0; N]" in move("f", "b.rue", files, **{"with": ["N"]})[1]["b.rue"]

    # A local, or something else of the file, in the way of an import's name.
    files = small("let b = 1; a.f() + b", "pub fn f() -> i32 { 1 }\n")
    detail = refused_as(move("f", "b.rue", files), "needs-decision")
    assert detail["count"] == 1 and "the local `b` of line 2" in detail["sites"][0], detail
    result, after = move("f", "b.rue", files, bindings={"b.rue": "bee"})
    assert "const bee" in after["main.rue"] and "bee.f() + b" in after["main.rue"], after
    files = small("a.f() + b()", "pub fn f() -> i32 { 1 }\n", "fn b() -> i32 { 1 }\n")
    assert "`b` is already a name there" in refused_as(move("f", "b.rue", files), "needs-decision")["sites"][0]
    assert 'bindings: {"b.rue": name}' in refused_as(move("f", "b.rue", files), "needs-decision")["sites"][0]
    files = small("a.f()", "pub fn f() -> i32 { 1 }\n")
    assert "is not an identifier" in refused_as(move("f", "my-b.rue", files), "needs-decision")["sites"][0]
    # A builtin's name.
    arch = small("a.f() + g()", "pub fn f() -> i32 { 1 }\n", "fn g() -> i32 { if @target_arch() == Arch.X86_64 { 1 } else { 1 } }\n")
    assert "`Arch` already means something else" in refused_as(move("f", "Arch.rue", arch), "needs-decision")["sites"][0]
    refused_as(move("f", "b.rue", files, bindings={"q.rue": "b"}), "not-in-program")
    refused_as(move("f", "b.rue", files, bindings={"b.rue": "let"}), "bad-arguments")
    # A parameter hides the module's name only where it is in scope.
    files = small("a.f() + g(1) + h(2)", "pub fn f() -> i32 { 1 }\n", "fn g(b: i32) -> i32 { b }\nfn h(n: i32) -> i32 { { let b = n; } a.f() }\n")
    assert "b = n; } b.f()" in move("f", "b.rue", files)[1]["main.rue"]
    for scope in ["for b in [1, 2] { a.f(); } 0", "match E.A(1) { E.A(b) => a.f() }", "{ let b = 1; let c = a.f(); c }"]:
        refused_as(move("f", "b.rue", small(scope, "pub fn f() -> i32 { 1 }\n", "enum E { A(i32) }\n")), "needs-decision")
    later = small("let c = a.f(); let b = 1; b + c", "pub fn f() -> i32 { 1 }\n")
    assert "let c = b.f(); let b = 1;" in move("f", "b.rue", later)[1]["main.rue"]
    refused_as(move("f", "b.rue", small("g(1)", "pub fn f() -> i32 { 1 }\n", "fn g(b: i32) -> i32 { a.f() }\n")), "needs-decision")
    # In what moves, too: the old module's name, a bare one, an import's.
    files = small("f(1)", head="fn g() -> i32 { 1 }\nfn f(main: i32) -> i32 { g() + main }\n")
    assert "the local `main`" in refused_as(move("f", "b.rue", files), "needs-decision")["sites"][0]
    files = small("f(1)", head="fn f(o: i32) -> i32 { a.o() + o }\n")
    assert "the local `o`" in refused_as(move("f", "a.rue", files), "needs-decision")["sites"][0]
    files = small("f(1) + a.o()", 'const u = @import("main.rue");\npub fn o() -> i32 { 0 }\n', "fn g() -> i32 { 1 }\nfn f(u: i32) -> i32 { g() + u }\n")
    assert "the local `u`" in refused_as(move("f", "a.rue", files), "needs-decision")["sites"][0]
    files = {**small("f(1) + a.o()", 'const u = @import("c.rue");\npub fn o() -> i32 { u.c() }\n', 'const c = @import("c.rue");\nfn f(u: i32) -> i32 { c.c() + u }\n'), "c.rue": "pub fn c() -> i32 { 1 }\n"}
    assert "a local `u` would hide" in refused_as(move("f", "a.rue", files), "needs-decision")["sites"][0]
    files["main.rue"] = files["main.rue"].replace("u: i32", "n: i32").replace("+ u", "+ n")
    assert "fn f(n: i32) -> i32 { u.c() + n }" in move("f", "a.rue", files)[1]["a.rue"]
    files["a.rue"] = 'const c: i32 = 3;\npub fn o() -> i32 { c }\n'
    assert "it uses the import `c`" in refused_as(move("f", "a.rue", files), "needs-decision")["sites"][0]
    # A name that is the language's own in what moves.
    files = small("f() + a.o()", "enum Arch { X86_64 }\npub fn o() -> i32 { match Arch.X86_64 { Arch.X86_64 => 0 } }\n", "fn f() -> i32 { if @target_arch() == Arch.X86_64 { 1 } else { 1 } }\n")
    assert "`Arch` is something else in a.rue" in refused_as(move("f", "a.rue", files), "needs-decision")["sites"][0]
    # Or in the target.
    files = small("f() + a.o()", "pub fn o() -> i32 { if @target_arch() == Arch.X86_64 { 1 } else { 1 } }\n", "enum Arch { X }\nfn f() -> i32 { let x = Arch.X; 1 }\n")
    assert "already means something else in a.rue:1 o" in refused_as(move("Arch", "a.rue", files), "name-taken")["sites"][0]
    # A comment inside a path.
    files = small("a // why\n  .f()", "pub fn f() -> i32 { 1 }\n")
    assert "a comment is inside the path" in refused_as(move("f", "b.rue", files), "needs-decision")["sites"][0]

    # Names the target has.
    files = small("f() + a.o()", head="fn f() -> i32 { 1 }\nfn o() -> i32 { 1 }\n")
    detail = refused_as(move("main.rue::o", "a.rue", files), "name-taken")
    assert detail["sites"] == ["`o` is a function there"], detail
    files["b.rue"] = 'pub fn f() -> i32 { 2 }\n'
    files["main.rue"] = files["main.rue"].replace("f() +", 'f() + @import("b.rue").f() +')
    assert "two declarations" in refused_as(move(["main.rue::f", "b.rue::f"], "a.rue", files), "name-taken")["sites"][0]

    # What cannot move, and where nothing can go.
    files = small("a.o()", head='struct P { x: i32 }\n')
    for name in ["main", "a"]:
        refused_as(move(name, "b.rue", files), "not-movable")
    refused_as(move("P.x", "b.rue", files), "not-a-module-item")
    refused_as(move("P", "there.rue", files, extra_files={"there.rue": "fn x() {}\n"}), "file-exists")
    refused_as(move("P", "no/b.rue", files), "no-such-directory")
    refused_as(move("P", "../b.rue", files), "outside-project")
    for to in ["b", "b.txt", "", ".rue"]:
        refused_as(move("P", to, files), "bad-arguments")
    refused_as(move("P", "b.rue", files, bindings={"b.rue": 1}), "bad-arguments")
    refused_as(move("P", "b.rue", files, **{"with": []}), "bad-arguments")
    refused_as(move("P", "b.rue", files, after="main"), "no-such-item")
    refused_as(move("P", "a.rue", files, after="P"), "no-such-item")
    refused_as(move("P", "a.rue", files, after="o", before="o"), "bad-arguments")
    assert move(["P", "o"], "a.rue", files, before="o")[1]["a.rue"] == "struct P { x: i32 }\n\npub fn o() -> i32 { 0 }\n"
    result, after = move(["o", "a.rue::o"], "a.rue", files)
    assert after == files and result["already"] == ["o"] and "nothing to move" in result["note"], result

    # Where they go: after or before another, before the tests at the end,
    # tight between one-line constants, and with the file's line breaks.
    there = "pub const A: i32 = 1;\npub const B: i32 = 2;\n\npub fn o() -> i32 { A + B }\n\ntest \"t\" { @assert(true); }\n"
    files = small("a.o() + C + f()", there, "const C: i32 = 3;  // three\nfn f() -> i32 { 4 }\n")
    assert move("f", "a.rue", files)[1]["a.rue"] == there.replace("\n\ntest", "\n\nfn f() -> i32 { 4 }\n\ntest")
    assert move("C", "a.rue", files, after="A")[1]["a.rue"] == there.replace("= 1;\n", "= 1;\nconst C: i32 = 3;  // three\n")
    assert move("C", "a.rue", files, before="A")[1]["a.rue"] == "const C: i32 = 3;  // three\n" + there
    assert move("f", "a.rue", files, after="A")[1]["a.rue"] == there.replace("= 1;\n", "= 1;\n\nfn f() -> i32 { 4 }\n\n")
    assert move("f", "a.rue", files, before="o")[1]["a.rue"] == there.replace("pub fn o", "fn f() -> i32 { 4 }\n\npub fn o")
    # A comment above the first of a group does not set the next apart.
    group = {"main.rue": files["main.rue"], "a.rue": "// Two.\npub fn o() -> i32 { 1 }\npub fn p() -> i32 { o() }\n"}
    assert move("f", "a.rue", group, after="o")[1]["a.rue"] == group["a.rue"].replace("pub fn p", "fn f() -> i32 { 4 }\npub fn p")
    assert move("f", "a.rue", group, before="o")[1]["a.rue"] == "fn f() -> i32 { 4 }\n\n" + group["a.rue"]
    dos = {"main.rue": files["main.rue"], "a.rue": there.replace("\n", "\r\n")}
    result, after = move(["C", "f"], "a.rue", dos)
    assert after["a.rue"] == there.replace("\n\ntest", "\n\nconst C: i32 = 3;  // three\nfn f() -> i32 { 4 }\n\ntest").replace("\n", "\r\n"), repr(after["a.rue"])
    result, after = move(["A", "B", "o"], "n.rue", dos)
    assert after["n.rue"] == there.split("\ntest")[0].replace("\n", "\r\n") and after["a.rue"] == 'test "t" { @assert(true); }\r\n', after
    # A target with no items, or only a comment.
    for start, expected in [("", "fn f() -> i32 { 4 }\n"), ("// Costs.\n", "// Costs.\n\nfn f() -> i32 { 4 }\n"), ("// Costs.", "// Costs.\n\nfn f() -> i32 { 4 }\n")]:
        empty = {"main.rue": 'const a = @import("a.rue");\nconst C: i32 = 3;\nfn f() -> i32 { 4 }\nfn main() -> i32 { C + f() }\n', "a.rue": start}
        assert move("f", "a.rue", empty)[1]["a.rue"] == expected
    empty["main.rue"] = empty["main.rue"].replace("{ 4 }", "{ C }")
    assert move("f", "a.rue", empty)[1]["a.rue"] == '// Costs.\n\nconst main = @import("main.rue");\n\nfn f() -> i32 { main.C }\n'
    # Only imports: the new one and the moved after them, in one place.
    empty["a.rue"] = 'const z = @import("main.rue");'
    assert move("f", "a.rue", empty)[1]["a.rue"] == 'const z = @import("main.rue");\n\nfn f() -> i32 { z.C }'

    # Modules that import each other already are not news.
    files = small("a.o() + f() + g()", 'const main = @import("main.rue");\npub fn o() -> i32 { main.g() }\n', "fn f() -> i32 { g() }\nfn g() -> i32 { 2 }\n")
    assert "import each other" not in json.dumps(move("f", "a.rue", files)[0]["behaviour"])
    files = small("a.o() + a.q()", 'const b = @import("b.rue");\npub fn o() -> i32 { 1 }\npub fn q() -> i32 { b.r() }\n', "pub fn k() -> i32 { 2 }\n")
    files["b.rue"] = 'const main = @import("main.rue");\npub fn r() -> i32 { main.k() }\n'
    result, _ = move("o", "b.rue", files)
    assert len(result["imports"]["added"]) == 1 and "import each other" not in json.dumps(result["behaviour"]), result

    # An import that only what moves used is used by what uses that now.
    files = small("f()", head="fn f() -> i32 { a.o() }\n")
    assert move("f", "a.rue", files)[0]["imports"] == {"added": [], "nowUnused": []}

    # A new file nothing uses is imported to stay in the program.
    files = small("a.o()", "pub fn o() -> i32 { 0 }\nfn idle() -> i32 { 1 }\n")
    result, after = move("idle", "b.rue", files)
    assert result["review"]["count"] == 1 and result["checked"] == "full", result
    files["a.rue"] = files["a.rue"].replace("idle()", "idle(comptime T: type)")
    result, after = move("idle", "b.rue", files)
    assert after["a.rue"] == 'const b = @import("b.rue");\n\npub fn o() -> i32 { 0 }\n' and "only to keep b.rue" in result["review"]["sites"][0], (result, after)
    assert "neither the old body nor the new one of `idle`" in result["review"]["sites"][1], result

    # A file that appears after the dry run is not overwritten.
    with tempfile.TemporaryDirectory() as directory:
        base = pathlib.Path(directory)
        for name, text in small("a.o() + f()", head="fn f() -> i32 { 1 }\n").items():
            (base / name).write_text(text)
        arguments = {"root": str(base / "main.rue"), "name": "f", "to": str(base / "b.rue"), "diff": True}
        result, _ = handle_call(process, "move", arguments)
        assert "--- /dev/null\n+++ " in result["diff"] and not (base / "b.rue").exists(), result
        (base / "b.rue").write_text("mine")
        refused_as(handle_call(process, "move", dict(arguments, commit=True))[0], "file-exists")
        assert (base / "b.rue").read_text() == "mine"
        (base / "b.rue").unlink()
        result, _ = handle_call(process, "move", dict(arguments, commit=True))
        assert result["reusedCheck"] is True and result["committed"] is True, result
        umask = os.umask(0)
        os.umask(umask)
        assert stat.S_IMODE((base / "b.rue").stat().st_mode) == 0o666 & ~umask, oct((base / "b.rue").stat().st_mode)
        # The program has the new file now.
        result, _ = handle_call(process, "rename", {"root": arguments["root"], "name": "f", "newName": "g", "commit": True})
        assert result["files"] == 2 and "fn g()" in (base / "b.rue").read_text(), result
    for index, arguments in enumerate([{"name": "f"}, {"name": "f", "to": "b.rue", "makePub": "yes"}, {"name": "f", "to": "b.rue", "with": [3]}, {"name": "f", "to": "b.rue", "create": True}]):
        send(process, tool_call(f"moved-{index}", "move", {"root": "x", **arguments}))
        assert_rpc_error(receive_id(process, f"moved-{index}"), -32602)
    close(process)

    # A standard library of the project's own would be every `@import("std")`.
    process = server()
    files = small("f()", head="fn f() -> i32 { 1 }\n")
    for to, refused in [("std/_std.rue", True), ("STD/_Std.rue", True), ("std/x.rue", False), ("sub/_std.rue", False)]:
        result, after = move("f", to, files, {to.split("/")[0] + "/kept.rue": ""})
        if refused:
            assert "standard library" in result["message"] and refused_as(result, "outside-project") is None, result
        else:
            assert to in after, result
    # `P { a, b }` spells the field out where the constant is now a path.
    files = {"main.rue": """struct P { a: i32, b: i32 }
const a: i32 = 4;
fn mk() -> P { let b = 1; P { a, b } }
fn mk2() -> P { P { b: 2, a } }
fn main() -> i32 { mk().a + mk2().b }
"""}
    _, after = move(["mk", "mk2"], "b.rue", files)
    assert "main.P { a: main.a, b }" in after["b.rue"] and "main.P { b: 2, a: main.a }" in after["b.rue"], after
    _, after = move(["mk", "mk2", "a"], "b.rue", files)
    assert "main.P { a, b }" in after["b.rue"] and "main.P { b: 2, a }" in after["b.rue"], after
    # The result fits with its diff, however long the rest of it is.
    many = "".join(f"pub fn name_{n}(value: i32) -> i32 {{ value + {n} }}\n" for n in range(400))
    files = small("a.name_1(2)", other=many)
    for tool, arguments in [("move", {"name": "a.rue::name_*", "to": "b.rue", "unverified": "include"}), ("set-visibility", {"name": "a.rue::name_*", "pub": False})]:
        for commit in (False, True):
            result, _ = run_on_tree(process, tool, files, {**arguments, "diff": True}, commit=commit)
            size = len(json.dumps(result, separators=(",", ":")))
            assert 20_000 < size <= 24_000, (tool, size)
            cut = result["diffTruncated"]
            # The directory was taken out of the text above, after the cut.
            assert len(result["diff"]) <= cut["shownBytes"] and cut["totalBytes"] > 30_000 and result["diff"].endswith("\n"), cut
    close(process)

    # In a script: a file one step creates is the next one's, and the commit's.
    with tempfile.TemporaryDirectory(prefix="rue-cli-") as directory:
        base = pathlib.Path(directory)
        files = small("a.o() + f() + g()", head="fn f() -> i32 { 1 }\nfn g() -> i32 { 2 }\n")
        for name, text in files.items():
            (base / name).write_text(text)
        (base / "empty").mkdir()
        (base / "there.rue").write_text("mine")
        steps = [{"tool": "move", "name": "f", "to": "empty/b.rue"}, {"tool": "move", "name": "g", "to": str(base / "empty/b.rue")},
                 {"tool": "rename", "name": "f", "newName": "first"}, {"tool": "set-visibility", "name": "g", "pub": True}]
        (base / "steps.jsonl").write_text("".join(json.dumps(step) + "\n" for step in steps))
        status, output, error = cli(["script", "steps.jsonl", "--root", "main.rue"], cwd=directory)
        assert status == 0 and not (base / "empty/b.rue").exists(), (output, error)
        status, output, error = cli(["script", "steps.jsonl", "--root", "main.rue", "--commit"], cwd=directory)
        assert status == 0 and output["files"] == {"count": 2, "names": ["empty/b.rue", "main.rue"]}, (output, error)
        assert (base / "empty/b.rue").read_text() == "pub fn first() -> i32 { 1 }\n\npub fn g() -> i32 { 2 }\n", (base / "empty/b.rue").read_text()
        assert "b.first() + b.g()" in (base / "main.rue").read_text()
        # What is in the real tree but not in the copy is not overwritten.
        for to, reason in [("there.rue", "file-exists"), ("no/b.rue", "no-such-directory"), ("../b.rue", "outside-project")]:
            status, output, error = cli(["script", "-", "--root", "main.rue", "--commit"], cwd=directory, stdin=json.dumps({"tool": "move", "name": "first", "to": to}))
            assert status == 1 and output["steps"][0]["refusal"]["refused"] == reason, (to, output)
        assert (base / "there.rue").read_text() == "mine"

CODEMOD_MAIN = """const lib = @import("lib.rue");

struct Point {
    x: i32,
    y: i32,
}

fn main() -> i32 {
    let p = Point { x: 1, y: 2 };
    lib.one() + lib.two() + p.x + lib.unused_helper_count()
}
"""
CODEMOD_LIB = """pub fn one() -> i32 { 1 }
pub fn two() -> i32 { one() + 1 }
pub fn unused_helper_count() -> i32 { 0 }
pub fn dead_a() -> i32 { 7 }
pub fn dead_b() -> i32 { 8 }
"""

# A codemod by hand: every use of lib.one, and its declaration, renamed by
# splices computed in Rue, in one checked edit; optional failure after it.
CODEMOD_RENAME = """const std = @import("std");
const codemod = @import("codemod");
const StrBuf = std.strbuf.StrBuf;
const OptStr = std.option.Option(StrBuf);

fn main() -> i32 {
    let mut tool = codemod.Tool.open();
    let sites = tool.references(borrow "lib.rue::one");
    let mut edits = codemod.Edits.new();
    let mut i: u64 = 0;
    while i < sites.len() {
        edits.replace(borrow sites.get_ref(i), borrow "uno");
        i += 1;
    }
    codemod.report(borrow "sites", sites.len());
    println("plain output");
    tool.apply(edits).expect();
    match std.env.arg(1) {
        OptStr.Some(value) => if codemod.same(borrow value, borrow "fail") { return 3; },
        OptStr.None => {},
    }
    0
}
"""

# Calls whose answers the codemod checks itself: a refused edit is an
# outcome, not the end; find gives whole holes; outline counts uses.
CODEMOD_QUERIES = """const std = @import("std");
const codemod = @import("codemod");

fn main() -> i32 {
    let mut tool = codemod.Tool.open();
    let broken = tool.patch(borrow "lib.rue::two", borrow "one() + 1", borrow "missing() + 1");
    if broken.ok || !codemod.same(borrow broken.refused, borrow "new-diagnostics") {
        codemod.fail(borrow broken.json);
    }
    let found = tool.find(borrow "$left + lib.unused_helper_count()");
    if found.len() != 1 {
        codemod.fail(borrow "find");
    }
    let left = found.get_ref(0).hole(borrow "left");
    if !codemod.same(borrow left, borrow "lib.one() + lib.two() + p.x") {
        codemod.fail(borrow left);
    }
    let decls = tool.outline(borrow "dead_*", borrow "fn");
    if decls.len() != 2 || decls.get_ref(0).uses != 0 {
        codemod.fail(borrow "outline");
    }
    let source = tool.show(borrow "lib.rue::two");
    if !codemod.contains(borrow source, borrow "one() + 1") {
        codemod.fail(borrow source);
    }
    0
}
"""

# Writes a program file itself, not through a tool.
CODEMOD_DIRECT = """const std = @import("std");
const codemod = @import("codemod");
const StrBuf = std.strbuf.StrBuf;
const FileRes = std.result.Result(std.fs.File, std.fs.FileError);
const WriteRes = std.result.Result((), std.fs.FileError);
const OptStr = std.option.Option(StrBuf);

fn main() -> i32 {
    let mut tool = codemod.Tool.open();
    let mut text = StrBuf.from_str(borrow "pub fn one() -> i32 { 1 }\\npub fn two() -> i32 { one() + 1 }\\npub fn unused_helper_count() -> i32 { 0 }\\n");
    match std.env.arg(1) {
        OptStr.Some(value) => text.append_str(borrow value),
        OptStr.None => {},
    }
    let path = StrBuf.from_str(borrow "direct/app/lib.rue");
    let mut file = match std.fs.File.create(borrow path) {
        FileRes.Ok(f) => f,
        FileRes.Err(e) => codemod.fail(borrow "open"),
    };
    let bytes = text.to_bytes();
    match file.write_all(borrow bytes) {
        WriteRes.Ok(u) => {},
        WriteRes.Err(e) => codemod.fail(borrow "write"),
    }
    let _ = file.close();
    0
}
"""


# Creates a module itself, then imports it through a tool, after output
# that does not end its line.
CODEMOD_NEW_FILE = """const std = @import("std");
const codemod = @import("codemod");
const StrBuf = std.strbuf.StrBuf;
const FileRes = std.result.Result(std.fs.File, std.fs.FileError);
const WriteRes = std.result.Result((), std.fs.FileError);

fn main() -> i32 {
    let mut tool = codemod.Tool.open();
    let path = StrBuf.from_str(borrow "newfile/app/extra.rue");
    let mut file = match std.fs.File.create(borrow path) {
        FileRes.Ok(f) => f,
        FileRes.Err(e) => codemod.fail(borrow "open"),
    };
    let text = StrBuf.from_str(borrow "pub fn extra() -> i32 { 5 }\\n");
    let bytes = text.to_bytes();
    match file.write_all(borrow bytes) {
        WriteRes.Ok(u) => {},
        WriteRes.Err(e) => codemod.fail(borrow "write"),
    }
    let _ = file.close();
    print("working... ");
    tool.insert_after(borrow "main", borrow "const extra = @import(\\"extra.rue\\");").expect();
    tool.patch(borrow "main", borrow "lib.one() +", borrow "extra.extra() + lib.one() +").expect();
    0
}
"""


def splice_tests():
    """edit's splice op: bytes a program computed, guarded by their old text."""
    process = server()
    program = {"main.rue": CODEMOD_MAIN, "lib.rue": CODEMOD_LIB}
    start = CODEMOD_MAIN.index("lib.one()") + len("lib.")
    op = {"op": "splice", "path": "lib.rue", "start": 0, "end": 0, "old": "", "new": ""}
    with tempfile.TemporaryDirectory() as directory:
        base = write_program(directory, "s", program)
        root = str(base / "main.rue")
        main_path = str(base / "main.rue")
        lib_start = CODEMOD_LIB.index("fn one") + 3
        ops = [dict(op, path=main_path, start=start, end=start + 3, old="one", new="uno"),
               dict(op, path=str(base / "lib.rue"), start=lib_start, end=lib_start + 3, old="one", new="uno"),
               dict(op, path=str(base / "lib.rue"), start=CODEMOD_LIB.index("one() + 1"), end=CODEMOD_LIB.index("one() + 1") + 3, old="one", new="uno")]
        result, _ = handle_call(process, "edit", {"root": root, "ops": ops})
        assert "refused" not in result and result["behaviour"] == "may-change", result
        assert (base / "main.rue").read_text() == CODEMOD_MAIN, "a dry run wrote"
        result, _ = handle_call(process, "edit", {"root": root, "ops": ops, "commit": True})
        assert "refused" not in result, result
        assert "lib.uno()" in (base / "main.rue").read_text() and "fn uno" in (base / "lib.rue").read_text()
        # The offsets are stale now: refused, nothing written.
        before = (base / "main.rue").read_text()
        result, _ = handle_call(process, "edit", {"root": root, "ops": ops[:1], "commit": True})
        assert result.get("refused") == "stale-splice", result
        assert (base / "main.rue").read_text() == before
        # Only an edit that compiles lands.
        bad = dict(op, path=main_path, start=before.index("lib.uno") + 4, end=before.index("lib.uno") + 7, old="uno", new="nope")
        result, _ = handle_call(process, "edit", {"root": root, "ops": [bad], "commit": True})
        assert "refused" in result and (base / "main.rue").read_text() == before, result
        # A file outside the program, a backwards range, an overlap.
        (base / "notes.rue").write_text("x")
        result, _ = handle_call(process, "edit", {"root": root, "ops": [dict(op, path=str(base / "notes.rue"))]})
        assert result.get("refused") == "no-such-path", result
        result, _ = handle_call(process, "edit", {"root": root, "ops": [dict(op, path=main_path, start=5, end=4)]})
        assert result.get("refused") == "bad-arguments", result
        at = before.index("lib.uno") + 4
        twice = [dict(op, path=main_path, start=at, end=at + 3, old="uno", new="one"),
                 dict(op, path=main_path, start=at + 1, end=at + 2, old="n", new="m")]
        result, _ = handle_call(process, "edit", {"root": root, "ops": twice})
        assert result.get("refused") == "overlap", result
    close(process)


def wide_edit_tests():
    """An edit of many files is checked by a compiler that starts over, and what
    comes after it, in the server and in a script, sees the program as it is."""
    process = server()
    names = ["m{}".format(index) for index in range(30)]
    files = {"main.rue": 'const a = @import("a.rue");\n' + "".join('const {0} = @import("{0}.rue");\n'.format(name) for name in names)
             + "fn main() -> i32 { a.f()" + "".join(" + {}.g()".format(name) for name in names) + " }\n",
             "a.rue": "pub fn f() -> i32 { 1 }\n",
             **{name + ".rue": 'const a = @import("a.rue");\npub fn g() -> i32 {{ a.f() + {} }}\n'.format(index) for index, name in enumerate(names)}}
    with tempfile.TemporaryDirectory() as directory:
        base = write_program(directory, "app", files)
        root = str(base / "main.rue")

        def call(tool, **arguments):
            return handle_call(process, tool, {"root": root, **arguments})[0]

        def now():
            return {name: (base / name).read_text() for name in files}

        def uses(name):
            found = call("references", name=name)
            return found.get("refused") or found["count"]

        before = uses("a.rue::f")
        wide = {"name": "a.rue::f", "newName": "h"}
        assert call("rename", **wide)["newDiagnostics"] == [] and now() == files
        # The program is still itself, and one edit of it is checked as one.
        assert uses("a.rue::f") == before and uses("a.rue::h") == "not-found"
        one = call("edit", ops=[{"op": "patch", "handle": "a.rue::f", "old": "1", "new": "true"}])
        assert one["newDiagnostics"] and now() == files, one
        # One that does not parse, or does not fit, is refused, and then forgotten.
        ops = [{"op": "patch", "handle": name + ".rue::g", "old": "a.f()", "new": "a.f("} for name in names]
        refused = call("edit", ops=ops, commit=True)
        assert "refused" in refused and directory not in json.dumps(refused).replace(str(base), ""), refused
        ops = [dict(op, new="a.none()") for op in ops]
        refused = call("edit", ops=ops, commit=True)
        assert "refused" in refused and "/rue-mcp-program-" not in json.dumps(refused), refused
        assert now() == files and uses("a.rue::f") == before
        done = call("rename", commit=True, **wide)
        assert done["committed"] is True and done["newDiagnostics"] == [], done
        after = now()
        assert "a.h() + 29" in after["m29.rue"] and "a.h()" in after["main.rue"], after
        # What was checked is what the next call works on.
        found = call("references", name="a.rue::h")
        assert found["count"] == before and found["time"]["reusedAnalysis"] is True, found

        # Two wide steps of a script, each seen by the next.
        steps = [{"tool": "rename", "name": "a.rue::h", "newName": "k"}, {"tool": "references", "name": "a.rue::k"},
                 {"tool": "rename", "name": "a.rue::k", "newName": "f"}, {"tool": "references", "name": "a.rue::f"}]
        result = call("script", steps=steps, commit=True)
        assert result["committed"] is True, result
        assert [result["steps"][at]["result"]["count"] for at in (1, 3)] == [before, before], result
        assert now() == files
    close(process)


DOTTED = {
    "main.rue": 'const model = @import("lib/model.rue");\nconst hub = @import("hub.rue");\nconst other = @import("sub/other.rue");\nfn main() -> i32 { let p = model.P { a: model.one(), b: 2, u: 3 }; let e = model.E.X; p.sum() + model.NONE + hub.model.two(1) + other.only(e) }\ntest "m" { @assert(model.one() == 1); }\n',
    "hub.rue": 'pub const model = @import("lib/model.rue");\n',
    "lib/model.rue": "pub const NONE: i32 = 0;\npub struct P {\n    a: i32,\n    b: i32,\n    u: i32,\n    fn sum(borrow self) -> i32 { self.a + self.b }\n}\npub enum E { X, Y }\npub fn one() -> i32 { 1 }\npub fn two(n: i32) -> i32 { let m = 1; n + m }\npub struct In { z: i32 }\npub struct Out { i: In }\npub fn free(p: P) -> i32 { p.a }\npub fn K_A() -> u64 { 1 }\npub fn K_B() -> u64 { 2 }\npub fn id_of(id: u64) -> u64 { id }\n",
    "sub/other.rue": 'const model = @import("../lib/model.rue");\nfn aid() -> i32 { 0 }\npub fn only(e: model.E) -> i32 { let n = model.two(aid()) - model.one(); match e { model.E.X => n, model.E.Y => 1 } }\n',
}


def dotted_name_tests():
    """`model.one`, as code writes it, is `lib/model.rue::one` wherever a tool
    takes the name of a declaration."""
    process = server()

    def run(tool, files=DOTTED, **arguments):
        """The result of a dry run, the paths in it as they are in `files`."""
        with tempfile.TemporaryDirectory() as directory:
            for name, text in files.items():
                path = pathlib.Path(directory, name)
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(text)
            arguments = {key: directory + "/" + value if key == "to" else value for key, value in arguments.items()}
            result, _ = handle_call(process, tool, {"root": directory + "/main.rue", **arguments})
            for spent in ("time", "checkMs", "plan", "writeIt"):
                result.pop(spent, None)
            return json.loads(json.dumps(result).replace(os.path.realpath(directory) + "/", "").replace(directory + "/", "")), None

    MODEL = "lib/model.rue::"
    sites = lambda name: [{"in": name, "value": "7"}]
    for tool, dotted in [
        ("definition", {"name": "model.one"}),
        ("references", {"name": "model.P.sum"}),
        ("references", {"name": "model::P::sum"}),
        ("references", {"name": "model.P.a"}),
        ("impact", {"name": ["model.NONE", "model.E.X"]}),
        ("rename", {"name": "model.P.b", "newName": "c"}),
        ("change-signature", {"changes": [{"name": "model.two", "params": ["n", {"name": "k", "type": "i32", "default": "0", "sites": sites("other.only")}]}]}),
        ("add-field", {"type": "model.P", "field": "c", "fieldType": "i32", "default": "0"}),
        ("remove-field", {"field": "model.P.u"}),
        ("add-variant", {"type": "model.E", "variant": "Z", "default": "0", "sites": sites("other.only")}),
        ("remove-variant", {"variant": "model.E.Y"}),
        ("set-visibility", {"name": "model.free", "pub": False}),
        ("move", {"name": "model.free", "to": "sub/other.rue", "after": "other.only"}),
        ("move", {"name": "other.only", "to": "lib/model.rue", "with": ["other.aid"], "before": "model.o*"}),
        ("extract-function", {"in": "model.two", "name": "more", "snippet": "n + m"}),
        ("inline-function", {"name": "model.one", "sites": ["other.*"]}),
        ("extract-variable", {"in": "model.two", "name": "more", "snippet": "n + m"}),
        ("inline-variable", {"in": "model.two", "name": "m"}),
        ("change-return-type", {"name": "model.one", "type": "i64", "wrap": "@intCast($value)", "call": "@intCast($call)"}),
        ("extract-struct", {"type": "model.P", "fields": ["a"], "into": "A", "name": "at"}),
        ("inline-struct", {"field": "model.Out.i"}),
        ("convert-to-method", {"name": "model.free"}),
        ("convert-to-function", {"name": "model.P.sum"}),
        ("outline", {"name": "model.o"}),
        ("show", {"handles": ["model.NONE", "model.P.sum", "hub.model.two"]}),
        ("edit", {"ops": [{"op": "replace-body", "handle": "model.one", "body": "{ 2 }"}, {"op": "insert", "after": "model.two", "source": "fn x() {}"}, {"op": "patch", "handle": "model.free", "old": "p.a", "new": "p.b"}]}),
        ("find", {"rules": [{"pattern": "$a + $b"}], "in": ["model.two", "model.P"]}),
        ("rewrite", {"rules": [{"pattern": "$a + m", "template": "m + $a"}], "in": "model.*"}),
        ("introduce-enum", {"name": "K", "constants": ["model.K_A", "model.K_B"]}),
        ("introduce-newtype", {"name": "Id", "seeds": ["model.id_of(id)"], "keep": ["model.id_of"]}),
    ]:
        text = json.dumps(dotted)
        for module, canonical in [("hub.model.", MODEL), ("model.", MODEL), ("model::", MODEL), ("other.", "sub/other.rue::")]:
            text = text.replace('"' + module, '"' + canonical)
        assert text != json.dumps(dotted), tool
        wanted, _ = run(tool, **json.loads(text))
        result, _ = run(tool, **dotted)
        assert result == wanted and "refused" not in result, (tool, result, wanted)
        assert '"model.' not in json.dumps(result), (tool, result)
    # A step of a script, and the source text of a patch is not a name.
    result, _ = run("script", steps=[{"tool": "show", "handles": ["model.NONE"]}, {"tool": "edit", "ops": [{"op": "patch", "handle": "model.two", "after": "n + m", "new": " + 0"}]}, {"tool": "show", "handles": ["model.two"]}])
    assert "n + m + 0" in json.dumps(result["steps"][2]), result
    result, _ = run("edit", ops=[{"op": "patch", "handle": "main.rue::main", "after": "model.NONE", "new": " + 0"}], diff=True)
    assert "model.NONE + 0 + hub" in json.dumps(result), result

    # What it may be, when that is not one thing.
    files = {**DOTTED, "sub/other.rue": DOTTED["sub/other.rue"] + 'pub const inner = @import("model.rue");\n', "sub/model.rue": "pub fn one() -> i32 { 3 }\npub fn three() -> i32 { 3 }\ntest \"two\" { @assert(one() == 3); }\n"}
    for tool, arguments in [("show", {"handles": ["model.one"]}), ("rename", {"name": "model.one", "newName": "uno"}), ("find", {"rules": [{"pattern": "$a + 1"}], "in": "model.one"})]:
        result, _ = run(tool, files, **arguments)
        assert result["refused"] == "ambiguous" and result["detail"] == ["lib/model.rue::one", "sub/model.rue::one"], result
        assert "lib/model.rue::one, sub/model.rue::one" in result["message"], result
    # Only one of them has it.
    for name, found in [("model.two", MODEL), ("model.three", "sub/model.rue::"), ("other.inner.one", "sub/model.rue::")]:
        result, _ = run("definition", files, name=name)
        assert result["definition"]["path"].endswith(found.removesuffix("::")), (name, result)
    # A type of that name comes first, whether a module has it too or not:
    # that is what the name meant before modules could be named.
    files = {"main.rue": 'const pair = @import("pair.rue");\nstruct pair2 { x: i32 }\nfn main() -> i32 { let p = pair2 { x: 1 }; p.x + pair.x() + pair.y() }\n', "pair.rue": "pub fn x() -> i32 { 1 }\npub fn y() -> i32 { 1 }\n"}
    result, _ = run("references", files, name="pair2.x")
    assert result["count"] == 2, result
    files["pair2.rue"] = files["pair.rue"]
    files["main.rue"] = files["main.rue"].replace('"pair.rue"', '"pair2.rue"')
    result, _ = run("references", files, name="pair2.x")
    assert result["count"] == 2, result
    result, _ = run("references", files, name="pair2.rue::x")
    assert result["count"] == 1, result
    result, _ = run("references", files, name="pair2.y")
    assert result["count"] == 1, result
    # What nothing has is refused as it is written, and an import cycle ends.
    result, _ = run("show", handles=["model.none"])
    assert "model.none" in json.dumps(result) and "not-found" in json.dumps(result), result
    cycle = {"main.rue": 'const a = @import("a.rue");\nfn main() -> i32 { a.f() }\n', "a.rue": 'pub const a = @import("a.rue");\npub fn f() -> i32 { 1 }\n'}
    result, _ = run("definition", cycle, name="a." * 30 + "f")
    assert result["refused"] == "not-found", result
    result, _ = run("definition", cycle, name="a.a.f")
    assert result["definition"]["path"].endswith("a.rue"), result
    # The standard library, through its import.
    result, _ = run("references", {"main.rue": 'const std = @import("std");\nfn main() -> i32 { std.cmp.min(i32, 1, 2) }\n'}, name="std.cmp.min")
    assert result["target"]["module"].endswith("cmp.rue") and result["count"] == 1, result
    close(process)


def move_file_tests():
    """move-file: the file, and every import of it and in it."""
    process = server()

    def move(source, to, files, commit=True, **extra):
        return run_on_tree(process, "move-file", files, {"from": source, "to": to, **extra}, commit=commit)

    files = {
        "main.rue": 'const a = @import("a.rue");\nconst geo = @import("geo");\nfn main() -> i32 { let m = @import("a.rue"); a.f() + m.g() + geo.k() }\n'
                    'fn idle() -> i32 { @import("a.rue").f() }\n',
        "a.rue": '// One.\nconst std = @import("std");\nconst geo = @import("geo");\npub const S = std.strbuf.StrBuf;\npub fn f() -> i32 { geo.k() }\npub fn g() -> i32 { f() }\n',
        "geo/_geo.rue": 'const part = @import("part.rue");\nconst up = @import("../a.rue");\npub fn k() -> i32 { part.p() }\npub fn u() -> i32 { up.f() }\n',
        "geo/part.rue": "fn p() -> i32 { 3 }\n",
    }
    # Another name in the same directory: the file's own imports stay, and
    # every import of it changes, the one no root reaches too.
    result, after = move("a.rue", "b.rue", files)
    assert result["moved"] == "a.rue" and result["to"] == "b.rue" and result["imports"] == 4 and result["files"] == 3, result
    assert set(after) == {"main.rue", "b.rue", "geo/_geo.rue", "geo/part.rue"} and after["b.rue"] == files["a.rue"], after
    assert after["main.rue"] == files["main.rue"].replace("a.rue", "b.rue")
    assert after["geo/_geo.rue"] == files["geo/_geo.rue"].replace("../a.rue", "../b.rue")
    assert move("b.rue", "a.rue", after)[1] == files
    result, _ = move("a.rue", "b.rue", files, commit=False, diff=True)
    assert "--- /dev/null" in result["diff"] and result["committed"] is False, result

    # Another directory: its own imports as well, but never "std".
    result, after = move("a.rue", "geo/a.rue", files)
    assert after["geo/a.rue"] == files["a.rue"].replace('@import("geo")', '@import("_geo.rue")'), after["geo/a.rue"]
    assert '@import("geo/a.rue").f()' in after["main.rue"] and '@import("a.rue")' in after["geo/_geo.rue"], after
    assert "madePub" not in result, result
    assert move("geo/a.rue", "a.rue", after)[1] == files

    # What is private to the directory that the file leaves, either way.
    detail = refused_as(move("geo/part.rue", "part.rue", files), "needs-pub")
    assert detail == {"private": ["p"]}, detail
    result, after = move("geo/part.rue", "part.rue", files, makePub=True)
    assert result["madePub"] == ["p"] and after["part.rue"] == "pub fn p() -> i32 { 3 }\n", (result, after)
    assert '@import("../part.rue")' in after["geo/_geo.rue"], after
    back = dict(files, **{"geo/part.rue": 'const geo = @import("_geo.rue");\nconst LIMIT: i32 = 1;\npub fn p() -> i32 { geo.hidden() + LIMIT }\n',
                          "geo/_geo.rue": files["geo/_geo.rue"] + "fn hidden() -> i32 { 2 }\n"})
    assert refused_as(move("geo/part.rue", "part.rue", back), "needs-pub") == {"private": ["hidden"]}
    _, after = move("geo/part.rue", "part.rue", back, makePub=True)
    assert "pub fn hidden" in after["geo/_geo.rue"] and "\nconst LIMIT" in after["part.rue"] and '@import("geo")' in after["part.rue"], after
    # To the directory of what it uses, nothing is in the way.
    assert "madePub" not in move("geo/part.rue", "geo/other.rue", back)[0]

    # However an import spells the path; and a directory of the new name is
    # still what its own import means.
    spelled = dict(files, **{"main.rue": files["main.rue"].replace('= @import("a.rue")', '= @import("geo/../a.rue")', 1).replace('= @import("a.rue")', '= @import("./a.rue")')})
    result, after = move("a.rue", "geo.rue", spelled)
    assert result["imports"] == 4 and after["main.rue"] == files["main.rue"].replace("a.rue", "geo.rue"), after

    # A `std` of the project's own is "std" from anywhere too.
    own = {"main.rue": 'const a = @import("a.rue");\nconst x = @import("geo/x.rue");\nfn main() -> i32 { a.f() + x.x() }\n', "geo/x.rue": "pub fn x() -> i32 { 1 }\n",
           "a.rue": 'const std = @import("std");\npub fn f() -> i32 { std.mine() }\n', "std/_std.rue": "pub fn mine() -> i32 { 1 }\n"}
    assert move("a.rue", "geo/a.rue", own)[1]["geo/a.rue"] == own["a.rue"]
    # What the file used in vain is its own directory's now.
    vain = dict(files, **{"a.rue": files["a.rue"] + "fn idle() -> i32 { geo.hidden() }\n", "geo/_geo.rue": files["geo/_geo.rue"] + "fn hidden() -> i32 { 2 }\n"})
    assert "madePub" not in move("a.rue", "geo/a.rue", vain)[0]

    # A directory's own file leaves the others where they are.
    result, after = move("geo/_geo.rue", "shape.rue", dict(files, **{"geo/part.rue": "pub fn p() -> i32 { 3 }\n"}))
    assert '@import("shape.rue")' in after["main.rue"] and '@import("geo/part.rue")' in after["shape.rue"] and '@import("a.rue")' in after["shape.rue"], after
    assert any("stood for its directory" in note for note in result["behaviour"]), result

    for source, to, reason in [("main.rue", "b.rue", "not-movable"), ("a.rue", "geo/part.rue", "file-exists"), ("a.rue", "a.rue", "file-exists"),
                               ("nope.rue", "b.rue", "not-in-program"), ("a.rue", "no/b.rue", "no-such-directory"), ("a.rue", "../b.rue", "outside-project")]:
        refused_as(move(source, to, files), reason)
    with tempfile.TemporaryDirectory() as directory:
        base = pathlib.Path(directory)
        write_program(directory, "app", files)
        app, root = base / "app", str(base / "app" / "main.rue")
        (app / "b.rue").write_text("mine")
        arguments = {"root": root, "from": str(app / "a.rue"), "to": str(app / "b.rue")}
        refused_as(handle_call(process, "move-file", arguments)[0], "file-exists")
        (app / "b.rue").unlink()
        # A link is not the file, which would stay where it is.
        (app / "a.rue").rename(app / "real.rue")
        (app / "a.rue").symlink_to("real.rue")
        refused_as(handle_call(process, "move-file", arguments)[0], "not-movable")
        (app / "a.rue").unlink()
        (app / "real.rue").rename(app / "a.rue")
        # A commit after its dry run, and the next call on the program.
        handle_call(process, "move-file", arguments)
        result, _ = handle_call(process, "move-file", {**arguments, "commit": True})
        assert result["reusedCheck"] is True and not (app / "a.rue").exists() and (app / "b.rue").read_text() == files["a.rue"], result
        result, _ = handle_call(process, "rename", {"root": root, "name": "b.rue::g", "newName": "gg", "commit": True})
        assert result["files"] == 2 and "fn gg()" in (app / "b.rue").read_text() and not (app / "a.rue").exists(), result
        # An edit made since the dry run is not lost.
        arguments = {"root": root, "from": str(app / "b.rue"), "to": str(app / "c.rue")}
        handle_call(process, "move-file", arguments)
        (app / "b.rue").write_text((app / "b.rue").read_text() + "// Mine.\n")
        handle_call(process, "move-file", {**arguments, "commit": True})
        assert (app / "c.rue").read_text().endswith("// Mine.\n") and not (app / "b.rue").exists()
    close(process)

    # In a script each step sees the file where the last one put it, and the
    # commit leaves only where it ended.
    def scripted(*steps, commit=True):
        with tempfile.TemporaryDirectory(prefix="rue-cli-") as directory:
            write_program(directory, ".", files)
            status, output, error = cli(["script", "-", "--root", "main.rue"] + ["--commit"] * commit, cwd=directory, stdin="".join(json.dumps(step) + "\n" for step in steps))
            base = pathlib.Path(directory)
            return status, output, {str(path.relative_to(base)): path.read_text() for path in base.rglob("*.rue")}

    def step(source, to):
        return {"tool": "move-file", "from": source, "to": to}

    rename = {"tool": "rename", "name": "b.rue::g", "newName": "gg"}
    status, output, after = scripted(step("a.rue", "b.rue"), rename)
    assert status == 0 and "a.rue" not in after and "fn gg()" in after["b.rue"], (output, after)
    assert set(output["files"]["names"]) == {"a.rue", "b.rue", "main.rue", "geo/_geo.rue"}, output
    assert scripted(step("a.rue", "b.rue"), rename, commit=False)[2] == files
    status, output, after = scripted(step("a.rue", "b.rue"), step("b.rue", "c.rue"))
    assert status == 0 and set(after) == {"main.rue", "c.rue", "geo/_geo.rue", "geo/part.rue"}, (output, after)
    status, output, after = scripted(step("a.rue", "b.rue"), step("b.rue", "a.rue"))
    assert status == 0 and after == files and output["files"]["count"] == 0, (output, after)
    status, output, after = scripted(step("a.rue", "b.rue"), {"tool": "rename", "name": "nope", "newName": "x"})
    assert status == 1 and after == files, (output, after)

    # A codemod goes on from steps that were refused, with each file where it
    # was before that step: here the move back, which does not allow an error
    # the program already has.
    broken = dict(files, **{"main.rue": files["main.rue"].replace("geo.k() }", "geo.k() + true }")})
    codemod = """const codemod = @import("codemod");
fn main() -> i32 {
    let mut tool = codemod.Tool.open();
    let mut there = codemod.Args.new();
    there.string(borrow "from", borrow "a.rue");
    there.string(borrow "to", borrow "b.rue");
    there.flag(borrow "allowUnchecked", true);
    tool.change(borrow "move-file", there).expect();
    let mut times = 0;
    while times < 2 {
        let mut back = codemod.Args.new();
        back.string(borrow "from", borrow "b.rue");
        back.string(borrow "to", borrow "a.rue");
        let refused = tool.change(borrow "move-file", back);
        if refused.ok { codemod.fail(borrow "the program has an error"); }
        times += 1;
    }
    let mut on = codemod.Args.new();
    on.string(borrow "from", borrow "b.rue");
    on.string(borrow "to", borrow "c.rue");
    on.flag(borrow "allowUnchecked", true);
    tool.change(borrow "move-file", on).expect();
    0
}
"""
    with tempfile.TemporaryDirectory(prefix="rue-codemod-") as directory:
        base = pathlib.Path(directory)
        write_program(directory, "app", broken)
        for end, text in [("c.rue", codemod), ("b.rue", codemod[:codemod.index("    let mut on")] + "    0\n}\n")]:
            (base / "back.rue").write_text(text)
            status, output, error = cli(["run", "../back.rue", "--root", "main.rue"], cwd=base / "app")
            assert output["refusedCalls"] == 2, (output, error)
            assert sorted(output["files"]["names"]) == ["a.rue", end, "geo/_geo.rue", "main.rue"], (output, error)



def json_text_tests():
    """A list or an object sent as its JSON text is taken as what it says,
    wherever a schema asks for one; text that a schema asks for stays text."""
    process = server()
    files = {"main.rue": 'const a = @import("a.rue");\nfn main() -> i32 { let b = 1; a.f() + a.g() + b }\n',
             "a.rue": "pub fn f() -> i32 { 1 }\npub fn g() -> i32 { 2 }\n"}

    def move(**extra):
        return run_on_tree(process, "move", files, {"name": "f", "to": "b.rue", **extra})

    plain = move(bindings={"b.rue": "bee"})[1]
    assert "bee.f() + a.g() + b" in plain["main.rue"], plain
    assert move(bindings='{"b.rue": "bee"}')[1] == plain
    assert move(bindings=' {"b.rue": "bee"}\n')[1] == plain
    # Where one name or a list may stand, and a list alone.
    both = move(name=["f", "g"], bindings={"b.rue": "bee"})[1]
    assert "bee.f() + bee.g() + b" in both["main.rue"], both
    assert move(name='["f", "g"]', bindings={"b.rue": "bee"})[1] == both
    assert move(bindings={"b.rue": "bee"}, **{"with": '["g"]'})[1] == both

    # In a list, in what a list holds, and in a script's steps. A default is
    # Rue, whatever it looks like.
    grown = {"name": "a.rue::f", "params": [{"name": "xs", "type": "[i32; 2]", "default": "[1, 2]"}]}
    called = run_on_files(process, "change-signature", files, {"changes": [grown]})[1]
    assert "a.f([1, 2])" in called["main.rue"], called
    inner = dict(grown, params=json.dumps(grown["params"]))
    deeper = dict(grown, params=[json.dumps(grown["params"][0])])
    for changes in [json.dumps([grown]), [json.dumps(grown)], [inner], [deeper], json.dumps([inner])]:
        assert run_on_files(process, "change-signature", files, {"changes": changes})[1] == called, changes
    with tempfile.TemporaryDirectory() as directory:
        step = {"tool": "move", "name": "f", "to": str(pathlib.Path(directory) / "app" / "b.rue"), "bindings": '{"b.rue": "bee"}'}
        for steps in [[step], json.dumps([step]), [json.dumps(step)]]:
            write_program(directory, "app", files)
            (pathlib.Path(directory) / "app" / "b.rue").unlink(missing_ok=True)
            result, _ = handle_call(process, "script", {"root": str(pathlib.Path(directory) / "app" / "main.rue"), "steps": steps, "commit": True})
            assert result["committed"] is True, (steps, result)
            assert (pathlib.Path(directory) / "app" / "main.rue").read_text() == plain["main.rue"], steps

    # A boolean and an integer, in a call, in a list and in a script's step.
    # `commit: "false"` is a dry run, and an option that takes text is text.
    shown = run_on_tree(process, "rename", files, {"name": "a.rue::f", "newName": "h", "diff": True}, commit=False)[0]
    assert "diff" in shown, shown
    for diff, commit in [("true", False), (True, "false"), ("true", "false")]:
        result, after = run_on_tree(process, "rename", files, {"name": "a.rue::f", "newName": "h", "diff": diff, "commit": commit}, commit=False)
        assert result["diff"] == shown["diff"] and after == files, (diff, commit, result)
    assert "diff" not in run_on_tree(process, "rename", files, {"name": "a.rue::f", "newName": "h", "diff": "false"}, commit=False)[0]
    assert "h()" in run_on_files(process, "rename", files, {"name": "a.rue::f", "newName": "h"}, commit="true")[1]["a.rue"]
    truth = {"name": "a.rue::f", "params": [{"name": "on", "type": "bool", "default": "true"}, {"name": "n", "type": "i32", "default": "3"}]}
    assert "a.f(true, 3)" in run_on_files(process, "change-signature", files, {"changes": [truth]})[1]["main.rue"]
    lines = {"main.rue": "fn main() -> i32 {\n    let a = 1;\n    let b = a + 1;\n    b\n}\n"}
    extracted = run_on_files(process, "extract-function", lines, {"in": "main", "name": "h", "lines": [2, 3]})
    assert extracted[0]["committed"] is True, extracted
    for given in [["2", "3"], '["2", 3]', "[2, 3]"]:
        assert run_on_files(process, "extract-function", lines, {"in": "main", "name": "h", "lines": given})[1] == extracted[1], given
    with tempfile.TemporaryDirectory() as directory:
        root = write_program(directory, "app", files) / "main.rue"
        step = {"tool": "rename", "name": "a.rue::f", "newName": "h"}
        result, _ = handle_call(process, "script", {"root": str(root), "steps": [dict(step, diff="true")], "commit": "false"})
        assert result["committed"] is False and "diff" in result["steps"][0]["result"], result
        assert root.read_text() == files["main.rue"]

    # Text of another kind, or of none, is refused with what is wanted.
    for tool, arguments, message in [
        ("move", {"name": "f", "to": "b.rue", "bindings": "b.rue=bee"}, 'arguments.bindings must be an object: {"routing.rue":"r"}; see help move'),
        ("move", {"name": "f", "to": "b.rue", "bindings": '["bee"]'}, 'arguments.bindings must be an object: {"routing.rue":"r"}; see help move'),
        ("move", {"name": "f", "to": "b.rue", "bindings": '{"b.rue": "bee"'}, "arguments.bindings must be an object"),
        ("move", {"name": "f", "to": "b.rue", "with": "g"}, 'arguments.with must be an array: ["a", ...]; see help move'),
        ("extract-function", {"in": "main", "name": "h", "lines": '{"first": 2}'}, "arguments.lines must be an array: [1, ...]; see help extract-function"),
        ("find", {"rules": '{"pattern": "f()"}'}, "arguments.rules must be an array: [{pattern, template?}]; see help find"),
        ("rename", {"name": "f", "newName": "h", "diff": "yes"}, "arguments.diff must be a boolean: true or false; see help rename"),
        ("rename", {"name": "f", "newName": "h", "diff": "1"}, "arguments.diff must be a boolean: true or false"),
        ("rename", {"name": "f", "newName": "h", "diff": 1}, "arguments.diff must be a boolean: true or false"),
        ("extract-function", {"in": "main", "name": "h", "lines": ["two", "3"]}, "arguments.lines[0] must be an integer, such as 1"),
        ("extract-function", {"in": "main", "name": "h", "lines": ["2.0", "3"]}, "arguments.lines[0] must be an integer, such as 1"),
        ("change-signature", {"changes": ["f"]}, "arguments.changes[0] must be an object: {name, params, remove?}; see help change-signature"),
    ]:
        response = raw_call(process, tool, {"root": "main.rue", **arguments})
        assert_rpc_error(response, -32602)
        assert message in response["error"]["message"], (arguments, response)
    close(process)


# Two kinds of id that share a slot: a member's `Entry.value` is a value's
# id, and a link's is a string's, which the pool reads.
NEWTYPE_SHARED = {
    "main.rue": """const value = @import("value.rue");
const links = @import("links.rue");
const pool = @import("pool.rue");

fn main() -> i32 {
    let strings = pool.Pool { count: 3 };
    let id = value.add_value(4);
    let entry = value.member(1, id);
    let link = links.link(7);
    @intCast(value.scalar(entry.value) + links.dest_len(borrow strings, link))
}
""",
    "value.rue": """@copy
pub struct Entry { key: u64, value: u64 }

pub fn add_value(n: u64) -> u64 { n * 2 }

pub fn member(key: u64, id: u64) -> Entry { Entry { key: key, value: id } }

pub fn scalar(id: u64) -> u64 { id + 100 }
""",
    "links.rue": """const value = @import("value.rue");
const pool = @import("pool.rue");

pub fn link(dest: u64) -> value.Entry { value.Entry { key: 1, value: dest } }

pub fn dest_len(borrow strings: pool.Pool, e: value.Entry) -> u64 { strings.text_len(e.value) }
""",
    "pool.rue": """pub struct Pool {
    count: u64,

    fn text_len(borrow self, id: u64) -> u64 {
        let value = id;
        value + self.count
    }
}
""",
}


UNREACHED_EVAL = {
    "main.rue": """const tmpl = @import("tmpl.rue");
fn main() -> i32 { let e = tmpl.Entry { value: tmpl.eval(2), line: 1 }; @intCast(e.value + e.line) }
""",
    "tmpl.rue": """pub struct Entry { value: u64, line: u64 }

pub fn eval(call: u64) -> u64 { call * 2 }

// Convenience: no root calls it.
pub fn eval_source(src: u64, line: u64) -> u64 {
    let call = src + line;
    eval(call)
}
""",
}

UNREACHED_ENUM = """fn MODE_A() -> u64 { 1 }
fn MODE_B() -> u64 { 2 }
struct S { m: u64 }
fn go(m: u64) -> i32 { if m == MODE_A() { 0 } else if m == MODE_B() { 1 } else { 2 } }
fn main() -> i32 { let s = S { m: MODE_B() }; go(s.m) }
"""


def unreached_code_tests():
    """The introduce tools retype, and check, functions that nothing calls,
    and refuse what the compiler cannot analyse there."""
    process = server()
    count = itertools.count()
    with tempfile.TemporaryDirectory(prefix="rue-unreached-") as directory:
        def run(tool, files, **extra):
            name = "u{}".format(next(count))
            files = files if isinstance(files, dict) else {"main.rue": files}
            base = write_program(directory, name, files)
            result = program_call(process, name, tool, {"root": str(base / "main.rue"), "commit": True, **extra})
            after = {file: (base / file).read_text() for file in files}
            assert "refused" not in result or after == files, (extra, result)
            return result, after, base

        def newtype(files, **extra):
            return run("introduce-newtype", files, **{"name": "ValueId", "seeds": ["eval"], **extra})

        def sites(result):
            assert result.get("refused") == "unverified-sites", result
            return [site.split(":", 1)[1] for site in result["detail"]["sites"]]

        # The shape an agent's program was left broken in: the body returns the
        # new type and the signature said the old one. Only a test that is
        # written later calls it.
        result, after, base = newtype(UNREACHED_EVAL)
        assert result.get("committed") is True and result["newDiagnostics"] == [] and result["checked"] == "full", result
        assert "pub fn eval_source(src: u64, line: u64) -> ValueId {" in after["tmpl.rue"], after
        assert result["unreached"]["count"] == 1 and result["unreached"]["functions"][0].endswith("tmpl.rue:6 eval_source"), result
        assert "unverified" not in result and "possiblyAffected" not in result, result
        test = """const tmpl = @import("tmpl.rue");
fn main() -> i32 { 0 }
test "source" { @assert(tmpl.eval_source(1, 2).value == 6); }
"""
        (base / "tests.rue").write_text(test, encoding="utf-8")
        listed = subprocess.run([os.environ["RUE_BINARY"], "test", "tests.rue"], cwd=base, capture_output=True, text=True)
        assert listed.returncode == 0, listed

        # A field, an argument and a comparison there, in a method too; what
        # is no value id stays as it is.
        dead = """
struct Row { entry: Entry, fn id(borrow self) -> u64 { self.entry.value } fn after(borrow self) -> u64 { self.entry.value + 1 } }
fn build(n: u64) -> Entry { Entry { value: n, line: n } }
fn same(borrow a: Entry, n: u64) -> bool { a.value == n }
"""
        files = {**UNREACHED_EVAL, "tmpl.rue": UNREACHED_EVAL["tmpl.rue"] + dead}
        result, after, _ = newtype(files, seeds=["Entry.value"])
        assert result.get("committed") is True, result
        for line in ("fn id(borrow self) -> ValueId { self.entry.value }", "{ self.entry.value.value + 1 }",
                     "Entry { value: ValueId { value: n }, line: n }", "{ a.value.value == n }"):
            assert line in after["tmpl.rue"], (line, after)
        assert result["unreached"]["count"] == 4, result

        # What cannot be analysed by itself: a generic function, one with an
        # error, and a method of a type that nothing builds. Another type's
        # field of the same name is none of it.
        for code, text in [
            ("fn pick(comptime T: type, x: T, borrow e: Entry) -> u64 { e.value }\n", "`e.value` (may use the retyped field value)"),
            ("fn pick(comptime T: type, x: T) -> Entry { Entry { line: 1, value: 2 } }\n", "`value: 2` (may use the retyped field value)"),
            ("fn pick(borrow e: Entry) -> u64 { nope(e.value) }\n", "`e.value` (may use the retyped field value)"),
            ("fn Box(comptime T: type) -> type { struct { v: T, fn look(borrow self, borrow e: Entry) -> u64 { e.value } } }\n", "`e.value` (may use the retyped field value)"),
            ("fn bad(x: u64) -> u64 { nope(x) }\nfn calls(borrow e: Entry) -> u64 { bad(e.value) }\n", "`x` (x is retyped, and how it is used here is not known)"),
            ("fn apply(f: fn(u64) -> u64, comptime T: type) -> u64 { f(1) }\nfn pick(comptime T: type) -> u64 { apply(eval, T) }\n", "`eval` (may be the retyped function eval)"),
        ]:
            files = {**UNREACHED_EVAL, "tmpl.rue": UNREACHED_EVAL["tmpl.rue"] + code}
            result = newtype(files, seeds=["Entry.value", "eval"])[0]
            assert result.get("refused") == "unverified-sites" and "nothing was changed" in result["message"].lower(), (code, result)
            assert result["detail"]["count"] == 1 and sites(result)[0].endswith(text), (code, result)
        code = "fn pick(comptime T: type, x: T, borrow e: Entry) -> u64 { eval(e.line) }\nstruct Other { value: u64 }\nfn other(comptime T: type, x: T, borrow o: Other) -> u64 { o.value }\n"
        files = {**UNREACHED_EVAL, "tmpl.rue": UNREACHED_EVAL["tmpl.rue"] + code}
        assert newtype(files, seeds=["Entry.value"])[0].get("committed") is True
        result = newtype(files)[0]
        assert [site.split(" ", 1)[1] for site in sites(result)] == ["`eval(e.line)` (may be the retyped function eval)"], result
        # Left when asked, which comes first.
        result, after, base = newtype(files, unverified="skip")
        assert result.get("committed") is True and result["unverified"]["count"] == 1, result
        assert result["behaviour"][0].startswith("NOT UPDATED, as asked: 1 place in functions"), result
        assert code in after["tmpl.rue"], after
        assert compile_and_run(process, "unreached-skip", base / "main.rue") == 5

        # A method that a type function writes is analysed where it is called,
        # and not where another one of the type is.
        box = "fn Box(comptime T: type) -> type { struct { v: T, fn look(borrow self, borrow e: Entry) -> u64 { e.value } fn size(borrow self) -> u64 { 1 } } }\n"
        for method, refused in [("look(borrow e)", None), ("size()", "unverified-sites")]:
            code = box + "fn uses(borrow e: Entry) -> u64 { let B = Box(u64); let b = B { v: 1 }; let n = b.%s; 0 }\n" % method
            files = {**UNREACHED_EVAL, "tmpl.rue": UNREACHED_EVAL["tmpl.rue"] + code}
            result, after, _ = newtype(files, seeds=["Entry.value"])
            assert result.get("refused") == refused, (method, result)
            assert refused or "borrow e: Entry) -> ValueId { e.value }" in after["tmpl.rue"], after

        # An error that was there before is no new one, and is not in the way.
        files = {**UNREACHED_EVAL, "tmpl.rue": UNREACHED_EVAL["tmpl.rue"] + "fn broken() -> u64 { nope() }\n"}
        result = newtype(files)[0]
        assert result.get("committed") is True and result["newDiagnostics"] == [], result
        # What was wrong in a function may be wrong in another way after it.
        files = {**UNREACHED_EVAL, "tmpl.rue": UNREACHED_EVAL["tmpl.rue"] + "fn parts(e: Entry) -> u64 { nope(); let g: bool = 1; e.line }\n"}
        result = newtype(files, seeds=["Entry.line"], unverified="skip")[0]
        assert result.get("committed") is True and result["newDiagnostics"] == [], result
        # A check that finds an error in code no root reaches refuses.
        rules = [{"pattern": "src + line", "template": "src == line"}]
        result, after = run_on_files(process, "rewrite", UNREACHED_EVAL, {"rules": rules}, True)
        assert result.get("refused") == "new-diagnostics" and after == UNREACHED_EVAL, result
        assert "tmpl.rue:8:" in result["detail"]["newDiagnostics"][0] and "expected u64, found bool" in result["detail"]["newDiagnostics"][0], result

        # introduce-enum works from the same.
        def enum(code, **extra):
            return run("introduce-enum", UNREACHED_ENUM + code, **{"name": "Mode", "prefix": "MODE_", **extra})
        result, after, base = enum("fn dead() -> S { S { m: MODE_B() } }\nfn is_a(borrow s: S) -> bool { s.m == MODE_A() }\n")
        assert result.get("committed") is True and result["constantsRemoved"] is True, result
        assert "{ S { m: Mode.B } }" in after["main.rue"] and "{ s.m == Mode.A }" in after["main.rue"], after
        assert result["unreached"]["count"] == 2, result
        assert compile_and_run(process, "unreached-enum", base / "main.rue") == 1
        result = enum("fn dead(borrow s: S) -> u64 { s.m + 1 }\n")[0]
        assert result.get("refused") == "needs-decision", result
        generic = "fn is_a(comptime T: type, x: T, borrow s: S) -> bool { s.m == MODE_A() }\n"
        result = enum(generic)[0]
        assert result.get("refused") == "unverified-sites" and sites(result)[0].endswith("`s.m` (may use the retyped field m)"), result
        result, after, _ = enum(generic, unverified="skip")
        assert result.get("committed") is True and result["constantsRemoved"] is False and generic in after["main.rue"], result
        assert result["unverified"]["count"] == 1 and result["behaviour"][0].startswith("NOT UPDATED"), result


NEWTYPE_SENTINEL = {
    "main.rue": """const model = @import("model.rue");
const names = @import("names.rue");
const text = @import("text.rue");

fn main() -> i32 {
    let pool = names.Pool { count: 3 };
    let entry = names.Entry { id: 18446744073709551615, next: model.NONE() };
    let first = pool.find(9);
    if first == 0xFFFF_FFFF_FFFF_FFFF && 18446744073709551615 != pool.find(1) {
        @intCast(pool.text_len(entry.id) + text.json_id(pool, 1) + text.shown(2))
    } else { 1 }
}
""",
    "model.rue": """pub fn NONE() -> u64 { 18446744073709551615 }
pub fn ONE() -> u64 { 1 }
""",
    "names.rue": """const model = @import("model.rue");

pub struct Entry { id: u64, next: u64 }

pub struct Pool {
    count: u64,

    fn find(borrow self, n: u64) -> u64 {
        if n > self.count { return 18_446_744_073_709_551_615; }
        if n == 0 { model.NONE() } else { n }
    }

    fn text_len(borrow self, id: u64) -> u64 {
        if id == model.NONE() { return 0; }
        if id > 18446744073709551615 - 1 { 1 } else { id + self.count }
    }
}
""",
    "text.rue": """const names = @import("names.rue");

fn inner(borrow pool: names.Pool, id: u64) -> u64 { pool.text_len(id) }

pub fn json_id(pool: names.Pool, id: u64) -> u64 {
    if id == 18446744073709551615 { return 4; }
    inner(borrow pool, id)
}

pub fn shown(id: u64) -> u64 { id + 1 }
""",
}


def newtype_constant_tests():
    """`constants` names the values a new type gives a meaning; without it a
    value wrapped over and over is the first thing a dry run mentions, and
    slots left plain that only feed retyped ones are listed."""
    process = server()
    count = itertools.count()
    seeds = ["Pool.find", "Pool.text_len(id)", "Entry.id", "Entry.next"]
    none = "18446744073709551615"
    with tempfile.TemporaryDirectory(prefix="rue-constant-") as directory:
        def run(files=NEWTYPE_SENTINEL, commit=False, dry=False, **extra):
            name = "k{}".format(next(count))
            base = write_program(directory, name, files)
            arguments = {"root": str(base / "main.rue"), "name": "StrId", "seeds": seeds, **extra}
            if dry:
                program_call(process, name + "-dry", "introduce-newtype", arguments)
            result = program_call(process, name, "introduce-newtype", {**arguments, "commit": commit})
            after = {file: (base / file).read_text() for file in files}
            if not commit or "refused" in result:
                assert after == files, (extra, result)
            return result, after, base

        def same(files=NEWTYPE_SENTINEL, **extra):
            result, after, base = run(files, commit=True, **extra)
            assert result.get("committed") is True, result
            before = write_program(directory, base.name + "-before", files)
            expected = compile_and_run(process, base.name + "-before", before / "main.rue")
            assert compile_and_run(process, base.name + "-after", base / "main.rue") == expected, (extra, after)
            return result, after

        # The value, how often, what holds it now, and the option to paste.
        result, _, _ = run()
        hint = [line for line in result["advice"] if line.startswith(none)]
        assert hint == [none + " is wrapped at 4 sites and compared at 3 (model.rue::NONE holds that value now); pass constants: {\"" + none + "\": \"NONE\"} to declare it once and use its name there"], result["advice"]
        assert list(result)[0] == "advice", list(result)
        # `json_id` hands its id to `inner`, which only `text_len` gets.
        assert sorted(result["alsoConsider"]) == [
            "text.rue::inner(id): its one use goes into a retyped slot; add it to seeds to retype it too",
            "text.rue::json_id(id): each of its 2 uses goes into a retyped slot; add it to seeds to retype it too",
        ], result["alsoConsider"]
        # A seed is taken as it is written there.
        result, after = same(seeds=[*seeds, "text.rue::json_id(id)"], constants={none: "NO_STR"})
        assert "pub fn json_id(pool: names.Pool, id: names.StrId) -> u64 {\n    if id == names.NO_STR { return 4; }" in after["text.rue"], after
        assert "fn inner(borrow pool: names.Pool, id: names.StrId)" in after["text.rue"], after
        assert not any("json_id" in row or "inner" in row for row in result.get("alsoConsider", [])), result

        # Named, it is declared once and written everywhere it is wrapped or
        # compared, however it was spelled; arithmetic and order keep it.
        result, after = same(constants={none: "NO_STR"})
        names = after["names.rue"]
        assert "pub const NO_STR: StrId = StrId { value: " + none + " };\n" in names and names.count(none) == 2, names
        assert "return NO_STR; }\n        if n == 0 { NO_STR } else { StrId { value: n } }" in names, names
        assert "if id == NO_STR { return 0; }\n        if id.value > " + none + " - 1 {" in names, names
        main = after["main.rue"]
        assert "names.Entry { id: names.NO_STR, next: names.NO_STR }" in main, main
        assert "first == names.NO_STR && names.NO_STR != pool.find(1)" in main, main
        assert result["constants"] == [{"name": "NO_STR", "value": none, "wrapped": 4, "compared": 3}], result
        assert "advice" not in result or not any(line.startswith(none) for line in result["advice"]), result
        assert "model.rue::NONE: each of its 3 uses is now a constant; nothing else uses it" in result["alsoConsider"], result
        # Several, one of which no slot holds; keys are read as values.
        result, after = same(constants={"0xFFFFFFFFFFFFFFFF": "NO_STR", "77": "LATER"})
        assert "NO_STR: StrId" in after["names.rue"] and "LATER" not in after["names.rue"], after
        assert [row.get("note", "")[:12] for row in result["constants"]] == ["", "not declared"], result

        # Names that cannot be declared, and values that are not the type's.
        assert run(constants={none: "Pool"})[0]["refused"] == "name-taken"
        assert run(constants={none: "StrId"})[0]["refused"] == "name-taken"
        assert run(constants={none: "a b"})[0]["refused"] == "bad-name"
        assert run(constants={"none": "NO_STR"})[0]["refused"] == "bad-arguments"
        assert run(constants={"1": "ONE", "0x1": "FIRST"})[0]["refused"] == "bad-arguments"
        # A local of that name would capture it.
        captured = {**NEWTYPE_SENTINEL, "names.rue": NEWTYPE_SENTINEL["names.rue"].replace("fn find(borrow self, n: u64) -> u64 {", "fn find(borrow self, n: u64) -> u64 {\n        let NO_STR = 1;")}
        assert run(captured, constants={none: "NO_STR"})[0]["refused"] == "name-taken"
        # An `if` of which one branch stays plain is still unwrapped whole.
        mixed = {**NEWTYPE_SENTINEL, "text.rue": NEWTYPE_SENTINEL["text.rue"] + "\npub fn either(pool: names.Pool, c: bool) -> bool { (if c { pool.find(1) } else { 5 }) == " + none + " }\n"}
        result, after = same(mixed, constants={none: "NO_STR"})
        assert "(if c { pool.find(1).value } else { 5 }) == " + none in after["text.rue"], after

        # A signed value, and a truth value.
        signed = {"main.rue": "fn find(n: i32) -> i32 { if n > 3 { -1 } else { n } }\nfn on(n: i32) -> bool { if n > 3 { true } else { n == 2 } }\nfn main() -> i32 { if find(9) == -1 && on(5) == true { find(2) + 40 } else { 1 } }\n"}
        result, after = same(signed, name="At", seeds=["find"], constants={"-1": "NOWHERE"})
        assert "const NOWHERE: At = At { value: -1 };" in after["main.rue"] and "if n > 3 { NOWHERE }" in after["main.rue"] and "find(9) == NOWHERE" in after["main.rue"], after
        result, after = same(signed, name="On", seeds=["on"], constants={"true": "YES"})
        assert "if n > 3 { YES }" in after["main.rue"] and "on(5) == YES" in after["main.rue"], after

        # A commit says how much, not where again; `verbose` says it all.
        dry, _, _ = run()
        short, _, _ = run(commit=True, dry=True)
        whole, _, _ = run(commit=True, verbose=True)
        assert short["reusedCheck"] is True and not {"advice", "alsoConsider", "spread", "lines", "retypedSlots"} & set(short), short
        assert short["wrapped"] == {"count": dry["wrapped"]["count"]} and short["unwrapped"] == {"count": dry["unwrapped"]["count"]}, short
        assert short["editsPerFile"] == {file: n for file, n in short["editsPerFile"].items() if n} and sum(short["editsPerFile"].values()) == dry["edits"], short
        assert short["behaviour"][0] == dry["behaviour"][0] and len(short["behaviour"]) == len(dry["behaviour"]) and short["retyped"] == dry["retyped"], short
        assert {**whole, "time": 0, "checkMs": 0, "committed": False} .keys() == dry.keys() - {"plan", "writeIt"} and whole["wrapped"]["count"] == len(whole["wrapped"]["sites"]), whole
        # Many that many places hold: the count of some constant says nothing.
        zero = {"main.rue": "fn EOF() -> u64 { 0 }\nfn at(id: u64) -> u64 { id }\nfn main() -> i32 { @intCast(at(0) + at(0) + at(0) + at(EOF())) }\n"}
        result = run(zero, seeds=["at(id)"])[0]
        assert "alsoConsider" not in result, result
        assert result["advice"] == ['0 is wrapped at 4 sites; pass constants: {"0": "STR_ID_0"} to declare it once and use its name there']
        # Nor is another slot worth a look while the type goes too far.
        far = {**NEWTYPE_SENTINEL, "wide.rue": "pub fn take(id: u64) -> u64 { id }\npub fn feed(n: u64) -> u64 { take(n) }\n",
               "main.rue": NEWTYPE_SENTINEL["main.rue"].replace("fn main", 'const wide = @import("wide.rue");\n\nfn main').replace("text.shown(2)", "text.shown(2) + wide.take(entry.next) - wide.feed(2 + 3)")}
        result = run(far)[0]
        asked = re.sub(r"[^ (]*/", "", result["advice"][0])
        assert asked.startswith("wide.rue::take(id) is reached via <- main.rue:12 entry.next") and "and also gets `n` (wide.rue:2) from `2 + 3` (main.rue:12)" in asked and "alsoConsider" not in result, result
        assert "alsoConsider" in run(far, keep=["wide.rue"])[0]
        # Without a dry run the advice is news.
        assert run(commit=True)[0]["advice"] == dry["advice"]
    close(process)


def commit_reply_tests():
    """Every edit tool answers a commit with counts, and lists the places again
    only for `verbose`; what needs a look is always whole."""
    process = server()
    count = itertools.count()
    uses = "".join("pub fn u{0}(a: i32) -> i32 {{ helper(a, {0}) }}\n".format(n) for n in range(6))
    files = {
        "main.rue": "const lib = @import(\"lib.rue\");\nfn main() -> i32 { " + " + ".join("lib.u{}(1)".format(n) for n in range(6)) + " }\n",
        "lib.rue": "fn helper(a: i32, b: i32) -> i32 { a + b }\n" + uses,
    }
    calls = {
        "rename": {"name": "helper", "newName": "assist"},
        "change-signature": {"changes": [{"name": "u*", "params": ["a", {"name": "z", "type": "i32", "default": "0"}]}]},
        "inline-function": {"name": "helper"},
        "rewrite": {"rules": [{"pattern": "helper($a, $b)", "template": "helper($a, $b + 0)"}]},
        "set-visibility": {"name": ["helper"], "pub": True},
    }
    with tempfile.TemporaryDirectory(prefix="rue-reply-") as directory:
        for tool, arguments in calls.items():
            def run(**extra):
                name = "r{}".format(next(count))
                base = write_program(directory, name, files)
                result = program_call(process, name, tool, {"root": str(base / "main.rue"), **arguments, **extra})
                assert "refused" not in result, (tool, result)
                return result
            dry, short, whole = run(), run(commit=True), run(commit=True, verbose=True)
            assert "lines" in dry and "lines" in whole and "lines" not in short, (tool, short)
            assert sum(short["editsPerFile"].values()) == dry["edits"] == short["edits"], (tool, short)
            assert short.get("behaviour") == dry.get("behaviour") and short["newDiagnostics"] == [], (tool, short)
            assert set(whole) == set(dry) - {"plan", "writeIt"} and "verbose" not in whole, (tool, whole)
            assert "diff" in run(commit=True, diff=True), tool
            # In a script, the commit of the script is what counts.
            for commit in (False, True):
                base = write_program(directory, "s{}".format(next(count)), files)
                result = program_call(process, base.name, "script", {"root": str(base / "main.rue"), "steps": [{"tool": tool, **arguments}], "commit": commit})
                assert ("lines" in result["steps"][0]["result"]) is not commit, (tool, commit, result)
        # The changed functions, counted where `functions` does not.
        base = write_program(directory, "pub", files)
        many = {"root": str(base / "main.rue"), "name": ["lib.rue::u{}".format(n) for n in range(6)], "pub": False}
        result = program_call(process, "many", "set-visibility", {**many, "commit": True})
        assert result.get("changed", {}).get("count") == 6 and "names" not in result["changed"], result
    close(process)


UNREACHED_EDITS = """struct P { a: i32, b: i32 }
enum E { X, Y }
fn f(n: i32) -> i32 { n }
fn live(p: P, e: E) -> i32 { match e { E.X => p.a, E.Y => p.b } }
fn main() -> i32 { live(P { a: 1, b: 2 }, E.X) + f(3) }
fn dead(n: i32, e: E) -> i32 { let p = P { a: f(n), b: 1 }; let m = match e { E.X => 1, E.Y => 2 }; live(p, E.Y) + m }
"""


def unreached_edit_tests():
    """Every edit tool changes and checks functions that nothing calls, and an
    error that was in one is neither new nor in the way."""
    process = server()

    def run(tool, files, commit=True, **arguments):
        return run_on_files(process, tool, files, arguments, commit)

    def edit(files, *ops, **extra):
        return run("edit", files, ops=list(ops), **extra)

    def body(handle, text):
        return {"op": "replace-body", "handle": handle, "body": text}

    def errors(outcome):
        assert outcome[0].get("refused") == "new-diagnostics", outcome[0]
        return outcome[0]["detail"]["newDiagnostics"]

    for tool, arguments, wanted in [
        ("rename", {"name": "f", "newName": "g"}, "a: g(n)"),
        ("rename", {"name": "P.b", "newName": "c"}, "c: 1 }"),
        ("change-signature", {"changes": [{"name": "f", "params": ["n", {"name": "k", "type": "i32", "default": "0"}]}]}, "a: f(n, 0)"),
        ("change-return-type", {"name": "f", "type": "i64", "wrap": "@intCast($value)", "call": "@intCast($call)"}, "a: @intCast(f(n))"),
        ("add-field", {"type": "P", "field": "c", "fieldType": "i32", "default": "0"}, "a: f(n), b: 1, c: 0 }"),
        ("add-variant", {"type": "E", "variant": "Z", "default": "0"}, "E.Y => 2, E.Z => 0 }"),
        ("inline-function", {"name": "f"}, "a: n, b: 1 }"),
        ("extract-struct", {"type": "P", "fields": ["a"], "into": "A", "name": "at"}, "at: A { a: f(n) }"),
        ("extract-function", {"in": "dead", "name": "pick", "snippet": "match e { E.X => 1, E.Y => 2 }"}, "let m = pick(e);"),
        ("extract-variable", {"in": "dead", "name": "n2", "snippet": "f(n)"}, "let n2 = f(n); let p = P { a: n2, b: 1 }"),
    ]:
        result, after = run(tool, UNREACHED_EDITS, **arguments)
        assert "refused" not in result and wanted in after, (tool, result, after)
        assert "unverified" not in result and "possiblyAffected" not in result and "includedUnverified" not in result, (tool, result)
    result, after = run_on_tree(process, "move", {"main.rue": UNREACHED_EDITS}, {"name": "f", "to": "other.rue", "makePub": True})
    assert "refused" not in result and "a: other.f(n)" in after["main.rue"] and "unverified" not in result, (result, after)
    result, _ = run("references", UNREACHED_EDITS, commit=False, name="f")
    assert result["count"] == 2 and "unverified" not in result, result

    # What an edit breaks there is refused, whatever the caller allows.
    allowed = {"allowUnreached": True, "allowUnchecked": True}
    assert "main.rue:6:" in errors(edit(UNREACHED_EDITS, body("dead", "{ true }"), **allowed))[0]
    (found,) = errors(edit(UNREACHED_EDITS, {"op": "insert", "after": "main", "source": "fn more() -> i32 { nope(1) }"}, **allowed))
    assert "nope" in found, found

    # An error that was there, in words that the edit changes, and one that the
    # edit makes another of.
    broken = UNREACHED_EDITS + "fn bad() -> P { 3 }\n"
    result, after = run("rename", broken, name="P", newName="Q")
    assert "fn bad() -> Q { 3 }" in after and result["newDiagnostics"] == [] and result["checked"] == "full", result
    result, _ = edit(broken, body("bad", "{ nope(1) }"))
    assert result["refused"] == "unreached" and result["detail"]["unchecked"] == ["bad"], result
    _, after = edit(broken, body("bad", "{ nope(1) }"), allowUnreached=True)
    assert "{ nope(1) }" in after, after
    result, after = edit(broken, body("bad", "{ P { a: 1, b: 2 } }"))
    assert result["checked"] == "full" and "{ P { a: 1, b: 2 } }" in after, result
    # Moved, it is the same one.
    result, after = run_on_tree(process, "move", {"main.rue": broken}, {"name": "bad", "to": "other.rue", "makePub": True})
    assert "refused" not in result and "fn bad() -> main.P { 3 }" in after["other.rue"], (result, after)
    # The same one in a second function is new, of another name or not.
    for module, name in [("main.rue", "worse"), ("other.rue", "bad")]:
        source = "fn {}() -> i32 {{ nope(1) }}".format(name)
        files = {"main.rue": 'const other = @import("other.rue");\nfn bad() -> i32 { nope(1) }\nfn main() -> i32 { other.o() }\n', "other.rue": "pub fn o() -> i32 { 0 }\n"}
        assert len(errors(edit(files, {"op": "insert", "module": module, "source": source}, **allowed))) == 1, module
    # Or where the program reaches the first, and still does.
    files = "fn bad() -> i32 { nope(1) }\nfn main() -> i32 { bad() }\n"
    assert len(errors(edit(files, {"op": "insert", "after": "main", "source": "fn worse() -> i32 { nope(1) }"}, **allowed))) == 1
    # So is one that the program now reaches.
    assert "expected P" in errors(edit(broken, body("main", "{ bad().a }"), **allowed))[0]

    # An error outside functions hides them: what shows when it is mended was
    # there before, and bringing one in is refused.
    hiding = "const N: i32 = true;\nfn bad() -> i32 { nope(1) }\nfn main() -> i32 { N }\n"
    result, after = run("rewrite", hiding, rules=[{"pattern": "true", "template": "7"}], allowUnchecked=True)
    assert after.startswith("const N: i32 = 7;") and result["newDiagnostics"] == [], result
    errors(run("rewrite", after, rules=[{"pattern": "7", "template": "true"}], allowUnchecked=True))
    close(process)


def newtype_spread_tests():
    """introduce-newtype says how the type got to a slot far from the seeds,
    before what went wrong there, and `keep` stops it at a slot."""
    process = server()
    count = itertools.count()
    with tempfile.TemporaryDirectory(prefix="rue-newtype-") as directory:
        def run(files, commit=False, **extra):
            """The result, paths without the directory, and the files after."""
            name = "n{}".format(next(count))
            base = write_program(directory, name, files)
            arguments = {"root": str(base / "main.rue"), "name": "ValueId", "seeds": ["add_value"], "commit": commit, **extra}
            result = program_call(process, name, "introduce-newtype", arguments)
            text = json.dumps(result)
            for prefix in (str(base), os.path.realpath(base)):
                text = text.replace(prefix + "/", "")
            after = {file: (base / file).read_text() for file in files}
            if not commit or "refused" in result:
                assert after == files, (extra, result)
            return json.loads(text), after, base

        def same(files, **extra):
            """Commit it: the program must do what it did."""
            result, after, base = run(files, commit=True, **extra)
            assert result.get("committed") is True and result["newDiagnostics"] == [], (extra, result)
            before = write_program(directory, "{}-before".format(base.name), files)
            expected = compile_and_run(process, base.name + "-before", before / "main.rue")
            assert compile_and_run(process, base.name + "-after", base / "main.rue") == expected, (extra, after)
            return result, after

        # The value ids reach the pool through the slot the links share. There
        # the new type's module would be captured, which is not the cause.
        result, _, _ = run(NEWTYPE_SHARED)
        assert result.get("refused") == "name-taken", result
        assert result["message"].startswith("the type spreads to 3 slots outside value.rue (spread says why); a local"), result
        assert "named `value`" in result["message"], result
        spread = result["detail"]["spread"]
        assert spread["outside"] == 3 and spread["slots"] == {"value.rue": 4, "main.rue": 1, "pool.rue": 2}, spread
        # The slot that caused it first, then the others, nearest first; on the
        # way the slots that could be kept, so no source has to be read.
        assert spread["why"] == [
            "Pool.text_len(id) (pool.rue:4) <- links.rue:6 e.value <- Entry.value <- value.rue:6 id <- member(id) <- main.rue:8 id <- main.rue:7 value.add_value(4) <- add_value",
            "main(id) (main.rue:7) <- main.rue:7 value.add_value(4) <- add_value",
            "Pool.text_len(value) (pool.rue:5) <- pool.rue:5 id <- Pool.text_len(id) <- links.rue:6 e.value <- Entry.value <- value.rue:6 id <- member(id) <- main.rue:8 id <- main.rue:7 value.add_value(4) <- add_value",
        ], spread
        assert spread["more"] == 0, spread
        # Keeping the type it went wrong in would get past it, which is asked:
        # the tool does not know what is in there.
        assert result["message"].endswith('; that is at pool.rue::Pool.text_len(id), reached via ' + spread["why"][0].split(" ", 2)[2] + '; keep it plain only if what is in there is not a ValueId: keep: ["pool.rue::Pool.*"]'), result
        # The one slot that another kind goes into too, with where from.
        assert spread["mixed"] == ["value.rue::Entry.value is reached via <- value.rue:6 id <- member(id) <- main.rue:8 id <- main.rue:7 value.add_value(4) <- add_value and also gets `dest` (links.rue:4) from `7` (main.rue:9); "
                                   'keep it plain only if it is not a ValueId: keep: ["value.rue::Entry.value"], which leaves 3 of 7 slots'], spread

        # Kept where the two kinds meet, the type stays with the value ids.
        result, after = same(NEWTYPE_SHARED, keep=["Entry.value"])
        assert after["pool.rue"] == NEWTYPE_SHARED["pool.rue"] and after["links.rue"] == NEWTYPE_SHARED["links.rue"], after
        assert "pub struct Entry { key: u64, value: u64 }" in after["value.rue"], after
        assert "member(key: u64, id: ValueId) -> Entry { Entry { key: key, value: id.value } }" in after["value.rue"], after
        assert result["kept"] == {"count": 1, "more": 0, "sites": ["value.rue:6:70 `id` (unwrapped into Entry.value)"]}, result
        # A dry run says the same, and what the type spread to, and writes nothing.
        dry = run(NEWTYPE_SHARED, keep=["Entry.value"])[0]
        assert dry["kept"] == result["kept"], dry
        assert dry["spread"]["outside"] == 1 and dry["spread"]["slots"] == {"value.rue": 2, "main.rue": 1}, dry
        # Only a variable holds it in the other file: nothing to stop there.
        assert "advice" not in dry, dry
        # What is kept already stays in the list to paste.
        result = run(NEWTYPE_SHARED, keep=["member(key)"])[0]
        assert result["message"].endswith('keep: ["member(key)","pool.rue::Pool.*"]'), result
        # Its values are wrapped where they come back out into a seed.
        result, after = same(NEWTYPE_SHARED, keep=["Entry.value"], seeds=["add_value", "scalar(id)"])
        assert "value.scalar(value.ValueId { value: entry.value })" in after["main.rue"], after
        assert "main.rue:10:27 `entry.value` (wrapped from Entry.value)" in result["kept"]["sites"], result

        # A type, a glob, a file, and a glob in a file keep the pool plain.
        for keep in (["Pool"], ["Pool.*"], ["pool.rue"], ["pool.rue::*"], ["Pool.text_len(id)"], ["*.text_len*"], '["Pool.*"]'):
            result, after = same(NEWTYPE_SHARED, keep=keep)
            assert after["pool.rue"] == NEWTYPE_SHARED["pool.rue"], (keep, after)
            assert "strings.text_len(e.value.value)" in after["links.rue"], (keep, after)
            assert "value: value.ValueId { value: dest }" in after["links.rue"], (keep, after)
            assert "value: ValueId }" in after["value.rue"], (keep, after)
        # A function's name is its result, not what is in it.
        assert run(NEWTYPE_SHARED, keep=["Pool.text_len"])[0].get("refused") == "name-taken"
        # A glob passes over the seed, and everything else is kept.
        result, after = same(NEWTYPE_SHARED, keep=["*"])
        assert "let id = value.add_value(4).value;" in after["main.rue"] and result["retyped"] == 1, (result, after)
        assert "spread" not in result, result
        # One that nothing reaches is said to have stopped nothing.
        result, _ = same(NEWTYPE_SHARED, keep=["Entry.value", "Pool.*"])
        assert result["kept"]["stoppedNothing"] == ["Pool.*"], result

        # Refusals: a name of nothing, and the seed itself.
        for keep, message in [(["Entry.nope"], "keep: nothing is called `Entry.nope`"), (["add_value"], "keep: `add_value` is a seed"),
                              (["value.rue::add_value"], "is a seed"), (["pool.rue::Entry.value"], "nothing is called")]:
            result = run(NEWTYPE_SHARED, keep=keep)[0]
            assert result.get("refused") == "bad-arguments" and message in result["message"], (keep, result)

        # A kept variable passed inout to a retyped parameter has no
        # conversion: the site is named, with the parameter to keep too.
        files = {**NEWTYPE_SHARED,
                 "value.rue": NEWTYPE_SHARED["value.rue"] + "\npub fn put(inout at: u64, id: u64) { at = id; }\n",
                 "main.rue": NEWTYPE_SHARED["main.rue"].replace("let entry = value.member(1, id);", "let mut entry = value.member(1, id);\n    value.put(inout entry.value, id);")}
        result = run(files, keep=["Entry.value"])[0]
        assert result.get("refused") == "needs-decision", result
        assert [(row[0], row[2], row[3]) for row in decision_rows(result)] == [
            (9, "entry.value", "`Entry.value`, which is kept plain, is passed inout to a retyped parameter, which cannot be converted; keep `put(at)` too")], result
        assert result["detail"]["spread"]["why"][0].startswith("put(at) (value.rue:10) <- value.rue:10 id <- put(id) <- main.rue:9 id <- "), result
        result, after = same(files, keep=["Entry.value", "put(at)"])
        assert "put(inout at: u64, id: ValueId) { at = id.value; }" in after["value.rue"], after
        # The other way round, the place inside the retyped field is passed.
        result, after = same(files, keep=["Pool.*", "put(*)"])
        assert "value.put(inout entry.value.value, id.value);" in after["main.rue"], after

        # A shorthand initializer is followed: both its ends are retyped, or
        # it is written out.
        files = {**NEWTYPE_SHARED, "value.rue": NEWTYPE_SHARED["value.rue"].replace("(key: u64, id: u64) -> Entry { Entry { key: key, value: id } }", "(key: u64, value: u64) -> Entry { Entry { key, value } }")}
        result, after = same(files, keep=["Pool.*"])
        assert "member(key: u64, value: ValueId) -> Entry { Entry { key, value } }" in after["value.rue"], after
        result, after = same(files, keep=["Entry.value"])
        assert "-> Entry { Entry { key, value: value.value } }" in after["value.rue"], after

        # Many slots: the chains are bounded, and so is each one.
        calls = "".join("pub fn f{0}(id: u64) -> u64 {{ f{1}(id) }}\n".format(i, i + 1) for i in range(30))
        files = {"main.rue": 'const a = @import("a.rue");\nconst b = @import("b.rue");\n\nfn main() -> i32 { @intCast(b.f0(a.add_value(4))) }\n',
                 "a.rue": "pub fn add_value(n: u64) -> u64 { n * 2 }\n", "b.rue": calls + "pub fn f30(id: u64) -> u64 { id + 1 }\n"}
        dry = run(files)[0]
        # However far, nothing else goes into any of them: nothing to ask.
        assert "advice" not in dry and "mixed" not in dry["spread"], dry
        spread = dry["spread"]
        mixed = {**files, "main.rue": files["main.rue"].replace("a.add_value(4))", "a.add_value(4)) + b.f28(0) + b.f22(5) + b.f23(w()) + b.f20(NINE) + b.f25(a.add_value(1)) + b.f25(m(2)) + b.f28(0) + b.f28(0) + b.f29(18446744073709551615) + k(1)").replace("fn main", "const NINE: u64 = 9;\nfn m(x: u64) -> u64 { let y = x * 2; let z = y; n(z) }\nfn n(x: u64) -> u64 { x }\nfn w() -> u64 { let l: [u64; 2] = [3, 4]; let q = l[0]; q }\nfn k(x: u64) -> u64 { let y = x + 1; b.f7(y) + y }\nfn main"),
                 "a.rue": "pub fn add_value(n: u64) -> u64 { if n == 77 { return 5; } n * 2 }\n"}
        asked = run(mixed)[0]
        # What is worked out first, then a number, then what is used for other
        # things too; the number that stands for none is no other kind, nor
        # is one that a seed holds, nor what nothing is known of.
        assert list(asked)[0] == "advice" and asked["advice"][:1] == asked["spread"]["mixed"][:1], asked
        assert ["{} and also gets{}".format(row.split(" ")[0], row.split("and also gets")[1].split(";")[0]) for row in asked["spread"]["mixed"]] == [
            "b.rue::f25(id) and also gets `m(2)` (main.rue:9) from `x * 2` (main.rue:5)", "b.rue::f7(id) and also gets `y` (main.rue:8) from `x + 1` (main.rue:8)", "b.rue::f20(id) and also gets `NINE` (main.rue:9)"], asked["spread"]
        # The clearest comes before the nearest, and a value that `constants`
        # names is one of the type's own.
        fewer = {**mixed, "main.rue": mixed["main.rue"].replace("b.f20(NINE)", "b.f25(NINE)").replace(" + b.f25(m(2))", "")}
        for named, wanted in [({}, ["b.rue::f7(id)", "b.rue::f25(id)"]), ({"constants": {"9": "NINE_ID"}}, ["b.rue::f7(id)"])]:
            asked = run(fewer, **named)[0]
            assert [row.split(" ")[0] for row in asked["spread"]["mixed"]] == wanted, asked
        # Once something is kept, how far the rest goes is the caller's choice.
        kept = run(mixed, keep=["b.rue::f9(id)"])[0]
        assert not any("keep it plain" in row for row in kept.get("advice", [])) and kept["spread"]["mixed"], kept
        assert spread["outside"] == 31 and len(spread["why"]) == 12 and spread["more"] == 19, spread
        assert spread["why"][0] == "f0(id) (b.rue:1) <- main.rue:4 a.add_value(4) <- add_value", spread
        assert " … 6 more … <- " in spread["why"][11], spread
        result, after = same(files, keep=["b.rue"])
        assert after["b.rue"] == files["b.rue"] and "b.f0(a.add_value(4).value)" in after["main.rue"], after
    close(process)


def codemod_tests():
    """rue-tool run: a codemod written in Rue, on a private copy, dry run
    unless --commit and it exits 0."""
    with tempfile.TemporaryDirectory(prefix="rue-codemod-") as directory:
        base = pathlib.Path(directory)
        scripts = base / "scripts"
        scripts.mkdir()
        for name, text in {"rename.rue": CODEMOD_RENAME, "queries.rue": CODEMOD_QUERIES,
                           "direct.rue": CODEMOD_DIRECT,
                           "broken.rue": "fn main() -> i32 { nope }\n"}.items():
            (scripts / name).write_text(text)

        def program(name):
            write_program(directory, name, {"app/main.rue": CODEMOD_MAIN, "app/lib.rue": CODEMOD_LIB})
            return name + "/app/main.rue"

        def files(name):
            return {path.name: path.read_text() for path in (base / name / "app").iterdir()}

        def run(script, root, *extra, arguments=()):
            command = ["run", "scripts/" + script, "--root", root] + list(extra)
            if arguments:
                command += ["--"] + list(arguments)
            return cli(command, cwd=directory)

        # A dry run: the codemod's edit is checked and reported, nothing written.
        root = program("dry")
        before = files("dry")
        status, output, error = run("rename.rue", root)
        assert status == 0 and output["ok"] and not output["committed"], (output, error)
        assert output["files"]["count"] == 2 and files("dry") == before, output
        assert "sites: 3" in error and "plain output" in error and "plain output" in output["output"], error
        assert output["behaviourMayChange"] is True, output

        # --commit writes once the codemod exits 0, and the program compiles.
        root = program("commit")
        status, output, error = run("rename.rue", root, "--commit")
        assert status == 0 and output["committed"], (output, error)
        now = files("commit")
        assert "lib.uno()" in now["main.rue"] and "fn uno" in now["lib.rue"] and "uno() + 1" in now["lib.rue"], now
        status, checked, _ = cli(["check", "--root", root], cwd=directory)
        assert checked["success"], checked

        # A codemod that exits non-zero writes nothing, even with --commit.
        root = program("fails")
        before = files("fails")
        status, output, error = run("rename.rue", root, "--commit", arguments=["fail"])
        assert status == 1 and not output["ok"] and output["exitCode"] == 3, output
        assert files("fails") == before

        # Answers the codemod judges itself; the refused edit changes nothing.
        root = program("queries")
        status, output, error = run("queries.rue", root, "--commit")
        assert status == 0 and output["ok"] and output["refusedCalls"] == 1, (output, error)
        assert output["files"]["count"] == 0

        # Direct writes are checked at the end: a good one is reported, a
        # broken one is refused.
        root = program("direct")
        status, output, error = run("direct.rue", root, "--commit")
        assert status == 0 and output["committed"] and output["writtenDirectly"], (output, error)
        root = program("direct-bad")
        before = files("direct-bad")
        (scripts / "direct_bad.rue").write_text(CODEMOD_DIRECT.replace("direct/app", "direct-bad/app"))
        status, output, error = run("direct_bad.rue", root, "--commit", arguments=["fn broken( {"])
        assert status == 1 and not output["ok"] and "check" in output, (output, error)
        assert files("direct-bad") == before

        # A module the codemod wrote itself and imported is committed with
        # the rest; output without a newline does not hide a request.
        (scripts / "new_file.rue").write_text(CODEMOD_NEW_FILE)
        root = program("newfile")
        status, output, error = run("new_file.rue", root, "--commit")
        assert status == 0 and output["committed"], (output, error)
        assert "newfile/app/extra.rue" in output["files"]["names"], output
        assert (base / "newfile" / "app" / "extra.rue").exists() and "working... " in error, error
        status, checked, _ = cli(["check", "--root", root], cwd=directory)
        assert checked["success"], checked

        # A codemod that does not compile never runs.
        status, output, error = run("broken.rue", program("broken"))
        assert status == 1 and output["refused"] == "codemod-does-not-compile", output
        assert "nope" in output["diagnostics"] and "scripts/broken.rue:1" in output["diagnostics"], output

        # Usage errors.
        status, _, error = cli(["run", "scripts/rename.rue"], cwd=directory)
        assert status == 2 and "--root" in error, error

        # The shipped examples, written out by codemod-lib, run as documented.
        status, _, _ = cli(["codemod-lib", str(base / "lib")], cwd=directory)
        assert status == 0 and (base / "lib" / "codemod" / "_codemod.rue").exists()
        examples = base / "lib" / "examples"
        root = program("family")
        status, output, error = cli(["run", str(examples / "rename_family.rue"), "--root", root, "--commit",
                                     "--", "tw", "zw"], cwd=directory)
        assert status == 0 and output["committed"], (output, error)
        assert "fn zwo" in files("family")["lib.rue"] and "lib.zwo()" in files("family")["main.rue"], files("family")
        root = program("dead")
        status, output, error = cli(["run", str(examples / "remove_dead_code.rue"), "--root", root, "--commit",
                                     "--", "dead_*"], cwd=directory)
        assert status == 0 and output["committed"], (output, error)
        assert "dead_a" not in files("dead")["lib.rue"] and "fn two" in files("dead")["lib.rue"], files("dead")
        root = program("encapsulate")
        (base / "encapsulate" / "app" / "use.rue").write_text("")
        status, output, error = cli(["run", str(examples / "encapsulate_field.rue"), "--root", root,
                                     "--", "Point.x", "x_value"], cwd=directory)
        # Point is read only in its own module: nothing to do, nothing changes.
        assert status == 0 and output["files"]["count"] == 0 and "nothing to do" in error, (output, error)
        write_program(directory, "getter", {
            "app/main.rue": 'const shapes = @import("shapes.rue");\n\nfn main() -> i32 {\n'
                            '    let mut b = shapes.Box { n: 1 };\n    b.n = 2;\n    b.n + shapes.twice(borrow b)\n}\n',
            "app/shapes.rue": "pub struct Box {\n    n: i32,\n}\n\npub fn twice(borrow b: Box) -> i32 { b.n * 2 }\n"})
        status, output, error = cli(["run", str(examples / "encapsulate_field.rue"), "--root", "getter/app/main.rue",
                                     "--commit", "--", "Box.n", "value"], cwd=directory)
        assert status == 0 and output["committed"], (output, error)
        main = (base / "getter" / "app" / "main.rue").read_text()
        shapes = (base / "getter" / "app" / "shapes.rue").read_text()
        # The read outside the module calls the getter; the write and the
        # module's own read keep the field.
        assert "b.value() + shapes" in main and "b.n = 2" in main and "b.n * 2" in shapes, (main, shapes)
        assert "fn value(borrow self) -> i32 { self.n }" in shapes, shapes


def program_output(files, *options, errors=False):
    """What a program prints, and its exit code; with `errors`, also what stopped it."""
    files = files if isinstance(files, dict) else {"main.rue": files}
    with tempfile.TemporaryDirectory() as directory:
        base = pathlib.Path(directory)
        for name, text in files.items():
            (base / name).parent.mkdir(parents=True, exist_ok=True)
            (base / name).write_bytes(text.encode())
        built = subprocess.run([os.environ["RUE_BINARY"], *options, "main.rue", str(base / "out")], cwd=base, capture_output=True, text=True)
        assert built.returncode == 0, (files, built.stderr)
        done = subprocess.run([str(base / "out")], capture_output=True, text=True, timeout=60)
        return (done.stdout, done.returncode, done.stderr) if errors else (done.stdout, done.returncode)


def refactored(process, tool, files, arguments):
    """Commit a refactoring that must leave what the program prints alone: the result and the files."""
    result, after = run_on_files(process, tool, files, arguments)
    assert "refused" not in result, (arguments, result)
    assert program_output(files) == program_output(after), (arguments, after)
    return result, after


# A value that says when it is made and dropped.
GUARD = """struct G { x: i32 }
drop fn G(self) { @dbg(self.x); }
fn make(x: i32) -> G { @dbg(100 + x); G { x } }
fn eat(g: G) -> i32 { g.x }
fn peek(borrow g: G) -> i32 { g.x }
"""


IMPACT = {"main.rue":"""const m = @import("m.rue");
const Car = m.Car;
const other = m.cost;

fn total(borrow c: Car, n: i32) -> i32 { m.cost(borrow c) * n + c.fuel }
fn refuel(inout c: m.Car) { c.fuel = m.LIMIT; }
fn unused(borrow c: Car) -> i32 { m.cost(borrow c) }
fn name(s: m.Shape) -> i32 {
    match s { m.Shape.Round(r) => r, m.Shape.Flat => 0 }
}
fn kind(s: m.Shape) -> i32 { match s { m.Shape.Flat => 1, _ => 2 } }
fn main() -> i32 {
    let l = @import("m.rue");
    let mut c = Car { fuel: 1, id: 2 };
    refuel(inout c);
    let d = m.Car { fuel: c.fuel, id: c.id };
    name(m.Shape.Flat) + kind(l.Shape.Round(1)) + total(borrow d, 2) + other(borrow c) + d.twice() + m.Car.new(3).id
}

test "totals" { let c = Car.new(1); @assert_eq(total(borrow c, 1), 0); }
test "shape" { @assert_eq(name(m.Shape.Flat), 0); }
""","m.rue":"""pub const LIMIT: i32 = 9;
// A car.
pub struct Car {
    fuel: i32,
    id: i32,

    fn new(id: i32) -> Self { Self { fuel: 0, id: id } }
    fn twice(borrow self) -> i32 { cost(borrow self) * 2 }
}
pub struct Garage { first: Car }
pub enum Shape { Round(i32), Flat }
pub fn cost(borrow c: Car) -> i32 { c.id + LIMIT }
"""}


CHANGED = """struct Pos { x: i32, y: i32,
    fn bump(inout self) { self.x += 1; }
    fn look(borrow self) -> i32 { self.y }
}
fn Box(comptime T: type) -> type {
    struct { v: T, fn set(inout self, v: T) { self.v = v; } fn get(borrow self) -> i32 { 1 } }
}
const Ints = Box(i32);
struct E { n: i32, pos: Pos, cells: [i32; 2], box: Ints,
    fn touch(inout self) { self.n += 1; }
}
fn put(inout x: i32) { x = 5; }
fn main() -> i32 {
    let p = Pos { x: 1, y: 2 };
    let mut e = E { n: 1, pos: p, cells: [1, 2], box: Ints { v: 1 } };
    e.touch();
    e.n <<= 1;
    e.n = 3;
    put(inout e.n);
    e.pos.x = 4;
    e.pos.x -= 1;
    e.pos.bump();
    e.pos.look();
    put(inout (e.pos.x));
    e.cells[0] = 4;
    e.cells[1] *= 4;
    checked { let q = @raw_mut(e.n); };
    e.box.set(4);
    e.n + e.pos.y + e.box.get()
}
"""


def impact_tests():
    """impact: a declaration's source, uses by role and tests, in one call."""
    process = server()

    def ask(files, name, tool="impact", **extra):
        files = files if isinstance(files, dict) else {"main.rue": files}
        with tempfile.TemporaryDirectory() as directory:
            base = pathlib.Path(directory).resolve()
            for path, text in files.items():
                (base / path).write_text(text)
            result, _ = handle_call(process, tool, {"root": str(base / "main.rue"), "name": name, **extra})
            return json.loads(json.dumps(result).replace(f"{base}/", ""))

    def one(name, **extra):
        (entry,) = ask(IMPACT, name, **extra)["names"]
        return entry

    def places(entry, role):
        group = entry.get(role, {"rows": [], "count": 0})
        assert group["count"] >= len(group["rows"]), group
        return [row.split(": ")[0] for row in group["rows"]]

    # A struct: literals by Self, its name and another name for it, and what
    # one copies; who takes and holds it; its fields.
    car = one("m.rue::Car")
    assert car["kind"] == "struct" and car["at"] == "m.rue:3" and car["source"].startswith("// A car.\npub struct Car {"), car
    assert places(car, "literals") == ["m.rue:7 Car.new", "main.rue:14 main", "main.rue:16 main"], car
    assert [("[copies 2 fields of c]" in row) for row in car["literals"]["rows"]] == [False, False, True], car
    assert places(car, "takes") == ["m.rue:12 cost", "main.rue:5 total", "main.rue:6 refuel", "main.rue:7 unused"], car
    assert places(car, "holds") == ["m.rue:10 Garage"] and car["methods"] == ["new", "twice"], car
    assert places(car, "members") == ["main.rue:17 main", "main.rue:20 test totals"], car
    assert car["fields"] == {"fuel": "2 reads, 1 write", "id": "3 reads"} and car["alsoNamed"] == ["main.rue::Car"], car
    assert car["tests"] == {"count": 1, "nearest": ["main.rue::test totals"]}, car
    # `Self` in a signature: what `new` returns, not what `twice` borrows.
    assert places(car, "returns") == ["m.rue:7 Car.new"], car
    written = "struct S { n: i32,\n  fn a(borrow self, o: Self) -> Self { o }\n  fn b() -> i32 { let s: Self = Self { n: 1 }; s.n }\n  fn c() -> Option(Self) { Option(Self).None }\n}\nconst Option = @import(\"std\").option.Option;\nfn main() -> i32 { S.b() }\n"
    own = ask(written, "S")["names"][0]
    assert (places(own, "takes"), places(own, "returns")) == (["main.rue:2 S.a"], ["main.rue:2 S.a", "main.rue:4 S.c"]), own
    assert places(own, "mentions")[0] == "main.rue:3 S.b" and own["mentions"]["rows"][0].endswith("}") and own["mentions"]["rows"][1].endswith("None }"), own
    # A generic method that nothing calls is the one kind not checked.
    generic = written.replace("fn c()", "fn c(comptime T: type)")
    assert ask(generic, "S")["names"][0]["mentions"]["rows"][1].endswith("[not checked]")
    # `Self` in a type written inside another is not the outer one.
    nested = "struct S { n: i32,\n  fn mk(comptime T: type) -> type { struct { v: T, fn b(v: T) -> Self { Self { v: v } } } }\n  fn c() -> Self { Self { n: 1 } }\n}\nfn main() -> i32 { S.c().n }\n"
    assert places(ask(nested, "S")["names"][0], "returns") == ["main.rue:3 S.c"]
    # Another name for a type beside it only points at it.
    assert ask(IMPACT, ["Car"])["names"][-1] == {"name": "main.rue::Car", "at": "main.rue:2", "sameAs": "m.rue::Car"}
    assert [entry["name"] for entry in ask(IMPACT, ["main.rue::Car", "m.rue::Car"], role="takes")["names"]] == ["main.rue::Car", "m.rue::Car"]
    assert places(one("main.rue::Car"), "uses") == ["main.rue:5 total", "main.rue:7 unused", "main.rue:14 main", "main.rue:20 test totals"]

    # A function: callers by a module, another name and its own file, and one
    # that no root reaches, which is checked as they are; a method, an associated function.
    cost = one("cost")
    assert places(cost, "callers") == ["m.rue:8 Car.twice", "main.rue:5 total", "main.rue:7 unused", "main.rue:17 main"], cost
    assert [row.endswith("[not checked]") for row in cost["callers"]["rows"]] == [False, False, False, False], cost
    assert cost["alsoNamed"] == ["other"] and cost["tests"]["nearest"] == ["main.rue::test totals"] and "calls" not in cost, cost
    twice = one("Car.twice")
    assert places(twice, "callers") == ["main.rue:17 main"] and twice["calls"] == ["cost"] and "tests" not in twice, twice
    assert places(one("Car.new"), "callers") == ["main.rue:17 main", "main.rue:20 test totals"]
    assert "unused" not in one("main") and one("unused")["unused"] is True
    value = "fn f() -> i32 { 1 }\nfn run(g: fn() -> i32) -> i32 { g() }\nfn main() -> i32 { run(f) }\n"
    assert places(ask(value, "f")["names"][0], "values") == ["main.rue:3 main"]

    # What writes a field: `+=`, which reads it too, a part of it, and what
    # it is lent to. `references` says the same.
    def used(name):
        entry = ask(CHANGED, name, limit=30)["names"][0]
        rows = {role: [(row.split(" ")[0].split(":")[1], row.partition(" [")[2]) for row in entry.get(role, {"rows": []})["rows"]] for role in ("writes", "reads")}
        result = ask(CHANGED, name, tool="references")
        assert "inexact" not in result["coverage"], result
        return rows["writes"], [line for line, _ in rows["reads"]], [(str(row[0]), row[4]) for found in result["sites"].values() for row in found if row[4] not in ("init", "read")]

    part, lent = "a part of it]", "lent inout: may write]"
    assert used("E.n") == (
        [("10", ""), ("17", ""), ("18", ""), ("19", lent), ("27", lent)],
        ["10", "17", "29"],
        [("10", "update"), ("17", "update"), ("18", "write"), ("19", "inout"), ("27", "inout")],
    ), used("E.n")
    assert used("E.pos") == (
        [("20", part), ("21", part), ("22", lent), ("24", lent)],
        ["21", "23", "29"],
        [("20", "part"), ("21", "part"), ("22", "inout"), ("24", "inout")],
    ), used("E.pos")
    assert used("Pos.x")[0] == [("2", ""), ("20", ""), ("21", ""), ("24", lent)], used("Pos.x")
    assert used("E.cells") == ([("25", part), ("26", part)], ["26"], [("25", "part"), ("26", "part")]), used("E.cells")
    # A method of a type that a function builds.
    assert used("E.box")[0] == [("28", lent)], used("E.box")
    assert ask(CHANGED, "E")["names"][0]["fields"] == {"n": "3 reads, 5 writes", "pos": "3 reads, 4 writes", "cells": "1 read, 2 writes", "box": "1 read, 1 write"}

    # A field, a constant, an enum, a variant and a module.
    fuel = one("Car.fuel")
    assert (places(fuel, "writes"), places(fuel, "reads")) == (["main.rue:6 refuel"], ["main.rue:5 total", "main.rue:16 main"]), fuel
    assert places(fuel, "inits") == places(car, "literals"), fuel
    limit = one("LIMIT")
    assert places(limit, "uses") == ["m.rue:12 cost", "main.rue:6 refuel"] and limit["tests"]["count"] == 1, limit
    shape = one("Shape")
    assert places(shape, "matches") == ["main.rue:9 name", "main.rue:11 kind"] and shape["builds"] == {"count": 3}, shape
    assert [row.endswith("[has an arm for the rest]") for row in shape["matches"]["rows"]] == [False, True], shape
    assert shape["variants"] == {"Round": "1 build, 1 arm", "Flat": "2 builds, 2 arms"} and "mentions" not in shape, shape
    assert places(one("Shape.Flat"), "builds") == ["main.rue:17 main", "main.rue:21 test shape"]
    assert places(one("Shape", role="builds"), "builds") == ["main.rue:17 main"] * 2 + ["main.rue:21 test shape"]
    assert one("m")["uses"]["count"] > 8

    # Several names, one of them not there, one that means two things.
    result = ask(IMPACT, ["refuel", "nowhere", "total", "refuel"])
    assert [entry["name"] for entry in result["names"]] == ["refuel", "total"], result
    assert [(row["name"], row["refused"]) for row in result["notShown"]] == [("nowhere", "not-found")], result
    assert ask(IMPACT, "nowhere")["refused"] == "not-found"
    # A name that means a few things is answered for each, one that means
    # many is to be qualified.
    for count in [4, 5]:
        files = {f"m{n}.rue": f"pub fn f() -> i32 {{ {n} }}\n" for n in range(count)}
        files["main.rue"] = "".join(f'const m{n} = @import("m{n}.rue");\n' for n in range(count)) + "fn main() -> i32 { " + " + ".join(f"m{n}.f()" for n in range(count)) + " }\n"
        result = ask(files, "f")
        if count == 4:
            assert [entry["name"] for entry in result["names"]] == [f"m{n}.rue::f" for n in range(4)], result
        else:
            assert result["refused"] == "ambiguous" and len(result["detail"]) == 5, result
    for bad in [{"name": "c*"}, {"name": "cost", "offset": 2}, {"name": ["cost"] * 21}]:
        assert ask(IMPACT, **bad)["refused"] == "bad-arguments", bad

    # Many uses: the same line once, the rest counted, and a group by pages.
    many = "fn f(n: i32) -> i32 { n }\n"
    many += "".join(f"fn a{n}() -> i32 {{\n    f(1)\n}}\nfn b{n}() -> i32 {{\n    f({n + 2})\n}}\n" for n in range(30))
    many += "fn main() -> i32 { " + " + ".join(f"a{n}() + b{n}()" for n in range(30)) + " }\n"
    result = ask(many, "f")
    callers = result["names"][0]["callers"]
    assert callers["count"] == 60 and len(callers["rows"]) == 8 and callers["more"] == 23, callers
    # The same line somewhere else says where.
    assert callers["rows"][0] == "main.rue:3 a0: f(1) (also :9 a1, :15 a2, :21 a3 and 26 more)" and "next" not in callers and "role" in result["hint"], result
    far = {"m.rue": "pub fn g() -> i32 { 1 }\npub fn h() -> i32 {\n    g()\n}\n", "main.rue": 'const m = @import("m.rue");\nconst g = m.g;\nfn main() -> i32 {\n    let a = m.h();\n    g()\n}\nfn other() -> i32 {\n    g();\n    g();\n    g()\n}\n'}
    result = ask(far, "m.rue::g")
    assert result["names"][0]["callers"]["rows"] == ["m.rue:3 h: g() (also main.rue:5 main, main.rue:10 other)", "main.rue:8 other: g(); (also :9)"] and "hint" not in result, result
    far["main.rue"] = far["main.rue"].replace("other()", "other(comptime T: type)")
    result = ask(far, "m.rue::g")
    assert result["names"][0]["callers"]["rows"] == ["m.rue:3 h: g() (also main.rue:5 main)", "main.rue:8 other: g(); [not checked] (also :9)", "main.rue:10 other: g() [not checked]"] and "hint" not in result, result
    seen, at = [], 0
    while at is not None:
        page = ask(many, "f", role="callers", offset=at, limit=25)["names"][0]
        assert set(page) == {"name", "callers"}, page
        seen += places(page, "callers")
        at = page["callers"].get("next")
    assert len(seen) == 60 and len(set(seen)) == 60, seen
    twice = ask("fn f() -> i32 { 1 }\nfn main() -> i32 { f() + f() }\n", "f")["names"][0]
    assert twice["callers"]["rows"] == ["main.rue:2 main: fn main() -> i32 { f() + f() } (2 times)"] and "more" not in twice["callers"], twice
    # So do the tests.
    tested = "fn f() -> i32 { 1 }\nfn main() -> i32 { f() }\n" + "".join(f'test "t{n}" {{ f(); }}\n' for n in range(30))
    result = ask(tested, "f")
    assert result["names"][0]["tests"]["more"] == 22 and "next" not in result["names"][0]["tests"] and "role" in result["hint"], result
    seen, at = [], 0
    while at is not None:
        (page,) = ask(tested, "f", role="tests", offset=at, limit=13)["names"]
        assert set(page) == {"name", "tests"} and page["tests"]["count"] == 30, page
        seen += page["tests"]["nearest"]
        at = page["tests"].get("next")
    assert len(set(seen)) == len(seen) == 30, seen
    # A member of a type that a function builds: found, and its uses are those
    # of its name that the compiler did not resolve.
    inner = ask(BUILT, "Box.get")["names"][0]
    assert inner["name"] == "Box.get" and inner["at"] == "main.rue:4" and inner["kind"] == "method" and inner["source"].startswith("fn get("), inner
    assert places(inner, "unverified") == ["main.rue:7 main"] and "a function builds" in inner["note"] and "tests" not in inner and "unused" not in inner, inner
    assert places(ask(BUILT, "main.rue::Box.v", role="unverified")["names"][0], "unverified") == ["main.rue:7 main"]
    assert ask(BUILT, "Box.nothing")["refused"] == "not-found"
    # Not those that are another type's.
    other = BUILT.replace("fn main", "struct O { v: i32, fn get(borrow self, k: i32) -> i32 { self.v } }\nfn also() -> i32 { let o = O { v: 1 }; o.get(1) }\nfn main").replace("b.get(3) }", "b.get(3) + also() }")
    assert places(ask(other, "Box.get")["names"][0], "unverified") == ["main.rue:9 main"]
    assert places(ask(other, "Box.v")["names"][0], "unverified") == ["main.rue:9 main"]
    # Bounded whatever is asked for.
    wide = "fn f(n: i32) -> i32 { n }\n" + "".join(f"fn {'long' * 12}{n}() -> i32 {{\n    f({n}) // {'x' * 300}\n}}\n" for n in range(400)) + "fn main() -> i32 { f(1) }\n"
    result = ask(wide, "f", role="callers", limit=200)
    assert len(json.dumps(result)) < 24_000 and result["names"][0]["callers"]["next"] < 200, len(json.dumps(result))
    long = "fn f() -> i32 {\n" + "    // filler\n" * 400 + "    0\n}\nfn main() -> i32 { f() }\n"
    entry = ask(long, "f")["names"][0]
    assert len(entry["source"]) <= 1200 and entry["source"].endswith("\n") and entry["sourceMore"].startswith("lines "), entry
    # A program with errors is still answered, and says so.
    broken = ask({**IMPACT, "main.rue": IMPACT["main.rue"].replace("c.fuel = m.LIMIT", "c.fuel = nothing")}, "cost")
    assert "compile errors" in broken["warning"] and broken["names"][0]["callers"]["count"] == 4, broken
    process.stdin.close()
    assert process.wait(timeout=30) == 0

    # A step of a script that only reads, and a command.
    with tempfile.TemporaryDirectory() as directory:
        base = pathlib.Path(directory)
        for path, text in IMPACT.items():
            (base / path).write_text(text)
        binary = os.environ["RUE_MCP_BINARY"]
        done = subprocess.run([binary, "script", "-", "--root", "main.rue"], input='{"tool": "impact", "name": ["cost", "LIMIT"]}', cwd=base, capture_output=True, text=True)
        step = json.loads(done.stdout)["steps"][0]
        assert done.returncode == 0 and len((step.get("result") or step)["names"]) == 2, done
        done = subprocess.run([binary, "impact", "--root", "main.rue", "--name", "cost"], cwd=base, capture_output=True, text=True)
        assert json.loads(done.stdout)["names"][0]["callers"]["count"] == 4, done


BUILT = """fn Box(comptime T: type) -> type {
    struct {
        v: T,
        fn get(borrow self, k: i32) -> i32 { let z = k * 2; z + 1 }
    }
}
fn main() -> i32 { let B = Box(i32); let b = B { v: 4 }; b.get(3) }
"""
LENT = """const std = @import("std");
const Row = std.arraybuf.ArrayBuf(i32);
struct R { xs: std.arraybuf.ArrayBuf(Row) }
fn next(inout i: u64) -> u64 { i += 1; i - 1 }
fn show(borrow xs: Row) {
    let mut h: u64 = 0;
    while h < xs.len() { @dbg(xs.get_or(h, 0)); h += 1; }
}
fn main() -> i32 {
    let mut r = R { xs: std.arraybuf.ArrayBuf(Row).new() };
    let mut a = Row.new();
    a.push(4);
    a.push(5);
    r.xs.push(a);
    let mut i: u64 = 0;
    show(borrow r.xs.get_ref(KEY));
    next(inout i);
    0
}
"""


def extract_function_tests():
    """extract-function: what moves, how the locals reach it and what it gives."""
    process = server()

    def extract(source, inside, part, **extra):
        return refactored(process, "extract-function", source, {"in": inside, "name": "part", **part, **extra})

    def refused(source, inside, part, reason, **extra):
        result, _ = run_on_files(process, "extract-function", source, {"in": inside, "name": "part", **part, **extra})
        return refused_as(result, reason)

    def snippet(text):
        return {"snippet": text}

    # An expression, statements by snippet, by ends and by lines.
    source = """fn main() -> i32 {
    let a = 3;
    let b = a + 1; // one more
    @dbg(b);
    a * b
}
"""
    result, after = extract(source, "main", snippet("a * b"))
    assert result["signature"] == "fn part(a: i32, b: i32) -> i32" and result["call"] == "part(a, b)", result
    assert result["function"] == "part" and result["behaviourMayChange"] is False, result
    assert after == source.replace("    a * b\n}\n", "    part(a, b)\n}\n\nfn part(a: i32, b: i32) -> i32 {\n    a * b\n}\n"), after
    wanted = None
    for part in [snippet("let b = a + 1; // one more\n @dbg(b);"), {"from": "let b", "to": "@dbg(b);"}, {"lines": [3, 4]}]:
        result, after = extract(source, "main", part)
        wanted = wanted or after
        assert after == wanted, after
        assert "    let b = part(a);\n    a * b\n" in after, after
        assert "fn part(a: i32) -> i32 {\n    let b = a + 1; // one more\n    @dbg(b);\n    b\n}\n" in after, after
    # A dry run says the same and writes nothing.
    result, _ = run_on_files(process, "extract-function", source, {"in": "main", "name": "part", "lines": [3, 4]}, commit=False)
    assert result["call"] == "let b = part(a);" and result["checked"] == "full" and result["committed"] is False, result

    # Words in a comment or a string are not the code a snippet names.
    said = """fn main() -> i32 {
    let a = 3;
    // a + 1
    @assert(a > 1, "a + 1");
    @dbg(a + 1); // a + 1
    a + 2
}
"""
    result, after = extract(said, "main", snippet("a + 1"))
    assert after.startswith(said.replace("@dbg(a + 1)", "@dbg(part(a))")), after
    for old, new, reason, words in [("@dbg(a + 1)", "@dbg(a)", "no-match", "not in the code"), ("a + 2", "a + 1", "ambiguous", "more of the code around it")]:
        result, _ = run_on_files(process, "extract-function", said.replace(old, new), {"in": "main", "name": "part", "snippet": "a + 1"})
        assert result.get("refused") == reason and words in result["message"] and "count" not in result["message"], result
    # A comment left out of a snippet is no difference.
    for part in ["let b = a + 1;\n @dbg(b);", "let b = a + 1; // one more\n @dbg(b);"]:
        assert "    let b = a + 1; // one more\n    @dbg(b);\n    b\n}\n" in extract(source, "main", snippet(part))[1]
    # A value that starts with a block is a value in the new function too.
    for body in ["{ let q = a * 2; q } + a", "if a > 2 { 1 } else { 0 } + a", "match a { 3 => 1, _ => 0 } - a"]:
        source_of = f"fn main() -> i32 {{\n    let a = 3;\n    let k = {body};\n    k\n}}\n"
        result, after = extract(source_of, "main", snippet(body))
        assert f"    ({body})\n" in after and "let k = part(a);" in after, after
        result, after = extract(source_of, "main", {"lines": [3, 3]})
        assert f"    ({body})\n" in after, after
    # A method of a type that a function builds.
    for name in ["Box.get", "main.rue::Box.get"]:
        result, after = extract(BUILT, name, snippet("z + 1"))
        assert "let z = k * 2; part(z) }" in after and result["signature"] == "fn part(z: i32) -> i32", (result, after)
    refused(BUILT, "Box.got", snippet("z + 1"), "not-found")
    two = {"main.rue": "const b = @import(\"b.rue\");\n" + BUILT.replace("b.get(3)", "b.get(3) + 0"), "b.rue": BUILT[:BUILT.index("fn main")]}
    refused(two, "Box.get", snippet("z + 1"), "ambiguous")
    assert "part(z) }" in extract(two, "main.rue::Box.get", snippet("z + 1"))[1]["main.rue"]

    # What does not select whole code, or code that can move.
    for part, reason in [
        (snippet("b * a"), "no-match"), (snippet("a"), "ambiguous"), ({"lines": [2, 40]}, "not-a-whole-part"), ({"lines": [5, 6]}, "not-a-whole-part"),
        ({"from": "let b", "to": "let a"}, "no-match"), (snippet("let b ="), "not-a-whole-part"), ({"lines": [1, 2]}, "not-a-whole-part"),
        (snippet("fn main"), "not-a-whole-part"),
    ]:
        refused(source, "main", part, reason)
    refused(source.replace("    let a = 3;", "    // nothing\n    let a = 3;"), "main", {"lines": [2, 2]}, "nothing-selected")
    refused(source, "mian", snippet("a * b"), "not-found")

    # By value, borrow or inout: as the compiler recorded the uses.
    source = """struct V { n: i32, xs: [i32; 2],
    fn grow(inout self, by: i32) { self.n = self.n + by; }
    fn sum(borrow self) -> i32 { self.n + self.xs[0] }
}
fn eat(v: V) -> i32 { v.n }
fn main() -> i32 {
    let mut v = V { n: 1, xs: [2, 3] };
    let w = V { n: 5, xs: [6, 7] };
    let mut k = 2;
    v.grow(k);
    k = k + v.sum();
    let t = eat(w);
    v.xs[1] = t;
    v.n + k + v.xs[1]
}
"""
    for part, signature, call in [
        (snippet("v.grow(k);"), "fn part(inout v: V, k: i32)", "part(inout v, k);"),
        (snippet("k = k + v.sum();"), "fn part(borrow v: V, inout k: i32)", "part(borrow v, inout k);"),
        (snippet("let t = eat(w);"), "fn part(w: V) -> i32", "let t = part(w);"),
        (snippet("v.xs[1] = t;"), "fn part(inout v: V, t: i32)", "part(inout v, t);"),
        (snippet("v.n + k + v.xs[1]"), "fn part(borrow v: V, k: i32) -> i32", "part(borrow v, k)"),
    ]:
        result, _ = extract(source, "main", part)
        assert (result["signature"], result["call"]) == (signature, call), result
    # One that is changed and then moved is a variable of the new function.
    result, after = extract(source.replace("eat(w)", "eat(w); v.grow(4); let u = eat(v); let v = V { n: u, xs: [1, 1] }").replace("v.xs[1] = t;\n", ""), "main", snippet("v.grow(4); let u = eat(v);"))
    assert result["signature"] == "fn part(v: V) -> i32" and "    let mut v = v;\n    v.grow(4);" in after, after
    # A place that is written to or lent is no value.
    place = "fn up(inout n: i32) { n = n + 1; }\nfn main() -> i32 {\n    let mut a = [1, 2];\n    a[0] = 4;\n    up(inout a[1]);\n    0\n}\n"
    for text in ["a[0]", "a[1]"]:
        refused(place, "main", snippet(text), "not-a-value")

    # What leaves the function it would move to.
    source = """fn f(n: i32) -> i32 {
    let mut t = 0;
    while true {
        t = t + 1;
        if t > n { break; }
        if t == 7 { return 70; }
    }
    if t == 4 { return 40; }
    t * 2
}
fn main() -> i32 { f(3) + f(5) + f(9) }
"""
    for part, count in [(snippet("if t > n { break; }"), 1), (snippet("if t == 7 { return 70; }"), 1), ({"lines": [3, 7]}, 1)]:
        detail = refused(source, "f", part, "leaves-function")
        assert detail["count"] == count and len(detail["sites"]) == count, detail
    # Up to the end, what it returns is what the function does.
    result, after = extract(source, "f", {"lines": [8, 9]})
    assert result["call"] == "part(t)" and "fn part(t: i32) -> i32 {\n    if t == 4 { return 40; }\n    t * 2\n}" in after, after
    result, _ = extract(source, "f", snippet("return 40;"))
    assert result["call"] == "return part();", result
    loop = "fn main() -> i32 {\n    let mut t = 0;\n    while true {\n        t = t + 1;\n        if t > 3 { break; }\n    }\n    t\n}\n"
    result, _ = extract(loop, "main", {"lines": [3, 6]})
    assert result["signature"] == "fn part(inout t: i32)", result

    # Several results, and one that is used later.
    source = "fn main() -> i32 {\n    let a = 1;\n    let b = a + 1;\n    a + b\n}\n"
    detail = refused(source, "main", {"lines": [2, 3]}, "several-results")
    assert detail["locals"] == ["a", "b"], detail
    # `;` at the end: the value is not used, and a tail is.
    source = "fn one() -> i32 { @dbg(1); 1 }\nfn main() -> i32 {\n    one();\n    one()\n}\n"
    result, _ = extract(source, "main", snippet("one();"))
    assert result["signature"] == "fn part()" and result["call"] == "part();", result
    result, _ = extract(source, "main", {"lines": [3, 4]})
    assert result["signature"] == "fn part() -> i32" and result["call"] == "part()", result

    # A local with a destructor that stays behind is dropped earlier: said.
    source = GUARD + """fn main() -> i32 {
    let g = make(1);
    let n = peek(borrow g);
    let m = eat(make(2));
    @dbg(n + m);
    n
}
"""
    result, after = run_on_files(process, "extract-function", source, {"in": "main", "name": "part", "lines": [7, 8]})
    assert result["behaviourMayChange"] is True and "`g` (`G`)" in result["behaviour"][1] and "dropped when `part` returns" in result["behaviour"][1], result
    assert program_output(source)[0].split() == ["101", "102", "2", "3", "1"] and program_output(after)[0].split() == ["101", "1", "102", "2", "3"], after
    # Not when it is moved there, is the result, or goes at the block's end anyway.
    for lines in [[7, 7], [7, 11], [9, 9]]:
        result, _ = extract(source, "main", {"lines": lines})
        assert result["behaviourMayChange"] is False, result
    moved = source.replace("peek(borrow g)", "eat(g)")
    result, _ = extract(moved, "main", {"lines": [7, 8]})
    assert result["behaviourMayChange"] is False, result
    # One that is moved only sometimes is dropped in the new function otherwise.
    sometimes = GUARD + "fn main() -> i32 {\n    let mut n = 0;\n    let g = make(1);\n    if n == 1 { n = eat(g); }\n    @dbg(50);\n    n\n}\n"
    result, after = run_on_files(process, "extract-function", sometimes, {"in": "main", "name": "part", "snippet": "if n == 1 { n = eat(g); }"})
    assert result["behaviourMayChange"] is (program_output(sometimes) != program_output(after)), (result, after)

    # A method's self, and Self.
    source = """const std = @import("std");
struct V { n: i32,
    fn new(n: i32) -> Self { Self { n: n + 1 } }
    fn grow(inout self, by: i32) -> i32 {
        self.n = self.n + by;
        let t = self.n * 2;
        t + 1
    }
    fn eat(self) -> i32 { let d = self.n; d + 1 }
}
fn main() -> i32 { let mut v = V.new(1); v.grow(3) + v.n + v.eat() }
"""
    for inside, text, signature, call in [
        ("V.grow", "self.n = self.n + by;", "fn part(inout self, by: i32)", "self.part(by);"),
        ("V.grow", "self.n * 2", "fn part(borrow self) -> i32", "self.part()"),
        ("V.grow", "t + 1", "fn part(t: i32) -> i32", "part(t)"),
        ("V.new", "Self { n: n + 1 }", "fn part(n: i32) -> Self", "Self.part(n)"),
        ("V.eat", "self.n", "fn part(borrow self) -> i32", "self.part()"),
    ]:
        result, after = extract(source, inside, snippet(text))
        assert (result["signature"], result["call"]) == (signature, call), result
        assert result["function"] == ("part" if call == "part(t)" else "V.part"), result
    assert "already has `n`" in run_on_files(process, "extract-function", source, {"in": "V.grow", "name": "n", "snippet": "self.n * 2"})[0]["message"]
    refused(source, "V.grow", snippet("self.n * 2"), "bad-arguments", pub=True)
    result, _ = extract(source, "V.grow", snippet("t + 1"), pub=True)
    assert result["signature"] == "pub fn part(t: i32) -> i32", result

    # Names that are taken.
    source = "fn part() -> i32 { 3 }\nfn f(n: i32) -> i32 { n + 1 }\nfn main() -> i32 {\n    let helper = f(1);\n    part() + helper\n}\n"
    refused(source, "main", snippet("part() + helper"), "name-taken")
    result, _ = run_on_files(process, "extract-function", source, {"in": "main", "name": "helper", "snippet": "part()"})
    refused_as(result, "name-taken")
    result, _ = run_on_files(process, "extract-function", source, {"in": "f", "name": "n", "snippet": "n + 1"})
    assert result["refused"] == "name-taken", result

    # A type function's method, a generic, a test and checked code.
    source = """fn Box(comptime T: type) -> type {
    struct { v: T,
        fn both(borrow self, by: i32) -> i32 {
            let k = by + 1;
            k * 2
        }
        fn give(self) -> T { self.v }
    }
}
fn pick(comptime T: type, a: T, b: T) -> T { let c = if a > b { a } else { b }; c }
fn main() -> i32 {
    let b = Box(i32) { v: 4 };
    @dbg(pick(i64, 3, 4));
    b.both(2) + pick(i32, 5, 6) + b.give()
}
"""
    result, _ = extract(source, "Box", snippet("k * 2"))
    assert result["signature"] == "fn part(k: i32) -> i32", result
    result, _ = extract(source, "pick", snippet("if a > b { a } else { b }"))
    assert result["signature"] == "fn part(comptime T: type, a: T, b: T) -> T" and result["call"] == "part(T, a, b)", result
    # Another instance may have no copies of it: lent when it is used again.
    result, _ = extract(source, "pick", snippet("a > b"))
    assert result["signature"] == "fn part(comptime T: type, borrow a: T, borrow b: T) -> bool", result
    # With one instance T and i32 are the same type: the code says which is meant.
    source = "fn one(comptime T: type, a: T, k: i32) -> T { let c = a; let n = k + 1; @dbg(n); c }\nfn main() -> i32 { one(i32, 3, 4) }\n"
    for text, signature in [("@dbg(n);", "fn part(n: i32)"), ("let c = a;", "fn part(comptime T: type, a: T) -> T")]:
        result, _ = extract(source, "one", snippet(text))
        assert result["signature"] == signature, result
    source = "fn dbl(n: i32) -> i32 { n * 2 }\ntest \"adds up\" {\n    let a = dbl(2);\n    let b = a + 1;\n    @assert_eq(b, 5);\n}\nfn main() -> i32 { dbl(1) }\n"
    for inside in ["test adds up", 'test "adds up"', "main.rue::test adds up"]:
        result, after = extract(source, inside, snippet("a + 1"))
        assert "let b = part(a);" in after, after
    refused(source, "test adds", snippet("a + 1"), "not-found")
    source = "fn main() -> i32 {\n    let mut x = 5;\n    let y = checked {\n        let p = @raw_mut(x);\n        @ptr_write(p, 7);\n        @ptr_read(p)\n    };\n    y\n}\n"
    result, after = extract(source, "main", snippet("@ptr_write(p, 7);"))
    assert "        part(p);\n" in after and "\n    checked {\n        @ptr_write(p, 7);\n    }\n}" in after, after
    refused(source, "main", snippet("let p = @raw_mut(x);"), "not-supported")

    # Code no root reaches has no types; a type nobody wrote is asked for.
    detail = refused("fn idle(comptime T: type, n: i32) -> i32 { n + 1 }\nfn main() -> i32 { 0 }\n", "idle", snippet("n + 1"), "not-analysed")
    # A type that a local names goes along.
    source = """const std = @import("std");
fn main() -> i32 {
    let O = std.option.Option(i32);
    let m = std.cmp.max(i32, 2, 3);
    let t = match O.Some(m) { O.Some(v) => v, O.None => 0 };
    t
}
"""
    result, after = extract(source, "main", snippet("match O.Some(m) { O.Some(v) => v, O.None => 0 }"))
    assert "fn part(m: i32) -> i32 {\n    let O = std.option.Option(i32);\n    match O.Some(m)" in after, after

    # Text: comments, tabs, CRLF and no newline at the end.
    source = "fn main() -> i32 {\r\n\tlet a = 1;\r\n\t// before\r\n\tlet b = a + 1; // two\r\n\t@dbg(b); // three\r\n\r\n\ta\r\n}"
    _, after = extract(source, "main", {"lines": [4, 5]})
    assert after == "fn main() -> i32 {\r\n\tlet a = 1;\r\n\tpart(a);\r\n\r\n\ta\r\n}\r\n\r\nfn part(a: i32) {\r\n\t// before\r\n\tlet b = a + 1; // two\r\n\t@dbg(b); // three\r\n}\r\n", after
    # A file that is one function, with nothing after it.
    _, after = extract("fn main() -> i32 { 1 + 2 }", "main", snippet("1 + 2"))
    assert after == "fn main() -> i32 { part() }\n\nfn part() -> i32 {\n    1 + 2\n}\n", after
    close(process)

    # In a script, then moved to another file.
    with tempfile.TemporaryDirectory(prefix="rue-cli-") as directory:
        base = pathlib.Path(directory)
        (base / "main.rue").write_text("fn main() -> i32 {\n    let a = 3;\n    a * 2 + 1\n}\n")
        steps = [{"tool": "extract-function", "in": "main", "snippet": "a * 2", "name": "twice"}, {"tool": "move", "name": "twice", "to": "math.rue"}]
        status, output, error = cli(["script", "-", "--root", "main.rue", "--commit"], cwd=directory, stdin="".join(json.dumps(step) + "\n" for step in steps))
        assert status == 0, (output, error)
        assert "math.twice(a) + 1" in (base / "main.rue").read_text() and "fn twice(a: i32) -> i32 {\n    a * 2\n}" in (base / "math.rue").read_text()
        status, output, error = cli(["extract-function", "--json", "-"], cwd=directory, stdin=json.dumps({"root": "main.rue", "in": "main", "snippet": "a", "name": "x y"}))
        assert status == 1 and output["refused"] == "bad-arguments", (output, error)


def inline_function_tests():
    """inline-function: the body in place of each call, evaluated as the call was."""
    process = server()

    def inline(source, name, **extra):
        return refactored(process, "inline-function", source, {"name": name, **extra})

    def refused(source, name, reason, **extra):
        result, _ = run_on_files(process, "inline-function", source, {"name": name, **extra})
        return refused_as(result, reason)

    def within(body, head=""):
        return head + "fn main() -> i32 {\n" + "".join(f"    {line}\n" for line in body.split("\n")) + "}\n"

    def body(after):
        """The lines of main, without their first indentation."""
        lines = after[after.index("fn main() -> i32 {\n"):].split("\n")[1:]
        return "\n".join(line[4:] for line in lines[:lines.index("}")])

    # Parentheses where they are needed, and only there.
    sq = "// Square.\nfn sq(a: i32) -> i32 { a * a }\n\n"
    half = "fn half(a: i32) -> i32 { a / 2 }\n"
    for head, name, before, wanted in [
        (sq, "sq", "let x = 3;\nsq(x) + 1", "let x = 3;\nx * x + 1"),
        (sq, "sq", "let x = 3;\n-sq(x) + 20", "let x = 3;\n-(x * x) + 20"),
        (half, "half", "let x = 9;\n2 * half(x)", "let x = 9;\n2 * (x / 2)"),
        (half, "half", "let x = 9;\nhalf(x + 4) * 2", "let x = 9;\n(x + 4) / 2 * 2"),
        (half, "half", "let x = 9;\nhalf(x) - half(half(x)) % 3", "let x = 9;\nx / 2 - x / 2 / 2 % 3"),
        ("fn add(a: i32, b: i32) -> i32 { a + b }\n", "add", "add(1, 2) * add(3, 4)", "(1 + 2) * (3 + 4)"),
        ("fn sub(a: i32, b: i32) -> i32 { a - b }\n", "sub", "sub(9, 2) - sub(3, 1)", "9 - 2 - (3 - 1)"),
        # Twice in the body, or effects: evaluated once.
        (sq + "fn next(inout n: i32) -> i32 { n = n + 1; @dbg(n); n }\n", "sq", "let mut n = 1;\nlet s = sq(next(inout n));\ns", "let mut n = 1;\nlet a = next(inout n);\nlet s = a * a;\ns"),
        (sq, "sq", "let x = 2;\nlet a = 5;\nsq(x + 1) + a", "let x = 2;\nlet a = 5;\n({ let a = x + 1; a * a }) + a"),
    ]:
        result, after = inline(within(before, head), name)
        assert body(after) == wanted, after
        assert result["removed"] is True and f"fn {name}" not in after and "// Square" not in after, result

    # The order of evaluation, when an argument is used late or not at all.
    say = "fn say(n: i32) -> i32 { @dbg(n); n }\n"
    for head, before in [
        ("fn f(a: i32, b: i32) -> i32 { let t = b; a - t }\n", "f(say(1), say(2)) + 5"),
        ("fn f(a: i32, b: i32) -> i32 { @dbg(b); b }\n", "f(say(1), say(2))"),
        ("fn f(a: i32) -> i32 { @dbg(0); a }\n", "f(say(1))"),
        ("fn f(a: i32, b: i32) -> i32 { if a > 5 { b } else { 0 } }\n", "f(say(1), say(2))"),
        ("fn f(c: bool, a: i32) -> i32 { if c { a } else { 0 } }\n", "let no = false;\nf(no, say(1))"),
        ("fn f(a: i32) -> i32 { let mut t = 0; while t < a { t = t + 2; } t }\n", "f(say(5))"),
        ("fn f(a: i32, b: i32) -> i32 { say(a + b) }\n", "let x = 3;\nf(x, f(x, 1)) + f(say(x), x)"),
    ]:
        inline(within(before, say + head), "f")
    # A variable an argument changes, or the body changes through another name.
    head = "fn both(a: i32, b: i32) -> i32 { a * 10 + b }\nfn up(inout n: i32) -> i32 { n = n + 1; n }\nfn set(inout v: i32, k: i32) -> i32 { v = v + 5; v + k }\n"
    inline(within("let mut n = 1;\nboth(n, up(inout n)) + both(up(inout n), n)", head), "both")
    inline(within("let mut n = 1;\nlet r = set(inout n, n);\nr + n", head), "set")
    # An index is computed once for the call.
    head = "fn set(inout v: i32, k: i32) { @dbg(v); v = k; }\n"
    inline(within("let mut a = [1, 2, 3];\nlet i: u64 = 1;\nset(inout a[i], 5);\na[1]", head), "set")
    refused(within("let mut a = [1, 2, 3];\nlet i: u64 = 1;\nset(inout a[i + 1], 5);\na[2]", head), "set", "not-supported")

    # Two calls side by side do not say what type their numbers are of.
    inline(within("@dbg(~(top() | top()));\n0", "fn top() -> u8 { 200 }\n"), "top")

    # Statements, braces where a name is in use, and what is dropped when.
    run = GUARD + "fn run(x: i32) { let g = make(x); @dbg(peek(borrow g)); }\n"
    result, after = inline(within("run(1);\n@dbg(50);\nrun(2);\n0", run), "run")
    assert [row[1] for row in result["sites"]] == ["block", "block"], result
    assert "let g = make(1);" in after, after
    note = "fn note(x: i32) { let t = x + 1; @dbg(t); }\n"
    result, after = inline(within("note(4);\n0", note), "note")
    assert body(after) == "let t = 4 + 1; @dbg(t);\n0" and result["sites"][0][1] == "statements", (result, after)
    result, after = inline(within("let t = 8;\nnote(4);\nt", note), "note")
    assert result["sites"][0][1] == "block", (result, after)
    for head, before in [
        ("fn f(g: G) -> i32 { @dbg(7); 5 }\n", "let n = f(make(1));\n@dbg(50);\nlet g = make(2);\nn + f(g)"),
        ("fn f(g: G, c: bool) -> i32 { if c { eat(g) } else { 7 } }\n", "let g = make(1);\nlet n = f(g, false);\n@dbg(50);\nn + f(make(3), true)"),
        ("fn f(g: G) -> i32 { eat(g) }\n", "let g = make(1);\nlet n = f(g);\n@dbg(50);\nn + f(make(3))"),
    ]:
        inline(within(before, GUARD + head), "f")
    # An empty body goes with its line.
    result, after = inline(within("no(3);\n0", "fn no(a: i32) { }\n"), "no")
    assert body(after) == "0" and result["sites"][0][1] == "nothing", (result, after)

    # return: only where the caller returns the call.
    head = "fn f(a: i32) -> i32 { if a > 2 { return 1; } a }\n"
    inline(within("if f(1) == 1 { return 5; }\n0", head).replace("if f(1) == 1", "if true") + "fn g(a: i32) -> i32 { if a == 9 { return f(a); } f(a + 1) }\ntest \"t\" { @assert_eq(g(1), 2); }\n", "f")
    refused(within("let n = f(1);\nn", head), "f", "leaves-function")

    # A local here hides a name of the body; one in the body gets another name.
    head = "const K: i32 = 4;\nfn f(a: i32) -> i32 { let t = K; a + t }\n"
    detail = refused(within("let K = 2;\nf(1) + K", head), "f", "capture")
    assert detail[1][0] == 5, detail
    _, after = inline(within("let t = 2;\nlet y = f(t);\ny + t", head), "f")
    assert "t_2" in after, after
    # Types the parameters gave are kept.
    head = "fn gen(comptime T: type, a: T, b: T) -> T { if a > b { a } else { b } }\nfn wide(x: i64) -> i64 { let y = x; y * 2 }\nfn zero() -> u8 { 200 }\nfn big() -> i64 { 4000000000 }\n"
    for name in ["gen", "wide", "zero", "big"]:
        inline(within("@dbg(gen(u8, 250, 3));\nlet z = gen(i64, 5, 6);\n@dbg(z);\n@dbg(wide(4000000000));\n@dbg(zero());\nlet q = zero();\n@dbg(q);\n@dbg(big());\nlet r = big();\n@dbg(r);\n0", head), name)
    # Methods, through self and Self, from outside the type.
    source = """struct V { n: i32,
    fn of(n: i32) -> Self { Self { n } }
    fn get(borrow self, k: i32) -> i32 { self.n * k + self.n }
    fn set(inout self, k: i32) { self.n = k; }
    fn eat(self) -> i32 { let mut v = self; v.set(9); v.n }
}
fn main() -> i32 {
    let mut v = V.of(3);
    v.set(4);
    let a = v.get(2);
    a + V.of(5).n + v.eat()
}
"""
    for name in ["V.of", "V.get", "V.set", "V.eat"]:
        result, after = inline(source, name)
        assert result["function"] == name and f"fn {name[2:]}(" not in after, after

    # What cannot be inlined.
    refused(within("f(3)", "fn f(a: i32) -> i32 { if a == 0 { 0 } else { f(a - 1) } }\n"), "f", "recursive")
    refused(within("ap(f, 1)", "fn f(a: i32) -> i32 { a }\nfn ap(g: fn(i32) -> i32, a: i32) -> i32 { g(a) }\n"), "f", "function-reference")
    refused(within("0", "fn f(comptime T: type, a: i32) -> i32 { a }\n"), "f", "not-analysed")
    refused(within("f(1)", "fn f(a: i32) -> i32 { a }\n"), "g", "not-found")
    # The compiler cannot build a block that branches in an assertion.
    asserted = "fn f(a: i32) -> i32 { let mut r = a; if a > 2 { r = 1; } r }\n"
    refused(within("@assert(f(1) == 1);\n0", asserted), "f", "not-supported")
    inline(within("let r = f(1);\n@assert(r == 1);\n0", asserted), "f")

    # Which calls, and what happens to the function.
    source = """fn f(a: i32) -> i32 { a * 2 }
fn one() -> i32 { f(1) }
fn two() -> i32 { f(2) }
fn never(comptime T: type) -> i32 { f(3) }
test "t" { @assert_eq(f(4), 8); }
fn main() -> i32 { one() + two() }
"""
    detail = refused(source, "f", "unverified-sites")
    assert detail["count"] == 1 and [[4, 37, 116, 120, "unanalysed"]] in detail["sites"].values(), detail
    detail = refused(source, "f", "no-such-site", sites=["one", "nowhere"])
    assert detail["calls"], detail
    result, after = inline(source, "f", sites="one")
    assert (result["inlined"], result["removed"], result["left"]) == (1, False, 3) and "fn one() -> i32 { 1 * 2 }" in after and "fn f(" in after, result
    result, after = inline(source, "f", sites=["test t", "two"])
    assert result["inlined"] == 2 and "f(1)" in after and "f(2)" not in after and "f(4)" not in after, after
    result, after = inline(source, "f", unverified="skip")
    assert (result["inlined"], result["removed"], result["left"]) == (3, False, 1) and "fn never(comptime T: type) -> i32 { f(3) }" in after, result
    result, after = inline(source, "f", unverified="include")
    assert (result["inlined"], result["removed"], result["includedUnverified"]) == (4, True, 1) and "not type-checked" in result["behaviour"][-1], result
    result, after = inline(source.replace("comptime T: type", ""), "f")
    assert (result["inlined"], result["removed"]) == (4, True) and "fn never() -> i32 { 3 * 2 }" in after and "includedUnverified" not in result, result
    calls = source.replace("fn never(comptime T: type) -> i32 { f(3) }\n", "")
    result, after = inline(calls, "f", keep=True)
    assert result["removed"] is False and "left" not in result and "fn f(" in after and "f(1)" not in after, result
    # Another name for it keeps it, and it cannot be removed under that name.
    named = "const g = f;\n" + calls.replace("one() + two()", "one() + two() + g(4)")
    result, after = inline(named, "f")
    assert result["removed"] is False and "fn f(" in after and "g(4)" not in after and "constant" in result["keptBecause"], (result, after)
    detail = refused(named, "f", "function-reference", keep=False)
    assert detail["count"] == 1 and list(detail["sites"].values())[0][0][4] == "another name", detail
    lib = {"main.rue": "const m = @import(\"m.rue\");\nconst g = m.f;\nfn main() -> i32 { g(2) }\n", "m.rue": "pub fn f(a: i32) -> i32 { a * 2 }\n"}
    refused(lib, "m.rue::f", "function-reference", keep=False)
    assert "fn main() -> i32 { 2 * 2 }" in inline(lib, "m.rue::f")[1]["main.rue"]
    # Another name for that name, in parentheses and by its module too.
    chain = {**lib, "m.rue": lib["m.rue"] + "pub const k = (f);\n", "main.rue": "const m = @import(\"m.rue\");\nconst g = m.k;\nconst h = g;\nfn main() -> i32 { h(2) + g(3) }\n"}
    result, after = inline(chain, "m.rue::f")
    assert "fn main() -> i32 { 2 * 2 + 3 * 2 }" in after["main.rue"] and result["removed"] is False, (result, after)
    # A place out of bounds that the body never gets to no longer traps.
    beyond = "fn emit(borrow v: i32, on: bool) { if on { @dbg(v); } }\nfn main() -> i32 { let a = [1, 2]; let i: u64 = 1; emit(borrow a[i], false); 0 }\n"
    result, _ = inline(beyond, "emit")
    assert result["behaviourMayChange"] is True and any("a[i]" in line and "not at all when the body does not get there" in line for line in result["behaviour"]), result

    refused(BUILT, "Box.get", "not-supported")
    # A value that starts with a block, where a statement would end at it.
    result, after = inline("fn id(a: i32) -> i32 { a }\nfn main() -> i32 { let n = 3; id({ let q = n; q } * 2) + 1 }\n", "id")
    assert "({ let q = n; q } * 2) + 1" in after, after
    # What an accessor lends cannot be kept in a variable: it is looked up at
    # each use, if that gives the same each time.
    result, after = inline(LENT.replace("KEY", "i"), "show")
    assert "while h < r.xs.get_ref(i).len() { @dbg(r.xs.get_ref(i).get_or(h, 0)); h += 1; }" in after, after
    assert any("MAY CHANGE: `r.xs.get_ref(i)`" in line for line in result["behaviour"]), result
    result, _ = run_on_files(process, "inline-function", LENT.replace("KEY", "next(inout i)"), {"name": "show"})
    assert result.get("refused") == "not-supported" and "lent by an accessor" in result["message"], result

    # From another file: what the body names is reached through the import.
    lib = """pub const K: i32 = 3;
pub struct S { n: i32, fn new(a: i32) -> Self { Self { n: a + K } } }
pub fn f(a: i32) -> i32 { let s = S.new(a); s.n + hid(a) }
fn hid(a: i32) -> i32 { a }
"""
    files = {"main.rue": "const m = @import(\"m.rue\");\nfn main() -> i32 { let a = m.f(3); a + m.S.new(2).n }\n", "m.rue": lib}
    result, after = inline(files, "m.rue::f")
    assert "m.S.new(" in after["main.rue"] and "m.hid(" in after["main.rue"] and "fn f(" in after["m.rue"], after
    assert result["removed"] is False and "it is pub" in result["keptBecause"], result
    result, after = inline(files, "m.rue::f", keep=False)
    assert result["removed"] and "fn f(" not in after["m.rue"] and "`f` was pub" in result["behaviour"][-1], result
    result, after = inline(files, "S.new")
    assert "m.S { n: 2 + m.K }" in after["main.rue"] and "S { n: a + K }" in after["m.rue"].replace("Self", "S"), after
    far = {"main.rue": files["main.rue"].replace("m.rue", "lib/m.rue"), "lib/m.rue": lib}
    refused(far, "m.rue::f", "needs-import")

    # A file that is one function, with nothing after it.
    alone = {"main.rue": "const m = @import(\"m.rue\");\nfn main() -> i32 { m.f(3) }", "m.rue": "pub fn f(a: i32) -> i32 { a * 2 }"}
    result, after = inline(alone, "m.rue::f", keep=True)
    assert after["main.rue"].endswith("{ 3 * 2 }") and after["m.rue"] == alone["m.rue"], after

    # Text: comments, CRLF.
    source = "// Doc.\r\nfn f(a: i32) -> i32 {\r\n    // first\r\n    let b = a + 1; // why\r\n\r\n    // last\r\n    b * 2 // end\r\n}\r\nfn main() -> i32 {\r\n    // call\r\n    let x = f(3);\r\n    x\r\n}\r\n"
    _, after = inline(source, "f")
    assert after == "fn main() -> i32 {\r\n    // call\r\n    // first\r\n    let b = 3 + 1; // why\r\n\r\n    // last\r\n    let x = b * 2; // end\r\n    x\r\n}\r\n", after
    close(process)


SAY = "fn say(n: i32) -> i32 { @dbg(n); n }\nfn next(inout n: i32) -> i32 { n = n + 1; n }\n"
POINTED = "fn rd(p: ptr mut i32) -> i32 { checked { @ptr_read(p) } }\nfn wr(p: ptr mut i32, n: i32) { checked { @ptr_write(p, n); } }\n"
STD_LIST = "const std = @import(\"std\");\nconst L = std.arraybuf.ArrayBuf(i32);\n"


def in_main(body, head=""):
    return head + "fn main() -> i32 {\n" + "".join(f"    {line}\n" for line in body.split("\n")) + "}\n"


def main_body(after):
    """The lines of main, without their first indentation."""
    lines = after[after.index("fn main() -> i32 {\n"):].split("\n")[1:]
    return "\n".join(line[4:] for line in lines[:lines.index("}")])


def extract_variable_tests():
    """extract-variable: evaluated once and first, where nothing can tell."""
    process = server()

    def extract(before, snippet, wanted, head="", **extra):
        """The result, where the program is `wanted` and does what it did unless it is noted."""
        source = in_main(before, head)
        result, after = run_on_files(process, "extract-variable", source, {"in": "main", "snippet": snippet, "name": "d", **extra})
        assert "refused" not in result, (before, result)
        assert main_body(after) == wanted, (result, after)
        same = program_output(source) == program_output(after)
        assert same or result["behaviourMayChange"], after
        return result, same

    def refused(before, snippet, reason, head="", **extra):
        result, _ = run_on_files(process, "extract-variable", in_main(before, head), {"in": "main", "snippet": snippet, "name": "d", **extra})
        return refused_as(result, reason), result["message"]

    for head, snippet, before, wanted in [
        ("", "x * 2", "let x = 3;\nlet y = x * 2 + 1;\ny", "let x = 3;\nlet d = x * 2;\nlet y = d + 1;\ny"),
        # The parentheses around it go, and a value that starts there too.
        ("", "x + 1", "let x = 1; (x + 1) * 2", "let x = 1; let d = x + 1; d * 2"),
        (SAY, "say(1)", "say(1) + say(2)", "let d = say(1);\nd + say(2)"),
        (SAY, "say(3)", "say(3)", "let d = say(3);\nd"),
        (SAY, "say(3)", "say(3);\n0", "let d = say(3);\n0"),
        # What may not be evaluated is first only when nothing can tell.
        ("", "a == 4", "let a = 4;\nif a < 3 && a == 1 { 1 } else if a == 4 { 2 } else { 0 }", "let a = 4;\nlet d = a == 4;\nif a < 3 && a == 1 { 1 } else if d { 2 } else { 0 }"),
        ("", "n * 2", "let mut i = 0;\nlet n = 3;\nwhile i < n * 2 { i = i + 1; }\ni", "let mut i = 0;\nlet n = 3;\nlet d = n * 2;\nwhile i < d { i = i + 1; }\ni"),
        # The value is evaluated before the place it goes to.
        (SAY + "fn at(n: u64) -> u64 { @dbg(n); n }\n", "say(1)", "let mut a = [1, 2];\na[at(0)] = say(1);\na[0]", "let mut a = [1, 2];\nlet d = say(1);\na[at(0)] = d;\na[0]"),
        # An arm gets a block, on one line or over several.
        ("", "a * 7", "let a = 2;\nmatch a { 1 => 5, 2 => a * 7 + 1, _ => 0 }", "let a = 2;\nmatch a { 1 => 5, 2 => { let d = a * 7; d + 1 }, _ => 0 }"),
        (SAY, "a * 7", "let a = 2;\nmatch a {\n    2 => say(\n        a * 7,\n    ),\n    _ => 0,\n}", "let a = 2;\nmatch a {\n    2 => {\n        let d = a * 7;\n        say(\n            d,\n        )\n    },\n    _ => 0,\n}"),
        # A type only where the code around it says it.
        ("", "200", "let x: u64 = 200 + 1;\n@intCast(x)", "let d: u64 = 200;\nlet x: u64 = d + 1;\n@intCast(x)"),
        (GUARD, "make(1)", "let a = eat(make(1));\n@dbg(50);\na", "let d = make(1);\nlet a = eat(d);\n@dbg(50);\na"),
        # The receiver is lent when the arguments are there.
        (STD_LIST, "v.len()", "let mut v = L.new();\nv.push(@intCast(v.len()));\nv.get_or(0, 9)", "let mut v = L.new();\nlet d = v.len();\nv.push(@intCast(d));\nv.get_or(0, 9)"),
    ]:
        result, same = extract(before, snippet, wanted, head)
        assert same and not result["behaviourMayChange"] and result["replaced"] == 1, result
    # It is only named: what it drops is dropped later, and that is said.
    result, same = extract("let a = peek(borrow make(1));\n@dbg(50);\na", "make(1)", "let d = make(1);\nlet a = peek(borrow d);\n@dbg(50);\na", GUARD)
    assert not same and "destructor" in result["behaviour"][1], result
    result, _ = extract("let a = 4;\nsay(1) + a * 9", "a * 9", "let a = 4;\nlet d = a * 9;\nsay(1) + d", SAY)
    assert "stops the program" in result["behaviour"][1], result

    # Every place that has the same value, and why the others are left.
    _, same = extract("let x = 3;\nx * 2 + x * 2", "x * 2", "let x = 3;\nlet d = x * 2;\nd + d", all=True)
    assert same
    result, same = extract("let mut x = 3;\nlet a = x * 2;\n@dbg(x * 2);\nx = 5;\na + x * 2", "x * 2", "let mut x = 3;\nlet d = x * 2;\nlet a = d;\n@dbg(d);\nx = 5;\na + x * 2", all=True)
    assert same and result["left"] == {"count": 1, "sites": ["6:9 `x` may be another by then"]}, result
    result, same = extract(
        "let mut v = L.new();\nlet mut i = 0;\nwhile i < v.len() { i = i + 1; }\nif v.len() == 0 { @dbg(v.len()); }\nv.push(1);\n@intCast(v.len() + i)",
        "v.len()",
        "let mut v = L.new();\nlet mut i = 0;\nlet d = v.len();\nwhile i < d { i = i + 1; }\nif d == 0 { @dbg(d); }\nv.push(1);\n@intCast(v.len() + i)", STD_LIST, all=True)
    assert same and result["replaced"] == 3, result
    # One `let` for both branches goes before them, if it cannot trap.
    result, same = extract("let a = 2;\nif a == 2 { @dbg(a == 3); } else { @dbg(a == 3); }\n0", "a == 3", "let a = 2;\nlet d = a == 3;\nif a == 2 { @dbg(d); } else { @dbg(d); }\n0", all=True)
    assert same and result["replaced"] == 2, result
    result, same = extract("let a = 2;\nif a == 2 { @dbg(a * 3); } else { @dbg(a * 3); }\n0", "a * 3", "let a = 2;\nif a == 2 { let d = a * 3; @dbg(d); } else { @dbg(a * 3); }\n0", all=True)
    assert same and result["replaced"] == 1 and "where the first may not be" in result["left"]["sites"][0], result
    # Something else of that name, and effects.
    result, same = extract("let x = 1;\nlet a = x + 1;\n{ let x = 5; @dbg(x + 1); }\na", "x + 1", "let x = 1;\nlet d = x + 1;\nlet a = d;\n{ let x = 5; @dbg(x + 1); }\na", all=True)
    assert same and result["left"]["sites"] == ["4:23 `x` is another variable there"], result
    result, same = extract("say(1) + say(1)", "say(1)", "let d = say(1);\nd + say(1)", SAY, all=True)
    assert same and "not the same as each time" in result["left"]["sites"][0], result
    result, same = extract("eat(G { x: 1 }) + eat(G { x: 1 })", "G { x: 1 }", "let d = G { x: 1 };\neat(d) + eat(G { x: 1 })", GUARD, all=True)
    assert same and "cannot be copied" in result["left"]["sites"][0], result
    result, same = extract("let mut x = 1;\nlet p = checked { @raw_mut(x) };\nlet a = rd(p);\nwr(p, 5);\na + rd(p)", "rd(p)", "let mut x = 1;\nlet p = checked { @raw_mut(x) };\nlet d = rd(p);\nlet a = d;\nwr(p, 5);\na + rd(p)", POINTED, all=True)
    assert same and "may have changed" in result["left"]["sites"][0], result
    # One of several, by its line.
    extract("let x = 3;\n@dbg(x * 2);\nx * 2", "x * 2", "let x = 3;\n@dbg(x * 2);\nlet d = x * 2;\nd", line=4)

    # What must stay where it is.
    detail, _ = refused("let a = [1, 2];\nlet i: u64 = 5;\nif i < 2 && a[i] > 1 { 1 } else { 0 }", "a[i]", "not-always-evaluated")
    assert detail[0][:2] == [4, 17], detail
    refused("let mut i = 0;\nwhile i * 2 < 5 { i = i + 1; }\ni", "i * 2", "evaluated-again")
    _, message = refused("say(1) + say(2)", "say(2)", "order", SAY)
    assert "`say(1)` before" in message, message
    refused("let mut a = 4;\na + next(inout a)", "next(inout a)", "order", SAY)
    refused("let mut a = [1, 2];\na[1] = 3;\na[1]", "a[1]", "not-a-value", line=3)
    refused("let g = make(1);\npeek(borrow g)", "g", "not-a-value", GUARD, line=8)
    _, message = refused("let mut a = 4;\nnext(inout a)", "a", "not-a-value", SAY, line=5)
    assert "written to" in message, message
    refused("let x = 3;\n@dbg(x);\nx", "@dbg(x)", "not-a-value")
    refused("let d = 3;\nd + 1", "d + 1", "name-taken")
    refused("let x = 3;\nx + x", "x + 5", "no-match")
    refused("let x = 3;\nx * 2 + x * 2", "x * 2", "ambiguous")
    refused("let x = 3;\nlet y = 4;\nx + y", "let x = 3;\nlet y = 4;", "not-an-expression")
    # `left` has every other place that is written the same, and why.
    source = """fn tick(n: i32) -> i32 { n }
fn main() -> i32 {
    let b = tick(1);
    @dbg(b + 1);
    let x = b + 1;
    { let b = tick(2); @dbg(b + 1); }
    for b in [1, 2] { @dbg(b + 1); }
    let m = match x { 2 => b + 1, _ => 0 };
    let T = struct { v: i32, fn g(borrow self) -> i32 { let b = 7; b + 1 } };
    let t = T { v: 1 };
    m + t.g() + { let c = 1; c + b } + { let c = 1; c + b }
}
"""
    result, after = refactored(process, "extract-variable", source, {"in": "main", "snippet": "b + 1", "name": "d", "all": True, "line": 5})
    assert result["replaced"] == 2 and "let d = b + 1;\n    let x = d;" in after and "2 => d," in after, after
    assert result["left"] == {"count": 4, "sites": [
        "4:10 it comes before the first that was replaced",
        "6:29 `b` is another variable there",
        "7:28 `b` is another variable there",
        "9:68 it is in another function",
    ]}, result
    # A variable that the expression declares itself is no other one.
    result, _ = refactored(process, "extract-variable", source, {"in": "main", "snippet": "{ let c = 1; c + b }", "name": "d", "all": True})
    assert result["replaced"] == 2 and "left" not in result, result
    close(process)


def temporary_field_tests():
    """A field of what is no variable is found where it is written."""
    process = server()
    source = """struct Q { x: i32, y: R }
struct R { z: i32 }
struct B { v: Q }
fn f() -> B { B { v: Q { x: 1, y: R { z: 2 } } } }
fn main() -> i32 {
    let b = f();
    b.v.x + f().v.x + f().v.y.z + (f().v).x + (b.v).y.z
}
"""
    for name, lines in [("Q.x", "b.v.n + f().v.n + f().v.y.z + (f().v).n + (b.v).y.z"), ("R.z", "b.v.x + f().v.x + f().v.y.n + (f().v).x + (b.v).y.n"), ("B.v", "b.n.x + f().n.x + f().n.y.z + (f().n).x + (b.n).y.z")]:
        result, after = run_on_files(process, "rename", source, {"name": name, "newName": "n"})
        assert "refused" not in result, (name, result)
        assert after.splitlines()[6].strip() == lines, after
    close(process)


def change_return_type_tests():
    """change-return-type: the new type at every value returned and every call."""
    process = server()

    def change(source, arguments, wanted, same=True):
        """Each of `wanted` is a line of the program after it, as is every other line before it."""
        result, after = run_on_files(process, "change-return-type", source, {**arguments, "verbose": True})
        assert "refused" not in result, (source, result)
        texts = "".join(after.values()) if isinstance(after, dict) else after
        for line in wanted:
            assert line in texts.splitlines(), (line, texts)
        if isinstance(source, str):
            assert (program_output(source) == program_output(after)) == same, after
        return result

    def refused(source, arguments, reason):
        result, _ = run_on_files(process, "change-return-type", source, arguments)
        return refused_as(result, reason)

    # Through branches, blocks and `return`, and a call in a value.
    parse = """struct Parsed { value: u32, ok: bool }
fn parse(x: u32) -> u32 {
    if x > 10 {
        return 10; // most
    }
    match x {
        0 => 1 + 2,
        1 => { let y = x + 1; y },
        _ => if x == 5 { parse(x - 1) } else { @panic("no") },
    }
}
fn main() -> i32 {
    let a = parse(5 - 5) + parse(1) * 2;
    if parse(12) == 10 { println("ten"); }
    @intCast(a)
}
"""
    parsed = {"name": "parse", "type": "Parsed", "wrap": "Parsed { value: $value, ok: true }"}
    result = change(parse, {**parsed, "call": "$call.value"}, [
        "fn parse(x: u32) -> Parsed {",
        "        return Parsed { value: 10, ok: true }; // most",
        "        0 => Parsed { value: 1 + 2, ok: true },",
        "        1 => { let y = x + 1; Parsed { value: y, ok: true } },",
        "        _ => if x == 5 { Parsed { value: parse(x - 1).value, ok: true } } else { @panic(\"no\") },",
        "    let a = parse(5 - 5).value + parse(1).value * 2;",
        "    if parse(12).value == 10 { println(\"ten\"); }",
    ])
    assert result["changed"] == [{"name": "main.rue::parse", "values": 4, "calls": 4}], result
    assert result["rewrittenCalls"] == 4 and "behaviour" not in result, result
    # Without `call` the dry run says which calls no longer fit.
    result, _ = run_on_files(process, "change-return-type", parse, parsed, commit=False)
    assert any("expected Parsed" in row for row in result["newDiagnostics"]), result
    refused(parse, parsed, "new-diagnostics")

    # A function that returned nothing does where it ends, and at `return`.
    unit = """fn note(x: i32) {
    if x == 0 { return; }
    println("note")
    // done
}
fn empty() {}
fn one() { println("x"); }
fn spin() { loop { return; } }
fn main() -> i32 { note(0); note(1); empty(); one(); spin(); 0 }
"""
    result = change(unit, {"name": ["note", "empty", "one", "spin"], "type": "bool", "wrap": "{ let u = $value; u == () }"}, [
        "fn note(x: i32) -> bool {",
        "    if x == 0 { return { let u = (); u == () }; }",
        "    println(\"note\");",
        "    { let u = (); u == () }",
        "fn empty() -> bool { { let u = (); u == () } }",
        "fn one() -> bool { println(\"x\"); { let u = (); u == () } }",
        "fn spin() -> bool { loop { return { let u = (); u == () }; } }",
    ])
    assert [row["values"] for row in result["changed"]] == [2, 1, 1, 1], result

    # Parentheses where the text around needs them, from the inside out.
    plain = "fn f(n: i32) -> i32 { if n == 0 { return 1 + 1; } return f(n - 1); }\nfn main() -> i32 { f(3) * 3 }\n"
    change(plain, {"name": "f", "type": "i32", "wrap": "$value * 2", "call": "$call + 1"}, [
        "fn f(n: i32) -> i32 { if n == 0 { return (1 + 1) * 2; } return (f(n - 1) + 1) * 2; }",
        "fn main() -> i32 { (f(3) + 1) * 3 }",
    ], same=False)
    method = "struct S { v: i32, fn get(borrow self) -> i32 { self.v } fn dbl(borrow self) -> i32 { self.get() * 2 } }\nfn main() -> i32 { let s = S { v: 3 }; s.dbl() + s.get() }\n"
    result = change(method, {"name": "main.rue::S.*", "type": "i32", "wrap": "$value + 1", "call": "$call - 1"}, [
        "fn main() -> i32 { let s = S { v: 3 }; s.dbl() - 1 + (s.get() - 1) }",
    ])
    assert result["matched"] == [{"name": "main.rue::S.*", "functions": 2}], result
    generic = "fn f(comptime T: type, x: T) -> T { x }\nfn main() -> i32 { f(i32, 3) + f(i32, 4) }\n"
    change(generic, {"name": "f", "type": "T", "wrap": "{ let y = $value; y }"}, ["fn f(comptime T: type, x: T) -> T { { let y = x; y } }"])

    # `call` is written as in the function's module, `sites` as at the call.
    modules = {
        "main.rue": "const m = @import(\"sub/m.rue\");\nfn other() -> i32 { m.f(2) }\nfn main() -> i32 { m.f(1) + other() }\n",
        "sub/m.rue": "pub struct B { v: i32 }\npub fn f(x: i32) -> i32 { x + 1 }\npub fn un(b: B) -> i32 { b.v }\nfn hid(b: B) -> i32 { b.v }\n",
    }
    boxed = {"name": "f", "type": "B", "wrap": "B { v: $value }"}
    change(modules, {**boxed, "call": "un($call)", "sites": [{"in": "other", "value": "$call.v"}]}, [
        "fn other() -> i32 { m.f(2).v }",
        "fn main() -> i32 { m.un(m.f(1)) + other() }",
        "pub fn f(x: i32) -> B { B { v: x + 1 } }",
    ])
    detail = refused(modules, {**boxed, "call": "hid($call)"}, "needs-decision")
    assert detail["count"] == 2 and "private" in detail["sites"][0]["reason"], detail
    refused(modules, {**boxed, "sites": [{"in": "nowhere", "value": "$call.v"}]}, "no-such-site")
    hidden = "struct B { v: i32 }\nfn mk(x: i32) -> B { B { v: x } }\nfn f(%s: i32) -> i32 { 1 }\nfn main() -> i32 { let %s = 2; f(3) }\n"
    for names in [("mk", "a"), ("a", "mk")]:
        detail = refused(hidden % names, {"name": "f", "type": "B", "wrap": "mk($value)", "call": "mk($call.v).v"}, "needs-decision")
        assert detail["count"] == 1 and "the local declared on line" in detail["sites"][0]["reason"], detail
    refused("fn mk(x: i32) -> i32 { x }\nfn f() { let mk = 2; }\nfn main() -> i32 { f(); 0 }\n", {"name": "f", "type": "i32", "wrap": "{ let u = $value; mk(1) }"}, "needs-decision")

    # A number's type comes from the code around it.
    small = "fn f(a: bool) -> u8 { if a { 100 + 100 } else { 7 } }\nfn main() -> i32 { let x = f(false); if x > 5 { 1 } else { 2 } }\n"
    back = "{ let n: u8 = @intCast($call); n }"
    detail = refused(small, {"name": "f", "type": "u32", "call": back}, "type-change")
    assert detail[0][1][:2] == [1, 30], detail
    refused("fn w(x: u32) -> u32 { x }\n" + small, {"name": "f", "type": "u32", "wrap": "w($value)", "call": back}, "type-change")
    narrow = small.replace("100 + 100", "100")
    detail = refused(narrow, {"name": "f", "type": "u32"}, "type-change")
    assert detail[0][1][0] == 2, detail
    # Also where the call is the first thing in what changes.
    refused("fn f() -> u8 { 7 }\nfn main() -> i32 { if f() + 200 > 5 { 1 } else { 2 } }\n", {"name": "f", "type": "u32"}, "type-change")
    change(narrow, {"name": "f", "type": "u32", "call": back}, ["fn f(a: bool) -> u32 { if a { 100 } else { 7 } }"])
    result = change(small, {"name": "f", "type": "u32", "allowTypeChange": True}, ["fn f(a: bool) -> u32 { if a { 100 + 100 } else { 7 } }"])
    assert "allowTypeChange" in result["behaviour"][0], result

    # `?` returns what it finds.
    tried = """const std = @import("std");
const R = std.result.Result(i32, i32);
fn half(x: i32) -> R { if x < 0 { R.Err(1) } else { R.Ok(x / 2) } }
fn next(x: i32) -> R { let h = half(x)?; R.Ok(h + 1) }
fn main() -> i32 { match next(4) { R.Ok(v) => v, R.Err(e) => e } }
"""
    result = change(tried, {"name": "next", "type": "R", "wrap": "{ let r = $value; r }"}, ["fn next(x: i32) -> R { let h = half(x)?; { let r = R.Ok(h + 1); r } }"])
    assert "1 `?` in `main.rue::next`" in result["behaviour"][0], result

    tiny = "fn f() -> i32 { 1 }\nfn main() -> i32 { f() }\n"
    # A name in what is wrapped means what it did.
    one = {"name": "f", "type": "i32"}
    taken = "fn f(x: i32) -> i32 { let z = x + 1; z }\nfn main() -> i32 { let y = 1; f(y) }\n"
    for text in [{"wrap": "{ let z = 5; $value }"}, {"call": "{ let y = 5; $call }"}]:
        refused(taken, {**one, **text}, "capture")
    result = change(taken, {**one, "call": "$call + k"} | {"sites": [{"in": "main", "value": "$call + y"}]}, ["fn main() -> i32 { let y = 1; f(y) + y }"], same=False)
    assert "`y` in sites[0].value" in result["behaviour"][0], result

    for source, arguments, wanted, same in [
        # A function inside returns for itself.
        ("fn f() -> i32 { let T = struct { v: i32, fn g(borrow self) -> i32 { return self.v; } }; let t = T { v: 4 }; t.g() }\nfn main() -> i32 { f() }\n",
         {**one, "wrap": "$value + 1"}, "fn f() -> i32 { let T = struct { v: i32, fn g(borrow self) -> i32 { return self.v; } }; let t = T { v: 4 }; t.g() + 1 }", False),
        ("enum E { A, B }\nstruct W { v: i32 }\nfn f(e: E) -> i32 { match e { E.A => 1, E.B => 2 } }\nfn main() -> i32 { f(E.A) + f(E.B) }\n",
         {"name": "f", "type": "W", "wrap": "W { v: $value }", "call": "$call.v"}, "fn f(e: E) -> W { match e { E.A => W { v: 1 }, E.B => W { v: 2 } } }", True),
        # `{ .. } + 0` would end early where a statement starts.
        ("fn f() -> i32 { 1 }\nfn main() -> i32 { f(); let a = f(); a }\n",
         {**one, "call": "{ let b = $call; b } + 0"}, "fn main() -> i32 { ({ let b = f(); b } + 0); let a = { let b = f(); b } + 0; a }", True),
        ("fn f(n: i32) -> i32 { if n == 0 { return 1; } return f(n - 1); }\nfn main() -> i32 { f(3) }\n",
         {**one, "wrap": "$value * 2", "sites": [{"in": "f", "value": "$call + 1"}]}, "fn f(n: i32) -> i32 { if n == 0 { return 1 * 2; } return (f(n - 1) + 1) * 2; }", False),
        ("fn f(x: i32) {\n    if x == 1 {\n        println(\"one\");\n    }\n}\nfn main() -> i32 { f(1); 0 }\n", {"name": "f", "type": "bool", "wrap": "$value == ()"}, "    }\n    () == ()\n}", True),
        ("fn f() {\n}\nfn g() {\n\tprintln(\"a\");\n}\nfn main() -> i32 { f(); g(); 0 }\n", {"name": "f", "type": "bool", "wrap": "$value == ()"}, "{\n\t() == ()\n}", True),
        # The old type is still used elsewhere, and a field of what is read.
        ("struct Q { x: i32 }\nstruct B { v: Q }\nfn f() -> Q { Q { x: 1 } }\nfn k(q: Q) -> i32 { q.x }\nfn main() -> i32 { k(f()) + f().x }\n",
         {"name": "f", "type": "B", "wrap": "B { v: $value }", "call": "$call.v"}, "fn main() -> i32 { k(f().v) + f().v.x }", True),
    ]:
        result, after = run_on_files(process, "change-return-type", source, arguments)
        assert "refused" not in result and wanted in after, (result, after)
        assert (program_output(source) == program_output(after)) == same, after
    # So in a function that nothing calls.
    _, after = run_on_files(process, "change-return-type", tiny + "fn dead() { return; }\n", {"name": "dead", "type": "bool", "wrap": "$value == ()"})
    assert "fn dead() -> bool { return () == (); }" in after, after

    # What starts or ends with the call is compared too.
    for text in ["f() + 200", "200 + f()"]:
        source = "fn id(x: u32) -> u32 { x }\nfn f() -> u8 { 7 }\nfn main() -> i32 { if %s > 5 { 1 } else { 2 } }\n" % text
        refused(source, {"name": "f", "type": "u32", "call": "id($call)"}, "type-change")
    refused("struct S { v: i32, fn at(borrow self) -> borrow i32 { yield self.v; } }\nfn main() -> i32 { let s = S { v: 3 }; s.at() + 0 }\n", {"name": "S.at", "type": "u32"}, "not-supported")
    refused("fn f(comptime k: i32) -> i32 { k }\nfn main() -> i32 { let a: [i32; f(2)] = [1, 2]; a[0] + f(1) }\n", {**one, "call": "$call + 0", "unverified": "include"}, "not-supported")
    # One call in a generic's body, of two functions.
    both = {
        "main.rue": "const a = @import(\"a.rue\");\nconst b = @import(\"b.rue\");\nfn g(comptime T: type, borrow t: T) -> i32 { t.m() }\nfn main() -> i32 { g(a.A, borrow a.A { v: 1 }) + g(b.B, borrow b.B { v: 2 }) }\n",
        "a.rue": "pub fn un(x: i32) -> i32 { x }\npub struct A { v: i32, fn m(borrow self) -> i32 { self.v } }\n",
        "b.rue": "pub fn un(x: i32) -> i32 { x }\npub struct B { v: i32, fn m(borrow self) -> i32 { self.v } }\n",
    }
    refused(both, {"name": ["A.m", "B.m"], "type": "i32", "call": "un($call)"}, "conflicting-calls")
    change(both, {"name": ["A.m", "B.m"], "type": "i32", "call": "$call + 0"}, ["fn g(comptime T: type, borrow t: T) -> i32 { t.m() + 0 }"])

    for wrap in ["1", "$value + $value", "S { $value: 1 }", "\"$value\"", "$value; 2", "x.$value", "$valued"]:
        refused(tiny, {"name": "f", "type": "i32", "wrap": wrap}, "bad-arguments")
    refused(tiny, {"name": "f", "type": "i32 }"}, "bad-arguments")
    # Only code has holes, and a function that returned nothing needs none.
    nothing = "fn g() { println(\"g\"); }\nfn f(x: i32) {\n    if x == 1 { return; }\n    if x == 2 { return g(); }\n    println(\"f\")\n}\nfn main() -> i32 { f(1); f(2); f(3); 0 }\n"
    for wrap, bare, given, last in [
        ("7", "7", "{ g(); 7 }", "7"),
        ("x * 2", "x * 2", "{ g(); x * 2 }", "x * 2"),
        ("{ $value; 7 }", "{ (); 7 }", "{ g(); 7 }", "{ (); 7 }"),
    ]:
        change(nothing, {"name": "f", "type": "i32", "wrap": wrap}, [f"    if x == 1 {{ return {bare}; }}", f"    if x == 2 {{ return {given}; }}", "    println(\"f\");", f"    {last}"])
    change(nothing, {"name": "f", "type": "str", "wrap": "\"$value \\\" $value\""}, ["    if x == 1 { return \"$value \\\" $value\"; }"])
    change(tiny, {"name": "f", "type": "str", "wrap": "{ let _n = $value; \"$value\" }", "call": "if $call == \"$call\" { 0 } else { 1 }"}, ["fn f() -> str { { let _n = 1; \"$value\" } }"])
    result, _ = run_on_files(process, "change-return-type", tiny, {"name": "f", "type": "i32"}, commit=False)
    assert "nothing to change" in result["note"], result
    plain = tiny + "fn dead() -> i32 { f() }\n"
    dead = plain.replace("dead()", "dead(comptime T: type)")
    more = {"name": "f", "type": "i32", "wrap": "$value + 1", "call": "$call - 1"}
    refused(dead, more, "unverified-sites")
    change(plain, more, ["fn dead() -> i32 { f() - 1 }"])
    # What is written there is checked: the caller still says i32.
    for unverified in ("refuse", "include"):
        wrong = {"name": "f", "type": "bool", "wrap": "$value > 0", "allowTypeChange": True, "unverified": unverified}
        refused("fn f() -> i32 { 1 }\nfn main() -> i32 { 0 }\nfn dead() -> i32 { f() }\n", wrong, "new-diagnostics")
    result = change(dead, {**more, "unverified": "include"}, ["fn dead(comptime T: type) -> i32 { f() - 1 }"])
    assert "not type-checked" in result["behaviour"][0], result
    refused("fn f() -> i32 { 3 }\nfn ap(g: fn() -> i32) -> i32 { g() }\nfn main() -> i32 { ap(f) }\n", more, "function-reference")
    refused("fn f() -> i32 { 2 }\nfn main() -> i32 { let a: [i32; f()] = [1, 2]; a[0] + f() }\n", more, "unverified-sites")
    close(process)


def inline_variable_tests():
    """inline-variable: the value where the name was, if it is the same there."""
    process = server()

    def inline(before, wanted, head="", **extra):
        source = in_main(before, head)
        result, after = run_on_files(process, "inline-variable", source, {"in": "main", "name": "d", **extra})
        assert "refused" not in result, (before, result)
        assert main_body(after) == wanted, (result, after)
        same = program_output(source) == program_output(after)
        assert same or result["behaviourMayChange"], after
        return result, same

    def refused(before, reason, head="", **extra):
        result, _ = run_on_files(process, "inline-variable", in_main(before, head), {"in": "main", "name": "d", **extra})
        return refused_as(result, reason)

    for head, before, wanted in [
        ("", "let x = 3;\nlet d = x + 1; // why\nd * 2 + d", "let x = 3;\n// why\n(x + 1) * 2 + (x + 1)"),
        ("", "let x = 3;\n// the sum\nlet d = x + 1;\nd", "let x = 3;\n// the sum\nx + 1"),
        (SAY, "let d = say(1);\nlet r = 3;\nd + r", "let r = 3;\nsay(1) + r"),
        (SAY, "let d = say(1);\nif d > 4 { 1 } else { 0 }", "if say(1) > 4 { 1 } else { 0 }"),
        (SAY, "let d = say(3);\nfor i in [d, 2] { @dbg(i); }\n0", "for i in [say(3), 2] { @dbg(i); }\n0"),
        # What it does is still done when nothing uses it.
        (SAY, "let d = say(1);\n0", "say(1);\n0"),
        ("", "let x = 4;\nlet d = x;\nx", "let x = 4;\nx"),
        ("struct P { d: i32 }\n", "let d = 3;\nlet p = P { d };\np.d", "let p = P { d: 3 };\np.d"),
        ("struct P { a: i32 }\n", "let d = P { a: 3 };\nif d.a == 3 { 1 } else { 0 }", "if (P { a: 3 }).a == 3 { 1 } else { 0 }"),
        ("", "let b = 3;\nlet d = if b > 2 { 5 } else { 6 };\nd + 1", "let b = 3;\n(if b > 2 { 5 } else { 6 }) + 1"),
        ("", "let x = 1; let d = x + 1; { let x = d; x }", "let x = 1; { let x = x + 1; x }"),
        (GUARD, "let d = make(1);\nlet a = eat(d);\n@dbg(50);\na", "let a = eat(make(1));\n@dbg(50);\na"),
        (GUARD, "let g = make(3);\nlet d = g;\n@dbg(1);\neat(d)", "let g = make(3);\n@dbg(1);\neat(g)"),
        (STD_LIST, "let mut v = L.new();\nv.push(1);\nlet d = v.len();\n@dbg(v.get_or(0, 9));\nif d > 0 { @dbg(d); }\n0", "let mut v = L.new();\nv.push(1);\n@dbg(v.get_or(0, 9));\nif v.len() > 0 { @dbg(v.len()); }\n0"),
        # A number is of the type that the code around it says.
        ("", "let d: u64 = 2;\nlet e: u64 = 5 + d;\n@intCast(e)", "let e: u64 = 5 + 2;\n@intCast(e)"),
        ("", "let d: u64 = 1;\nlet a = [1, 2];\na[d]", "let a = [1, 2];\na[1]"),
    ]:
        result, same = inline(before, wanted, head)
        assert same and not result["behaviourMayChange"], result
    twice = "let d = 2;\n{ let d = 3; @dbg(d); }\nd"
    assert len(refused(twice, "ambiguous")["lines"]) == 2
    inline(twice, "{ let d = 3; @dbg(d); }\n2", line=2)
    inline(twice, "let d = 2;\n{ @dbg(3); }\nd", line=3)
    elsewhere, _ = run_on_files(process, "inline-variable", in_main(twice), {"in": "main", "name": "d", "line": 4})
    assert len(refused_as(elsewhere, "not-found")["lines"]) == 2 and "declares it on lines 2, 3" in elsewhere["message"], elsewhere

    # A value that nothing uses goes when it only computes something.
    for value in ["3 + 4", "-(3 * 4) / 5"]:
        result, _ = inline(f"let d = {value};\n0", "0")
        assert not result["behaviourMayChange"], result
    for value in ["x + 4", "[1, 2][x]", "2147483647 + x - 1"]:
        result, _ = inline(f"let x = 1;\nlet d = {value};\n0", "let x = 1;\n0" if "[" not in value else "let x = 1;\n[1, 2][x];\n0")
        assert result["behaviourMayChange"] == ("[" not in value), result
    # A constant that does not fit stops the program on the way.
    result, same = inline("let d = 2147483647 + 1 - 1;\n0", "0")
    assert not same and result["behaviourMayChange"], result
    inline("let d = sure(1);\n0", "sure(1);\n0", "fn sure(n: i32) -> i32 { @assert(n > 0); n }\n")
    result, same = inline("let d = G { x: 1 };\n@dbg(3);\n0", "G { x: 1 };\n@dbg(3);\n0", GUARD)
    assert not same and result["behaviourMayChange"], result
    result, same = inline("let g = make(1);\n{ let d = g; }\n@dbg(3);\n0", "let g = make(1);\n{ }\n@dbg(3);\n0", GUARD)
    assert not same and "stays in `g`" in result["behaviour"][1], result

    # What the compiler would not take is said in terms of the variable.
    detail = refused("let d = P { a: 3 };\nd.get()", "not-a-place", "struct P { a: i32, fn get(borrow self) -> i32 { self.a } }\n")
    assert "E0427" in detail["newDiagnostics"][0], detail
    refused("let x = 3;\nlet d: u8 = @intCast(x);\n@dbg(d);\n0", "needs-type")
    result, _ = run_on_files(process, "inline-variable", in_main("let a = [1, 2];\nlet d = 5;\nif a[0] == 2 { a[d] } else { 0 }"), {"in": "main", "name": "d"})
    refused_as(result, "new-diagnostics")
    assert "does not take `5` where it is used, first on line 4" in result["message"], result

    # Dropped, or trapping, at another time.
    result, same = inline("let d = make(1);\nlet a = peek(borrow d);\n@dbg(50);\na", "let a = peek(borrow make(1));\n@dbg(50);\na", GUARD)
    assert not same and "dropped where it is used" in result["behaviour"][1], result
    result, same = inline("let a = [1, 2];\nlet i: u64 = 5;\nlet d = a[i];\nif a[0] == 2 { d } else { 0 }", "let a = [1, 2];\nlet i: u64 = 5;\nif a[0] == 2 { a[i] } else { 0 }")
    assert not same and "stops the program" in result["behaviour"][1], result

    changed = refused("let mut x = 3;\nlet d = x + 1;\nx = 9;\nd + x", "order")
    assert changed[0][:2] == [4, 5], changed
    refused("let d = say(1);\nlet r = say(3);\nd + r", "order", SAY)
    refused("let d = say(1);\nd + d", "used-again", SAY)
    refused("let d = make(1);\npeek(borrow d) + peek(borrow d)", "used-again", GUARD)
    refused("let d = say(1);\nif say(2) == 2 { d } else { 0 }", "not-always-evaluated", SAY)
    refused("let d = say(1);\nlet mut i = 0;\nwhile i < 2 { i = i + d; }\ni", "evaluated-again", SAY)
    refused("let mut i = 0;\nlet d = i + 4;\nwhile i < d { i = i + 1; }\ni", "order")
    refused("let mut v = L.new();\nlet d = v.len();\nv.push(1);\n@intCast(d)", "order", STD_LIST)
    # Through a pointer, through a `fn` parameter, past a return.
    refused("let mut x = 1;\nlet p = checked { @raw_mut(x) };\nlet d = rd(p);\nwr(p, 5);\nd", "order", POINTED)
    refused("let d = ap(say);\nlet r = say(3);\nd + r", "order", SAY + "fn f(n: i32) -> i32 { n }\nfn ap(f: fn(i32) -> i32) -> i32 { f(7) }\n")
    refused("let d = twice(1);\nlet r = say(3);\nd + r", "order", SAY + "fn twice(n: i32) -> i32 { say(n) }\n")
    # What is made and only lent is dropped there.
    refused("let d = peek(borrow G { x: 1 });\n@dbg(3);\nd", "order", GUARD)
    refused("let d = 5;\nlet p = checked { @raw(d) };\nchecked { @ptr_read(p) }", "not-supported")
    refused("let d = say(1);\nlet c = 2;\nif c == 2 { return 0; }\nd", "not-always-evaluated", SAY)
    refused("let d = G { x: 1 };\npeek(borrow d) + peek(borrow d)", "used-again", GUARD)
    refused("let mut d = 1;\nd = 2;\nd", "assigned")
    refused("let mut d = 1;\nnext(inout d)", "assigned", SAY)
    detail = refused("let x = 1;\nlet d = x + 1;\n{ let x = 9; @dbg(x); d }", "capture")
    assert detail[0][:2] == [4, 27], detail
    refused("0", "not-found")
    # A type would change: of the sum, of a variable, of what is printed.
    for rest in ["let e = d + d;\n@intCast(e)", "let m = d;\nlet e = m + 100;\n@intCast(e)", "let mut x = 0;\nx = d;\n@dbg(x);\n0"]:
        refused("let d: u8 = 200;\n" + rest, "type-change")

    # Methods of a type that a function builds, and back again.
    built = """fn Box(comptime T: type) -> type { struct { v: T, n: i32,
    fn get(borrow self) -> i32 { let t = self.n * 2; t + self.n * 2 }
    fn put(inout self, v: T) { let old = self.n; self.v = v; self.n = old + 1; }
} }
fn main() -> i32 { let mut b = Box(u8) { v: 1, n: 2 }; b.put(4); b.get() }
"""
    result, after = refactored(process, "extract-variable", built, {"in": "Box.get", "snippet": "self.n * 2", "name": "d", "all": True})
    assert "{ let d = self.n * 2; let t = d; t + d }" in after and result["replaced"] == 2, after
    _, after = refactored(process, "inline-variable", after, {"in": "Box.get", "name": "t"})
    assert "{ let d = self.n * 2; d + d }" in after, after
    _, after = refactored(process, "inline-variable", after, {"in": "Box.get", "name": "d"})
    assert "{ self.n * 2 + self.n * 2 }" in after, after
    result, _ = run_on_files(process, "inline-variable", built, {"in": "Box.put", "name": "old"})
    refused_as(result, "order")
    close(process)


def extract_struct_tests():
    """extract-struct: the new struct, and every place that uses one of its fields."""
    process = server()

    def extract(source, arguments, wanted, may_change=False, same=True, options=()):
        """The program after it is `wanted`, and does what `source` did."""
        result, after = run_on_files(process, "extract-struct", source, arguments)
        assert "refused" not in result, (source, result)
        assert after == wanted, after
        assert result["behaviourMayChange"] is may_change and result["behaviourChanged"] is False, result
        if isinstance(source, str):
            assert (program_output(source, *options) == program_output(after, *options)) == same, after
        return result

    def refused(source, arguments, reason):
        return refused_as(run_on_files(process, "extract-struct", source, arguments), reason)

    at = {"type": "Body", "fields": ["x", "y"], "into": "Point", "name": "at"}
    # Reads, writes, loans, literals in both layouts, a copy, and shorthand.
    body = """// Bodies move.

/// One of them.
struct Body {
    name: str,
    // Where it is.
    x: i32, // across
    y: i32,
    mass: i32,

    fn new(x: i32, y: i32) -> Self { Self { name: "b", x, y, mass: 1 } }
    fn reach(borrow self) -> i32 { self.x * self.x + self.y }
}
fn push(inout n: i32, by: i32) { n += by; }
fn moved(borrow b: Body, by: i32) -> Body {
    Body {
        name: b.name,
        x: b.x + by, // further
        // the same
        y: b.y,

        mass: b.mass,
    }
}
fn twin(borrow b: Body) -> Body { Body { name: "t", x: b.x, y: b.y, mass: 2 } }
fn main() -> i32 {
    let mut b = Body.new(3, 4);
    b.x = 5;
    b.y += 1;
    push(inout b.x, b.y);
    let c = twin(borrow moved(borrow b, 2));
    println(c.name);
    @dbg(c.reach());
    (b.x + twin(borrow c).y) * c.mass
}
"""
    result = extract(body, at, """// Bodies move.

@copy
struct Point {
    // Where it is.
    x: i32, // across
    y: i32,
}

/// One of them.
struct Body {
    name: str,
    at: Point,
    mass: i32,

    fn new(x: i32, y: i32) -> Self { Self { name: "b", at: Point { x, y }, mass: 1 } }
    fn reach(borrow self) -> i32 { self.at.x * self.at.x + self.at.y }
}
fn push(inout n: i32, by: i32) { n += by; }
fn moved(borrow b: Body, by: i32) -> Body {
    Body {
        name: b.name,
        at: Point {
            x: b.at.x + by, // further
            // the same
            y: b.at.y,
        },

        mass: b.mass,
    }
}
fn twin(borrow b: Body) -> Body { Body { name: "t", at: b.at, mass: 2 } }
fn main() -> i32 {
    let mut b = Body.new(3, 4);
    b.at.x = 5;
    b.at.y += 1;
    push(inout b.at.x, b.at.y);
    let c = twin(borrow moved(borrow b, 2));
    println(c.name);
    @dbg(c.reach());
    (b.at.x + twin(borrow c).at.y) * c.mass
}
""")
    assert result["declared"] == "@copy struct Point { x, y }" and result["field"] == "Body.at", result
    assert result["sites"]["literals"] == 3 and result["sites"]["copiedWhole"] == 1, result
    assert any("`Point` is @copy" in line for line in result["behaviour"]), result

    # Fields that are apart in the declaration and in literals: nothing is
    # evaluated in another order where that could show.
    apart = """struct T { a: i32, b: i32, c: i32, d: i32 }
fn say(n: i32) -> i32 { @dbg(n); n }
fn main() -> i32 {
    let v = 7;
    let t = T { d: v, b: say(2), a: v, c: 3 };
    let u = T {
        a: say(1),
        d: 4,
        b: v,
        c: say(3),
    };
    t.a + t.b + t.c * u.a + u.d
}
"""
    ad = {"type": "T", "fields": ["d", "a"], "into": "N", "name": "n"}
    extract(apart, ad, """@copy
struct N { a: i32, d: i32 }

struct T { n: N, b: i32, c: i32 }
fn say(n: i32) -> i32 { @dbg(n); n }
fn main() -> i32 {
    let v = 7;
    let t = T { n: N { d: v, a: v }, b: say(2), c: 3 };
    let u = T {
        n: N {
            a: say(1),
            d: 4,
        },
        b: v,
        c: say(3),
    };
    t.n.a + t.b + t.c * u.n.a + u.n.d
}
""")
    traps = apart.replace("a: v,", "a: v / v,")
    result, _ = run_on_files(process, "extract-struct", traps, ad, commit=False)
    assert result["behaviourMayChange"] is True and any(line.startswith("MAY CHANGE: ") and "main.rue:5 main: `a: v / v` is now evaluated before `b: say(2)`" in line for line in result["behaviour"]), result
    detail = refused(apart.replace("a: v,", "a: say(1),"), ad, "needs-decision")
    assert "`a: say(1)` would be evaluated before `b: say(2)`" in detail["sites"][0]["reason"], detail

    # Patterns take the new struct out, and then that apart. They are still a
    # preview, so the tool does not see the program checked.
    unseen = {"unverified": "include", "allowUnchecked": True}
    patterns = ("--preview", "struct_patterns")
    drops = """const std = @import("std");
const Option = std.option.Option;
struct D { n: i32 }
drop fn D(self) { @dbg(self.n); }
struct T { a: D, b: i32, c: D }
fn mk(n: i32) -> T { T { a: D { n }, b: n, c: D { n: n + 1 } } }
fn take(t: T) -> i32 {
    let T { a, b: at, c: mut z } = t; // apart
    z.n += a.n;
    at
}
fn drop_some() { let T { a: _, b: _, c } = mk(30); @dbg(c.n); }
fn maybe(o: Option(T)) -> i32 {
    match o {
        Option(T).Some(T { a, b, c: _ }) => a.n + b,
        Option(T).None => 0,
    }
}
fn main() -> i32 {
    let held = mk(50);
    drop_some();
    take(mk(10)) + maybe(Option(T).Some(mk(20))) + held.c.n
}
"""
    bc = {"type": "T", "fields": ["b", "c"], "into": "Rest", "name": "at"}
    result = extract(drops, {**bc, **unseen}, """const std = @import("std");
const Option = std.option.Option;
struct D { n: i32 }
drop fn D(self) { @dbg(self.n); }
struct Rest { b: i32, c: D }

struct T { a: D, at: Rest }
fn mk(n: i32) -> T { T { a: D { n }, at: Rest { b: n, c: D { n: n + 1 } } } }
fn take(t: T) -> i32 {
    let T { a, at: at_2 } = t; // apart
    let Rest { b: at, c: mut z } = at_2;
    z.n += a.n;
    at
}
fn drop_some() { let T { a: _, at } = mk(30); let Rest { b: _, c } = at; @dbg(c.n); }
fn maybe(o: Option(T)) -> i32 {
    match o {
        Option(T).Some(T { a, at }) => { let Rest { b, c: _ } = at; a.n + b },
        Option(T).None => 0,
    }
}
fn main() -> i32 {
    let held = mk(50);
    drop_some();
    take(mk(10)) + maybe(Option(T).Some(mk(20))) + held.at.c.n
}
""", options=patterns)
    assert result["sites"]["patterns"] == 3 and result["declared"] == "struct Rest { b, c }", result
    # What cannot be copied is moved field by field, as it was.
    moved = """struct D { n: i32 }
struct T { a: D, b: D, c: i32 }
fn next(t: T) -> T { T { a: t.a, b: t.b, c: t.c + 1 } }
fn main() -> i32 { let t = next(T { a: D { n: 1 }, b: D { n: 2 }, c: 3 }); t.a.n + t.b.n + t.c }
"""
    result, after = run_on_files(process, "extract-struct", moved, {"type": "T", "fields": ["a", "b"], "into": "N", "name": "n"})
    assert "T { n: N { a: t.n.a, b: t.n.b }, c: t.c + 1 }" in after and program_output(after) == program_output(moved), (result, after)
    # Generic code that reads the field of two types.
    both = """struct T { a: i32, b: i32 }
struct U { a: i32 }
fn get(comptime V: type, v: V) -> i32 { v.a }
fn main() -> i32 { get(T, T { a: 1, b: 2 }) + get(U, U { a: 3 }) }
"""
    detail = refused(both, {"type": "T", "fields": ["a"], "into": "N", "name": "n"}, "needs-decision")
    assert "generic code reads a field of this name of other types too" in detail["sites"][0]["reason"], detail
    # Fields with destructors that change places are dropped in another order.
    ac = {"type": "T", "fields": ["a", "d"], "into": "Ends", "name": "ends"}
    order = """struct D { n: i32 }
drop fn D(self) { @dbg(self.n); }
struct T { a: D, b: D, d: D }
fn main() -> i32 {
    let t = T { a: D { n: 1 }, b: D { n: 2 }, d: D { n: 3 } };
    0
}
"""
    result, after = run_on_files(process, "extract-struct", order, ac)
    assert result["behaviourMayChange"] is True and any(line.startswith("MAY CHANGE: a `T` now drops its fields with destructors in the order `a`, `d`, `b`") for line in result["behaviour"]), result
    assert program_output(order) != program_output(after), after
    result, _ = run_on_files(process, "extract-struct", order.replace("b: D,", "b: i32,").replace("D { n: 2 }", "2"), ac)
    assert result["behaviourMayChange"] is False, result
    taken = order.replace("    0\n", "    let T { d, b, a } = t;\n    0\n")
    result, _ = run_on_files(process, "extract-struct", taken, {**ac, **unseen})
    assert any("main.rue:6 main: values with destructors that the pattern takes apart" in line for line in result["behaviour"]), result

    # Other files name the new struct as they name the old one.
    files = {
        "main.rue": """const model = @import("model.rue");
const T = @import("model.rue").T;
const far = @import("far.rue");
fn main() -> i32 { let t = T { a: 1, b: 2, c: 3 }; let u = model.T { a: t.a, b: 1, c: 1 }; far.sum(t) + u.b }
""",
        "model.rue": "pub struct T { a: i32, b: i32, c: i32 }\n",
        "far.rue": """const T = @import("model.rue").T;
pub fn sum(t: T) -> i32 { let s = T { a: t.c, b: t.b, c: 0 }; s.a + s.b }
""",
    }
    ab = {"type": "T", "fields": ["a", "b"], "into": "N", "name": "n"}
    extract(files, ab, {
        "main.rue": """const model = @import("model.rue");
const T = @import("model.rue").T;
const far = @import("far.rue");
fn main() -> i32 { let t = T { n: model.N { a: 1, b: 2 }, c: 3 }; let u = model.T { n: model.N { a: t.n.a, b: 1 }, c: 1 }; far.sum(t) + u.n.b }
""",
        "model.rue": "@copy\npub struct N { a: i32, b: i32 }\n\npub struct T { n: N, c: i32 }\n",
        "far.rue": """const T = @import("model.rue").T;
const N = @import("model.rue").N;
pub fn sum(t: T) -> i32 { let s = T { n: N { a: t.c, b: t.n.b }, c: 0 }; s.n.a + s.n.b }
""",
    })
    # A local that hides the name it would take.
    hidden = {**files, "main.rue": files["main.rue"].replace("let t = T {", "let model = 1; let t = T {").replace("model.T {", "T {")}
    detail = refused(hidden, ab, "needs-decision")
    assert "`model` is the local declared on line 4 here" in detail["sites"][0]["reason"], detail
    detail = refused({**files, "far.rue": files["far.rue"] + "const N: i32 = 1;\n"}, ab, "needs-decision")
    assert "this file already has a declaration named `N`" in detail["sites"][0]["reason"], detail

    # What cannot be grouped.
    two = "struct T { a: i32, b: i32 }\nstruct N { z: i32 }\nfn main() -> i32 { let t = T { a: 1, b: 2 }; t.a + t.b }\n"
    refused(two, ab, "name-taken")
    free = two.replace("struct N { z: i32 }\n", "")
    refused(free, {**ab, "fields": ["a"], "name": "b"}, "name-taken")
    refused(free, {**ab, "fields": ["a", "z"]}, "unknown-field")
    refused(free, {**ab, "fields": []}, "bad-arguments")
    refused(free, {**ab, "fields": ["a", "a"]}, "bad-arguments")
    refused(free, {**ab, "into": "fn"}, "bad-name")
    # `@repr(c)` is still a preview, so the tool does not see the struct yet.
    result, _ = run_on_files(process, "extract-struct", "@repr(c)\n" + free, ab)
    assert result["refused"] in ("not-found", "not-supported"), result
    # A name of the old field may stay: the field of all of them too.
    extract(free, {**ab, "name": "a"}, """@copy
struct N { a: i32, b: i32 }

struct T { a: N }
fn main() -> i32 { let t = T { a: N { a: 1, b: 2 } }; t.a.a + t.a.b }
""")
    measured = free.replace("t.a + t.b", "@intCast(@offset_of(T, b))")
    detail = refused(measured, ab, "needs-decision")
    assert "the offset of a field that moves" in detail["sites"][0]["reason"], detail
    result, _ = run_on_files(process, "extract-struct", measured, {**ab, "fields": ["a"]})
    assert result["behaviourMayChange"] is True and result["review"]["count"] == 1, result
    # Code that nothing calls, and code that nothing checks.
    dead = free + "fn dead(t: T) -> i32 { let u = T { a: 1, b: 2 }; t.b }\n"
    _, after = run_on_files(process, "extract-struct", dead, ab)
    assert after.endswith("fn dead(t: T) -> i32 { let u = T { n: N { a: 1, b: 2 } }; t.n.b }\n"), after
    dead = dead.replace("dead(t", "dead(comptime K: type, t")
    assert refused(dead, ab, "unverified-sites")["count"] == 1
    assert refused(free + "fn dead(comptime K: type, t: T) -> i32 { t.b }\n", ab, "unverified-sites")["count"] == 1
    _, after = run_on_files(process, "extract-struct", dead, {**ab, "unverified": "include"})
    assert after.endswith("fn dead(comptime K: type, t: T) -> i32 { let u = T { n: N { a: 1, b: 2 } }; t.n.b }\n"), after
    result, after = run_on_files(process, "extract-struct", dead, {**ab, "unverified": "skip"})
    assert after.endswith(dead[len(free):]) and result["possiblyAffected"]["count"] == 1 and result["unverified"]["count"] == 1, result
    # Line ends and tabs stay as they are.
    tabs = "struct T {\r\n\ta: i32,\r\n\tb: i32\r\n}\r\nfn main() -> i32 {\r\n\tlet t = T {\r\n\t\ta: 1,\r\n\t\tb: 2\r\n\t};\r\n\tt.a + t.b\r\n}\r\n"
    extract(tabs, {**ab, "fields": ["b"]}, "@copy\r\nstruct N {\r\n\tb: i32\r\n}\r\n\r\nstruct T {\r\n\ta: i32,\r\n\tn: N\r\n}\r\nfn main() -> i32 {\r\n\tlet t = T {\r\n\t\ta: 1,\r\n\t\tn: N {\r\n\t\t\tb: 2\r\n\t\t}\r\n\t};\r\n\tt.a + t.n.b\r\n}\r\n")
    # A failed assertion shows the fields where they are now.
    shown = "struct T { a: i32, b: i32 }\nfn main() -> i32 { let t = T { a: 1, b: 2 }; t.a + t.b }\ntest \"t\" { @assert_eq(T { a: 1, b: 2 }, T { a: 1, b: 2 }); }\n"
    result, _ = run_on_files(process, "extract-struct", shown, ab)
    assert any("prints the fields inside `n`" in line for line in result["behaviour"]), result
    close(process)


def convert_tests():
    """convert-to-method and convert-to-function: the declaration and every call."""
    process = server()

    def convert(tool, source, arguments, wanted, may_change=False, same=True):
        result, after = run_on_files(process, tool, source, arguments)
        assert "refused" not in result, (source, result)
        assert after == wanted, after
        assert result["behaviourMayChange"] is may_change and result["behaviourChanged"] is False, result
        if isinstance(source, str):
            assert (program_output(source) == program_output(after)) == same, after
        return result

    def refused(tool, source, arguments, reason):
        return refused_as(run_on_files(process, tool, source, arguments), reason)

    method, function = "convert-to-method", "convert-to-function"

    # A lent receiver, calls in one another and in itself, and shorthand.
    free = """struct Tree {
    depth: i32,
    at: [i32; 2]
}
struct Pair { tree: Tree, n: i32 }

// Counts.
/// How deep it is.
/// And more.
pub fn sum(borrow t: Tree, n: i32) -> i32 {
    if n == 0 { return t.depth; }
    // Deeper.
    sum(borrow t, n - 1) + t.at[0]
}
fn grow(by: i32, inout tree: Tree) { tree.depth += by; }
fn pair(tree: Tree, n: i32) -> Pair { Pair { tree, n } }
fn main() -> i32 {
    let mut t = Tree { depth: 1, at: [2, 3] };
    grow(sum(borrow t, sum(borrow t, 1)), inout t);
    let mut p = pair(t, 4);
    grow(
        p.n, // by this
        inout p.tree,
    );
    sum(borrow p.tree, 2)
}
"""
    result = convert(method, free, {"name": "sum"}, """struct Tree {
    depth: i32,
    at: [i32; 2],

    // Counts.
    /// How deep it is.
    /// And more.
    fn sum(borrow self, n: i32) -> i32 {
        if n == 0 { return self.depth; }
        // Deeper.
        self.sum(n - 1) + self.at[0]
    }
}
struct Pair { tree: Tree, n: i32 }

fn grow(by: i32, inout tree: Tree) { tree.depth += by; }
fn pair(tree: Tree, n: i32) -> Pair { Pair { tree, n } }
fn main() -> i32 {
    let mut t = Tree { depth: 1, at: [2, 3] };
    grow(t.sum(t.sum(1)), inout t);
    let mut p = pair(t, 4);
    grow(
        p.n, // by this
        inout p.tree,
    );
    p.tree.sum(2)
}
""")
    assert result["to"] == "Tree.sum" and result["receiver"] == "borrow self" and result["calls"] == 4, result
    assert any("other programs that call `sum`" in line for line in result["behaviour"]), result
    # One that is not the first, and one given away.
    _, after = run_on_files(process, method, free, {"name": "grow"})
    assert "    fn grow(inout self, by: i32) { self.depth += by; }\n}\n" in after, after
    assert "    t.grow(sum(borrow t, sum(borrow t, 1)));\n" in after and "    p.tree.grow(\n        p.n, // by this\n    );\n" in after, after
    assert program_output(after) == program_output(free), after
    _, after = run_on_files(process, method, free, {"name": "pair", "self": "tree"})
    assert "    fn pair(self, n: i32) -> Pair { Pair { tree: self, n } }\n}\n" in after and "let mut p = t.pair(4);" in after, after

    # There and back again.
    back = """struct Tree {
    depth: i32,
    at: [i32; 2],

    /// How deep it is.
    fn sum(borrow self, n: i32) -> i32 {
        if n == 0 { return self.depth; }
        self.sum(n - 1) + self.at[0]
    }

    fn twice(borrow self) -> i32 { self.sum(1) + Self.zero(self.sum(2)) }
    fn zero(n: i32) -> i32 { n - n }
}
fn main() -> i32 {
    let sums = 1;
    let t = Tree { depth: 1, at: [2, 3] };
    t.sum(t.twice()) + sums
}
"""
    there = """struct Tree {
    depth: i32,
    at: [i32; 2],

    fn twice(borrow self) -> i32 { sum(borrow self, 1) + Self.zero(sum(borrow self, 2)) }
    fn zero(n: i32) -> i32 { n - n }
}

/// How deep it is.
fn sum(borrow tree: Tree, n: i32) -> i32 {
    if n == 0 { return tree.depth; }
    sum(borrow tree, n - 1) + tree.at[0]
}
fn main() -> i32 {
    let sums = 1;
    let t = Tree { depth: 1, at: [2, 3] };
    sum(borrow t, t.twice()) + sums
}
"""
    result = convert(function, back, {"name": "Tree.sum"}, there)
    assert result["to"] == "main.rue::sum" and result["parameter"] == "borrow tree: Tree" and result["calls"] == 4, result
    _, again = run_on_files(process, method, there, {"name": "sum"})
    assert again.count("self.sum(") == 3 and "t.sum(t.twice())" in again and program_output(again) == program_output(back), again
    # Another name where the first is a local, or is taken.
    detail = refused(function, back.replace("let sums = 1;", "let sum = 1;").replace("+ sums", "+ sum"), {"name": "Tree.sum"}, "needs-decision")
    assert "`sum` is the local declared on line 15 here" in detail["sites"][0]["reason"], detail
    refused(function, back + "fn sum() {}\n", {"name": "Tree.sum"}, "name-taken")
    refused(function, back, {"name": "Tree.sum", "self": "n"}, "name-taken")
    refused(function, back, {"name": "Tree.zero"}, "not-a-method")
    refused(function, there, {"name": "sum"}, "not-a-method")
    _, after = run_on_files(process, function, back + "fn sum() {}\n", {"name": "Tree.sum", "newName": "total", "self": "t"})
    assert "fn total(borrow t: Tree, n: i32) -> i32 {\n    if n == 0 { return t.depth; }\n    total(borrow t, n - 1) + t.at[0]\n}" in after, after
    assert program_output(after) == program_output(back), after
    # `self` gets a name that nothing in the method has.
    named = "struct Tree { n: i32, fn f(self) -> i32 { let tree = 2; tree * self.n } }\nfn main() -> i32 { Tree { n: 4 }.f() }\n"
    result, after = run_on_files(process, function, named, {"name": "Tree.f"})
    assert "fn f(tree_2: Tree) -> i32 { let tree = 2; tree * tree_2.n }" in after and program_output(after) == program_output(named), after
    # The function of a private struct is private to its directory.
    away = {"main.rue": "const m = @import(\"lib/m.rue\");\nfn main() -> i32 { m.make().v() }\n",
            "lib/m.rue": "struct T { a: i32, fn v(self) -> i32 { self.a } }\npub fn make() -> T { T { a: 1 } }\n"}
    detail = refused(function, away, {"name": "T.v"}, "needs-decision")
    assert "`v` is private to the directory of" in detail["sites"][0]["reason"], detail
    # A name behind a value is no function's; one behind a module may be.
    beside = """const model = @import("model.rue");
struct T { tags: str, fn len(borrow self) -> u64 { self.tags.len() } }
fn more(model: str) -> u64 { model.len() }
fn main() -> i32 { let t = T { tags: "ab" }; @intCast(t.len() + t.tags.len() + more("c")) }
"""
    result, after = run_on_files(process, function, {"main.rue": beside, "model.rue": "pub fn one() {}\n"}, {"name": "T.len", "unverified": "skip"})
    assert "fn len(borrow t: T) -> u64 { t.tags.len() }" in after["main.rue"] and "@intCast(len(borrow t) + t.tags.len() + more(" in after["main.rue"], (result, after)
    for module in ["model", "@import(\"model.rue\")"]:
        hidden = beside + f"fn dead(comptime K: type) -> u64 {{ {module}.len() }}\n"
        refused(function, {"main.rue": hidden, "model.rue": "pub fn one() {}\n"}, {"name": "T.len", "unverified": "skip"}, "capture")
    hidden = beside + "fn dead(comptime K: type) -> u64 { let m = model; m.len() }\n"
    refused(function, {"main.rue": hidden, "model.rue": "pub fn one() {}\n"}, {"name": "T.len", "unverified": "skip"}, "capture")
    # The last of a struct's methods, on one line, and one that is `mut`.
    short = """struct D { n: i32, fn add(mut self, by: i32) -> i32 { self.n += by; self.n } }
drop fn D(self) { @dbg(self.n); }
struct E { n: i32,

    fn give(self) -> Self { Self { n: self.n + 1 } }
}
fn main() -> i32 { let e = E { n: 1 }.give(); D { n: e.n }.add(2) }
"""
    convert(function, short, {"name": "D.add"}, """struct D { n: i32 }

fn add(mut_d: D, by: i32) -> i32 { let mut d = d; d.n += by; d.n }
""".replace("mut_d", "d") + short[short.index("drop fn"):].replace("D { n: e.n }.add(2)", "add(D { n: e.n }, 2)"))
    convert(function, short, {"name": "E.give"}, short.replace("""struct E { n: i32,

    fn give(self) -> Self { Self { n: self.n + 1 } }
}
""", """struct E { n: i32 }

fn give(e: E) -> E { E { n: e.n + 1 } }
""").replace("E { n: 1 }.give()", "give(E { n: 1 })"))

    # Other files, and other names for it.
    files = {
        "main.rue": """const model = @import("model.rue");
const size = model.size;
const far = @import("far.rue");
fn main() -> i32 { let t = model.make(); size(t, 1) + model.size(t, 2) + far.use(t) }
""",
        "model.rue": """@copy
pub struct T { a: i32 }
pub fn make() -> T { T { a: 3 } }
pub fn size(t: T, n: i32) -> i32 { t.a * n }
""",
        "far.rue": "const T = @import(\"model.rue\").T;\npub fn use(t: T) -> i32 { @import(\"model.rue\").size(t, 5) }\n",
    }
    files["far.rue"] = files["far.rue"].replace("use(", "uses(")
    files["main.rue"] = files["main.rue"].replace("far.use(", "far.uses(")
    result, after = run_on_files(process, method, files, {"name": "model.rue::size"})
    assert after == {
        "main.rue": """const model = @import("model.rue");
const far = @import("far.rue");
fn main() -> i32 { let t = model.make(); t.size(1) + t.size(2) + far.uses(t) }
""",
        "model.rue": """@copy
pub struct T { a: i32,

    fn size(self, n: i32) -> i32 { self.a * n }
}
pub fn make() -> T { T { a: 3 } }
""",
        "far.rue": "const T = @import(\"model.rue\").T;\npub fn uses(t: T) -> i32 { t.size(5) }\n",
    }, (result, after)
    assert result["removedNames"]["count"] == 1, result
    result, again = run_on_files(process, function, after, {"name": "T.size"})
    assert "t: T, n: i32) -> i32 { t.a * n }" in again["model.rue"] and "pub fn size(" in again["model.rue"], again
    assert "model.size(t, 1) + model.size(t, 2)" in again["main.rue"], again
    assert again["far.rue"] == "const T = @import(\"model.rue\").T;\nconst size = @import(\"model.rue\").size;\npub fn uses(t: T) -> i32 { size(t, 5) }\n", again
    # The struct is in another module.
    apart = {"main.rue": "const m = @import(\"m.rue\");\nfn f(t: m.T) -> i32 { t.a }\nfn main() -> i32 { f(m.T { a: 1 }) }\n", "m.rue": "pub struct T { a: i32 }\n"}
    detail = refused(method, apart, {"name": "f"}, "other-module")
    assert detail["first"] == {"tool": "move", "name": "main.rue::f", "to": "m.rue"}, detail

    # What is evaluated in another order, and what is no place.
    order = """struct T { a: i32 }
fn say(n: i32) -> i32 { @dbg(n); n }
fn mk(n: i32) -> T { @dbg(n); T { a: n } }
fn f(n: i32, borrow t: T) -> i32 { n - t.a }
fn g(n: i32, t: T) -> i32 { n - t.a }
fn main() -> i32 {
    let t = T { a: 1 };
    let a = f(say(2), borrow t);
    a + g(4, mk(3))
}
"""
    result, after = run_on_files(process, method, order, {"name": "f"})
    assert "let a = t.f(say(2));" in after and program_output(after) == program_output(order), after
    _, after = run_on_files(process, method, order, {"name": "g"})
    assert "a + mk(3).g(4)" in after and program_output(after) == program_output(order), after
    detail = refused(method, order.replace("g(4,", "g(say(4),"), {"name": "g"}, "needs-decision")
    assert "`mk(3)` would be evaluated before `say(4)`" in detail["sites"][0]["reason"], detail
    result, _ = run_on_files(process, method, order.replace("g(4,", "g(4 / a,"), {"name": "g"}, commit=False)
    assert result["behaviourMayChange"] is True and any(line.startswith("MAY CHANGE: ") and "main.rue:9 main: `mk(3)` is now evaluated before `4 / a`" in line for line in result["behaviour"]), result
    # The place is lent as it is after the others; a copy is read before them.
    for lent, reason in [("f({ t.a = 5; 2 }, borrow t)", "f"), ("g({ t.a = 5; 2 }, t)", "g")]:
        source = order.replace("let t =", "let mut t =").replace("f(say(2), borrow t)", lent)
        detail = refused(method, source, {"name": reason}, "needs-decision")
        assert "`t` would be evaluated before `{ t.a = 5; 2 }`" in detail["sites"][0]["reason"], detail
    detail = refused(method, order.replace("f(say(2), borrow t)", "f(say(2), borrow mk(1))"), {"name": "f"}, "needs-decision")
    assert "`mk(1)` is none" in detail["sites"][0]["reason"], detail
    # A value that is no name is put in parentheses.
    _, after = run_on_files(process, method, order.replace("mk(3))", "T { a: 3 })"), {"name": "g"})
    assert "a + (T { a: 3 }).g(4)" in after, after

    # What cannot become a method or a function.
    one = "struct T { a: i32, fn m(self) -> i32 { self.a } }\nfn m(t: T) -> i32 { t.a }\nfn n(a: i32) -> i32 { a }\nfn main() -> i32 { let t = T { a: 1 }; m(T { a: t.m() }) + n(1) }\n"
    refused(method, one, {"name": "main.rue::m"}, "name-taken")
    refused(method, one, {"name": "n"}, "not-a-struct")
    refused(method, one, {"name": "main.rue::m", "self": "z"}, "unknown-parameter")
    refused(method, one, {"name": "T.m"}, "not-a-function")
    refused(method, one, {"name": "main"}, "not-supported")
    refused(method, one, {"name": "T"}, "not-a-function")
    refused(function, one, {"name": "T.m"}, "name-taken")
    value = "struct T { a: i32 }\nfn f(t: T) -> i32 { t.a }\nfn on(t: T, by: fn(T) -> i32) -> i32 { by(t) }\nfn main() -> i32 { on(T { a: 1 }, f) }\n"
    refused(method, value, {"name": "f"}, "function-reference")
    # Code that nothing calls, and code that nothing checks.
    dead = order + "fn dead(t: T) -> i32 { f(1, borrow t) }\n"
    _, after = run_on_files(process, method, dead, {"name": "f"})
    assert after.endswith("fn dead(t: T) -> i32 { t.f(1) }\n"), after
    dead = dead.replace("dead(t", "dead(comptime K: type, t")
    assert refused(method, dead, {"name": "f"}, "unverified-sites")["count"] == 1
    _, after = run_on_files(process, method, dead, {"name": "f", "unverified": "include"})
    assert after.endswith("fn dead(comptime K: type, t: T) -> i32 { t.f(1) }\n"), after
    result, after = run_on_files(process, method, dead, {"name": "f", "unverified": "skip"})
    assert after.endswith("fn dead(comptime K: type, t: T) -> i32 { f(1, borrow t) }\n") and result["possiblyAffected"]["count"] == 1, result
    # Generic code that calls it for one type and another type's for the next.
    shared = """struct A { n: i32, fn v(self) -> i32 { self.n } }
struct B { n: i32, fn v(self) -> i32 { self.n + 1 } }
fn get(comptime T: type, t: T) -> i32 { t.v() }
fn main() -> i32 { get(A, A { n: 1 }) + get(B, B { n: 2 }) }
"""
    detail = refused(function, shared, {"name": "A.v"}, "needs-decision")
    assert "of other types too" in detail["sites"][0]["reason"], detail
    # `self` is dropped last, and was not where it was the second parameter.
    ends = """struct D { n: i32 }
drop fn D(self) { @dbg(self.n); }
fn f(a: D, b: D) -> i32 { a.n }
fn main() -> i32 { f(D { n: 1 }, D { n: 2 }) }
"""
    result, after = run_on_files(process, method, ends, {"name": "f", "self": "b"})
    assert result["behaviourMayChange"] is True and any("`b: D` is now dropped after `a: D`" in line for line in result["behaviour"]), result
    assert program_output(after) != program_output(ends), after
    for same in [ends.replace("a: D", "borrow a: D").replace("f(D { n: 1 }", "f(borrow D { n: 1 }"), ends.replace("a: D", "a: i32").replace("a.n", "a").replace("f(D { n: 1 }", "f(1")]:
        result, after = run_on_files(process, method, same, {"name": "f", "self": "b"})
        assert result["behaviourMayChange"] is False and program_output(after) == program_output(same), result
    # A `mut self` is a local then, dropped before the other parameters.
    last = """struct D { n: i32, fn f(mut self, b: D) -> i32 { self.n += 1; b.n } }
drop fn D(self) { @dbg(self.n); }
fn main() -> i32 { D { n: 1 }.f(D { n: 5 }) }
"""
    result, after = run_on_files(process, function, last, {"name": "D.f"})
    assert result["behaviourMayChange"] is True and program_output(after) != program_output(last), after
    lent = last.replace("b: D)", "borrow b: D)").replace("f(D { n: 5 })", "f(borrow D { n: 5 })")
    result, after = run_on_files(process, function, lent, {"name": "D.f"})
    assert result["behaviourMayChange"] is False and program_output(after) == program_output(lent), after
    # The `Self` and the `self` of a struct that is written inside stay.
    inside = """struct T { a: i32,
    fn f(self) -> i32 {
        let C = struct { n: i32, fn up(self) -> Self { Self { n: self.n + 1 } } };
        let c = C { n: self.a };
        c.up().n
    }
}
fn main() -> i32 { T { a: 4 }.f() }
"""
    _, after = run_on_files(process, function, inside, {"name": "T.f"})
    assert "fn up(self) -> Self { Self { n: self.n + 1 } }" in after and "C { n: t.a }" in after, after
    assert program_output(after) == program_output(inside), after
    # Generic code asks for the method of any type, if only one is used yet.
    detail = refused(function, shared.replace(" + get(B, B { n: 2 })", ""), {"name": "A.v"}, "needs-decision")
    assert "calls `v` of any type `T`" in detail["sites"][0]["reason"], detail
    # A type that is said to conform to an interface keeps its methods; as
    # interfaces are still a preview, the tool does not see the type yet.
    for said in ["struct A is Named { n: i32, fn v(self) -> i32 { self.n } }\n", "struct A { n: i32, fn v(self) -> i32 { self.n } }\nA is Named;\n"]:
        source = "interface Named { fn v(self) -> i32; }\n" + said + "fn main() -> i32 { A { n: 1 }.v() }\n"
        result, _ = run_on_files(process, function, source, {"name": "A.v"})
        assert result["refused"] in ("not-found", "conformance"), result
    close(process)


def reordered_trap_tests():
    """Two things that can each stop the program do not change places unsaid."""
    process = server()

    def noted(tool, source, arguments, line):
        result, after = run_on_files(process, tool, source, arguments)
        assert "refused" not in result and result["behaviourMayChange"] is True, (source, result)
        assert any(one.startswith("MAY CHANGE: ") and line in one for one in result["behaviour"]), result
        assert program_output(source, errors=True) != program_output(after, errors=True), after

    def silent(tool, source, arguments):
        result, after = run_on_files(process, tool, source, arguments)
        assert "refused" not in result and result["behaviourMayChange"] is False, (source, result)
        assert program_output(source, errors=True) == program_output(after, errors=True), after

    sums = """struct T { v: i32 }
fn sum(a: i32, t: T) -> i32 { t.v + a }
fn mk(v: i32) -> T { T { v: 100 / v } }
fn go(z: i32) -> i32 { sum(2147483647 + z, mk(z - 1)) }
fn main() -> i32 { @dbg(go(0)); @dbg(go(1)); 0 }
"""
    noted("convert-to-method", sums, {"name": "sum"}, "main.rue:4 go: `mk(z - 1)` is now evaluated before `2147483647 + z`, so if both would stop")
    # One of them cannot stop it.
    silent("convert-to-method", sums.replace("2147483647 + z", "z"), {"name": "sum"})
    # What is lent looks its index up.
    lent = """struct T { v: i32 }
fn sum(a: i32, borrow t: T) -> i32 { t.v + a }
fn go(z: i32, i: u64) -> i32 { let ts = [T { v: 1 }, T { v: 2 }]; sum(10 / z, borrow ts[i]) }
fn main() -> i32 { @dbg(go(1, 1)); go(0, 9) }
"""
    result, _ = run_on_files(process, "convert-to-method", lent, {"name": "sum"}, commit=False)
    assert result["behaviourMayChange"] is True, result
    body = """struct Body { x: i32, m: i32, y: i32 }
fn pure(n: i32) -> i32 { @assert(n > 0); n }
fn at(z: i32, i: u64) -> i32 {
    let a = [1, 2];
    let b = Body { x: 1, m: 10 / z, y: VALUE };
    b.x + b.m + b.y + a[0] + pure(1)
}
fn main() -> i32 { @dbg(at(1, 1)); at(0, 7) }
"""
    grouped = {"type": "Body", "fields": ["x", "y"], "into": "Point", "name": "at"}
    for value in ["pure(z)", "a[i]", "0 - (2147483641 + @intCast(i))"]:
        noted("extract-struct", body.replace("VALUE", value), grouped, f"`y: {value}` is now evaluated before `m: 10 / z`, so if both")
    # Negating the least integer is a trap too.
    result, _ = run_on_files(process, "extract-struct", body.replace("VALUE", "-z"), grouped)
    assert result["behaviourMayChange"] is True and any("`y: -z` is now evaluated before" in line for line in result["behaviour"]), result
    silent("extract-struct", body.replace("VALUE", "z"), grouped)
    # Negating a float never does.
    floats = body.replace("y: i32 }", "y: f64 }").replace("b.x + b.m + b.y +", "b.x + b.m +")
    for declared in ["let w = 1.5;", "let w: f64 = 1.5;"]:
        source = floats.replace("let a = [1, 2];", "let a = [1, 2]; " + declared).replace("VALUE", "-w")
        result, _ = run_on_files(process, "extract-struct", source, grouped)
        assert result["behaviourMayChange"] is (declared == "let w = 1.5;"), result
    # The same for a `let` that is made or goes.
    two = "fn f(a: i32, b: i32) -> i32 { (2147483647 + a) / (10 / b) }\nfn main() -> i32 { @dbg(f(0, 1)); f(1, 0) }\n"
    noted("extract-variable", two, {"in": "f", "snippet": "10 / b", "name": "d"}, "is now evaluated before the rest of its statement, so if both")
    late = "fn f(a: i32, b: i32) -> i32 { let d = 10 / b; let e = 2147483647 + a; e / d }\nfn main() -> i32 { @dbg(f(0, 1)); f(1, 0) }\n"
    noted("inline-variable", late, {"in": "f", "name": "d"}, "where the value is used")
    # Used again it has been evaluated.
    silent("inline-variable", late.replace("let e = 2147483647 + a; e / d", "d * 2 + d"), {"in": "f", "name": "d"})
    close(process)


def moved_comment_tests():
    """What moves takes its comments along, and no comment is lost."""
    process = server()

    def changed(tool, source, arguments, wanted, *options):
        # The tool does not see a program that needs a preview checked.
        unseen = {"unverified": "include", "allowUnchecked": True} if options else {}
        result, after = run_on_files(process, tool, source, {**arguments, **unseen})
        assert "refused" not in result, (source, result)
        assert after == wanted, after
        assert program_output(source, *options) == program_output(after, *options), after
        return after

    grouped = {"type": "Body", "fields": ["x", "y"], "into": "Point", "name": "at"}
    # A comment goes with the last of the fields on its line.
    changed("extract-struct", """struct Body { id: i32, x: i32, // about x
    m: i32, y: i32, // about y
}
fn main() -> i32 { let b = Body { id: 1, x: 2, m: 3, y: 4 }; b.id + b.x + b.m + b.y }
""", grouped, """@copy
struct Point {
    x: i32, // about x
    y: i32, // about y
}

struct Body { id: i32, at: Point,
    m: i32,
}
fn main() -> i32 { let b = Body { id: 1, at: Point { x: 2, y: 4 }, m: 3 }; b.id + b.at.x + b.m + b.at.y }
""")
    changed("extract-struct", """struct Body {
    x: i32, // across
    m: i32, // mass
    // up
    y: i32 // and down
}
fn main() -> i32 {
    let b = Body {
        x: 1, // one
        m: 5, // five
        // more
        y: 7, // seven
    };
    let c = Body { x: 1, m: 2,
        y: 3 // three
    };
    let Body {
        x, // first
        m,
        y: up, // last
    } = c;
    b.x + b.m + b.y + x + m + up
}
""", grouped, """@copy
struct Point {
    x: i32, // across
    // up
    y: i32 // and down
}

struct Body {
    at: Point,
    m: i32 // mass
}
fn main() -> i32 {
    let b = Body {
        at: Point {
            x: 1, // one
            // more
            y: 7, // seven
        },
        m: 5, // five
    };
    let c = Body { at: Point { x: 1,
        y: 3, // three
    }, m: 2
    };
    let Body {
        at,
        m,
    } = c;
    let Point {
        x, // first
        y: up, // last
    } = at;
    b.at.x + b.m + b.at.y + x + m + up
}
""", "--preview", "struct_patterns")
    # There and back again, byte for byte.
    back = """struct T {
    v: i32,

    // Adds.
    /// The sum.
    // Of two.
    fn sum(borrow self, a: i32) -> i32 {
        // It may trap.
        self.v + a
    } // end of sum
}

// Where it starts.
fn main() -> i32 {
    let t = T { v: 1 };
    t.sum(2)
}
"""
    there = changed("convert-to-function", back, {"name": "T.sum"}, """struct T {
    v: i32,
}

// Adds.
/// The sum.
// Of two.
fn sum(borrow t: T, a: i32) -> i32 {
    // It may trap.
    t.v + a
} // end of sum

// Where it starts.
fn main() -> i32 {
    let t = T { v: 1 };
    sum(borrow t, 2)
}
""")
    changed("convert-to-method", there, {"name": "sum"}, back)
    # A struct of one line is one again, and what stands in front of the brace
    # does not get a blank line above it.
    line = "struct T { v: i32 }\n\nfn sum(borrow t: T) -> i32 { t.v }\n\nfn main() -> i32 { let t = T { v: 1 }; sum(borrow t) }\n"
    method = "struct T { v: i32,\n\n    fn sum(borrow self) -> i32 { self.v }\n}\n\nfn main() -> i32 { let t = T { v: 1 }; t.sum() }\n"
    changed("convert-to-method", line, {"name": "sum"}, method)
    changed("convert-to-function", method, {"name": "T.sum"}, line)
    _, after = run_on_files(process, "convert-to-function", method.replace("self.v }\n}", "self.v }\n    // before brace\n}"), {"name": "T.sum"})
    assert after.startswith("struct T { v: i32,\n    // before brace\n}\n"), after
    # A comment with a blank line behind it is not the function's.
    apart = there.replace("// Adds.\n", "// Adds.\n\n")
    _, after = run_on_files(process, "convert-to-method", apart, {"name": "sum"})
    assert "}\n\n// Adds.\n\n// Where it starts." in after and "\n    /// The sum.\n    // Of two.\n" in after, after
    # One in the part of a call that goes has no place.
    called = there.replace("sum(borrow t, 2)", "sum( // both\n        borrow t, // it\n        2)")
    result, after = run_on_files(process, "convert-to-method", called, {"name": "sum"})
    refused_as(result, "needs-decision")
    assert "the comment `// " in result["message"] and after == called, result
    close(process)


def inline_struct_tests():
    """inline-struct: the fields in the place of the one that holds them."""
    process = server()

    def inline(source, wanted, field="Body.at", may_change=False, options=(), **extra):
        # The tool does not see a program that needs a preview checked.
        unseen = {"unverified": "include", "allowUnchecked": True} if options else {}
        result, after = run_on_files(process, "inline-struct", source, {"field": field, **unseen, **extra})
        assert "refused" not in result, (source, result)
        assert after == wanted, after
        assert result["behaviourMayChange"] is may_change, result
        if isinstance(source, str):
            assert program_output(source, *options) == program_output(after, *options), after
        return result

    def refused(source, reason, field="Body.at", **extra):
        result, _ = run_on_files(process, "inline-struct", source, {"field": field, **extra})
        return refused_as(result, reason)

    point = "@copy\nstruct Point { x: i32, y: i32 }\n"
    body = point + """struct Body {
    name: str,
    at: Point, // where it is
    mass: i32,

    fn reach(borrow self) -> i32 { self.at.x * self.at.x + self.at.y }
}
fn push(inout n: i32, by: i32) { n += by; }
fn norm(p: Point) -> i32 { p.x + p.y }
fn main() -> i32 {
    let x = 3;
    let mut b = Body {
        name: "b",
        at: Point {
            x, // across
            y: 4,
        },
        mass: 1,
    };
    b.at.x = 5;
    push(inout b.at.x, b.at.y);
    let p = b.at;
    let c = Body { name: "c", at: p, mass: 2 };
    let d = Body { name: "d", at: c.at, mass: norm(c.at) };
    if d.at == p { @dbg(d.reach()); }
    let Body { name, at: _, mass } = d;
    println(name);
    mass + b.at.y
}
"""
    flat = (point + """struct Body {
    name: str,
    x: i32,
    y: i32, // where it is
    mass: i32,

    fn reach(borrow self) -> i32 { self.x * self.x + self.y }
}
fn push(inout n: i32, by: i32) { n += by; }
fn norm(p: Point) -> i32 { p.x + p.y }
fn main() -> i32 {
    let x = 3;
    let mut b = Body {
        name: "b",
        x, // across
        y: 4,
        mass: 1,
    };
    b.x = 5;
    push(inout b.x, b.y);
    let p = Point { x: b.x, y: b.y };
    let c = Body { name: "c", x: p.x, y: p.y, mass: 2 };
    let d = Body { name: "d", x: c.x, y: c.y, mass: norm(Point { x: c.x, y: c.y }) };
    if (Point { x: d.x, y: d.y }) == p { @dbg(d.reach()); }
    let Body { name, x: _, y: _, mass } = d;
    println(name);
    mass + b.y
}
""")
    inline(body, flat, options=("--preview", "struct_patterns"))
    checked = lambda text: re.sub(r"let Body .* = d;", "let mass = d.mass; let name = d.name;", text)
    inline(checked(body), checked(flat))
    # What extract-struct did is undone.
    apart = "struct T { a: i32, b: i32, c: i32 }\nfn main() -> i32 { let mut t = T { a: 1, b: 2, c: 3 }; t.b += t.a; t.a + t.b * t.c }\n"
    _, there = run_on_files(process, "extract-struct", apart, {"type": "T", "fields": ["a", "b"], "into": "N", "name": "n"})
    inline(there, "@copy\nstruct N { a: i32, b: i32 }\n\n" + apart, "T.n")
    # Where a value of it is needed and cannot be built.
    one = "struct Point { x: i32, y: i32, fn sum(borrow self) -> i32 { self.x + self.y } }\nstruct Body { at: Point, m: i32 }\nfn make() -> Point { Point { x: 1, y: 2 } }\nfn main() -> i32 { let mut b = Body { at: Point { x: 1, y: 2 }, m: 3 }; USE }\n"
    for use, reason in [
        ("b.at.sum()", "is used whole here"),
        ("let p = b.at; p.x", "cannot be copied"),
        ("b.at = make(); b.m", "is used whole here"),
        ("let c = Body { at: make(), m: 1 }; c.m + b.m", "take it apart first"),
        ("let Body { at, m } = b; at.x + m", "takes `at` out whole"),
    ]:
        detail = refused(one.replace("USE", use), "needs-decision", unverified="include", allowUnchecked=True)
        assert reason in detail["sites"][0]["reason"], (use, detail)
    for use, reason in [("let a = [b]; let p = a[pick()].at; p.x", "evaluated once for each field"), ("let Point = 1; let p = b.at; p.x + Point", "Point"), ("b.at.sum()", "stays where it is"), ("norm(borrow b.at)", "stays where it is"), ("b.at = make(); b.m", "stays where it is")]:
        source = "fn pick() -> u64 { @dbg(7); 0 }\nfn norm(borrow p: Point) -> i32 { p.x }\n@copy " + one.replace("USE", use)
        detail = refused(source, "needs-decision")
        assert reason in detail["sites"][0]["reason"], (use, detail)
    copied = "@copy\n" + one.replace("USE", "let a = [b]; let mut p = a[0].at; p = a[0].at; p.x")
    inline(copied, copied.replace("Body { at: Point,", "Body { x: i32, y: i32,").replace("at: Point { x: 1, y: 2 }", "x: 1, y: 2").replace("a[0].at", "Point { x: a[0].x, y: a[0].y }"))
    # In the order they are built and dropped in.
    drops = """struct D { n: i32 }
drop fn D(self) { @dbg(self.n); }
struct In { a: D, b: D }
struct Body { z: D, at: In, w: D }
drop fn Body(self) { @dbg(100); }
fn mk(n: i32) -> D { @dbg(n * 10); D { n: n } }
fn main() -> i32 { let b = Body { w: mk(1), at: In { b: mk(2), a: mk(3) }, z: mk(4) }; b.at.a.n }
"""
    inline(drops, drops.replace("at: In,", "a: D, b: D,").replace("at: In { b: mk(2), a: mk(3) }", "b: mk(2), a: mk(3)").replace("b.at.a", "b.a"))
    free = one.replace("USE", "b.at.x + b.m")
    refused(free.replace("m: i32 }", "x: i32 }").replace("m: 3", "x: 3").replace("b.m", "b.x"), "name-taken")
    refused(free + "drop fn Point(self) { @dbg(1); }\n", "not-supported")
    # `@repr(c)` is still a preview, so the tool does not see the field yet.
    result, _ = run_on_files(process, "inline-struct", free.replace("struct Body", "@repr(c)\nstruct Body"), {"field": "Body.at"})
    assert result["refused"] in ("not-found", "not-supported"), result
    detail = refused(one.replace("USE", "let p = make(); let c = Body { at: p, m: 1 }; c.m + b.m"), "needs-decision")
    assert "take it apart first" in detail["sites"][0]["reason"], detail
    detail = refused(free.replace("b.m }", "b.m + @intCast(@offset_of(Body, at)) }"), "needs-decision")
    assert "offset" in detail["sites"][0]["reason"], detail
    shared = free.replace("b.at.x + b.m", "get(Body, b) + get(Other, Other { at: make() })") + "struct Other { at: Point }\nfn get(comptime T: type, t: T) -> i32 { t.at.x }\n"
    detail = refused(shared, "needs-decision")
    assert "of other types" in detail["sites"][0]["reason"], detail
    refused("linear struct Token { n: i32 }\nlinear struct Point { x: i32 }\nstruct Body { at: Point, m: i32 }\nfn main() -> i32 { let b = Body { at: Point { x: 1 }, m: 3 }; let Body2 = b.m; b.at.x + Body2 }\n", "not-supported")
    refused(free, "not-a-struct", "Body.m")
    refused(free, "not-a-field", "main")
    dead = free + "fn dead(b: Body) -> i32 { b.at.y }\n"
    _, after = run_on_files(process, "inline-struct", dead, {"field": "Body.at"})
    assert after.endswith("fn dead(b: Body) -> i32 { b.y }\n"), after
    dead = dead.replace("dead(b", "dead(comptime T: type, b")
    refused(dead, "unverified-sites")
    _, after = run_on_files(process, "inline-struct", dead, {"field": "Body.at", "unverified": "include"})
    assert after.endswith("fn dead(comptime T: type, b: Body) -> i32 { b.y }\n"), after
    # A type of the inner struct's own module.
    files = {"main.rue": "const m = @import(\"m.rue\");\nstruct Body { at: m.Point }\nfn main() -> i32 { let b = Body { at: m.Point { x: m.one(), y: 2 } }; b.at.y }\n",
             "m.rue": "pub struct Unit { n: i32 }\npub struct Point { x: Unit, y: i32 }\npub fn one() -> Unit { Unit { n: 1 } }\n"}
    refused(files, "other-module")
    plain = {**files, "m.rue": files["m.rue"].replace("x: Unit", "x: i32").replace("-> Unit { Unit { n: 1 } }", "-> i32 { 1 }")}
    result, after = run_on_files(process, "inline-struct", plain, {"field": "Body.at"})
    assert "struct Body { x: i32, y: i32 }" in after["main.rue"] and "Body { x: m.one(), y: 2 }; b.y" in after["main.rue"], (result, after)
    measured = free.replace("b.at.x + b.m", "@dbg(@size_of(Body)); b.at.x")
    result, _ = run_on_files(process, "inline-struct", measured, {"field": "Body.at"})
    assert result["behaviourMayChange"] is True, result
    close(process)


def split_field_tests():
    """split-field: the uses of one kind of value move to a field of their
    own, and whatever is not known to be of one kind is refused."""
    process = server()

    def split(source, wanted, same=True, **extra):
        result, after = run_on_files(process, "split-field", source, {**base, "verbose": True, **extra})
        assert "refused" not in result, (source, result)
        for old, new in wanted:
            assert source.count(old) == 1, (source.count(old), old)
            source = source.replace(old, new)
        assert after == source, after
        assert result["newDiagnostics"] == [], result
        return result

    def refused(source, reason, **extra):
        result, _ = run_on_files(process, "split-field", source, {**base, **extra})
        return refused_as(result, reason)

    def decides(source, said, at=None, **extra):
        detail = refused(source, "needs-decision", **extra)
        rows = [row for rows in detail["needsDecision"].values() for row in rows]
        assert any(said in row[3] and (at is None or at in row[2]) for row in rows), (said, rows)

    base = {"type": "Token", "field": "value", "into": "name", "seeds": ["intern", "text(id)"], "default": "NO_NAME", "rest": "0"}
    program = """const NO_NAME: u64 = 18446744073709551615;
@copy
struct Token {
    kind: u64,
    value: u64, // a number or a name
}
struct Out {
    last: Token,

    fn push(inout self, kind: u64, value: u64) { self.last = Token { kind: kind, value: value }; }
}
struct Def { name: u64, size: u64 }
fn intern(s: str) -> u64 { if s.len() > 3 { 40 } else { 41 } }
fn text(id: u64) -> str { if id == 40 { "forty" } else { "other" } }
fn empty() -> Token { Token { kind: 0, value: 0 } }
fn word(inout out: Out, s: str) {
    let value = if s.len() > 0 { intern(s) } else { 0 };
    out.push(1, value);
}
fn number(inout out: Out, n: u64) { let mut value: u64 = n; value += 1; out.push(2, value); }
fn find(name: u64) -> bool { name == intern("long") }
fn main() -> i32 {
    let mut out = Out { last: empty() };
    word(inout out, "word");
    let a = out.last;
    let mut b = Token { kind: a.kind, value: a.value };
    b.value = a.value;
    let def = Def { name: b.value, size: 2 };
    println(text(def.name));
    let id = b.value;
    if find(id) { @dbg(1); }
    if b.value == intern("long") { @dbg(2); }
    number(inout out, 6);
    out.push(3, 0);
    number(inout out, 8);
    let c = out.last;
    let d = Def { name: 0, size: c.value };
    if c.value == 9 { @dbg(3); }
    @dbg(c.value + d.size);
    out.last.value = intern("x");
    println(text(out.last.value));
    out.last.value = 5;
    0
}
"""
    moves = [
        ("    value: u64, // a number or a name\n", "    value: u64, // a number or a name\n    name: u64,\n"),
        # What the variable holds for want of a name.
        ("{ intern(s) } else { 0 }", "{ intern(s) } else { NO_NAME }"),
        ("fn push(inout self, kind: u64, value: u64) { self.last = Token { kind: kind, value: value }; }", "fn push(inout self, kind: u64, value: u64, name: u64) { self.last = Token { kind: kind, value: value, name: name }; }"),
        ("Token { kind: 0, value: 0 }", "Token { kind: 0, value: 0, name: NO_NAME }"),
        ("out.push(1, value)", "out.push(1, 0, value)"),
        ("out.push(2, value)", "out.push(2, value, NO_NAME)"),
        ("value: a.value };\n    b.value = a.value;", "value: a.value, name: a.name };\n    b.value = a.value; b.name = a.name;"),
        ("name: b.value, size", "name: b.name, size"),
        ("let id = b.value", "let id = b.name"),
        ("if b.value == intern", "if b.name == intern"),
        ("out.push(3, 0)", "out.push(3, 0, NO_NAME)"),
        ("out.last.value = intern", "out.last.name = intern"),
        ("text(out.last.value)", "text(out.last.name)"),
    ]
    result = split(program, moves)
    assert program_output(program) == program_output(run_on_files(process, "split-field", program, base)[1])
    brief, after = run_on_files(process, "split-field", program, base)
    assert brief["moved"] == {"count": 6} and brief["stayed"]["count"] == 7 and "sites" not in brief["stayed"] and "MAY CHANGE" in brief["behaviour"][1], brief
    assert result["field"] == "Token.name" and result["parameters"] == ["Out.push(name)"], result
    assert result["behaviourMayChange"] is True, result
    said = " ".join(result["behaviour"])
    # No tag proves a read: each is listed, those that only their use decides first.
    assert "MAY CHANGE: 7 of 7 reads are not proven to take the field that was written; 3 of them only on weak evidence" in said and "`NO_NAME` (4 writes)" in said and "`0` (1 write)" in said, said
    assert result["behaviour"][0].endswith("; 7 uses unproven (see unproven)") and result["unproven"]["count"] == 7 and result["unproven"]["byUse"] == 3, result
    assert all("on weak evidence alone" in row for row in result["unproven"]["sites"][:3]) and not any("on weak evidence alone" in row for row in result["unproven"]["sites"][3:]), result["unproven"]
    assert "MAY CHANGE: 2 assignments change one field and leave the other as it was" in said, said
    assert result["moved"]["count"] == 6 and result["both"]["count"] == 3, result
    for row in ["main `b.value` into Def.name", "main `b.value` into main(id)", "main `b.value` compared with intern", "main `out.last.value` into text(id)", "word `value` from word(value), to Out.push(value)"]:
        assert any(row in site for site in result["moved"]["sites"]), (row, result["moved"])
    for row in ["main `c.value` compared with `9`", "main `c.value` (arithmetic with `+`)", "main `c.value` into Def.size", "number `value` to Out.push(value), and name is NO_NAME"]:
        assert any(row in site for site in result["stayed"]["sites"]), (row, result["stayed"])
    assert any(chain.startswith("Def.name -> ") and chain.endswith("text(id)") for chain in result["why"]), result["why"]
    # Giving the kind a type is then one call.
    typed, _ = run_on_files(process, "introduce-newtype", after, {"name": "NameId", "seeds": ["intern", "Token.name", "text(id)"]})
    assert "refused" not in typed and typed["newDiagnostics"] == [], typed
    # What `sites` says goes before where a value goes, the last of it first.
    told_moves = moves[:6] + [("out.push(3, 0)", "out.push(3, 0, NO_NAME)"), ("value: a.value }", "value: a.value, name: NO_NAME }")]
    told = split(program, told_moves, sites=[{"in": "main", "value": "name"}, {"in": "main", "value": "value"}])
    assert "main `b.value` as sites says" in " ".join(told["stayed"]["sites"]), told
    # A value of the kind is one whatever it is spelled as; a filler that says
    # what was there changes nothing.
    small = "const NO_NAME: u64 = 18446744073709551615;\n@copy\nstruct Token { kind: u64, value: u64 }\nfn intern(n: u64) -> u64 { n }\nfn text(id: u64) -> u64 { id }\nfn mk(value: u64) -> Token { Token { kind: 1, value } }\nfn main() -> i32 { let a = mk(intern(4)); let b = Token { kind: 2, value: 0 }; let n = b.value; @dbg(n + 1); @dbg(text((a.value))); 0 }\n"
    result = split(small, [("value: u64 }", "value: u64, name: u64 }"), ("{ kind: 1, value }", "{ kind: 1, value: 0, name: value }"), ("value: 0 }", "value: 0, name: 0 }"), ("(a.value)", "(a.name)")], default="0")
    assert result["behaviourMayChange"] is False and "each read takes the field that was written, as `kind` says" in result["behaviour"][1], result
    # One thing that holds both kinds, or cannot be told.
    main = small.index("fn main")
    start = small[:main]
    both = lambda body, more="": start + more + "fn main() -> i32 { let a = mk(intern(4)); let b = Token { kind: 2, value: 7 }; @dbg(b.value + 1); @dbg(text(a.value)); " + body + " 0 }\n"
    split(both(""), [("value: u64 }", "value: u64, name: u64 }"), ("{ kind: 1, value }", "{ kind: 1, value: 0, name: value }"), ("value: 7", "value: 7, name: 0"), ("text(a.value)", "text(a.name)")], default="0")
    decides(both("let v = a.value; @dbg(v + 1); @dbg(text(v));"), "its value goes to something of that kind, text(id)")
    shown = both("let v = a.value; @dbg(v); @dbg(text(v));")
    split(shown, [("value: u64 }", "value: u64, name: u64 }"), ("{ kind: 1, value }", "{ kind: 1, value: 0, name: value }"), ("value: 7", "value: 7, name: 0"), ("text(a.value)", "text(a.name)"), ("let v = a.value", "let v = a.name")], default="0")
    decides(both("let mut z = Size { n: a.value }; bump(inout z.n); @dbg(z.n + 1);", "struct Size { n: u64 }\nfn bump(inout n: u64) { @dbg(n); }\n"), "which is not followed everywhere")
    decides(both("if a.value == b.value { @dbg(1); }"), "compares the field of two values")
    decides(both("let mut v: u64 = intern(1); v = b.kind * 2; let c = Token { kind: 1, value: v };"), "use a variable for each kind", at="v")
    decides(both("let c = Token { kind: 1, value: if b.kind == 1 { intern(1) } else { b.kind * 2 } };"), "`intern(1)` or `b.kind * 2`")
    decides(both("let c = Token { kind: 1, value: mk(3).value };"), "evaluated once for each")
    decides(both("let c = Token { kind: pick(a), value: 1 };", "fn pick(t: Token) -> u64 { let v = t.value; show(v); size(v); v }\nfn show(v: u64) { text(v); }\nfn size(v: u64) { @dbg(v * 2); }\n"), "its value goes to something of that kind, show(v)")
    split(both("let c = Token { kind: pick(a), value: 1 };", "fn pick(t: Token) -> u64 { let v = t.value; show(v); size(v); v }\nfn show(v: u64) { text(v); }\nfn size(v: u64) { @dbg(v * 2); }\n"), [("value: u64 }", "value: u64, name: u64 }"), ("{ kind: 1, value }", "{ kind: 1, value: 0, name: value }"), ("value: 7", "value: 7, name: 0"), ("value: 1 }", "value: 1, name: 0 }"), ("text(a.value)", "text(a.name)")], default="0", keep=["show(v)"])
    # A function that stands for a constant is compared with either kind.
    split(both("let k = a.value; if k == none() { @dbg(1); } @dbg(text(k)); let z = Size { n: b.value }; if z.n == none() { @dbg(2); }", "fn none() -> u64 { NO_NAME }\nstruct Size { n: u64 }\n"),
          [("value: u64 }", "value: u64, name: u64 }"), ("{ kind: 1, value }", "{ kind: 1, value: 0, name: value }"), ("value: 7", "value: 7, name: 0"), ("text(a.value)", "text(a.name)"), ("let k = a.value", "let k = a.name")], default="0")
    # What only leads to the field is of the other kind when it is kept, and
    # of this one when it is a seed.
    split(both(""), [("value: u64 }", "value: u64, name: u64 }"), ("{ kind: 1, value }", "{ kind: 1, value, name: 0 }"), ("value: 7", "value: 7, name: 0"), ("text(a.value)", "text(a.name)")], default="0", keep=["mk(value)"])
    result, _ = run_on_files(process, "split-field", both("let c = mk(a.value);"), {**base, "default": "0", "keep": ["mk(value)"], "verbose": True})
    assert any("`a.value` into mk(value), which is kept" in row for row in result["stayed"]["sites"]), result
    split(both("let v = a.value; mk(v);"), [("value: u64 }", "value: u64, name: u64 }"), ("{ kind: 1, value }", "{ kind: 1, value: 0, name: value }"), ("value: 7", "value: 7, name: 0"), ("text(a.value)", "text(a.name)"), ("let v = a.value", "let v = a.name")], default="0", seeds=["mk(value)", "text(id)"])
    # With no sign either way, the reads and writes are the caller's to place.
    for use, said in [("@dbg(a.value);", "nothing here says which kind"), ("if a.value != 0 { @dbg(1); }", "nothing here says which kind"), ("if a.value == NO_NAME { @dbg(1); }", "nothing here says which kind"),
                      ("let l = [a.value]; @dbg(l[0]);", "nothing here says which kind"), ("let v = a.value; let w = v; @dbg(w);", "nothing done with that says"), ("let w: u32 = @intCast(a.value); @dbg(w);", "nothing done with that says"), ("let l = [b.kind]; if a.value == l[0] { @dbg(1); }", "nothing here says which kind"),
                      ("let l = [b.kind]; let c = Token { kind: 1, value: l[0] };", "nothing says which kind of value this is")]:
        decides(both(use), said)
        result, _ = run_on_files(process, "split-field", both(use), {**base, "sites": [{"in": "main", "value": "value"}]}, commit=False)
        assert result.get("refused") == "nothing-moves" or result["newDiagnostics"] == [], (use, result)
    for use in ["if a.value == 9 { @dbg(1); }", "if a.value < 9 { @dbg(1); }", "let v = a.value; let w = v; @dbg(w / 2);", "let w: u32 = @intCast(a.value); @dbg(w + 1);"]:
        result, _ = run_on_files(process, "split-field", both(use), {**base, "verbose": True}, commit=False)
        assert "stayed" in result and any("main `a.value`" in row for row in result["stayed"]["sites"]), (use, result)
    brings = "struct Out { last: Token, seen: u64 }\nfn push(inout out: Out, value: u64) { USE out.last = Token { kind: 0, value: value }; }\n"
    calls = "let mut o = Out { last: a, seen: 0 }; push(inout o, intern(2)); push(inout o, b.kind * 2);"
    decides(both(calls, brings.replace("USE", "if value == 3 { out.seen = 1; }")), "is used here for something else")
    decides(both(calls, brings.replace("USE", "let name = 1; let name_value = 2; @dbg(name + name_value);")), "already has a `name`")
    named = both(calls, brings.replace("USE", "let name = 1; @dbg(name);"))
    # A field's name in an initializer is no use of it.
    other = both(calls, "struct Name { name: u64 }\n" + brings.replace("USE", "let n = Name { name: 1 }; @dbg(n.name);"))
    _, after = run_on_files(process, "split-field", other, {**base, "default": "0"})
    assert "value: u64, name: u64) { let n = Name { name: 1 };" in after, after
    short = both(calls, brings.replace("USE ", "").replace("value: value", "value"))
    _, after = run_on_files(process, "split-field", short, {**base, "default": "0"})
    assert "Token { kind: 0, value, name: name }" in after, after
    split(named, [("struct Token { kind: u64, value: u64 }", "struct Token { kind: u64, value: u64, name: u64 }"), ("{ kind: 1, value }", "{ kind: 1, value: 0, name: value }"), ("value: u64) { let name", "value: u64, name_value: u64) { let name"), ("{ kind: 0, value: value }", "{ kind: 0, value: value, name: name_value }"), ("intern(2))", "0, intern(2))"), ("b.kind * 2)", "b.kind * 2, 0)"), ("value: 7", "value: 7, name: 0"), ("text(a.value)", "text(a.name)")], default="0")
    held = "struct Held { value: u64 }\n"
    decides(both("let mut h = Held { value: intern(1) }; h.value = b.kind * 2; let c = Token { kind: 1, value: h.value };", held), "split that field first")
    # A pattern still needs a preview, which the tool does not see checked.
    refused(both("let Token { kind, value } = a; @dbg(kind + value);"), "unverified-sites")
    # Code that the compiler did not analyse is not guessed at: the old field
    # is still there, so it would go on compiling.
    dead = "fn dead(comptime T: type, t: Token, x: T) -> u64 { t.value }\n"
    detail = refused(both("", dead), "unverified-sites")
    assert "may use the split field value" in json.dumps(detail), detail
    result, after = run_on_files(process, "split-field", both("", dead), {**base, "sites": [{"in": "dead", "value": "name"}]})
    assert after.count("{ t.name }") == 1, (result, after)
    # What cannot be done at all.
    refused(program, "nothing-moves", seeds=["find"], sites=[{"in": "main", "value": "value"}])
    refused(small.replace("let n = b.value; @dbg(n + 1); ", ""), "one-kind", sites=[{"in": "main", "value": "name"}])
    refused(program, "bad-seed", seeds=["Token.value"])
    refused(program, "name-taken", into="kind")
    refused(program, "unknown-field", field="id")
    refused(program, "bad-arguments", default="intern(\"a\")")
    refused(program, "bad-arguments", sites=[{"in": "main", "value": "kind"}])
    refused(program, "no-such-site", sites=[{"in": "nowhere", "value": "name"}])
    refused(program, "not-a-struct", type="intern")
    refused("struct Token { value: String, n: i32 }\nfn intern(n: i32) -> i32 { n }\nfn text(id: i32) -> i32 { id }\nfn main() -> i32 { let t = Token { value: \"a\", n: 1 }; text(intern(t.n)) }\n".replace("String", "std.strbuf.StrBuf").replace("\"a\"", "std.strbuf.StrBuf.new()") .replace("struct Token", "const std = @import(\"std\");\nstruct Token"), "not-copy", default="1")
    # The fillers are written as each file can name them.
    files = {"main.rue": "const t = @import(\"t.rue\");\nfn main() -> i32 { let a = t.Token { kind: 1, value: t.intern(3) }; let b = t.Token { kind: 1, value: 5 }; @dbg(b.value * 2); @dbg(t.text(a.value)); 0 }\n",
             "t.rue": "pub const NONE: u64 = 9;\n@copy\npub struct Token { kind: u64, value: u64 }\npub fn intern(n: u64) -> u64 { n }\npub fn text(id: u64) -> u64 { id }\n"}
    result, after = run_on_files(process, "split-field", files, {**base, "type": "t.Token", "seeds": ["t.intern", "t.text(id)"], "default": "NONE"})
    assert "refused" not in result and after["main.rue"] == files["main.rue"].replace("value: t.intern(3)", "value: 0, name: t.intern(3)").replace("value: 5", "value: 5, name: t.NONE").replace("a.value", "a.name"), (result, after)
    close(process)


# A token whose field is a number or the id of a name by its kind, an emitter
# that takes either through a cast, and a list of ids.
TAGGED = {
    "main.rue": """const std = @import("std");
const lex = @import("lex.rue");
const pool = @import("pool.rue");
const U64s = std.arraybuf.ArrayBuf(u64);
const CONST: u64 = 1;
const CONST_STR: u64 = 2;
const LOAD: u64 = 3;

struct Out {
    names: U64s,
    sum: i64,

    fn emit(inout self, op: u64, data: i64) { @dbg(op); @dbg(data); self.sum += data; }
    fn slot(inout self, name: u64) -> u64 {
        let mut i: u64 = 0;
        while i < self.names.len() {
            if self.names.get_or(i, 18446744073709551615) == name { return i; }
            i += 1;
        }
        self.names.push(name);
        i
    }
}

fn primary(inout out: Out, borrow names: pool.Pool, t: lex.Token) {
    if t.kind == lex.INT { out.emit(CONST, @intCast(t.value)); return; }
    if t.kind == lex.STRING { out.emit(CONST_STR, @intCast(t.value)); return; }
    if t.kind == lex.IDENT {
        names.show(t.value);
        let slot = out.slot(t.value);
        out.emit(LOAD, @intCast(slot));
    }
}

fn render(borrow names: pool.Pool, t: lex.Token) {
    let kind = t.kind;
    if kind == lex.INT || kind == lex.STRING { @dbg(t.line); }
    if kind != lex.STRING && kind != lex.IDENT { @dbg(t.value); } else { names.show(t.value); }
}

fn main() -> i32 {
    let mut names = pool.Pool.new();
    let mut lexer = lex.Lexer.new();
    let mut out = Out { names: U64s.new(), sum: 0 };
    lexer.word(inout names, true, "greeting");
    primary(inout out, borrow names, lexer.last);
    render(borrow names, lexer.last);
    lexer.word(inout names, false, "total");
    primary(inout out, borrow names, lexer.last);
    lexer.word(inout names, false, "sum");
    primary(inout out, borrow names, lexer.last);
    render(borrow names, lexer.last);
    lexer.number(4);
    primary(inout out, borrow names, lexer.last);
    render(borrow names, lexer.last);
    lexer.end();
    primary(inout out, borrow names, lexer.last);
    @dbg(out.sum);
    0
}
""",
    "lex.rue": """const pool = @import("pool.rue");
pub const INT: u64 = 1;
pub const STRING: u64 = 2;
pub const IDENT: u64 = 3;
pub const END: u64 = 4;

@copy
pub struct Token {
    kind: u64,
    value: u64, // a number, or the id of a name
    line: u64,
}

pub struct Lexer {
    last: Token,
    line: u64,

    fn new() -> Self { Self { last: Token { kind: END, value: 0, line: 0 }, line: 1 } }
    fn push(inout self, kind: u64, value: u64) { self.last = Token { kind: kind, value: value, line: self.line }; }
    fn word(inout self, inout names: pool.Pool, quoted: bool, text: str) {
        let id = names.intern(text);
        if quoted { self.push(STRING, id); } else { self.push(IDENT, id); }
    }
    fn number(inout self, digits: u64) {
        let mut value: u64 = 0;
        for digit in [digits, 1] { value = value * 10 + digit; }
        self.push(INT, value);
    }
    fn end(inout self) { self.line += 1; self.push(END, 0); }
}
""",
    "pool.rue": """pub struct Pool {
    count: u64,

    fn new() -> Self { Self { count: 0 } }
    fn intern(inout self, word: str) -> u64 { self.count += 1; word.len() * 100 }
    fn show(borrow self, id: u64) { @dbg(id / 100); }
}
""",
}


def split_by_tag_tests():
    """split-field: a field beside the split one says which kind a read takes,
    values are followed through casts and lists, and a read that nothing
    decides is the caller's, by line."""
    process = server()
    given = {"type": "lex.Token", "field": "value", "into": "name", "seeds": ["Pool.intern", "Pool.show(id)"], "default": "NO_NAME", "rest": "0", "constants": {"18446744073709551615": "NO_NAME"}}

    # The whole job: one call for the field and one for the type.
    result, after = refactored(process, "split-field", TAGGED, given)
    assert result["tags"] == {"kind": {"name": ["STRING", "IDENT"], "value": ["INT"]}} and result["constants"] == ["NO_NAME"], result
    assert result["behaviourMayChange"] is False and "unproven" not in result, result
    assert "pub const NO_NAME: u64 = 18446744073709551615;" in after["lex.rue"] and "CONST_STR, @intCast(t.name)" in after["main.rue"] and "CONST, @intCast(t.value)" in after["main.rue"], after
    assert "{ @dbg(t.value); } else { names.show(t.name); }" in after["main.rue"], after
    typed, after = refactored(process, "introduce-newtype", after, {"name": "Symbol", "seeds": ["Pool.intern", "Token.name", "Pool.show(id)"], "constants": {"18446744073709551615": "NO_SYMBOL"}})
    assert "const Symbols = std.arraybuf.ArrayBuf(pool.Symbol);" in after["main.rue"] and "@intCast(t.name.value)" in after["main.rue"] and "U64s" not in after["main.rue"], after
    assert typed["newDiagnostics"] == [] and "advice" not in typed and len(json.dumps(result)) < 1500 and len(json.dumps(typed)) < 2000, (result, typed)

    def split(files, **extra):
        return run_on_files(process, "split-field", files, {**given, **extra})

    def main(old, new):
        assert TAGGED["main.rue"].count(old) == 1, old
        return {**TAGGED, "main.rue": TAGGED["main.rue"].replace(old, new)}

    def decision(files, *lines, **extra):
        """What is refused, on these lines of main.rue, with the sites to fill in."""
        result, after = split(files, **extra)
        detail = refused_as(result, "needs-decision")
        assert "No file was changed" in result["message"] and after == files, result
        assert [site["line"] for site in detail["sites"]] == list(lines), (lines, detail)
        return detail

    # A value that goes into a cast where nothing says its kind is never left
    # on the old field.
    open_cast = main("    if t.kind == lex.STRING { out.emit(CONST_STR, @intCast(t.value)); return; }", "    out.emit(CONST_STR, @intCast(t.value));")
    line = open_cast["main.rue"][: open_cast["main.rue"].index("CONST_STR, @intCast")].count("\n") + 1
    detail = decision(open_cast, line)
    assert "goes into Out.emit(data)" in json.dumps(detail), detail
    # The refusal has the answer to fill in; as it is, it is none.
    written = [{**site, "in": site["in"].rsplit("/", 1)[-1]} for site in detail["sites"]]
    assert written == [{"in": "main.rue::primary", "line": line, "value": "value or name"}], detail
    refused_as(split(open_cast, sites=written)[0], "bad-arguments")
    answered = [{**site, "value": "name"} for site in written]
    result, after = split(open_cast, sites=answered)
    assert "refused" not in result and "out.emit(CONST_STR, @intCast(t.name));" in after["main.rue"], (result, after)
    # An answer in sites is proof: the read is not listed as unproven.
    assert not any(":%d " % line in row for row in result.get("unproven", {}).get("sites", [])) and "or sites says at every write" in result["behaviour"][1] and result["behaviourMayChange"] is False, result
    # By lines, the last that matches counts, and one that meets no use is
    # refused.
    first = TAGGED["main.rue"][: TAGGED["main.rue"].index("CONST, @intCast")].count("\n") + 1
    _, after = split(open_cast, sites=[{"in": "primary", "lines": [first, line], "value": "name"}, {"in": "main.rue", "line": first, "value": "value"}])
    assert "CONST_STR, @intCast(t.name)" in after["main.rue"] and "CONST, @intCast(t.value)" in after["main.rue"], after
    refused_as(split(open_cast, sites=[*answered, {"in": "primary", "line": 1, "value": "name"}])[0], "no-such-site")
    for wrong in [{"lines": [9, 3]}, {"line": 3, "lines": [3, 4]}]:
        refused_as(split(open_cast, sites=[{"in": "primary", "value": "name", **wrong}])[0], "bad-arguments")

    # What a condition says of the tag where the read is.
    used = "    if t.kind == lex.INT { out.emit(CONST, @intCast(t.value)); return; }\n    if t.kind == lex.STRING { out.emit(CONST_STR, @intCast(t.value)); return; }"
    number, name = "@intCast(t.value)", "@intCast(t.name)"
    for text, wanted in [
        ("if t.kind == lex.INT { } else { if t.kind == lex.END { return; } out.emit(5, @intCast(t.value)); }", name),
        ("if t.kind == lex.INT && t.line > 0 { out.emit(5, @intCast(t.value)); }", number),
        ("if t.kind == lex.INT || t.kind == lex.END { out.emit(5, @intCast(t.value)); }", number),
        ("if !(t.kind != lex.IDENT) { out.emit(5, @intCast(t.value)); }", name),
        ("if lex.IDENT == t.kind { out.emit(5, @intCast(t.value)); }", name),
        ("let kind = t.kind; if kind == lex.IDENT { out.emit(5, @intCast(t.value)); }", name),
        ("match t.kind { 1 => { out.emit(5, @intCast(t.value)); }, _ => {}, }", number),
        ("match t.kind { 1 => {}, 4 => {}, _ => { out.emit(5, @intCast(t.value)); }, }", name),
        ("let copy = t; if copy.kind == lex.IDENT { let data: i64 = @intCast(copy.value); out.emit(5, data); }", None),
        ("if t.kind == lex.IDENT && t.value == 500 { out.emit(5, @intCast(t.value)); }", name),
        ("while t.kind == lex.INT { out.emit(5, @intCast(t.value)); break; }", number),
    ]:
        files = main(used, "    " + text)
        result, after = split(files)
        assert "refused" not in result and result["behaviourMayChange"] is False, (text, result)
        assert program_output(after) == program_output(files), (text, after)
        assert "t.value == 500" not in after["main.rue"], after
        assert "out.emit(5, " + wanted in after["main.rue"] if wanted else "@intCast(copy.name)" in after["main.rue"], (text, after)
    # Where it says nothing, or of another value.
    for text in [
        "if t.kind == lex.INT || t.line > 0 { out.emit(5, @intCast(t.value)); }",
        "if t.kind != lex.INT { } out.emit(5, @intCast(t.value));",
        "if t.kind == lex.INT { } else { } out.emit(5, @intCast(t.value));",
        "if !(t.kind == lex.INT && t.line > 0) { out.emit(5, @intCast(t.value)); }",
        "if t.kind == lex.END { return; } if !(t.kind == lex.INT && t.line > 0) { out.emit(5, @intCast(t.value)); }",
        "let other = lex.Lexer.new(); if other.last.kind == lex.INT { out.emit(5, @intCast(t.value)); }",
        "let mut t = t; if t.kind == lex.INT { t = out.last; out.emit(5, @intCast(t.value)); }",
        "match t.kind { 1 => {}, _ => { out.emit(5, @intCast(t.value)); }, } out.emit(6, @intCast(t.value));",
    ]:
        files = main(used, "    " + text)
        if "out.last" in text:
            files["main.rue"] = files["main.rue"].replace("    sum: i64,", "    sum: i64,\n    last: lex.Token,").replace("sum: 0 }", "sum: 0, last: lexer.last }")
        result, _ = split(files)
        assert "Out.emit(data)" in json.dumps(refused_as(result, "needs-decision")), (text, result)

    # A tag that is changed on its own, or that comes with either kind, says
    # nothing; then the cast is open again, and what is left is no proof.
    poisoned = main("    lexer.end();", "    lexer.last.kind = lex.INT;\n    lexer.end();")
    either = main("    lexer.end();", "    lexer.push(lex.STRING, names.count);\n    lexer.end();")
    for files, count in [(poisoned, 4), (either, 1)]:
        result, _ = split(files)
        detail = refused_as(result, "needs-decision")
        assert "goes into Out.emit(data), which takes other values too" in json.dumps(detail) and len(detail["sites"]) == count, detail
        # One retry with all of them answered.
        told = ["value" if site["line"] in (first, 38) else "name" for site in detail["sites"]]
        result, after = split(files, sites=[{**site, "in": site["in"].rsplit("/", 1)[-1], "value": value} for site, value in zip(detail["sites"], told)])
        assert "refused" not in result and result["behaviourMayChange"] is True, result
        assert program_output(after) == program_output(files) or files is either, after
        assert ["column" in site for site in detail["sites"]] == [site["line"] == 38 for site in detail["sites"]], detail
    assert split(either, sites=[{"in": "primary", "line": first + 1, "value": "name"}])[0]["tags"]["kind"]["either"] == ["STRING"]
    # The variants of an enum.
    variants = """enum Kind { Int, Name, End }
@copy
struct Token { kind: Kind, value: u64 }
fn intern(n: u64) -> u64 { n * 10 }
fn show(id: u64) { @dbg(id); }
fn emit(data: i64) { @dbg(data); }
fn mk(kind: Kind, value: u64) -> Token { Token { kind: kind, value: value } }
fn take(t: Token) {
    match t.kind {
        Kind.Int => { emit(@intCast(t.value)); },
        Kind.Name => { emit(@intCast(t.value)); show(t.value); },
        Kind.End => {},
    }
}
fn main() -> i32 { take(mk(Kind.Int, 4 + 3)); take(mk(Kind.Name, intern(5))); take(mk(Kind.End, 0)); 0 }
"""
    plain = {"type": "Token", "field": "value", "into": "name", "seeds": ["intern", "show(id)"], "default": "0"}
    result, after = refactored(process, "split-field", variants, plain)
    assert result["tags"] == {"kind": {"name": ["Name"], "value": ["Int"]}} and result["behaviourMayChange"] is False, result
    assert "{ emit(@intCast(t.value)); }" in after and "{ emit(@intCast(t.name)); show(t.name); }" in after, after

    # A token that was asked for by its kind: no proof, as another may come,
    # and what is done with the value has the last word.
    parser = """const INT: u64 = 1;
const IDENT: u64 = 2;
@copy
struct Token { kind: u64, value: u64 }
fn intern(n: u64) -> u64 { n * 10 }
struct Parser {
    tokens: [Token; 3],
    at: u64,
    names: [u64; 2],

    fn check(borrow self, kind: u64) -> bool { self.tokens[self.at].kind == kind }
    fn expect(inout self, kind: u64) -> Token {
        let ok = self.check(kind);
        let token = self.tokens[self.at];
        if ok { self.at += 1; } else { @dbg(0); }
        token
    }
}
fn emit(op: u64, data: i64) { @dbg(op); @dbg(data); }
fn main() -> i32 {
    let mut p = Parser { tokens: [Token { kind: IDENT, value: intern(1) }, Token { kind: INT, value: 5 }, Token { kind: IDENT, value: intern(2) }], at: 0, names: [0, 0] };
    let name = p.expect(IDENT);
    emit(1, @intCast(name.value));
    emit(2, @intCast(p.expect(INT).value));
    @dbg(p.expect(IDENT).value);
    0
}
"""
    asked = {"type": "Token", "field": "value", "into": "name", "seeds": ["intern"], "default": "0"}
    result, after = refactored(process, "split-field", parser, asked)
    for text in ["emit(1, @intCast(name.name));", "emit(2, @intCast(p.expect(INT).value));", "@dbg(p.expect(IDENT).name);"]:
        assert text in after, (text, after)
    assert result["behaviourMayChange"] is True, result
    # What it was asked for with is weak evidence: each is listed, first.
    assert result["unproven"]["byUse"] == 3 and all(row.endswith("on weak evidence alone") for row in result["unproven"]["sites"]), result["unproven"]
    for used, wanted in [("if p.expect(INT).value == intern(2) { @dbg(1); }", "p.expect(INT).name =="), ("@dbg(p.expect(IDENT).value + 1);", "p.expect(IDENT).value + 1")]:
        _, after = run_on_files(process, "split-field", parser.replace("@dbg(p.expect(IDENT).value);", used), asked)
        assert wanted in after, (used, after)
    # A constant that the tag is never compared with asks for nothing.
    result, _ = run_on_files(process, "split-field", parser.replace("fn main", "const OTHER: u64 = 2;\nfn pick(n: u64) -> Token { Token { kind: n, value: intern(n) } }\nfn main").replace("@dbg(p.expect(IDENT).value);", "@dbg(pick(OTHER).value);"), asked)
    assert len(refused_as(result, "needs-decision")["sites"]) == 1, result
    # An index and a bounds check are asked of either kind.
    looked = parser.replace("fn main", "const std = @import(\"std\");\nconst U64s = std.arraybuf.ArrayBuf(u64);\nfn size(borrow sizes: U64s, id: u64) -> u64 { if id >= sizes.len() { return 0; } sizes.get_or(id, 0) }\nfn main").replace("    0\n}", "    let sizes = U64s.new();\n    let last = p.names[0];\n    @dbg(size(borrow sizes, intern(3)));\n    @dbg(size(borrow sizes, p.tokens[0].value));\n    0\n}")
    _, after = refactored(process, "split-field", looked, asked)
    assert "size(borrow sizes, p.tokens[0].name)" in after, after

    # What is read out of a list of the kind is of it.
    files = main("    lexer.end();", "    if lexer.last.value == out.names.get_or(0, 0) { @dbg(6); }\n    lexer.end();")
    result, after = refactored(process, "split-field", files, given)
    assert "if lexer.last.name == out.names.get_or(0, 0)" in after["main.rue"], after

    # The fillers: a constant expression, a name that is declared for one.
    _, after = refactored(process, "split-field", TAGGED, {**given, "default": "18446744073709551615 - 1", "constants": {}})
    assert "name: 18446744073709551615 - 1, line: 0" in after["lex.rue"], after
    _, after = refactored(process, "split-field", TAGGED, {**given, "default": "18446744073709551615"})
    assert "pub const NO_NAME: u64 = 18446744073709551615;" in after["lex.rue"] and "self.push(INT, value, NO_NAME)" in after["lex.rue"], after
    for wrong in [{"default": "1 - 2", "constants": {}}, {"default": "UNKNOWN", "constants": {}}]:
        refused_as(split(TAGGED, **wrong)[0], "bad-arguments")
    refused_as(split(TAGGED, default="INT", constants={"1": "INT"})[0], "name-taken")
    close(process)


def list_element_tests():
    """introduce-newtype: the elements of a list are a slot too, and one whose
    every element is of the kind gets a type of its own."""
    process = server()
    head = """const std = @import("std");
const U64s = std.arraybuf.ArrayBuf(u64);
fn intern(n: u64) -> u64 { n * 7 }
fn text(id: u64) { @dbg(id); }
"""
    made = "let mut names = U64s.new(); names.push(intern(2)); "
    out = "text(names.get_or(0, 9)); "

    def retyped(body, *wanted, head=head):
        result, after = refactored(process, "introduce-newtype", head + "fn main() -> i32 { " + body + "0 }\n", {"name": "Id", "seeds": ["intern", "text(id)"]})
        for text in wanted:
            assert text in after, (text, after)
        return result, after

    # All of the list is of the kind: its alias is renamed when nothing else
    # uses it, and another is declared beside it when something does.
    new = "const Ids = std.arraybuf.ArrayBuf(Id);"
    result, after = retyped(made + "names.set(0, intern(3)); " + out + "@dbg(names.get_or(0, 1) + names.len()); let _ = names.pop(); ", new, "Ids.new(); names.push(intern(2)); names.set(0, intern(3)); text(names.get_or(0, Id { value: 9 })); @dbg(names.get_or(0, Id { value: 1 }).value + names.len())")
    assert "U64s" not in after and "lists" not in result, (result, after)
    _, after = retyped(made + "let mut counts = U64s.new(); counts.push(names.len()); @dbg(counts.get_or(0, 0)); " + out, new, "const U64s = std.arraybuf.ArrayBuf(u64);", "let mut counts = U64s.new(); counts.push(names.len())")
    retyped(made + "let mut more: U64s = U64s.new(); more = names; text(more.get_or(0, 9)); ", new, "let mut more: Ids = Ids.new(); more = names; text(more.get_or(0, Id { value: 9 }))")
    retyped(made + out + "@dbg(Ids); ", "const IdList = std.arraybuf.ArrayBuf(Id);", "IdList.new()", head=head + "const Ids: i32 = 4;\n")
    # The type written out, in a field and a parameter.
    direct = head.replace("const U64s = std.arraybuf.ArrayBuf(u64);", "const ArrayBuf = std.arraybuf.ArrayBuf;") + "struct P { names: ArrayBuf(u64) }\nfn first(borrow names: ArrayBuf(u64)) -> u64 { names.get_or(0, 0) }\n"
    retyped("let mut p = P { names: ArrayBuf(u64).new() }; p.names.push(intern(2)); text(first(borrow p.names)); ", "struct P { names: ArrayBuf(Id) }", "borrow names: ArrayBuf(Id)) -> Id", "ArrayBuf(Id).new() }; p.names.push(intern(2)); text(first(borrow p.names))", head=direct)
    # One that holds something else too, or goes where it is not followed,
    # stays, and the result says why.
    generic = head + "fn size(comptime T: type, borrow list: std.arraybuf.ArrayBuf(T)) -> u64 { list.len() }\n"
    for body, why, above in [
        (made + "names.push(names.len()); " + out, "it also gets ", head),
        (made + out + "@dbg(size(u64, borrow names)); ", "is not followed", generic),
        (made + out + "let last = names.pop(); ", "is not followed", head),
        (made + "let copy = names; text(copy.get_or(0, 9)); ", "is not followed", head),
        ("let mut names = Names.new(); names.push(intern(2)); " + out, "is not followed", head + "const Names = U64s;\n"),
    ]:
        result, after = retyped(body, "names.push(intern(2).value)", head=above)
        assert len(result["lists"]) == 1 and "main(names): its elements stay u64" in result["lists"][0] and why in result["lists"][0] and "ArrayBuf(Id)" not in after, (body, result, after)
    # A cast takes the value out of its type, for an enum there is no way to.
    retyped("let wide: i64 = @intCast(intern(2)); @dbg(wide); text(@intCast(wide)); ", "@intCast(intern(2).value)", "text(Id { value: @intCast(wide) })")
    modes = "fn MODE_A() -> u64 { 1 }\nfn MODE_B() -> u64 { 2 }\nstruct S { mode: u64 }\nfn main() -> i32 { let s = S { mode: MODE_A() }; BODY if s.mode == MODE_B() { @dbg(5); } 0 }\n"
    for body in ["let wide: i64 = @intCast(s.mode); @dbg(wide);", "let wide: i64 = @intCast(MODE_B()); @dbg(wide);", "let wide: i64 = 2; let t = S { mode: @intCast(wide) }; @dbg(t.mode == MODE_B());"]:
        result, _ = run_on_files(process, "introduce-enum", modes.replace("BODY", body), {"name": "Mode", "prefix": "MODE_"})
        assert refused_as(result, "needs-decision")["count"] == 1, (body, result)
    close(process)


FILLED = """const std = @import("std");
const U64s = std.arraybuf.ArrayBuf(u64);
const NUMBER: u64 = 1;
const WORD: u64 = 2;
const NONE: u64 = 18446744073709551615;
@copy
struct Token { kind: u64, value: u64 }
fn intern(n: u64) -> u64 { n * 7 }
fn text(id: u64) { if id != NONE { @dbg(id); } }
fn word(n: u64) -> Token {
    BODY
    Token { kind: if v == 0 { NUMBER } else { WORD }, value: v }
}
fn main() -> i32 {
    let t = word(3);
    if t.kind == WORD { text(t.value); }
    let m = Token { kind: NUMBER, value: 5 };
    if m.kind == NUMBER { @dbg(m.value + 1); }
    0
}
"""


def filler_tests():
    """What stands beside a value of the kind for want of one gets the name of
    none: in split-field, and in introduce-newtype where it is asked for."""
    process = server()
    given = {"type": "Token", "field": "value", "into": "name", "seeds": ["intern", "text(id)"], "default": "NONE", "rest": "0"}

    def split(body, **extra):
        source = FILLED.replace("BODY", body).replace("if v == 0 { NUMBER } else { WORD }", "WORD")
        result, after = refactored(process, "split-field", source, {**given, **extra})
        assert "value: 0, name: v }" in after, after
        return result, after

    for body, wanted in [
        ("let v = if n > 2 { intern(n) } else { 0 };", "{ intern(n) } else { NONE }"),
        ("let v = if n > 9 { 0 } else if n > 2 { intern(n) } else { 0 };", "{ NONE } else if n > 2 { intern(n) } else { NONE }"),
        ("let v = match n { 3 => intern(n), _ => 0 };", "3 => intern(n), _ => NONE }"),
        ("let mut v = 0; if n > 2 { v = intern(n); }", "let mut v = NONE; if n > 2 { v = intern(n); }"),
        ("let mut v = intern(n); if n > 9 { v = 0; }", "if n > 9 { v = NONE; }"),
        ("let w = if n > 2 { intern(n) } else { 0 }; let v = w;", "{ intern(n) } else { NONE }; let v = w;"),
    ]:
        result, after = split(body)
        assert wanted in after and result["fillers"]["count"] == body.count(" 0"), (body, result, after)
        assert all(row.endswith("is NONE") for row in result["fillers"]["sites"]), result
    # One that is no filler stays: another number than `rest`, and one that
    # something else looks at.
    for body in ["let v = if n > 2 { intern(n) } else { 4 };", "let v = if n > 2 { intern(n) } else { 0 }; if v == 0 { @dbg(1); }", "let v = if n > 2 { intern(n) } else { 0 }; @dbg(v + 1);"]:
        result, after = split(body)
        assert body in after and "fillers" not in result, (body, result, after)
    # Nor one that the caller says the place of.
    body = "let v = if n > 2 { intern(n) } else { 0 };"
    result, after = split(body, sites=[{"in": "word", "value": "name"}])
    assert body in after and "fillers" not in result, (result, after)

    # introduce-newtype keeps what is there, and says how to change it.
    listed = FILLED.replace("BODY", "let mut ids = U64s.new(); ids.push(intern(n)); text(ids.get_or(0, 0)); if ids.get_or(7, 0) == ids.get_or(8, 1) { @dbg(9); }\n    let v = if n > 2 { intern(n) } else { 0 };").replace("value: v }", "value: 0 }").replace("if v == 0 { NUMBER } else { WORD }", "known").replace("    Token { kind: known", "    let known = if text2(v) { NUMBER } else { WORD };\n    Token { kind: known").replace("fn word(", "fn text2(id: u64) -> bool { id == NONE }\nfn word(").replace("text(t.value)", "@dbg(t.value)")
    asked = {"name": "Id", "seeds": ["intern", "text(id)", "text2(id)"]}
    result, after = refactored(process, "introduce-newtype", listed, asked)
    advice = [line for line in result["advice"] if "for want" in line or "only where there is no Id" in line]
    assert len(advice) == 1 and "fallback: \"NO_ID\"" in advice[0] and 'constants: {"18446744073709551615": "NO_ID"}' in advice[0] and "ID_0" not in json.dumps(result), result
    # The largest value is no harmless stand-in: counting with it overflows.
    assert "arithmetic on those values sees 18446744073709551615, so adding to it overflows" in advice[0], advice
    assert "behaviourMayChange" not in result and "ids.get_or(7, Id { value: 0 }) == ids.get_or(8, Id { value: 1 })" in after, (result, after)
    named = {**asked, "constants": {"18446744073709551615": "NO_ID"}}
    result, _ = run_on_files(process, "introduce-newtype", listed, named, commit=False)
    assert any("pass fallback: \"NO_ID\"" in line for line in result["advice"]), result
    result, after = run_on_files(process, "introduce-newtype", listed, {**named, "fallback": "NO_ID"})
    assert "ids.get_or(7, NO_ID) == ids.get_or(8, NO_ID)" in after and "{ intern(n) } else { NO_ID }" in after and "text(ids.get_or(0, NO_ID))" in after, after
    assert result["behaviourMayChange"] is True and result["fallbacks"]["count"] == 4 and any(line.startswith("MAY CHANGE: where there is no Id, 4 places now give NO_ID, not 0 or 1") for line in result["behaviour"]), result
    assert "Token { value" not in after and "advice" not in result, (result, after)
    refused_as(run_on_files(process, "introduce-newtype", listed, {**named, "fallback": "NO"})[0], "bad-arguments")
    # What a variable starts as, where something else goes into it later.
    result, after = run_on_files(process, "introduce-newtype", "const NONE: u64 = 18446744073709551615;\nfn intern(n: u64) -> u64 { n }\nfn text(id: u64) -> bool { id == NONE }\nfn main() -> i32 { let mut v = 0; if text(intern(3)) { v = intern(4); } let w = 5; @dbg(text(v)); @dbg(text(w)); 0 }\n", {**named, "seeds": ["intern", "text(id)"], "fallback": "NO_ID"})
    assert "let mut v = NO_ID;" in after and "5 }" in after and result["fallbacks"]["count"] == 1, (result, after)
    # A constant that is a value by itself is no fallback.
    result, after = refactored(process, "introduce-newtype", "fn text(id: u64) -> u64 { id }\nfn main() -> i32 { @intCast(text(7) + text(7)) }\n", {"name": "Id", "seeds": ["text(id)"], "constants": {"18446744073709551615": "NO_ID"}, "fallback": "NO_ID"})
    assert "text(Id { value: 7 }).value + text(Id { value: 7 }).value" in after and "fallbacks" not in result, (result, after)
    close(process)


SEEDED = {
    "pool.rue": """pub struct Pool {
    count: u64,
    id: u64,

    fn new() -> Self { Self { count: 3, id: 1 } }
    fn intern(borrow self, n: u64) -> u64 { n * 7 }
    fn size(borrow self, id: u64) -> u64 { id % 5 }
    fn same(borrow self, left: u64, right: u64) -> bool { left == right }
    fn far(borrow self, id: u64, by: i64) -> i64 { by }
}
pub fn pick(comptime T: type, id: u64) -> u64 { id }
""",
    "main.rue": """const pool = @import("pool.rue");
@copy
struct Value { tag: u64, data: i64 }
struct Heap {
    top: u64,

    fn add(borrow self, n: u64) -> u64 { n + self.top }
    fn at(borrow self, id: u64) -> bool { id == 4 }
}
fn called(name: u64) -> bool { name == 14 }
fn measured(width: u64) -> u64 { width + 1 }
fn either(n: u64) -> bool { n == 4 }
fn wide(size: u32) -> u32 { size }
fn main() -> i32 {
    let p = pool.Pool.new();
    let heap = Heap { top: 1 };
    let a = Value { tag: 1, data: @intCast(p.intern(2)) };
    let b = Value { tag: 2, data: @intCast(heap.add(3)) };
    if p.same(@intCast(a.data), @intCast(a.data)) { @dbg(1); }
    if heap.at(@intCast(b.data)) { @dbg(2); }
    if called(@intCast(a.data)) { @dbg(3); }
    if either(@intCast(a.data)) || either(p.count) { @dbg(4); }
    @dbg(measured(@intCast(a.data)));
    @dbg(p.size(p.intern(4)) + p.count);
    @dbg(p.far(9, 8));
    @dbg(pool.pick(i32, 2));
    @dbg(wide(6));
    0
}
""",
}


def seed_glob_tests():
    """One seed for many slots, what it took, and which the values reach only
    through casts."""
    process = server()

    def newtype(commit=True, **arguments):
        if not commit:
            return run_on_files(process, "introduce-newtype", SEEDED, {"name": "Id", **arguments}, commit=False)
        return refactored(process, "introduce-newtype", SEEDED, {"name": "Id", **arguments})

    result, after = newtype(seeds=["Pool.intern", "Pool.*(id)"])
    # Not the field called id, nor a generic function's.
    assert result["seeded"] == {"Pool.*(id)": "Pool.size(id), Pool.far(id)"}, result
    assert "id: Id) -> u64 { id.value % 5 }" in after["pool.rue"] and "by: i64) -> i64" in after["pool.rue"] and "    id: u64,\n" in after["pool.rue"], after
    # What is calculated with is named, with what to pass to keep it out.
    result, _ = newtype(seeds=["Pool.intern", "Pool.*"])
    assert result["seeded"] == {"Pool.*": "Pool.intern(n), Pool.size, Pool.size(id), Pool.same(left), Pool.same(right), Pool.far(id)"}, result
    assert any("calculates with" in line and 'keep: ["Pool.intern(n)","Pool.size","Pool.size(id)"]' in line for line in result["advice"]), result
    result, after = newtype(seeds=["Pool.same(left)", "Pool.*"], keep=["Pool.size", "Pool.intern(n)"])
    assert result["seeded"] == {"Pool.*": "Pool.intern, Pool.size(id), Pool.same(right), Pool.far(id)"} and "size(borrow self, id: Id) -> u64" in after["pool.rue"], (result, after)
    # A field by its name, a module, and the type of what is named by itself.
    assert newtype(seeds=["*.top"])[0]["seeded"] == {"*.top": "Heap.top"}
    assert newtype(seeds=["pool.rue::*(id)"])[0]["seeded"] == {"pool.rue::*(id)": "Pool.size(id), Pool.far(id)"}
    result, _ = newtype(False, seeds=["*"])
    assert result["refused"] == "bad-seed" and "i64" in result["message"] and "u64" in result["message"] and "Pool.find" in result["message"], result
    assert newtype(False, seeds=["wide(size)", "*"])[0]["seeded"] == {"*": "wide"}
    for seeds, keep, why in [(["Pool.intern", "Pool.x*"], [], "matches no parameter"), (["Pool.x*"], [], "match no parameter"), (["Pool.*(by)", "Pool.intern"], [], "1 of other types"), (["Pool.*(id)"], ["Pool.*"], "keep names everything")]:
        result, _ = newtype(False, seeds=seeds, keep=keep)
        assert result["refused"] == "bad-seed" and why in result["message"], result

    # Parameters that get the values only through a cast: not one that is
    # calculated with, not one that gets a count too, and not where the type's
    # own ids go into the same field.
    result, _ = newtype(seeds=["Pool.intern"])
    rows = result["likelyAlso"]
    assert [row.split(" ")[0] for row in rows] == ["pool.rue::Pool.same(left)", "pool.rue::Pool.same(right)", "main.rue::called(name)"], result
    assert rows[0].endswith("what is retyped goes into Value.data") and "gets `@intCast(a.data)` (" in rows[0], rows
    assert any(line.startswith("3 parameters may hold a Id too") or line.startswith("3 parameters may hold an Id too") for line in result["advice"]), result
    result, after = newtype(seeds=["Pool.intern", "Pool.same(*)", "called(name)"])
    assert "likelyAlso" not in result and "p.same(pool.Id { value: @intCast(a.data) }" in after["main.rue"], (result, after)
    # What is kept is not asked about, nor what lies behind it.
    assert "likelyAlso" not in newtype(False, seeds=["Pool.intern"], keep=["Value.data"])[0]

    # split-field takes them as well, of the field's type.
    files = FILLED.replace("BODY", "let v = intern(n);").replace("if v == 0 { NUMBER } else { WORD }", "WORD")
    result, after = refactored(process, "split-field", files, {"type": "Token", "field": "value", "into": "name", "seeds": ["intern", "te*(id)"], "default": "NONE", "rest": "0"})
    assert result["seeded"] == {"te*(id)": "text(id)"} and "value: 0, name: v }" in after, (result, after)
    close(process)


def plan_tests():
    """A dry run's plan is committed by its id, once, while nothing changed."""
    lib = "pub fn one() -> i32 { 1 }\npub fn two() -> i32 { 2 }\n"
    files = {"main.rue": 'const std = @import("std");\nconst U64s = std.arraybuf.ArrayBuf(u64);\nconst lib = @import("lib.rue");\nconst other = @import("other.rue");\nfn main() -> i32 { lib.one() + lib.two() + other.three() }\n', "lib.rue": lib, "other.rue": "pub fn three() -> i32 { 3 }\n"}
    rename = {"name": "lib.rue::one", "newName": "uno"}

    with tempfile.TemporaryDirectory() as directory:
        base = pathlib.Path(directory, "program")
        library = pathlib.Path(directory, "std")
        shutil.copytree(os.environ["RUE_STD_PATH"], library)
        temporary = pathlib.Path(directory, "tmp")
        temporary.mkdir()
        environment = {"RUE_STD_PATH": str(library), "TMPDIR": str(temporary)}
        root = str(base / "main.rue")

        def fresh():
            shutil.rmtree(base, ignore_errors=True)
            base.mkdir()
            for name, text in files.items():
                (base / name).write_text(text)

        def now():
            return {path.name: path.read_text() for path in base.iterdir()}

        def through_server(tool, **arguments):
            return handle_call(process, tool, {"root": root, **arguments})[0]

        def through_cli(tool, **arguments):
            if tool == "script":
                steps = "".join(json.dumps(step) + "\n" for step in arguments["steps"])
                return cli(["script", "--root", root], stdin=steps, extra_env=environment)[1]
            return cli(["call", tool, "--json", json.dumps({"root": root, **arguments})], extra_env=environment)[1]

        process = server(environment)
        for ask in (through_server, through_cli):
            fresh()
            dry = ask("rename", **rename)
            assert dry["writeIt"].startswith('commit {root, plan: "' + dry["plan"] + '"}') and list(dry)[-1] == "writeIt" and now() == files, dry
            # Another dry run takes nothing from it.
            assert ask("rename", name="lib.rue::two", newName="dos")["plan"] != dry["plan"]
            done = ask("commit", plan=dry["plan"])
            assert done["committed"] is True and done["files"] == 2 and done["plan"] == dry["plan"] and len(json.dumps(done)) < 400, done
            assert "fn uno()" in now()["lib.rue"] and "lib.uno()" in now()["main.rue"] and "fn two()" in now()["lib.rue"], now()
            # It is written once, and those beside it fit the program no more.
            refused_as(ask("commit", plan=dry["plan"]), "no-such-plan")
            # A file that no edit is in, one that is gone, the standard library.
            for touched, change in [
                (base / "other.rue", lambda path: path.write_text("pub fn three() -> i32 { 4 }\n")),
                (base / "other.rue", lambda path: path.write_text(path.read_text() + 'const more = @import("more.rue");\n')),
                (library / "cmp.rue", lambda path: path.write_text(path.read_text() + "\n")),
            ]:
                fresh()
                (base / "more.rue").write_text("")
                dry = ask("rename", **rename)
                before = touched.read_text()
                change(touched)
                held = now()
                refused = ask("commit", plan=dry["plan"])
                assert refused["refused"] == "stale" and touched.name in json.dumps(refused["detail"]) and now() == held, (touched, refused)
                # Put back, it is what was checked.
                touched.write_text(before)
                assert ask("commit", plan=dry["plan"])["committed"] is True
            # One that creates a file and removes another; not over a new one.
            fresh()
            dry = ask("move-file", **{"from": str(base / "lib.rue"), "to": str(base / "sub.rue")})
            assert "plan" in dry, dry
            (base / "sub.rue").write_text("")
            assert ask("commit", plan=dry["plan"])["refused"] == "stale" and (base / "lib.rue").exists()
            (base / "sub.rue").unlink()
            done = ask("commit", plan=dry["plan"])
            assert done["committed"] is True and sorted(now()) == ["main.rue", "other.rue", "sub.rue"] and now()["sub.rue"] == lib, (done, now())
            # What a commit would refuse has none, nor has a commit.
            fresh()
            broken = ask("edit", ops=[{"op": "replace-body", "handle": "lib.rue::one", "body": "{ true }"}])
            assert broken["newDiagnostics"] and "plan" not in broken and "writeIt" not in broken, broken
            assert "plan" not in ask("rename", **rename, commit=True)
            # A script's, which is all of its steps.
            fresh()
            steps = [{"tool": "rename", **rename}, {"tool": "rename", "name": "lib.rue::two", "newName": "dos"}]
            dry = ask("script", steps=steps)
            assert dry["ok"] is True and dry["committed"] is False and "run again" not in dry.get("message", "") and now() == files, dry
            assert all("plan" not in step.get("result", step) for step in dry["steps"]), dry
            assert ask("commit", plan=dry["plan"])["committed"] is True and "fn uno()" in now()["lib.rue"] and "lib.dos()" in now()["main.rue"], now()
            assert "plan" not in ask("script", steps=[{"tool": "show", "handles": ["main"]}])
            # The newest eight are kept.
            fresh()
            plans = [ask("rename", name="lib.rue::one", newName="n%d" % number)["plan"] for number in range(9)]
            refused_as(ask("commit", plan=plans[0]), "no-such-plan")
            assert ask("commit", plan=plans[1])["committed"] is True and "fn n1()" in now()["lib.rue"], now()
            for plan, reason in [("", "bad-arguments"), ("../x", "bad-arguments"), ("p0000000", "no-such-plan")]:
                refused_as(ask("commit", plan=plan), reason)
            # An id is never echoed whole.
            refused = ask("commit", plan="p" * 5000)
            assert refused["refused"] == "bad-arguments" and len(refused["message"]) < 200, refused
        # A plan made with one standard library is not written with another.
        fresh()
        other = pathlib.Path(directory, "std2")
        shutil.copytree(library, other)
        (other / "cmp.rue").write_text((other / "cmp.rue").read_text() + "\n")
        dry = through_cli("rename", **rename)
        _, refused, _ = cli(["call", "commit", "--json", json.dumps({"root": root, "plan": dry["plan"]})], extra_env={**environment, "RUE_STD_PATH": str(other)})
        assert refused["refused"] == "stale" and refused["detail"]["library"] is True and now() == files, refused
        assert through_cli("commit", plan=dry["plan"])["committed"] is True
        # A root of another spelling, and another program.
        fresh()
        dry = through_server("rename", **rename)
        shutil.copytree(base, pathlib.Path(directory, "twin"))
        refused_as(handle_call(process, "commit", {"root": str(pathlib.Path(directory, "twin", "main.rue")), "plan": dry["plan"]})[0], "no-such-plan")
        assert handle_call(process, "commit", {"root": str(base / ".." / "program" / "main.rue"), "plan": dry["plan"]})[0]["committed"] is True
        # The next call goes on from what was written.
        assert through_server("references", name="uno")["count"] == 1
        result = raw_call(process, "script", {"root": root, "steps": [{"tool": "commit", "plan": "p1"}]})
        assert "commits as a whole" in json.dumps(result), result
        close(process)
        # The command line's are for this user alone, and no others are read.
        kept, = temporary.iterdir()
        assert kept.name.startswith("rue-tool-plans-") and kept.stat().st_mode & 0o777 == 0o700, kept
        assert len(list(kept.iterdir())) <= 8 and all(path.stat().st_mode & 0o777 == 0o600 for path in kept.iterdir())
        fresh()
        dry = through_cli("rename", **rename)
        path, = [path for path in kept.iterdir() if path.name.endswith(dry["plan"])]
        text = path.read_text()
        path.write_text(text.replace("uno", "odd"))
        refused_as(through_cli("commit", plan=dry["plan"]), "no-such-plan")
        path.write_text(text)
        kept.chmod(0o755)
        refused_as(through_cli("commit", plan=dry["plan"]), "no-such-plan")
        assert "plan" not in through_cli("rename", **rename)
        kept.chmod(0o700)
        assert through_cli("commit", plan=dry["plan"])["committed"] is True and "fn uno()" in now()["lib.rue"]


def review_follow_up_tests():
    """Callbacks, constants, kept types and shorthand in introduce-newtype;
    comments between extract-struct and inline-struct; files that move-file
    cannot change; whole values that inline-struct builds."""
    process = server()

    # A function passed as a value keeps its signature, and the refusal says
    # what to keep; with that kept the values are unwrapped where they go in.
    callback = "struct E { id: u64, n: u64 }\nfn twice(x: u64) -> u64 { x * 2 }\nfn apply(f: fn(u64) -> u64, v: u64) -> u64 { f(v) }\nfn main() -> i32 { let e = E { id: 3, n: 4 }; @dbg(twice(e.id)); @dbg(apply(twice, 5)); @dbg(e.n); 0 }\n"
    result, _ = run_on_files(process, "introduce-newtype", callback, {"name": "Id", "seeds": ["E.id"]})
    assert refused_as(result, "function-value")["keep"] == ["twice(x)"] and 'pass keep: ["twice(x)"]' in result["message"], result
    _, after = refactored(process, "introduce-newtype", callback, {"name": "Id", "seeds": ["E.id"], "keep": ["twice(x)"]})
    assert "@dbg(twice(e.id.value))" in after and "fn twice(x: u64)" in after, after

    # A named value written into a slot that only the spread reached is asked
    # about first, while nothing is kept.
    counted = "struct E { id: u64, n: u64 }\nstruct Stat { hits: u64 }\nfn look(id: u64) -> u64 { id }\nfn main() -> i32 { let e = E { id: 0, n: 4 }; let s = Stat { hits: look(e.id) }; let t = Stat { hits: 0 }; @dbg(s.hits + t.hits); 0 }\n"
    named = {"name": "Id", "seeds": ["E.id"], "constants": {"0": "NO_ID"}}
    result, _ = run_on_files(process, "introduce-newtype", counted, named, commit=False)
    assert result["advice"][0].startswith("NO_ID is written into 1 slot that only the spread reached") and '(["Stat.hits"])' in result["advice"][0], result
    result, _ = run_on_files(process, "introduce-newtype", counted, {**named, "keep": ["E.n"]}, commit=False)
    assert not any("only the spread reached" in line for line in result.get("advice", [])), result
    # A name that is no string, and a type that holds nothing to keep.
    result, _ = run_on_files(process, "introduce-newtype", counted, {**named, "constants": {"0": 5}})
    assert refused_as(result, "bad-arguments") is None and "is given 5, which is no name" in result["message"], result
    tagged = "struct E { id: u64, n: u64 }\nenum Ev { A(u64), B }\nfn look(id: u64) -> u64 { id }\nfn main() -> i32 { let e = E { id: 3, n: 4 }; let ev = Ev.A(look(e.id)); match ev { Ev.A(x) => @dbg(x), Ev.B => @dbg(0) }; @dbg(e.n); 0 }\n"
    result, _ = refactored(process, "introduce-newtype", tagged, {"name": "Id", "seeds": ["E.id"], "keep": ["Ev"]})
    assert result["kept"]["stoppedNothing"] == ["Ev"], result
    refused_as(run_on_files(process, "introduce-newtype", tagged, {"name": "Id", "seeds": ["E.id"], "keep": ["Evx"]})[0], "bad-arguments")

    # A shorthand initializer is written out where one side is retyped.
    shorthand = "@copy\nstruct E { id: u64, n: u64 }\n@copy\nstruct F { id: u64 }\nfn mk(id: u64, n: u64) -> E { E { id, n } }\nfn back(e: E) -> F { let id = e.id; F { id } }\nfn main() -> i32 { let e = mk(3, 4); let f = back(e); @dbg(e.id + e.n + f.id); 0 }\n"
    _, after = refactored(process, "introduce-newtype", shorthand, {"name": "Id", "seeds": ["E.id"]})
    assert "E { id: Id { value: id }, n }" in after and "F { id }" in after, after
    _, after = refactored(process, "introduce-newtype", shorthand, {"name": "Id", "seeds": ["E.id"], "keep": ["F.id"]})
    assert "F { id: id.value }" in after and "E { id: Id { value: id }, n }" in after, after

    # A comment behind a field stays behind it, both ways.
    for source in [
        "fn t(n: i32) -> i32 { n }\nstruct Body {\n    a: i32, // ca\n    py: i32, // c1\n    px: i32, // c2\n    z: i32, // cz\n}\nfn main() -> i32 {\n    let b = Body {\n        a: 1, // la\n        py: t(3), // l1\n        px: t(2), // l2\n        z: 4,\n    };\n    @dbg(b.a + b.px + b.py + b.z);\n    0\n}\n",
        "fn t(n: i32) -> i32 { n }\nstruct Body {\n    a: i32,\n    // above py\n    py: i32, // c1\n    px: i32,\n    z: i32,\n}\nfn main() -> i32 { let b = Body { a: 1, py: t(3), // c1\n px: t(2), z: 4 }; @dbg(b.a + b.px + b.py + b.z); 0 }\n",
    ]:
        _, extracted = refactored(process, "extract-struct", source, {"type": "Body", "fields": ["py", "px"], "into": "Pos", "name": "at"})
        _, back = refactored(process, "inline-struct", extracted, {"field": "Body.at"})
        # All that is left of it is the new struct's declaration.
        declared = extracted[extracted.index("@copy\nstruct Pos"):extracted.index("struct Body")]
        assert "py: i32, // c1\n" in declared and back.replace(declared, "", 1) == source, (source, extracted, back)

    # Whole values of a @copy struct that are built from its fields.
    whole = "@copy\nstruct P {\n    x: i32,\n    y: i32,\n\n    fn len(self) -> i32 { self.x + self.y }\n    fn bump(inout self) { self.x = self.x + 1; }\n}\nstruct B { at: P, z: i32 }\nfn main() -> i32 { BODY 0 }\n"
    for body, wanted in [
        ("let b = B { at: P { x: 1, y: 2 }, z: 3 }; @dbg(b.at.len());", "@dbg((P { x: b.x, y: b.y }).len());"),
        ("let b = B { at: P { x: 1, y: 2 }, z: 3 }; @assert_eq(b.at, P { x: 1, y: 2 });", "@assert_eq(P { x: b.x, y: b.y }, P { x: 1, y: 2 });"),
    ]:
        _, after = refactored(process, "inline-struct", whole.replace("BODY", body), {"field": "B.at"})
        assert wanted in after, after
    # What would change the value it is called on is not.
    refused_as(run_on_files(process, "inline-struct", whole.replace("BODY", "let mut b = B { at: P { x: 1, y: 2 }, z: 3 }; b.at.bump(); @dbg(b.at.x);"), {"field": "B.at"})[0], "needs-decision")
    close(process)

    # A file of the directory that the program does not read and that imports
    # the moved file is named.
    with tempfile.TemporaryDirectory() as directory:
        base = pathlib.Path(directory)
        files = {"main.rue": 'const lib = @import("lib.rue");\nfn main() -> i32 { lib.one() }\n', "lib.rue": "pub fn one() -> i32 { 1 }\n",
                 "lib_test.rue": 'const lib = @import("lib.rue");\ntest "one" { @assert(lib.one() == 1); }\n',
                 "sub/deep.rue": 'const x = 1;\nconst lib = @import("../lib.rue");\n', "sub/other.rue": 'const lib = @import("../other.rue");\n'}
        for name, text in files.items():
            (base / name).parent.mkdir(parents=True, exist_ok=True)
            (base / name).write_text(text)
        process = server()
        result, _ = handle_call(process, "move-file", {"root": str(base / "main.rue"), "from": str(base / "lib.rue"), "to": str(base / "core.rue"), "commit": True})
        close(process)
        assert result["committed"] is True and result["notImported"]["count"] == 2, result
        assert [row.rsplit("/", 1)[-1] for row in result["notImported"]["files"]] == ["lib_test.rue:1", "deep.rue:2"], result
        assert any("notImported lists them" in line for line in result["behaviour"]) and (base / "lib_test.rue").read_text() == files["lib_test.rue"], result


def split_hop_tests():
    """A value of either kind that reaches a write of the split field through
    a parameter, a struct in a variable, a return or another function is split
    along the way or asked about; it never stays because it is counted."""
    process = server()
    program = """const INT: u8 = 1;
const NAME: u8 = 2;
struct Pool {
    base: u64,
    fn intern(borrow self, n: u64) -> u64 { n + self.base }
    fn text(borrow self, id: u64) -> u64 { id + 1 }
}
@copy
struct Tok { kind: u8, value: u64 }
MAKE
fn show(borrow p: Pool, t: Tok) -> u64 { let a = mk(INT, 4); let b = mk(NAME, t.value); if t.kind == NAME { p.text(b.value) } else { a.value + b.value } }
fn main() -> i32 {
    let p = Pool { base: 1000 };
    @dbg(mk(INT, 11).value + 0);
    let n = Tok { kind: NAME, value: p.intern(1) };
    @dbg(show(borrow p, n));
    let m = Tok { kind: INT, value: 1000 };
    @dbg(show(borrow p, m));
    0
}
"""
    arguments = {"type": "Tok", "field": "value", "into": "sym", "seeds": ["Pool.intern", "Pool.text(id)"], "default": "77", "rest": "55"}
    asked = {
        "let-bound": "fn mk(k: u8, v: u64) -> Tok { let zz: u64 = v + 900; let t = Tok { kind: k, value: v }; if zz > 0 { t } else { t } }",
        "returned through if/else": "fn mk(k: u8, v: u64) -> Tok { let zz: u64 = v + 900; if zz > 0 { Tok { kind: k, value: v } } else { Tok { kind: k, value: v } } }",
        "returned early": "fn mk(k: u8, v: u64) -> Tok { let t = Tok { kind: k, value: v }; if v > 3 { return t; } t }",
        "two functions": "fn mk0(k: u8, v: u64) -> Tok { let t = Tok { kind: k, value: v }; t }\nfn mk(k: u8, v: u64) -> Tok { let t = mk0(k, v); if v > 0 { t } else { t } }",
        "two functions, counted in the second": "fn mk0(k: u8, v: u64) -> Tok { let w: u64 = v * 1; let t = Tok { kind: k, value: v }; if w > 0 { t } else { t } }\nfn mk(k: u8, v: u64) -> Tok { mk0(k, v) }",
    }
    for name, make in asked.items():
        result, _ = run_on_files(process, "split-field", program.replace("MAKE", make), arguments)
        rows = [row for rows in refused_as(result, "needs-decision")["needsDecision"].values() for row in rows]
        assert any(row[2] == "value: v" for row in rows), (name, result)
        # The read that only counting decided is asked about too, where the tag says otherwise.
        assert all(row[2] == "value: v" or "only what is done with it" in row[3] for row in rows), (name, result)
    # Where nothing counts it, the parameter is split instead.
    for make in [
        "fn mk(k: u8, v: u64) -> Tok { Tok { kind: k, value: v } }",
        "fn mk(k: u8, v: u64) -> Tok { let t = Tok { kind: k, value: v }; if k > 0 { t } else { t } }",
    ]:
        result, _ = refactored(process, "split-field", program.replace("MAKE", make), arguments)
        assert result["parameters"] == ["mk(sym)"], result

    # Counting decides a read only weakly: against what the variable is
    # declared with, or a tag that says otherwise, it is asked about; alone,
    # it is listed first in unproven.
    weak = """const INT: u64 = 1;
const NAME: u64 = 2;
@copy
struct T { kind: u64, value: u64 }
fn intern(n: u64) -> u64 { n + 100 }
fn text(id: u64) -> u64 { id }
fn twice(t: T) -> u64 { t.value * 2 }
fn main() -> i32 { let a = T { kind: NAME, value: intern(1) }; BODY @dbg(text(a.value)); 0 }
"""
    seeds = {"type": "T", "field": "value", "into": "name", "seeds": ["intern", "text(id)"], "default": "0"}
    # Declared with the kind that moves, and counted with.
    result, _ = run_on_files(process, "split-field", weak.replace("BODY", "let c = T { kind: INT, value: 5 }; @dbg(c.value * 3); let b = T { kind: INT, value: intern(2) }; @dbg(b.value + 1);"), seeds)
    rows = [row for rows in refused_as(result, "needs-decision")["needsDecision"].values() for row in rows]
    assert [row[2] for row in rows] == ["b.value"] and "`b` is declared with a value of the kind that the other field holds" in rows[0][3], result
    # Where the tag proves it, the proof has the last word.
    result, _ = refactored(process, "split-field", weak.replace("BODY", "@dbg(a.value + 1);"), seeds)
    assert result["behaviourMayChange"] is False, result
    result, _ = run_on_files(process, "split-field", weak.replace("BODY", "let b = T { kind: INT, value: 5 }; @dbg(twice(b)); @dbg(twice(a));"), seeds)
    rows = [row for rows in refused_as(result, "needs-decision")["needsDecision"].values() for row in rows]
    assert [row[2] for row in rows] == ["t.value"] and "kind may be" in rows[0][3], result
    result, after = refactored(process, "split-field", weak.replace("BODY", "let b = T { kind: INT, value: 5 }; @dbg(twice(b)); @dbg(b.value + 1);").replace("fn twice(t: T) -> u64 { t.value * 2 }", "fn twice(t: T) -> u64 { t.value * 2 }\nfn other() -> T { T { kind: INT, value: 7 } }"), seeds)
    assert "unproven" not in result or result["unproven"].get("byUse", 0) == len(result["unproven"]["sites"][:result["unproven"].get("byUse", 0)]), result


def dotted_name_and_cut_outline_tests():
    """A type's member comes before a module of the same name; a directory and
    a file in it name a module; an outline of any size fits in 24 KB, and a
    boolean flag takes `false` on the command line."""
    process = server()
    files = {
        "main.rue": 'const util = @import("util.rue");\nconst model = @import("model.rue");\nconst sm = @import("sub/model.rue");\nfn main() -> i32 { let m = util.model { a: 1 }; @dbg(m.two() + model.two() + sm.none()); 0 }\n',
        "util.rue": "pub struct model {\n    a: i32,\n    fn two(self) -> i32 { self.a + 1 }\n}\n",
        "model.rue": "pub fn two() -> i32 { 2 }\n",
        "sub/model.rue": "pub fn none() -> i32 { 5 }\n",
    }
    result, _ = run_on_files(process, "rename", files, {"name": "model.two", "newName": "three"}, commit=False)
    assert result["target"] == {"kind": "method", "module": "util.rue", "name": "two", "owner": "model"}, result
    result, _ = run_on_files(process, "change-signature", files, {"changes": [{"name": "model.two", "params": [{"name": "x", "type": "i32", "default": "1"}]}]}, commit=False)
    assert result["changed"][0]["name"] == "util.rue::model.two", result
    result, _ = run_on_files(process, "rename", files, {"name": "model.rue::two", "newName": "three"}, commit=False)
    assert result["target"]["module"] == "model.rue", result
    _, after = refactored(process, "rename", files, {"name": "sub.model.none", "newName": "nil"})
    assert "pub fn nil()" in after["sub/model.rue"] and "sm.nil()" in after["main.rue"], after

    many = "".join("fn function_number_%d(alpha_value: i32, beta_value: i32, gamma_value: i32) -> i32 { alpha_value }\n" % n for n in range(400))
    many += "fn main() -> i32 { 0 }\n"
    with tempfile.TemporaryDirectory() as directory:
        root = pathlib.Path(directory, "main.rue")
        root.write_text(many)
        for terse in (False, True):
            result = handle_call(process, "outline", {"root": str(root), "terse": terse})[0]
            size = len(json.dumps(result, separators=(",", ":")))
            assert size <= 24 * 1024 and result["count"] == 401, size
            if not terse:
                [rows] = result["modules"].values()
                assert result["more"] == 401 - len(rows) and result["cut"] == f"at 24 KB: offset {len(rows)} for the rest, or narrow it", result["cut"]
                # offset gives the rest, and together they are every row.
                rest = handle_call(process, "outline", {"root": str(root), "terse": False, "offset": len(rows)})[0]
                [more] = rest["modules"].values()
                handles = [row[0] for row in rows + more]
                assert "more" not in rest and len(handles) == 401 == len(set(handles)), rest
        status, result, error = cli(["outline", "--root", str(root), "--terse", "false", "--limit", "3"])
        assert status == 0 and result["columns"] == ["handle", "kind", "signature"] and result["more"] == 398, (status, result, error)
        status, result, error = cli(["outline", "--root", str(root), "--terse", "--limit", "3"])
        assert status == 0 and "columns" not in result, (status, result, error)


def large_outline_tests():
    """An outline of a large program is summed up unless more is asked for."""
    process = server()
    with tempfile.TemporaryDirectory() as directory:
        def outline(modules, functions, constants, **arguments):
            base = pathlib.Path(directory, "{}-{}-{}".format(modules, functions, constants))
            base.mkdir(exist_ok=True)
            names = ["m{}".format(number) for number in range(modules)]
            for name in names:
                (base / (name + ".rue")).write_text("pub struct S{0} {{ a: i32, b: i32 }}\n".format(name)
                                                    + "".join("pub const C_{}_{}: i32 = {};\n".format(name, n, n) for n in range(constants))
                                                    + "".join("pub fn f_{}_{}(first: i32, second: i32, third: i32) -> i32 {{ first }}\n".format(name, n) for n in range(functions)))
            (base / "main.rue").write_text("".join('const {0} = @import("{0}.rue");\n'.format(name) for name in names) + "fn main() -> i32 { 0 }\n")
            result, _ = handle_call(process, "outline", {"root": str(base / "main.rue"), **arguments})
            return json.loads(json.dumps(result).replace(os.path.realpath(base) + "/", "").replace(str(base) + "/", "")), len(json.dumps(result, separators=(",", ":")).replace(str(base) + "/", ""))

        # A small one is whole.
        result, size = outline(2, 10, 5)
        assert "columns" in result and "terse" not in result and size < 8192, size
        # Names with their lines.
        result, size = outline(3, 60, 10)
        assert result["terse"] is True and size < 8500 and "terse: false" in result["hint"] and result["count"] == 3 * 73 + 4, (size, result)
        assert result["modules"]["m1.rue"]["struct"] == "Sm1:1" and result["modules"]["m1.rue"]["const"].startswith("C_m1_0:2 C_m1_1:3 "), result
        assert result["modules"]["m1.rue"]["fn"].startswith("f_m1_0:12 f_m1_1:13 ") and result["omitted"] == {"field": 6, "mod": 3}, result
        # Constants go first, then all but how many there are.
        result, size = outline(3, 60, 300)
        assert "const" not in result["modules"]["m1.rue"] and result["omitted"]["const"] == 900 and size < 8500, (size, result)
        result, size = outline(3, 400, 0)
        assert result["modules"]["m1.rue"] == {"struct": "Sm1:1"} or result["modules"]["m1.rue"] == "2 field, 400 fn, 1 struct", result
        result, size = outline(300, 9, 0)
        assert result["modules"]["m1.rue"] == "2 field, 9 fn, 1 struct" and result["moreModules"] + len(result["modules"]) == 301 and size < 8500, (size, result)
        # Whoever says what they want gets it.
        for arguments in [{"terse": False}, {"limit": 1000}, {"references": True}, {"kind": "fn"}, {"name": "f_m1"}, {"module": "m1.rue"}]:
            result, _ = outline(3, 60, 10, **arguments)
            assert "columns" in result and "terse" not in result, (arguments, result)
        result, _ = outline(3, 60, 10, terse=True)
        assert result["modules"]["m1.rue"]["struct"] == ["Sm1"], result
    close(process)


def many_programs_tests():
    """The server keeps only the programs last asked for."""
    with tempfile.TemporaryDirectory() as directory:
        temporary = pathlib.Path(directory).resolve()
        process = server({"TMPDIR": str(temporary)})
        roots = []
        for number in range(12):
            base = temporary / f"p{number}"
            base.mkdir()
            (base / "main.rue").write_text(f"fn f() -> i32 {{ {number} }}\nfn main() -> i32 {{ f() }}\n")
            roots.append(str(base / "main.rue"))

        def reused(root):
            result, _ = handle_call(process, "show", {"root": root, "handles": ["main"]})
            assert result["declarations"][0]["calls"] == ["f"], result
            return result["time"]["reusedAnalysis"]

        assert not any(reused(root) for root in roots)
        assert len(list(temporary.glob("*rue-mcp-program*"))) == 8, list(temporary.iterdir())
        # The one asked for longest ago goes first, not the oldest.
        assert reused(roots[4]) and not reused(roots[0]) and reused(roots[4]) and not reused(roots[5]) and reused(roots[11])
        close(process)


def converted_refusal_tests():
    """What the conversions cannot do is said in terms of the call."""
    process = server()
    method, function = "convert-to-method", "convert-to-function"
    typed = """struct T { v: i32 }
fn sz(comptime X: type, borrow t: T) -> i32 { t.v }
fn main() -> i32 { let t = T { v: 1 }; @dbg(sz(i32, borrow t)); 0 }
"""
    result, after = run_on_files(process, method, typed, {"name": "sz"})
    refused_as(result, "comptime-parameter")
    assert "`comptime X: type`" in result["message"] and after == typed, result
    # A comptime value is no such thing.
    valued = typed.replace("X: type", "N: i32").replace("t.v }", "t.v + N }").replace("sz(i32,", "sz(4,")
    result, after = run_on_files(process, method, valued, {"name": "sz"})
    assert "t.sz(4)" in after and program_output(after) == program_output(valued), (result, after)
    # A field and a method of one name.
    named = "struct U { get: i32, fn get(borrow self) -> i32 { self.get } }\nfn main() -> i32 { let u = U { get: 3 }; u.get() }\n"
    result, after = run_on_files(process, function, named, {"name": "U.get"})
    assert "get(borrow u)" in after and program_output(after) == program_output(named), (result, after)
    result, _ = run_on_files(process, function, named, {"name": "U.get", "self": "U"})
    refused_as(result, "name-taken")
    # Given away before it is read.
    given = "struct U { v: i32 }\nfn sum(a: i32, u: U) -> i32 { a + u.v }\nfn main() -> i32 { let u = U { v: 3 }; sum(u.v, u) }\n"
    result, _ = run_on_files(process, method, given, {"name": "sum"})
    detail = refused_as(result, "needs-decision")
    assert "`u` would be evaluated before `u.v`, and given away" in detail["sites"][0]["reason"] and "given away" in result["message"], result
    # A copy can be read again.
    result, after = run_on_files(process, method, "@copy\n" + given, {"name": "sum"})
    assert "u.sum(u.v)" in after and program_output(after) == program_output(given), (result, after)
    hidden = "struct T { a: i32, b: i32 }\nfn main() -> i32 { let N = 1; let t = T { a: N, b: 2 }; t.a + t.b }\n"
    result, _ = run_on_files(process, "extract-struct", hidden, {"type": "T", "fields": ["a", "b"], "into": "N", "name": "n"})
    refused_as(result, "needs-decision")
    assert "`N` is the local declared on line 2" in result["message"], result
    close(process)


def module_alias_tests():
    """A name behind what may be a module is no member of a value."""
    process = server()
    used = "fn main() -> i32 { let t = \"abc\"; let n = t.len(); u.size() + @intCast(n) }\n"
    for dead, taken in [
        ("fn dead2() -> i32 { let a = u; let b = a; b.len() }\n", True),
        ("fn dead3(comptime M: type) -> i32 { M.len() }\n", True),
        ("fn dead4() -> i32 { for a in [u] { a.len(); } 0 }\n", True),
        ("fn dead5() -> i32 { let a = thing(); a.len() }\n", True),
        ("fn dead6(a: str) -> u64 { let b = a; b.len() }\n", False),
        ("struct S { s: str }\nfn dead7() -> u64 { let a = S { s: \"a\" }; let S { s } = a; s.len() }\n", False),
    ]:
        files = {"main.rue": "const u = @import(\"u.rue\");\n" + used + dead, "u.rue": "pub fn size() -> i32 { 1 }\n"}
        result, after = run_on_files(process, "rename", files, {"name": "u.rue::size", "newName": "len"})
        assert (result.get("refused") == "capture") is taken, (dead, result)
        assert taken or "u.len()" in after["main.rue"], (dead, result, after)
    close(process)


def extract_inline_round_trip_tests():
    """Extracting any one part and inlining it again leaves the program as it was."""
    process = server()
    source = """struct V { n: i32, xs: [i32; 3] }
fn step(inout v: V, by: i32) -> i32 { v.n = v.n + by; @dbg(v.n); v.n }
fn main() -> i32 {
    let mut v = V { n: 1, xs: [4, 5, 6] };
    let mut total = 0;
    let mut i: u64 = 0;
    while i < 3 {
        let x = v.xs[i] * 2;
        if x > 8 {
            total = total + x;
            @dbg(total);
        }
        i = i + 1;
    }
    let s = step(inout v, total);
    let t = s - step(inout v, 2) * 2;
    v.xs[0] = t;
    t + v.xs[0] + total
}
"""
    wanted = program_output(source)
    parts = [{"lines": lines} for lines in [[5, 5], [8, 8], [9, 12], [7, 14], [8, 13], [10, 11], [15, 15], [15, 16], [16, 17], [17, 17], [18, 18], [15, 18], [7, 18]]]
    parts += [{"snippet": text} for text in ["v.xs[i] * 2", "x > 8", "i + 1", "step(inout v, 2) * 2", "s - step(inout v, 2) * 2", "t + v.xs[0] + total", "v.xs[i]", "step(inout v, 2)"]]
    same = 0
    for part in parts:
        _, after = refactored(process, "extract-function", source, {"in": "main", "name": "part", **part})
        result, back = run_on_files(process, "inline-function", after, {"name": "part"})
        assert "refused" not in result and result["removed"] is True, (part, after, result)
        assert program_output(back) == wanted, (part, back)
        same += back == source
    assert same >= len(parts) - 2, same
    close(process)


def main():
    # Each group is a test target of its own, balanced by time, to keep every
    # one well under the 600 s limit on a busy CI machine.
    group = os.environ.get("RUE_PROTOCOL_GROUP")
    if group == "signatures":
        signature_tests()
        destructor_type_tests()
        destructor_corpus_tests()
        temporary_field_tests()
        change_return_type_tests()
        extract_struct_tests()
        convert_tests()
        return
    if group == "scripts":
        cli_tests()
        script_tests()
        commit_tests()
        extract_function_tests()
        inline_function_tests()
        extract_inline_round_trip_tests()
        return
    if group == "codemod":
        # `rue-tool run` compiles Rue programs with the (debug) compiler.
        splice_tests()
        codemod_tests()
        reordered_trap_tests()
        moved_comment_tests()
        inline_struct_tests()
        split_field_tests()
        split_by_tag_tests()
        filler_tests()
        seed_glob_tests()
        plan_tests()
        large_outline_tests()
        review_follow_up_tests()
        split_hop_tests()
        dotted_name_and_cut_outline_tests()
        many_programs_tests()
        list_element_tests()
        converted_refusal_tests()
        module_alias_tests()
        json_text_tests()
        wide_edit_tests()
        newtype_spread_tests()
        newtype_constant_tests()
        commit_reply_tests()
        unreached_code_tests()
        unreached_edit_tests()
        move_file_tests()
        dotted_name_tests()
        return
    assert group is None, f"no protocol test group {group!r}"
    protocol_and_real_producer_tests()
    program_tool_tests()
    agent_surface_tests()
    panic_response_test()
    deep_nesting_test()
    handle_tools_tests()
    edit_robustness_tests()
    patch_tests()
    field_tests()
    field_effect_tests()
    layout_tests()
    variant_tests()
    argument_order_tests()
    retained_program_tests()
    background_analysis_tests()
    file_set_tests()
    add_field_first_tests()
    visibility_tests()
    move_tests()
    scope_tests()
    outline_show_tests()
    cancellation_and_cleanup_tests()
    id_reuse_tests()
    output_limit_test()
    impact_tests()
    extract_variable_tests()
    inline_variable_tests()


if __name__ == "__main__":
    main()
