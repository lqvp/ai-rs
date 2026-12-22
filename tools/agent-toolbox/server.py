#!/usr/bin/env python3
"""agent-toolbox: a small, dependency-free MCP server.

Exposes a handful of general-purpose tools (Python execution, workspace file
access, and recursive listing) over stateless Streamable HTTP JSON-RPC.
"""

from __future__ import annotations

import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
import traceback
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path, PurePath
from typing import Any

try:
    import resource
except ImportError:  # pragma: no cover - the container target is Linux
    resource = None  # type: ignore[assignment]

SERVER_NAME = "agent-toolbox"
SERVER_VERSION = "0.1.0"
PROTOCOL_VERSION = "2025-03-26"
DEFAULT_PORT = 8791
DEFAULT_WORKSPACE = "/workspace"
DEFAULT_BIND = "127.0.0.1"

MAX_FILE_BYTES = 256 * 1024
DEFAULT_READ_MAX_CHARS = 8000
MAX_READ_MAX_CHARS = 1_000_000
MAX_OUTPUT_CHARS = 8000
MAX_CAPTURE_BYTES = 256 * 1024
MAX_LIST_DEPTH = 4
MAX_LIST_ENTRIES = 200
MAX_REQUEST_BYTES = 4 * 1024 * 1024

PYTHON_MEMORY_LIMIT_BYTES = 512 * 1024 * 1024
PYTHON_FILE_SIZE_LIMIT_BYTES = 16 * 1024 * 1024

# 制限は子プロセス側のブートストラップで設定する。ThreadingHTTPServer の
# スレッドから preexec_fn を使うと fork 後の Python コード実行がデッドロック
# しうるため、exec 前のコールバックには依存しない。
PYTHON_BOOTSTRAP = (
    "import resource, sys\n"
    "def _lower(limit, value):\n"
    "    try:\n"
    "        _, hard = resource.getrlimit(limit)\n"
    "        if hard != resource.RLIM_INFINITY:\n"
    "            value = min(value, hard)\n"
    "        resource.setrlimit(limit, (value, value))\n"
    "    except (OSError, ValueError):\n"
    "        pass\n"
    f"_lower(resource.RLIMIT_AS, {PYTHON_MEMORY_LIMIT_BYTES})\n"
    f"_lower(resource.RLIMIT_FSIZE, {PYTHON_FILE_SIZE_LIMIT_BYTES})\n"
    "sys.argv = ['toolbox']\n"
    "exec(compile(sys.stdin.read(), '<toolbox>', 'exec'), {'__name__': '__main__'})\n"
)


class ToolError(Exception):
    """A user-facing tool error (reported as isError, not a protocol error)."""


def _workspace_root(workspace: Path | None) -> Path:
    if workspace is None:
        workspace = Path(os.environ.get("TOOLBOX_WORKSPACE", DEFAULT_WORKSPACE))
    return Path(workspace).resolve()


def bind_address() -> str:
    return os.environ.get("TOOLBOX_BIND", DEFAULT_BIND)


def _safe_path(root: Path, raw_path: str) -> Path:
    if not isinstance(raw_path, str):
        raise ToolError("path must be a string")
    if raw_path == "":
        raise ToolError("path must not be empty")
    if "\x00" in raw_path:
        raise ToolError("path must not contain a NUL byte")

    candidate = PurePath(raw_path)
    if candidate.is_absolute():
        raise ToolError("absolute paths are not allowed; use a workspace-relative path")
    if ".." in candidate.parts:
        raise ToolError("path traversal ('..') is not allowed")

    target = (root / Path(raw_path)).resolve(strict=False)
    try:
        target.relative_to(root)
    except ValueError as exc:
        raise ToolError("path escapes the workspace") from exc
    return target


def _validate_max_chars(max_chars: int | None) -> int:
    if max_chars is None:
        return DEFAULT_READ_MAX_CHARS
    if isinstance(max_chars, bool) or not isinstance(max_chars, int):
        raise ToolError("max_chars must be an integer")
    if not 1 <= max_chars <= MAX_READ_MAX_CHARS:
        raise ToolError(
            f"max_chars must be between 1 and {MAX_READ_MAX_CHARS}"
        )
    return max_chars


def _truncate_chars(text: str, limit: int, label: str) -> str:
    if len(text) <= limit:
        return text
    omitted = len(text) - limit
    return f"{text[:limit]}\n... ({label} truncated: {omitted} chars omitted)"


def _kill_process_group(proc: subprocess.Popen[bytes]) -> None:
    try:
        os.killpg(proc.pid, signal.SIGKILL)
    except (ProcessLookupError, OSError):
        try:
            proc.kill()
        except OSError:
            pass


def run_python(
    code: str,
    timeout_seconds: int = 15,
    workspace: Path | None = None,
) -> str:
    """Execute Python 3 code in a temporary, minimally configured environment."""
    if not isinstance(code, str):
        raise ToolError("code must be a string")
    if (
        isinstance(timeout_seconds, bool)
        or not isinstance(timeout_seconds, int)
        or not 1 <= timeout_seconds <= 20
    ):
        raise ToolError("timeout_seconds must be an integer between 1 and 20")

    root = _workspace_root(workspace)
    tmpdir = tempfile.mkdtemp(prefix="agent-toolbox-")
    proc: subprocess.Popen[bytes] | None = None
    try:
        env = {
            "PATH": os.environ.get(
                "PATH", "/usr/local/bin:/usr/bin:/bin"
            ),
            "HOME": tmpdir,
            "TMPDIR": tmpdir,
            "LANG": "C.UTF-8",
            "AGENT_WORKSPACE": str(root),
        }

        python = sys.executable or "python3"
        # stdout をパイプではなく一時ファイルへ向ける。子孫が stdout を
        # 保持したままでも EOF 待ちで呼び出しが止まらないようにするため。
        with tempfile.TemporaryFile(dir=tmpdir) as output_file:
            proc = subprocess.Popen(
                [python, "-c", PYTHON_BOOTSTRAP],
                cwd=tmpdir,
                env=env,
                stdin=subprocess.PIPE,
                stdout=output_file,
                stderr=subprocess.STDOUT,
                start_new_session=True,
                close_fds=True,
            )
            assert proc.stdin is not None
            try:
                proc.stdin.write(code.encode("utf-8"))
                proc.stdin.close()
            except (BrokenPipeError, OSError):
                pass

            timed_out = False
            try:
                proc.wait(timeout=timeout_seconds)
            except subprocess.TimeoutExpired:
                timed_out = True
                _kill_process_group(proc)
                try:
                    proc.wait(timeout=2)
                except (subprocess.TimeoutExpired, OSError):
                    proc.kill()
                    try:
                        proc.wait(timeout=1)
                    except (subprocess.TimeoutExpired, OSError):
                        pass

            # 直接の子が終了しても残っている同一プロセスグループを先に終わらせる。
            _kill_process_group(proc)
            output_file.seek(0)
            raw_output = output_file.read(MAX_CAPTURE_BYTES + 1)

        capture_truncated = len(raw_output) > MAX_CAPTURE_BYTES
        output = raw_output[:MAX_CAPTURE_BYTES].decode("utf-8", errors="replace")
        if not output:
            output = "(no output)"
        elif capture_truncated:
            output += "\n... (output truncated)"
        output = _truncate_chars(output, MAX_OUTPUT_CHARS, "output")

        exit_code = proc.returncode if proc.returncode is not None else -9
        header = f"exit_code: {exit_code}"
        if timed_out:
            header += f" (timed out after {timeout_seconds}s)"
        return f"{header}\n--- output ---\n{output}"
    finally:
        if proc is not None:
            _kill_process_group(proc)
            try:
                proc.wait(timeout=1)
            except (subprocess.TimeoutExpired, OSError):
                pass
        shutil.rmtree(tmpdir, ignore_errors=True)


def read_file(
    path: str,
    max_chars: int | None = DEFAULT_READ_MAX_CHARS,
    workspace: Path | None = None,
) -> str:
    """Read a UTF-8 text file from the workspace."""
    root = _workspace_root(workspace)
    target = _safe_path(root, path)
    limit = _validate_max_chars(max_chars)

    if not target.exists():
        raise ToolError(f"file not found: {path}")
    if target.is_dir():
        raise ToolError(f"path is a directory: {path}")
    if not target.is_file():
        raise ToolError(f"path is not a regular file: {path}")

    size = target.stat().st_size
    if size > MAX_FILE_BYTES:
        raise ToolError(
            f"file is too large ({size} bytes; maximum is {MAX_FILE_BYTES} bytes)"
        )
    data = target.read_bytes()
    if len(data) > MAX_FILE_BYTES:
        raise ToolError(
            f"file is too large ({len(data)} bytes; maximum is {MAX_FILE_BYTES} bytes)"
        )
    text = data.decode("utf-8", errors="replace")
    return _truncate_chars(text, limit, "content")


def write_file(
    path: str,
    content: str,
    mode: str = "overwrite",
    workspace: Path | None = None,
) -> str:
    """Write a UTF-8 text file in the workspace."""
    if not isinstance(content, str):
        raise ToolError("content must be a string")
    if mode not in ("overwrite", "append"):
        raise ToolError("mode must be 'overwrite' or 'append'")
    content_bytes = content.encode("utf-8")
    if len(content_bytes) > MAX_FILE_BYTES:
        raise ToolError(
            f"content is too large ({len(content_bytes)} bytes; "
            f"maximum is {MAX_FILE_BYTES} bytes)"
        )

    root = _workspace_root(workspace)
    target = _safe_path(root, path)
    if target.exists() and not target.is_file():
        if target.is_dir():
            raise ToolError(f"path is a directory: {path}")
        raise ToolError(f"path is not a regular file: {path}")

    target.parent.mkdir(parents=True, exist_ok=True)
    open_mode = "a" if mode == "append" else "w"
    with target.open(open_mode, encoding="utf-8") as handle:
        handle.write(content)

    relative = target.relative_to(root).as_posix()
    verb = "Appended" if mode == "append" else "Wrote"
    return f"{verb} {len(content_bytes)} bytes to {relative} (mode={mode})"


def list_files(
    path: str = ".",
    workspace: Path | None = None,
) -> str:
    """List files recursively under a workspace-relative directory."""
    if path is None:
        path = "."
    root = _workspace_root(workspace)
    target = _safe_path(root, path)

    if not target.exists():
        raise ToolError(f"directory not found: {path}")
    if not target.is_dir():
        raise ToolError(f"path is not a directory: {path}")

    prefix = (
        ""
        if target == root
        else target.relative_to(root).as_posix()
    )
    files: list[str] = []
    truncated = False
    depth_truncated = False

    def walk(directory: Path, rel_prefix: str, depth: int) -> None:
        nonlocal truncated, depth_truncated
        if len(files) >= MAX_LIST_ENTRIES:
            truncated = True
            return
        try:
            with os.scandir(directory) as entries:
                ordered = sorted(entries, key=lambda entry: entry.name)
        except OSError as exc:
            raise ToolError(
                f"cannot list directory {rel_prefix or '.'}: {exc}"
            ) from exc

        for entry in ordered:
            if len(files) >= MAX_LIST_ENTRIES:
                truncated = True
                return
            if entry.is_symlink():
                continue
            rel = f"{rel_prefix}/{entry.name}" if rel_prefix else entry.name
            try:
                if entry.is_dir(follow_symlinks=False):
                    if depth < MAX_LIST_DEPTH:
                        walk(Path(entry.path), rel, depth + 1)
                    else:
                        depth_truncated = True
                elif entry.is_file(follow_symlinks=False):
                    files.append(rel)
            except OSError:
                continue

    walk(target, prefix, 1)

    display = "." if not prefix else prefix
    if not files:
        message = f"No files under {display}."
        if depth_truncated:
            message += (
                f"\n... (depth limit {MAX_LIST_DEPTH} reached; deeper entries omitted)"
            )
        return message
    lines = [
        f"Files under {display} "
        f"(max depth {MAX_LIST_DEPTH}, max {MAX_LIST_ENTRIES}):"
    ]
    lines.extend(files)
    if depth_truncated:
        lines.append(
            f"... (depth limit {MAX_LIST_DEPTH} reached; deeper entries omitted)"
        )
    if truncated:
        lines.append(
            f"... (truncated at {MAX_LIST_ENTRIES} entries; more files exist)"
        )
    return "\n".join(lines)


TOOLS: list[dict[str, Any]] = [
    {
        "name": "run_python",
        "description": (
            "Execute Python 3 code in an isolated temporary directory. "
            "The process runs without a shell, with a fresh temporary "
            "working directory and HOME, and with only minimal environment "
            "variables (PATH, HOME, TMPDIR, LANG, AGENT_WORKSPACE). "
            "stdout and stderr are combined and returned with the exit code. "
            "Output is truncated to about 8000 characters. Use the "
            "AGENT_WORKSPACE environment variable to access workspace files."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "code": {
                    "type": "string",
                    "description": "Python 3 source code to execute.",
                },
                "timeout_seconds": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 20,
                    "default": 15,
                    "description": (
                        "Maximum execution time in seconds (1-20, default 15). "
                        "The process is killed when the timeout expires."
                    ),
                },
            },
            "required": ["code"],
            "additionalProperties": False,
        },
    },
    {
        "name": "read_file",
        "description": (
            "Read a UTF-8 text file inside the workspace. path must be a "
            "relative path within the workspace; absolute paths and '..' "
            "traversal are rejected. Files larger than 256 KiB are rejected. "
            "Content longer than max_chars is truncated with a marker."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": (
                        "Workspace-relative file path, for example "
                        "'notes/todo.md'."
                    ),
                },
                "max_chars": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": MAX_READ_MAX_CHARS,
                    "default": DEFAULT_READ_MAX_CHARS,
                    "description": (
                        "Maximum number of characters to return "
                        f"(default {DEFAULT_READ_MAX_CHARS})."
                    ),
                },
            },
            "required": ["path"],
            "additionalProperties": False,
        },
    },
    {
        "name": "write_file",
        "description": (
            "Write a UTF-8 text file inside the workspace. path must be a "
            "relative path within the workspace; absolute paths and '..' "
            "traversal are rejected. Parent directories are created. "
            "content is limited to 256 KiB. mode is 'overwrite' (default) "
            "or 'append'."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": (
                        "Workspace-relative file path, for example "
                        "'notes/todo.md'."
                    ),
                },
                "content": {
                    "type": "string",
                    "description": "UTF-8 text to write (maximum 256 KiB).",
                },
                "mode": {
                    "type": "string",
                    "enum": ["overwrite", "append"],
                    "default": "overwrite",
                    "description": (
                        "'overwrite' replaces the file; 'append' adds to the "
                        "end of the existing file."
                    ),
                },
            },
            "required": ["path", "content"],
            "additionalProperties": False,
        },
    },
    {
        "name": "list_files",
        "description": (
            "Recursively list files inside the workspace as workspace-relative "
            "paths. path is an optional workspace-relative directory "
            "(default '.'). Listing is limited to depth 4 and 200 files; "
            "symlinks are skipped. Truncation is noted in the output."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "default": ".",
                    "description": (
                        "Workspace-relative directory to list (default '.')."
                    ),
                },
            },
            "required": [],
            "additionalProperties": False,
        },
    },
]

_TOOL_NAMES = {tool["name"] for tool in TOOLS}


def _require_string(arguments: dict[str, Any], key: str) -> str:
    value = arguments.get(key)
    if not isinstance(value, str):
        raise ToolError(f"argument '{key}' must be a string")
    return value


def _optional_int(
    arguments: dict[str, Any],
    key: str,
    default: int,
    minimum: int,
    maximum: int,
) -> int:
    if key not in arguments or arguments[key] is None:
        return default
    value = arguments[key]
    if isinstance(value, bool) or not isinstance(value, int):
        raise ToolError(f"argument '{key}' must be an integer")
    if not minimum <= value <= maximum:
        raise ToolError(
            f"argument '{key}' must be between {minimum} and {maximum}"
        )
    return value


def _reject_unknown(arguments: dict[str, Any], allowed: set[str]) -> None:
    unknown = sorted(set(arguments) - allowed)
    if unknown:
        raise ToolError(f"unknown argument(s): {', '.join(unknown)}")


def _tool_result(text: str, is_error: bool = False) -> dict[str, Any]:
    return {
        "content": [{"type": "text", "text": text}],
        "isError": is_error,
    }


def call_tool(
    name: Any,
    arguments: Any = None,
    workspace: Path | None = None,
) -> dict[str, Any]:
    """Dispatch a tools/call request and return an MCP CallToolResult."""
    if not isinstance(name, str) or not name:
        return _tool_result("unknown tool: tool name must be a non-empty string", True)
    if name not in _TOOL_NAMES:
        return _tool_result(
            f"unknown tool: {name} (available: {', '.join(sorted(_TOOL_NAMES))})",
            True,
        )
    if arguments is None:
        arguments = {}
    if not isinstance(arguments, dict):
        return _tool_result("arguments must be an object", True)

    try:
        if name == "run_python":
            _reject_unknown(arguments, {"code", "timeout_seconds"})
            text = run_python(
                _require_string(arguments, "code"),
                timeout_seconds=_optional_int(
                    arguments, "timeout_seconds", 15, 1, 20
                ),
                workspace=workspace,
            )
        elif name == "read_file":
            _reject_unknown(arguments, {"path", "max_chars"})
            text = read_file(
                _require_string(arguments, "path"),
                max_chars=_optional_int(
                    arguments,
                    "max_chars",
                    DEFAULT_READ_MAX_CHARS,
                    1,
                    MAX_READ_MAX_CHARS,
                ),
                workspace=workspace,
            )
        elif name == "write_file":
            _reject_unknown(arguments, {"path", "content", "mode"})
            mode = arguments.get("mode", "overwrite")
            if not isinstance(mode, str):
                raise ToolError("argument 'mode' must be a string")
            text = write_file(
                _require_string(arguments, "path"),
                _require_string(arguments, "content"),
                mode=mode,
                workspace=workspace,
            )
        elif name == "list_files":
            _reject_unknown(arguments, {"path"})
            path = arguments.get("path", ".")
            if not isinstance(path, str):
                raise ToolError("argument 'path' must be a string")
            text = list_files(path=path, workspace=workspace)
        else:  # pragma: no cover - guarded by _TOOL_NAMES
            raise ToolError(f"unknown tool: {name}")
    except ToolError as exc:
        return _tool_result(f"error: {exc}", True)
    except Exception as exc:  # Keep the JSON-RPC connection healthy.
        traceback.print_exc(file=sys.stderr)
        return _tool_result(f"internal tool error: {exc}", True)

    return _tool_result(text)


def _rpc_error(
    request_id: Any,
    code: int,
    message: str,
) -> dict[str, Any]:
    return {
        "jsonrpc": "2.0",
        "id": request_id,
        "error": {"code": code, "message": message},
    }


def handle_jsonrpc(
    message: Any,
    workspace: Path | None = None,
) -> tuple[dict[str, Any] | None, int]:
    """Handle one JSON-RPC message.

    Returns (response_or_None, http_status). Notifications produce no response
    and use HTTP 202.
    """
    if not isinstance(message, dict):
        return _rpc_error(None, -32600, "Invalid Request"), 200

    request_id = message.get("id")
    if message.get("jsonrpc") != "2.0":
        return _rpc_error(request_id, -32600, "Invalid Request"), 200

    method = message.get("method")
    if not isinstance(method, str):
        return _rpc_error(request_id, -32600, "Invalid Request"), 200

    has_id = "id" in message
    if not has_id or method.startswith("notifications/"):
        return None, 202

    if method == "initialize":
        result: dict[str, Any] = {
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {"tools": {}},
            "serverInfo": {
                "name": SERVER_NAME,
                "version": SERVER_VERSION,
            },
        }
        return {"jsonrpc": "2.0", "id": request_id, "result": result}, 200

    if method == "tools/list":
        return {
            "jsonrpc": "2.0",
            "id": request_id,
            "result": {"tools": TOOLS},
        }, 200

    if method == "tools/call":
        params = message.get("params")
        if not isinstance(params, dict):
            return {
                "jsonrpc": "2.0",
                "id": request_id,
                "result": _tool_result("params must be an object", True),
            }, 200
        result = call_tool(
            params.get("name"),
            params.get("arguments", {}),
            workspace=workspace,
        )
        return {"jsonrpc": "2.0", "id": request_id, "result": result}, 200

    return _rpc_error(request_id, -32601, f"Method not found: {method}"), 200


class ToolboxHTTPServer(ThreadingHTTPServer):
    daemon_threads = True
    allow_reuse_address = True

    def __init__(
        self,
        server_address: tuple[str, int],
        workspace: Path,
    ) -> None:
        self.workspace = Path(workspace).resolve()
        self.workspace.mkdir(parents=True, exist_ok=True)
        super().__init__(server_address, ToolboxHandler)


class ToolboxHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    timeout = 30

    def log_message(self, format: str, *args: Any) -> None:
        # Keep normal operation quiet; unexpected exceptions still reach stderr.
        return

    def _send_json(self, status: int, payload: dict[str, Any]) -> None:
        body = json.dumps(payload, ensure_ascii=False).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        if status >= 400:
            # 早期エラーで本文を読まずに返す場合も、未読データが
            # keep-alive 接続の次の要求として解釈されないよう閉じる。
            self.send_header("Connection", "close")
            self.close_connection = True
        self.end_headers()
        self.wfile.write(body)

    def _send_empty(self, status: int) -> None:
        self.send_response(status)
        self.send_header("Content-Length", "0")
        self.end_headers()

    def do_GET(self) -> None:
        path = self.path.split("?", 1)[0]
        if path == "/health":
            self._send_json(200, {"status": "ok"})
        else:
            self._send_json(404, {"error": "not found"})

    def do_POST(self) -> None:
        path = self.path.split("?", 1)[0]
        if path != "/mcp":
            self._send_json(404, {"error": "not found"})
            return

        try:
            content_length = int(self.headers.get("Content-Length", "0"))
        except ValueError:
            self._send_json(400, {"error": "invalid Content-Length"})
            return
        if content_length < 0:
            self._send_json(400, {"error": "invalid Content-Length"})
            return
        if content_length > MAX_REQUEST_BYTES:
            self._send_json(413, {"error": "request body too large"})
            return

        body = self.rfile.read(content_length)
        try:
            message = json.loads(body.decode("utf-8"))
        except (UnicodeDecodeError, json.JSONDecodeError):
            self._send_json(
                400,
                _rpc_error(None, -32700, "Parse error"),
            )
            return

        response, status = handle_jsonrpc(
            message,
            workspace=self.server.workspace,
        )
        if response is None:
            self._send_empty(status)
        else:
            self._send_json(status, response)


def main() -> None:
    try:
        port = int(os.environ.get("TOOLBOX_PORT", str(DEFAULT_PORT)))
    except ValueError as exc:
        raise SystemExit("TOOLBOX_PORT must be an integer") from exc

    workspace = Path(
        os.environ.get("TOOLBOX_WORKSPACE", DEFAULT_WORKSPACE)
    ).resolve()
    server = ToolboxHTTPServer((bind_address(), port), workspace)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()


if __name__ == "__main__":
    main()
