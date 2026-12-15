"""
Lint rules for validating generated Neovim Lua code.
This module provides preflight checks to ensure Lua code meets safety constraints
before being sent to exec_lua.

It is also a small CLI: pass code on stdin or name a file, and it prints a JSON
result. The exit status is 0 only when the code passes.
"""

import argparse
import json
import re
import sys
from pathlib import Path
from typing import Any, Dict, List, Optional

# Forbidden API patterns - never allow these in generated Lua
FORBIDDEN_PATTERNS = [
    r"vim\.api\.nvim_buf_set_virtual_text\s*\(",
    r"vim\.cmd\s*\(",
    r"vim\.api\.nvim_command\s*\(",
    r"loadstring\s*\(",
    r"dofile\s*\(",
    r"package\.loadlib\s*\(",
    r"os\.execute\s*\(",
    r"io\.popen\s*\(",
    r"require\s*\(",
]

# Allowed stdpath keys
ALLOWED_STDPATH_KEYS = {"config", "data", "cache", "state", "log"}

TEMPLATE_PLACEHOLDER = re.compile(r"\{(?:key|line|text_literal|hl_group_literal)\}")

MAX_TEXT_LENGTH = 200


def lint_generated_lua(code: str) -> Dict[str, Any]:
    """
    Lint generated Lua code for safety violations.

    Args:
        code: The Lua code string to lint

    Returns:
        Dict with 'ok', 'blocked_patterns', and 'warnings' keys
    """
    blocked: List[str] = []
    warnings: List[str] = []

    # Check for forbidden patterns
    for pattern in FORBIDDEN_PATTERNS:
        if re.search(pattern, code):
            blocked.append(f"forbidden pattern: {pattern}")

    # Check stdpath keys
    stdpath_calls = re.findall(r'vim\.fn\.stdpath\(\s*"([^"]+)"\s*\)', code)
    for key in stdpath_calls:
        if key not in ALLOWED_STDPATH_KEYS:
            blocked.append(f"invalid stdpath key: {key}")

    # An unfilled template is not an instance of the template
    for placeholder in TEMPLATE_PLACEHOLDER.findall(code):
        blocked.append(f"unfilled template placeholder: {placeholder}")

    # Check extmark without namespace creation
    if "vim.api.nvim_buf_set_extmark" in code and "virt_text" in code:
        if "vim.api.nvim_create_namespace" not in code:
            warnings.append("extmark virt_text used without explicit namespace creation")

    # Warn about potentially unsafe values
    if re.search(r"\b-1\b", code):
        warnings.append("code contains -1; verify this is intended and API-safe")

    return {
        "ok": len(blocked) == 0,
        "blocked_patterns": blocked,
        "warnings": warnings,
    }


def check_stdpath_key(key: str) -> bool:
    """
    Check if a stdpath key is allowed.

    Args:
        key: The stdpath key to check

    Returns:
        True if allowed, False otherwise
    """
    return key in ALLOWED_STDPATH_KEYS


def lua_string_literal(value: str) -> str:
    """Encode a Python string as a single-line Lua string literal.

    Quotes, backslashes, line breaks and other control characters are escaped,
    so a value cannot change the generated code's structure.
    """
    if not isinstance(value, str):
        raise ValueError("text must be a string")
    if len(value) > MAX_TEXT_LENGTH:
        raise ValueError(f"text is longer than {MAX_TEXT_LENGTH} characters")
    pieces = ['"']
    for char in value:
        code = ord(char)
        if char == "\\":
            pieces.append("\\\\")
        elif char == '"':
            pieces.append('\\"')
        elif char == "\n":
            pieces.append("\\n")
        elif char == "\r":
            pieces.append("\\r")
        elif char == "\t":
            pieces.append("\\t")
        elif code < 0x20 or code == 0x7F:
            pieces.append(f"\\{code:03d}")
        else:
            pieces.append(char)
    pieces.append('"')
    return "".join(pieces)


def fill_template(
    template: str,
    *,
    key: Optional[str] = None,
    line: Optional[int] = None,
    text: Optional[str] = None,
    hl_group: Optional[str] = None,
) -> str:
    """Fill an approved template with constrained, encoded parameters.

    ``key`` must be an allowed stdpath key, ``line`` must be a non-negative
    integer, and ``text``/``hl_group`` are emitted as Lua string literals. Any
    remaining placeholder raises instead of producing invalid or injectable
    code.
    """
    if not isinstance(template, str) or not template.strip():
        raise ValueError("template must be a non-empty string")
    if "{key}" in template:
        if key not in ALLOWED_STDPATH_KEYS:
            raise ValueError(f"invalid stdpath key: {key!r}")
        template = template.replace("{key}", key)
    if "{line}" in template:
        if isinstance(line, bool) or not isinstance(line, int) or line < 0:
            raise ValueError("line must be a non-negative integer")
        template = template.replace("{line}", str(line))
    if "{text_literal}" in template:
        template = template.replace("{text_literal}", lua_string_literal(text))
    if "{hl_group_literal}" in template:
        template = template.replace("{hl_group_literal}", lua_string_literal(hl_group))
    remaining = TEMPLATE_PLACEHOLDER.search(template)
    if remaining:
        raise ValueError(f"unfilled template placeholder: {remaining.group(0)}")
    return template


def main(argv: Optional[List[str]] = None) -> int:
    parser = argparse.ArgumentParser(
        description="Lint Neovim Lua before exec_lua. Reads stdin unless a path is given."
    )
    parser.add_argument("path", nargs="?", help="file to lint; omit to read stdin")
    args = parser.parse_args(argv)

    if args.path:
        try:
            code = Path(args.path).read_text(encoding="utf-8")
        except OSError as error:
            print(json.dumps({"ok": False, "error": str(error)}))
            return 2
    else:
        code = sys.stdin.read()

    result = lint_generated_lua(code)
    print(json.dumps(result))
    return 0 if result["ok"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
