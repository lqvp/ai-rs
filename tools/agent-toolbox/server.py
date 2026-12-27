#!/usr/bin/env python3
"""agent-toolbox: a small, dependency-free MCP server.

Exposes a handful of general-purpose tools (Python execution, workspace file
access, and recursive listing) over stateless Streamable HTTP JSON-RPC.
"""

from __future__ import annotations

import ast
import base64
import copy
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import traceback
from dataclasses import dataclass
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

PLUGIN_DIR_NAME = "plugins"
MAX_PLUGINS = 20
MAX_PLUGIN_DESCRIPTION_CHARS = 1000
DEFAULT_PLUGIN_TIMEOUT_SECONDS = 15
PLUGIN_NAME_PATTERN = re.compile(r"^plugin_[a-z][a-z0-9_]{0,32}$")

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


class _PluginInvalid(Exception):
    """A plugin file that cannot be loaded (reported by reload_tools)."""


@dataclass(frozen=True)
class PluginSpec:
    name: str
    description: str
    input_schema: dict[str, Any]
    timeout_seconds: int
    path: Path
    source: str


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
    *,
    pass_fds: tuple[int, ...] = (),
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
                pass_fds=pass_fds,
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
    {
        "name": "reload_tools",
        "description": (
            "Rescan the workspace 'plugins/' directory and reload plugin "
            "tools. Each plugin is a single Python file named "
            "'<TOOL_NAME>.py' whose top-level TOOL_NAME, DESCRIPTION, "
            "INPUT_SCHEMA, optional TIMEOUT_SECONDS, and "
            "run(arguments, workspace) function are read without executing "
            "the plugin. Invalid plugins are skipped and their reasons are "
            "reported. Call this after writing or changing a plugin file. "
            "Takes no arguments."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {},
            "required": [],
            "additionalProperties": False,
        },
    },
]

_TOOL_NAMES = {tool["name"] for tool in TOOLS}

_PLUGIN_LOCK = threading.Lock()
_PLUGIN_REGISTRY: dict[Path, dict[str, PluginSpec]] = {}


def _run_signature_accepts_two(node: ast.FunctionDef) -> bool:
    args = node.args
    positional = len(args.posonlyargs) + len(args.args)
    required_positional = positional - len(args.defaults)
    if required_positional > 2:
        return False
    if args.vararg is None and positional < 2:
        return False
    if any(default is None for default in args.kw_defaults):
        return False
    return True


def _extract_plugin_metadata(
    source: str,
    filename: str,
) -> tuple[dict[str, Any], bool]:
    """Read plugin metadata from the AST without executing plugin code."""
    try:
        tree = ast.parse(source, filename=filename)
    except SyntaxError as exc:
        raise _PluginInvalid(
            f"syntax error: {exc.msg} (line {exc.lineno})"
        ) from exc

    metadata: dict[str, Any] = {}
    has_run = False
    metadata_keys = {
        "TOOL_NAME",
        "DESCRIPTION",
        "INPUT_SCHEMA",
        "TIMEOUT_SECONDS",
    }
    for node in tree.body:
        if isinstance(node, ast.Assign):
            targets = node.targets
        elif isinstance(node, ast.AnnAssign):
            targets = [node.target] if node.value is not None else []
        else:
            targets = []
        for target in targets:
            if not isinstance(target, ast.Name) or target.id not in metadata_keys:
                continue
            try:
                value = ast.literal_eval(node.value)  # type: ignore[arg-type]
            except (ValueError, TypeError, SyntaxError, MemoryError, RecursionError) as exc:
                raise _PluginInvalid(
                    f"{target.id} must be a Python literal"
                ) from exc
            metadata[target.id] = value
        if isinstance(node, ast.FunctionDef) and node.name == "run":
            has_run = True
            if not _run_signature_accepts_two(node):
                raise _PluginInvalid(
                    "run must accept two positional arguments "
                    "(arguments, workspace)"
                )
    return metadata, has_run


def _parse_plugin(path: Path) -> PluginSpec:
    try:
        data = path.read_bytes()
    except OSError as exc:
        raise _PluginInvalid(f"cannot read file: {exc}") from exc
    if len(data) > MAX_FILE_BYTES:
        raise _PluginInvalid(
            f"file is too large ({len(data)} bytes; "
            f"maximum is {MAX_FILE_BYTES} bytes)"
        )
    try:
        source = data.decode("utf-8")
    except UnicodeDecodeError as exc:
        raise _PluginInvalid("file is not valid UTF-8") from exc

    metadata, has_run = _extract_plugin_metadata(source, path.name)

    name = metadata.get("TOOL_NAME")
    if not isinstance(name, str) or not name:
        raise _PluginInvalid("TOOL_NAME is missing or not a string")
    if name in _TOOL_NAMES:
        raise _PluginInvalid(f"TOOL_NAME '{name}' is a built-in tool name")
    if not PLUGIN_NAME_PATTERN.fullmatch(name):
        raise _PluginInvalid(
            f"TOOL_NAME '{name}' must match {PLUGIN_NAME_PATTERN.pattern}"
        )
    if path.stem != name:
        raise _PluginInvalid(
            f"TOOL_NAME '{name}' does not match file name '{path.stem}'"
        )

    description = metadata.get("DESCRIPTION")
    if not isinstance(description, str) or not description.strip():
        raise _PluginInvalid("DESCRIPTION must be a non-empty string")
    if len(description) > MAX_PLUGIN_DESCRIPTION_CHARS:
        raise _PluginInvalid(
            f"DESCRIPTION is too long ({len(description)} chars; "
            f"maximum is {MAX_PLUGIN_DESCRIPTION_CHARS})"
        )

    schema = metadata.get("INPUT_SCHEMA")
    if not isinstance(schema, dict):
        raise _PluginInvalid("INPUT_SCHEMA must be a dict")
    if "type" in schema and schema["type"] != "object":
        raise _PluginInvalid("INPUT_SCHEMA type must be omitted or 'object'")
    if "properties" in schema and not isinstance(schema["properties"], dict):
        raise _PluginInvalid("INPUT_SCHEMA properties must be a dict")
    if "required" in schema:
        required = schema["required"]
        if not isinstance(required, list) or any(
            not isinstance(item, str) for item in required
        ):
            raise _PluginInvalid(
                "INPUT_SCHEMA required must be a list of strings"
            )
    try:
        json.dumps(schema, allow_nan=False)
    except (TypeError, ValueError) as exc:
        raise _PluginInvalid("INPUT_SCHEMA must be JSON-serializable") from exc

    timeout = metadata.get("TIMEOUT_SECONDS", DEFAULT_PLUGIN_TIMEOUT_SECONDS)
    if (
        isinstance(timeout, bool)
        or not isinstance(timeout, int)
        or not 1 <= timeout <= 20
    ):
        raise _PluginInvalid(
            "TIMEOUT_SECONDS must be an integer between 1 and 20"
        )

    if not has_run:
        raise _PluginInvalid(
            "top-level def run(arguments, workspace) is missing"
        )

    return PluginSpec(
        name=name,
        description=description,
        input_schema=schema,
        timeout_seconds=timeout,
        path=path,
        source=source,
    )


def _discover_plugins(root: Path) -> tuple[list[PluginSpec], list[str]]:
    plugins_dir = root / PLUGIN_DIR_NAME
    loaded: list[PluginSpec] = []
    skipped: list[str] = []
    try:
        if plugins_dir.is_symlink():
            skipped.append(
                f"{PLUGIN_DIR_NAME}/: directory is a symlink; skipped"
            )
            return loaded, skipped
        if not plugins_dir.exists():
            return loaded, skipped
        if not plugins_dir.is_dir():
            skipped.append(f"{PLUGIN_DIR_NAME}/: not a directory; skipped")
            return loaded, skipped
        try:
            plugins_dir.resolve().relative_to(root)
        except ValueError:
            skipped.append(f"{PLUGIN_DIR_NAME}/: escapes the workspace; skipped")
            return loaded, skipped
        with os.scandir(plugins_dir) as entries:
            ordered = sorted(entries, key=lambda entry: entry.name)
    except OSError as exc:
        skipped.append(
            f"{PLUGIN_DIR_NAME}/: cannot list directory: {exc}"
        )
        return loaded, skipped

    seen_names: set[str] = set()
    for entry in ordered:
        if not entry.name.endswith(".py"):
            continue
        try:
            if entry.is_symlink():
                skipped.append(f"{entry.name}: symlink; skipped")
                continue
            if entry.is_dir(follow_symlinks=False):
                continue
            if not entry.is_file(follow_symlinks=False):
                skipped.append(f"{entry.name}: not a regular file; skipped")
                continue
            size = entry.stat(follow_symlinks=False).st_size
        except OSError as exc:
            skipped.append(f"{entry.name}: cannot stat file: {exc}")
            continue
        if size > MAX_FILE_BYTES:
            skipped.append(
                f"{entry.name}: file is too large ({size} bytes; "
                f"maximum is {MAX_FILE_BYTES} bytes)"
            )
            continue
        try:
            spec = _parse_plugin(Path(entry.path))
        except _PluginInvalid as exc:
            skipped.append(f"{entry.name}: {exc}")
            continue
        except Exception as exc:  # Keep the server alive on unexpected input.
            skipped.append(f"{entry.name}: unexpected error: {exc}")
            continue
        if spec.name in seen_names:
            skipped.append(
                f"{entry.name}: duplicate TOOL_NAME '{spec.name}'; skipped"
            )
            continue
        if len(loaded) >= MAX_PLUGINS:
            skipped.append(
                f"{entry.name}: too many plugins (maximum {MAX_PLUGINS}); "
                "skipped"
            )
            continue
        seen_names.add(spec.name)
        loaded.append(spec)
    return loaded, skipped


def reload_tools(workspace: Path | None = None) -> str:
    """Rescan the workspace plugins directory and update the registry."""
    root = _workspace_root(workspace)
    loaded, skipped = _discover_plugins(root)
    with _PLUGIN_LOCK:
        _PLUGIN_REGISTRY[root] = {spec.name: spec for spec in loaded}

    lines = [f"Reloaded plugins from {PLUGIN_DIR_NAME}/:"]
    if loaded:
        lines.append(
            f"Loaded {len(loaded)}: "
            + ", ".join(spec.name for spec in loaded)
        )
    else:
        lines.append("Loaded 0: (none)")
    if not (root / PLUGIN_DIR_NAME).exists():
        lines.append(f"Note: {PLUGIN_DIR_NAME}/ directory not found.")
    if skipped:
        lines.append(f"Skipped {len(skipped)}:")
        lines.extend(f"- {reason}" for reason in skipped)
    else:
        lines.append("Skipped 0.")
    return "\n".join(lines)


def _plugin_spec(root: Path, name: str) -> PluginSpec | None:
    with _PLUGIN_LOCK:
        return _PLUGIN_REGISTRY.get(root, {}).get(name)


def _plugin_names(root: Path) -> list[str]:
    with _PLUGIN_LOCK:
        return sorted(_PLUGIN_REGISTRY.get(root, {}))


def list_tools(workspace: Path | None = None) -> list[dict[str, Any]]:
    """Return built-in tool specs followed by active plugin tool specs."""
    root = _workspace_root(workspace)
    with _PLUGIN_LOCK:
        specs = sorted(
            _PLUGIN_REGISTRY.get(root, {}).values(),
            key=lambda spec: spec.name,
        )
    plugin_tools = [
        {
            "name": spec.name,
            "description": spec.description,
            "inputSchema": spec.input_schema,
        }
        for spec in specs
    ]
    return copy.deepcopy([*TOOLS, *plugin_tools])


_PLUGIN_RUNNER = '''\
import base64
import contextlib
import io
import json
import os
import pathlib
import sys
import traceback
import types

_PLUGIN_PATH = %(plugin_path)s
_PLUGIN_SOURCE = %(plugin_source)s
_RESULT_FD = %(result_fd)d
_ARGUMENTS = json.loads(base64.b64decode(%(arguments_b64)s).decode("utf-8"))
_WORKSPACE = pathlib.Path(os.environ["AGENT_WORKSPACE"])
_CAPTURED = io.StringIO()

def _flush_captured():
    text = _CAPTURED.getvalue()
    if text:
        sys.stderr.write(text)
        sys.stderr.flush()

try:
    sys.path.insert(0, str(_WORKSPACE))
    with contextlib.redirect_stdout(_CAPTURED):
        _module = types.ModuleType("toolbox_plugin")
        _module.__file__ = _PLUGIN_PATH
        exec(compile(_PLUGIN_SOURCE, _PLUGIN_PATH, "exec"), _module.__dict__)
        _run = _module.__dict__.get("run")
        if not callable(_run):
            raise RuntimeError(
                "plugin does not define a callable run(arguments, workspace)"
            )
        _result = _run(_ARGUMENTS, _WORKSPACE)
    if isinstance(_result, str):
        _text = _result
    else:
        _text = json.dumps(_result, ensure_ascii=False)
    with os.fdopen(_RESULT_FD, "w", encoding="utf-8") as _handle:
        _handle.write(_text)
except BaseException:
    _flush_captured()
    traceback.print_exc()
    sys.exit(1)
_flush_captured()
'''


def _parse_run_python_output(raw: str) -> tuple[int, bool, str]:
    header, separator, body = raw.partition("\n--- output ---\n")
    if not separator:
        return -1, False, raw
    first_line = header.splitlines()[0] if header else ""
    exit_code = -1
    if first_line.startswith("exit_code: "):
        try:
            exit_code = int(first_line.split()[1])
        except (IndexError, ValueError):
            exit_code = -1
    return exit_code, "timed out after" in first_line, body


def _execute_plugin(
    spec: PluginSpec,
    arguments: dict[str, Any],
    root: Path,
) -> str:
    try:
        arguments_json = json.dumps(
            arguments,
            ensure_ascii=False,
            separators=(",", ":"),
            allow_nan=False,
        )
    except (TypeError, ValueError) as exc:
        raise ToolError("arguments must be JSON-serializable") from exc
    arguments_b64 = base64.b64encode(
        arguments_json.encode("utf-8")
    ).decode("ascii")

    # 親はプラグインが差し替えられるパスを開き直さない。
    with tempfile.TemporaryFile() as result_file:
        result_fd = result_file.fileno()
        code = _PLUGIN_RUNNER % {
            "plugin_path": repr(str(spec.path)),
            "plugin_source": repr(spec.source),
            "result_fd": result_fd,
            "arguments_b64": repr(arguments_b64),
        }
        raw = run_python(
            code,
            timeout_seconds=spec.timeout_seconds,
            workspace=root,
            pass_fds=(result_fd,),
        )
        exit_code, timed_out, _ = _parse_run_python_output(raw)
        if timed_out or exit_code != 0:
            raise ToolError(f"plugin {spec.name} failed:\n{raw}")
        try:
            # 子孫に共有されたファイル位置や EOF 待ちに依存しない。
            result_bytes = os.pread(result_fd, PYTHON_FILE_SIZE_LIMIT_BYTES + 1, 0)
        except OSError as exc:
            raise ToolError(
                f"plugin {spec.name} did not return a result: {exc}"
            ) from exc
        if len(result_bytes) > PYTHON_FILE_SIZE_LIMIT_BYTES:
            raise ToolError(f"plugin {spec.name} result exceeds the byte limit")
        result_text = result_bytes.decode("utf-8", errors="replace")
        result_text = result_text.replace("\r\n", "\n").replace("\r", "\n")
        return _truncate_chars(result_text, MAX_OUTPUT_CHARS, "result")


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
    if arguments is None:
        arguments = {}
    if not isinstance(arguments, dict):
        return _tool_result("arguments must be an object", True)

    if name not in _TOOL_NAMES:
        root = _workspace_root(workspace)
        spec = _plugin_spec(root, name)
        if spec is None:
            available = sorted(_TOOL_NAMES | set(_plugin_names(root)))
            return _tool_result(
                f"unknown tool: {name} (available: {', '.join(available)}). "
                f"If you added or changed a plugin under {PLUGIN_DIR_NAME}/, "
                "call reload_tools first.",
                True,
            )
        try:
            text = _execute_plugin(spec, arguments, root)
        except ToolError as exc:
            return _tool_result(f"error: {exc}", True)
        except Exception as exc:  # Keep the JSON-RPC connection healthy.
            traceback.print_exc(file=sys.stderr)
            return _tool_result(f"internal tool error: {exc}", True)
        return _tool_result(text)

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
        elif name == "reload_tools":
            _reject_unknown(arguments, set())
            text = reload_tools(workspace=workspace)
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
            "result": {"tools": list_tools(workspace=workspace)},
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
        reload_tools(self.workspace)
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

        # ブラウザからの呼び出しはサポートしない。null Origin も拒否する。
        if "Origin" in self.headers:
            self._send_json(403, {"error": "Origin is not allowed"})
            return

        content_types = self.headers.get_all("Content-Type", [])
        if (
            len(content_types) != 1
            or content_types[0].split(";", 1)[0].strip().lower() != "application/json"
        ):
            self._send_json(415, {"error": "Content-Type must be application/json"})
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
