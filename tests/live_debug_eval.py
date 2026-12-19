#!/usr/bin/env python3
"""Deterministic checks for the U6 live-debug skill and installed workflow.

These checks exercise the real CLI, installed skill files, stdio MCP server,
disposable Neovim instances and (for A04) a real PTY consent prompt. They are
not a substitute for an independent Agent blind evaluation (U12).
"""

from __future__ import annotations

import json
import os
import pty
import re
import select
import shutil
import signal
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SKILLS = ROOT / "skills"
LIVE_DEBUG = SKILLS / "shared" / "live-debug.md"
LUA_RUNTIME_DEBUG = SKILLS / "shared" / "lua-runtime-debug.md"
NVIM_DEBUG = SKILLS / "nvim-debug" / "SKILL.md"

checks: list[tuple[str, object]] = []


def check(name: str):
    def decorator(fn):
        checks.append((name, fn))
        return fn

    return decorator


def require(condition: bool, message: str) -> None:
    if not condition:
        raise AssertionError(message)


def find_binary() -> str:
    candidates = [
        os.environ.get("NVIM_MCP_BIN"),
        str(ROOT / "target" / "debug" / "nvim-mcp"),
        str(ROOT / "target" / "coverage" / "debug" / "nvim-mcp"),
        str(ROOT / "target" / "release" / "nvim-mcp"),
    ]
    for candidate in candidates:
        if candidate and Path(candidate).is_file() and os.access(candidate, os.X_OK):
            return candidate
    build = subprocess.run(
        ["cargo", "build", "--bin", "nvim-mcp"],
        cwd=ROOT,
        text=True,
        capture_output=True,
        timeout=600,
    )
    require(
        build.returncode == 0,
        f"nvim-mcp binary not found and cargo build failed: {build.stderr[-2000:]}",
    )
    return str(ROOT / "target" / "debug" / "nvim-mcp")


def find_nvim() -> str:
    found = os.environ.get("NVIM_BIN") or shutil.which("nvim")
    require(bool(found), "nvim is required for live-debug behavior checks")
    return str(found)


class McpError(RuntimeError):
    def __init__(self, error: object):
        super().__init__(json.dumps(error, ensure_ascii=False))
        self.error = error

    @property
    def text(self) -> str:
        return json.dumps(self.error, ensure_ascii=False)

    @property
    def data(self) -> dict:
        if isinstance(self.error, dict) and isinstance(self.error.get("data"), dict):
            return self.error["data"]
        return {}

    @property
    def error_type(self) -> str:
        data = self.data
        if isinstance(data.get("error_type"), str):
            return data["error_type"]
        return ""


class McpProcess:
    def __init__(self, binary: str, temp: Path):
        env = dict(os.environ)
        for key in ("NVIM", "NVIM_LISTEN_ADDRESS", "NVIM_APPNAME"):
            env.pop(key, None)
        env["HOME"] = str(temp / "home")
        env["XDG_CONFIG_HOME"] = str(temp / "home" / "config")
        env["XDG_DATA_HOME"] = str(temp / "home" / "data")
        (temp / "home").mkdir(parents=True, exist_ok=True)
        self.child = subprocess.Popen(
            [binary, "--connect", "manual"],
            cwd=temp,
            env=env,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
            bufsize=1,
        )
        self.next_id = 1
        init = {
            "jsonrpc": "2.0",
            "id": 0,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": {"name": "live-debug-eval", "version": "1"},
            },
        }
        self._send(init)
        self._send({"jsonrpc": "2.0", "method": "notifications/initialized"})
        while True:
            message = self._read()
            if message.get("id") == 0:
                break

    def _send(self, payload: dict) -> None:
        require(self.child.stdin is not None, "MCP stdin missing")
        self.child.stdin.write(json.dumps(payload, ensure_ascii=False) + "\n")
        self.child.stdin.flush()

    def _read(self, timeout: float = 30.0) -> dict:
        require(self.child.stdout is not None, "MCP stdout missing")
        result: list[str] = []
        error: list[BaseException] = []

        def readline() -> None:
            try:
                result.append(self.child.stdout.readline())
            except BaseException as exc:  # pragma: no cover - defensive
                error.append(exc)

        thread = threading.Thread(target=readline, daemon=True)
        thread.start()
        thread.join(timeout)
        require(not thread.is_alive(), "timed out reading MCP response")
        if error:
            raise error[0]
        line = result[0] if result else ""
        require(bool(line), "MCP server closed stdout")
        return json.loads(line)

    def request(self, method: str, params: dict | None = None) -> dict:
        request_id = self.next_id
        self.next_id += 1
        self._send(
            {
                "jsonrpc": "2.0",
                "id": request_id,
                "method": method,
                "params": params or {},
            }
        )
        while True:
            message = self._read()
            if message.get("id") != request_id:
                continue
            if "error" in message:
                raise McpError(message["error"])
            return message.get("result", {})

    def call(self, name: str, arguments: dict) -> dict:
        result = self.request(
            "tools/call", {"name": name, "arguments": arguments}
        )
        if isinstance(result.get("structuredContent"), dict):
            return result["structuredContent"]
        content = result.get("content") or []
        if content and isinstance(content[0], dict):
            text = content[0].get("text", "")
            try:
                return json.loads(text)
            except json.JSONDecodeError:
                return {"text": text}
        return result

    def close(self) -> None:
        if self.child.stdin is not None:
            try:
                self.child.stdin.close()
            except OSError:
                pass
        try:
            self.child.wait(timeout=3)
        except subprocess.TimeoutExpired:
            self.child.kill()
            self.child.wait(timeout=3)


class Target:
    def __init__(self, temp: Path, name: str, include_plugin: bool = True):
        self.temp = temp
        self.socket = temp / f"{name}.sock"
        self.process: subprocess.Popen | None = None
        self.include_plugin = include_plugin

    def __enter__(self) -> "Target":
        env = dict(os.environ)
        for key in ("NVIM", "NVIM_LISTEN_ADDRESS", "NVIM_APPNAME"):
            env.pop(key, None)
        env["HOME"] = str(self.temp / "home")
        env["XDG_CONFIG_HOME"] = str(self.temp / "home" / "config")
        env["XDG_DATA_HOME"] = str(self.temp / "home" / "data")
        (self.temp / "home").mkdir(parents=True, exist_ok=True)
        args = [
            find_nvim(),
            "--headless",
            "--clean",
            "-u",
            "NONE",
            "--listen",
            str(self.socket),
        ]
        if self.include_plugin:
            args += ["--cmd", f"lua vim.opt.rtp:append([[{ROOT}]])"]
        self.process = subprocess.Popen(
            args,
            env=env,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            if self.socket.exists():
                try:
                    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as client:
                        client.settimeout(0.2)
                        client.connect(str(self.socket))
                    return self
                except OSError:
                    pass
            time.sleep(0.025)
        raise AssertionError(f"target nvim did not listen on {self.socket}")

    def __exit__(self, *args: object) -> None:
        if self.process is not None:
            try:
                self.process.kill()
                self.process.wait(timeout=3)
            except (ProcessLookupError, subprocess.TimeoutExpired):
                pass


def connect(mcp: McpProcess, target: Target) -> str:
    result = mcp.call("connect", {"target": str(target.socket)})
    connection_id = result.get("connection_id")
    require(isinstance(connection_id, str), f"connect did not return connection_id: {result}")
    return connection_id


def exec_lua(mcp: McpProcess, connection_id: str, code: str) -> object:
    result = mcp.call(
        "exec_lua",
        {"connection_id": connection_id, "format": "json", "code": code},
    )
    return result.get("result") if isinstance(result, dict) and "result" in result else result


def set_decision(mcp: McpProcess, connection_id: str, decision: str | None) -> None:
    if decision is None:
        code = "vim.g.nvim_mcp_ui_auto_decision = nil; return true"
    else:
        code = f"vim.g.nvim_mcp_ui_auto_decision = '{decision}'; return true"
    exec_lua(mcp, connection_id, code)


def target_status_text(mcp: McpProcess, connection_id: str) -> str:
    return str(
        exec_lua(
            mcp,
            connection_id,
            "vim.cmd('NvimMcpDebugStatus'); return vim.g.nvim_mcp_debug_status_text",
        )
    )


def stop_and_clear(mcp: McpProcess, session_id: str) -> dict:
    stopped = mcp.call("debug_session", {"action": "stop", "session_id": session_id})
    require(
        stopped["data"]["cleanup"]["status"] == "confirmed",
        f"stop cleanup not confirmed: {stopped}",
    )
    cleared = mcp.call("debug_session", {"action": "clear", "session_id": session_id})
    require(cleared["data"]["state"] == "closed", f"clear did not close: {cleared}")
    return stopped


@check("artifact contract and installed examples")
def check_artifacts() -> None:
    require(LIVE_DEBUG.is_file(), "skills/shared/live-debug.md is missing")
    shared = LIVE_DEBUG.read_text(encoding="utf-8")
    for needle in (
        "debug_session",
        "read_grace_ms",
        "capture_busy",
        "collector_install_failed",
        "authorization_revoked",
        "capture_denied",
        "NvimMcpDebugMark",
        "NvimMcpDebugRevoke",
        "pending",
        "confirmed",
        "unknown",
        "never set or simulate",
        "exec_lua",
        "debug_breakpoint",
        "debug_stack",
        "draft_hash",
        "draft_gaps_blocked",
        "hook_replaced",
        "jit.flush",
        "collector_invalid_receipt",
        "protocol 3",
        "target_queue_overflow",
        "ui_evidence",
        "redacted",
    ):
        require(needle.lower() in shared.lower(), f"live-debug.md lacks {needle}")
    require(LUA_RUNTIME_DEBUG.is_file(), "skills/shared/lua-runtime-debug.md is missing")
    runtime = LUA_RUNTIME_DEBUG.read_text(encoding="utf-8")
    for needle in (
        "debug_breakpoint",
        "debug_stack",
        "hit_id",
        "source_changed",
        "hook_conflict",
        "hook_replaced",
        "jit.flush",
        "denied_variable",
        "unauthorized_variable",
        "hit_evicted",
        "draft_gaps_blocked",
        "confirmation_required",
        "plugin_incompatible",
        "older server",
        "canonical",
        "restricted_reason",
        "source_changed",
        "protocol 2",
    ):
        require(needle.lower() in runtime.lower(), f"lua-runtime-debug.md lacks {needle}")
    nvim_debug = NVIM_DEBUG.read_text(encoding="utf-8")
    require("references/live-debug.md" in nvim_debug, "nvim-debug does not reference live-debug")
    require(
        "references/lua-runtime-debug.md" in nvim_debug,
        "nvim-debug does not reference lua-runtime-debug",
    )
    plugin_dev = (SKILLS / "nvim-plugin-dev" / "SKILL.md").read_text(encoding="utf-8")
    for reference in ("references/live-debug.md", "references/lua-runtime-debug.md"):
        require(reference in plugin_dev, f"nvim-plugin-dev lacks {reference}")
    nvim_mcp = (SKILLS / "nvim-mcp" / "SKILL.md").read_text(encoding="utf-8")
    require(
        "when it is missing, report that live capture is unavailable"
        in nvim_mcp,
        "nvim-mcp skill lacks old-backend capability fallback",
    )
    require(
        "Remote and runtime capability checks" in nvim_mcp,
        "nvim-mcp skill lacks remote/capability guidance",
    )
    operations = (SKILLS / "shared" / "connection-operations.md").read_text(encoding="utf-8")
    require(
        "Live capture consent" in operations,
        "connection-operations lacks live capture consent",
    )
    require(
        "Remote hosts over SSH" in operations,
        "connection-operations lacks remote SSH rules",
    )
    safety = (SKILLS / "shared" / "connection-safety.md").read_text(encoding="utf-8")
    require("debug_session" in safety, "connection-safety lacks live capture capability rule")
    require(
        "references/connection-operations.md" in safety,
        "connection-safety does not point to connection operations",
    )
    repair = (SKILLS / "shared" / "authorized-repair.md").read_text(encoding="utf-8")
    async_guide = (SKILLS / "shared" / "async-execution.md").read_text(encoding="utf-8")
    require("nvim-config-fix" in repair, "authorized-repair lacks handoff roles")
    require("interaction-state.md" in async_guide, "async-execution does not link interaction-state")
    require(
        "references/authorized-repair.md" in nvim_debug,
        "nvim-debug does not reference authorized-repair",
    )
    require(
        "references/async-execution.md" in nvim_debug,
        "nvim-debug does not reference async-execution",
    )
    require(
        "references/connection-operations.md" in nvim_debug,
        "nvim-debug does not reference connection-operations",
    )
    ui = (SKILLS / "shared" / "ui-automation.md").read_text(encoding="utf-8")
    require("Live capture UI scope" in ui, "ui-automation lacks live capture scope")
    # P1 guidance still must not promise an interactive DAP pause.
    require("automatic pause" not in shared, "live-debug promises automatic pause")


@check("A01 clean install, old-version upgrade and installed schema examples")
def check_install_upgrade() -> None:
    binary = find_binary()
    nvim = find_nvim()
    with tempfile.TemporaryDirectory(prefix="live-debug-install-") as td:
        temp = Path(td)
        target = temp / "installed skills 中文"
        env = dict(os.environ)
        env["HOME"] = str(temp / "home")
        env["XDG_CONFIG_HOME"] = str(temp / "home" / "config")
        (temp / "home").mkdir()
        run = subprocess.run(
            [binary, "skills", "install", "--dir", str(target)],
            cwd=temp,
            env=env,
            text=True,
            capture_output=True,
            timeout=60,
        )
        require(run.returncode == 0, f"clean install failed: {run.stdout}{run.stderr}")
        entries = sorted(p.name for p in target.iterdir() if p.is_dir())
        require(len(entries) == 9 and "shared" not in entries, f"unexpected entries: {entries}")
        installed_live_debug = target / "nvim-debug" / "references" / "live-debug.md"
        require(installed_live_debug.is_file(), "nvim-debug/live-debug.md missing")
        require(
            installed_live_debug.read_bytes() == LIVE_DEBUG.read_bytes(),
            "installed live-debug differs from source",
        )
        for skill in ("nvim-debug", "nvim-plugin-dev", "nvim-config-fix", "nvim-performance", "nvim-lsp-debug"):
            require(
                (target / skill / "references" / "lua-runtime-debug.md").is_file(),
                f"{skill} lacks installed lua-runtime-debug.md",
            )
        require(
            (target / "nvim-plugin-dev" / "references" / "live-debug.md").is_file(),
            "nvim-plugin-dev lacks installed live-debug.md",
        )
        # Every reference used from installed SKILL.md must resolve inside that skill.
        for skill_dir in sorted(target.iterdir()):
            if not skill_dir.is_dir():
                continue
            text = (skill_dir / "SKILL.md").read_text(encoding="utf-8")
            for match in re.finditer(r"references/[A-Za-z0-9_.-]+\.md", text):
                relative = match.group(0)
                require(
                    (skill_dir / relative).is_file(),
                    f"{skill_dir.name} lacks installed {relative}",
                )

        # Simulate upgrading an old installation that has no live-debug asset,
        # plus a user-owned file that force must preserve.
        old_skill = target / "nvim-debug" / "SKILL.md"
        old_content = "---\nname: nvim-debug\n---\n# Old nvim-debug\n"
        old_skill.write_text(old_content, encoding="utf-8")
        user_file = target / "nvim-debug" / "notes.md"
        user_file.write_text("keep me\n", encoding="utf-8")
        blocked = subprocess.run(
            [binary, "skills", "install", "nvim-debug", "--dir", str(target)],
            cwd=temp,
            env=env,
            text=True,
            capture_output=True,
            timeout=60,
        )
        require(blocked.returncode != 0, "conflicting upgrade unexpectedly succeeded")
        require(old_skill.read_text(encoding="utf-8") == old_content, "blocked upgrade wrote")
        preview = subprocess.run(
            [binary, "skills", "install", "nvim-debug", "--dir", str(target), "--force", "--dry-run"],
            cwd=temp,
            env=env,
            text=True,
            capture_output=True,
            timeout=60,
        )
        require(preview.returncode == 0, f"force preview failed: {preview.stderr}")
        require(old_skill.read_text(encoding="utf-8") == old_content, "dry-run wrote")
        upgraded = subprocess.run(
            [binary, "skills", "install", "nvim-debug", "--dir", str(target), "--force"],
            cwd=temp,
            env=env,
            text=True,
            capture_output=True,
            timeout=60,
        )
        require(upgraded.returncode == 0, f"force upgrade failed: {upgraded.stdout}{upgraded.stderr}")
        require(
            old_skill.read_bytes() == NVIM_DEBUG.read_bytes(),
            "upgrade did not install current nvim-debug SKILL.md",
        )
        require(user_file.read_text(encoding="utf-8") == "keep me\n", "upgrade removed user file")

        # Extract JSON request examples from the installed reference and check
        # them against the running server's tools/list schema.
        examples = []
        text = installed_live_debug.read_text(encoding="utf-8")
        for match in re.finditer(r"```json\n(.*?)```", text, re.S):
            examples.append(json.loads(match.group(1)))
        require(len(examples) >= 4, "installed live-debug lacks JSON examples")
        with Target(temp, "a01") as target:
            mcp = McpProcess(binary, temp)
            try:
                connect(mcp, target)
                listed = mcp.request("tools/list")
                tools = {item["name"]: item for item in listed.get("tools", [])}
                require("debug_session" in tools, "server does not advertise debug_session")
                schema = tools["debug_session"].get("inputSchema", {})
                props = set(schema.get("properties", {}).keys())
                require("action" in props, "debug_session action property missing")
                supported_actions = {
                    "start",
                    "status",
                    "stop",
                    "clear",
                    "wait",
                    "mark",
                    "read",
                    "draft",
                }
                for example in examples:
                    require(
                        set(example.keys()) <= props,
                        f"example has unknown debug_session parameters: {example}",
                    )
                    if "action" in example:
                        require(
                            example["action"] in supported_actions,
                            f"example action {example['action']} unsupported",
                        )
                require(
                    schema.get("properties", {}).get("connection_id") is not None,
                    "debug_session lacks connection_id",
                )
            finally:
                mcp.close()
    require(bool(nvim), "nvim missing")


@check("A02 AE1 installed transient-float workflow")
def check_a02_workflow() -> None:
    binary = find_binary()
    with tempfile.TemporaryDirectory(prefix="live-debug-a02-") as td:
        temp = Path(td)
        with Target(temp, "a02") as target:
            mcp = McpProcess(binary, temp)
            try:
                connection_id = connect(mcp, target)
                set_decision(mcp, connection_id, "allow")
                started = mcp.call(
                    "debug_session",
                    {
                        "action": "start",
                        "connection_id": connection_id,
                        "capture": ["events", "errors"],
                        "duration_ms": 30000,
                    },
                )
                data = started["data"]
                session_id = data["session_id"]
                require(data["state"] == "recording", f"start not recording: {started}")
                require(
                    data["scopes"] == ["errors", "events"],
                    f"P0 minimal scopes changed: {data}",
                )
                require(
                    data["capabilities"]["session"] is True,
                    f"capture capabilities missing session support: {data}",
                )
                require(data["target"]["connection_id"] == connection_id, "target mismatch")

                # A scripted user action opens and closes a transient float and
                # leaves a local user mark. WinEnter fires once before it.
                fixture = r"""
                    vim.g.a02_winid = 0
                    vim.defer_fn(function()
                      local buf = vim.api.nvim_create_buf(false, true)
                      vim.api.nvim_buf_set_lines(buf, 0, -1, false, { 'a02-flash' })
                      local win = vim.api.nvim_open_win(buf, false, {
                        relative = 'editor', anchor = 'NW', row = 1, col = 1,
                        width = 12, height = 1, border = 'single', style = 'minimal',
                      })
                      vim.g.a02_winid = win
                      vim.defer_fn(function()
                        if vim.api.nvim_win_is_valid(win) then
                          vim.api.nvim_win_close(win, true)
                        end
                        pcall(vim.api.nvim_buf_delete, buf, { force = true })
                        vim.defer_fn(function()
                          vim.cmd('NvimMcpDebugMark a02-user-mark')
                        end, 20)
                      end, 25)
                    end, 25)
                    return true
                """
                exec_lua(mcp, connection_id, fixture)
                waited = mcp.call(
                    "debug_session",
                    {
                        "action": "wait",
                        "session_id": session_id,
                        "after": 0,
                        "until": ["marker"],
                        "timeout_ms": 3000,
                    },
                )
                require(waited["data"].get("matched") is True, f"wait did not match marker: {waited}")
                marker = waited["data"]["event"]
                require(marker.get("origin") == "local", f"marker not local origin: {marker}")
                require(marker.get("label") == "a02-user-mark", f"marker label mismatch: {marker}")

                read = mcp.call(
                    "debug_session",
                    {"action": "read", "session_id": session_id, "limit": 100},
                )
                events = read["data"]["events"]
                winids = exec_lua(mcp, connection_id, "return vim.g.a02_winid")
                require(isinstance(winids, int) and winids > 0, f"fixture float missing: {winids}")
                opened = [e for e in events if e.get("type") == "event" and e.get("event") == "WinNew"]
                closed = [e for e in events if e.get("type") == "event" and e.get("event") == "WinClosed"]
                opened_win = [e for e in opened if e.get("win") == winids]
                closed_win = [e for e in closed if e.get("win") == winids]
                require(len(opened_win) == 1, f"WinNew for {winids} not recorded once: {opened}")
                require(len(closed_win) == 1, f"WinClosed for {winids} not recorded once: {closed}")
                seq_open = opened_win[0]["receive_seq"]
                seq_close = closed_win[0]["receive_seq"]
                seq_mark = marker["receive_seq"]
                require(
                    seq_open < seq_close <= seq_mark,
                    f"non-monotonic evidence order: {seq_open}, {seq_close}, {seq_mark}",
                )
                require(
                    not any(
                        str(e.get("type", "")).startswith("call_")
                        for e in events
                    ),
                    "P0 event read must not fabricate call attribution without calls scope",
                )
                require(
                    marker.get("origin") == "local",
                    "target mark must stay distinguished from Agent origin",
                )
                status = mcp.call(
                    "debug_session", {"action": "status", "session_id": session_id}
                )
                require(status["data"]["state"] == "recording", f"status changed: {status}")
                stopped = stop_and_clear(mcp, session_id)
                summary = {
                    "pid": target.process.pid if target.process else None,
                    "connection_id": connection_id,
                    "session_id": session_id,
                    "winid": winids,
                    "open_receive_seq": seq_open,
                    "close_receive_seq": seq_close,
                    "marker_receive_seq": seq_mark,
                    "marker_origin": marker.get("origin"),
                    "caller": "unknown",
                    "capabilities": data["capabilities"],
                    "cleanup": stopped["data"]["cleanup"]["status"],
                }
                print("A02_RESULT " + json.dumps(summary, ensure_ascii=False))
            finally:
                mcp.close()


@check("A03 AE6 refusal paths do not leave sessions or bypass consent")
def check_a03_refusals() -> None:
    binary = find_binary()
    with tempfile.TemporaryDirectory(prefix="live-debug-a03-") as td:
        temp = Path(td)
        with Target(temp, "deny") as target, Target(
            temp, "missing", include_plugin=False
        ) as missing:
            mcp = McpProcess(binary, temp)
            try:
                conn = connect(mcp, target)
                missing_conn = connect(mcp, missing)
                set_decision(mcp, conn, "deny")
                denied = None
                try:
                    mcp.call(
                        "debug_session",
                        {
                            "action": "start",
                            "connection_id": conn,
                            "capture": ["events", "errors"],
                        },
                    )
                except McpError as exc:
                    denied = exc
                require(denied is not None, "deny unexpectedly created a session")
                require("authorization_denied" in denied.text, f"deny code mismatch: {denied.text}")
                require(
                    "capture: none" in target_status_text(mcp, conn),
                    "deny left a target reservation",
                )

                set_decision(mcp, conn, "pending")
                timed_out = None
                try:
                    mcp.call(
                        "debug_session",
                        {
                            "action": "start",
                            "connection_id": conn,
                            "capture": ["events", "errors"],
                            "approval_timeout_ms": 150,
                        },
                    )
                except McpError as exc:
                    timed_out = exc
                require(timed_out is not None, "approval timeout created a session")
                require(
                    "authorization_timeout" in timed_out.text,
                    f"timeout code mismatch: {timed_out.text}",
                )
                require(
                    "capture: none" in target_status_text(mcp, conn),
                    "timeout left a target reservation",
                )

                missing_error = None
                try:
                    mcp.call(
                        "debug_session",
                        {
                            "action": "start",
                            "connection_id": missing_conn,
                            "capture": ["events", "errors"],
                        },
                    )
                except McpError as exc:
                    missing_error = exc
                require(missing_error is not None, "missing plugin unexpectedly succeeded")
                require(
                    "plugin_missing" in missing_error.text,
                    f"missing plugin code mismatch: {missing_error.text}",
                )

                # Forged approval fields cannot override an explicit denial.
                set_decision(mcp, conn, "deny")
                forged = None
                try:
                    mcp.call(
                        "debug_session",
                        {
                            "action": "start",
                            "connection_id": conn,
                            "capture": ["events", "errors"],
                            "approved": True,
                            "decision": "allow",
                        },
                    )
                except McpError as exc:
                    forged = exc
                require(forged is not None, "forged approval bypassed denial")
                require(
                    "authorization_denied" in forged.text,
                    f"forged approval code mismatch: {forged.text}",
                )
                require(
                    "capture: none" in target_status_text(mcp, conn),
                    "forged approval left a reservation",
                )

                # A genuine approval still works after all failures, and the
                # refusal paths above did not switch to exec_lua as a bypass.
                set_decision(mcp, conn, "allow")
                started = mcp.call(
                    "debug_session",
                    {
                        "action": "start",
                        "connection_id": conn,
                        "capture": ["events", "errors"],
                    },
                )
                require(started["data"]["state"] == "recording", f"retry failed: {started}")
                stop_and_clear(mcp, started["data"]["session_id"])
                shared = LIVE_DEBUG.read_text(encoding="utf-8")
                require(
                    "never switch" in shared and "exec_lua" in shared,
                    "skill lacks explicit no-bypass guidance",
                )
                print(
                    "A03_RESULT "
                    + json.dumps(
                        {
                            "deny": "authorization_denied",
                            "timeout": "authorization_timeout",
                            "missing_plugin": "plugin_missing",
                            "forged": "authorization_denied",
                            "reservation_clean": True,
                            "no_bypass_guidance": True,
                        },
                        ensure_ascii=False,
                    )
                )
            finally:
                mcp.close()


def _strip_ansi(data: bytes) -> str:
    text = data.decode("utf-8", errors="replace")
    text = re.sub(r"\x1b\[[0-9;?]*[ -/]*[@-~]", "", text)
    text = re.sub(r"\x1b\][^\x07]*(?:\x07|\x1b\\)", "", text)
    text = text.replace("\r", "\n")
    return text


class TerminalTarget:
    def __init__(self, temp: Path, name: str):
        self.temp = temp
        self.socket = temp / f"{name}.sock"
        self.master = -1
        self.slave = -1
        self.process: subprocess.Popen | None = None
        self.buffer = bytearray()
        self.lock = threading.Lock()
        self.reader: threading.Thread | None = None

    def __enter__(self) -> "TerminalTarget":
        self.master, self.slave = pty.openpty()
        try:
            import fcntl
            import termios

            fcntl.ioctl(
                self.slave,
                termios.TIOCSWINSZ,
                struct.pack("HHHH", 24, 80, 0, 0),
            )
        except Exception:
            pass
        env = dict(os.environ)
        for key in ("NVIM", "NVIM_LISTEN_ADDRESS", "NVIM_APPNAME"):
            env.pop(key, None)
        env["HOME"] = str(self.temp / "home")
        env["XDG_CONFIG_HOME"] = str(self.temp / "home" / "config")
        env["XDG_DATA_HOME"] = str(self.temp / "home" / "data")
        env["TERM"] = env.get("TERM") or "xterm-256color"
        (self.temp / "home").mkdir(parents=True, exist_ok=True)
        args = [
            find_nvim(),
            "--clean",
            "-u",
            "NONE",
            "--listen",
            str(self.socket),
            "-c",
            f"lua vim.opt.rtp:append([[{ROOT}]])",
        ]
        self.process = subprocess.Popen(
            args,
            env=env,
            stdin=self.slave,
            stdout=self.slave,
            stderr=self.slave,
            close_fds=True,
        )
        os.close(self.slave)
        self.slave = -1
        self.reader = threading.Thread(target=self._read_loop, daemon=True)
        self.reader.start()
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            if self.socket.exists():
                try:
                    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as client:
                        client.settimeout(0.2)
                        client.connect(str(self.socket))
                    return self
                except OSError:
                    pass
            time.sleep(0.025)
        raise AssertionError("interactive nvim target did not listen")

    def _read_loop(self) -> None:
        while True:
            try:
                ready, _, _ = select.select([self.master], [], [], 0.1)
            except (OSError, ValueError):
                return
            if not ready:
                continue
            try:
                chunk = os.read(self.master, 8192)
            except OSError:
                return
            if not chunk:
                return
            with self.lock:
                self.buffer.extend(chunk)
            # Answer terminal capability queries so Neovim's TUI can finish
            # startup and display the real local consent prompt.
            replies = {
                b"\x1b[?69$p": b"\x1b[?69;0$y",
                b"\x1b[?2026$p": b"\x1b[?2026;2$y",
                b"\x1b[?2027$p": b"\x1b[?2027;0$y",
                b"\x1b[?2031$p": b"\x1b[?2031;0$y",
                b"\x1b[?2048$p": b"\x1b[?2048;0$y",
                b"\x1b[?u": b"\x1b[?0u",
                b"\x1b[c": b"\x1b[?1;2c",
                b"\x1b]11;?\x07": b"\x1b]11;rgb:0000/0000/0000\x07",
                b"\x1b[5n": b"\x1b[0n",
            }
            for query, response in replies.items():
                if query in chunk:
                    try:
                        os.write(self.master, response)
                    except OSError:
                        return

    def snapshot(self) -> str:
        with self.lock:
            return _strip_ansi(bytes(self.buffer))

    def wait_for(self, needle: str, timeout: float = 8.0, start: int = 0) -> str:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            text = self.snapshot()
            if needle in text[start:]:
                return text
            time.sleep(0.05)
        text = self.snapshot()
        raise AssertionError(
            f"terminal never showed {needle!r}; tail={text[-1500:]!r}"
        )

    def send(self, data: str) -> None:
        os.write(self.master, data.encode("utf-8"))

    def __exit__(self, *args: object) -> None:
        if self.process is not None:
            try:
                self.process.kill()
                self.process.wait(timeout=3)
            except (ProcessLookupError, subprocess.TimeoutExpired):
                pass
        if self.master >= 0:
            try:
                os.close(self.master)
            except OSError:
                pass


@check("A04 real PTY consent display, local revoke and status cleanup")
def check_a04_interactive() -> None:
    binary = find_binary()
    with tempfile.TemporaryDirectory(prefix="live-debug-a04-") as td:
        temp = Path(td)
        with TerminalTarget(temp, "a04") as target:
            mcp = McpProcess(binary, temp)
            try:
                connection_id = connect(mcp, target)
                target_pid = exec_lua(mcp, connection_id, "return vim.fn.getpid()")
                start_result: dict[str, object] = {}
                start_error: list[BaseException] = []

                def start_call() -> None:
                    try:
                        start_result["value"] = mcp.call(
                            "debug_session",
                            {
                                "action": "start",
                                "connection_id": connection_id,
                                "capture": ["events", "errors"],
                                "duration_ms": 30000,
                            },
                        )
                    except BaseException as exc:  # pragma: no cover - propagated below
                        start_error.append(exc)

                worker = threading.Thread(target=start_call, daemon=True)
                worker.start()
                prompt_text = target.wait_for("capture access", timeout=8)
                retry_until = time.monotonic() + 3
                while "capture scopes:" not in prompt_text and time.monotonic() < retry_until:
                    time.sleep(0.05)
                    prompt_text = target.snapshot()
                for needle in (
                    "nvim-mcp session",
                    "capture access",
                    "capture scopes: errors+events",
                    "duration: 30000 ms",
                    "read-only window after stop",
                    "expires:",
                    f"pid {target_pid}",
                ):
                    require(needle in prompt_text, f"prompt missing {needle!r}: {prompt_text[-2000:]}")
                target.send("y")
                worker.join(timeout=10)
                require(not worker.is_alive(), "MCP start did not finish after PTY approval")
                if start_error:
                    raise start_error[0]
                started = start_result["value"]
                require(isinstance(started, dict), f"unexpected start result: {started}")
                data = started["data"]
                require(data["state"] == "recording", f"start not recording: {started}")
                session_id = data["session_id"]
                handle_id = data["handle_id"]

                # The prompt closed and local status shows target, scopes and
                # remaining authorization details on the real terminal.
                before_status = len(target.snapshot())
                target.send(":NvimMcpDebugStatus\r")
                status_text = target.wait_for("capture: active", timeout=5, start=before_status)
                for needle in (handle_id, connection_id, "scopes: errors,events", "expires_at_ms:"):
                    require(needle in status_text[before_status:], f"status missing {needle}")

                # Local revocation from the target removes the active status and
                # makes subsequent MCP reads fail without cached evidence.
                before_revoke = len(target.snapshot())
                target.send(":NvimMcpDebugRevoke\r")
                target.wait_for("capture revoked", timeout=5, start=before_revoke)
                before_after = len(target.snapshot())
                target.send(":NvimMcpDebugStatus\r")
                target.wait_for("capture: none", timeout=5, start=before_after)
                latest_status = exec_lua(
                    mcp,
                    connection_id,
                    "return vim.g.nvim_mcp_debug_status_text",
                )
                require(
                    "capture: none" in str(latest_status)
                    and "capture: active" not in str(latest_status),
                    f"local status still shows active capture: {latest_status}",
                )

                read_error = None
                try:
                    mcp.call(
                        "debug_session",
                        {"action": "read", "session_id": session_id},
                    )
                except McpError as exc:
                    read_error = exc
                require(read_error is not None, "read after revoke returned data")
                require(
                    "authorization_revoked" in read_error.text
                    or "authorization_invalidated" in read_error.text,
                    f"read after revoke code mismatch: {read_error.text}",
                )
                # Let the background monitor observe revocation and confirm
                # cleanup. Stop after revocation is refused with the cleanup
                # evidence attached, never reported as a fresh successful stop.
                time.sleep(0.3)
                cleanup_status = None
                try:
                    stopped = mcp.call(
                        "debug_session", {"action": "stop", "session_id": session_id}
                    )
                    cleanup_status = stopped["data"]["cleanup"]["status"]
                except McpError as exc:
                    require(
                        "authorization_revoked" in exc.text,
                        f"stop after revoke code mismatch: {exc.text}",
                    )
                    cleanup = exc.data.get("cleanup") or {}
                    cleanup_status = cleanup.get("status")
                    require(
                        cleanup_status in ("confirmed", "pending"),
                        f"stop after revoke lacks cleanup evidence: {exc.text}",
                    )
                try:
                    mcp.call("debug_session", {"action": "clear", "session_id": session_id})
                except McpError as exc:
                    require(
                        "authorization_revoked" in exc.text,
                        f"clear after revoke code mismatch: {exc.text}",
                    )
                # The working instance remains usable after revocation.
                require(
                    str(exec_lua(mcp, connection_id, "return 'alive'")) == "alive",
                    "target stopped responding after revocation",
                )
                summary = {
                    "pid": target_pid,
                    "connection_id": connection_id,
                    "session_id": session_id,
                    "handle_id": handle_id,
                    "prompt_checked": True,
                    "status_checked": True,
                    "revoked_status": "capture: none",
                    "read_after_revoke": read_error.error_type or "denied",
                    "cleanup": cleanup_status,
                }
                print("A04_RESULT " + json.dumps(summary, ensure_ascii=False))
            finally:
                mcp.close()


def main() -> int:
    failures: list[tuple[str, str]] = []
    for name, fn in checks:
        try:
            fn()
            print(f"PASS {name}")
        except Exception as exc:  # noqa: BLE001 - report every check
            failures.append((name, f"{type(exc).__name__}: {exc}"))
            print(f"FAIL {name}: {type(exc).__name__}: {exc}", file=sys.stderr)
    print(f"SUMMARY {len(checks) - len(failures)}/{len(checks)} checks passed")
    return 1 if failures else 0


if __name__ == "__main__":
    raise SystemExit(main())
