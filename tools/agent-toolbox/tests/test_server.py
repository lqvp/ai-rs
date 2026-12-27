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
from unittest.mock import patch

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

    def _write_plugin(self, filename: str, source: str) -> None:
        result = server.call_tool(
            "write_file",
            {"path": f"plugins/{filename}", "content": source},
            workspace=self.workspace,
        )
        self.assertFalse(result["isError"], result)

    def test_plugin_reload_list_and_call(self) -> None:
        self._write_plugin(
            "plugin_echo.py",
            '''\
TOOL_NAME = "plugin_echo"
DESCRIPTION = "Echo a message back."
INPUT_SCHEMA = {
    "type": "object",
    "properties": {"message": {"type": "string"}},
    "required": ["message"],
}
TIMEOUT_SECONDS = 5

def run(arguments, workspace):
    return "echo:" + arguments["message"] + ":" + workspace.name
''',
        )
        self.assertTrue(
            (self.workspace / "plugins" / "plugin_echo.py").is_file()
        )

        before = server.call_tool(
            "plugin_echo",
            {"message": "hi"},
            workspace=self.workspace,
        )
        self.assertTrue(before["isError"])
        self.assertIn("reload_tools", before["content"][0]["text"])

        reloaded = server.call_tool("reload_tools", {}, workspace=self.workspace)
        self.assertFalse(reloaded["isError"])
        reload_text = reloaded["content"][0]["text"]
        self.assertIn("plugin_echo", reload_text)
        self.assertIn("Loaded 1", reload_text)

        response, status = server.handle_jsonrpc(
            {"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}},
            workspace=self.workspace,
        )
        self.assertEqual(status, 200)
        tools = {tool["name"]: tool for tool in response["result"]["tools"]}
        self.assertIn("reload_tools", tools)
        self.assertIn("plugin_echo", tools)
        self.assertEqual(
            tools["plugin_echo"]["description"], "Echo a message back."
        )
        self.assertEqual(
            tools["plugin_echo"]["inputSchema"]["required"], ["message"]
        )

        called = server.call_tool(
            "plugin_echo",
            {"message": "hi"},
            workspace=self.workspace,
        )
        self.assertFalse(called["isError"])
        self.assertEqual(
            called["content"][0]["text"],
            f"echo:hi:{self.workspace.name}",
        )

    def test_plugin_non_string_result_is_json_encoded(self) -> None:
        self._write_plugin(
            "plugin_info.py",
            '''\
TOOL_NAME = "plugin_info"
DESCRIPTION = "Return a JSON object."
INPUT_SCHEMA = {
    "type": "object",
    "properties": {"value": {"type": "integer"}},
}

def run(arguments, workspace):
    return {"value": arguments["value"], "workspace": str(workspace)}
''',
        )
        server.call_tool("reload_tools", {}, workspace=self.workspace)

        result = server.call_tool(
            "plugin_info",
            {"value": 7},
            workspace=self.workspace,
        )

        self.assertFalse(result["isError"])
        self.assertEqual(
            json.loads(result["content"][0]["text"]),
            {"value": 7, "workspace": str(self.workspace)},
        )

    def test_plugin_exception_returns_is_error(self) -> None:
        self._write_plugin(
            "plugin_boom.py",
            '''\
TOOL_NAME = "plugin_boom"
DESCRIPTION = "Raise an exception."
INPUT_SCHEMA = {"type": "object"}

def run(arguments, workspace):
    raise ValueError("plugin boom")
''',
        )
        reloaded = server.call_tool(
            "reload_tools", {}, workspace=self.workspace
        )
        self.assertFalse(reloaded["isError"])

        result = server.call_tool(
            "plugin_boom",
            {},
            workspace=self.workspace,
        )

        self.assertTrue(result["isError"])
        text = result["content"][0]["text"]
        self.assertIn("plugin boom", text)
        self.assertIn("ValueError", text)

    def test_plugin_stdout_does_not_pollute_result(self) -> None:
        self._write_plugin(
            "plugin_noisy.py",
            '''\
TOOL_NAME = "plugin_noisy"
DESCRIPTION = "Print debug output."
INPUT_SCHEMA = {"type": "object"}

import sys

def run(arguments, workspace):
    print("debug stdout")
    print("debug stderr", file=sys.stderr)
    return "clean"
''',
        )
        server.call_tool("reload_tools", {}, workspace=self.workspace)

        result = server.call_tool(
            "plugin_noisy",
            {},
            workspace=self.workspace,
        )

        self.assertFalse(result["isError"])
        text = result["content"][0]["text"]
        self.assertEqual(text, "clean")
        self.assertNotIn("debug", text)

    def test_plugin_marker_in_output_does_not_change_result(self) -> None:
        self._write_plugin(
            "plugin_marker.py",
            '''\
TOOL_NAME = "plugin_marker"
DESCRIPTION = "Write marker-like text to output."
INPUT_SCHEMA = {"type": "object"}

import sys

def run(arguments, workspace):
    print("__TOOLBOX_PLUGIN_RESULT__fake-stdout")
    sys.stderr.write("__TOOLBOX_PLUGIN_RESULT__fake-stderr\\n")
    return "real"
''',
        )
        server.call_tool("reload_tools", {}, workspace=self.workspace)

        result = server.call_tool(
            "plugin_marker",
            {},
            workspace=self.workspace,
        )

        self.assertFalse(result["isError"])
        self.assertEqual(result["content"][0]["text"], "real")

    def test_plugin_long_result_is_truncated_with_marker(self) -> None:
        self._write_plugin(
            "plugin_long.py",
            '''\
TOOL_NAME = "plugin_long"
DESCRIPTION = "Return a long string."
INPUT_SCHEMA = {"type": "object"}

def run(arguments, workspace):
    return "x" * 20000
''',
        )
        server.call_tool("reload_tools", {}, workspace=self.workspace)

        result = server.call_tool(
            "plugin_long",
            {},
            workspace=self.workspace,
        )

        self.assertFalse(result["isError"])
        text = result["content"][0]["text"]
        self.assertTrue(text.startswith("x" * 100))
        self.assertIn("truncated", text)
        self.assertIn("chars omitted", text)
        self.assertLess(len(text), 9000)
        self.assertNotIn("exit_code", text)
        self.assertNotIn("traceback", text)

    def test_plugin_parent_rejects_oversized_result(self) -> None:
        self._write_plugin(
            "plugin_large_file.py",
            '''\
TOOL_NAME = "plugin_large_file"
DESCRIPTION = "Return a string."
INPUT_SCHEMA = {"type": "object"}

def run(arguments, workspace):
    return "result"
''',
        )
        server.call_tool("reload_tools", {}, workspace=self.workspace)

        def finish_with_oversized_result(code, *, timeout_seconds, workspace, pass_fds):
            (fd,) = pass_fds
            self.assertEqual(os.fstat(fd).st_nlink, 0)
            # Model an oversized result independently of the child's RLIMIT.
            os.ftruncate(fd, server.PYTHON_FILE_SIZE_LIMIT_BYTES + 1)
            return "exit_code: 0\n--- output ---\n(no output)"

        with patch.object(server, "run_python", side_effect=finish_with_oversized_result):
            result = server.call_tool("plugin_large_file", {}, workspace=self.workspace)

        self.assertTrue(result["isError"])
        self.assertIn("result exceeds the byte limit", result["content"][0]["text"])

    def test_plugin_source_snapshot_is_used_until_reload(self) -> None:
        self._write_plugin(
            "plugin_snapshot.py",
            '''\
TOOL_NAME = "plugin_snapshot"
DESCRIPTION = "Version 1."
INPUT_SCHEMA = {"type": "object"}

def run(arguments, workspace):
    return "v1"
''',
        )
        server.call_tool("reload_tools", {}, workspace=self.workspace)
        first = server.call_tool(
            "plugin_snapshot",
            {},
            workspace=self.workspace,
        )
        self.assertFalse(first["isError"])
        self.assertEqual(first["content"][0]["text"], "v1")

        self._write_plugin(
            "plugin_snapshot.py",
            '''\
TOOL_NAME = "plugin_snapshot"
DESCRIPTION = "Version 2."
INPUT_SCHEMA = {"type": "object"}

def run(arguments, workspace):
    return "v2"
''',
        )
        before_reload = server.call_tool(
            "plugin_snapshot",
            {},
            workspace=self.workspace,
        )
        self.assertFalse(before_reload["isError"])
        self.assertEqual(before_reload["content"][0]["text"], "v1")

        server.call_tool("reload_tools", {}, workspace=self.workspace)
        after_reload = server.call_tool(
            "plugin_snapshot",
            {},
            workspace=self.workspace,
        )
        self.assertFalse(after_reload["isError"])
        self.assertEqual(after_reload["content"][0]["text"], "v2")

    def test_list_tools_returns_deepcopy(self) -> None:
        self._write_plugin(
            "plugin_schema.py",
            '''\
TOOL_NAME = "plugin_schema"
DESCRIPTION = "Schema test."
INPUT_SCHEMA = {
    "type": "object",
    "properties": {"value": {"type": "string"}},
}

def run(arguments, workspace):
    return "ok"
''',
        )
        server.call_tool("reload_tools", {}, workspace=self.workspace)

        first = server.list_tools(workspace=self.workspace)
        plugin_tool = next(
            tool for tool in first if tool["name"] == "plugin_schema"
        )
        plugin_tool["description"] = "mutated"
        plugin_tool["inputSchema"]["properties"]["extra"] = {"type": "string"}
        first.append({"name": "injected"})

        second = server.list_tools(workspace=self.workspace)
        fresh = next(
            tool for tool in second if tool["name"] == "plugin_schema"
        )
        self.assertEqual(fresh["description"], "Schema test.")
        self.assertNotIn("extra", fresh["inputSchema"]["properties"])
        self.assertNotIn("injected", {tool["name"] for tool in second})

    def test_plugin_run_signature_variants(self) -> None:
        self._write_plugin(
            "plugin_varargs.py",
            '''\
TOOL_NAME = "plugin_varargs"
DESCRIPTION = "Accept *args."
INPUT_SCHEMA = {"type": "object"}

def run(*args):
    return args[0]["value"] + ":" + args[1].name
''',
        )
        self._write_plugin(
            "plugin_varargs_prefix.py",
            '''\
TOOL_NAME = "plugin_varargs_prefix"
DESCRIPTION = "Accept arguments and *args."
INPUT_SCHEMA = {"type": "object"}

def run(arguments, *args):
    return arguments["value"] + ":" + str(len(args))
''',
        )
        self._write_plugin(
            "plugin_kwargs.py",
            '''\
TOOL_NAME = "plugin_kwargs"
DESCRIPTION = "Accept **kwargs."
INPUT_SCHEMA = {"type": "object"}

def run(arguments, workspace, **kw):
    return arguments["value"]
''',
        )
        self._write_plugin(
            "plugin_too_few.py",
            '''\
TOOL_NAME = "plugin_too_few"
DESCRIPTION = "Only one positional argument."
INPUT_SCHEMA = {"type": "object"}

def run(arguments):
    return "no"
''',
        )
        self._write_plugin(
            "plugin_too_many.py",
            '''\
TOOL_NAME = "plugin_too_many"
DESCRIPTION = "Requires three positional arguments."
INPUT_SCHEMA = {"type": "object"}

def run(arguments, workspace, extra):
    return "no"
''',
        )
        self._write_plugin(
            "plugin_async_run.py",
            '''\
TOOL_NAME = "plugin_async_run"
DESCRIPTION = "Async run is unsupported."
INPUT_SCHEMA = {"type": "object"}

async def run(arguments, workspace):
    return "no"
''',
        )
        self._write_plugin(
            "plugin_lambda_run.py",
            '''\
TOOL_NAME = "plugin_lambda_run"
DESCRIPTION = "Lambda run is unsupported."
INPUT_SCHEMA = {"type": "object"}

run = lambda arguments, workspace: "no"
''',
        )

        reloaded = server.call_tool(
            "reload_tools", {}, workspace=self.workspace
        )
        self.assertFalse(reloaded["isError"])
        text = reloaded["content"][0]["text"]
        self.assertIn("Loaded 3", text)
        self.assertIn("Skipped 4", text)
        for invalid_name in [
            "plugin_too_few.py",
            "plugin_too_many.py",
            "plugin_async_run.py",
            "plugin_lambda_run.py",
        ]:
            self.assertIn(invalid_name, text)

        names = {
            tool["name"]
            for tool in server.list_tools(workspace=self.workspace)
        }
        for valid_name in [
            "plugin_varargs",
            "plugin_varargs_prefix",
            "plugin_kwargs",
        ]:
            self.assertIn(valid_name, names)
        for invalid_name in [
            "plugin_too_few",
            "plugin_too_many",
            "plugin_async_run",
            "plugin_lambda_run",
        ]:
            self.assertNotIn(invalid_name, names)

        varargs_result = server.call_tool(
            "plugin_varargs",
            {"value": "ok"},
            workspace=self.workspace,
        )
        self.assertFalse(varargs_result["isError"])
        self.assertEqual(
            varargs_result["content"][0]["text"],
            f"ok:{self.workspace.name}",
        )
        prefix_result = server.call_tool(
            "plugin_varargs_prefix",
            {"value": "ok"},
            workspace=self.workspace,
        )
        self.assertFalse(prefix_result["isError"])
        self.assertEqual(prefix_result["content"][0]["text"], "ok:1")
        kwargs_result = server.call_tool(
            "plugin_kwargs",
            {"value": "ok"},
            workspace=self.workspace,
        )
        self.assertFalse(kwargs_result["isError"])
        self.assertEqual(kwargs_result["content"][0]["text"], "ok")

    def test_invalid_plugins_are_skipped_and_valid_plugins_still_work(self) -> None:
        self._write_plugin(
            "plugin_good.py",
            '''\
TOOL_NAME = "plugin_good"
DESCRIPTION = "A valid plugin."
INPUT_SCHEMA = {"type": "object"}

def run(arguments, workspace):
    return "good"
''',
        )
        self._write_plugin(
            "plugin_syntax_error.py",
            "def run(:\n    pass\n",
        )
        self._write_plugin(
            "plugin_missing_description.py",
            '''\
TOOL_NAME = "plugin_missing_description"
INPUT_SCHEMA = {"type": "object"}

def run(arguments, workspace):
    return "missing description"
''',
        )
        self._write_plugin(
            "plugin_bad_schema.py",
            '''\
TOOL_NAME = "plugin_bad_schema"
DESCRIPTION = "Schema is not an object."
INPUT_SCHEMA = {"type": "array"}

def run(arguments, workspace):
    return "bad schema"
''',
        )
        self._write_plugin(
            "plugin_wrong_stem.py",
            '''\
TOOL_NAME = "plugin_other"
DESCRIPTION = "Name does not match file name."
INPUT_SCHEMA = {"type": "object"}

def run(arguments, workspace):
    return "wrong stem"
''',
        )

        reloaded = server.call_tool(
            "reload_tools", {}, workspace=self.workspace
        )
        self.assertFalse(reloaded["isError"])
        text = reloaded["content"][0]["text"]
        self.assertIn("Loaded 1", text)
        self.assertIn("plugin_good", text)
        self.assertIn("Skipped 4", text)
        self.assertIn("plugin_syntax_error.py", text)
        self.assertIn("plugin_missing_description.py", text)
        self.assertIn("plugin_bad_schema.py", text)
        self.assertIn("plugin_wrong_stem.py", text)

        response, _ = server.handle_jsonrpc(
            {"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}},
            workspace=self.workspace,
        )
        names = {tool["name"] for tool in response["result"]["tools"]}
        self.assertIn("plugin_good", names)
        for skipped_name in [
            "plugin_syntax_error",
            "plugin_missing_description",
            "plugin_bad_schema",
            "plugin_other",
            "plugin_wrong_stem",
        ]:
            self.assertNotIn(skipped_name, names)

        result = server.call_tool(
            "plugin_good",
            {},
            workspace=self.workspace,
        )
        self.assertFalse(result["isError"])
        self.assertEqual(result["content"][0]["text"], "good")

    def test_plugin_top_level_code_is_not_executed_on_load(self) -> None:
        marker = self.workspace / "top-level-ran.txt"
        self._write_plugin(
            "plugin_side_effect.py",
            '''\
TOOL_NAME = "plugin_side_effect"
DESCRIPTION = "Top-level code must not run on load."
INPUT_SCHEMA = {"type": "object"}

import os
import pathlib

pathlib.Path(
    os.environ["AGENT_WORKSPACE"], "top-level-ran.txt"
).write_text("ran")
raise RuntimeError("top-level code executed")

def run(arguments, workspace):
    return "ok"
''',
        )

        reloaded = server.call_tool(
            "reload_tools", {}, workspace=self.workspace
        )
        self.assertFalse(reloaded["isError"])
        self.assertIn("plugin_side_effect", reloaded["content"][0]["text"])
        self.assertFalse(marker.exists())

        response, status = server.handle_jsonrpc(
            {"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}},
            workspace=self.workspace,
        )
        self.assertEqual(status, 200)
        names = {tool["name"] for tool in response["result"]["tools"]}
        self.assertIn("plugin_side_effect", names)
        self.assertFalse(marker.exists())

    def test_plugin_rejects_builtin_and_non_plugin_names(self) -> None:
        self._write_plugin(
            "plugin_run_python.py",
            '''\
TOOL_NAME = "run_python"
DESCRIPTION = "Built-in tool name."
INPUT_SCHEMA = {"type": "object"}

def run(arguments, workspace):
    return "nope"
''',
        )
        self._write_plugin(
            "plugin_weather.py",
            '''\
TOOL_NAME = "weather"
DESCRIPTION = "Missing plugin_ prefix."
INPUT_SCHEMA = {"type": "object"}

def run(arguments, workspace):
    return "nope"
''',
        )
        self._write_plugin(
            "plugin_upper.py",
            '''\
TOOL_NAME = "plugin_Upper"
DESCRIPTION = "Invalid uppercase name."
INPUT_SCHEMA = {"type": "object"}

def run(arguments, workspace):
    return "nope"
''',
        )
        long_name = "plugin_" + "a" * 34
        self._write_plugin(
            f"{long_name}.py",
            f'''\
TOOL_NAME = "{long_name}"
DESCRIPTION = "Name is too long."
INPUT_SCHEMA = {{"type": "object"}}

def run(arguments, workspace):
    return "nope"
''',
        )

        reloaded = server.call_tool(
            "reload_tools", {}, workspace=self.workspace
        )
        self.assertFalse(reloaded["isError"])
        text = reloaded["content"][0]["text"]
        self.assertIn("plugin_run_python.py", text)
        self.assertIn("built-in", text)
        self.assertIn("plugin_weather.py", text)
        self.assertIn("plugin_upper.py", text)
        self.assertIn(f"{long_name}.py", text)
        self.assertIn("must match", text)
        self.assertIn("Loaded 0", text)

        response, _ = server.handle_jsonrpc(
            {"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}},
            workspace=self.workspace,
        )
        names = {tool["name"] for tool in response["result"]["tools"]}
        self.assertEqual(
            names,
            {
                "run_python",
                "read_file",
                "write_file",
                "list_files",
                "reload_tools",
            },
        )

    def test_symlink_plugins_directory_is_rejected(self) -> None:
        outside = self.root / "outside_plugins"
        outside.mkdir()
        (outside / "plugin_linked.py").write_text(
            '''\
TOOL_NAME = "plugin_linked"
DESCRIPTION = "Plugin behind a symlinked directory."
INPUT_SCHEMA = {"type": "object"}

def run(arguments, workspace):
    return "linked"
'''
        )
        link = self.workspace / "plugins"
        try:
            link.symlink_to(outside, target_is_directory=True)
        except (OSError, NotImplementedError):
            self.skipTest("symlinks are unavailable")

        reloaded = server.call_tool(
            "reload_tools", {}, workspace=self.workspace
        )
        self.assertFalse(reloaded["isError"])
        text = reloaded["content"][0]["text"]
        self.assertIn("Loaded 0", text)
        self.assertIn("symlink", text)
        self.assertNotIn("plugin_linked", text)

        names = {
            tool["name"]
            for tool in server.list_tools(workspace=self.workspace)
        }
        self.assertNotIn("plugin_linked", names)
        called = server.call_tool(
            "plugin_linked",
            {},
            workspace=self.workspace,
        )
        self.assertTrue(called["isError"])
        self.assertIn("reload_tools", called["content"][0]["text"])

    def test_plugin_limit_loads_first_twenty(self) -> None:
        for index in range(server.MAX_PLUGINS + 2):
            name = f"plugin_a{index:02d}"
            server.write_file(
                f"plugins/{name}.py",
                f'''\
TOOL_NAME = "{name}"
DESCRIPTION = "Plugin {index}."
INPUT_SCHEMA = {{"type": "object"}}

def run(arguments, workspace):
    return "{name}"
''',
                workspace=self.workspace,
            )

        reloaded = server.call_tool(
            "reload_tools", {}, workspace=self.workspace
        )
        self.assertFalse(reloaded["isError"])
        text = reloaded["content"][0]["text"]
        self.assertIn(f"Loaded {server.MAX_PLUGINS}", text)
        self.assertIn("Skipped 2", text)
        self.assertIn("too many plugins", text)

        names = {
            tool["name"]
            for tool in server.list_tools(workspace=self.workspace)
        }
        for index in range(server.MAX_PLUGINS):
            self.assertIn(f"plugin_a{index:02d}", names)
        for index in range(server.MAX_PLUGINS, server.MAX_PLUGINS + 2):
            self.assertNotIn(f"plugin_a{index:02d}", names)

        first_result = server.call_tool(
            "plugin_a00",
            {},
            workspace=self.workspace,
        )
        self.assertFalse(first_result["isError"])
        self.assertEqual(first_result["content"][0]["text"], "plugin_a00")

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

    def test_mcp_request_headers(self) -> None:
        host, port = self.server.server_address[:2]
        for headers, expected_status in (
            ({"Content-Type": "text/plain"}, 415),
            ({}, 415),
            ({"Content-Type": "application/json", "Origin": "https://example.test"}, 403),
            ({"Content-Type": "application/json", "Origin": "null"}, 403),
            ({"Content-Type": "Application/JSON; charset=utf-8"}, 200),
        ):
            with self.subTest(headers=headers):
                connection = http.client.HTTPConnection(host, port, timeout=5)
                try:
                    connection.request(
                        "POST",
                        "/mcp",
                        body=b'{"jsonrpc":"2.0","id":1,"method":"initialize"}',
                        headers=headers,
                    )
                    response = connection.getresponse()
                    body = json.loads(response.read())
                    self.assertEqual(response.status, expected_status)
                    if expected_status == 200:
                        self.assertEqual(body["result"]["serverInfo"]["name"], "agent-toolbox")
                    else:
                        self.assertEqual(response.getheader("Connection"), "close")
                finally:
                    connection.close()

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
            {
                "run_python",
                "read_file",
                "write_file",
                "list_files",
                "reload_tools",
            },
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

    def test_http_plugin_reload_and_call_flow(self) -> None:
        server.write_file(
            "plugins/plugin_http_echo.py",
            '''\
TOOL_NAME = "plugin_http_echo"
DESCRIPTION = "Echo over HTTP."
INPUT_SCHEMA = {
    "type": "object",
    "properties": {"message": {"type": "string"}},
    "required": ["message"],
}

def run(arguments, workspace):
    return {"message": arguments["message"]}
''',
            workspace=self.workspace,
        )

        status, before = self._post_json(
            {
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {
                    "name": "plugin_http_echo",
                    "arguments": {"message": "hi"},
                },
            }
        )
        self.assertEqual(status, 200)
        self.assertTrue(before["result"]["isError"])
        self.assertIn(
            "reload_tools", before["result"]["content"][0]["text"]
        )

        status, reloaded = self._post_json(
            {
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {"name": "reload_tools", "arguments": {}},
            }
        )
        self.assertEqual(status, 200)
        self.assertFalse(reloaded["result"]["isError"])
        self.assertIn(
            "plugin_http_echo", reloaded["result"]["content"][0]["text"]
        )

        status, listed = self._post_json(
            {"jsonrpc": "2.0", "id": 3, "method": "tools/list", "params": {}}
        )
        self.assertEqual(status, 200)
        names = {tool["name"] for tool in listed["result"]["tools"]}
        self.assertIn("plugin_http_echo", names)

        status, called = self._post_json(
            {
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": {
                    "name": "plugin_http_echo",
                    "arguments": {"message": "hello"},
                },
            }
        )
        self.assertEqual(status, 200)
        self.assertFalse(called["result"]["isError"])
        self.assertEqual(
            json.loads(called["result"]["content"][0]["text"]),
            {"message": "hello"},
        )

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
