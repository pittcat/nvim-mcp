//! Test-suite runner for sandbox experiments (R10-R13).
//!
//! Tests always run in a separate `nvim --headless` child process that shares
//! the sandbox's XDG environment, runtimepath and initialization arguments.
//! The outcome is derived from the process exit code and its output, never
//! from in-process state.

use std::path::PathBuf;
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
/// Pinned upstream `lua/mini/test.lua` checksum (mini.nvim commit
/// 40384662369322a4f7dfa9323f91e8b0b17b33f0).
pub const MINI_UPSTREAM_BLAKE3: &str =
    "d34743e60908a0ea1de461316ae739ea60bb1d01fb7a74c537ba5771e6379a9f";

/// Reject a simplified or modified mini.test stand-in on the real mini path.
pub fn verify_mini_upstream(path: &std::path::Path) -> Result<(), String> {
    let bytes = std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let actual = blake3::hash(&bytes).to_hex().to_string();
    if actual != MINI_UPSTREAM_BLAKE3 {
        return Err(format!(
            "mini.test at {} does not match the pinned upstream file (blake3 {actual})",
            path.display()
        ));
    }
    Ok(())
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
}

impl TestRunReport {
    pub fn status(&self) -> &'static str {
        if self.timed_out {
            "timeout"
        } else if self.failures.iter().any(|f| f.name == "process_exit")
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
        if c == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for next in chars.by_ref() {
                    if ('@'..='~').contains(&next) {
                        break;
                    }
                }
                continue;
            }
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
        if let Some(rest) = trimmed.strip_prefix("Total number of cases:") {
            if let Ok(value) = rest.trim().parse::<usize>() {
                total_cases = Some(value);
            }
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("Fails (") {
            if let Some(number) = rest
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

fn resolve_absolute_file(sandbox: &Sandbox, file: &str) -> Result<PathBuf, String> {
    if let Some(root) = sandbox.root_path() {
        let candidate = PathBuf::from(file);
        let candidate = if candidate.is_absolute() {
            candidate
        } else {
            root.join("work").join(&candidate)
        };
        if let Ok(resolved) = candidate.canonicalize()
            && resolved.is_file()
        {
            let root_canonical = root
                .canonicalize()
                .map_err(|e| format!("cannot resolve sandbox root: {e}"))?;
            if resolved.starts_with(&root_canonical) {
                return Ok(resolved);
            }
            for (_, plugin_root) in &sandbox.plugin_roots {
                if let Ok(plugin_canonical) = plugin_root.canonicalize()
                    && resolved.starts_with(&plugin_canonical)
                {
                    return Ok(resolved);
                }
            }
        }
        if !PathBuf::from(file).is_absolute() {
            for (_, plugin_root) in &sandbox.plugin_roots {
                let candidate = plugin_root.join(file);
                if let Ok(resolved) = candidate.canonicalize()
                    && resolved.is_file()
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
) -> Result<(), TestRunError> {
    if runner == TestRunner::Lua {
        return Ok(());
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
        let first = data
            .get("files")
            .and_then(Value::as_array)
            .and_then(|files| files.first())
            .and_then(Value::as_str)
            .ok_or_else(|| TestRunError::RunnerInvalid {
                runner: "mini".to_string(),
                detail: "runtimepath returned no mini.test file".to_string(),
            })?;
        verify_mini_upstream(std::path::Path::new(first)).map_err(|detail| {
            TestRunError::RunnerInvalid {
                runner: "mini".to_string(),
                detail,
            }
        })?;
    }
    Ok(())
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

/// Run a test file in a separate child process using the sandbox environment.
pub async fn run_tests(
    sandbox: &Sandbox,
    requested_runner: TestRunner,
    file: &str,
    timeout_ms: Option<u64>,
) -> Result<TestRunReport, TestRunError> {
    let resolved_file = resolve_absolute_file(sandbox, file)
        .map_err(|message| TestRunError::Invalid { message })?;
    let runner = resolve_runner(requested_runner, &resolved_file);
    let timeout_ms = timeout_ms
        .unwrap_or(DEFAULT_TEST_TIMEOUT_MS)
        .clamp(MIN_TEST_TIMEOUT_MS, MAX_TEST_TIMEOUT_MS);
    let timeout = Duration::from_millis(timeout_ms);

    ensure_runner_available(sandbox, runner, timeout.min(Duration::from_secs(5))).await?;

    let launch_command = match runner {
        TestRunner::Plenary => PLENARY_LAUNCH,
        TestRunner::Mini => MINI_LAUNCH,
        TestRunner::Lua | TestRunner::Auto => LUA_LAUNCH,
    };

    let work_dir = sandbox
        .root_path()
        .map(|root| root.join("work"))
        .ok_or_else(|| TestRunError::Execution {
            message: "the experiment directory is already removed".to_string(),
        })?;
    let mut command = Command::new(NVIM_BIN);
    command
        .args(&sandbox.test_args)
        .arg("-c")
        .arg(launch_command)
        .current_dir(&work_dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .env_remove("NVIM")
        .env_remove("NVIM_LISTEN_ADDRESS")
        .env_remove("NVIM_APPNAME")
        .env("NVIM_MCP_TEST_FILE", resolved_file.display().to_string());
    for (key, value) in &sandbox.envs {
        command.env(key, value);
    }

    let mut child = command.spawn().map_err(|e| TestRunError::Execution {
        message: format!("cannot start test process {NVIM_BIN}: {e}"),
    })?;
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

    let started = Instant::now();
    let wait_result = tokio::time::timeout(timeout, child.wait()).await;
    let (status, timed_out) = match wait_result {
        Ok(result) => (result.ok(), false),
        Err(_) => {
            let _ = child.kill().await;
            let status = child.wait().await.ok();
            (status, true)
        }
    };
    let _ = started;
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

    let combined = if stderr.trim().is_empty() {
        stdout.clone()
    } else {
        format!("{stdout}\n{stderr}")
    };
    let (mut counts, mut failures, parsed) = match runner {
        TestRunner::Plenary => parse_plenary(&combined),
        TestRunner::Mini => parse_mini(&combined),
        TestRunner::Lua | TestRunner::Auto => {
            let parsed = parse_lua(&stdout);
            if parsed.2 {
                parsed
            } else {
                parse_lua(&combined)
            }
        }
    };
    if parsed {
        reconcile_exit_code(exit_code, parsed, &mut counts, &mut failures);
    }

    let mut report = TestRunReport {
        requested_runner,
        runner,
        file: resolved_file.display().to_string(),
        exit_code,
        timed_out,
        timeout_ms,
        parsed,
        counts,
        failures,
        report_path: None,
        stdout_tail: tail_of(&stdout_bytes, RAW_TAIL_BYTES),
        stderr_tail: tail_of(&stderr_bytes, RAW_TAIL_BYTES),
    };

    // Save the complete report in the private directory so paging never loses
    // failure names or full output (KTD8).
    if let Some(root) = sandbox.root_path() {
        let reports_dir = root.join("test-reports");
        let saved = std::fs::create_dir_all(&reports_dir).and_then(|_| {
            let stamp = chrono::Utc::now().timestamp_millis();
            let path = reports_dir.join(format!("tests-{stamp}.json"));
            let full = json!({
                "collected_at": now_rfc3339(),
                "runner": report.runner.as_str(),
                "requested_runner": report.requested_runner.as_str(),
                "file": report.file,
                "exit_code": report.exit_code,
                "timed_out": report.timed_out,
                "timeout_ms": report.timeout_ms,
                "parsed": report.parsed,
                "counts": report.counts,
                "failures": report.failures,
                "stdout": stdout,
                "stderr": stderr,
            });
            std::fs::write(
                &path,
                serde_json::to_string_pretty(&full).unwrap_or_default(),
            )?;
            Ok(path)
        });
        if let Ok(path) = saved {
            report.report_path = Some(path.display().to_string());
        }
    }

    Ok(report)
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

    #[test]
    fn mini_upstream_fixture_matches_pinned_checksum_and_rejects_stub() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let upstream = root.join("src/testdata/debug/plugins/mini-test-upstream/lua/mini/test.lua");
        verify_mini_upstream(&upstream).expect("vendored upstream must match");
        let stub = root.join("src/testdata/debug/plugins/test-fixture/lua/mini/test.lua");
        let error = verify_mini_upstream(&stub).expect_err("stub must be rejected");
        assert!(error.contains("does not match"), "{error}");
    }
}
