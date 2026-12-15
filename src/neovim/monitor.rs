//! Observation of Neovim instances over time (R2, R6).
//!
//! The pure [`InstanceMonitor`] state machine turns successive probe rounds
//! into change events. [`probe_round`] performs one bounded read-only round;
//! the CLI watch loop and the MCP auto-recovery path share both pieces.
//!
//! Rounds are monotonic: a late result from an older round is discarded, and
//! a cancelled monitor emits nothing. A timed-out instance is never reported
//! as departed; only a confirmed-dead channel is.

use std::collections::{BTreeMap, HashSet};
use std::time::{Duration, Instant};

use futures::stream::{self, StreamExt};
use serde::Serialize;
use tracing::debug;

use crate::neovim::{
    InstanceIdentity,
    discovery::{
        self, Candidate, DiscoveredInstance, DiscoveryOptions, DiscoverySource, connect_candidate,
        is_sandbox_target, project_matches, resolve_project_root,
    },
    probe_identity,
};

/// How long a single target probe may take during a watch round.
pub const DEFAULT_WATCH_TIMEOUT: Duration = Duration::from_secs(2);
/// How long one whole watch round may take.
pub const DEFAULT_WATCH_BUDGET: Duration = Duration::from_secs(5);
/// How many candidates one round probes at once.
pub const DEFAULT_WATCH_CONCURRENCY: usize = 8;
/// Default pause between watch rounds.
pub const DEFAULT_WATCH_INTERVAL: Duration = Duration::from_secs(1);

/// Options for one watch round.
#[derive(Debug, Clone)]
pub struct MonitorOptions {
    /// Report only instances in the current project (known instances are
    /// always tracked so context changes remain visible).
    pub all_projects: bool,
    pub project_root: Option<String>,
    pub per_target_timeout: Duration,
    pub budget: Duration,
    pub max_concurrent: usize,
}

impl Default for MonitorOptions {
    fn default() -> Self {
        Self {
            all_projects: false,
            project_root: None,
            per_target_timeout: DEFAULT_WATCH_TIMEOUT,
            budget: DEFAULT_WATCH_BUDGET,
            max_concurrent: DEFAULT_WATCH_CONCURRENCY,
        }
    }
}

/// Liveness of one instance in the latest round.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotStatus {
    Alive,
    /// The channel timed out; the instance may recover.
    Unresponsive,
}

/// One instance as seen by a round or a snapshot event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InstanceSnapshot {
    pub key: String,
    pub target: String,
    pub source: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_root: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub status: SnapshotStatus,
}

impl InstanceSnapshot {
    fn context(&self) -> InstanceContext {
        InstanceContext {
            target: self.target.clone(),
            cwd: self.cwd.clone(),
            project_root: self.project_root.clone(),
        }
    }
}

/// The parts of a snapshot that can change without the identity changing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InstanceContext {
    pub target: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_root: Option<String>,
}

/// Why an instance left the observed set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DepartReason {
    /// The channel is confirmed dead and no verified instance took its place.
    Gone,
    /// A different process now answers at the departed address.
    Replaced,
}

/// A change observed between rounds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum MonitorEvent {
    Snapshot {
        instances: Vec<InstanceSnapshot>,
        warnings: Vec<String>,
        complete: bool,
    },
    Appeared {
        instance: InstanceSnapshot,
    },
    Departed {
        key: String,
        id: String,
        pid: Option<u64>,
        target: String,
        reason: DepartReason,
    },
    ContextChanged {
        key: String,
        pid: Option<u64>,
        before: InstanceContext,
        after: InstanceContext,
    },
    Recovered {
        key: String,
        pid: Option<u64>,
        target: String,
    },
}

/// One probe result for an address.
#[derive(Debug, Clone)]
pub enum ProbeState {
    Alive {
        identity: InstanceIdentity,
        project_root: Option<String>,
    },
    /// The bounded probe timed out; the instance may still be alive.
    Unresponsive,
    /// The channel failed; the instance is gone or the address was reused.
    Gone,
    /// An address that must never be reported (for example a debug sandbox).
    Ignored,
}

/// One probed address. `known_key` is set when the address came from the
/// monitor's previously observed set.
#[derive(Debug, Clone)]
pub struct ProbeObservation {
    pub target: String,
    pub source: DiscoverySource,
    pub known_key: Option<String>,
    pub state: ProbeState,
}

/// The result of one bounded observation round.
#[derive(Debug, Clone)]
pub struct MonitorRound {
    pub seq: u64,
    pub instances: Vec<InstanceSnapshot>,
    /// Known keys whose channel is confirmed dead.
    pub gone: Vec<String>,
    /// Known keys that timed out.
    pub unresponsive: Vec<String>,
    pub warnings: Vec<String>,
    pub complete: bool,
}

impl MonitorRound {
    fn empty(seq: u64) -> Self {
        Self {
            seq,
            instances: Vec::new(),
            gone: Vec::new(),
            unresponsive: Vec::new(),
            warnings: Vec::new(),
            complete: true,
        }
    }
}

/// Identity key shared with the recorded set: local identity is the PID, an
/// unknown identity falls back to the address.
fn identity_key(identity: &InstanceIdentity, target: &str) -> String {
    match identity.pid {
        Some(pid) => format!("{:?}:{pid}", identity.scope),
        None => format!("target:{target}"),
    }
}

/// Pure observation state machine.
#[derive(Debug, Default)]
pub struct InstanceMonitor {
    known: BTreeMap<String, InstanceSnapshot>,
    next_seq: u64,
    last_applied: Option<u64>,
    started: bool,
    cancelled: bool,
}

impl InstanceMonitor {
    pub fn new() -> Self {
        Self::default()
    }

    /// Allocate the sequence number for the next round.
    pub fn next_seq(&mut self) -> u64 {
        self.next_seq += 1;
        self.next_seq
    }

    /// Stop this monitor; later rounds are discarded.
    pub fn cancel(&mut self) {
        self.cancelled = true;
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled
    }

    /// Known addresses (primary first) paired with their identity keys, so
    /// the next round can distinguish gone from unresponsive.
    pub fn probe_targets(&self) -> Vec<(String, String)> {
        let mut targets = Vec::new();
        for (key, snapshot) in &self.known {
            targets.push((snapshot.target.clone(), key.clone()));
            for alias in &snapshot.aliases {
                targets.push((alias.clone(), key.clone()));
            }
        }
        targets
    }

    pub fn snapshot(&self) -> Vec<InstanceSnapshot> {
        self.known.values().cloned().collect()
    }

    /// Apply a round and return the changes it introduced.
    pub fn apply(&mut self, round: MonitorRound) -> Vec<MonitorEvent> {
        if self.cancelled {
            return Vec::new();
        }
        if self.last_applied.is_some_and(|last| round.seq <= last) {
            debug!(
                seq = round.seq,
                "Discarding a stale or duplicate monitor round"
            );
            return Vec::new();
        }
        self.last_applied = Some(round.seq);

        if !self.started {
            self.started = true;
            self.known = round
                .instances
                .iter()
                .map(|instance| (instance.key.clone(), instance.clone()))
                .collect();
            return vec![MonitorEvent::Snapshot {
                instances: round.instances,
                warnings: round.warnings,
                complete: round.complete,
            }];
        }

        let current: BTreeMap<String, InstanceSnapshot> = round
            .instances
            .into_iter()
            .map(|instance| (instance.key.clone(), instance))
            .collect();
        let gone: HashSet<String> = round.gone.iter().cloned().collect();
        let replaced_targets: HashSet<String> = current
            .values()
            .map(|instance| instance.target.clone())
            .collect();
        let mut events = Vec::new();

        for (key, previous) in &self.known {
            let Some(now) = current.get(key) else {
                continue;
            };
            if previous.status == SnapshotStatus::Unresponsive
                && now.status == SnapshotStatus::Alive
            {
                events.push(MonitorEvent::Recovered {
                    key: key.clone(),
                    pid: now.pid,
                    target: now.target.clone(),
                });
            }
            if previous.context() != now.context() {
                events.push(MonitorEvent::ContextChanged {
                    key: key.clone(),
                    pid: now.pid,
                    before: previous.context(),
                    after: now.context(),
                });
            }
        }

        for key in &round.gone {
            if let Some(previous) = self.known.remove(key) {
                let reason = if previous
                    .aliases
                    .iter()
                    .chain(std::iter::once(&previous.target))
                    .any(|target| replaced_targets.contains(target))
                {
                    DepartReason::Replaced
                } else {
                    DepartReason::Gone
                };
                events.push(MonitorEvent::Departed {
                    key: key.clone(),
                    id: identity_id(&previous),
                    pid: previous.pid,
                    target: previous.target,
                    reason,
                });
            }
        }

        for key in &round.unresponsive {
            if let Some(previous) = self.known.get_mut(key)
                && !gone.contains(key)
            {
                previous.status = SnapshotStatus::Unresponsive;
            }
        }

        for (key, instance) in current {
            match self.known.entry(key) {
                std::collections::btree_map::Entry::Occupied(mut entry) => {
                    entry.insert(instance);
                }
                std::collections::btree_map::Entry::Vacant(entry) => {
                    events.push(MonitorEvent::Appeared {
                        instance: instance.clone(),
                    });
                    entry.insert(instance);
                }
            }
        }

        events
    }
}

fn identity_id(instance: &InstanceSnapshot) -> String {
    instance.key.clone()
}

/// Exponential backoff with a hard cap, driven by an explicit attempt count so
/// the clock stays under the caller's control.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Backoff {
    pub base: Duration,
    pub cap: Duration,
}

impl Backoff {
    pub fn new(base: Duration, cap: Duration) -> Self {
        Self { base, cap }
    }

    /// Delay before the given zero-based attempt.
    pub fn delay_for(&self, attempt: u32) -> Duration {
        let multiplier = 1u32.checked_shl(attempt.min(20)).unwrap_or(u32::MAX);
        self.base.saturating_mul(multiplier).min(self.cap)
    }
}

/// Choose the address of the same instance from a fresh discovery report.
///
/// Only a verified identity match is accepted; a different PID at the old
/// address is never inherited.
pub fn pick_recovery_target(
    expected: &InstanceIdentity,
    discovered: &[DiscoveredInstance],
) -> Option<String> {
    discovered
        .iter()
        .find(|instance| expected.is_same_instance(&instance.identity))
        .map(|instance| instance.target.clone())
}

/// Probe one address with a bounded read-only identity call.
async fn probe_target(
    target: &str,
    source: DiscoverySource,
    known_key: Option<String>,
    timeout: Duration,
) -> ProbeObservation {
    let scope = discovery::scope_for(target);
    let result = tokio::time::timeout(timeout, async {
        let client = connect_candidate(target).await?;
        let identity = probe_identity(client.as_ref(), scope, timeout).await;
        let _ = client.disconnect().await;
        identity
    })
    .await;

    let state = match result {
        Ok(Ok(identity)) => {
            if is_sandbox_target(target) || identity.pid.is_some_and(discovery::sandbox_process) {
                ProbeState::Ignored
            } else {
                let project_root = identity.cwd.as_deref().map(resolve_project_root);
                ProbeState::Alive {
                    identity,
                    project_root,
                }
            }
        }
        Ok(Err(crate::neovim::NeovimError::Timeout(_))) => ProbeState::Unresponsive,
        Ok(Err(_)) => ProbeState::Gone,
        Err(_) => ProbeState::Unresponsive,
    };
    ProbeObservation {
        target: target.to_string(),
        source,
        known_key,
        state,
    }
}

/// Run one bounded observation round over the known addresses plus every
/// discoverable candidate. No connection is registered and no state is
/// mutated.
pub async fn probe_round(
    seq: u64,
    known: &[(String, String)],
    options: &MonitorOptions,
) -> MonitorRound {
    let (candidates, mut warnings) = discovery::candidate_targets(&DiscoveryOptions {
        explicit: Vec::new(),
        ..Default::default()
    });

    let mut probes: Vec<(String, DiscoverySource, Option<String>)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for (target, key) in known {
        if seen.insert(target.clone()) {
            probes.push((target.clone(), DiscoverySource::Explicit, Some(key.clone())));
        }
    }
    for Candidate { target, source } in candidates {
        if seen.insert(target.clone()) {
            probes.push((target, source, None));
        }
    }

    if probes.is_empty() {
        return MonitorRound {
            warnings,
            ..MonitorRound::empty(seq)
        };
    }

    let deadline = Instant::now() + options.budget;
    let mut complete = true;
    let observations: Vec<(ProbeObservation, bool)> =
        stream::iter(probes.into_iter().map(|(target, source, known_key)| {
            let per_target = options.per_target_timeout;
            async move {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return None;
                }
                let effective = per_target.min(remaining);
                let observation = probe_target(&target, source, known_key, effective).await;
                // A probe cut short by the round budget leaves the round
                // incomplete rather than declaring anything gone.
                let cut_short = Instant::now() >= deadline;
                Some((observation, cut_short))
            }
        }))
        .buffer_unordered(options.max_concurrent.max(1))
        .filter_map(|item| async move { item })
        .collect()
        .await;

    let mut instances: BTreeMap<String, InstanceSnapshot> = BTreeMap::new();
    let mut gone = Vec::new();
    let mut unresponsive = Vec::new();
    for (observation, cut_short) in observations {
        if cut_short {
            complete = false;
        }
        match observation.state {
            ProbeState::Alive {
                identity,
                project_root,
            } => {
                if observation.known_key.is_none()
                    && !options.all_projects
                    && let Some(expected) = options.project_root.as_deref()
                    && !project_root
                        .as_deref()
                        .is_some_and(|root| project_matches(root, expected))
                {
                    continue;
                }
                let key = identity_key(&identity, &observation.target);
                let entry = instances
                    .entry(key.clone())
                    .or_insert_with(|| InstanceSnapshot {
                        key,
                        target: observation.target.clone(),
                        source: observation.source.as_str().to_string(),
                        aliases: Vec::new(),
                        pid: identity.pid,
                        cwd: identity.cwd.clone(),
                        project_root: project_root.clone(),
                        version: identity.version.clone(),
                        status: SnapshotStatus::Alive,
                    });
                if entry.target != observation.target
                    && !entry.aliases.contains(&observation.target)
                {
                    entry.aliases.push(observation.target.clone());
                }
            }
            ProbeState::Unresponsive => {
                if let Some(key) = observation.known_key {
                    unresponsive.push(key);
                }
            }
            ProbeState::Gone => {
                if let Some(key) = observation.known_key {
                    gone.push(key);
                }
            }
            ProbeState::Ignored => {}
        }
    }

    if !complete {
        warnings.push(
            "observation did not finish within its budget; some instances may be missing"
                .to_string(),
        );
    }

    MonitorRound {
        seq,
        instances: instances.into_values().collect(),
        gone,
        unresponsive,
        warnings,
        complete,
    }
}

/// A foreground watch session: one round plus the monitor state.
pub struct WatchRunner {
    pub monitor: InstanceMonitor,
    pub options: MonitorOptions,
}

impl WatchRunner {
    pub fn new(options: MonitorOptions) -> Self {
        Self {
            monitor: InstanceMonitor::new(),
            options,
        }
    }

    /// Run one round and return its events.
    pub async fn next_events(&mut self) -> Vec<MonitorEvent> {
        let seq = self.monitor.next_seq();
        let known = self.monitor.probe_targets();
        let round = probe_round(seq, &known, &self.options).await;
        self.monitor.apply(round)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::neovim::IdentityScope;

    fn identity(pid: u64, cwd: &str) -> InstanceIdentity {
        InstanceIdentity {
            scope: IdentityScope::Local,
            pid: Some(pid),
            cwd: Some(cwd.to_string()),
            servername: None,
            version: Some("0.10.0".to_string()),
        }
    }

    fn snapshot(pid: u64, target: &str, cwd: &str) -> InstanceSnapshot {
        InstanceSnapshot {
            key: format!("Local:{pid}"),
            target: target.to_string(),
            source: "native".to_string(),
            aliases: Vec::new(),
            pid: Some(pid),
            cwd: Some(cwd.to_string()),
            project_root: Some(cwd.to_string()),
            version: Some("0.10.0".to_string()),
            status: SnapshotStatus::Alive,
        }
    }

    fn round(seq: u64, instances: Vec<InstanceSnapshot>) -> MonitorRound {
        MonitorRound {
            seq,
            instances,
            gone: Vec::new(),
            unresponsive: Vec::new(),
            warnings: Vec::new(),
            complete: true,
        }
    }

    #[test]
    fn backoff_doubles_then_caps_and_resets() {
        let backoff = Backoff::new(Duration::from_millis(250), Duration::from_secs(5));
        let delays: Vec<u64> = (0..7)
            .map(|attempt| backoff.delay_for(attempt).as_millis() as u64)
            .collect();
        assert_eq!(delays, vec![250, 500, 1000, 2000, 4000, 5000, 5000]);
        assert_eq!(backoff.delay_for(0), Duration::from_millis(250));
    }

    #[test]
    fn first_round_is_a_snapshot_and_later_rounds_are_events() {
        let mut monitor = InstanceMonitor::new();
        let events = monitor.apply(round(1, vec![snapshot(7, "/tmp/a.sock", "/p")]));
        assert!(matches!(
            events.as_slice(),
            [MonitorEvent::Snapshot { instances, .. }] if instances.len() == 1
        ));
        let events = monitor.apply(round(2, vec![snapshot(7, "/tmp/a.sock", "/p")]));
        assert!(
            events.is_empty(),
            "an unchanged round emits nothing: {events:?}"
        );
    }

    #[test]
    fn duplicate_and_late_rounds_are_discarded() {
        let mut monitor = InstanceMonitor::new();
        monitor.apply(round(2, vec![snapshot(7, "/tmp/a.sock", "/p")]));
        let duplicate = monitor.apply(round(2, vec![snapshot(8, "/tmp/b.sock", "/p")]));
        assert!(duplicate.is_empty(), "duplicate seq must not apply");
        let late = monitor.apply(round(1, vec![snapshot(8, "/tmp/b.sock", "/p")]));
        assert!(late.is_empty(), "late seq must not apply");
        assert_eq!(monitor.snapshot().len(), 1);
        assert_eq!(monitor.snapshot()[0].pid, Some(7));
    }

    #[test]
    fn a_cancelled_monitor_emits_nothing() {
        let mut monitor = InstanceMonitor::new();
        monitor.apply(round(1, Vec::new()));
        monitor.cancel();
        let events = monitor.apply(round(2, vec![snapshot(7, "/tmp/a.sock", "/p")]));
        assert!(events.is_empty());
        assert!(monitor.is_cancelled());
    }

    #[test]
    fn unresponsive_keeps_state_and_recovery_is_reported() {
        let mut monitor = InstanceMonitor::new();
        monitor.apply(round(1, vec![snapshot(7, "/tmp/a.sock", "/p")]));

        let mut busy = MonitorRound::empty(2);
        busy.unresponsive.push("Local:7".to_string());
        let events = monitor.apply(busy);
        assert!(events.is_empty(), "a timeout must not emit a departure");
        assert_eq!(monitor.snapshot()[0].status, SnapshotStatus::Unresponsive);

        let events = monitor.apply(round(3, vec![snapshot(7, "/tmp/a.sock", "/p")]));
        assert!(matches!(
            events.as_slice(),
            [MonitorEvent::Recovered { pid: Some(7), .. }]
        ));
    }

    #[test]
    fn context_changes_are_reported_for_the_same_identity() {
        let mut monitor = InstanceMonitor::new();
        monitor.apply(round(1, vec![snapshot(7, "/tmp/a.sock", "/p")]));
        let events = monitor.apply(round(2, vec![snapshot(7, "/tmp/a.sock", "/q")]));
        match events.as_slice() {
            [MonitorEvent::ContextChanged { before, after, .. }] => {
                assert_eq!(before.project_root.as_deref(), Some("/p"));
                assert_eq!(after.project_root.as_deref(), Some("/q"));
            }
            other => panic!("expected a context change, got {other:?}"),
        }
    }

    #[test]
    fn new_and_departed_instances_are_reported() {
        let mut monitor = InstanceMonitor::new();
        monitor.apply(round(1, vec![snapshot(7, "/tmp/a.sock", "/p")]));

        let mut departed = round(2, vec![snapshot(8, "/tmp/b.sock", "/p")]);
        departed.gone.push("Local:7".to_string());
        let events = monitor.apply(departed);
        assert!(events.iter().any(|event| matches!(
            event,
            MonitorEvent::Departed { id, reason: DepartReason::Gone, .. } if id == "Local:7"
        )));
        assert!(events.iter().any(|event| matches!(
            event,
            MonitorEvent::Appeared { instance } if instance.pid == Some(8)
        )));
    }

    #[test]
    fn a_reused_address_departs_as_replaced() {
        let mut monitor = InstanceMonitor::new();
        monitor.apply(round(1, vec![snapshot(7, "/tmp/a.sock", "/p")]));
        // PID 8 now answers at the old address.
        let mut reused = round(2, vec![snapshot(8, "/tmp/a.sock", "/p")]);
        reused.gone.push("Local:7".to_string());
        let events = monitor.apply(reused);
        assert!(events.iter().any(|event| matches!(
            event,
            MonitorEvent::Departed {
                reason: DepartReason::Replaced,
                ..
            }
        )));
    }

    #[test]
    fn recovery_target_must_match_the_original_identity() {
        let expected = identity(7, "/p");
        let mut moved = DiscoveredInstance {
            target: "/tmp/moved.sock".to_string(),
            source: DiscoverySource::Native,
            aliases: Vec::new(),
            identity: identity(7, "/p"),
            project_root: Some("/p".to_string()),
        };
        assert_eq!(
            pick_recovery_target(&expected, &[moved.clone()]).as_deref(),
            Some("/tmp/moved.sock")
        );
        moved.identity = identity(9, "/p");
        assert_eq!(pick_recovery_target(&expected, &[moved]), None);
    }
}
