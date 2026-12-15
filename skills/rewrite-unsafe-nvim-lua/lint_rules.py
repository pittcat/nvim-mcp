"""
Lint rules for validating and rewriting unsafe Neovim Lua code.
This module provides preflight checks and rewrite rules to ensure Lua code meets safety constraints.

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


def lint_generated_lua(code: str) -> Dict[str, Any]:
    """
    Lint Lua code for safety violations.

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

    # An unfilled template is not a valid rewrite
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


def detect_unsafe_patterns(code: str) -> List[str]:
    """
    Detect all unsafe patterns in the given code.

    Args:
        code: Lua code to analyze

    Returns:
        List of detected issues
    """
    issues = []

    for pattern in FORBIDDEN_PATTERNS:
        if re.search(pattern, code):
            issues.append(f"forbidden pattern: {pattern}")

    stdpath_calls = re.findall(r'vim\.fn\.stdpath\(\s*"([^"]+)"\s*\)', code)
    for key in stdpath_calls:
        if key not in ALLOWED_STDPATH_KEYS:
            issues.append(f"invalid stdpath key: {key}")

    for placeholder in TEMPLATE_PLACEHOLDER.findall(code):
        issues.append(f"unfilled template placeholder: {placeholder}")

    return issues


def main(argv: Optional[List[str]] = None) -> int:
    parser = argparse.ArgumentParser(
        description="Lint Neovim Lua before rewriting. Reads stdin unless a path is given."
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
    result["issues"] = detect_unsafe_patterns(code)
    print(json.dumps(result))
    return 0 if result["ok"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
