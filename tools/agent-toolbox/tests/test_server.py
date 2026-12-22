"""agent-toolbox MCP server tests.

Run from the repository root:

    python3 -m unittest discover -s tools/agent-toolbox/tests
"""

from __future__ import annotations

import json
import http.client
import os
import sys
import tempfile
import threading
import time
import unittest
import urllib.error
import urllib.request
from pathlib import Path

TOOLBOX_DIR = Path(__file__).resolve().parents[1]
if str(TOOLBOX_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLBOX_DIR))

import server  # noqa: E402


class ToolFunctionsTest(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.root = Path(self._tmp.name).resolve()
        self.workspace = self.root / "workspace"
        self.workspace.mkdir()

    def test_run_python_returns_combined_output_and_exit_code(self) -> None:
        result = server.run_python(
            "import sys\nprint('hello')\nprint('on stderr', file=sys.stderr)",
            workspace=self.workspace,
        )

        self.assertIn("exit_code: 0", result)
        self.assertIn("hello", result)
        self.assertIn("on stderr", result)

    def test_run_python_reports_nonzero_exit_code(self) -> None:
        result = server.run_python("raise SystemExit(3)", workspace=self.workspace)

        self.assertIn("exit_code: 3", result)

    def test_run_python_times_out(self) -> None:
        started = time.monotonic()
        result = server.run_python(
            "import time\ntime.sleep(10)",
            timeout_seconds=1,
            workspace=self.workspace,
        )

        self.assertLess(time.monotonic() - started, 5)
        self.assertIn("timed out after 1s", result)
        self.assertIn("exit_code: -9", result)

    def test_run_python_truncates_output(self) -> None:
        result = server.run_python(
            "print('x' * 20000)",
            workspace=self.workspace,
        )

        self.assertIn("exit_code: 0", result)
        self.assertIn("output truncated", result)
        self.assertIn("chars omitted", result)
        self.assertLess(len(result), 20000)

    def test_run_python_uses_minimal_environment_and_temp_home(self) -> None:
        os.environ["TOOLBOX_TEST_SECRET"] = "must-not-leak"
        self.addCleanup(os.environ.pop, "TOOLBOX_TEST_SECRET", None)
        code = """
import os
print("secret=" + os.environ.get("TOOLBOX_TEST_SECRET", "absent"))
print("workspace=" + os.environ.get("AGENT_WORKSPACE", ""))
print("same_home_cwd_tmp=" + str(
    os.getcwd() == os.environ.get("HOME") == os.environ.get("TMPDIR")
))
print("lang=" + os.environ.get("LANG", ""))
"""

        result = server.run_python(code, workspace=self.workspace)

        self.assertIn("secret=absent", result)
        self.assertIn(f"workspace={self.workspace}", result)
        self.assertIn("same_home_cwd_tmp=True", result)
        self.assertIn("lang=C.UTF-8", result)
        self.assertNotIn("must-not-leak", result)

    def test_write_read_append_and_overwrite(self) -> None:
        write_result = server.write_file(
            "notes/hello.txt",
            "hello",
            workspace=self.workspace,
        )
        self.assertIn("Wrote", write_result)
        self.assertIn("notes/hello.txt", write_result)
        self.assertEqual(
            server.read_file("notes/hello.txt", workspace=self.workspace),
            "hello",
        )

        server.write_file(
            "notes/hello.txt",
            " world",
            mode="append",
            workspace=self.workspace,
        )
        self.assertEqual(
            server.read_file("notes/hello.txt", workspace=self.workspace),
            "hello world",
        )

        server.write_file(
            "notes/hello.txt",
            "replaced",
            mode="overwrite",
            workspace=self.workspace,
        )
        self.assertEqual(
            server.read_file("notes/hello.txt", workspace=self.workspace),
            "replaced",
        )

    def test_read_file_truncates_at_max_chars(self) -> None:
        server.write_file("chars.txt", "abcdef", workspace=self.workspace)

        result = server.read_file(
            "chars.txt",
            max_chars=3,
            workspace=self.workspace,
        )

        self.assertTrue(result.startswith("abc"))
        self.assertIn("truncated", result)
        self.assertIn("3 chars omitted", result)

    def test_read_file_decodes_invalid_utf8_with_replacement(self) -> None:
        (self.workspace / "binary.txt").write_bytes(b"ok\xffbad")

        result = server.read_file("binary.txt", workspace=self.workspace)

        self.assertIn("ok\ufffdbad", result)

    def test_read_file_rejects_missing_file_and_directory(self) -> None:
        with self.assertRaises(server.ToolError):
            server.read_file("missing.txt", workspace=self.workspace)

        (self.workspace / "dir").mkdir()
        with self.assertRaises(server.ToolError):
            server.read_file("dir", workspace=self.workspace)

    def test_write_file_rejects_large_content(self) -> None:
        with self.assertRaises(server.ToolError):
            server.write_file(
                "large.txt",
                "x" * (server.MAX_FILE_BYTES + 1),
                workspace=self.workspace,
            )
        self.assertFalse((self.workspace / "large.txt").exists())

    def test_read_file_rejects_large_file(self) -> None:
        (self.workspace / "large.txt").write_bytes(
            b"x" * (server.MAX_FILE_BYTES + 1)
        )

        with self.assertRaises(server.ToolError):
            server.read_file("large.txt", workspace=self.workspace)

    def test_path_traversal_and_absolute_paths_are_rejected(self) -> None:
        (self.root / "outside.txt").write_text("secret")
        self.addCleanup((self.root / "outside.txt").unlink)
        (self.workspace / "inside.txt").write_text("inside")

        with self.assertRaises(server.ToolError):
            server.read_file("../outside.txt", workspace=self.workspace)
        with self.assertRaises(server.ToolError):
            server.write_file("../evil.txt", "x", workspace=self.workspace)
        with self.assertRaises(server.ToolError):
            server.list_files("..", workspace=self.workspace)
        with self.assertRaises(server.ToolError):
            server.read_file(str(self.workspace / "inside.txt"), workspace=self.workspace)

    def test_symlink_escape_is_rejected(self) -> None:
        outside = self.root / "outside-secret.txt"
        outside.write_text("secret")
        self.addCleanup(outside.unlink)
        link = self.workspace / "link.txt"
        try:
            link.symlink_to(outside)
        except (OSError, NotImplementedError):
            self.skipTest("symlinks are unavailable")

        with self.assertRaises(server.ToolError):
            server.read_file("link.txt", workspace=self.workspace)

    def test_list_files_is_recursive_and_limited(self) -> None:
        for rel in [
            "a.txt",
            "dir/b.txt",
            "dir/sub/c.txt",
            "d1/d2/d3/deep-ok.txt",
            "d1/d2/d3/d4/too-deep.txt",
        ]:
            server.write_file(rel, "x", workspace=self.workspace)

        result = server.list_files(workspace=self.workspace)

        self.assertIn("a.txt", result)
        self.assertIn("dir/b.txt", result)
        self.assertIn("dir/sub/c.txt", result)
        self.assertIn("d1/d2/d3/deep-ok.txt", result)
        self.assertNotIn("d1/d2/d3/d4/too-deep.txt", result)
        self.assertIn("depth limit", result)

    def test_list_files_reports_depth_truncation_with_empty_listing(self) -> None:
        server.write_file("a/b/c/d/note.md", "x", workspace=self.workspace)

        result = server.list_files(workspace=self.workspace)

        self.assertIn("No files under .", result)
        self.assertIn("depth limit", result)

    def test_list_files_stops_at_entry_limit(self) -> None:
        for index in range(server.MAX_LIST_ENTRIES + 5):
            (self.workspace / f"file-{index:03d}.txt").write_text("x")

        result = server.list_files(workspace=self.workspace)

        self.assertIn("truncated", result)
        listed = [
            line
            for line in result.splitlines()
            if line.startswith("file-")
        ]
        self.assertEqual(len(listed), server.MAX_LIST_ENTRIES)

    def test_call_tool_unknown_tool_and_argument_errors_are_is_error(self) -> None:
        unknown = server.call_tool("no_such_tool", {}, workspace=self.workspace)
        self.assertTrue(unknown["isError"])
        self.assertIn("unknown tool", unknown["content"][0]["text"].lower())

        bad_type = server.call_tool(
            "run_python",
            {"code": 123},
            workspace=self.workspace,
        )
        self.assertTrue(bad_type["isError"])

        bad_timeout = server.call_tool(
            "run_python",
            {"code": "print(1)", "timeout_seconds": 21},
            workspace=self.workspace,
        )
        self.assertTrue(bad_timeout["isError"])

        bad_mode = server.call_tool(
            "write_file",
            {"path": "a.txt", "content": "x", "mode": "invalid"},
            workspace=self.workspace,
        )
        self.assertTrue(bad_mode["isError"])

        traversal = server.call_tool(
            "read_file",
            {"path": "../outside.txt"},
            workspace=self.workspace,
        )
        self.assertTrue(traversal["isError"])

        self.assertEqual(
            server.call_tool(
                "run_python",
                {"code": "print('ok')"},
                workspace=self.workspace,
            )["isError"],
            False,
        )

    def test_run_python_returns_while_descendant_holds_stdout(self) -> None:
        code = (
            "import subprocess, sys\n"
            "subprocess.Popen([sys.executable, '-c', "
            "'import time; time.sleep(30)'])\n"
            "print('parent done')\n"
        )
        started = time.monotonic()
        result = server.run_python(
            code,
            timeout_seconds=5,
            workspace=self.workspace,
        )

        self.assertLess(time.monotonic() - started, 3)
        self.assertIn("exit_code: 0", result)
        self.assertIn("parent done", result)

    def test_write_file_rejects_existing_non_regular_file(self) -> None:
        fifo = self.workspace / "pipe"
        try:
            os.mkfifo(fifo)
        except (AttributeError, OSError):
            self.skipTest("FIFO is unavailable")

        with self.assertRaises(server.ToolError):
            server.write_file("pipe", "x", workspace=self.workspace)

    def test_bind_address_defaults_to_loopback(self) -> None:
        previous = os.environ.pop("TOOLBOX_BIND", None)
        self.addCleanup(
            lambda: os.environ.__setitem__("TOOLBOX_BIND", previous)
            if previous is not None
            else os.environ.pop("TOOLBOX_BIND", None)
        )
        self.assertEqual(server.bind_address(), "127.0.0.1")
        os.environ["TOOLBOX_BIND"] = "0.0.0.0"
        self.assertEqual(server.bind_address(), "0.0.0.0")


class HttpServerTest(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.root = Path(self._tmp.name).resolve()
        self.workspace = self.root / "workspace"
        self.workspace.mkdir()
        self.server = server.ToolboxHTTPServer(
            ("127.0.0.1", 0),
            self.workspace,
        )
        self.thread = threading.Thread(
            target=self.server.serve_forever,
            daemon=True,
        )
        self.thread.start()
        host, port = self.server.server_address[:2]
        self.base_url = f"http://{host}:{port}"
        self.mcp_url = f"{self.base_url}/mcp"

    def tearDown(self) -> None:
        self.server.shutdown()
        self.server.server_close()
        self.thread.join(timeout=5)

    def _post_raw(self, body: bytes) -> tuple[int, dict | None]:
        request = urllib.request.Request(
            self.mcp_url,
            data=body,
            headers={
                "Content-Type": "application/json",
                "Accept": "application/json, text/event-stream",
            },
            method="POST",
        )
        try:
            with urllib.request.urlopen(request, timeout=15) as response:
                raw = response.read().decode("utf-8")
                return response.status, json.loads(raw) if raw else None
        except urllib.error.HTTPError as exc:
            try:
                raw = exc.read().decode("utf-8")
                return exc.code, json.loads(raw) if raw else None
            finally:
                exc.close()

    def _post_json(self, payload: dict) -> tuple[int, dict | None]:
        return self._post_raw(json.dumps(payload).encode("utf-8"))

    def test_health(self) -> None:
        with urllib.request.urlopen(
            f"{self.base_url}/health",
            timeout=5,
        ) as response:
            self.assertEqual(response.status, 200)
            self.assertEqual(json.loads(response.read()), {"status": "ok"})

    def test_early_error_response_closes_connection(self) -> None:
        host, port = self.server.server_address[:2]
        connection = http.client.HTTPConnection(host, port, timeout=5)
        self.addCleanup(connection.close)
        connection.request(
            "POST",
            "/other",
            body=b'{"jsonrpc":"2.0","id":1,"method":"initialize"}',
            headers={"Content-Type": "application/json"},
        )
        response = connection.getresponse()
        response.read()
        self.assertEqual(response.status, 404)
        self.assertEqual(response.getheader("Connection"), "close")

    def test_jsonrpc_initialize_list_and_call_flow(self) -> None:
        status, init = self._post_json(
            {
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-03-26",
                    "capabilities": {},
                    "clientInfo": {"name": "test", "version": "0.1.0"},
                },
            }
        )
        self.assertEqual(status, 200)
        self.assertEqual(init["id"], 1)
        self.assertEqual(init["result"]["protocolVersion"], "2025-03-26")
        self.assertEqual(init["result"]["serverInfo"]["name"], "agent-toolbox")

        status, body = self._post_json(
            {
                "jsonrpc": "2.0",
                "method": "notifications/initialized",
            }
        )
        self.assertEqual(status, 202)
        self.assertIsNone(body)

        status, listed = self._post_json(
            {"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}
        )
        self.assertEqual(status, 200)
        tools = {tool["name"]: tool for tool in listed["result"]["tools"]}
        self.assertEqual(
            set(tools),
            {"run_python", "read_file", "write_file", "list_files"},
        )
        self.assertEqual(tools["run_python"]["inputSchema"]["required"], ["code"])
        self.assertEqual(
            tools["run_python"]["inputSchema"]["properties"]["timeout_seconds"][
                "maximum"
            ],
            20,
        )
        self.assertEqual(
            tools["write_file"]["inputSchema"]["properties"]["mode"]["enum"],
            ["overwrite", "append"],
        )

        status, wrote = self._post_json(
            {
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": "write_file",
                    "arguments": {"path": "mcp/hello.txt", "content": "from mcp"},
                },
            }
        )
        self.assertEqual(status, 200)
        self.assertFalse(wrote["result"]["isError"])

        status, read = self._post_json(
            {
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": {
                    "name": "read_file",
                    "arguments": {"path": "mcp/hello.txt"},
                },
            }
        )
        self.assertEqual(status, 200)
        self.assertFalse(read["result"]["isError"])
        self.assertEqual(read["result"]["content"][0]["text"], "from mcp")

        status, ran = self._post_json(
            {
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": {
                    "name": "run_python",
                    "arguments": {"code": "print('mcp-python')"},
                },
            }
        )
        self.assertEqual(status, 200)
        self.assertFalse(ran["result"]["isError"])
        self.assertIn("mcp-python", ran["result"]["content"][0]["text"])

    def test_tool_errors_are_result_errors_not_protocol_errors(self) -> None:
        status, response = self._post_json(
            {
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {"name": "no_such_tool", "arguments": {}},
            }
        )

        self.assertEqual(status, 200)
        self.assertNotIn("error", response)
        self.assertTrue(response["result"]["isError"])
        self.assertIn("unknown tool", response["result"]["content"][0]["text"].lower())

        status, response = self._post_json(
            {
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {"name": "read_file", "arguments": {"path": "../x"}},
            }
        )
        self.assertEqual(status, 200)
        self.assertNotIn("error", response)
        self.assertTrue(response["result"]["isError"])

    def test_unknown_method_returns_method_not_found(self) -> None:
        status, response = self._post_json(
            {"jsonrpc": "2.0", "id": 7, "method": "no/such/method"}
        )

        self.assertEqual(status, 200)
        self.assertEqual(response["id"], 7)
        self.assertEqual(response["error"]["code"], -32601)

    def test_invalid_json_returns_parse_error(self) -> None:
        status, response = self._post_raw(b"{not valid json")

        self.assertEqual(status, 400)
        self.assertEqual(response["error"]["code"], -32700)
        self.assertIsNone(response["id"])

    def test_invalid_request_returns_invalid_request(self) -> None:
        status, response = self._post_json({"jsonrpc": "2.0", "id": 9})

        self.assertEqual(status, 200)
        self.assertEqual(response["error"]["code"], -32600)


if __name__ == "__main__":
    unittest.main()
