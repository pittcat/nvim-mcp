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


@check("G portable templates present (optional until U5)")
def check_templates_manifest() -> None:
    expected = [
        "minimal_init.lua",
        "test_plugin.lua",
        "test_ui.lua",
    ]
    if not TEMPLATES.exists():
        return
    for name in expected:
        path = TEMPLATES / name
        require(path.is_file(), f"missing template {name}")
        require(path.read_text(encoding="utf-8").strip() != "", f"empty template {name}")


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
