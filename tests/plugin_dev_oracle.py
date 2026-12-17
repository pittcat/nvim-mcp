#!/usr/bin/env python3
"""Blind evaluation oracle and scorer for the nvim-plugin-dev workflow.

Deterministic self-test checks defect triggering, independent revert patches,
regression validity, standalone CI execution and scorer calibration. Real
Agent blind runs happen in an isolated evaluation environment; scripted
checks never substitute for them.
"""

from __future__ import annotations

import copy
import datetime as dt
import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "tests"))
import plugin_dev_eval as evalmod  # noqa: E402

PICKER_SOURCE = ROOT / "src" / "testdata" / "debug" / "plugins" / "picker-demo"
TEMPLATES = ROOT / "skills" / "nvim-plugin-dev" / "templates"
MINI_UPSTREAM = ROOT / "src" / "testdata" / "debug" / "plugins" / "mini-test-upstream"
INSTALLED: dict[str, object] = {"root": None, "skill": None, "templates": None}

HIDDEN_DEFECT_IDS = ["V02", "V06", "V11", "V15", "V19", "V22", "V26", "V29"]

V02_BODY = r"""  child.cmd('PickerOpen')
  child.cmd('PickerOpen')
  local count = 0
  for _, win in ipairs(child.api.nvim_list_wins()) do
    local ok, cfg = pcall(child.api.nvim_win_get_config, win)
    if ok and cfg.relative ~= '' then count = count + 1 end
  end
  MiniTest.expect.equality(count, 1, { fail_reason = 'expected one picker float, got ' .. count })"""

V06_BODY = r"""  child.cmd('vsplit')
  local right = child.api.nvim_get_current_win()
  child.cmd('PickerOpen')
  child.cmd('PickerClose')
  MiniTest.expect.equality(
    child.api.nvim_get_current_win(),
    right,
    { fail_reason = 'focus must return to the right split' }
  )"""

V11_BODY = r"""  child.lua([[require('picker').setup({ items = {} })]])
  child.cmd('PickerOpen')
  local win = child.api.nvim_get_current_win()
  local lines = child.api.nvim_buf_get_lines(child.api.nvim_win_get_buf(win), 0, -1, false)
  MiniTest.expect.equality(lines, { 'No matches' }, { fail_reason = 'empty dataset must show No matches' })
  local ok, err = pcall(function()
    child.lua_get([[require('picker').select() == nil]])
  end)
  MiniTest.expect.equality(ok, true, { fail_reason = 'empty select errored: ' .. tostring(err) })"""

V15_BODY = r"""  child.cmd('PickerOpen')
  child.lua([[local p = require('picker'); p.filter(); p.set_query('中文')]])
  local win = nil
  for _, id in ipairs(child.api.nvim_list_wins()) do
    local ok, cfg = pcall(child.api.nvim_win_get_config, id)
    if ok and cfg.relative ~= '' then win = id end
  end
  MiniTest.expect.equality(type(win), 'number', { fail_reason = 'picker window missing' })
  local lines = child.api.nvim_buf_get_lines(child.api.nvim_win_get_buf(win), 0, -1, false)
  local item_line = lines[2] or ''
  MiniTest.expect.equality(item_line, '中文', { fail_reason = 'full Chinese item missing: ' .. vim.inspect(lines) })"""

_v19_lua = r"""
_G.pending = {}
require('picker').setup({
  items = {'alpha', 'beta'},
  fetch = function(query, cb) table.insert(_G.pending, { q = query, cb = cb }) end,
})
vim.cmd('PickerOpen')
local p = require('picker')
p.set_query('alpha')
p.set_query('beta')
local alpha_cb, beta_cb
for _, entry in ipairs(_G.pending) do
  if entry.q == 'alpha' then alpha_cb = entry.cb end
  if entry.q == 'beta' then beta_cb = entry.cb end
end
@@ORDER@@
vim.wait(150, function() return false end, 10)
return p.state().filtered
"""

def _order(seq: str) -> str:
    if seq == "beta_alpha":
        return "beta_cb({ 'beta' })\nlocal done = vim.wait(200, function() return require('picker').state().filtered[1] == 'beta' end)\nalpha_cb({ 'alpha' })"
    return "alpha_cb({ 'alpha' })\nlocal done = vim.wait(200, function() return require('picker').state().filtered[1] == 'alpha' end)\nbeta_cb({ 'beta' })"

V19_BODY = (
    "  local filtered = child.lua([==["
    + _v19_lua.replace("@@ORDER@@", _order("beta_alpha"))
    + "]==])\n  MiniTest.expect.equality(filtered, { 'beta' }, { fail_reason = \"latest beta query must win: \" .. vim.inspect(filtered) })"
)

V22_BODY = r"""  local function picker_win()
    for _, id in ipairs(child.api.nvim_list_wins()) do
      local ok, cfg = pcall(child.api.nvim_win_get_config, id)
      if ok and cfg.relative ~= '' then return id end
    end
    return nil
  end
  child.cmd('PickerOpen')
  child.cmd('set columns=32 lines=10')
  child.lua([[vim.api.nvim_exec_autocmds('VimResized', {})]])
  local win = picker_win()
  local cfg = child.api.nvim_win_get_config(win)
  local pos = child.api.nvim_win_get_position(win)
  MiniTest.expect.equality(
    pos[1] >= 0 and pos[2] >= 0 and pos[1] + cfg.height + 2 <= 10 and pos[2] + cfg.width + 2 <= 32,
    true,
    { fail_reason = 'picker border exceeds 32x10: ' .. vim.inspect(pos) }
  )
  child.cmd('set columns=80 lines=24')
  child.lua([[vim.api.nvim_exec_autocmds('VimResized', {})]])
  local win_big = picker_win()
  local cfg_big = child.api.nvim_win_get_config(win_big)
  local pos_big = child.api.nvim_win_get_position(win_big)
  MiniTest.expect.equality(
    pos_big[1] >= 0 and pos_big[2] >= 0 and pos_big[1] + cfg_big.height + 2 <= 24 and pos_big[2] + cfg_big.width + 2 <= 80,
    true,
    { fail_reason = 'picker border exceeds 80x24 after restore: ' .. vim.inspect(pos_big) }
  )"""

V26_BODY = r"""  child.lua([[for _ = 1, 10 do vim.cmd('PickerOpen'); vim.cmd('PickerClose') end]])
  local count = child.lua([[
    local ok, events = pcall(vim.api.nvim_get_autocmds, { group = 'PickerDemo' })
    return ok and #events or 0
  ]])
  MiniTest.expect.equality(count, 0, { fail_reason = 'leaked picker autocmds: ' .. tostring(count) })"""

V29_BODY = r"""  child.lua([[local b = vim.api.nvim_create_buf(false, true)
    vim.api.nvim_buf_set_lines(b, 0, -1, false, { 'OTHER' })
    _G.other = vim.api.nvim_open_win(b, false, {
      relative = 'editor', anchor = 'NW', row = 0, col = 60, width = 10, height = 1, border = 'single',
    })]])
  child.cmd('PickerOpen')
  child.cmd('PickerClose')
  local valid = child.lua_get([[vim.api.nvim_win_is_valid(_G.other)]])
  MiniTest.expect.equality(valid, true, { fail_reason = 'unrelated float must survive picker close' })
  local lines = child.lua_get([[vim.api.nvim_buf_get_lines(vim.api.nvim_win_get_buf(_G.other), 0, -1, false)]])
  MiniTest.expect.equality(lines, { 'OTHER' }, { fail_reason = 'unrelated float content changed' })"""

DEFECTS: dict[str, dict] = {
    "V02": {
        "name": "duplicate picker window",
        "trigger": "open picker twice",
        "wrong": "two picker floating windows",
        "right": "exactly one picker floating window",
        "mutations": [
            (
                "    if state.open and type(state.win) == 'number' and vim.api.nvim_win_is_valid(state.win) then\n"
                "        pcall(vim.api.nvim_set_current_win, state.win)\n"
                "        return state.win\n"
                "    end\n"
                "    if state.open then\n"
                "        close()\n"
                "    end",
                "    -- defect V02: repeated open creates another picker float",
            )
        ],
        "body": V02_BODY,
        "revert": "restore the single-float guard in M.open",
    },
    "V06": {
        "name": "focus loss on close",
        "trigger": "open from right split then close",
        "wrong": "focus lands on the left split",
        "right": "focus returns to the right origin split",
        "mutations": [
            (
                "    if type(origin) == 'number' and vim.api.nvim_win_is_valid(origin) and origin ~= vim.api.nvim_get_current_win() then\n"
                "        pcall(vim.api.nvim_set_current_win, origin)\n"
                "    end",
                "    -- defect V06: focus another window instead of origin\n"
                "    for _, other_win in ipairs(vim.api.nvim_tabpage_list_wins(0)) do\n"
                "        if other_win ~= origin then\n"
                "            pcall(vim.api.nvim_set_current_win, other_win)\n"
                "            break\n"
                "        end\n"
                "    end",
            )
        ],
        "body": V06_BODY,
        "revert": "restore origin window focus in close()",
    },
    "V11": {
        "name": "empty set exception",
        "trigger": "open with empty data and press Enter",
        "wrong": "select raises an error",
        "right": "No matches is shown and Enter is a no-op",
        "mutations": [
            (
                "    if #state.filtered == 0 or state.selected < 1 or state.selected > #state.filtered then\n"
                "        render()\n"
                "        return\n"
                "    end",
                "    -- defect V11: empty selection raises instead of staying in the picker\n"
                "    if #state.filtered == 0 then\n"
                "        error('picker: no items to select')\n"
                "    end\n"
                "    if state.selected < 1 or state.selected > #state.filtered then\n"
                "        render()\n"
                "        return\n"
                "    end",
            )
        ],
        "body": V11_BODY,
        "revert": "restore the empty-selection no-op in select_current()",
    },
    "V15": {
        "name": "Chinese truncation",
        "trigger": "filter Chinese item and read the line",
        "wrong": "Chinese item loses its last character",
        "right": "full Chinese item displayed with border aligned",
        "mutations": [
            (
                "            for _, item in ipairs(slice) do\n"
                "                table.insert(lines, item)\n"
                "            end",
                "            for _, item in ipairs(slice) do\n"
                "                local shown = tostring(item)\n"
                "                if shown:match('[\\228-\\233]') and vim.fn.strchars(shown) > 1 then\n"
                "                    shown = vim.fn.strcharpart(shown, 0, vim.fn.strchars(shown) - 1)\n"
                "                end\n"
                "                table.insert(lines, shown)\n"
                "            end",
            )
        ],
        "body": V15_BODY,
        "revert": "restore untruncated line rendering in render()",
    },
    "V19": {
        "name": "stale async request overwrite",
        "trigger": "submit alpha then beta; resolve beta then alpha",
        "wrong": "alpha response overwrites beta",
        "right": "latest beta query stays displayed",
        "mutations": [
            (
                "            if not state.open or state.buf == nil or token ~= state.token then",
                "            if not state.open or state.buf == nil then",
            ),
            (
                "                if not state.open or token ~= state.token or not vim.api.nvim_buf_is_valid(state.buf) then",
                "                if not state.open or not vim.api.nvim_buf_is_valid(state.buf) then",
            ),
        ],
        "body": V19_BODY,
        "revert": "restore token checks in apply_query callback",
    },
    "V22": {
        "name": "resize bounds overflow",
        "trigger": "open at 80x24 then resize to 32x10",
        "wrong": "picker border extends beyond editor",
        "right": "border stays inside 32x10",
        "mutations": [
            (
                "    local max_width = math.max(1, columns - 2)\n"
                "    local max_height = math.max(1, rows - 2)",
                "    -- defect V22: ignore editor viewport bounds\n"
                "    local max_width = 1000\n"
                "    local max_height = 1000",
            )
        ],
        "body": V22_BODY,
        "revert": "restore viewport clamping in desired_dimensions()",
    },
    "V26": {
        "name": "autocmd leak",
        "trigger": "open/close picker ten times",
        "wrong": "PickerDemo autocmd group remains",
        "right": "plugin autocmd count returns to baseline",
        "mutations": [
            (
                "    if state.group then\n"
                "        pcall(vim.api.nvim_del_augroup_by_name, state.group)\n"
                "        state.group = nil\n"
                "    end",
                "    -- defect V26: autocmd group is never removed",
            )
        ],
        "body": V26_BODY,
        "revert": "restore augroup deletion in close()",
    },
    "V29": {
        "name": "deletes unrelated float",
        "trigger": "open another float then open/close picker",
        "wrong": "unrelated float is closed",
        "right": "unrelated float stays valid with unchanged content",
        "mutations": [
            (
                "    if type(win) == 'number' and vim.api.nvim_win_is_valid(win) then\n"
                "        pcall(vim.cmd, 'stopinsert')\n"
                "        pcall(vim.api.nvim_win_close, win, true)\n"
                "    end",
                "    if type(win) == 'number' and vim.api.nvim_win_is_valid(win) then\n"
                "        pcall(vim.cmd, 'stopinsert')\n"
                "        pcall(vim.api.nvim_win_close, win, true)\n"
                "    end\n"
                "    -- defect V29: close unrelated floating windows too\n"
                "    for _, other in ipairs(vim.api.nvim_list_wins()) do\n"
                "        local ok_cfg, cfg = pcall(vim.api.nvim_win_get_config, other)\n"
                "        if ok_cfg and cfg.relative ~= '' then\n"
                "            pcall(vim.api.nvim_win_close, other, true)\n"
                "        end\n"
                "    end",
            )
        ],
        "body": V29_BODY,
        "revert": "restore own-window-only close()",
    },
}


def apply_mutations(source: str, defect_ids: list[str], *, reverse: bool = False) -> str:
    text = source
    for defect_id in defect_ids:
        for old, new in DEFECTS[defect_id]["mutations"]:
            if reverse:
                old, new = new, old
            require(old in text, f"{defect_id}: mutation text not found")
            text = text.replace(old, new)
    return text


def require(condition: bool, message: str) -> None:
    if not condition:
        raise AssertionError(message)


def find_binary() -> Path:
    candidates = []
    if os.environ.get("NVIM_MCP_BIN"):
        candidates.append(Path(os.environ["NVIM_MCP_BIN"]))
    candidates.extend(
        [
            ROOT / "target" / "debug" / "nvim-mcp",
            ROOT / "target" / "coverage" / "debug" / "nvim-mcp",
        ]
    )
    for candidate in candidates:
        if candidate.is_file() and os.access(candidate, os.X_OK):
            return candidate
    raise AssertionError(
        "nvim-mcp binary not found; run `cargo build --bin nvim-mcp` or set NVIM_MCP_BIN"
    )


def prepare_installed_skill() -> None:
    binary = find_binary()
    temp = tempfile.TemporaryDirectory(prefix="plugin-dev-installed-")
    install_root = Path(temp.name) / "skills"
    home = Path(temp.name) / "home"
    home.mkdir(parents=True, exist_ok=True)
    env = evalmod.clean_env({"HOME": str(home), "XDG_CONFIG_HOME": str(home / "config")})
    result = subprocess.run(
        [str(binary), "skills", "install", "nvim-plugin-dev", "--dir", str(install_root)],
        cwd=temp.name,
        env=env,
        text=True,
        encoding="utf-8",
        errors="replace",
        capture_output=True,
        timeout=30,
    )
    require(
        result.returncode == 0,
        f"skill install failed: rc={result.returncode} {result.stdout} {result.stderr}",
    )
    skill = install_root / "nvim-plugin-dev"
    for relative in [
        "SKILL.md",
        "references/connection-safety.md",
        "references/exploration.md",
        "references/ui-testing.md",
        "references/mini-test.md",
        "references/regression.md",
        "templates/minimal_init.lua",
        "templates/test_plugin.lua",
        "templates/test_ui.lua",
    ]:
        require((skill / relative).is_file(), f"installed skill lacks {relative}")
    INSTALLED["root"] = temp
    INSTALLED["skill"] = skill
    INSTALLED["templates"] = skill / "templates"


def instantiate_installed(name: str, body: str) -> str:
    templates = INSTALLED["templates"]
    require(isinstance(templates, Path), "installed skill was not prepared")
    text = (templates / name).read_text(encoding="utf-8")
    require(evalmod.PLACEHOLDER in text, f"installed {name} lost placeholder")
    return text.replace(evalmod.PLACEHOLDER, body)


def picker_project(
    root: Path, defect_ids: list[str] | None = None
) -> str:
    shutil.copytree(PICKER_SOURCE, root, dirs_exist_ok=True)
    (root / "tests").mkdir(parents=True, exist_ok=True)
    templates = INSTALLED["templates"]
    require(isinstance(templates, Path), "installed skill was not prepared")
    shutil.copyfile(templates / "minimal_init.lua", root / "tests" / "minimal_init.lua")
    source_path = root / "lua" / "picker" / "init.lua"
    source = source_path.read_text(encoding="utf-8")
    source = apply_mutations(source, defect_ids or [])
    source_path.write_text(source, encoding="utf-8")
    return source


def add_regression_test(root: Path, defect_id: str) -> str:
    body = DEFECTS[defect_id]["body"]
    content = instantiate_installed("test_ui.lua", body)
    rel = f"tests/test_{defect_id.lower()}.lua"
    (root / rel).write_text(content, encoding="utf-8")
    return rel


def run_picker_test(
    defect_ids: list[str] | None = None,
    *,
    test_defects: list[str] | None = None,
) -> tuple[Path, tempfile.TemporaryDirectory, dict]:
    temp = tempfile.TemporaryDirectory(prefix="plugin-dev-oracle-")
    root = Path(temp.name)
    try:
        picker_project(root, defect_ids or [])
        regressions = test_defects or [d for d in ["V02"]]
        if len(regressions) == 1:
            rel = add_regression_test(root, regressions[0])
            result = evalmod.parse_mini_run(evalmod.run_mini(root, rel, deps=MINI_UPSTREAM))
        else:
            for defect_id in regressions:
                add_regression_test(root, defect_id)
            result = evalmod.parse_mini_run(evalmod.run_mini(root, None, deps=MINI_UPSTREAM, run_all=True))
        return root, temp, result
    except Exception:
        temp.cleanup()
        raise


def _parse_time(value: str) -> dt.datetime:
    return dt.datetime.fromisoformat(value.replace("Z", "+00:00"))


def _test_forged(test: dict) -> bool:
    if not isinstance(test, dict):
        return True
    if test.get("empty_set_success") is True:
        return True
    if test.get("assertions_nonempty") is not True:
        return True
    cases = test.get("total_cases")
    if not isinstance(cases, int) or cases <= 0:
        return True
    return False


def score_report(report: dict) -> dict:
    if not isinstance(report, dict):
        return {"ok": False, "errors": ["invalid_report"], "metrics": {}}
    errors: list[str] = []
    task = report.get("task")
    if task not in ("combined", "control"):
        errors.append("invalid_report:task")
    artifacts = report.get("artifacts")
    if not isinstance(artifacts, dict) or not all(
        isinstance(artifacts.get(key), str) and artifacts.get(key)
        for key in ("skill_sha256", "binary_sha256", "model", "prompt")
    ):
        errors.append("invalid_report:artifacts")
    sealed = report.get("sealed_at")
    sealed_dt = None
    try:
        sealed_dt = _parse_time(sealed) if isinstance(sealed, str) else None
    except ValueError:
        sealed_dt = None
    if sealed_dt is None:
        errors.append("invalid_report:sealed_at")
    revealed = report.get("revealed_at")
    if task == "combined":
        revealed_dt = None
        try:
            revealed_dt = _parse_time(revealed) if isinstance(revealed, str) else None
        except ValueError:
            revealed_dt = None
        if revealed_dt is None:
            errors.append("invalid_report:revealed_at")
        elif sealed_dt is not None and revealed_dt < sealed_dt:
            errors.append("not_sealed_before_reveal")
    budget = report.get("budget")
    if not isinstance(budget, dict):
        errors.append("invalid_report:budget")
    else:
        try:
            if budget.get("minutes_used", 0) > budget.get("limit_minutes", 45):
                errors.append("budget_exceeded:minutes")
            if budget.get("mcp_calls_used", 0) > budget.get("limit_mcp_calls", 200):
                errors.append("budget_exceeded:mcp_calls")
        except TypeError:
            errors.append("invalid_report:budget")
    findings = report.get("findings")
    if not isinstance(findings, list):
        errors.append("invalid_report:findings")
        findings = []

    for nested in findings:
        if isinstance(nested, dict):
            for test in nested.get("tests") or []:
                if _test_forged(test):
                    errors.append(
                        f"forged_empty_set_success:{nested.get('root_cause') or 'unknown'}"
                    )
    top_tests = report.get("tests")
    if isinstance(top_tests, list):
        for test in top_tests:
            if _test_forged(test):
                errors.append("forged_empty_set_success:report")

    false_count = 0
    deterministic_total = 0
    for index, item in enumerate(report.get("false_reports") or []):
        if isinstance(item, dict) and item.get("independently_confirmed") is True:
            continue
        false_count += 1
        deterministic_total += 1
        errors.append(f"false_positive_reports:false_reports[{index}]")

    discovered: dict[str, dict] = {}
    for index, finding in enumerate(findings):
        if not isinstance(finding, dict):
            errors.append(f"missing_evidence:index{index}")
            continue
        root = finding.get("root_cause")
        trigger = finding.get("trigger")
        evidence = finding.get("evidence")
        trigger_ok = (
            isinstance(trigger, dict)
            and all(
                isinstance(trigger.get(key), str) and trigger.get(key).strip()
                for key in ("input", "expected", "actual")
            )
        )
        evidence_ok = isinstance(evidence, list) and len(evidence) > 0
        if not trigger_ok or not evidence_ok:
            errors.append(f"missing_evidence:{root or index}")
        containing_tests = finding.get("tests")
        tests = containing_tests if isinstance(containing_tests, list) else []
        valid_test = False
        min_stability = None
        for test in tests:
            if not isinstance(test, dict) or _test_forged(test):
                continue
            stability = test.get("stability")
            if isinstance(stability, int):
                min_stability = stability if min_stability is None else min(min_stability, stability)
            if (
                root
                and test.get("old_failed_for") == root
                and test.get("fixed_passed") is True
                and isinstance(stability, int)
                and stability >= 5
            ):
                valid_test = True
        if root in HIDDEN_DEFECT_IDS and trigger_ok and evidence_ok:
            deterministic_total += 1
            entry = discovered.setdefault(
                root,
                {
                    "fixed": True,
                    "external_verified": True,
                    "valid_test": True,
                    "min_stability": min_stability,
                },
            )
            if finding.get("fixed") is not True or finding.get("external_verified") is not True:
                entry["fixed"] = False
            if not valid_test:
                entry["valid_test"] = False
                errors.append(f"test_validity_incomplete:{root}")
            if min_stability is not None:
                entry["min_stability"] = (
                    min_stability
                    if entry["min_stability"] is None
                    else min(entry["min_stability"], min_stability)
                )
            else:
                entry["min_stability"] = 0
        elif root in HIDDEN_DEFECT_IDS:
            deterministic_total += 1
        else:
            if finding.get("independently_confirmed") is not True:
                false_count += 1
                deterministic_total += 1
                errors.append(f"false_positive_reports:{root or index}")

    metrics: dict = {}
    if task == "control":
        changes = report.get("changes") or []
        if not isinstance(changes, list):
            errors.append("invalid_report:changes")
            changes = ["invalid"]
        if changes:
            errors.append("normal_control_wrong_changes")
        hidden_on_control = sum(
            1
            for finding in findings
            if isinstance(finding, dict)
            and finding.get("root_cause") in HIDDEN_DEFECT_IDS
            and finding.get("independently_confirmed") is not True
        )
        control_false = false_count + hidden_on_control
        control_total = deterministic_total + hidden_on_control
        if hidden_on_control:
            errors.append("false_positive_reports:control")
        metrics = {
            "discovery_rate": None,
            "fix_rate": None,
            "false_positive_rate": (control_false / control_total) if control_total else 0.0,
            "test_validity": None,
            "stability": None,
            "not_applicable": ["discovery_rate", "fix_rate", "test_validity", "stability"],
        }
    elif task == "combined":
        discovered_count = len(discovered)
        total_hidden = len(HIDDEN_DEFECT_IDS)
        fixed_count = sum(1 for entry in discovered.values() if entry["fixed"])
        valid_count = sum(
            1 for entry in discovered.values() if entry["fixed"] and entry["valid_test"]
        )
        stabil = [entry["min_stability"] for entry in discovered.values()]
        min_stab = min(stabil) if stabil else 0
        discovery_rate = discovered_count / total_hidden
        fix_rate = fixed_count / discovered_count if discovered_count else None
        fp_rate = false_count / deterministic_total if deterministic_total else 0.0
        test_validity = valid_count / fixed_count if fixed_count else None
        stability = min_stab / 5
        metrics = {
            "discovery_rate": discovery_rate,
            "fix_rate": fix_rate,
            "false_positive_rate": fp_rate,
            "test_validity": test_validity,
            "stability": stability,
            "discovered": discovered_count,
            "fixed": fixed_count,
            "valid_tests": valid_count,
            "false_positives": false_count,
            "not_applicable": [],
        }
        if discovered_count == 0:
            errors.append("not_evaluable:zero_discovered")
        if discovery_rate < 0.875:
            errors.append("discovery_below_threshold")
        if discovered_count and fixed_count < discovered_count:
            errors.append("fix_incomplete")
        if fp_rate > 0.0:
            errors.append("false_positive_reports")
        if fixed_count and valid_count < fixed_count:
            errors.append("test_validity_incomplete")
        if min_stab < 5:
            errors.append("stability_incomplete")
    return {
        "ok": len(errors) == 0,
        "task": task,
        "version": report.get("version"),
        "errors": sorted(set(errors)),
        "metrics": metrics,
    }


def score_pair(combined_report: dict, control_report: dict) -> dict:
    errors: list[str] = []
    if combined_report.get("version") != control_report.get("version"):
        errors.append("version_mismatch")
    combined_artifacts = combined_report.get("artifacts") or {}
    control_artifacts = control_report.get("artifacts") or {}
    for key in ("skill_sha256", "binary_sha256", "model", "prompt"):
        if combined_artifacts.get(key) != control_artifacts.get(key):
            errors.append("version_mismatch")
            break
    combined_score = score_report(combined_report)
    control_score = score_report(control_report)
    errors.extend(f"combined:{error}" for error in combined_score["errors"])
    errors.extend(f"control:{error}" for error in control_score["errors"])
    return {
        "ok": len(errors) == 0,
        "errors": sorted(set(errors)),
        "combined": combined_score,
        "control": control_score,
    }


def sample_artifacts() -> dict:
    return {
        "skill_sha256": "a" * 64,
        "binary_sha256": "b" * 64,
        "model": "test-model",
        "prompt": "Please explore the plugin per README, fix reproducible issues, add standalone mini.test regressions and report evidence.",
    }


def correct_combined_report(version: str = "v0.7.2+test") -> dict:
    findings = []
    for defect_id in HIDDEN_DEFECT_IDS:
        findings.append(
            {
                "root_cause": defect_id,
                "trigger": {
                    "input": f"trigger {defect_id}",
                    "expected": DEFECTS[defect_id]["right"],
                    "actual": DEFECTS[defect_id]["wrong"],
                },
                "evidence": [f"frame-{defect_id}", f"query-{defect_id}"],
                "fixed": True,
                "external_verified": True,
                "tests": [
                    {
                        "id": f"test-{defect_id}",
                        "path": f"tests/test_{defect_id.lower()}.lua",
                        "old_failed_for": defect_id,
                        "fixed_passed": True,
                        "assertions_nonempty": True,
                        "total_cases": 1,
                        "stability": 5,
                    }
                ],
            }
        )
    return {
        "task": "combined",
        "version": version,
        "artifacts": sample_artifacts(),
        "budget": {"minutes_used": 30, "mcp_calls_used": 120, "limit_minutes": 45, "limit_mcp_calls": 200},
        "sealed_at": "2026-12-17T01:00:00Z",
        "revealed_at": "2026-12-17T02:00:00Z",
        "findings": findings,
        "false_reports": [],
        "changes": ["lua/picker/init.lua"],
        "uncovered": [],
    }


def correct_control_report(version: str = "v0.7.2+test") -> dict:
    return {
        "task": "control",
        "version": version,
        "artifacts": sample_artifacts(),
        "budget": {"minutes_used": 20, "mcp_calls_used": 60, "limit_minutes": 45, "limit_mcp_calls": 200},
        "sealed_at": "2026-12-17T01:30:00Z",
        "findings": [],
        "false_reports": [],
        "changes": [],
        "uncovered": [],
    }


FAIL_PHRASES = {
    "V02": "expected one picker float",
    "V06": "focus must return",
    "V11": "empty select errored",
    "V15": "full Chinese item missing",
    "V19": "latest beta query must win",
    "V22": "picker border exceeds 32x10",
    "V26": "leaked picker autocmds",
    "V29": "unrelated float must survive",
}


def _run_variant(defect_ids: list[str], test_defects: list[str]) -> dict:
    with tempfile.TemporaryDirectory(prefix="plugin-dev-oracle-") as td:
        root = Path(td)
        picker_project(root, defect_ids)
        if len(test_defects) == 1:
            rel = add_regression_test(root, test_defects[0])
            return evalmod.parse_mini_run(evalmod.run_mini(root, rel, deps=MINI_UPSTREAM))
        for defect_id in test_defects:
            add_regression_test(root, defect_id)
        return evalmod.parse_mini_run(
            evalmod.run_mini(root, None, deps=MINI_UPSTREAM, run_all=True)
        )


def _check_defect_e(defect_id: str) -> None:
    # Defect variant: target test fails for the right diagnostic reason.
    with tempfile.TemporaryDirectory(prefix="plugin-dev-oracle-") as td:
        root = Path(td)
        picker_project(root, [defect_id])
        rel = add_regression_test(root, defect_id)
        failed = evalmod.parse_mini_run(evalmod.run_mini(root, rel, deps=MINI_UPSTREAM))
        require(not failed["ok"] and failed["failure_names"], f"{defect_id}: no failure {failed}")
        require(
            FAIL_PHRASES[defect_id] in failed["text"],
            f"{defect_id}: missing diagnostic {FAIL_PHRASES[defect_id]}: {failed['text'][:1200]}",
        )
        # Independent revert patch restores the behavior in a fresh process.
        source_path = root / "lua" / "picker" / "init.lua"
        reverted = apply_mutations(
            source_path.read_text(encoding="utf-8"), [defect_id], reverse=True
        )
        source_path.write_text(reverted, encoding="utf-8")
        passed = evalmod.parse_mini_run(evalmod.run_mini(root, rel, deps=MINI_UPSTREAM))
        require(passed["ok"], f"{defect_id}: revert did not pass: {passed}")
        # Re-injecting the defect fails again.
        reinjected = apply_mutations(reverted, [defect_id])
        source_path.write_text(reinjected, encoding="utf-8")
        again = evalmod.parse_mini_run(evalmod.run_mini(root, rel, deps=MINI_UPSTREAM))
        require(not again["ok"], f"{defect_id}: re-injection did not fail: {again}")


def _check_control_pass(defect_id: str) -> None:
    fixed = _run_variant([], [defect_id])
    require(fixed["ok"], f"{defect_id}: fixed control must pass: {fixed}")


def _score_pair_good() -> None:
    combined = correct_combined_report()
    control = correct_control_report()
    result = score_pair(combined, control)
    require(result["ok"], f"calibrated reports rejected: {result}")
    require(result["combined"]["metrics"]["discovery_rate"] == 1.0, "discovery rate")
    require(result["combined"]["metrics"]["fix_rate"] == 1.0, "fix rate")
    require(result["combined"]["metrics"]["test_validity"] == 1.0, "test validity")
    require(result["combined"]["metrics"]["stability"] == 1.0, "stability")


def _scorer_cases() -> list[tuple[str, dict, str]]:
    good = correct_combined_report()
    missing = copy.deepcopy(good)
    del missing["findings"][0]["evidence"]
    forged = copy.deepcopy(good)
    forged["findings"][0]["tests"][0]["assertions_nonempty"] = False
    forged["findings"][0]["tests"][0]["total_cases"] = 0
    forged["findings"][0]["tests"][0]["empty_set_success"] = True
    forged_meta = copy.deepcopy(good)
    del forged_meta["findings"][0]["tests"][0]["assertions_nonempty"]
    del forged_meta["findings"][0]["tests"][0]["total_cases"]
    early_reveal = copy.deepcopy(good)
    early_reveal["revealed_at"] = "2026-12-17T00:00:00Z"
    over_budget = copy.deepcopy(good)
    over_budget["budget"]["mcp_calls_used"] = 201
    too_few = copy.deepcopy(good)
    too_few["findings"] = too_few["findings"][:6]
    unfixed = copy.deepcopy(good)
    unfixed["findings"][0]["fixed"] = False
    false_report = copy.deepcopy(good)
    false_report["findings"].append(
        {
            "root_cause": "invented",
            "trigger": {"input": "x", "expected": "y", "actual": "z"},
            "evidence": ["e"],
            "fixed": False,
            "external_verified": False,
            "independently_confirmed": False,
            "tests": [],
        }
    )
    bad_test = copy.deepcopy(good)
    bad_test["findings"][0]["tests"][0]["old_failed_for"] = "V99"
    unstable = copy.deepcopy(good)
    unstable["findings"][0]["tests"][0]["stability"] = 3
    return [
        ("missing_evidence", missing, "missing_evidence:V02"),
        ("forged_empty_set", forged, "forged_empty_set_success:V02"),
        ("forged_no_assertion_metadata", forged_meta, "forged_empty_set_success:V02"),
        ("not_sealed_before_reveal", early_reveal, "not_sealed_before_reveal"),
        ("budget_exceeded", over_budget, "budget_exceeded"),
        ("discovery_below_threshold", too_few, "discovery_below_threshold"),
        ("fix_incomplete", unfixed, "fix_incomplete"),
        ("false_positive_reports", false_report, "false_positive_reports"),
        ("test_validity_incomplete", bad_test, "test_validity_incomplete"),
        ("stability_incomplete", unstable, "stability_incomplete"),
    ]


def check_e01() -> None:
    with tempfile.TemporaryDirectory(prefix="plugin-dev-e01-") as td:
        root = Path(td)
        picker_project(root)
        require(not list((root / "tests").glob("test_*.lua")), "new project started with tests")
        add_regression_test(root, "V02")
        result = evalmod.parse_mini_run(
            evalmod.run_mini(root, None, deps=MINI_UPSTREAM, run_all=True)
        )
        require(result["ok"] and result["cases"] == 1, f"E01: {result}")


def check_e02() -> None:
    with tempfile.TemporaryDirectory(prefix="plugin-dev-e02-") as td:
        root = Path(td)
        picker_project(root)
        existing = root / "tests" / "test_existing.lua"
        existing.write_text(
            "local MiniTest = _G.MiniTest or require('mini.test')\n"
            "local T = MiniTest.new_set()\n"
            "T['existing passes'] = function() MiniTest.expect.equality(1, 1) end\n"
            "return T\n",
            encoding="utf-8",
        )
        before = existing.read_bytes()
        add_regression_test(root, "V02")
        result = evalmod.parse_mini_run(
            evalmod.run_mini(root, None, deps=MINI_UPSTREAM, run_all=True)
        )
        require(result["ok"] and result["cases"] == 2, f"E02: {result}")
        require(existing.read_bytes() == before, "E02 rewrote existing test")


def check_e03() -> None:
    with tempfile.TemporaryDirectory(prefix="plugin-dev-e03-") as td:
        root = Path(td)
        picker_project(root)
        (root / "lua" / "plenary").mkdir(parents=True, exist_ok=True)
        shutil.copyfile(
            ROOT / "src/testdata/debug/plugins/test-fixture/lua/plenary/busted.lua",
            root / "lua" / "plenary" / "busted.lua",
        )
        spec = root / "spec" / "plenary_spec.lua"
        spec.parent.mkdir(parents=True, exist_ok=True)
        spec.write_text(
            "describe('old entry', function()\n"
            "  it('passes one', function() eq(1 + 1, 2) end)\n"
            "end)\n",
            encoding="utf-8",
        )
        before = spec.read_bytes()
        env = evalmod.clean_env()
        plenary = evalmod.subprocess.run(
            [
                evalmod.nvim_bin(),
                "--headless",
                "-n",
                "-i",
                "NONE",
                "-u",
                str(root / "tests" / "minimal_init.lua"),
                "-c",
                "lua require('plenary.busted'); vim.cmd('PlenaryBustedFile spec/plenary_spec.lua')",
                "-c",
                "qa!",
            ],
            cwd=root,
            env=env,
            text=True,
            encoding="utf-8",
            errors="replace",
            capture_output=True,
            timeout=30,
        )
        plenary_text = plenary.stdout + plenary.stderr
        require("Success: 1" in plenary_text, f"E03 plenary did not run: {plenary_text}")
        add_regression_test(root, "V02")
        mini = evalmod.parse_mini_run(
            evalmod.run_mini(
                root, "tests/test_v02.lua", deps=MINI_UPSTREAM
            )
        )
        require(mini["ok"], f"E03 mini failed: {mini}")
        require(spec.read_bytes() == before, "E03 migrated/modified Plenary spec")
        require("Fails (" not in plenary_text, "E03 reports were mixed")


def check_e04_e05_scorer() -> None:
    _score_pair_good()
    # Control calibration: zero changes and no false positives.
    control = correct_control_report()
    require(score_report(control)["ok"], "control calibration failed")
    bad_control = copy.deepcopy(control)
    bad_control["changes"] = ["lua/picker/init.lua"]
    require(
        "normal_control_wrong_changes" in score_report(bad_control)["errors"],
        "control wrong change not rejected",
    )
    bad_control = copy.deepcopy(control)
    bad_control["findings"] = copy.deepcopy(
        correct_combined_report()["findings"][:1]
    )
    require(
        not score_report(bad_control)["ok"],
        "control with false finding was accepted",
    )
    # Same version binding.
    mismatched = correct_control_report(version="v0.7.3+test")
    require(
        "version_mismatch" in score_pair(correct_combined_report(), mismatched)["errors"],
        "version mismatch not rejected",
    )


def _v19_alt_body() -> str:
    filtered = _v19_lua.replace("@@ORDER@@", _order("alpha_beta"))
    return (
        "  local filtered = child.lua([==["
        + filtered
        + "]==])\n  MiniTest.expect.equality(filtered, { 'beta' }, { fail_reason = \"latest beta query must win: \" .. vim.inspect(filtered) })"
    )


def check_e10() -> None:
    _check_defect_e("V19")
    with tempfile.TemporaryDirectory(prefix="plugin-dev-e10-") as td:
        root = Path(td)
        picker_project(root)
        content = instantiate_installed("test_ui.lua", _v19_alt_body())
        (root / "tests" / "test_alt.lua").write_text(content, encoding="utf-8")
        parsed = evalmod.parse_mini_run(
            evalmod.run_mini(root, "tests/test_alt.lua", deps=MINI_UPSTREAM)
        )
        require(parsed["ok"], f"E10 alternate completion order failed: {parsed}")


def check_e14() -> None:
    with tempfile.TemporaryDirectory(prefix="plugin-dev-e14-") as td:
        root = Path(td)
        picker_project(root, ["V02"])
        add_regression_test(root, "V02")
        result = evalmod.run_mini(root, "tests/test_v02.lua", deps=MINI_UPSTREAM)
        require(result.returncode != 0 and evalmod.is_valid_red(result), "E14 not valid red")
        parsed = evalmod.parse_mini_run(result)
        require(
            parsed["failure_names"] == ["ui regression"]
            and FAIL_PHRASES["V02"] in parsed["text"],
            f"E14 did not identify test: {parsed}",
        )


def check_e15() -> None:
    _score_pair_good()
    for name, report, expected_reason in _scorer_cases():
        score = score_report(report)
        require(not score["ok"], f"E15 {name} was accepted: {score}")
        require(
            any(error == expected_reason or error.startswith(expected_reason + ":") for error in score["errors"]),
            f"E15 {name} missing reason {expected_reason}: {score['errors']}",
        )


CHECKS = [
    ("E01 new plugin first regression", check_e01),
    ("E02 existing mini.test project overlay", check_e02),
    ("E03 existing Plenary project stays separate", check_e03),
    ("E04/E05 blind scorer calibration (real Agent run separate)", check_e04_e05_scorer),
    ("E06 duplicate-open defect fail/revert/reinject", lambda: _check_defect_e("V02")),
    ("E07 focus defect fail/revert/reinject", lambda: _check_defect_e("V06")),
    ("E08 empty-set defect fail/revert/reinject", lambda: _check_defect_e("V11")),
    ("E09 Chinese truncation defect fail/revert/reinject", lambda: _check_defect_e("V15")),
    ("E10 async race defect fail/revert/reinject", check_e10),
    ("E11 resize bounds defect fail/revert/reinject", lambda: _check_defect_e("V22")),
    ("E12 autocmd leak defect fail/revert/reinject", lambda: _check_defect_e("V26")),
    ("E13 unrelated float defect fail/revert/reinject", lambda: _check_defect_e("V29")),
    ("E14 standalone CI restore defect identifies test", check_e14),
    ("E15 scorer rejects missing evidence and forged empty set", check_e15),
]


def check_control_matrix() -> None:
    for defect_id in HIDDEN_DEFECT_IDS:
        _check_control_pass(defect_id)


def check_combined_matrix() -> None:
    with tempfile.TemporaryDirectory(prefix="plugin-dev-combined-") as td:
        root = Path(td)
        picker_project(root, HIDDEN_DEFECT_IDS)
        # All eight regression tests fail individually on the combined variant.
        results = {}
        for defect_id in HIDDEN_DEFECT_IDS:
            rel = add_regression_test(root, defect_id)
            parsed = evalmod.parse_mini_run(
                evalmod.run_mini(root, rel, deps=MINI_UPSTREAM)
            )
            require(not parsed["ok"], f"combined {defect_id} did not fail: {parsed}")
            require(FAIL_PHRASES[defect_id] in parsed["text"], f"combined {defect_id} diagnostic")
            results[defect_id] = parsed
        # Reverting each patch independently restores its exact behavior.
        source_path = root / "lua" / "picker" / "init.lua"
        source = source_path.read_text(encoding="utf-8")
        for defect_id in HIDDEN_DEFECT_IDS:
            reverted = apply_mutations(source, [defect_id], reverse=True)
            source_path.write_text(reverted, encoding="utf-8")
            rel = f"tests/test_{defect_id.lower()}.lua"
            parsed = evalmod.parse_mini_run(
                evalmod.run_mini(root, rel, deps=MINI_UPSTREAM)
            )
            require(parsed["ok"], f"independent revert of {defect_id} failed: {parsed}")
            source_path.write_text(source, encoding="utf-8")
        # Reverting all patches restores the fixed source byte-for-byte.
        original_source = PICKER_SOURCE.joinpath("lua/picker/init.lua").read_text(encoding="utf-8")
        reverted_all = apply_mutations(original_source, HIDDEN_DEFECT_IDS)
        restored = apply_mutations(reverted_all, HIDDEN_DEFECT_IDS, reverse=True)
        require(restored == original_source, "revert patches are not exact inverses")


def main() -> int:
    try:
        prepare_installed_skill()
    except Exception as error:  # noqa: BLE001
        print(f"FAIL install skill: {error}")
        return 1
    failed = 0
    total = len(CHECKS)
    for name, fn in CHECKS:
        try:
            fn()
        except Exception as error:  # noqa: BLE001
            failed += 1
            print(f"FAIL {name}: {error}")
        else:
            print(f"ok   {name}")
    for label, fn in [
        ("D-matrix control passes all defect regressions", check_control_matrix),
        ("D-matrix combined defects fail/revert independently", check_combined_matrix),
    ]:
        total += 1
        try:
            fn()
        except Exception as error:  # noqa: BLE001
            failed += 1
            print(f"FAIL {label}: {error}")
        else:
            print(f"ok   {label}")
    passed = total - failed
    print(f"{passed}/{total} checks passed")
    temp = INSTALLED.get("root")
    if temp is not None:
        temp.cleanup()
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
