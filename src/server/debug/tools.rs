//! MCP entry points for Neovim configuration and plugin diagnostics.
//!
//! Every entry point uses the `debug_` prefix (KTD1). Read-only probes answer
//! from the live instance; trace and snapshot are temporary observations;
//! sandbox, replay, profile and bisect run configuration in an isolated
//! instance owned by this server.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use rmcp::{
    ErrorData as McpError,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::CallToolResult,
    schemars, tool, tool_router,
};
use serde::Deserialize;
use serde_json::{Value, json};
use tracing::instrument;

use crate::server::core::NeovimMcpServer;

use super::artifacts::base64_encode;
use super::bisect::{BisectJob, DEFAULT_BUDGET, SandboxTrialRunner, run_bisect};
use super::breakpoint::{DebugBreakpointRequest, handle_debug_breakpoint};
use super::health::{ComponentInput, HealthBudget, summarize_components};
use super::live::{LiveUiRequest, handle_debug_ui};
use super::profile::{DEFAULT_SAMPLES, MAX_SAMPLES, ProfileOptions, run_profile_resolved};
use super::recording::{DebugSessionRequest, handle_debug_session};
use super::replay::{
    DEFAULT_STEP_TIMEOUT, DraftConfirmation, MAX_STEP_TIMEOUT, RunReport, Step,
    check_health_resolved, run_steps,
};
use super::sandbox::{
    LaunchOptions, PluginSource, PluginSpec, Sandbox, SandboxMode, SandboxSpec, resolve,
};
use super::session::{ConnectionRef, SandboxHandle, SandboxStatus, TraceHandle, TraceState};
use super::snapshot::{
    ALL_SECTIONS, build_snapshot, collect_from_client, collect_from_sandbox, diff_snapshots,
};
use super::stack::{DebugStackRequest, handle_debug_stack};
use super::{
    DEFAULT_PROBE_TIMEOUT, LUA_CONFIG, LUA_ENVIRONMENT, LUA_HIGHLIGHTS, LUA_LANGUAGE, LUA_RUNTIME,
    LUA_TRACE, envelope, now_rfc3339, page_size, paged_envelope, run_probe, target_value,
    tool_result,
};

/// Default trace duration.
pub const DEFAULT_TRACE_MS: u64 = 30_000;
pub const MAX_TRACE_MS: u64 = 120_000;
pub const DEFAULT_TRACE_CAPACITY: usize = 500;
pub const MAX_TRACE_CAPACITY: usize = 2_000;

fn invalid(message: impl Into<String>) -> McpError {
    McpError::invalid_request(
        message.into(),
        Some(json!({ "error_type": "invalid_request" })),
    )
}

fn invalid_params(message: impl Into<String>) -> McpError {
    McpError::invalid_params(
        message.into(),
        Some(json!({ "error_type": "invalid_params" })),
    )
}

fn step_timeout(timeout_ms: Option<u64>) -> Duration {
    Duration::from_millis(
        timeout_ms
            .map(|ms| ms.clamp(100, MAX_STEP_TIMEOUT.as_millis() as u64))
            .unwrap_or(DEFAULT_STEP_TIMEOUT.as_millis() as u64),
    )
}

/// Two runs agree only when every step has the same status, result and
/// message and the same step stopped the run.
fn runs_agree(a: &RunReport, b: &RunReport) -> bool {
    a.completed == b.completed
        && a.failed_index == b.failed_index
        && a.steps.len() == b.steps.len()
        && a.steps.iter().zip(b.steps.iter()).all(|(left, right)| {
            left.index == right.index
                && left.kind == right.kind
                && left.status == right.status
                && left.result == right.result
                && left.message == right.message
        })
}

/// Split one array field out of a probe result so it can be paged.
fn take_records(mut data: Value, key: &str) -> (Vec<Value>, Value) {
    let records = match data.get_mut(key) {
        Some(Value::Array(items)) => std::mem::take(items),
        _ => Vec::new(),
    };
    (records, data)
}

fn requested_sections(sections: Option<Vec<String>>) -> Result<Vec<String>, McpError> {
    let sections = sections.unwrap_or_else(|| ALL_SECTIONS.iter().map(|s| s.to_string()).collect());
    for section in &sections {
        if !ALL_SECTIONS.contains(&section.as_str()) {
            return Err(invalid_params(format!(
                "unknown section '{section}'; valid sections: {}",
                ALL_SECTIONS.join(", ")
            )));
        }
    }
    Ok(sections)
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ConnectionOnlyRequest {
    /// Unique identifier for the target Neovim instance
    pub connection_id: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct MessagesRequest {
    pub connection_id: String,
    /// Records per page (default 50, maximum 200)
    pub limit: Option<usize>,
    /// Position to continue from; use `page.next_cursor`
    pub cursor: Option<usize>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct KeymapRequest {
    pub connection_id: String,
    /// Mapping mode: n, i, v, x, s, o, c or t
    pub mode: String,
    /// Left-hand side to look up; omit to list every mapping of the mode
    pub lhs: Option<String>,
    /// Buffer whose buffer-local mappings are included
    pub buffer: Option<u64>,
    /// Window used to decide which mapping is effective
    pub window: Option<u64>,
    pub limit: Option<usize>,
    pub cursor: Option<usize>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct OptionRequest {
    pub connection_id: String,
    /// Option name, for example `shiftwidth`
    pub name: String,
    pub buffer: Option<u64>,
    pub window: Option<u64>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct AutocmdRequest {
    pub connection_id: String,
    /// Event name; omit to list every event
    pub event: Option<String>,
    pub group: Option<String>,
    pub buffer: Option<u64>,
    pub limit: Option<usize>,
    pub cursor: Option<usize>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct CommandRequest {
    pub connection_id: String,
    pub name: String,
    pub buffer: Option<u64>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct RuntimeRequest {
    pub connection_id: String,
    /// Lua module name, for example `telescope.config`
    pub module: Option<String>,
    /// Substring filter for loaded modules when `module` is omitted
    pub filter: Option<String>,
    pub limit: Option<usize>,
    pub cursor: Option<usize>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct PluginRequest {
    pub connection_id: String,
    pub name: Option<String>,
    /// Substring filter for plugin names
    pub filter: Option<String>,
    pub limit: Option<usize>,
    pub cursor: Option<usize>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct LspRequest {
    pub connection_id: String,
    pub buffer: Option<u64>,
    /// Number of LSP log lines to return; omitted means no log content
    pub log_tail: Option<usize>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct PositionRequest {
    pub connection_id: String,
    pub buffer: Option<u64>,
    /// Zero-based line
    pub row: Option<u64>,
    /// Zero-based byte column
    pub col: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TraceAction {
    Start,
    Get,
    Stop,
    Clear,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct TraceRequest {
    pub connection_id: String,
    pub action: TraceAction,
    /// Trace to read, stop or clear
    pub trace_id: Option<String>,
    /// Events to observe; defaults to a common whitelist
    pub events: Option<Vec<String>>,
    /// Only observe this buffer
    pub buffer: Option<u64>,
    /// Only observe `User` autocommands with this pattern
    pub user_pattern: Option<String>,
    /// Trace duration in milliseconds (default 30000, maximum 120000)
    pub duration_ms: Option<u64>,
    /// How long a stopped trace stays readable in milliseconds (default 60000, maximum 120000)
    pub retention_ms: Option<u64>,
    /// Maximum number of retained events (default 500, maximum 2000)
    pub capacity: Option<usize>,
    /// Only return events with a sequence number greater than this
    pub after: Option<u64>,
    pub limit: Option<usize>,
    pub cursor: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotAction {
    Create,
    List,
    Diff,
    Delete,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct SnapshotRequest {
    pub action: SnapshotAction,
    /// Target instance for `create`
    pub connection_id: Option<String>,
    pub snapshot_id: Option<String>,
    /// Second snapshot for `diff`
    pub other_snapshot_id: Option<String>,
    /// Sections to collect; defaults to every section
    pub sections: Option<Vec<String>>,
    pub label: Option<String>,
    pub buffer: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SandboxAction {
    Plan,
    Create,
    List,
    Destroy,
    Run,
    Compare,
    Reload,
    /// Independently read the managed terminal screen without taking the run lock.
    ObserveTerminal,
    /// Render (PTY) or capture (desktop) an explicit image artifact.
    Capture,
    /// Return stored image bytes as MCP image content for this session only.
    ReadImage,
    /// Send one selected control key to the managed terminal without replaying input.
    Recover,
    /// Resize the managed terminal through the independent ownership path.
    #[serde(alias = "terminal_resize")]
    Resize,
    /// Write keys to the managed terminal through the independent ownership path.
    #[serde(alias = "terminal_input")]
    Input,
    /// Read-only scan for leftover experiment directories after a restart.
    ListOrphans,
    /// Explicitly delete one listed orphan candidate after re-verification.
    CleanupOrphan,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct SandboxRequest {
    pub action: SandboxAction,
    pub experiment_id: Option<String>,
    /// Random candidate id returned by `list_orphans`; required by `cleanup_orphan`
    #[serde(default)]
    pub candidate_id: Option<String>,
    /// Short-lived digest from `list_orphans` bound to the candidate; required by `cleanup_orphan`
    #[serde(default, alias = "orphan_digest", alias = "confirmation_digest")]
    pub cleanup_digest: Option<String>,
    /// Explicit confirmation required by `cleanup_orphan`
    #[serde(default, alias = "confirm_orphan")]
    pub confirm_cleanup: Option<bool>,
    /// Second experiment for `compare`
    pub other_experiment_id: Option<String>,
    /// Start mode for `plan` and `create`
    pub mode: Option<SandboxMode>,
    /// Configuration directory or init file (user_config, custom)
    pub config_path: Option<PathBuf>,
    /// Local dependency directories (custom)
    #[serde(default)]
    pub plugin_dirs: Vec<PathBuf>,
    /// Files copied into the private working directory
    #[serde(default)]
    pub files: Vec<PathBuf>,
    /// Local plugins a bisect experiment may load
    #[serde(default)]
    pub plugins: Vec<PluginSpec>,
    pub label: Option<String>,
    /// Required for modes that run caller-supplied configuration or add seed
    /// or data directories
    pub confirm_trusted: Option<bool>,
    /// Digest returned by `action: "plan"` that the caller reviewed; required
    /// together with `confirm_trusted: true` and must match the recomputed plan
    pub trust_digest: Option<String>,
    /// Steps for `run` and `compare`
    #[serde(default)]
    pub steps: Vec<Step>,
    /// Per-step deadline in milliseconds
    pub timeout_ms: Option<u64>,
    /// Host XDG data directory copied into the private XDG data directory
    #[serde(default)]
    pub seed_data_from: Option<PathBuf>,
    /// Host data directories added to the runtimepath in place (not read-only;
    /// sets isolation_not_guaranteed)
    #[serde(default)]
    pub data_dirs: Vec<PathBuf>,
    /// Allow network access (default false)
    pub allow_network: Option<bool>,
    /// Startup deadline in milliseconds (default 60000, maximum 180000)
    pub startup_timeout_ms: Option<u64>,
    /// Idle lifetime in milliseconds (default 900000)
    pub ttl_ms: Option<u64>,
    /// Custom plugin loading mode: `copy` (default) or `link`
    pub plugin_source: Option<PluginSource>,
    /// Module prefixes cleared by the `reload` action
    pub module_prefixes: Option<Vec<String>>,
    /// Optional explicit setup call replayed by `reload`
    pub setup: Option<super::replay::ReloadSetup>,
    /// UI backend: temporary (default), persistent, pty or kitty
    pub ui_backend: Option<super::sandbox::UiBackend>,
    /// Grid/terminal rows (default 24, maximum 200)
    pub rows: Option<u16>,
    /// Grid/terminal columns (default 80, maximum 500)
    pub cols: Option<u16>,
    /// Explicit terminal selection: pty or kitty
    pub terminal: Option<super::sandbox::TerminalSelection>,
    /// Image artifact id for `read_image`
    pub image_id: Option<String>,
    /// Explicit control key for `recover` (enter, ctrl-c, ctrl-d, escape, tab)
    #[serde(default, alias = "key")]
    pub control_key: Option<String>,
    /// Keys for `terminal_input` (and fallback key for `recover`)
    pub keys: Option<String>,
    /// Optional line cursor for terminal text paging
    pub cursor: Option<usize>,
    /// Optional line limit for terminal text
    pub limit: Option<usize>,
    /// Quiet period for a terminal sample in milliseconds
    pub idle_ms: Option<u64>,
    /// Key mode for `terminal_input`
    pub key_mode: Option<super::replay::KeyInputMode>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct RunTestsRequest {
    pub experiment_id: String,
    /// Test runner: `auto` (default), `plenary`, `mini` or `lua`
    #[serde(default)]
    pub runner: super::tests::TestRunner,
    /// Test file inside the experiment's private working directory or a plugin directory
    #[serde(default)]
    pub file: Option<String>,
    /// Selection scope: default/file, suite, case or at_location
    #[serde(default)]
    pub scope: Option<super::tests::TestScope>,
    /// Project root for scope suite (inside the private or declared plugin dirs)
    pub project_dir: Option<String>,
    /// Exact case id for scope case
    pub case_id: Option<String>,
    /// 1-based location line for scope at_location
    pub line: Option<usize>,
    /// Stored run id for read-only failure pagination (no test execution)
    pub run_id: Option<String>,
    /// Test budget in milliseconds (default 120000, maximum 600000)
    pub timeout_ms: Option<u64>,
    /// Position in the failure list; use `page.next_cursor`
    pub cursor: Option<usize>,
    /// Failures per page (default 50, maximum 200)
    pub limit: Option<usize>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ReproduceRequest {
    pub experiment_id: String,
    pub steps: Vec<Step>,
    /// Optional confirmation of a reviewed live-capture draft
    #[serde(default)]
    pub draft: Option<DraftConfirmation>,
    /// Snapshot sections compared before and after the steps
    pub snapshot_sections: Option<Vec<String>>,
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct HealthRequest {
    /// Experiment whose configuration is checked in a separate process
    pub experiment_id: Option<String>,
    pub mode: Option<SandboxMode>,
    pub config_path: Option<PathBuf>,
    #[serde(default)]
    pub plugin_dirs: Vec<PathBuf>,
    #[serde(default)]
    pub files: Vec<PathBuf>,
    #[serde(default)]
    pub plugins: Vec<PluginSpec>,
    /// Component to check, for example `vim.lsp` (legacy single-component mode)
    pub component: Option<String>,
    /// Aggregate health summary across `components` in a separate copy of the
    /// confirmed experiment configuration
    pub summary: Option<bool>,
    /// Non-empty component list for summary mode; mutually exclusive with component
    #[serde(default)]
    pub components: Vec<String>,
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ProfileRequest {
    pub experiment_id: String,
    /// Any of `startup`, `callbacks`, `lua`
    #[serde(default)]
    pub measures: Vec<String>,
    /// Number of instances (default 3, maximum 10)
    pub samples: Option<usize>,
    /// Steps replayed in every instance
    #[serde(default)]
    pub steps: Vec<Step>,
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BisectAction {
    Start,
    Status,
    Cancel,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct BisectRequest {
    pub action: BisectAction,
    /// Experiment whose configuration and plugin list are bisected
    pub experiment_id: Option<String>,
    pub bisect_id: Option<String>,
    /// Plugin list; defaults to the experiment's plugins
    pub plugins: Option<Vec<PluginSpec>>,
    /// Steps that end with the assertion deciding whether a trial failed
    #[serde(default)]
    pub steps: Vec<Step>,
    /// Maximum number of trials (default 32)
    pub budget: Option<usize>,
    pub timeout_ms: Option<u64>,
    /// Required when the bisect changes the configuration the experiment was
    /// confirmed for (for example a clean experiment, or a new plugin list).
    pub confirm_trusted: Option<bool>,
    /// Digest of the full bisect plan returned by the refused start; required
    /// together with `confirm_trusted: true` and must match the recomputed plan
    pub trust_digest: Option<String>,
}

impl NeovimMcpServer {
    /// Run a read-only probe against a live connection.
    async fn live_probe(
        &self,
        connection_id: &str,
        lua: &str,
        params: Value,
    ) -> Result<(Value, Vec<String>, Value), McpError> {
        let client = self.get_connection(connection_id)?;
        let target = target_value(connection_id, client.target().as_deref());
        let (data, warnings) =
            run_probe(client.as_ref(), lua, &params, DEFAULT_PROBE_TIMEOUT).await?;
        Ok((data, warnings, target))
    }

    /// Resolve the configuration of an experiment for a separate process.
    async fn spec_for(
        &self,
        experiment_id: Option<&str>,
        mode: Option<SandboxMode>,
        config_path: Option<PathBuf>,
        plugin_dirs: Vec<PathBuf>,
        files: Vec<PathBuf>,
        plugins: Vec<PluginSpec>,
    ) -> Result<SandboxSpec, McpError> {
        if let Some(id) = experiment_id {
            let handle = self
                .debug_session
                .sandbox(id)
                .ok_or_else(|| invalid(format!("unknown experiment: {id}")))?;
            return Ok(handle.spec.clone());
        }
        if mode.is_none() {
            return Err(invalid_params("experiment_id or mode is required"));
        }
        Ok(SandboxSpec {
            mode,
            config_path,
            plugin_dirs,
            files,
            plugins,
            label: None,
            ..Default::default()
        })
    }
}

#[tool_router(router = debug_tool_router, vis = "pub")]
impl NeovimMcpServer {
    #[tool(
        name = "debug_get_environment",
        description = "Read-only: identify the target Neovim process, version, configuration root, working directory, window, buffer and available capabilities",
        annotations(title = "Debug: environment", read_only_hint = true)
    )]
    #[instrument(skip_all)]
    pub async fn debug_get_environment(
        &self,
        Parameters(ConnectionOnlyRequest { connection_id }): Parameters<ConnectionOnlyRequest>,
    ) -> Result<CallToolResult, McpError> {
        let (data, warnings, target) = self
            .live_probe(
                &connection_id,
                LUA_ENVIRONMENT,
                json!({ "op": "environment" }),
            )
            .await?;
        tool_result(envelope(target, data, warnings, None))
    }

    #[tool(
        name = "debug_get_messages",
        description = "Read-only: page through the message history of the target Neovim, newest first, with the original text of multi-line messages and no guessed levels",
        annotations(title = "Debug: messages", read_only_hint = true)
    )]
    #[instrument(skip_all)]
    pub async fn debug_get_messages(
        &self,
        Parameters(MessagesRequest {
            connection_id,
            limit,
            cursor,
        }): Parameters<MessagesRequest>,
    ) -> Result<CallToolResult, McpError> {
        let (data, warnings, target) = self
            .live_probe(&connection_id, LUA_ENVIRONMENT, json!({ "op": "messages" }))
            .await?;
        let (records, extra) = take_records(data, "lines");
        tool_result(paged_envelope(
            target,
            "lines",
            &records,
            cursor.unwrap_or(0),
            page_size(limit),
            warnings,
            extra,
        ))
    }

    #[tool(
        name = "debug_inspect_keymap",
        description = "Read-only: show which mapping is effective for a mode and key in a window/buffer, and which global and buffer-local definitions are visible as candidates",
        annotations(title = "Debug: keymap", read_only_hint = true)
    )]
    #[instrument(skip_all)]
    pub async fn debug_inspect_keymap(
        &self,
        Parameters(KeymapRequest {
            connection_id,
            mode,
            lhs,
            buffer,
            window,
            limit,
            cursor,
        }): Parameters<KeymapRequest>,
    ) -> Result<CallToolResult, McpError> {
        let (data, warnings, target) = self
            .live_probe(
                &connection_id,
                LUA_CONFIG,
                json!({ "op": "keymap", "mode": mode, "lhs": lhs, "buffer": buffer, "window": window }),
            )
            .await?;
        let (records, extra) = take_records(data, "definitions");
        tool_result(paged_envelope(
            target,
            "definitions",
            &records,
            cursor.unwrap_or(0),
            page_size(limit),
            warnings,
            extra,
        ))
    }

    #[tool(
        name = "debug_inspect_option",
        description = "Read-only: show the effective value of an option for a window/buffer, its scope and where it was last set",
        annotations(title = "Debug: option", read_only_hint = true)
    )]
    #[instrument(skip_all)]
    pub async fn debug_inspect_option(
        &self,
        Parameters(OptionRequest {
            connection_id,
            name,
            buffer,
            window,
        }): Parameters<OptionRequest>,
    ) -> Result<CallToolResult, McpError> {
        let (data, warnings, target) = self
            .live_probe(
                &connection_id,
                LUA_CONFIG,
                json!({ "op": "option", "name": name, "buffer": buffer, "window": window }),
            )
            .await?;
        tool_result(envelope(target, data, warnings, None))
    }

    #[tool(
        name = "debug_inspect_autocmd",
        description = "Read-only: list autocommands of an event with their group, pattern, buffer and callback description; listing never runs a callback",
        annotations(title = "Debug: autocmd", read_only_hint = true)
    )]
    #[instrument(skip_all)]
    pub async fn debug_inspect_autocmd(
        &self,
        Parameters(AutocmdRequest {
            connection_id,
            event,
            group,
            buffer,
            limit,
            cursor,
        }): Parameters<AutocmdRequest>,
    ) -> Result<CallToolResult, McpError> {
        let (data, warnings, target) = self
            .live_probe(
                &connection_id,
                LUA_CONFIG,
                json!({ "op": "autocmd", "event": event, "group": group, "buffer": buffer }),
            )
            .await?;
        let (records, extra) = take_records(data, "definitions");
        tool_result(paged_envelope(
            target,
            "definitions",
            &records,
            cursor.unwrap_or(0),
            page_size(limit),
            warnings,
            extra,
        ))
    }

    #[tool(
        name = "debug_inspect_command",
        description = "Read-only: show the global and buffer-local definitions of a user command without executing it",
        annotations(title = "Debug: command", read_only_hint = true)
    )]
    #[instrument(skip_all)]
    pub async fn debug_inspect_command(
        &self,
        Parameters(CommandRequest {
            connection_id,
            name,
            buffer,
        }): Parameters<CommandRequest>,
    ) -> Result<CallToolResult, McpError> {
        let (data, warnings, target) = self
            .live_probe(
                &connection_id,
                LUA_CONFIG,
                json!({ "op": "command", "name": name, "buffer": buffer }),
            )
            .await?;
        let (records, extra) = take_records(data, "definitions");
        tool_result(paged_envelope(
            target,
            "definitions",
            &records,
            0,
            page_size(None),
            warnings,
            extra,
        ))
    }

    #[tool(
        name = "debug_inspect_runtime",
        description = "Read-only: show runtimepath order, loaded scripts and module candidates; it never requires the module under investigation",
        annotations(title = "Debug: runtime", read_only_hint = true)
    )]
    #[instrument(skip_all)]
    pub async fn debug_inspect_runtime(
        &self,
        Parameters(RuntimeRequest {
            connection_id,
            module,
            filter,
            limit,
            cursor,
        }): Parameters<RuntimeRequest>,
    ) -> Result<CallToolResult, McpError> {
        let (data, warnings, target) = self
            .live_probe(
                &connection_id,
                LUA_RUNTIME,
                json!({ "op": "runtime", "module": module, "filter": filter }),
            )
            .await?;
        let (records, extra) = take_records(data, "candidates");
        tool_result(paged_envelope(
            target,
            "candidates",
            &records,
            cursor.unwrap_or(0),
            page_size(limit),
            warnings,
            extra,
        ))
    }

    #[tool(
        name = "debug_inspect_plugin",
        description = "Read-only: report plugin install, load and dependency state from an already loaded plugin manager table (lazy.nvim first); it never loads a plugin",
        annotations(title = "Debug: plugin", read_only_hint = true)
    )]
    #[instrument(skip_all)]
    pub async fn debug_inspect_plugin(
        &self,
        Parameters(PluginRequest {
            connection_id,
            name,
            filter,
            limit,
            cursor,
        }): Parameters<PluginRequest>,
    ) -> Result<CallToolResult, McpError> {
        let (data, warnings, target) = self
            .live_probe(
                &connection_id,
                LUA_RUNTIME,
                json!({ "op": "plugin", "name": name, "filter": filter }),
            )
            .await?;
        let (records, extra) = take_records(data, "plugins");
        tool_result(paged_envelope(
            target,
            "plugins",
            &records,
            cursor.unwrap_or(0),
            page_size(limit),
            warnings,
            extra,
        ))
    }

    #[tool(
        name = "debug_inspect_lsp",
        description = "Read-only: explain language server state for a buffer: attached clients, configuration root, capabilities, diagnostics and formatter candidates; it never starts a client or formats",
        annotations(title = "Debug: LSP", read_only_hint = true)
    )]
    #[instrument(skip_all)]
    pub async fn debug_inspect_lsp(
        &self,
        Parameters(LspRequest {
            connection_id,
            buffer,
            log_tail,
        }): Parameters<LspRequest>,
    ) -> Result<CallToolResult, McpError> {
        let (data, warnings, target) = self
            .live_probe(
                &connection_id,
                LUA_LANGUAGE,
                json!({ "op": "lsp", "buffer": buffer, "log_tail": log_tail }),
            )
            .await?;
        tool_result(envelope(target, data, warnings, None))
    }

    #[tool(
        name = "debug_inspect_treesitter",
        description = "Read-only: report the treesitter language, parser availability, injections, node and captures at a zero-based line and byte column; it never installs a parser",
        annotations(title = "Debug: treesitter", read_only_hint = true)
    )]
    #[instrument(skip_all)]
    pub async fn debug_inspect_treesitter(
        &self,
        Parameters(PositionRequest {
            connection_id,
            buffer,
            row,
            col,
        }): Parameters<PositionRequest>,
    ) -> Result<CallToolResult, McpError> {
        let (data, warnings, target) = self
            .live_probe(
                &connection_id,
                LUA_LANGUAGE,
                json!({ "op": "treesitter", "buffer": buffer, "row": row, "col": col }),
            )
            .await?;
        tool_result(envelope(target, data, warnings, None))
    }

    #[tool(
        name = "debug_inspect_highlight",
        description = "Read-only: explain what highlights a position: syntax groups, treesitter captures, semantic tokens, extmarks, highlight links and per-window differences",
        annotations(title = "Debug: highlight", read_only_hint = true)
    )]
    #[instrument(skip_all)]
    pub async fn debug_inspect_highlight(
        &self,
        Parameters(PositionRequest {
            connection_id,
            buffer,
            row,
            col,
        }): Parameters<PositionRequest>,
    ) -> Result<CallToolResult, McpError> {
        let (data, warnings, target) = self
            .live_probe(
                &connection_id,
                LUA_HIGHLIGHTS,
                json!({ "op": "highlight", "buffer": buffer, "row": row, "col": col }),
            )
            .await?;
        tool_result(envelope(target, data, warnings, None))
    }

    #[tool(
        name = "debug_trace",
        description = "Temporary observation: record whitelisted autocommand events in the target Neovim for a limited time (start/get/stop/clear). It records observed events only, truncates event payloads, freezes stopped records until their retention timer, clears target data on disconnect and reports clear failures",
        annotations(title = "Debug: trace", read_only_hint = false)
    )]
    #[instrument(skip_all)]
    pub async fn debug_trace(
        &self,
        Parameters(TraceRequest {
            connection_id,
            action,
            trace_id,
            events,
            buffer,
            user_pattern,
            duration_ms,
            retention_ms,
            capacity,
            after,
            limit,
            cursor,
        }): Parameters<TraceRequest>,
    ) -> Result<CallToolResult, McpError> {
        self.debug_session.reap_idle().await;

        if action == TraceAction::Start {
            let pinned = self.get_connection_pinned(&connection_id)?;
            let generation = pinned.generation;
            let client = pinned.client;
            let id = format!(
                "{}-{}",
                self.debug_session.id(),
                self.debug_session.next_id("trace")
            );
            let duration_ms = duration_ms
                .unwrap_or(DEFAULT_TRACE_MS)
                .clamp(1_000, MAX_TRACE_MS);
            let capacity = capacity
                .unwrap_or(DEFAULT_TRACE_CAPACITY)
                .clamp(1, MAX_TRACE_CAPACITY);
            let retention_ms = retention_ms.unwrap_or(60_000).clamp(1_000, MAX_TRACE_MS);
            let (data, warnings) = run_probe(
                client.as_ref(),
                LUA_TRACE,
                &json!({
                    "op": "start",
                    "id": id,
                    "events": events,
                    "buffer": buffer,
                    "user_pattern": user_pattern,
                    "duration_ms": duration_ms,
                    "retention_ms": retention_ms,
                    "capacity": capacity,
                }),
                DEFAULT_PROBE_TIMEOUT,
            )
            .await?;
            let handle = TraceHandle {
                id: id.clone(),
                connection: ConnectionRef {
                    connection_id: connection_id.clone(),
                    generation,
                },
                target: client.target(),
                started_at: now_rfc3339(),
                duration_ms,
                retention_ms,
                capacity,
                events: data
                    .get("events")
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(|item| item.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default(),
                state: TraceState::Active,
                started_ms: self.debug_session.now_ms(),
                stopped_ms: None,
            };
            let describe = handle.describe();
            self.debug_session.insert_trace(handle);
            let target = target_value(&connection_id, client.target().as_deref());
            return tool_result(envelope(
                target,
                json!({ "trace": describe, "started": data }),
                warnings,
                None,
            ));
        }

        let trace_id = trace_id.ok_or_else(|| invalid_params("trace_id is required"))?;
        let handle = self
            .debug_session
            .trace(&trace_id)
            .ok_or_else(|| invalid(format!("unknown trace: {trace_id}")))?;

        if self.connection_generation(&handle.connection.connection_id)
            != Some(handle.connection.generation)
        {
            return Err(McpError::invalid_request(
                format!(
                    "trace '{trace_id}' belongs to an earlier connection to {}; start a new trace",
                    handle.connection.connection_id
                ),
                Some(json!({ "error_type": "stale_generation" })),
            ));
        }

        let target = target_value(&handle.connection.connection_id, handle.target.as_deref());

        if action == TraceAction::Clear {
            let mut warnings = Vec::new();
            if handle.state == TraceState::Active || handle.state == TraceState::Stopped {
                match self.get_connection(&handle.connection.connection_id) {
                    Ok(client) => {
                        let (data, mut probe_warnings) = run_probe(
                            client.as_ref(),
                            LUA_TRACE,
                            &json!({ "op": "clear", "id": trace_id }),
                            DEFAULT_PROBE_TIMEOUT,
                        )
                        .await
                        .map_err(|e| {
                            McpError::internal_error(
                                format!("failed to clear trace '{trace_id}' on the target: {e}"),
                                Some(json!({
                                    "error_type": "trace_clear_failed",
                                    "trace_id": trace_id,
                                })),
                            )
                        })?;
                        warnings.append(&mut probe_warnings);
                        if data.get("cleared").and_then(Value::as_bool) != Some(true) {
                            return Err(McpError::internal_error(
                                format!("the target did not confirm clearing trace '{trace_id}'"),
                                Some(json!({
                                    "error_type": "trace_clear_failed",
                                    "trace_id": trace_id,
                                })),
                            ));
                        }
                        if data.get("known").and_then(Value::as_bool) == Some(false) {
                            warnings.push(format!(
                                "trace '{trace_id}' was already released on the target"
                            ));
                        }
                    }
                    Err(e) => {
                        warnings.push(format!(
                            "target connection is gone: {e}; only the local record was removed"
                        ));
                    }
                }
            } else {
                warnings.push(format!(
                    "trace was already {}; only the local record was removed",
                    handle.state.as_str()
                ));
            }
            self.debug_session.remove_trace(&trace_id);
            return tool_result(envelope(
                target,
                json!({ "trace_id": trace_id, "cleared": true }),
                warnings,
                None,
            ));
        }

        if action == TraceAction::Stop {
            if handle.state == TraceState::Active {
                let client = self.get_connection(&handle.connection.connection_id)?;
                let (data, mut warnings) = run_probe(
                    client.as_ref(),
                    LUA_TRACE,
                    &json!({ "op": "stop", "id": trace_id }),
                    DEFAULT_PROBE_TIMEOUT,
                )
                .await?;
                if data.get("known").and_then(Value::as_bool) == Some(false) {
                    // The target no longer holds this trace (it expired on its
                    // own or was released). Do not claim a successful stop.
                    let now = self.debug_session.now_ms();
                    self.debug_session
                        .set_trace_state(&trace_id, TraceState::Expired, now);
                    let elapsed = now.saturating_sub(handle.started_ms);
                    let reason = if elapsed >= handle.duration_ms {
                        "its duration elapsed before stop was requested"
                    } else {
                        "its record is missing on the target and may have expired or been cleared"
                    };
                    warnings.push(format!(
                        "trace '{trace_id}' was not stopped: target record is no longer available ({reason}); marked expired"
                    ));
                    let describe = self.debug_session.trace(&trace_id).map(|h| h.describe());
                    return tool_result(envelope(
                        target,
                        json!({ "trace": describe, "stopped": data }),
                        warnings,
                        None,
                    ));
                }
                if data.get("stopped").and_then(Value::as_bool) != Some(true) {
                    warnings.push(format!(
                        "trace '{trace_id}' stop was not confirmed by the target; state was left unchanged"
                    ));
                    let describe = self.debug_session.trace(&trace_id).map(|h| h.describe());
                    return tool_result(envelope(
                        target,
                        json!({ "trace": describe, "stopped": data }),
                        warnings,
                        None,
                    ));
                }
                self.debug_session.set_trace_state(
                    &trace_id,
                    TraceState::Stopped,
                    self.debug_session.now_ms(),
                );
                let describe = self.debug_session.trace(&trace_id).map(|h| h.describe());
                return tool_result(envelope(
                    target,
                    json!({ "trace": describe, "stopped": data }),
                    warnings,
                    None,
                ));
            }
            return tool_result(envelope(
                target,
                json!({ "trace": handle.describe(), "stopped": false }),
                vec![format!("trace is already {}", handle.state.as_str())],
                None,
            ));
        }

        // Get
        if handle.state != TraceState::Active && handle.state != TraceState::Stopped {
            return tool_result(envelope(
                target,
                json!({
                    "trace": handle.describe(),
                    "events": [],
                    "retained": false,
                }),
                vec![format!(
                    "trace is {}; its records were released by the Neovim side",
                    handle.state.as_str()
                )],
                None,
            ));
        }

        let client = match self.get_connection(&handle.connection.connection_id) {
            Ok(client) => client,
            Err(e) => {
                self.debug_session.set_trace_state(
                    &trace_id,
                    TraceState::Detached,
                    self.debug_session.now_ms(),
                );
                return tool_result(envelope(
                    target,
                    json!({ "trace": handle.describe(), "events": [], "retained": false }),
                    vec![format!("target connection is gone: {e}")],
                    None,
                ));
            }
        };

        let (data, warnings) = run_probe(
            client.as_ref(),
            LUA_TRACE,
            &json!({ "op": "get", "id": trace_id, "after": after }),
            DEFAULT_PROBE_TIMEOUT,
        )
        .await?;
        if data.get("retained").and_then(Value::as_bool) == Some(false)
            && handle.state != TraceState::Expired
        {
            self.debug_session.set_trace_state(
                &trace_id,
                TraceState::Expired,
                self.debug_session.now_ms(),
            );
        }
        let (records, extra) = take_records(data, "events");
        let last_seq = records.last().and_then(|event| event.get("seq")).cloned();
        let mut extra = extra;
        if let Some(object) = extra.as_object_mut() {
            let describe = self
                .debug_session
                .trace(&trace_id)
                .map(|current| current.describe())
                .unwrap_or_else(|| handle.describe());
            object.insert("trace".to_string(), describe);
            object.insert("after_next".to_string(), last_seq.unwrap_or(Value::Null));
        }
        tool_result(paged_envelope(
            target,
            "events",
            &records,
            cursor.unwrap_or(0),
            page_size(limit),
            warnings,
            extra,
        ))
    }

    #[tool(
        name = "debug_snapshot",
        description = "Temporary observation: capture normalized configuration state from a connection into session memory (create), list, diff or delete it. Snapshots stay comparable after the connection is gone",
        annotations(title = "Debug: snapshot", read_only_hint = false)
    )]
    #[instrument(skip_all)]
    pub async fn debug_snapshot(
        &self,
        Parameters(SnapshotRequest {
            action,
            connection_id,
            snapshot_id,
            other_snapshot_id,
            sections,
            label,
            buffer,
        }): Parameters<SnapshotRequest>,
    ) -> Result<CallToolResult, McpError> {
        self.debug_session.reap_idle().await;

        match action {
            SnapshotAction::Create => {
                let connection_id = connection_id
                    .ok_or_else(|| invalid_params("connection_id is required for create"))?;
                let sections = requested_sections(sections)?;
                let pinned = self.get_connection_pinned(&connection_id)?;
                let generation = pinned.generation;
                let client = pinned.client;
                let target = target_value(&connection_id, client.target().as_deref());
                let collection_started_at = now_rfc3339();
                let collected =
                    collect_from_client(client.as_ref(), &sections, buffer, DEFAULT_PROBE_TIMEOUT)
                        .await;
                let id = self.debug_session.next_id("snap");
                let (snapshot, warnings) = build_snapshot(
                    id,
                    label,
                    ConnectionRef {
                        connection_id: connection_id.clone(),
                        generation,
                    },
                    client.target(),
                    collected,
                    collection_started_at,
                    self.debug_session.now_ms(),
                );
                let describe = snapshot.describe();
                self.debug_session.insert_snapshot(Arc::new(snapshot))?;
                tool_result(envelope(
                    target,
                    json!({ "snapshot": describe }),
                    warnings,
                    None,
                ))
            }
            SnapshotAction::List => {
                let snapshots = self.debug_session.list_snapshots();
                tool_result(envelope(
                    json!({ "session_id": self.debug_session.id() }),
                    json!({
                        "snapshots": snapshots,
                        "bytes": self.debug_session.snapshot_bytes(),
                    }),
                    Vec::new(),
                    None,
                ))
            }
            SnapshotAction::Diff => {
                let left_id = snapshot_id
                    .ok_or_else(|| invalid_params("snapshot_id is required for diff"))?;
                let right_id = other_snapshot_id
                    .ok_or_else(|| invalid_params("other_snapshot_id is required for diff"))?;
                let left = self
                    .debug_session
                    .snapshot(&left_id)
                    .ok_or_else(|| invalid(format!("unknown snapshot: {left_id}")))?;
                let right = self
                    .debug_session
                    .snapshot(&right_id)
                    .ok_or_else(|| invalid(format!("unknown snapshot: {right_id}")))?;
                let now = self.debug_session.now_ms();
                left.touch(now);
                right.touch(now);
                let diffs = diff_snapshots(&left, &right);
                let mut summary =
                    json!({ "added": 0, "removed": 0, "changed": 0, "uncomparable": 0 });
                for diff in &diffs {
                    summary["added"] =
                        json!(summary["added"].as_u64().unwrap_or(0) + diff.added.len() as u64);
                    summary["removed"] =
                        json!(summary["removed"].as_u64().unwrap_or(0) + diff.removed.len() as u64);
                    summary["changed"] =
                        json!(summary["changed"].as_u64().unwrap_or(0) + diff.changed.len() as u64);
                    summary["uncomparable"] = json!(
                        summary["uncomparable"].as_u64().unwrap_or(0)
                            + diff.uncomparable.len() as u64
                    );
                }
                let mut warnings = Vec::new();
                if diffs.iter().any(|diff| diff.status != "compared") {
                    warnings.push(
                        "some sections are partial or missing; their differences are listed as uncomparable"
                            .to_string(),
                    );
                }
                tool_result(envelope(
                    json!({ "session_id": self.debug_session.id() }),
                    json!({
                        "from": left.describe(),
                        "to": right.describe(),
                        "sections": diffs.iter().map(|diff| diff.to_json()).collect::<Vec<_>>(),
                        "summary": summary,
                    }),
                    warnings,
                    None,
                ))
            }
            SnapshotAction::Delete => {
                let id = snapshot_id
                    .ok_or_else(|| invalid_params("snapshot_id is required for delete"))?;
                let deleted = self.debug_session.delete_snapshot(&id);
                tool_result(envelope(
                    json!({ "session_id": self.debug_session.id() }),
                    json!({ "snapshot_id": id, "deleted": deleted }),
                    Vec::new(),
                    None,
                ))
            }
        }
    }

    #[tool(
        name = "debug_sandbox",
        description = "Runs configuration: manage isolated Neovim instances owned by this server (plan/create/list/destroy/reload) and run, compare or test fixed steps in them. Data fidelity: seed_data_from copies a host XDG data directory into private XDG, data_dirs adds host data directories to the runtimepath in place (not read-only, isolation_not_guaranteed=true); network is disabled by default (allow_network=false, best-effort proxy/GIT_* boundary, not a security isolation boundary); network_allowed is reported in plan and result. Startup timeout defaults to 60000 ms (maximum 180000 ms); idle TTL defaults to 900000 ms and every successful call renews it, list reports remaining_ms and expired. custom mode config_path is optional (generated minimal entry) and plugin_source is copy (default) or link (isolation_not_guaranteed=true). Copied or linked configuration, and clean/minimal runs with seed_data_from or data_dirs, require confirm_trusted=true plus trust_digest equal to the recomputed plan digest; steps may execute arbitrary Lua and Ex commands with side effects (lua, command, reload, keys, tests, screen). After a restart, read-only action list_orphans lists leftover experiment directories with reasons and, for reclaimable ones, short-lived session-bound cleanup_digest; cleanup_orphan requires confirm_cleanup=true, candidate_id and cleanup_digest from that listing, re-verifies ownership/record/process/mount/lock, never kills processes and refuses active or ambiguous candidates. The working instance is not modified",
        output_schema = crate::server::debug::structured_output_schema(),
        annotations(title = "Debug: sandbox", read_only_hint = false)
    )]
    #[instrument(skip_all)]
    pub async fn debug_sandbox(
        &self,
        Parameters(SandboxRequest {
            action,
            experiment_id,
            candidate_id,
            cleanup_digest,
            confirm_cleanup,
            other_experiment_id,
            mode,
            config_path,
            plugin_dirs,
            files,
            plugins,
            label,
            confirm_trusted,
            trust_digest,
            steps,
            timeout_ms,
            seed_data_from,
            data_dirs,
            allow_network,
            startup_timeout_ms,
            ttl_ms,
            plugin_source,
            module_prefixes,
            setup,
            ui_backend,
            rows,
            cols,
            terminal,
            image_id,
            control_key,
            keys,
            cursor,
            limit,
            idle_ms,
            key_mode,
        }): Parameters<SandboxRequest>,
    ) -> Result<CallToolResult, McpError> {
        // Orphan recovery calls must be read-only listings and targeted
        // deletions; they do not trigger incidental idle reaping of the
        // current session's own experiments.
        if !matches!(
            action,
            SandboxAction::ListOrphans | SandboxAction::CleanupOrphan
        ) {
            self.debug_session.reap_idle().await;
        }
        let session_target = json!({ "session_id": self.debug_session.id() });

        match action {
            SandboxAction::ListOrphans => {
                let scan = super::recovery::list_orphans().map_err(|message| {
                    McpError::internal_error(
                        format!("list_orphans failed: {message}"),
                        Some(json!({ "error_type": "orphan_list_failed", "message": message })),
                    )
                })?;
                let mut orphans = Vec::new();
                for entry in scan.entries {
                    let mut candidate = entry.candidate;
                    if let Some(reclaimable) = entry.reclaimable {
                        let (digest, expires_ms) = self.debug_session.issue_orphan_grant(
                            reclaimable.candidate_id,
                            reclaimable.directory_name,
                            reclaimable.directory_identity,
                            reclaimable.record_digest,
                        );
                        candidate.cleanup_digest = Some(digest);
                        candidate.digest_expires_in_ms = Some(expires_ms);
                    }
                    orphans.push(serde_json::to_value(candidate).unwrap_or(Value::Null));
                }
                tool_result(envelope(
                    session_target,
                    json!({
                        "parent": scan.parent,
                        "parent_exists": scan.parent_exists,
                        "parent_secure": scan.parent_secure,
                        "platform_supported": scan.platform_supported,
                        "orphans": orphans,
                        "errors": scan.errors,
                    }),
                    Vec::new(),
                    None,
                ))
            }
            SandboxAction::CleanupOrphan => {
                let candidate_id = candidate_id
                    .ok_or_else(|| invalid_params("candidate_id is required for cleanup_orphan"))?;
                let digest = cleanup_digest.ok_or_else(|| {
                    invalid_params("cleanup_digest is required for cleanup_orphan")
                })?;
                if confirm_cleanup != Some(true) {
                    return Err(McpError::invalid_request(
                        "cleanup_orphan requires confirm_cleanup=true, candidate_id and cleanup_digest from a current list_orphans result",
                        Some(json!({
                            "error_type": "confirmation_required",
                            "candidate_id": candidate_id,
                        })),
                    ));
                }
                if candidate_id.is_empty()
                    || candidate_id.len() > 128
                    || !candidate_id
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                {
                    return Err(invalid_params(
                        "candidate_id must be a sandbox identifier from list_orphans, not a path or old experiment id",
                    ));
                }
                if digest.is_empty() || digest.len() > 256 {
                    return Err(invalid_params("cleanup_digest is invalid"));
                }
                let now = self.debug_session.now_ms();
                let grant = self
                    .debug_session
                    .take_orphan_grant(&candidate_id, &digest, now)
                    .map_err(|(reason, message)| {
                        McpError::invalid_request(
                            message.clone(),
                            Some(json!({
                                "error_type": "orphan_candidate_rejected",
                                "reason": reason,
                                "candidate_id": candidate_id,
                                "message": message,
                            })),
                        )
                    })?;
                match super::recovery::cleanup_orphan(&grant) {
                    Ok(report) => tool_result(envelope(
                        session_target,
                        json!({
                            "candidate_id": report.candidate_id,
                            "status": "cleaned",
                            "directory_removed": report.directory_removed,
                            "record_removed": report.record_removed,
                            "processes_verified_exited": report.processes_verified_exited,
                            "notes": report.notes,
                        }),
                        Vec::new(),
                        None,
                    )),
                    Err(error) => Err(McpError::internal_error(
                        format!("cleanup_orphan failed: {}", error.message),
                        Some(json!({
                            "error_type": "orphan_cleanup_failed",
                            "reason": error.reason,
                            "candidate_id": candidate_id,
                            "message": error.message,
                            "cleanup": {
                                "process_reaped": false,
                                "directory_removed": false,
                                "record_removed": false,
                            },
                        })),
                    )),
                }
            }
            SandboxAction::Plan | SandboxAction::Create => {
                let spec = SandboxSpec {
                    mode,
                    config_path,
                    plugin_dirs,
                    files,
                    plugins,
                    label,
                    seed_data_from,
                    data_dirs,
                    allow_network,
                    startup_timeout_ms,
                    ttl_ms,
                    plugin_source,
                    ui_backend,
                    rows,
                    cols,
                    terminal,
                };
                let resolved = resolve(&spec).map_err(invalid_params)?;
                let plan = resolved.plan(&spec);
                if action == SandboxAction::Plan {
                    return tool_result(envelope(
                        session_target,
                        json!({ "plan": plan }),
                        Vec::new(),
                        None,
                    ));
                }
                if plan.requires_confirmation {
                    let confirmed = confirm_trusted == Some(true);
                    let digest_matches =
                        trust_digest.as_deref() == Some(plan.trust_digest.as_str());
                    if !confirmed || !digest_matches {
                        let reason = if !confirmed {
                            "confirm_trusted=true is required"
                        } else {
                            "trust_digest is missing or does not match the current plan (inputs or resolved paths changed)"
                        };
                        return Err(McpError::invalid_request(
                            format!(
                                "{} mode with entry {} requires confirmation: {reason}; review the new plan and call again with confirm_trusted=true and trust_digest equal to plan.trust_digest",
                                plan.mode.as_str(),
                                plan.entry.clone().unwrap_or_default()
                            ),
                            Some(json!({
                                "error_type": "confirmation_required",
                                "plan": plan,
                            })),
                        ));
                    }
                }

                let id = self.debug_session.next_id("exp");
                let sandbox = Sandbox::create_resolved_with_session(
                    &id,
                    &spec,
                    &resolved,
                    &LaunchOptions::default(),
                    self.debug_session.id(),
                )
                .await
                .map_err(|e| {
                    McpError::internal_error(
                        format!("{e}"),
                        Some(json!({
                            "error_type": "sandbox_start_failed",
                            "stage": e.stage,
                            "log_tail": e.log_tail,
                            "pid": e.pid,
                            "residual_pid": e.residual_pid,
                            "cleanup": e.cleanup,
                        })),
                    )
                })?;
                let target = sandbox.target_value();
                let pid = sandbox.pid;
                let ui_backend_name = spec.ui_backend().as_str();
                let private_root = sandbox.root_path().map(|root| root.display().to_string());
                let handle = SandboxHandle::new(
                    id.clone(),
                    spec,
                    sandbox,
                    now_rfc3339(),
                    self.debug_session.now_ms(),
                    Some(plan.trust_digest.clone()),
                );
                self.debug_session.insert_sandbox(handle);
                tool_result(envelope(
                    target,
                    json!({
                        "experiment_id": id,
                        "status": "ready",
                        "pid": pid,
                        "private_root": private_root,
                        "network_allowed": plan.network_allowed,
                        "isolation_not_guaranteed": plan.isolation_not_guaranteed,
                        "ttl_ms": plan.ttl_ms,
                        "ui_backend": ui_backend_name,
                        "capabilities": plan.capabilities,
                        "plan": plan,
                    }),
                    Vec::new(),
                    None,
                ))
            }
            SandboxAction::List => tool_result(envelope(
                session_target,
                json!({ "experiments": self.debug_session.list_sandboxes() }),
                Vec::new(),
                None,
            )),
            SandboxAction::Destroy => {
                let id = experiment_id
                    .ok_or_else(|| invalid_params("experiment_id is required for destroy"))?;
                let handle = self.debug_session.sandbox(&id).ok_or_else(|| {
                    invalid(format!("unknown experiment: {id} (already destroyed?)"))
                })?;
                let now = self.debug_session.now_ms();
                handle.touch(now);
                let cleanup = self
                    .debug_session
                    .close_sandbox_at(&handle, now)
                    .await
                    .unwrap_or_default();
                let status = if cleanup.ok() {
                    self.debug_session.remove_sandbox(&id);
                    SandboxStatus::Closed
                } else {
                    SandboxStatus::CleanupFailed
                };
                tool_result(envelope(
                    json!({ "experiment_id": id }),
                    json!({ "experiment_id": id, "status": status.as_str(), "cleanup": cleanup }),
                    Vec::new(),
                    None,
                ))
            }
            SandboxAction::ObserveTerminal => {
                let id = experiment_id.ok_or_else(|| {
                    invalid_params("experiment_id is required for observe_terminal")
                })?;
                let handle = self
                    .debug_session
                    .sandbox(&id)
                    .ok_or_else(|| invalid(format!("unknown experiment: {id}")))?;
                handle.touch(self.debug_session.now_ms());
                let terminal = handle.terminal.clone().ok_or_else(|| {
                    McpError::invalid_request(
                        "this experiment does not have a managed terminal backend",
                        Some(json!({
                            "error_type": "unsupported_capability",
                            "backend": handle.spec.ui_backend().as_str(),
                        })),
                    )
                })?;
                let budget = step_timeout(timeout_ms);
                if let Some(idle) = idle_ms {
                    let idle = idle.min(budget.as_millis() as u64);
                    let deadline = std::time::Instant::now() + budget;
                    let mut last_seq = terminal.output_seq();
                    loop {
                        tokio::time::sleep(Duration::from_millis(idle.max(1))).await;
                        let seq = terminal.output_seq();
                        if seq == last_seq || std::time::Instant::now() >= deadline {
                            break;
                        }
                        last_seq = seq;
                    }
                }
                let observation = terminal.observation().map_err(|message| {
                    McpError::invalid_request(
                        message.clone(),
                        Some(json!({ "error_type": "terminal_unavailable", "message": message })),
                    )
                })?;
                let mut data = observation;
                if let Some(map) = data.as_object_mut() {
                    map.insert("experiment_id".to_string(), json!(id));
                    map.insert("terminal_kind".to_string(), json!(terminal.kind.as_str()));
                    map.insert(
                        "size".to_string(),
                        json!({
                            "cols": terminal.size().0,
                            "rows": terminal.size().1,
                        }),
                    );
                    if cursor.is_some() || limit.is_some() {
                        let all_lines: Vec<String> = map
                            .get("lines")
                            .and_then(Value::as_array)
                            .map(|items| {
                                items
                                    .iter()
                                    .filter_map(Value::as_str)
                                    .map(str::to_string)
                                    .collect()
                            })
                            .unwrap_or_default();
                        let total = all_lines.len();
                        let start = cursor.unwrap_or(0).min(total);
                        let page_limit = page_size(limit);
                        let end = (start + page_limit).min(total);
                        let page_lines: Vec<String> = all_lines[start..end].to_vec();
                        map.insert("lines".to_string(), json!(page_lines.clone()));
                        map.insert("text".to_string(), json!(page_lines.join("\n")));
                        map.insert(
                            "page".to_string(),
                            json!({
                                "cursor": start,
                                "limit": page_limit,
                                "returned": end - start,
                                "total": total,
                                "next_cursor": (end < total).then_some(end),
                            }),
                        );
                    }
                }
                tool_result(envelope(
                    json!({ "experiment_id": id, "source": terminal.source() }),
                    data,
                    Vec::new(),
                    None,
                ))
            }
            SandboxAction::Capture => {
                let id = experiment_id
                    .ok_or_else(|| invalid_params("experiment_id is required for capture"))?;
                let handle = self
                    .debug_session
                    .sandbox(&id)
                    .ok_or_else(|| invalid(format!("unknown experiment: {id}")))?;
                handle.touch(self.debug_session.now_ms());
                let terminal = handle.terminal.clone().ok_or_else(|| {
                    McpError::invalid_request(
                        "this experiment does not have a managed terminal backend",
                        Some(json!({
                            "error_type": "unsupported_capability",
                            "backend": handle.spec.ui_backend().as_str(),
                        })),
                    )
                })?;
                let outcome = terminal
                    .capture_pty(&self.debug_session.artifacts, &id, None)
                    .map_err(|error| {
                        McpError::internal_error(error.message(), Some(error.to_json()))
                    })?;
                let source = outcome.artifact.source.clone();
                let mut data = outcome.artifact.describe();
                if let Some(map) = data.as_object_mut() {
                    map.insert("experiment_id".to_string(), json!(id));
                    map.insert(
                        "visual_pass".to_string(),
                        outcome
                            .receipt_metadata
                            .get("visual_pass")
                            .cloned()
                            .unwrap_or(json!(false)),
                    );
                    map.insert(
                        "missing_glyphs".to_string(),
                        outcome
                            .receipt_metadata
                            .get("missing_glyphs")
                            .cloned()
                            .unwrap_or(json!([])),
                    );
                }
                let warnings = outcome.warnings;
                tool_result(envelope(
                    json!({ "experiment_id": id, "source": source }),
                    data,
                    warnings,
                    None,
                ))
            }
            SandboxAction::ReadImage => {
                let image_id = image_id
                    .or(keys)
                    .ok_or_else(|| invalid_params("image_id is required for read_image"))?;
                let artifact = self
                    .debug_session
                    .artifacts
                    .get(&image_id)
                    .map_err(|error| {
                        McpError::invalid_request(error.message(), Some(error.to_json()))
                    })?;
                let meta = envelope(
                    json!({ "session_id": self.debug_session.id() }),
                    artifact.describe(),
                    Vec::new(),
                    None,
                );
                let encoded = base64_encode(&artifact.data);
                let mut contents = vec![rmcp::model::Content::json(meta)?];
                contents.push(rmcp::model::Content::image(encoded, "image/png"));
                Ok(CallToolResult::success(contents))
            }
            SandboxAction::Recover => {
                let id = experiment_id
                    .ok_or_else(|| invalid_params("experiment_id is required for recover"))?;
                let handle = self
                    .debug_session
                    .sandbox(&id)
                    .ok_or_else(|| invalid(format!("unknown experiment: {id}")))?;
                handle.touch(self.debug_session.now_ms());
                let terminal = handle.terminal.clone().ok_or_else(|| {
                    McpError::invalid_request(
                        "this experiment does not have a managed terminal backend",
                        Some(json!({ "error_type": "unsupported_capability" })),
                    )
                })?;
                let key = control_key
                    .or(keys)
                    .ok_or_else(|| invalid_params("recover requires an explicit control_key"))?;
                let recovered = terminal.recover(&key).map_err(|message| {
                    McpError::invalid_request(
                        message.clone(),
                        Some(json!({ "error_type": "invalid_control_key", "message": message })),
                    )
                })?;
                if recovered.get("status").and_then(Value::as_str) != Some("sent") {
                    return Err(McpError::internal_error(
                        "recovery control key outcome is uncertain; it was not retried",
                        Some(json!({
                            "error_type": "input_outcome_unknown",
                            "experiment_id": id,
                            "auto_retry": false,
                            "recovered": recovered,
                        })),
                    ));
                }
                let observation = terminal.observation().unwrap_or(Value::Null);
                tool_result(envelope(
                    json!({ "experiment_id": id, "source": terminal.source() }),
                    json!({
                        "experiment_id": id,
                        "recovered": recovered,
                        "observation": observation,
                        "auto_retry": false,
                        "input_replayed": false,
                        "source": terminal.kind.as_str(),
                    }),
                    Vec::new(),
                    None,
                ))
            }
            SandboxAction::Resize => {
                let id = experiment_id
                    .ok_or_else(|| invalid_params("experiment_id is required for resize"))?;
                let handle = self
                    .debug_session
                    .sandbox(&id)
                    .ok_or_else(|| invalid(format!("unknown experiment: {id}")))?;
                handle.touch(self.debug_session.now_ms());
                let terminal = handle.terminal.clone().ok_or_else(|| {
                    McpError::invalid_request(
                        "this experiment does not have a managed terminal backend",
                        Some(json!({ "error_type": "unsupported_capability" })),
                    )
                })?;
                let new_cols = cols.ok_or_else(|| invalid_params("cols is required for resize"))?;
                let new_rows = rows.ok_or_else(|| invalid_params("rows is required for resize"))?;
                let resized = terminal
                    .resize(new_cols, new_rows, step_timeout(timeout_ms))
                    .await
                    .map_err(|message| {
                        McpError::invalid_request(
                            message.clone(),
                            Some(json!({
                                "error_type": "terminal_resize_failed",
                                "message": message,
                                "actual": { "cols": terminal.size().0, "rows": terminal.size().1 },
                            })),
                        )
                    })?;
                tool_result(envelope(
                    json!({ "experiment_id": id, "source": terminal.source() }),
                    json!({
                        "experiment_id": id,
                        "resized": resized.get("resized").cloned().unwrap_or(json!(true)),
                        "cols": terminal.size().0,
                        "rows": terminal.size().1,
                        "actual": resized.get("actual").cloned().unwrap_or(json!({
                            "cols": terminal.size().0,
                            "rows": terminal.size().1,
                        })),
                        "source": terminal.source(),
                        "resize": resized,
                        "size": { "cols": terminal.size().0, "rows": terminal.size().1 },
                    }),
                    Vec::new(),
                    None,
                ))
            }
            SandboxAction::Input => {
                let id = experiment_id
                    .ok_or_else(|| invalid_params("experiment_id is required for input"))?;
                let handle = self
                    .debug_session
                    .sandbox(&id)
                    .ok_or_else(|| invalid(format!("unknown experiment: {id}")))?;
                handle.touch(self.debug_session.now_ms());
                let terminal = handle.terminal.clone().ok_or_else(|| {
                    McpError::invalid_request(
                        "this experiment does not have a managed terminal backend",
                        Some(json!({ "error_type": "unsupported_capability" })),
                    )
                })?;
                let mut input_keys =
                    keys.ok_or_else(|| invalid_params("keys is required for terminal input"))?;
                if matches!(key_mode, Some(super::replay::KeyInputMode::Insert)) {
                    input_keys = format!("i{input_keys}<Esc>");
                }
                let report = terminal.write_keys(&input_keys).map_err(|message| {
                    McpError::invalid_request(
                        message.clone(),
                        Some(json!({ "error_type": "invalid_keys", "message": message })),
                    )
                })?;
                if report.status != "sent" {
                    return Err(McpError::internal_error(
                        "terminal input outcome is uncertain; the remaining bytes were not retried",
                        Some(json!({
                            "error_type": "input_outcome_unknown",
                            "experiment_id": id,
                            "accepted_bytes": report.accepted_bytes,
                            "total_bytes": report.total_bytes,
                            "status": report.status,
                            "uncertain": report.uncertain,
                            "write": report.to_json(),
                            "auto_retry": false,
                        })),
                    ));
                }
                tool_result(envelope(
                    json!({ "experiment_id": id, "source": terminal.source() }),
                    json!({
                        "experiment_id": id,
                        "accepted": true,
                        "status": "sent",
                        "write": report.to_json(),
                        "output_seq": terminal.output_seq(),
                        "auto_retry": false,
                    }),
                    Vec::new(),
                    None,
                ))
            }
            SandboxAction::Run => {
                let id = experiment_id
                    .ok_or_else(|| invalid_params("experiment_id is required for run"))?;
                let handle = self
                    .debug_session
                    .sandbox(&id)
                    .ok_or_else(|| invalid(format!("unknown experiment: {id}")))?;
                handle.touch(self.debug_session.now_ms());
                let mut inner = handle.inner.lock().await;
                if inner.sandbox.is_none() {
                    return Err(invalid(format!("experiment {id} is closed")));
                }
                inner.status = SandboxStatus::Running;
                let (target, report) = {
                    let sandbox = inner.sandbox.as_mut().expect("checked above");
                    let target = sandbox.target_value();
                    let report = run_steps(sandbox, &steps, step_timeout(timeout_ms)).await;
                    (target, report)
                };
                inner.status = SandboxStatus::Ready;
                let verdict = report.verdict();
                let mut warnings = Vec::new();
                if !report.completed {
                    warnings.push(format!(
                        "run stopped at step {}; later steps were not executed",
                        report.failed_index.unwrap_or(0)
                    ));
                }
                tool_result(envelope(
                    target,
                    json!({
                        "run": report.to_json(),
                        "verdict": match verdict {
                            super::replay::Verdict::Pass => "pass",
                            super::replay::Verdict::Fail(_) => "fail",
                            super::replay::Verdict::Invalid(_) => "invalid",
                        },
                    }),
                    warnings,
                    None,
                ))
            }
            SandboxAction::Compare => {
                let first = experiment_id
                    .ok_or_else(|| invalid_params("experiment_id is required for compare"))?;
                let second = other_experiment_id
                    .ok_or_else(|| invalid_params("other_experiment_id is required for compare"))?;
                if first == second {
                    return Err(invalid_params(
                        "experiment_id and other_experiment_id must name two different experiments",
                    ));
                }
                let handle_a = self
                    .debug_session
                    .sandbox(&first)
                    .ok_or_else(|| invalid(format!("unknown experiment: {first}")))?;
                let handle_b = self
                    .debug_session
                    .sandbox(&second)
                    .ok_or_else(|| invalid(format!("unknown experiment: {second}")))?;
                let now = self.debug_session.now_ms();
                handle_a.touch(now);
                handle_b.touch(now);
                // Lock in a stable order so two compare calls cannot deadlock.
                let (mut first_inner, mut second_inner) = if first <= second {
                    (handle_a.inner.lock().await, handle_b.inner.lock().await)
                } else {
                    (handle_b.inner.lock().await, handle_a.inner.lock().await)
                };
                let (first_inner, second_inner) = if first <= second {
                    (&mut *first_inner, &mut *second_inner)
                } else {
                    (&mut *second_inner, &mut *first_inner)
                };
                let sandbox_a = first_inner
                    .sandbox
                    .as_mut()
                    .ok_or_else(|| invalid(format!("experiment {first} is closed")))?;
                let sandbox_b = second_inner
                    .sandbox
                    .as_mut()
                    .ok_or_else(|| invalid(format!("experiment {second} is closed")))?;
                let report_a = run_steps(sandbox_a, &steps, step_timeout(timeout_ms)).await;
                let report_b = run_steps(sandbox_b, &steps, step_timeout(timeout_ms)).await;

                let differences: Vec<Value> = steps
                    .iter()
                    .enumerate()
                    .map(|(index, _step)| {
                        let a = report_a.steps.get(index);
                        let b = report_b.steps.get(index);
                        let status_a = a.map(|s| s.status.as_str());
                        let status_b = b.map(|s| s.status.as_str());
                        json!({
                            "index": index,
                            "kind": a.map(|s| s.kind).or(b.map(|s| s.kind)),
                            "status_a": status_a,
                            "status_b": status_b,
                            "message_a": a.and_then(|s| s.message.clone()),
                            "message_b": b.and_then(|s| s.message.clone()),
                            "differs": status_a != status_b
                                || a.and_then(|s| s.result.clone()) != b.and_then(|s| s.result.clone())
                                || a.and_then(|s| s.message.clone()) != b.and_then(|s| s.message.clone()),
                        })
                    })
                    .collect();
                let agree = runs_agree(&report_a, &report_b);
                tool_result(envelope(
                    json!({ "experiment_id": first, "other_experiment_id": second }),
                    json!({
                        "a": report_a.to_json(),
                        "b": report_b.to_json(),
                        "differences": differences,
                        "agree": agree,
                    }),
                    Vec::new(),
                    None,
                ))
            }
            SandboxAction::Reload => {
                let id = experiment_id
                    .ok_or_else(|| invalid_params("experiment_id is required for reload"))?;
                let handle = self
                    .debug_session
                    .sandbox(&id)
                    .ok_or_else(|| invalid(format!("unknown experiment: {id}")))?;
                handle.touch(self.debug_session.now_ms());
                let mut inner = handle.inner.lock().await;
                if inner.sandbox.is_none() {
                    return Err(invalid(format!("experiment {id} is closed")));
                }
                let params = super::replay::ReloadParams {
                    plugin_dirs: plugin_dirs
                        .iter()
                        .map(|path| path.display().to_string())
                        .collect(),
                    module_prefixes: module_prefixes.unwrap_or_default(),
                    setup,
                };
                inner.status = SandboxStatus::Running;
                let (target, result) = {
                    let sandbox = inner.sandbox.as_ref().expect("checked above");
                    let target = sandbox.target_value();
                    let result = super::replay::reload_sandbox(sandbox, &params).await;
                    (target, result)
                };
                handle.touch(self.debug_session.now_ms());
                inner.status = SandboxStatus::Ready;
                match result {
                    Ok(data) => {
                        let mut data = data;
                        if let Some(object) = data.as_object_mut() {
                            object.insert("experiment_id".to_string(), json!(id));
                        }
                        let warnings: Vec<String> = data
                            .get("warnings")
                            .and_then(Value::as_array)
                            .map(|items| {
                                items
                                    .iter()
                                    .filter_map(Value::as_str)
                                    .map(str::to_string)
                                    .collect()
                            })
                            .unwrap_or_default();
                        tool_result(envelope(target, data, warnings, None))
                    }
                    Err(message) => Err(McpError::internal_error(
                        format!("reload failed: {message}"),
                        Some(json!({ "error_type": "reload_failed", "experiment_id": id })),
                    )),
                }
            }
        }
    }

    #[tool(
        name = "debug_run_tests",
        description = "Runs configuration: run a plenary/busted, mini.test or bare Lua test file in a separate nvim --headless child process using the experiment's XDG environment and runtimepath. Selection scope defaults to file; explicit runner mini also supports suite (project_dir, tests/**/test_*.lua), case (file + case_id) and at_location (file + 1-based line). Returns counts (pass/fail/error/skip), status, complete, reason, incomplete_reasons, skips, notes, cases, failed names with snippets, exit code, report_path and run_id; budget defaults to 120000 ms (maximum 600000 ms); output is paged with page.cursor/returned/total/next_cursor; pass run_id with cursor/limit for read-only pagination without rerunning (never combined with execution selectors); a missing runner is runner_missing, an untrusted mini.test stand-in is runner_invalid, and zero cases/all skipped are not reported as passing",
        annotations(title = "Debug: run tests", read_only_hint = false)
    )]
    #[instrument(skip_all)]
    pub async fn debug_run_tests(
        &self,
        Parameters(RunTestsRequest {
            experiment_id,
            runner,
            file,
            scope,
            project_dir,
            case_id,
            line,
            run_id,
            timeout_ms,
            cursor,
            limit,
        }): Parameters<RunTestsRequest>,
    ) -> Result<CallToolResult, McpError> {
        self.debug_session.reap_idle().await;
        let handle = self
            .debug_session
            .sandbox(&experiment_id)
            .ok_or_else(|| invalid(format!("unknown experiment: {experiment_id}")))?;
        handle.touch(self.debug_session.now_ms());
        let mut inner = handle.inner.lock().await;
        if inner.sandbox.is_none() {
            return Err(invalid(format!("experiment {experiment_id} is closed")));
        }
        if let Some(run_id) = run_id {
            // Read-only continuation: only the stored report is read. Any
            // execution selector mixed with run_id is rejected.
            if file.is_some()
                || scope.is_some()
                || project_dir.is_some()
                || case_id.is_some()
                || line.is_some()
                || runner != super::tests::TestRunner::Auto
            {
                return Err(invalid_params(
                    "run_id is a read-only continuation selector and cannot be combined with runner, file, scope, project_dir, case_id or line",
                ));
            }
            let sandbox = inner.sandbox.as_ref().expect("checked above");
            let target = sandbox.target_value();
            let (mut summary, records) = match super::tests::read_run_report(sandbox, &run_id) {
                Ok(value) => value,
                Err(error) => {
                    return Err(McpError::invalid_request(
                        error.message(),
                        Some(json!({
                            "error_type": error.kind(),
                            "experiment_id": experiment_id,
                            "run_id": run_id,
                        })),
                    ));
                }
            };
            if let Some(object) = summary.as_object_mut() {
                object.insert("read_only".to_string(), json!(true));
            }
            handle.touch(self.debug_session.now_ms());
            return tool_result(super::paged_envelope(
                target,
                "failures",
                &records,
                cursor.unwrap_or(0),
                limit.unwrap_or(super::DEFAULT_PAGE_SIZE),
                Vec::new(),
                summary,
            ));
        }
        inner.status = SandboxStatus::Running;
        let request = super::tests::TestRunRequest {
            runner,
            file,
            scope: scope.unwrap_or_default(),
            project_dir,
            case_id,
            line,
            timeout_ms,
        };
        let (target, result) = {
            let sandbox = inner.sandbox.as_ref().expect("checked above");
            let target = sandbox.target_value();
            let result = super::tests::run_tests(sandbox, &request).await;
            (target, result)
        };
        handle.touch(self.debug_session.now_ms());
        inner.status = SandboxStatus::Ready;
        let report = match result {
            Ok(report) => report,
            Err(error) => {
                return Err(McpError::invalid_request(
                    error.message(),
                    Some(json!({
                        "error_type": error.kind(),
                        "experiment_id": experiment_id,
                        "runner": runner.as_str(),
                    })),
                ));
            }
        };
        let records = report.failure_records();
        let mut warnings = Vec::new();
        if report.timed_out {
            warnings.push(format!(
                "test run timed out after {} ms; completed cases were kept",
                report.timeout_ms
            ));
        }
        if !report.parsed {
            warnings.push("test output could not be parsed; raw tails are included".to_string());
        }
        warnings.extend(report.warnings.clone());
        let extra = report.summary_json();
        tool_result(super::paged_envelope(
            target,
            "failures",
            &records,
            cursor.unwrap_or(0),
            limit.unwrap_or(super::DEFAULT_PAGE_SIZE),
            warnings,
            extra,
        ))
    }

    #[tool(
        name = "debug_reproduce_issue",
        description = "Runs configuration: replay fixed steps in an experiment, compare the configuration before and after, and report step numbers, messages, snapshot differences and failure reasons. Steps include open/lua/command/trigger/wait/query/assert plus reload (controlled module/script reload), keys (nvim_input/normal!/insert), tests (separate-process plenary/mini/lua runner with the same scope/file/project_dir/case_id/line selection as debug_run_tests; non-passing test runs stop the replay) and screen (nvim_ui_attach main text grid). Lua and Ex steps execute arbitrary code with your user permissions and side effects inside the isolated instance; only use trusted steps. The working instance is not modified; a draft confirmation re-checks capture read authorization at validation and immediately before execution admission, rejecting expired, revoked or cleared sessions before any step runs",
        output_schema = crate::server::debug::structured_output_schema(),
        annotations(title = "Debug: reproduce issue", read_only_hint = false)
    )]
    #[instrument(skip_all)]
    pub async fn debug_reproduce_issue(
        &self,
        Parameters(ReproduceRequest {
            experiment_id,
            steps,
            draft,
            snapshot_sections,
            timeout_ms,
        }): Parameters<ReproduceRequest>,
    ) -> Result<CallToolResult, McpError> {
        self.debug_session.reap_idle().await;
        let sections = requested_sections(snapshot_sections)?;
        let handle = self
            .debug_session
            .sandbox(&experiment_id)
            .ok_or_else(|| invalid(format!("unknown experiment: {experiment_id}")))?;
        handle.touch(self.debug_session.now_ms());
        let mut draft_admission: Option<(String, String)> = None;
        let draft_meta = if let Some(draft) = draft {
            if steps.iter().any(|step| {
                matches!(
                    step,
                    Step::Lua {
                        auto_dismiss: Some(true),
                        ..
                    } | Step::Command {
                        auto_dismiss: Some(true),
                        ..
                    }
                )
            }) {
                return Err(McpError::invalid_request(
                    "recorded capture drafts cannot carry auto_dismiss authorization; submit direct steps instead",
                    Some(json!({
                        "error_type": "draft_auto_dismiss_forbidden",
                        "session_id": draft.session_id,
                        "draft_hash": draft.draft_hash,
                    })),
                ));
            }
            if draft.confirm != Some(true) {
                return Err(McpError::invalid_request(
                    "replaying a live-capture draft requires explicit confirmation of the reviewed steps and configuration digest",
                    Some(json!({
                        "error_type": "confirmation_required",
                        "draft_hash": draft.draft_hash,
                        "expected_config_digest": handle.confirmed_digest,
                        "confirmation_required": true,
                    })),
                ));
            }
            let confirmed = handle.confirmed_digest.clone().unwrap_or_default();
            let current = super::sandbox::trust_digest_for_spec(&handle.spec).map_err(|error| {
                invalid(format!(
                    "experiment configuration cannot be re-planned: {error}"
                ))
            })?;
            if confirmed.is_empty() || draft.config_digest != confirmed || current != confirmed {
                return Err(McpError::invalid_request(
                    "the draft configuration digest does not match the confirmed experiment configuration; review the changed plan and confirm again",
                    Some(json!({
                        "error_type": "configuration_changed",
                        "provided_config_digest": draft.config_digest,
                        "confirmed_config_digest": confirmed,
                        "current_config_digest": current,
                        "confirmation_required": true,
                    })),
                ));
            }
            let session = self
                .debug_session
                .recording(&draft.session_id)
                .ok_or_else(|| {
                    McpError::invalid_request(
                        "the capture session that owns this draft is no longer available",
                        Some(json!({
                            "error_type": "draft_not_found",
                            "session_id": draft.session_id,
                            "draft_hash": draft.draft_hash,
                        })),
                    )
                })?;
            if session.is_invalidated() {
                return Err(McpError::invalid_request(
                    "the capture session that owns this draft was revoked or invalidated",
                    Some(json!({
                        "error_type": "draft_invalidated",
                        "session_id": draft.session_id,
                        "draft_hash": draft.draft_hash,
                    })),
                ));
            }
            // The owner session must still be readable at the current time:
            // capture deadlines, read grace, revocation and connection
            // generation are all refreshed before the draft is even looked up.
            super::recording::prepare_stack_read(self, &session).await?;
            let stored = session
                .drafts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(&draft.draft_hash)
                .cloned()
                .ok_or_else(|| {
                    McpError::invalid_request(
                        "draft hash was not generated by this capture session or was cleared; generate and confirm a new draft",
                        Some(json!({
                            "error_type": "draft_changed",
                            "session_id": draft.session_id,
                            "draft_hash": draft.draft_hash,
                            "confirmation_required": true,
                        })),
                    )
                })?;
            if !stored.auto_executable || !stored.gaps.is_empty() {
                return Err(McpError::invalid_request(
                    "draft contains gaps and cannot be auto-executed; resolve or explicitly model each gap before replay",
                    Some(json!({
                        "error_type": "draft_gaps_blocked",
                        "session_id": draft.session_id,
                        "draft_hash": draft.draft_hash,
                        "auto_executable": stored.auto_executable,
                        "gaps": stored.gaps,
                    })),
                ));
            }
            let provided_steps = serde_json::to_value(&steps)
                .map_err(|error| McpError::invalid_params(error.to_string(), None))?;
            if provided_steps != Value::Array(stored.steps.clone()) {
                return Err(McpError::invalid_request(
                    "the provided steps no longer match the confirmed draft hash; review the changed draft and confirm again",
                    Some(json!({
                        "error_type": "draft_changed",
                        "session_id": draft.session_id,
                        "draft_hash": draft.draft_hash,
                        "confirmation_required": true,
                    })),
                ));
            }
            draft_admission = Some((draft.session_id.clone(), draft.draft_hash.clone()));
            Some(json!({
                "session_id": draft.session_id,
                "draft_hash": draft.draft_hash,
                "config_digest": draft.config_digest,
                "verified": true,
                "gaps": stored.gaps,
                "required_confirmations": stored.required_confirmations,
                "from_seq": stored.from_seq,
                "to_seq": stored.to_seq,
            }))
        } else {
            None
        };
        let mut inner = handle.inner.lock().await;
        if inner.sandbox.is_none() {
            return Err(invalid(format!("experiment {experiment_id} is closed")));
        }
        let connection = ConnectionRef {
            connection_id: format!("experiment:{experiment_id}"),
            generation: 0,
        };

        let (target, before) = {
            let sandbox = inner.sandbox.as_mut().expect("checked above");
            let target = sandbox.target_value();
            let started_at = now_rfc3339();
            let collected =
                collect_from_sandbox(sandbox, &sections, None, DEFAULT_PROBE_TIMEOUT).await;
            (
                target,
                build_snapshot(
                    "before".to_string(),
                    None,
                    connection.clone(),
                    None,
                    collected,
                    started_at,
                    0,
                )
                .0,
            )
        };
        // Final admission check after every asynchronous preparation step. A
        // concurrent close/clear either completes before this lock-protected
        // check (and this request is rejected) or is ordered after the
        // experiment has already been admitted to run.
        if let Some((session_id, draft_hash)) = &draft_admission {
            let owner = self.debug_session.recording(session_id).ok_or_else(|| {
                McpError::invalid_request(
                    "the capture session that owns this draft is no longer available",
                    Some(json!({
                        "error_type": "draft_not_found",
                        "session_id": session_id,
                        "draft_hash": draft_hash,
                    })),
                )
            })?;
            if owner.is_invalidated() {
                return Err(McpError::invalid_request(
                    "the capture session that owns this draft was revoked or invalidated before execution",
                    Some(json!({
                        "error_type": "draft_invalidated",
                        "session_id": session_id,
                        "draft_hash": draft_hash,
                    })),
                ));
            }
            super::recording::prepare_stack_read(self, &owner).await?;
            let still_present = owner
                .drafts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .contains_key(draft_hash);
            if !still_present {
                return Err(McpError::invalid_request(
                    "draft hash was not generated by this capture session or was cleared; generate and confirm a new draft",
                    Some(json!({
                        "error_type": "draft_changed",
                        "session_id": session_id,
                        "draft_hash": draft_hash,
                        "confirmation_required": true,
                    })),
                ));
            }
        }
        inner.status = SandboxStatus::Running;
        let report = {
            let sandbox = inner.sandbox.as_mut().expect("checked above");
            run_steps(sandbox, &steps, step_timeout(timeout_ms)).await
        };
        inner.status = SandboxStatus::Ready;
        let after = {
            let sandbox = inner.sandbox.as_mut().expect("checked above");
            let started_at = now_rfc3339();
            let collected =
                collect_from_sandbox(sandbox, &sections, None, DEFAULT_PROBE_TIMEOUT).await;
            build_snapshot(
                "after".to_string(),
                None,
                connection,
                None,
                collected,
                started_at,
                0,
            )
            .0
        };
        let diffs = diff_snapshots(&before, &after);
        let mut warnings = Vec::new();
        if !report.completed {
            warnings.push(format!(
                "run stopped at step {}; later steps were not executed",
                report.failed_index.unwrap_or(0)
            ));
        }
        let mut data = json!({
            "run": report.to_json(),
            "verdict": match report.verdict() {
                super::replay::Verdict::Pass => "pass",
                super::replay::Verdict::Fail(_) => "fail",
                super::replay::Verdict::Invalid(_) => "invalid",
            },
            "snapshot_diff": {
                "sections": diffs.iter().map(|diff| diff.to_json()).collect::<Vec<_>>(),
            },
        });
        if let Some(meta) = draft_meta {
            data["draft"] = meta;
        }
        tool_result(envelope(target, data, warnings, None))
    }

    #[tool(
        name = "debug_session",
        description = "Runs configuration: start, check status, stop, clear, mark, wait, read or draft a consent-gated live capture session on a working Neovim instance. Start requires an explicit target (ambiguous targets are refused), capture scopes (events and errors by default; ui, keys, calls and variables must be requested explicitly), a finite duration (default 120000 ms, maximum 300000 ms) and local confirmation in Neovim through the nvim-mcp.ui plugin. The target reserves a single active capture owner atomically before confirmation and reports busy to a second owner; denial, timeout, missing or old plugin, forged fields and activation failure leave no half-created session. Stop is idempotent and freezes the already collected copy for at most 60000 ms of read-only access; clear is irreversible. Mark distinguishes Agent and local origin markers; wait wakes for marker/error/hit after a cursor and returns the last cursor on timeout without stopping capture; read pages events by a session/filter/upper-bound cursor or around_event with summary, gaps, eviction range and at most 2000 entries or 4 MiB retained. Revocation, expiration, disconnect, session destruction or connection replacement immediately refuse reads and release owned collectors while preserving the target process, buffers and windows. Capture protocol 3 is required: error evidence is redacted (code/class, safe positions, counts), target queue drops are explicit target_queue_overflow gaps, UI assertions use bounded frames pinned to the requested range, variable reads are limited per authorized frame and nested sensitive fields, and a local stop without a connected client destroys the target queue by the read deadline",
        output_schema = crate::server::debug::structured_output_schema(),
        annotations(title = "Debug: live session", read_only_hint = false)
    )]
    #[instrument(skip_all)]
    pub async fn debug_session(
        &self,
        Parameters(request): Parameters<DebugSessionRequest>,
    ) -> Result<CallToolResult, McpError> {
        handle_debug_session(self, request).await
    }

    #[tool(
        name = "debug_breakpoint",
        description = "Manage non-blocking Lua line breakpoints for a live capture session with the variables scope: set, list, remove or clear. Setting requires an authorized file and executable line, authorized variable names, a bounded max_hits (default 1, maximum 5) and reports pending until the target binds the source path; a hit copies a bounded raw snapshot and immediately continues. Path denial, source changes, line bounds, non-executable lines and hook conflicts are distinct errors; replacing/removing a breakpoint preserves other tools' hooks and configuration",
        output_schema = crate::server::debug::structured_output_schema(),
        annotations(title = "Debug: breakpoint", read_only_hint = false)
    )]
    #[instrument(skip_all)]
    pub async fn debug_breakpoint(
        &self,
        Parameters(request): Parameters<DebugBreakpointRequest>,
    ) -> Result<CallToolResult, McpError> {
        handle_debug_breakpoint(self, request).await
    }

    #[tool(
        name = "debug_stack",
        description = "Read frozen stack frames, scopes and bounded raw variable copies for a breakpoint hit id: frames, scopes or variables with session_id, hit_id, frame_id, ref and cursor. References are bound to the hit and frame; unauthorized names, evicted hits, revoked/cleared sessions and invalid refs are refused without returning stale data. Values are copies taken at the hit, not live expressions, and never invoke metamethods",
        output_schema = crate::server::debug::structured_output_schema(),
        annotations(title = "Debug: frozen stack", read_only_hint = true)
    )]
    #[instrument(skip_all)]
    pub async fn debug_stack(
        &self,
        Parameters(request): Parameters<DebugStackRequest>,
    ) -> Result<CallToolResult, McpError> {
        handle_debug_stack(self, request).await
    }

    #[tool(
        name = "debug_ui",
        description = "Runs configuration: request, attach, observe, wait, diff, assert, input and detach authorized live UI access to a working Neovim instance. Authorization requires an explicit target, permissions (observe and/or input), a finite TTL (default 300000 ms, no implicit renewal) and local confirmation in Neovim through the nvim-mcp.ui plugin; ambiguity, missing plugin, denial, timeout or forged confirmation fields are refused before attaching. Input requires explicit input permission, is never retried, and detach/revoke releases only this server's own UI while preserving the working process, buffers, window size and original UI",
        output_schema = crate::server::debug::structured_output_schema(),
        annotations(title = "Debug: live UI", read_only_hint = false)
    )]
    #[instrument(skip_all)]
    pub async fn debug_ui(
        &self,
        Parameters(request): Parameters<LiveUiRequest>,
    ) -> Result<CallToolResult, McpError> {
        handle_debug_ui(self, request).await
    }

    #[tool(
        name = "debug_check_health",
        description = "Runs configuration: run :checkhealth for one component in a separate child process and return its report, distinguishing a missing component from a report that contains errors",
        annotations(title = "Debug: check health", read_only_hint = false)
    )]
    #[instrument(skip_all)]
    pub async fn debug_check_health(
        &self,
        Parameters(HealthRequest {
            experiment_id,
            mode,
            config_path,
            plugin_dirs,
            files,
            plugins,
            component,
            summary,
            components,
            timeout_ms,
        }): Parameters<HealthRequest>,
    ) -> Result<CallToolResult, McpError> {
        let summary_mode = summary.unwrap_or(false);
        let has_components = !components.is_empty();
        if component.is_some() && (summary_mode || has_components) {
            return Err(invalid_params(
                "component cannot be combined with summary=true or components; use one branch of the health request",
            ));
        }
        if summary_mode {
            if component.is_some() || components.iter().any(|item| item.trim().is_empty()) {
                return Err(invalid_params(
                    "summary mode requires a non-empty component list and no component field",
                ));
            }
            if components.is_empty() {
                return Err(invalid_params(
                    "summary mode requires a non-empty components list",
                ));
            }
            if experiment_id.is_none() {
                return Err(invalid_params(
                    "summary mode requires experiment_id so checks run in a confirmed copy",
                ));
            }
            if components.iter().any(|item| {
                !item
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
            }) {
                return Err(invalid_params(
                    "component names may contain only letters, digits, '_', '-' and '.'",
                ));
            }
        } else {
            if has_components {
                return Err(invalid_params(
                    "components requires summary=true; it cannot be mixed with the legacy single-component form",
                ));
            }
            if component
                .as_deref()
                .is_none_or(|item| item.trim().is_empty())
            {
                return Err(invalid_params(
                    "component is required unless summary=true is requested",
                ));
            }
        }
        let spec = self
            .spec_for(
                experiment_id.as_deref(),
                mode,
                config_path,
                plugin_dirs,
                files,
                plugins,
            )
            .await?;
        let resolved = resolve(&spec).map_err(invalid_params)?;
        let plan = resolved.plan(&spec);
        if plan.requires_confirmation {
            let confirmed = match &experiment_id {
                Some(id) => {
                    self.debug_session
                        .sandbox(id)
                        .and_then(|handle| handle.confirmed_digest.clone())
                        .as_deref()
                        == Some(plan.trust_digest.as_str())
                }
                None => false,
            };
            if !confirmed {
                return Err(McpError::invalid_request(
                    "this configuration requires a confirmed experiment; create or recreate an experiment with confirm_trusted=true and trust_digest matching this plan, then pass its experiment_id",
                    Some(json!({
                        "error_type": "confirmation_required",
                        "plan": plan,
                        "suggested_action": "recreate_experiment",
                    })),
                ));
            }
        }
        let timeout = step_timeout(timeout_ms);
        if summary_mode {
            let started = std::time::Instant::now();
            let inputs: Vec<ComponentInput> =
                futures::future::join_all(components.iter().map(|component| {
                    let spec = &spec;
                    let resolved = &resolved;
                    async move {
                        let component_started = std::time::Instant::now();
                        let result = check_health_resolved(spec, resolved, component, timeout)
                            .await
                            .map_err(|error| {
                                (
                                    "collection_error",
                                    format!("sandbox {} failed: {}", error.stage, error.message),
                                )
                            });
                        ComponentInput {
                            component: component.clone(),
                            result,
                            duration_ms: component_started.elapsed().as_millis() as u64,
                        }
                    }
                }))
                .await;
            let plugin_info = inputs
                .iter()
                .find_map(|input| input.result.as_ref().ok())
                .and_then(|report| report.get("plugins"))
                .cloned();
            let startup_lines: Vec<String> = inputs
                .iter()
                .filter_map(|input| input.result.as_ref().ok())
                .filter_map(|report| report.get("startup_messages"))
                .filter_map(Value::as_array)
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect();
            let mut report = summarize_components(
                inputs,
                plugin_info.as_ref(),
                startup_lines,
                started.elapsed().as_millis() as u64,
                &HealthBudget::default(),
            );
            if let Some(map) = report.as_object_mut() {
                let brief = json!({
                    "status": map.get("status").cloned().unwrap_or(Value::Null),
                    "healthy": map.get("healthy").cloned().unwrap_or(Value::Null),
                    "all_healthy": map.get("all_healthy").cloned().unwrap_or(Value::Null),
                    "complete": map.get("complete").cloned().unwrap_or(Value::Null),
                    "counts": map.get("counts").cloned().unwrap_or(Value::Null),
                    "component_count": map.get("component_count").cloned().unwrap_or(Value::Null),
                    "total_ms": map.get("total_ms").cloned().unwrap_or(Value::Null),
                    "truncated": map.get("truncated").cloned().unwrap_or(Value::Null),
                    "source": map.get("source").cloned().unwrap_or(Value::Null),
                });
                map.insert("summary".to_string(), brief);
                map.insert("mode".to_string(), json!(spec.mode));
                map.insert("experiment_id".to_string(), json!(experiment_id));
                map.insert("components_requested".to_string(), json!(components));
            }
            let warnings = report
                .get("warnings")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            return tool_result(envelope(
                json!({ "mode": spec.mode, "experiment_id": experiment_id }),
                report,
                warnings,
                None,
            ));
        }
        let component = component.expect("validated above");
        let report = check_health_resolved(&spec, &resolved, &component, timeout)
            .await
            .map_err(|e| {
                McpError::internal_error(
                    format!("{e}"),
                    Some(json!({
                        "error_type": "sandbox_start_failed",
                        "stage": e.stage,
                        "log_tail": e.log_tail,
                        "pid": e.pid,
                        "residual_pid": e.residual_pid,
                        "cleanup": e.cleanup,
                    })),
                )
            })?;
        tool_result(envelope(
            json!({ "component": component, "mode": spec.mode }),
            report,
            Vec::new(),
            None,
        ))
    }

    #[tool(
        name = "debug_profile",
        description = "Runs configuration: measure start-up, Lua autocmd callback and Lua heap cost in fresh instrumented instances of an experiment; callback counts are keyed by registration, actual event and definition, timings are attributed to plugins from their paths (unknown when unmatched), and every number carries its samples, unit and measurement conditions",
        annotations(title = "Debug: profile", read_only_hint = false)
    )]
    #[instrument(skip_all)]
    pub async fn debug_profile(
        &self,
        Parameters(ProfileRequest {
            experiment_id,
            measures,
            samples,
            steps,
            timeout_ms,
        }): Parameters<ProfileRequest>,
    ) -> Result<CallToolResult, McpError> {
        self.debug_session.reap_idle().await;
        let handle = self
            .debug_session
            .sandbox(&experiment_id)
            .ok_or_else(|| invalid(format!("unknown experiment: {experiment_id}")))?;
        handle.touch(self.debug_session.now_ms());
        let samples = samples.unwrap_or(DEFAULT_SAMPLES);
        if !(1..=MAX_SAMPLES).contains(&samples) {
            return Err(invalid_params(format!(
                "samples must be between 1 and {MAX_SAMPLES}; got {samples}"
            )));
        }
        let options = ProfileOptions {
            measures: if measures.is_empty() {
                ProfileOptions::default().measures
            } else {
                measures
            },
            samples,
            steps,
            timeout: step_timeout(timeout_ms),
        };
        for measure in &options.measures {
            if !["startup", "callbacks", "lua"].contains(&measure.as_str()) {
                return Err(invalid_params(format!(
                    "unknown measure '{measure}'; valid measures: startup, callbacks, lua"
                )));
            }
        }
        let resolved = resolve(&handle.spec).map_err(invalid_params)?;
        let plan = resolved.plan(&handle.spec);
        if plan.requires_confirmation
            && handle.confirmed_digest.as_deref() != Some(plan.trust_digest.as_str())
        {
            return Err(McpError::invalid_request(
                "the experiment configuration does not match its confirmed plan; create the experiment again with confirm_trusted=true and trust_digest matching the new plan",
                Some(json!({
                    "error_type": "confirmation_required",
                    "plan": plan,
                    "suggested_action": "recreate_experiment",
                })),
            ));
        }
        let report = run_profile_resolved(&handle.spec, &resolved, &options).await?;
        tool_result(envelope(
            json!({ "experiment_id": experiment_id, "mode": handle.spec.mode }),
            report,
            Vec::new(),
            None,
        ))
    }

    #[tool(
        name = "debug_bisect_plugins",
        description = "Runs configuration: narrow a stable failure to a plugin combination with fresh instances per trial (start/status/cancel). Changing the confirmed configuration requires confirm_trusted=true plus trust_digest from the returned plan; plugin load errors and failures on a different assertion invalidate a trial, and unfilterable configurations or unstable failure identities are reported as inconclusive",
        annotations(title = "Debug: bisect plugins", read_only_hint = false)
    )]
    #[instrument(skip_all)]
    pub async fn debug_bisect_plugins(
        &self,
        Parameters(BisectRequest {
            action,
            experiment_id,
            bisect_id,
            plugins,
            steps,
            budget,
            timeout_ms,
            confirm_trusted,
            trust_digest,
        }): Parameters<BisectRequest>,
    ) -> Result<CallToolResult, McpError> {
        self.debug_session.reap_idle().await;

        match action {
            BisectAction::Start => {
                let experiment_id = experiment_id
                    .ok_or_else(|| invalid_params("experiment_id is required for start"))?;
                let budget = budget.unwrap_or(DEFAULT_BUDGET);
                if !(4..=512).contains(&budget) {
                    return Err(invalid_params(format!(
                        "budget must be between 4 and 512; got {budget}"
                    )));
                }
                let handle = self
                    .debug_session
                    .sandbox(&experiment_id)
                    .ok_or_else(|| invalid(format!("unknown experiment: {experiment_id}")))?;
                handle.touch(self.debug_session.now_ms());
                let original_mode = handle.spec.mode;
                let mut spec = handle.spec.clone();
                spec.mode = Some(SandboxMode::Bisect);
                if let Some(plugins) = plugins {
                    spec.plugins = plugins;
                }
                if !steps.iter().any(|step| matches!(step, Step::Assert { .. })) {
                    return Err(invalid_params(
                        "steps must contain at least one assert step",
                    ));
                }
                let resolved = resolve(&spec).map_err(invalid_params)?;
                let plan = resolved.plan(&spec);
                let needs_confirmation = plan.requires_confirmation
                    && handle.confirmed_digest.as_deref() != Some(plan.trust_digest.as_str());
                if needs_confirmation {
                    let confirmed = confirm_trusted == Some(true);
                    let digest_matches =
                        trust_digest.as_deref() == Some(plan.trust_digest.as_str());
                    if !confirmed || !digest_matches {
                        let reason = if !confirmed {
                            "confirm_trusted=true is required"
                        } else {
                            "trust_digest is missing or does not match the new bisect plan"
                        };
                        return Err(McpError::invalid_request(
                            format!(
                                "starting bisect changes the configuration to mode bisect with {} plugin(s): {reason}; review the plan and call again with confirm_trusted=true and trust_digest equal to plan.trust_digest",
                                spec.plugins.len()
                            ),
                            Some(json!({
                                "error_type": "confirmation_required",
                                "plan": plan,
                            })),
                        ));
                    }
                }
                let job = BisectJob::new(
                    self.debug_session.next_id("bisect"),
                    budget,
                    self.debug_session.now_ms(),
                );
                let runner =
                    SandboxTrialRunner::new(spec, resolved, steps, step_timeout(timeout_ms))
                        .with_cancel(job.subscribe_cancel());
                if let Some(original_mode @ (SandboxMode::UserConfig | SandboxMode::Custom)) =
                    original_mode
                {
                    runner.mark_not_filterable(format!(
                        "{} experiments cannot be filtered into plugin trials because their configuration is loaded as a whole; start from bisect mode with an explicit plugin list (or a clean/minimal experiment and verify the explicit plugin path separately) instead",
                        original_mode.as_str()
                    ));
                }
                self.debug_session.insert_job(Arc::clone(&job));
                let id = job.id.clone();
                let handle_task = {
                    let runner = Arc::new(runner);
                    let job = Arc::clone(&job);
                    tokio::spawn(async move {
                        run_bisect(runner.as_ref(), &runner.spec.plugins, budget, &job).await;
                    })
                };
                self.debug_session.insert_job_handle(&id, handle_task);
                tool_result(envelope(
                    json!({ "session_id": self.debug_session.id(), "experiment_id": experiment_id }),
                    json!({ "bisect_id": id, "status": "running", "budget": budget }),
                    vec![
                        "the search runs in the background; poll it with action=status".to_string(),
                    ],
                    None,
                ))
            }
            BisectAction::Status => {
                let id =
                    bisect_id.ok_or_else(|| invalid_params("bisect_id is required for status"))?;
                let job = self
                    .debug_session
                    .job(&id)
                    .ok_or_else(|| invalid(format!("unknown bisect job: {id}")))?;
                job.touch(self.debug_session.now_ms());
                let snapshot = job.snapshot().await;
                tool_result(envelope(
                    json!({ "session_id": self.debug_session.id() }),
                    json!({ "bisect": snapshot }),
                    Vec::new(),
                    None,
                ))
            }
            BisectAction::Cancel => {
                let id =
                    bisect_id.ok_or_else(|| invalid_params("bisect_id is required for cancel"))?;
                let job = self
                    .debug_session
                    .job(&id)
                    .ok_or_else(|| invalid(format!("unknown bisect job: {id}")))?;
                job.cancel();
                job.touch(self.debug_session.now_ms());
                tool_result(envelope(
                    json!({ "session_id": self.debug_session.id() }),
                    json!({ "bisect_id": id, "cancel_requested": true }),
                    Vec::new(),
                    None,
                ))
            }
        }
    }
}

/// Tool router with every debug entry point.
pub fn build_debug_tool_router() -> ToolRouter<NeovimMcpServer> {
    NeovimMcpServer::debug_tool_router()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::debug::replay::StepStatus;

    fn outcome(
        index: usize,
        status: StepStatus,
        result: Value,
        message: Option<&str>,
    ) -> super::super::replay::StepOutcome {
        super::super::replay::StepOutcome {
            index,
            kind: "assert",
            status,
            message: message.map(str::to_string),
            result: Some(result),
            duration_ms: 1,
        }
    }

    fn report(
        steps: Vec<super::super::replay::StepOutcome>,
        completed: bool,
        failed: Option<usize>,
    ) -> RunReport {
        RunReport {
            steps,
            completed,
            failed_index: failed,
            messages: Vec::new(),
        }
    }

    #[test]
    fn test_runs_agree_compares_every_step_result_and_message() {
        let base = report(
            vec![
                outcome(0, StepStatus::Ok, json!(1), None),
                outcome(1, StepStatus::Failed, json!({"actual": 2}), Some("m")),
            ],
            false,
            Some(1),
        );
        let same = base.clone();
        assert!(runs_agree(&base, &same));

        let different_result = report(
            vec![
                outcome(0, StepStatus::Ok, json!(1), None),
                outcome(1, StepStatus::Failed, json!({"actual": 3}), Some("m")),
            ],
            false,
            Some(1),
        );
        assert!(!runs_agree(&base, &different_result));

        let different_message = report(
            vec![
                outcome(0, StepStatus::Ok, json!(1), None),
                outcome(1, StepStatus::Failed, json!({"actual": 2}), Some("other")),
            ],
            false,
            Some(1),
        );
        assert!(!runs_agree(&base, &different_message));

        let both_done_a = report(
            vec![outcome(0, StepStatus::Ok, json!("a"), None)],
            true,
            None,
        );
        let both_done_b = report(
            vec![outcome(0, StepStatus::Ok, json!("b"), None)],
            true,
            None,
        );
        assert!(!runs_agree(&both_done_a, &both_done_b));
    }
}
