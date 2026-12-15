"""
Lint rules for validating generated Neovim Lua code.
This module provides preflight checks to ensure Lua code meets safety constraints
before being sent to exec_lua.
"""

import re
from typing import Dict, List, Any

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
