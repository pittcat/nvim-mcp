#!/usr/bin/env python3
"""Deterministic checks for the two bundled Lua skills.

Run from the repository root:

    python3 tests/skills_lua.py

Run against an installed skills directory:

    python3 tests/skills_lua.py /path/to/skills

The checks cover the rule modules, the template table, the documented JSON
contract and the absence of machine-specific paths. They do not execute Lua
and do not replace the agent-level scenario records in
docs/skills/scenarios.md.
"""

from __future__ import annotations

import importlib.util
import json
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path
from typing import Any

sys.dont_write_bytecode = True

REPO_ROOT = Path(__file__).resolve().parent.parent
SKILLS_ROOT = Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else REPO_ROOT / "skills"

GENERATE_DIR = SKILLS_ROOT / "generate-safe-nvim-lua"
REWRITE_DIR = SKILLS_ROOT / "rewrite-unsafe-nvim-lua"

STATUSES = {"ok", "need_probe", "rejected"}
INTENTS = {
    "readonly_query",
    "capability_probe",
    "buffer_read",
    "filesystem_query",
    "ui_annotation",
    "buffer_edit",
    "command_exec",
}
RISKS = {"low", "medium", "high"}
GENERATE_MODES = {"direct", "probe_first", "template_only"}
REWRITE_MODES = {"direct_rewrite", "probe_first", "reject"}
PREFLIGHT_KEYS = {
    "lint_passed",
    "blocked_patterns",
    "warnings",
    "requires_confirmation",
}

APPROVED_TEMPLATES = {
    "get_version",
    "get_current_buf",
    "get_current_win",
    "get_current_file",
    "get_cursor",
    "get_buf_lines",
    "list_bufs",
    "get_stdpath",
    "probe_capabilities",
    "set_extmark_virt_text",
}


def load_module(path: Path, name: str) -> Any:
    spec = importlib.util.spec_from_file_location(name, path)
    if spec is None or spec.loader is None:
        raise AssertionError(f"cannot load {path}")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def require(condition: bool, message: str) -> None:
    if not condition:
        raise AssertionError(message)


def required_files() -> None:
    for path in [
        GENERATE_DIR / "SKILL.md",
        GENERATE_DIR / "templates.json",
        GENERATE_DIR / "lint_rules.py",
        REWRITE_DIR / "SKILL.md",
        REWRITE_DIR / "lint_rules.py",
    ]:
        require(path.is_file(), f"missing bundled file: {path}")
        require(path.stat().st_size > 0, f"empty bundled file: {path}")


def render_template(lint: Any, template: str) -> str:
    return lint.fill_template(
        template, key="config", line=0, text="example", hl_group="Comment"
    )


def templates_are_approved() -> dict[str, str]:
    templates = json.loads((GENERATE_DIR / "templates.json").read_text())
    require(isinstance(templates, dict), "templates.json must be an object")
    require(
        set(templates) == APPROVED_TEMPLATES,
        f"template keys differ: {sorted(set(templates) ^ APPROVED_TEMPLATES)}",
    )
    for name, code in templates.items():
        require(isinstance(code, str) and code.strip(), f"empty template: {name}")
    return templates


def templates_lint_clean(templates: dict[str, str]) -> None:
    lint = load_module(GENERATE_DIR / "lint_rules.py", "generate_lint_rules")
    for name, template in templates.items():
        result = lint.lint_generated_lua(render_template(lint, template))
        require(result["ok"], f"template {name} fails lint: {result}")
        require(result["blocked_patterns"] == [], f"template {name} blocked: {result}")


def template_placeholders_are_encoded() -> None:
    lint = load_module(GENERATE_DIR / "lint_rules.py", "generate_lint_fill")
    templates = templates_are_approved()
    template = templates["set_extmark_virt_text"]
    code = lint.fill_template(
        template, line=0, text='say "hi"\\now\nnext', hl_group="Comment"
    )
    require('\\"' in code, f"quote was not escaped: {code}")
    require("\\\\" in code, f"backslash was not escaped: {code}")
    require("\\n" in code, f"newline was not escaped: {code}")
    require(
        code.count("\n") == template.count("\n"),
        f"encoded text introduced a line break: {code}",
    )
    require(lint.lint_generated_lua(code)["ok"], f"filled template fails lint: {code}")

    for bad_line in (-1, 1.5, True, "1"):
        try:
            lint.fill_template(template, line=bad_line, text="x", hl_group="Comment")
        except ValueError:
            pass
        else:
            raise AssertionError(f"accepted non-integer line: {bad_line!r}")
    for bad_key in ("runtime", None):
        try:
            lint.fill_template(templates["get_stdpath"], key=bad_key)
        except ValueError:
            pass
        else:
            raise AssertionError(f"accepted stdpath key: {bad_key!r}")
    try:
        lint.fill_template(template, line=0, text="x")
    except ValueError:
        pass
    else:
        raise AssertionError("accepted a template with an unfilled highlight group")

    unfilled = lint.lint_generated_lua(template)
    require(not unfilled["ok"], "an unfilled template must not lint clean")
    require(
        any("unfilled template placeholder" in item for item in unfilled["blocked_patterns"]),
        f"missing placeholder reason: {unfilled}",
    )


def lint_cli_reads_stdin() -> None:
    for module in (
        GENERATE_DIR / "lint_rules.py",
        REWRITE_DIR / "lint_rules.py",
    ):
        safe = subprocess.run(
            [sys.executable, str(module)],
            input="return vim.api.nvim_buf_get_name(0)",
            capture_output=True,
            text=True,
        )
        require(safe.returncode == 0, f"{module} rejected safe code: {safe.stdout}{safe.stderr}")
        require(json.loads(safe.stdout)["ok"] is True, f"{module} safe output: {safe.stdout}")

        blocked = subprocess.run(
            [sys.executable, str(module)],
            input='vim.cmd("edit other-file.txt")',
            capture_output=True,
            text=True,
        )
        require(blocked.returncode != 0, f"{module} accepted vim.cmd")
        payload = json.loads(blocked.stdout)
        require(payload["ok"] is False, f"{module} blocked output: {payload}")
        require(payload["blocked_patterns"], f"{module} gave no blocked reason")

        missing = subprocess.run(
            [sys.executable, str(module), str(REPO_ROOT / "missing-snippet.lua")],
            capture_output=True,
            text=True,
        )
        require(missing.returncode != 0, f"{module} accepted a missing file")
        require(json.loads(missing.stdout)["ok"] is False, f"{module} missing output: {missing.stdout}")


def forbidden_patterns_blocked() -> None:
    lint = load_module(GENERATE_DIR / "lint_rules.py", "generate_lint_rules_blocked")
    samples = {
        "deprecated virtual text": 'vim.api.nvim_buf_set_virtual_text(0, 0, 0, {})',
        "vim.cmd": 'vim.cmd("edit other-file.txt")',
        "nvim_command": 'vim.api.nvim_command("write")',
        "loadstring": 'loadstring("return 1")()',
        "dofile": 'dofile("/tmp/x.lua")',
        "package.loadlib": 'package.loadlib("/tmp/x.so", "luaopen_x")',
        "os.execute": 'os.execute("rm -rf /tmp/x")',
        "io.popen": 'io.popen("ls"):read("*a")',
        "require": 'require("unknown.module")',
    }
    for label, code in samples.items():
        result = lint.lint_generated_lua(code)
        require(not result["ok"], f"{label} must be blocked: {result}")
        require(result["blocked_patterns"], f"{label} produced no reason")


def stdpath_allowlist_enforced() -> None:
    lint = load_module(GENERATE_DIR / "lint_rules.py", "generate_lint_rules_stdpath")
    for key in ["config", "data", "cache", "state", "log"]:
        require(lint.check_stdpath_key(key), f"{key} should be allowed")
        result = lint.lint_generated_lua(f'return vim.fn.stdpath("{key}")')
        require(result["ok"], f"stdpath {key} should lint clean: {result}")
    require(not lint.check_stdpath_key("runtime"), "runtime must not be allowed")
    result = lint.lint_generated_lua('return vim.fn.stdpath("runtime")')
    require(not result["ok"], "invalid stdpath key must be blocked")
    require(
        any("invalid stdpath key: runtime" in item for item in result["blocked_patterns"]),
        f"missing stdpath reason: {result}",
    )


def rewrite_detects_unsafe() -> None:
    lint = load_module(REWRITE_DIR / "lint_rules.py", "rewrite_lint_rules")
    issues = lint.detect_unsafe_patterns('vim.cmd("edit other-file.txt")')
    require(
        any("forbidden pattern" in issue for issue in issues),
        f"vim.cmd not detected: {issues}",
    )
    issues = lint.detect_unsafe_patterns('return vim.fn.stdpath("runtime")')
    require(
        any("invalid stdpath key: runtime" in issue for issue in issues),
        f"stdpath key not detected: {issues}",
    )
    clean = lint.detect_unsafe_patterns("return vim.api.nvim_buf_get_name(0)")
    require(clean == [], f"safe code reported as unsafe: {clean}")
    result = lint.lint_generated_lua("return vim.api.nvim_buf_get_name(0)")
    require(result["ok"], f"safe code fails rewrite lint: {result}")


def validate_contract(payload: dict[str, Any], modes: set[str]) -> None:
    require(set(payload) >= {
        "status",
        "intent_class",
        "mode",
        "risk",
        "template",
        "code",
        "why",
        "preflight",
    }, f"contract keys missing: {sorted(payload)}")
    require(payload["status"] in STATUSES, f"bad status: {payload['status']}")
    require(payload["intent_class"] in INTENTS, f"bad intent: {payload['intent_class']}")
    require(payload["mode"] in modes, f"bad mode: {payload['mode']}")
    require(payload["risk"] in RISKS, f"bad risk: {payload['risk']}")
    require(isinstance(payload["why"], str) and payload["why"], "why must be text")
    preflight = payload["preflight"]
    require(isinstance(preflight, dict), "preflight must be an object")
    require(set(preflight) >= PREFLIGHT_KEYS, f"preflight keys: {sorted(preflight)}")
    require(isinstance(preflight["lint_passed"], bool), "lint_passed must be bool")
    require(isinstance(preflight["requires_confirmation"], bool), "confirmation bool")
    require(isinstance(preflight["blocked_patterns"], list), "blocked list")
    require(isinstance(preflight["warnings"], list), "warnings list")
    if payload["status"] == "rejected":
        require(payload["code"] == "", "rejected result must have empty code")
        require(payload["template"] is None, "rejected result has no template")
        require(not preflight["lint_passed"], "rejected result cannot claim lint pass")
    else:
        require(isinstance(payload["code"], str) and payload["code"], "code required")


def contract_examples() -> None:
    templates = templates_are_approved()
    lint = load_module(GENERATE_DIR / "lint_rules.py", "generate_lint_rules_contract")
    generated = {
        "status": "ok",
        "intent_class": "readonly_query",
        "mode": "direct",
        "risk": "low",
        "template": "get_current_file",
        "code": templates["get_current_file"],
        "why": "current buffer name is a low-risk readonly query",
        "preflight": {
            "lint_passed": True,
            "blocked_patterns": [],
            "warnings": [],
            "requires_confirmation": False,
        },
    }
    validate_contract(generated, GENERATE_MODES)
    require(lint.lint_generated_lua(generated["code"])["ok"], "generated code fails lint")

    rejected = {
        "status": "rejected",
        "intent_class": "command_exec",
        "mode": "reject",
        "risk": "high",
        "template": None,
        "code": "",
        "why": "command execution is outside the rewrite policy",
        "preflight": {
            "lint_passed": False,
            "blocked_patterns": ["vim.cmd"],
            "warnings": [],
            "requires_confirmation": False,
        },
    }
    validate_contract(rejected, REWRITE_MODES)

    probe = {
        "status": "need_probe",
        "intent_class": "ui_annotation",
        "mode": "probe_first",
        "risk": "medium",
        "template": "probe_capabilities",
        "code": render_template(lint, templates["probe_capabilities"]),
        "why": "capabilities are unknown before a side effect",
        "preflight": {
            "lint_passed": True,
            "blocked_patterns": [],
            "warnings": [],
            "requires_confirmation": False,
        },
    }
    validate_contract(probe, REWRITE_MODES)
    require(lint.lint_generated_lua(probe["code"])["ok"], "probe code fails lint")


def missing_capability_returns_probe() -> None:
    templates = templates_are_approved()
    lint = load_module(GENERATE_DIR / "lint_rules.py", "generate_lint_rules_probe")
    probe = render_template(lint, templates["probe_capabilities"])
    for marker in ["version", "has_set_extmark", "has_buf_get_lines", "current_buf"]:
        require(marker in probe, f"probe template lacks {marker}")
    text = (GENERATE_DIR / "SKILL.md").read_text()
    require("Return `need_probe`" in text, "probe-first policy text missing")
    require("lint dependency missing" in text, "missing lint dependency rule absent")
    require("do not claim a passing check" in text, "missing check must not claim pass")


def lua_string_list(values: list[str]) -> str:
    encoded = ", ".join(json.dumps(value, ensure_ascii=False) for value in values)
    return "{" + encoded + "}"


def selection_snippet_matches_editor() -> None:
    text = (SKILLS_ROOT / "nvim-context" / "SKILL.md").read_text()
    blocks = re.findall(r"```lua\n(.*?)```", text, re.S)
    snippet = next((block for block in blocks if "nvim_get_mode" in block), None)
    require(snippet is not None, "nvim-context SKILL.md lacks the selection snippet")

    nvim = shutil.which("nvim")
    if nvim is None:
        print("selection snippet live check skipped: nvim not found")
        return

    cases = [
        (
            "chinese single character",
            ["中", "abc", "末"],
            1,
            0,
            'vim.cmd("normal! v")',
            {
                "active": True,
                "selection_mode": "charwise",
                "start_line": 0,
                "start_col": 0,
                "end_line": 1,
                "end_col": 3,
                "columns_known": True,
                "text": ["中"],
            },
        ),
        (
            "multiline charwise",
            ["中文", "abc", "末"],
            1,
            0,
            'vim.cmd("normal! vj")',
            {
                "active": True,
                "selection_mode": "charwise",
                "start_line": 0,
                "start_col": 0,
                "end_line": 2,
                "end_col": 1,
                "text": ["中文", "a"],
            },
        ),
        (
            "reversed charwise",
            ["中文", "abc", "末"],
            3,
            0,
            'vim.cmd("normal! vk")',
            {
                "active": True,
                "selection_mode": "charwise",
                "start_line": 1,
                "start_col": 0,
                "end_line": 3,
                "end_col": 3,
                "text": ["abc", "末"],
            },
        ),
        (
            "linewise",
            ["中文", "abc", "末"],
            1,
            0,
            'vim.cmd("normal! Vj")',
            {
                "active": True,
                "selection_mode": "linewise",
                "start_line": 0,
                "start_col": 0,
                "end_line": 2,
                "end_col": -1,
                "text": ["中文", "abc"],
            },
        ),
        (
            "blockwise",
            ["中文", "abc", "末"],
            1,
            0,
            'vim.cmd("normal! \\22j"); vim.cmd("normal! l")',
            {
                "active": True,
                "selection_mode": "blockwise",
                "start_line": 0,
                "end_line": 2,
                "columns_known": False,
                "text": ["中", "ab"],
            },
        ),
        (
            "stale marks",
            ["中文", "abc"],
            1,
            0,
            'vim.cmd("normal! vj"); vim.cmd("normal! \\27")',
            {"active": False, "range_known": False},
        ),
    ]
    with tempfile.TemporaryDirectory() as directory:
        snippet_path = Path(directory) / "selection.lua"
        snippet_path.write_text(snippet)
        for name, lines, line, col, command, expected in cases:
            setup = (
                f"vim.api.nvim_buf_set_lines(0, 0, -1, false, "
                f"{lua_string_list(lines)}); "
                f"vim.api.nvim_win_set_cursor(0, {{{line}, {col}}}); {command}"
            )
            result = subprocess.run(
                [
                    nvim,
                    "--headless",
                    "-u",
                    "NONE",
                    "-c",
                    f"lua {setup}",
                    "-c",
                    f'lua print(vim.json.encode(dofile("{snippet_path}")))',
                    "-c",
                    "qa!",
                ],
                capture_output=True,
                text=True,
            )
            require(result.returncode == 0, f"{name}: nvim failed: {result.stderr}")
            combined = "\n".join(
                part for part in (result.stdout, result.stderr) if part.strip()
            )
            output_lines = [line for line in combined.splitlines() if line.startswith("{")]
            require(output_lines, f"{name}: nvim printed no JSON; output={combined!r}")
            payload = json.loads(output_lines[-1])
            for key, value in expected.items():
                require(
                    payload.get(key) == value,
                    f"{name}: {key} was {payload.get(key)!r}, expected {value!r}",
                )


def no_machine_paths() -> None:
    forbidden = ["/home/", "~/.", ".agents/skills", ".cache/"]
    for path in SKILLS_ROOT.rglob("*"):
        if not path.is_file() or path.suffix not in {".md", ".json", ".py"}:
            continue
        text = path.read_text()
        for marker in forbidden:
            require(
                marker not in text,
                f"machine-specific path {marker!r} in {path}",
            )


def main() -> int:
    checks = [
        required_files,
        templates_lint_clean,
        template_placeholders_are_encoded,
        lint_cli_reads_stdin,
        forbidden_patterns_blocked,
        stdpath_allowlist_enforced,
        rewrite_detects_unsafe,
        contract_examples,
        missing_capability_returns_probe,
        selection_snippet_matches_editor,
        no_machine_paths,
    ]
    templates = templates_are_approved()
    for check in checks:
        if check is templates_lint_clean:
            check(templates)
        else:
            check()
    print(f"skills_lua: {len(checks)} checks passed under {SKILLS_ROOT}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
