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

# Forbidden API calls. Matching uses a Lua token scan so whitespace around
# dots and no-parentheses string calls are recognized, while text inside
# comments and strings is not treated as code.
FORBIDDEN_CALLS = [
    "vim.api.nvim_buf_set_virtual_text",
    "vim.cmd",
    "vim.api.nvim_command",
    "loadstring",
    "dofile",
    "package.loadlib",
    "os.execute",
    "io.popen",
    "require",
    "vim.api.nvim_buf_set_lines",
    "vim.api.nvim_buf_set_text",
    "vim.api.nvim_input",
    "vim.api.nvim_feedkeys",
    "vim.fn.feedkeys",
    "vim.fn.system",
    "vim.fn.systemlist",
    "vim.fn.jobstart",
    "vim.fn.termopen",
    "vim.system",
]

# Allowed stdpath keys
ALLOWED_STDPATH_KEYS = {"config", "data", "cache", "state", "log"}

PLACEHOLDER_NAMES = {"key", "line", "text_literal", "hl_group_literal"}
TEMPLATE_PLACEHOLDER = re.compile(r"\{([A-Za-z_][A-Za-z0-9_]*)\}")

LUA_KEYWORDS = {
    "and", "break", "do", "else", "elseif", "end", "false", "for",
    "function", "goto", "if", "in", "local", "nil", "not", "or",
    "repeat", "return", "then", "true", "until", "while",
}


def _long_bracket_level(code: str, index: int) -> Optional[int]:
    """Return the '=' count when code[index:] starts a long bracket."""
    if index >= len(code) or code[index] != "[":
        return None
    cursor = index + 1
    while cursor < len(code) and code[cursor] == "=":
        cursor += 1
    if cursor < len(code) and code[cursor] == "[":
        return cursor - index - 1
    return None


def scan_lua(code: str) -> tuple:
    """Lightweight Lua token scan.

    Returns (tokens, errors) where tokens are (kind, value) pairs with kind
    one of ident, string, number or symbol. Comments are skipped; short
    strings, long-bracket strings and long comments are parsed, and unclosed
    lexical structures are reported in errors.
    """
    tokens = []
    errors = []
    i = 0
    n = len(code)
    while i < n:
        ch = code[i]
        if ch in " \t\r\n\f\v":
            i += 1
            continue
        if code.startswith("--", i):
            if i + 2 < n:
                level = _long_bracket_level(code, i + 2)
                if level is not None:
                    close = "]" + "=" * level + "]"
                    end = code.find(close, i + 2 + level + 2)
                    if end == -1:
                        errors.append("unclosed long comment")
                        break
                    i = end + len(close)
                    continue
            newline = code.find("\n", i + 2)
            i = n if newline == -1 else newline + 1
            continue
        if ch == "[":
            level = _long_bracket_level(code, i)
            if level is not None:
                close = "]" + "=" * level + "]"
                start = i + level + 2
                end = code.find(close, start)
                if end == -1:
                    errors.append("unclosed long string")
                    break
                value = code[start:end]
                if value.startswith("\r\n"):
                    value = value[2:]
                elif value.startswith("\n") or value.startswith("\r"):
                    value = value[1:]
                tokens.append(("string", value))
                i = end + len(close)
                continue
        if ch in ('"', "'"):
            quote = ch
            i += 1
            parts = []
            closed = False
            while i < n:
                c = code[i]
                if c == quote:
                    i += 1
                    closed = True
                    break
                if c in "\r\n":
                    break
                if c == "\\":
                    i += 1
                    if i >= n:
                        break
                    esc = code[i]
                    if esc == "\r":
                        i += 1
                        if i < n and code[i] == "\n":
                            i += 1
                        parts.append("\n")
                        continue
                    if esc == "\n":
                        i += 1
                        parts.append("\n")
                        continue
                    if esc == "z":
                        i += 1
                        while i < n and code[i] in " \t\r\n\f\v":
                            i += 1
                        continue
                    if esc == "x":
                        digits = code[i + 1 : i + 3]
                        if len(digits) == 2 and all(d in "0123456789abcdefABCDEF" for d in digits):
                            parts.append(chr(int(digits, 16)))
                            i += 3
                            continue
                        parts.append("x")
                        i += 1
                        continue
                    if esc == "u" and i + 1 < n and code[i + 1] == "{":
                        end_brace = code.find("}", i + 2)
                        if end_brace != -1:
                            digits = code[i + 2 : end_brace]
                            try:
                                parts.append(chr(int(digits, 16)))
                                i = end_brace + 1
                                continue
                            except ValueError:
                                pass
                        parts.append("u")
                        i += 1
                        continue
                    if esc.isdigit():
                        digits = esc
                        j = i + 1
                        while j < n and len(digits) < 3 and code[j].isdigit():
                            digits += code[j]
                            j += 1
                        parts.append(chr(int(digits) & 0xFF))
                        i = j
                        continue
                    escapes = {
                        "a": "\a", "b": "\b", "f": "\f", "n": "\n",
                        "r": "\r", "t": "\t", "v": "\v", "\\": "\\",
                        '"': '"', "'": "'",
                    }
                    parts.append(escapes.get(esc, esc))
                    i += 1
                    continue
                parts.append(c)
                i += 1
            if not closed:
                errors.append("unclosed string literal")
                continue
            tokens.append(("string", "".join(parts)))
            continue
        if ch.isalpha() or ch == "_":
            j = i + 1
            while j < n and (code[j].isalnum() or code[j] == "_"):
                j += 1
            tokens.append(("ident", code[i:j]))
            i = j
            continue
        if ch.isdigit() or (ch == "." and i + 1 < n and code[i + 1].isdigit()):
            j = i
            if code.startswith(("0x", "0X"), i):
                j = i + 2
                while j < n and (code[j] in "0123456789abcdefABCDEF" or code[j] == "."):
                    j += 1
                if j < n and code[j] in "pP":
                    j += 1
                    if j < n and code[j] in "+-":
                        j += 1
                    while j < n and code[j].isdigit():
                        j += 1
            else:
                while j < n and code[j].isdigit():
                    j += 1
                if j < n and code[j] == ".":
                    j += 1
                    while j < n and code[j].isdigit():
                        j += 1
                if j < n and code[j] in "eE":
                    j += 1
                    if j < n and code[j] in "+-":
                        j += 1
                    while j < n and code[j].isdigit():
                        j += 1
            tokens.append(("number", code[i:j]))
            i = j
            continue
        matched = None
        for symbol in ("...", "==", "~=", "<=", ">=", "..", "::", "//", "<<", ">>"):
            if code.startswith(symbol, i):
                matched = symbol
                break
        if matched is not None:
            tokens.append(("symbol", matched))
            i += len(matched)
            continue
        if ch in "()+*-/^#%&~|<>=.,;:{}[]":
            tokens.append(("symbol", ch))
            i += 1
            continue
        errors.append(f"unexpected character: {ch!r}")
        i += 1

    stack = []
    pairs = {")": "(", "}": "{", "]": "["}
    for kind, value in tokens:
        if kind != "symbol":
            continue
        if value in "({[":
            stack.append(value)
        elif value in ")}]":
            if not stack or stack[-1] != pairs[value]:
                errors.append(f"unmatched '{value}'")
            else:
                stack.pop()
    if stack:
        errors.append(f"unclosed '{stack[-1]}'")
    return tokens, errors


def _chain_at(tokens: List[tuple], index: int) -> tuple:
    """Read a dotted identifier chain starting at index.

    Returns (name, next_index). Whitespace is already absent from tokens.
    """
    if index >= len(tokens) or tokens[index][0] != "ident":
        return None, index
    parts = [tokens[index][1]]
    cursor = index + 1
    while (
        cursor + 1 < len(tokens)
        and tokens[cursor] == ("symbol", ".")
        and tokens[cursor + 1][0] == "ident"
    ):
        parts.append(tokens[cursor + 1][1])
        cursor += 2
    return ".".join(parts), cursor


def _is_call_start(tokens: List[tuple], index: int) -> bool:
    if index >= len(tokens):
        return False
    kind, value = tokens[index]
    return kind == "string" or (kind == "symbol" and value in ("(", "{"))


def _call_arguments(tokens: List[tuple], paren_index: int) -> List[tuple]:
    """Return top-level tokens inside the call parentheses, or [] if absent."""
    if paren_index >= len(tokens) or tokens[paren_index] != ("symbol", "("):
        return []
    depth = 0
    args: List[tuple] = []
    cursor = paren_index
    while cursor < len(tokens):
        token = tokens[cursor]
        if token == ("symbol", "("):
            depth += 1
            if depth > 1:
                args.append(token)
        elif token == ("symbol", ")"):
            depth -= 1
            if depth == 0:
                return args
            args.append(token)
        elif depth >= 1:
            args.append(token)
        cursor += 1
    return args


def _stdpath_issue(tokens: List[tuple], next_index: int) -> Optional[str]:
    """Validate a vim.fn.stdpath call at next_index."""
    if next_index >= len(tokens):
        return None
    kind, value = tokens[next_index]
    if kind == "string":
        key = value
    elif kind == "symbol" and value == "(":
        args = _call_arguments(tokens, next_index)
        if len(args) != 1 or args[0][0] != "string":
            return "stdpath key requires manual review: expected one static string argument"
        key = args[0][1]
    elif kind == "symbol" and value == "{":
        return "stdpath key requires manual review: expected one static string argument"
    else:
        return None
    if key not in ALLOWED_STDPATH_KEYS:
        return f"invalid stdpath key: {key}"
    return None


def _can_end_expression(token: Optional[tuple]) -> bool:
    if token is None:
        return False
    kind, value = token
    if kind in ("number", "string"):
        return True
    if kind == "ident":
        return value not in LUA_KEYWORDS or value in ("true", "false", "nil")
    if kind == "symbol" and value in (")", "]", "}"):
        return True
    return False


def analyze_lua(code: str) -> tuple:
    """Run all static rules and return (blocked, warnings)."""
    if not isinstance(code, str):
        return ["code must be a string"], []
    if not code.strip():
        return ["empty code"], []

    tokens, lex_errors = scan_lua(code)
    blocked: List[str] = list(lex_errors)
    warnings: List[str] = []
    if not tokens and not blocked:
        return ["empty code"], []

    called_names = set()
    index = 0
    while index < len(tokens):
        if (
            index + 2 < len(tokens)
            and tokens[index] == ("symbol", "{")
            and tokens[index + 1][0] == "ident"
            and tokens[index + 1][1] in PLACEHOLDER_NAMES
            and tokens[index + 2] == ("symbol", "}")
        ):
            placeholder = tokens[index + 1][1]
            blocked.append(f"unfilled template placeholder: {{{placeholder}}}")
            index += 3
            continue
        name, next_index = _chain_at(tokens, index)
        if name is None:
            index += 1
            continue
        if name in FORBIDDEN_CALLS and _is_call_start(tokens, next_index):
            blocked.append(f"forbidden pattern: {name}")
        if _is_call_start(tokens, next_index):
            called_names.add(name)
        if name == "vim.fn.stdpath":
            issue = _stdpath_issue(tokens, next_index)
            if issue:
                blocked.append(issue)
        index = next_index if next_index > index else index + 1

    # Warn about an explicit negative one literal, not subtraction.
    for pos, token in enumerate(tokens):
        if token != ("symbol", "-"):
            continue
        if pos + 1 < len(tokens) and tokens[pos + 1] == ("number", "1"):
            previous = tokens[pos - 1] if pos > 0 else None
            if not _can_end_expression(previous):
                warnings.append("code contains -1; verify this is intended and API-safe")
                break

    identifiers = {value for kind, value in tokens if kind == "ident"}
    if (
        "vim.api.nvim_buf_set_extmark" in called_names
        and "virt_text" in identifiers
        and "vim.api.nvim_create_namespace" not in called_names
    ):
        warnings.append("extmark virt_text used without explicit namespace creation")

    return blocked, warnings


MAX_TEXT_LENGTH = 200


def lint_generated_lua(code: str) -> Dict[str, Any]:
    """
    Lint generated Lua code for safety violations.

    Args:
        code: The Lua code string to lint

    Returns:
        Dict with 'ok', 'blocked_patterns', and 'warnings' keys
    """
    blocked, warnings = analyze_lua(code)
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
    integer, and ``text``/``hl_group`` are emitted as Lua string literals.
    Unknown placeholders, missing values and parameters that the template does
    not use raise ``ValueError`` instead of producing invalid or injectable
    code. Replacement is single-pass so a value cannot inject another
    placeholder.
    """
    if not isinstance(template, str) or not template.strip():
        raise ValueError("template must be a non-empty string")

    placeholders = TEMPLATE_PLACEHOLDER.findall(template)
    for name in placeholders:
        if name not in PLACEHOLDER_NAMES:
            raise ValueError(f"unknown template placeholder: {{{name}}}")
    used = set(placeholders)
    for name, value in (
        ("key", key),
        ("line", line),
        ("text_literal", text),
        ("hl_group_literal", hl_group),
    ):
        if value is not None and name not in used:
            raise ValueError(f"unknown template parameter: {name}")

    def encode(name: str) -> str:
        if name == "key":
            if key not in ALLOWED_STDPATH_KEYS:
                raise ValueError(f"invalid stdpath key: {key!r}")
            return key
        if name == "line":
            if isinstance(line, bool) or not isinstance(line, int) or line < 0:
                raise ValueError("line must be a non-negative integer")
            return str(line)
        if name == "text_literal":
            if text is None:
                raise ValueError("missing template parameter: text_literal")
            return lua_string_literal(text)
        if name == "hl_group_literal":
            if hl_group is None:
                raise ValueError("missing template parameter: hl_group_literal")
            return lua_string_literal(hl_group)
        raise ValueError(f"unknown template placeholder: {{{name}}}")

    # Validate every placeholder before writing any output, then replace in a
    # single pass so inserted text is never rescanned.
    for name in placeholders:
        encode(name)
    return TEMPLATE_PLACEHOLDER.sub(lambda match: encode(match.group(1)), template)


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
