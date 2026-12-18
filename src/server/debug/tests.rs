//! Test-suite runner for sandbox experiments (R10-R13).
//!
//! Tests always run in a separate `nvim --headless` child process that shares
//! the sandbox's XDG environment, runtimepath and initialization arguments.
//! The outcome is derived from the process exit code and its output, never
//! from in-process state.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use super::replay::probe_data;
use super::sandbox::{NVIM_BIN, Sandbox};
use super::{now_rfc3339, truncate_string};

/// Default budget for a test run (R11).
pub const DEFAULT_TEST_TIMEOUT_MS: u64 = 120_000;
/// Upper bound for a test run budget (10 minutes).
pub const MAX_TEST_TIMEOUT_MS: u64 = 600_000;
/// Minimum budget, kept low for tests.
pub const MIN_TEST_TIMEOUT_MS: u64 = 100;
/// Maximum bytes kept from each stream for parsing.
const MAX_CAPTURE_BYTES: usize = 4 * 1024 * 1024;
/// Snippet size for one failure shown in a response (R10, R13).
pub const FAILURE_SNIPPET_BYTES: usize = 1024;
/// Tail of raw output kept when a run cannot be parsed.
pub const RAW_TAIL_BYTES: usize = 2048;
/// One reviewed upstream `lua/mini/test.lua` source. The built-in set is a
/// finite allow-list: a project cannot make its own file trusted by changing
/// configuration or a live checksum.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MiniUpstreamSource {
    /// Human-readable version label for diagnostics.
    pub version: &'static str,
    /// Upstream commit (the peeled commit for annotated tags).
    pub commit: &'static str,
    /// Relative path inside the plugin checkout.
    pub relative_path: &'static str,
    /// BLAKE3 digest of the exact bytes of that file.
    pub blake3: &'static str,
}

/// Reviewed mini.nvim `lua/mini/test.lua` copies. Keep this list small and
/// reviewed; older trusted files stay accepted for compatibility.
pub const MINI_TRUSTED_SOURCES: &[MiniUpstreamSource] = &[
    MiniUpstreamSource {
        version: "v0.18.0",
        commit: "1345d191bb3da9c7b0e977f4387c5761f9bff68d",
        relative_path: "lua/mini/test.lua",
        blake3: "dd27ee6e7c5e375cb1d2133ab6c9c1d9fe139fbf167281941f80a1ebc19b4dd8",
    },
    MiniUpstreamSource {
        version: "4038466",
        commit: "40384662369322a4f7dfa9323f91e8b0b17b33f0",
        relative_path: "lua/mini/test.lua",
        blake3: "d34743e60908a0ea1de461316ae739ea60bb1d01fb7a74c537ba5771e6379a9f",
    },
];

/// Identity of a verified upstream mini.test copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedMiniSource {
    pub source: MiniUpstreamSource,
    pub path: PathBuf,
    pub bytes: Vec<u8>,
}

/// Read a candidate file once and match its bytes against the finite trusted
/// map. Returns the matched source together with the exact bytes that were
/// hashed so callers can hand the same verified copy to the test child.
pub fn read_and_verify_mini_file(
    path: &std::path::Path,
) -> Result<(MiniUpstreamSource, Vec<u8>), String> {
    let bytes = std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let actual = blake3::hash(&bytes).to_hex().to_string();
    match MINI_TRUSTED_SOURCES
        .iter()
        .find(|source| source.blake3 == actual)
    {
        Some(source) => Ok((*source, bytes)),
        None => {
            let trusted: Vec<&str> = MINI_TRUSTED_SOURCES
                .iter()
                .map(|source| source.version)
                .collect();
            Err(format!(
                "mini.test at {} does not match a trusted upstream source (blake3 {actual}; trusted versions: {})",
                path.display(),
                trusted.join(", ")
            ))
        }
    }
}

/// Reject a simplified or modified mini.test stand-in on the real mini path.
#[cfg(test)]
pub fn verify_mini_upstream(path: &std::path::Path) -> Result<MiniUpstreamSource, String> {
    read_and_verify_mini_file(path).map(|(source, _)| source)
}

/// Test runners supported by the sandbox (R10).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum TestRunner {
    /// Choose from the file content.
    #[default]
    Auto,
    /// plenary.nvim / busted-style tests.
    Plenary,
    /// mini.test (`MiniTest.run_file`).
    Mini,
    /// Bare Lua script that prints a JSON summary line.
    Lua,
}

impl TestRunner {
    pub fn as_str(self) -> &'static str {
        match self {
            TestRunner::Auto => "auto",
            TestRunner::Plenary => "plenary",
            TestRunner::Mini => "mini",
            TestRunner::Lua => "lua",
        }
    }
}

/// Selection scope shared by `debug_run_tests` and replay `tests` steps.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum TestScope {
    /// Default old behavior: a single explicit file.
    #[default]
    Auto,
    /// Collect one explicit file.
    File,
    /// Collect `tests/**/test_*.lua` under `project_dir`.
    Suite,
    /// Match one unique `case_id` inside `file`.
    Case,
    /// Select cases whose definition covers `line` (1-based) in `file`.
    AtLocation,
}

impl TestScope {
    pub fn as_str(self) -> &'static str {
        match self {
            TestScope::Auto | TestScope::File => "file",
            TestScope::Suite => "suite",
            TestScope::Case => "case",
            TestScope::AtLocation => "at_location",
        }
    }

    pub fn is_extended(self) -> bool {
        matches!(
            self,
            TestScope::Suite | TestScope::Case | TestScope::AtLocation
        )
    }
}

/// One test-run request after JSON parsing.
#[derive(Debug, Clone)]
pub struct TestRunRequest {
    pub runner: TestRunner,
    pub file: Option<String>,
    pub scope: TestScope,
    pub project_dir: Option<String>,
    pub case_id: Option<String>,
    pub line: Option<usize>,
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct TestCounts {
    pub pass: usize,
    pub fail: usize,
    pub error: usize,
    pub skip: usize,
}

impl TestCounts {
    pub fn total(&self) -> usize {
        self.pass + self.fail + self.error + self.skip
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct TestFailure {
    pub name: String,
    pub output: String,
}

impl TestFailure {
    /// Response record with a bounded, recognizable output snippet.
    pub fn to_record(&self) -> Value {
        let snippet = truncate_string(&self.output, FAILURE_SNIPPET_BYTES);
        json!({
            "name": self.name,
            "output": snippet,
            "output_truncated": snippet.len() < self.output.len() || self.output.len() > FAILURE_SNIPPET_BYTES,
        })
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct TestSkip {
    pub name: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct TestNote {
    pub name: String,
    pub notes: Vec<String>,
}

pub struct TestRunReport {
    pub requested_runner: TestRunner,
    pub runner: TestRunner,
    pub file: String,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub timeout_ms: u64,
    pub parsed: bool,
    pub counts: TestCounts,
    pub failures: Vec<TestFailure>,
    pub report_path: Option<String>,
    pub stdout_tail: String,
    pub stderr_tail: String,
    pub run_id: Option<String>,
    pub scope: String,
    pub complete: bool,
    pub reason: String,
    pub incomplete_reasons: Vec<String>,
    pub skips: Vec<TestSkip>,
    pub notes: Vec<TestNote>,
    pub exit_code_conflict: bool,
    pub selection: Option<Value>,
    pub cases: Vec<Value>,
    pub warnings: Vec<String>,
}

impl TestRunReport {
    pub fn status(&self) -> &'static str {
        if self.timed_out {
            return "timeout";
        }
        if matches!(
            self.reason.as_str(),
            "protocol_error"
                | "foreign_run_id"
                | "unsupported_version"
                | "startup_error"
                | "load_error"
                | "selection_error"
                | "event_write_failed"
                | "abnormal_exit"
                | "setup_error"
                | "runner_invalid"
        ) {
            return "error";
        }
        if self.runner == TestRunner::Mini {
            if !self.complete {
                return "incomplete";
            }
            if self.counts.total() == 0 {
                return "empty";
            }
            if self.counts.fail > 0 || self.counts.error > 0 {
                return "failed";
            }
            if self.counts.pass == 0 && self.counts.skip > 0 {
                return "skipped";
            }
            return "passed";
        }
        if self.failures.iter().any(|f| f.name == "process_exit")
            || self.counts.fail > 0
            || self.counts.error > 0
        {
            "failed"
        } else if !self.parsed {
            "unparsed"
        } else {
            "passed"
        }
    }

    /// Summary fields shared by `debug_run_tests` and `Step::Tests`.
    pub fn summary_json(&self) -> Value {
        json!({
            "runner": self.runner.as_str(),
            "requested_runner": self.requested_runner.as_str(),
            "file": self.file,
            "status": self.status(),
            "exit_code": self.exit_code,
            "timed_out": self.timed_out,
            "timeout_ms": self.timeout_ms,
            "parsed": self.parsed,
            "counts": {
                "pass": self.counts.pass,
                "fail": self.counts.fail,
                "error": self.counts.error,
                "skip": self.counts.skip,
                "total": self.counts.total(),
            },
            "completed_cases": self.counts.total(),
            "failure_names": self.failures.iter().map(|f| f.name.clone()).collect::<Vec<_>>(),
            "report_path": self.report_path,
            "stdout_tail": self.stdout_tail,
            "stderr_tail": self.stderr_tail,
            "run_id": self.run_id,
            "scope": self.scope,
            "complete": self.complete,
            "reason": self.reason,
            "incomplete_reasons": self.incomplete_reasons,
            "skips": self.skips.iter().map(|skip| json!({
                "name": skip.name,
                "reason": skip.reason,
            })).collect::<Vec<_>>(),
            "notes": self.notes.iter().map(|note| json!({
                "name": note.name,
                "notes": note.notes,
            })).collect::<Vec<_>>(),
            "exit_code_conflict": self.exit_code_conflict,
            "selection": self.selection,
            "cases": self.cases,
            "warnings": self.warnings,
        })
    }

    pub fn failure_records(&self) -> Vec<Value> {
        self.failures.iter().map(TestFailure::to_record).collect()
    }
}

#[derive(Debug, Clone)]
pub enum TestRunError {
    /// The selected runner's plugin is not installed in the sandbox.
    RunnerMissing {
        runner: String,
        detail: String,
    },
    /// A runner file exists but is not the pinned upstream source.
    RunnerInvalid {
        runner: String,
        detail: String,
    },
    Invalid {
        message: String,
    },
    Execution {
        message: String,
    },
}

impl TestRunError {
    pub fn kind(&self) -> &'static str {
        match self {
            TestRunError::RunnerMissing { .. } => "runner_missing",
            TestRunError::RunnerInvalid { .. } => "runner_invalid",
            TestRunError::Invalid { .. } => "invalid_test_request",
            TestRunError::Execution { .. } => "test_run_failed",
        }
    }

    pub fn message(&self) -> String {
        match self {
            TestRunError::RunnerMissing { runner, detail } => {
                format!("runner_missing: {runner} is not available in the sandbox ({detail})")
            }
            TestRunError::RunnerInvalid { runner, detail } => {
                format!("runner_invalid: {runner} source verification failed ({detail})")
            }
            TestRunError::Invalid { message } => message.clone(),
            TestRunError::Execution { message } => message.clone(),
        }
    }
}

impl std::fmt::Display for TestRunError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for TestRunError {}

const RUNNER_AVAILABLE_LUA: &str = r#"
local params = vim.json.decode(...)
local runner = params.runner
local module = runner == "plenary" and "plenary.busted" or "mini.test"
local path = "lua/" .. module:gsub("%.", "/") .. ".lua"
local files = vim.api.nvim_get_runtime_file(path, false)
return { data = { available = #files > 0, path = path, files = files } }
"#;

const PLENARY_LAUNCH: &str = "lua local ok, err = pcall(function() local loaded, loaderr = pcall(require, 'plenary.busted'); if not loaded then error('require plenary.busted failed: ' .. tostring(loaderr)) end; vim.cmd('PlenaryBustedFile ' .. vim.fn.fnameescape(vim.env.NVIM_MCP_TEST_FILE)) end); if not ok then io.stderr:write(tostring(err) .. '\\n'); vim.cmd('cquit 2') end vim.cmd('qa!')";

const MINI_LAUNCH: &str = "lua local ok, err = pcall(function() local mt = require('mini.test'); if type(mt.run_file) ~= 'function' then error('mini.test has no run_file') end; if _G.MiniTest == nil then mt.setup({}) end; return mt.run_file(vim.env.NVIM_MCP_TEST_FILE) end); if not ok then io.stderr:write(tostring(err) .. '\\n'); vim.cmd('cquit 2') end vim.cmd('qa!')";

const LUA_LAUNCH: &str = "lua local ok, err = pcall(dofile, vim.env.NVIM_MCP_TEST_FILE); if not ok then io.stderr:write(tostring(err) .. '\\n'); vim.cmd('cquit 2') end vim.cmd('qa!')";

fn parse_number_after(line: &str, marker: &str) -> Option<usize> {
    let rest = line.trim().strip_prefix(marker)?;
    rest.trim()
        .split(|c: char| !c.is_ascii_digit())
        .next()
        .filter(|s| !s.is_empty())
        .and_then(|s| s.parse().ok())
}

fn starts_with_marker(line: &str, marker: &str) -> bool {
    line.trim_start().starts_with(marker)
}

fn after_separator(line: &str) -> Option<String> {
    let trimmed = line.trim();
    let (_, rest) = trimmed.split_once("|||")?;
    let rest = rest.trim();
    if rest.is_empty() {
        None
    } else {
        Some(rest.to_string())
    }
}

/// Parse plenary/busted style output (KTD4).
pub fn parse_plenary(text: &str) -> (TestCounts, Vec<TestFailure>, bool) {
    let mut counts = TestCounts::default();
    let mut failures: Vec<TestFailure> = Vec::new();
    let mut success_entries = 0usize;
    let mut summary_seen = false;
    let mut current: Option<TestFailure> = None;

    let flush = |current: &mut Option<TestFailure>, failures: &mut Vec<TestFailure>| {
        if let Some(failure) = current.take() {
            failures.push(failure);
        }
    };

    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(value) = parse_number_after(trimmed, "Success:") {
            counts.pass = value;
            summary_seen = true;
            flush(&mut current, &mut failures);
            continue;
        }
        if let Some(value) = parse_number_after(trimmed, "Failed :")
            .or_else(|| parse_number_after(trimmed, "Failed:"))
        {
            counts.fail = value;
            summary_seen = true;
            flush(&mut current, &mut failures);
            continue;
        }
        if let Some(value) = parse_number_after(trimmed, "Errors :")
            .or_else(|| parse_number_after(trimmed, "Errors:"))
        {
            counts.error = value;
            summary_seen = true;
            flush(&mut current, &mut failures);
            continue;
        }
        if let Some(value) = parse_number_after(trimmed, "Pending:")
            .or_else(|| parse_number_after(trimmed, "Pending :"))
            .or_else(|| parse_number_after(trimmed, "Skipped:"))
        {
            counts.skip = value;
            summary_seen = true;
            continue;
        }
        let lower = trimmed.to_lowercase();
        if lower.starts_with("success") && trimmed.contains("|||") {
            success_entries += 1;
            flush(&mut current, &mut failures);
            continue;
        }
        if lower.starts_with("fail") && trimmed.contains("|||") {
            flush(&mut current, &mut failures);
            let name = after_separator(trimmed).unwrap_or_else(|| "unnamed failure".to_string());
            current = Some(TestFailure {
                name,
                output: String::new(),
            });
            continue;
        }
        if lower.starts_with("error") && trimmed.contains("|||") {
            flush(&mut current, &mut failures);
            let name = after_separator(trimmed).unwrap_or_else(|| "unnamed error".to_string());
            current = Some(TestFailure {
                name,
                output: String::new(),
            });
            continue;
        }
        if let Some(failure) = current.as_mut() {
            if !failure.output.is_empty() {
                failure.output.push('\n');
            }
            failure.output.push_str(line);
        }
    }
    flush(&mut current, &mut failures);

    if !summary_seen {
        counts.pass = success_entries;
        counts.fail = failures
            .iter()
            .filter(|f| !f.name.starts_with("error"))
            .count();
    }
    let parsed = summary_seen || success_entries > 0 || !failures.is_empty();
    (counts, failures, parsed)
}

fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' && chars.peek() == Some(&'[') {
            chars.next();
            for next in chars.by_ref() {
                if ('@'..='~').contains(&next) {
                    break;
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

/// Parse mini.test output (KTD4). Handles the simplified fixture summary and
/// the real upstream stdout reporter (`Total number of cases`, `Fails (N)`).
pub fn parse_mini(text: &str) -> (TestCounts, Vec<TestFailure>, bool) {
    let text = strip_ansi(text);
    let mut counts = TestCounts::default();
    let mut total_cases: Option<usize> = None;
    let mut failures: Vec<TestFailure> = Vec::new();
    let mut summary_seen = false;
    let mut current: Option<TestFailure> = None;

    let take_count = |line: &str, word: &str| -> Option<usize> {
        let lowered = line.to_lowercase();
        for form in [
            format!("{word}:"),
            format!("{word} :"),
            format!("{word}ed:"),
        ] {
            if let Some(pos) = lowered.find(&form) {
                let rest = line[pos + form.len()..].trim();
                let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
                if let Ok(value) = digits.parse() {
                    return Some(value);
                }
            }
        }
        // `- 2 pass, 1 fail, 0 skip` / `2 pass` style.
        let words: Vec<&str> = line.split_whitespace().collect();
        for (index, token) in words.iter().enumerate() {
            let clean = token
                .trim_matches(|c: char| !c.is_ascii_alphanumeric())
                .to_lowercase();
            if (clean == word || clean == format!("{word}ed") || clean == format!("{word}s"))
                && index > 0
            {
                let candidate = words[index - 1].trim_matches(|c: char| !c.is_ascii_digit());
                if let Ok(value) = candidate.parse::<usize>() {
                    return Some(value);
                }
            }
        }
        None
    };

    for line in text.lines() {
        let trimmed = line.trim();
        let lower = trimmed.to_lowercase();
        if let Some(rest) = trimmed.strip_prefix("Total number of cases:")
            && let Ok(value) = rest.trim().parse::<usize>()
        {
            total_cases = Some(value);
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("Fails (")
            && let Some(number) = rest
                .split(')')
                .next()
                .and_then(|n| n.trim().parse::<usize>().ok())
        {
            counts.fail = number;
            if let Some(total) = total_cases {
                counts.pass = total.saturating_sub(number);
            }
            summary_seen = true;
            continue;
        }
        let is_summary = trimmed.contains("Tests finished")
            || trimmed.starts_with('-')
            || lower.contains(" pass")
            || lower.contains(" fail")
            || lower.contains(" skip")
            || trimmed.to_lowercase().starts_with("pass:")
            || trimmed.to_lowercase().starts_with("fail:")
            || trimmed.to_lowercase().starts_with("skip:");
        if is_summary {
            let mut found = false;
            if let Some(value) = take_count(trimmed, "pass") {
                counts.pass = value;
                found = true;
            }
            if let Some(value) = take_count(trimmed, "fail") {
                counts.fail = value;
                found = true;
            }
            if let Some(value) = take_count(trimmed, "skip") {
                counts.skip = value;
                found = true;
            }
            if let Some(value) = take_count(trimmed, "error") {
                counts.error = value;
                found = true;
            }
            if found {
                summary_seen = true;
                continue;
            }
        }
        if (starts_with_marker(trimmed, "FAIL") || starts_with_marker(trimmed, "Fail |||"))
            && let Some(name) = after_separator(trimmed)
                .or_else(|| {
                    trimmed
                        .strip_prefix("FAIL in ")
                        .and_then(|rest| rest.rsplit_once('|'))
                        .map(|(_, name)| name.trim().trim_end_matches(':').to_string())
                        .filter(|s| !s.is_empty())
                })
                .or_else(|| {
                    trimmed
                        .strip_prefix("FAIL")
                        .map(|rest| rest.trim_start_matches(':').trim().to_string())
                        .filter(|s| !s.is_empty() && !s.chars().all(|c| c.is_ascii_digit()))
                })
        {
            if let Some(failure) = current.take() {
                failures.push(failure);
            }
            current = Some(TestFailure {
                name,
                output: String::new(),
            });
            continue;
        }
        if let Some(failure) = current.as_mut() {
            if !failure.output.is_empty() {
                failure.output.push('\n');
            }
            failure.output.push_str(line);
        }
    }
    if let Some(failure) = current.take() {
        failures.push(failure);
    }
    if let Some(total) = total_cases
        && !summary_seen
    {
        counts.pass = total.saturating_sub(failures.len());
        counts.fail = failures.len();
        summary_seen = true;
    }
    if !summary_seen {
        counts.fail = failures.len();
    }
    let parsed = summary_seen || !failures.is_empty();
    (counts, failures, parsed)
}

/// Parse a bare Lua runner's first JSON line contract (KTD4).
pub fn parse_lua(text: &str) -> (TestCounts, Vec<TestFailure>, bool) {
    let Some(line) = text.lines().find(|line| !line.trim().is_empty()) else {
        return (TestCounts::default(), Vec::new(), false);
    };
    let Ok(value) = serde_json::from_str::<Value>(line.trim()) else {
        return (TestCounts::default(), Vec::new(), false);
    };
    let Some(object) = value.as_object() else {
        return (TestCounts::default(), Vec::new(), false);
    };
    let count = |key: &str| -> usize {
        object
            .get(key)
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .unwrap_or(0)
    };
    let has_counts = ["pass", "fail", "error", "skip"]
        .iter()
        .any(|key| object.contains_key(*key));
    let failures: Vec<TestFailure> = object
        .get("failures")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| match item {
                    Value::String(name) => Some(TestFailure {
                        name: name.clone(),
                        output: String::new(),
                    }),
                    Value::Object(map) => {
                        map.get("name")
                            .and_then(Value::as_str)
                            .map(|name| TestFailure {
                                name: name.to_string(),
                                output: map
                                    .get("output")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default()
                                    .to_string(),
                            })
                    }
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();
    let parsed = has_counts || !failures.is_empty();
    (
        TestCounts {
            pass: count("pass"),
            fail: count("fail"),
            error: count("error"),
            skip: count("skip"),
        },
        failures,
        parsed,
    )
}

/// Merge exit-code/output conflicts conservatively (U3 scenario 5).
pub fn reconcile_exit_code(
    exit_code: Option<i32>,
    parsed: bool,
    counts: &mut TestCounts,
    failures: &mut Vec<TestFailure>,
) {
    if exit_code.unwrap_or(0) != 0 && counts.fail == 0 && counts.error == 0 {
        failures.push(TestFailure {
            name: "process_exit".to_string(),
            output: format!(
                "test process exited with code {}; output reported no failures, so the run is treated as failed",
                exit_code.unwrap_or_default()
            ),
        });
        counts.error += 1;
    }
    let _ = parsed;
}

/// One case snapshot inside the mini event stream.
#[derive(Debug, Clone, Default)]
pub struct MiniCaseSnapshot {
    pub id: String,
    pub state: String,
    pub fails: Vec<String>,
    pub notes: Vec<String>,
    pub skip: bool,
    pub skip_reason: Option<String>,
}

impl MiniCaseSnapshot {
    pub fn terminal(&self) -> bool {
        self.state.starts_with("Pass") || self.state.starts_with("Fail")
    }

    pub fn failed(&self) -> bool {
        !self.fails.is_empty() || self.state.starts_with("Fail")
    }
}

/// Result of parsing the JSONL event file written by `mini_runner.lua`.
#[derive(Debug, Default)]
pub struct MiniEventStream {
    pub start_total: Option<usize>,
    pub finish_total: Option<usize>,
    pub cases: std::collections::BTreeMap<usize, MiniCaseSnapshot>,
    pub error: Option<(String, String, Value)>,
    pub protocol_errors: Vec<String>,
    pub truncated_lines: usize,
    pub scope: Option<String>,
    pub reason: Option<String>,
    pub selection: Option<Value>,
    pub case_meta: Vec<Value>,
}

/// Parse the line-delimited event protocol. Only the last snapshot for an
/// index counts; stray run ids, unknown versions and broken sequencing are
/// recorded as protocol errors instead of passing silently.
pub fn parse_mini_events(text: &str, expected_run_id: &str) -> MiniEventStream {
    let mut stream = MiniEventStream::default();
    let mut last_seq = 0u64;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let value: Value = match serde_json::from_str(trimmed) {
            Ok(value) => value,
            Err(_) => {
                stream.truncated_lines += 1;
                continue;
            }
        };
        let Some(object) = value.as_object() else {
            stream
                .protocol_errors
                .push("event line is not an object".to_string());
            continue;
        };
        let version = object.get("version").and_then(Value::as_u64);
        if version != Some(1) {
            stream.protocol_errors.push(format!(
                "unsupported_version: {}",
                version
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "missing".to_string())
            ));
            continue;
        }
        let run_id = object.get("run_id").and_then(Value::as_str).unwrap_or("");
        if run_id != expected_run_id {
            stream.protocol_errors.push(format!(
                "foreign_run_id: event run_id '{run_id}' does not match '{expected_run_id}'"
            ));
            continue;
        }
        let Some(seq) = object.get("seq").and_then(Value::as_u64) else {
            stream
                .protocol_errors
                .push("event is missing seq".to_string());
            continue;
        };
        if seq <= last_seq {
            stream
                .protocol_errors
                .push(format!("non_monotonic_seq: {seq} after {last_seq}"));
            continue;
        }
        last_seq = seq;
        let kind = object.get("type").and_then(Value::as_str).unwrap_or("");
        match kind {
            "start" => {
                if stream.start_total.is_some() {
                    stream.protocol_errors.push("duplicate_start".to_string());
                }
                stream.start_total = object
                    .get("total")
                    .and_then(Value::as_u64)
                    .map(|n| n as usize);
                stream.scope = object
                    .get("scope")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                stream.reason = object
                    .get("reason")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                stream.selection = object.get("selector").cloned();
                if let Some(cases) = object.get("cases").and_then(Value::as_array) {
                    stream.case_meta = cases.clone();
                }
            }
            "update" => {
                let Some(index) = object.get("index").and_then(Value::as_u64) else {
                    stream
                        .protocol_errors
                        .push("update is missing index".to_string());
                    continue;
                };
                let text_array = |key: &str| -> Vec<String> {
                    object
                        .get(key)
                        .and_then(Value::as_array)
                        .map(|items| {
                            items
                                .iter()
                                .map(|item| match item {
                                    Value::String(s) => s.clone(),
                                    other => other.to_string(),
                                })
                                .collect()
                        })
                        .unwrap_or_default()
                };
                let snapshot = MiniCaseSnapshot {
                    id: object
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    state: object
                        .get("state")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    fails: text_array("fails"),
                    notes: text_array("notes"),
                    skip: object.get("skip").and_then(Value::as_bool).unwrap_or(false),
                    skip_reason: object
                        .get("skip_reason")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                };
                stream.cases.insert(index as usize, snapshot);
            }
            "finish" => {
                stream.finish_total = object
                    .get("total")
                    .and_then(Value::as_u64)
                    .map(|n| n as usize);
            }
            "error" => {
                let stage = object
                    .get("stage")
                    .and_then(Value::as_str)
                    .unwrap_or("protocol")
                    .to_string();
                let message = object
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("runner error")
                    .to_string();
                let mut extra = object.clone();
                extra.remove("version");
                extra.remove("run_id");
                extra.remove("seq");
                extra.remove("type");
                stream.error = Some((stage, message, Value::Object(extra)));
            }
            other => {
                stream
                    .protocol_errors
                    .push(format!("unknown_event_type: {other}"));
            }
        }
    }
    stream
}

/// Convert a parsed event stream and process outcome into report components.
pub struct MiniVerdict {
    pub counts: TestCounts,
    pub failures: Vec<TestFailure>,
    pub skips: Vec<TestSkip>,
    pub notes: Vec<TestNote>,
    pub complete: bool,
    pub reason: String,
    pub incomplete_reasons: Vec<String>,
    pub exit_code_conflict: bool,
    pub selection: Option<Value>,
    pub cases: Vec<Value>,
}

pub fn finalize_mini_events(
    stream: &MiniEventStream,
    exit_code: Option<i32>,
    timed_out: bool,
) -> MiniVerdict {
    let mut verdict = MiniVerdict {
        counts: TestCounts::default(),
        failures: Vec::new(),
        skips: Vec::new(),
        notes: Vec::new(),
        complete: false,
        reason: "ok".to_string(),
        incomplete_reasons: Vec::new(),
        exit_code_conflict: false,
        selection: stream.selection.clone(),
        cases: stream.case_meta.clone(),
    };

    if let Some((stage, message, extra)) = &stream.error {
        verdict.counts.error = 1;
        let name = extra
            .get("source")
            .and_then(Value::as_str)
            .or_else(|| extra.get("file").and_then(Value::as_str))
            .unwrap_or(stage)
            .to_string();
        verdict.failures.push(TestFailure {
            name,
            output: message.clone(),
        });
        verdict.reason = match stage.as_str() {
            "collect" => "load_error".to_string(),
            "selection" => "selection_error".to_string(),
            "setup" => "setup_error".to_string(),
            "startup" => "startup_error".to_string(),
            "verify" => "runner_invalid".to_string(),
            _ => "protocol_error".to_string(),
        };
        if let Some(candidates) = extra.get("candidates") {
            verdict.selection = Some(json!({
                "candidates": candidates,
                "case_id": extra.get("case_id"),
                "reason": extra.get("reason"),
            }));
        }
        return verdict;
    }

    if !stream.protocol_errors.is_empty() {
        verdict.counts.error = 1;
        verdict.reason = if stream
            .protocol_errors
            .iter()
            .any(|error| error.starts_with("unsupported_version"))
        {
            "unsupported_version".to_string()
        } else if stream
            .protocol_errors
            .iter()
            .any(|error| error.starts_with("foreign_run_id"))
        {
            "foreign_run_id".to_string()
        } else {
            "protocol_error".to_string()
        };
        verdict.failures.push(TestFailure {
            name: "protocol".to_string(),
            output: stream.protocol_errors.join("\n"),
        });
        verdict.complete = false;
        verdict
            .incomplete_reasons
            .extend(stream.protocol_errors.clone());
        return verdict;
    }

    if stream.start_total.is_none() {
        verdict.complete = false;
        verdict.reason = if timed_out {
            "timeout".to_string()
        } else {
            "incomplete_events".to_string()
        };
        if stream.truncated_lines > 0 {
            verdict.incomplete_reasons.push(format!(
                "{} truncated event line(s) were ignored",
                stream.truncated_lines
            ));
        }
        verdict
            .incomplete_reasons
            .push("event stream has no start record".to_string());
        return verdict;
    }

    let total = stream.start_total.unwrap_or(0);
    if stream.truncated_lines > 0 {
        verdict.complete = false;
        verdict.incomplete_reasons.push(format!(
            "{} truncated event line(s) were ignored",
            stream.truncated_lines
        ));
    }
    if stream.finish_total.is_none() {
        verdict.complete = false;
        verdict
            .incomplete_reasons
            .push("event stream has no finish record".to_string());
    } else if stream.finish_total != Some(total) {
        verdict.complete = false;
        verdict.incomplete_reasons.push(format!(
            "finish total {:?} does not match start total {total}",
            stream.finish_total
        ));
    }

    let mut terminal_count = 0usize;
    for index in 1..=total {
        let Some(snapshot) = stream.cases.get(&index) else {
            verdict.complete = false;
            verdict
                .incomplete_reasons
                .push(format!("case {index} has no event snapshot"));
            continue;
        };
        if !snapshot.terminal() {
            verdict.complete = false;
            verdict
                .incomplete_reasons
                .push(format!("case {index} did not reach a terminal state"));
            continue;
        }
        terminal_count += 1;
        if !snapshot.notes.is_empty() {
            verdict.notes.push(TestNote {
                name: snapshot.id.clone(),
                notes: snapshot.notes.clone(),
            });
        }
        if snapshot.failed() {
            let output = if snapshot.fails.is_empty() {
                snapshot.state.clone()
            } else {
                snapshot.fails.join("\n")
            };
            verdict.counts.fail += 1;
            verdict.failures.push(TestFailure {
                name: snapshot.id.clone(),
                output,
            });
        } else if snapshot.skip {
            verdict.counts.skip += 1;
            verdict.skips.push(TestSkip {
                name: snapshot.id.clone(),
                reason: snapshot
                    .skip_reason
                    .clone()
                    .unwrap_or_else(|| "Skip test".to_string()),
            });
        } else {
            verdict.counts.pass += 1;
        }
    }
    if terminal_count == total && stream.finish_total == Some(total) && stream.truncated_lines == 0
    {
        verdict.complete = true;
    }
    if !verdict.complete && verdict.reason == "ok" {
        verdict.reason = "incomplete_events".to_string();
    }

    if timed_out {
        verdict.complete = false;
        verdict.reason = "timeout".to_string();
        verdict
            .incomplete_reasons
            .push("test run timed out".to_string());
        return verdict;
    }
    if total == 0 && verdict.complete {
        verdict.reason = stream
            .reason
            .clone()
            .unwrap_or_else(|| "zero_cases".to_string());
        return verdict;
    }

    if !verdict.complete {
        if verdict.reason == "ok" {
            verdict.reason = "incomplete_events".to_string();
        }
        return verdict;
    }

    if verdict.counts.fail > 0 || verdict.counts.error > 0 {
        verdict.reason = "case_failure".to_string();
        if exit_code == Some(0) {
            verdict.exit_code_conflict = true;
            verdict.reason = "exit_code_conflict".to_string();
        }
        return verdict;
    }

    if verdict.counts.pass == 0 && verdict.counts.skip > 0 && exit_code == Some(0) {
        verdict.reason = "all_skipped".to_string();
        return verdict;
    }

    if exit_code != Some(0) {
        verdict.complete = false;
        verdict.counts.error += 1;
        verdict.reason = "abnormal_exit".to_string();
        verdict.failures.push(TestFailure {
            name: "process_exit".to_string(),
            output: format!(
                "test process exited with code {} after reporting no case failures",
                exit_code
                    .map(|code| code.to_string())
                    .unwrap_or_else(|| "signal".to_string())
            ),
        });
        return verdict;
    }
    verdict.reason = "ok".to_string();
    verdict
}

fn resolve_absolute_file(sandbox: &Sandbox, file: &str) -> Result<PathBuf, String> {
    if let Some(root) = sandbox.root_path() {
        let root_canonical = root
            .canonicalize()
            .map_err(|e| format!("cannot resolve sandbox root: {e}"))?;
        let plugin_canonicals: Vec<PathBuf> = sandbox
            .plugin_roots
            .iter()
            .filter_map(|(_, plugin_root)| plugin_root.canonicalize().ok())
            .collect();
        let allowed = |resolved: &Path| {
            resolved.starts_with(&root_canonical)
                || plugin_canonicals
                    .iter()
                    .any(|plugin| resolved.starts_with(plugin))
        };
        let candidate = PathBuf::from(file);
        let candidate = if candidate.is_absolute() {
            candidate
        } else {
            root.join("work").join(&candidate)
        };
        if let Ok(resolved) = candidate.canonicalize()
            && resolved.is_file()
            && allowed(&resolved)
        {
            return Ok(resolved);
        }
        if !PathBuf::from(file).is_absolute() {
            for plugin_root in &plugin_canonicals {
                let candidate = plugin_root.join(file);
                if let Ok(resolved) = candidate.canonicalize()
                    && resolved.is_file()
                    && allowed(&resolved)
                {
                    return Ok(resolved);
                }
            }
        }
    }
    Err(format!(
        "test file is not readable in the experiment (or outside its private/plugin directories): {file}"
    ))
}

fn resolve_runner(requested: TestRunner, file: &PathBuf) -> TestRunner {
    if requested != TestRunner::Auto {
        return requested;
    }
    let contents = std::fs::read_to_string(file).unwrap_or_default();
    if contents.contains("MiniTest") || contents.contains("mini.test") {
        TestRunner::Mini
    } else if contents.contains("describe(")
        || contents.contains("busted")
        || contents.contains("pending(")
    {
        TestRunner::Plenary
    } else {
        TestRunner::Lua
    }
}

async fn ensure_runner_available(
    sandbox: &Sandbox,
    runner: TestRunner,
    timeout: Duration,
) -> Result<Option<VerifiedMiniSource>, TestRunError> {
    if runner == TestRunner::Lua {
        return Ok(None);
    }
    let value = sandbox
        .eval(
            RUNNER_AVAILABLE_LUA,
            &json!({ "runner": runner.as_str() }),
            timeout,
        )
        .await
        .map_err(|message| TestRunError::Execution { message })?;
    let data = probe_data(value).map_err(|(_, message)| TestRunError::Execution { message })?;
    let available = data
        .get("available")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !available {
        return Err(TestRunError::RunnerMissing {
            runner: runner.as_str().to_string(),
            detail: data
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or("module not found on runtimepath")
                .to_string(),
        });
    }
    if runner == TestRunner::Mini {
        // `nvim_get_runtime_file` returns runtimepath order, so the first entry
        // is the file the child's require/load would resolve. A higher-priority
        // shadowing file is therefore what gets verified (and rejected when
        // unknown), never a trusted copy hidden behind it.
        let first = data
            .get("files")
            .and_then(Value::as_array)
            .and_then(|files| files.first())
            .and_then(Value::as_str)
            .ok_or_else(|| TestRunError::RunnerInvalid {
                runner: "mini".to_string(),
                detail: "runtimepath returned no mini.test file".to_string(),
            })?;
        let selected = std::path::Path::new(first);
        let (source, bytes) =
            read_and_verify_mini_file(selected).map_err(|detail| TestRunError::RunnerInvalid {
                runner: "mini".to_string(),
                detail,
            })?;
        return Ok(Some(VerifiedMiniSource {
            source,
            path: selected.to_path_buf(),
            bytes,
        }));
    }
    Ok(None)
}

async fn capture_stream<R>(mut reader: R, sink: std::sync::Arc<tokio::sync::Mutex<Vec<u8>>>)
where
    R: tokio::io::AsyncRead + Unpin,
{
    let mut buffer = [0u8; 8192];
    loop {
        match reader.read(&mut buffer).await {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                let mut guard = sink.lock().await;
                if guard.len() < MAX_CAPTURE_BYTES {
                    let room = MAX_CAPTURE_BYTES - guard.len();
                    guard.extend_from_slice(&buffer[..read.min(room)]);
                }
            }
        }
    }
}

fn tail_of(bytes: &[u8], max_bytes: usize) -> String {
    let text = String::from_utf8_lossy(bytes);
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let mut start = text.len() - max_bytes;
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    format!("…{}", &text[start..])
}

static RUN_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn next_run_id() -> String {
    format!(
        "run-{}-{:04}",
        chrono::Utc::now().timestamp_millis(),
        RUN_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    )
}

const MINI_EVENT_LAUNCH: &str = "lua local ok, err = pcall(dofile, vim.env.NVIM_MCP_MINI_RUNNER); if not ok then io.stderr:write(tostring(err) .. '\\n'); vim.cmd('cquit 2') end";

/// Executed by `--cmd` before project configuration starts. It re-checks that
/// the runtimepath still selects the verified path, that the selected file's
/// bytes still equal the verified snapshot, and preloads `mini.test` from the
/// snapshot so plugin init cannot intercept `require` with another copy.
const MINI_PRELOAD_CMD: &str = "lua local ok, err = pcall(function() local source = vim.env.NVIM_MCP_MINI_VERIFIED_SOURCE; local expected = vim.env.NVIM_MCP_MINI_SELECTED_SOURCE; local files = vim.api.nvim_get_runtime_file('lua/mini/test.lua', false); if not files[1] then error('runner_invalid: mini.test module is not available on runtimepath') end; local function resolve(p) return vim.fn.resolve(vim.fn.fnamemodify(p, ':p')) end; if expected and expected ~= '' and resolve(files[1]) ~= resolve(expected) then error('runner_invalid: runtimepath now selects ' .. files[1] .. ' instead of verified ' .. expected) end; local function read(p) local f = io.open(p, 'rb'); if not f then return nil end; local d = f:read('*a'); f:close(); return d end; if read(files[1]) ~= read(source) then error('runner_invalid: selected mini.test changed after verification') end; local chunk, loaderr = loadfile(source, 't'); if not chunk then error('runner_invalid: cannot load verified mini.test: ' .. tostring(loaderr)) end; local mod = chunk(); if type(mod) ~= 'table' then error('runner_invalid: verified mini.test did not return a module') end; package.loaded['mini.test'] = mod; package.preload['mini.test'] = function() return mod end end); if not ok then io.stderr:write('mini runner verify: ' .. tostring(err) .. '\\n'); vim.cmd('cquit 2') end";

/// Descendants of a test process collected before killing it (Linux /proc).
fn process_descendants(pid: u32) -> Vec<u32> {
    #[cfg(target_os = "linux")]
    {
        let mut found = Vec::new();
        let mut queue = vec![pid];
        let mut seen = std::collections::HashSet::new();
        seen.insert(pid);
        while let Some(current) = queue.pop() {
            let task_dir = format!("/proc/{current}/task");
            let Ok(tasks) = std::fs::read_dir(&task_dir) else {
                continue;
            };
            for task in tasks.filter_map(Result::ok) {
                let children_path = task.path().join("children");
                let Ok(text) = std::fs::read_to_string(&children_path) else {
                    continue;
                };
                for token in text.split_whitespace() {
                    if let Ok(child) = token.parse::<u32>()
                        && seen.insert(child)
                    {
                        found.push(child);
                        queue.push(child);
                    }
                }
            }
        }
        found
    }
    #[cfg(not(target_os = "linux"))]
    {
        let Ok(output) = std::process::Command::new("ps")
            .args(["-axo", "pid=,ppid="])
            .output()
        else {
            return Vec::new();
        };
        let text = String::from_utf8_lossy(&output.stdout);
        let mut children: std::collections::HashMap<u32, Vec<u32>> =
            std::collections::HashMap::new();
        for line in text.lines() {
            let mut fields = line.split_whitespace();
            let (Some(child), Some(parent)) = (fields.next(), fields.next()) else {
                continue;
            };
            if let (Ok(child), Ok(parent)) = (child.parse::<u32>(), parent.parse::<u32>()) {
                children.entry(parent).or_default().push(child);
            }
        }
        let mut found = Vec::new();
        let mut queue = vec![pid];
        let mut seen = std::collections::HashSet::new();
        seen.insert(pid);
        while let Some(current) = queue.pop() {
            if let Some(next) = children.get(&current) {
                for child in next {
                    if seen.insert(*child) {
                        found.push(*child);
                        queue.push(*child);
                    }
                }
            }
        }
        found
    }
}

fn process_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        // Signal 0 only tests existence; our own child is never pgroup leader
        // outside this run and the pid was collected from its tree.
        unsafe { libc::kill(pid as i32, 0) == 0 }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

fn wait_processes_gone(pids: &[u32], budget: Duration) {
    let deadline = Instant::now() + budget;
    while Instant::now() < deadline {
        if !pids.iter().copied().any(process_alive) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Kill the test process and every descendant collected before the kill.
/// Returns the pids that were signaled so callers can verify reaping.
fn kill_process_tree(pid: u32) -> Vec<u32> {
    let descendants = process_descendants(pid);
    #[cfg(unix)]
    unsafe {
        libc::kill(-(pid as i32), libc::SIGKILL);
        libc::kill(pid as i32, libc::SIGKILL);
    }
    for descendant in &descendants {
        #[cfg(unix)]
        unsafe {
            libc::kill(*descendant as i32, libc::SIGKILL);
        }
    }
    let mut pids = vec![pid];
    pids.extend(descendants);
    pids
}

fn reap_direct(pid: u32) {
    #[cfg(unix)]
    {
        let mut status = 0;
        for _ in 0..50 {
            let result = unsafe { libc::waitpid(pid as i32, &mut status, libc::WNOHANG) };
            if result == pid as i32 || result < 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
    }
}

/// owns a spawned test process tree for the whole run; dropping the future
/// or the guard kills the tree, so cancellation leaves no task-owned process.
struct ProcessGuard {
    pid: Option<u32>,
}

impl ProcessGuard {
    fn new(pid: u32) -> Self {
        Self { pid: Some(pid) }
    }

    fn kill(&mut self) -> Vec<u32> {
        match self.pid {
            Some(pid) => kill_process_tree(pid),
            None => Vec::new(),
        }
    }

    fn disarm(&mut self) {
        self.pid = None;
    }
}

impl Drop for ProcessGuard {
    fn drop(&mut self) {
        if let Some(pid) = self.pid.take() {
            let killed = kill_process_tree(pid);
            reap_direct(pid);
            let descendants: Vec<u32> = killed.into_iter().filter(|p| *p != pid).collect();
            wait_processes_gone(&descendants, Duration::from_millis(500));
        }
    }
}

fn find_test_files(dir: &std::path::Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if path.is_dir() {
            find_test_files(&path, out);
        } else if let Some(name) = path.file_name().and_then(|n| n.to_str())
            && name.starts_with("test_")
            && name.ends_with(".lua")
        {
            out.push(path);
        }
    }
}

fn suite_root_has_tests(root: &std::path::Path) -> bool {
    let tests = root.join("tests");
    if !tests.is_dir() {
        return false;
    }
    let mut files = Vec::new();
    find_test_files(&tests, &mut files);
    !files.is_empty()
}

/// Resolve a suite project root inside the experiment. Declared plugin source
/// directories in copy mode map onto their private copies; anything else
/// outside the experiment is rejected (KTD3, S07, S08).
fn resolve_project_dir(sandbox: &Sandbox, raw: Option<&str>) -> Result<PathBuf, String> {
    let root = sandbox
        .root_path()
        .ok_or_else(|| "the experiment directory is already removed".to_string())?;
    let root_canon = root
        .canonicalize()
        .map_err(|e| format!("cannot resolve sandbox root: {e}"))?;
    let work = root_canon.join("work");
    let plugin_roots: Vec<PathBuf> = sandbox
        .plugin_roots
        .iter()
        .filter_map(|(_, path)| path.canonicalize().ok())
        .collect();

    if let Some(raw) = raw {
        let requested = Path::new(raw);
        let mut candidates = Vec::new();
        if requested.is_absolute() {
            candidates.push(requested.to_path_buf());
        } else {
            candidates.push(work.join(requested));
            for plugin in &plugin_roots {
                candidates.push(plugin.join(requested));
            }
        }
        let allowed = |path: &Path| {
            path.starts_with(&root_canon)
                || plugin_roots.iter().any(|plugin| path.starts_with(plugin))
        };
        let mut matches: Vec<PathBuf> = Vec::new();
        let mut push_match = |path: PathBuf| {
            if !matches.contains(&path) {
                matches.push(path);
            }
        };
        for candidate in candidates {
            let Ok(canon) = candidate.canonicalize() else {
                continue;
            };
            if !canon.is_dir() {
                continue;
            }
            if allowed(&canon) {
                push_match(canon);
                continue;
            }
            for (index, source) in sandbox.spec.plugin_dirs.iter().enumerate() {
                let Ok(source_canon) = source.canonicalize() else {
                    continue;
                };
                if let Ok(relative) = canon.strip_prefix(&source_canon)
                    && let Some((_, dest)) = sandbox.plugin_roots.get(index)
                {
                    let mapped = if relative.as_os_str().is_empty() {
                        dest.clone()
                    } else {
                        dest.join(relative)
                    };
                    if let Ok(mapped_canon) = mapped.canonicalize()
                        && mapped_canon.is_dir()
                        && allowed(&mapped_canon)
                    {
                        push_match(mapped_canon);
                    }
                }
            }
        }
        return match matches.len() {
            1 => Ok(matches.remove(0)),
            0 => Err(format!(
                "project_dir is outside the experiment's private or declared plugin directories: {raw}"
            )),
            _ => Err(format!(
                "project_dir is ambiguous; pass an explicit path (candidates: {})",
                matches
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        };
    }

    let mut candidates: Vec<PathBuf> = Vec::new();
    if suite_root_has_tests(&work) {
        candidates.push(work.clone());
    }
    for plugin in &plugin_roots {
        if suite_root_has_tests(plugin) && !candidates.contains(plugin) {
            candidates.push(plugin.clone());
        }
    }
    match candidates.len() {
        0 => Err(
            "scope suite requires project_dir: no tests/**/test_*.lua found in the experiment"
                .to_string(),
        ),
        1 => Ok(candidates.remove(0)),
        _ => Err(format!(
            "scope suite without project_dir is ambiguous; pass project_dir (candidates: {})",
            candidates
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// Run a test request in a separate child process.
pub async fn run_tests(
    sandbox: &Sandbox,
    request: &TestRunRequest,
) -> Result<TestRunReport, TestRunError> {
    let scope = if request.scope == TestScope::Auto {
        TestScope::File
    } else {
        request.scope
    };
    fn invalid(message: String) -> TestRunError {
        TestRunError::Invalid { message }
    }

    match scope {
        TestScope::Suite => {
            if request.file.is_some() || request.case_id.is_some() || request.line.is_some() {
                return Err(invalid(
                    "scope suite accepts project_dir, not file/case_id/line".to_string(),
                ));
            }
            if request.runner != TestRunner::Mini {
                return Err(invalid(
                    "scope suite requires runner mini (explicit extended selection)".to_string(),
                ));
            }
        }
        TestScope::Case => {
            if request.file.is_none() || request.case_id.is_none() {
                return Err(invalid(
                    "scope case requires both file and case_id".to_string(),
                ));
            }
            if request.project_dir.is_some() || request.line.is_some() {
                return Err(invalid(
                    "scope case does not accept project_dir or line".to_string(),
                ));
            }
            if request.runner != TestRunner::Mini {
                return Err(invalid(
                    "scope case requires runner mini (explicit extended selection)".to_string(),
                ));
            }
        }
        TestScope::AtLocation => {
            if request.file.is_none() || request.line.is_none() {
                return Err(invalid(
                    "scope at_location requires both file and line".to_string(),
                ));
            }
            if request.project_dir.is_some() || request.case_id.is_some() {
                return Err(invalid(
                    "scope at_location does not accept project_dir or case_id".to_string(),
                ));
            }
            if request.runner != TestRunner::Mini {
                return Err(invalid(
                    "scope at_location requires runner mini (explicit extended selection)"
                        .to_string(),
                ));
            }
            if request.line == Some(0) {
                return Err(invalid(
                    "scope at_location line must be 1 or greater".to_string(),
                ));
            }
        }
        TestScope::File | TestScope::Auto => {
            if request.case_id.is_some() || request.line.is_some() || request.project_dir.is_some()
            {
                return Err(invalid(
                    "file scope does not accept project_dir, case_id or line".to_string(),
                ));
            }
            if request.file.is_none() {
                return Err(invalid(
                    "file is required for a test request (use scope suite with project_dir for a suite)"
                        .to_string(),
                ));
            }
        }
    }

    let work_dir = sandbox
        .root_path()
        .map(|root| root.join("work"))
        .ok_or_else(|| TestRunError::Execution {
            message: "the experiment directory is already removed".to_string(),
        })?;
    let (resolved_file, runner, current_dir, report_file) = if scope.is_extended() {
        let current_dir = if scope == TestScope::Suite {
            resolve_project_dir(sandbox, request.project_dir.as_deref()).map_err(invalid)?
        } else {
            work_dir.clone()
        };
        let resolved = if scope == TestScope::Suite {
            None
        } else {
            Some(
                resolve_absolute_file(sandbox, request.file.as_deref().unwrap_or_default())
                    .map_err(invalid)?,
            )
        };
        let file = resolved
            .as_ref()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| current_dir.display().to_string());
        (resolved, TestRunner::Mini, current_dir, file)
    } else {
        let file = request.file.as_deref().unwrap_or_default();
        let resolved = resolve_absolute_file(sandbox, file).map_err(invalid)?;
        let runner = resolve_runner(request.runner, &resolved);
        if request.runner == TestRunner::Mini && runner != TestRunner::Mini {
            return Err(invalid(
                "runner mini was requested but not resolved".to_string(),
            ));
        }
        (
            Some(resolved.clone()),
            runner,
            work_dir.clone(),
            resolved.display().to_string(),
        )
    };

    let timeout_ms = request
        .timeout_ms
        .unwrap_or(DEFAULT_TEST_TIMEOUT_MS)
        .clamp(MIN_TEST_TIMEOUT_MS, MAX_TEST_TIMEOUT_MS);
    let timeout = Duration::from_millis(timeout_ms);
    let started = Instant::now();
    let deadline = started + timeout;
    let precheck_budget = deadline
        .saturating_duration_since(Instant::now())
        .min(Duration::from_secs(5));
    let verified_mini = ensure_runner_available(sandbox, runner, precheck_budget).await?;
    let remaining = deadline.saturating_duration_since(Instant::now());

    let root = sandbox
        .root_path()
        .map(PathBuf::from)
        .ok_or_else(|| TestRunError::Execution {
            message: "the experiment directory is already removed".to_string(),
        })?;
    let run_id = next_run_id();
    let runs_dir = root.join("test-runs");
    let reports_dir = root.join("test-reports").join("runs");
    std::fs::create_dir_all(&runs_dir).map_err(|e| TestRunError::Execution {
        message: format!("cannot create test run directory: {e}"),
    })?;
    let events_path = runs_dir.join(format!("{run_id}.jsonl"));
    let params_path = runs_dir.join(format!("{run_id}.params.json"));

    let mut command = Command::new(NVIM_BIN);
    command
        .args(&sandbox.test_args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .current_dir(&current_dir)
        .env_remove("NVIM")
        .env_remove("NVIM_LISTEN_ADDRESS")
        .env_remove("NVIM_APPNAME");
    for (key, value) in &sandbox.envs {
        command.env(key, value);
    }
    if runner == TestRunner::Mini {
        let verified = verified_mini
            .as_ref()
            .ok_or_else(|| TestRunError::Execution {
                message: "verified mini.test source was not prepared".to_string(),
            })?;
        let runner_path = root.join("mcp-mini-runner.lua");
        std::fs::write(&runner_path, super::LUA_MINI_RUNNER).map_err(|e| {
            TestRunError::Execution {
                message: format!("cannot write mini runner: {e}"),
            }
        })?;
        // Private snapshot of the exact verified bytes. The child checks the
        // runtimepath still selects the verified path and that the on-disk
        // file still matches these bytes before loading this snapshot.
        let verified_path = root.join(format!("mcp-mini-test-verified-{run_id}.lua"));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        {
            use std::io::Write;
            let mut file = options
                .open(&verified_path)
                .map_err(|e| TestRunError::Execution {
                    message: format!("cannot create verified mini.test snapshot: {e}"),
                })?;
            file.write_all(&verified.bytes)
                .and_then(|()| file.sync_all())
                .map_err(|e| TestRunError::Execution {
                    message: format!("cannot write verified mini.test snapshot: {e}"),
                })?;
        }
        let params = json!({
            "run_id": run_id,
            "scope": scope.as_str(),
            "file": resolved_file.as_ref().map(|path| path.display().to_string()),
            "case_id": request.case_id,
            "line": request.line,
        });
        std::fs::write(
            &params_path,
            serde_json::to_string(&params).unwrap_or_default(),
        )
        .map_err(|e| TestRunError::Execution {
            message: format!("cannot write mini runner parameters: {e}"),
        })?;
        command
            .arg("--cmd")
            .arg(MINI_PRELOAD_CMD)
            .arg("-c")
            .arg(MINI_EVENT_LAUNCH)
            .env("NVIM_MCP_MINI_RUNNER", runner_path.display().to_string())
            .env("NVIM_MCP_MINI_PARAMS", params_path.display().to_string())
            .env("NVIM_MCP_MINI_EVENTS", events_path.display().to_string())
            .env("NVIM_MCP_MINI_RUN_ID", &run_id)
            .env(
                "NVIM_MCP_MINI_VERIFIED_SOURCE",
                verified_path.display().to_string(),
            )
            .env(
                "NVIM_MCP_MINI_SELECTED_SOURCE",
                verified.path.display().to_string(),
            );
    } else {
        let launch_command = match runner {
            TestRunner::Plenary => PLENARY_LAUNCH,
            TestRunner::Lua | TestRunner::Auto => LUA_LAUNCH,
            TestRunner::Mini => MINI_LAUNCH,
        };
        command.arg("-c").arg(launch_command).env(
            "NVIM_MCP_TEST_FILE",
            resolved_file
                .as_ref()
                .map(|path| path.display().to_string())
                .unwrap_or_default(),
        );
    }

    #[cfg(unix)]
    command.process_group(0);
    let mut child = command.spawn().map_err(|e| TestRunError::Execution {
        message: format!("cannot start test process {NVIM_BIN}: {e}"),
    })?;
    let child_pid = child.id().unwrap_or(0);
    let mut process_guard = (child_pid != 0).then(|| ProcessGuard::new(child_pid));
    let stdout_buf = std::sync::Arc::new(tokio::sync::Mutex::new(Vec::new()));
    let stderr_buf = std::sync::Arc::new(tokio::sync::Mutex::new(Vec::new()));
    let stdout_task = child
        .stdout
        .take()
        .map(|stdout| tokio::spawn(capture_stream(stdout, stdout_buf.clone())));
    let stderr_task = child
        .stderr
        .take()
        .map(|stderr| tokio::spawn(capture_stream(stderr, stderr_buf.clone())));

    let wait_result = tokio::time::timeout(remaining, child.wait()).await;
    let (status, timed_out) = match wait_result {
        Ok(result) => {
            if let Some(guard) = process_guard.as_mut() {
                guard.disarm();
            }
            (result.ok(), false)
        }
        Err(_) => {
            let killed = process_guard
                .as_mut()
                .map(ProcessGuard::kill)
                .unwrap_or_default();
            #[cfg(not(unix))]
            let _ = child.kill().await;
            let status = child.wait().await.ok();
            if let Some(guard) = process_guard.as_mut() {
                guard.disarm();
            }
            let descendants: Vec<u32> = killed.into_iter().filter(|p| *p != child_pid).collect();
            wait_processes_gone(&descendants, Duration::from_millis(500));
            (status, true)
        }
    };
    if let Some(task) = stdout_task {
        let _ = tokio::time::timeout(Duration::from_secs(1), task).await;
    }
    if let Some(task) = stderr_task {
        let _ = tokio::time::timeout(Duration::from_secs(1), task).await;
    }
    let stdout_bytes = stdout_buf.lock().await.clone();
    let stderr_bytes = stderr_buf.lock().await.clone();
    let stdout = String::from_utf8_lossy(&stdout_bytes).to_string();
    let stderr = String::from_utf8_lossy(&stderr_bytes).to_string();
    let exit_code = status.and_then(|status| status.code());

    let mut warnings: Vec<String> = Vec::new();
    let mut report = if runner == TestRunner::Mini {
        let events_text = std::fs::read_to_string(&events_path).unwrap_or_default();
        let stream = parse_mini_events(&events_text, &run_id);
        let mut verdict = finalize_mini_events(&stream, exit_code, timed_out);
        let mut parsed = stream.start_total.is_some()
            || stream.error.is_some()
            || !stream.protocol_errors.is_empty()
            || !events_text.trim().is_empty();
        let runner_invalid = stderr.contains("runner_invalid:");
        if events_text.trim().is_empty()
            && !timed_out
            && (stderr.contains("cannot open event file") || exit_code == Some(2) || runner_invalid)
        {
            verdict.reason = if runner_invalid {
                "runner_invalid".to_string()
            } else if stderr.contains("cannot open event file") {
                "event_write_failed".to_string()
            } else {
                "startup_error".to_string()
            };
            verdict.counts.error = verdict.counts.error.max(1);
            verdict.complete = false;
            if verdict.failures.is_empty() {
                verdict.failures.push(TestFailure {
                    name: "event_file".to_string(),
                    output: if stderr.trim().is_empty() {
                        "mini runner produced no events".to_string()
                    } else {
                        tail_of(&stderr_bytes, RAW_TAIL_BYTES)
                    },
                });
            }
            parsed = false;
        }
        if events_text.trim().is_empty() && timed_out {
            verdict.reason = "timeout".to_string();
            parsed = false;
        }
        TestRunReport {
            requested_runner: request.runner,
            runner,
            file: report_file,
            exit_code,
            timed_out,
            timeout_ms,
            parsed,
            counts: verdict.counts,
            failures: verdict.failures,
            report_path: None,
            stdout_tail: tail_of(&stdout_bytes, RAW_TAIL_BYTES),
            stderr_tail: tail_of(&stderr_bytes, RAW_TAIL_BYTES),
            run_id: Some(run_id.clone()),
            scope: scope.as_str().to_string(),
            complete: verdict.complete,
            reason: verdict.reason,
            incomplete_reasons: verdict.incomplete_reasons,
            skips: verdict.skips,
            notes: verdict.notes,
            exit_code_conflict: verdict.exit_code_conflict,
            selection: verdict.selection,
            cases: verdict.cases,
            warnings: Vec::new(),
        }
    } else {
        let combined = if stderr.trim().is_empty() {
            stdout.clone()
        } else {
            format!("{stdout}\n{stderr}")
        };
        let (mut counts, mut failures, parsed) = match runner {
            TestRunner::Plenary => parse_plenary(&combined),
            TestRunner::Lua | TestRunner::Auto => {
                let parsed = parse_lua(&stdout);
                if parsed.2 {
                    parsed
                } else {
                    parse_lua(&combined)
                }
            }
            TestRunner::Mini => parse_mini(&combined),
        };
        if parsed {
            reconcile_exit_code(exit_code, parsed, &mut counts, &mut failures);
        }
        let exit_code_conflict =
            parsed && exit_code == Some(0) && (counts.fail > 0 || counts.error > 0);
        let reason = if timed_out {
            "timeout"
        } else if !parsed {
            "unparsed"
        } else if exit_code_conflict {
            "exit_code_conflict"
        } else if counts.fail > 0 || counts.error > 0 {
            "case_failure"
        } else {
            "ok"
        };
        TestRunReport {
            requested_runner: request.runner,
            runner,
            file: report_file,
            exit_code,
            timed_out,
            timeout_ms,
            parsed,
            counts,
            failures,
            report_path: None,
            stdout_tail: tail_of(&stdout_bytes, RAW_TAIL_BYTES),
            stderr_tail: tail_of(&stderr_bytes, RAW_TAIL_BYTES),
            run_id: Some(run_id.clone()),
            scope: scope.as_str().to_string(),
            complete: parsed && !timed_out,
            reason: reason.to_string(),
            incomplete_reasons: if timed_out {
                vec!["test run timed out".to_string()]
            } else {
                Vec::new()
            },
            skips: Vec::new(),
            notes: Vec::new(),
            exit_code_conflict,
            selection: None,
            cases: Vec::new(),
            warnings: Vec::new(),
        }
    };

    // Save the complete report keyed by run_id so read-only continuation
    // reads the same result without re-running the tests (KTD8, KTD9).
    let report_path = reports_dir.join(format!("{run_id}.json"));
    let save = std::fs::create_dir_all(&reports_dir).and_then(|_| {
        report.report_path = Some(report_path.display().to_string());
        let full = json!({
            "collected_at": now_rfc3339(),
            "run_id": run_id,
            "summary": report.summary_json(),
            "failures": report.failure_records(),
            "full_failures": report.failures,
            "stdout": stdout,
            "stderr": stderr,
        });
        std::fs::write(
            &report_path,
            serde_json::to_string_pretty(&full).unwrap_or_default(),
        )
    });
    if let Err(error) = save {
        report.report_path = None;
        report
            .warnings
            .push(format!("cannot archive test report: {error}"));
        warnings.push(format!("cannot archive test report: {error}"));
    }
    report.warnings.extend(warnings);
    Ok(report)
}

/// Read a stored run report for read-only pagination (KTD9, P24).
pub fn read_run_report(
    sandbox: &Sandbox,
    run_id: &str,
) -> Result<(Value, Vec<Value>), TestRunError> {
    if run_id.is_empty()
        || run_id.len() > 128
        || !run_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(TestRunError::Invalid {
            message: format!("invalid run_id: {run_id}"),
        });
    }
    let root = sandbox.root_path().ok_or_else(|| TestRunError::Invalid {
        message: "the experiment directory is already removed".to_string(),
    })?;
    let path = root
        .join("test-reports")
        .join("runs")
        .join(format!("{run_id}.json"));
    let text = std::fs::read_to_string(&path).map_err(|_| TestRunError::Invalid {
        message: format!(
            "unknown or expired run_id: {run_id} (reports are bound to the current experiment)"
        ),
    })?;
    let value: Value = serde_json::from_str(&text).map_err(|e| TestRunError::Invalid {
        message: format!("stored report for {run_id} is unreadable: {e}"),
    })?;
    let summary = value.get("summary").cloned().unwrap_or(Value::Null);
    let failures = value
        .get("failures")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    Ok((summary, failures))
}

#[cfg(test)]
mod unit_tests {
    use super::*;

    #[test]
    fn parses_plenary_summary_and_failures() {
        let text = r#"
Success ||| suite passes
Fail ||| suite fails one
  assertion: expected 1, got 2
  stack line
Fail ||| suite fails two
  another detail
Success: 3
Failed : 2
Errors : 0
"#;
        let (counts, failures, parsed) = parse_plenary(text);
        assert!(parsed);
        assert_eq!(counts.pass, 3);
        assert_eq!(counts.fail, 2);
        assert_eq!(counts.error, 0);
        assert_eq!(failures.len(), 2);
        assert_eq!(failures[0].name, "suite fails one");
        assert!(failures[0].output.contains("expected 1, got 2"));
        assert_eq!(failures[1].name, "suite fails two");
    }

    #[test]
    fn parses_mini_summary_and_failures() {
        let text = r#"
Tests finished:
- 2 pass, 1 fail, 1 skip
FAIL ||| mini case fails
  assertion error: nope
"#;
        let (counts, failures, parsed) = parse_mini(text);
        assert!(parsed);
        assert_eq!(counts.pass, 2);
        assert_eq!(counts.fail, 1);
        assert_eq!(counts.skip, 1);
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].name, "mini case fails");
        assert!(failures[0].output.contains("assertion error"));
    }

    #[test]
    fn parses_lua_json_and_reconciles_exit_code() {
        let text =
            "{\"pass\":1,\"fail\":1,\"failures\":[{\"name\":\"fails\",\"output\":\"boom\"}]}\n";
        let (mut counts, mut failures, parsed) = parse_lua(text);
        assert!(parsed);
        assert_eq!(counts.pass, 1);
        assert_eq!(counts.fail, 1);
        assert_eq!(failures[0].name, "fails");
        reconcile_exit_code(Some(1), parsed, &mut counts, &mut failures);
        assert_eq!(counts.error, 0);

        let conflict = "{\"pass\":3,\"fail\":0}\n";
        let (mut counts, mut failures, parsed) = parse_lua(conflict);
        reconcile_exit_code(Some(2), parsed, &mut counts, &mut failures);
        assert_eq!(counts.error, 1);
        assert!(failures.iter().any(|f| f.name == "process_exit"));
    }

    #[test]
    fn unparseable_output_is_not_reported_as_zero_passing() {
        let (_, _, parsed) = parse_plenary("random noise without summary\n");
        assert!(!parsed);
        let (_, _, parsed) = parse_lua("not json\n");
        assert!(!parsed);
    }

    #[test]
    fn failure_snippet_keeps_name_and_bounds_output() {
        let failure = TestFailure {
            name: "case name".to_string(),
            output: "x".repeat(FAILURE_SNIPPET_BYTES * 2),
        };
        let record = failure.to_record();
        assert_eq!(record["name"], json!("case name"));
        let output = record["output"].as_str().unwrap();
        assert!(output.len() <= FAILURE_SNIPPET_BYTES + 64);
        assert!(output.contains("truncated"));
        assert_eq!(record["output_truncated"], json!(true));
    }

    fn event_line(run_id: &str, seq: u64, value: Value) -> String {
        let mut object = value.as_object().cloned().unwrap_or_default();
        object.insert("version".to_string(), json!(1));
        object.insert("run_id".to_string(), json!(run_id));
        object.insert("seq".to_string(), json!(seq));
        Value::Object(object).to_string()
    }

    fn mini_report(stream: &MiniEventStream, exit_code: Option<i32>) -> MiniVerdict {
        finalize_mini_events(stream, exit_code, false)
    }

    #[test]
    fn mini_events_keep_last_snapshot_per_case() {
        let run = "run-test";
        let text = [
            event_line(
                run,
                1,
                json!({"type":"start","total":1,"cases":[{"index":1,"id":"c1"}]}),
            ),
            event_line(run, 2, json!({"type":"update","index":1,"id":"c1","state":"Executing test","fails":[],"notes":[]})),
            event_line(run, 3, json!({"type":"update","index":1,"id":"c1","state":"Fail","fails":["first"],"notes":[]})),
            event_line(run, 4, json!({"type":"update","index":1,"id":"c1","state":"Pass","fails":[],"notes":[]})),
            event_line(run, 5, json!({"type":"finish","total":1})),
        ]
        .join("\n");
        let stream = parse_mini_events(&text, run);
        assert!(
            stream.protocol_errors.is_empty(),
            "{:?}",
            stream.protocol_errors
        );
        let verdict = mini_report(&stream, Some(0));
        assert_eq!(verdict.counts.pass, 1);
        assert_eq!(verdict.counts.fail, 0);
        assert_eq!(verdict.reason, "ok");
        assert!(verdict.complete);
    }

    #[test]
    fn mini_events_reject_foreign_run_id_and_unknown_version() {
        let run = "run-test";
        let foreign = [
            event_line(run, 1, json!({"type":"start","total":1})),
            event_line("run-other", 2, json!({"type":"finish","total":1})),
        ]
        .join("\n");
        let stream = parse_mini_events(&foreign, run);
        let verdict = mini_report(&stream, Some(0));
        assert_eq!(verdict.reason, "foreign_run_id");
        assert_eq!(verdict.counts.error, 1);
        assert!(!verdict.complete);

        let mut object = json!({"type":"start","total":1});
        object["version"] = json!(99);
        object["run_id"] = json!(run);
        object["seq"] = json!(1);
        let stream = parse_mini_events(&object.to_string(), run);
        let verdict = mini_report(&stream, Some(0));
        assert_eq!(verdict.reason, "unsupported_version");
        assert_eq!(verdict.counts.error, 1);
    }

    #[test]
    fn mini_events_incomplete_when_finish_total_or_terminator_missing() {
        let run = "run-test";
        let mismatch = [
            event_line(run, 1, json!({"type":"start","total":2})),
            event_line(
                run,
                2,
                json!({"type":"update","index":1,"id":"c1","state":"Pass","fails":[],"notes":[]}),
            ),
            event_line(run, 3, json!({"type":"finish","total":1})),
        ]
        .join("\n");
        let stream = parse_mini_events(&mismatch, run);
        let verdict = mini_report(&stream, Some(0));
        assert!(!verdict.complete);
        assert_eq!(verdict.reason, "incomplete_events");
        assert!(!verdict.incomplete_reasons.is_empty());

        // A truncated trailing line is ignored and never claimed complete.
        let truncated = format!(
            "{}\n{}",
            event_line(run, 1, json!({"type":"start","total":1})),
            "{\"version\":1,\"run_id\":\"run-test\",\"seq\":2,\"type\":\"upd"
        );
        let stream = parse_mini_events(&truncated, run);
        let verdict = mini_report(&stream, Some(0));
        assert!(!verdict.complete);
        assert_eq!(verdict.reason, "incomplete_events");
        assert_eq!(stream.truncated_lines, 1);
    }

    #[test]
    fn mini_events_all_skipped_and_zero_cases_are_not_passing() {
        let run = "run-test";
        let skipped = [
            event_line(run, 1, json!({"type":"start","total":1})),
            event_line(run, 2, json!({"type":"update","index":1,"id":"c1","state":"Pass with notes","fails":[],"notes":["Skip test"],"skip":true,"skip_reason":"Skip test"})),
            event_line(run, 3, json!({"type":"finish","total":1})),
        ]
        .join("\n");
        let stream = parse_mini_events(&skipped, run);
        let verdict = mini_report(&stream, Some(0));
        assert_eq!(verdict.counts.skip, 1);
        assert_eq!(verdict.counts.pass, 0);
        assert_eq!(verdict.reason, "all_skipped");
        assert!(verdict.complete);

        // Ordinary note text "Skip test" without the wrapped skip marker is a
        // pass with notes, not a skip (M14).
        let noted = [
            event_line(run, 1, json!({"type":"start","total":1})),
            event_line(run, 2, json!({"type":"update","index":1,"id":"c1","state":"Pass with notes","fails":[],"notes":["Skip test"],"skip":false})),
            event_line(run, 3, json!({"type":"finish","total":1})),
        ]
        .join("\n");
        let stream = parse_mini_events(&noted, run);
        let verdict = mini_report(&stream, Some(0));
        assert_eq!(verdict.counts.pass, 1);
        assert_eq!(verdict.counts.skip, 0);
        assert_eq!(verdict.notes.len(), 1);

        let empty = [
            event_line(
                run,
                1,
                json!({"type":"start","total":0,"reason":"zero_cases"}),
            ),
            event_line(run, 2, json!({"type":"finish","total":0})),
        ]
        .join("\n");
        let stream = parse_mini_events(&empty, run);
        let verdict = mini_report(&stream, Some(0));
        assert_eq!(verdict.counts.total(), 0);
        assert_eq!(verdict.reason, "zero_cases");
        assert!(verdict.complete);
    }

    #[test]
    fn mini_events_exit_code_conflicts_and_load_errors() {
        let run = "run-test";
        let failed_zero = [
            event_line(run, 1, json!({"type":"start","total":1})),
            event_line(run, 2, json!({"type":"update","index":1,"id":"c1","state":"Fail","fails":["boom"],"notes":[]})),
            event_line(run, 3, json!({"type":"finish","total":1})),
        ]
        .join("\n");
        let stream = parse_mini_events(&failed_zero, run);
        let verdict = mini_report(&stream, Some(0));
        assert_eq!(verdict.counts.fail, 1);
        assert!(verdict.exit_code_conflict);
        assert_eq!(verdict.reason, "exit_code_conflict");
        assert!(verdict.complete);

        let passed_nonzero = [
            event_line(run, 1, json!({"type":"start","total":1})),
            event_line(
                run,
                2,
                json!({"type":"update","index":1,"id":"c1","state":"Pass","fails":[],"notes":[]}),
            ),
            event_line(run, 3, json!({"type":"finish","total":1})),
        ]
        .join("\n");
        let stream = parse_mini_events(&passed_nonzero, run);
        let verdict = mini_report(&stream, Some(3));
        assert_eq!(verdict.reason, "abnormal_exit");
        assert_eq!(verdict.counts.error, 1);
        assert!(!verdict.complete);

        let load_error = event_line(
            run,
            1,
            json!({"type":"error","stage":"collect","source":"tests/broken.lua","message":"load boom"}),
        );
        let stream = parse_mini_events(&load_error, run);
        let verdict = mini_report(&stream, Some(2));
        assert_eq!(verdict.reason, "load_error");
        assert_eq!(verdict.counts.error, 1);
        assert_eq!(verdict.failures[0].name, "tests/broken.lua");
        assert!(verdict.failures[0].output.contains("load boom"));
    }

    #[test]
    fn mini_trusted_sources_accept_reviewed_fixtures_and_reject_other_bytes() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let old = root.join("src/testdata/debug/plugins/mini-test-upstream/lua/mini/test.lua");
        let v018 = root.join("src/testdata/debug/plugins/mini-test-v018/lua/mini/test.lua");
        let old_source = verify_mini_upstream(&old).expect("older vendored upstream must match");
        assert_eq!(old_source.version, "4038466");
        assert_eq!(old_source.relative_path, "lua/mini/test.lua");
        let v018_source = verify_mini_upstream(&v018).expect("v0.18.0 fixture must match");
        assert_eq!(v018_source.version, "v0.18.0");
        assert_eq!(
            v018_source.commit,
            "1345d191bb3da9c7b0e977f4387c5761f9bff68d"
        );

        let stub = root.join("src/testdata/debug/plugins/test-fixture/lua/mini/test.lua");
        let error = verify_mini_upstream(&stub).expect_err("stub must be rejected");
        assert!(error.contains("does not match"), "{error}");
        assert!(error.contains("v0.18.0"), "{error}");

        // A single changed byte is not accepted merely because the size is
        // close or the path looks like a trusted plugin.
        let temp = tempfile::tempdir().unwrap();
        let mutated = temp.path().join("test.lua");
        let mut bytes = std::fs::read(&v018).unwrap();
        bytes[10] ^= 0x01;
        std::fs::write(&mutated, bytes).unwrap();
        let error =
            read_and_verify_mini_file(&mutated).expect_err("one changed byte must be rejected");
        assert!(error.contains("does not match a trusted"), "{error}");

        let missing = temp.path().join("absent.lua");
        let error = read_and_verify_mini_file(&missing).expect_err("missing file is a read error");
        assert!(error.contains("cannot read"), "{error}");
    }
}
