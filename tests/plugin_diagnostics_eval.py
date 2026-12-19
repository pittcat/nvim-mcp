#!/usr/bin/env python3
"""Deterministic checks for plugin-state diagnostics and installed examples.

Runs the installed skill's explicit-JSON examples against disposable Neovim
instances with an isolated Lua fixture. It verifies the documented example
shape, two-instance separation, unloaded-module safety, field whitelisting and
absence of simulated credentials. It is not a substitute for an independent
Agent blind evaluation.
"""

from __future__ import annotations

import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SKILLS = ROOT / "skills"
NVIM_DEBUG = SKILLS / "nvim-debug" / "SKILL.md"
PLUGIN_STATE = SKILLS / "nvim-debug" / "references" / "plugin-state.md"
CONNECTION_SAFETY = SKILLS / "shared" / "connection-safety.md"
CONNECTION_OPERATIONS = SKILLS / "shared" / "connection-operations.md"
SYMPTOMS = SKILLS / "nvim-debug" / "references" / "symptoms.md"

sys.path.insert(0, str(Path(__file__).resolve().parent))
import live_debug_eval as live  # noqa: E402

checks: list[tuple[str, object]] = []


def check(name: str):
    def decorator(fn):
        checks.append((name, fn))
        return fn

    return decorator


def require(condition: bool, message: str) -> None:
    if not condition:
        raise AssertionError(message)


def install_skill(binary: str, temp: Path) -> Path:
    target = temp / "installed skill 中文"
    env = dict(os.environ)
    env["HOME"] = str(temp / "install-home")
    env["XDG_CONFIG_HOME"] = str(temp / "install-home" / "config")
    (temp / "install-home").mkdir(parents=True, exist_ok=True)
    run = subprocess.run(
        [binary, "skills", "install", "nvim-debug", "--dir", str(target)],
        cwd=temp,
        env=env,
        text=True,
        capture_output=True,
        timeout=60,
    )
    require(run.returncode == 0, f"install failed: {run.stdout}{run.stderr}")
    return target / "nvim-debug"


def json_examples(text: str) -> list[dict]:
    examples = []
    for block in text.split("```json\n")[1:]:
        body, _, _ = block.partition("```")
        examples.append(json.loads(body))
    return examples


def example_arguments(text: str, tool: str) -> dict:
    for example in json_examples(text):
        if example.get("name") == tool:
            return example["arguments"]
    raise AssertionError(f"plugin-state lacks a {tool} example")


class FixtureTarget:
    def __init__(self, work: Path, name: str, fixture: str):
        self.work = work
        self.name = name
        self.fixture = fixture
        self.socket = work / f"{name}.sock"
        self.process: subprocess.Popen | None = None

    def __enter__(self) -> "FixtureTarget":
        env = dict(os.environ)
        for key in ("NVIM", "NVIM_LISTEN_ADDRESS", "NVIM_APPNAME"):
            env.pop(key, None)
        env["HOME"] = str(self.work / "home")
        env["XDG_CONFIG_HOME"] = str(self.work / "home" / "config")
        env["XDG_DATA_HOME"] = str(self.work / "home" / "data")
        (self.work / "home").mkdir(parents=True, exist_ok=True)
        self.work.mkdir(parents=True, exist_ok=True)
        fixture_path = self.work / f"{self.name}-fixture.lua"
        fixture_path.write_text(self.fixture, encoding="utf-8")
        args = [
            live.find_nvim(),
            "--headless",
            "--clean",
            "-u",
            "NONE",
            "--listen",
            str(self.socket),
            "--cmd",
            f"lua dofile([[{fixture_path}]])",
        ]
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
        raise AssertionError(f"fixture nvim did not listen on {self.socket}")

    def __exit__(self, *args: object) -> None:
        if self.process is not None:
            try:
                self.process.kill()
                self.process.wait(timeout=3)
            except (ProcessLookupError, subprocess.TimeoutExpired):
                pass


def call_exec(mcp: live.McpProcess, connection_id: str, code: str) -> dict:
    return mcp.call(
        "exec_lua",
        {
            "connection_id": connection_id,
            "code": code,
            "format": "json",
            "timeout_ms": 10000,
        },
    )


def result_of(response: dict) -> object:
    if isinstance(response, dict) and "result" in response:
        return response["result"]
    return response


LOADED_FIXTURE = """
vim.g.demo_default_backend = %s
vim.g.demo_override_backend = %s
vim.g.demo_cache_backend = %s
vim.g.demo_health_calls = 0
package.loaded['demo_plugin'] = {
  config = {
    backend = %s,
    api_key = %s,
    credentials = { token = %s },
  },
  dependencies = { ok = %s },
  health = function()
    vim.g.demo_health_calls = vim.g.demo_health_calls + 1
    return {
      backend = %s,
      dependency_ok = %s,
      api_key = %s,
      credentials = { token = %s },
    }
  end,
}
vim.api.nvim_echo({{ %s, 'ErrorMsg' }}, true, {})
"""

UNLOADED_FIXTURE = """
vim.g.demo_load_count = 0
package.preload['demo_plugin'] = function()
  vim.g.demo_load_count = vim.g.demo_load_count + 1
  return {
    health = function()
      vim.g.demo_health_calls = (vim.g.demo_health_calls or 0) + 1
      return { backend = 'loaded', dependency_ok = true }
    end,
  }
end
vim.g.demo_health_calls = 0
"""

ASYNC_FIXTURE = """
local state = { starts = 0, completed = false, callback_ok = nil, applied = false }
local M = {}
function M.update(opts)
  state.starts = state.starts + 1
  state.applied = true
  vim.defer_fn(function()
    state.completed = true
    state.callback_ok = true
    if opts and opts.on_done then opts.on_done(nil) end
  end, 150)
  return { started = true }
end
_G.demo_async = M
_G.demo_async_state = function()
  return {
    starts = state.starts,
    completed = state.completed,
    callback_ok = state.callback_ok,
    applied = state.applied,
  }
end
"""


def lua_string(value: str) -> str:
    return json.dumps(value)


def monitored_exec(
    mcp: live.McpProcess,
    connection_id: str,
    code: str,
    timeout_ms: int,
    interaction: str = "observe",
    format_name: str | None = "json",
) -> dict:
    arguments: dict[str, object] = {
        "connection_id": connection_id,
        "code": code,
        "timeout_ms": timeout_ms,
        "interaction": interaction,
    }
    if format_name is not None:
        arguments["format"] = format_name
    return mcp.call("exec_lua", arguments)


@check("artifact contract, size budget and installed examples")
def check_artifacts() -> None:
    for path in (NVIM_DEBUG, SYMPTOMS, PLUGIN_STATE, CONNECTION_SAFETY, CONNECTION_OPERATIONS):
        require(path.is_file(), f"missing skill source file {path}")
    skill_md = NVIM_DEBUG.read_text(encoding="utf-8")
    lines = len(skill_md.splitlines())
    require(80 <= lines <= 120, f"nvim-debug SKILL.md has {lines} lines, expected 80-120")
    required = [NVIM_DEBUG, CONNECTION_SAFETY, SYMPTOMS, PLUGIN_STATE, CONNECTION_OPERATIONS]
    total = sum(path.stat().st_size for path in required)
    require(total < 36423, f"static diagnostic required files total {total} bytes >= 36423")
    for needle in (
        "observed",
        "inferred",
        "unknown",
        "load_if_needed",
        "Default",
        "User override",
        "Runtime cache",
        "Effective backend",
        "authorized-repair.md",
    ):
        require(
            needle.lower() in PLUGIN_STATE.read_text(encoding="utf-8").lower(),
            f"plugin-state lacks {needle}",
        )
    for needle in (
        "references/connection-safety.md",
        "references/symptoms.md",
        "references/plugin-state.md",
        "references/connection-operations.md",
        "references/interaction-state.md",
        "references/live-debug.md",
        "references/lua-runtime-debug.md",
        "references/ui-automation.md",
        "references/authorized-repair.md",
        "references/async-execution.md",
    ):
        require(needle in skill_md, f"nvim-debug SKILL.md lacks {needle}")

    binary = live.find_binary()
    with tempfile.TemporaryDirectory(prefix="pd-art-") as td:
        temp = Path(td)
        skill_dir = install_skill(binary, temp)
        for relative in (
            "SKILL.md",
            "references/symptoms.md",
            "references/plugin-state.md",
            "references/connection-safety.md",
            "references/connection-operations.md",
            "references/authorized-repair.md",
            "references/async-execution.md",
            "references/interaction-state.md",
        ):
            require((skill_dir / relative).is_file(), f"installed nvim-debug lacks {relative}")
        installed_state = (skill_dir / "references" / "plugin-state.md").read_text(encoding="utf-8")
        exec_example = example_arguments(installed_state, "exec_lua")
        require(exec_example["format"] == "json", "plugin-state example must set explicit format json")
        require(
            isinstance(exec_example["timeout_ms"], int) and 0 < exec_example["timeout_ms"] <= 600000,
            "plugin-state example must set a finite timeout_ms",
        )
        require("interaction" not in exec_example or exec_example["interaction"] in ("observe", "auto_dismiss"), "bad interaction")
        messages_example = example_arguments(installed_state, "debug_get_messages")
        require("connection_id" in messages_example and "limit" in messages_example, "message example fields")

        work = temp / "w"
        with FixtureTarget(work, "a", UNLOADED_FIXTURE) as target:
            mcp = live.McpProcess(binary, work)
            try:
                live.connect(mcp, target)
                listed = mcp.request("tools/list")
                tools = {item["name"]: item for item in listed.get("tools", [])}
                for tool, arguments in (
                    ("exec_lua", exec_example),
                    ("debug_get_messages", messages_example),
                ):
                    schema = tools[tool].get("inputSchema", {})
                    properties = set(schema.get("properties", {}).keys())
                    require(
                        set(arguments.keys()) <= properties,
                        f"example for {tool} has unknown fields: {set(arguments.keys()) - properties}",
                    )
            finally:
                mcp.close()


@check("AE1 two instances return distinct backend evidence and no credentials")
def check_two_instances() -> None:
    binary = live.find_binary()
    with tempfile.TemporaryDirectory(prefix="pd-two-") as td:
        temp = Path(td)
        installed_state = PLUGIN_STATE.read_text(encoding="utf-8")
        exec_example = example_arguments(installed_state, "exec_lua")
        messages_example = example_arguments(installed_state, "debug_get_messages")
        code = exec_example["code"]
        secret_a = "SECRET-TOKEN-A"
        secret_b = "SECRET-TOKEN-B"
        fixture_a = LOADED_FIXTURE % (
            lua_string("s2t-default"),
            lua_string("user-override"),
            lua_string("cached-override"),
            lua_string("cached-override"),
            lua_string(secret_a),
            lua_string(secret_a),
            "false",
            lua_string("s2t-default"),
            "false",
            lua_string(secret_a),
            lua_string(secret_a),
            lua_string("demo_plugin: backend_not_go (default=s2t-default override=user-override)"),
        )
        fixture_b = LOADED_FIXTURE % (
            lua_string("other-default"),
            lua_string("other-override"),
            lua_string("other-cache"),
            lua_string("other-cache"),
            lua_string(secret_b),
            lua_string(secret_b),
            "true",
            lua_string("other-effective"),
            "true",
            lua_string(secret_b),
            lua_string(secret_b),
            lua_string("demo_plugin: backend_not_go (default=other-default override=other-override)"),
        )
        results: dict[str, object] = {}
        for name, fixture, expected_backend, expected_dep, secret in (
            ("a", fixture_a, "s2t-default", False, secret_a),
            ("b", fixture_b, "other-effective", True, secret_b),
        ):
            work = temp / name
            with FixtureTarget(work, name, fixture) as target:
                mcp = live.McpProcess(binary, work)
                try:
                    connection_id = live.connect(mcp, target)
                    messages_args = dict(messages_example)
                    messages_args["connection_id"] = connection_id
                    messages = mcp.call("debug_get_messages", messages_args)
                    messages_text = json.dumps(messages, ensure_ascii=False)
                    require(
                        "backend_not_go" in messages_text,
                        f"raw message missing for {name}: {messages_text}",
                    )
                    require(secret not in messages_text, f"credential leaked in messages for {name}")

                    args = dict(exec_example)
                    args["connection_id"] = connection_id
                    response = mcp.call("exec_lua", args)
                    require(
                        "result_format" not in response and "fallback_reason" not in response,
                        f"native JSON result should not carry fallback metadata: {response}",
                    )
                    value = result_of(response)
                    require(isinstance(value, dict), f"example result not an object: {value}")
                    require(value.get("observed") is True, f"example did not observe state: {value}")
                    require(value.get("backend") == expected_backend, f"backend mismatch for {name}: {value}")
                    require(value.get("dependency_ok") is expected_dep, f"dependency mismatch for {name}: {value}")
                    require(set(value.keys()) == {"observed", "backend", "dependency_ok"}, f"whitelist leaked fields: {value}")
                    text = json.dumps(response, ensure_ascii=False)
                    require(secret not in text, f"credential leaked in probe output for {name}")
                    state = call_exec(
                        mcp,
                        connection_id,
                        "return { default = vim.g.demo_default_backend, override = vim.g.demo_override_backend, cache = vim.g.demo_cache_backend, health_calls = vim.g.demo_health_calls }",
                    )
                    state = result_of(state)
                    require(isinstance(state, dict), f"state query failed: {state}")
                    require(state.get("health_calls") == 1, f"health getter expected once: {state}")
                    results[name] = {
                        "connection_id": connection_id,
                        "backend": value["backend"],
                        "dependency_ok": value["dependency_ok"],
                        "layers": state,
                    }
                finally:
                    mcp.close()
        require(
            results["a"]["connection_id"] != results["b"]["connection_id"],
            "two instances shared a connection_id",
        )
        require(results["a"]["backend"] != results["b"]["backend"], "two instances returned the same backend")
        require(
            results["a"]["layers"]["default"] != results["a"]["layers"]["override"]
            and results["a"]["layers"]["override"] != results["a"]["layers"]["cache"],
            f"fixture layers are not distinct: {results['a']}",
        )
        print("PLUGIN_DIAGNOSTICS_TWO " + json.dumps(results, ensure_ascii=False))


@check("unloaded module stays unloaded and getter count unchanged")
def check_unloaded_module() -> None:
    binary = live.find_binary()
    with tempfile.TemporaryDirectory(prefix="pd-un-") as td:
        temp = Path(td)
        exec_example = example_arguments(PLUGIN_STATE.read_text(encoding="utf-8"), "exec_lua")
        work = temp / "u"
        with FixtureTarget(work, "u", UNLOADED_FIXTURE) as target:
            mcp = live.McpProcess(binary, work)
            try:
                connection_id = live.connect(mcp, target)
                args = dict(exec_example)
                args["connection_id"] = connection_id
                response = mcp.call("exec_lua", args)
                value = result_of(response)
                require(isinstance(value, dict), f"unloaded probe result: {value}")
                require(value.get("observed") is False, f"unloaded module reported observed: {value}")
                require(value.get("state") == "unknown", f"unloaded state not unknown: {value}")
                require(value.get("reason") == "module_not_loaded", f"unloaded reason: {value}")
                state = result_of(
                    call_exec(
                        mcp,
                        connection_id,
                        "return { load_count = vim.g.demo_load_count, health_calls = vim.g.demo_health_calls, loaded = package.loaded['demo_plugin'] ~= nil }",
                    )
                )
                require(state["load_count"] == 0, f"unloaded probe loaded module: {state}")
                require(state["health_calls"] == 0, f"unloaded probe called getter: {state}")
                require(state["loaded"] is False, f"module became loaded: {state}")
                print("PLUGIN_DIAGNOSTICS_UNLOADED " + json.dumps(state, ensure_ascii=False))
            finally:
                mcp.close()


@check("AE4 async callback completion, outer deadline and single launch")
def check_async_callback() -> None:
    binary = live.find_binary()
    with tempfile.TemporaryDirectory(prefix="pd-async-") as td:
        temp = Path(td)
        async_doc = (SKILLS / "shared" / "async-execution.md").read_text(encoding="utf-8")
        for needle in ("vim.wait", "execution_status", "never resend", "callback"):
            require(needle in async_doc, f"async-execution lacks {needle}")

        # Early Lua return: background work is still running, and a later
        # callback completes the same single launch.
        work = temp / "e"
        with FixtureTarget(work, "e", ASYNC_FIXTURE) as target:
            mcp = live.McpProcess(binary, work)
            try:
                connection_id = live.connect(mcp, target)
                code = (
                    "local done, err = false, nil\n"
                    "local handle = demo_async.update({ on_done = function(e) err = e; done = true end })\n"
                    "local completed = vim.wait(40, function() return done end, 10)\n"
                    "return {\n"
                    "  started = handle ~= nil and handle.started == true,\n"
                    "  completed = completed,\n"
                    "  callback_ok = completed and err == nil,\n"
                    "}\n"
                )
                response = monitored_exec(mcp, connection_id, code, 2000)
                require(response.get("status") == "succeeded", f"early return failed: {response}")
                value = result_of(response)
                require(value["started"] is True, f"optional launch failed: {value}")
                require(value["completed"] is False, f"callback finished too early: {value}")
                immediate = result_of(call_exec(mcp, connection_id, "return _G.demo_async_state()"))
                require(immediate["starts"] == 1, f"launch count changed: {immediate}")
                require(immediate["completed"] is False, f"background finished too early: {immediate}")
                time.sleep(0.3)
                later = result_of(call_exec(mcp, connection_id, "return _G.demo_async_state()"))
                require(later["starts"] == 1, f"callback relaunched work: {later}")
                require(later["completed"] is True and later["callback_ok"] is True, f"callback state: {later}")
                print(
                    "PLUGIN_DIAGNOSTICS_ASYNC_EARLY "
                    + json.dumps({"early": value, "later": later}, ensure_ascii=False)
                )
            finally:
                mcp.close()

        # Outer deadline first: result is unknown; a late callback still
        # belongs to the single original launch and never triggers a resend.
        work = temp / "t"
        with FixtureTarget(work, "t", ASYNC_FIXTURE) as target:
            mcp = live.McpProcess(binary, work)
            try:
                connection_id = live.connect(mcp, target)
                code = (
                    "local done, err = false, nil\n"
                    "local handle = demo_async.update({ on_done = function(e) err = e; done = true end })\n"
                    "local completed = vim.wait(4000, function() return done end, 20)\n"
                    "return {\n"
                    "  started = handle ~= nil and handle.started == true,\n"
                    "  completed = completed,\n"
                    "  callback_ok = completed and err == nil,\n"
                    "}\n"
                )
                response = monitored_exec(mcp, connection_id, code, 100)
                require(response.get("status") == "result_unknown", f"outer deadline did not become unknown: {response}")
                require("result" not in response, f"unknown result leaked a value: {response}")
                execution_id = response["execution_id"]
                time.sleep(0.4)
                later = result_of(call_exec(mcp, connection_id, "return _G.demo_async_state()"))
                require(later["starts"] == 1, f"late callback relaunched work: {later}")
                require(
                    later["completed"] is True and later["callback_ok"] is True,
                    f"late callback did not complete original launch: {later}",
                )
                snapshot = mcp.call(
                    "execution_status",
                    {"connection_id": connection_id, "execution_id": execution_id},
                )
                require(snapshot.get("status") == "result_unknown", f"status changed after late callback: {snapshot}")
                require("result" not in snapshot, f"late callback leaked into unknown record: {snapshot}")
                print(
                    "PLUGIN_DIAGNOSTICS_ASYNC_TIMEOUT "
                    + json.dumps(
                        {"deadline": response["status"], "later": later, "starts": later["starts"]},
                        ensure_ascii=False,
                    )
                )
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
