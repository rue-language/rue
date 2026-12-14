#!/usr/bin/env python3
"""Black-box MCP stdio tests against real and controllable Rue producers."""

import json
import os
import pathlib
import select
import shutil
import stat
import subprocess
import tempfile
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


def server(extra_env=None, cwd=None):
    environment = os.environ.copy()
    environment.update(extra_env or {})
    return subprocess.Popen(
        [environment["RUE_MCP_BINARY"]], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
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
    structured = result["structuredContent"]
    assert json.loads(result["content"][0]["text"]) == structured
    return structured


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
    assert compile_entry["annotations"] == {
        "readOnlyHint": False, "destructiveHint": False,
        "idempotentHint": True, "openWorldHint": False,
    }
    for entry in tools["tools"]:
        if entry["name"] in ("rename", "change-signature", "rewrite"):
            assert entry["annotations"]["destructiveHint"] is True, entry
            assert entry["annotations"]["idempotentHint"] is False, entry
        elif entry["name"] in ("definition", "references", "find"):
            assert entry["annotations"]["readOnlyHint"] is True, entry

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
        assert "refusing to replace" in no_clobber["structuredContent"]["error"]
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
    assert len(section["errors"]) < len(short["errors"])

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
        assert "stream limit" in result["structuredContent"]["error"]
        close(process)

        empty = pathlib.Path(directory) / "empty-rue"
        empty.write_text("#!/usr/bin/env python3\n", encoding="utf-8")
        empty.chmod(empty.stat().st_mode | stat.S_IXUSR)
        process = server({"RUE_BINARY": str(empty)})
        destination = pathlib.Path(directory) / "must-not-exist"
        send(process, tool_call("missing-artifact", "compile", {"root": "main.rue", "output": str(destination)}))
        result = receive_id(process, "missing-artifact")["result"]
        assert result["isError"] is True
        assert "without creating" in result["structuredContent"]["error"]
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


def handle_call(process, name, arguments):
    send(process, tool_call(name, name, arguments))
    response = receive_id(process, name, timeout=60)
    result = response["result"]
    structured = result["structuredContent"]
    # The receipt leads the text: key order is part of the contract.
    return structured, list(json.loads(result["content"][0]["text"]))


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
        assert rows["Counter::bump"][2] == "fn bump(borrow self, by: i32) -> i32"
        assert "main.rue::helper" in rows and "util.rue::helper" in rows and "helper" not in rows
        assert "caller" in rows and "main" in rows
        assert not any("//" in row[2] for row in rows.values())
        assert len(outline["modules"]) == 2
        only_util, _ = handle_call(process, "outline", {"root": root, "module": "util.rue", "references": True})
        assert list(only_util["modules"]) == [str(util)] or len(only_util["modules"]) == 1
        assert only_util["columns"][-1] == "uses" and only_util["count"] == 1
        with_uses, _ = handle_call(process, "outline", {"root": root, "references": True})
        uses = {row[0]: row[3] for modules in with_uses["modules"].values() for row in modules}
        assert uses["Counter::bump"] == 1 and uses["main.rue::helper"] == 1

        # Every handle round-trips into show.
        shown, _ = handle_call(process, "show", {"root": root, "handles": sorted(rows)})
        assert sorted(entry["handle"] for entry in shown["declarations"]) == sorted(rows)

        # ... and into rename.
        renamed, _ = handle_call(process, "rename", {"root": root, "name": "Counter::get", "newName": "read"})
        assert renamed["committed"] is False and renamed["newDiagnostics"] == [], renamed
        renamed, _ = handle_call(process, "rename", {"root": root, "name": "util.rue::helper", "newName": "two"})
        assert renamed["committed"] is False and renamed["newDiagnostics"] == [], renamed
        ambiguous, _ = handle_call(process, "references", {"root": root, "name": "helper"})
        assert ambiguous["refused"] == "ambiguous"

        # show: exact source keeps the comment; dense drops it and the layout.
        source, _ = handle_call(process, "show", {"root": root, "handles": ["Counter::get", "main"]})
        get, main_entry = source["declarations"]
        assert get["source"] == "// Reads the count.\n    fn get(borrow self) -> i32 { self.n }"
        assert get["uses"] == 1 and main_entry["calls"] == ["Counter::bump", "Counter::get", "caller"]
        dense, _ = handle_call(process, "show", {"root": root, "handles": ["Counter::get"], "form": "dense"})
        assert dense["declarations"][0]["dense"] == "fn get(borrow self)->i32{\nself.n}"
        missing, _ = handle_call(process, "show", {"root": root, "handles": ["nothing"]})
        assert missing["refused"] == "not-found"

        # edit: replace-body is a dry run that reports a body change first.
        body = {"op": "replace-body", "handle": "Counter::bump", "body": "{ self.n - by }"}
        edited, keys = handle_call(process, "edit", {"root": root, "ops": [body], "diff": True})
        assert keys[:2] == ["behaviour", "changes"], keys
        assert edited["behaviour"] == "may-change"
        assert edited["changes"] == [{"handle": "Counter::bump", "change": "body"}]
        assert edited["committed"] is False and edited["newDiagnostics"] == []
        assert "self.n - by" in edited["diff"]
        assert main.read_text(encoding="utf-8") == MAIN_RUE, "a dry run writes nothing"

        # A replacement that changes only a comment changes no behaviour.
        comment = {"op": "replace", "handle": "Counter::get", "source": "// The count.\nfn get(borrow self) -> i32 { self.n }"}
        edited, _ = handle_call(process, "edit", {"root": root, "ops": [comment]})
        assert edited["behaviour"] == "unchanged"
        assert edited["changes"] == [{"handle": "Counter::get", "change": "layout-only"}]
        signature = {"op": "replace", "handle": "Counter::get", "source": "fn get(borrow self) -> i64 { 0 }"}
        edited, _ = handle_call(process, "edit", {"root": root, "ops": [signature]})
        assert edited["changes"] == [{"handle": "Counter::get", "change": "signature"}]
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
        refused, _ = handle_call(process, "edit", {"root": root, "ops": [body, comment | {"handle": "Counter::bump", "source": "fn bump(borrow self, by: i32) -> i32 { 0 }"}]})
        assert refused["refused"] == "overlap"

        # insert after a method lands inside the struct and compiles; commit writes.
        method = "fn reset(borrow self) -> i32 {\n    0\n}"
        insert = {"op": "insert", "after": "Counter::bump", "source": method}
        edited, _ = handle_call(process, "edit", {"root": root, "ops": [insert]})
        assert edited["changes"] == [{"handle": "Counter::reset", "change": "added"}]
        assert edited["behaviour"] == "may-change" and edited["newDiagnostics"] == []
        # Nothing calls reset, so the compiler never type-checked it: loud, and no commit.
        assert edited["unchecked"] == ["Counter::reset"], edited
        assert main.read_text(encoding="utf-8") == MAIN_RUE
        refused, _ = handle_call(process, "edit", {"root": root, "ops": [insert], "commit": True})
        assert refused["refused"] == "unreached" and refused["detail"]["unchecked"] == ["Counter::reset"]
        assert refused["detail"]["behaviour"] == "may-change"
        assert main.read_text(encoding="utf-8") == MAIN_RUE
        edited, _ = handle_call(process, "edit", {"root": root, "ops": [insert], "commit": True, "allowUnreached": True})
        assert edited["committed"] is True
        text = main.read_text(encoding="utf-8")
        assert "        self.n + by\n    }\n\n    fn reset(borrow self) -> i32 {\n        0\n    }\n}" in text, text
        outline, _ = handle_call(process, "outline", {"root": root})
        assert any(row[0] == "Counter::reset" for row in outline["modules"][next(iter(outline["modules"]))]) or "Counter::reset" in json.dumps(outline)

        # insert into a module appends with one blank line.
        extra = {"op": "insert", "module": "util.rue", "source": "pub fn extra() -> i32 { 3 }"}
        edited, _ = handle_call(process, "edit", {"root": root, "ops": [extra], "commit": True, "allowUnreached": True})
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
        ("line-type", "definition", {"root": str(root), "path": str(root), "line": "4"}),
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

    def no_overlay_left():
        assert list(temporary.iterdir()) == [], list(temporary.iterdir())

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
    no_overlay_left()
    result = program_call(process, "cleanup-diagnostics", "rewrite", {
        "root": str(root), "rules": [{"pattern": "least(1, 2)", "template": "least(1)"}], "commit": True,
    })
    assert result["refused"] == "new-diagnostics", result
    no_overlay_left()

    # Cancelled while its check runs: the commit writes nothing and the
    # request gets no response.
    send(process, tool_call("cancelled-commit", "rename", dict(arguments, commit=True)))
    send(process, {"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": "cancelled-commit"}})
    send(process, request("after-cancel", "tools/list"))
    assert receive_id(process, "after-cancel", timeout=60)["result"]["tools"]
    result = program_call(process, "after-cancel-call", "references", {"root": str(root), "name": "least"})
    assert result["count"] == 1, result
    assert root.read_text(encoding="utf-8") == original
    no_overlay_left()
    close(process)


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
    assert result["refused"] == "new-diagnostics" and result["detail"]["diff"], result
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
    # The default resolves per call site: c1's local, c2's constant.
    result = program_call(process, "default-per-site", "change-signature", {
        "root": str(root), "changes": [{"name": "f", "params": ["a", {"name": "x", "type": "i32", "default": "limit"}]}],
    })
    notes = result["behaviour"]
    assert len(notes) == 1 and "evaluated there" in notes[0] and "1 resolve its names to a different declaration" in notes[0], result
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


def program_tool_tests():
    process = server()
    with tempfile.TemporaryDirectory(prefix="rue-mcp-program-") as directory:
        definition_tests(process, directory)
        rename_capture_tests(process, directory)
        unknowable_capture_tests(process, directory)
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
        grouping_context_tests(process, directory)
        block_rewrite_tests(process, directory)
        rewrite_structure_tests(process, directory)
        edit_fault_tests(process, directory)
        argument_validation_tests(process, directory)
        alias_name_tests(process, directory)
        change_signature_tests(process, directory)
        change_signature_behaviour_tests(process, directory)
        std_copy_tests(directory)
        write_lifecycle_tests(directory)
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


def edit_robustness_tests():
    process = server()
    commit = {"commit": True, "allowUnreached": True}

    # A rewrite dry run's cached check must not let an edit of the same text
    # past the unreached gate.
    with tempfile.TemporaryDirectory() as directory:
        root = pathlib.Path(directory) / "main.rue"
        original = "fn main() -> i32 { 0 }\n\nfn spare() -> i32 { 1 }\n"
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
        {"op": "insert", "after": "S::a", "source": "fn b(borrow self) -> i32 {\n    2\n}"}], **commit)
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
    assert result["refused"] == "unverified-sites", result
    result, text = edit_case(process, {"main.rue": "fn helper() -> i32 { 1 }\n\nfn old() -> i32 { helper() + 1 }\n\nfn main() -> i32 { 0 }\n"},
                             [{"op": "delete", "handle": "helper"}])
    assert result["refused"] == "unverified-sites", result
    result, _ = edit_case(process, {"main.rue": "fn helper() -> i32 { 1 }\n\nfn old() -> i32 { helper() + 1 }\n\nfn main() -> i32 { 0 }\n"},
                          [{"op": "delete", "handle": "helper"}], unverified="skip")
    assert "refused" not in result, result

    # An edited function no root reaches is reported, and refuses commit.
    spare = "fn main() -> i32 {\n    0\n}\n\nfn spare() -> i32 { 1 }\n"
    result, text = edit_case(process, {"main.rue": spare}, [
        {"op": "replace-body", "handle": "spare", "body": "{ undefined_fn(true) }"}], commit=True)
    assert result["refused"] == "unreached" and result["detail"]["unchecked"] == ["spare"], result
    assert text == spare

    # Methods inside a replaced or inserted type are checked like any function.
    typed = "struct S {\n    n: i32,\n\n    fn a(borrow self) -> i32 { self.n }\n}\n\nfn main() -> i32 {\n    let s = S { n: 0 };\n    s.n\n}\n"
    result, text = edit_case(process, {"main.rue": typed}, [
        {"op": "replace", "handle": "S", "source": "struct S {\n    n: i32,\n\n    fn a(borrow self) -> i32 { nothing(true) }\n}"}], commit=True)
    assert result["refused"] == "unreached" and result["detail"]["unchecked"] == ["S::a"], result
    assert {(row["handle"], row["change"]) for row in result["detail"]["changes"]} == {("S::a", "body")}
    assert text == typed
    result, text = edit_case(process, {"main.rue": "fn main() -> i32 {\n    0\n}\n"}, [
        {"op": "insert", "after": "main", "source": "struct T {\n    n: i32,\n\n    fn bad(borrow self) -> i32 { nothing(true) }\n}"}], commit=True)
    assert result["refused"] == "unreached" and result["detail"]["unchecked"] == ["T::bad"], result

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
        {"op": "delete", "handle": "S::a"}, {"op": "delete", "handle": "S::b"}], **commit)
    assert result["committed"] is True and text.startswith("struct S {\n    n: i32,\n}\n"), repr(text)

    # Inserting after a final declaration without a trailing newline adds one.
    result, text = edit_case(process, {"main.rue": "fn main() -> i32 { 0 } // tail"}, [
        {"op": "insert", "after": "main", "source": "fn z() -> i32 { 1 }"}], **commit)
    assert text == "fn main() -> i32 { 0 } // tail\n\nfn z() -> i32 { 1 }\n", repr(text)

    # The base contract: allowUnchecked, `checked`, `reusedCheck`, strict schemas.
    spare = "fn main() -> i32 {\n    0\n}\n\nfn spare() -> i32 { 1 }\n"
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
            send(process, tool_call("strict", tool, arguments))
            assert_rpc_error(receive_id(process, "strict"), -32602)
        # A module filter must name a file of the program, whole components only.
        for module in ["a.rue", "ain.rue"]:
            result, _ = handle_call(process, "outline", {"root": str(root), "module": module})
            assert result["refused"] == "no-such-path", result
        result, _ = handle_call(process, "outline", {"root": str(root), "module": ""})
        assert result["refused"] == "bad-arguments", result

    # Baseline errors plus an unreached insert: each flag lifts only its own refusal.
    with tempfile.TemporaryDirectory() as directory:
        root = pathlib.Path(directory) / "main.rue"
        root.write_text(broken, encoding="utf-8")
        ops = [{"op": "insert", "after": "main", "source": "fn extra() -> i32 { 1 }"}]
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
        handles = [row[0] for modules in outline["modules"].values() for row in modules]
        shown, _ = handle_call(process, "show", {"root": root, "handles": handles, "includeStd": True})
        assert [entry["handle"] for entry in shown["declarations"]] == handles, shown
        shown, _ = handle_call(process, "show", {"root": root, "handles": ["f"]})
        assert shown["declarations"][0]["at"].endswith("main.rue:3"), shown
        refused, _ = handle_call(process, "edit", {"root": root, "ops": [{"op": "replace-body", "handle": "lib.rue::g", "body": "{ 4 }"}]})
        assert refused["refused"] == "outside-project" and "standard" not in refused["message"], refused
        assert (base / "shared" / "lib.rue").read_text(encoding="utf-8").count("{ 3 }") == 1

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
        for wrong, right in (("P::x", "P.x"), ("P.get", "P::get")):
            shown, _ = handle_call(process, "show", {"root": str(root), "handles": [wrong]})
            assert shown["refused"] == "not-found", shown
            assert shown["detail"]["didYouMean"] == right, shown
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
    assert annotations["destructiveHint"] is True and annotations["idempotentHint"] is False
    close(process)


def main():
    protocol_and_real_producer_tests()
    program_tool_tests()
    panic_response_test()
    handle_tools_tests()
    edit_robustness_tests()
    cancellation_and_cleanup_tests()
    output_limit_test()


if __name__ == "__main__":
    main()
