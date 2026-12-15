//! Narrowing a stable failure to a plugin combination (R12).
//!
//! The search only reports a candidate when the baseline is stable (the full
//! set fails twice, the empty set passes twice), every reduction step is
//! checked in a fresh instance, and each remaining plugin is removed once
//! more to confirm it is needed. The result is a local minimum under the
//! given assertion, never a claim of a global minimum.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::sync::{Mutex as AsyncMutex, watch};

use super::replay::{Step, Verdict, run_steps};
use super::sandbox::{LaunchOptions, PluginSpec, ResolvedInput, Sandbox, SandboxSpec};

pub const DEFAULT_BUDGET: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrialOutcome {
    Pass,
    /// The assertion failed; the string identifies which assertion failed.
    Fail(String),
    /// The trial did not reach the assertion; it counts neither way.
    Invalid(String),
}

impl TrialOutcome {
    pub fn as_str(&self) -> &'static str {
        match self {
            TrialOutcome::Pass => "pass",
            TrialOutcome::Fail(_) => "fail",
            TrialOutcome::Invalid(_) => "invalid",
        }
    }
}

#[allow(clippy::double_must_use)]
#[async_trait]
pub trait TrialRunner: Send + Sync {
    /// Run one trial with exactly the named plugins enabled.
    async fn run(&self, enabled: &[String]) -> TrialOutcome;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobStatus {
    Running,
    Done,
    Cancelled,
}

impl JobStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            JobStatus::Running => "running",
            JobStatus::Done => "done",
            JobStatus::Cancelled => "cancelled",
        }
    }
}

#[derive(Debug, Clone)]
pub struct TrialRecord {
    pub index: usize,
    pub phase: String,
    pub set: Vec<String>,
    pub outcome: TrialOutcome,
}

impl TrialRecord {
    fn to_json(&self) -> Value {
        json!({
            "index": self.index,
            "phase": self.phase,
            "set": self.set,
            "outcome": self.outcome.as_str(),
            "reason": match &self.outcome {
                TrialOutcome::Invalid(reason) => Some(reason.clone()),
                _ => None,
            },
        })
    }
}

pub struct JobState {
    pub status: JobStatus,
    pub phase: String,
    pub trials_run: usize,
    pub budget: usize,
    pub current_set: Vec<String>,
    pub trials: Vec<TrialRecord>,
    pub result: Option<Value>,
    pub error: Option<String>,
}

pub struct BisectJob {
    pub id: String,
    cancel: AtomicBool,
    cancel_tx: watch::Sender<bool>,
    last_used: AtomicU64,
    state: AsyncMutex<JobState>,
}

impl BisectJob {
    pub fn new(id: String, budget: usize, now_ms: u64) -> Arc<Self> {
        let (cancel_tx, _) = watch::channel(false);
        Arc::new(Self {
            id,
            cancel: AtomicBool::new(false),
            cancel_tx,
            last_used: AtomicU64::new(now_ms),
            state: AsyncMutex::new(JobState {
                status: JobStatus::Running,
                phase: "queued".to_string(),
                trials_run: 0,
                budget,
                current_set: Vec::new(),
                trials: Vec::new(),
                result: None,
                error: None,
            }),
        })
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
        let _ = self.cancel_tx.send(true);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    /// Subscribe to cancellation, so a running trial can stop at any await.
    pub fn subscribe_cancel(&self) -> watch::Receiver<bool> {
        self.cancel_tx.subscribe()
    }

    pub fn is_finished(&self) -> bool {
        self.state
            .try_lock()
            .map(|state| state.status != JobStatus::Running)
            .unwrap_or(false)
    }

    pub fn last_used_ms(&self) -> u64 {
        self.last_used.load(Ordering::SeqCst)
    }

    pub fn touch(&self, now_ms: u64) {
        self.last_used.store(now_ms, Ordering::SeqCst);
    }

    pub async fn snapshot(&self) -> Value {
        let state = self.state.lock().await;
        json!({
            "bisect_id": self.id,
            "status": state.status.as_str(),
            "phase": state.phase,
            "trials_run": state.trials_run,
            "budget": state.budget,
            "current_set": state.current_set,
            "trials": state.trials.iter().map(TrialRecord::to_json).collect::<Vec<_>>(),
            "result": state.result,
            "error": state.error,
        })
    }

    async fn progress(&self, phase: &str, current_set: &[String], trials: &[TrialRecord]) {
        let mut state = self.state.lock().await;
        state.phase = phase.to_string();
        state.current_set = current_set.to_vec();
        state.trials_run = trials.len();
        state.trials = trials.to_vec();
    }

    async fn finish(&self, status: JobStatus, result: Value, error: Option<String>) {
        let mut state = self.state.lock().await;
        state.status = status;
        state.result = Some(result);
        state.error = error;
    }
}

/// Add every dependency of the named plugins, transitively. Unknown names
/// are reported instead of being enabled.
pub fn dependency_closure(
    plugins: &[PluginSpec],
    names: &BTreeSet<String>,
) -> (BTreeSet<String>, Vec<String>) {
    let index: BTreeMap<&str, &PluginSpec> = plugins
        .iter()
        .map(|plugin| (plugin.name.as_str(), plugin))
        .collect();
    let mut result = BTreeSet::new();
    let mut missing = BTreeSet::new();
    let mut stack: Vec<String> = names.iter().cloned().collect();

    while let Some(name) = stack.pop() {
        if !result.insert(name.clone()) {
            continue;
        }
        match index.get(name.as_str()) {
            Some(plugin) => {
                for dependency in &plugin.dependencies {
                    stack.push(dependency.clone());
                }
            }
            None => {
                missing.insert(name);
            }
        }
    }

    result.retain(|name| index.contains_key(name.as_str()));
    (result, missing.into_iter().collect())
}

fn split(set: &BTreeSet<String>, chunks: usize) -> Vec<BTreeSet<String>> {
    let items: Vec<&String> = set.iter().collect();
    let chunks = chunks.clamp(1, items.len().max(1));
    let size = items.len().div_ceil(chunks);
    items
        .chunks(size.max(1))
        .map(|chunk| chunk.iter().map(|name| (*name).clone()).collect())
        .collect()
}

struct Engine<'a> {
    runner: &'a dyn TrialRunner,
    plugins: &'a [PluginSpec],
    job: &'a BisectJob,
    budget: usize,
    trials: Vec<TrialRecord>,
    cache: BTreeMap<BTreeSet<String>, TrialOutcome>,
    /// Signature of the failure observed in the full baseline set. Any other
    /// failing assertion is not the same fault and makes the trial invalid.
    baseline_signature: Option<String>,
    /// Set when the caller cancelled or the budget ran out.
    stopped: Option<&'static str>,
}

impl Engine<'_> {
    /// Run one fresh trial. Returns `None` when the search must stop.
    async fn trial(&mut self, phase: &str, set: &BTreeSet<String>) -> Option<TrialOutcome> {
        if self.job.is_cancelled() {
            self.stopped = Some("cancelled");
            return None;
        }
        if self.trials.len() >= self.budget {
            self.stopped = Some("budget_exhausted");
            return None;
        }
        let enabled: Vec<String> = set.iter().cloned().collect();
        let mut outcome = self.runner.run(&enabled).await;
        if let (TrialOutcome::Fail(signature), Some(baseline)) =
            (&outcome, &self.baseline_signature)
            && signature != baseline
        {
            outcome = TrialOutcome::Invalid(format!(
                "trial failed with a different assertion than the baseline ({signature}; baseline was {baseline})"
            ));
        }
        self.cache.insert(set.clone(), outcome.clone());
        self.trials.push(TrialRecord {
            index: self.trials.len() + 1,
            phase: phase.to_string(),
            set: enabled,
            outcome: outcome.clone(),
        });
        self.job
            .progress(
                phase,
                &set.iter().cloned().collect::<Vec<_>>(),
                &self.trials,
            )
            .await;
        Some(outcome)
    }

    fn closure(&self, names: &BTreeSet<String>) -> BTreeSet<String> {
        dependency_closure(self.plugins, names).0
    }

    fn invalid_reasons(&self) -> Vec<String> {
        self.trials
            .iter()
            .filter_map(|trial| match &trial.outcome {
                TrialOutcome::Invalid(reason) => Some(format!("trial {}: {reason}", trial.index)),
                _ => None,
            })
            .collect()
    }

    fn report(&self, status: &str, reason: Option<String>, extra: Value) -> Value {
        let mut report = json!({
            "status": status,
            "reason": reason,
            "trials_run": self.trials.len(),
            "budget": self.budget,
            "trials": self.trials.iter().map(TrialRecord::to_json).collect::<Vec<_>>(),
            "tested_sets": self.cache.keys().map(|set| set.iter().cloned().collect::<Vec<_>>()).collect::<Vec<_>>(),
            "note": "a candidate is a local minimum under the given assertion, not a global minimum",
        });
        if let (Some(object), Some(extra)) = (report.as_object_mut(), extra.as_object()) {
            for (key, value) in extra {
                object.insert(key.clone(), value.clone());
            }
        }
        report
    }

    fn stopped_report(&self) -> Value {
        let reason = self.stopped.unwrap_or("stopped");
        let status = if reason == "cancelled" {
            "cancelled"
        } else {
            "inconclusive"
        };
        self.report(
            status,
            Some(reason.to_string()),
            json!({
                "candidates": Value::Null,
                "last_set": self.trials.last().map(|trial| trial.set.clone()),
            }),
        )
    }
}

/// Search for a minimal failing plugin set.
pub async fn run_bisect(
    runner: &dyn TrialRunner,
    plugins: &[PluginSpec],
    budget: usize,
    job: &BisectJob,
) -> Value {
    let all: BTreeSet<String> = plugins.iter().map(|plugin| plugin.name.clone()).collect();
    let (_, unresolved) = dependency_closure(plugins, &all);
    let mut engine = Engine {
        runner,
        plugins,
        job,
        budget,
        trials: Vec::new(),
        cache: BTreeMap::new(),
        baseline_signature: None,
        stopped: None,
    };

    let full = engine.closure(&all);
    let empty = BTreeSet::new();

    // Baseline: the full set must fail twice and the empty set must pass twice.
    let mut baseline = Vec::new();
    for phase_set in [
        ("baseline_full", &full),
        ("baseline_full", &full),
        ("baseline_empty", &empty),
        ("baseline_empty", &empty),
    ] {
        match engine.trial(phase_set.0, phase_set.1).await {
            Some(outcome) => baseline.push(outcome),
            None => {
                let report = engine.stopped_report();
                job.finish(JobStatus::Cancelled, report, None).await;
                return engine.stopped_report();
            }
        }
    }
    let invalid = engine.invalid_reasons();
    if !invalid.is_empty() {
        let report = engine.report(
            "inconclusive",
            Some("baseline_invalid".to_string()),
            json!({ "candidates": Value::Null, "invalid_trials": invalid, "unresolved_dependencies": unresolved }),
        );
        job.finish(JobStatus::Done, report.clone(), None).await;
        return report;
    }
    let (first_fail, second_fail) = match (&baseline[0], &baseline[1]) {
        (TrialOutcome::Fail(first), TrialOutcome::Fail(second)) => (first, second),
        _ => {
            let report = engine.report(
                "inconclusive",
                Some("full_set_does_not_fail".to_string()),
                json!({ "candidates": Value::Null, "unresolved_dependencies": unresolved }),
            );
            job.finish(JobStatus::Done, report.clone(), None).await;
            return report;
        }
    };
    if first_fail != second_fail {
        let report = engine.report(
            "inconclusive",
            Some("unstable_failure_identity".to_string()),
            json!({
                "candidates": Value::Null,
                "baseline_failures": [first_fail, second_fail],
                "unresolved_dependencies": unresolved,
            }),
        );
        job.finish(JobStatus::Done, report.clone(), None).await;
        return report;
    }
    engine.baseline_signature = Some(first_fail.clone());
    if baseline[2] != TrialOutcome::Pass || baseline[3] != TrialOutcome::Pass {
        let report = engine.report(
            "inconclusive",
            Some("empty_set_does_not_pass".to_string()),
            json!({ "candidates": Value::Null, "unresolved_dependencies": unresolved }),
        );
        job.finish(JobStatus::Done, report.clone(), None).await;
        return report;
    }

    // Reduction: keep the budget needed to verify what is left.
    let reserve = (plugins.len() + 2).min(budget / 3);
    let reduce_limit = budget.saturating_sub(reserve);
    let mut current = full.clone();
    let mut chunks = 2usize;

    'reduce: while current.len() >= 2 && engine.trials.len() < reduce_limit {
        let groups = split(&current, chunks);
        let mut reduced = false;

        for group in &groups {
            let candidate = engine.closure(group);
            if candidate == current || engine.cache.contains_key(&candidate) {
                continue;
            }
            match engine.trial("reduce_subset", &candidate).await {
                Some(TrialOutcome::Fail(_)) => {
                    current = candidate;
                    chunks = 2;
                    reduced = true;
                    break;
                }
                Some(_) => {}
                None => break 'reduce,
            }
        }
        if reduced {
            continue;
        }

        for group in &groups {
            let complement: BTreeSet<String> = current.difference(group).cloned().collect();
            let candidate = engine.closure(&complement);
            if candidate == current || engine.cache.contains_key(&candidate) {
                continue;
            }
            match engine.trial("reduce_complement", &candidate).await {
                Some(TrialOutcome::Fail(_)) => {
                    current = candidate;
                    chunks = 2;
                    reduced = true;
                    break;
                }
                Some(_) => {}
                None => break 'reduce,
            }
        }
        if reduced {
            continue;
        }

        if chunks >= current.len() {
            break;
        }
        chunks = (chunks * 2).min(current.len());
    }

    if let Some(reason) = engine.stopped {
        let report = engine.stopped_report();
        let status = if reason == "cancelled" {
            JobStatus::Cancelled
        } else {
            JobStatus::Done
        };
        job.finish(status, report, None).await;
        return engine.stopped_report();
    }

    // Verification: remove each plugin once more in a fresh instance.
    let mut removals: Vec<Value> = Vec::new();
    loop {
        let mut changed = false;
        for plugin in current.clone() {
            let without: BTreeSet<String> = current
                .iter()
                .filter(|name| **name != plugin)
                .cloned()
                .collect();
            let candidate = engine.closure(&without);
            if candidate == current {
                removals.push(json!({
                    "plugin": plugin,
                    "outcome": "required_dependency",
                }));
                continue;
            }
            match engine.trial("verify_removal", &candidate).await {
                Some(TrialOutcome::Pass) => removals.push(json!({
                    "plugin": plugin,
                    "outcome": "pass",
                })),
                Some(TrialOutcome::Fail(_)) => {
                    removals.push(json!({
                        "plugin": plugin,
                        "outcome": "fail",
                    }));
                    current = candidate;
                    changed = true;
                    break;
                }
                Some(TrialOutcome::Invalid(reason)) => {
                    let report = engine.report(
                        "inconclusive",
                        Some("verification_invalid".to_string()),
                        json!({
                            "candidates": current.iter().cloned().collect::<Vec<_>>(),
                            "invalid_trials": [reason],
                            "unresolved_dependencies": unresolved,
                        }),
                    );
                    job.finish(JobStatus::Done, report.clone(), None).await;
                    return report;
                }
                None => {
                    let report = engine.stopped_report();
                    let status = if engine.stopped == Some("cancelled") {
                        JobStatus::Cancelled
                    } else {
                        JobStatus::Done
                    };
                    job.finish(status, report, None).await;
                    return engine.stopped_report();
                }
            }
        }
        if !changed {
            break;
        }
    }

    // The final set must still fail in a fresh instance.
    match engine.trial("verify_final", &current).await {
        Some(TrialOutcome::Fail(_)) => {}
        Some(other) => {
            let report = engine.report(
                "inconclusive",
                Some("verification_failed".to_string()),
                json!({
                    "candidates": current.iter().cloned().collect::<Vec<_>>(),
                    "final_trial": other.as_str(),
                    "unresolved_dependencies": unresolved,
                }),
            );
            job.finish(JobStatus::Done, report.clone(), None).await;
            return report;
        }
        None => {
            let report = engine.stopped_report();
            let status = if engine.stopped == Some("cancelled") {
                JobStatus::Cancelled
            } else {
                JobStatus::Done
            };
            job.finish(status, report, None).await;
            return engine.stopped_report();
        }
    }

    // Report how each candidate behaves on its own.
    let mut single_results = serde_json::Map::new();
    let mut warnings = Vec::new();
    for plugin in &current {
        let single: BTreeSet<String> = BTreeSet::from([plugin.clone()]);
        let candidate = engine.closure(&single);
        match engine.trial("single", &candidate).await {
            Some(outcome) => {
                single_results.insert(plugin.clone(), json!(outcome.as_str()));
            }
            None => {
                single_results.insert(plugin.clone(), json!("unknown"));
                warnings.push(format!(
                    "single-plugin result for '{plugin}' was not measured ({})",
                    engine.stopped.unwrap_or("stopped")
                ));
                break;
            }
        }
    }

    let details: Vec<Value> = current
        .iter()
        .filter_map(|name| {
            plugins
                .iter()
                .find(|plugin| plugin.name == *name)
                .map(|plugin| {
                    json!({
                        "name": plugin.name,
                        "dir": plugin.dir,
                        "module": plugin.module_name(),
                        "dependencies": plugin.dependencies,
                    })
                })
        })
        .collect();

    let report = engine.report(
        "candidate",
        None,
        json!({
            "candidates": current.iter().cloned().collect::<Vec<_>>(),
            "candidate_details": details,
            "removal_verification": removals,
            "single_results": single_results,
            "unresolved_dependencies": unresolved,
            "warnings": warnings,
        }),
    );
    job.finish(JobStatus::Done, report.clone(), None).await;
    report
}

/// Runs each trial in a fresh sandbox with only the named plugins enabled.
pub struct SandboxTrialRunner {
    pub spec: SandboxSpec,
    /// The resolved inputs that were confirmed for this search. Trials only
    /// enable subsets of this plugin list.
    pub resolved: ResolvedInput,
    pub steps: Vec<Step>,
    pub timeout: Duration,
    /// Cancellation signal of the owning job, if any.
    pub cancel: Option<watch::Receiver<bool>>,
    /// Set when the configuration cannot be filtered into trials.
    pub not_filterable: AtomicBool,
    pub not_filterable_reason: AsyncMutex<Option<String>>,
}

const LOAD_ERRORS_LUA: &str = r#"
local errors = vim.g.nvim_mcp_debug_load_errors or {}
if #errors > 0 then
    local parts = {}
    for _, entry in ipairs(errors) do
        table.insert(parts, tostring(entry.name) .. ": " .. tostring(entry.error))
    end
    return { error = { code = "plugin_load_failed", message = table.concat(parts, "; ") } }
end
return { data = { errors = {} } }
"#;

async fn cancelled(cancel: &Option<watch::Receiver<bool>>) -> bool {
    match cancel {
        Some(rx) => {
            let mut rx = rx.clone();
            if *rx.borrow() {
                return true;
            }
            let _ = rx.wait_for(|value| *value).await;
            true
        }
        None => std::future::pending().await,
    }
}

impl SandboxTrialRunner {
    pub fn new(
        spec: SandboxSpec,
        resolved: ResolvedInput,
        steps: Vec<Step>,
        timeout: Duration,
    ) -> Self {
        Self {
            spec,
            resolved,
            steps,
            timeout,
            cancel: None,
            not_filterable: AtomicBool::new(false),
            not_filterable_reason: AsyncMutex::new(None),
        }
    }

    pub fn with_cancel(mut self, cancel: watch::Receiver<bool>) -> Self {
        self.cancel = Some(cancel);
        self
    }

    pub fn mark_not_filterable(&self, reason: impl Into<String>) {
        self.not_filterable.store(true, Ordering::SeqCst);
        if let Ok(mut slot) = self.not_filterable_reason.try_lock() {
            *slot = Some(reason.into());
        }
    }

    fn is_cancelled(&self) -> bool {
        self.cancel.as_ref().is_some_and(|rx| *rx.borrow())
    }
}

#[async_trait]
impl TrialRunner for SandboxTrialRunner {
    async fn run(&self, enabled: &[String]) -> TrialOutcome {
        if self.is_cancelled() {
            return TrialOutcome::Invalid("cancelled".to_string());
        }
        if self.not_filterable.load(Ordering::SeqCst) {
            let reason = self
                .not_filterable_reason
                .lock()
                .await
                .clone()
                .unwrap_or_else(|| "configuration cannot be filtered into trials".to_string());
            return TrialOutcome::Invalid(reason);
        }
        let options = LaunchOptions {
            enabled_plugins: self
                .spec
                .plugins
                .iter()
                .filter(|plugin| enabled.contains(&plugin.name))
                .cloned()
                .collect(),
            ..Default::default()
        };
        let create = Sandbox::create_resolved("bisect-trial", &self.spec, &self.resolved, &options);
        tokio::pin!(create);
        let mut sandbox = tokio::select! {
            result = &mut create => match result {
                Ok(sandbox) => sandbox,
                Err(e) => {
                    if e.stage == "plan" {
                        self.mark_not_filterable(e.message.clone());
                    }
                    return TrialOutcome::Invalid(format!("experiment did not start: {e}"));
                }
            },
            _ = cancelled(&self.cancel) => {
                return TrialOutcome::Invalid("cancelled".to_string());
            }
        };

        if let Ok(result) = sandbox
            .eval(LOAD_ERRORS_LUA, &json!({}), self.timeout)
            .await
            && let Some(error) = result.get("error")
        {
            let message = error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("plugin load failed")
                .to_string();
            let _ = sandbox.destroy().await;
            return TrialOutcome::Invalid(format!("plugin load failed: {message}"));
        }

        let report = tokio::select! {
            report = run_steps(&sandbox, &self.steps, self.timeout) => Some(report),
            _ = cancelled(&self.cancel) => None,
        };
        let Some(report) = report else {
            let _ = sandbox.destroy().await;
            return TrialOutcome::Invalid("cancelled".to_string());
        };
        let cleanup = sandbox.destroy().await;
        if !cleanup.ok() {
            return TrialOutcome::Invalid(format!("trial cleanup failed: {}", json!(cleanup)));
        }
        match report.verdict() {
            Verdict::Pass => TrialOutcome::Pass,
            Verdict::Fail(signature) => TrialOutcome::Fail(signature),
            Verdict::Invalid(reason) => TrialOutcome::Invalid(reason),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plugin(name: &str, dependencies: &[&str]) -> PluginSpec {
        PluginSpec {
            name: name.to_string(),
            dir: std::path::PathBuf::from(format!("/plugins/{name}")),
            module: None,
            dependencies: dependencies.iter().map(|d| d.to_string()).collect(),
            source: crate::server::debug::sandbox::PluginSource::Copy,
        }
    }

    /// Fails exactly when every named plugin is enabled.
    struct ConflictRunner {
        required: Vec<String>,
        calls: AtomicU64,
        /// Flip the outcome of every other call to simulate a flaky baseline.
        flaky: bool,
    }

    #[async_trait]
    impl TrialRunner for ConflictRunner {
        async fn run(&self, enabled: &[String]) -> TrialOutcome {
            let call = self.calls.fetch_add(1, Ordering::SeqCst);
            let fails = self.required.iter().all(|name| enabled.contains(name));
            if self.flaky && call % 2 == 1 {
                return if fails {
                    TrialOutcome::Pass
                } else {
                    TrialOutcome::Fail("assertion failed".to_string())
                };
            }
            if fails {
                TrialOutcome::Fail("assertion failed".to_string())
            } else {
                TrialOutcome::Pass
            }
        }
    }

    struct CancelRaceRunner {
        required: Vec<String>,
        calls: AtomicU64,
        cancel_at: Option<(Arc<BisectJob>, u64)>,
    }

    #[async_trait]
    impl TrialRunner for CancelRaceRunner {
        async fn run(&self, enabled: &[String]) -> TrialOutcome {
            let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            if let Some((job, cancel_at)) = &self.cancel_at
                && call == *cancel_at
            {
                job.cancel();
            }
            if self.required.iter().all(|name| enabled.contains(name)) {
                TrialOutcome::Fail("assertion failed".to_string())
            } else {
                TrialOutcome::Pass
            }
        }
    }

    #[tokio::test]
    async fn test_cancellation_during_trial_and_at_completion() {
        let plugins = vec![plugin("a", &[]), plugin("b", &[])];
        let job = BisectJob::new("race".to_string(), 32, 0);
        let baseline_runner = CancelRaceRunner {
            required: vec!["a".to_string(), "b".to_string()],
            calls: AtomicU64::new(0),
            cancel_at: None,
        };
        let baseline = run_bisect(&baseline_runner, &plugins, 32, job.as_ref()).await;
        let total_calls = baseline_runner.calls.load(Ordering::SeqCst);
        assert!(total_calls >= 2);

        // Cancel while a trial is running: it completes, then the next trial
        // observes cancellation instead of starting another sandbox.
        let active_job = BisectJob::new("race-active".to_string(), 32, 0);
        let active_runner = CancelRaceRunner {
            required: vec!["a".to_string(), "b".to_string()],
            calls: AtomicU64::new(0),
            cancel_at: Some((Arc::clone(&active_job), 1)),
        };
        let active = run_bisect(&active_runner, &plugins, 32, active_job.as_ref()).await;
        assert_eq!(active["status"], json!("cancelled"), "{active}");
        assert_eq!(active["trials_run"], json!(1));
        assert!(active_job.is_finished());

        // Cancel during the final trial: completion is still reported
        // consistently, the job finishes and no additional trial starts.
        let last_job = BisectJob::new("race-last".to_string(), 32, 0);
        let last_runner = CancelRaceRunner {
            required: vec!["a".to_string(), "b".to_string()],
            calls: AtomicU64::new(0),
            cancel_at: Some((Arc::clone(&last_job), total_calls)),
        };
        let completed = run_bisect(&last_runner, &plugins, 32, last_job.as_ref()).await;
        assert_eq!(
            last_runner.calls.load(Ordering::SeqCst),
            total_calls,
            "cancellation at completion must not start another trial"
        );
        assert_eq!(completed["status"], baseline["status"], "{completed}");
        assert_eq!(
            completed["candidates"], baseline["candidates"],
            "{completed}"
        );
        assert!(last_job.is_finished());
        let snapshot = last_job.snapshot().await;
        assert_eq!(snapshot["status"], json!("done"), "{snapshot}");
    }

    struct AlwaysInvalid;

    #[async_trait]
    impl TrialRunner for AlwaysInvalid {
        async fn run(&self, _enabled: &[String]) -> TrialOutcome {
            TrialOutcome::Invalid("experiment did not start".to_string())
        }
    }

    fn set(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    #[test]
    fn test_dependency_closure_adds_transitive_dependencies() {
        let plugins = vec![plugin("a", &["b"]), plugin("b", &["c"]), plugin("c", &[])];
        let (closure, missing) = dependency_closure(&plugins, &set(&["a"]));
        assert_eq!(closure, set(&["a", "b", "c"]));
        assert!(missing.is_empty());

        let (closure, missing) = dependency_closure(&plugins, &set(&["a", "ghost"]));
        assert_eq!(closure, set(&["a", "b", "c"]));
        assert_eq!(missing, vec!["ghost".to_string()]);
    }

    #[test]
    fn test_dependency_closure_terminates_on_cycles() {
        let plugins = vec![plugin("a", &["b"]), plugin("b", &["a"])];
        let (closure, _) = dependency_closure(&plugins, &set(&["a"]));
        assert_eq!(closure, set(&["a", "b"]));
    }

    #[test]
    fn test_split_covers_every_item_once() {
        let items = set(&["a", "b", "c", "d", "e"]);
        for chunks in 1..=5 {
            let groups = split(&items, chunks);
            let joined: BTreeSet<String> = groups.iter().flat_map(|g| g.iter().cloned()).collect();
            assert_eq!(joined, items);
            assert_eq!(groups.iter().map(|g| g.len()).sum::<usize>(), 5);
            assert!(groups.iter().all(|g| !g.is_empty()));
        }
    }

    #[tokio::test]
    async fn test_pairwise_conflict_keeps_combination_and_reports_singles() {
        let plugins = vec![plugin("a", &[]), plugin("b", &[]), plugin("c", &[])];
        let runner = ConflictRunner {
            required: vec!["a".to_string(), "b".to_string()],
            calls: AtomicU64::new(0),
            flaky: false,
        };
        let job = BisectJob::new("job".to_string(), 32, 0);
        let report = run_bisect(&runner, &plugins, 32, &job).await;

        assert_eq!(report["status"], json!("candidate"));
        assert_eq!(report["candidates"], json!(["a", "b"]));
        assert_eq!(report["single_results"]["a"], json!("pass"));
        assert_eq!(report["single_results"]["b"], json!("pass"));
        assert!(report["trials_run"].as_u64().unwrap() <= 32);
        let verification = report["removal_verification"].as_array().unwrap();
        assert_eq!(verification.len(), 2);
        assert!(
            verification
                .iter()
                .all(|entry| entry["outcome"] == json!("pass"))
        );
        assert!(job.is_finished());
    }

    #[tokio::test]
    async fn test_single_plugin_failure_is_reduced_to_that_plugin() {
        let plugins = vec![plugin("a", &[]), plugin("b", &[]), plugin("c", &[])];
        let runner = ConflictRunner {
            required: vec!["c".to_string()],
            calls: AtomicU64::new(0),
            flaky: false,
        };
        let job = BisectJob::new("job".to_string(), 32, 0);
        let report = run_bisect(&runner, &plugins, 32, &job).await;
        assert_eq!(report["status"], json!("candidate"));
        assert_eq!(report["candidates"], json!(["c"]));
        assert_eq!(report["single_results"]["c"], json!("fail"));
    }

    #[tokio::test]
    async fn test_dependency_stays_in_the_candidate_set() {
        // `a` alone fails, but it depends on `d`, which must stay enabled.
        let plugins = vec![plugin("a", &["d"]), plugin("b", &[]), plugin("d", &[])];
        let runner = ConflictRunner {
            required: vec!["a".to_string()],
            calls: AtomicU64::new(0),
            flaky: false,
        };
        let job = BisectJob::new("job".to_string(), 32, 0);
        let report = run_bisect(&runner, &plugins, 32, &job).await;
        assert_eq!(report["status"], json!("candidate"));
        assert_eq!(report["candidates"], json!(["a", "d"]));
        let verification = report["removal_verification"].as_array().unwrap();
        let dependency = verification
            .iter()
            .find(|entry| entry["plugin"] == json!("d"))
            .unwrap();
        assert_eq!(dependency["outcome"], json!("required_dependency"));
    }

    #[tokio::test]
    async fn test_unstable_baseline_is_inconclusive() {
        let plugins = vec![plugin("a", &[]), plugin("b", &[])];
        let runner = ConflictRunner {
            required: vec!["a".to_string(), "b".to_string()],
            calls: AtomicU64::new(0),
            flaky: true,
        };
        let job = BisectJob::new("job".to_string(), 32, 0);
        let report = run_bisect(&runner, &plugins, 32, &job).await;
        assert_eq!(report["status"], json!("inconclusive"));
        assert_eq!(report["reason"], json!("full_set_does_not_fail"));
        assert!(report["candidates"].is_null());
    }

    #[tokio::test]
    async fn test_invalid_baseline_is_inconclusive() {
        let plugins = vec![plugin("a", &[])];
        let job = BisectJob::new("job".to_string(), 32, 0);
        let report = run_bisect(&AlwaysInvalid, &plugins, 32, &job).await;
        assert_eq!(report["status"], json!("inconclusive"));
        assert_eq!(report["reason"], json!("baseline_invalid"));
        assert!(!report["invalid_trials"].as_array().unwrap().is_empty());
    }

    #[tokio::test]
    async fn test_budget_exhaustion_reports_tested_sets() {
        let plugins = vec![
            plugin("a", &[]),
            plugin("b", &[]),
            plugin("c", &[]),
            plugin("d", &[]),
        ];
        let runner = ConflictRunner {
            required: vec!["a".to_string(), "b".to_string(), "c".to_string()],
            calls: AtomicU64::new(0),
            flaky: false,
        };
        let job = BisectJob::new("job".to_string(), 6, 0);
        let report = run_bisect(&runner, &plugins, 6, &job).await;
        assert_eq!(report["status"], json!("inconclusive"));
        assert_eq!(report["reason"], json!("budget_exhausted"));
        assert_eq!(report["trials_run"], json!(6));
        assert!(!report["tested_sets"].as_array().unwrap().is_empty());
    }

    #[tokio::test]
    async fn test_cancellation_stops_the_search() {
        let plugins = vec![plugin("a", &[]), plugin("b", &[]), plugin("c", &[])];
        let runner = ConflictRunner {
            required: vec!["a".to_string(), "b".to_string()],
            calls: AtomicU64::new(0),
            flaky: false,
        };
        let job = BisectJob::new("job".to_string(), 32, 0);
        job.cancel();
        let report = run_bisect(&runner, &plugins, 32, &job).await;
        assert_eq!(report["status"], json!("cancelled"));
        assert_eq!(report["trials_run"], json!(0));
        assert!(job.is_finished());
    }
    struct ChangingFailureRunner {
        calls: AtomicU64,
        unstable_baseline: bool,
    }

    #[async_trait]
    impl TrialRunner for ChangingFailureRunner {
        async fn run(&self, enabled: &[String]) -> TrialOutcome {
            let call = self.calls.fetch_add(1, Ordering::SeqCst);
            if self.unstable_baseline {
                return TrialOutcome::Fail(format!("assertion-{}", call % 2));
            }
            if call < 2 {
                return TrialOutcome::Fail("assertion-a".to_string());
            }
            if enabled.is_empty() {
                return TrialOutcome::Pass;
            }
            TrialOutcome::Fail("assertion-b".to_string())
        }
    }

    #[tokio::test]
    async fn test_unstable_baseline_failure_identity_is_inconclusive() {
        let plugins = vec![plugin("a", &[]), plugin("b", &[])];
        let runner = ChangingFailureRunner {
            calls: AtomicU64::new(0),
            unstable_baseline: true,
        };
        let job = BisectJob::new("job".to_string(), 32, 0);
        let report = run_bisect(&runner, &plugins, 32, &job).await;
        assert_eq!(report["status"], json!("inconclusive"));
        assert_eq!(report["reason"], json!("unstable_failure_identity"));
    }

    #[tokio::test]
    async fn test_different_failure_assertion_is_not_accepted_as_the_same_fault() {
        let plugins = vec![plugin("a", &[]), plugin("b", &[])];
        let runner = ChangingFailureRunner {
            calls: AtomicU64::new(0),
            unstable_baseline: false,
        };
        let job = BisectJob::new("job".to_string(), 32, 0);
        let report = run_bisect(&runner, &plugins, 32, &job).await;
        assert_eq!(report["status"], json!("inconclusive"), "{report}");
        let trials = report["trials"].as_array().unwrap();
        assert!(
            trials.iter().any(|trial| {
                trial["outcome"] == json!("invalid")
                    && trial["reason"]
                        .as_str()
                        .is_some_and(|reason| reason.contains("different assertion"))
            }),
            "{report}"
        );
    }
}
