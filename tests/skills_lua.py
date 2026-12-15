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
    params: dict[str, Any] = {}
    if "{key}" in template:
        params["key"] = "config"
    if "{line}" in template:
        params["line"] = 0
    if "{text_literal}" in template:
        params["text"] = "example"
    if "{hl_group_literal}" in template:
        params["hl_group"] = "Comment"
    return lint.fill_template(template, **params)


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

    # Replacements are single-pass: text containing another placeholder must
    # stay literal inside the string literal.
    injected = lint.fill_template(
        template, line=0, text="{hl_group_literal}", hl_group="Comment"
    )
    require(
        '"{hl_group_literal}"' in injected,
        f"replacement text was rescanned: {injected}",
    )
    require(
        injected.count('"Comment"') == 1,
        f"highlight group was inserted more than once: {injected}",
    )
    require(lint.lint_generated_lua(injected)["ok"], f"injected template fails lint: {injected}")

    # Unknown placeholders and missing/unused parameters are fill-time errors.
    for bad_template in ("return {unknown_param}", "return {other}"):
        try:
            lint.fill_template(bad_template)
        except ValueError as error:
            require("unknown template placeholder" in str(error), str(error))
        else:
            raise AssertionError(f"accepted unknown placeholder: {bad_template}")
    try:
        lint.fill_template(templates["get_stdpath"])
    except ValueError as error:
        require("missing" in str(error).lower() or "invalid stdpath key" in str(error), str(error))
    else:
        raise AssertionError("accepted a template with a missing parameter")
    try:
        lint.fill_template("return vim.version()", key="config")
    except ValueError as error:
        require("unknown template parameter" in str(error), str(error))
    else:
        raise AssertionError("accepted an unused template parameter")

    # Generic lint treats ordinary Lua tables like {name} as legal Lua, not
    # as template placeholders.
    for legal_table in ("return {name}", "local name = 1; return {name}", "return {name = 1}"):
        result = lint.lint_generated_lua(legal_table)
        require(result["ok"], f"legal table was treated as placeholder: {legal_table}: {result}")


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
        require(missing.returncode == 2, f"{module} missing file exit code: {missing.returncode}")
        require(json.loads(missing.stdout)["ok"] is False, f"{module} missing output: {missing.stdout}")

        empty = subprocess.run(
            [sys.executable, str(module)],
            input="",
            capture_output=True,
            text=True,
        )
        require(empty.returncode == 1, f"{module} accepted empty input: {empty.stdout}")
        empty_payload = json.loads(empty.stdout)
        require(empty_payload["ok"] is False, f"{module} empty output: {empty_payload}")
        require(empty_payload["blocked_patterns"], f"{module} empty input gave no reason")

        no_paren = subprocess.run(
            [sys.executable, str(module)],
            input='vim . cmd "edit other-file.txt"',
            capture_output=True,
            text=True,
        )
        require(no_paren.returncode == 1, f"{module} accepted no-paren whitespace call")
        require(
            json.loads(no_paren.stdout)["blocked_patterns"],
            f"{module} no-paren output: {no_paren.stdout}",
        )

        false_positive = subprocess.run(
            [sys.executable, str(module)],
            input='return "vim.cmd(\'edit\')"',
            capture_output=True,
            text=True,
        )
        require(false_positive.returncode == 0, f"{module} blocked string text: {false_positive.stdout}")
        if module.name == REWRITE_DIR.name or module == REWRITE_DIR / "lint_rules.py":
            payload = json.loads(blocked.stdout)
            require("issues" in payload, f"{module} CLI lacks issues field: {payload}")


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


def lexical_rules_cover_report_cases() -> None:
    modules = [
        load_module(GENERATE_DIR / "lint_rules.py", "generate_lint_lex"),
        load_module(REWRITE_DIR / "lint_rules.py", "rewrite_lint_lex"),
    ]
    forbidden_cases = {
        "whitespace member access": [
            'vim . cmd ("edit x")',
            'vim . api . nvim_command ("q")',
            'os . execute ("ls")',
            'vim\n. cmd\n("x")',
        ],
        "no-paren string call": [
            'vim.cmd "edit x"',
            'require "unknown.module"',
            'os.execute [[rm -rf /tmp/x]]',
            'loadstring [[return 1]]',
        ],
        "commands": [
            'vim.cmd("edit x")',
            'vim.api.nvim_command("write")',
        ],
        "system calls": [
            'os.execute("ls")',
            'io.popen("ls")',
            'vim.fn.system("ls")',
            'vim.fn.systemlist("ls")',
            'vim.fn.jobstart("ls")',
            'vim.fn.termopen("ls")',
            'vim.system({"ls"})',
        ],
        "text modification": [
            'vim.api.nvim_buf_set_virtual_text(0, 0, 0, {})',
            'vim.api.nvim_buf_set_lines(0, 0, 1, false, {"x"})',
            'vim.api.nvim_buf_set_text(0, 0, 0, 0, 0, {"x"})',
        ],
        "simulated keypresses": [
            'vim.api.nvim_input("i")',
            'vim.api.nvim_feedkeys("i", "n", false)',
            'vim.fn.feedkeys("i")',
        ],
        "original forbidden items": [
            'loadstring("return 1")()',
            'dofile("/tmp/x.lua")',
            'package.loadlib("/tmp/x.so", "luaopen_x")',
            'require("unknown")',
        ],
    }
    safe_cases = [
        'return vim.api.nvim_buf_get_name(0)',
        'return "vim.cmd(\'edit\')"',
        'return [[os.execute("rm")]]',
        'return "require(\\"x\\")"',
        '-- vim.cmd("edit")\nreturn 1',
        '--[=[ require("x") ]=]\nreturn 1',
        'return 1',
        'return "a\\\\"',
    ]
    stdpath_ok = [
        'return vim.fn.stdpath("config")',
        "return vim.fn.stdpath('data')",
        'return vim.fn.stdpath [[cache]]',
        'return vim . fn . stdpath ( "state" )',
        "return vim.fn.stdpath 'log'",
    ]
    stdpath_invalid = [
        'return vim.fn.stdpath("runtime")',
        "return vim.fn.stdpath 'runtime'",
        'return vim.fn.stdpath [[runtime]]',
    ]
    stdpath_manual = [
        'return vim.fn.stdpath(key)',
        'return vim.fn.stdpath("config" .. "/x")',
        'return vim.fn.stdpath()',
        'return vim.fn.stdpath("config", true)',
        'return vim.fn.stdpath(vim.env.X)',
    ]
    stdpath_safe = [
        'return "vim.fn.stdpath(\'runtime\')"',
        '-- vim.fn.stdpath("runtime")\nreturn 1',
        'return [[vim.fn.stdpath("runtime")]]',
    ]
    unclosed_cases = [
        ("return 'abc", "unclosed string literal"),
        ('return "abc', "unclosed string literal"),
        ("return [[abc", "unclosed long string"),
        ("--[[ abc", "unclosed long comment"),
        ("return (1", "unclosed '('"),
        ("return 1)", "unmatched ')'"),
    ]

    for module in modules:
        for label, cases in forbidden_cases.items():
            for code in cases:
                result = module.lint_generated_lua(code)
                require(not result["ok"], f"{label} accepted: {code!r}: {result}")
                require(
                    any("forbidden pattern" in item for item in result["blocked_patterns"]),
                    f"{label} lacked a forbidden reason for {code!r}: {result}",
                )
        for code in safe_cases:
            result = module.lint_generated_lua(code)
            require(result["ok"], f"safe code was blocked: {code!r}: {result}")
            require(result["blocked_patterns"] == [], f"safe code got blocked reasons: {code!r}: {result}")
        for code in stdpath_ok:
            result = module.lint_generated_lua(code)
            require(result["ok"], f"allowed stdpath blocked: {code!r}: {result}")
        for code in stdpath_invalid:
            result = module.lint_generated_lua(code)
            require(not result["ok"], f"invalid stdpath accepted: {code!r}")
            require(
                any("invalid stdpath key: runtime" in item for item in result["blocked_patterns"]),
                f"missing invalid stdpath reason: {code!r}: {result}",
            )
        for code in stdpath_manual:
            result = module.lint_generated_lua(code)
            require(not result["ok"], f"dynamic stdpath accepted: {code!r}")
            require(
                any("manual review" in item for item in result["blocked_patterns"]),
                f"dynamic stdpath lacked review reason: {code!r}: {result}",
            )
        for code in stdpath_safe:
            result = module.lint_generated_lua(code)
            require(result["ok"], f"stdpath text outside code was blocked: {code!r}: {result}")
        for code, fragment in unclosed_cases:
            result = module.lint_generated_lua(code)
            require(not result["ok"], f"unclosed structure accepted: {code!r}")
            require(
                any(fragment in item for item in result["blocked_patterns"]),
                f"unclosed structure reason missing {fragment!r}: {code!r}: {result}",
            )
        for empty in ("", "   \n\t", "-- only a comment\n"):
            result = module.lint_generated_lua(empty)
            require(not result["ok"], f"empty input accepted: {empty!r}")
            require(
                any("empty code" in item for item in result["blocked_patterns"]),
                f"empty input reason missing: {empty!r}: {result}",
            )

        # Unary negative one warns; subtraction and string text do not.
        negative = module.lint_generated_lua("return -1")
        require(
            any("-1" in item for item in negative["warnings"]),
            f"negative literal warning missing: {negative}",
        )
        for code in (
            "local x = 2; return x - 1",
            "local x = 2\nreturn x-1",
            "return 1 - 1",
            'return "-1"',
        ):
            result = module.lint_generated_lua(code)
            require(
                not any("-1" in item for item in result["warnings"]),
                f"subtraction/string triggered -1 warning: {code!r}: {result}",
            )
        for code in ("return f(-1)", "return -1 + 2"):
            result = module.lint_generated_lua(code)
            require(
                any("-1" in item for item in result["warnings"]),
                f"unary -1 warning missing: {code!r}: {result}",
            )

    rewrite = modules[1]
    require(
        rewrite.detect_unsafe_patterns('return "vim.cmd(1)"') == [],
        "rewrite issues treated a string as code",
    )
    require(
        any(
            "forbidden pattern: vim.cmd" in issue
            for issue in rewrite.detect_unsafe_patterns('vim . cmd "x"')
        ),
        "rewrite issues missed whitespace/no-paren command",
    )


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
        lexical_rules_cover_report_cases,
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
