//! Replaying operations in a sandbox and comparing results (R7, R8).
//!
//! A replay is a fixed list of steps executed against an experiment instance.
//! Every step has a deadline. The first step that fails, times out or errors
//! ends the run; later steps are not executed.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::sandbox::{ResolvedInput, Sandbox, SandboxError, SandboxSpec, UiBackend, resolve};
use super::tests::{TestRunRequest, TestRunner, TestScope, run_tests};
use super::{
    LUA_CONFIG, LUA_ENVIRONMENT, LUA_HIGHLIGHTS, LUA_LANGUAGE, LUA_OBSERVE, LUA_RELOAD,
    LUA_RUNTIME, bound_records, now_rfc3339, page_size,
};
use crate::neovim::client::NeovimClientTrait;
use crate::neovim::ui::grid::{FrameRegion, MAX_GRID_COLS, MAX_GRID_ROWS, TextAtError};
use crate::neovim::ui::history::{
    MAX_TEXT_BYTES, WaitCondition, WaitEvent, WaitTracker, parse_condition,
};
use crate::neovim::ui::{Frame, HistoryError};

/// Default deadline for one step.
pub const DEFAULT_STEP_TIMEOUT: Duration = Duration::from_secs(5);
/// Upper bound for one step deadline.
pub const MAX_STEP_TIMEOUT: Duration = Duration::from_secs(30);
/// Default deadline for a `wait` step.
pub const DEFAULT_WAIT_MS: u64 = 5_000;

/// Explicit setup call allowed for a controlled reload (KTD5).
#[derive(Debug, Clone, Deserialize, Serialize, schemars::JsonSchema)]
pub struct ReloadSetup {
    /// Module that exposes `setup()`
    pub module: String,
    /// Explicit config passed to `setup`; omit to call `setup()` without args
    #[serde(default)]
    pub config: Option<Value>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, schemars::JsonSchema)]
pub struct ReloadParams {
    #[serde(default)]
    pub plugin_dirs: Vec<String>,
    #[serde(default)]
    pub module_prefixes: Vec<String>,
    #[serde(default)]
    pub setup: Option<ReloadSetup>,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum KeyInputMode {
    /// Raw key sequence passed to `nvim_input` (default)
    #[default]
    Input,
    /// Keys run as `:normal! <keys>`
    Normal,
    /// Text inserted in insert mode (`i` ... `<Esc>`)
    Insert,
}

impl KeyInputMode {
    pub fn as_str(self) -> &'static str {
        match self {
            KeyInputMode::Input => "input",
            KeyInputMode::Normal => "normal",
            KeyInputMode::Insert => "insert",
        }
    }
}

#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Step {
    /// Open a file that lives in the experiment's private working directory.
    Open { path: String },
    /// Run a Lua chunk. The first returned value is reported.
    Lua {
        code: String,
        /// Directly submitted steps may request guarded dismissal of a
        /// confirmed hit-enter prompt; recorded drafts cannot carry it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        auto_dismiss: Option<bool>,
    },
    /// Run an Ex command.
    Command {
        command: String,
        /// Directly submitted steps may request guarded dismissal of a
        /// confirmed hit-enter prompt; recorded drafts cannot carry it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        auto_dismiss: Option<bool>,
    },
    /// Fire an autocommand event.
    Trigger {
        event: String,
        #[serde(default)]
        pattern: Option<String>,
        #[serde(default)]
        data: Option<Value>,
    },
    /// Wait until a Lua expression is truthy.
    Wait {
        condition: String,
        #[serde(default)]
        timeout_ms: Option<u64>,
    },
    /// Run one read-only probe.
    Query {
        probe: String,
        #[serde(default)]
        params: Value,
    },
    /// Clear plugin modules, re-run plugin scripts and optionally call setup.
    Reload {
        /// Plugin directories; empty uses every plugin of the experiment
        #[serde(default)]
        plugin_dirs: Vec<String>,
        #[serde(default)]
        module_prefixes: Vec<String>,
        #[serde(default)]
        setup: Option<ReloadSetup>,
    },
    /// Simulate key input (`input` via nvim_input, `normal`, or `insert`).
    Keys {
        keys: String,
        #[serde(default)]
        mode: KeyInputMode,
    },
    /// Run a test suite in a separate child process (R10-R12).
    Tests {
        #[serde(default)]
        runner: TestRunner,
        #[serde(default)]
        file: Option<String>,
        #[serde(default)]
        scope: Option<TestScope>,
        #[serde(default)]
        project_dir: Option<String>,
        #[serde(default)]
        case_id: Option<String>,
        #[serde(default)]
        line: Option<usize>,
        #[serde(default)]
        timeout_ms: Option<u64>,
        #[serde(default)]
        cursor: Option<usize>,
        #[serde(default)]
        limit: Option<usize>,
    },
    /// Take a screen grid snapshot (temporary sampling or persistent frame).
    Screen {
        #[serde(default)]
        width: Option<u16>,
        #[serde(default)]
        height: Option<u16>,
        /// Explicit frame reference; omit for the current frame.
        #[serde(default)]
        frame_id: Option<String>,
        /// Optional zero-based right-open rectangle to read.
        #[serde(default)]
        region: Option<Region>,
        /// Line cursor for fixed-frame pagination
        #[serde(default)]
        cursor: Option<usize>,
        /// Maximum lines per page
        #[serde(default, alias = "page_limit")]
        limit: Option<usize>,
        /// Maximum encoded text payload in bytes (default 256 KiB)
        #[serde(default)]
        max_bytes: Option<usize>,
    },
    /// Wait for a screen condition on complete frames (KTD4).
    ScreenWait {
        /// text_present, text_absent, next_refresh, changed or idle
        condition: String,
        #[serde(default)]
        text: Option<String>,
        /// Regular expression matched per line (mutually exclusive with text)
        #[serde(default)]
        pattern: Option<String>,
        /// Optional zero-based right-open rectangle to match inside.
        #[serde(default)]
        region: Option<Region>,
        /// Baseline frame for `changed`
        #[serde(
            default,
            alias = "base",
            alias = "base_frame_id",
            alias = "since_frame"
        )]
        since: Option<String>,
        #[serde(default)]
        timeout_ms: Option<u64>,
        #[serde(default)]
        idle_ms: Option<u64>,
    },
    /// Compare text, size, cursor and mode between two frames (R4).
    ScreenDiff {
        #[serde(default, alias = "base_frame", alias = "base_frame_id")]
        base: Option<String>,
        #[serde(default, alias = "target_frame", alias = "target_frame_id")]
        target: Option<String>,
    },
    /// Compose assertions over screen frames and current-page float geometry
    /// (R8, KTD6).
    ScreenAssert {
        #[serde(default, alias = "frame")]
        frame_id: Option<String>,
        #[serde(default)]
        path: Option<String>,
        #[serde(default)]
        op: Option<AssertOp>,
        #[serde(default, alias = "expected")]
        value: Option<Value>,
        #[serde(default)]
        text: Option<String>,
        /// Regular expression matched per line (mutually exclusive with text)
        #[serde(default)]
        pattern: Option<String>,
        /// Optional zero-based right-open rectangle to match or assert inside.
        #[serde(default)]
        region: Option<Region>,
        /// Literal continuous text starting at line/col (literal only)
        #[serde(default)]
        text_at: Option<String>,
        #[serde(default)]
        condition: Option<String>,
        #[serde(default)]
        line: Option<usize>,
        #[serde(default)]
        col: Option<usize>,
        #[serde(default)]
        mode: Option<String>,
        #[serde(default, alias = "cursor_row")]
        cursor_row: Option<u16>,
        #[serde(default, alias = "cursor_col")]
        cursor_col: Option<u16>,
        #[serde(default)]
        cursor: Option<Value>,
        #[serde(default, alias = "float", alias = "float_selector")]
        float_path: Option<String>,
        #[serde(default)]
        float_visible: Option<bool>,
        #[serde(default, alias = "win")]
        window: Option<i64>,
        #[serde(default)]
        count: Option<usize>,
        #[serde(default)]
        relative: Option<String>,
        #[serde(default)]
        anchor: Option<String>,
        #[serde(default)]
        row: Option<Value>,
        #[serde(default)]
        width: Option<u32>,
        #[serde(default)]
        height: Option<u32>,
        #[serde(default)]
        border: Option<Value>,
        #[serde(default)]
        message: Option<String>,
        /// Composite read-only probe result (for example complete) evaluated
        /// on the same stable frame boundary.
        #[serde(default)]
        query: Option<QuerySpec>,
    },
    /// Explicitly resize the persistent UI or managed terminal.
    Resize {
        #[serde(default)]
        width: Option<u16>,
        #[serde(default)]
        height: Option<u16>,
        #[serde(default)]
        cols: Option<u16>,
        #[serde(default)]
        rows: Option<u16>,
    },
    /// Compare a probe result or a Lua expression with an expected value.
    Assert {
        /// Probe to run; its `data` is the value under test.
        #[serde(default)]
        query: Option<QuerySpec>,
        /// Lua expression to evaluate instead of a probe.
        #[serde(default)]
        lua: Option<String>,
        /// Dotted path inside the value under test, for example `count`.
        #[serde(default)]
        path: Option<String>,
        op: AssertOp,
        #[serde(default)]
        value: Option<Value>,
        #[serde(default)]
        message: Option<String>,
    },
}

/// Zero-based right-open screen region.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, schemars::JsonSchema)]
pub struct Region {
    pub row: i64,
    pub col: i64,
    pub width: i64,
    pub height: i64,
}

impl Region {
    pub fn to_json(self) -> Value {
        json!({
            "row": self.row,
            "col": self.col,
            "width": self.width,
            "height": self.height,
        })
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, schemars::JsonSchema)]
pub struct QuerySpec {
    pub probe: String,
    #[serde(default)]
    pub params: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AssertOp {
    Eq,
    Ne,
    Gt,
    Ge,
    Lt,
    Le,
    Contains,
    Truthy,
    Falsy,
    Exists,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    Ok,
    /// An assertion did not hold.
    Failed,
    /// A wait was not satisfied in time, or a step exceeded its deadline.
    Timeout,
    /// The step itself could not be executed.
    Error,
}

impl StepStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            StepStatus::Ok => "ok",
            StepStatus::Failed => "failed",
            StepStatus::Timeout => "timeout",
            StepStatus::Error => "error",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct StepOutcome {
    pub index: usize,
    pub kind: &'static str,
    pub status: StepStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    pub duration_ms: u64,
}

impl StepOutcome {
    fn to_json(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct RunReport {
    pub steps: Vec<StepOutcome>,
    /// True when every step succeeded.
    pub completed: bool,
    /// Index of the step that ended the run early.
    pub failed_index: Option<usize>,
    pub messages: Vec<String>,
}

impl RunReport {
    pub fn to_json(&self) -> Value {
        json!({
            "completed": self.completed,
            "failed_index": self.failed_index,
            "steps": self.steps.iter().map(StepOutcome::to_json).collect::<Vec<_>>(),
            "messages": self.messages,
        })
    }

    /// Classification used by bisect trials. A failed assertion keeps its
    /// identity (step number, kind, message and observed/expected value), so
    /// two runs only count as the same failure when the same assertion failed.
    pub fn verdict(&self) -> Verdict {
        match self.failed_index {
            None => Verdict::Pass,
            Some(index) => match self.steps[index].status {
                StepStatus::Failed => {
                    let step = &self.steps[index];
                    let detail = json!({
                        "message": step.message,
                        "result": step.result,
                    });
                    Verdict::Fail(format!("step {index} ({}) {detail}", step.kind))
                }
                StepStatus::Timeout | StepStatus::Error => Verdict::Invalid(format!(
                    "step {index} ended with {}: {}",
                    self.steps[index].status.as_str(),
                    self.steps[index].message.clone().unwrap_or_default()
                )),
                StepStatus::Ok => Verdict::Invalid("inconsistent run report".to_string()),
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Pass,
    /// An assertion failed; the string identifies which assertion failed.
    Fail(String),
    /// The trial did not reach a verdict; it counts neither way.
    Invalid(String),
}

pub(crate) fn step_kind(step: &Step) -> &'static str {
    match step {
        Step::Open { .. } => "open",
        Step::Lua { .. } => "lua",
        Step::Command { .. } => "command",
        Step::Trigger { .. } => "trigger",
        Step::Wait { .. } => "wait",
        Step::Query { .. } => "query",
        Step::Reload { .. } => "reload",
        Step::Keys { .. } => "keys",
        Step::Tests { .. } => "tests",
        Step::Screen { .. } => "screen",
        Step::ScreenWait { .. } => "screen_wait",
        Step::ScreenDiff { .. } => "screen_diff",
        Step::ScreenAssert { .. } => "screen_assert",
        Step::Resize { .. } => "resize",
        Step::Assert { .. } => "assert",
    }
}

const OPEN_LUA: &str = r#"
local params = vim.json.decode(...)
local path = vim.fn.fnamemodify(params.path, ":p")
if vim.fn.filereadable(path) == 0 then
    return { error = { code = "not_found", message = "file not readable in the experiment: " .. path } }
end
vim.cmd("edit " .. vim.fn.fnameescape(path))
return { data = { path = path, filetype = vim.bo.filetype, line_count = vim.api.nvim_buf_line_count(0) } }
"#;

const LUA_STEP: &str = r#"
local params = vim.json.decode(...)
local function pack(...)
    local values = { ... }
    values.n = select('#', ...)
    return values
end
local chunk, err = loadstring(params.code)
if not chunk then
    return { error = { code = "syntax_error", message = tostring(err) } }
end
local results = pack(chunk())
return { data = { returned = results[1], count = results.n } }
"#;

const COMMAND_LUA: &str = r#"
local params = vim.json.decode(...)
vim.cmd(params.command)
return { data = { executed = true } }
"#;

const TRIGGER_LUA: &str = r#"
local params = vim.json.decode(...)
local opts = { pattern = params.pattern or "<buffer>", modeline = false }
if params.data ~= nil and params.data ~= vim.NIL then
    opts.data = params.data
end
vim.api.nvim_exec_autocmds(params.event, opts)
return { data = { event = params.event, pattern = opts.pattern } }
"#;

const WAIT_LUA: &str = r#"
local params = vim.json.decode(...)
local chunk, err = loadstring("return " .. params.condition)
if not chunk then
    return { error = { code = "syntax_error", message = tostring(err) } }
end
local last
local ok = vim.wait(params.timeout_ms, function()
    local success, value = pcall(chunk)
    if success then
        last = value
        return value ~= nil and value ~= false
    end
    last = "error: " .. tostring(value)
    return false
end, 10)
return { data = { satisfied = ok == true, last = last } }
"#;

const EXPR_LUA: &str = r#"
local params = vim.json.decode(...)
local chunk, err = loadstring("return " .. params.expression)
if not chunk then
    return { error = { code = "syntax_error", message = tostring(err) } }
end
local success, value = pcall(chunk)
if not success then
    return { error = { code = "expression_error", message = tostring(value) } }
end
return { data = { value = value } }
"#;

const MESSAGES_LUA: &str = r#"
local output = vim.api.nvim_exec2("messages", { output = true }).output or ""
return { data = { text = output } }
"#;

const KEYS_LUA: &str = r#"
local params = vim.json.decode(...)
local mode = params.mode or "input"
local keys = params.keys or ""
if keys == "" then
    return { error = { code = "invalid_keys", message = "keys must not be empty" } }
end
if mode == "input" then
    local ok, err = pcall(vim.api.nvim_input, keys)
    if not ok then
        return { error = { code = "invalid_keys", message = tostring(err) } }
    end
    vim.wait(0)
    return { data = { mode = "input", keys = keys, sent = keys } }
elseif mode == "normal" then
    local termcodes = vim.api.nvim_replace_termcodes(keys, true, false, true)
    local ok, err = pcall(vim.cmd, "normal! " .. termcodes)
    if not ok then
        return { error = { code = "invalid_keys", message = tostring(err) } }
    end
    vim.wait(0)
    return { data = { mode = "normal", keys = keys, sent = keys, command = "normal! " .. keys } }
elseif mode == "insert" then
    local escaped = keys:gsub("<", "<lt>")
    local seq = "i" .. escaped .. "<Esc>"
    local ok, err = pcall(vim.api.nvim_input, seq)
    if not ok then
        return { error = { code = "invalid_keys", message = tostring(err) } }
    end
    vim.wait(0)
    return { data = { mode = "insert", keys = keys, sent = seq } }
end
return { error = { code = "invalid_keys", message = "unknown key mode: " .. tostring(mode) } }
"#;

/// Timeout for one controlled reload call.
pub const RELOAD_TIMEOUT: Duration = Duration::from_secs(30);

fn is_key_base(name: &str) -> bool {
    matches!(
        name,
        "CR" | "Enter"
            | "Return"
            | "Esc"
            | "Escape"
            | "Tab"
            | "BS"
            | "Backspace"
            | "Del"
            | "Delete"
            | "Space"
            | "Bar"
            | "Bslash"
            | "lt"
            | "gt"
            | "Nop"
            | "Up"
            | "Down"
            | "Left"
            | "Right"
            | "Home"
            | "End"
            | "PageUp"
            | "PageDown"
            | "Insert"
            | "Help"
            | "Undo"
            | "CSI"
            | "x"
            | "X"
            | "NL"
            | "FF"
            | "Plug"
            | "Cmd"
            | "ScriptCmd"
            | "Leader"
            | "LocalLeader"
            | "M"
            | "A"
            | "C"
            | "S"
    ) || (name.len() >= 2
        && (name.starts_with('F') || name.starts_with('f'))
        && name[1..].chars().all(|c| c.is_ascii_digit())
        && name[1..]
            .parse::<u32>()
            .map(|n| (1..=37).contains(&n))
            .unwrap_or(false))
}

fn valid_key_token(token: &str) -> bool {
    if token.is_empty() {
        return false;
    }
    let mut rest = token;
    loop {
        if let Some(prefix) = rest.strip_prefix("C-").or_else(|| rest.strip_prefix("c-")) {
            rest = prefix;
        } else if let Some(prefix) = rest.strip_prefix("A-").or_else(|| rest.strip_prefix("a-")) {
            rest = prefix;
        } else if let Some(prefix) = rest.strip_prefix("M-").or_else(|| rest.strip_prefix("m-")) {
            rest = prefix;
        } else if let Some(prefix) = rest.strip_prefix("S-").or_else(|| rest.strip_prefix("s-")) {
            rest = prefix;
        } else if let Some(prefix) = rest.strip_prefix("D-").or_else(|| rest.strip_prefix("d-")) {
            rest = prefix;
        } else if let Some(prefix) = rest.strip_prefix("T-").or_else(|| rest.strip_prefix("t-")) {
            rest = prefix;
        } else {
            break;
        }
        if rest.is_empty() {
            return false;
        }
    }
    if rest.chars().count() == 1 {
        return true;
    }
    is_key_base(rest)
}

/// Reject unknown `<...>` key names instead of letting `nvim_input` silently
/// type them as literal text (R14).
pub fn validate_keys(keys: &str) -> Result<(), String> {
    if keys.is_empty() {
        return Err("keys must not be empty".to_string());
    }
    let mut rest = keys;
    while let Some(start) = rest.find('<') {
        let after = &rest[start + 1..];
        let Some(end) = after.find('>') else {
            break;
        };
        let token = &after[..end];
        if !token.is_empty() && !valid_key_token(token) {
            return Err(format!(
                "invalid key name '<{token}>' in key sequence '{keys}'"
            ));
        }
        rest = &after[end + 1..];
    }
    Ok(())
}

/// Probes that a `query` step or an assertion can run.
pub fn probe_source(probe: &str) -> Option<(&'static str, &'static str)> {
    Some(match probe {
        "keymap" => (LUA_CONFIG, "keymap"),
        "option" => (LUA_CONFIG, "option"),
        "autocmd" => (LUA_CONFIG, "autocmd"),
        "command" => (LUA_CONFIG, "command"),
        "runtime" => (LUA_RUNTIME, "runtime"),
        "plugin" => (LUA_RUNTIME, "plugin"),
        "lsp" => (LUA_LANGUAGE, "lsp"),
        "treesitter" => (LUA_LANGUAGE, "treesitter"),
        "highlight" => (LUA_HIGHLIGHTS, "highlight"),
        "messages" => (LUA_ENVIRONMENT, "messages"),
        "environment" => (LUA_ENVIRONMENT, "environment"),
        "window" => (LUA_OBSERVE, "window"),
        "floats" => (LUA_OBSERVE, "floats"),
        "complete" => (LUA_OBSERVE, "complete"),
        "extmarks" => (LUA_OBSERVE, "extmarks"),
        "statusline" => (LUA_OBSERVE, "statusline"),
        _ => return None,
    })
}

async fn run_probe_step(
    sandbox: &Sandbox,
    probe: &str,
    params: &Value,
    timeout: Duration,
) -> Result<Value, String> {
    let (lua, op) = probe_source(probe).ok_or_else(|| format!("unknown probe '{probe}'"))?;
    let mut request = params.clone();
    if !request.is_object() {
        request = json!({});
    }
    request["op"] = json!(op);
    let result = sandbox.eval(lua, &request, timeout).await?;
    if let Some(error) = result.get("error") {
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("probe failed");
        return Err(message.to_string());
    }
    Ok(result.get("data").cloned().unwrap_or(Value::Null))
}

/// Follow a dotted path, where numeric segments index arrays.
pub fn extract_path(value: &Value, path: &str) -> Option<Value> {
    let mut current = value.clone();
    for segment in path.split('.') {
        if segment.is_empty() {
            continue;
        }
        current = match &current {
            Value::Object(map) => map.get(segment)?.clone(),
            Value::Array(items) => items.get(segment.parse::<usize>().ok()?)?.clone(),
            _ => return None,
        };
    }
    Some(current)
}

fn as_number(value: &Value) -> Option<f64> {
    value.as_f64()
}

fn values_equal(left: &Value, right: &Value) -> bool {
    match (as_number(left), as_number(right)) {
        (Some(a), Some(b)) => a == b,
        _ => left == right,
    }
}

fn is_truthy(value: &Value) -> bool {
    !matches!(value, Value::Null | Value::Bool(false))
}

/// Evaluate one assertion operator.
pub fn compare(
    op: AssertOp,
    actual: Option<&Value>,
    expected: Option<&Value>,
) -> Result<(), String> {
    match op {
        AssertOp::Exists => match actual {
            Some(_) => Ok(()),
            None => Err("path does not exist".to_string()),
        },
        AssertOp::Truthy | AssertOp::Falsy => {
            let actual = actual.ok_or("path does not exist")?;
            let truthy = is_truthy(actual);
            if truthy == (op == AssertOp::Truthy) {
                Ok(())
            } else {
                Err(format!(
                    "value is {}",
                    if truthy { "truthy" } else { "falsy" }
                ))
            }
        }
        _ => {
            let actual = actual.ok_or("path does not exist")?;
            let expected = expected.ok_or("assertion requires a value")?;
            let holds = match op {
                AssertOp::Eq => values_equal(actual, expected),
                AssertOp::Ne => !values_equal(actual, expected),
                AssertOp::Gt | AssertOp::Ge | AssertOp::Lt | AssertOp::Le => {
                    let (a, b) = (
                        as_number(actual).ok_or("left side is not a number")?,
                        as_number(expected).ok_or("value is not a number")?,
                    );
                    match op {
                        AssertOp::Gt => a > b,
                        AssertOp::Ge => a >= b,
                        AssertOp::Lt => a < b,
                        AssertOp::Le => a <= b,
                        _ => unreachable!(),
                    }
                }
                AssertOp::Contains => match (actual, expected) {
                    (Value::String(text), Value::String(needle)) => text.contains(needle.as_str()),
                    (Value::Array(items), needle) => {
                        items.iter().any(|item| values_equal(item, needle))
                    }
                    (Value::Object(map), Value::String(key)) => map.contains_key(key.as_str()),
                    _ => return Err("contains needs a string, array or object".to_string()),
                },
                _ => unreachable!(),
            };
            if holds {
                Ok(())
            } else {
                Err(format!(
                    "{} did not hold: actual {}, expected {}",
                    serde_json::to_string(&op)
                        .unwrap_or_default()
                        .trim_matches('"'),
                    actual,
                    expected
                ))
            }
        }
    }
}

async fn messages_tail(sandbox: &Sandbox) -> Vec<String> {
    match sandbox
        .eval(MESSAGES_LUA, &json!({}), DEFAULT_STEP_TIMEOUT)
        .await
    {
        Ok(result) => result
            .get("data")
            .and_then(|data| data.get("text"))
            .and_then(Value::as_str)
            .map(|text| text.lines().rev().take(20).map(str::to_string).collect())
            .unwrap_or_default(),
        Err(_) => Vec::new(),
    }
}

async fn eval_step(
    sandbox: &Sandbox,
    lua: &str,
    params: Value,
    limit: Duration,
) -> Result<Value, String> {
    sandbox.eval(lua, &params, limit).await
}

fn resolve_reload_dirs(sandbox: &Sandbox, requested: &[String]) -> Result<Vec<String>, String> {
    if requested.is_empty() {
        return Ok(sandbox
            .plugin_roots
            .iter()
            .map(|(_, dir)| dir.display().to_string())
            .collect());
    }
    let mut out = Vec::new();
    for raw in requested {
        if let Some((_, dir)) = sandbox.plugin_roots.iter().find(|(label, _)| label == raw) {
            out.push(dir.display().to_string());
            continue;
        }
        let path = std::path::Path::new(raw);
        if let Ok(canonical) = path.canonicalize() {
            if let Some((_, dir)) = sandbox
                .plugin_roots
                .iter()
                .find(|(_, dir)| dir.canonicalize().ok().as_deref() == Some(canonical.as_path()))
            {
                out.push(dir.display().to_string());
                continue;
            }
            if let Some(root) = sandbox.root_path()
                && let Ok(root_canonical) = root.canonicalize()
                && canonical.starts_with(&root_canonical)
            {
                out.push(canonical.display().to_string());
                continue;
            }
            return Err(format!(
                "reload directory {raw} is outside the experiment's plugin directories"
            ));
        }
        // A missing directory is passed through so the Lua report records it
        // as skipped instead of failing the whole reload.
        out.push(raw.clone());
    }
    Ok(out)
}

/// Run the controlled reload Lua and return `{ reloaded, skipped, errors }`.
pub async fn reload_sandbox(sandbox: &Sandbox, params: &ReloadParams) -> Result<Value, String> {
    let plugin_dirs = resolve_reload_dirs(sandbox, &params.plugin_dirs)?;
    let request = json!({
        "plugin_dirs": plugin_dirs,
        "module_prefixes": params.module_prefixes,
        "setup": params.setup,
    });
    let value = sandbox.eval(LUA_RELOAD, &request, RELOAD_TIMEOUT).await?;
    probe_data(value).map_err(|(_, message)| message)
}

fn screen_dimensions(width: Option<u16>, height: Option<u16>, defaults: (u16, u16)) -> (u16, u16) {
    (width.unwrap_or(defaults.0), height.unwrap_or(defaults.1))
}

fn validate_frame_dimensions(width: u16, height: u16) -> Result<(), String> {
    if width == 0 || height == 0 {
        return Err(format!(
            "screen dimensions must be positive (got {width}x{height})"
        ));
    }
    if usize::from(width) > MAX_GRID_COLS || usize::from(height) > MAX_GRID_ROWS {
        return Err(format!(
            "screen dimensions {width}x{height} exceed {MAX_GRID_COLS}x{MAX_GRID_ROWS}"
        ));
    }
    Ok(())
}

fn history_failure(error: HistoryError) -> (StepStatus, String, Option<Value>) {
    let status = match error {
        HistoryError::DesyncRequired(_)
        | HistoryError::StaleGeneration(_)
        | HistoryError::NoFrame
        | HistoryError::Closed
        | HistoryError::FrameTooLarge { .. } => StepStatus::Error,
        _ => StepStatus::Error,
    };
    let evidence = json!({
        "error_type": error.code(),
        "message": error.message(),
        "resync_required": matches!(error, HistoryError::DesyncRequired(_) | HistoryError::StaleGeneration(_)),
    });
    (
        status,
        format!("{}: {}", error.code(), error.message()),
        Some(evidence),
    )
}

/// Capture one complete frame from a temporary UI attachment. Notifications are
/// subscribed before attaching; there is no fixed sleep. Redraw and detach
/// failures are reported as separate primary and cleanup evidence (T015).
async fn capture_temporary_screen(
    sandbox: &Sandbox,
    width: u16,
    height: u16,
    timeout: Duration,
) -> Result<(std::sync::Arc<Frame>, Value), (StepStatus, String, Option<Value>)> {
    validate_frame_dimensions(width, height).map_err(|message| {
        (
            StepStatus::Error,
            message.clone(),
            Some(json!({ "error_type": "invalid_dimensions", "message": message })),
        )
    })?;
    let client = sandbox.client();
    let mut receiver = client.subscribe_redraw().ok_or_else(|| {
        (
            StepStatus::Error,
            "redraw notification channel is not available".to_string(),
            Some(json!({ "error_type": "ui_channel_unavailable" })),
        )
    })?;
    let timeout = timeout.clamp(Duration::from_millis(100), MAX_STEP_TIMEOUT);
    let deadline = Instant::now() + timeout;
    let (generation, before_seq) = sandbox.ui.prepare_temporary_attach(width, height);
    let remaining = deadline.saturating_duration_since(Instant::now());
    match tokio::time::timeout(
        remaining.max(Duration::from_millis(50)),
        client.ui_attach(i64::from(width), i64::from(height)),
    )
    .await
    {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            sandbox.ui.invalidate_frame_store("ui attach failed");
            return Err((
                StepStatus::Error,
                format!("nvim_ui_attach failed: {error}"),
                Some(json!({
                    "error_type": "ui_attach_failed",
                    "message": error.to_string(),
                    "cleanup": { "attached": false },
                })),
            ));
        }
        Err(_) => {
            sandbox.ui.invalidate_frame_store("ui attach timed out");
            return Err((
                StepStatus::Timeout,
                format!(
                    "nvim_ui_attach did not return within {} ms",
                    timeout.as_millis()
                ),
                Some(json!({
                    "error_type": "ui_attach_timeout",
                    "cleanup": { "attached": false },
                })),
            ));
        }
    }

    // Trigger a redraw concurrently with reading notifications; the attach
    // itself usually flushes before this response arrives (T012).
    let redraw_client = client.clone();
    let redraw_budget = timeout.min(Duration::from_secs(2));
    let mut redraw_task = tokio::spawn(async move {
        redraw_client
            .execute_lua_bounded(
                "vim.cmd('redraw') return { data = { redrawn = true } }",
                vec![rmpv::Value::from("{}".to_string())],
                redraw_budget,
            )
            .await
    });
    let mut redraw_error: Option<String> = None;
    let mut redraw_finished = false;
    let mut captured: Option<std::sync::Arc<Frame>> = None;
    let mut stream_error: Option<String> = None;

    while captured.is_none() {
        if let Ok(frame) = sandbox.ui.latest()
            && frame.generation == generation
            && frame.seq > before_seq
            && frame.width == width
            && frame.height == height
        {
            captured = Some(frame);
            break;
        }
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let remaining = deadline.saturating_duration_since(now);
        tokio::select! {
            notification = receiver.recv() => {
                match notification {
                    Ok(notification) => {
                        if let Err(error) = sandbox.ui.apply_notification(&notification.args) {
                            stream_error = Some(format!(
                                "{}: {}",
                                error.code(),
                                error.message()
                            ));
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                        stream_error = Some(format!(
                            "redraw queue overflow: {skipped} notification batches were dropped; reattach required"
                        ));
                        break;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        stream_error = Some("redraw notification channel closed".to_string());
                        break;
                    }
                }
            }
            result = &mut redraw_task, if !redraw_finished => {
                redraw_finished = true;
                match result {
                    Ok(Ok(_)) => {}
                    Ok(Err(error)) => redraw_error = Some(error.to_string()),
                    Err(error) => redraw_error = Some(format!("redraw task failed: {error}")),
                }
            }
            _ = tokio::time::sleep(remaining.min(Duration::from_millis(5))) => {}
        }
    }
    // A frame can arrive at the same moment the redraw response does.
    if captured.is_none()
        && let Ok(frame) = sandbox.ui.latest()
        && frame.generation == generation
        && frame.seq > before_seq
        && frame.width == width
        && frame.height == height
    {
        captured = Some(frame);
    }
    if !redraw_task.is_finished() {
        redraw_task.abort();
    }

    // Detach regardless of the primary result so the UI list returns to its
    // previous state (T014).
    let detach_result = tokio::time::timeout(Duration::from_secs(2), client.ui_detach()).await;
    let detach_error = match detach_result {
        Ok(Ok(())) => None,
        Ok(Err(error)) => Some(error.to_string()),
        Err(_) => Some("nvim_ui_detach timed out".to_string()),
    };
    let cleanup = json!({
        "attached": true,
        "ui_detached": detach_error.is_none(),
        "detach_error": detach_error,
        "redraw_error": redraw_error,
    });

    if let Some(frame) = captured {
        return Ok((frame, cleanup));
    }
    if let Some(message) = stream_error {
        sandbox
            .ui
            .invalidate_frame_store(&format!("temporary UI stream failed: {message}"));
        return Err((
            StepStatus::Error,
            message.clone(),
            Some(json!({
                "error_type": "ui_stream_error",
                "message": message,
                "cleanup": cleanup,
            })),
        ));
    }
    sandbox
        .ui
        .invalidate_frame_store("temporary UI produced no complete frame before timeout");
    let primary = if let Some(error) = redraw_error {
        format!("redraw failed before any complete frame: {error}")
    } else {
        format!(
            "no complete {width}x{height} frame (flush) arrived within {} ms",
            timeout.as_millis()
        )
    };
    let status = if primary.starts_with("no complete") {
        StepStatus::Timeout
    } else {
        StepStatus::Error
    };
    let _ = generation;
    Err((
        status,
        primary.clone(),
        Some(json!({
            "error_type": if status == StepStatus::Timeout { "ui_frame_timeout" } else { "ui_redraw_failed" },
            "message": primary,
            "cleanup": cleanup,
            "resync_required": true,
        })),
    ))
}

async fn resize_persistent_screen(
    sandbox: &Sandbox,
    width: u16,
    height: u16,
    timeout: Duration,
) -> Result<std::sync::Arc<Frame>, (StepStatus, String, Option<Value>)> {
    validate_frame_dimensions(width, height).map_err(|message| {
        (
            StepStatus::Error,
            message.clone(),
            Some(json!({ "error_type": "invalid_dimensions", "message": message })),
        )
    })?;
    let client = sandbox.client();
    let current = sandbox.ui.latest().ok();
    let before_seq = current
        .as_ref()
        .map(|frame| frame.seq)
        .unwrap_or_else(|| sandbox.ui.store.lock().map(|s| s.last_seq()).unwrap_or(0));
    if let Some(frame) = current.as_ref()
        && frame.width == width
        && frame.height == height
    {
        return Ok(std::sync::Arc::clone(frame));
    }
    client
        .ui_try_resize(i64::from(width), i64::from(height))
        .await
        .map_err(|error| {
            (
                StepStatus::Error,
                format!("ui resize failed: {error}"),
                Some(json!({
                    "error_type": "ui_resize_failed",
                    "message": error.to_string(),
                    "actual": { "width": before_seq, "height": 0 },
                })),
            )
        })?;
    sandbox.ui.set_attached_size(width, height);
    let timeout = timeout.clamp(Duration::from_millis(100), MAX_STEP_TIMEOUT);
    match sandbox
        .ui
        .wait_for_frame(
            before_seq,
            Some(width),
            Some(height),
            Instant::now() + timeout,
        )
        .await
    {
        Ok(frame) => Ok(frame),
        Err(error) => {
            let actual = sandbox.ui.latest().ok().map(
                |frame| json!({ "width": frame.width, "height": frame.height, "seq": frame.seq }),
            );
            Err((
                StepStatus::Timeout,
                format!(
                    "no complete {width}x{height} frame arrived after resize within {} ms ({})",
                    timeout.as_millis(),
                    error.code()
                ),
                Some(json!({
                    "error_type": "ui_resize_timeout",
                    "message": error.code(),
                    "expected": { "width": width, "height": height },
                    "actual": actual,
                    "resync_required": true,
                })),
            ))
        }
    }
}

/// Reattach a persistent UI after its stream was invalidated by dropped or
/// malformed deltas (KTD3).
async fn ensure_persistent_readable(
    sandbox: &Sandbox,
    width: u16,
    height: u16,
    timeout: Duration,
) -> Result<std::sync::Arc<Frame>, (StepStatus, String, Option<Value>)> {
    let state = sandbox
        .ui
        .store
        .lock()
        .map(|store| store.state())
        .unwrap_or(crate::neovim::ui::history::UiState::Desynced);
    if state == crate::neovim::ui::history::UiState::Readable
        && let Ok(frame) = sandbox.ui.latest()
    {
        return Ok(frame);
    }
    let client = sandbox.client();
    let _ = client.ui_detach().await;
    let (_generation, before_seq) =
        sandbox
            .ui
            .prepare_attach(width, height, true, "reattach after desync");
    client
        .ui_attach(i64::from(width), i64::from(height))
        .await
        .map_err(|error| {
            (
                StepStatus::Error,
                format!("persistent UI reattach failed: {error}"),
                Some(json!({
                    "error_type": "ui_reattach_failed",
                    "message": error.to_string(),
                })),
            )
        })?;
    let timeout = timeout.clamp(Duration::from_millis(100), MAX_STEP_TIMEOUT);
    sandbox
        .ui
        .wait_for_frame(
            before_seq,
            Some(width),
            Some(height),
            Instant::now() + timeout,
        )
        .await
        .map_err(|error| {
            (
                StepStatus::Error,
                format!(
                    "persistent UI did not publish a new baseline frame ({})",
                    error.code()
                ),
                Some(json!({
                    "error_type": "ui_resync_failed",
                    "message": error.code(),
                    "resync_required": true,
                })),
            )
        })
}

async fn refresh_persistent_screen(
    sandbox: &Sandbox,
    timeout: Duration,
) -> Result<std::sync::Arc<Frame>, (StepStatus, String, Option<Value>)> {
    let client = sandbox.client();
    let before_seq = sandbox
        .ui
        .latest()
        .ok()
        .map(|frame| frame.seq)
        .unwrap_or_else(|| {
            sandbox
                .ui
                .store
                .lock()
                .map(|store| store.last_seq())
                .unwrap_or(0)
        });
    let timeout = timeout.clamp(Duration::from_millis(100), MAX_STEP_TIMEOUT);
    let deadline = Instant::now() + timeout;
    let eval_budget = timeout.min(Duration::from_secs(2));
    let eval_result = tokio::time::timeout(
        eval_budget,
        client.execute_lua_bounded(
            "vim.cmd('redraw!') return { data = { redrawn = true } }",
            vec![rmpv::Value::from("{}".to_string())],
            eval_budget,
        ),
    )
    .await;
    let redraw_error = match eval_result {
        Ok(Ok(_)) => None,
        Ok(Err(error)) => Some(error.to_string()),
        Err(_) => Some("redraw request timed out".to_string()),
    };
    match sandbox
        .ui
        .wait_for_frame(before_seq, None, None, deadline)
        .await
    {
        Ok(frame) => Ok(frame),
        Err(error) => {
            let status = if redraw_error.is_none() {
                StepStatus::Timeout
            } else {
                StepStatus::Error
            };
            let message = match &redraw_error {
                Some(error) => format!("persistent redraw failed: {error}"),
                None => format!(
                    "no complete frame arrived within {} ms ({})",
                    timeout.as_millis(),
                    error.code()
                ),
            };
            Err((
                status,
                message.clone(),
                Some(json!({
                    "error_type": "ui_refresh_failed",
                    "message": message,
                    "redraw_error": redraw_error,
                    "wait_error": error.code(),
                    "resync_required": true,
                })),
            ))
        }
    }
}

fn backend_refresh_basis(backend: UiBackend) -> &'static str {
    match backend {
        UiBackend::Temporary | UiBackend::Persistent => "flush",
        UiBackend::Pty => "parsed_output",
        UiBackend::Kitty => "observable_change",
    }
}

fn screen_page_for_frame(
    sandbox: &Sandbox,
    frame: &Frame,
    region: Option<Region>,
    cursor: usize,
    limit: Option<usize>,
    max_bytes: Option<usize>,
    index: usize,
) -> Result<Value, (StepStatus, String, Option<Value>)> {
    if let Some(region) = region {
        let validated =
            validate_region_for_frame(frame, Some(&region), index)?.expect("region validated");
        let mut page = frame.region_json(
            validated,
            cursor,
            limit,
            max_bytes.unwrap_or(MAX_TEXT_BYTES),
        );
        if let Some(map) = page.as_object_mut() {
            map.insert(
                "backend".to_string(),
                json!(sandbox.spec.ui_backend().as_str()),
            );
            map.insert(
                "refresh_basis".to_string(),
                json!(backend_refresh_basis(sandbox.spec.ui_backend())),
            );
        }
        Ok(page)
    } else {
        sandbox
            .ui
            .page(Some(&frame.frame_id), cursor, limit, max_bytes)
            .map_err(history_failure)
    }
}

fn augment_wait_evidence(
    sandbox: &Sandbox,
    index: usize,
    condition: &str,
    text: Option<&str>,
    pattern: Option<&str>,
    region: Option<&Region>,
    data: &mut Value,
) {
    let expected = if let Some(pattern) = pattern {
        json!({ "match": "pattern", "pattern": pattern })
    } else if let Some(text) = text {
        json!({ "match": "text", "text": text })
    } else {
        json!({ "condition": condition })
    };
    let frame_id = data
        .get("frame_id")
        .and_then(Value::as_str)
        .or_else(|| data.get("last_frame_id").and_then(Value::as_str))
        .map(str::to_string);
    let frame = frame_id
        .as_deref()
        .and_then(|frame_id| sandbox.ui.get(frame_id).ok());
    let excerpt = region_scoped_excerpt(frame.as_deref(), region);
    let excerpt_text = if frame.is_some() && !excerpt.is_null() {
        excerpt.get("text").cloned().unwrap_or(Value::Null)
    } else {
        Value::Null
    };
    let last_frame_id = data
        .get("last_frame")
        .and_then(|value| value.get("frame_id"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| frame_id.clone());
    if let Some(map) = data.as_object_mut() {
        map.insert("step".to_string(), json!(index));
        map.insert(
            "region".to_string(),
            region.map(|region| region.to_json()).unwrap_or(Value::Null),
        );
        map.insert(
            "position".to_string(),
            region.map(|region| region.to_json()).unwrap_or(Value::Null),
        );
        map.insert("expected".to_string(), expected);
        map.insert(
            "backend".to_string(),
            json!(sandbox.spec.ui_backend().as_str()),
        );
        map.insert("has_evidence".to_string(), json!(frame.is_some()));
        map.insert("excerpt".to_string(), excerpt);
        if !map.contains_key("actual") || map.get("actual").is_some_and(Value::is_null) {
            map.insert("actual".to_string(), excerpt_text);
        }
        if let Some(region) = region
            && let Some(last_id) = last_frame_id.as_deref()
            && let Ok(frame) = sandbox.ui.get(last_id)
        {
            map.insert(
                "last_frame".to_string(),
                region_scoped_summary(&frame, Some(region)),
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn persistent_screen_page(
    sandbox: &Sandbox,
    frame_id: Option<&str>,
    width: Option<u16>,
    height: Option<u16>,
    region: Option<Region>,
    cursor: usize,
    limit: Option<usize>,
    max_bytes: Option<usize>,
    index: usize,
    timeout: Duration,
) -> Result<Value, (StepStatus, String, Option<Value>)> {
    if let Some(frame_id) = frame_id {
        let frame = sandbox.ui.get(frame_id).map_err(history_failure)?;
        return screen_page_for_frame(sandbox, &frame, region, cursor, limit, max_bytes, index);
    }
    let (attached_w, attached_h) = sandbox.ui.attached_size();
    let (expected_w, expected_h) = screen_dimensions(width, height, (attached_w, attached_h));
    let frame = if width.is_some() || height.is_some() {
        if expected_w != attached_w || expected_h != attached_h {
            resize_persistent_screen(sandbox, expected_w, expected_h, timeout).await?
        } else {
            refresh_persistent_screen(sandbox, timeout).await?
        }
    } else {
        // Make sure a synchronously requested snapshot reflects the current
        // buffer state even if a previous step's scheduled redraw is pending.
        let _ = ensure_persistent_readable(sandbox, attached_w, attached_h, timeout).await?;
        refresh_persistent_screen(sandbox, timeout).await?
    };
    screen_page_for_frame(sandbox, &frame, region, cursor, limit, max_bytes, index)
}

fn terminal_capability_error(
    backend: UiBackend,
    capability: &str,
    message: impl Into<String>,
) -> (StepStatus, String, Option<Value>) {
    let message = message.into();
    let evidence = json!({
        "error_type": "unsupported_capability",
        "capability": capability,
        "message": message,
        "backend": backend.as_str(),
        "source": "declared",
    });
    (StepStatus::Error, message, Some(evidence))
}

fn terminal_source_error(
    message: impl Into<String>,
    gone: bool,
    last_frame: Option<&Frame>,
) -> (StepStatus, String, Option<Value>) {
    let message = message.into();
    let evidence = json!({
        "error_type": if gone { "source_lost" } else { "terminal_read_failed" },
        "source_lost": gone,
        "resync_required": true,
        "message": message,
        "last_frame": last_frame.map(Frame::summary_json),
        "last_frame_id": last_frame.map(|frame| frame.frame_id.clone()),
    });
    (StepStatus::Error, message, Some(evidence))
}

fn terminal_error_is_gone(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("identity changed")
        || lower.contains("closed")
        || lower.contains("rebuilt")
        || lower.contains("is gone")
        || lower.contains("invalid")
}

async fn sync_terminal_frame(
    sandbox: &Sandbox,
    timeout: Duration,
) -> Result<Arc<Frame>, (StepStatus, String, Option<Value>)> {
    let terminal = sandbox.terminal().ok_or_else(|| {
        terminal_capability_error(
            sandbox.spec.ui_backend(),
            "terminal_frames",
            "this experiment does not have a managed terminal backend",
        )
    })?;
    if terminal.is_exited() {
        let message = "managed terminal window or process is gone".to_string();
        sandbox.ui.mark_source_lost(message.clone());
        return Err(terminal_source_error(
            message,
            true,
            sandbox.ui.latest().ok().as_deref(),
        ));
    }
    match terminal.sync_frame(&sandbox.ui, false, timeout).await {
        Ok(frame) => Ok(frame),
        Err(message) => {
            let gone = terminal_error_is_gone(&message);
            if gone {
                sandbox.ui.mark_source_lost(message.clone());
            }
            Err(terminal_source_error(
                message,
                gone,
                sandbox.ui.latest().ok().as_deref(),
            ))
        }
    }
}

fn terminal_refresh_basis(
    terminal: &super::terminal::TerminalHandle,
    condition: WaitCondition,
) -> &'static str {
    if terminal.is_kitty() {
        match condition {
            WaitCondition::NextRefresh => "observable_change",
            _ => "observable_change",
        }
    } else {
        match condition {
            WaitCondition::NextRefresh => "parsed_output",
            _ => "observed_output",
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn terminal_screen_page(
    sandbox: &Sandbox,
    frame_id: Option<&str>,
    width: Option<u16>,
    height: Option<u16>,
    region: Option<Region>,
    cursor: usize,
    limit: Option<usize>,
    max_bytes: Option<usize>,
    index: usize,
    timeout: Duration,
) -> Result<Value, (StepStatus, String, Option<Value>)> {
    let backend = sandbox.spec.ui_backend();
    if width.is_some() || height.is_some() {
        return Err(terminal_capability_error(
            backend,
            "screen_size",
            "screen step cannot resize a managed terminal; use the resize step",
        ));
    }
    if let Some(frame_id) = frame_id {
        let frame = sandbox.ui.get(frame_id).map_err(history_failure)?;
        return screen_page_for_frame(sandbox, &frame, region, cursor, limit, max_bytes, index);
    }
    let frame = sync_terminal_frame(sandbox, timeout).await?;
    let mut page = screen_page_for_frame(sandbox, &frame, region, cursor, limit, max_bytes, index)?;
    if let Some(map) = page.as_object_mut() {
        map.insert("backend".to_string(), json!(backend.as_str()));
        map.insert(
            "refresh_basis".to_string(),
            json!(terminal_refresh_basis(
                &sandbox.terminal().expect("terminal checked by sync"),
                WaitCondition::Changed,
            )),
        );
    }
    Ok(page)
}

fn terminal_wait_evidence(
    mut data: Value,
    condition: WaitCondition,
    condition_raw: &str,
    wait_ms: u64,
    idle: u64,
    text: Option<&str>,
) -> Value {
    if let Some(map) = data.as_object_mut() {
        map.insert("condition".to_string(), json!(condition.as_str()));
        map.insert("condition_input".to_string(), json!(condition_raw));
        map.insert("timeout_ms".to_string(), json!(wait_ms));
        map.insert("idle_ms".to_string(), json!(idle));
        map.insert("text".to_string(), json!(text));
    }
    data
}

#[allow(clippy::too_many_arguments)]
async fn terminal_wait_step(
    sandbox: &Sandbox,
    index: usize,
    condition_raw: &str,
    text: Option<&str>,
    pattern: Option<&str>,
    region: Option<Region>,
    since: Option<&str>,
    timeout_ms: Option<u64>,
    idle_ms: Option<u64>,
) -> Result<Value, (StepStatus, String, Option<Value>)> {
    let Some(condition) = parse_condition(condition_raw) else {
        let message = format!("unknown screen wait condition: {condition_raw}");
        let evidence = json!({
            "error_type": "invalid_condition",
            "message": message,
            "condition": condition_raw,
            "step": index,
        });
        return Err((StepStatus::Error, message, Some(evidence)));
    };
    validate_region_static(region.as_ref(), index)?;
    let matcher = validate_match_arguments(index, text, pattern)?;
    let wants_text = matches!(
        condition,
        WaitCondition::TextPresent | WaitCondition::TextAbsent
    );
    if wants_text && matcher.is_none() {
        let message = "text or pattern is required for a text wait condition".to_string();
        let mut evidence = HistoryError::EmptyText.to_json();
        if let Some(map) = evidence.as_object_mut() {
            map.insert("step".to_string(), json!(index));
            map.insert("message".to_string(), json!(message));
        }
        return Err((StepStatus::Error, message, Some(evidence)));
    }
    if !wants_text && pattern.is_some() {
        return Err(invalid_match_evidence(
            index,
            "invalid_params",
            "pattern is only valid with text_present or text_absent waits",
            json!({ "condition": condition_raw }),
        ));
    }
    let terminal = sandbox.terminal().ok_or_else(|| {
        terminal_capability_error(
            sandbox.spec.ui_backend(),
            "terminal_frames",
            "this experiment does not have a managed terminal backend",
        )
    })?;
    let backend = sandbox.spec.ui_backend();
    let since_frame = match since {
        Some(frame_id) => Some(sandbox.ui.get(frame_id).map_err(history_failure)?),
        None => None,
    };
    let wait_ms = timeout_ms
        .unwrap_or(DEFAULT_WAIT_MS)
        .min(MAX_STEP_TIMEOUT.as_millis() as u64)
        .max(1);
    let idle = idle_ms.unwrap_or(if condition == WaitCondition::Idle {
        wait_ms.min(250)
    } else {
        0
    });
    let effective_condition = if terminal.is_kitty() && condition == WaitCondition::NextRefresh {
        WaitCondition::Changed
    } else {
        condition
    };
    let refresh_basis = terminal_refresh_basis(&terminal, condition);
    let initial =
        match sync_terminal_frame(sandbox, Duration::from_millis(wait_ms.clamp(100, 5000))).await {
            Ok(frame) => frame,
            Err((status, message, result)) => {
                let result = result.map(|data| {
                    let mut data =
                        terminal_wait_evidence(data, condition, condition_raw, wait_ms, idle, text);
                    if let Some(map) = data.as_object_mut() {
                        map.entry("matched".to_string())
                            .or_insert_with(|| json!(false));
                        map.insert(
                            "backend".to_string(),
                            json!(sandbox.spec.ui_backend().as_str()),
                        );
                        map.insert("refresh_basis".to_string(), json!(refresh_basis));
                    }
                    data
                });
                return Err((status, message, result));
            }
        };
    let _validated_region = validate_region_for_frame(&initial, region.as_ref(), index)?;
    let generation = initial.generation;
    let started = Instant::now();
    let mut tracker = if wants_text {
        let matcher = matcher.clone().expect("checked above");
        let region_spec = region;
        let predicate = Arc::new(move |frame: &Frame| {
            let frame_region = match region_spec {
                Some(spec) => {
                    match frame.validate_region(spec.row, spec.col, spec.width, spec.height) {
                        Ok(validated) => Some(validated),
                        Err(_) => return false,
                    }
                }
                None => None,
            };
            let lines = region_lines_for(frame, frame_region);
            lines.iter().any(|line| matcher.matches_line(line))
        });
        WaitTracker::new_with_matcher(effective_condition, wait_ms, idle, 0, generation, predicate)
    } else {
        WaitTracker::new(effective_condition, None, wait_ms, idle, 0, generation)
            .map_err(|error| (StepStatus::Error, error.message(), Some(error.to_json())))?
    };
    if let Some(event) = tracker.arm(Some(Arc::clone(&initial)), since_frame, 0)
        && !matches!(event, WaitEvent::Continue)
    {
        return terminal_wait_event(
            event,
            condition,
            condition_raw,
            wait_ms,
            idle,
            text,
            backend,
            refresh_basis,
        );
    }
    let mut last_seq = initial.seq;
    let mut revision = sandbox.ui.subscribe_revision();
    let mut cancel = sandbox.ui.subscribe_cancel();
    let deadline = Instant::now() + Duration::from_millis(wait_ms);
    let mut next_sample = Instant::now() + Duration::from_millis(50);
    loop {
        if *cancel.borrow() || sandbox.ui.is_cancelled() {
            return Err(terminal_wait_failure(
                WaitEvent::Cancelled {
                    condition,
                    last_frame: Some(Arc::clone(&initial)),
                },
                condition,
                condition_raw,
                wait_ms,
                idle,
                text,
                backend,
                refresh_basis,
            ));
        }
        if terminal.is_exited() || sandbox.ui.source_lost_reason().is_some() {
            let reason = sandbox
                .ui
                .source_lost_reason()
                .unwrap_or_else(|| "managed terminal window or process is gone".to_string());
            return Err(terminal_wait_failure(
                WaitEvent::SourceLost {
                    condition,
                    last_frame: sandbox.ui.latest().ok(),
                    reason,
                },
                condition,
                condition_raw,
                wait_ms,
                idle,
                text,
                backend,
                refresh_basis,
            ));
        }
        let elapsed_ms = started.elapsed().as_millis() as u64;
        let frames = {
            let store = sandbox
                .ui
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if store.generation() != generation {
                drop(store);
                return Err(terminal_wait_failure(
                    WaitEvent::ResyncRequired {
                        condition,
                        last_frame: sandbox.ui.latest().ok(),
                        reason: "target generation changed while waiting".to_string(),
                    },
                    condition,
                    condition_raw,
                    wait_ms,
                    idle,
                    text,
                    backend,
                    refresh_basis,
                ));
            }
            store.frames_after(generation, last_seq)
        };
        for frame in frames {
            if *cancel.borrow() || sandbox.ui.is_cancelled() {
                return Err(terminal_wait_failure(
                    WaitEvent::Cancelled {
                        condition,
                        last_frame: Some(frame),
                    },
                    condition,
                    condition_raw,
                    wait_ms,
                    idle,
                    text,
                    backend,
                    refresh_basis,
                ));
            }
            last_seq = last_seq.max(frame.seq);
            match tracker.on_frame(frame, elapsed_ms) {
                WaitEvent::Continue => {}
                other => {
                    if *cancel.borrow() || sandbox.ui.is_cancelled() {
                        return Err(terminal_wait_failure(
                            WaitEvent::Cancelled {
                                condition,
                                last_frame: tracker.last_frame().cloned(),
                            },
                            condition,
                            condition_raw,
                            wait_ms,
                            idle,
                            text,
                            backend,
                            refresh_basis,
                        ));
                    }
                    match other {
                        WaitEvent::Matched { frame, elapsed_ms } => {
                            return terminal_wait_event(
                                WaitEvent::Matched { frame, elapsed_ms },
                                condition,
                                condition_raw,
                                wait_ms,
                                idle,
                                text,
                                backend,
                                refresh_basis,
                            );
                        }
                        other => {
                            return Err(terminal_wait_failure(
                                other,
                                condition,
                                condition_raw,
                                wait_ms,
                                idle,
                                text,
                                backend,
                                refresh_basis,
                            ));
                        }
                    }
                }
            }
        }
        match tracker.on_tick(elapsed_ms) {
            WaitEvent::Continue => {}
            WaitEvent::Timeout { .. } => {
                return Err(terminal_wait_failure(
                    WaitEvent::Timeout {
                        condition,
                        elapsed_ms,
                        last_frame: tracker.last_frame().cloned(),
                    },
                    condition,
                    condition_raw,
                    wait_ms,
                    idle,
                    text,
                    backend,
                    refresh_basis,
                ));
            }
            WaitEvent::Matched { frame, elapsed_ms } => {
                return terminal_wait_event(
                    WaitEvent::Matched { frame, elapsed_ms },
                    condition,
                    condition_raw,
                    wait_ms,
                    idle,
                    text,
                    backend,
                    refresh_basis,
                );
            }
            other => {
                return Err(terminal_wait_failure(
                    other,
                    condition,
                    condition_raw,
                    wait_ms,
                    idle,
                    text,
                    backend,
                    refresh_basis,
                ));
            }
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(terminal_wait_failure(
                WaitEvent::Timeout {
                    condition,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    last_frame: tracker.last_frame().cloned(),
                },
                condition,
                condition_raw,
                wait_ms,
                idle,
                text,
                backend,
                refresh_basis,
            ));
        }
        if now >= next_sample {
            if terminal.is_exited() {
                let reason = "managed terminal window or process is gone".to_string();
                sandbox.ui.mark_source_lost(reason.clone());
                return Err(terminal_wait_failure(
                    WaitEvent::SourceLost {
                        condition,
                        last_frame: tracker.last_frame().cloned(),
                        reason,
                    },
                    condition,
                    condition_raw,
                    wait_ms,
                    idle,
                    text,
                    backend,
                    refresh_basis,
                ));
            }
            let remaining = deadline.saturating_duration_since(now);
            if let Err(message) = terminal
                .sync_frame(
                    &sandbox.ui,
                    false,
                    remaining
                        .min(Duration::from_millis(500))
                        .max(Duration::from_millis(10)),
                )
                .await
            {
                let gone = terminal_error_is_gone(&message);
                if gone {
                    sandbox.ui.mark_source_lost(message.clone());
                }
                return Err(terminal_wait_failure(
                    WaitEvent::SourceLost {
                        condition,
                        last_frame: tracker.last_frame().cloned(),
                        reason: message,
                    },
                    condition,
                    condition_raw,
                    wait_ms,
                    idle,
                    text,
                    backend,
                    refresh_basis,
                ));
            }
            next_sample = Instant::now() + Duration::from_millis(50);
        }
        let sleep = Duration::from_millis(5);
        tokio::select! {
            _ = tokio::time::sleep(sleep) => {}
            changed = revision.changed() => {
                if changed.is_err() {
                    return Err(terminal_wait_failure(
                        WaitEvent::Cancelled {
                            condition,
                            last_frame: tracker.last_frame().cloned(),
                        },
                        condition,
                        condition_raw,
                        wait_ms,
                        idle,
                        text,
                        backend,
                        refresh_basis,
                    ));
                }
            }
            changed = cancel.changed() => {
                if changed.is_err() || *cancel.borrow() {
                    return Err(terminal_wait_failure(
                        WaitEvent::Cancelled {
                            condition,
                            last_frame: tracker.last_frame().cloned(),
                        },
                        condition,
                        condition_raw,
                        wait_ms,
                        idle,
                        text,
                        backend,
                        refresh_basis,
                    ));
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn terminal_wait_event(
    event: WaitEvent,
    condition: WaitCondition,
    condition_raw: &str,
    wait_ms: u64,
    idle: u64,
    text: Option<&str>,
    backend: UiBackend,
    refresh_basis: &'static str,
) -> Result<Value, (StepStatus, String, Option<Value>)> {
    match event {
        WaitEvent::Matched { frame, elapsed_ms } => {
            let page = frame.page_json(0, None, MAX_TEXT_BYTES, None);
            Ok(terminal_wait_evidence(
                json!({
                    "matched": true,
                    "matched_frame": page,
                    "matched_frame_id": frame.frame_id,
                    "frame_id": frame.frame_id,
                    "seq": frame.seq,
                    "elapsed_ms": elapsed_ms,
                    "source": frame.source,
                    "backend": backend.as_str(),
                    "columns_source": frame.columns_source,
                    "cursor_available": frame.cursor_available,
                    "refresh_basis": refresh_basis,
                }),
                condition,
                condition_raw,
                wait_ms,
                idle,
                text,
            ))
        }
        other => Err(terminal_wait_failure(
            other,
            condition,
            condition_raw,
            wait_ms,
            idle,
            text,
            backend,
            refresh_basis,
        )),
    }
}

#[allow(clippy::too_many_arguments)]
fn terminal_wait_failure(
    event: WaitEvent,
    condition: WaitCondition,
    condition_raw: &str,
    wait_ms: u64,
    idle: u64,
    text: Option<&str>,
    backend: UiBackend,
    refresh_basis: &'static str,
) -> (StepStatus, String, Option<Value>) {
    match event {
        WaitEvent::Timeout {
            condition: timed_out,
            elapsed_ms,
            last_frame,
        } => {
            let data = terminal_wait_evidence(
                json!({
                    "matched": false,
                    "error_type": "wait_timeout",
                    "matched_frame": Value::Null,
                    "condition": timed_out.as_str(),
                    "elapsed_ms": elapsed_ms,
                    "last_frame": last_frame.as_ref().map(|frame| frame.summary_json()),
                    "last_frame_id": last_frame.as_ref().map(|frame| frame.frame_id.clone()),
                    "resync_required": false,
                    "source": last_frame.as_ref().map(|frame| frame.source.clone()),
                    "backend": backend.as_str(),
                    "refresh_basis": refresh_basis,
                    "has_evidence": last_frame.is_some(),
                }),
                condition,
                condition_raw,
                wait_ms,
                idle,
                text,
            );
            (
                StepStatus::Timeout,
                format!(
                    "screen wait for {} was not satisfied within {wait_ms} ms (elapsed {elapsed_ms} ms)",
                    timed_out.as_str()
                ),
                Some(data),
            )
        }
        WaitEvent::ResyncRequired {
            condition: current,
            last_frame,
            reason,
        } => {
            let data = terminal_wait_evidence(
                json!({
                    "matched": false,
                    "condition": current.as_str(),
                    "error_type": "resync_required",
                    "resync_required": true,
                    "reason": reason,
                    "last_frame": last_frame.as_ref().map(|frame| frame.summary_json()),
                    "last_frame_id": last_frame.as_ref().map(|frame| frame.frame_id.clone()),
                    "backend": backend.as_str(),
                    "refresh_basis": refresh_basis,
                }),
                condition,
                condition_raw,
                wait_ms,
                idle,
                text,
            );
            (
                StepStatus::Error,
                format!("screen wait lost synchronisation: {reason}"),
                Some(data),
            )
        }
        WaitEvent::SourceLost {
            condition: current,
            last_frame,
            reason,
        } => {
            let data = terminal_wait_evidence(
                json!({
                    "matched": false,
                    "condition": current.as_str(),
                    "error_type": "source_lost",
                    "source_lost": true,
                    "resync_required": true,
                    "reason": reason,
                    "last_frame": last_frame.as_ref().map(|frame| frame.summary_json()),
                    "last_frame_id": last_frame.as_ref().map(|frame| frame.frame_id.clone()),
                    "backend": backend.as_str(),
                    "refresh_basis": refresh_basis,
                }),
                condition,
                condition_raw,
                wait_ms,
                idle,
                text,
            );
            (
                StepStatus::Error,
                format!("screen wait source was lost: {reason}"),
                Some(data),
            )
        }
        WaitEvent::Cancelled {
            condition: current,
            last_frame,
        } => {
            let data = terminal_wait_evidence(
                json!({
                    "matched": false,
                    "condition": current.as_str(),
                    "error_type": "cancelled",
                    "cancelled": true,
                    "last_frame": last_frame.as_ref().map(|frame| frame.summary_json()),
                    "last_frame_id": last_frame.as_ref().map(|frame| frame.frame_id.clone()),
                    "backend": backend.as_str(),
                    "refresh_basis": refresh_basis,
                }),
                condition,
                condition_raw,
                wait_ms,
                idle,
                text,
            );
            (
                StepStatus::Error,
                "screen wait was cancelled".to_string(),
                Some(data),
            )
        }
        WaitEvent::Continue => (
            StepStatus::Error,
            "wait ended without a terminal state".to_string(),
            Some(terminal_wait_evidence(
                json!({ "error_type": "incomplete_wait" }),
                condition,
                condition_raw,
                wait_ms,
                idle,
                text,
            )),
        ),
        WaitEvent::Error(error) => {
            let data = json!({
                "error_type": error.code(),
                "message": error.message(),
            });
            (StepStatus::Error, error.message(), Some(data))
        }
        WaitEvent::Matched { .. } => (
            StepStatus::Error,
            "unexpected matched event in failure path".to_string(),
            Some(json!({ "error_type": "incomplete_wait" })),
        ),
    }
}

/// Maximum regular expression pattern size accepted by screen waits/asserts.
pub const MAX_PATTERN_BYTES: usize = 4096;
/// Maximum compiled regex size accepted by screen waits/asserts.
pub const MAX_COMPILED_PATTERN_BYTES: usize = 1024 * 1024;
/// Failure excerpt line limit.
pub const MAX_EXCERPT_LINES: usize = 5;
/// Failure excerpt byte limit.
pub const MAX_EXCERPT_BYTES: usize = 4096;

#[derive(Clone)]
enum TextMatcher {
    Literal(String),
    Regex(regex::Regex),
}

impl TextMatcher {
    fn matches_line(&self, line: &str) -> bool {
        match self {
            TextMatcher::Literal(text) => line.contains(text),
            TextMatcher::Regex(regex) => regex.is_match(line),
        }
    }

    fn describe(&self) -> Value {
        match self {
            TextMatcher::Literal(text) => json!({ "match": "text", "text": text }),
            TextMatcher::Regex(regex) => {
                json!({ "match": "pattern", "pattern": regex.as_str() })
            }
        }
    }
}

fn invalid_match_evidence(
    index: usize,
    error_type: &str,
    message: impl Into<String>,
    extra: Value,
) -> (StepStatus, String, Option<Value>) {
    let message = message.into();
    let mut evidence = json!({
        "error_type": error_type,
        "message": message,
        "step": index,
    });
    if let (Some(map), Some(extra)) = (evidence.as_object_mut(), extra.as_object()) {
        for (key, value) in extra {
            map.insert(key.clone(), value.clone());
        }
    }
    (StepStatus::Error, message, Some(evidence))
}

fn compile_pattern(
    pattern: &str,
    index: usize,
) -> Result<regex::Regex, (StepStatus, String, Option<Value>)> {
    if pattern.len() > MAX_PATTERN_BYTES {
        let message = format!(
            "regular expression pattern is {} bytes, exceeding the {MAX_PATTERN_BYTES} byte limit",
            pattern.len()
        );
        return Err(invalid_match_evidence(
            index,
            "pattern_too_large",
            message,
            json!({
                "pattern_bytes": pattern.len(),
                "limit_bytes": MAX_PATTERN_BYTES,
            }),
        ));
    }
    match regex::RegexBuilder::new(pattern)
        .size_limit(MAX_COMPILED_PATTERN_BYTES)
        .build()
    {
        Ok(regex) => Ok(regex),
        Err(error) => {
            let lower = error.to_string().to_ascii_lowercase();
            if lower.contains("size limit") || lower.contains("exceeded") {
                let message = format!(
                    "compiled regular expression exceeds the {MAX_COMPILED_PATTERN_BYTES} byte limit: {error}"
                );
                Err(invalid_match_evidence(
                    index,
                    "pattern_budget_exceeded",
                    message,
                    json!({ "limit_bytes": MAX_COMPILED_PATTERN_BYTES }),
                ))
            } else {
                let message = format!("invalid regular expression pattern: {error}");
                Err(invalid_match_evidence(
                    index,
                    "invalid_pattern",
                    message,
                    json!({ "pattern": pattern }),
                ))
            }
        }
    }
}

fn validate_match_arguments(
    index: usize,
    text: Option<&str>,
    pattern: Option<&str>,
) -> Result<Option<TextMatcher>, (StepStatus, String, Option<Value>)> {
    if text.is_some() && pattern.is_some() {
        return Err(invalid_match_evidence(
            index,
            "invalid_params",
            "text and pattern are mutually exclusive",
            json!({ "match_error": "conflicting_match_args" }),
        ));
    }
    if let Some(pattern) = pattern {
        let regex = compile_pattern(pattern, index)?;
        return Ok(Some(TextMatcher::Regex(regex)));
    }
    if let Some(text) = text {
        if text.is_empty() {
            let error = HistoryError::EmptyText;
            return Err((StepStatus::Error, error.message(), Some(error.to_json())));
        }
        return Ok(Some(TextMatcher::Literal(text.to_string())));
    }
    Ok(None)
}

fn validate_region_static(
    region: Option<&Region>,
    index: usize,
) -> Result<(), (StepStatus, String, Option<Value>)> {
    let Some(region) = region else {
        return Ok(());
    };
    if region.width <= 0 || region.height <= 0 {
        let message = format!(
            "region width and height must be positive (got {}x{})",
            region.width, region.height
        );
        return Err(invalid_match_evidence(
            index,
            "invalid_region",
            message,
            json!({ "region": region.to_json() }),
        ));
    }
    if region.row < 0 || region.col < 0 {
        let message = format!(
            "region row and col must be non-negative (got row {}, col {})",
            region.row, region.col
        );
        return Err(invalid_match_evidence(
            index,
            "region_out_of_bounds",
            message,
            json!({ "region": region.to_json() }),
        ));
    }
    Ok(())
}

fn validate_region_for_frame(
    frame: &Frame,
    region: Option<&Region>,
    index: usize,
) -> Result<Option<FrameRegion>, (StepStatus, String, Option<Value>)> {
    let Some(region) = region else {
        return Ok(None);
    };
    match frame.validate_region(region.row, region.col, region.width, region.height) {
        Ok(validated) => Ok(Some(validated)),
        Err(error) => {
            let message = format!("{}: {}", error.code(), error.message());
            Err(invalid_match_evidence(
                index,
                error.code(),
                message,
                json!({
                    "region": region.to_json(),
                    "frame_id": frame.frame_id,
                    "frame_size": frame.size_json(),
                }),
            ))
        }
    }
}

fn region_lines_for(frame: &Frame, region: Option<FrameRegion>) -> Vec<String> {
    match region {
        Some(region) => frame.region_lines(region),
        None => frame.lines.clone(),
    }
}

fn region_scoped_summary(frame: &Frame, region: Option<&Region>) -> Value {
    let Some(region) = region else {
        return frame.summary_json();
    };
    let mut summary = frame.summary_json();
    if let Some(map) = summary.as_object_mut() {
        let lines = match frame.validate_region(region.row, region.col, region.width, region.height)
        {
            Ok(validated) => frame.region_lines(validated),
            Err(_) => Vec::new(),
        };
        map.insert("lines".to_string(), json!(lines));
        map.insert("truncated_lines".to_string(), json!(0));
    }
    summary
}

fn region_scoped_excerpt(frame: Option<&Frame>, region: Option<&Region>) -> Value {
    match (frame, region) {
        (Some(frame), Some(spec)) => {
            match frame.validate_region(spec.row, spec.col, spec.width, spec.height) {
                Ok(validated) => excerpt_json(Some(frame), Some(validated)),
                Err(_) => {
                    // The requested region no longer fits the frame (for example
                    // after a resize). Never fall back to a whole-frame excerpt,
                    // which would expose text outside the requested region.
                    Value::Null
                }
            }
        }
        (Some(frame), None) => excerpt_json(Some(frame), None),
        (None, _) => Value::Null,
    }
}

fn excerpt_json(frame: Option<&Frame>, region: Option<FrameRegion>) -> Value {
    match frame {
        Some(frame) => {
            let excerpt = frame.excerpt(region, MAX_EXCERPT_LINES, MAX_EXCERPT_BYTES);
            json!({
                "frame_id": frame.frame_id,
                "frame_size": frame.size_json(),
                "range": region.map(|region| region.to_json()),
                "lines": excerpt.lines,
                "text": excerpt.text(),
                "truncated": excerpt.truncated,
                "total_lines": excerpt.total_lines,
                "max_lines": MAX_EXCERPT_LINES,
                "max_bytes": MAX_EXCERPT_BYTES,
            })
        }
        None => Value::Null,
    }
}

#[allow(clippy::too_many_arguments)]
async fn screen_wait_step(
    sandbox: &Sandbox,
    index: usize,
    condition_raw: &str,
    text: Option<&str>,
    pattern: Option<&str>,
    region: Option<Region>,
    since: Option<&str>,
    timeout_ms: Option<u64>,
    idle_ms: Option<u64>,
) -> Result<Value, (StepStatus, String, Option<Value>)> {
    let Some(condition) = parse_condition(condition_raw) else {
        let evidence = json!({
            "error_type": "invalid_condition",
            "message": format!("unknown screen wait condition: {condition_raw}"),
            "condition": condition_raw,
            "step": index,
        });
        return Err((
            StepStatus::Error,
            evidence["message"].as_str().unwrap().to_string(),
            Some(evidence),
        ));
    };
    validate_region_static(region.as_ref(), index)?;
    let matcher = validate_match_arguments(index, text, pattern)?;
    let wants_text = matches!(
        condition,
        WaitCondition::TextPresent | WaitCondition::TextAbsent
    );
    if wants_text && matcher.is_none() {
        let message = "text or pattern is required for a text wait condition".to_string();
        return Err((
            StepStatus::Error,
            message.clone(),
            Some(HistoryError::EmptyText.to_json().clone()),
        ));
    }
    if !wants_text && pattern.is_some() {
        return Err(invalid_match_evidence(
            index,
            "invalid_params",
            "pattern is only valid with text_present or text_absent waits",
            json!({ "condition": condition_raw }),
        ));
    }
    let since_frame = match since {
        Some(frame_id) => Some(sandbox.ui.get(frame_id).map_err(history_failure)?),
        None => None,
    };
    let wait_ms = timeout_ms
        .unwrap_or(DEFAULT_WAIT_MS)
        .min(MAX_STEP_TIMEOUT.as_millis() as u64)
        .max(1);
    let idle = idle_ms.unwrap_or(if condition == WaitCondition::Idle {
        wait_ms.min(250)
    } else {
        0
    });
    let latest_before = sandbox.ui.latest().ok();
    if let Some(frame) = latest_before.as_ref() {
        let _ = validate_region_for_frame(frame, region.as_ref(), index)?;
    }
    let event = if wants_text {
        let matcher = matcher.clone().expect("checked above");
        let region_spec = region;
        let predicate = Arc::new(move |frame: &Frame| {
            let frame_region = match region_spec {
                Some(spec) => {
                    match frame.validate_region(spec.row, spec.col, spec.width, spec.height) {
                        Ok(validated) => Some(validated),
                        Err(_) => return false,
                    }
                }
                None => None,
            };
            let lines = region_lines_for(frame, frame_region);
            lines.iter().any(|line| matcher.matches_line(line))
        });
        sandbox
            .ui
            .wait_for_condition_matching(condition, since_frame, wait_ms, idle, predicate)
            .await
    } else {
        sandbox
            .ui
            .wait_for_condition(condition, None, since_frame, wait_ms, idle)
            .await
    };
    let expected = match &matcher {
        Some(matcher) => matcher.describe(),
        None => json!({ "condition": condition.as_str() }),
    };
    let wait_evidence = |data: Value| {
        let mut object = data;
        if let Some(map) = object.as_object_mut() {
            map.insert("condition".to_string(), json!(condition.as_str()));
            map.insert("condition_input".to_string(), json!(condition_raw));
            map.insert("timeout_ms".to_string(), json!(wait_ms));
            map.insert("idle_ms".to_string(), json!(idle));
            map.insert("text".to_string(), json!(text));
            map.insert("pattern".to_string(), json!(pattern));
            map.insert(
                "region".to_string(),
                region
                    .as_ref()
                    .map(|region| region.to_json())
                    .unwrap_or(Value::Null),
            );
            map.insert(
                "position".to_string(),
                region
                    .as_ref()
                    .map(|region| region.to_json())
                    .unwrap_or(Value::Null),
            );
            map.insert("expected".to_string(), expected.clone());
            map.insert("step".to_string(), json!(index));
            map.insert(
                "backend".to_string(),
                json!(sandbox.spec.ui_backend().as_str()),
            );
        }
        object
    };
    match event {
        WaitEvent::Continue => Err((
            StepStatus::Error,
            "wait ended without a terminal state".to_string(),
            Some(wait_evidence(json!({ "error_type": "incomplete_wait" }))),
        )),
        WaitEvent::Matched { frame, elapsed_ms } => {
            let page = frame.page_json(0, None, MAX_TEXT_BYTES, None);
            Ok(wait_evidence(json!({
                "matched": true,
                "matched_frame": page,
                "matched_frame_id": frame.frame_id,
                "frame_id": frame.frame_id,
                "seq": frame.seq,
                "elapsed_ms": elapsed_ms,
                "source": "observed",
                "columns_source": frame.columns_source,
                "cursor_available": frame.cursor_available,
                "has_evidence": true,
            })))
        }
        WaitEvent::Timeout {
            condition: timed_out,
            elapsed_ms,
            last_frame,
        } => {
            let excerpt = region_scoped_excerpt(last_frame.as_deref(), region.as_ref());
            let actual = if excerpt.is_null() {
                Value::Null
            } else {
                excerpt.get("text").cloned().unwrap_or(Value::Null)
            };
            let data = wait_evidence(json!({
                "matched": false,
                "error_type": "wait_timeout",
                "condition": timed_out.as_str(),
                "elapsed_ms": elapsed_ms,
                "last_frame": last_frame
                    .as_deref()
                    .map(|frame| region_scoped_summary(frame, region.as_ref())),
                "last_frame_id": last_frame.as_ref().map(|frame| frame.frame_id.clone()),
                "frame_id": last_frame.as_ref().map(|frame| frame.frame_id.clone()),
                "has_evidence": last_frame.is_some(),
                "excerpt": excerpt,
                "actual": actual,
                "resync_required": false,
                "source": "observed",
            }));
            Err((
                StepStatus::Timeout,
                if last_frame.is_none() {
                    format!(
                        "screen wait for {} timed out after {wait_ms} ms with no complete frame evidence",
                        timed_out.as_str()
                    )
                } else {
                    format!(
                        "screen wait for {} was not satisfied within {wait_ms} ms (elapsed {elapsed_ms} ms)",
                        timed_out.as_str()
                    )
                },
                Some(data),
            ))
        }
        WaitEvent::ResyncRequired {
            condition: current,
            last_frame,
            reason,
        } => {
            let data = wait_evidence(json!({
                "matched": false,
                "condition": current.as_str(),
                "error_type": "resync_required",
                "resync_required": true,
                "reason": reason,
                "last_frame": last_frame
                    .as_deref()
                    .map(|frame| region_scoped_summary(frame, region.as_ref())),
                "last_frame_id": last_frame.as_ref().map(|frame| frame.frame_id.clone()),
                "has_evidence": last_frame.is_some(),
                "excerpt": region_scoped_excerpt(last_frame.as_deref(), region.as_ref()),
            }));
            Err((
                StepStatus::Error,
                format!("screen wait lost synchronisation: {reason}"),
                Some(data),
            ))
        }
        WaitEvent::Cancelled {
            condition: current,
            last_frame,
        } => {
            let data = wait_evidence(json!({
                "matched": false,
                "condition": current.as_str(),
                "error_type": "cancelled",
                "cancelled": true,
                "last_frame": last_frame
                    .as_deref()
                    .map(|frame| region_scoped_summary(frame, region.as_ref())),
                "last_frame_id": last_frame.as_ref().map(|frame| frame.frame_id.clone()),
                "has_evidence": last_frame.is_some(),
                "excerpt": region_scoped_excerpt(last_frame.as_deref(), region.as_ref()),
            }));
            Err((
                StepStatus::Error,
                "screen wait was cancelled".to_string(),
                Some(data),
            ))
        }
        WaitEvent::SourceLost {
            condition: current,
            last_frame,
            reason,
        } => {
            let data = wait_evidence(json!({
                "matched": false,
                "condition": current.as_str(),
                "error_type": "source_lost",
                "source_lost": true,
                "reason": reason,
                "last_frame": last_frame
                    .as_deref()
                    .map(|frame| region_scoped_summary(frame, region.as_ref())),
                "last_frame_id": last_frame.as_ref().map(|frame| frame.frame_id.clone()),
                "has_evidence": last_frame.is_some(),
                "excerpt": region_scoped_excerpt(last_frame.as_deref(), region.as_ref()),
            }));
            Err((
                StepStatus::Error,
                format!("screen observation source was lost: {reason}"),
                Some(data),
            ))
        }
        WaitEvent::Error(error) => {
            let data = json!({
                "error_type": error.code(),
                "message": error.message(),
            });
            Err((StepStatus::Error, error.message(), Some(data)))
        }
    }
}

fn normalize_path_segments(path: &str) -> Vec<String> {
    let mut normalized = path.replace(['[', ']'], ".");
    if let Some(rest) = normalized.strip_prefix('.') {
        normalized = rest.to_string();
    }
    normalized
        .split('.')
        .filter(|segment| !segment.is_empty())
        .map(str::to_string)
        .collect()
}

struct ScreenAssertArgs {
    frame_id: Option<String>,
    path: Option<String>,
    op: Option<AssertOp>,
    value: Option<Value>,
    text: Option<String>,
    pattern: Option<String>,
    region: Option<Region>,
    text_at: Option<String>,
    condition: Option<String>,
    line: Option<usize>,
    col: Option<usize>,
    mode: Option<String>,
    cursor_row: Option<u16>,
    cursor_col: Option<u16>,
    cursor: Option<Value>,
    float_path: Option<String>,
    float_visible: Option<bool>,
    window: Option<i64>,
    count: Option<usize>,
    relative: Option<String>,
    anchor: Option<String>,
    row: Option<Value>,
    width: Option<u32>,
    height: Option<u32>,
    border: Option<Value>,
    message: Option<String>,
    query: Option<QuerySpec>,
}

fn select_float(
    evidence: &Value,
    args: &ScreenAssertArgs,
) -> Result<(Option<Value>, Option<Value>), String> {
    let floats: Vec<Value> = evidence
        .get("floats")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let find_win = |win: i64| {
        floats
            .iter()
            .find(|item| item.get("win").and_then(Value::as_i64) == Some(win))
            .cloned()
    };
    if let Some(window) = args.window {
        return Ok((find_win(window), None));
    }
    if let Some(path) = &args.float_path {
        let trimmed = path.trim();
        if let Some(rest) = trimmed
            .strip_prefix("win#")
            .or_else(|| trimmed.strip_prefix("win:"))
            && let Ok(win) = rest.parse::<i64>()
        {
            return Ok((find_win(win), None));
        }
        if let Ok(win) = trimmed.parse::<i64>() {
            return Ok((find_win(win), None));
        }
        let root_keys = [
            "floats",
            "windows",
            "tabpage",
            "frame",
            "lines",
            "cursor",
            "mode",
            "size",
            "source",
            "observation",
        ];
        let first = normalize_path_segments(trimmed)
            .into_iter()
            .next()
            .unwrap_or_default();
        if root_keys.contains(&first.as_str()) {
            match extract_path(evidence, trimmed) {
                Some(Value::Object(ref map)) if map.contains_key("win") => {
                    Ok((Some(Value::Object(map.clone())), None))
                }
                Some(other) => Ok((None, Some(other))),
                None => Ok((None, None)),
            }
        } else {
            let target = if floats.len() == 1 {
                floats.first().cloned()
            } else {
                None
            };
            match target {
                Some(object) => {
                    let direct = extract_path(&object, trimmed);
                    Ok((Some(object), direct))
                }
                None => Ok((None, None)),
            }
        }
    } else {
        Ok((None, None))
    }
}

fn compare_expected(
    observed: &std::cell::RefCell<Value>,
    path_actual: Option<Value>,
    expected: Value,
    op: AssertOp,
) -> Result<Value, String> {
    let actual = path_actual.unwrap_or(Value::Null);
    *observed.borrow_mut() = actual.clone();
    compare(op, Some(&actual), Some(&expected))
        .map(|()| actual.clone())
        .map_err(|reason| format!("{reason}; actual {} expected {}", actual, expected))
}

async fn screen_assert_step(
    sandbox: &Sandbox,
    index: usize,
    args: ScreenAssertArgs,
    timeout: Duration,
    started: Instant,
) -> Result<Value, (StepStatus, String, Option<Value>)> {
    let op = args.op.unwrap_or(AssertOp::Eq);
    let backend = sandbox.spec.ui_backend();
    let is_terminal = sandbox.terminal().is_some();
    if args.text.is_some() && args.pattern.is_some() {
        return Err(invalid_match_evidence(
            index,
            "invalid_params",
            "text and pattern are mutually exclusive",
            json!({ "match_error": "conflicting_match_args" }),
        ));
    }
    let compiled_pattern = match &args.pattern {
        Some(pattern) => {
            if args.line.is_some()
                || args.col.is_some()
                || args.text_at.is_some()
                || args.path.is_some()
                || args.float_path.is_some()
                || args.window.is_some()
                || args.mode.is_some()
                || args.cursor.is_some()
                || args.cursor_row.is_some()
                || args.cursor_col.is_some()
                || args.query.is_some()
                || args.condition.as_deref().is_some_and(|condition| {
                    !matches!(
                        parse_condition(condition),
                        Some(WaitCondition::TextPresent | WaitCondition::TextAbsent)
                    )
                })
            {
                return Err(invalid_match_evidence(
                    index,
                    "invalid_params",
                    "pattern is only valid for whole-screen or region text assertions",
                    json!({ "pattern": pattern }),
                ));
            }
            Some(compile_pattern(pattern, index)?)
        }
        None => None,
    };
    if args.text_at.is_some()
        && (args.line.is_none()
            || args.col.is_none()
            || args.op.is_some_and(|op| op != AssertOp::Eq))
    {
        return Err(invalid_match_evidence(
            index,
            "invalid_params",
            "text_at requires line, col and literal equality (op eq or omitted)",
            json!({ "text_at": args.text_at }),
        ));
    }
    validate_region_static(args.region.as_ref(), index)?;
    let condition_lower = args
        .condition
        .as_deref()
        .map(|value| value.trim().to_ascii_lowercase());
    let float_condition = condition_lower.as_deref().is_some_and(|condition| {
        condition.contains("float") || condition == "visible" || condition == "count"
    });
    let path_is_float = args.path.as_deref().is_some_and(|path| {
        let normalized = path.replace('[', ".");
        let first = normalized.split('.').next().unwrap_or("");
        matches!(
            first,
            "floats"
                | "windows"
                | "visible"
                | "occluded"
                | "float_count"
                | "count"
                | "visible_count"
        )
    });
    let needs_floats = args.float_path.is_some()
        || args.window.is_some()
        || float_condition
        || args.relative.is_some()
        || args.anchor.is_some()
        || args.row.is_some()
        || args.width.is_some()
        || args.height.is_some()
        || args.border.is_some()
        || args.count.is_some()
        || args.float_visible.is_some()
        || path_is_float;
    let needs_probe = needs_floats || args.query.is_some();
    if is_terminal {
        if needs_floats {
            return Err(terminal_capability_error(
                backend,
                "float_geometry",
                format!(
                    "float geometry assertions are not supported by the {} backend",
                    backend.as_str()
                ),
            ));
        }
        if args.mode.is_some() {
            return Err(terminal_capability_error(
                backend,
                "mode",
                format!(
                    "mode assertions are not supported by the {} backend",
                    backend.as_str()
                ),
            ));
        }
        if args.query.is_some() {
            return Err(terminal_capability_error(
                backend,
                "query_probe",
                "terminal assertions use visible terminal evidence, not Neovim query probes",
            ));
        }
    }
    let explicit_frame = match &args.frame_id {
        Some(frame_id) => Some(sandbox.ui.get(frame_id).map_err(history_failure)?),
        None => {
            if is_terminal {
                Some(sync_terminal_frame(sandbox, timeout).await?)
            } else {
                if sandbox.ui.is_persistent() {
                    refresh_persistent_screen(sandbox, timeout).await?;
                }
                None
            }
        }
    };

    let mut frame = match explicit_frame {
        Some(frame) => Some(frame),
        None => sandbox.ui.latest().ok(),
    };
    let wants_cursor =
        args.cursor.is_some() || args.cursor_row.is_some() || args.cursor_col.is_some();
    if is_terminal && wants_cursor {
        let Some(frame) = frame.as_ref() else {
            return Err(terminal_capability_error(
                backend,
                "cursor",
                "no terminal frame is available for a cursor assertion",
            ));
        };
        if !frame.cursor_available {
            return Err(terminal_capability_error(
                backend,
                "cursor",
                format!(
                    "cursor position is not available from the {} screen source",
                    backend.as_str()
                ),
            ));
        }
    }

    #[allow(clippy::needless_late_init)]
    let evidence;
    let mut frame_seq_before = None;
    let mut frame_seq_after = None;
    let mut retries = 0usize;
    let mut observation_inconsistent: Option<Value> = None;

    if needs_probe {
        let mut stable_froats: Option<Value> = None;
        let mut stable_query: Option<(String, Value)> = None;
        for attempt in 0..=1usize {
            retries = attempt;
            let before = sandbox.ui.latest().ok();
            frame_seq_before = before.as_ref().map(|frame| frame.seq);
            let before_generation = before.as_ref().map(|frame| frame.generation);
            let probe = if needs_floats {
                match run_probe_step(sandbox, "floats", &json!({}), timeout).await {
                    Ok(value) => Some(value),
                    Err(message) => {
                        let evidence = json!({
                            "error_type": "float_probe_failed",
                            "message": message,
                            "source": "observed",
                        });
                        return Err((StepStatus::Error, message, Some(evidence)));
                    }
                }
            } else {
                None
            };
            let query_result = if let Some(query) = &args.query {
                match run_probe_step(sandbox, &query.probe, &query.params, timeout).await {
                    Ok(value) => Some((query.probe.clone(), value)),
                    Err(message) => {
                        let evidence = json!({
                            "error_type": "query_probe_failed",
                            "message": message,
                            "probe": query.probe,
                            "source": "observed",
                        });
                        return Err((StepStatus::Error, message, Some(evidence)));
                    }
                }
            } else {
                None
            };
            let after = sandbox.ui.latest().ok();
            frame_seq_after = after.as_ref().map(|frame| frame.seq);
            let after_generation = after.as_ref().map(|frame| frame.generation);
            let changed =
                before_generation != after_generation || frame_seq_before != frame_seq_after;
            if !changed {
                stable_froats = probe;
                stable_query = query_result;
                if after.is_some() {
                    frame = after;
                }
                break;
            }
            if attempt == 1 {
                observation_inconsistent = Some(json!({
                    "error_type": "inconsistent_observation",
                    "message": "screen changed while the float probe was running, even after one retry",
                    "frame_seq_before": frame_seq_before,
                    "frame_seq_after": frame_seq_after,
                    "before_generation": before_generation,
                    "after_generation": after_generation,
                    "retries": retries,
                    "source": "observed",
                }));
            }
        }
        if let Some(inconsistent) = observation_inconsistent {
            let mut failure = inconsistent;
            if let Some(map) = failure.as_object_mut() {
                map.insert("step".to_string(), json!(index));
                map.insert(
                    "frame_id".to_string(),
                    json!(frame.as_ref().map(|f| f.frame_id.clone())),
                );
                map.insert("window".to_string(), json!(args.window));
                map.insert("actual".to_string(), Value::Null);
                map.insert("expected".to_string(), Value::Null);
            }
            return Err((
                StepStatus::Failed,
                "float probe observation was inconsistent across frames".to_string(),
                Some(failure),
            ));
        }
        let float_data = stable_froats.unwrap_or_else(|| json!({}));
        let frame_value = frame
            .as_ref()
            .map(|frame| frame.page_json(0, None, MAX_TEXT_BYTES, None))
            .unwrap_or_else(|| json!({}));
        let mut merged = frame_value;
        if let Some(map) = merged.as_object_mut() {
            if let Some(float_map) = float_data.as_object() {
                for (key, value) in float_map {
                    map.insert(key.clone(), value.clone());
                }
            }
            if let Some((probe_name, probe_value)) = stable_query {
                map.insert(probe_name.clone(), probe_value.clone());
                if let Some(probe_map) = probe_value.as_object() {
                    for (key, value) in probe_map {
                        map.entry(key.clone()).or_insert_with(|| value.clone());
                    }
                }
            }
            map.insert("source".to_string(), json!("observed"));
            map.insert(
                "observation".to_string(),
                json!({
                    "frame_seq_before": frame_seq_before,
                    "frame_seq_after": frame_seq_after,
                    "retries": retries,
                    "stable": true,
                }),
            );
        }
        evidence = merged;
    } else {
        evidence = match &frame {
            Some(frame) => frame.page_json(0, None, MAX_TEXT_BYTES, None),
            None => json!({}),
        };
    }

    let validated_region = match frame.as_ref() {
        Some(frame) => validate_region_for_frame(frame, args.region.as_ref(), index)?,
        None => None,
    };
    let mut text_at_precheck: Option<Result<String, (String, String)>> = None;
    if let Some(expected_text) = &args.text_at
        && let Some(frame) = frame.as_ref()
    {
        let line = args.line.expect("text_at line validated above");
        let col = args.col.expect("text_at col validated above");
        match frame.text_at(line, col, expected_text) {
            Ok(end_col) => {
                if let Some(region) = validated_region {
                    let end_row = region.row + region.height;
                    let end_region_col = region.col + region.width;
                    if line < region.row
                        || line >= end_row
                        || col < region.col
                        || col >= end_region_col
                        || end_col > end_region_col
                    {
                        let message = format!(
                            "text_at row {line} cols {col}..{end_col} is outside region row {} col {} ({}x{})",
                            region.row, region.col, region.width, region.height
                        );
                        let evidence = json!({
                            "error_type": "region_boundary",
                            "message": message,
                            "step": index,
                            "frame_id": frame.frame_id,
                            "backend": backend.as_str(),
                            "position": { "line": line, "col": col },
                            "expected": expected_text,
                            "actual": Value::Null,
                            "has_evidence": true,
                            "excerpt": excerpt_json(Some(frame), Some(region)),
                            "elapsed_ms": started.elapsed().as_millis() as u64,
                        });
                        return Err((StepStatus::Error, message, Some(evidence)));
                    }
                }
                text_at_precheck = Some(Ok(expected_text.clone()));
            }
            Err(TextAtError::Mismatch { actual, reason }) => {
                text_at_precheck = Some(Err((actual, reason)));
            }
            Err(error @ (TextAtError::Boundary(_) | TextAtError::OutOfBounds(_))) => {
                let message = error.message();
                let evidence = json!({
                    "error_type": error.code(),
                    "message": message,
                    "step": index,
                    "frame_id": frame.frame_id,
                    "backend": backend.as_str(),
                    "position": { "line": line, "col": col },
                    "expected": expected_text,
                    "actual": Value::Null,
                    "has_evidence": true,
                    "excerpt": excerpt_json(Some(frame), validated_region),
                    "elapsed_ms": started.elapsed().as_millis() as u64,
                });
                return Err((StepStatus::Error, message, Some(evidence)));
            }
        }
    }

    let observed_actual = std::cell::RefCell::new(Value::Null);
    let expected_and_actual: Result<(Value, Value, Option<i64>, String), String> = (|| {
        // 1. Explicit path. With a float selector, relative paths resolve
        // inside the selected float; root paths such as `floats.0.width` still
        // resolve against the combined evidence.
        if let Some(path) = &args.path {
            let expected = args
                .value
                .clone()
                .or_else(|| args.text.clone().map(Value::String))
                .ok_or_else(|| "path assertion requires value or text".to_string())?;
            let normalized_first = normalize_path_segments(path)
                .into_iter()
                .next()
                .unwrap_or_default();
            let root_key = matches!(
                normalized_first.as_str(),
                "floats"
                    | "windows"
                    | "tabpage"
                    | "frame"
                    | "lines"
                    | "cursor"
                    | "mode"
                    | "size"
                    | "observation"
            );
            let (actual, source_kind, win) =
                if (args.float_path.is_some() || args.window.is_some()) && !root_key {
                    let (target, direct) = select_float(&evidence, &args)?;
                    if let Some(direct) = direct {
                        let value = if direct.is_object() || direct.is_array() {
                            extract_path(&direct, path)
                        } else {
                            Some(direct)
                        };
                        (value, "float", args.window)
                    } else if let Some(target) = target {
                        let win = target.get("win").and_then(Value::as_i64);
                        (extract_path(&target, path), "float", win.or(args.window))
                    } else {
                        (None, "float", args.window)
                    }
                } else {
                    (extract_path(&evidence, path), "frame", args.window)
                };
            let actual_value = compare_expected(&observed_actual, actual, expected.clone(), op)?;
            return Ok((actual_value, expected, win, source_kind.to_string()));
        }

        // 2. Float selection or float geometry expectations.
        if args.float_path.is_some() || args.window.is_some() || args.float_visible.is_some() {
            let (target, direct_value) = select_float(&evidence, &args)?;
            if let Some(direct) = direct_value {
                if let Some(inner_path) = args.path.as_deref() {
                    let expected = args
                        .value
                        .clone()
                        .or_else(|| args.text.clone().map(Value::String))
                        .ok_or_else(|| "path assertion requires value or text".to_string())?;
                    let actual = extract_path(&direct, inner_path);
                    let value = compare_expected(&observed_actual, actual, expected.clone(), op)?;
                    return Ok((value, expected, args.window, "float".to_string()));
                }
                let expected = args
                    .value
                    .clone()
                    .or_else(|| args.text.clone().map(Value::String))
                    .ok_or_else(|| "float path assertion requires value or text".to_string())?;
                let actual =
                    compare_expected(&observed_actual, Some(direct), expected.clone(), op)?;
                return Ok((actual, expected, args.window, "float".to_string()));
            }
            let Some(target) = target else {
                let expected = args
                    .value
                    .clone()
                    .unwrap_or(Value::String("float".to_string()));
                return Ok((Value::Null, expected, args.window, "float".to_string()));
            };
            let win = target.get("win").and_then(Value::as_i64);
            if let Some(text) = &args.text {
                let visible_text = target
                    .get("visible_text")
                    .and_then(Value::as_str)
                    .or_else(|| target.get("text").and_then(Value::as_str))
                    .unwrap_or("");
                let fully_occluded = target
                    .get("fully_occluded")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let contains = !fully_occluded && visible_text.contains(text.as_str());
                let expected = args
                    .value
                    .as_ref()
                    .and_then(Value::as_bool)
                    .unwrap_or(!matches!(
                        condition_lower.as_deref(),
                        Some("text_absent")
                            | Some("text_disappears")
                            | Some("absent")
                            | Some("disappears")
                    ));
                let actual = Value::Bool(contains);
                *observed_actual.borrow_mut() = actual.clone();
                compare(op, Some(&actual), Some(&Value::Bool(expected))).map_err(|reason| {
                    format!(
                        "{reason}; actual {} expected {} (visible_text={visible_text:?}, fully_occluded={fully_occluded})",
                        actual,
                        Value::Bool(expected)
                    )
                })?;
                return Ok((actual, Value::Bool(expected), win, "float".to_string()));
            }
            if args.float_visible.is_some()
                || condition_lower.as_deref() == Some("visible")
                || condition_lower.as_deref() == Some("float_visible")
            {
                let visible = target
                    .get("visible")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                    && !target
                        .get("fully_occluded")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                let expected = args
                    .value
                    .as_ref()
                    .and_then(Value::as_bool)
                    .or(args.float_visible)
                    .unwrap_or(true);
                let actual = Value::Bool(visible);
                *observed_actual.borrow_mut() = actual.clone();
                compare(op, Some(&actual), Some(&Value::Bool(expected)))
                    .map_err(|reason| format!("{reason}; actual {actual} expected {expected}"))?;
                return Ok((actual, Value::Bool(expected), win, "float".to_string()));
            }
            let geometry_fields = args.relative.is_some()
                || args.anchor.is_some()
                || args.row.is_some()
                || args.width.is_some()
                || args.height.is_some()
                || args.border.is_some()
                || args.count.is_some();
            if geometry_fields {
                let mut checks: Vec<Value> = Vec::new();
                let mut expected_summary = serde_json::Map::new();
                let mut actual_summary = serde_json::Map::new();
                if let Some(count) = args.count {
                    let actual_count = evidence.get("count").and_then(Value::as_u64).unwrap_or(0);
                    let holds = actual_count == count as u64;
                    checks.push(json!({
                        "field": "count",
                        "actual": actual_count,
                        "expected": count,
                        "holds": holds
                    }));
                    expected_summary.insert("count".to_string(), json!(count));
                    actual_summary.insert("count".to_string(), json!(actual_count));
                }
                if let Some(relative) = &args.relative {
                    let actual = target.get("relative").cloned().unwrap_or(Value::Null);
                    let expected = Value::String(relative.clone());
                    let holds = values_equal(&actual, &expected);
                    checks.push(json!({ "field": "relative", "actual": actual, "expected": expected, "holds": holds }));
                    expected_summary.insert("relative".to_string(), expected);
                    actual_summary.insert("relative".to_string(), actual);
                }
                if let Some(anchor) = &args.anchor {
                    let actual = target.get("anchor").cloned().unwrap_or(Value::Null);
                    let expected = Value::String(anchor.clone());
                    let holds = values_equal(&actual, &expected);
                    checks.push(json!({ "field": "anchor", "actual": actual, "expected": expected, "holds": holds }));
                    expected_summary.insert("anchor".to_string(), expected);
                    actual_summary.insert("anchor".to_string(), actual);
                }
                if args.line.is_none()
                    && let Some(col) = args.col
                {
                    let actual = target
                        .get("config_col")
                        .or_else(|| target.get("col"))
                        .cloned()
                        .unwrap_or(Value::Null);
                    let expected = json!(col);
                    let holds = values_equal(&actual, &expected);
                    checks.push(json!({ "field": "col", "actual": actual, "expected": expected, "holds": holds }));
                    expected_summary.insert("col".to_string(), expected);
                    actual_summary.insert("col".to_string(), actual);
                }
                if let Some(row) = &args.row {
                    let actual = target
                        .get("config_row")
                        .or_else(|| target.get("row"))
                        .cloned()
                        .unwrap_or(Value::Null);
                    let holds = values_equal(&actual, row);
                    checks.push(json!({ "field": "row", "actual": actual, "expected": row, "holds": holds }));
                    expected_summary.insert("row".to_string(), row.clone());
                    actual_summary.insert("row".to_string(), actual);
                }
                if let Some(width) = args.width {
                    let actual = target.get("width").cloned().unwrap_or(Value::Null);
                    let expected = json!(width);
                    let holds = values_equal(&actual, &expected);
                    checks.push(json!({ "field": "width", "actual": actual, "expected": expected, "holds": holds }));
                    expected_summary.insert("width".to_string(), expected);
                    actual_summary.insert("width".to_string(), actual);
                }
                if let Some(height) = args.height {
                    let actual = target.get("height").cloned().unwrap_or(Value::Null);
                    let expected = json!(height);
                    let holds = values_equal(&actual, &expected);
                    checks.push(json!({ "field": "height", "actual": actual, "expected": expected, "holds": holds }));
                    expected_summary.insert("height".to_string(), expected);
                    actual_summary.insert("height".to_string(), actual);
                }
                if let Some(border) = &args.border {
                    let actual = target.get("border").cloned().unwrap_or(Value::Null);
                    let holds = if let Some(expected_str) = border.as_str() {
                        match (expected_str, &actual) {
                            ("none", Value::Null) => true,
                            (_, Value::Null) => expected_str.is_empty(),
                            (_, Value::Array(_)) => true,
                            _ => false,
                        }
                    } else {
                        values_equal(&actual, border)
                    };
                    checks.push(json!({ "field": "border", "actual": actual, "expected": border, "holds": holds }));
                    expected_summary.insert("border".to_string(), border.clone());
                    actual_summary.insert("border".to_string(), actual);
                }
                let failed: Vec<&Value> = checks
                    .iter()
                    .filter(|check| check.get("holds").and_then(Value::as_bool) != Some(true))
                    .collect();
                if let Some(first) = failed.first() {
                    *observed_actual.borrow_mut() = Value::Object(actual_summary);
                    return Err(format!(
                        "float geometry mismatch on {}: actual {} expected {}",
                        first["field"], first["actual"], first["expected"]
                    ));
                }
                return Ok((
                    Value::Object(actual_summary),
                    Value::Object(expected_summary),
                    win,
                    "float".to_string(),
                ));
            }
            if args.count.is_some() {
                let actual_count = evidence.get("count").and_then(Value::as_u64).unwrap_or(0);
                let expected = args
                    .value
                    .clone()
                    .unwrap_or_else(|| json!(args.count.unwrap_or(0)));
                *observed_actual.borrow_mut() = json!(actual_count);
                compare(op, Some(&json!(actual_count)), Some(&expected)).map_err(|reason| {
                    format!("{reason}; actual {actual_count} expected {expected}")
                })?;
                return Ok((json!(actual_count), expected, win, "float".to_string()));
            }
            let expected = args.value.clone().unwrap_or(Value::Null);
            *observed_actual.borrow_mut() = target.clone();
            compare(op, Some(&target), Some(&expected))
                .map_err(|reason| format!("{reason}; actual {target} expected {expected}"))?;
            return Ok((target, expected, win, "float".to_string()));
        }

        // 3. Mode and cursor expectations.
        if let Some(expected_mode) = &args.mode
            && args.cursor.is_none()
            && args.cursor_row.is_none()
            && args.cursor_col.is_none()
        {
            let actual = frame
                .as_ref()
                .map(|frame| Value::String(frame.mode.clone()))
                .unwrap_or(Value::Null);
            let expected = Value::String(expected_mode.clone());
            let value = compare_expected(&observed_actual, Some(actual), expected.clone(), op)?;
            return Ok((value, expected, args.window, "frame".to_string()));
        }
        if args.cursor.is_some() || args.cursor_row.is_some() || args.cursor_col.is_some() {
            let actual_cursor = frame
                .as_ref()
                .map(|frame| json!({ "row": frame.cursor.row, "col": frame.cursor.col }));
            if let Some(expected_cursor) = &args.cursor {
                let expected = match expected_cursor {
                    Value::Array(items) if items.len() >= 2 => {
                        json!({ "row": items[0], "col": items[1] })
                    }
                    other => other.clone(),
                };
                let value =
                    compare_expected(&observed_actual, actual_cursor, expected.clone(), op)?;
                return Ok((value, expected, args.window, "frame".to_string()));
            }
            let expected = json!({
                "row": args.cursor_row,
                "col": args.cursor_col,
            });
            let actual = actual_cursor.map(|cursor| {
                let mut cursor = cursor;
                if let Some(map) = cursor.as_object_mut() {
                    if args.cursor_row.is_none() {
                        map.remove("row");
                    }
                    if args.cursor_col.is_none() {
                        map.remove("col");
                    }
                }
                cursor
            });
            let value = compare_expected(&observed_actual, actual, expected.clone(), op)?;
            return Ok((value, expected, args.window, "frame".to_string()));
        }

        // 4. Explicit grid line/column coordinates (zero-based).
        if let Some(expected_text) = &args.text_at {
            let Some(frame) = &frame else {
                return Err("no frame is available for a text_at assertion".to_string());
            };
            let line = args
                .line
                .ok_or_else(|| "text_at requires line".to_string())?;
            let col = args.col.ok_or_else(|| "text_at requires col".to_string())?;
            let _ = (frame, line, col);
            let expected = Value::String(expected_text.clone());
            let actual = match text_at_precheck.as_ref() {
                Some(Ok(actual)) => Value::String(actual.clone()),
                Some(Err((actual, _reason))) => Value::String(actual.clone()),
                None => return Err("text_at could not be evaluated on this frame".to_string()),
            };
            let value = compare_expected(&observed_actual, Some(actual), expected.clone(), op)?;
            return Ok((value, expected, args.window, "frame".to_string()));
        }
        if let Some(line) = args.line {
            let Some(frame) = &frame else {
                return Err("no frame is available for a grid coordinate assertion".to_string());
            };
            if let Some(col) = args.col {
                let expected = args
                    .value
                    .clone()
                    .or_else(|| args.text.clone().map(Value::String))
                    .ok_or_else(|| "grid cell assertion requires value or text".to_string())?;
                let actual = frame
                    .cell_at(line, col)
                    .map(|cell| Value::String(cell.text.clone()))
                    .unwrap_or(Value::Null);
                let value = compare_expected(&observed_actual, Some(actual), expected.clone(), op)?;
                return Ok((value, expected, args.window, "frame".to_string()));
            }
            let expected = args
                .value
                .clone()
                .or_else(|| args.text.clone().map(Value::String))
                .ok_or_else(|| "line assertion requires value or text".to_string())?;
            let actual = frame
                .lines
                .get(line)
                .map(|line| Value::String(line.clone()))
                .unwrap_or(Value::Null);
            let value = compare_expected(&observed_actual, Some(actual), expected.clone(), op)?;
            return Ok((value, expected, args.window, "frame".to_string()));
        }

        // 5. Condition assertions on the frame.
        if let Some(condition_raw) = &args.condition {
            let Some(condition) = parse_condition(condition_raw) else {
                return Err(format!("unknown screen assert condition: {condition_raw}"));
            };
            let Some(frame) = &frame else {
                return Err("no frame is available for a condition assertion".to_string());
            };
            let present = if let Some(regex) = &compiled_pattern {
                region_lines_for(frame, validated_region)
                    .iter()
                    .any(|line| regex.is_match(line))
            } else {
                let needle = args.text.as_deref().unwrap_or("");
                if needle.is_empty() {
                    return Err("text condition must not be empty".to_string());
                }
                match validated_region {
                    Some(region) => region_lines_for(frame, Some(region))
                        .iter()
                        .any(|line| line.contains(needle)),
                    None => frame.contains_text(needle),
                }
            };
            let holds = match condition {
                WaitCondition::TextPresent => present,
                WaitCondition::TextAbsent => !present,
                WaitCondition::NextRefresh | WaitCondition::Changed | WaitCondition::Idle => {
                    return Err(format!(
                        "condition {condition_raw} requires a wait step, not an assertion"
                    ));
                }
            };
            let expected = args.value.as_ref().and_then(Value::as_bool).unwrap_or(true);
            let actual = Value::Bool(holds);
            *observed_actual.borrow_mut() = actual.clone();
            compare(op, Some(&actual), Some(&Value::Bool(expected)))
                .map_err(|reason| format!("{reason}; actual {actual} expected {expected}"))?;
            return Ok((
                actual,
                Value::Bool(expected),
                args.window,
                "frame".to_string(),
            ));
        }

        // 6. Text appearance by default when only `text` or `pattern` is given.
        if let Some(text) = &args.text {
            let Some(frame) = &frame else {
                return Err("no frame is available for a text assertion".to_string());
            };
            let present = match validated_region {
                Some(region) => region_lines_for(frame, Some(region))
                    .iter()
                    .any(|line| line.contains(text)),
                None => frame.contains_text(text),
            };
            let actual = Value::Bool(present);
            *observed_actual.borrow_mut() = actual.clone();
            let expected = args.value.as_ref().and_then(Value::as_bool).unwrap_or(true);
            compare(op, Some(&actual), Some(&Value::Bool(expected)))
                .map_err(|reason| format!("{reason}; actual {actual} expected {expected}"))?;
            return Ok((
                actual,
                Value::Bool(expected),
                args.window,
                "frame".to_string(),
            ));
        }
        if let Some(regex) = &compiled_pattern {
            let Some(frame) = &frame else {
                return Err("no frame is available for a pattern assertion".to_string());
            };
            let present = region_lines_for(frame, validated_region)
                .iter()
                .any(|line| regex.is_match(line));
            let actual = Value::Bool(present);
            *observed_actual.borrow_mut() = actual.clone();
            let expected = args.value.as_ref().and_then(Value::as_bool).unwrap_or(true);
            compare(op, Some(&actual), Some(&Value::Bool(expected)))
                .map_err(|reason| format!("{reason}; actual {actual} expected {expected}"))?;
            return Ok((
                actual,
                Value::Bool(expected),
                args.window,
                "frame".to_string(),
            ));
        }

        // 7. Frame count / plain value comparison against the evidence.
        if let Some(count) = args.count {
            let actual = evidence.get("count").cloned().unwrap_or(Value::Null);
            let expected = args.value.clone().unwrap_or(json!(count));
            let value = compare_expected(&observed_actual, Some(actual), expected.clone(), op)?;
            return Ok((value, expected, args.window, "float".to_string()));
        }
        Err(
            "screen_assert needs path, condition, text, pattern, text_at, line/col, float path or a value"
                .to_string(),
        )
    })();

    let position = if let Some(region) = args.region {
        region.to_json()
    } else if let Some(line) = args.line {
        if let Some(col) = args.col {
            json!({ "line": line, "col": col })
        } else {
            json!({ "line": line })
        }
    } else {
        Value::Null
    };
    match expected_and_actual {
        Ok((actual, expected, window, source_kind)) => Ok(json!({
            "matched": true,
            "step": index,
            "frame_id": frame.as_ref().map(|frame| frame.frame_id.clone()),
            "seq": frame.as_ref().map(|frame| frame.seq),
            "window": window,
            "actual": actual,
            "expected": expected,
            "source": "observed",
            "backend": backend.as_str(),
            "region": args.region.map(|region| region.to_json()),
            "position": position,
            "columns_source": frame.as_ref().map(|frame| frame.columns_source.clone()),
            "cursor_available": frame.as_ref().map(|frame| frame.cursor_available),
            "elapsed_ms": started.elapsed().as_millis() as u64,
            "evidence_source": if args.query.is_some() {
                format!("{source_kind}+query_probe")
            } else {
                source_kind
            },
            "query_probe": args.query.as_ref().map(|query| query.probe.clone()),
            "observation": {
                "frame_seq_before": frame_seq_before,
                "frame_seq_after": frame_seq_after,
                "retries": retries,
                "stable": true,
            },
        })),
        Err(reason) => {
            let message = match &args.message {
                Some(prefix) => format!("{prefix}: {reason}"),
                None => reason.clone(),
            };
            let excerpt =
                excerpt_json(frame.as_ref().map(|frame| frame.as_ref()), validated_region);
            let observed = observed_actual.borrow().clone();
            let text_boolean_assert = matches!(observed, Value::Bool(_))
                && (args.text.is_some()
                    || args.pattern.is_some()
                    || args.condition.as_deref().is_some_and(|condition| {
                        matches!(
                            parse_condition(condition),
                            Some(WaitCondition::TextPresent | WaitCondition::TextAbsent)
                        )
                    }));
            let actual = if text_boolean_assert && frame.is_some() {
                excerpt.get("text").cloned().unwrap_or(observed.clone())
            } else {
                observed.clone()
            };
            let expected = args
                .value
                .clone()
                .or_else(|| args.text_at.clone().map(Value::String))
                .or_else(|| args.pattern.clone().map(Value::String))
                .or_else(|| args.text.clone().map(Value::String))
                .or_else(|| args.mode.clone().map(Value::String));
            let failure = json!({
                "matched": false,
                "step": index,
                "frame_id": frame.as_ref().map(|frame| frame.frame_id.clone()),
                "seq": frame.as_ref().map(|frame| frame.seq),
                "window": args.window,
                "actual": actual,
                "actual_observed": observed,
                "expected": expected,
                "source": "observed",
                "backend": backend.as_str(),
                "region": args.region.map(|region| region.to_json()),
                "position": position,
                "columns_source": frame.as_ref().map(|frame| frame.columns_source.clone()),
                "cursor_available": frame.as_ref().map(|frame| frame.cursor_available),
                "elapsed_ms": started.elapsed().as_millis() as u64,
                "has_evidence": frame.is_some(),
                "excerpt": excerpt,
                "evidence_source": if needs_floats {
                    "frame+float_probe"
                } else if args.query.is_some() {
                    "frame+query_probe"
                } else {
                    "frame"
                },
                "reason": reason,
                "error_type": "screen_assertion_failed",
                "observation": {
                    "frame_seq_before": frame_seq_before,
                    "frame_seq_after": frame_seq_after,
                    "retries": retries,
                    "stable": true,
                },
            });
            Err((StepStatus::Failed, message, Some(failure)))
        }
    }
}
const EXPERIMENT_PROMPT_WATCH_LUA: &str = r#"
local watch = package.loaded["nvim_mcp_prompt_watch"]
if watch then
    return { data = { installed = true, reused = true } }
end
watch = { input_seq = 0, prompt_sequence = 0, consumed = 0 }
package.loaded["nvim_mcp_prompt_watch"] = watch
local ns = vim.api.nvim_create_namespace("nvim_mcp_prompt_watch")
local ok = pcall(vim.on_key, function()
    watch.input_seq = watch.input_seq + 1
end, ns)
if not ok then
    package.loaded["nvim_mcp_prompt_watch"] = nil
    return { error = { code = "prompt_watch_unavailable", message = "prompt input watch is unavailable" } }
end
return { data = { installed = true, reused = false } }
"#;

const EXPERIMENT_PROMPT_IDENTITY_LUA: &str = r#"
local watch = package.loaded["nvim_mcp_prompt_watch"] or {}
local mode = vim.api.nvim_get_mode()
return {
    data = {
        mode = mode.mode,
        blocking = mode.blocking,
        mode1 = vim.fn.mode(1),
        statusmsg = tostring(vim.v.statusmsg or ""),
        window = vim.api.nvim_get_current_win(),
        buffer = vim.api.nvim_get_current_buf(),
        state = vim.fn.state(),
        input_seq = watch.input_seq or 0,
        prompt_sequence = watch.prompt_sequence or 0,
    },
}
"#;

const EXPERIMENT_PROMPT_CONSUME_LUA: &str = r#"
local params = vim.json.decode(...)
local expected = params.expected
local watch = package.loaded["nvim_mcp_prompt_watch"] or {}
local function read()
    local mode = vim.api.nvim_get_mode()
    return {
        mode = mode.mode,
        blocking = mode.blocking,
        mode1 = vim.fn.mode(1),
        statusmsg = tostring(vim.v.statusmsg or ""),
        window = vim.api.nvim_get_current_win(),
        buffer = vim.api.nvim_get_current_buf(),
        state = vim.fn.state(),
        input_seq = watch.input_seq or 0,
        prompt_sequence = watch.prompt_sequence or 0,
    }
end
local current = read()
if type(expected) ~= "table" then
    return { data = { performed = false, reason = "invalid_expected" } }
end
for _, key in ipairs({
    "mode",
    "blocking",
    "mode1",
    "statusmsg",
    "window",
    "buffer",
    "state",
    "input_seq",
    "prompt_sequence",
}) do
    if current[key] ~= expected[key] then
        return { data = { performed = false, reason = "prompt_changed", current = current } }
    end
end
if current.mode ~= "r" then
    return { data = { performed = false, reason = "not_hit_enter", current = current } }
end
local again = read()
if again.mode ~= current.mode
    or again.blocking ~= current.blocking
    or again.statusmsg ~= current.statusmsg
    or again.input_seq ~= current.input_seq
    or again.prompt_sequence ~= current.prompt_sequence
then
    return { data = { performed = false, reason = "prompt_changed", current = again } }
end
vim.api.nvim_input("\r")
watch.consumed = (watch.consumed or 0) + 1
return {
    data = {
        performed = true,
        sent = "\r",
        identity = current,
        consumed_total = watch.consumed,
    },
}
"#;

fn attach_step_action(data: &mut Value, action: Value) {
    if let Some(object) = data.as_object_mut() {
        object.insert("action".to_string(), action);
    }
}

fn experiment_refusal_action(reason: &str, source: &str) -> Value {
    json!({
        "attempted": false,
        "performed": false,
        "reason": reason,
        "source": source,
    })
}

async fn experiment_prompt_identity(sandbox: &Sandbox) -> Option<Value> {
    sandbox
        .eval(
            EXPERIMENT_PROMPT_IDENTITY_LUA,
            &json!({}),
            Duration::from_millis(500),
        )
        .await
        .ok()
        .and_then(|value| value.get("data").cloned())
}

async fn experiment_consume_prompt(sandbox: &Sandbox, expected: &Value) -> Value {
    let result = sandbox
        .eval(
            EXPERIMENT_PROMPT_CONSUME_LUA,
            &json!({ "expected": expected }),
            Duration::from_millis(500),
        )
        .await;
    let data = match result {
        Ok(value) => value.get("data").cloned(),
        Err(_) => None,
    };
    let Some(data) = data else {
        return json!({
            "attempted": true,
            "performed": false,
            "reason": "consume_outcome_unknown",
            "source": "experiment_guarded_consume",
        });
    };
    let performed = data.get("performed").and_then(Value::as_bool) == Some(true);
    let reason = if performed {
        "consumed".to_string()
    } else {
        data.get("reason")
            .and_then(Value::as_str)
            .unwrap_or("consume_refused")
            .to_string()
    };
    let mut action = json!({
        "attempted": true,
        "performed": performed,
        "reason": reason,
        "source": "experiment_guarded_consume",
        "sent": if performed { json!("enter") } else { Value::Null },
    });
    if let Some(object) = expected.as_object() {
        action["prompt"] = json!({
            "mode": object.get("mode"),
            "blocking": object.get("blocking"),
            "input_seq": object.get("input_seq"),
        });
    }
    action
}

/// Run a directly submitted Lua/Command step with prompt monitoring and at
/// most one guarded dismissal. The experiment handle owns the only input
/// surface; recorded drafts are rejected before reaching this function.
async fn run_monitored_step(
    sandbox: &Sandbox,
    lua: &str,
    params: Value,
    timeout: Duration,
) -> Result<(Value, Value), (StepStatus, String, Value)> {
    if !sandbox.has_exclusive_prompt_ui() {
        let action = experiment_refusal_action("manual_required", "experiment_monitor");
        return Err((
            StepStatus::Error,
            "auto_dismiss requires an exclusive experiment UI (persistent or terminal backend); manual_required"
                .to_string(),
            json!({
                "error_type": "manual_required",
                "status": "not_started",
                "action": action,
            }),
        ));
    }
    if let Err(error) = sandbox
        .eval(
            EXPERIMENT_PROMPT_WATCH_LUA,
            &json!({}),
            Duration::from_secs(2),
        )
        .await
    {
        return Err((
            StepStatus::Error,
            format!("prompt watch is unavailable: {error}"),
            json!({
                "error_type": "manual_required",
                "status": "not_started",
                "action": experiment_refusal_action("prompt_watch_unavailable", "experiment_monitor"),
            }),
        ));
    }
    let baseline = sandbox
        .client()
        .get_editor_mode(Duration::from_millis(200))
        .await;
    match baseline {
        Ok(mode) => {
            let interpretation =
                crate::server::tools::interpret_editor_mode(&mode.mode, mode.blocking);
            let sample = json!({
                "status": "observed",
                "source": "nvim_get_mode",
                "sampled_at_ms": chrono::Utc::now().timestamp_millis().max(0),
                "mode": mode.mode,
                "blocking": mode.blocking,
                "interpretation": interpretation,
            });
            if interpretation["requires_user_input"] == json!(true) {
                return Err((
                    StepStatus::Error,
                    "an interactive prompt already exists; step was not sent".to_string(),
                    json!({
                        "error_type": "existing_prompt",
                        "status": "not_started",
                        "editor": sample,
                        "action": experiment_refusal_action("existing_prompt", "experiment_monitor"),
                    }),
                ));
            }
        }
        Err(error) => {
            return Err((
                StepStatus::Error,
                format!("the editor baseline could not be observed; step was not sent: {error}"),
                json!({
                    "error_type": "baseline_unavailable",
                    "status": "not_started",
                    "probe_error": error.kind(),
                    "action": experiment_refusal_action("baseline_unavailable", "experiment_monitor"),
                }),
            ));
        }
    }

    let mut rpc = Box::pin(sandbox.eval(lua, &params, timeout));
    let started = tokio::time::Instant::now();
    let mut next_probe = started + Duration::from_millis(500);
    let mut candidate: Option<(String, bool, tokio::time::Instant, Option<Value>)> = None;
    let mut decision_made = false;
    let mut action: Option<Value> = None;
    let mut auto_blocked = false;
    let mut saw_prompt = false;

    let rpc_result = loop {
        tokio::select! {
            result = &mut rpc => break result,
            _ = tokio::time::sleep_until(next_probe) => {
                let mode_result = sandbox.client().get_editor_mode(Duration::from_millis(200)).await;
                let now = tokio::time::Instant::now();
                let mut interval = Duration::from_millis(500);
                match mode_result {
                    Ok(mode) => {
                        let interpretation = crate::server::tools::interpret_editor_mode(&mode.mode, mode.blocking);
                        let requires = interpretation["requires_user_input"] == json!(true);
                        if requires {
                            saw_prompt = true;
                        }
                        if mode.mode == "r" {
                            let matching = candidate.as_ref().is_some_and(|(m, b, _, _)| m == &mode.mode && *b == mode.blocking);
                            if !matching {
                                let identity = experiment_prompt_identity(sandbox).await;
                                candidate = Some((mode.mode.clone(), mode.blocking, now, identity));
                                interval = Duration::from_millis(100);
                            } else if now.saturating_duration_since(candidate.as_ref().unwrap().2) < Duration::from_millis(100) {
                                interval = Duration::from_millis(100);
                            } else {
                                let identity = experiment_prompt_identity(sandbox).await;
                                let stable = candidate.as_ref().unwrap().3.is_some() && identity.is_some() && candidate.as_ref().unwrap().3 == identity;
                                if !stable {
                                    candidate = Some((mode.mode.clone(), mode.blocking, now, identity));
                                    interval = Duration::from_millis(100);
                                } else {
                                    let identity = identity.unwrap();
                                    candidate = Some((mode.mode.clone(), mode.blocking, now, Some(identity.clone())));
                                    if !decision_made {
                                        decision_made = true;
                                        let action_value = if auto_blocked {
                                            experiment_refusal_action("probe_timeout", "probe")
                                        } else {
                                            experiment_consume_prompt(sandbox, &identity).await
                                        };
                                        action = Some(action_value);
                                    }
                                    interval = Duration::from_millis(100);
                                }
                            }
                        } else {
                            candidate = None;
                            if requires && action.is_none() && !decision_made {
                                decision_made = true;
                                action = Some(experiment_refusal_action("not_hit_enter", "experiment_monitor"));
                            }
                            interval = Duration::from_millis(500);
                        }
                    }
                    Err(crate::neovim::NeovimError::Timeout(_)) => {
                        candidate = None;
                        auto_blocked = true;
                    }
                    Err(_) => {
                        candidate = None;
                    }
                }
                next_probe = now + interval;
            }
        }
    };

    let final_action = action.unwrap_or_else(|| {
        if saw_prompt {
            experiment_refusal_action("prompt_changed", "experiment_monitor")
        } else {
            experiment_refusal_action("no_prompt_observed", "experiment_monitor")
        }
    });
    match rpc_result {
        Ok(value) => match probe_data(value) {
            Ok(data) => Ok((data, final_action)),
            Err((status, message)) => Err((
                status,
                message.clone(),
                json!({
                    "error_type": match status {
                        StepStatus::Failed => "assertion_failed",
                        StepStatus::Timeout => "timeout",
                        StepStatus::Error => "step_error",
                        StepStatus::Ok => "ok",
                    },
                    "message": message,
                    "action": final_action,
                }),
            )),
        },
        Err(message) => Err((
            StepStatus::Error,
            message.clone(),
            json!({
                "error_type": "step_error",
                "message": message,
                "action": final_action,
            }),
        )),
    }
}

async fn execute_step(
    sandbox: &Sandbox,
    index: usize,
    step: &Step,
    timeout: Duration,
) -> StepOutcome {
    let started = Instant::now();
    let mut outcome = StepOutcome {
        index,
        kind: step_kind(step),
        status: StepStatus::Ok,
        message: None,
        result: None,
        duration_ms: 0,
    };
    let result: Result<Value, (StepStatus, String)> = match step {
        Step::Open { path } => match sandbox.resolve_experiment_file(path) {
            Ok(resolved) => {
                let resolved = resolved.display().to_string();
                match eval_step(sandbox, OPEN_LUA, json!({ "path": resolved }), timeout).await {
                    Ok(value) => probe_data(value),
                    Err(e) => Err((StepStatus::Error, e)),
                }
            }
            Err(e) => Err((StepStatus::Error, e)),
        },
        Step::Lua { code, auto_dismiss } => {
            if auto_dismiss == &Some(true) {
                match run_monitored_step(sandbox, LUA_STEP, json!({ "code": code }), timeout).await
                {
                    Ok((mut data, action)) => {
                        attach_step_action(&mut data, action);
                        Ok(data)
                    }
                    Err((status, message, evidence)) => {
                        outcome.result = Some(evidence);
                        Err((status, message))
                    }
                }
            } else {
                match eval_step(sandbox, LUA_STEP, json!({ "code": code }), timeout).await {
                    Ok(value) => probe_data(value),
                    Err(e) => Err((StepStatus::Error, e)),
                }
            }
        }
        Step::Command {
            command,
            auto_dismiss,
        } => {
            if auto_dismiss == &Some(true) {
                match run_monitored_step(
                    sandbox,
                    COMMAND_LUA,
                    json!({ "command": command }),
                    timeout,
                )
                .await
                {
                    Ok((mut data, action)) => {
                        attach_step_action(&mut data, action);
                        Ok(data)
                    }
                    Err((status, message, evidence)) => {
                        outcome.result = Some(evidence);
                        Err((status, message))
                    }
                }
            } else {
                match eval_step(sandbox, COMMAND_LUA, json!({ "command": command }), timeout).await
                {
                    Ok(value) => probe_data(value),
                    Err(e) => Err((StepStatus::Error, e)),
                }
            }
        }
        Step::Trigger {
            event,
            pattern,
            data,
        } => {
            let params = json!({ "event": event, "pattern": pattern, "data": data });
            match eval_step(sandbox, TRIGGER_LUA, params, timeout).await {
                Ok(value) => probe_data(value),
                Err(e) => Err((StepStatus::Error, e)),
            }
        }
        Step::Wait {
            condition,
            timeout_ms,
        } => {
            let wait_ms = timeout_ms
                .unwrap_or(DEFAULT_WAIT_MS)
                .min(MAX_STEP_TIMEOUT.as_millis() as u64);
            let limit = Duration::from_millis(wait_ms) + Duration::from_secs(1);
            match eval_step(
                sandbox,
                WAIT_LUA,
                json!({ "condition": condition, "timeout_ms": wait_ms }),
                limit,
            )
            .await
            {
                Ok(value) => match probe_data(value) {
                    Ok(data) => {
                        let satisfied = data
                            .get("satisfied")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        outcome.result = Some(data);
                        if satisfied {
                            Ok(Value::Null)
                        } else {
                            Err((
                                StepStatus::Timeout,
                                format!("condition was not satisfied within {wait_ms} ms"),
                            ))
                        }
                    }
                    Err(e) => Err(e),
                },
                Err(e) => Err((StepStatus::Error, e)),
            }
        }
        Step::Query { probe, params } => run_probe_step(sandbox, probe, params, timeout)
            .await
            .map_err(|e| (StepStatus::Error, e)),
        Step::Reload {
            plugin_dirs,
            module_prefixes,
            setup,
        } => {
            let params = ReloadParams {
                plugin_dirs: plugin_dirs.clone(),
                module_prefixes: module_prefixes.clone(),
                setup: setup.clone(),
            };
            match reload_sandbox(sandbox, &params).await {
                Ok(data) => Ok(data),
                Err(message) => Err((StepStatus::Error, message)),
            }
        }
        Step::Keys { keys, mode } => {
            let mode_str = mode.as_str();
            if let Some(terminal) = sandbox.terminal() {
                let effective = if matches!(mode, KeyInputMode::Insert) {
                    format!("i{keys}<Esc>")
                } else {
                    keys.clone()
                };
                match terminal.write_keys(&effective) {
                    Ok(report) if report.status == "sent" => {
                        outcome.result = Some(json!({
                            "mode": mode_str,
                            "keys": keys,
                            "sent": keys,
                            "write": report.to_json(),
                            "output_seq": terminal.output_seq(),
                            "source": terminal.source(),
                        }));
                        Ok(Value::Null)
                    }
                    Ok(report) => {
                        outcome.result = Some(json!({
                            "mode": mode_str,
                            "keys": keys,
                            "write": report.to_json(),
                            "accepted_bytes": report.accepted_bytes,
                            "total_bytes": report.total_bytes,
                            "status": report.status,
                            "uncertain": report.uncertain,
                            "auto_retry": false,
                            "error_type": "input_outcome_unknown",
                        }));
                        Err((
                            StepStatus::Error,
                            format!(
                                "terminal input outcome is uncertain: accepted {} of {} bytes; not retried",
                                report.accepted_bytes, report.total_bytes
                            ),
                        ))
                    }
                    Err(message) => Err((StepStatus::Error, message)),
                }
            } else if !matches!(mode, KeyInputMode::Insert) {
                if let Err(message) = validate_keys(keys) {
                    outcome.result = Some(json!({ "mode": mode_str, "keys": keys }));
                    Err((StepStatus::Error, message))
                } else {
                    match eval_step(
                        sandbox,
                        KEYS_LUA,
                        json!({ "mode": mode_str, "keys": keys }),
                        timeout,
                    )
                    .await
                    {
                        Ok(value) => probe_data(value),
                        Err(e) => Err((StepStatus::Error, e)),
                    }
                }
            } else {
                match eval_step(
                    sandbox,
                    KEYS_LUA,
                    json!({ "mode": mode_str, "keys": keys }),
                    timeout,
                )
                .await
                {
                    Ok(value) => probe_data(value),
                    Err(e) => Err((StepStatus::Error, e)),
                }
            }
        }
        Step::Tests {
            runner,
            file,
            scope,
            project_dir,
            case_id,
            line,
            timeout_ms: tests_timeout_ms,
            cursor,
            limit,
        } => {
            let request = TestRunRequest {
                runner: *runner,
                file: file.clone(),
                scope: scope.unwrap_or_default(),
                project_dir: project_dir.clone(),
                case_id: case_id.clone(),
                line: *line,
                timeout_ms: *tests_timeout_ms,
            };
            match run_tests(sandbox, &request).await {
                Ok(report) => {
                    let records = report.failure_records();
                    let cursor = cursor.unwrap_or(0);
                    let limit = page_size(*limit);
                    let page = bound_records(&records, cursor, limit);
                    let mut data = report.summary_json();
                    if let Some(object) = data.as_object_mut() {
                        object.insert("failures".to_string(), Value::Array(page.records.clone()));
                        object.insert(
                            "page".to_string(),
                            page.page_info(cursor, limit, records.len()),
                        );
                    }
                    outcome.result = Some(data.clone());
                    let status = report.status();
                    if report.timed_out {
                        Err((
                            StepStatus::Timeout,
                            format!(
                                "test run timed out after {} ms; completed cases were kept in result",
                                report.timeout_ms
                            ),
                        ))
                    } else if status == "error" || !report.parsed {
                        Err((
                            StepStatus::Error,
                            format!(
                                "test run ended with status {status}: {}; see result for details",
                                report.reason
                            ),
                        ))
                    } else if status == "failed" {
                        Err((
                            StepStatus::Failed,
                            format!(
                                "tests failed: {} failed, {} errors; see result.failures",
                                report.counts.fail, report.counts.error
                            ),
                        ))
                    } else if status != "passed" {
                        Err((
                            StepStatus::Failed,
                            format!(
                                "test run did not pass (status {status}, reason {}); {} pass, {} skip",
                                report.reason, report.counts.pass, report.counts.skip
                            ),
                        ))
                    } else {
                        Ok(Value::Null)
                    }
                }
                Err(error) => Err((StepStatus::Error, error.message())),
            }
        }
        Step::Screen {
            width,
            height,
            frame_id,
            region,
            cursor,
            limit,
            max_bytes,
        } => {
            let cursor = cursor.unwrap_or(0);
            let result = if sandbox.terminal.is_some() {
                terminal_screen_page(
                    sandbox,
                    frame_id.as_deref(),
                    *width,
                    *height,
                    *region,
                    cursor,
                    *limit,
                    *max_bytes,
                    index,
                    timeout,
                )
                .await
            } else if sandbox.ui.is_persistent() {
                persistent_screen_page(
                    sandbox,
                    frame_id.as_deref(),
                    *width,
                    *height,
                    *region,
                    cursor,
                    *limit,
                    *max_bytes,
                    index,
                    timeout,
                )
                .await
            } else if let Some(frame_id) = frame_id {
                sandbox
                    .ui
                    .get(frame_id)
                    .map_err(history_failure)
                    .and_then(|frame| {
                        screen_page_for_frame(
                            sandbox, &frame, *region, cursor, *limit, *max_bytes, index,
                        )
                    })
            } else {
                let defaults = (sandbox.spec.cols(), sandbox.spec.rows());
                let (width, height) = screen_dimensions(*width, *height, defaults);
                match capture_temporary_screen(sandbox, width, height, timeout).await {
                    Ok((frame, cleanup)) => {
                        match screen_page_for_frame(
                            sandbox, &frame, *region, cursor, *limit, *max_bytes, index,
                        ) {
                            Ok(mut page) => {
                                if let Some(map) = page.as_object_mut() {
                                    map.insert("cleanup".to_string(), cleanup.clone());
                                    if let Some(detach_error) =
                                        cleanup.get("detach_error").filter(|value| !value.is_null())
                                    {
                                        map.insert(
                                            "detach_error".to_string(),
                                            detach_error.clone(),
                                        );
                                    }
                                    if let Some(redraw_error) =
                                        cleanup.get("redraw_error").filter(|value| !value.is_null())
                                    {
                                        map.insert(
                                            "redraw_error".to_string(),
                                            redraw_error.clone(),
                                        );
                                    }
                                }
                                Ok(page)
                            }
                            Err(error) => Err(error),
                        }
                    }
                    Err((status, message, result)) => Err((status, message, result)),
                }
            };
            match result {
                Ok(data) => Ok(data),
                Err((status, message, result)) => {
                    outcome.result = result;
                    Err((status, message))
                }
            }
        }
        Step::ScreenWait {
            condition,
            text,
            pattern,
            region,
            since,
            timeout_ms,
            idle_ms,
        } => {
            let wait_result = if sandbox.terminal.is_some() {
                terminal_wait_step(
                    sandbox,
                    index,
                    condition,
                    text.as_deref(),
                    pattern.as_deref(),
                    *region,
                    since.as_deref(),
                    *timeout_ms,
                    *idle_ms,
                )
                .await
            } else {
                screen_wait_step(
                    sandbox,
                    index,
                    condition,
                    text.as_deref(),
                    pattern.as_deref(),
                    *region,
                    since.as_deref(),
                    *timeout_ms,
                    *idle_ms,
                )
                .await
            };
            let mut wait_result = wait_result;
            match &mut wait_result {
                Ok(data) => augment_wait_evidence(
                    sandbox,
                    index,
                    condition,
                    text.as_deref(),
                    pattern.as_deref(),
                    region.as_ref(),
                    data,
                ),
                Err((_, _, result)) => {
                    if let Some(data) = result.as_mut() {
                        augment_wait_evidence(
                            sandbox,
                            index,
                            condition,
                            text.as_deref(),
                            pattern.as_deref(),
                            region.as_ref(),
                            data,
                        );
                    }
                }
            }
            match wait_result {
                Ok(data) => Ok(data),
                Err((status, message, result)) => {
                    outcome.result = result;
                    Err((status, message))
                }
            }
        }
        Step::ScreenDiff { base, target } => {
            if let Some(base) = base.as_deref() {
                match sandbox.ui.diff(base, target.as_deref()) {
                    Ok(diff) => Ok(diff.to_json()),
                    Err(error) => {
                        let (status, message, result) = history_failure(error);
                        outcome.result = result;
                        Err((status, message))
                    }
                }
            } else {
                let evidence = json!({
                    "error_type": "invalid_params",
                    "message": "screen_diff requires a base frame reference",
                });
                outcome.result = Some(evidence);
                Err((
                    StepStatus::Error,
                    "screen_diff requires a base frame reference".to_string(),
                ))
            }
        }
        Step::ScreenAssert {
            frame_id,
            path,
            op,
            value,
            text,
            pattern,
            region,
            text_at,
            condition,
            line,
            col,
            mode,
            cursor_row,
            cursor_col,
            cursor,
            float_path,
            float_visible,
            window,
            count,
            relative,
            anchor,
            row,
            width,
            height,
            border,
            message,
            query,
        } => {
            let args = ScreenAssertArgs {
                frame_id: frame_id.clone(),
                path: path.clone(),
                op: *op,
                value: value.clone(),
                text: text.clone(),
                pattern: pattern.clone(),
                region: *region,
                text_at: text_at.clone(),
                condition: condition.clone(),
                line: *line,
                col: *col,
                mode: mode.clone(),
                cursor_row: *cursor_row,
                cursor_col: *cursor_col,
                cursor: cursor.clone(),
                float_path: float_path.clone(),
                float_visible: *float_visible,
                window: *window,
                count: *count,
                relative: relative.clone(),
                anchor: anchor.clone(),
                row: row.clone(),
                width: *width,
                height: *height,
                border: border.clone(),
                message: message.clone(),
                query: query.clone(),
            };
            match screen_assert_step(sandbox, index, args, timeout, started).await {
                Ok(data) => Ok(data),
                Err((status, message, result)) => {
                    outcome.result = result;
                    Err((status, message))
                }
            }
        }
        Step::Resize {
            width,
            height,
            cols,
            rows,
        } => {
            let backend = sandbox.spec.ui_backend();
            let requested_width = width.or(*cols);
            let requested_height = height.or(*rows);
            if backend == UiBackend::Persistent {
                let (current_w, current_h) = sandbox.ui.attached_size();
                let (w, h) =
                    screen_dimensions(requested_width, requested_height, (current_w, current_h));
                match resize_persistent_screen(sandbox, w, h, timeout).await {
                    Ok(frame) => sandbox
                        .ui
                        .page(Some(&frame.frame_id), 0, None, None)
                        .map(|mut page| {
                            if let Some(map) = page.as_object_mut() {
                                map.insert("resized".to_string(), json!(true));
                                map.insert(
                                    "requested".to_string(),
                                    json!({ "width": w, "height": h }),
                                );
                            }
                            page
                        })
                        .map_err(|error| {
                            let (status, message, result) = history_failure(error);
                            outcome.result = result;
                            (status, message)
                        }),
                    Err((status, message, result)) => {
                        outcome.result = result;
                        Err((status, message))
                    }
                }
            } else if backend == UiBackend::Pty || backend == UiBackend::Kitty {
                if let Some(terminal) = sandbox.terminal() {
                    let (current_w, current_h) = terminal.size();
                    let (w, h) = screen_dimensions(
                        requested_width,
                        requested_height,
                        (current_w, current_h),
                    );
                    match terminal.resize(w, h, timeout).await {
                        Ok(data) => {
                            let mut data = data;
                            if let Some(map) = data.as_object_mut() {
                                map.insert("resized".to_string(), json!(true));
                            }
                            match terminal.sync_frame(&sandbox.ui, false, timeout).await {
                                Ok(frame) => {
                                    if let Some(map) = data.as_object_mut() {
                                        map.insert("frame_id".to_string(), json!(frame.frame_id));
                                        map.insert("seq".to_string(), json!(frame.seq));
                                        map.insert(
                                            "columns_source".to_string(),
                                            json!(frame.columns_source),
                                        );
                                        map.insert(
                                            "cursor_available".to_string(),
                                            json!(frame.cursor_available),
                                        );
                                    }
                                }
                                Err(message) => {
                                    if let Some(map) = data.as_object_mut() {
                                        map.insert(
                                            "frame_error".to_string(),
                                            json!({
                                                "message": message,
                                                "resync_required": true,
                                            }),
                                        );
                                    }
                                }
                            }
                            Ok(data)
                        }
                        Err(message) => {
                            outcome.result = Some(json!({
                                "error_type": "terminal_resize_failed",
                                "message": message,
                                "actual": { "cols": terminal.size().0, "rows": terminal.size().1 },
                            }));
                            Err((StepStatus::Error, message))
                        }
                    }
                } else {
                    let evidence = json!({
                        "error_type": "terminal_not_ready",
                        "message": "the managed terminal is not available",
                    });
                    outcome.result = Some(evidence);
                    Err((
                        StepStatus::Error,
                        "the managed terminal is not available".to_string(),
                    ))
                }
            } else {
                let evidence = json!({
                    "error_type": "unsupported_capability",
                    "message": format!("resize is not supported by the {} backend", backend.as_str()),
                    "backend": backend.as_str(),
                });
                outcome.result = Some(evidence);
                Err((
                    StepStatus::Error,
                    format!(
                        "resize is not supported by the {} backend",
                        backend.as_str()
                    ),
                ))
            }
        }
        Step::Assert {
            query,
            lua,
            path,
            op,
            value,
            message,
        } => {
            let subject = if let Some(query) = query {
                run_probe_step(sandbox, &query.probe, &query.params, timeout)
                    .await
                    .map_err(|e| (StepStatus::Error, e))
            } else if let Some(expression) = lua {
                match eval_step(
                    sandbox,
                    EXPR_LUA,
                    json!({ "expression": expression }),
                    timeout,
                )
                .await
                {
                    Ok(value) => probe_data(value)
                        .map(|data| data.get("value").cloned().unwrap_or(Value::Null)),
                    Err(e) => Err((StepStatus::Error, e)),
                }
            } else {
                Err((StepStatus::Error, "assert needs query or lua".to_string()))
            };
            match subject {
                Ok(subject) => {
                    let actual = match path {
                        Some(path) => extract_path(&subject, path),
                        None => Some(subject.clone()),
                    };
                    outcome.result = Some(json!({ "actual": actual, "expected": value }));
                    match compare(*op, actual.as_ref(), value.as_ref()) {
                        Ok(()) => Ok(Value::Null),
                        Err(reason) => Err((
                            StepStatus::Failed,
                            match message {
                                Some(message) => format!("{message}: {reason}"),
                                None => reason,
                            },
                        )),
                    }
                }
                Err(e) => Err(e),
            }
        }
    };

    match result {
        Ok(value) => {
            if !value.is_null() && outcome.result.is_none() {
                outcome.result = Some(value);
            }
        }
        Err((status, message)) => {
            outcome.status = status;
            if outcome.result.is_none() {
                outcome.result = Some(json!({
                    "error_type": match status {
                        StepStatus::Failed => "assertion_failed",
                        StepStatus::Timeout => "timeout",
                        StepStatus::Error => "step_error",
                        StepStatus::Ok => "ok",
                    },
                    "message": message,
                }));
            }
            outcome.message = Some(message);
        }
    }
    outcome.duration_ms = started.elapsed().as_millis() as u64;
    outcome
}

pub(crate) fn probe_data(value: Value) -> Result<Value, (StepStatus, String)> {
    if let Some(error) = value.get("error") {
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("step failed")
            .to_string();
        return Err((StepStatus::Error, message));
    }
    Ok(value.get("data").cloned().unwrap_or(Value::Null))
}

fn resolve_step_reference(
    raw: &str,
    current_index: usize,
    frames: &std::collections::HashMap<usize, String>,
) -> Result<String, (StepStatus, String, Option<Value>)> {
    let Some(rest) = raw.strip_prefix("step:") else {
        return Ok(raw.to_string());
    };
    let target = match rest.parse::<usize>() {
        Ok(target) => target,
        Err(_) => {
            let message = format!("invalid step frame reference: {raw}");
            let evidence = json!({
                "error_type": "invalid_step_reference",
                "message": message,
                "reference": raw,
                "step": current_index,
            });
            return Err((StepStatus::Error, message, Some(evidence)));
        }
    };
    if target >= current_index {
        let message =
            format!("frame reference {raw} names a future or current step (step {current_index})");
        let evidence = json!({
            "error_type": "future_frame",
            "message": message,
            "reference": raw,
            "step": current_index,
            "referenced_step": target,
        });
        return Err((StepStatus::Error, message, Some(evidence)));
    }
    if let Some(frame_id) = frames.get(&target) {
        return Ok(frame_id.clone());
    }
    let message =
        format!("frame reference {raw} does not name a completed frame-producing step in this run");
    let evidence = json!({
        "error_type": "invalid_frame_reference",
        "message": message,
        "reference": raw,
        "step": current_index,
        "referenced_step": target,
    });
    Err((StepStatus::Error, message, Some(evidence)))
}

fn resolve_step_slot(
    slot: &mut Option<String>,
    current_index: usize,
    frames: &std::collections::HashMap<usize, String>,
) -> Result<(), (StepStatus, String, Option<Value>)> {
    if let Some(raw) = slot.as_deref() {
        let resolved = resolve_step_reference(raw, current_index, frames)?;
        *slot = Some(resolved);
    }
    Ok(())
}

fn resolve_step_references(
    step: &mut Step,
    current_index: usize,
    frames: &std::collections::HashMap<usize, String>,
) -> Result<(), (StepStatus, String, Option<Value>)> {
    match step {
        Step::Screen { frame_id, .. } => {
            resolve_step_slot(frame_id, current_index, frames)?;
        }
        Step::ScreenWait { since, .. } => {
            resolve_step_slot(since, current_index, frames)?;
        }
        Step::ScreenDiff { base, target } => {
            resolve_step_slot(base, current_index, frames)?;
            resolve_step_slot(target, current_index, frames)?;
        }
        Step::ScreenAssert { frame_id, .. } => {
            resolve_step_slot(frame_id, current_index, frames)?;
        }
        _ => {}
    }
    Ok(())
}

/// Run steps against a sandbox. The run stops at the first step that does
/// not succeed.
pub async fn run_steps(sandbox: &Sandbox, steps: &[Step], timeout: Duration) -> RunReport {
    let timeout = timeout.clamp(Duration::from_millis(100), MAX_STEP_TIMEOUT);
    let mut outcomes = Vec::new();
    let mut failed_index = None;
    let mut step_frames: std::collections::HashMap<usize, String> =
        std::collections::HashMap::new();

    for (index, original) in steps.iter().enumerate() {
        let mut step = original.clone();
        if let Err((status, message, result)) =
            resolve_step_references(&mut step, index, &step_frames)
        {
            let outcome = StepOutcome {
                index,
                kind: step_kind(&step),
                status,
                message: Some(message),
                result,
                duration_ms: 0,
            };
            outcomes.push(outcome);
            failed_index = Some(index);
            break;
        }
        let outcome = execute_step(sandbox, index, &step, timeout).await;
        let status = outcome.status;
        if status == StepStatus::Ok
            && let Some(frame_id) = outcome
                .result
                .as_ref()
                .and_then(|result| result.get("frame_id"))
                .and_then(Value::as_str)
        {
            step_frames.insert(index, frame_id.to_string());
        }
        outcomes.push(outcome);
        if status != StepStatus::Ok {
            failed_index = Some(index);
            break;
        }
    }

    RunReport {
        steps: outcomes,
        completed: failed_index.is_none(),
        failed_index,
        messages: messages_tail(sandbox).await,
    }
}

const HEALTH_LUA: &str = r##"
local params = vim.json.decode(...)
local name = params.component
if name == "" or not name:match("^[%w_.-]+$") then
    return { error = { code = "invalid_params", message = "invalid component name" } }
end

local function collect_extras()
    local startup_messages = {}
    local ok_msg, msg_out = pcall(function()
        return vim.api.nvim_exec2("messages", { output = true }).output or ""
    end)
    if ok_msg then
        for line in tostring(msg_out):gmatch("[^\r\n]+") do
            if line ~= "" then
                table.insert(startup_messages, line)
            end
        end
    end
    local lazy_installed = false
    local ok_rtp, rtp_files = pcall(vim.api.nvim_get_runtime_file, "lua/lazy/init.lua", false)
    if ok_rtp and type(rtp_files) == "table" and #rtp_files > 0 then
        lazy_installed = true
    end
    local lazy_loaded = package.loaded["lazy"] ~= nil
    if lazy_loaded then
        lazy_installed = true
    end
    local status
    if not lazy_installed then
        status = "not_installed"
    elseif lazy_loaded then
        status = "loaded"
    else
        status = "deferred"
    end
    local load_errors = {}
    if type(vim.g.nvim_mcp_debug_load_errors) == "table" then
        load_errors = vim.g.nvim_mcp_debug_load_errors
    end
    return {
        startup_messages = startup_messages,
        plugins = {
            lazy = {
                installed = lazy_installed,
                loaded = lazy_loaded,
                status = status,
                load_errors = load_errors,
            },
        },
    }
end

local function with_extras(data)
    local extras = collect_extras()
    for key, value in pairs(extras) do
        data[key] = value
    end
    return { data = data }
end

-- Health modules live under health.<name> or vim.<name>.health, depending on
-- the Neovim version.
local candidates = {
    "health." .. name,
    "vim." .. name .. ".health",
    "vim." .. name:gsub("^vim%.", "") .. ".health",
}
local has_lua = false
for _, module in ipairs(candidates) do
    if pcall(require, module) then
        has_lua = true
        break
    end
end
local has_vim = vim.fn.exists("*health#" .. name .. "#check") == 1
if not has_lua and not has_vim then
    return with_extras({ status = "component_missing", component = name, report = {}, errors = 0, warnings = 0 })
end
local ok, err = pcall(vim.cmd, "checkhealth " .. name)
if not ok then
    return with_extras({ status = "check_failed", component = name, message = tostring(err), report = {}, errors = 0, warnings = 0 })
end
-- The checks run asynchronously and the buffer becomes read-only when they
-- are done.
local buf = vim.api.nvim_get_current_buf()
vim.wait(10000, function()
    return not vim.bo[buf].modifiable
end, 20)
local lines = vim.api.nvim_buf_get_lines(buf, 0, -1, false)
local errors, warnings, report = 0, 0, {}
for _, line in ipairs(lines) do
    local level = line:match("^%s*%-?%s*(%u+):")
    if level == "ERROR" then
        errors = errors + 1
    elseif level == "WARNING" then
        warnings = warnings + 1
    end
    if line ~= "" then
        table.insert(report, line)
    end
end
return with_extras({ status = "checked", component = name, report = report, errors = errors, warnings = warnings })
"##;

/// Run a health check for one component in a separate child process.
#[allow(dead_code)]
#[allow(clippy::result_large_err)]
pub async fn check_health(
    spec: &SandboxSpec,
    component: &str,
    timeout: Duration,
) -> Result<Value, SandboxError> {
    let resolved = resolve(spec).map_err(|message| SandboxError {
        stage: "plan",
        message,
        log_tail: None,
        cleanup: Default::default(),
        pid: None,
        residual_pid: None,
    })?;
    check_health_resolved(spec, &resolved, component, timeout).await
}

/// Run a health check from inputs already resolved and verified by the caller.
#[allow(clippy::result_large_err)]
pub async fn check_health_resolved(
    spec: &SandboxSpec,
    resolved: &ResolvedInput,
    component: &str,
    timeout: Duration,
) -> Result<Value, SandboxError> {
    let id = format!("health-{}", component.replace(['.', '/'], "-"));
    let mut sandbox = Sandbox::create_resolved(&id, spec, resolved, &Default::default()).await?;
    let result = sandbox
        .eval(HEALTH_LUA, &json!({ "component": component }), timeout)
        .await;
    let cleanup = sandbox.destroy().await;
    let mut report = match result {
        Ok(value) => value
            .get("data")
            .cloned()
            .unwrap_or_else(|| json!({ "status": "check_failed" })),
        Err(e) => {
            let lower = e.to_ascii_lowercase();
            let status = if lower.contains("timeout") || lower.contains("no answer within") {
                "timeout"
            } else {
                "check_failed"
            };
            json!({ "status": status, "message": e })
        }
    };
    if let Some(object) = report.as_object_mut() {
        object.insert("cleanup".to_string(), json!(cleanup));
        object.insert("collected_at".to_string(), json!(now_rfc3339()));
    }
    Ok(report)
}

/// Optional confirmation attached to `debug_reproduce_issue` when executing a
/// why-reviewed replay draft. The existing `experiment_id` and `steps` fields
/// stay required; older callers simply omit this object.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
pub struct DraftConfirmation {
    /// Capture session that produced the draft
    pub session_id: String,
    /// Hash returned by debug_session action=draft
    pub draft_hash: String,
    /// Trust digest of the executing experiment configuration
    pub config_digest: String,
    /// Must be true to execute reviewed steps
    #[serde(default)]
    pub confirm: Option<bool>,
}

#[derive(Debug, Clone)]
pub struct StoredDraft {
    pub draft_hash: String,
    pub steps: Vec<Value>,
    pub gaps: Vec<Value>,
    pub required_confirmations: Vec<String>,
    pub auto_executable: bool,
    pub from_seq: u64,
    pub to_seq: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct BuiltDraft {
    pub stored: StoredDraft,
    pub step_events: Vec<Value>,
    pub candidate_assertions: Vec<Value>,
    pub ui_evidence: Vec<Value>,
    pub capture_config_digest: String,
}

const DRAFT_UI_MARKER_PREFIX: &str = "REGRESSION:";

fn normalize_step(value: Value) -> Result<Value, String> {
    let step: Step = serde_json::from_value(value)
        .map_err(|error| format!("draft produced an invalid step: {error}"))?;
    serde_json::to_value(step).map_err(|error| error.to_string())
}

fn key_lhs_for_action(filters: Option<&Value>, action: &str) -> Option<String> {
    let allowlist = filters
        .and_then(|filters| {
            filters
                .get("keymap_allowlist")
                .or_else(|| filters.get("keymaps"))
        })?
        .as_array()?;
    for item in allowlist {
        match item {
            Value::String(lhs) if lhs == action => return Some(lhs.clone()),
            Value::Object(map) => {
                let item_action = map
                    .get("action")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if item_action == action
                    && let Some(lhs) = map.get("lhs").and_then(Value::as_str)
                {
                    return Some(lhs.to_string());
                }
            }
            _ => {}
        }
    }
    None
}

/// Convert a bounded recorded range into a reviewable draft. Only allowlisted
/// selected keys, a trusted UI marker convention and candidate screen
/// assertions become steps; anything missing, untrusted or ambiguous becomes a
/// gap and blocks automatic execution. Log text and event timings are never
/// converted into commands or fixed sleeps.
pub fn build_replay_draft(
    session_id: &str,
    target: &Value,
    filters: Option<&Value>,
    events: &[Value],
    ui_frames: &[Value],
    range: (u64, Option<u64>),
    extra_gaps: Vec<Value>,
) -> BuiltDraft {
    let (from_seq, to_seq) = range;
    let mut steps: Vec<Value> = Vec::new();
    let mut step_events: Vec<Value> = Vec::new();
    let mut gaps: Vec<Value> = extra_gaps;
    let mut candidate_assertions: Vec<Value> = Vec::new();
    let ui_evidence: Vec<Value> = ui_frames
        .iter()
        .map(|frame| {
            json!({
                "ui_frame_id": frame.get("ui_frame_id").cloned().unwrap_or(Value::Null),
                "frame_id": frame.get("frame_id").cloned().unwrap_or(Value::Null),
                "seq": frame.get("seq").cloned().unwrap_or(Value::Null),
                "captured_after_receive_seq": frame.get("captured_after_receive_seq").cloned().unwrap_or(Value::Null),
            })
        })
        .collect();
    let mut ordered: Vec<&Value> = events
        .iter()
        .filter(|event| {
            let seq = event
                .get("receive_seq")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            seq >= from_seq && to_seq.is_none_or(|end| seq <= end)
        })
        .collect();
    ordered.sort_by_key(|event| {
        event
            .get("receive_seq")
            .and_then(Value::as_u64)
            .unwrap_or(0)
    });
    for event in ordered {
        let seq = event.get("receive_seq").cloned().unwrap_or(Value::Null);
        match event.get("type").and_then(Value::as_str).unwrap_or("") {
            "key" => {
                let action = event
                    .get("action")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let mapping = event
                    .get("mapping")
                    .and_then(Value::as_str)
                    .unwrap_or("unresolved");
                if mapping != "selected" {
                    gaps.push(json!({
                        "kind": "unresolved_key_mapping",
                        "receive_seq": seq,
                        "action": action,
                        "mapping": mapping,
                        "reason": "only selected allowlisted normal-mode mappings are converted to replay keys",
                    }));
                    continue;
                }
                let Some(lhs) = key_lhs_for_action(filters, &action) else {
                    gaps.push(json!({
                        "kind": "unknown_key_action",
                        "receive_seq": seq,
                        "action": action,
                        "reason": "key action has no matching allowlist lhs in this capture",
                    }));
                    continue;
                };
                match normalize_step(json!({"type": "keys", "keys": lhs, "mode": "input"})) {
                    Ok(step) => {
                        let index = steps.len();
                        steps.push(step);
                        step_events.push(json!({
                            "step_index": index,
                            "source": "key",
                            "event_ids": [seq],
                            "action": action,
                            "lhs": lhs,
                        }));
                    }
                    Err(error) => gaps.push(json!({
                        "kind": "invalid_step",
                        "receive_seq": seq,
                        "reason": error,
                    })),
                }
            }
            "coverage_gap" => gaps.push(json!({
                "kind": "coverage_gap",
                "receive_seq": seq,
                "channel": event.get("channel").cloned().unwrap_or(Value::Null),
                "reason": event.get("reason").cloned().unwrap_or(Value::Null),
                "detail": event.get("detail").cloned().unwrap_or(Value::Null),
            })),
            "error" => gaps.push(json!({
                "kind": "untrusted_error_log",
                "receive_seq": seq,
                "reason": "error log text is evidence only and is never converted into a replay command",
            })),
            "event" | "marker" => {
                // Event/marker metadata is trusted evidence; UI transitions
                // are handled from the captured frame below rather than by
                // replaying arbitrary event payloads or timing gaps.
            }
            "hit" | "call_enter" | "call_return" | "call_incomplete" => gaps.push(json!({
                "kind": "non_replayable_evidence",
                "receive_seq": seq,
                "event_type": event.get("type").cloned().unwrap_or(Value::Null),
                "reason": "call/breakpoint evidence cannot be converted into a replay operation",
            })),
            other => gaps.push(json!({
                "kind": "unrecognized_event",
                "receive_seq": seq,
                "event_type": other,
                "reason": "this event type is not a recognized trusted fixture action",
            })),
        }
    }
    // Trusted fixture UI markers become conditional waits + candidate
    // assertions after the wait; no fixed sleeps are generated. Only bounded
    // frames selected for the requested range participate here.
    let mut seen_markers = Vec::new();
    for frame in ui_frames {
        let Some(lines) = frame.get("lines").and_then(Value::as_array) else {
            continue;
        };
        let frame_evidence_id = frame.get("ui_frame_id").cloned().unwrap_or(Value::Null);
        let frame_id = frame.get("frame_id").cloned().unwrap_or(Value::Null);
        let frame_seq = frame.get("seq").cloned().unwrap_or(Value::Null);
        for line in lines {
            let Some(text) = line.as_str() else {
                continue;
            };
            let Some(start) = text.find(DRAFT_UI_MARKER_PREFIX) else {
                continue;
            };
            let marker = text[start..]
                .trim()
                .trim_end_matches(|c: char| {
                    c.is_whitespace()
                        || matches!(
                            c,
                            '|' | '│' | '┃' | '║' | '─' | '┌' | '┐' | '└' | '┘' | '├' | '┤'
                        )
                })
                .to_string();
            if seen_markers.iter().any(|seen| seen == &marker) || seen_markers.len() >= 4 {
                continue;
            }
            seen_markers.push(marker.clone());
            match normalize_step(json!({
                "type": "screen_wait",
                "condition": "text_present",
                "text": marker,
                "timeout_ms": 2000,
            })) {
                Ok(wait_step) => {
                    let wait_index = steps.len();
                    steps.push(wait_step);
                    step_events.push(json!({
                        "step_index": wait_index,
                        "source": "ui_frame",
                        "ui_frame_id": frame_evidence_id,
                        "frame_id": frame_id,
                        "ui_seq": frame_seq,
                        "event_ids": [],
                        "marker": marker,
                    }));
                    match normalize_step(json!({
                        "type": "screen_assert",
                        "frame_id": format!("step:{wait_index}"),
                        "text": marker,
                    })) {
                        Ok(assert_step) => {
                            let assert_index = steps.len();
                            candidate_assertions.push(json!({
                                "step_index": assert_index,
                                "type": "screen_assert",
                                "text": marker,
                                "ui_frame_id": frame_evidence_id,
                                "frame_id": frame_id,
                                "ui_seq": frame_seq,
                                "reason": "trusted captured UI marker remained visible after the conditional wait",
                            }));
                            steps.push(assert_step);
                            step_events.push(json!({
                                "step_index": assert_index,
                                "source": "ui_frame",
                                "ui_frame_id": frame_evidence_id,
                                "frame_id": frame_id,
                                "ui_seq": frame_seq,
                                "event_ids": [],
                                "marker": marker,
                            }));
                        }
                        Err(error) => gaps.push(json!({
                            "kind": "invalid_assertion",
                            "reason": error,
                        })),
                    }
                }
                Err(error) => gaps.push(json!({
                    "kind": "invalid_step",
                    "reason": error,
                })),
            }
        }
    }
    if steps.is_empty() && gaps.is_empty() {
        gaps.push(json!({
            "kind": "no_convertible_events",
            "reason": "the requested range contains no recognized trusted fixture action or UI assertion",
        }));
    }
    let mut required_confirmations = vec![
        "confirm_draft_hash".to_string(),
        "confirm_trusted_configuration".to_string(),
    ];
    if !gaps.is_empty() {
        required_confirmations.push("review_gaps_before_replay".to_string());
    }
    if !candidate_assertions.is_empty() {
        required_confirmations.push("review_ui_candidate_assertions".to_string());
    }
    let auto_executable = gaps.is_empty();
    let capture_config_digest = {
        let payload = json!({
            "target": target,
            "filters": filters,
        });
        blake3::hash(&serde_json::to_vec(&payload).unwrap_or_default())
            .to_hex()
            .to_string()
    };
    let hash_payload = json!({
        "session_id": session_id,
        "target": target,
        "from_seq": from_seq,
        "to_seq": to_seq,
        "steps": steps,
        "step_events": step_events,
        "gaps": gaps,
        "candidate_assertions": candidate_assertions,
        "ui_evidence": ui_evidence,
        "required_confirmations": required_confirmations,
        "auto_executable": auto_executable,
        "capture_config_digest": capture_config_digest,
    });
    let draft_hash = blake3::hash(&serde_json::to_vec(&hash_payload).unwrap_or_default())
        .to_hex()
        .to_string();
    let stored = StoredDraft {
        draft_hash: draft_hash.clone(),
        steps,
        gaps,
        required_confirmations,
        auto_executable,
        from_seq,
        to_seq,
    };
    BuiltDraft {
        stored,
        step_events,
        candidate_assertions,
        ui_evidence,
        capture_config_digest,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_step_deserializes_by_type() {
        let steps: Vec<Step> = serde_json::from_value(json!([
            {"type": "open", "path": "main.go"},
            {"type": "trigger", "event": "BufWritePre"},
            {"type": "wait", "condition": "vim.g.done", "timeout_ms": 100},
            {"type": "query", "probe": "autocmd", "params": {"event": "BufWritePre"}},
            {"type": "assert", "query": {"probe": "autocmd", "params": {"event": "BufWritePre"}},
             "path": "definitions", "op": "eq", "value": 2},
        ]))
        .unwrap();
        assert_eq!(steps.len(), 5);
        assert!(
            matches!(&steps[4], Step::Assert { op: AssertOp::Eq, path: Some(p), .. } if p == "definitions")
        );
    }

    #[test]
    fn test_step_kind_covers_new_steps_and_rejects_unknown_types() {
        let reload: Step = serde_json::from_value(json!({"type": "reload"})).unwrap();
        let keys: Step = serde_json::from_value(json!({"type": "keys", "keys": "<CR>"})).unwrap();
        let tests: Step =
            serde_json::from_value(json!({"type": "tests", "file": "a.lua"})).unwrap();
        let screen: Step = serde_json::from_value(json!({"type": "screen"})).unwrap();
        assert_eq!(step_kind(&reload), "reload");
        assert_eq!(step_kind(&keys), "keys");
        assert_eq!(step_kind(&tests), "tests");
        assert_eq!(step_kind(&screen), "screen");
        assert!(serde_json::from_value::<Step>(json!({"type": "not_a_step"})).is_err());
        assert!(validate_keys("<CR>gg").is_ok());
        assert!(validate_keys("<C-w>").is_ok());
        assert!(validate_keys("<Nope>").is_err());
        assert!(validate_keys("<CR").is_ok());
    }

    #[test]
    fn test_extract_path_walks_objects_and_arrays() {
        let value = json!({"definitions": [{"lhs": "gd"}, {"lhs": "gD"}], "count": 2});
        assert_eq!(extract_path(&value, "count"), Some(json!(2)));
        assert_eq!(extract_path(&value, "definitions.1.lhs"), Some(json!("gD")));
        assert_eq!(extract_path(&value, "definitions.5"), None);
        assert_eq!(extract_path(&value, "missing"), None);
        assert_eq!(extract_path(&value, ""), Some(value));
    }

    #[test]
    fn test_compare_operators() {
        assert!(compare(AssertOp::Eq, Some(&json!(2)), Some(&json!(2))).is_ok());
        assert!(compare(AssertOp::Eq, Some(&json!(2)), Some(&json!(3))).is_err());
        assert!(compare(AssertOp::Eq, Some(&json!(2.0)), Some(&json!(2))).is_ok());
        assert!(compare(AssertOp::Ne, Some(&json!("a")), Some(&json!("b"))).is_ok());
        assert!(compare(AssertOp::Gt, Some(&json!(3)), Some(&json!(2))).is_ok());
        assert!(compare(AssertOp::Le, Some(&json!(3)), Some(&json!(2))).is_err());
        assert!(
            compare(
                AssertOp::Contains,
                Some(&json!("hello")),
                Some(&json!("ell"))
            )
            .is_ok()
        );
        assert!(
            compare(
                AssertOp::Contains,
                Some(&json!(["a", "b"])),
                Some(&json!("b"))
            )
            .is_ok()
        );
        assert!(compare(AssertOp::Truthy, Some(&json!(1)), None).is_ok());
        assert!(compare(AssertOp::Truthy, Some(&json!(false)), None).is_err());
        assert!(compare(AssertOp::Falsy, Some(&Value::Null), None).is_ok());
        assert!(compare(AssertOp::Exists, Some(&json!(0)), None).is_ok());
        assert!(compare(AssertOp::Exists, None, None).is_err());
        assert!(compare(AssertOp::Eq, None, Some(&json!(1))).is_err());
    }

    #[test]
    fn test_every_probe_is_known() {
        for probe in [
            "keymap",
            "option",
            "autocmd",
            "command",
            "runtime",
            "plugin",
            "lsp",
            "treesitter",
            "highlight",
            "messages",
            "environment",
            "window",
            "complete",
            "extmarks",
            "statusline",
        ] {
            assert!(probe_source(probe).is_some(), "{probe}");
        }
        assert!(probe_source("nope").is_none());
    }

    fn outcome(index: usize, status: StepStatus) -> StepOutcome {
        StepOutcome {
            index,
            kind: "assert",
            status,
            message: Some("m".to_string()),
            result: None,
            duration_ms: 1,
        }
    }

    #[test]
    fn test_verdict_distinguishes_assertion_failure_from_invalid_trial() {
        let pass = RunReport {
            steps: vec![outcome(0, StepStatus::Ok)],
            completed: true,
            failed_index: None,
            messages: vec![],
        };
        assert_eq!(pass.verdict(), Verdict::Pass);

        let failed = RunReport {
            steps: vec![outcome(0, StepStatus::Ok), outcome(1, StepStatus::Failed)],
            completed: false,
            failed_index: Some(1),
            messages: vec![],
        };
        assert!(matches!(failed.verdict(), Verdict::Fail(_)));
        // The failure identity changes when a different step or message fails.
        let mut other_message = failed.clone();
        other_message.steps[1].message = Some("other".to_string());
        assert_ne!(failed.verdict(), other_message.verdict());

        let timed_out = RunReport {
            steps: vec![outcome(0, StepStatus::Timeout)],
            completed: false,
            failed_index: Some(0),
            messages: vec![],
        };
        assert!(matches!(timed_out.verdict(), Verdict::Invalid(_)));

        let errored = RunReport {
            steps: vec![outcome(0, StepStatus::Ok), outcome(1, StepStatus::Error)],
            completed: false,
            failed_index: Some(1),
            messages: vec![],
        };
        assert!(matches!(errored.verdict(), Verdict::Invalid(_)));
    }
}
