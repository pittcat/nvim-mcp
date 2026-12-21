#!/usr/bin/env python3
"""Deterministic and human-gated acceptance checks for plan 02 reduction.

Supports:
  python3 tests/accept_reduction.py --all --json
  python3 tests/accept_reduction.py --suite deterministic --json
  python3 tests/accept_reduction.py --case R11 --json

Exit codes: 0 all selected PASS, 1 failure, 2 argument error, 3 blocked/missing.
R24 (real Agent end-to-end and authorized historical defect) is reported
BLOCKED here because it needs independent real-Agent runs and an authorized
historical repository sample; no simulated trajectory counts as evidence.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(Path(__file__).resolve().parent))
import live_debug_eval as live  # noqa: E402

CASES = [f"R{i:02d}" for i in range(1, 25)]
REAL_AGENT_CASES = {"R24"}
FIXTURES = ROOT / "tests" / "fixtures" / "reduction"
PICKER = FIXTURES / "picker"
MINI_TEST = ROOT / "src" / "testdata" / "debug" / "plugins" / "mini-test-v018"
WAIT_DONE = (
    "vim.g.reduction_picker_done ~= nil "
    "and vim.g.reduction_picker_done.round == 1 "
    "and vim.g.reduction_picker_done.callback_done == true"
)
FLOAT_COUNT_LUA = (
    "(function() local n=0; for _,w in ipairs(vim.api.nvim_list_wins()) do "
    "local cfg=vim.api.nvim_win_get_config(w); "
    "if cfg.relative ~= '' and vim.bo[vim.api.nvim_win_get_buf(w)].filetype == 'reduction_picker' then n=n+1 end "
    "end; return n end)()"
)
ASYNC_ERROR_LUA = (
    "(function() local e = vim.g.reduction_picker_last_error; "
    "if not e then return 'none' end; "
    "if e:find('Invalid window id', 1, true) then return 'exception:Invalid window id' end; "
    "if e:find('Invalid buffer id', 1, true) then return 'exception:Invalid buffer id' end; "
    "return 'exception:other' end)()"
)


class CaseBlocked(RuntimeError):
    pass


class CaseFailed(AssertionError):
    pass


def require(condition: bool, message: str) -> None:
    if not condition:
        raise CaseFailed(message)


def binary() -> str:
    return live.find_binary()


def sha256_text(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def sha256_file(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def tree_digest(root: Path) -> str:
    digest = hashlib.sha256()
    for path in sorted(root.rglob("*")):
        if path.is_file():
            digest.update(str(path.relative_to(root)).encode())
            digest.update(b"\0")
            digest.update(path.read_bytes())
    return digest.hexdigest()


def data_of(result: dict) -> dict:
    if isinstance(result, dict) and isinstance(result.get("data"), dict) and "target" in result:
        return result["data"]
    return result


def call_data(mcp: live.McpProcess, name: str, arguments: dict) -> dict:
    return data_of(mcp.call(name, arguments))


def expect_error(fn, *needles: str) -> live.McpError:
    try:
        fn()
    except live.McpError as exc:
        text = exc.text
        for needle in needles:
            require(needle in text, f"error missing {needle!r}: {text}")
        return exc
    raise CaseFailed("expected an MCP error but the call succeeded")


def wrap(step_id: str, step: dict, **meta) -> dict:
    return {"id": step_id, "step": step, **meta}


def noise_step(index: int) -> dict:
    return wrap(
        f"noise_{index:02d}",
        {
            "type": "command",
            "command": "let g:reduction_noise = get(g:, 'reduction_noise', 0) + 1",
        },
    )


def picker_steps(
    query: str = "中文",
    width: int = 48,
    height: int = 20,
    noise: bool = True,
    extra: list[dict] | None = None,
    wait_condition: str = WAIT_DONE,
    assert_lua: str = FLOAT_COUNT_LUA,
) -> list[dict]:
    steps: list[dict] = []
    counter = 0

    def add_noise() -> None:
        nonlocal counter
        counter += 1
        steps.append(noise_step(counter))

    if noise:
        for _ in range(5):
            add_noise()
    steps.append(wrap("resize", {"type": "resize", "width": width, "height": height}))
    if noise:
        for _ in range(5):
            add_noise()
    steps.append(
        wrap(
            "open_picker",
            {"type": "command", "command": "lua require('reduction_picker').open()"},
        )
    )
    if noise:
        for _ in range(5):
            add_noise()
    steps.append(wrap("type_zh", {"type": "keys", "keys": "/" + query}))
    if noise:
        for _ in range(5):
            add_noise()
    if extra:
        steps.extend(extra)
    steps.append(wrap("escape", {"type": "keys", "keys": "<Esc>"}))
    if noise:
        steps.append(
            wrap(
                "wait_done",
                {"type": "wait", "condition": wait_condition, "timeout_ms": 3000},
                locked=True,
                depends_on=["escape"],
            )
        )
    else:
        steps.append(
            wrap(
                "wait_done",
                {"type": "wait", "condition": wait_condition, "timeout_ms": 3000},
            )
        )
    if noise:
        steps.append(
            wrap(
                "assert_float_closed",
                {
                    "type": "assert",
                    "lua": assert_lua,
                    "op": "eq",
                    "value": 0,
                    "message": "target reduction_picker floating count",
                },
                locked=True,
                depends_on=["wait_done"],
            )
        )
    else:
        steps.append(
            wrap(
                "assert_float_closed",
                {
                    "type": "assert",
                    "lua": assert_lua,
                    "op": "eq",
                    "value": 0,
                    "message": "target reduction_picker floating count",
                },
            )
        )
    # keep the four required ids visible and deterministic even when noise=False
    return steps


def main_policy() -> dict:
    return {
        "locked_steps": ["wait_done", "assert_float_closed"],
        "depends_on": {
            "type_zh": ["open_picker"],
            "escape": ["open_picker"],
            "wait_done": ["escape"],
        },
    }


def copy_project(destination: Path, version: str) -> Path:
    shutil.copytree(PICKER / version, destination, dirs_exist_ok=True)
    (destination / "tests").mkdir(exist_ok=True)
    return destination


def apply_fix(project: Path) -> None:
    run = subprocess.run(
        ["patch", "-p0", "--forward", "-i", str(PICKER / "fix.patch")],
        cwd=project,
        text=True,
        capture_output=True,
        timeout=30,
    )
    require(run.returncode == 0, f"patch forward failed: {run.stdout}{run.stderr}")


def revert_fix(project: Path) -> None:
    run = subprocess.run(
        ["patch", "-p0", "--reverse", "-i", str(PICKER / "fix.patch")],
        cwd=project,
        text=True,
        capture_output=True,
        timeout=30,
    )
    require(run.returncode == 0, f"patch reverse failed: {run.stdout}{run.stderr}")


def experiment_create(
    mcp: live.McpProcess,
    project: Path,
    backend: str = "persistent",
    rows: int = 30,
    cols: int = 100,
    startup_timeout_ms: int | None = None,
    config_path: Path | None = None,
) -> str:
    spec = {
        "mode": "custom",
        "plugin_dirs": [str(project)],
        "ui_backend": backend,
        "rows": rows,
        "cols": cols,
    }
    if config_path is not None:
        spec["config_path"] = str(config_path)
    if startup_timeout_ms is not None:
        spec["startup_timeout_ms"] = startup_timeout_ms
    plan_args = {"action": "plan", **spec}
    planned = call_data(mcp, "debug_sandbox", plan_args)
    digest = planned["plan"]["trust_digest"]
    created = call_data(
        mcp,
        "debug_sandbox",
        {
            **plan_args,
            "action": "create",
            "confirm_trusted": True,
            "trust_digest": digest,
        },
    )
    return created["experiment_id"]


def reduce_plan(
    mcp: live.McpProcess,
    experiment_id: str | None,
    steps: list[dict],
    control_steps: list[dict] | None = None,
    policy: dict | None = None,
    budget: dict | None = None,
    test_name: str | None = "test_picker_close.lua",
    plugin_module: str | None = "reduction_picker",
    spec: dict | None = None,
    **extra_args,
) -> dict:
    request = {
        "action": "plan",
        "source": "independent",
        "steps": steps,
    }
    if experiment_id is not None:
        request["experiment_id"] = experiment_id
    if spec is not None:
        request["spec"] = spec
    if control_steps is not None:
        request["control_steps"] = control_steps
    if policy is not None:
        request["policy"] = policy
    if budget is not None:
        request["budget"] = budget
    if test_name is not None:
        request["test_name"] = test_name
    if plugin_module is not None:
        request["plugin_module"] = plugin_module
    request.update(extra_args)
    return call_data(mcp, "debug_reduce_repro", request)


def start_job(
    mcp: live.McpProcess,
    plan: dict,
    confirm: bool = True,
    **extra_args,
) -> dict:
    request = {
        "action": "start",
        "plan_id": plan["plan_id"],
        "plan_digest": plan["plan_digest"],
        "confirm": confirm,
    }
    request.update(extra_args)
    return call_data(mcp, "debug_reduce_repro", request)


def wait_job(
    mcp: live.McpProcess,
    job_id: str,
    timeout: float = 120.0,
    until: tuple[str, ...] = ("proven", "unproven", "flaky", "budget_exhausted", "cancelled", "failed"),
) -> dict:
    deadline = time.monotonic() + timeout
    last = None
    while time.monotonic() < deadline:
        last = call_data(mcp, "debug_reduce_repro", {"action": "status", "job_id": job_id})
        if last.get("status") in until:
            return last
        time.sleep(0.05)
    raise CaseFailed(f"job {job_id} did not finish in {timeout}s: {json.dumps(last)[:500]}")


def export_job(
    mcp: live.McpProcess,
    job_id: str,
    project_root: Path | None = None,
    write: bool = False,
    **extra_args,
) -> dict:
    request = {"action": "export", "job_id": job_id, "write": write}
    if project_root is not None:
        request["project_root"] = str(project_root)
    request.update(extra_args)
    return call_data(mcp, "debug_reduce_repro", request)


def async_extra_steps() -> list[dict]:
    return [
        wrap("resize", {"type": "resize", "width": 100, "height": 20}),
        wrap(
            "open_picker",
            {"type": "command", "command": "lua require('reduction_picker').open()"},
        ),
        wrap("type_zh", {"type": "keys", "keys": "/alpha"}),
        wrap("escape", {"type": "keys", "keys": "<Esc>"}),
        wrap("wait_done", {"type": "wait", "condition": WAIT_DONE, "timeout_ms": 3000}),
        wrap("capture_signal", {"type": "lua", "code": "vim.g.nvim_mcp_signal = vim.g.reduction_picker_done"}),
        wrap(
            "assert_no_async_error",
            {
                "type": "assert",
                "lua": ASYNC_ERROR_LUA,
                "op": "eq",
                "value": "none",
                "message": "target reduction_picker async callback exception",
            },
        ),
    ]


def run_runner(
    project: Path,
    test_file: str,
    *,
    assertion_id: str | None = None,
    case_id: str | None = None,
    deps: str | None = None,
    result_name: str = "result.json",
    timeout: int = 90,
    minimal_env: bool = False,
) -> tuple[subprocess.CompletedProcess, dict]:
    env = (
        {
            "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
            "HOME": str(project / ".home"),
            "XDG_CONFIG_HOME": str(project / ".home" / "config"),
            "XDG_DATA_HOME": str(project / ".home" / "data"),
            "XDG_STATE_HOME": str(project / ".home" / "state"),
            "XDG_CACHE_HOME": str(project / ".home" / "cache"),
            "TERM": "dumb",
        }
        if minimal_env
        else dict(os.environ)
    )
    for key in ("NVIM", "NVIM_LISTEN_ADDRESS", "NVIM_APPNAME"):
        env.pop(key, None)
    env["NVIM_PLUGIN_ROOT"] = str(project)
    env["NVIM_PLUGIN_DEPS"] = MINI_TEST.as_posix() if deps is None else deps
    env["NVIM_MCP_RESULT_PATH"] = f"tests/{result_name}"
    if test_file:
        env["NVIM_MCP_TEST_FILE"] = test_file
    if assertion_id:
        env["NVIM_MCP_ASSERTION_ID"] = assertion_id
    if case_id:
        env["NVIM_MCP_CASE_ID"] = case_id
    proc = subprocess.run(
        ["nvim", "--headless", "-u", "NONE", "-i", "NONE", "-n", "-l", "tests/run_regression.lua"],
        cwd=project,
        env=env,
        text=True,
        capture_output=True,
        timeout=timeout,
    )
    result_path = project / "tests" / result_name
    report = json.loads(result_path.read_text(encoding="utf-8")) if result_path.exists() else {}
    return proc, report


class Harness:
    def __init__(self) -> None:
        self.td = tempfile.TemporaryDirectory(prefix="accept-reduction-")
        self.temp = Path(self.td.name)
        self.project = copy_project(self.temp / "project-old", "old")
        self.mcp = live.McpProcess(binary(), self.temp)
        self._experiments: dict[str, str] = {}
        self._main: dict | None = None

    def close(self) -> None:
        try:
            for experiment_id in list(self._experiments.values()):
                try:
                    call_data(self.mcp, "debug_sandbox", {"action": "destroy", "experiment_id": experiment_id})
                except Exception:
                    pass
        finally:
            self.mcp.close()
            self.td.cleanup()

    def experiment(
        self,
        key: str = "old",
        project: Path | None = None,
        backend: str = "persistent",
        rows: int = 30,
        cols: int = 100,
        **kwargs,
    ) -> str:
        if key in self._experiments:
            return self._experiments[key]
        project = project or self.project
        experiment_id = experiment_create(self.mcp, project, backend, rows, cols, **kwargs)
        self._experiments[key] = experiment_id
        return experiment_id

    def main(self) -> dict:
        if self._main is not None:
            return self._main
        experiment_id = self.experiment("old")
        plan = reduce_plan(
            self.mcp,
            experiment_id,
            picker_steps(),
            control_steps=picker_steps(query="中文", width=100, noise=False),
            policy=main_policy(),
            test_name="test_picker_close.lua",
            plugin_module="reduction_picker",
        )
        started = start_job(self.mcp, plan)
        job_id = started["job_id"]
        status = wait_job(self.mcp, job_id)
        self._main = {
            "experiment_id": experiment_id,
            "plan": plan,
            "job_id": job_id,
            "status": status,
            "result": status.get("result", {}),
        }
        return self._main

    def main_export_files(self, project: Path, **extra_args) -> dict:
        main = self.main()
        return export_job(self.mcp, main["job_id"], project_root=project, write=True, **extra_args)


_HARNESS: Harness | None = None


def harness() -> Harness:
    global _HARNESS
    if _HARNESS is None:
        _HARNESS = Harness()
    return _HARNESS


# ---------------------------------------------------------------------------
# Cases
# ---------------------------------------------------------------------------

def case_r01(h: Harness) -> dict:
    target_temp = h.temp / "r01"
    target_temp.mkdir(parents=True, exist_ok=True)
    with live.TerminalTarget(target_temp, "r01") as target:
        mcp = live.McpProcess(binary(), target_temp)
        try:
            conn = live.connect(mcp, target)
            live.set_decision(mcp, conn, "allow")
            live.exec_lua(
                mcp,
                conn,
                "vim.keymap.set('n','j','j',{noremap=true}); return true",
            )
            target.wait_for("~", timeout=5)
            started = call_data(
                mcp,
                "debug_session",
                {
                    "action": "start",
                    "connection_id": conn,
                    "capture": ["events", "keys"],
                    "duration_ms": 30000,
                    "filters": {"keymap_allowlist": [{"lhs": "j", "action": "move_down"}]},
                },
            )
            session_id = started["session_id"]
            target.send("j")
            events: list[dict] = []
            deadline = time.monotonic() + 4
            while time.monotonic() < deadline:
                read = call_data(mcp, "debug_session", {"action": "read", "session_id": session_id, "limit": 100})
                events = [item for item in read.get("events", []) if item.get("type") == "key"]
                if events:
                    break
                time.sleep(0.05)
            require(bool(events), "real key event was not captured")
            key_event = events[0]
            require(key_event.get("action") == "move_down", f"key action mismatch: {key_event}")
            require(key_event.get("mapping") == "selected", f"key mapping not selected: {key_event}")
            draft = call_data(mcp, "debug_session", {"action": "draft", "session_id": session_id})
            require(draft["auto_executable"] is True, f"clean draft not auto executable: {draft}")
            require(draft["gaps"] == [], f"clean draft has gaps: {draft['gaps']}")
            require(len(draft["steps"]) == 1, f"unexpected draft steps: {draft['steps']}")
            require(draft["steps"][0] == {"keys": "j", "mode": "input", "type": "keys"}, f"draft step: {draft['steps']}")
            source = draft["step_events"][0]["event_ids"]
            require(source == [key_event["receive_seq"]], f"source event mismatch: {draft['step_events']}")
            stopped = call_data(mcp, "debug_session", {"action": "stop", "session_id": session_id})
            cleanup = stopped.get("cleanup", {})
            require(cleanup.get("status") == "confirmed", f"stop cleanup not confirmed: {cleanup}")
            require(cleanup.get("target_released") is True, f"capture not released: {cleanup}")
            alive = live.exec_lua(mcp, conn, "return 'alive'")
            require(alive == "alive", f"target unusable after stop: {alive}")
            status_text = str(
                live.exec_lua(mcp, conn, "return require('nvim-mcp.ui').debug_status_text()")
            )
            require("capture: none" in status_text, f"capture reservation retained: {status_text}")
            cleared = call_data(mcp, "debug_session", {"action": "clear", "session_id": session_id})
            require(cleared.get("state") == "closed", f"clear failed: {cleared}")
            return {
                "session_id": session_id,
                "draft_hash": draft["draft_hash"],
                "event_seq": key_event["receive_seq"],
                "cleanup": cleanup.get("status"),
            }
        finally:
            mcp.close()


def _record_gap_draft(h: Harness, variant: str) -> dict:
    target_temp = h.temp / f"r02-{variant}"
    target_temp.mkdir(parents=True, exist_ok=True)
    with live.TerminalTarget(target_temp, f"r02-{variant}") as target:
        mcp = live.McpProcess(binary(), target_temp)
        try:
            conn = live.connect(mcp, target)
            live.set_decision(mcp, conn, "allow")
            if variant == "recursive":
                live.exec_lua(
                    mcp,
                    conn,
                    "vim.keymap.set('n','kk','k',{remap=true}); return true",
                )
                live.exec_lua(mcp, conn, "vim.keymap.set('n','j','j',{noremap=true}); return true")
                target.wait_for("~", timeout=5)
                started = call_data(
                    mcp,
                    "debug_session",
                    {
                        "action": "start",
                        "connection_id": conn,
                        "capture": ["events", "keys"],
                        "duration_ms": 30000,
                        "filters": {"keymap_allowlist": [{"lhs": "kk", "action": "recursive_test"}]},
                    },
                )
                session_id = started["session_id"]
                target.send("kk")
                time.sleep(0.4)
            elif variant == "raw_input":
                live.exec_lua(mcp, conn, "vim.keymap.set('n','j','j',{noremap=true}); return true")
                target.wait_for("~", timeout=5)
                started = call_data(
                    mcp,
                    "debug_session",
                    {
                        "action": "start",
                        "connection_id": conn,
                        "capture": ["events", "keys"],
                        "duration_ms": 30000,
                        "filters": {"keymap_allowlist": [{"lhs": "j", "action": "down"}]},
                    },
                )
                session_id = started["session_id"]
                target.send("ihello")
                time.sleep(0.4)
            else:
                live.exec_lua(mcp, conn, "vim.keymap.set('n','j','j',{noremap=true}); return true")
                target.wait_for("~", timeout=5)
                started = call_data(
                    mcp,
                    "debug_session",
                    {
                        "action": "start",
                        "connection_id": conn,
                        "capture": ["events", "ui"],
                        "duration_ms": 30000,
                    },
                )
                session_id = started["session_id"]
                for index in range(40):
                    live.exec_lua(
                        mcp,
                        conn,
                        f"vim.api.nvim_buf_set_lines(0,0,-1,false,{{'frame {index}'}}); vim.cmd('redraw'); return true",
                    )
                    time.sleep(0.01)
                    call_data(
                        mcp,
                        "debug_session",
                        {"action": "mark", "session_id": session_id, "label": f"m{index}"},
                    )
            draft = call_data(mcp, "debug_session", {"action": "draft", "session_id": session_id})
            require(draft["auto_executable"] is False, f"{variant} draft unexpectedly auto executable: {draft}")
            require(bool(draft["gaps"]), f"{variant} draft lacks gaps: {draft}")
            require(draft.get("config_digest_source"), "draft lacks config_digest_source guidance")
            stopped = call_data(mcp, "debug_session", {"action": "stop", "session_id": session_id})
            require(stopped["cleanup"]["status"] == "confirmed", f"{variant} stop cleanup: {stopped}")
            local_project = copy_project(target_temp / "local-project", "old")
            local_exp = experiment_create(mcp, local_project, "persistent", 30, 100)
            # Recording source requires session_id and draft_hash explicitly.
            expect_error(
                lambda: call_data(
                    mcp,
                    "debug_reduce_repro",
                    {
                        "action": "plan",
                        "source": "recording",
                        "experiment_id": local_exp,
                        "steps": draft["steps"],
                    },
                ),
                "invalid_params",
            )
            missing_hash = expect_error(
                lambda: call_data(
                    mcp,
                    "debug_reduce_repro",
                    {
                        "action": "plan",
                        "source": "recording",
                        "experiment_id": local_exp,
                        "session_id": session_id,
                        "steps": draft["steps"],
                    },
                ),
                "invalid_params",
            )
            require("draft_hash" in missing_hash.text, f"missing draft_hash error details: {missing_hash.text}")
            before_exp = call_data(mcp, "debug_sandbox", {"action": "list"}).get("experiments", [])
            gap_error = expect_error(
                lambda: call_data(
                    mcp,
                    "debug_reduce_repro",
                    {
                        "action": "plan",
                        "source": "recording",
                        "experiment_id": local_exp,
                        "session_id": session_id,
                        "draft_hash": draft["draft_hash"],
                        "steps": draft["steps"],
                    },
                ),
                "draft_gaps_blocked",
            )
            gap_details = gap_error.data.get("details", gap_error.data)
            require(bool(gap_details.get("gaps")), f"{variant} rejection lacks gaps: {gap_error.data}")
            after_exp = call_data(mcp, "debug_sandbox", {"action": "list"}).get("experiments", [])
            require(len(before_exp) == len(after_exp), f"{variant} gap rejection launched an experiment")
            call_data(mcp, "debug_sandbox", {"action": "destroy", "experiment_id": local_exp})
            # Symmetric review path: use a dedicated MCP process and project for a
            # honest recording-source rejection check (no launches/secrets leak).
            review_temp = h.temp / f"r02-review-{variant}"
            review_temp.mkdir(parents=True, exist_ok=True)
            review_mcp = live.McpProcess(binary(), review_temp)
            try:
                review_project = copy_project(review_temp / "project", "old")
                review_exp = experiment_create(review_mcp, review_project, "persistent", 30, 100)
                before_exp = call_data(review_mcp, "debug_sandbox", {"action": "list"}).get("experiments", [])
                # The draft belongs to the original MCP session; a fresh session
                # must refuse it rather than silently treat it as manual steps.
                err = expect_error(
                    lambda: call_data(
                        review_mcp,
                        "debug_reduce_repro",
                        {
                            "action": "plan",
                            "source": "recording",
                            "session_id": session_id,
                            "draft_hash": draft["draft_hash"],
                            "steps": draft["steps"],
                            "experiment_id": review_exp,
                        },
                    ),
                    "draft_not_found",
                )
                after_exp = call_data(review_mcp, "debug_sandbox", {"action": "list"}).get("experiments", [])
                require(len(before_exp) == len(after_exp), "failed recording plan changed experiments")
                require(err.data.get("details", err.data).get("session_id") == session_id, f"error lacks session detail: {err.data}")
                call_data(review_mcp, "debug_sandbox", {"action": "destroy", "experiment_id": review_exp})
            finally:
                review_mcp.close()
            call_data(mcp, "debug_session", {"action": "clear", "session_id": session_id})
            return {
                "session_id": session_id,
                "draft_hash": draft["draft_hash"],
                "gaps": [gap.get("kind") for gap in draft["gaps"]],
                "error_kinds": [gap.get("reason") for gap in draft["gaps"]],
            }
        finally:
            mcp.close()


def case_r02(h: Harness) -> dict:
    variants = {}
    for variant in ("raw_input", "recursive", "frame_eviction"):
        variants[variant] = _record_gap_draft(h, variant)
    return {"variants": variants}


def case_r03(h: Harness) -> dict:
    work = h.temp / "r03"
    project = copy_project(work / "project", "old")
    mcp = h.mcp
    experiment_id = experiment_create(mcp, project)
    steps = [
        wrap(
            "boom",
            {"type": "lua", "code": "error('drift')"},
            locked=True,
        )
    ]
    policy = {"locked_steps": ["boom"]}
    plan = reduce_plan(
        mcp,
        experiment_id,
        steps,
        policy=policy,
        test_name="test_drift.lua",
        plugin_module="reduction_picker",
    )
    expect_error(
        lambda: call_data(
            mcp,
            "debug_reduce_repro",
            {"action": "start", "plan_id": plan["plan_id"], "plan_digest": plan["plan_digest"]},
        ),
        "confirmation_required",
    )
    expect_error(
        lambda: call_data(
            mcp,
            "debug_reduce_repro",
            {"action": "start", "plan_id": plan["plan_id"], "plan_digest": "0" * 64, "confirm": True},
        ),
        "confirmation_required",
    )
    expect_error(
        lambda: call_data(mcp, "debug_reduce_repro", {"action": "start", "confirm": True}),
        "invalid_params",
    )
    reordered = [steps[0], wrap("noise", {"type": "command", "command": "let g:x = 1"})]
    changed_steps = expect_error(
        lambda: start_job(mcp, plan, steps=reordered),
        "confirmation_required",
        "steps",
    )
    changed_details = changed_steps.data.get("details", changed_steps.data)
    require("needs_review" in changed_details, f"missing needs_review: {changed_steps.data}")
    require("steps" in changed_details.get("needs_review", []), f"steps not flagged: {changed_steps.data}")
    changed_policy = expect_error(
        lambda: start_job(mcp, plan, policy={"locked_steps": [], "depends_on": {}}),
        "confirmation_required",
    )
    require("policy" in changed_policy.data.get("details", changed_policy.data).get("needs_review", []), f"policy not flagged: {changed_policy.data}")
    changed_budget = expect_error(
        lambda: start_job(mcp, plan, budget={"max_launches": 5, "max_total_ms": 5000, "step_timeout_ms": 1000}),
        "confirmation_required",
    )
    require("budget" in changed_budget.data.get("details", changed_budget.data).get("needs_review", []), f"budget not flagged: {changed_budget.data}")
    plugin_file = project / "lua" / "reduction_picker" / "init.lua"
    original = plugin_file.read_bytes()
    plugin_file.write_text(plugin_file.read_text(encoding="utf-8") + "\n-- drift\n", encoding="utf-8")
    drift = expect_error(lambda: start_job(mcp, plan), "configuration_changed")
    drift_details = drift.data.get("details", drift.data)
    require(drift_details.get("expected_input_digest"), f"drift lacks digest detail: {drift.data}")
    require(drift_details.get("confirmation_required") is True, f"drift lacks confirmation flag: {drift.data}")
    # original plan record is unchanged: restoring the file allows the same plan
    plugin_file.write_bytes(original)
    started = start_job(mcp, plan)
    duplicate = start_job(mcp, plan)
    require(duplicate.get("duplicate_start") is True, f"duplicate start not flagged: {duplicate}")
    require(duplicate.get("job_id") == started["job_id"], f"duplicate start id changed: {duplicate}")
    call_data(mcp, "debug_reduce_repro", {"action": "cancel", "job_id": started["job_id"]})
    wait_job(mcp, started["job_id"], timeout=30)
    # Recording-draft authorization boundary: revoke/clear while a trial is
    # waiting, then confirm evidence is cleared, export is refused with zero
    # output, and a new start is refused before any launch.
    auth_temp = h.temp / "r03-auth"
    auth_temp.mkdir(parents=True, exist_ok=True)
    auth = {"revocation": None}
    with live.TerminalTarget(auth_temp, "recording") as target:
        auth_mcp = live.McpProcess(binary(), auth_temp)
        try:
            conn = live.connect(auth_mcp, target)
            live.set_decision(auth_mcp, conn, "allow")
            target.wait_for("~", timeout=5)
            session = call_data(
                auth_mcp,
                "debug_session",
                {"action": "start", "connection_id": conn, "capture": ["events", "ui"], "duration_ms": 30000},
            )["session_id"]
            live.exec_lua(
                auth_mcp,
                conn,
                "vim.api.nvim_buf_set_lines(0,0,-1,false,{'REGRESSION:extinct-marker'}); vim.cmd('redraw'); return true",
            )
            time.sleep(0.1)
            call_data(auth_mcp, "debug_session", {"action": "mark", "session_id": session, "label": "auth-marker"})
            time.sleep(0.05)
            draft = call_data(auth_mcp, "debug_session", {"action": "draft", "session_id": session})
            require(draft["auto_executable"] is True and draft["gaps"] == [], f"auth draft not clean: {draft}")
            auth_project = copy_project(auth_temp / "project", "old")
            auth_exp = experiment_create(auth_mcp, auth_project)
            auth_plan = call_data(
                auth_mcp,
                "debug_reduce_repro",
                {
                    "action": "plan",
                    "source": "recording",
                    "session_id": session,
                    "draft_hash": draft["draft_hash"],
                    "steps": draft["steps"],
                    "experiment_id": auth_exp,
                },
            )
            auth_job = start_job(auth_mcp, auth_plan)["job_id"]
            time.sleep(0.15)
            cleared = call_data(auth_mcp, "debug_session", {"action": "clear", "session_id": session})
            require(cleared.get("state") == "closed", f"clear failed: {cleared}")
            auth_status = wait_job(
                auth_mcp,
                auth_job,
                timeout=15,
                until=("authorization_lost", "unproven", "proven", "flaky", "failed", "cancelled"),
            )
            require(auth_status["status"] == "authorization_lost", f"revocation did not stop reduction: {auth_status['status']}")
            auth_result = auth_status["result"]
            require(auth_result["baseline_trials"] == [] and auth_result["deletions"] == [], "unauthorized evidence was not cleared")
            require(auth_status.get("active_pid") is None, "revoked job left an active pid")
            launches = auth_status["launches_used"]
            time.sleep(0.4)
            after_status = call_data(auth_mcp, "debug_reduce_repro", {"action": "status", "job_id": auth_job})
            require(after_status["launches_used"] == launches, "revoked job kept launching")
            require(
                [p.name for p in Path("/tmp").glob(f"*{auth_job}*")] == [],
                "revoked job snapshot remained",
            )
            export_out = auth_temp / "export-out"
            export_out.mkdir(parents=True, exist_ok=True)
            expect_error(
                lambda: export_job(auth_mcp, auth_job, project_root=export_out, write=True),
                "session_closed",
            )
            require(not (export_out / "tests").exists(), "revoked export produced files")
            expect_error(lambda: start_job(auth_mcp, auth_plan), "session_closed")
            auth["revocation"] = "authorization_lost"
        finally:
            auth_mcp.close()
    return {
        "plan_id": plan["plan_id"],
        "job_id": started["job_id"],
        "drift_error": drift.data.get("error_type", "configuration_changed"),
        "revocation": auth["revocation"],
    }


def case_r04(h: Harness) -> dict:
    work = h.temp / "r04"
    project = copy_project(work / "project", "old")
    sentinel_dir = work / "external"
    sentinel_dir.mkdir(parents=True, exist_ok=True)
    sentinel = sentinel_dir / "sentinel.txt"
    sentinel.write_text("untouched-sentinel", encoding="utf-8")
    sentinel_digest = sha256_file(sentinel)
    external_before = sorted(p.name for p in sentinel_dir.iterdir())
    mcp = h.mcp
    experiment_id = experiment_create(mcp, project)
    shell_step = wrap("bad_shell", {"type": "command", "command": f"!touch {sentinel}"})
    shell_error = expect_error(
        lambda: reduce_plan(
            mcp,
            experiment_id,
            picker_steps() + [shell_step],
            policy=main_policy(),
        ),
        "rejected_side_effect",
    )
    require(shell_error.data.get("details", shell_error.data).get("step_id") == "bad_shell", f"step id missing: {shell_error.data}")
    require(sha256_file(sentinel) == sentinel_digest, "shell injection modified sentinel")
    write_step = wrap(
        "bad_write",
        {
            "type": "lua",
            "code": f"vim.fn.writefile({{'pwn'}}, {json.dumps(str(sentinel))})",
        },
    )
    write_error = expect_error(
        lambda: reduce_plan(
            mcp,
            experiment_id,
            picker_steps() + [write_step],
            policy=main_policy(),
        ),
        "rejected_side_effect",
    )
    require(write_error.data.get("details", write_error.data).get("step_id") == "bad_write", f"write step not reported: {write_error.data}")
    net_step = wrap("bad_net", {"type": "command", "command": "!curl http://127.0.0.1:9/none"})
    expect_error(
        lambda: reduce_plan(mcp, experiment_id, picker_steps() + [net_step], policy=main_policy()),
        "rejected_side_effect",
    )
    require(sha256_file(sentinel) == sentinel_digest, "side-effect plan modified sentinel")
    require(sorted(p.name for p in sentinel_dir.iterdir()) == external_before, "external dir changed")
    main = h.main()
    second_temp = h.temp / "r04-second"
    second_temp.mkdir(parents=True, exist_ok=True)
    second = live.McpProcess(binary(), second_temp)
    try:
        for action in ("status", "cancel"):
            payload = {"action": action, "job_id": main["job_id"]}
            err = expect_error(
                lambda payload=payload: call_data(second, "debug_reduce_repro", payload),
                "job_not_found",
            )
            require("missing" not in json.dumps(err.data), "cross-session error leaks plan/status details")
            require("status" not in err.data, "cross-session error leaks job status")
            require("plan_id" not in json.dumps(err.data), "cross-session error leaks plan id")
        export_err = expect_error(
            lambda: call_data(
                second,
                "debug_reduce_repro",
                {"action": "export", "job_id": main["job_id"]},
            ),
            "job_not_found",
        )
        require("unknown job_id" in export_err.text, f"unexpected cross-session export message: {export_err.text}")
        random_err = expect_error(
            lambda: call_data(second, "debug_reduce_repro", {"action": "status", "job_id": "job-does-not-exist"}),
            "job_not_found",
        )
        require("unknown job_id" in random_err.text, f"unknown job error mismatch: {random_err.text}")
        cross_message = expect_error(
            lambda: call_data(second, "debug_reduce_repro", {"action": "status", "job_id": main["job_id"]}),
            "job_not_found",
        )
        require(cross_message.text.replace(main["job_id"], "X") == random_err.text.replace("job-does-not-exist", "X"), "unknown/cross-session error shapes differ")
    finally:
        second.close()
    return {
        "rejected": ["shell", "lua_write", "network"],
        "sentinel_sha256": sentinel_digest,
        "cross_session": "job_not_found",
    }


def case_r05(h: Harness) -> dict:
    work = h.temp / "r05"
    project = copy_project(work / "project", "old")
    mcp = h.mcp
    experiment_id = experiment_create(mcp, project)
    steps = [
        wrap(
            "noise_0",
            {"type": "command", "command": "let g:reduction_noise = get(g:, 'reduction_noise', 0) + 1"},
        ),
        wrap("frame", {"type": "resize", "width": 48, "height": 20}),
        wrap(
            "noise_2",
            {"type": "command", "command": "let g:reduction_noise = get(g:, 'reduction_noise', 0) + 1"},
        ),
        wrap(
            "use_frame",
            {
                "type": "screen_assert",
                "frame_id": "step:1",
                "condition": "text_present",
                "text": "~",
            },
            locked=True,
        ),
        wrap(
            "fail_assert",
            {
                "type": "assert",
                "lua": "1",
                "op": "eq",
                "value": 0,
                "message": "intentional failure for frame reduction",
            },
            locked=True,
        ),
    ]
    bad = [
        wrap("frame", {"type": "resize", "width": 48, "height": 20}),
        wrap(
            "use_frame",
            {"type": "screen_assert", "frame_id": "step:1", "condition": "text_present", "text": "~"},
        ),
    ]
    expect_error(
        lambda: reduce_plan(
            mcp,
            experiment_id,
            bad,
            policy={"locked_steps": [], "depends_on": {}},
            test_name="test_frames_bad.lua",
        ),
        "future or current frame",
    )
    plan = reduce_plan(
        mcp,
        experiment_id,
        steps,
        policy={"locked_steps": ["use_frame", "fail_assert"], "depends_on": {}},
        test_name="test_frames.lua",
        plugin_module="reduction_picker",
    )
    started = start_job(mcp, plan)
    status = wait_job(mcp, started["job_id"])
    result = status["result"]
    require(status["status"] == "proven", f"frame reduction not proven: {status['status']} {result.get('error')}")
    final_steps = result["final_steps"]
    final_ids = [step["id"] for step in final_steps]
    require(final_ids == ["frame", "use_frame", "fail_assert"], f"frame reduction order: {final_ids}")
    use_frame = next(step for step in final_steps if step["id"] == "use_frame")
    require(
        use_frame["step"]["frame_id"] == "step:0",
        f"frame reference was not remapped after deleting prior noise: {use_frame}",
    )
    frame_record = next(
        (record for record in result["deletions"] if record["group_id"] == "frame"),
        None,
    )
    require(frame_record is not None, "missing static proof record for referenced frame step")
    require(frame_record["decision"] == "static_invalid", f"referenced frame deletion not rejected: {frame_record}")
    require(frame_record["trials"] == [], "static invalid frame deletion unexpectedly ran trials")
    require(result.get("proven") is True, "frame reduction must be proven")
    return {"final_ids": final_ids, "remapped_frame_id": use_frame["step"]["frame_id"]}


def case_r06(h: Harness) -> dict:
    main = h.main()
    result = main["result"]
    require(main["status"]["status"] == "proven", f"main job not proven: {main['status']['status']}")
    baseline = result["baseline_trials"]
    control = result["control_trials"]
    final = result["final_validation"]
    signature = result["baseline_signature"]
    require(len(baseline) == 3 and all(trial["kind"] == "same" for trial in baseline), f"baseline kinds: {[t['kind'] for t in baseline]}")
    require(all(trial["signature"] == signature for trial in baseline), "baseline signatures differ")
    require(signature is not None, "baseline signature missing")
    require(len(control) == 3 and all(trial["kind"] == "pass" for trial in control), f"control kinds: {[t['kind'] for t in control]}")
    require(len(final) == 3 and all(trial["kind"] == "same" for trial in final), f"final kinds: {[t['kind'] for t in final]}")
    require(signature["checkpoint"] == "assert_float_closed", f"unexpected checkpoint: {signature}")
    require(signature["expected"] == 0 and signature["actual"] == 1, f"unexpected diff: {signature}")
    require("reduction_picker" in signature["message"] and signature["message"].startswith("target reduction_picker"), f"target identity missing: {signature}")
    return {
        "baseline": len(baseline),
        "control": len(control),
        "final": len(final),
        "signature": signature,
    }


def case_r07(h: Harness) -> dict:
    experiment_id = h.experiment("old")
    steps = [
        wrap(
            "boom",
            {"type": "lua", "code": "error('boom ' .. vim.fn.tempname())"},
            locked=True,
        )
    ]
    plan = reduce_plan(
        h.mcp,
        experiment_id,
        steps,
        policy={"locked_steps": ["boom"], "depends_on": {}},
        test_name="test_exception_norm.lua",
        plugin_module="reduction_picker",
    )
    started = start_job(h.mcp, plan)
    status = wait_job(h.mcp, started["job_id"])
    result = status["result"]
    signature = result["baseline_signature"]
    require(signature is not None, f"exception signature missing: {status}")
    require(signature["kind"] == "exception", f"unexpected exception signature: {signature}")
    category = str(signature.get("category", ""))
    require("<tmp>" in category, f"temp path was not normalized: {signature}")
    require("/tmp/" not in category, f"temp path leaked into signature: {signature}")
    raw_messages = [trial.get("message") for trial in result["baseline_trials"]]
    require(len(raw_messages) == 3 and all(raw_messages), f"raw messages missing: {raw_messages}")
    require(len(set(raw_messages)) >= 2, f"raw evidence unexpectedly identical: {raw_messages}")
    pids = {trial.get("pid") for trial in result["baseline_trials"]}
    require(len(pids) == 3, f"baseline did not use distinct processes: {pids}")
    got = [trial.get("signature") for trial in result["baseline_trials"]]
    require(all(item == signature for item in got), f"normalized signatures differ: {got}")
    return {"category": category, "raw_message_count": len(set(raw_messages))}


def _run_variant_job(h: Harness, steps: list[dict], locked: list[str], name: str) -> dict:
    order = steps
    policy = {"locked_steps": locked, "depends_on": {"wait_done": ["escape"]} if any(s["id"] == "wait_done" for s in steps) else {}}
    # ensure open_picker dependency remains valid if present
    if any(s["id"] == "open_picker" for s in steps):
        policy["depends_on"].update({"type_zh": ["open_picker"], "escape": ["open_picker"]})
    plan = reduce_plan(
        h.mcp,
        h.experiment("old"),
        order,
        policy=policy,
        test_name=f"{name}.lua",
        plugin_module="reduction_picker",
    )
    started = start_job(h.mcp, plan)
    return wait_job(h.mcp, started["job_id"])


def case_r08(h: Harness) -> dict:
    results = {}
    base_no_noise = lambda **kw: picker_steps(noise=False, **kw)
    # Variant 1: different actual difference (1 instead of 2)
    inflate_expr = (
        "(function() local n=0; for _,w in ipairs(vim.api.nvim_list_wins()) do "
        "local cfg=vim.api.nvim_win_get_config(w); "
        "if cfg.relative ~= '' and vim.bo[vim.api.nvim_win_get_buf(w)].filetype == 'reduction_picker' then n=n+1 end "
        "end; return n + (vim.g.reduction_extra or 0) end)()"
    )
    v1_steps = base_no_noise(assert_lua=inflate_expr)
    # insert extra group before escape
    idx = next(i for i, s in enumerate(v1_steps) if s["id"] == "escape")
    v1_steps.insert(
        idx,
        wrap("extra_value", {"type": "lua", "code": "vim.g.reduction_extra = 1"}),
    )
    v1 = _run_variant_job(h, v1_steps, ["wait_done", "assert_float_closed"], "test_other_actual")
    v1_other = [
        trial
        for record in v1["result"]["deletions"]
        for trial in record["trials"]
        if trial.get("kind") == "other"
    ]
    require(bool(v1_other), f"variant actual did not produce OTHER trials: {v1['result']['deletions']}")
    require(v1["result"]["proven"] is False, "different actual diff was accepted as same failure")
    require(v1["result"]["baseline_signature"]["actual"] == 2, f"baseline expected actual 2: {v1['result']['baseline_signature']}")
    v1_other_sig = next(trial for trial in v1_other if trial.get("signature"))
    require(v1_other_sig["signature"]["actual"] == 1, f"unexpected OTHER actual: {v1_other_sig}")
    results["actual_diff"] = {"other_trials": len(v1_other), "proven": v1["result"]["proven"]}
    # Variant 2: different assertion location
    v2_steps = base_no_noise()
    idx = next(i for i, s in enumerate(v2_steps) if s["id"] == "wait_done")
    v2_steps.insert(idx, wrap("guard_value", {"type": "lua", "code": "vim.g.reduction_guard = 1"}))
    v2_steps.insert(
        idx + 1,
        wrap(
            "assert_guard",
            {
                "type": "assert",
                "lua": "vim.g.reduction_guard == 1",
                "op": "truthy",
                "message": "guard assertion",
            },
            locked=True,
        ),
    )
    v2 = _run_variant_job(
        h, v2_steps, ["wait_done", "assert_guard", "assert_float_closed"], "test_other_location"
    )
    v2_other = [
        trial
        for record in v2["result"]["deletions"]
        for trial in record["trials"]
        if trial.get("kind") == "other"
    ]
    require(bool(v2_other), f"variant location did not produce OTHER trials: {v2['result']['deletions']}")
    require(v2["result"]["proven"] is False, "other assertion location was accepted")
    require(
        any(
            trial.get("signature", {}).get("checkpoint") == "assert_guard"
            for trial in v2_other
            if trial.get("signature")
        ),
        f"OTHER trial checkpoint did not move: {v2_other}",
    )
    results["assertion_location"] = {"other_trials": len(v2_other), "proven": v2["result"]["proven"]}
    # Variant 3: another real exception
    v3_steps = base_no_noise()
    idx = next(i for i, s in enumerate(v3_steps) if s["id"] == "wait_done")
    v3_steps.insert(
        idx,
        wrap("guard_table", {"type": "lua", "code": "vim.g.reduction_table = { ok = true }"}),
    )
    v3_steps.insert(
        idx + 1,
        wrap(
            "assert_table",
            {
                "type": "assert",
                "lua": "vim.g.reduction_table.ok",
                "op": "truthy",
                "message": "table assertion",
            },
            locked=True,
        ),
    )
    v3 = _run_variant_job(
        h, v3_steps, ["wait_done", "assert_table", "assert_float_closed"], "test_other_exception"
    )
    v3_other = [
        trial
        for record in v3["result"]["deletions"]
        for trial in record["trials"]
        if trial.get("kind") == "other"
    ]
    require(bool(v3_other), f"variant exception did not produce OTHER trials: {v3['result']['deletions']}")
    require(v3["result"]["proven"] is False, "other exception was accepted")
    require(
        any(
            trial.get("signature", {}).get("kind") == "exception"
            for trial in v3_other
            if trial.get("signature")
        ),
        f"OTHER trial was not an exception: {v3_other}",
    )
    results["exception"] = {"other_trials": len(v3_other), "proven": v3["result"]["proven"]}
    return results


def case_r09(h: Harness) -> dict:
    main = h.main()
    result = main["result"]
    checked = {item["group_id"]: item for item in result["minimality"]["checked_groups"]}
    static_records = [
        record
        for record in result["deletions"]
        if record["decision"] == "static_invalid" and record.get("dependency_reason")
    ]
    require(bool(static_records), "dependency deletion was not recorded as static invalid")
    require(all(not record["trials"] for record in static_records if record["decision"] == "static_invalid"), "static invalid ran trials")
    # Broken startup configuration -> BLOCKED trials
    work = h.temp / "r09"
    work.mkdir(parents=True, exist_ok=True)
    config_file = work / "slow-init.lua"
    config_file.write_text("vim.wait(3000)\n", encoding="utf-8")
    project = copy_project(work / "project", "old")
    spec = {
        "mode": "custom",
        "plugin_dirs": [str(project)],
        "config_path": str(config_file),
        "ui_backend": "persistent",
        "rows": 30,
        "cols": 100,
        "startup_timeout_ms": 200,
    }
    first = expect_error(
        lambda: reduce_plan(
            h.mcp,
            None,
            picker_steps(noise=False),
            spec=spec,
            policy={"locked_steps": ["wait_done", "assert_float_closed"], "depends_on": {}},
            test_name="test_startup_blocked.lua",
        ),
        "confirmation_required",
    )
    plan_detail = first.data.get("details", {}).get("plan") or first.data.get("plan") or {}
    trust = plan_detail.get("trust_digest")
    require(bool(trust), f"startup plan lacks trust digest: {first.data}")
    plan = reduce_plan(
        h.mcp,
        None,
        picker_steps(noise=False),
        spec=spec,
        policy={"locked_steps": ["wait_done", "assert_float_closed"], "depends_on": {}},
        test_name="test_startup_blocked.lua",
        confirm_trusted=True,
        trust_digest=trust,
    )
    started = start_job(h.mcp, plan)
    status = wait_job(h.mcp, started["job_id"], timeout=60)
    blocked_trials = status["result"]["baseline_trials"]
    require(
        blocked_trials and all(trial["kind"] == "blocked" for trial in blocked_trials),
        f"broken startup config did not produce BLOCKED trials: {blocked_trials}",
    )
    require(status["result"]["proven"] is False, "blocked startup job was marked proven")
    # Unrelated wait timeout after deleting a dependency -> INVALID
    timeout_steps = [
        wrap("guard_flag", {"type": "lua", "code": "vim.g.reduction_flag = 1"}),
        wrap(
            "wait_flag",
            {"type": "wait", "condition": "vim.g.reduction_flag == 1", "timeout_ms": 250},
            locked=True,
        ),
        wrap(
            "fail_target",
            {
                "type": "assert",
                "lua": "1",
                "op": "eq",
                "value": 0,
                "message": "target failure after wait",
            },
            locked=True,
        ),
    ]
    timeout_plan = reduce_plan(
        h.mcp,
        h.experiment("old"),
        timeout_steps,
        policy={"locked_steps": ["wait_flag", "fail_target"], "depends_on": {}},
        test_name="test_timeout_invalid.lua",
        plugin_module="reduction_picker",
    )
    timeout_job = start_job(h.mcp, timeout_plan)
    timeout_status = wait_job(h.mcp, timeout_job["job_id"], timeout=60)
    invalid_trials = [
        trial
        for record in timeout_status["result"]["deletions"]
        for trial in record["trials"]
        if trial.get("kind") == "invalid"
    ]
    require(bool(invalid_trials), f"unrelated timeout was not recorded as INVALID: {timeout_status['result']['deletions']}")
    require(timeout_status["result"]["proven"] is False, "invalid timeout job was proven")
    return {
        "static_invalid": len(static_records),
        "blocked_baseline": len(blocked_trials),
        "invalid_trials": len(invalid_trials),
    }


def case_r10(h: Harness) -> dict:
    work = h.temp / "r10"
    plugin_dir = work / "flaky"
    (plugin_dir / "lua" / "flaky").mkdir(parents=True, exist_ok=True)
    counter = work / "counter.txt"
    (plugin_dir / "lua" / "flaky" / "init.lua").write_text(
        f"""
local M = {{}}
function M.open()
  local path = {json.dumps(str(counter))}
  local count = 0
  local f = io.open(path, 'r')
  if f then count = tonumber(f:read('*a')) or 0; f:close() end
  count = count + 1
  local w = io.open(path, 'w')
  if w then w:write(tostring(count)); w:close() end
  vim.g.flaky_counter = count
  return count
end
return M
""",
        encoding="utf-8",
    )
    experiment_id = experiment_create(h.mcp, plugin_dir)
    steps = [
        wrap("open_flaky", {"type": "lua", "code": "require('flaky').open()"}),
        wrap(
            "assert_even",
            {
                "type": "assert",
                "lua": "vim.g.flaky_counter % 2",
                "op": "eq",
                "value": 0,
                "message": "alternating parity fixture",
            },
        ),
    ]
    plan = reduce_plan(
        h.mcp,
        experiment_id,
        steps,
        policy={"locked_steps": [], "depends_on": {}},
        test_name="test_flaky.lua",
        plugin_module="flaky",
    )
    started = start_job(h.mcp, plan)
    status = wait_job(h.mcp, started["job_id"], timeout=60)
    result = status["result"]
    require(result["flaky"] is True, f"mixed results were not marked flaky: {result.get('error')} {result.get('baseline_trials')}")
    require(status["status"] == "flaky", f"flaky status not reported: {status['status']}")
    require(result["proven"] is False, "flaky job was marked proven")
    kinds = [trial["kind"] for trial in result["baseline_trials"]]
    require(len(kinds) == 3 and kinds.count("pass") >= 1 and any(kind != "pass" for kind in kinds), f"flaky baseline not mixed: {kinds}")
    # No verified test is published for a flaky job.
    preview = export_job(h.mcp, started["job_id"], project_root=None, write=False)
    require(preview["proven"] is False, "flaky export marked proven")
    require(any("not proven" in warning or "flaky" in warning.lower() for warning in preview["warnings"]), f"flaky export lacks warning: {preview['warnings']}")
    return {"baseline_kinds": kinds, "status": status["status"]}


def case_r11(h: Harness) -> dict:
    main = h.main()
    result = main["result"]
    require(main["status"]["status"] == "proven", f"main job not proven: {main['status']['status']} {result.get('error')}")
    retained = result["retained_ids"]
    required = ["resize", "open_picker", "type_zh", "escape"]
    for step_id in required:
        require(step_id in retained, f"required action {step_id} was removed: {retained}")
    locked = [step["id"] for step in result["fixed_steps"]]
    require("wait_done" in locked and "assert_float_closed" in locked, f"fixed observations missing: {locked}")
    noise_removed = [step for step in result["removed_ids"] if step.startswith("noise_")]
    require(len(noise_removed) == 20, f"expected 20 noise removals, got {len(noise_removed)}")
    removable_retained = [s for s in result["final_steps"] if s["id"] in required]
    require([s["id"] for s in removable_retained] == required, f"final removable actions mismatch: {[s['id'] for s in result['final_steps']]}")
    require(result["final_validation"] and all(t["kind"] == "same" for t in result["final_validation"]), "final validation not 3/3 same")
    budget = main["status"]["budget"]
    require(main["status"]["launches_used"] <= budget["max_launches"], "launch budget exceeded")
    require(main["status"]["elapsed_ms"] <= budget["max_total_ms"], "time budget exceeded")
    return {
        "launches_used": main["status"]["launches_used"],
        "elapsed_ms": main["status"]["elapsed_ms"],
        "retained_ids": retained,
        "removed_noise": len(noise_removed),
    }


def case_r12(h: Harness) -> dict:
    main = h.main()
    result = main["result"]
    proof = [
        record
        for record in result["deletions"]
        if record["group_id"] in ("resize", "open_picker", "type_zh", "escape")
        and record["decision"] in ("excluded", "static_invalid")
    ]
    require(len({record["group_id"] for record in proof}) == 4, f"missing per-group proof: {result['deletions']}")
    seen_trial_ids: list[str] = []
    for record in proof:
        if record["decision"] == "static_invalid":
            require(record.get("dependency_reason"), f"static proof lacks reason: {record}")
            require(record["trials"] == [], f"static proof has trials: {record}")
        else:
            require(len(record["trials"]) == 2, f"proof needs two fresh trials: {record}")
            ids = [trial["trial_id"] for trial in record["trials"]]
            require(len(set(ids)) == 2, f"proof trial ids not new: {ids}")
            seen_trial_ids.extend(ids)
            require(all(trial["cache"] is False for trial in record["trials"]), f"proof reused cache: {record}")
    require(len(seen_trial_ids) == len(set(seen_trial_ids)), "proof trial ids collided")
    minimality = result["minimality"]
    require(minimality["status"] == "proven", f"minimality not proven: {minimality}")
    require(minimality["global_minimal"] is False, f"global minimality overclaimed: {minimality}")
    checked = {item["group_id"]: item["decision"] for item in minimality["checked_groups"]}
    require(checked.get("resize") == "excluded" and checked.get("type_zh") == "excluded", f"unexpected excluded groups: {checked}")
    require(checked.get("open_picker") == "static_invalid" and checked.get("escape") == "static_invalid", f"unexpected static groups: {checked}")
    # Independent single-group-to-empty fixture
    empty_steps = [
        wrap("noise_only", {"type": "command", "command": "let g:reduction_noise = 1"}),
        wrap(
            "assert_fail",
            {"type": "assert", "lua": "1", "op": "eq", "value": 0, "message": "target failure"},
            locked=True,
        ),
    ]
    plan = reduce_plan(
        h.mcp,
        h.experiment("old"),
        empty_steps,
        policy={"locked_steps": ["assert_fail"], "depends_on": {}},
        test_name="test_single_group.lua",
        plugin_module="reduction_picker",
    )
    started = start_job(h.mcp, plan)
    status = wait_job(h.mcp, started["job_id"], timeout=60)
    require(status["status"] == "proven", f"single-group reduction not proven: {status['status']} {status['result'].get('error')}")
    require(status["result"]["removed_ids"] == ["noise_only"], f"single group not reduced to empty: {status['result']['removed_ids']}")
    require(status["result"]["minimality"]["status"] == "proven", "single-group minimality not proven")
    return {"proof_groups": len(proof), "removed_single": status["result"]["removed_ids"]}


def case_r13(h: Harness) -> dict:
    steps = [
        wrap("register", {"type": "lua", "code": "vim.g.registered = 1"}),
        wrap("noise_1", {"type": "command", "command": "let g:reduction_noise = 1"}),
        wrap("noise_2", {"type": "command", "command": "let g:reduction_noise = 2"}),
        wrap(
            "trigger",
            {
                "type": "assert",
                "lua": "vim.g.registered or 0",
                "op": "eq",
                "value": 2,
                "message": "registered value must be upgraded to 2",
            },
        ),
    ]
    bad = [steps[1], steps[2], steps[3], steps[0]]
    expect_error(
        lambda: reduce_plan(
            h.mcp,
            h.experiment("old"),
            bad,
            policy={"locked_steps": [], "depends_on": {"trigger": ["register"]}},
            test_name="test_order_bad.lua",
            plugin_module="reduction_picker",
        ),
        "forward references",
    )
    plan = reduce_plan(
        h.mcp,
        h.experiment("old"),
        steps,
        policy={"locked_steps": [], "depends_on": {"trigger": ["register"]}},
        test_name="test_order.lua",
        plugin_module="reduction_picker",
    )
    started = start_job(h.mcp, plan)
    status = wait_job(h.mcp, started["job_id"], timeout=60)
    result = status["result"]
    require(status["status"] == "proven", f"order reduction not proven: {status['status']} {result.get('error')}")
    final_ids = result["retained_ids"]
    require(final_ids == ["register", "trigger"], f"order not preserved or noise left: {final_ids}")
    require(result["baseline_signature"]["expected"] == 2 and result["baseline_signature"]["actual"] == 1, f"order signature: {result['baseline_signature']}")
    require(all(trial["kind"] == "same" for trial in result["final_validation"]), "reorder introduced new failure")
    return {"final_ids": final_ids, "launches": status["launches_used"]}


def case_r14(h: Harness) -> dict:
    experiment_id = h.experiment("old")
    steps = picker_steps()
    control = picker_steps(query="中文", width=100, noise=False)
    # Limit total launches to 7: baseline 3 + control 3 + one trial.
    plan = reduce_plan(
        h.mcp,
        experiment_id,
        steps,
        control_steps=control,
        policy=main_policy(),
        budget={"max_launches": 7, "max_total_ms": 60000, "step_timeout_ms": 10000},
        test_name="test_budget_launch.lua",
    )
    started = start_job(h.mcp, plan)
    status = wait_job(h.mcp, started["job_id"], timeout=60)
    require(status["status"] == "budget_exhausted", f"launch budget status: {status['status']}")
    require(status["launches_used"] <= 7, f"launch limit exceeded: {status['launches_used']}")
    require(status["launches_used"] == 7, f"expected exact launch bound 7: {status['launches_used']}")
    result = status["result"]
    require(result["proven"] is False and result["budget_exhausted"] is True, f"budget result: {result}")
    require(bool(result["unfinished"]), f"unfinished work not listed: {result}")
    before = status["launches_used"]
    time.sleep(0.4)
    after = call_data(h.mcp, "debug_reduce_repro", {"action": "status", "job_id": started["job_id"]})
    require(after["launches_used"] == before, "scheduler kept launching after budget deadline")
    # Very short total time deadline
    time_plan = reduce_plan(
        h.mcp,
        experiment_id,
        steps,
        control_steps=control,
        policy=main_policy(),
        budget={"max_launches": 120, "max_total_ms": 100, "step_timeout_ms": 10000},
        test_name="test_budget_time.lua",
    )
    time_started = start_job(h.mcp, time_plan)
    time_status = wait_job(h.mcp, time_started["job_id"], timeout=30)
    require(time_status["status"] == "budget_exhausted", f"time budget status: {time_status['status']}")
    require(time_status["launches_used"] < 120, f"time budget ignored: {time_status['launches_used']}")
    require(time_status["result"]["proven"] is False, "time budget job was proven")
    require(time_status["result"]["budget_exhausted"] is True, "time budget flag missing")
    no_new = time_status["launches_used"]
    time.sleep(0.4)
    after_time = call_data(h.mcp, "debug_reduce_repro", {"action": "status", "job_id": time_started["job_id"]})
    require(after_time["launches_used"] == no_new, "launches occurred after total time deadline")
    return {
        "launch_bound": status["launches_used"],
        "time_launches": time_status["launches_used"],
        "time_elapsed_ms": time_status["elapsed_ms"],
    }


def case_r15(h: Harness) -> dict:
    experiment_id = h.experiment("old")
    steps = picker_steps()
    control = picker_steps(query="中文", width=100, noise=False)
    plan = reduce_plan(
        h.mcp,
        experiment_id,
        steps,
        control_steps=control,
        policy=main_policy(),
        test_name="test_cancel.lua",
    )
    started = start_job(h.mcp, plan)
    job_id = started["job_id"]
    observed_pid = None
    deadline = time.monotonic() + 1.0
    while time.monotonic() < deadline:
        status = call_data(h.mcp, "debug_reduce_repro", {"action": "status", "job_id": job_id})
        if status.get("active_pid"):
            observed_pid = status["active_pid"]
            break
        if status.get("status") != "running":
            break
        time.sleep(0.01)
    first = call_data(h.mcp, "debug_reduce_repro", {"action": "cancel", "job_id": job_id})
    second = call_data(h.mcp, "debug_reduce_repro", {"action": "cancel", "job_id": job_id})
    require(first["cancel_requested"] is True and first["already_cancelled"] is False, f"first cancel: {first}")
    require(second["cancel_requested"] is True and second["already_cancelled"] is True, f"second cancel not idempotent: {second}")
    status = wait_job(h.mcp, job_id, timeout=10, until=("cancelled", "failed", "proven", "unproven"))
    require(status["status"] == "cancelled", f"cancel did not stop job: {status['status']}")
    require(status.get("active_pid") is None, f"active pid retained: {status.get('active_pid')}")
    launches_at_cancel = status["launches_used"]
    time.sleep(0.5)
    after = call_data(h.mcp, "debug_reduce_repro", {"action": "status", "job_id": job_id})
    require(after["launches_used"] == launches_at_cancel, "cancelled job kept scheduling trials")
    if observed_pid:
        gone_deadline = time.monotonic() + 5.0
        alive = True
        while time.monotonic() < gone_deadline:
            try:
                os.kill(observed_pid, 0)
                alive = True
                time.sleep(0.05)
            except ProcessLookupError:
                alive = False
                break
            except PermissionError:
                alive = False
                break
        require(not alive, f"cancelled child {observed_pid} still alive after 5s")
    leftovers = [p.name for p in Path("/tmp").glob(f"*{job_id}*")]
    require(leftovers == [], f"job snapshot directory remained after cancel: {leftovers}")
    # Re-plan and start a fresh task
    plan2 = reduce_plan(
        h.mcp,
        experiment_id,
        steps,
        control_steps=control,
        policy=main_policy(),
        test_name="test_cancel_new.lua",
    )
    started2 = start_job(h.mcp, plan2)
    require(started2["job_id"] != job_id, "new task reused cancelled job id")
    call_data(h.mcp, "debug_reduce_repro", {"action": "cancel", "job_id": started2["job_id"]})
    status2 = wait_job(h.mcp, started2["job_id"], timeout=10, until=("cancelled", "failed", "proven", "unproven"))
    require(status2["status"] == "cancelled", f"new task did not cancel: {status2['status']}")
    return {
        "first_job": job_id,
        "new_job": started2["job_id"],
        "observed_pid": observed_pid,
        "launches_stopped_at": launches_at_cancel,
    }


def case_r16(h: Harness) -> dict:
    work = h.temp / "r16"
    base_project = copy_project(work / "base", "old")
    changed_project = copy_project(work / "changed", "old")
    plugin_file = changed_project / "lua" / "reduction_picker" / "init.lua"
    plugin_file.write_text(plugin_file.read_text(encoding="utf-8") + "\n-- code version change\n", encoding="utf-8")
    steps = [
        wrap("noise_one", {"type": "command", "command": "let g:reduction_noise = 1"}),
        wrap("noise_two", {"type": "command", "command": "let g:reduction_noise = 2"}),
        wrap("noise_three", {"type": "command", "command": "let g:reduction_noise = 3"}),
        wrap(
            "assert_columns",
            {
                "type": "assert",
                "lua": "vim.o.columns",
                "op": "eq",
                "value": 1,
                "message": "cache probe column mismatch",
            },
            locked=True,
        ),
    ]
    policy = {
        "locked_steps": ["assert_columns"],
        "depends_on": {},
    }
    variants = [
        ("base", base_project, "persistent", 20, 48),
        ("backend", base_project, "temporary", 20, 48),
        ("code", changed_project, "persistent", 20, 48),
    ]
    summaries = []
    pids_by_variant = {}
    for name, project, backend, rows, cols in variants:
        exp = experiment_create(h.mcp, project, backend, rows, cols)
        plan = reduce_plan(
            h.mcp,
            exp,
            steps,
            policy=policy,
            test_name=f"test_cache_{name}.lua",
            plugin_module="reduction_picker",
        )
        started = start_job(h.mcp, plan)
        status = wait_job(h.mcp, started["job_id"], timeout=60)
        result = status["result"]
        final = result["final_validation"]
        require(len(final) == 3, f"{name} final validation missing: {final}")
        require(all(trial["cache"] is False for trial in final), f"{name} final validation used cache: {final}")
        require(len({trial["trial_id"] for trial in final}) == 3, f"{name} final trial ids duplicated")
        deletion_ids = {
            trial["trial_id"]
            for record in result["deletions"]
            for trial in record["trials"]
        }
        require(not (deletion_ids & {trial["trial_id"] for trial in final}), f"{name} final validation reused trial ids")
        require(result.get("cache") is not None and "hits" in result["cache"] and "misses" in result["cache"], f"{name} lacks cache stats")
        require(result["cache"]["misses"] > 0, f"{name} did not execute fresh trials: {result['cache']}")
        pids_by_variant[name] = sorted(trial["pid"] for trial in result["baseline_trials"])
        summaries.append(
            {
                "variant": name,
                "status": status["status"],
                "proven": result["proven"],
                "cache": result["cache"],
                "final_cache": [trial["cache"] for trial in final],
                "baseline_signature": result["baseline_signature"],
            }
        )
        call_data(h.mcp, "debug_sandbox", {"action": "destroy", "experiment_id": exp})
    require(
        len({tuple(pids) for pids in pids_by_variant.values()}) == 3,
        f"variants reused baseline processes: {pids_by_variant}",
    )
    return {"variants": summaries}


def case_r17(h: Harness) -> dict:
    work = h.temp / "r17"
    fresh = work / "fresh"
    shutil.copytree(PICKER / "old", fresh)
    require(not (fresh / "tests").exists(), "fresh fixture unexpectedly has tests directory")
    exported = h.main_export_files(fresh)
    actions = {item["path"]: item["action"] for item in exported["files"]}
    test_rel = exported["test_file"]
    require(test_rel == "tests/test_picker_close.lua", f"unexpected test path: {test_rel}")
    require(actions.get(test_rel) == "write", f"test file not written: {actions}")
    require(actions.get("tests/minimal_init.lua") == "write", f"minimal_init missing: {actions}")
    require(actions.get("tests/run_regression.lua") == "write", f"runner missing: {actions}")
    for rel in (test_rel, "tests/minimal_init.lua", "tests/run_regression.lua"):
        content = (fresh / rel).read_text(encoding="utf-8")
        require(str(fresh.resolve()) not in content, f"{rel} embeds an absolute project path")
        require("/tmp/" not in content.replace("NVIM_PLUGIN_DEPS=\"/path/to/mini.nvim,...\"", ""), f"{rel} embeds a temporary path")
    require("tests/minimal_init.lua" in (fresh / test_rel).read_text(encoding="utf-8"), "generated test does not use relative minimal_init path")
    proc, report = run_runner(fresh, test_rel, result_name="r17_result.json")
    require(proc.returncode == 1, f"fresh generated test should fail on old tree: rc={proc.returncode} {proc.stdout}{proc.stderr}")
    require(report.get("cases_executed") == 1, f"generated test not discoverable: {report}")
    require(report.get("reason") == "expected_assertion_failed", f"unexpected failure reason: {report}")
    # Existing entry preservation
    existing = work / "existing"
    shutil.copytree(PICKER / "old", existing)
    (existing / "tests").mkdir(exist_ok=True)
    custom_init = existing / "tests" / "minimal_init.lua"
    custom_runner = existing / "tests" / "run_regression.lua"
    custom_init.write_text("-- user minimal init\n", encoding="utf-8")
    custom_runner.write_text("-- user runner\n", encoding="utf-8")
    init_hash = sha256_file(custom_init)
    runner_hash = sha256_file(custom_runner)
    exported2 = h.main_export_files(existing)
    actions2 = {item["path"]: item["action"] for item in exported2["files"]}
    require(actions2.get("tests/minimal_init.lua") == "preserve", f"minimal_init overwritten: {actions2}")
    require(actions2.get("tests/run_regression.lua") == "preserve", f"runner overwritten: {actions2}")
    require(sha256_file(custom_init) == init_hash, "user minimal_init content changed")
    require(sha256_file(custom_runner) == runner_hash, "user runner content changed")
    require("tests/minimal_init.lua" in exported2.get("preserved", []), f"preserved list missing init: {exported2.get('preserved')}")
    require((existing / "tests" / "test_picker_close.lua").is_file(), "new test file not generated alongside existing entry")
    return {
        "fresh_files": sorted(actions),
        "preserved": exported2.get("preserved", []),
        "discovered_cases": report.get("cases_executed"),
    }


def case_r18(h: Harness) -> dict:
    work = h.temp / "r18"
    project = copy_project(work / "project", "old")
    marker = work / "injected-marker"
    text = (
        "quote\"' back\\slash 中文 🙂 ]]\nsecond line'); "
        f"os.execute('touch {marker}'); --"
    )
    lua_assert = (
        "(function() local lines = vim.api.nvim_buf_get_lines(0, 0, -1, false); "
        "return table.concat(lines, '\\n') end)()"
    )
    steps = [
        wrap("input_text", {"type": "keys", "keys": text, "mode": "insert"}),
        wrap(
            "assert_text",
            {
                "type": "assert",
                "lua": lua_assert,
                "op": "eq",
                "value": text,
                "message": "buffer text must match input literally",
            },
        ),
    ]
    plan = reduce_plan(
        h.mcp,
        h.experiment("old"),
        steps,
        policy={"locked_steps": [], "depends_on": {}},
        test_name="test_text_escape.lua",
        plugin_module=None,
    )
    started = start_job(h.mcp, plan)
    status = wait_job(h.mcp, started["job_id"], timeout=30)
    exported = export_job(
        h.mcp,
        started["job_id"],
        project_root=project,
        write=True,
        test_name="test_text_escape.lua",
    )
    test_path = project / exported["test_file"]
    require(test_path.is_file(), f"generated text test missing: {exported}")
    proc, report = run_runner(project, "tests/test_text_escape.lua", result_name="r18_result.json")
    require(proc.returncode == 0, f"generated text test failed: rc={proc.returncode} {proc.stdout}{proc.stderr} {report}")
    require(report.get("status") == "passed" and report.get("cases_executed") == 1, f"text test report: {report}")
    require(not marker.exists(), "input text was executed as code (marker file created)")
    require("]]" in test_path.read_text(encoding="utf-8"), "long-string terminator text missing from test")
    return {
        "status": status["status"],
        "test_file": exported["test_file"],
        "cases_executed": report["cases_executed"],
        "marker_absent": not marker.exists(),
    }


def case_r19(h: Harness) -> dict:
    work = h.temp / "r19"
    project = copy_project(work / "project", "old")
    main = h.main()
    first = export_job(h.mcp, main["job_id"], project_root=project, write=True)
    first_actions = {item["path"]: item["action"] for item in first["files"]}
    require(first_actions.get("tests/test_picker_close.lua") == "write", f"first export actions: {first_actions}")
    target = project / "tests" / "test_picker_close.lua"
    content_first = target.read_bytes()
    second = export_job(h.mcp, main["job_id"], project_root=project, write=True)
    second_actions = {item["path"]: item["action"] for item in second["files"]}
    require(second["written"] == [], f"idempotent export wrote files again: {second['written']}")
    require(all(action in ("unchanged", "preserve") for action in second_actions.values()), f"second export actions: {second_actions}")
    require(target.read_bytes() == content_first, "idempotent export changed target content")
    # User hand-edit -> conflict, never overwrite
    with target.open("ab") as handle:
        handle.write(b"\n-- user hand edit\n")
    edited_hash = sha256_file(target)
    conflict = expect_error(
        lambda: export_job(h.mcp, main["job_id"], project_root=project, write=True),
        "write_conflict",
    )
    conflict_details = conflict.data.get("details", conflict.data)
    conflicts = conflict_details.get("conflicts", [])
    require(any(item.get("path") == "tests/test_picker_close.lua" for item in conflicts), f"conflict path missing: {conflicts}")
    require(bool(conflict_details.get("patch")), "conflict response lacks patch")
    require(sha256_file(target) == edited_hash, "conflicting export overwrote user edit")
    preview = export_job(h.mcp, main["job_id"], project_root=project, write=False)
    require(any(item.get("path") == "tests/test_picker_close.lua" for item in preview.get("conflicts", [])), f"preview conflict missing: {preview.get('conflicts')}")
    require(target.read_bytes() == content_first + b"\n-- user hand edit\n", "preview changed file")
    # Preview then replace the parent directory with a symlink outside project_root
    swapped = copy_project(work / "swapped", "old")
    outside = work / "outside"
    outside.mkdir(parents=True, exist_ok=True)
    export_job(h.mcp, main["job_id"], project_root=swapped, write=False)
    tests_dir = swapped / "tests"
    if tests_dir.exists():
        shutil.rmtree(tests_dir)
    tests_dir.symlink_to(outside, target_is_directory=True)
    link_err = expect_error(
        lambda: export_job(h.mcp, main["job_id"], project_root=swapped, write=True),
        "path_outside_project",
    )
    require(list(outside.iterdir()) == [], f"escape wrote outside project root: {list(outside.iterdir())}")
    require(link_err.data.get("error_type") == "path_outside_project" or link_err.data.get("details", {}).get("error_type") == "path_outside_project", f"link error type: {link_err.data}")
    return {
        "idempotent": True,
        "conflict_paths": [item["path"] for item in conflicts],
        "symlink_rejected": True,
    }


def _mutate_and_run(base_project: Path, work: Path, name: str, mutate) -> tuple[subprocess.CompletedProcess, dict, Path]:
    project = work / name
    shutil.copytree(base_project, project)
    test_path = project / "tests" / "test_picker_close.lua"
    mutate(project, test_path)
    proc, report = run_runner(project, "tests/test_picker_close.lua", result_name=f"{name}_result.json")
    return proc, report, test_path


def case_r20(h: Harness) -> dict:
    work = h.temp / "r20"
    base = copy_project(work / "base", "old")
    h.main_export_files(base)
    results = {}

    def mutate_tautology(project: Path, test_path: Path) -> None:
        text = test_path.read_text(encoding="utf-8")
        text = "local __t = true\nif __t then MiniTest.expect.equality(true, true) end\n" + text
        test_path.write_text(text, encoding="utf-8")

    proc, report, _ = _mutate_and_run(base, work, "tautology", mutate_tautology)
    require(proc.returncode == 4 and report.get("reason") == "invalid_assertion", f"tautology not rejected: rc={proc.returncode} {report}")
    results["tautology"] = report["reason"]

    def mutate_syntax(project: Path, test_path: Path) -> None:
        test_path.write_text(test_path.read_text(encoding="utf-8") + "\nlocal = broken\n", encoding="utf-8")

    proc, report, _ = _mutate_and_run(base, work, "syntax", mutate_syntax)
    require(proc.returncode == 4 and report.get("reason") == "invalid_test_syntax", f"syntax error not rejected: rc={proc.returncode} {report}")
    results["syntax"] = report["reason"]

    def mutate_zero(project: Path, test_path: Path) -> None:
        test_path.write_text("return {}\n", encoding="utf-8")

    proc, report, _ = _mutate_and_run(base, work, "zero", mutate_zero)
    require(proc.returncode == 4 and report.get("reason") == "zero_tests", f"zero tests not rejected: rc={proc.returncode} {report}")
    results["zero_tests"] = report["reason"]

    def mutate_missing_baseline(project: Path, test_path: Path) -> None:
        test_path.write_text(
            test_path.read_text(encoding="utf-8")
            + "\n-- reference tests/__screenshots__/missing.png\n",
            encoding="utf-8",
        )

    proc, report, _ = _mutate_and_run(base, work, "baseline_missing", mutate_missing_baseline)
    require(proc.returncode == 4 and report.get("reason") == "invalid_baseline", f"missing baseline not rejected: rc={proc.returncode} {report}")
    results["baseline_missing"] = report["reason"]

    def mutate_wrong_baseline(project: Path, test_path: Path) -> None:
        shot_dir = project / "tests" / "__screenshots__"
        shot_dir.mkdir(parents=True, exist_ok=True)
        image = shot_dir / "wrong.png"
        image.write_bytes(b"fake-baseline")
        (shot_dir / "wrong.png.sha256").write_text("0" * 64 + "\n", encoding="utf-8")
        test_path.write_text(
            test_path.read_text(encoding="utf-8")
            + "\n-- reference tests/__screenshots__/wrong.png\n",
            encoding="utf-8",
        )

    proc, report, _ = _mutate_and_run(base, work, "baseline_wrong", mutate_wrong_baseline)
    require(proc.returncode == 4 and report.get("reason") == "invalid_baseline", f"wrong baseline not rejected: rc={proc.returncode} {report}")
    require(sha256_text("fake-baseline") != "0" * 64, "sanity")
    # Pointer to the existing baseline is never refreshed automatically
    img = work / "baseline_wrong" / "tests" / "__screenshots__" / "wrong.png"
    require(img.read_bytes() == b"fake-baseline", "baseline image was modified")
    results["baseline_wrong"] = report["reason"]
    # Export-time validation rejects a tautological extra test before writing
    main = h.main()
    preview_project = copy_project(work / "exportcheck", "old")
    tautology_test = [
        wrap("tautology", {"type": "assert", "lua": "true", "op": "truthy"})
    ]
    err = expect_error(
        lambda: export_job(
            h.mcp,
            main["job_id"],
            project_root=preview_project,
            write=True,
            extra_tests=[{"name": "bad_tautology", "steps": tautology_test}],
        ),
        "invalid_assertion",
        "tautological",
    )
    require(not (preview_project / "tests" / "bad_tautology.lua").exists(), "rejected test was written")
    require(list((preview_project / "tests").iterdir()) == [], "rejected export wrote files")
    results["export_tautology"] = "invalid_assertion"
    return results


def case_r21(h: Harness) -> dict:
    work = h.temp / "r21"
    project = copy_project(work / "project", "old")
    h.main_export_files(project)
    test_file = "tests/test_picker_close.lua"
    proc, report = run_runner(
        project,
        test_file,
        result_name="r21_offline.json",
        minimal_env=True,
        deps=str(MINI_TEST),
    )
    require(proc.returncode == 1, f"offline run on old tree: rc={proc.returncode} {proc.stdout}{proc.stderr}")
    require(report.get("cases_executed") == 1, f"offline test count wrong: {report}")
    require(report.get("reason") == "expected_assertion_failed", f"offline failure reason: {report}")
    require(report.get("cleanup", {}).get("child_closed") is True, f"child not cleaned up: {report.get('cleanup')}")
    require(
        Path(report.get("plugin_source", "")).resolve().is_relative_to(project.resolve()),
        f"offline plugin source escaped project tree: {report.get('plugin_source')}",
    )
    # Remove the local dependency -> BLOCKED, must not claim pass/fail
    proc_missing, report_missing = run_runner(
        project,
        test_file,
        result_name="r21_missing_dep.json",
        minimal_env=True,
        deps="",
    )
    require(proc_missing.returncode == 3, f"missing dependency not BLOCKED: rc={proc_missing.returncode} {report_missing}")
    require(report_missing.get("status") == "blocked", f"missing dependency status: {report_missing}")
    require(report_missing.get("reason") == "missing_dependency", f"missing dependency reason: {report_missing}")
    return {
        "offline_cases": report.get("cases_executed"),
        "offline_exit": proc.returncode,
        "missing_dependency_exit": proc_missing.returncode,
    }


def _prepare_matrix_projects(h: Harness, work: Path) -> tuple[Path, dict[str, Path], dict]:
    template = copy_project(work / "template", "old")
    main = h.main()
    exported = export_job(
        h.mcp,
        main["job_id"],
        project_root=template,
        write=True,
        extra_tests=[
            {"name": "test_english", "steps": picker_steps(query="alpha", width=48, noise=False)},
            {"name": "test_async", "steps": async_extra_steps()},
        ],
    )
    tests_dir = template / "tests"
    versions: dict[str, Path] = {}
    old_project = work / "version-old"
    shutil.copytree(PICKER / "old", old_project)
    shutil.copytree(tests_dir, old_project / "tests")
    versions["old"] = old_project
    fixed_project = work / "version-fixed"
    shutil.copytree(PICKER / "fixed", fixed_project)
    shutil.copytree(tests_dir, fixed_project / "tests")
    versions["fixed"] = fixed_project
    reverted_project = work / "version-reverted"
    shutil.copytree(PICKER / "fixed", reverted_project)
    revert_fix(reverted_project)
    shutil.copytree(tests_dir, reverted_project / "tests")
    versions["reverted"] = reverted_project
    require(
        sha256_file(reverted_project / "lua" / "reduction_picker" / "init.lua")
        == sha256_file(old_project / "lua" / "reduction_picker" / "init.lua"),
        "reverted tree does not match old implementation",
    )
    require(
        sha256_file(fixed_project / "lua" / "reduction_picker" / "init.lua")
        != sha256_file(old_project / "lua" / "reduction_picker" / "init.lua"),
        "fixed tree does not differ from old implementation",
    )
    return template, versions, exported


def case_r22(h: Harness) -> dict:
    work = h.temp / "r22"
    template, versions, exported = _prepare_matrix_projects(h, work)
    test_files = ["tests/test_picker_close.lua", "tests/test_picker_close_control.lua", "tests/test_english.lua"]
    before_hashes = {
        version: {name: sha256_file(path / name) for name in test_files}
        for version, path in versions.items()
    }
    runner_hash = sha256_file(template / "tests" / "run_regression.lua")
    cells = []
    for version, project in versions.items():
        for test_file in test_files:
            for round_index in range(3):
                proc, report = run_runner(
                    project,
                    test_file,
                    result_name=f"{version}-{Path(test_file).stem}-{round_index}.json",
                )
                expected_fail = version in ("old", "reverted") and test_file == "tests/test_picker_close.lua"
                if expected_fail:
                    require(
                        proc.returncode == 1,
                        f"{version} {test_file} round {round_index} expected failure: rc={proc.returncode} {proc.stdout}{proc.stderr}",
                    )
                    require(report.get("reason") == "expected_assertion_failed", f"failure reason: {report}")
                    require(report.get("assertion_id") == "assert_float_closed", f"assertion id: {report}")
                    require(report.get("expected") == 0 and report.get("actual") == 1, f"failure diff: {report}")
                    require(report.get("cases_executed") == 1 and report.get("cases_failed") == 1, f"case counts: {report}")
                else:
                    require(
                        proc.returncode == 0,
                        f"{version} {test_file} round {round_index} expected pass: rc={proc.returncode} {proc.stdout}{proc.stderr} {report}",
                    )
                    require(report.get("status") == "passed", f"pass status: {report}")
                    require(report.get("cases_executed") == 1 and report.get("cases_failed", 0) == 0, f"pass counts: {report}")
                require(report.get("cleanup", {}).get("child_closed") is True, f"cleanup failed: {report.get('cleanup')}")
                plugin_source = Path(report.get("plugin_source", "")).resolve()
                require(plugin_source.is_relative_to(project.resolve()), f"plugin source outside tree: {plugin_source}")
                cells.append(
                    {
                        "version": version,
                        "test": Path(test_file).name,
                        "round": round_index,
                        "exit": proc.returncode,
                        "reason": report.get("reason"),
                    }
                )
    after_hashes = {
        version: {name: sha256_file(path / name) for name in test_files}
        for version, path in versions.items()
    }
    require(before_hashes == after_hashes, "test files were modified during the matrix")
    require(sha256_file(template / "tests" / "run_regression.lua") == runner_hash, "runner modified during matrix")
    require(len(cells) == 27, f"expected 27 matrix cells, got {len(cells)}")
    require(sum(1 for cell in cells if cell["exit"] == 1) == 6, "expected 6 failing cells (old/reverted main x3)")
    return {"cells": len(cells), "expected_failures": 6, "hashes_stable": True}


def case_r23(h: Harness) -> dict:
    work = h.temp / "r23"
    template, versions, _ = _prepare_matrix_projects(h, work)
    test_file = "tests/test_async.lua"
    before_hash = sha256_file(versions["fixed"] / test_file)
    summary = {}
    for version in ("old", "fixed", "reverted"):
        project = versions[version]
        outcomes = []
        for round_index in range(3):
            proc, report = run_runner(
                project,
                test_file,
                result_name=f"async-{version}-{round_index}.json",
            )
            if version == "fixed":
                require(proc.returncode == 0, f"fixed async should pass: rc={proc.returncode} {report}")
                require(report.get("status") == "passed", f"fixed async report: {report}")
                notes = " ".join(note for case in report.get("cases", []) for note in case.get("notes", []))
                require("NVIM_MCP_SIGNAL" in notes, f"fixed async lacks callback completion evidence: {report}")
                require('"callback_done":true' in notes, f"callback completion flag missing: {notes}")
                full = (project / "tests" / f"async-{version}-{round_index}.json").read_text(encoding="utf-8")
                require("NVIM_MCP_SIGNAL" in full, "signal evidence missing from raw report")
            else:
                require(proc.returncode == 1, f"{version} async should fail: rc={proc.returncode} {report}")
                require(report.get("reason") == "expected_assertion_failed", f"{version} reason: {report}")
                require(report.get("assertion_id") == "assert_no_async_error", f"{version} assertion: {report}")
                require(report.get("expected") == "none", f"{version} expected: {report}")
                require(report.get("actual") == "exception:Invalid window id", f"{version} actual: {report}")
                signals = report.get("signals") or {}
                require(signals.get("callback_done") is True, f"{version} lacks callback_done evidence: {report}")
                require(signals.get("errors", 0) >= 1, f"{version} lacks captured exception evidence: {signals}")
            outcomes.append(proc.returncode)
        summary[version] = outcomes
    require(sha256_file(versions["fixed"] / test_file) == before_hash, "async test file modified")
    return {"outcomes": summary, "test_file": test_file}


def case_r24(h: Harness) -> dict:
    raise CaseBlocked(
        "real Agent end-to-end reduction/generation plus an authorized historical defect sample "
        "need 48 independent Agent runs and a user-authorized historical repository. Rerun with "
        "the real Agent harness: python3 tests/accept_reduction.py --case R24 --json"
    )


CASE_FUNCS = {
    "R01": case_r01,
    "R02": case_r02,
    "R03": case_r03,
    "R04": case_r04,
    "R05": case_r05,
    "R06": case_r06,
    "R07": case_r07,
    "R08": case_r08,
    "R09": case_r09,
    "R10": case_r10,
    "R11": case_r11,
    "R12": case_r12,
    "R13": case_r13,
    "R14": case_r14,
    "R15": case_r15,
    "R16": case_r16,
    "R17": case_r17,
    "R18": case_r18,
    "R19": case_r19,
    "R20": case_r20,
    "R21": case_r21,
    "R22": case_r22,
    "R23": case_r23,
    "R24": case_r24,
}


def fixture_tree_digest() -> str:
    return tree_digest(FIXTURES)


def main() -> int:
    parser = argparse.ArgumentParser(description="Plan 02 reduction acceptance checks")
    parser.add_argument("--case", action="append", default=[])
    parser.add_argument("--suite", choices=["deterministic", "all"], default=None)
    parser.add_argument("--all", action="store_true")
    parser.add_argument("--json", action="store_true")
    args = parser.parse_args()

    selected: list[str]
    if args.case:
        selected = args.case
        for case in selected:
            if case not in CASES:
                parser.error(f"unknown case {case}")
    elif args.all or args.suite == "all":
        selected = CASES
    else:
        selected = [case for case in CASES if case not in REAL_AGENT_CASES]
    # preserve case order and reject accidental duplicates
    selected = sorted(set(selected), key=CASES.index)
    if not selected:
        parser.error("no cases selected")

    fixture_before = fixture_tree_digest()
    results: list[dict] = []
    had_failure = False
    had_blocked = False
    h = harness()
    try:
        for case in selected:
            started = time.monotonic()
            if case in REAL_AGENT_CASES:
                try:
                    CASE_FUNCS[case](h)
                except CaseBlocked as exc:
                    had_blocked = True
                    results.append(
                        {
                            "id": case,
                            "status": "BLOCKED",
                            "reason": str(exc),
                            "elapsed_ms": int((time.monotonic() - started) * 1000),
                        }
                    )
                continue
            try:
                details = CASE_FUNCS[case](h)
                results.append(
                    {
                        "id": case,
                        "status": "PASS",
                        "details": details,
                        "elapsed_ms": int((time.monotonic() - started) * 1000),
                    }
                )
            except CaseBlocked as exc:
                had_blocked = True
                results.append(
                    {
                        "id": case,
                        "status": "BLOCKED",
                        "reason": str(exc),
                        "elapsed_ms": int((time.monotonic() - started) * 1000),
                    }
                )
            except Exception as exc:  # noqa: BLE001 - report every failure
                had_failure = True
                results.append(
                    {
                        "id": case,
                        "status": "FAIL",
                        "error": f"{type(exc).__name__}: {exc}",
                        "elapsed_ms": int((time.monotonic() - started) * 1000),
                    }
                )
    finally:
        h.close()

    fixture_after = fixture_tree_digest()
    fixture_unchanged = fixture_before == fixture_after
    if not fixture_unchanged:
        had_failure = True
    summary = {
        "PASS": sum(1 for item in results if item["status"] == "PASS"),
        "FAIL": sum(1 for item in results if item["status"] == "FAIL"),
        "BLOCKED": sum(1 for item in results if item["status"] == "BLOCKED"),
        "SKIP": 0,
    }
    payload = {
        "candidate": {
            "workspace": str(ROOT),
            "binary": binary(),
            "binary_sha256": sha256_file(Path(binary())),
        },
        "fixture_tree_unchanged": fixture_unchanged,
        "fixture_tree_digest": fixture_after,
        "summary": summary,
        "cases": results,
    }
    if args.json:
        print(json.dumps(payload, ensure_ascii=False, indent=2))
    else:
        for item in results:
            line = f"{item['id']} {item['status']}"
            if item.get("error"):
                line += f" {item['error']}"
            elif item.get("reason"):
                line += f" {item['reason']}"
            print(line)
        print(f"SUMMARY PASS={summary['PASS']} FAIL={summary['FAIL']} BLOCKED={summary['BLOCKED']} SKIP=0")
    if had_failure:
        return 1
    if had_blocked:
        return 3
    return 0


if __name__ == "__main__":
    sys.exit(main())
