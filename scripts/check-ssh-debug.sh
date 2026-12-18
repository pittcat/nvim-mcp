#!/usr/bin/env bash
# U10 SSH remote-backend acceptance probe.
#
# This script drives the real SSH stdio boundary against a preconfigured host
# alias and records pass/fail checks for clean stdout, remote binary identity,
# MCP framing, missing-binary/banner diagnostics, host-key rejection, remote
# paths with spaces/Chinese, and cleanup after an SSH disconnect.
#
# It does not replace a separate-host/VM filesystem check (H01/H05); records of
# a loopback run must say so and cannot be reported as different-host evidence.
set -euo pipefail

if [[ "${1:-}" == "--help" || "${1:-}" == "-h" ]]; then
  cat <<'USAGE'
Usage: NVIM_MCP_SSH_HOST=<alias> NVIM_MCP_SSH_PROJECT=<remote-project> \
       [NVIM_MCP_SSH_BIN=<remote-binary>] [NVIM_MCP_SSH_CONFIG=<ssh-config>] \
       scripts/check-ssh-debug.sh

The host alias must already have working non-interactive public-key SSH
authentication and host-key verification in ~/.ssh/config or --config. This
script never disables StrictHostKeyChecking and never modifies SSH config or
remote project files outside a private temporary directory it removes.
USAGE
  exit 0
fi

if [[ -z "${NVIM_MCP_SSH_HOST:-}" || -z "${NVIM_MCP_SSH_PROJECT:-}" ]]; then
  printf '%s\n' 'BLOCKED: set NVIM_MCP_SSH_HOST and NVIM_MCP_SSH_PROJECT to a preconfigured real SSH host and explicit remote project.' >&2
  exit 2
fi

command -v ssh >/dev/null || { echo 'FAIL: ssh client not installed' >&2; exit 1; }
command -v python3 >/dev/null || { echo 'FAIL: python3 not installed' >&2; exit 1; }

python3 - <<'PY'
import json
import os
import shlex
import subprocess
import sys
import tempfile
import time

host = os.environ["NVIM_MCP_SSH_HOST"]
project = os.environ["NVIM_MCP_SSH_PROJECT"]
remote_bin = os.environ.get("NVIM_MCP_SSH_BIN", "nvim-mcp")
ssh_config = os.environ.get("NVIM_MCP_SSH_CONFIG", "")
timeout = 20
failures = []
passes = []

INITIALIZE = json.dumps({
    "jsonrpc": "2.0",
    "id": 1,
    "method": "initialize",
    "params": {
        "protocolVersion": "2025-03-26",
        "capabilities": {},
        "clientInfo": {"name": "ssh-debug-check", "version": "1.0"},
    },
})
INITIALIZED = json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"})
TOOLS_LIST = json.dumps({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})

base = ["ssh"]
if ssh_config:
    base += ["-F", ssh_config]
base += [
    "-T",
    "-o", "BatchMode=yes",
    "-o", "StrictHostKeyChecking=yes",
    "-o", "ConnectTimeout=10",
    "-o", "LogLevel=ERROR",
    host,
]

def sq(value):
    return shlex.quote(str(value))

def remote(cmd, data="", timeout_s=timeout, extra_opts=None):
    argv = list(base)
    if extra_opts:
        # extra options must be inserted before the destination
        dest = argv[-1]
        argv = argv[:-1] + list(extra_opts) + [dest]
    argv += ["--", cmd]
    return subprocess.run(
        argv,
        input=data,
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        timeout=timeout_s,
    )

def check(name, fn):
    try:
        detail = fn()
        passes.append((name, detail or "ok"))
        print(f"PASS {name}: {detail or 'ok'}")
    except Exception as exc:
        failures.append((name, str(exc)))
        print(f"FAIL {name}: {exc}")

def require(condition, message):
    if not condition:
        raise AssertionError(message)

def strict_frames(stdout):
    frames = []
    for line in stdout.splitlines():
        if not line.strip():
            continue
        try:
            value = json.loads(line)
        except Exception as exc:
            raise AssertionError(f"non-protocol stdout line {line[:120]!r}: {exc}")
        require(value.get("jsonrpc") == "2.0", f"stdout line is not JSON-RPC: {line[:120]!r}")
        frames.append(value)
    return frames

def spawn_mcp(remote_command):
    argv = list(base) + ["--", remote_command]
    proc = subprocess.Popen(
        argv,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    return proc

def exchange(proc, timeout_s=timeout):
    proc.stdin.write(INITIALIZE + "\n")
    proc.stdin.flush()
    lines = []
    def read_line():
        # stdout.readline can block; a bounded thread is avoided by select on POSIX
        import select
        ready, _, _ = select.select([proc.stdout], [], [], timeout_s)
        if not ready:
            raise AssertionError("remote MCP response timeout")
        line = proc.stdout.readline()
        if not line:
            raise AssertionError("remote stdout closed before response")
        return line
    lines.append(read_line())
    proc.stdin.write(INITIALIZED + "\n")
    proc.stdin.write(TOOLS_LIST + "\n")
    proc.stdin.flush()
    lines.append(read_line())
    proc.stdin.close()
    try:
        proc.wait(timeout=8)
    except subprocess.TimeoutExpired:
        proc.kill()
        proc.wait()
    stderr = proc.stderr.read()
    return proc.returncode, "\n".join(lines), stderr

# 1. Clean non-interactive stdout
def check_clean_stdout():
    result = remote("true")
    require(result.returncode == 0, f"ssh true failed rc={result.returncode}: {result.stderr.strip()}")
    require(result.stdout == "", f"ssh stdout was not empty (banner?): {result.stdout[:120]!r}")
    return "stdout empty"

# 2. Remote binary version
def check_binary():
    result = remote(f"{sq(remote_bin)} --version")
    require(result.returncode == 0, f"remote binary failed rc={result.returncode}: {result.stderr.strip()}")
    require("nvim-mcp" in result.stdout, f"unexpected version output: {result.stdout[:120]!r}")
    return result.stdout.strip().splitlines()[0]

# 3. Remote MCP stdio protocol in explicit project
def check_mcp_protocol():
    command = f"cd {sq(project)} && exec {sq(remote_bin)} --connect manual"
    proc = spawn_mcp(command)
    code, stdout, stderr = exchange(proc)
    require(code == 0, f"remote MCP exit rc={code}: {stderr.strip()[:200]}")
    frames = strict_frames(stdout)
    require(any(f.get("id") == 1 and isinstance(f.get("result", {}).get("serverInfo"), dict) for f in frames),
            "initialize response missing")
    tools = next((f.get("result", {}).get("tools", []) for f in frames if f.get("id") == 2), [])
    names = {tool.get("name") for tool in tools}
    require({"debug_reproduce_issue", "debug_breakpoint", "debug_stack"} <= names,
            f"expected debug tools missing: {sorted(names)}")
    return f"{len(frames)} JSON-RPC frames, {len(tools)} listed tools"

# 4. Missing binary must fail without protocol or local fallback
def check_missing_binary():
    command = f"sh -c 'exec /definitely/missing/nvim-mcp-ssh-check --connect manual'"
    result = remote(command, data=INITIALIZE + "\n")
    require(result.returncode != 0, "missing remote binary unexpectedly succeeded")
    require("serverInfo" not in result.stdout, f"missing binary produced MCP output: {result.stdout[:120]!r}")
    stderr = result.stderr.lower()
    require("not found" in stderr or "no such file" in stderr, f"unclear missing-binary diagnostic: {result.stderr[:200]!r}")
    return "nonzero exit, no MCP frame, clear stderr"

# 5. Banner pollution on stdout must fail strict framing
def check_banner():
    command = f"sh -c 'printf \"%s\\n\" remote-login-banner; exec {sq(remote_bin)} --connect manual'"
    proc = spawn_mcp(command)
    code, stdout, stderr = exchange(proc)
    require(stdout.splitlines() and stdout.splitlines()[0] == "remote-login-banner",
            f"banner not observed: {stdout[:120]!r}")
    try:
        strict_frames(stdout)
    except AssertionError as exc:
        require("remote-login-banner" in str(exc), f"diagnostic lacked banner text: {exc}")
        return f"strict framing rejected banner (rc={code})"
    raise AssertionError("banner pollution was silently accepted")

# 6. Remote path with spaces and Chinese, remote-only log creation
local_marker = f"remote-ssh-check-{os.getpid()}.log"
local_path = os.path.join(os.getcwd(), local_marker)
remote_root = None
def check_remote_paths():
    global remote_root
    made = remote("mktemp -d")
    require(made.returncode == 0, f"mktemp failed: {made.stderr.strip()}")
    remote_root = made.stdout.strip().splitlines()[-1]
    remote_project = f"{remote_root}/远端 项目 空格"
    mk = remote(f"mkdir -p {sq(remote_project)}")
    require(mk.returncode == 0, f"mkdir remote path failed: {mk.stderr.strip()}")
    command = f"cd {sq(remote_project)} && exec {sq(remote_bin)} --connect manual --log-file {sq(local_marker)} --log-level info"
    proc = spawn_mcp(command)
    code, stdout, stderr = exchange(proc)
    require(code == 0, f"remote path MCP exit rc={code}: {stderr.strip()[:200]}")
    frames = strict_frames(stdout)
    require(any(f.get("id") == 1 and isinstance(f.get("result", {}).get("serverInfo"), dict) for f in frames),
            "initialize response missing in spaced/Chinese path")
    check_log = remote(f"test -s {sq(remote_project + '/' + local_marker)}")
    require(check_log.returncode == 0, "remote relative log missing under spaced/Chinese project")
    require(not os.path.exists(local_path), f"local path unexpectedly created: {local_path}")
    return "spaced/Chinese remote project resolved; log exists only remotely"

# 7. Unknown host key must fail closed
def check_host_key():
    result = remote("true", extra_opts=[
        "-o", "UserKnownHostsFile=/dev/null",
        "-o", "StrictHostKeyChecking=yes",
    ])
    require(result.returncode != 0, "unknown host key unexpectedly succeeded")
    require(result.stdout == "", f"host-key failure wrote stdout: {result.stdout[:120]!r}")
    text = result.stderr.lower()
    require("host key" in text or "verification failed" in text,
            f"host-key diagnostic unclear: {result.stderr[:200]!r}")
    return "host-key verification rejected before protocol"

# 8. SSH disconnect must not leave the remote stdio server running
def check_disconnect_cleanup():
    global remote_root
    if remote_root is None:
        made = remote("mktemp -d")
        require(made.returncode == 0, f"mktemp failed: {made.stderr.strip()}")
        remote_root = made.stdout.strip().splitlines()[-1]
    pid_file = f"{remote_root}/server.pid"
    command = (
        "sh -c "
        + sq(f"echo $$ > {sq(pid_file)}; exec {sq(remote_bin)} --connect manual")
    )
    proc = spawn_mcp(command)
    proc.stdin.write(INITIALIZE + "\n")
    proc.stdin.flush()
    import select
    ready, _, _ = select.select([proc.stdout], [], [], timeout)
    require(ready, "initialize before disconnect timed out")
    line = proc.stdout.readline()
    require(line and json.loads(line).get("id") == 1, "initialize response invalid before disconnect")
    pid_result = remote(f"cat {sq(pid_file)}")
    require(pid_result.returncode == 0, f"cannot read remote pid file: {pid_result.stderr.strip()}")
    pid = int(pid_result.stdout.strip().splitlines()[-1])
    alive = remote(f"kill -0 {pid}")
    require(alive.returncode == 0, "remote server pid not running before disconnect")
    proc.kill()
    proc.wait()
    deadline = time.time() + 8
    while time.time() < deadline:
        probe = remote(f"kill -0 {pid}")
        if probe.returncode != 0:
            return "remote stdio server reaped after SSH kill"
        time.sleep(0.1)
    raise AssertionError(f"remote server pid {pid} survived SSH disconnect")

try:
    check("clean_stdout", check_clean_stdout)
    check("remote_binary", check_binary)
    check("mcp_protocol", check_mcp_protocol)
    check("missing_binary", check_missing_binary)
    check("stdout_banner", check_banner)
    check("remote_paths_spaces_unicode", check_remote_paths)
    check("host_key_rejection", check_host_key)
    check("disconnect_cleanup", check_disconnect_cleanup)
finally:
    if remote_root:
        try:
            remote(f"rm -rf {sq(remote_root)}")
        except Exception:
            pass
    try:
        if os.path.exists(local_path):
            os.unlink(local_path)
    except OSError:
        pass

print(f"SUMMARY: {len(passes)} passed, {len(failures)} failed")
if failures:
    for name, reason in failures:
        print(f"  - {name}: {reason}")
    sys.exit(1)
PY
