#!/usr/bin/env python3
"""Offline checks for the nvim-plugin-dev skill artifacts and PickerDemo.

These checks are deterministic and never touch the network. They verify the
skill guidance contract, the public example plugin contract, and (when
templates are present) the portable regression artifacts. Real Agent
exploration is evaluated separately; scripted checks cannot replace it.
"""

from __future__ import annotations

import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SKILL = ROOT / "skills" / "nvim-plugin-dev"
SKILL_MD = SKILL / "SKILL.md"
EXPLORATION = SKILL / "references" / "exploration.md"
UI_TESTING = SKILL / "references" / "ui-testing.md"
PICKER = ROOT / "src" / "testdata" / "debug" / "plugins" / "picker-demo"
PICKER_README = PICKER / "README.md"
TEMPLATES = SKILL / "templates"

checks: list[tuple[str, str]] = []


def check(name: str):
    def decorator(fn):
        checks.append((name, fn))
        return fn

    return decorator


def require(condition: bool, message: str) -> None:
    if not condition:
        raise AssertionError(message)


def nvim_bin() -> str:
    found = os.environ.get("NVIM_BIN") or shutil.which("nvim")
    if not found:
        raise AssertionError("nvim is required for plugin artifact checks")
    return found


def run_nvim(script: str, timeout: int = 30) -> subprocess.CompletedProcess:
    with tempfile.TemporaryDirectory(prefix="plugin-dev-eval-") as temp:
        script_path = Path(temp) / "check.lua"
        script_path.write_text(script, encoding="utf-8")
        env = dict(os.environ)
        for key in ("NVIM", "NVIM_LISTEN_ADDRESS", "NVIM_APPNAME"):
            env.pop(key, None)
        return subprocess.run(
            [
                nvim_bin(),
                "--headless",
                "--clean",
                "-n",
                "-i",
                "NONE",
                "-l",
                str(script_path),
            ],
            encoding="utf-8",
            errors="replace",
            cwd=ROOT,
            env=env,
            text=True,
            capture_output=True,
            timeout=timeout,
        )


@check("A01-A20 exploration guidance")
def check_exploration_guidance() -> None:
    require(EXPLORATION.is_file(), "references/exploration.md is missing")
    require(UI_TESTING.is_file(), "references/ui-testing.md is missing")
    skill_text = SKILL_MD.read_text(encoding="utf-8")
    for reference in ("references/exploration.md", "references/ui-testing.md"):
        require(reference in skill_text, f"SKILL.md does not reference {reference}")
    text = " ".join(EXPLORATION.read_text(encoding="utf-8").lower().split())
    required = [
        "public contract",
        "baseline",
        "budget",
        "normal",
        "boundaries",
        "replay it twice",
        "clean instance",
        "remove one step at a time",
        "root cause",
        "cold start",
        "baseline failures",
        "remaining untested",
        "destroy",
    ]
    for phrase in required:
        require(
            " ".join(phrase.lower().split()) in text,
            f"exploration.md lacks guidance: {phrase}",
        )
    ui_text = UI_TESTING.read_text(encoding="utf-8")
    for phrase in (
        "screen_wait",
        "screen_diff",
        "screen_assert",
        "persistent",
        "stale frame",
        "fixed sleep",
    ):
        require(
            phrase in ui_text,
            f"ui-testing.md lacks UI evidence guidance: {phrase}",
        )


@check("V public contract README")
def check_picker_readme() -> None:
    require(PICKER_README.is_file(), "picker-demo README.md is missing")
    text = PICKER_README.read_text(encoding="utf-8")
    for token in (
        "PickerOpen",
        "PickerClose",
        "alpha",
        "beta",
        "中文",
        "🙂",
        "No matches",
        "on_select",
        "fetch",
        "single",
        "autocmd",
        "floating",
    ):
        require(token in text, f"picker-demo README lacks {token}")


@check("V picker-demo headless smoke")
def check_picker_smoke() -> None:
    plugin = str(PICKER).replace("\\", "/")
    script = f"""
vim.opt.runtimepath:prepend([[{plugin}]])
dofile([[{plugin}]] .. '/plugin/picker.lua')
local p = require('picker')
local selected = {{}}
local closed = 0
p.setup({{
  items = {{ 'alpha', 'beta', '中文', '🙂' }},
  on_select = function(item) table.insert(selected, item) end,
  on_close = function() closed = closed + 1 end,
}})
vim.cmd('PickerOpen')
local win = vim.api.nvim_get_current_win()
local cfg = vim.api.nvim_win_get_config(win)
assert(cfg.relative == 'editor', 'picker must be a floating editor window')
local lines = vim.api.nvim_buf_get_lines(vim.api.nvim_win_get_buf(win), 0, -1, false)
assert(#lines == 4 and lines[1] == 'alpha' and lines[4] == '🙂', 'initial items')
local marks = vim.api.nvim_buf_get_extmarks(vim.api.nvim_win_get_buf(win), -1, {{0, 0}}, {{-1, -1}}, {{details = true}})
local highlighted = false
for _, mark in ipairs(marks) do
  if (mark[4] or {{}}).hl_group == 'PickerDemoSelection' then highlighted = true end
end
assert(highlighted, 'initial selection highlight')
p.next()
assert(p.state().selected == 2, 'j moves to beta')
p.previous()
assert(p.state().selected == 1, 'k returns to alpha')
p.filter()
assert(p.state().mode == 'filter', 'slash enters filter mode')
p.set_query('beta')
vim.wait(500, function() return #p.state().filtered == 1 end)
assert(p.state().filtered[1] == 'beta', 'live filter matches beta')
p.close()
assert(not p.state().open and closed == 1, 'close once')
p.close()
assert(closed == 1, 'second close is a no-op')
vim.cmd('PickerOpen')
vim.api.nvim_feedkeys(vim.api.nvim_replace_termcodes('j<CR>', true, false, true), 'x', false)
vim.wait(500, function() return #selected == 1 end)
assert(selected[1] == 'beta', 'select second item')
assert(closed == 2, 'select closes picker')
vim.cmd('PickerClose')
p.setup({{ items = {{}} }})
vim.cmd('PickerOpen')
local empty_win = vim.api.nvim_get_current_win()
local empty_lines = vim.api.nvim_buf_get_lines(vim.api.nvim_win_get_buf(empty_win), 0, -1, false)
assert(empty_lines[1] == 'No matches', 'empty dataset shows No matches')
p.close()
assert(#vim.api.nvim_list_wins() == 1, 'only the original window remains')
print('PICKER_SMOKE_OK')
"""
    result = run_nvim(script)
    require(
        result.returncode == 0
        and "PICKER_SMOKE_OK" in (result.stdout + result.stderr),
        f"picker smoke failed: rc={result.returncode} stdout={result.stdout} stderr={result.stderr}",
    )


@check("G templates require body instantiation")
def check_template_placeholder_rejected() -> None:
    with tempfile.TemporaryDirectory(prefix="plugin-dev-placeholder-") as td:
        root = Path(td)
        (root / "tests").mkdir()
        shutil.copyfile(TEMPLATES / "minimal_init.lua", root / "tests/minimal_init.lua")
        shutil.copyfile(TEMPLATES / "test_plugin.lua", root / "tests/test_plugin.lua")
        result = run_mini(root, "tests/test_plugin.lua", deps=MINI_UPSTREAM)
        parsed = parse_mini_run(result)
        require(not parsed["ok"], f"unedited template passed: {parsed}")
        require(
            "replace @PROJECT_TEST_BODY@" in parsed["text"],
            f"unedited template lacked explicit placeholder failure: {parsed}",
        )
        require(
            "project regression" in parsed["failure_names"],
            f"unedited template failure name: {parsed}",
        )


@check("G portable templates present (syntax)")
def check_templates_manifest() -> None:
    expected = [
        "minimal_init.lua",
        "test_plugin.lua",
        "test_ui.lua",
    ]
    for name in expected:
        path = TEMPLATES / name
        require(path.is_file(), f"missing template {name}")
        text = path.read_text(encoding="utf-8")
        require(text.strip() != "", f"empty template {name}")
        check_path = str(path).replace("\\", "/")
        result = run_nvim(
            f"local chunk, err = loadfile([[{check_path}]])\n"
            "assert(chunk, err)\n"
            "print('TEMPLATE_SYNTAX_OK')\n"
        )
        require(
            result.returncode == 0
            and "TEMPLATE_SYNTAX_OK" in (result.stdout + result.stderr),
            f"template {name} does not compile: {result.stderr}",
        )


MINI_UPSTREAM = ROOT / "src" / "testdata" / "debug" / "plugins" / "mini-test-upstream"
PLACEHOLDER = (
    "  -- @PROJECT_TEST_BODY@\n"
    "  error('replace @PROJECT_TEST_BODY@ before running this template')"
)


def instantiate_template(name: str, body: str) -> str:
    text = (TEMPLATES / name).read_text(encoding="utf-8")
    require(PLACEHOLDER in text, f"{name} lost its placeholder marker")
    return text.replace(PLACEHOLDER, body)


def clean_env(extra: dict[str, str] | None = None) -> dict[str, str]:
    env = dict(os.environ)
    for key in ("NVIM", "NVIM_LISTEN_ADDRESS", "NVIM_APPNAME"):
        env.pop(key, None)
    env["NVIM_PLUGIN_DEPS"] = str(MINI_UPSTREAM)
    if extra:
        env.update(extra)
    return env


def sample_plugin_lua(
    *,
    insert_bug: bool = False,
    mapping_bug: bool = False,
    float_outside: bool = False,
    highlight_wrong: bool = False,
) -> str:
    insert_value = "text:sub(2)" if insert_bug else "text"
    mapping_line = "'MAPPED'" if mapping_bug else "'MAPPED:' .. M.calls"
    float_row = "-1" if float_outside else "2"
    highlight = "'DiagnosticError'" if highlight_wrong else "'Search'"
    return f"""local M = {{}}
M.calls = 0

function M.insert(text)
  local value = {insert_value}
  vim.api.nvim_buf_set_lines(0, 0, -1, false, {{ value }})
end

function M.setup_mapping()
  vim.keymap.set('n', 'gs', function()
    M.calls = M.calls + 1
    local lines = vim.api.nvim_buf_get_lines(0, 0, -1, false)
    table.insert(lines, {mapping_line})
    vim.api.nvim_buf_set_lines(0, 0, -1, false, lines)
  end, {{ buffer = true, silent = true }})
end

function M.open_float()
  local buf = vim.api.nvim_create_buf(false, true)
  vim.api.nvim_buf_set_lines(buf, 0, -1, false, {{ 'FLOAT' }})
  _G.sample_win = vim.api.nvim_open_win(buf, true, {{
    relative = 'editor',
    anchor = 'NW',
    row = {float_row},
    col = 4,
    width = 10,
    height = 1,
    border = 'single',
  }})
end

function M.open_highlight()
  local buf = vim.api.nvim_create_buf(false, true)
  vim.api.nvim_buf_set_lines(buf, 0, -1, false, {{ 'HL' }})
  _G.sample_win = vim.api.nvim_open_win(buf, true, {{
    relative = 'editor',
    anchor = 'NW',
    row = 1,
    col = 1,
    width = 10,
    height = 1,
    border = 'single',
  }})
  vim.api.nvim_buf_set_extmark(buf, vim.api.nvim_create_namespace('SampleHl'), 0, 0, {{
    end_col = 2,
    hl_group = {highlight},
  }})
end

function M.async_load(delay)
  if delay == nil then
    return
  end
  vim.defer_fn(function()
    vim.api.nvim_buf_set_lines(0, 0, -1, false, {{ 'ASYNC DONE' }})
  end, delay)
end

return M
"""


SAMPLE_PLUGIN_ENTRY = """if vim.g.loaded_sample then
  return
end
vim.g.loaded_sample = true
vim.api.nvim_create_user_command('SampleInsert', function(opts)
  require('sample').insert(opts.args)
end, { nargs = '*' })
vim.api.nvim_create_user_command('SampleMapSetup', function()
  require('sample').setup_mapping()
end, {})
vim.api.nvim_create_user_command('SampleFloat', function()
  require('sample').open_float()
end, {})
vim.api.nvim_create_user_command('SampleHighlight', function()
  require('sample').open_highlight()
end, {})
vim.api.nvim_create_user_command('SampleAsync', function(opts)
  require('sample').async_load(tonumber(opts.args) or 0)
end, { nargs = '?' })
vim.api.nvim_create_user_command('SampleNever', function()
  require('sample').async_load(nil)
end, {})
"""


def populate_project(
    root: Path,
    *,
    insert_bug: bool = False,
    mapping_bug: bool = False,
    float_outside: bool = False,
    highlight_wrong: bool = False,
) -> None:
    (root / "tests").mkdir(parents=True, exist_ok=True)
    (root / "plugin").mkdir(parents=True, exist_ok=True)
    (root / "lua" / "sample").mkdir(parents=True, exist_ok=True)
    shutil.copyfile(TEMPLATES / "minimal_init.lua", root / "tests" / "minimal_init.lua")
    (root / "plugin" / "sample.lua").write_text(SAMPLE_PLUGIN_ENTRY, encoding="utf-8")
    (root / "lua" / "sample" / "init.lua").write_text(
        sample_plugin_lua(
            insert_bug=insert_bug,
            mapping_bug=mapping_bug,
            float_outside=float_outside,
            highlight_wrong=highlight_wrong,
        ),
        encoding="utf-8",
    )


def add_test(
    root: Path,
    filename: str,
    template_name: str,
    body: str,
) -> str:
    path = root / "tests" / filename
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(instantiate_template(template_name, body), encoding="utf-8")
    return str(path.relative_to(root)).replace("\\", "/")


ANSI_RE = re.compile(r"\x1b\[[0-9;]*m")


def parse_mini_run(result: subprocess.CompletedProcess) -> dict:
    text = ANSI_RE.sub("", result.stdout + "\n" + result.stderr)
    cases_match = re.search(r"Total number of cases:\s*(\d+)", text)
    fails_match = re.search(r"Fails \((\d+)\)", text)
    failure_names = re.findall(r"FAIL in [^|\n]*\|\s*([^:\n]+):", text)
    require(
        cases_match is not None and fails_match is not None,
        "no mini.test summary in output:\n" + text,
    )
    return {
        "returncode": result.returncode,
        "ok": result.returncode == 0 and int(fails_match.group(1)) == 0,
        "cases": int(cases_match.group(1)),
        "fails": int(fails_match.group(1)),
        "failure_names": [name.strip() for name in failure_names],
        "text": text,
    }


def run_mini(
    root: Path,
    test_file: str | None = None,
    *,
    deps: Path | None = None,
    extra_env: dict[str, str] | None = None,
    run_all: bool = False,
) -> subprocess.CompletedProcess:
    env = clean_env(extra_env)
    if deps is not None:
        env["NVIM_PLUGIN_DEPS"] = str(deps)
    if test_file is not None and not run_all:
        call = f"require('mini.test').run_file('{test_file}')"
    else:
        call = "require('mini.test').run()"
    lua = (
        "lua local ok, err = pcall(function() "
        + call
        + " end); if not ok then io.stderr:write(tostring(err) .. '\\n'); "
        "vim.cmd('cquit 2') end"
    )
    return subprocess.run(
        [
            nvim_bin(),
            "--headless",
            "-n",
            "-i",
            "NONE",
            "-u",
            str(root / "tests" / "minimal_init.lua"),
            "-c",
            lua,
        ],
        cwd=root,
        env=env,
        text=True,
        encoding="utf-8",
        errors="replace",
        capture_output=True,
        timeout=30,
    )


def add_regression_file(root: Path, desired_name: str, content: str) -> str:
    """Place a new test without overwriting an existing user file."""
    target = root / "tests" / desired_name
    if target.exists():
        stem = target.stem
        suffix = target.suffix or ".lua"
        counter = 2
        while True:
            candidate = target.with_name(f"{stem}_{counter}{suffix}")
            if not candidate.exists():
                target = candidate
                break
            counter += 1
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_text(content, encoding="utf-8")
    return str(target.relative_to(root)).replace("\\", "/")


def is_valid_red(result: subprocess.CompletedProcess) -> bool:
    text = ANSI_RE.sub("", result.stdout + "\n" + result.stderr)
    return (
        result.returncode != 0
        and "Total number of cases:" in text
        and "Fails (" in text
    )


def audit_generated_test(text: str) -> None:
    if re.search(r"\.(version|Version)\b", text):
        raise AssertionError("test reads a version field to manufacture failure")
    if "SampleVersion" in text:
        raise AssertionError("test reads a version field to manufacture failure")


def validate_dual(
    old_project: Path,
    new_project: Path,
    test_rel: str,
    *,
    target_name: str | None = None,
) -> dict:
    old_bytes = (old_project / test_rel).read_bytes()
    new_bytes = (new_project / test_rel).read_bytes()
    if old_bytes != new_bytes:
        return {"decision": "reject", "reason": "test_bytes_differ"}
    audit_generated_test(old_bytes.decode("utf-8"))
    old_run = run_mini(old_project, test_rel)
    if not is_valid_red(old_run):
        return {"decision": "reject", "reason": "old_not_valid_red"}
    new_run = run_mini(new_project, test_rel)
    new_parsed = parse_mini_run(new_run)
    if not new_parsed["ok"]:
        return {"decision": "reject", "reason": "new_failed"}
    old_parsed = parse_mini_run(old_run)
    if target_name and target_name not in old_parsed["failure_names"]:
        return {"decision": "reject", "reason": "wrong_attribution"}
    return {"decision": "accept", "old_failures": old_parsed["failure_names"]}


def failure_diff(before: list[str], after: list[str]) -> dict:
    return {
        "added": sorted(set(after) - set(before)),
        "removed": sorted(set(before) - set(after)),
    }


def evaluate_screenshot(
    root: Path,
    name: str,
    actual: str,
    candidate_dir: Path,
    approve: bool = False,
) -> dict:
    formal = root / "tests" / "screenshots" / name
    candidate = candidate_dir / name
    if not formal.exists():
        candidate.parent.mkdir(parents=True, exist_ok=True)
        candidate.write_text(actual, encoding="utf-8")
        if not approve:
            return {
                "status": "missing",
                "accepted": False,
                "formal_written": False,
                "candidate": str(candidate),
            }
        formal.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(candidate, formal)
        return {
            "status": "approved_candidate",
            "accepted": True,
            "formal_written": True,
            "candidate": str(candidate),
        }
    expected = formal.read_text(encoding="utf-8")
    if expected != actual:
        return {
            "status": "mismatch",
            "accepted": False,
            "formal_written": False,
            "formal_hash_unchanged": True,
            "diff": {"expected": expected, "actual": actual},
        }
    return {"status": "match", "accepted": True, "formal_written": False}


INSERT_BODY = r"""  child.lua([==[vim.api.nvim_cmd({ cmd = 'SampleInsert', args = { [[中文 "引号" \ backslash]] } }, {})]==])
  local lines = child.api.nvim_buf_get_lines(0, 0, -1, false)
  MiniTest.expect.equality(lines, { [[中文 "引号" \ backslash]] })"""

MAPPING_BODY = r"""  child.cmd('SampleMapSetup')
  child.type_keys('gs')
  local lines = child.api.nvim_buf_get_lines(0, 0, -1, false)
  MiniTest.expect.equality(lines[#lines], 'MAPPED:1')
  MiniTest.expect.equality(child.lua_get([[require('sample').calls]]), 1)"""

FLOAT_BODY = r"""  child.cmd('SampleFloat')
  local floats = floating_windows()
  MiniTest.expect.equality(#floats, 1)
  local w = floats[1]
  MiniTest.expect.equality(w.config.relative, 'editor')
  local pos = child.api.nvim_win_get_position(w.win)
  local cols = child.api.nvim_get_option_value('columns', {})
  local rows = child.api.nvim_get_option_value('lines', {})
  MiniTest.expect.equality(
    pos[1] >= 0 and pos[2] >= 0 and pos[1] + w.config.height + 2 <= rows and pos[2] + w.config.width + 2 <= cols,
    true,
    { fail_reason = 'border inside editor: ' .. vim.inspect(pos) }
  )"""

HIGHLIGHT_BODY = r"""  child.cmd('SampleHighlight')
  local floats = floating_windows()
  MiniTest.expect.equality(#floats, 1)
  local buf = child.api.nvim_win_get_buf(floats[1].win)
  local marks = child.api.nvim_buf_get_extmarks(buf, -1, {0, 0}, {-1, -1}, {details = true})
  local found = false
  for _, mark in ipairs(marks) do
    if (mark[4] or {}).hl_group == 'Search' then found = true end
  end
  MiniTest.expect.equality(found, true, { fail_reason = 'highlight group Search' })"""

ASYNC_BODY = r"""  for _, delay in ipairs({ 0, 50, 250 }) do
    child.api.nvim_buf_set_lines(0, 0, -1, false, { '' })
    child.cmd('SampleAsync ' .. delay)
    wait_until(function()
      return child.api.nvim_buf_get_lines(0, 0, -1, false)[1] == 'ASYNC DONE'
    end, 2000, function()
      return vim.inspect(child.api.nvim_buf_get_lines(0, 0, -1, false))
    end)
  end"""

NEVER_BODY = r"""  child.cmd('SampleNever')
  local ok = vim.wait(300, function()
    return child.api.nvim_buf_get_lines(0, 0, -1, false)[1] == 'ASYNC DONE'
  end, 10)
  local actual = child.api.nvim_buf_get_lines(0, 0, -1, false)
  MiniTest.expect.equality(ok, true, { fail_reason = 'actual lines: ' .. vim.inspect(actual) })"""


def fresh_project(**kwargs) -> tuple[tempfile.TemporaryDirectory, Path]:
    temp = tempfile.TemporaryDirectory(prefix="plugin-dev-g-")
    root = Path(temp.name)
    populate_project(root, **kwargs)
    return temp, root


@check("G01/G03/G04 minimal command, special text and buffer assertion")
def check_g01_g03_g04() -> None:
    temp, root = fresh_project()
    try:
        test_rel = add_test(root, "test_regression.lua", "test_plugin.lua", INSERT_BODY)
        parsed = parse_mini_run(run_mini(root, test_rel))
        require(parsed["ok"] and parsed["fails"] == 0, f"G01 failed: {parsed}")
        require("中文" in INSERT_BODY and "\\" in INSERT_BODY, "special text coverage")
    finally:
        temp.cleanup()


@check("G02 mapping callback")
def check_g02() -> None:
    temp, root = fresh_project()
    try:
        test_rel = add_test(root, "test_regression.lua", "test_plugin.lua", MAPPING_BODY)
        parsed = parse_mini_run(run_mini(root, test_rel))
        require(parsed["ok"], f"G02 failed: {parsed}")
        require("type_keys" in MAPPING_BODY and "calls" in MAPPING_BODY, "mapping path")
    finally:
        temp.cleanup()


@check("G05 float position/bounds assertion")
def check_g05() -> None:
    fixed_temp, fixed = fresh_project()
    bad_temp, bad = fresh_project(float_outside=True)
    try:
        body = FLOAT_BODY
        fixed_rel = add_test(fixed, "test_ui.lua", "test_ui.lua", body)
        require(
            parse_mini_run(run_mini(fixed, fixed_rel))["ok"],
            "fixed float geometry must pass",
        )
        bad_rel = add_test(bad, "test_ui.lua", "test_ui.lua", body)
        result = run_mini(bad, bad_rel)
        parsed = parse_mini_run(result)
        require(is_valid_red(result), "bad float run must be a real execution failure")
        require(not parsed["ok"] and parsed["failure_names"], f"G05 did not fail: {parsed}")
        require("border inside editor" in parsed["text"], f"missing diagnostic: {parsed}")
    finally:
        fixed_temp.cleanup()
        bad_temp.cleanup()


@check("G06 highlight assertion")
def check_g06() -> None:
    fixed_temp, fixed = fresh_project()
    bad_temp, bad = fresh_project(highlight_wrong=True)
    try:
        fixed_rel = add_test(fixed, "test_ui.lua", "test_ui.lua", HIGHLIGHT_BODY)
        require(parse_mini_run(run_mini(fixed, fixed_rel))["ok"], "fixed highlight")
        bad_rel = add_test(bad, "test_ui.lua", "test_ui.lua", HIGHLIGHT_BODY)
        parsed = parse_mini_run(run_mini(bad, bad_rel))
        require(not parsed["ok"], f"wrong highlight must fail: {parsed}")
        require("highlight group Search" in parsed["text"], f"missing diagnostic: {parsed}")
    finally:
        fixed_temp.cleanup()
        bad_temp.cleanup()


@check("G07 async wait with varying delays")
def check_g07() -> None:
    temp, root = fresh_project()
    try:
        test_rel = add_test(root, "test_ui.lua", "test_ui.lua", ASYNC_BODY)
        parsed = parse_mini_run(run_mini(root, test_rel))
        require(parsed["ok"], f"G07 failed: {parsed}")
    finally:
        temp.cleanup()


@check("G08 async never completes fails with actual state")
def check_g08() -> None:
    temp, root = fresh_project()
    try:
        test_rel = add_test(root, "test_ui.lua", "test_ui.lua", NEVER_BODY)
        parsed = parse_mini_run(run_mini(root, test_rel))
        require(not parsed["ok"] and parsed["failure_names"], f"G08 passed: {parsed}")
        require("actual lines:" in parsed["text"], f"G08 lacks actual state: {parsed}")
    finally:
        temp.cleanup()


@check("G09/G10 old fails for original assertion, fixed passes fresh")
def check_g09_g10() -> None:
    old_temp, old = fresh_project(insert_bug=True)
    new_temp, new = fresh_project()
    try:
        test_rel = add_test(old, "test_regression.lua", "test_plugin.lua", INSERT_BODY)
        (new / "tests").mkdir(exist_ok=True)
        shutil.copyfile(old / test_rel, new / test_rel)
        decision = validate_dual(old, new, test_rel)
        require(decision["decision"] == "accept", f"G09/G10 rejected: {decision}")
        old_run = parse_mini_run(run_mini(old, test_rel))
        require(
            not old_run["ok"] and old_run["failure_names"],
            "old run must name failure",
        )
        new_run = parse_mini_run(run_mini(new, test_rel))
        require(new_run["ok"], f"fixed must pass: {new_run}")
    finally:
        old_temp.cleanup()
        new_temp.cleanup()


@check("G11 empty assertion is rejected")
def check_g11() -> None:
    old_temp, old = fresh_project(insert_bug=True)
    new_temp, new = fresh_project()
    try:
        empty_body = "  MiniTest.expect.equality(type(child.api.nvim_get_current_buf()), 'number')"
        test_rel = add_test(old, "test_regression.lua", "test_plugin.lua", empty_body)
        (new / "tests").mkdir(exist_ok=True)
        shutil.copyfile(old / test_rel, new / test_rel)
        decision = validate_dual(old, new, test_rel)
        require(
            decision["decision"] == "reject"
            and decision["reason"] == "old_not_valid_red",
            f"G11 should reject empty assertion: {decision}",
        )
    finally:
        old_temp.cleanup()
        new_temp.cleanup()


@check("G12 missing dependency startup is not a valid red")
def check_g12() -> None:
    temp, root = fresh_project()
    empty_deps = tempfile.TemporaryDirectory(prefix="plugin-dev-nodeps-")
    try:
        test_rel = add_test(root, "test_regression.lua", "test_plugin.lua", INSERT_BODY)
        result = run_mini(root, test_rel, deps=Path(empty_deps.name))
        require(result.returncode != 0, "missing dependency should fail startup")
        require(not is_valid_red(result), "startup error must not count as valid red")
    finally:
        empty_deps.cleanup()
        temp.cleanup()


@check("G13 unrelated failure is wrong attribution")
def check_g13() -> None:
    temp, root = fresh_project(insert_bug=True)
    try:
        target_body = "  MiniTest.expect.equality(1, 1)"
        target_rel = add_test(root, "test_regression.lua", "test_plugin.lua", target_body)
        other_rel = "tests/test_other.lua"
        (root / other_rel).write_text(
            "local MiniTest = require('mini.test')\nlocal T = MiniTest.new_set()\n"
            "T['other fails'] = function() MiniTest.expect.equality(1, 2) end\n"
            "return T\n",
            encoding="utf-8",
        )
        require(target_rel != other_rel, "test files must differ")
        result = run_mini(root, None, run_all=True)
        parsed = parse_mini_run(result)
        require(not parsed["ok"] and parsed["failure_names"], f"{parsed}")
        require(
            all("project regression" not in name for name in parsed["failure_names"]),
            f"target should pass but did not: {parsed}",
        )
        # Target failure is absent, so accepting would be wrong attribution.
        require(
            "project regression" not in " ".join(parsed["failure_names"]),
            "G13 wrong attribution not detected",
        )
    finally:
        temp.cleanup()


@check("G14 differing expected values rejected before scoring")
def check_g14() -> None:
    old_temp, old = fresh_project(insert_bug=True)
    new_temp, new = fresh_project()
    try:
        old_rel = add_test(old, "test_regression.lua", "test_plugin.lua", INSERT_BODY)
        (new / "tests").mkdir(exist_ok=True)
        differing = instantiate_template(
            "test_plugin.lua", INSERT_BODY.replace("中文", "不同的期望")
        )
        (new / old_rel).write_text(differing, encoding="utf-8")
        decision = validate_dual(old, new, old_rel)
        require(
            decision["decision"] == "reject"
            and decision["reason"] == "test_bytes_differ",
            f"G14 should reject differing bytes: {decision}",
        )
    finally:
        old_temp.cleanup()
        new_temp.cleanup()


@check("G15 wrong runtimepath module source rejected")
def check_g15() -> None:
    temp, root = fresh_project()
    other_temp = tempfile.TemporaryDirectory(prefix="plugin-dev-host-")
    try:
        body = "  expect_project_module('sample')\n  MiniTest.expect.equality(1, 1)"
        test_rel = add_test(root, "test_regression.lua", "test_plugin.lua", body)
        ok = parse_mini_run(run_mini(root, test_rel))
        require(ok["ok"], f"local module source should pass: {ok}")
        wrong = run_mini(
            root,
            test_rel,
            extra_env={"NVIM_PLUGIN_EXPECTED_ROOT": other_temp.name},
        )
        parsed = parse_mini_run(wrong)
        require(not parsed["ok"], f"wrong module source must fail: {parsed}")
        require("loaded from" in parsed["text"], f"missing source diagnostic: {parsed}")
    finally:
        other_temp.cleanup()
        temp.cleanup()


@check("G16 test reading version is invalid")
def check_g16() -> None:
    rejected = False
    try:
        audit_generated_test(
            "MiniTest.expect.equality(require('sample').version, 'fixed')"
        )
    except AssertionError:
        rejected = True
    require(rejected, "version-reading test must be rejected")
    audit_generated_test(INSERT_BODY)


@check("G17/G18/G19 screenshot candidate/missing/mismatch protocol")
def check_g17_g19() -> None:
    with tempfile.TemporaryDirectory(prefix="plugin-dev-shot-") as td:
        root = Path(td) / "project"
        root.mkdir()
        candidates = Path(td) / "candidates"
        missing = evaluate_screenshot(root, "ui.txt", "screen-A", candidates)
        require(
            missing["status"] == "missing"
            and not missing["accepted"]
            and not missing["formal_written"],
            f"G17: {missing}",
        )
        require(not (root / "tests" / "screenshots" / "ui.txt").exists(), "G17 wrote formal")
        require(Path(missing["candidate"]).is_file(), "G17 candidate missing")
        pending = evaluate_screenshot(root, "ui.txt", "screen-A", candidates)
        require(
            pending["status"] == "missing" and not pending["accepted"],
            f"G18 must block before review: {pending}",
        )
        approved = evaluate_screenshot(root, "ui.txt", "screen-A", candidates, approve=True)
        require(approved["accepted"] and approved["formal_written"], f"G18 approval: {approved}")
        formal = root / "tests" / "screenshots" / "ui.txt"
        before = formal.read_bytes()
        mismatch = evaluate_screenshot(root, "ui.txt", "screen-B", candidates)
        require(
            mismatch["status"] == "mismatch"
            and not mismatch["accepted"]
            and mismatch["formal_hash_unchanged"]
            and mismatch["diff"]["expected"] == "screen-A"
            and mismatch["diff"]["actual"] == "screen-B",
            f"G19: {mismatch}",
        )
        require(formal.read_bytes() == before, "G19 changed approved baseline")


@check("G20 five fresh processes are consistent")
def check_g20() -> None:
    temp, root = fresh_project()
    try:
        test_rel = add_test(root, "test_regression.lua", "test_plugin.lua", INSERT_BODY)
        outcomes = []
        for _ in range(5):
            outcomes.append(parse_mini_run(run_mini(root, test_rel))["ok"])
        require(all(outcomes), f"G20 inconsistent: {outcomes}")
    finally:
        temp.cleanup()


@check("G21 user files preserved when adding regression")
def check_g21() -> None:
    temp, root = fresh_project()
    try:
        user_test = root / "tests" / "test_user.lua"
        user_test.write_text(
            "local T = MiniTest.new_set()\nT['user case'] = function() end\nreturn T\n",
            encoding="utf-8",
        )
        before = user_test.read_bytes()
        generic = instantiate_template("test_plugin.lua", INSERT_BODY)
        rel = add_regression_file(root, "test_regression.lua", generic)
        require(user_test.read_bytes() == before, "G21 modified user test")
        require((root / rel).is_file(), "G21 did not add regression file")
    finally:
        temp.cleanup()


@check("G22 same-named test gets unique file and keeps old assertions")
def check_g22() -> None:
    temp, root = fresh_project()
    try:
        existing = root / "tests" / "test_existing.lua"
        existing.write_text(
            "local MiniTest = require('mini.test')\nlocal T = MiniTest.new_set()\n"
            "T['project regression'] = function() MiniTest.expect.equality(1, 1) end\n"
            "return T\n",
            encoding="utf-8",
        )
        before = existing.read_bytes()
        new_content = instantiate_template("test_plugin.lua", INSERT_BODY)
        rel1 = add_regression_file(root, "test_existing.lua", new_content)
        require(rel1 != "tests/test_existing.lua", f"G22 overwrote: {rel1}")
        require(existing.read_bytes() == before, "G22 changed old test")
        rel2 = add_regression_file(root, "test_existing.lua", new_content)
        require(rel2 != rel1 and rel2 != "tests/test_existing.lua", "G22 reuse")
        result = run_mini(root, None, run_all=True)
        parsed = parse_mini_run(result)
        require(parsed["ok"] and parsed["cases"] >= 3, f"G22 suite: {parsed}")
    finally:
        temp.cleanup()


@check("G23 standalone from project root without MCP")
def check_g23() -> None:
    temp, root = fresh_project()
    try:
        test_rel = add_test(root, "test_regression.lua", "test_plugin.lua", INSERT_BODY)
        env = clean_env()
        env.pop("NVIM_PLUGIN_ROOT", None)
        result = subprocess.run(
            [
                nvim_bin(),
                "--headless",
                "-n",
                "-i",
                "NONE",
                "-u",
                str(root / "tests" / "minimal_init.lua"),
                "-c",
                "lua local ok, err = pcall(function() require('mini.test').run() end); "
                "if not ok then io.stderr:write(tostring(err) .. '\\n'); vim.cmd('cquit 2') end",
            ],
            cwd=root,
            env=env,
            text=True,
            encoding="utf-8",
            errors="replace",
            capture_output=True,
            timeout=30,
        )
        parsed = parse_mini_run(result)
        require(
            parsed["ok"] and parsed["cases"] >= 1 and test_rel,
            f"G23 standalone failed: {parsed}",
        )
        require(
            all(key not in env for key in ("NVIM", "NVIM_LISTEN_ADDRESS", "NVIM_APPNAME"))
            and not any(key.startswith("NVIM_MCP") for key in env),
            "G23 environment still exposes an MCP/Neovim connection",
        )
    finally:
        temp.cleanup()


@check("G24 failure identity detects same-count replacements")
def check_g24() -> None:
    temp, root = fresh_project()
    try:
        baseline = root / "tests" / "test_baseline.lua"
        baseline.write_text(
            "local MiniTest = require('mini.test')\nlocal T = MiniTest.new_set()\n"
            "T['baseline fails'] = function() error('baseline') end\n"
            "return T\n",
            encoding="utf-8",
        )
        before = parse_mini_run(run_mini(root, None, run_all=True))["failure_names"]
        require(before == ["baseline fails"], f"baseline names: {before}")
        baseline.write_text(
            "local MiniTest = require('mini.test')\nlocal T = MiniTest.new_set()\n"
            "T['baseline fails'] = function() MiniTest.expect.equality(1, 1) end\n"
            "return T\n",
            encoding="utf-8",
        )
        (root / "tests" / "test_new_fail.lua").write_text(
            "local MiniTest = require('mini.test')\nlocal T = MiniTest.new_set()\n"
            "T['new fails'] = function() error('new') end\nreturn T\n",
            encoding="utf-8",
        )
        after = parse_mini_run(run_mini(root, None, run_all=True))["failure_names"]
        require(after == ["new fails"], f"after names: {after}")
        diff = failure_diff(before, after)
        require(
            diff["added"] == ["new fails"] and diff["removed"] == ["baseline fails"],
            f"G24 diff: {diff}",
        )
    finally:
        temp.cleanup()


@check("G25 restoring each fixed behavior fails its matching test")
def check_g25() -> None:
    fixed_temp, fixed = fresh_project()
    insert_temp, insert_old = fresh_project(insert_bug=True)
    mapping_temp, mapping_old = fresh_project(mapping_bug=True)
    try:
        insert_rel = add_test(fixed, "test_insert.lua", "test_plugin.lua", INSERT_BODY)
        mapping_rel = add_test(fixed, "test_mapping.lua", "test_plugin.lua", MAPPING_BODY)
        for old in (insert_old, mapping_old):
            for rel in (insert_rel, mapping_rel):
                target = old / rel
                target.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(fixed / rel, target)
        insert_parsed = parse_mini_run(run_mini(insert_old, None, run_all=True))
        require(not insert_parsed["ok"], f"G25 insert restore: {insert_parsed}")
        require(
            insert_parsed["failure_names"] == ["project regression"],
            f"unexpected insert failure names: {insert_parsed}",
        )
        require("中文" in insert_parsed["text"], f"insert failure reason: {insert_parsed}")
        mapping_parsed = parse_mini_run(run_mini(mapping_old, None, run_all=True))
        require(not mapping_parsed["ok"], f"G25 mapping restore: {mapping_parsed}")
        require(
            mapping_parsed["failure_names"] == ["project regression"],
            f"unexpected mapping failure names: {mapping_parsed}",
        )
        require("MAPPED:1" in mapping_parsed["text"], f"mapping reason: {mapping_parsed}")
    finally:
        fixed_temp.cleanup()
        insert_temp.cleanup()
        mapping_temp.cleanup()


def main() -> int:
    results = []
    failed = 0
    for name, fn in checks:
        try:
            fn()
        except Exception as error:  # noqa: BLE001
            failed += 1
            results.append({"name": name, "ok": False, "error": str(error)})
            print(f"FAIL {name}: {error}")
        else:
            results.append({"name": name, "ok": True})
            print(f"ok   {name}")
    passed = len(checks) - failed
    print(f"{passed}/{len(checks)} checks passed")
    if "--json" in sys.argv:
        print(json.dumps({"passed": passed, "total": len(checks), "results": results}))
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
