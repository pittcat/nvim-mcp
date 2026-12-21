#!/usr/bin/env python3
"""Deterministic and human-gated acceptance checks for plan 01 diagnostics.

Supports:
  python3 tests/accept_diagnostics.py --all --json
  python3 tests/accept_diagnostics.py --suite deterministic --json
  python3 tests/accept_diagnostics.py --case D01 --json

Exit codes: 0 all selected PASS, 1 failure, 2 argument error, 3 blocked/missing.
Real-Agent blind evaluation (D23) is always reported BLOCKED here because it
needs 48 independent model runs; the exact rerun command is included.
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(Path(__file__).resolve().parent))
import live_debug_eval as live  # noqa: E402

CASES = [f"D{i:02d}" for i in range(1, 25)]
REAL_AGENT_CASES = {"D23"}

class CaseBlocked(RuntimeError):
    pass

class CaseFailed(AssertionError):
    pass

def require(condition: bool, message: str) -> None:
    if not condition:
        raise CaseFailed(message)

def binary() -> str:
    return live.find_binary()

def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])

class FixtureTarget:
    def __init__(self, work: Path, name: str, fixture: str = "", rtp: Path | None = None):
        self.work = work
        self.name = name
        self.fixture = fixture
        self.rtp = rtp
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
        if self.rtp is not None:
            args += ["--cmd", f"lua vim.opt.rtp:append([[{self.rtp}]])"]
        self.process = subprocess.Popen(
            args,
            cwd=self.work,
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
        raise CaseFailed(f"fixture nvim did not listen on {self.socket}")

    def __exit__(self, *args: object) -> None:
        if self.process is not None:
            try:
                self.process.kill()
                self.process.wait(timeout=3)
            except (ProcessLookupError, subprocess.TimeoutExpired):
                pass

    @property
    def pid(self) -> int:
        require(self.process is not None, "fixture process not started")
        return int(self.process.pid)

def exec_lua(mcp: live.McpProcess, cid: str, code: str) -> object:
    response = mcp.call("exec_lua", {"connection_id": cid, "format": "json", "code": code})
    if isinstance(response, dict) and "result" in response:
        return response["result"]
    return response

def diagnose(mcp: live.McpProcess, cid: str, topic: str, target: dict, **extra: object) -> dict:
    args = {"connection_id": cid, "topic": topic, "target": target}
    args.update(extra)
    return mcp.call("diagnose", args)

def expect_error(fn, error_types: set[str], contains: str = "") -> dict:
    try:
        fn()
    except live.McpError as exc:
        data = exc.data
        require(
            data.get("error_type") in error_types,
            f"expected error_type in {sorted(error_types)}, got {exc.text}",
        )
        if contains:
            require(contains in exc.text, f"error lacks {contains!r}: {exc.text}")
        return data
    raise CaseFailed(f"expected error {sorted(error_types)} but call succeeded")

def evidence_values(response: dict) -> list[dict]:
    return [item for item in response.get("evidence", []) if isinstance(item, dict)]

def full_evidence(mcp: live.McpProcess, cid: str, response: dict) -> list[dict]:
    records = list(evidence_values(response))
    cursor = response.get("page", {}).get("next_cursor")
    revision = response.get("revision")
    while cursor:
        page = mcp.call(
            "diagnose",
            {
                "connection_id": cid,
                "action": "page",
                "revision": revision,
                "cursor": cursor,
                "limit": 50,
            },
        )
        records.extend(evidence_values(page))
        cursor = page.get("page", {}).get("next_cursor")
    return records

def make_plugin(work: Path, name: str, body: str) -> Path:
    plugin = work / f"plugin-{name}"
    (plugin / "lua").mkdir(parents=True, exist_ok=True)
    (plugin / "lua" / f"{name}.lua").write_text(body, encoding="utf-8")
    return plugin

CASES_IMPL = {}

def case(cid: str):
    def decorator(fn):
        CASES_IMPL[cid] = fn
        return fn
    return decorator


def kill_child_process(parent_pid: int, needle: str) -> None:
    for entry in Path("/proc").iterdir():
        if not entry.name.isdigit():
            continue
        try:
            stat = (entry / "stat").read_text(encoding="utf-8")
            after = stat.rsplit(")", 1)[1].strip().split()
            ppid = int(after[1])
            if ppid != parent_pid:
                continue
            cmdline = (entry / "cmdline").read_bytes().decode("utf-8", errors="replace")
            if needle in cmdline:
                os.kill(int(entry.name), 15)
        except (OSError, ValueError, IndexError):
            continue

@case("D01")
def d01() -> dict:
    with tempfile.TemporaryDirectory(prefix="diag-d01-") as td:
        temp = Path(td)
        fixture = """
_G.callback_count = 0
vim.keymap.set('n', '<F6>', function() _G.callback_count = _G.callback_count + 1 end, { desc = 'global' })
_G.buf_a = vim.api.nvim_create_buf(true, false)
_G.buf_b = vim.api.nvim_create_buf(true, false)
vim.api.nvim_buf_set_name(_G.buf_a, 'a.txt')
vim.api.nvim_buf_set_name(_G.buf_b, 'b.txt')
vim.keymap.set('n', '<F6>', function() _G.callback_count = _G.callback_count + 1 end, { buffer = _G.buf_a, desc = 'local' })
vim.api.nvim_win_set_buf(0, _G.buf_a)
"""
        with FixtureTarget(temp, "t", fixture) as target:
            mcp = live.McpProcess(binary(), temp)
            try:
                cid = live.connect(mcp, target)
                bufs = exec_lua(mcp, cid, "return {_G.buf_a, _G.buf_b}")
                a, b = bufs
                win_before = exec_lua(mcp, cid, "return vim.api.nvim_get_current_win()")
                ra = diagnose(mcp, cid, "keymap", {"mode": "n", "lhs": "<F6>", "buffer": a})
                require(ra["status"] == "explained", f"A status: {ra}")
                require(any("shadows" in item.get("claim", "") for item in ra["inferred"]), f"A inference: {ra}")
                rb = diagnose(mcp, cid, "keymap", {"mode": "n", "lhs": "<F6>", "buffer": b})
                require(rb["status"] == "explained", f"B status: {rb}")
                require(not any("shadows" in item.get("claim", "") for item in rb["inferred"]), f"B must not shadow: {rb}")
                win_after = exec_lua(mcp, cid, "return vim.api.nvim_get_current_win()")
                require(win_before == win_after, "window focus changed")
                count = exec_lua(mcp, cid, "return _G.callback_count")
                require(count == 0, f"callback ran: {count}")
                return {"a_status": ra["status"], "b_status": rb["status"], "callback_count": count}
            finally:
                mcp.close()

@case("D02")
def d02() -> dict:
    with tempfile.TemporaryDirectory(prefix="diag-d02-") as td:
        temp = Path(td)
        fixture = """
_G.callback_count = 0
vim.keymap.set('i', '<F6>', function() _G.callback_count = _G.callback_count + 1 end, { desc = 'insert only' })
"""
        with FixtureTarget(temp, "t", fixture) as target:
            mcp = live.McpProcess(binary(), temp)
            try:
                cid = live.connect(mcp, target)
                rn = diagnose(mcp, cid, "keymap", {"mode": "n", "lhs": "<F6>"})
                require(rn["status"] == "explained", f"n status: {rn}")
                require(any("other mode" in item.get("claim", "") for item in rn["inferred"]), f"other mode hint: {rn}")
                ri = diagnose(mcp, cid, "keymap", {"mode": "i", "lhs": "<F6>"})
                require(ri["status"] == "explained", f"i status: {ri}")
                count = exec_lua(mcp, cid, "return _G.callback_count")
                require(count == 0, f"callback ran: {count}")
                return {"n": rn["status"], "i": ri["status"]}
            finally:
                mcp.close()

@case("D03")
def d03() -> dict:
    with tempfile.TemporaryDirectory(prefix="diag-d03-") as td:
        temp = Path(td)
        fixture = """
_G.expr_count = 0
vim.g.mapleader = ' '
vim.keymap.set('n', '<leader>zz', function() _G.expr_count = _G.expr_count + 1; return 'x' end, { expr = true, desc = 'expr mapping' })
"""
        with FixtureTarget(temp, "t", fixture) as target:
            mcp = live.McpProcess(binary(), temp)
            try:
                cid = live.connect(mcp, target)
                r1 = diagnose(mcp, cid, "keymap", {"mode": "n", "lhs": "<leader>zz"}, detail="normal")
                r2 = diagnose(mcp, cid, "keymap", {"mode": "n", "lhs": "<Space>zz"}, detail="normal")
                require(r1["status"] == "explained" and r2["status"] == "explained", f"status: {r1} {r2}")
                eff1 = next((e for e in evidence_values(r1) if e.get("kind") == "keymap_effective"), None)
                eff2 = next((e for e in evidence_values(r2) if e.get("kind") == "keymap_effective"), None)
                require(eff1 and eff2, "effective evidence missing")
                require(eff1["value"]["desc"] == eff2["value"]["desc"], "symbol and actual key resolved differently")
                require(eff1["value"]["definition"] == eff2["value"]["definition"], "symbol and actual key source differ")
                require(eff1["value"]["expr"] is True, "expr flag missing")
                require(any(item.get("kind") == "history_not_observed" for item in r1["unknown"]), "history gap missing")
                count = exec_lua(mcp, cid, "return _G.expr_count")
                require(count == 0, f"expression ran: {count}")
                return {"desc": eff1["value"]["desc"], "expr": eff1["value"]["expr"]}
            finally:
                mcp.close()

@case("D04")
def d04() -> dict:
    with tempfile.TemporaryDirectory(prefix="diag-d04-") as td:
        temp = Path(td)
        fixture = """
_G.buf = vim.api.nvim_get_current_buf()
vim.wo.wrap = true
vim.cmd('vsplit')
local wins = vim.api.nvim_list_wins()
_G.win1 = wins[1]
_G.win2 = wins[2]
vim.api.nvim_win_call(_G.win2, function() vim.wo.wrap = false end)
_G.other = vim.api.nvim_create_buf(true, false)
vim.api.nvim_set_current_win(_G.win1)
"""
        with FixtureTarget(temp, "t", fixture) as target:
            mcp = live.McpProcess(binary(), temp)
            try:
                cid = live.connect(mcp, target)
                ids = exec_lua(mcp, cid, "return {_G.buf, _G.win1, _G.win2, _G.other}")
                buf, win1, win2, other = ids
                r1 = diagnose(mcp, cid, "option", {"name": "wrap", "buffer": buf, "window": win1}, detail="normal")
                r2 = diagnose(mcp, cid, "option", {"name": "wrap", "buffer": buf, "window": win2}, detail="normal")
                v1 = next(e["value"]["value"] for e in evidence_values(r1) if e.get("kind") == "option_value")
                v2 = next(e["value"]["value"] for e in evidence_values(r2) if e.get("kind") == "option_value")
                require(v1 is True and v2 is False, f"window values wrong: {v1} {v2}")
                expect_error(
                    lambda: diagnose(mcp, cid, "option", {"name": "wrap", "buffer": other, "window": win1}),
                    {"conflicting_target"},
                )
                focus = exec_lua(mcp, cid, "return vim.api.nvim_get_current_win()")
                require(focus == win1, "focus drifted")
                return {"win1": v1, "win2": v2}
            finally:
                mcp.close()

@case("D05")
def d05() -> dict:
    with tempfile.TemporaryDirectory(prefix="diag-d05-") as td:
        temp = Path(td)
        fixture = """
_G.command_count = 0
vim.api.nvim_create_user_command('Demo', function() _G.command_count = _G.command_count + 1 end, {})
_G.buf = vim.api.nvim_get_current_buf()
vim.api.nvim_buf_create_user_command(_G.buf, 'Demo', function() _G.command_count = _G.command_count + 1 end, {})
"""
        with FixtureTarget(temp, "t", fixture) as target:
            mcp = live.McpProcess(binary(), temp)
            try:
                cid = live.connect(mcp, target)
                buf = exec_lua(mcp, cid, "return _G.buf")
                r1 = diagnose(mcp, cid, "command", {"name": "Demo", "buffer": buf}, detail="normal")
                require(any("shadows" in item.get("claim", "") for item in r1["inferred"]), f"shadow missing: {r1}")
                exec_lua(mcp, cid, "vim.api.nvim_buf_del_user_command(_G.buf, 'Demo'); return true")
                r2 = diagnose(mcp, cid, "command", {"name": "Demo", "buffer": buf}, detail="normal")
                defs2 = [e for e in evidence_values(r2) if e.get("kind") == "command_definition"]
                require(len(defs2) == 1 and defs2[0]["value"]["scope"] == "global", f"not back to global: {r2}")
                count = exec_lua(mcp, cid, "return _G.command_count")
                require(count == 0, f"command executed: {count}")
                return {"before": r1["status"], "after": r2["status"]}
            finally:
                mcp.close()

@case("D06")
def d06() -> dict:
    with tempfile.TemporaryDirectory(prefix="diag-d06-") as td:
        temp = Path(td)
        plugin = make_plugin(temp, "counter_plugin", "error('module must not load during diagnosis')\n")
        fixture = """
_G.counter_plugin_loads = 0
_G.counter_plugin_health = 0
"""
        with FixtureTarget(temp, "t", fixture, rtp=plugin) as target:
            mcp = live.McpProcess(binary(), temp)
            try:
                cid = live.connect(mcp, target)
                exec_lua(mcp, cid, "package.loaded['counter_plugin'] = nil; return true")
                r = diagnose(mcp, cid, "plugin", {"name": "counter_plugin", "module": "counter_plugin"}, detail="normal")
                require(r["status"] in {"explained", "partial"}, f"status: {r}")
                disc = next(e for e in evidence_values(r) if e.get("kind") == "plugin_discovery")
                loaded = next(e for e in evidence_values(r) if e.get("kind") == "plugin_loaded")
                require(disc["value"]["installed"] is True and disc["value"]["candidates"], f"discovery: {disc}")
                require(loaded["value"]["loaded"] is False, f"loaded: {loaded}")
                require(exec_lua(mcp, cid, "return package.loaded['counter_plugin'] == nil") is True, "module was loaded")
                require(exec_lua(mcp, cid, "return _G.counter_plugin_health") == 0, "health check ran")
                require(any("not loaded" in item.get("claim", "") for item in r["inferred"]), f"discovery/load inference missing: {r}")
                return {"status": r["status"], "installed": True, "loaded": False}
            finally:
                mcp.close()

@case("D07")
def d07() -> dict:
    with tempfile.TemporaryDirectory(prefix="diag-d07-") as td:
        temp = Path(td)
        fixture = """
_G.diag_fixture_config = { default = 80, user = 100, cache = 120, effective = 120 }
package.loaded['diagnosis_fixture'] = {
  config = _G.diag_fixture_config,
  backend = 'fixture-backend',
  dependency_loaded = true,
}
"""
        with FixtureTarget(temp, "t", fixture) as target:
            mcp = live.McpProcess(binary(), temp)
            try:
                cid = live.connect(mcp, target)
                r1 = diagnose(mcp, cid, "plugin", {"name": "diagnosis_fixture", "module": "diagnosis_fixture"}, detail="normal")
                layers = {e["value"]["layer"]: e["value"]["value"] for e in evidence_values(r1) if e.get("kind") == "plugin_config_layer"}
                require(layers == {"default": 80, "user": 100, "cache": 120, "effective": 120}, f"layers: {layers}")
                exec_lua(mcp, cid, "_G.diag_fixture_config.effective = 48; package.loaded['diagnosis_fixture'].dependency_loaded = false; return true")
                r2 = diagnose(mcp, cid, "plugin", {"name": "diagnosis_fixture", "module": "diagnosis_fixture"}, detail="normal")
                layers2 = {e["value"]["layer"]: e["value"]["value"] for e in evidence_values(r2) if e.get("kind") == "plugin_config_layer"}
                require(layers2["effective"] == 48 and layers2["cache"] == 120, f"layers2: {layers2}")
                dep = next(e for e in evidence_values(r2) if e.get("kind") == "plugin_dependency")
                require(dep["value"]["dependency_loaded"] is False, f"dependency: {dep}")
                require(any("dependency" in item.get("claim", "") for item in r2["inferred"]), f"inference missing: {r2}")
                return {"layers": layers, "layers_after": layers2}
            finally:
                mcp.close()

@case("D08")
def d08() -> dict:
    with tempfile.TemporaryDirectory(prefix="diag-d08-") as td:
        temp = Path(td)
        fixture = """
_G.autocmd_count = 0
_G.txt_buf = vim.api.nvim_create_buf(true, false)
vim.api.nvim_buf_set_name(_G.txt_buf, 'sample.txt')
_G.lua_buf = vim.api.nvim_create_buf(true, false)
vim.api.nvim_buf_set_name(_G.lua_buf, 'sample.lua')
vim.api.nvim_create_autocmd('BufWritePost', {
  pattern = '*.lua',
  callback = function() _G.autocmd_count = _G.autocmd_count + 1 end,
})
"""
        with FixtureTarget(temp, "t", fixture) as target:
            mcp = live.McpProcess(binary(), temp)
            try:
                cid = live.connect(mcp, target)
                txt, lua_buf = exec_lua(mcp, cid, "return {_G.txt_buf, _G.lua_buf}")
                rt = diagnose(mcp, cid, "autocmd", {"event": "BufWritePost", "buffer": txt}, detail="normal")
                rl = diagnose(mcp, cid, "autocmd", {"event": "BufWritePost", "buffer": lua_buf}, detail="normal")
                require(rt["status"] == "explained", f"txt: {rt}")
                require(rl["status"] == "explained", f"lua: {rl}")
                require(any(item.get("claim", "").startswith("no registered") for item in rt["inferred"]), f"txt inference: {rt}")
                require(any("matches the target buffer" in item.get("claim", "") for item in rl["inferred"]), f"lua inference: {rl}")
                require(exec_lua(mcp, cid, "return _G.autocmd_count") == 0, "autocmd ran")
                exec_lua(mcp, cid, "vim.api.nvim_create_autocmd('BufWritePost', { pattern = '{a,b}.lua', callback = function() end }); return true")
                rc = diagnose(mcp, cid, "autocmd", {"event": "BufWritePost", "buffer": lua_buf})
                require(rc["status"] == "partial", f"complex status: {rc}")
                require(any(item.get("kind") == "autocmd_match_unknown" for item in rc["unknown"]), f"complex unknown: {rc}")
                return {"txt": rt["status"], "lua": rl["status"], "complex": rc["status"]}
            finally:
                mcp.close()

@case("D09")
def d09() -> dict:
    with tempfile.TemporaryDirectory(prefix="diag-d09-") as td:
        temp = Path(td)
        server_script = temp / "minimal_lsp.py"
        server_script.write_text(
            "import sys, json\n"
            "def send(obj):\n"
            "    body=json.dumps(obj).encode()\n"
            "    sys.stdout.buffer.write(f'Content-Length: {len(body)}\\r\\n\\r\\n'.encode()+body)\n"
            "    sys.stdout.buffer.flush()\n"
            "while True:\n"
            "    headers={}\n"
            "    while True:\n"
            "        line=sys.stdin.buffer.readline()\n"
            "        if not line: sys.exit(0)\n"
            "        if line in (b'\\r\\n', b'\\n'): break\n"
            "        k,_,v=line.decode().partition(':'); headers[k.lower()]=v.strip()\n"
            "    n=int(headers.get('content-length','0'))\n"
            "    msg=json.loads(sys.stdin.buffer.read(n))\n"
            "    if 'id' in msg:\n"
            "        method=msg.get('method')\n"
            "        if method=='initialize':\n"
            "            send({'jsonrpc':'2.0','id':msg['id'],'result':{'capabilities':{'textDocumentSync':1},'serverInfo':{'name':'minimal-lsp','version':'0.1'}}})\n"
            "        elif method=='shutdown':\n"
            "            send({'jsonrpc':'2.0','id':msg['id'],'result':None})\n"
            "        else:\n"
            "            send({'jsonrpc':'2.0','id':msg['id'],'result':None})\n",
            encoding="utf-8",
        )
        fixture = f"""
_G.a = vim.api.nvim_create_buf(true, false)
vim.api.nvim_buf_set_name(_G.a, 'a.go')
_G.b = vim.api.nvim_create_buf(true, false)
vim.api.nvim_buf_set_name(_G.b, 'b.go')
vim.api.nvim_win_set_buf(0, _G.a)
_G.client_id = vim.lsp.start({{ name = 'minimal-lsp', cmd = {{ 'python3', [[{server_script}]] }}, root_dir = [[{temp}]] }}, {{ bufnr = _G.a }})
vim.wait(5000, function() return vim.lsp.get_clients({{ bufnr = _G.a }})[1] ~= nil end, 20)
"""
        with FixtureTarget(temp, "t", fixture) as target:
            mcp = live.McpProcess(binary(), temp)
            try:
                cid = live.connect(mcp, target)
                a, b = exec_lua(mcp, cid, "return {_G.a, _G.b}")
                ra = diagnose(mcp, cid, "lsp", {"buffer": a}, detail="normal")
                rb = diagnose(mcp, cid, "lsp", {"buffer": b}, detail="normal")
                require(ra["status"] == "explained", f"A lsp: {ra}")
                require(any("attached" in item.get("claim", "") for item in ra["inferred"]), f"A attach claim: {ra}")
                require(rb["status"] == "explained", f"B lsp: {rb}")
                require(any("not attached" in item.get("claim", "") for item in rb["inferred"]), f"B attach claim: {rb}")
                kill_child_process(target.pid, "minimal_lsp.py")
                deadline = time.monotonic() + 5
                while time.monotonic() < deadline:
                    if exec_lua(mcp, cid, "return #vim.lsp.get_clients()") == 0:
                        break
                    time.sleep(0.05)
                rs = diagnose(mcp, cid, "lsp", {"buffer": a}, detail="normal")
                require(rs["status"] == "partial", f"stopped lsp: {rs}")
                require(any(item.get("kind") == "lsp_server_record_missing" for item in rs["unknown"]), f"missing server gap: {rs}")
                return {"attached": ra["status"], "not_attached": rb["status"], "stopped": rs["status"]}
            finally:
                mcp.close()

@case("D10")
def d10() -> dict:
    with tempfile.TemporaryDirectory(prefix="diag-d10-") as td:
        temp = Path(td)
        healthy = temp / "healthy.lua"
        faulty = temp / "faulty.lua"
        healthy.write_text("vim.keymap.set('n', '<F9>', function() end, { desc = 'healthy' })\n", encoding="utf-8")
        faulty.write_text("vim.keymap.set('n', '<F9>', function() end, { desc = 'faulty' })\n", encoding="utf-8")
        with FixtureTarget(temp, "a", f"dofile([[{healthy}]]); vim.api.nvim_buf_set_name(0, 'same.txt')\n") as ta, \
             FixtureTarget(temp, "b", f"dofile([[{faulty}]]); vim.api.nvim_buf_set_name(0, 'same.txt')\n") as tb:
            mcp = live.McpProcess(binary(), temp)
            try:
                ca = live.connect(mcp, ta)
                cb = live.connect(mcp, tb)
                ra = diagnose(mcp, ca, "keymap", {"mode": "n", "lhs": "<F9>"}, expected={"desc": "healthy"}, detail="normal")
                rb = diagnose(mcp, cb, "keymap", {"mode": "n", "lhs": "<F9>"}, expected={"desc": "healthy"}, detail="normal")
                require(ra["status"] == "healthy", f"A should pass: {ra}")
                require(rb["status"] == "explained", f"B should fail: {rb}")
                pida = next(e["value"]["pid"] for e in evidence_values(ra) if e.get("kind") == "context")
                pidb = next(e["value"]["pid"] for e in evidence_values(rb) if e.get("kind") == "context")
                require(pida == ta.pid and pidb == tb.pid and pida != pidb, f"pids crossed: {pida} {pidb} {ta.pid} {tb.pid}")
                return {"a": ra["status"], "b": rb["status"], "pids": [pida, pidb]}
            finally:
                mcp.close()

@case("D11")
def d11() -> dict:
    with tempfile.TemporaryDirectory(prefix="diag-d11-") as td:
        temp = Path(td)
        fixture = """
_G.orig_get_keymap = vim.api.nvim_get_keymap
_G.switch_once = true
vim.api.nvim_get_keymap = function(mode)
  local result = _G.orig_get_keymap(mode)
  if _G.switch_once then
    _G.switch_once = false
    vim.defer_fn(function()
      local b = vim.api.nvim_get_current_buf()
      vim.api.nvim_buf_set_lines(b, 0, -1, false, { 'changed during sampling' })
    end, 5)
    vim.wait(40)
  end
  return result
end
vim.keymap.set('n', '<F10>', function() end, { desc = 'before' })
"""
        with FixtureTarget(temp, "t", fixture) as target:
            mcp = live.McpProcess(binary(), temp)
            try:
                cid = live.connect(mcp, target)
                expect_error(
                    lambda: diagnose(mcp, cid, "keymap", {"mode": "n", "lhs": "<F10>"}),
                    {"context_changed"},
                )
                exec_lua(mcp, cid, "vim.api.nvim_get_keymap = _G.orig_get_keymap; return true")
                r = diagnose(mcp, cid, "keymap", {"mode": "n", "lhs": "<F10>"}, detail="normal")
                require(r["status"] in {"explained", "healthy"}, f"second sample failed: {r}")
                ctx = next(e for e in evidence_values(r) if e.get("kind") == "context")
                require(ctx["value"]["target"]["changedtick"] >= 1, f"new target not observed: {ctx}")
                return {"first": "context_changed", "second": r["status"]}
            finally:
                mcp.close()

@case("D12")
def d12() -> dict:
    with tempfile.TemporaryDirectory(prefix="diag-d12-") as td:
        temp = Path(td)
        fixture = """
_G.rpc_calls = 0
local orig_km = vim.api.nvim_get_keymap
vim.api.nvim_get_keymap = function(...) _G.rpc_calls = _G.rpc_calls + 1; return orig_km(...) end
local orig_opt = vim.api.nvim_get_option_value
vim.api.nvim_get_option_value = function(...) _G.rpc_calls = _G.rpc_calls + 1; return orig_opt(...) end
local orig_cmd = vim.api.nvim_get_commands
vim.api.nvim_get_commands = function(...) _G.rpc_calls = _G.rpc_calls + 1; return orig_cmd(...) end
_G.win = vim.api.nvim_get_current_win()
vim.cmd('split')
_G.closed_win = vim.api.nvim_get_current_win()
vim.api.nvim_win_close(_G.closed_win, true)
"""
        with FixtureTarget(temp, "t", fixture) as target:
            mcp = live.McpProcess(binary(), temp)
            try:
                cid = live.connect(mcp, target)
                baseline_calls = exec_lua(mcp, cid, "return _G.rpc_calls")
                expect_error(lambda: diagnose(mcp, cid, "unknown-topic", {"mode": "n", "lhs": "x"}), {"invalid_params"})
                expect_error(lambda: diagnose(mcp, cid, "keymap", {"mode": "z", "lhs": "x"}), {"invalid_params"})
                expect_error(lambda: diagnose(mcp, cid, "keymap", {"mode": "n", "lhs": "x" * 17000}), {"invalid_params"})
                expect_error(lambda: diagnose(mcp, cid, "option", {"name": "wrap"}, expected={"nope": 1}), {"invalid_params"})
                require(exec_lua(mcp, cid, "return _G.rpc_calls") == baseline_calls, "validation errors reached the target")
                closed = exec_lua(mcp, cid, "return _G.closed_win")
                expect_error(lambda: diagnose(mcp, cid, "keymap", {"mode": "n", "lhs": "x", "window": closed}), {"conflicting_target"})
                return {"rejected": 5}
            finally:
                mcp.close()

@case("D13")
def d13() -> dict:
    with tempfile.TemporaryDirectory(prefix="diag-d13-") as td:
        temp = Path(td)
        fixture = """
_G.keymap_calls = 0
local orig = vim.api.nvim_get_keymap
vim.api.nvim_get_keymap = function(...)
  _G.keymap_calls = _G.keymap_calls + 1
  vim.wait(120)
  return orig(...)
end
vim.keymap.set('n', '<F11>', function() end, { desc = 'delayed' })
"""
        with FixtureTarget(temp, "t", fixture) as target:
            mcp = live.McpProcess(binary(), temp)
            try:
                cid = live.connect(mcp, target)
                started = time.monotonic()
                r = diagnose(mcp, cid, "keymap", {"mode": "n", "lhs": "<F11>"}, budget_ms=60, detail="normal")
                elapsed_ms = (time.monotonic() - started) * 1000
                require(elapsed_ms <= 160, f"budget exceeded: {elapsed_ms:.1f}ms")
                require(r["status"] in {"partial", "unknown"}, f"status: {r}")
                require(any(item.get("kind") == "gap" for item in r["unknown"]), f"gap missing: {r}")
                require(any(e.get("kind") == "context" for e in evidence_values(r)), "context evidence missing")
                time.sleep(0.2)
                calls = exec_lua(mcp, cid, "return _G.keymap_calls")
                require(calls == 1, f"probe retried or not called exactly once: {calls}")
                return {"status": r["status"], "elapsed_ms": round(elapsed_ms, 1), "calls": calls}
            finally:
                mcp.close()

@case("D14")
def d14() -> dict:
    with tempfile.TemporaryDirectory(prefix="diag-d14-") as td:
        temp = Path(td)
        fixture = """
vim.api.nvim_buf_set_name(0, 'target.txt')
for i = 1, 500 do
  vim.api.nvim_create_autocmd('BufWritePost', {
    pattern = '*.diag' .. i,
    desc = '中文记录' .. i,
    callback = function() end,
  })
end
"""
        with FixtureTarget(temp, "t", fixture) as target:
            mcp = live.McpProcess(binary(), temp)
            try:
                cid = live.connect(mcp, target)
                summary = diagnose(mcp, cid, "autocmd", {"event": "BufWritePost"}, detail="summary")
                raw_bytes = json.dumps(summary, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
                require(len(raw_bytes) <= 4096, f"summary is {len(raw_bytes)} bytes")
                raw_bytes.decode("utf-8")
                normal = diagnose(mcp, cid, "autocmd", {"event": "BufWritePost"}, detail="normal")
                require(normal.get("evidence"), "normal has no key evidence")
                full = diagnose(mcp, cid, "autocmd", {"event": "BufWritePost"}, detail="full", limit=50)
                records = full_evidence(mcp, cid, full)
                ids = [item["id"] for item in records]
                require(len(ids) == len(set(ids)), "duplicate evidence ids in pages")
                total = full["page"]["total"]
                require(len(ids) == total, f"pages returned {len(ids)} of {total}")
                patterns = [e["value"]["record"]["pattern"] for e in records if e.get("kind") == "autocmd_definition"]
                diag_patterns = [p for p in patterns if p.startswith("*.diag")]
                require(len(diag_patterns) == 500 and len(set(diag_patterns)) == 500, f"autocmd records lost: {len(diag_patterns)}")
                return {"summary_bytes": len(raw_bytes), "total": total, "patterns": len(patterns)}
            finally:
                mcp.close()

@case("D15")
def d15() -> dict:
    with tempfile.TemporaryDirectory(prefix="diag-d15-") as td:
        temp = Path(td)
        fixture = """
vim.keymap.set('n', '<F7>', function() end, { desc = 'global-v1' })
_G.buf = vim.api.nvim_get_current_buf()
vim.api.nvim_buf_set_lines(_G.buf, 0, -1, false, { 'body unchanged' })
"""
        with FixtureTarget(temp, "t", fixture) as target:
            mcp = live.McpProcess(binary(), temp)
            try:
                cid = live.connect(mcp, target)
                buf = exec_lua(mcp, cid, "return _G.buf")
                target_spec = {"mode": "n", "lhs": "<F7>", "buffer": buf}
                r1 = diagnose(mcp, cid, "keymap", target_spec, detail="summary")
                r2 = diagnose(mcp, cid, "keymap", target_spec, detail="summary", since_revision=r1["revision"])
                d2 = r2["diff"]
                require(d2["added"] == [] and d2["changed"] == [] and d2["removed"] == [], f"empty diff wrong: {d2}")
                tick_before = exec_lua(mcp, cid, "return vim.api.nvim_buf_get_changedtick(_G.buf)")
                exec_lua(mcp, cid, "vim.keymap.set('n', '<F7>', function() end, { buffer = _G.buf, desc = 'local-v1' }); return true")
                r3 = diagnose(mcp, cid, "keymap", target_spec, detail="summary", since_revision=r2["revision"])
                require(r3["diff"]["added"] and r3["diff"]["changed"] and not r3["diff"]["removed"], f"add diff: {r3['diff']}")
                exec_lua(mcp, cid, "vim.keymap.set('n', '<F7>', function() end, { buffer = _G.buf, desc = 'local-v2' }); return true")
                r4 = diagnose(mcp, cid, "keymap", target_spec, detail="summary", since_revision=r3["revision"])
                require(r4["diff"]["changed"] and not r4["diff"]["added"] and not r4["diff"]["removed"], f"change diff: {r4['diff']}")
                exec_lua(mcp, cid, "vim.keymap.del('n', '<F7>', { buffer = _G.buf }); return true")
                r5 = diagnose(mcp, cid, "keymap", target_spec, detail="summary", since_revision=r4["revision"])
                require(r5["diff"]["removed"] and r5["diff"]["changed"], f"delete diff: {r5['diff']}")
                tick_after = exec_lua(mcp, cid, "return vim.api.nvim_buf_get_changedtick(_G.buf)")
                require(tick_before == tick_after, "test did not keep body unchanged")
                return {"empty": True, "add": r3["diff"], "change": r4["diff"], "delete": r5["diff"]}
            finally:
                mcp.close()

@case("D16")
def d16() -> dict:
    with tempfile.TemporaryDirectory(prefix="diag-d16-") as td:
        temp = Path(td)
        fixture = "vim.keymap.set('n', '<F8>', function() end, { desc = 'v1' })\n"
        with FixtureTarget(temp, "t", fixture) as target:
            mcp = live.McpProcess(binary(), temp)
            try:
                cid = live.connect(mcp, target)
                target_spec = {"mode": "n", "lhs": "<F8>"}
                first = diagnose(mcp, cid, "keymap", target_spec, detail="summary")
                rev = first["revision"]
                for i in range(2, 34):
                    exec_lua(mcp, cid, f"vim.keymap.set('n', '<F8>', function() end, {{ desc = 'v{i}' }}); return true")
                    diagnose(mcp, cid, "keymap", target_spec, detail="summary")
                invalid = diagnose(mcp, cid, "keymap", target_spec, detail="summary", since_revision=rev)
                require(invalid.get("revision_invalidated", {}).get("full_reread_required") is True, f"old revision not invalidated: {invalid}")
                full = diagnose(mcp, cid, "keymap", target_spec, detail="full", limit=1)
                cursor = full["page"]["next_cursor"]
                require(cursor, "full page lacks cursor")
                bad_cursor = cursor[:-1] + ("0" if cursor[-1] != "0" else "1")
                expect_error(
                    lambda: mcp.call("diagnose", {"connection_id": cid, "action": "page", "revision": full["revision"], "cursor": bad_cursor}),
                    {"invalid_params"},
                )
                another = diagnose(mcp, cid, "keymap", target_spec, detail="full", limit=1)
                expect_error(
                    lambda: mcp.call("diagnose", {"connection_id": cid, "action": "page", "revision": another["revision"], "cursor": cursor}),
                    {"invalid_params"},
                )
                return {"versions": 33, "invalidated": True, "cursor_rejected": True}
            finally:
                mcp.close()

@case("D17")
def d17() -> dict:
    with tempfile.TemporaryDirectory(prefix="diag-d17-") as td:
        temp = Path(td)
        port = free_port()
        log = temp / "http.log"
        env = dict(os.environ)
        env["HOME"] = str(temp / "home")
        env["XDG_CONFIG_HOME"] = str(temp / "home" / "config")
        env["XDG_DATA_HOME"] = str(temp / "home" / "data")
        (temp / "home").mkdir(parents=True, exist_ok=True)
        server = subprocess.Popen(
            [binary(), "--connect", "manual", "--http-port", str(port), "--log-file", str(log), "--log-level", "debug"],
            cwd=temp,
            env=env,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        try:
            deadline = time.monotonic() + 10
            while time.monotonic() < deadline:
                try:
                    with socket.create_connection(("127.0.0.1", port), timeout=0.2):
                        break
                except OSError:
                    time.sleep(0.05)
            with FixtureTarget(temp, "t", "vim.keymap.set('n', '<F12>', function() end, { desc = 'session' })\nvim.keymap.set('n', '<F13>', function() end, { desc = 'other' })\n") as target:
                url = f"http://127.0.0.1:{port}/mcp"
                a = HttpSession(url)
                b = HttpSession(url)
                try:
                    ca = a.call("connect", {"target": str(target.socket)})["connection_id"]
                    cb = b.call("connect", {"target": str(target.socket)})["connection_id"]
                    ra = a.call("diagnose", {"connection_id": ca, "topic": "keymap", "target": {"mode": "n", "lhs": "<F12>"}})
                    expect_http_error(
                        lambda: b.call("diagnose", {"connection_id": cb, "action": "expand", "revision": ra["revision"], "evidence_id": ra["evidence_refs"][0]}),
                        {"revision_invalidated"},
                    )
                    rb = b.call("diagnose", {"connection_id": cb, "topic": "keymap", "target": {"mode": "n", "lhs": "<F13>"}})
                    expect_http_error(
                        lambda: b.call("diagnose", {"connection_id": cb, "action": "expand", "revision": rb["revision"], "evidence_id": ra["evidence_refs"][0]}),
                        {"invalid_params"},
                    )
                    a.call("disconnect", {"connection_id": ca})
                    expect_http_error(
                        lambda: a.call("diagnose", {"connection_id": ca, "action": "expand", "revision": ra["revision"], "evidence_id": ra["evidence_refs"][0]}),
                        {"revision_invalidated", "unknown_connection", "stale_connection"},
                    )
                    still = b.call("diagnose", {"connection_id": cb, "action": "expand", "revision": rb["revision"], "evidence_id": rb["evidence_refs"][0]})
                    require(still.get("evidence"), f"other session lost access: {still}")
                    return {"isolated": True, "other_survived": True}
                finally:
                    a.close()
                    b.close()
        finally:
            server.terminate()
            try:
                server.wait(timeout=3)
            except subprocess.TimeoutExpired:
                server.kill()
                server.wait(timeout=3)

@case("D18")
def d18() -> dict:
    with tempfile.TemporaryDirectory(prefix="diag-d18-") as td:
        temp = Path(td)
        fixture = "vim.keymap.set('n', '<F5>', function() end, { desc = 'instance1' })\n"
        with FixtureTarget(temp, "t", fixture) as target:
            mcp = live.McpProcess(binary(), temp)
            try:
                cid = live.connect(mcp, target)
                r = diagnose(mcp, cid, "keymap", {"mode": "n", "lhs": "<F5>"})
                rev = r["revision"]
                eid = r["evidence_refs"][0]
                target.process.kill()
                target.process.wait(timeout=3)
                target.process = None
                with FixtureTarget(temp, "t", fixture) as replacement:
                    expect_error(
                        lambda: mcp.call("diagnose", {"connection_id": cid, "action": "expand", "revision": rev, "evidence_id": eid}),
                        {"stale_connection", "unknown_connection", "connection_lost", "revision_invalidated"},
                    )
                    return {"replacement_pid": replacement.pid, "reused": False}
            finally:
                mcp.close()

@case("D19")
def d19() -> dict:
    secret = "SYNTH_SECRET_12345"
    with tempfile.TemporaryDirectory(prefix="diag-d19-") as td:
        temp = Path(td)
        fixture = f"""
_G.diag_fixture_config = {{ default = 'token={secret}', user = 'token={secret}', cache = 'token={secret}', effective = 'token={secret}' }}
package.loaded['diagnosis_fixture'] = {{ config = _G.diag_fixture_config, backend = 'token={secret}', dependency_loaded = true }}
vim.api.nvim_echo({{{{ 'token={secret}' }}}}, true, {{}})
"""
        with FixtureTarget(temp, "t", fixture) as target:
            mcp = live.McpProcess(binary(), temp)
            try:
                cid = live.connect(mcp, target)
                raw = mcp.request("tools/call", {
                    "name": "diagnose",
                    "arguments": {"connection_id": cid, "topic": "plugin", "target": {"name": "diagnosis_fixture", "module": "diagnosis_fixture"}, "detail": "full"},
                })
                text = raw.get("content", [{}])[0].get("text", "")
                structured = json.dumps(raw.get("structuredContent", {}), ensure_ascii=False)
                require(secret not in text and secret not in structured, "secret leaked in response representations")
                response = json.loads(text)
                revision = response["revision"]
                eid = response["evidence_refs"][0]
                expanded = mcp.call("diagnose", {"connection_id": cid, "action": "expand", "revision": revision, "evidence_id": eid})
                require(secret not in json.dumps(expanded, ensure_ascii=False), "secret leaked in expand")
                try:
                    mcp.call("diagnose", {"connection_id": cid, "action": "expand", "revision": revision, "evidence_id": f"token={secret}"})
                except live.McpError as exc:
                    require(secret not in exc.text, f"secret leaked in error: {exc.text}")
                # Diff response must also stay redacted.
                diff = mcp.call("diagnose", {"connection_id": cid, "topic": "plugin", "target": {"name": "diagnosis_fixture", "module": "diagnosis_fixture"}, "detail": "summary", "since_revision": revision})
                require(secret not in json.dumps(diff, ensure_ascii=False), "secret leaked in diff")
                return {"redacted": True}
            finally:
                mcp.close()

@case("D20")
def d20() -> dict:
    with tempfile.TemporaryDirectory(prefix="diag-d20-") as td:
        temp = Path(td)
        fixture = "vim.keymap.set('n', '<F4>', function() end, { desc = 'group' })\n"
        with FixtureTarget(temp, "t", fixture) as target:
            default_mcp = live.McpProcess(binary(), temp)
            grouped = McpWithArgs(binary(), temp, ["--tool-group", "diagnostics"])
            try:
                live.connect(default_mcp, target)
                default_tools = default_mcp.request("tools/list", {})["tools"]
                default_names = [t["name"] for t in default_tools]
                require("diagnose" in default_names and "exec_lua" in default_names, "default list missing tools")
                grouped_before = grouped.request("tools/list", {})["tools"]
                grouped_names_before = [t["name"] for t in grouped_before]
                require("get_targets" in grouped_names_before, "discovery tool missing before connect")
                require("debug_sandbox" not in grouped_names_before and "exec_lua" not in grouped_names_before, "non-diagnostic tool leaked")
                cid = live.connect(grouped, target)
                grouped_after = grouped.request("tools/list", {})["tools"]
                names = [t["name"] for t in grouped_after]
                require(len(names) == len(set(names)), "duplicate tool names in group")
                require("diagnose" in names and "debug_inspect_keymap" in names and "debug_inspect_runtime" in names, f"group tools missing: {names}")
                require("debug_sandbox" not in names and "exec_lua" not in names, f"group leaked tools: {names}")
                expect_error(
                    lambda: grouped.call("exec_lua", {"connection_id": cid, "code": "return 1"}),
                    {"tool_group_denied"},
                )
                r = diagnose(grouped, cid, "keymap", {"mode": "n", "lhs": "<F4>"})
                require(r["status"] == "explained", f"diagnose failed in group: {r}")
                old = grouped.call("debug_inspect_keymap", {"connection_id": cid, "mode": "n", "lhs": "<F4>"})
                require(old.get("data", {}).get("effective"), f"old probe failed in group: {old}")
                return {"default_tools": len(default_names), "group_tools": len(names), "direct_denied": True}
            finally:
                default_mcp.close()
                grouped.close()

@case("D21")
def d21() -> dict:
    with tempfile.TemporaryDirectory(prefix="diag-d21-") as td:
        temp = Path(td)
        fixture = """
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
  return { starts = state.starts, completed = state.completed, callback_ok = state.callback_ok, applied = state.applied }
end
"""
        with FixtureTarget(temp, "t", fixture) as target:
            mcp = live.McpProcess(binary(), temp)
            try:
                cid = live.connect(mcp, target)
                code = (
                    "local done, err = false, nil\n"
                    "local handle = demo_async.update({ on_done = function(e) err = e; done = true end })\n"
                    "local completed = vim.wait(40, function() return done end, 10)\n"
                    "return { started = handle ~= nil and handle.started == true, completed = completed, callback_ok = completed and err == nil }\n"
                )
                response = mcp.call("exec_lua", {"connection_id": cid, "code": code, "timeout_ms": 2000, "interaction": "observe", "format": "json"})
                require(response.get("status") == "succeeded", f"exec failed: {response}")
                value = response.get("result")
                require(value["started"] is True and value["completed"] is False, f"early return: {value}")
                immediate = exec_lua(mcp, cid, "return _G.demo_async_state()")
                require(immediate["starts"] == 1 and immediate["completed"] is False, f"immediate state: {immediate}")
                time.sleep(0.3)
                later = exec_lua(mcp, cid, "return _G.demo_async_state()")
                require(later["starts"] == 1 and later["completed"] is True and later["callback_ok"] is True, f"later state: {later}")
                return {"starts": later["starts"], "completed": later["completed"]}
            finally:
                mcp.close()

@case("D22")
def d22() -> dict:
    with tempfile.TemporaryDirectory(prefix="diag-d22-") as td:
        temp = Path(td)
        dest = temp / "installed skills"
        home = temp / "home"
        home.mkdir(parents=True, exist_ok=True)
        env = dict(os.environ)
        env["HOME"] = str(home)
        env["XDG_CONFIG_HOME"] = str(home / "config")
        env["XDG_DATA_HOME"] = str(home / "data")

        def run(*args: str) -> subprocess.CompletedProcess:
            return subprocess.run([binary(), *args], cwd=temp, env=env, text=True, capture_output=True, timeout=60)

        # Simulate an old installed skill from the plan baseline commit.
        old = subprocess.run(["git", "-C", str(ROOT), "show", "2a76e07:skills/nvim-debug/SKILL.md"], text=True, capture_output=True, timeout=30)
        require(old.returncode == 0, f"cannot read baseline skill: {old.stderr}")
        skill_dir = dest / "nvim-debug"
        (skill_dir / "references").mkdir(parents=True, exist_ok=True)
        (skill_dir / "SKILL.md").write_text(old.stdout, encoding="utf-8")
        note = skill_dir / "notes.md"
        note.write_text("my private notes\n", encoding="utf-8")
        tree_before = snapshot_tree(dest)
        preview = run("skills", "install", "nvim-debug", "--dir", str(dest), "--dry-run")
        require("conflict" in preview.stdout, f"conflict preview missing: {preview.stdout}{preview.stderr}")
        require(snapshot_tree(dest) == tree_before, "conflict preview wrote files")
        preview_force = run("skills", "install", "nvim-debug", "--dir", str(dest), "--dry-run", "--force")
        require(preview_force.returncode == 0, f"force preview failed: {preview_force.stdout}{preview_force.stderr}")
        require(snapshot_tree(dest) == tree_before, "force preview wrote files")
        conflict = run("skills", "install", "nvim-debug", "--dir", str(dest))
        require(conflict.returncode != 0, "conflicting upgrade without --force should fail")
        require(snapshot_tree(dest) == tree_before, "conflict wrote files")
        upgrade = run("skills", "install", "nvim-debug", "--dir", str(dest), "--force")
        require(upgrade.returncode == 0, f"upgrade failed: {upgrade.stdout}{upgrade.stderr}")
        require(note.read_text(encoding="utf-8") == "my private notes\n", "user note lost")
        require((skill_dir / "SKILL.md").read_text(encoding="utf-8") == (ROOT / "skills" / "nvim-debug" / "SKILL.md").read_text(encoding="utf-8"), "skill not upgraded")
        tree_after = snapshot_tree(dest)
        again = run("skills", "install", "nvim-debug", "--dir", str(dest), "--force")
        require(again.returncode == 0, f"repeat install failed: {again.stdout}{again.stderr}")
        require(snapshot_tree(dest) == tree_after, "repeat install changed files")
        return {"preview_zero_write": True, "note_preserved": True, "idempotent": True}

@case("D23")
def d23() -> dict:
    raise CaseBlocked(
        "real Agent blind evaluation requires 48 independent runs (8 questions x 2 versions x 3) "
        "with the same model/client and isolated history; rerun with the real Agent harness "
        "after D01-D22 deterministic evidence is green"
    )

@case("D24")
def d24() -> dict:
    results: list[dict] = []
    errors: list[str] = []

    def worker(index: int, td: str) -> None:
        try:
            temp = Path(td)
            fixture = f"vim.keymap.set('n', '<F3>', function() end, {{ desc = 'instance-{index}' }})\n"
            with FixtureTarget(temp, f"t{index}", fixture) as target:
                mcp = live.McpProcess(binary(), temp)
                try:
                    cid = live.connect(mcp, target)
                    for round_no in range(3):
                        r = diagnose(mcp, cid, "keymap", {"mode": "n", "lhs": "<F3>"}, detail="normal")
                        desc = next(e["value"]["desc"] for e in evidence_values(r) if e.get("kind") == "keymap_effective")
                        pid = next(e["value"]["pid"] for e in evidence_values(r) if e.get("kind") == "context")
                        if desc != f"instance-{index}" or pid != target.pid:
                            errors.append(f"instance {index} round {round_no}: desc={desc} pid={pid}")
                        results.append({"index": index, "round": round_no, "pid": pid, "desc": desc})
                finally:
                    mcp.close()
        except BaseException as exc:  # noqa: BLE001
            errors.append(f"worker {index}: {type(exc).__name__}: {exc}")

    temps = [tempfile.TemporaryDirectory(prefix=f"diag-d24-{i}-") for i in range(4)]
    threads = [threading.Thread(target=worker, args=(i, temps[i].name)) for i in range(4)]
    try:
        for thread in threads:
            thread.start()
        for thread in threads:
            thread.join(timeout=120)
        require(all(not t.is_alive() for t in threads), "worker thread did not finish")
        require(not errors, f"cross-talk or cleanup errors: {errors}")
        require(len(results) == 12, f"expected 12 rounds, got {len(results)}")
        return {"rounds": len(results), "instances": 4, "cross_talk": False}
    finally:
        for t in temps:
            t.cleanup()


class HttpSession:
    def __init__(self, url: str):
        self.url = url
        self.session_id: str | None = None
        self.next_id = 1
        init = {
            "jsonrpc": "2.0",
            "id": 0,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": {"name": "accept-diagnostics", "version": "1"},
            },
        }
        body, headers = self._post(init)
        self.session_id = headers.get("mcp-session-id")
        require(bool(self.session_id), f"HTTP initialize did not return a session id: {headers}")
        self._post({"jsonrpc": "2.0", "method": "notifications/initialized"}, expect_json=False)

    def _post(self, payload: dict, expect_json: bool = True) -> tuple[dict | None, dict]:
        data = json.dumps(payload).encode("utf-8")
        headers = {
            "Content-Type": "application/json",
            "Accept": "application/json, text/event-stream",
        }
        if self.session_id:
            headers["Mcp-Session-Id"] = self.session_id
        request = urllib.request.Request(self.url, data=data, headers=headers, method="POST")
        try:
            opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
            with opener.open(request, timeout=30) as response:
                raw = response.read().decode("utf-8")
                response_headers = {k.lower(): v for k, v in response.headers.items()}
                if not expect_json:
                    return None, response_headers
                return parse_http_body(raw, response_headers), response_headers
        except urllib.error.HTTPError as exc:
            raw = exc.read().decode("utf-8", errors="replace")
            raise RuntimeError(f"HTTP {exc.code}: {raw}") from exc

    def request(self, method: str, params: dict | None = None) -> dict:
        request_id = self.next_id
        self.next_id += 1
        payload = {"jsonrpc": "2.0", "id": request_id, "method": method, "params": params or {}}
        message, _ = self._post(payload)
        if "error" in message:
            raise live.McpError(message["error"])
        return message.get("result", {})

    def call(self, name: str, arguments: dict) -> dict:
        result = self.request("tools/call", {"name": name, "arguments": arguments})
        if isinstance(result.get("structuredContent"), dict):
            return result["structuredContent"]
        content = result.get("content") or []
        if content and isinstance(content[0], dict):
            return json.loads(content[0].get("text", "{}"))
        return result

    def close(self) -> None:
        if self.session_id:
            request = urllib.request.Request(
                self.url,
                headers={"Mcp-Session-Id": self.session_id},
                method="DELETE",
            )
            try:
                opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
                opener.open(request, timeout=5).read()
            except Exception:
                pass


def parse_http_body(raw: str, headers: dict) -> dict:
    content_type = headers.get("content-type", "")
    if "text/event-stream" in content_type:
        for line in raw.splitlines():
            if not line.startswith("data:"):
                continue
            payload = line[5:].strip()
            if not payload:
                continue
            try:
                return json.loads(payload)
            except json.JSONDecodeError:
                continue
        raise RuntimeError(f"SSE response had no JSON data line: {raw[:200]}")
    return json.loads(raw)


def expect_http_error(fn, error_types: set[str]) -> dict:
    try:
        fn()
    except live.McpError as exc:
        data = exc.data
        require(data.get("error_type") in error_types, f"expected {sorted(error_types)}, got {exc.text}")
        return data
    raise CaseFailed(f"expected HTTP error {sorted(error_types)} but call succeeded")


class McpWithArgs:
    """Minimal stdio MCP client with extra CLI arguments."""
    def __init__(self, binary_path: str, temp: Path, args: list[str]):
        env = dict(os.environ)
        for key in ("NVIM", "NVIM_LISTEN_ADDRESS", "NVIM_APPNAME"):
            env.pop(key, None)
        env["HOME"] = str(temp / "home")
        env["XDG_CONFIG_HOME"] = str(temp / "home" / "config")
        env["XDG_DATA_HOME"] = str(temp / "home" / "data")
        (temp / "home").mkdir(parents=True, exist_ok=True)
        self.child = subprocess.Popen(
            [binary_path, "--connect", "manual", *args],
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
            "params": {"protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": {"name": "accept-diagnostics-group", "version": "1"}},
        }
        self._send(init)
        self._send({"jsonrpc": "2.0", "method": "notifications/initialized"})
        while True:
            message = self._read()
            if message.get("id") == 0:
                break

    def _send(self, payload: dict) -> None:
        self.child.stdin.write(json.dumps(payload, ensure_ascii=False) + "\n")
        self.child.stdin.flush()

    def _read(self, timeout: float = 30.0) -> dict:
        result: list[str] = []
        error: list[BaseException] = []

        def readline() -> None:
            try:
                result.append(self.child.stdout.readline())
            except BaseException as exc:  # noqa: BLE001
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
        self._send({"jsonrpc": "2.0", "id": request_id, "method": method, "params": params or {}})
        while True:
            message = self._read()
            if message.get("id") != request_id:
                continue
            if "error" in message:
                raise live.McpError(message["error"])
            return message.get("result", {})

    def call(self, name: str, arguments: dict) -> dict:
        result = self.request("tools/call", {"name": name, "arguments": arguments})
        if isinstance(result.get("structuredContent"), dict):
            return result["structuredContent"]
        content = result.get("content") or []
        if content and isinstance(content[0], dict):
            return json.loads(content[0].get("text", "{}"))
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


def snapshot_tree(root: Path) -> dict[str, str]:
    out: dict[str, str] = {}
    if not root.exists():
        return out
    for path in sorted(root.rglob("*")):
        if path.is_file():
            out[str(path.relative_to(root))] = hashlib.sha256(path.read_bytes()).hexdigest()
    return out


def run_case(cid: str) -> dict:
    started = time.monotonic()
    if cid not in CASES_IMPL:
        return {"case_id": cid, "status": "FAIL", "reason": "unknown case id", "elapsed_ms": 0}
    try:
        detail = CASES_IMPL[cid]()
        return {
            "case_id": cid,
            "status": "PASS",
            "expected": "see docs/plans/01-nvim-mcp-diagnostics.md",
            "actual": detail,
            "elapsed_ms": round((time.monotonic() - started) * 1000, 1),
        }
    except CaseBlocked as exc:
        return {
            "case_id": cid,
            "status": "BLOCKED",
            "reason": str(exc),
            "rerun": f"python3 tests/accept_diagnostics.py --case {cid} --json",
            "elapsed_ms": round((time.monotonic() - started) * 1000, 1),
        }
    except BaseException as exc:  # noqa: BLE001
        return {
            "case_id": cid,
            "status": "FAIL",
            "reason": f"{type(exc).__name__}: {exc}",
            "elapsed_ms": round((time.monotonic() - started) * 1000, 1),
        }


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--all", action="store_true")
    parser.add_argument("--suite", choices=["deterministic", "all"], default=None)
    parser.add_argument("--case", default=None)
    parser.add_argument("--json", action="store_true")
    args = parser.parse_args(argv)
    if not args.all and args.suite is None and args.case is None:
        parser.error("select --all, --suite deterministic or --case ID")
    if args.case:
        if args.case not in CASES:
            parser.error(f"unknown case {args.case}")
        selected = [args.case]
    elif args.suite == "deterministic":
        selected = [cid for cid in CASES if cid not in REAL_AGENT_CASES]
    else:
        selected = list(CASES)
    results = [run_case(cid) for cid in selected]
    statuses = [item["status"] for item in results]
    if "FAIL" in statuses:
        code = 1
    elif "BLOCKED" in statuses:
        code = 3
    else:
        code = 0
    report = {
        "suite": "deterministic" if args.suite == "deterministic" else ("all" if args.all else args.case),
        "cases": results,
        "counts": {status: statuses.count(status) for status in ["PASS", "FAIL", "BLOCKED", "SKIP"]},
        "exit_code": code,
    }
    if args.json:
        print(json.dumps(report, ensure_ascii=False, indent=2))
    else:
        for item in results:
            line = f"{item['status']} {item['case_id']} ({item.get('elapsed_ms', 0)} ms)"
            if item.get("reason"):
                line += f": {item['reason']}"
            print(line)
        print(f"SUMMARY {report['counts']} exit={code}")
    return code


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
