//! Minimal failure reproduction reduction (`debug_reduce_repro`).
//!
//! plan is read-only; start creates an isolated snapshot of trusted inputs and
//! runs baseline/control checks, ddmin over removable dependency groups, a
//! per-group minimality proof and final fresh validation. Every trial uses a
//! fresh sandbox and independent XDG directory.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rmcp::{
    ErrorData as McpError,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{CallToolResult, Content},
    schemars, tool, tool_router,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Notify;
use tracing::instrument;

use crate::evidence::sha256_hex;
use crate::server::core::NeovimMcpServer;
use crate::server::debug::recording::RecordingSession;
use crate::server::debug::replay::{
    AssertOp, KeyInputMode, RunReport, Step, StepStatus, run_steps, step_kind,
};
use crate::server::debug::sandbox::{LaunchOptions, Sandbox, SandboxSpec, resolve};

pub const DEFAULT_MAX_LAUNCHES: u64 = 120;
pub const DEFAULT_MAX_TOTAL_MS: u64 = 300_000;
pub const DEFAULT_STEP_TIMEOUT_MS: u64 = 10_000;
pub const MAX_PLANS: usize = 64;
pub const MAX_JOBS: usize = 64;

fn invalid_params(message: impl Into<String>) -> McpError {
    McpError::invalid_params(
        message.into(),
        Some(json!({ "error_type": "invalid_params" })),
    )
}

fn denied(error_type: &str, message: impl Into<String>, data: Value) -> McpError {
    McpError::invalid_request(
        message.into(),
        Some(json!({ "error_type": error_type, "details": data })),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReduceAction {
    Plan,
    Start,
    Status,
    Cancel,
    Export,
}

#[derive(Debug, Clone, Deserialize, Serialize, schemars::JsonSchema)]
pub struct ReduceBudget {
    /// Maximum real sandbox launches including baseline, retries and final checks (default 120)
    pub max_launches: Option<u64>,
    /// Maximum total wall time in milliseconds including preparation and cleanup (default 300000)
    pub max_total_ms: Option<u64>,
    /// Per-step timeout in milliseconds (default 10000)
    pub step_timeout_ms: Option<u64>,
}

impl Default for ReduceBudget {
    fn default() -> Self {
        Self {
            max_launches: Some(DEFAULT_MAX_LAUNCHES),
            max_total_ms: Some(DEFAULT_MAX_TOTAL_MS),
            step_timeout_ms: Some(DEFAULT_STEP_TIMEOUT_MS),
        }
    }
}

impl ReduceBudget {
    fn normalized(&self) -> (u64, u64, u64) {
        (
            self.max_launches
                .unwrap_or(DEFAULT_MAX_LAUNCHES)
                .clamp(1, 1000),
            self.max_total_ms
                .unwrap_or(DEFAULT_MAX_TOTAL_MS)
                .clamp(100, 3_600_000),
            self.step_timeout_ms
                .unwrap_or(DEFAULT_STEP_TIMEOUT_MS)
                .clamp(100, 120_000),
        )
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, schemars::JsonSchema)]
pub struct ReduceGroupPolicy {
    /// Explicit group id; steps sharing a group are deleted together
    pub id: Option<String>,
    /// Original step ids in this group
    pub step_ids: Vec<String>,
    /// Why the group cannot be split
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, schemars::JsonSchema)]
pub struct ReducePolicy {
    /// Explicit dependency groups
    #[serde(default)]
    pub groups: Vec<ReduceGroupPolicy>,
    /// Steps that are fixed observations or setup and never counted as removable
    #[serde(default)]
    pub locked_steps: Vec<String>,
    /// Additional dependency edges (step id -> depends on ids)
    #[serde(default)]
    pub depends_on: BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Deserialize, Serialize, schemars::JsonSchema)]
pub struct ReduceReproRequest {
    pub action: ReduceAction,
    /// Source: recording (requires session_id/draft_hash) or independent
    pub source: Option<String>,
    pub session_id: Option<String>,
    pub draft_hash: Option<String>,
    /// Steps as Step objects or {id, step, locked, removable, group, depends_on, observe} wrappers
    pub steps: Option<Vec<Value>>,
    /// Normal control steps that must pass 3/3
    pub control_steps: Option<Vec<Value>>,
    /// Existing experiment whose confirmed configuration and UI backend are used
    pub experiment_id: Option<String>,
    /// Inline sandbox spec when experiment_id is omitted
    pub spec: Option<SandboxSpec>,
    pub policy: Option<ReducePolicy>,
    pub budget: Option<ReduceBudget>,
    /// Plan identifiers returned by plan
    pub plan_id: Option<String>,
    pub plan_digest: Option<String>,
    /// Explicit confirmation required by start
    pub confirm: Option<bool>,
    /// Optional configuration digest bound to a reviewed recording draft
    pub config_digest: Option<String>,
    /// Confirmation of a sandbox plan requiring trust confirmation
    pub confirm_trusted: Option<bool>,
    /// Trust digest from the sandbox plan being confirmed
    pub trust_digest: Option<String>,
    /// Job identifier returned by start
    pub job_id: Option<String>,
    /// Export: project root authorized for writes
    pub project_root: Option<PathBuf>,
    /// Export: target directory inside project_root
    pub output_dir: Option<PathBuf>,
    /// Export: write files only when true; default returns a patch
    #[serde(default)]
    pub write: Option<bool>,
    /// Export: generated test file name (default test_repro.lua)
    pub test_name: Option<String>,
    /// Export: plugin module verified by the generated runner
    pub plugin_module: Option<String>,
    /// Export: additional generated regression/control test variants
    #[serde(default)]
    pub extra_tests: Option<Vec<ReduceExtraTest>>,
}

#[derive(Debug, Clone, Deserialize, Serialize, schemars::JsonSchema)]
pub struct ReduceExtraTest {
    /// Generated test file base name (without .lua) inside tests/
    pub name: String,
    /// Complete step sequence for this variant
    pub steps: Vec<Value>,
}

#[derive(Debug, Clone)]
struct ReduceStep {
    id: String,
    original_index: usize,
    step: Step,
    locked: bool,
    removable: bool,
    group: Option<String>,
    depends_on: Vec<String>,
}

impl ReduceStep {
    fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "original_index": self.original_index,
            "step": self.step,
            "locked": self.locked,
            "removable": self.removable,
            "group": self.group,
            "depends_on": self.depends_on,
        })
    }

    fn step_json(&self) -> Value {
        serde_json::to_value(&self.step).unwrap_or(Value::Null)
    }
}

#[derive(Debug, Clone)]
struct Group {
    id: String,
    step_ids: Vec<String>,
    reason: Option<String>,
}

#[derive(Debug, Clone)]
struct PlanRecord {
    id: String,
    digest: String,
    session_id: String,
    source: String,
    steps: Vec<ReduceStep>,
    control_steps: Vec<ReduceStep>,
    groups: Vec<Group>,
    spec: SandboxSpec,
    config_digest: String,
    input_digest: String,
    input_manifest: BTreeMap<String, String>,
    policy: ReducePolicy,
    budget: ReduceBudget,
    draft_info: Option<(String, String)>,
    test_name: Option<String>,
    plugin_module: Option<String>,
    created_ms: u64,
    job_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum TrialKind {
    Same,
    Other,
    Pass,
    Invalid,
    Blocked,
}

impl TrialKind {
    fn as_str(self) -> &'static str {
        match self {
            TrialKind::Same => "same",
            TrialKind::Other => "other",
            TrialKind::Pass => "pass",
            TrialKind::Invalid => "invalid",
            TrialKind::Blocked => "blocked",
        }
    }
}

#[derive(Debug, Clone)]
struct TrialRecord {
    trial_id: String,
    kind: TrialKind,
    signature: Option<Value>,
    report: Option<Value>,
    message: Option<String>,
    elapsed_ms: u64,
    pid: Option<u32>,
    cleanup_ok: bool,
    cleanup: Value,
    cache: bool,
    reached_target: bool,
    step_ids: Vec<String>,
}

impl TrialRecord {
    fn to_json(&self) -> Value {
        json!({
            "trial_id": self.trial_id,
            "kind": self.kind.as_str(),
            "signature": self.signature,
            "report": self.report,
            "message": self.message,
            "elapsed_ms": self.elapsed_ms,
            "pid": self.pid,
            "cleanup_ok": self.cleanup_ok,
            "cleanup": self.cleanup,
            "cache": self.cache,
            "reached_target": self.reached_target,
            "step_ids": self.step_ids,
        })
    }
}

#[derive(Debug, Clone, Default)]
struct DeletionRecord {
    group_id: String,
    step_ids: Vec<String>,
    dependency_reason: Option<Value>,
    static_valid: bool,
    trials: Vec<TrialRecord>,
    decision: String,
    detail: Option<String>,
}

impl DeletionRecord {
    fn to_json(&self) -> Value {
        json!({
            "group_id": self.group_id,
            "step_ids": self.step_ids,
            "dependency_reason": self.dependency_reason,
            "static_valid": self.static_valid,
            "trials": self.trials.iter().map(TrialRecord::to_json).collect::<Vec<_>>(),
            "decision": self.decision,
            "detail": self.detail,
        })
    }
}

#[derive(Debug, Clone)]
struct JobResult {
    status: String,
    proven: bool,
    original_steps: Vec<ReduceStep>,
    final_steps: Vec<ReduceStep>,
    fixed_steps: Vec<ReduceStep>,
    deletions: Vec<DeletionRecord>,
    baseline_signature: Option<Value>,
    baseline_trials: Vec<TrialRecord>,
    control_trials: Vec<TrialRecord>,
    final_validation: Vec<TrialRecord>,
    minimality: Value,
    budget_exhausted: bool,
    flaky: bool,
    cleanup_ok: bool,
    cache_hits: u64,
    cache_misses: u64,
    unfinished: Vec<String>,
    error: Option<String>,
}

impl JobResult {
    fn to_json(&self) -> Value {
        json!({
            "status": self.status,
            "proven": self.proven,
            "original_steps": self.original_steps.iter().map(ReduceStep::to_json).collect::<Vec<_>>(),
            "final_steps": self.final_steps.iter().map(ReduceStep::to_json).collect::<Vec<_>>(),
            "fixed_steps": self.fixed_steps.iter().map(ReduceStep::to_json).collect::<Vec<_>>(),
            "step_mapping": self.original_steps.iter().map(|step| {
                let retained = self.final_steps.iter().any(|item| item.id == step.id);
                json!({
                    "original_id": step.id,
                    "retained": retained,
                    "final_index": self.final_steps.iter().position(|item| item.id == step.id),
                    "locked": step.locked,
                    "removable": step.removable,
                })
            }).collect::<Vec<_>>(),
            "retained_ids": self.final_steps.iter().map(|step| step.id.clone()).collect::<Vec<_>>(),
            "removed_ids": self.original_steps.iter().filter(|step| !self.final_steps.iter().any(|item| item.id == step.id)).map(|step| step.id.clone()).collect::<Vec<_>>(),
            "deletions": self.deletions.iter().map(DeletionRecord::to_json).collect::<Vec<_>>(),
            "baseline_signature": self.baseline_signature,
            "baseline_trials": self.baseline_trials.iter().map(TrialRecord::to_json).collect::<Vec<_>>(),
            "control_trials": self.control_trials.iter().map(TrialRecord::to_json).collect::<Vec<_>>(),
            "final_validation": self.final_validation.iter().map(TrialRecord::to_json).collect::<Vec<_>>(),
            "minimality": self.minimality,
            "budget_exhausted": self.budget_exhausted,
            "flaky": self.flaky,
            "cleanup_ok": self.cleanup_ok,
            "cache": {"hits": self.cache_hits, "misses": self.cache_misses},
            "unfinished": self.unfinished,
            "error": self.error,
        })
    }
}

struct JobState {
    id: String,
    plan_id: String,
    plan_digest: String,
    session_id: String,
    status: String,
    created_ms: u64,
    finished_ms: Option<u64>,
    budget: (u64, u64, u64),
    launches_used: u64,
    started: Option<Instant>,
    active_pid: Option<u32>,
    result: Option<JobResult>,
    error: Option<String>,
}

struct JobControl {
    state: Mutex<JobState>,
    cancelled: AtomicBool,
    cancel_notify: Notify,
}

impl JobControl {
    fn snapshot(&self) -> Value {
        let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let mut out = json!({
            "job_id": state.id,
            "plan_id": state.plan_id,
            "plan_digest": state.plan_digest,
            "status": state.status,
            "created_ms": state.created_ms,
            "finished_ms": state.finished_ms,
            "launches_used": state.launches_used,
            "budget": {
                "max_launches": state.budget.0,
                "max_total_ms": state.budget.1,
                "step_timeout_ms": state.budget.2,
            },
            "elapsed_ms": state.started.map(|s| s.elapsed().as_millis() as u64),
            "active_pid": state.active_pid,
        });
        if let Some(result) = &state.result {
            out["result"] = result.to_json();
        }
        if let Some(error) = &state.error {
            out["error"] = json!(error);
        }
        out
    }
}

struct RegistryInner {
    plans: BTreeMap<String, PlanRecord>,
    plan_order: Vec<String>,
    jobs: BTreeMap<String, Arc<JobControl>>,
    job_order: Vec<String>,
    next_plan: u64,
    next_job: u64,
}

pub struct ReductionRegistry {
    inner: Mutex<RegistryInner>,
}

impl Default for ReductionRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ReductionRegistry {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(RegistryInner {
                plans: BTreeMap::new(),
                plan_order: Vec::new(),
                jobs: BTreeMap::new(),
                job_order: Vec::new(),
                next_plan: 1,
                next_job: 1,
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, RegistryInner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn next_plan_id(&self, session_id: &str) -> String {
        let mut inner = self.lock();
        let id = format!(
            "plan-{}-{}",
            &session_id[..session_id.len().min(8)],
            inner.next_plan
        );
        inner.next_plan += 1;
        id
    }

    fn next_job_id(&self, session_id: &str) -> String {
        let mut inner = self.lock();
        let id = format!(
            "job-{}-{}",
            &session_id[..session_id.len().min(8)],
            inner.next_job
        );
        inner.next_job += 1;
        id
    }

    fn insert_plan(&self, plan: PlanRecord) {
        let mut inner = self.lock();
        while inner.plans.len() >= MAX_PLANS {
            let Some(oldest) = inner.plan_order.first().cloned() else {
                break;
            };
            inner.plan_order.remove(0);
            inner.plans.remove(&oldest);
        }
        inner.plan_order.push(plan.id.clone());
        inner.plans.insert(plan.id.clone(), plan);
    }

    fn get_plan(&self, plan_id: &str) -> Option<PlanRecord> {
        self.lock().plans.get(plan_id).cloned()
    }

    fn bind_job(&self, plan_id: &str, job_id: &str) -> Option<String> {
        let mut inner = self.lock();
        if let Some(plan) = inner.plans.get_mut(plan_id) {
            if let Some(existing) = &plan.job_id {
                return Some(existing.clone());
            }
            plan.job_id = Some(job_id.to_string());
        }
        None
    }

    fn insert_job(&self, job: Arc<JobControl>) {
        let mut inner = self.lock();
        while inner.jobs.len() >= MAX_JOBS {
            let Some(oldest) = inner.job_order.first().cloned() else {
                break;
            };
            inner.job_order.remove(0);
            inner.jobs.remove(&oldest);
        }
        inner.job_order.push(
            job.state
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .id
                .clone(),
        );
        let id = job
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .id
            .clone();
        inner.jobs.insert(id, job);
    }

    fn get_job(&self, job_id: &str, session_id: &str) -> Option<Arc<JobControl>> {
        let job = self.lock().jobs.get(job_id).cloned()?;
        let state = job.state.lock().unwrap_or_else(|p| p.into_inner());
        (state.session_id == session_id).then(|| {
            drop(state);
            job.clone()
        })
    }
}

fn risky_text(kind: &str, text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    let risky_lua = [
        "os.execute",
        "io.popen",
        "vim.fn.system",
        "vim.fn.systemlist",
        "vim.fn.jobstart",
        "vim.fn.termopen",
        "vim.fn.writefile",
        "vim.fn.delete",
        "vim.fn.mkdir",
        "vim.loop",
        "vim.uv",
        "require('socket')",
        "require(\"socket\")",
        "nvim_io_open",
        "os.remove",
        "os.rename",
    ];
    for needle in risky_lua {
        if lower.contains(needle) {
            return Some(format!("{kind} uses disallowed side-effect API '{needle}'"));
        }
    }
    if kind == "command" || kind == "lua" {
        let trimmed = text.trim_start();
        if trimmed.starts_with('!') || trimmed.contains(":!") || lower.contains("silent !") {
            return Some(format!("{kind} invokes an external shell command"));
        }
        if trimmed.starts_with("terminal")
            || trimmed.starts_with("term ")
            || trimmed.contains(":terminal")
        {
            return Some(format!(
                "{kind} opens a terminal with external side effects"
            ));
        }
        if lower.contains("curl ")
            || lower.contains("wget ")
            || lower.contains(" bash ")
            || lower.contains(" sh -c")
        {
            return Some(format!("{kind} invokes a network or shell tool"));
        }
        if kind == "command"
            && (trimmed.starts_with("read !")
                || trimmed.starts_with("r !")
                || trimmed.starts_with("write !"))
        {
            return Some("command invokes an external program".to_string());
        }
    }
    None
}

fn step_frame_refs(step: &Step) -> Vec<&str> {
    let mut refs = Vec::new();
    match step {
        Step::Screen {
            frame_id: Some(value),
            ..
        } => refs.push(value.as_str()),
        Step::ScreenWait {
            since: Some(value), ..
        } => refs.push(value.as_str()),
        Step::ScreenDiff {
            base: Some(value),
            target: Some(target),
        } => {
            refs.push(value.as_str());
            refs.push(target.as_str());
        }
        Step::ScreenDiff {
            base: Some(value), ..
        } => refs.push(value.as_str()),
        Step::ScreenDiff {
            target: Some(value),
            ..
        } => refs.push(value.as_str()),
        Step::ScreenAssert {
            frame_id: Some(value),
            ..
        } => refs.push(value.as_str()),
        _ => {}
    }
    refs
}

fn validate_step_safety(step: &ReduceStep) -> Result<(), McpError> {
    let mut problem: Option<String> = None;
    match &step.step {
        Step::Command { command, .. } => problem = risky_text("command", command),
        Step::Lua { code, .. } => problem = risky_text("lua", code),
        Step::Wait { condition, .. } => problem = risky_text("wait condition", condition),
        Step::Assert {
            lua: Some(expression),
            ..
        } => problem = risky_text("assert lua", expression),
        Step::Open { path } => {
            let escapes = Path::new(path).is_absolute()
                || Path::new(path)
                    .components()
                    .any(|component| matches!(component, std::path::Component::ParentDir));
            problem = escapes
                .then(|| "open path must stay inside the experiment working directory".to_string());
        }
        _ => {}
    }
    if let Some(reason) = problem {
        return Err(denied(
            "rejected_side_effect",
            format!("step '{}' was rejected during planning: {reason}", step.id),
            json!({
                "step_id": step.id,
                "reason": reason,
                "executed": false,
                "error_type": "rejected_side_effect",
            }),
        ));
    }
    Ok(())
}

fn remap_step_refs(step: &mut Step, all_steps: &[ReduceStep], new_index: &BTreeMap<usize, usize>) {
    let rewrite = |slot: &mut Option<String>| {
        if let Some(value) = slot.as_deref()
            && let Some(rest) = value.strip_prefix("step:")
            && let Ok(original_index) = rest.parse::<usize>()
        {
            let _ = all_steps;
            if let Some(mapped) = new_index.get(&original_index) {
                *slot = Some(format!("step:{mapped}"));
            }
        }
    };
    match step {
        Step::Screen { frame_id, .. } => rewrite(frame_id),
        Step::ScreenWait { since, .. } => rewrite(since),
        Step::ScreenDiff { base, target } => {
            rewrite(base);
            rewrite(target);
        }
        Step::ScreenAssert { frame_id, .. } => rewrite(frame_id),
        _ => {}
    }
}

fn normalize_steps(values: &[Value], policy: &ReducePolicy) -> Result<Vec<ReduceStep>, McpError> {
    if values.is_empty() {
        return Err(invalid_params("steps must not be empty"));
    }
    let mut steps = Vec::with_capacity(values.len());
    let mut seen = BTreeSet::new();
    for (index, value) in values.iter().enumerate() {
        let (metadata, step_value) = if let Some(object) = value.as_object()
            && let Some(inner) = object.get("step")
        {
            let allowed = [
                "id",
                "step",
                "locked",
                "removable",
                "group",
                "depends_on",
                "observe",
            ];
            for key in object.keys() {
                if !allowed.contains(&key.as_str()) {
                    return Err(invalid_params(format!(
                        "unknown step metadata field '{key}' at index {index}"
                    )));
                }
            }
            (Some(object), inner.clone())
        } else {
            (None, value.clone())
        };
        let step: Step = serde_json::from_value(step_value).map_err(|error| {
            invalid_params(format!("invalid replay step at index {index}: {error}"))
        })?;
        let id = metadata
            .and_then(|m| m.get("id"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format!("s{}", index + 1));
        if id.is_empty() || id.len() > 128 {
            return Err(invalid_params(format!(
                "step id at index {index} must be 1..128 bytes"
            )));
        }
        if !seen.insert(id.clone()) {
            return Err(invalid_params(format!("duplicate step id '{id}'")));
        }
        let observe = metadata
            .and_then(|m| m.get("observe"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let locked = metadata
            .and_then(|m| m.get("locked"))
            .and_then(Value::as_bool)
            .unwrap_or(false)
            || observe
            || policy.locked_steps.contains(&id);
        let removable = metadata
            .and_then(|m| m.get("removable"))
            .and_then(Value::as_bool)
            .unwrap_or(!locked)
            && !locked;
        let group = metadata
            .and_then(|m| m.get("group"))
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_string);
        let mut depends_on: Vec<String> = metadata
            .and_then(|m| m.get("depends_on"))
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        if let Some(extra) = policy.depends_on.get(&id) {
            depends_on.extend(extra.iter().cloned());
        }
        depends_on.sort();
        depends_on.dedup();
        steps.push(ReduceStep {
            id,
            original_index: index,
            step,
            locked,
            removable,
            group,
            depends_on,
        });
    }
    // Frame references (`step:N`) must point at an earlier frame-producing
    // step; record that dependency so deletion can never orphan the reference.
    let mut frame_deps: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for step in &steps {
        for reference in step_frame_refs(&step.step) {
            if !reference.starts_with("step:") {
                continue;
            }
            let rest = reference.trim_start_matches("step:");
            let target_index = rest.parse::<usize>().map_err(|_| {
                invalid_params(format!(
                    "step '{}' has invalid frame reference '{reference}'",
                    step.id
                ))
            })?;
            let Some(target) = steps
                .iter()
                .find(|item| item.original_index == target_index)
            else {
                return Err(invalid_params(format!(
                    "step '{}' references missing frame step '{reference}'",
                    step.id
                )));
            };
            if target.original_index >= step.original_index {
                return Err(invalid_params(format!(
                    "step '{}' references a future or current frame step '{reference}'",
                    step.id
                )));
            }
            if !matches!(
                target.step,
                Step::Screen { .. }
                    | Step::ScreenWait { .. }
                    | Step::ScreenDiff { .. }
                    | Step::ScreenAssert { .. }
                    | Step::Resize { .. }
            ) {
                return Err(invalid_params(format!(
                    "step '{}' references '{reference}' which does not produce a screen frame",
                    step.id
                )));
            }
            frame_deps
                .entry(step.id.clone())
                .or_default()
                .push(target.id.clone());
        }
    }
    for step in &mut steps {
        if let Some(extra) = frame_deps.remove(&step.id) {
            step.depends_on.extend(extra);
            step.depends_on.sort();
            step.depends_on.dedup();
        }
        validate_step_safety(step)?;
    }
    for step in &steps {
        for dependency in &step.depends_on {
            if dependency == &step.id {
                return Err(invalid_params(format!(
                    "step '{}' cannot depend on itself",
                    step.id
                )));
            }
            let Some(dep_step) = steps.iter().find(|candidate| &candidate.id == dependency) else {
                return Err(invalid_params(format!(
                    "step '{}' depends on unknown step '{dependency}'",
                    step.id
                )));
            };
            if dep_step.original_index >= step.original_index {
                return Err(invalid_params(format!(
                    "step '{}' depends on later step '{dependency}' (forward references are not allowed)",
                    step.id
                )));
            }
        }
    }
    Ok(steps)
}

fn build_groups(steps: &[ReduceStep], policy: &ReducePolicy) -> Result<Vec<Group>, McpError> {
    let mut groups: Vec<Group> = Vec::new();
    let mut assigned: BTreeSet<String> = BTreeSet::new();
    for (index, explicit) in policy.groups.iter().enumerate() {
        if explicit.step_ids.is_empty() {
            return Err(invalid_params(format!(
                "policy group {} has no step_ids",
                explicit.id.as_deref().unwrap_or("?")
            )));
        }
        let id = explicit
            .id
            .clone()
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| format!("g{}", index + 1));
        if groups.iter().any(|group| group.id == id) {
            return Err(invalid_params(format!("duplicate group id '{id}'")));
        }
        let mut step_ids = Vec::new();
        for step_id in &explicit.step_ids {
            let Some(step) = steps.iter().find(|step| &step.id == step_id) else {
                return Err(invalid_params(format!(
                    "policy group '{id}' references unknown step '{step_id}'"
                )));
            };
            if step.locked || !step.removable {
                return Err(invalid_params(format!(
                    "policy group '{id}' includes fixed step '{step_id}'"
                )));
            }
            if !assigned.insert(step_id.clone()) {
                return Err(invalid_params(format!(
                    "step '{step_id}' appears in more than one policy group"
                )));
            }
            step_ids.push(step_id.clone());
        }
        step_ids.sort_by_key(|id| {
            steps
                .iter()
                .find(|step| &step.id == id)
                .map(|step| step.original_index)
                .unwrap_or(usize::MAX)
        });
        groups.push(Group {
            id,
            step_ids,
            reason: explicit.reason.clone(),
        });
    }
    for step in steps {
        if step.locked || !step.removable || assigned.contains(&step.id) {
            continue;
        }
        if let Some(group_id) = &step.group {
            if let Some(group) = groups.iter_mut().find(|group| &group.id == group_id) {
                group.step_ids.push(step.id.clone());
                group.step_ids.sort_by_key(|id| {
                    steps
                        .iter()
                        .find(|step| &step.id == id)
                        .map(|step| step.original_index)
                        .unwrap_or(usize::MAX)
                });
            } else {
                groups.push(Group {
                    id: group_id.clone(),
                    step_ids: vec![step.id.clone()],
                    reason: None,
                });
            }
            assigned.insert(step.id.clone());
        } else {
            groups.push(Group {
                id: step.id.clone(),
                step_ids: vec![step.id.clone()],
                reason: None,
            });
            assigned.insert(step.id.clone());
        }
    }
    groups.sort_by_key(|group| {
        group
            .step_ids
            .iter()
            .filter_map(|id| steps.iter().find(|step| &step.id == id))
            .map(|step| step.original_index)
            .min()
            .unwrap_or(usize::MAX)
    });
    Ok(groups)
}

fn step_digest(steps: &[ReduceStep]) -> String {
    let payload: Vec<Value> = steps
        .iter()
        .map(|step| json!({"id": step.id, "step": step.step_json()}))
        .collect();
    sha256_hex(serde_json::to_vec(&payload).unwrap_or_default().as_slice())
}

fn static_deletion_reason(
    all_steps: &[ReduceStep],
    groups: &[Group],
    deleted_group_ids: &BTreeSet<String>,
) -> Option<Value> {
    let retained_ids: BTreeSet<&str> = all_steps
        .iter()
        .filter(|step| {
            step.locked
                || !step.removable
                || !groups.iter().any(|group| {
                    deleted_group_ids.contains(&group.id) && group.step_ids.contains(&step.id)
                })
        })
        .map(|step| step.id.as_str())
        .collect();
    let mut reasons = Vec::new();
    for step in all_steps {
        if !retained_ids.contains(step.id.as_str()) {
            continue;
        }
        for dependency in &step.depends_on {
            if !retained_ids.contains(dependency.as_str()) {
                reasons.push(json!({
                    "retained_step": step.id,
                    "missing_dependency": dependency,
                }));
            }
        }
    }
    (!reasons.is_empty()).then(|| json!(reasons))
}

fn candidate_steps(
    all_steps: &[ReduceStep],
    groups: &[Group],
    retained_groups: &BTreeSet<String>,
) -> Vec<ReduceStep> {
    let removed_ids: BTreeSet<&str> = groups
        .iter()
        .filter(|group| !retained_groups.contains(&group.id))
        .flat_map(|group| group.step_ids.iter().map(String::as_str))
        .collect();
    let mut result: Vec<ReduceStep> = all_steps
        .iter()
        .filter(|step| !removed_ids.contains(step.id.as_str()))
        .cloned()
        .collect();
    let new_index: BTreeMap<usize, usize> = result
        .iter()
        .enumerate()
        .map(|(index, step)| (step.original_index, index))
        .collect();
    for step in &mut result {
        remap_step_refs(&mut step.step, all_steps, &new_index);
    }
    result
}

fn manifest_add_file(
    manifest: &mut BTreeMap<String, String>,
    key: String,
    path: &Path,
) -> Result<(), String> {
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|error| format!("cannot inspect {}: {error}", path.display()))?;
    if metadata.file_type().is_symlink() {
        return Err(format!(
            "refusing symbolic link in trusted input: {}",
            path.display()
        ));
    }
    if !metadata.is_file() {
        return Err(format!(
            "trusted input is not a regular file: {}",
            path.display()
        ));
    }
    let bytes =
        std::fs::read(path).map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    manifest.insert(key, sha256_hex(&bytes));
    Ok(())
}

fn manifest_add_tree(
    manifest: &mut BTreeMap<String, String>,
    key_prefix: &str,
    root: &Path,
) -> Result<(), String> {
    let metadata = std::fs::symlink_metadata(root)
        .map_err(|error| format!("cannot inspect {}: {error}", root.display()))?;
    if metadata.file_type().is_symlink() {
        return Err(format!(
            "refusing symbolic link in trusted input: {}",
            root.display()
        ));
    }
    if metadata.is_file() {
        return manifest_add_file(
            manifest,
            format!(
                "{key_prefix}/{}",
                root.file_name().and_then(|n| n.to_str()).unwrap_or("file")
            ),
            root,
        );
    }
    if !metadata.is_dir() {
        return Err(format!(
            "trusted input is not a file or directory: {}",
            root.display()
        ));
    }
    let canonical_root = std::fs::canonicalize(root)
        .map_err(|error| format!("cannot resolve {}: {error}", root.display()))?;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let mut entries: Vec<PathBuf> = std::fs::read_dir(&dir)
            .map_err(|error| format!("cannot read {}: {error}", dir.display()))?
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .collect();
        entries.sort();
        for entry in entries {
            let metadata = std::fs::symlink_metadata(&entry)
                .map_err(|error| format!("cannot inspect {}: {error}", entry.display()))?;
            if metadata.file_type().is_symlink() {
                let target = std::fs::canonicalize(&entry)
                    .map_err(|error| format!("cannot resolve link {}: {error}", entry.display()))?;
                if !target.starts_with(&canonical_root) {
                    return Err(format!(
                        "symbolic link escapes trusted input: {}",
                        entry.display()
                    ));
                }
                if target.is_dir() {
                    stack.push(entry.clone());
                } else {
                    let relative = entry.strip_prefix(root).unwrap_or(&entry);
                    manifest_add_file(
                        manifest,
                        format!(
                            "{key_prefix}/{}",
                            relative.to_string_lossy().replace('\\', "/")
                        ),
                        &target,
                    )?;
                }
                continue;
            }
            if metadata.is_dir() {
                stack.push(entry);
            } else if metadata.is_file() {
                let relative = entry.strip_prefix(root).unwrap_or(&entry);
                manifest_add_file(
                    manifest,
                    format!(
                        "{key_prefix}/{}",
                        relative.to_string_lossy().replace('\\', "/")
                    ),
                    &entry,
                )?;
            } else {
                return Err(format!(
                    "unsupported trusted input type: {}",
                    entry.display()
                ));
            }
        }
    }
    Ok(())
}

fn manifest_for_spec(spec: &SandboxSpec) -> Result<(BTreeMap<String, String>, String), String> {
    let mut manifest = BTreeMap::new();
    if let Some(config) = &spec.config_path {
        manifest_add_tree(&mut manifest, "config", config)?;
    }
    for (index, dir) in spec.plugin_dirs.iter().enumerate() {
        manifest_add_tree(&mut manifest, &format!("plugin_dir:{index}"), dir)?;
    }
    for (index, file) in spec.files.iter().enumerate() {
        manifest_add_tree(&mut manifest, &format!("file:{index}"), file)?;
    }
    for plugin in &spec.plugins {
        manifest_add_tree(
            &mut manifest,
            &format!("plugin:{}", plugin.name),
            &plugin.dir,
        )?;
    }
    if let Some(seed) = &spec.seed_data_from {
        manifest_add_tree(&mut manifest, "seed", seed)?;
    }
    let digest = sha256_hex(serde_json::to_vec(&manifest).unwrap_or_default().as_slice());
    Ok((manifest, digest))
}

fn copy_dir_recursive(src: &Path, dst: &Path, root: &Path) -> Result<(), String> {
    let metadata = std::fs::symlink_metadata(src)
        .map_err(|error| format!("cannot inspect {}: {error}", src.display()))?;
    if metadata.file_type().is_symlink() {
        let target = std::fs::canonicalize(src)
            .map_err(|error| format!("cannot resolve link {}: {error}", src.display()))?;
        let canonical_root = std::fs::canonicalize(root)
            .map_err(|error| format!("cannot resolve root {}: {error}", root.display()))?;
        if !target.starts_with(&canonical_root) {
            return Err(format!(
                "symbolic link escapes trusted input: {}",
                src.display()
            ));
        }
        if target.is_dir() {
            return copy_dir_recursive(&target, dst, root);
        }
        return copy_file(&target, dst);
    }
    if metadata.is_dir() {
        std::fs::create_dir_all(dst)
            .map_err(|error| format!("cannot create {}: {error}", dst.display()))?;
        let mut entries: Vec<PathBuf> = std::fs::read_dir(src)
            .map_err(|error| format!("cannot read {}: {error}", src.display()))?
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .collect();
        entries.sort();
        for entry in entries {
            let name = entry
                .file_name()
                .ok_or_else(|| "entry without name".to_string())?;
            copy_dir_recursive(&entry, &dst.join(name), root)?;
        }
        Ok(())
    } else if metadata.is_file() {
        copy_file(src, dst)
    } else {
        Err(format!("unsupported input type: {}", src.display()))
    }
}

fn copy_file(src: &Path, dst: &Path) -> Result<(), String> {
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
    }
    std::fs::copy(src, dst).map_err(|error| {
        format!(
            "cannot copy {} to {}: {error}",
            src.display(),
            dst.display()
        )
    })?;
    Ok(())
}

fn snapshot_spec(original: &SandboxSpec, root: &Path) -> Result<SandboxSpec, String> {
    std::fs::create_dir_all(root)
        .map_err(|error| format!("cannot create snapshot root {}: {error}", root.display()))?;
    let mut spec = original.clone();
    if let Some(config) = &original.config_path {
        let dst = if config.is_dir() {
            root.join("config")
        } else {
            let name = config
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("init.lua");
            root.join("config").join(name)
        };
        copy_dir_recursive(config, &dst, config)?;
        spec.config_path = Some(dst);
    }
    spec.plugin_dirs = Vec::new();
    for (index, dir) in original.plugin_dirs.iter().enumerate() {
        let dst = root.join(format!("plugin_dir-{index}"));
        copy_dir_recursive(dir, &dst, dir)?;
        spec.plugin_dirs.push(dst);
    }
    spec.files = Vec::new();
    for (index, file) in original.files.iter().enumerate() {
        let dst = root.join("files").join(format!("file-{index}"));
        copy_file(file, &dst)?;
        spec.files.push(dst);
    }
    spec.plugins = Vec::new();
    for (index, plugin) in original.plugins.iter().enumerate() {
        let dst = root.join(format!("plugin-spec-{index}"));
        copy_dir_recursive(&plugin.dir, &dst, &plugin.dir)?;
        let mut copied = plugin.clone();
        copied.dir = dst;
        spec.plugins.push(copied);
    }
    if let Some(seed) = &original.seed_data_from {
        let dst = root.join("seed");
        copy_dir_recursive(seed, &dst, seed)?;
        spec.seed_data_from = Some(dst);
    }
    Ok(spec)
}

fn normalize_text(text: &str) -> String {
    use std::sync::OnceLock;
    static PATTERNS: OnceLock<Vec<(regex::Regex, &'static str)>> = OnceLock::new();
    let patterns = PATTERNS.get_or_init(|| {
        [
            (r#"/tmp/[^\s:'")\]]+"#, "<tmp>"),
            (r#"/var/folders/[^\s:'")\]]+"#, "<tmp>"),
            (r#"\bpid[ =:]*\d+\b"#, "pid <pid>"),
            (
                r#"\b\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}[^\s]*"#,
                "<time>",
            ),
            (r#"\b\d+\.\d+(?:ms|s)\b"#, "<duration>"),
        ]
        .into_iter()
        .filter_map(|(pattern, replacement)| {
            regex::Regex::new(pattern).ok().map(|re| (re, replacement))
        })
        .collect()
    });
    let mut out = text.to_string();
    for (re, replacement) in patterns {
        out = re.replace_all(&out, *replacement).into_owned();
    }
    out
}

fn normalize_value(value: Option<&Value>) -> Value {
    match value {
        Some(Value::String(text)) => Value::String(normalize_text(text)),
        Some(other) => other.clone(),
        None => Value::Null,
    }
}

fn failure_signature(report: &RunReport, steps: &[ReduceStep]) -> Option<Value> {
    let index = report.failed_index?;
    let outcome = report.steps.get(index)?;
    let step = steps.get(index)?;
    let message = outcome.message.clone().unwrap_or_default();
    let normalized_message = normalize_text(&message);
    Some(match outcome.status {
        StepStatus::Failed => {
            let result = outcome.result.as_ref();
            let expected = result.and_then(|value| value.get("expected"));
            let actual = result.and_then(|value| value.get("actual"));
            json!({
                "kind": "assertion",
                "checkpoint": step.id,
                "step_kind": outcome.kind,
                "expected": normalize_value(expected),
                "actual": normalize_value(actual),
                "message": normalized_message,
            })
        }
        StepStatus::Timeout => json!({
            "kind": "timeout",
            "checkpoint": step.id,
            "step_kind": outcome.kind,
            "category": normalized_message,
        }),
        StepStatus::Error => json!({
            "kind": "exception",
            "checkpoint": step.id,
            "step_kind": outcome.kind,
            "category": normalized_message,
        }),
        StepStatus::Ok => return None,
    })
}

fn reached_target(
    report: &RunReport,
    steps: &[ReduceStep],
    target_checkpoint: Option<&str>,
) -> bool {
    if report.completed {
        return true;
    }
    let Some(target) = target_checkpoint else {
        return false;
    };
    let Some(target_index) = steps.iter().position(|step| step.id == target) else {
        return false;
    };
    report
        .steps
        .get(target_index)
        .is_some_and(|outcome| outcome.status == StepStatus::Ok)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PairDecision {
    BothSame,
    Excluded,
    Flaky,
    Invalid,
    Blocked,
    Unproven,
}

impl PairDecision {
    fn as_str(self) -> &'static str {
        match self {
            PairDecision::BothSame => "both_same",
            PairDecision::Excluded => "excluded",
            PairDecision::Flaky => "flaky",
            PairDecision::Invalid => "invalid",
            PairDecision::Blocked => "blocked",
            PairDecision::Unproven => "unproven",
        }
    }
}

#[derive(Debug, Clone)]
enum JobStop {
    Cancelled,
    Budget,
    AuthorizationLost(String),
    Failed(String),
}

struct Runner {
    job: Arc<JobControl>,
    session_id: String,
    original_spec: SandboxSpec,
    snapshot_spec: SandboxSpec,
    original_manifest: BTreeMap<String, String>,
    original_digest: String,
    snapshot_digest: String,
    budget: (u64, u64, u64),
    started: Instant,
    next_trial: u64,
    launches_used: u64,
    baseline_sig: Option<Value>,
    target_checkpoint: Option<String>,
    baseline_trials: Vec<TrialRecord>,
    control_trials: Vec<TrialRecord>,
    cache: HashMap<String, (PairDecision, Vec<TrialRecord>)>,
    cache_hits: u64,
    cache_misses: u64,
    cleanup_ok: bool,
    accepted: Vec<DeletionRecord>,
    retained_groups: Vec<String>,
    proof_records: Vec<DeletionRecord>,
    final_validation: Vec<TrialRecord>,
    flaky: bool,
    all_groups: Vec<Group>,
    all_steps: Vec<ReduceStep>,
    control_steps: Vec<ReduceStep>,
    authorization: Option<Arc<RecordingSession>>,
}

impl Runner {
    fn trial_id(&mut self) -> String {
        self.next_trial += 1;
        format!("t{}", self.next_trial)
    }

    fn cache_key(&self, steps: &[ReduceStep]) -> String {
        let payload = json!({
            "steps": step_digest(steps),
            "input_digest": self.original_digest,
            "snapshot_digest": self.snapshot_digest,
            "baseline": self.baseline_sig,
            "backend": self.snapshot_spec.ui_backend().as_str(),
            "rows": self.snapshot_spec.rows(),
            "cols": self.snapshot_spec.cols(),
        });
        sha256_hex(serde_json::to_vec(&payload).unwrap_or_default().as_slice())
    }

    fn budget_exhausted(&self) -> bool {
        self.launches_used >= self.budget.0
            || self.started.elapsed().as_millis() as u64 >= self.budget.1
    }

    fn authorization_ok(&self) -> Result<(), JobStop> {
        if let Some(session) = &self.authorization
            && let Err(code) = session.authorization_boundary()
        {
            return Err(JobStop::AuthorizationLost(code.to_string()));
        }
        Ok(())
    }

    fn verify_inputs_unchanged(&self) -> Result<(), JobStop> {
        let (manifest, digest) = manifest_for_spec(&self.original_spec).map_err(|message| {
            JobStop::Failed(format!("configuration changed or unreadable: {message}"))
        })?;
        if digest != self.original_digest || manifest != self.original_manifest {
            return Err(JobStop::Failed(
                "configuration or dependency content changed after confirmation; plan again"
                    .to_string(),
            ));
        }
        let (_, snapshot_digest) = manifest_for_spec(&self.snapshot_spec)
            .map_err(|message| JobStop::Failed(format!("confirmed snapshot changed: {message}")))?;
        if snapshot_digest != self.snapshot_digest {
            return Err(JobStop::Failed(
                "confirmed input snapshot changed after plan; plan again".to_string(),
            ));
        }
        Ok(())
    }

    async fn run_trial(
        &mut self,
        steps: &[ReduceStep],
        _cache_allowed: bool,
    ) -> Result<TrialRecord, JobStop> {
        if self.job.cancelled.load(Ordering::SeqCst) {
            return Err(JobStop::Cancelled);
        }
        self.authorization_ok()?;
        if self.budget_exhausted() {
            return Err(JobStop::Budget);
        }
        self.verify_inputs_unchanged()?;
        let trial_id = self.trial_id();
        self.launches_used += 1;
        {
            let mut state = self.job.state.lock().unwrap_or_else(|p| p.into_inner());
            state.launches_used = self.launches_used;
        }
        let started = Instant::now();
        let step_ids: Vec<String> = steps.iter().map(|step| step.id.clone()).collect();
        let step_values: Vec<Step> = steps.iter().map(|step| step.step.clone()).collect();
        let resolved = match resolve(&self.snapshot_spec) {
            Ok(resolved) => resolved,
            Err(message) => {
                let record = TrialRecord {
                    trial_id,
                    kind: TrialKind::Blocked,
                    signature: None,
                    report: None,
                    message: Some(format!("resolve failed: {message}")),
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    pid: None,
                    cleanup_ok: true,
                    cleanup: json!({"process_reaped": true, "directory_removed": true}),
                    cache: false,
                    reached_target: false,
                    step_ids,
                };
                return Ok(record);
            }
        };
        let sandbox = match Sandbox::create_resolved_with_session(
            &format!(
                "{trial_id}-{}",
                self.job.state.lock().unwrap_or_else(|p| p.into_inner()).id
            ),
            &self.snapshot_spec,
            &resolved,
            &LaunchOptions::default(),
            &self.session_id,
        )
        .await
        {
            Ok(sandbox) => sandbox,
            Err(error) => {
                let cleanup = serde_json::to_value(&error.cleanup).unwrap_or(Value::Null);
                let record = TrialRecord {
                    trial_id,
                    kind: TrialKind::Blocked,
                    signature: None,
                    report: None,
                    message: Some(format!("sandbox {} failed: {}", error.stage, error.message)),
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    pid: error.pid,
                    cleanup_ok: error.cleanup.ok(),
                    cleanup,
                    cache: false,
                    reached_target: false,
                    step_ids,
                };
                self.cleanup_ok &= record.cleanup_ok;
                return Ok(record);
            }
        };
        let pid = sandbox.pid;
        {
            let mut state = self.job.state.lock().unwrap_or_else(|p| p.into_inner());
            state.active_pid = Some(pid);
        }
        if self.job.cancelled.load(Ordering::SeqCst) {
            let mut sandbox = sandbox;
            let cleanup = sandbox.destroy().await;
            self.cleanup_ok &= cleanup.ok();
            let mut state = self.job.state.lock().unwrap_or_else(|p| p.into_inner());
            state.active_pid = None;
            return Err(JobStop::Cancelled);
        }
        if let Err(stop) = self.authorization_ok() {
            let mut sandbox = sandbox;
            let cleanup = sandbox.destroy().await;
            self.cleanup_ok &= cleanup.ok();
            let mut state = self.job.state.lock().unwrap_or_else(|p| p.into_inner());
            state.active_pid = None;
            return Err(stop);
        }
        let mut sandbox = sandbox;
        let step_timeout = Duration::from_millis(self.budget.2);
        enum StepWait {
            Report(RunReport),
            Cancelled,
            AuthorizationLost(JobStop),
        }
        let wait_outcome = {
            let steps_future = run_steps(&sandbox, &step_values, step_timeout);
            tokio::pin!(steps_future);
            loop {
                tokio::select! {
                    _ = self.job.cancel_notify.notified() => break StepWait::Cancelled,
                    report = &mut steps_future => break StepWait::Report(report),
                    _ = tokio::time::sleep(Duration::from_millis(50)) => {
                        if let Err(stop) = self.authorization_ok() {
                            break StepWait::AuthorizationLost(stop);
                        }
                    }
                }
            }
        };
        let report = match wait_outcome {
            StepWait::Report(report) => report,
            StepWait::Cancelled => {
                let cleanup = sandbox.destroy().await;
                self.cleanup_ok &= cleanup.ok();
                let mut state = self.job.state.lock().unwrap_or_else(|p| p.into_inner());
                state.active_pid = None;
                return Err(JobStop::Cancelled);
            }
            StepWait::AuthorizationLost(stop) => {
                let cleanup = sandbox.destroy().await;
                self.cleanup_ok &= cleanup.ok();
                let mut state = self.job.state.lock().unwrap_or_else(|p| p.into_inner());
                state.active_pid = None;
                return Err(stop);
            }
        };
        let cleanup = sandbox.destroy().await;
        self.cleanup_ok &= cleanup.ok();
        {
            let mut state = self.job.state.lock().unwrap_or_else(|p| p.into_inner());
            state.active_pid = None;
        }
        let cleanup_value = serde_json::to_value(&cleanup).unwrap_or(Value::Null);
        let signature = failure_signature(&report, steps);
        let reached = reached_target(&report, steps, self.target_checkpoint.as_deref());
        let kind = if report.completed {
            TrialKind::Pass
        } else if let Some(baseline) = &self.baseline_sig {
            if signature.as_ref() == Some(baseline) {
                TrialKind::Same
            } else {
                let failed_status = report
                    .failed_index
                    .and_then(|index| report.steps.get(index))
                    .map(|outcome| outcome.status);
                match failed_status {
                    // Different assertion, location, actual value or exception
                    // is a real failure of another kind: OTHER, never SAME.
                    Some(StepStatus::Failed | StepStatus::Error) => TrialKind::Other,
                    // A timeout that does not match the frozen timeout signature
                    // is not a meaningful reproduction of the target failure.
                    Some(StepStatus::Timeout) => TrialKind::Invalid,
                    Some(StepStatus::Ok) | None => TrialKind::Invalid,
                }
            }
        } else if signature.is_some() {
            TrialKind::Other
        } else {
            TrialKind::Invalid
        };
        Ok(TrialRecord {
            trial_id,
            kind,
            signature,
            report: Some(report.to_json()),
            message: report
                .failed_index
                .and_then(|index| report.steps.get(index))
                .and_then(|outcome| outcome.message.clone()),
            elapsed_ms: started.elapsed().as_millis() as u64,
            pid: Some(pid),
            cleanup_ok: cleanup.ok(),
            cleanup: cleanup_value,
            cache: false,
            reached_target: reached,
            step_ids,
        })
    }

    fn classify_pair(&self, trials: &[TrialRecord]) -> PairDecision {
        if trials.len() != 2 {
            return PairDecision::Unproven;
        }
        let kinds: Vec<TrialKind> = trials.iter().map(|trial| trial.kind).collect();
        if kinds.contains(&TrialKind::Blocked) {
            return PairDecision::Blocked;
        }
        if kinds.contains(&TrialKind::Invalid) {
            return PairDecision::Invalid;
        }
        if kinds.iter().all(|kind| *kind == TrialKind::Same) {
            return PairDecision::BothSame;
        }
        if kinds.iter().all(|kind| *kind == TrialKind::Pass) {
            return PairDecision::Excluded;
        }
        if kinds.iter().all(|kind| *kind == TrialKind::Other)
            && trials[0].signature == trials[1].signature
            && trials.iter().all(|trial| trial.reached_target)
        {
            return PairDecision::Excluded;
        }
        if kinds.contains(&TrialKind::Same)
            || (kinds.contains(&TrialKind::Pass) && kinds.contains(&TrialKind::Other))
            || (kinds.iter().all(|kind| *kind == TrialKind::Other)
                && trials[0].signature != trials[1].signature)
        {
            return PairDecision::Flaky;
        }
        if kinds.iter().all(|kind| *kind == TrialKind::Other) {
            return PairDecision::Unproven;
        }
        PairDecision::Unproven
    }

    async fn run_pair(
        &mut self,
        steps: &[ReduceStep],
        cache_allowed: bool,
    ) -> Result<(PairDecision, Vec<TrialRecord>), JobStop> {
        let key = self.cache_key(steps);
        if cache_allowed && let Some((decision, trials)) = self.cache.get(&key).cloned() {
            self.cache_hits += 1;
            let cached = trials
                .into_iter()
                .map(|mut trial| {
                    trial.cache = true;
                    trial
                })
                .collect();
            return Ok((decision, cached));
        }
        if cache_allowed {
            self.cache_misses += 1;
        }
        let first = self.run_trial(steps, cache_allowed).await?;
        let second = self.run_trial(steps, cache_allowed).await?;
        let trials = vec![first, second];
        let decision = self.classify_pair(&trials);
        if decision == PairDecision::Flaky {
            self.flaky = true;
        }
        if cache_allowed && matches!(decision, PairDecision::BothSame | PairDecision::Excluded) {
            self.cache.insert(key, (decision, trials.clone()));
        }
        Ok((decision, trials))
    }
}

impl Runner {
    fn partial_result(&self, status: &str, error: Option<String>) -> JobResult {
        let retained: BTreeSet<String> = self.retained_groups.iter().cloned().collect();
        let final_steps = candidate_steps(&self.all_steps, &self.all_groups, &retained);
        let fixed_steps: Vec<ReduceStep> = self
            .all_steps
            .iter()
            .filter(|step| step.locked || !step.removable)
            .cloned()
            .collect();
        let mut deletions = self.accepted.clone();
        deletions.extend(self.proof_records.clone());
        let unfinished: Vec<String> = self
            .retained_groups
            .iter()
            .filter(|gid| {
                !self
                    .proof_records
                    .iter()
                    .any(|record| &record.group_id == *gid)
            })
            .cloned()
            .collect();
        JobResult {
            status: status.to_string(),
            proven: false,
            original_steps: self.all_steps.clone(),
            final_steps,
            fixed_steps,
            deletions,
            baseline_signature: self.baseline_sig.clone(),
            baseline_trials: self.baseline_trials.clone(),
            control_trials: self.control_trials.clone(),
            final_validation: self.final_validation.clone(),
            minimality: json!({
                "status": "unproven",
                "basis": "reduction stopped before the per-group 1-minimal proof completed",
                "global_minimal": false,
                "unfinished_groups": unfinished,
            }),
            budget_exhausted: status == "budget_exhausted",
            flaky: self.flaky,
            cleanup_ok: self.cleanup_ok,
            cache_hits: self.cache_hits,
            cache_misses: self.cache_misses,
            unfinished,
            error,
        }
    }

    async fn run_baseline(&mut self, steps: &[ReduceStep]) -> Result<Result<(), String>, JobStop> {
        for _ in 0..3 {
            let trial = self.run_trial(steps, false).await?;
            self.baseline_trials.push(trial);
        }
        let signatures: Vec<Option<Value>> = self
            .baseline_trials
            .iter()
            .map(|trial| trial.signature.clone())
            .collect();
        let failures = signatures
            .iter()
            .filter(|signature| signature.is_some())
            .count();
        if failures == 0 {
            return Ok(Err(
                "original sequence did not fail; there is no failure signature to reproduce"
                    .to_string(),
            ));
        }
        if failures < signatures.len() {
            self.flaky = true;
            return Ok(Err(
                "baseline runs mixed passing and failing results; the reproduction is FLAKY"
                    .to_string(),
            ));
        }
        let first = signatures[0].clone();
        if signatures.iter().any(|signature| signature != &first) {
            self.flaky = true;
            return Ok(Err(
                "baseline runs did not share one failure signature; the reproduction is FLAKY"
                    .to_string(),
            ));
        }
        for trial in &mut self.baseline_trials {
            trial.kind = TrialKind::Same;
        }
        self.baseline_sig = first.clone();
        self.target_checkpoint = first
            .as_ref()
            .and_then(|sig| sig.get("checkpoint"))
            .and_then(Value::as_str)
            .map(str::to_string);
        if !self.control_steps.is_empty() {
            let control_steps = self.control_steps.clone();
            for _ in 0..3 {
                let trial = self.run_trial(&control_steps, false).await?;
                self.control_trials.push(trial);
            }
            if self
                .control_trials
                .iter()
                .any(|trial| trial.kind != TrialKind::Pass)
            {
                return Ok(Err(
                    "normal control sequence did not pass 3/3; reduction is not meaningful"
                        .to_string(),
                ));
            }
        }
        Ok(Ok(()))
    }

    async fn run_all(&mut self, _plan: &PlanRecord) -> Result<JobResult, JobStop> {
        let all_steps = self.all_steps.clone();
        if let Err(message) = self.run_baseline(&all_steps).await? {
            let status = if self.flaky { "flaky" } else { "unproven" };
            let mut result = self.partial_result(status, Some(message.clone()));
            result.minimality = json!({
                "status": "unproven",
                "basis": "baseline or control stability failed",
                "global_minimal": false,
            });
            return Ok(result);
        }
        let mut granularity = 2usize;
        loop {
            if self.retained_groups.len() < 2 {
                break;
            }
            let chunks = split_chunks(&self.retained_groups, granularity);
            let mut reduced = false;
            for chunk in chunks {
                let deleted: BTreeSet<String> = chunk.iter().cloned().collect();
                if static_deletion_reason(&self.all_steps, &self.all_groups, &deleted).is_some() {
                    continue;
                }
                let retained: BTreeSet<String> = self
                    .retained_groups
                    .iter()
                    .filter(|gid| !deleted.contains(*gid))
                    .cloned()
                    .collect();
                let candidate = candidate_steps(&self.all_steps, &self.all_groups, &retained);
                let (decision, trials) = self.run_pair(&candidate, true).await?;
                if decision == PairDecision::BothSame {
                    let step_ids: Vec<String> = self
                        .all_groups
                        .iter()
                        .filter(|group| deleted.contains(&group.id))
                        .flat_map(|group| group.step_ids.iter().cloned())
                        .collect();
                    self.accepted.push(DeletionRecord {
                        group_id: chunk.join("+"),
                        step_ids,
                        dependency_reason: None,
                        static_valid: true,
                        trials,
                        decision: "accepted".to_string(),
                        detail: Some("removed together by ddmin chunk".to_string()),
                    });
                    self.retained_groups.retain(|gid| !deleted.contains(gid));
                    granularity = granularity.saturating_sub(1).max(2);
                    reduced = true;
                    break;
                }
                if decision == PairDecision::Flaky {
                    self.flaky = true;
                }
            }
            if !reduced {
                if granularity >= self.retained_groups.len() {
                    break;
                }
                granularity = (granularity * 2).min(self.retained_groups.len());
            }
        }

        let final_proof: Vec<DeletionRecord>;
        loop {
            let mut changed = false;
            let mut proof = Vec::new();
            for gid in self.retained_groups.clone() {
                let group = self
                    .all_groups
                    .iter()
                    .find(|group| group.id == gid)
                    .cloned()
                    .unwrap_or(Group {
                        id: gid.clone(),
                        step_ids: Vec::new(),
                        reason: None,
                    });
                let deleted: BTreeSet<String> = [gid.clone()].into_iter().collect();
                if let Some(reason) =
                    static_deletion_reason(&self.all_steps, &self.all_groups, &deleted)
                {
                    proof.push(DeletionRecord {
                        group_id: gid,
                        step_ids: group.step_ids,
                        dependency_reason: Some(reason),
                        static_valid: false,
                        trials: Vec::new(),
                        decision: "static_invalid".to_string(),
                        detail: Some(
                            "a retained step depends on this group; deletion is statically invalid"
                                .to_string(),
                        ),
                    });
                    continue;
                }
                let retained: BTreeSet<String> = self
                    .retained_groups
                    .iter()
                    .filter(|item| item != &&gid)
                    .cloned()
                    .collect();
                let candidate = candidate_steps(&self.all_steps, &self.all_groups, &retained);
                let (decision, trials) = self.run_pair(&candidate, false).await?;
                let mut record = DeletionRecord {
                    group_id: gid.clone(),
                    step_ids: group.step_ids,
                    dependency_reason: None,
                    static_valid: true,
                    trials,
                    decision: decision.as_str().to_string(),
                    detail: None,
                };
                if decision == PairDecision::BothSame {
                    record.decision = "accepted".to_string();
                    record.detail = Some(
                        "deleting this group still reproduced the same signature twice".to_string(),
                    );
                    self.accepted.push(record);
                    self.retained_groups.retain(|item| item != &gid);
                    changed = true;
                    break;
                }
                if decision == PairDecision::Flaky {
                    self.flaky = true;
                }
                proof.push(record);
            }
            if !changed {
                final_proof = proof;
                break;
            }
        }
        self.proof_records = final_proof;

        let retained: BTreeSet<String> = self.retained_groups.iter().cloned().collect();
        let final_steps = candidate_steps(&self.all_steps, &self.all_groups, &retained);
        for _ in 0..3 {
            let trial = self.run_trial(&final_steps, false).await?;
            self.final_validation.push(trial);
        }
        let final_same = self.final_validation.len() == 3
            && self
                .final_validation
                .iter()
                .all(|trial| trial.kind == TrialKind::Same);
        let proof_unproven = self.proof_records.iter().any(|record| {
            matches!(
                record.decision.as_str(),
                "flaky" | "invalid" | "blocked" | "unproven"
            )
        });
        let cleanup_ok = self.cleanup_ok
            && self
                .baseline_trials
                .iter()
                .chain(self.control_trials.iter())
                .chain(self.final_validation.iter())
                .all(|trial| trial.cleanup_ok);
        let proven = final_same && !self.flaky && !proof_unproven && cleanup_ok;
        let fixed_steps: Vec<ReduceStep> = self
            .all_steps
            .iter()
            .filter(|step| step.locked || !step.removable)
            .cloned()
            .collect();
        let mut deletions = self.accepted.clone();
        deletions.extend(self.proof_records.clone());
        let unfinished: Vec<String> = if proven {
            Vec::new()
        } else {
            self.retained_groups.clone()
        };
        let final_status = if proven {
            "proven"
        } else if self.flaky {
            "flaky"
        } else {
            "unproven"
        };
        Ok(JobResult {
            status: final_status.to_string(),
            proven,
            original_steps: self.all_steps.clone(),
            final_steps,
            fixed_steps,
            deletions,
            baseline_signature: self.baseline_sig.clone(),
            baseline_trials: self.baseline_trials.clone(),
            control_trials: self.control_trials.clone(),
            final_validation: self.final_validation.clone(),
            minimality: json!({
                "status": if proven { "proven" } else { "unproven" },
                "basis": "per-group 1-minimal under the current groups; this is not a claim of a global shortest sequence",
                "global_minimal": false,
                "checked_groups": self.proof_records.iter().map(|record| json!({
                    "group_id": record.group_id,
                    "decision": record.decision,
                    "static_valid": record.static_valid,
                })).collect::<Vec<_>>(),
                "accepted_groups": self.accepted.len(),
            }),
            budget_exhausted: false,
            flaky: self.flaky,
            cleanup_ok,
            cache_hits: self.cache_hits,
            cache_misses: self.cache_misses,
            unfinished,
            error: if proven {
                None
            } else if !final_same {
                Some("final validation did not reproduce the same signature 3/3".to_string())
            } else if proof_unproven {
                Some("minimality proof has an unproven group".to_string())
            } else if self.flaky {
                Some("a mixed trial result marked this reduction FLAKY".to_string())
            } else if !cleanup_ok {
                Some("a trial or snapshot cleanup failed".to_string())
            } else {
                None
            },
        })
    }
}

fn split_chunks(items: &[String], granularity: usize) -> Vec<Vec<String>> {
    let granularity = granularity.clamp(1, items.len().max(1));
    let mut chunks = Vec::new();
    let mut start = 0;
    for index in 0..granularity {
        let remaining_items = items.len() - start;
        let remaining_chunks = granularity - index;
        let size = remaining_items.div_ceil(remaining_chunks).max(1);
        let end = (start + size).min(items.len());
        if start < end {
            chunks.push(items[start..end].to_vec());
        }
        start = end;
    }
    chunks
}

struct PreparedSource {
    spec: SandboxSpec,
    config_digest: String,
    steps: Vec<ReduceStep>,
    control_steps: Vec<ReduceStep>,
    source: String,
    draft_info: Option<(String, String)>,
}

#[allow(clippy::too_many_arguments)]
fn plan_payload(
    source: &str,
    steps: &[ReduceStep],
    control_steps: &[ReduceStep],
    groups: &[Group],
    spec: &SandboxSpec,
    config_digest: &str,
    input_digest: &str,
    policy: &ReducePolicy,
    budget: &ReduceBudget,
    draft_info: Option<&(String, String)>,
    test_name: Option<&str>,
    plugin_module: Option<&str>,
) -> Value {
    json!({
        "source": source,
        "steps": steps.iter().map(ReduceStep::to_json).collect::<Vec<_>>(),
        "control_steps": control_steps.iter().map(ReduceStep::to_json).collect::<Vec<_>>(),
        "groups": groups.iter().map(|group| json!({"id": group.id, "step_ids": group.step_ids, "reason": group.reason})).collect::<Vec<_>>(),
        "spec": spec,
        "config_digest": config_digest,
        "input_digest": input_digest,
        "policy": policy,
        "budget": budget.normalized(),
        "draft": draft_info.map(|(session, hash)| json!({"session_id": session, "draft_hash": hash})),
        "test_name": test_name,
        "plugin_module": plugin_module,
    })
}

async fn prepare_source(
    server: &NeovimMcpServer,
    req: &ReduceReproRequest,
) -> Result<PreparedSource, McpError> {
    let source = req.source.clone().unwrap_or_else(|| {
        if req.draft_hash.is_some() {
            "recording".to_string()
        } else {
            "independent".to_string()
        }
    });
    if source != "recording" && source != "independent" {
        return Err(invalid_params(format!(
            "unknown source '{source}'; expected recording or independent"
        )));
    }
    let (spec, config_digest) = if let Some(experiment_id) = req.experiment_id.as_deref() {
        let handle = server
            .debug_session
            .sandbox(experiment_id)
            .ok_or_else(|| invalid_params(format!("unknown experiment: {experiment_id}")))?;
        let spec = handle.spec.clone();
        let resolved = resolve(&spec).map_err(invalid_params)?;
        let plan = resolved.plan(&spec);
        if let Some(confirmed) = handle.confirmed_digest.as_deref() {
            if confirmed != plan.trust_digest {
                return Err(denied(
                    "configuration_changed",
                    "the experiment configuration no longer matches its confirmed trust digest; plan again",
                    json!({"expected_config_digest": confirmed, "current_config_digest": plan.trust_digest}),
                ));
            }
        } else if plan.requires_confirmation {
            return Err(denied(
                "confirmation_required",
                "the experiment has no confirmed trust digest; recreate it with confirm_trusted and trust_digest",
                json!({"plan": plan}),
            ));
        }
        (spec, plan.trust_digest)
    } else if let Some(spec) = req.spec.clone() {
        let resolved = resolve(&spec).map_err(invalid_params)?;
        let plan = resolved.plan(&spec);
        if plan.requires_confirmation {
            let confirmed = req.confirm_trusted == Some(true)
                && req.trust_digest.as_deref() == Some(plan.trust_digest.as_str());
            if !confirmed {
                return Err(denied(
                    "confirmation_required",
                    "this sandbox configuration requires confirm_trusted=true and the matching trust_digest",
                    json!({"plan": plan}),
                ));
            }
        }
        (spec, plan.trust_digest)
    } else {
        return Err(invalid_params("experiment_id or spec is required"));
    };
    if let Some(provided) = req.config_digest.as_deref()
        && provided != config_digest
    {
        return Err(denied(
            "configuration_changed",
            "config_digest does not match the executing experiment trust_digest",
            json!({
                "provided_config_digest": provided,
                "expected_config_digest": config_digest,
                "confirmation_required": true,
            }),
        ));
    }
    let policy = req.policy.clone().unwrap_or_default();
    let (steps, control_steps, draft_info) = if source == "recording" {
        let session_id = req
            .session_id
            .as_deref()
            .ok_or_else(|| invalid_params("recording source requires session_id"))?;
        let draft_hash = req
            .draft_hash
            .as_deref()
            .ok_or_else(|| invalid_params("recording source requires draft_hash"))?;
        let session = server.debug_session.recording(session_id).ok_or_else(|| {
            denied(
                "draft_not_found",
                "the capture session that owns this draft is no longer available",
                json!({"session_id": session_id, "draft_hash": draft_hash}),
            )
        })?;
        super::debug::recording::prepare_stack_read(server, &session).await?;
        if session.is_invalidated() {
            return Err(denied(
                "draft_invalidated",
                "the capture session was revoked or invalidated before reduction planning",
                json!({"session_id": session_id, "draft_hash": draft_hash}),
            ));
        }
        let stored = session
            .drafts
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(draft_hash)
            .cloned()
            .ok_or_else(|| {
                denied(
                    "draft_changed",
                    "draft hash was not generated by this capture session or was cleared",
                    json!({"session_id": session_id, "draft_hash": draft_hash, "confirmation_required": true}),
                )
            })?;
        if !stored.auto_executable || !stored.gaps.is_empty() {
            return Err(denied(
                "draft_gaps_blocked",
                "draft contains gaps and cannot be auto-executed; resolve each gap before reduction",
                json!({"session_id": session_id, "draft_hash": draft_hash, "gaps": stored.gaps}),
            ));
        }
        if let Some(provided) = &req.steps
            && serde_json::to_value(provided).unwrap_or(Value::Null)
                != Value::Array(stored.steps.clone())
        {
            return Err(denied(
                "draft_changed",
                "provided steps no longer match the confirmed draft hash; review the changed draft",
                json!({"session_id": session_id, "draft_hash": draft_hash, "confirmation_required": true}),
            ));
        }
        let steps = normalize_steps(&stored.steps, &policy)?;
        let control_steps = if let Some(control) = &req.control_steps {
            normalize_steps(control, &ReducePolicy::default())?
        } else {
            Vec::new()
        };
        (
            steps,
            control_steps,
            Some((session_id.to_string(), draft_hash.to_string())),
        )
    } else {
        let values = req
            .steps
            .as_ref()
            .ok_or_else(|| invalid_params("independent source requires complete steps"))?;
        let steps = normalize_steps(values, &policy)?;
        let control_steps = if let Some(control) = &req.control_steps {
            normalize_steps(control, &ReducePolicy::default())?
        } else {
            Vec::new()
        };
        (steps, control_steps, None)
    };
    Ok(PreparedSource {
        spec,
        config_digest,
        steps,
        control_steps,
        source,
        draft_info,
    })
}

fn plan_response(plan: &PlanRecord) -> Value {
    let locked_steps: Vec<Value> = plan
        .steps
        .iter()
        .filter(|step| step.locked || !step.removable)
        .map(|step| json!({"id": step.id, "original_index": step.original_index, "kind": step.step_kind()}))
        .collect();
    let allowed_groups: Vec<Value> = plan
        .groups
        .iter()
        .map(|group| {
            json!({
                "group_id": group.id,
                "step_ids": group.step_ids,
                "reason": group.reason,
                "depends_on": group.step_ids.iter().filter_map(|id| plan.steps.iter().find(|step| &step.id == id)).flat_map(|step| step.depends_on.clone()).collect::<Vec<_>>(),
            })
        })
        .collect();
    let (max_launches, max_total_ms, step_timeout_ms) = plan.budget.normalized();
    let test_name = plan.test_name.as_deref().unwrap_or("test_repro.lua");
    json!({
        "plan_id": plan.id,
        "plan_digest": plan.digest,
        "draft_hash": plan.draft_info.as_ref().map(|(_, hash)| hash),
        "source": plan.source,
        "config_digest": plan.config_digest,
        "input_digest": plan.input_digest,
        "steps": plan.steps.iter().map(ReduceStep::to_json).collect::<Vec<_>>(),
        "control_steps": plan.control_steps.iter().map(ReduceStep::to_json).collect::<Vec<_>>(),
        "locked_steps": locked_steps,
        "allowed_groups": allowed_groups,
        "budget": {
            "max_launches": max_launches,
            "max_total_ms": max_total_ms,
            "step_timeout_ms": step_timeout_ms,
        },
        "run_count_estimate": 6 + max_launches,
        "output_preview": {
            "test_file": format!("tests/{test_name}"),
            "runner_file": "tests/run_regression.lua",
            "minimal_init": "tests/minimal_init.lua",
            "plugin_module": plan.plugin_module,
            "mode": "patch only unless write=true and output_dir is inside project_root",
        },
        "requires_confirmation": true,
        "confirm": {
            "action": "start",
            "plan_id": plan.id,
            "plan_digest": plan.digest,
            "confirm": true,
        },
        "warnings": [
            "plan is read-only; no sandbox was started",
            "changing the draft order, configuration content, policy or budget requires a new plan",
        ],
    })
}

fn plan_record(plan: &PlanRecord) -> PlanRecord {
    plan.clone()
}

impl ReduceStep {
    fn step_kind(&self) -> &'static str {
        step_kind(&self.step)
    }
}

async fn handle_plan(
    server: &NeovimMcpServer,
    req: &ReduceReproRequest,
) -> Result<Value, McpError> {
    let prepared = prepare_source(server, req).await?;
    let policy = req.policy.clone().unwrap_or_default();
    let budget = req.budget.clone().unwrap_or_default();
    let groups = build_groups(&prepared.steps, &policy)?;
    let (manifest, input_digest) = manifest_for_spec(&prepared.spec).map_err(invalid_params)?;
    let digest = sha256_hex(
        serde_json::to_vec(&plan_payload(
            &prepared.source,
            &prepared.steps,
            &prepared.control_steps,
            &groups,
            &prepared.spec,
            &prepared.config_digest,
            &input_digest,
            &policy,
            &budget,
            prepared.draft_info.as_ref(),
            req.test_name.as_deref(),
            req.plugin_module.as_deref(),
        ))
        .unwrap_or_default()
        .as_slice(),
    );
    let session_id = server.debug_session.id().to_string();
    let plan_id = server.reduction.next_plan_id(&session_id);
    let plan = PlanRecord {
        id: plan_id,
        digest,
        session_id,
        source: prepared.source,
        steps: prepared.steps,
        control_steps: prepared.control_steps,
        groups,
        spec: prepared.spec,
        config_digest: prepared.config_digest,
        input_digest,
        input_manifest: manifest,
        policy,
        budget,
        draft_info: prepared.draft_info,
        test_name: req.test_name.clone(),
        plugin_module: req.plugin_module.clone(),
        created_ms: server.debug_session.now_ms(),
        job_id: None,
    };
    let response = plan_response(&plan);
    server.reduction.insert_plan(plan_record(&plan));
    Ok(response)
}

async fn handle_start(
    server: &NeovimMcpServer,
    req: &ReduceReproRequest,
) -> Result<Value, McpError> {
    if req.confirm != Some(true) {
        return Err(denied(
            "confirmation_required",
            "start requires confirm=true together with plan_id and plan_digest from plan",
            json!({"confirmation_required": true}),
        ));
    }
    let plan_id = req
        .plan_id
        .as_deref()
        .ok_or_else(|| invalid_params("plan_id is required for start"))?;
    let plan_digest = req
        .plan_digest
        .as_deref()
        .ok_or_else(|| invalid_params("plan_digest is required for start"))?;
    let plan = server.reduction.get_plan(plan_id).ok_or_else(|| {
        denied(
            "plan_not_found",
            "unknown plan_id or plan expired",
            json!({"plan_id": plan_id}),
        )
    })?;
    if plan.session_id != server.debug_session.id() {
        return Err(denied(
            "plan_not_found",
            "plan belongs to another session",
            json!({"plan_id": plan_id}),
        ));
    }
    if plan.digest != plan_digest {
        return Err(denied(
            "confirmation_required",
            "plan_digest does not match the current plan; preview the plan again",
            json!({"plan_id": plan.id, "expected_plan_digest": plan.digest, "provided_plan_digest": plan_digest}),
        ));
    }
    let (manifest, input_digest) = manifest_for_spec(&plan.spec).map_err(invalid_params)?;
    let current_trust = resolve(&plan.spec)
        .map_err(invalid_params)?
        .plan(&plan.spec)
        .trust_digest;
    if manifest != plan.input_manifest
        || input_digest != plan.input_digest
        || current_trust != plan.config_digest
    {
        return Err(denied(
            "configuration_changed",
            "configuration or dependency content changed since plan; preview again before starting",
            json!({
                "plan_id": plan.id,
                "expected_input_digest": plan.input_digest,
                "current_input_digest": input_digest,
                "expected_config_digest": plan.config_digest,
                "current_config_digest": current_trust,
                "confirmation_required": true,
            }),
        ));
    }
    let mut needs_review: Vec<String> = Vec::new();
    if let Some(provided) = &req.steps {
        let normalized = normalize_steps(provided, &plan.policy)?;
        let same_steps = normalized.len() == plan.steps.len()
            && normalized
                .iter()
                .zip(plan.steps.iter())
                .all(|(left, right)| {
                    left.id == right.id
                        && left.step_json() == right.step_json()
                        && left.locked == right.locked
                        && left.removable == right.removable
                        && left.group == right.group
                        && left.depends_on == right.depends_on
                });
        if !same_steps {
            needs_review.push("steps".to_string());
        }
    }
    if let Some(provided) = &req.policy
        && serde_json::to_value(provided).unwrap_or(Value::Null)
            != serde_json::to_value(&plan.policy).unwrap_or(Value::Null)
    {
        needs_review.push("policy".to_string());
    }
    if let Some(provided) = &req.budget
        && provided.normalized() != plan.budget.normalized()
    {
        needs_review.push("budget".to_string());
    }
    if let Some(provided) = &req.test_name {
        let planned = plan.test_name.as_deref().unwrap_or("test_repro.lua");
        if provided != planned {
            needs_review.push("test_name".to_string());
        }
    }
    if let Some(provided) = &req.plugin_module
        && Some(provided.as_str()) != plan.plugin_module.as_deref()
    {
        needs_review.push("plugin_module".to_string());
    }
    if !needs_review.is_empty() {
        return Err(denied(
            "confirmation_required",
            "the request no longer matches the confirmed plan; preview a new plan before starting",
            json!({
                "plan_id": plan.id,
                "plan_digest": plan.digest,
                "needs_review": needs_review,
                "confirmation_required": true,
            }),
        ));
    }
    let mut bound_session: Option<Arc<RecordingSession>> = None;
    if let Some((session_id, draft_hash)) = &plan.draft_info {
        let session = server.debug_session.recording(session_id).ok_or_else(|| {
            denied(
                "draft_not_found",
                "the capture session that owns this draft is no longer available",
                json!({"session_id": session_id, "draft_hash": draft_hash}),
            )
        })?;
        super::debug::recording::prepare_stack_read(server, &session).await?;
        if session.is_invalidated() {
            return Err(denied(
                "draft_invalidated",
                "the capture session was revoked or invalidated before start",
                json!({"session_id": session_id, "draft_hash": draft_hash}),
            ));
        }
        let stored = session
            .drafts
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(draft_hash)
            .cloned()
            .ok_or_else(|| denied("draft_changed", "draft is no longer present in the capture session", json!({"session_id": session_id, "draft_hash": draft_hash, "confirmation_required": true})))?;
        if !stored.auto_executable || !stored.gaps.is_empty() {
            return Err(denied(
                "draft_gaps_blocked",
                "draft contains gaps and cannot be auto-executed",
                json!({"session_id": session_id, "draft_hash": draft_hash, "gaps": stored.gaps}),
            ));
        }
        bound_session = Some(session.clone());
    }
    let session_id = server.debug_session.id().to_string();
    let job_id = server.reduction.next_job_id(&session_id);
    if let Some(existing) = server.reduction.bind_job(plan_id, &job_id)
        && let Some(job) = server.reduction.get_job(&existing, &session_id)
    {
        return Ok(json!({
            "job_id": existing,
            "status": job.snapshot()["status"],
            "duplicate_start": true,
            "job": job.snapshot(),
        }));
    }
    let snapshot_dir =
        std::env::temp_dir().join(format!("nvim-mcp-reduce-{}-{}", std::process::id(), job_id));
    let snapshot_spec = match snapshot_spec(&plan.spec, &snapshot_dir) {
        Ok(spec) => spec,
        Err(message) => {
            let _ = std::fs::remove_dir_all(&snapshot_dir);
            return Err(invalid_params(format!(
                "cannot create confirmed input snapshot: {message}"
            )));
        }
    };
    let snapshot_digest = match manifest_for_spec(&snapshot_spec) {
        Ok((_, digest)) => digest,
        Err(message) => {
            let _ = std::fs::remove_dir_all(&snapshot_dir);
            return Err(invalid_params(format!(
                "cannot verify confirmed input snapshot: {message}"
            )));
        }
    };
    if snapshot_digest != plan.input_digest {
        let _ = std::fs::remove_dir_all(&snapshot_dir);
        return Err(denied(
            "configuration_changed",
            "confirmed input snapshot does not match the planned content digest",
            json!({"plan_id": plan.id}),
        ));
    }
    let budget = plan.budget.normalized();
    let job = Arc::new(JobControl {
        state: Mutex::new(JobState {
            id: job_id.clone(),
            plan_id: plan.id.clone(),
            plan_digest: plan.digest.clone(),
            session_id: session_id.clone(),
            status: "running".to_string(),
            created_ms: server.debug_session.now_ms(),
            finished_ms: None,
            budget,
            launches_used: 0,
            started: None,
            active_pid: None,
            result: None,
            error: None,
        }),
        cancelled: AtomicBool::new(false),
        cancel_notify: Notify::new(),
    });
    server.reduction.insert_job(job.clone());
    let job_clone = job.clone();
    let plan_clone = plan.clone();
    tokio::spawn(async move {
        execute_job(
            job_clone,
            plan_clone,
            snapshot_dir,
            snapshot_spec,
            snapshot_digest,
            bound_session,
        )
        .await;
    });
    Ok(json!({
        "job_id": job_id,
        "plan_id": plan.id,
        "plan_digest": plan.digest,
        "status": "running",
        "job": job.snapshot(),
    }))
}

async fn execute_job(
    job: Arc<JobControl>,
    plan: PlanRecord,
    snapshot_dir: PathBuf,
    snapshot_spec: SandboxSpec,
    snapshot_digest: String,
    authorization: Option<Arc<RecordingSession>>,
) {
    {
        let mut state = job.state.lock().unwrap_or_else(|p| p.into_inner());
        state.started = Some(Instant::now());
        state.status = "running".to_string();
    }
    let budget = plan.budget.normalized();
    let mut runner = Runner {
        job: job.clone(),
        session_id: plan.session_id.clone(),
        original_spec: plan.spec.clone(),
        snapshot_spec,
        original_manifest: plan.input_manifest.clone(),
        original_digest: plan.input_digest.clone(),
        snapshot_digest,
        budget,
        started: Instant::now(),
        next_trial: 0,
        launches_used: 0,
        baseline_sig: None,
        target_checkpoint: None,
        baseline_trials: Vec::new(),
        control_trials: Vec::new(),
        cache: HashMap::new(),
        cache_hits: 0,
        cache_misses: 0,
        cleanup_ok: true,
        accepted: Vec::new(),
        retained_groups: plan.groups.iter().map(|group| group.id.clone()).collect(),
        proof_records: Vec::new(),
        final_validation: Vec::new(),
        flaky: false,
        all_groups: plan.groups.clone(),
        all_steps: plan.steps.clone(),
        control_steps: plan.control_steps.clone(),
        authorization: authorization.clone(),
    };
    let outcome = runner.run_all(&plan).await;
    let mut result = match outcome {
        Ok(result) => result,
        Err(JobStop::Cancelled) => runner.partial_result("cancelled", None),
        Err(JobStop::Budget) => runner.partial_result(
            "budget_exhausted",
            Some("launch or total time budget exhausted before proof completed".to_string()),
        ),
        Err(JobStop::AuthorizationLost(code)) => {
            let mut result = runner.partial_result(
                "authorization_lost",
                Some(format!(
                    "capture authorization became invalid during reduction ({code}); evidence was cleared"
                )),
            );
            result.baseline_trials.clear();
            result.control_trials.clear();
            result.final_validation.clear();
            result.deletions.clear();
            result.baseline_signature = None;
            result.unfinished = plan.groups.iter().map(|group| group.id.clone()).collect();
            result
        }
        Err(JobStop::Failed(message)) => runner.partial_result("failed", Some(message)),
    };
    let snapshot_removed = std::fs::remove_dir_all(&snapshot_dir).is_ok() || !snapshot_dir.exists();
    if !snapshot_removed {
        result.cleanup_ok = false;
        result.proven = false;
        if result.status == "proven" {
            result.status = "unproven".to_string();
        }
        let message = format!(
            "failed to remove confirmed input snapshot {}",
            snapshot_dir.display()
        );
        result.error = Some(match result.error {
            Some(existing) => format!("{existing}; {message}"),
            None => message,
        });
    }
    let mut state = job.state.lock().unwrap_or_else(|p| p.into_inner());
    state.status = result.status.clone();
    state.finished_ms = Some(state.created_ms + runner.started.elapsed().as_millis() as u64);
    state.active_pid = None;
    state.error = result.error.clone();
    state.result = Some(result);
}

fn handle_status(server: &NeovimMcpServer, req: &ReduceReproRequest) -> Result<Value, McpError> {
    let job_id = req
        .job_id
        .as_deref()
        .ok_or_else(|| invalid_params("job_id is required for status"))?;
    let session_id = server.debug_session.id();
    let job = server
        .reduction
        .get_job(job_id, session_id)
        .ok_or_else(|| {
            denied(
                "job_not_found",
                "unknown job_id in this session",
                json!({"job_id": job_id}),
            )
        })?;
    Ok(job.snapshot())
}

fn handle_cancel(server: &NeovimMcpServer, req: &ReduceReproRequest) -> Result<Value, McpError> {
    let job_id = req
        .job_id
        .as_deref()
        .ok_or_else(|| invalid_params("job_id is required for cancel"))?;
    let session_id = server.debug_session.id();
    let job = server
        .reduction
        .get_job(job_id, session_id)
        .ok_or_else(|| {
            denied(
                "job_not_found",
                "unknown job_id in this session",
                json!({"job_id": job_id}),
            )
        })?;
    let was_cancelled = job.cancelled.swap(true, Ordering::SeqCst);
    job.cancel_notify.notify_waiters();
    let snapshot = job.snapshot();
    Ok(json!({
        "job_id": job_id,
        "cancel_requested": true,
        "already_cancelled": was_cancelled,
        "job": snapshot,
    }))
}

fn lua_quote(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 2);
    out.push('"');
    for ch in input.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                out.push_str(&format!("\\{:03}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn json_to_lua(value: &Value) -> String {
    match value {
        Value::Null => "nil".to_string(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => number.to_string(),
        Value::String(text) => lua_quote(text),
        Value::Array(items) => {
            let rendered: Vec<String> = items.iter().map(json_to_lua).collect();
            format!("{{{}}}", rendered.join(", "))
        }
        Value::Object(map) => {
            let rendered: Vec<String> = map
                .iter()
                .map(|(key, item)| format!("[{}] = {}", lua_quote(key), json_to_lua(item)))
                .collect();
            format!("{{{}}}", rendered.join(", "))
        }
    }
}

fn lua_op_name(op: AssertOp) -> &'static str {
    match op {
        AssertOp::Eq => "eq",
        AssertOp::Ne => "ne",
        AssertOp::Gt => "gt",
        AssertOp::Ge => "ge",
        AssertOp::Lt => "lt",
        AssertOp::Le => "le",
        AssertOp::Contains => "contains",
        AssertOp::Truthy => "truthy",
        AssertOp::Falsy => "falsy",
        AssertOp::Exists => "exists",
    }
}

fn step_to_lua(step: &ReduceStep, out: &mut Vec<String>) -> Result<(), String> {
    let id = &step.id;
    out.push(format!("  -- step {} ({})", id, step.step_kind()));
    match &step.step {
        Step::Open { path } => out.push(format!(
            "  child.cmd('edit ' .. vim.fn.fnameescape({}))",
            lua_quote(path)
        )),
        Step::Lua { code, .. } => out.push(format!("  child.lua({})", lua_quote(code))),
        Step::Command { command, .. } => {
            out.push(format!("  child.cmd({})", lua_quote(command)));
        }
        Step::Trigger {
            event,
            pattern,
            data,
        } => {
            let command = match (pattern, data) {
                (Some(pattern), _) => format!("doautocmd {event} {pattern}"),
                (None, _) => format!("doautocmd {event}"),
            };
            out.push(format!("  child.cmd({})", lua_quote(&command)));
        }
        Step::Wait {
            condition,
            timeout_ms,
        } => {
            let timeout = timeout_ms.map(|ms| ms.clamp(1, 300_000)).unwrap_or(2_000);
            out.push(format!(
                "  wait_until(function() return child.lua_get({}) end, {}, {}, {})",
                lua_quote(condition),
                timeout,
                lua_quote(id),
                lua_quote(&format!("wait step {id} timed out")),
            ));
        }
        Step::Keys { keys, mode } => match mode {
            KeyInputMode::Insert => {
                let chunk = format!(
                    "local text = {}; local escaped = text:gsub('<', '<lt>'); local seq = vim.api.nvim_replace_termcodes('i' .. escaped .. '<Esc>', true, false, true); vim.api.nvim_feedkeys(seq, 'xt', false)",
                    lua_quote(keys)
                );
                out.push(format!("  child.lua({})", lua_quote(&chunk)));
            }
            KeyInputMode::Input | KeyInputMode::Normal => {
                out.push(format!("  child.type_keys({})", lua_quote(keys)));
                out.push("  child.lua('vim.wait(20)')".to_string());
            }
        },
        Step::Resize {
            width,
            height,
            cols,
            rows,
        } => {
            let width = width.or(*cols).unwrap_or(80);
            let height = height.or(*rows).unwrap_or(24);
            out.push(format!(
                "  child.cmd('set columns={} lines={}')",
                width, height
            ));
            out.push("  child.cmd('silent doautocmd VimResized')".to_string());
        }
        Step::Assert {
            query,
            lua,
            path,
            op,
            value,
            message,
        } => {
            if query.is_some() {
                return Err(format!(
                    "step '{id}' uses a query probe; record it as a Lua assertion for portable tests"
                ));
            }
            let Some(expression) = lua.as_deref() else {
                return Err(format!("step '{id}' assert needs a lua expression"));
            };
            if expression.trim() == "true" {
                return Err(format!(
                    "step '{id}' is a tautological assertion (lua expression is always true)"
                ));
            }
            let actual_expr = if let Some(path) = path {
                format!(
                    "__mcp_pick(child.lua_get({}), {})",
                    lua_quote(expression),
                    lua_quote(path)
                )
            } else {
                format!("child.lua_get({})", lua_quote(expression))
            };
            out.push(format!(
                "  local __actual_{} = {}",
                sanitize_lua_ident(id),
                actual_expr
            ));
            let expected = match op {
                AssertOp::Truthy | AssertOp::Falsy | AssertOp::Exists => "nil".to_string(),
                _ => json_to_lua(value.as_ref().unwrap_or(&Value::Null)),
            };
            let label = message.clone().unwrap_or_default();
            out.push(format!(
                "  assert_step({}, {}, __actual_{}, {}, {}, __signal())",
                lua_quote(id),
                lua_quote(lua_op_name(*op)),
                sanitize_lua_ident(id),
                expected,
                lua_quote(&label),
            ));
        }
        Step::ScreenAssert {
            count,
            value,
            op,
            message,
            path,
            condition,
            text,
            pattern,
            text_at,
            line,
            col,
            mode,
            cursor,
            cursor_row,
            cursor_col,
            float_path,
            float_visible,
            window,
            relative,
            anchor,
            row,
            width,
            height,
            border,
            query,
            frame_id,
            region,
        } => {
            let has_extra = path.is_some()
                || condition.is_some()
                || text.is_some()
                || pattern.is_some()
                || text_at.is_some()
                || line.is_some()
                || col.is_some()
                || mode.is_some()
                || cursor.is_some()
                || cursor_row.is_some()
                || cursor_col.is_some()
                || float_path.is_some()
                || float_visible.is_some()
                || window.is_some()
                || relative.is_some()
                || anchor.is_some()
                || row.is_some()
                || width.is_some()
                || height.is_some()
                || border.is_some()
                || query.is_some()
                || frame_id.is_some()
                || region.is_some();
            if has_extra {
                return Err(format!(
                    "step '{id}' screen_assert uses frame/geometry fields that need manual conversion"
                ));
            }
            let Some(count) = count else {
                return Err(format!(
                    "step '{id}' screen_assert needs count for portable conversion"
                ));
            };
            let expected = value.clone().unwrap_or(json!(count));
            let op = op.unwrap_or(AssertOp::Eq);
            out.push(format!(
                "  local __actual_{} = child.lua_get('__mcp_float_count()')",
                sanitize_lua_ident(id)
            ));
            out.push(format!(
                "  assert_step({}, {}, __actual_{}, {}, {}, __signal())",
                lua_quote(id),
                lua_quote(lua_op_name(op)),
                sanitize_lua_ident(id),
                json_to_lua(&expected),
                lua_quote(&message.clone().unwrap_or_default()),
            ));
        }
        other => {
            return Err(format!(
                "step '{id}' ({}) is not converted automatically; review it manually",
                step_kind(other)
            ));
        }
    }
    Ok(())
}

fn sanitize_lua_ident(input: &str) -> String {
    let mut out = String::new();
    for ch in input.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() || out.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        out.insert(0, '_');
    }
    out
}

fn generated_assertion_id(steps: &[ReduceStep]) -> String {
    steps
        .iter()
        .rev()
        .find(|step| matches!(step.step, Step::Assert { .. } | Step::ScreenAssert { .. }))
        .map(|step| step.id.clone())
        .unwrap_or_else(|| "assertion".to_string())
}

fn validate_export_steps(steps: &[ReduceStep]) -> Result<(), String> {
    if steps.is_empty() {
        return Err("test sequence is empty; no regression can be generated".to_string());
    }
    let mut assertions = 0usize;
    for step in steps {
        match &step.step {
            Step::Assert { query, lua, .. } => {
                if query.is_none() && lua.is_none() {
                    return Err(format!(
                        "step '{}' assert has neither query nor lua and cannot fail meaningfully",
                        step.id
                    ));
                }
                if let Some(expression) = lua
                    && matches!(expression.trim(), "true" | "1 == 1" | "true == true")
                {
                    return Err(format!(
                        "step '{}' is a tautological assertion (lua expression is always true)",
                        step.id
                    ));
                }
                assertions += 1;
            }
            Step::ScreenAssert {
                path,
                condition,
                text,
                pattern,
                text_at,
                line,
                col,
                mode,
                cursor,
                cursor_row,
                cursor_col,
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
                query,
                frame_id,
                region,
                ..
            } => {
                let _ = (
                    path,
                    condition,
                    text,
                    pattern,
                    text_at,
                    line,
                    col,
                    mode,
                    cursor,
                    cursor_row,
                    cursor_col,
                    float_path,
                    float_visible,
                    window,
                    relative,
                    anchor,
                    row,
                    width,
                    height,
                    border,
                    query,
                    frame_id,
                    region,
                );
                if count.is_none() {
                    return Err(format!(
                        "step '{}' screen_assert needs count for portable conversion",
                        step.id
                    ));
                }
                assertions += 1;
            }
            Step::Wait { condition, .. } => {
                if matches!(condition.trim(), "true" | "1") {
                    return Err(format!(
                        "step '{}' waits for an always-true condition",
                        step.id
                    ));
                }
            }
            _ => {}
        }
    }
    if assertions == 0 {
        return Err(
            "sequence has no assertion step; a regression test must be able to fail".to_string(),
        );
    }
    Ok(())
}

fn generate_test_source(
    case_id: &str,
    assertion_id: &str,
    plugin_module: Option<&str>,
    steps: &[ReduceStep],
    source_label: &str,
    init_rel: &str,
) -> Result<String, String> {
    validate_export_steps(steps)?;
    let mut body = Vec::new();
    let mut manual = Vec::new();
    for step in steps {
        if let Err(_reason) = step_to_lua(step, &mut body) {
            manual.push(step.id.clone());
            body.push(format!(
                "  error({})",
                lua_quote(&format!(
                    "manual step {} requires conversion review before running this generated test",
                    step.id
                ))
            ));
        }
    }
    if !manual.is_empty() {
        return Err(format!(
            "steps need manual conversion: {}",
            manual.join(", ")
        ));
    }
    let module_lua = plugin_module.unwrap_or("");
    let mut out = String::new();
    out.push_str(
        "-- Generated by nvim-mcp debug_reduce_repro. Review this patch before relying on it.\n",
    );
    out.push_str(&format!("-- source: {source_label}\n"));
    out.push_str(&format!("local CASE_ID = {}\n", lua_quote(case_id)));
    out.push_str(&format!(
        "local ASSERTION_ID = {}\n",
        lua_quote(assertion_id)
    ));
    out.push_str(&format!(
        "local PLUGIN_MODULE = {}\n",
        lua_quote(module_lua)
    ));
    out.push_str(&format!("local __INIT_REL = {}\n", lua_quote(init_rel)));
    out.push_str(LUA_TEST_HELPERS);
    out.push_str(&format!(
        "local T = MiniTest.new_set({{ hooks = {{ post_case = teardown }} }})\n\nT[{}] = function()\n  setup()\n",
        lua_quote(case_id)
    ));
    if !module_lua.is_empty() {
        let module_path = module_lua.replace('.', "/");
        let lookup = format!(
            "(function() local a = vim.api.nvim_get_runtime_file({}, false)[1]; if a then return a end; return vim.api.nvim_get_runtime_file({}, false)[1] end)()",
            lua_quote(&format!("lua/{module_path}/init.lua")),
            lua_quote(&format!("lua/{module_path}.lua")),
        );
        out.push_str(&format!(
            "  local __source = child.lua_get({})\n  if __source == nil then error({}) end\n  local __root = vim.fn.fnamemodify((vim.env.NVIM_PLUGIN_ROOT or vim.fn.getcwd()), ':p')\n  if vim.fn.fnamemodify(__source, ':p'):sub(1, #__root) ~= __root then error('plugin source is outside the project: ' .. tostring(__source)) end\n",
            lua_quote(&lookup),
            lua_quote(&format!("plugin module {module_lua} is missing")),
        ));
    }
    for line in body {
        out.push_str(&line);
        out.push('\n');
    }
    out.push_str("  local __final_signal = __signal()\n  if __final_signal ~= nil then\n    local __ok, __encoded = pcall(vim.json.encode, __final_signal)\n    if __ok then MiniTest.add_note('NVIM_MCP_SIGNAL ' .. __encoded) end\n  end\n");
    out.push_str("end\n\nreturn T\n");
    Ok(out)
}

const LUA_TEST_HELPERS: &str = r#"
local MiniTest = _G.MiniTest or require('mini.test')
local child = MiniTest.new_child_neovim()

local function init_path()
  return vim.env.NVIM_PLUGIN_TEST_INIT
    or vim.fn.fnamemodify(__INIT_REL, ':p')
end

local function setup()
  if child.is_running() then
    child.restart()
  else
    child.start()
  end
  child.cmd('set lines=30 columns=100')
  child.cmd('source ' .. vim.fn.fnameescape(init_path()))
end

local function teardown()
  if child.is_running() then
    child.stop()
  end
end

local function wait_until(condition, timeout_ms, step_id, message)
  local deadline = vim.uv.now() + (timeout_ms or 2000)
  local last = nil
  while vim.uv.now() <= deadline do
    local ok, value = pcall(condition)
    if ok and value and value ~= vim.NIL then
      return value
    end
    last = ok and value or nil
    vim.wait(10)
  end
  error('NVIM_MCP_ASSERT_FAIL ' .. (function()
    local ok, encoded = pcall(vim.json.encode, {
      case_id = CASE_ID,
      assertion_id = step_id,
      op = 'wait',
      expected = true,
      actual = last,
      message = message or 'wait timed out',
    })
    if ok then return encoded end
    return '{}'
  end)(), 0)
end

local function __mcp_pick(value, path)
  local current = value
  for segment in string.gmatch(path, '[^%.]+') do
    if type(current) ~= 'table' then return nil end
    local direct = current[segment]
    if direct ~= nil then
      current = direct
    else
      local numeric = tonumber(segment)
      if numeric then current = current[numeric] else return nil end
    end
  end
  return current
end

function _G.__mcp_float_count()
  local count = 0
  for _, win in ipairs(vim.api.nvim_list_wins()) do
    if vim.api.nvim_win_get_config(win).relative ~= '' then
      count = count + 1
    end
  end
  return count
end

local function __signal()
  local ok, value = pcall(child.lua_get, 'vim.g.nvim_mcp_signal')
  if ok and value ~= vim.NIL then return value end
  return nil
end

local function __same(left, right)
  if type(left) == 'number' and type(right) == 'number' then return left == right end
  if left == nil and right == nil then return true end
  return vim.deep_equal(left, right)
end

local function __encode(value)
  local ok, encoded = pcall(vim.json.encode, value)
  if ok then return encoded end
  return string.format('%q', tostring(value))
end

local function assert_step(step_id, op, actual, expected, message, signals)
  local holds = false
  if op == 'exists' then
    holds = actual ~= nil
  elseif op == 'truthy' then
    holds = actual ~= nil and actual ~= false
  elseif op == 'falsy' then
    holds = actual == nil or actual == false
  elseif op == 'eq' then
    holds = __same(actual, expected)
  elseif op == 'ne' then
    holds = not __same(actual, expected)
  elseif op == 'gt' or op == 'ge' or op == 'lt' or op == 'le' then
    if type(actual) ~= 'number' or type(expected) ~= 'number' then
      holds = false
    elseif op == 'gt' then
      holds = actual > expected
    elseif op == 'ge' then
      holds = actual >= expected
    elseif op == 'lt' then
      holds = actual < expected
    else
      holds = actual <= expected
    end
  elseif op == 'contains' then
    if type(actual) == 'string' and type(expected) == 'string' then
      holds = actual:find(expected, 1, true) ~= nil
    elseif type(actual) == 'table' then
      if type(expected) == 'string' then
        holds = actual[expected] ~= nil
      else
        for _, item in ipairs(actual) do
          if __same(item, expected) then holds = true break end
        end
      end
    end
  end
  if not holds then
    error('NVIM_MCP_ASSERT_FAIL ' .. __encode({
      case_id = CASE_ID,
      assertion_id = step_id,
      op = op,
      expected = expected,
      actual = actual,
      message = message or '',
      signals = signals,
    }), 0)
  end
end
"#;

const MINIMAL_INIT_SOURCE: &str = r#"-- Generated by nvim-mcp debug_reduce_repro.
-- Standalone headless entry; no MCP server, agent or network access is needed.
-- Offline dependencies: NVIM_PLUGIN_DEPS="/path/to/mini.nvim,..."
local root = vim.fn.fnamemodify(vim.env.NVIM_PLUGIN_ROOT or vim.fn.getcwd(), ':p')
vim.opt.runtimepath:prepend(root)
for _, dep in ipairs(vim.split(vim.env.NVIM_PLUGIN_DEPS or '', ',', { trimempty = true })) do
  vim.opt.runtimepath:append(vim.fn.fnamemodify(dep, ':p'))
end
vim.opt.swapfile = false
vim.opt.shadafile = 'NONE'
vim.opt.backup = false
vim.opt.writebackup = false
vim.opt.termguicolors = true
vim.opt.signcolumn = 'yes'

local ok, mini_test = pcall(require, 'mini.test')
if ok then
  mini_test.setup({ silent = true })
end

if vim.v.vim_did_enter == 1 then
  for _, pattern in ipairs({ 'plugin/**/*.lua', 'plugin/**/*.vim' }) do
    for _, file in ipairs(vim.fn.globpath(root, pattern, false, true)) do
      if file:match('%.lua$') then
        dofile(file)
      else
        vim.cmd('source ' .. vim.fn.fnameescape(file))
      end
    end
  end
end

if vim.env.NVIM_PLUGIN_BOOTSTRAP and vim.env.NVIM_PLUGIN_BOOTSTRAP ~= '' then
  dofile(vim.env.NVIM_PLUGIN_BOOTSTRAP)
end
"#;

const RUNNER_SOURCE: &str = r#"-- Generated by nvim-mcp debug_reduce_repro.
-- Standalone runner:
--   nvim --headless -u NONE -i NONE -n -l tests/run_regression.lua
-- Environment: NVIM_PLUGIN_DEPS, NVIM_PLUGIN_ROOT, NVIM_MCP_TEST_FILE,
-- NVIM_MCP_CASE_ID, NVIM_MCP_ASSERTION_ID, NVIM_MCP_PLUGIN_MODULE,
-- NVIM_MCP_RESULT_PATH.
local DEFAULT_TEST_FILE = __DEFAULT_TEST_FILE__
local DEFAULT_CASE_ID = __DEFAULT_CASE_ID__
local DEFAULT_ASSERTION_ID = __DEFAULT_ASSERTION_ID__
local DEFAULT_PLUGIN_MODULE = __DEFAULT_PLUGIN_MODULE__
local DEFAULT_RESULT_PATH = __DEFAULT_RESULT_PATH__
local INIT_REL = __INIT_REL__

local root = vim.fn.fnamemodify((vim.env.NVIM_PLUGIN_ROOT or vim.fn.getcwd()), ':p'):gsub('/$', '')
local test_file = vim.env.NVIM_MCP_TEST_FILE or DEFAULT_TEST_FILE
local result_path = vim.env.NVIM_MCP_RESULT_PATH or DEFAULT_RESULT_PATH
local case_id = vim.env.NVIM_MCP_CASE_ID or DEFAULT_CASE_ID
local assertion_id = vim.env.NVIM_MCP_ASSERTION_ID or DEFAULT_ASSERTION_ID
local plugin_module = vim.env.NVIM_MCP_PLUGIN_MODULE or DEFAULT_PLUGIN_MODULE

local report = {
  status = 'blocked',
  reason = 'not_finished',
  test_file = test_file,
  case_id = case_id,
  assertion_id = assertion_id,
  plugin_module = plugin_module,
  cases = {},
  cleanup = { ran = false, child_closed = false },
}

local function write_result()
  local dir = vim.fn.fnamemodify(result_path, ':h')
  if dir ~= '' and dir ~= '.' then
    vim.fn.mkdir(dir, 'p')
  end
  local file = io.open(result_path, 'w')
  if file then
    file:write(vim.json.encode(report))
    file:close()
  end
end

local function finish(code, status, reason)
  report.status = status
  report.reason = reason
  write_result()
  io.stdout:write(status .. ': ' .. reason .. '\n')
  os.exit(code)
end

local init = root .. '/' .. INIT_REL
if vim.fn.filereadable(init) == 1 then
  dofile(init)
else
  vim.opt.runtimepath:prepend(root)
  for _, dep in ipairs(vim.split(vim.env.NVIM_PLUGIN_DEPS or '', ',', { trimempty = true })) do
    vim.opt.runtimepath:append(vim.fn.fnamemodify(dep, ':p'))
  end
end

local ok_mini, MiniTest = pcall(require, 'mini.test')
if not ok_mini then
  report.detail = 'mini.test is not available; pass NVIM_PLUGIN_DEPS with local dependencies'
  finish(3, 'blocked', 'missing_dependency')
end

if plugin_module ~= '' then
  local canon_root = vim.fn.fnamemodify(root, ':p')
  local module_path = plugin_module:gsub('%.', '/')
  local source = nil
  for _, rel in ipairs({ 'lua/' .. module_path .. '/init.lua', 'lua/' .. module_path .. '.lua' }) do
    local files = vim.api.nvim_get_runtime_file(rel, true)
    for _, file in ipairs(files) do
      local canon = vim.fn.fnamemodify(file, ':p')
      if canon:sub(1, #canon_root) == canon_root then
        source = canon
        break
      end
      source = source or canon
    end
    if source then break end
  end
  if not source then
    report.detail = 'plugin module not found: ' .. plugin_module
    finish(3, 'blocked', 'missing_dependency')
  end
  if source:sub(1, #canon_root) ~= canon_root then
    report.detail = source
    finish(3, 'blocked', 'plugin_outside_project')
  end
  report.plugin_source = source
end

local abs_test = vim.fn.fnamemodify(test_file, ':p')
local source_text = vim.fn.filereadable(abs_test) == 1 and table.concat(vim.fn.readfile(abs_test), '\n') or nil
if not source_text then
  report.detail = 'test file not found: ' .. abs_test
  finish(4, 'blocked', 'invalid_test_file')
end

local chunk, load_err = loadfile(abs_test)
if not chunk then
  report.detail = tostring(load_err)
  finish(4, 'blocked', 'invalid_test_syntax')
end
if not vim.env.NVIM_MCP_CASE_ID then
  case_id = source_text:match('local CASE_ID = "([^"]+)"') or case_id
  report.case_id = case_id
end
if not vim.env.NVIM_MCP_ASSERTION_ID then
  assertion_id = source_text:match('local ASSERTION_ID = "([^"]+)"') or assertion_id
  report.assertion_id = assertion_id
end

if source_text:find('assert%s*%(%s*true%s*%)')
  or source_text:find('equality%s*%(%s*true%s*,%s*true%s*%)')
  or source_text:find('equality%s*%(%s*0%s*,%s*0%s*%)') then
  report.detail = 'tautological assertion detected'
  finish(4, 'blocked', 'invalid_assertion')
end
for lhs, rhs in source_text:gmatch('equality%(%s*([%w_%.%-]+)%s*,%s*([%w_%.%-]+)%s*%)') do
  if lhs == rhs and not lhs:find('[%a_]') then
    report.detail = 'literal equality assertion: ' .. lhs
    finish(4, 'blocked', 'invalid_assertion')
  end
end

local function file_sha(path)
  local out = vim.fn.system({ 'shasum', '-a', '256', path })
  if vim.v.shell_error ~= 0 then
    out = vim.fn.system({ 'sha256sum', path })
  end
  if vim.v.shell_error ~= 0 then
    return nil
  end
  return vim.trim(out):match('^%x+')
end
for ref in source_text:gmatch('([%w_/%.%-]+%.png)') do
  local abs = ref:sub(1, 1) == '/' and ref or (root .. '/' .. ref)
  if vim.fn.filereadable(abs) == 0 then
    report.detail = 'baseline image missing: ' .. ref
    finish(4, 'blocked', 'invalid_baseline')
  end
  local digest_file = abs .. '.sha256'
  if vim.fn.filereadable(digest_file) == 0 then
    report.detail = 'baseline lacks an approved digest: ' .. ref
    finish(4, 'blocked', 'invalid_baseline')
  end
  local expected = vim.trim(table.concat(vim.fn.readfile(digest_file), '\n')):match('%x+')
  local actual = file_sha(abs)
  if not expected or not actual or expected ~= actual then
    report.detail = 'baseline digest mismatch: ' .. ref
    finish(4, 'blocked', 'invalid_baseline')
  end
end

local ok_collect, cases = pcall(MiniTest.collect, {
  find_files = function() return { abs_test } end,
})
if not ok_collect then
  local detail = tostring(cases)
  report.detail = detail
  if detail:find('does not define a test set', 1, true) or detail:find('No cases to execute', 1, true) then
    finish(4, 'blocked', 'zero_tests')
  end
  finish(4, 'blocked', 'invalid_test_file')
end
if #cases == 0 then
  report.detail = 'no test cases were discovered in ' .. test_file
  finish(4, 'blocked', 'zero_tests')
end

local done = false
local function finish_run()
  local failed_expected = false
  local other_failures = {}
  local failed_cases = 0
  for _, case in ipairs(cases) do
    local state = (case.exec and case.exec.state) or 'Not run'
    local fails = (case.exec and case.exec.fails) or {}
    local notes = (case.exec and case.exec.notes) or {}
    table.insert(report.cases, {
      desc = table.concat(case.desc or {}, ' / '),
      state = state,
      fails = fails,
      notes = notes,
    })
    if #fails > 0 then
      failed_cases = failed_cases + 1
    end
    for _, fail in ipairs(fails) do
      local text = tostring(fail)
      local payload = text:match('NVIM_MCP_ASSERT_FAIL (%b{})')
      local matched = false
      if payload then
        local ok, decoded = pcall(vim.json.decode, payload)
        if ok and type(decoded) == 'table' and decoded.op ~= 'wait' then
          local case_match = decoded.case_id == nil or decoded.case_id == case_id
          if case_match and decoded.assertion_id == assertion_id then
            matched = true
            failed_expected = true
            report.case_id = decoded.case_id
            report.assertion_id = decoded.assertion_id
            report.expected = decoded.expected
            report.actual = decoded.actual
            report.op = decoded.op
            report.message = decoded.message
            report.signals = decoded.signals or {}
          end
        end
      end
      if not matched then
        table.insert(other_failures, text)
      end
    end
  end
  report.cases_executed = #cases
  report.cases_failed = failed_cases
  report.cleanup = { ran = true, child_closed = true }
  if failed_expected and #other_failures == 0 then
    done = true
    finish(1, 'failed', 'expected_assertion_failed')
  elseif #other_failures > 0 then
    report.other_failures = other_failures
    done = true
    finish(1, 'failed', 'other_failure')
  elseif failed_cases > 0 then
    report.other_failures = other_failures
    done = true
    finish(1, 'failed', 'other_failure')
  else
    done = true
    finish(0, 'passed', 'all_passed')
  end
end

MiniTest.execute(cases, {
  reporter = {
    start = function() end,
    update = function() end,
    finish = finish_run,
  },
})

local deadline = vim.uv.now() + 60000
while not done and vim.uv.now() < deadline do
  vim.wait(10)
end
if not done then
  report.detail = 'test execution did not finish before the runner deadline'
  finish(3, 'blocked', 'runner_timeout')
end
"#;

fn normalize_relative_path(path: &Path) -> Result<PathBuf, String> {
    use std::path::Component;
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            Component::ParentDir => {
                return Err("path must not contain '..'".to_string());
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err("path must be relative".to_string());
            }
        }
    }
    if out.as_os_str().is_empty() {
        return Err("path must not be empty".to_string());
    }
    Ok(out)
}

fn ensure_no_symlink_components(root: &Path, path: &Path) -> Result<(), String> {
    let relative = path
        .strip_prefix(root)
        .map_err(|_| format!("path escapes project root: {}", path.display()))?;
    let mut current = root.to_path_buf();
    for component in relative.components() {
        current.push(component);
        if let Ok(metadata) = std::fs::symlink_metadata(&current)
            && metadata.file_type().is_symlink()
        {
            return Err(format!(
                "refusing symbolic link in authorized output path: {}",
                current.display()
            ));
        }
    }
    Ok(())
}

fn safe_test_name(name: &str, suffix: &str) -> Result<String, String> {
    let name = if name.ends_with(".lua") {
        name.strip_suffix(".lua").unwrap_or(name).to_string()
    } else {
        name.to_string()
    };
    if name.is_empty() || name.len() > 96 {
        return Err("generated test name must be 1..96 bytes".to_string());
    }
    if !name
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' || ch == '.')
        || name.starts_with('.')
        || name.contains("..")
    {
        return Err(format!(
            "generated test name '{name}' must be a simple file name"
        ));
    }
    Ok(format!("{name}{suffix}.lua"))
}

fn full_file_patch(relative: &str, content: &str) -> String {
    let mut patch = String::new();
    patch.push_str(&format!("--- /dev/null\n+++ b/{relative}\n"));
    for line in content.lines() {
        patch.push('+');
        patch.push_str(line);
        patch.push('\n');
    }
    patch
}

fn build_reduction_record(plan: &PlanRecord, job_id: &str, result: &JobResult) -> Value {
    let mut trials: Vec<Value> = Vec::new();
    for record in &result.deletions {
        for trial in &record.trials {
            trials.push(trial.to_json());
        }
    }
    for trial in result
        .baseline_trials
        .iter()
        .chain(result.control_trials.iter())
        .chain(result.final_validation.iter())
    {
        trials.push(trial.to_json());
    }
    let record = json!({
        "schema_version": "1.0",
        "manifest_version": 1,
        "run_id": job_id,
        "producer": {
            "name": "nvim-mcp",
            "version": env!("CARGO_PKG_VERSION"),
            "tool": "debug_reduce_repro",
        },
        "environment": {
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "backend": plan.spec.ui_backend().as_str(),
            "rows": plan.spec.rows(),
            "cols": plan.spec.cols(),
        },
        "plan": {
            "plan_id": plan.id,
            "plan_digest": plan.digest,
            "config_digest": plan.config_digest,
            "input_digest": plan.input_digest,
            "source": plan.source,
            "policy": plan.policy,
            "created_ms": plan.created_ms,
        },
        "budget": {
            "max_launches": plan.budget.normalized().0,
            "max_total_ms": plan.budget.normalized().1,
            "step_timeout_ms": plan.budget.normalized().2,
        },
        "result": result.to_json(),
        "mapping": {
            "original_step_ids": result.original_steps.iter().map(|step| step.id.clone()).collect::<Vec<_>>(),
            "final_step_ids": result.final_steps.iter().map(|step| step.id.clone()).collect::<Vec<_>>(),
            "fixed_step_ids": result.fixed_steps.iter().map(|step| step.id.clone()).collect::<Vec<_>>(),
            "removed_step_ids": result.original_steps.iter().filter(|step| !result.final_steps.iter().any(|item| item.id == step.id)).map(|step| step.id.clone()).collect::<Vec<_>>(),
        },
        "trials": trials,
        "baseline_signature": result.baseline_signature,
        "minimality": result.minimality,
        "cleanup": {
            "ok": result.cleanup_ok,
        },
        "redaction": {
            "policy": "paths and signatures normalized; no credentials recorded",
        },
    });
    let digest = sha256_hex(serde_json::to_vec(&record).unwrap_or_default().as_slice());
    json!({
        "manifest_digest": digest,
        "manifest": record,
    })
}

async fn handle_export(
    server: &NeovimMcpServer,
    req: &ReduceReproRequest,
) -> Result<Value, McpError> {
    let job_id = req
        .job_id
        .as_deref()
        .ok_or_else(|| invalid_params("job_id is required for export"))?;
    let session_id = server.debug_session.id();
    let job = server
        .reduction
        .get_job(job_id, session_id)
        .ok_or_else(|| {
            denied(
                "job_not_found",
                "unknown job_id in this session",
                json!({"job_id": job_id}),
            )
        })?;
    let (plan_id, status, result) = {
        let state = job.state.lock().unwrap_or_else(|p| p.into_inner());
        let Some(result) = state.result.clone() else {
            return Err(denied(
                "job_running",
                "job has not finished yet; wait for status before exporting",
                json!({"job_id": job_id, "status": state.status}),
            ));
        };
        (state.plan_id.clone(), state.status.clone(), result)
    };
    let plan = server.reduction.get_plan(&plan_id).ok_or_else(|| {
        denied(
            "plan_not_found",
            "plan expired before export",
            json!({"plan_id": plan_id}),
        )
    })?;
    if plan.session_id != session_id {
        return Err(denied(
            "plan_not_found",
            "plan belongs to another session",
            json!({"plan_id": plan_id}),
        ));
    }
    if let Some((draft_session, draft_hash)) = &plan.draft_info {
        let session = server
            .debug_session
            .recording(draft_session)
            .ok_or_else(|| {
                denied(
                    "draft_not_found",
                    "the capture session that owns this draft is no longer available",
                    json!({"session_id": draft_session, "draft_hash": draft_hash}),
                )
            })?;
        super::debug::recording::prepare_stack_read(server, &session).await?;
        if session.is_invalidated() {
            return Err(denied(
                "draft_invalidated",
                "the capture session was revoked or invalidated before export",
                json!({"session_id": draft_session, "draft_hash": draft_hash}),
            ));
        }
    }
    let test_name = safe_test_name(
        req.test_name
            .as_deref()
            .or(plan.test_name.as_deref())
            .unwrap_or("test_repro"),
        "",
    )
    .map_err(invalid_params)?;
    let stem = test_name
        .strip_suffix(".lua")
        .unwrap_or(&test_name)
        .to_string();
    let plugin_module = plan
        .plugin_module
        .as_deref()
        .or(req.plugin_module.as_deref());

    let project_root = match req.project_root.as_deref() {
        Some(root) => {
            let canonical = std::fs::canonicalize(root).map_err(|error| {
                invalid_params(format!("project_root is not accessible: {error}"))
            })?;
            if !canonical.is_dir() {
                return Err(invalid_params("project_root must be a directory"));
            }
            Some(canonical)
        }
        None => None,
    };
    let write = req.write.unwrap_or(false);
    if write && project_root.is_none() {
        return Err(denied(
            "path_outside_project",
            "write=true requires project_root and an output_dir inside it",
            json!({"error_type": "path_outside_project"}),
        ));
    }
    let output_rel = match req.output_dir.as_deref() {
        Some(dir) => normalize_relative_path(dir).map_err(|message| {
            denied("path_outside_project", message, json!({"output_dir": dir}))
        })?,
        None => PathBuf::from("tests"),
    };
    if output_rel.is_absolute() {
        return Err(denied(
            "path_outside_project",
            "output_dir must be relative to project_root",
            json!({"output_dir": req.output_dir}),
        ));
    }
    let init_rel = output_rel.join("minimal_init.lua");
    let init_rel_string = init_rel.to_string_lossy().replace('\\', "/");
    let generated_label = format!("plan={} job={}", plan.id, job_id);

    let main_source = generate_test_source(
        &stem,
        &generated_assertion_id(&result.final_steps),
        plugin_module,
        &result.final_steps,
        &generated_label,
        &init_rel_string,
    )
    .map_err(|message| denied("invalid_assertion", message, json!({"steps": "final"})))?;

    let mut generated: Vec<(String, String, String)> = vec![(
        format!("{stem}.lua"),
        main_source.clone(),
        "regression".to_string(),
    )];
    let main_assertion_id = generated_assertion_id(&result.final_steps);
    if !plan.control_steps.is_empty() {
        let control_name = format!("{stem}_control");
        let control_source = generate_test_source(
            &control_name,
            &generated_assertion_id(&plan.control_steps),
            plugin_module,
            &plan.control_steps,
            &generated_label,
            &init_rel_string,
        )
        .map_err(|message| denied("invalid_assertion", message, json!({"steps": "control"})))?;
        generated.push((
            format!("{control_name}.lua"),
            control_source,
            "control".to_string(),
        ));
    }
    let mut extra_assertions: Vec<Value> = Vec::new();
    if let Some(extras) = &req.extra_tests {
        if extras.len() > 8 {
            return Err(invalid_params("at most 8 extra_tests are allowed"));
        }
        for extra in extras {
            let file_name = safe_test_name(&extra.name, "").map_err(invalid_params)?;
            let variant_stem = file_name
                .strip_suffix(".lua")
                .unwrap_or(&file_name)
                .to_string();
            let steps = normalize_steps(&extra.steps, &ReducePolicy::default())?;
            let assertion_id = generated_assertion_id(&steps);
            let source = generate_test_source(
                &variant_stem,
                &assertion_id,
                plugin_module,
                &steps,
                &generated_label,
                &init_rel_string,
            )
            .map_err(|message| {
                denied("invalid_assertion", message, json!({"test": variant_stem}))
            })?;
            extra_assertions.push(json!({
                "test_file": output_rel.join(&file_name).to_string_lossy().replace('\\', "/"),
                "case_id": variant_stem,
                "assertion_id": assertion_id,
            }));
            generated.push((file_name, source, "variant".to_string()));
        }
    }

    let runner = RUNNER_SOURCE
        .replace(
            "__DEFAULT_TEST_FILE__",
            &lua_quote(
                &output_rel
                    .join(&test_name)
                    .to_string_lossy()
                    .replace('\\', "/"),
            ),
        )
        .replace("__DEFAULT_CASE_ID__", &lua_quote(&stem))
        .replace("__DEFAULT_ASSERTION_ID__", &lua_quote(&main_assertion_id))
        .replace(
            "__DEFAULT_PLUGIN_MODULE__",
            &lua_quote(plugin_module.unwrap_or("")),
        )
        .replace(
            "__DEFAULT_RESULT_PATH__",
            &lua_quote(
                &output_rel
                    .join("regression_result.json")
                    .to_string_lossy()
                    .replace('\\', "/"),
            ),
        )
        .replace("__INIT_REL__", &lua_quote(&init_rel_string));

    struct PlannedFile {
        relative: String,
        content: String,
        kind: String,
        preserve_if_exists: bool,
    }
    let mut planned: Vec<PlannedFile> = Vec::new();
    for (relative, content, kind) in generated {
        planned.push(PlannedFile {
            relative: output_rel
                .join(relative)
                .to_string_lossy()
                .replace('\\', "/"),
            content,
            kind,
            preserve_if_exists: false,
        });
    }
    planned.push(PlannedFile {
        relative: init_rel_string.clone(),
        content: MINIMAL_INIT_SOURCE.to_string(),
        kind: "minimal_init".to_string(),
        preserve_if_exists: true,
    });
    planned.push(PlannedFile {
        relative: output_rel
            .join("run_regression.lua")
            .to_string_lossy()
            .replace('\\', "/"),
        content: runner,
        kind: "runner".to_string(),
        preserve_if_exists: true,
    });

    let mut files_out: Vec<Value> = Vec::new();
    let mut conflicts: Vec<Value> = Vec::new();
    let mut preserved: Vec<String> = Vec::new();
    let mut writable: Vec<(PathBuf, String)> = Vec::new();
    let mut patch = String::new();
    for file in &planned {
        let digest = sha256_hex(file.content.as_bytes());
        if let Some(root) = &project_root {
            let target = root.join(&file.relative);
            ensure_no_symlink_components(root, &target).map_err(|message| {
                denied(
                    "path_outside_project",
                    message,
                    json!({"path": file.relative, "error_type": "path_outside_project"}),
                )
            })?;
            if let Ok(metadata) = std::fs::symlink_metadata(&target) {
                if metadata.file_type().is_symlink() {
                    return Err(denied(
                        "path_outside_project",
                        "refusing to write through a symbolic link",
                        json!({"path": file.relative, "error_type": "path_outside_project"}),
                    ));
                }
                if metadata.is_dir() {
                    return Err(denied(
                        "write_conflict",
                        "target path is a directory",
                        json!({"path": file.relative, "conflicts": [file.relative]}),
                    ));
                }
                let existing = std::fs::read_to_string(&target).unwrap_or_default();
                if existing == file.content {
                    files_out.push(json!({
                        "path": file.relative,
                        "sha256": digest,
                        "bytes": file.content.len(),
                        "kind": file.kind,
                        "action": "unchanged",
                    }));
                    continue;
                }
                if file.preserve_if_exists {
                    preserved.push(file.relative.clone());
                    files_out.push(json!({
                        "path": file.relative,
                        "sha256": sha256_hex(existing.as_bytes()),
                        "bytes": existing.len(),
                        "kind": file.kind,
                        "action": "preserve",
                    }));
                    continue;
                }
                conflicts.push(json!({
                    "path": file.relative,
                    "reason": "existing file differs from generated content; refusing to overwrite user changes",
                    "existing_sha256": sha256_hex(existing.as_bytes()),
                    "proposed_sha256": digest,
                }));
                patch.push_str(&full_file_patch(&file.relative, &file.content));
                files_out.push(json!({
                    "path": file.relative,
                    "sha256": digest,
                    "bytes": file.content.len(),
                    "kind": file.kind,
                    "action": "conflict",
                }));
                continue;
            }
            writable.push((target, file.content.clone()));
        }
        patch.push_str(&full_file_patch(&file.relative, &file.content));
        files_out.push(json!({
            "path": file.relative,
            "sha256": digest,
            "bytes": file.content.len(),
            "kind": file.kind,
            "action": "write",
        }));
    }

    let mut written: Vec<String> = Vec::new();
    if write {
        if !conflicts.is_empty() {
            return Err(denied(
                "write_conflict",
                "generated files conflict with existing content; no files were written",
                json!({
                    "conflicts": conflicts,
                    "files": files_out,
                    "patch": patch,
                    "written": [],
                }),
            ));
        }
        let root = project_root
            .as_ref()
            .expect("project_root checked for write");
        for (target, content) in &writable {
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).map_err(|error| {
                    denied(
                        "write_failed",
                        format!("cannot create {}: {error}", parent.display()),
                        json!({"path": parent.display().to_string()}),
                    )
                })?;
            }
            let temp = target.with_extension(format!(
                "tmp-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|duration| duration.as_nanos())
                    .unwrap_or(0)
            ));
            std::fs::write(&temp, content).map_err(|error| {
                denied(
                    "write_failed",
                    format!("cannot write {}: {error}", temp.display()),
                    json!({"path": temp.display().to_string()}),
                )
            })?;
            if let Err(error) = std::fs::rename(&temp, target) {
                let _ = std::fs::remove_file(&temp);
                return Err(denied(
                    "write_failed",
                    format!("cannot publish {}: {error}", target.display()),
                    json!({"path": target.display().to_string()}),
                ));
            }
            if let Ok(relative) = target.strip_prefix(root) {
                written.push(relative.to_string_lossy().replace('\\', "/"));
            }
        }
    }

    let record = build_reduction_record(&plan, job_id, &result);
    let mut warnings = Vec::new();
    warnings.push("review the generated patch before running or committing it".to_string());
    if !result.proven {
        warnings.push(format!(
            "reduction was not proven (status {status}); generated test is a draft needing review"
        ));
    }
    Ok(json!({
        "job_id": job_id,
        "plan_id": plan.id,
        "plan_digest": plan.digest,
        "status": status,
        "proven": result.proven,
        "test_file": output_rel.join(&test_name).to_string_lossy().replace('\\', "/"),
        "case_id": stem,
        "assertion_id": main_assertion_id,
        "plugin_module": plugin_module,
        "files": files_out,
        "written": written,
        "preserved": preserved,
        "conflicts": conflicts,
        "patch": patch,
        "extra_tests": extra_assertions,
        "record": record,
        "warnings": warnings,
    }))
}

async fn handle_reduce_repro(
    server: &NeovimMcpServer,
    req: &ReduceReproRequest,
) -> Result<Value, McpError> {
    match req.action {
        ReduceAction::Plan => handle_plan(server, req).await,
        ReduceAction::Start => handle_start(server, req).await,
        ReduceAction::Status => handle_status(server, req),
        ReduceAction::Cancel => handle_cancel(server, req),
        ReduceAction::Export => handle_export(server, req).await,
    }
}

#[tool_router(router = reduction_tool_router, vis = "pub")]
impl NeovimMcpServer {
    #[tool(
        name = "debug_reduce_repro",
        description = "Runs configuration: minimize a stable failure into a minimal reproduction and generate a portable offline mini.test regression (plan/start/status/cancel/export). plan is read-only and returns plan_id+plan_digest; start requires confirm=true with both identifiers and uses fresh isolated instances per trial. Dependent/locked steps are never deleted, invalid/other/flaky results are never accepted as the same failure, budget and cancellation are enforced, and export only previews a patch unless write=true inside an authorized project_root",
        annotations(title = "Debug: reduce reproduction", read_only_hint = false)
    )]
    #[instrument(skip_all)]
    pub async fn debug_reduce_repro(
        &self,
        Parameters(req): Parameters<ReduceReproRequest>,
    ) -> Result<CallToolResult, McpError> {
        self.debug_session.reap_idle().await;
        let value = handle_reduce_repro(self, &req).await?;
        // Reduction records, trials and export patches must stay complete for
        // offline verification; do not drop fields through the debug pager.
        Ok(CallToolResult::success(vec![Content::json(
            super::debug::envelope(
                json!({ "session_id": self.debug_session.id() }),
                value,
                Vec::new(),
                None,
            ),
        )?]))
    }
}

pub fn build_reduction_tool_router() -> ToolRouter<NeovimMcpServer> {
    NeovimMcpServer::reduction_tool_router()
}
