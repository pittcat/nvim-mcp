//! Replaying operations in a sandbox and comparing results (R7, R8).
//!
//! A replay is a fixed list of steps executed against an experiment instance.
//! Every step has a deadline. The first step that fails, times out or errors
//! ends the run; later steps are not executed.

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::sandbox::{ResolvedInput, Sandbox, SandboxError, SandboxSpec, resolve};
use super::tests::{TestRunner, run_tests};
use super::{
    LUA_CONFIG, LUA_ENVIRONMENT, LUA_HIGHLIGHTS, LUA_LANGUAGE, LUA_OBSERVE, LUA_RELOAD,
    LUA_RUNTIME, bound_records, now_rfc3339, page_size,
};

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

#[derive(Debug, Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Step {
    /// Open a file that lives in the experiment's private working directory.
    Open { path: String },
    /// Run a Lua chunk. The first returned value is reported.
    Lua { code: String },
    /// Run an Ex command.
    Command { command: String },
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
        file: String,
        #[serde(default)]
        timeout_ms: Option<u64>,
        #[serde(default)]
        cursor: Option<usize>,
        #[serde(default)]
        limit: Option<usize>,
    },
    /// Take a screen grid snapshot (optional Tier 2, requires U4 probe).
    Screen {
        #[serde(default)]
        width: Option<u16>,
        #[serde(default)]
        height: Option<u16>,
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

fn step_kind(step: &Step) -> &'static str {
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

fn rmpv_string(value: &rmpv::Value) -> Option<String> {
    match value {
        rmpv::Value::String(text) => text.as_str().map(str::to_string),
        rmpv::Value::Binary(bytes) => String::from_utf8(bytes.clone()).ok(),
        _ => None,
    }
}

fn collect_redraw_events(args: &[rmpv::Value]) -> Vec<Vec<rmpv::Value>> {
    let mut events = Vec::new();
    for arg in args {
        let rmpv::Value::Array(inner) = arg else {
            continue;
        };
        let wrapped = inner
            .first()
            .map(|first| matches!(first, rmpv::Value::Array(_)))
            .unwrap_or(false);
        if wrapped {
            for event in inner {
                if let rmpv::Value::Array(items) = event {
                    events.push(items.to_vec());
                }
            }
        } else {
            events.push(inner.clone());
        }
    }
    events
}

fn build_screen_grid(
    notifications: &[crate::neovim::client::Notification],
    width: u16,
    height: u16,
) -> Value {
    let mut grid: Vec<Vec<String>> = vec![vec![" ".to_string(); width as usize]; height as usize];
    let mut cursor = json!({ "row": 0, "col": 0 });
    let mut grid_line_events = 0usize;
    let mut total_events = 0usize;
    for notification in notifications {
        for items in collect_redraw_events(&notification.args) {
            total_events += 1;
            let Some(name) = items.first().and_then(rmpv_string) else {
                continue;
            };
            match name.as_str() {
                "grid_resize" => {
                    if let Some(rmpv::Value::Array(payload)) = items.get(1)
                        && payload.first().and_then(|v| v.as_u64()) == Some(1)
                    {
                        let new_width = payload
                            .get(1)
                            .and_then(|v| v.as_u64())
                            .unwrap_or(width as u64)
                            as usize;
                        let new_height = payload
                            .get(2)
                            .and_then(|v| v.as_u64())
                            .unwrap_or(height as u64)
                            as usize;
                        let old = grid.clone();
                        grid = vec![vec![" ".to_string(); new_width]; new_height];
                        for (row, cells) in old.iter().enumerate().take(new_height) {
                            for (col, cell) in cells.iter().enumerate().take(new_width) {
                                grid[row][col] = cell.clone();
                            }
                        }
                    }
                }
                "grid_clear" => {
                    if let Some(rmpv::Value::Array(payload)) = items.get(1)
                        && payload.first().and_then(|v| v.as_u64()) == Some(1)
                    {
                        for row in grid.iter_mut() {
                            for cell in row.iter_mut() {
                                *cell = " ".to_string();
                            }
                        }
                    }
                }
                "grid_scroll" => {
                    if let Some(rmpv::Value::Array(payload)) = items.get(1)
                        && payload.first().and_then(|v| v.as_u64()) == Some(1)
                    {
                        let top = payload.get(1).and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                        let bottom = payload.get(2).and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                        let rows = payload.get(5).and_then(|v| v.as_i64()).unwrap_or(0);
                        let height = grid.len();
                        if top < bottom && bottom <= height && rows != 0 {
                            let region = grid[top..bottom].to_vec();
                            let len = region.len();
                            for (offset, row) in grid[top..bottom].iter_mut().enumerate() {
                                let source_index = offset as isize + rows as isize;
                                if source_index >= 0 && (source_index as usize) < len {
                                    *row = region[source_index as usize].clone();
                                }
                            }
                        }
                    }
                }
                "grid_line" => {
                    grid_line_events += 1;
                    for payload in items.iter().skip(1) {
                        let rmpv::Value::Array(payload) = payload else {
                            continue;
                        };
                        if payload.first().and_then(|v| v.as_u64()) != Some(1) {
                            continue;
                        }
                        let row = payload.get(1).and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                        let mut col = payload.get(2).and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                        let Some(rmpv::Value::Array(cells)) = payload.get(3) else {
                            continue;
                        };
                        if row >= grid.len() {
                            continue;
                        }
                        for cell in cells {
                            let rmpv::Value::Array(cell) = cell else {
                                continue;
                            };
                            let text = cell
                                .first()
                                .and_then(rmpv_string)
                                .unwrap_or_else(|| " ".to_string());
                            let repeat =
                                cell.get(2).and_then(|v| v.as_u64()).unwrap_or(1).max(1) as usize;
                            let fill = if text.is_empty() {
                                " ".to_string()
                            } else {
                                text.clone()
                            };
                            for _ in 0..repeat {
                                if col >= grid[row].len() {
                                    break;
                                }
                                grid[row][col] = fill.clone();
                                col += 1;
                            }
                        }
                    }
                }
                "grid_cursor_goto" => {
                    if let Some(rmpv::Value::Array(payload)) = items.get(1)
                        && payload.first().and_then(|v| v.as_u64()) == Some(1)
                    {
                        cursor = json!({
                            "row": payload.get(1).and_then(|v| v.as_u64()).unwrap_or(0),
                            "col": payload.get(2).and_then(|v| v.as_u64()).unwrap_or(0),
                        });
                    }
                }
                _ => {}
            }
        }
    }
    let lines: Vec<String> = grid
        .iter()
        .map(|row| row.concat().trim_end().to_string())
        .collect();
    json!({
        "width": width,
        "height": height,
        "lines": lines,
        "cursor": cursor,
        "source": "observed",
        "basis": "nvim_ui_attach ext_linegrid grid_line notifications",
        "notes": "main grid only; floating windows are separate grids and are not composited",
        "notifications": notifications.len(),
        "events": total_events,
        "grid_line_events": grid_line_events,
    })
}

async fn screen_snapshot(
    sandbox: &Sandbox,
    width: u16,
    height: u16,
    timeout: Duration,
) -> Result<Value, String> {
    let client = sandbox.client();
    let _ = client.take_redraw_notifications().await;
    client
        .ui_attach(width as i64, height as i64)
        .await
        .map_err(|e| e.to_string())?;
    let redraw = sandbox
        .eval(
            "vim.cmd('redraw') return { data = { redrawn = true } }",
            &json!({}),
            timeout.min(Duration::from_secs(2)),
        )
        .await;
    tokio::time::sleep(Duration::from_millis(80)).await;
    let notifications = client.take_redraw_notifications().await;
    let detach = client.ui_detach().await;
    let grid = build_screen_grid(&notifications, width, height);
    if let Err(error) = detach {
        let mut grid = grid;
        if let Some(object) = grid.as_object_mut() {
            object.insert("detach_error".to_string(), json!(error.to_string()));
        }
        return Ok(grid);
    }
    if let Err(error) = redraw {
        let mut grid = grid;
        if let Some(object) = grid.as_object_mut() {
            object.insert("redraw_error".to_string(), json!(error));
        }
        return Ok(grid);
    }
    Ok(grid)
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
        Step::Lua { code } => {
            match eval_step(sandbox, LUA_STEP, json!({ "code": code }), timeout).await {
                Ok(value) => probe_data(value),
                Err(e) => Err((StepStatus::Error, e)),
            }
        }
        Step::Command { command } => {
            match eval_step(sandbox, COMMAND_LUA, json!({ "command": command }), timeout).await {
                Ok(value) => probe_data(value),
                Err(e) => Err((StepStatus::Error, e)),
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
            if !matches!(mode, KeyInputMode::Insert) {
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
            timeout_ms: tests_timeout_ms,
            cursor,
            limit,
        } => match run_tests(sandbox, *runner, file, *tests_timeout_ms).await {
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
                if report.timed_out {
                    Err((
                        StepStatus::Timeout,
                        format!(
                            "test run timed out after {} ms; completed cases were kept in result",
                            report.timeout_ms
                        ),
                    ))
                } else if !report.parsed {
                    Err((
                        StepStatus::Error,
                        "test output could not be parsed; raw output is in result".to_string(),
                    ))
                } else if report.status() == "failed" {
                    Err((
                        StepStatus::Failed,
                        format!(
                            "tests failed: {} failed, {} errors; see result.failures",
                            report.counts.fail, report.counts.error
                        ),
                    ))
                } else {
                    Ok(Value::Null)
                }
            }
            Err(error) => Err((StepStatus::Error, error.message())),
        },
        Step::Screen { width, height } => {
            let width = width.unwrap_or(80);
            let height = height.unwrap_or(24);
            match screen_snapshot(sandbox, width, height, timeout).await {
                Ok(data) => Ok(data),
                Err(e) => Err((StepStatus::Error, e)),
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

/// Run steps against a sandbox. The run stops at the first step that does
/// not succeed.
pub async fn run_steps(sandbox: &Sandbox, steps: &[Step], timeout: Duration) -> RunReport {
    let timeout = timeout.clamp(Duration::from_millis(100), MAX_STEP_TIMEOUT);
    let mut outcomes = Vec::new();
    let mut failed_index = None;

    for (index, step) in steps.iter().enumerate() {
        let outcome = execute_step(sandbox, index, step, timeout).await;
        let status = outcome.status;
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
    return { data = { status = "component_missing", component = name, report = {}, errors = 0, warnings = 0 } }
end
local ok, err = pcall(vim.cmd, "checkhealth " .. name)
if not ok then
    return { data = { status = "check_failed", component = name, message = tostring(err), report = {}, errors = 0, warnings = 0 } }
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
    local level = line:match("^%s*(%u+):")
    if level == "ERROR" then
        errors = errors + 1
    elseif level == "WARNING" then
        warnings = warnings + 1
    end
    if line ~= "" then
        table.insert(report, line)
    end
end
return { data = { status = "checked", component = name, report = report, errors = errors, warnings = warnings } }
"##;

/// Run a health check for one component in a separate child process.
#[allow(dead_code)]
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
        Err(e) => json!({ "status": "check_failed", "message": e }),
    };
    if let Some(object) = report.as_object_mut() {
        object.insert("cleanup".to_string(), json!(cleanup));
        object.insert("collected_at".to_string(), json!(now_rfc3339()));
    }
    Ok(report)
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
