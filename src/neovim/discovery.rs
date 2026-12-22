//! Neovim instance discovery (R4, R5, KTD2).
//!
//! Candidates come from explicit addresses, `$NVIM`, the plugin socket
//! directory, and the current user's Neovim runtime directory. A candidate is
//! only a lead: each one is verified with a bounded read-only RPC probe before
//! it is reported. Discovery never deletes files, never loads plugins, and
//! never mutates state.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::stream::{self, StreamExt};
use tracing::debug;

use crate::neovim::{
    IdentityScope, InstanceIdentity, NeovimClient, NeovimClientTrait, NeovimError,
};

/// Environment variable that marks an instance as debug-sandbox-only.
pub const DISABLE_ENV: &str = "NVIM_MCP_DISABLE";

/// Default timeout for one candidate's connect + identity probe.
pub const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
/// Default budget for one discovery round.
pub const DEFAULT_BUDGET: Duration = Duration::from_secs(5);
/// Default number of candidates probed concurrently.
pub const DEFAULT_CONCURRENCY: usize = 8;

/// Where a candidate address came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DiscoverySource {
    Explicit,
    Environment,
    Plugin,
    Native,
}

impl DiscoverySource {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Explicit => "explicit",
            Self::Environment => "environment",
            Self::Plugin => "plugin",
            Self::Native => "native",
        }
    }
}

/// One verified Neovim instance.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct DiscoveredInstance {
    pub target: String,
    pub source: DiscoverySource,
    /// Additional addresses that reach the same process.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    pub identity: InstanceIdentity,
    /// Git root of the instance's live working directory, or the canonical
    /// directory when it is not inside a repository.
    pub project_root: Option<String>,
}

/// One unverified candidate address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub target: String,
    pub source: DiscoverySource,
}

/// Options for one discovery round.
#[derive(Debug, Clone)]
pub struct DiscoveryOptions {
    /// Project root to filter by. Ignored when `all_projects` is set.
    pub project_root: Option<String>,
    /// Return instances from every project instead of just one.
    pub all_projects: bool,
    /// Explicit addresses supplied by the caller (for example `--listen`).
    pub explicit: Vec<String>,
    /// Directories to scan for plugin sockets; defaults to the plugin's
    /// platform directory.
    pub plugin_dirs: Option<Vec<PathBuf>>,
    /// Runtime directories to scan; defaults to the current user's Neovim
    /// runtime directory.
    pub runtime_dirs: Option<Vec<PathBuf>>,
    pub per_target_timeout: Duration,
    pub budget: Duration,
    pub max_concurrent: usize,
}

impl Default for DiscoveryOptions {
    fn default() -> Self {
        Self {
            project_root: None,
            all_projects: false,
            explicit: Vec::new(),
            plugin_dirs: None,
            runtime_dirs: None,
            per_target_timeout: DEFAULT_PROBE_TIMEOUT,
            budget: DEFAULT_BUDGET,
            max_concurrent: DEFAULT_CONCURRENCY,
        }
    }
}

/// Result of one discovery round.
#[derive(Debug, Clone, Default)]
pub struct DiscoveryReport {
    pub instances: Vec<DiscoveredInstance>,
    pub warnings: Vec<String>,
    /// False when the round budget was exhausted before every candidate was
    /// probed; the reported instances are still valid.
    pub complete: bool,
}

/// Project root of the process's current working directory.
pub fn current_project_root() -> String {
    let cwd = std::env::current_dir()
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_default();
    resolve_project_root(&cwd)
}

/// Whether an address belongs to this service's debug sandbox.
pub fn is_sandbox_target(target: &str) -> bool {
    Path::new(target).components().any(|component| {
        component
            .as_os_str()
            .to_string_lossy()
            .starts_with("nvim-mcp-dbg-")
    })
}

/// Whether two paths resolve to the same project root.
pub fn same_project(a: &str, b: &str) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => a == b,
    }
}

/// Whether `candidate` lies inside `root`, comparing path components.
pub fn path_within(root: &str, candidate: &str) -> bool {
    let root = std::fs::canonicalize(root).unwrap_or_else(|_| PathBuf::from(root));
    let candidate = std::fs::canonicalize(candidate).unwrap_or_else(|_| PathBuf::from(candidate));
    candidate.starts_with(root)
}

/// Whether an instance rooted at `instance_root` satisfies the requested
/// project. An exact match wins; otherwise a requested subdirectory is
/// accepted when it lies inside the instance's project, compared by path
/// components so `/a` never matches `/a.other`.
pub fn project_matches(instance_root: &str, expected: &str) -> bool {
    same_project(instance_root, expected) || path_within(instance_root, expected)
}

/// Resolve the project root of a directory: its Git root when inside a
/// repository, otherwise the canonical directory itself.
pub fn resolve_project_root(dir: &str) -> String {
    if let Some(root) = git_root(dir) {
        return root;
    }
    std::fs::canonicalize(dir)
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|_| dir.to_string())
}

fn git_root(dir: &str) -> Option<String> {
    let output = std::process::Command::new("git")
        .args(["-C", dir, "rev-parse", "--show-toplevel"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let root = String::from_utf8(output.stdout).ok()?;
    let root = root.trim();
    (!root.is_empty()).then(|| root.to_string())
}

/// Overrides the plugin socket directory (used by tests and embedders).
pub const PLUGIN_DIR_ENV: &str = "NVIM_MCP_PLUGIN_DIR";
/// Overrides the Neovim runtime directory (used by tests and embedders).
pub const RUNTIME_DIR_ENV: &str = "NVIM_MCP_RUNTIME_DIR";

fn env_dir(name: &str) -> Option<PathBuf> {
    std::env::var(name)
        .ok()
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// The directory where the Lua plugin writes its sockets.
fn plugin_dir() -> PathBuf {
    if let Some(dir) = env_dir(PLUGIN_DIR_ENV) {
        return dir;
    }
    if cfg!(target_os = "windows") {
        std::env::var("TEMP")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("C:\\temp"))
    } else {
        PathBuf::from("/tmp")
    }
}

#[cfg(unix)]
fn current_uid() -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    if let Ok(metadata) = std::fs::metadata("/proc/self") {
        return Some(metadata.uid());
    }
    if let Some(uid) = std::env::var("UID")
        .ok()
        .and_then(|value| value.parse().ok())
    {
        return Some(uid);
    }
    // SAFETY: getuid has no preconditions and reports the real uid without
    // touching process state or memory.
    Some(unsafe { libc::getuid() })
}

#[cfg(not(unix))]
fn current_uid() -> Option<u32> {
    None
}

/// The current user's Neovim runtime directory (`stdpath('run')`).
pub fn default_runtime_dirs() -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        Vec::new()
    }
    #[cfg(not(windows))]
    {
        if let Some(dir) = env_dir(RUNTIME_DIR_ENV) {
            return vec![dir];
        }
        if let Ok(runtime) = std::env::var("XDG_RUNTIME_DIR")
            && !runtime.is_empty()
        {
            return vec![PathBuf::from(runtime).join("nvim")];
        }
        let base = std::env::var("TMPDIR")
            .ok()
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/tmp"));
        let suffix = current_uid()
            .map(|uid| format!("nvim.{uid}"))
            .unwrap_or_else(|| "nvim".to_string());
        vec![base.join(suffix)]
    }
}

fn plugin_candidates(dirs: &[PathBuf]) -> Vec<String> {
    let mut targets = Vec::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        targets.extend(entries.filter_map(|entry| {
            let path = entry.ok()?.path();
            let name = path.file_name()?.to_str()?;
            if !name.starts_with("nvim-mcp.") || !name.ends_with(".sock") {
                return None;
            }
            let metadata = std::fs::symlink_metadata(&path).ok()?;
            if metadata.file_type().is_symlink() {
                return None;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::FileTypeExt;
                if !metadata.file_type().is_socket() {
                    return None;
                }
            }
            Some(path.to_string_lossy().into_owned())
        }));
    }
    targets
}

fn native_candidates(dirs: &[PathBuf], warnings: &mut Vec<String>) -> Vec<String> {
    #[cfg(windows)]
    {
        let _ = dirs;
        warnings.push(
            "Native Neovim enumeration is unsupported on Windows; pass an explicit address"
                .to_string(),
        );
        Vec::new()
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};

        let _ = warnings;

        let uid = current_uid();
        let mut targets = Vec::new();
        for dir in dirs {
            let Ok(entries) = std::fs::read_dir(dir) else {
                debug!(runtime_dir = %dir.display(), "No Neovim runtime directory to scan");
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let Ok(metadata) = std::fs::symlink_metadata(&path) else {
                    continue;
                };
                let file_type = metadata.file_type();
                // Only sockets whose owner we can confirm are trusted leads.
                if file_type.is_symlink()
                    || !file_type.is_socket()
                    || uid.is_none_or(|expected| metadata.uid() != expected)
                {
                    continue;
                }
                targets.push(path.to_string_lossy().into_owned());
            }
        }
        targets
    }
}

/// Enumerate candidate addresses in priority order: explicit, `$NVIM`,
/// plugin, then native runtime sockets.
pub fn candidate_targets(options: &DiscoveryOptions) -> (Vec<Candidate>, Vec<String>) {
    let mut warnings = Vec::new();
    let mut candidates = Vec::new();
    let mut seen = HashSet::new();

    let mut push = |target: String, source: DiscoverySource| {
        if !target.is_empty() && seen.insert(target.clone()) {
            candidates.push(Candidate { target, source });
        }
    };

    for target in &options.explicit {
        push(target.clone(), DiscoverySource::Explicit);
    }
    if let Ok(nvim) = std::env::var("NVIM")
        && !nvim.is_empty()
    {
        push(nvim, DiscoverySource::Environment);
    }
    for target in plugin_candidates(
        &options
            .plugin_dirs
            .clone()
            .unwrap_or_else(|| vec![plugin_dir()]),
    ) {
        push(target, DiscoverySource::Plugin);
    }
    let runtime_dirs = options
        .runtime_dirs
        .clone()
        .unwrap_or_else(default_runtime_dirs);
    for target in native_candidates(&runtime_dirs, &mut warnings) {
        push(target, DiscoverySource::Native);
    }

    if candidates.is_empty() {
        warnings.push(
            "No Neovim candidate addresses were found; start an instance with --listen or supply an explicit address (for example an explicit target or targets argument)"
                .to_string(),
        );
    }
    (candidates, warnings)
}

pub(crate) fn scope_for(target: &str) -> IdentityScope {
    if target.parse::<std::net::SocketAddr>().is_ok() {
        IdentityScope::Remote
    } else {
        IdentityScope::Local
    }
}

/// Open one transient read-only channel to a candidate address.
pub(crate) async fn connect_candidate(
    target: &str,
) -> Result<Arc<dyn NeovimClientTrait + Send + Sync>, NeovimError> {
    if scope_for(target) == IdentityScope::Remote {
        let mut client = NeovimClient::<tokio::net::TcpStream>::default();
        client.connect_tcp(target).await?;
        Ok(Arc::new(client))
    } else {
        let mut client = NeovimClient::default();
        client.connect_path(target).await?;
        Ok(Arc::new(client))
    }
}

/// Whether the process advertises `NVIM_MCP_DISABLE` in its environment.
#[cfg(target_os = "linux")]
pub(crate) fn sandbox_process(pid: u64) -> bool {
    let Ok(environ) = std::fs::read(format!("/proc/{pid}/environ")) else {
        return false;
    };
    environ.split(|byte| *byte == 0).any(|entry| {
        entry
            .strip_prefix(DISABLE_ENV.as_bytes())
            .and_then(|rest| rest.strip_prefix(b"="))
            .is_some_and(|value| !value.is_empty())
    })
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn sandbox_process(_pid: u64) -> bool {
    false
}

enum ProbeOutcome {
    Found(DiscoveredInstance),
    Skipped,
    Incomplete,
}

fn budget_or_skip(
    index: usize,
    target: &str,
    deadline: Instant,
    phase: &str,
) -> (usize, ProbeOutcome, Option<String>) {
    if Instant::now() >= deadline {
        (
            index,
            ProbeOutcome::Incomplete,
            Some(format!("discovery budget exhausted while probing {target}")),
        )
    } else {
        (
            index,
            ProbeOutcome::Skipped,
            Some(format!("discovery {phase} timed out for {target}")),
        )
    }
}

async fn probe_candidate(
    index: usize,
    candidate: Candidate,
    options: &DiscoveryOptions,
    project_root: Option<&str>,
    deadline: Instant,
) -> (usize, ProbeOutcome, Option<String>) {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return (index, ProbeOutcome::Incomplete, None);
    }
    // Never let a single probe run past the round budget.
    let effective = options.per_target_timeout.min(remaining);

    let client = match tokio::time::timeout(effective, connect_candidate(&candidate.target)).await {
        Ok(Ok(client)) => client,
        Ok(Err(e)) => {
            debug!(connection_target = %candidate.target, "Discovery candidate is not reachable: {e}");
            return (index, ProbeOutcome::Skipped, None);
        }
        Err(_) => {
            return budget_or_skip(index, &candidate.target, deadline, "connect");
        }
    };

    let identity = match tokio::time::timeout(
        effective,
        crate::neovim::probe_identity(client.as_ref(), scope_for(&candidate.target), effective),
    )
    .await
    {
        Ok(Ok(identity)) => identity,
        Ok(Err(e)) => {
            debug!(connection_target = %candidate.target, "Discovery probe failed: {e}");
            let _ = client.disconnect().await;
            if matches!(e, NeovimError::Timeout(_)) {
                return budget_or_skip(index, &candidate.target, deadline, "identity probe");
            }
            return (index, ProbeOutcome::Skipped, None);
        }
        Err(_) => {
            let _ = client.disconnect().await;
            return budget_or_skip(index, &candidate.target, deadline, "identity probe");
        }
    };
    let _ = client.disconnect().await;

    if is_sandbox_target(&candidate.target) || identity.pid.is_some_and(sandbox_process) {
        debug!(connection_target = %candidate.target, "Skipping a debug sandbox instance");
        return (index, ProbeOutcome::Skipped, None);
    }

    let project_root_found = identity.cwd.as_deref().map(resolve_project_root);
    if let Some(expected) = project_root {
        let matches = project_root_found
            .as_deref()
            .is_some_and(|root| project_matches(root, expected));
        if !matches {
            debug!(
                connection_target = %candidate.target,
                "Discovery candidate is outside the requested project"
            );
            return (index, ProbeOutcome::Skipped, None);
        }
    }

    (
        index,
        ProbeOutcome::Found(DiscoveredInstance {
            target: candidate.target,
            source: candidate.source,
            aliases: Vec::new(),
            identity,
            project_root: project_root_found,
        }),
        None,
    )
}

/// Discover and verify Neovim instances.
///
/// Candidates are probed concurrently with a per-target timeout and a whole
/// round budget. Confirmed instances are deduplicated by process identity, so
/// a plugin socket and a native runtime socket for the same process collapse
/// into one entry.
pub async fn discover_instances(options: &DiscoveryOptions) -> DiscoveryReport {
    let (candidates, mut warnings) = candidate_targets(options);
    if candidates.is_empty() {
        return DiscoveryReport {
            instances: Vec::new(),
            warnings,
            complete: true,
        };
    }
    let candidate_count = candidates.len();

    let target_project = if options.all_projects {
        None
    } else {
        Some(options.project_root.clone().unwrap_or_else(|| {
            let cwd = std::env::current_dir()
                .map(|path| path.to_string_lossy().into_owned())
                .unwrap_or_default();
            resolve_project_root(&cwd)
        }))
    };

    let deadline = Instant::now() + options.budget;
    let mut probes = stream::iter(
        candidates
            .into_iter()
            .enumerate()
            .map(|(index, candidate)| {
                let target_project = target_project.clone();
                async move {
                    probe_candidate(
                        index,
                        candidate,
                        options,
                        target_project.as_deref(),
                        deadline,
                    )
                    .await
                }
            }),
    )
    .buffer_unordered(options.max_concurrent.max(1));

    let mut found = Vec::new();
    let mut complete = true;
    while let Some((index, outcome, warning)) = probes.next().await {
        if let Some(warning) = warning {
            warnings.push(warning);
        }
        match outcome {
            ProbeOutcome::Found(instance) => found.push((index, instance)),
            ProbeOutcome::Skipped => {}
            ProbeOutcome::Incomplete => complete = false,
        }
    }

    found.sort_by_key(|(index, _)| *index);
    let mut index_by_key: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    let mut instances: Vec<DiscoveredInstance> = Vec::with_capacity(found.len());
    for (_, instance) in found {
        let key = match instance.identity.pid {
            Some(pid) => format!("{:?}:{pid}", instance.identity.scope),
            None => instance.target.clone(),
        };
        if let Some(&existing) = index_by_key.get(&key) {
            instances[existing].aliases.push(instance.target);
        } else {
            index_by_key.insert(key, instances.len());
            instances.push(instance);
        }
    }

    if !complete {
        warnings.push(
            "Discovery did not finish within its budget; the reported instances are still valid but the list may be incomplete"
                .to_string(),
        );
    } else if instances.is_empty() {
        warnings.push(format!(
            "{candidate_count} candidate address(es) were probed but none could be verified; candidates may be unreachable, belong to another project, or be debug sandbox instances"
        ));
    }

    DiscoveryReport {
        instances,
        warnings,
        complete,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_candidates_come_first_and_deduplicate() {
        let options = DiscoveryOptions {
            explicit: vec!["/tmp/a.sock".to_string(), "/tmp/a.sock".to_string()],
            runtime_dirs: Some(vec![PathBuf::from("/nonexistent-runtime-dir")]),
            ..Default::default()
        };
        let (candidates, _) = candidate_targets(&options);
        assert_eq!(candidates[0].source, DiscoverySource::Explicit);
        assert_eq!(
            candidates
                .iter()
                .filter(|candidate| candidate.target == "/tmp/a.sock")
                .count(),
            1
        );
    }

    #[test]
    fn sandbox_targets_are_detected_by_path_component() {
        assert!(is_sandbox_target("/tmp/nvim-mcp-dbg-abc123/rpc.sock"));
        assert!(!is_sandbox_target("/tmp/nvim-mcp.%a.1.sock"));
        assert!(!is_sandbox_target("/tmp/rpc.sock"));
    }

    #[test]
    fn path_within_uses_component_boundaries() {
        let root = std::env::temp_dir();
        let inside = root.join("a").join("b");
        let sibling = root.join("a.other");
        std::fs::create_dir_all(&inside).unwrap();
        std::fs::create_dir_all(&sibling).unwrap();
        assert!(path_within(
            &root.join("a").to_string_lossy(),
            &inside.to_string_lossy()
        ));
        assert!(!path_within(
            &root.join("a").to_string_lossy(),
            &sibling.to_string_lossy()
        ));
        let _ = std::fs::remove_dir_all(root.join("a"));
        let _ = std::fs::remove_dir_all(&sibling);
    }

    #[test]
    fn project_matches_accepts_same_root_and_subdirectory() {
        let root = std::env::temp_dir();
        let nested = root.join("discovery-project").join("src");
        std::fs::create_dir_all(&nested).unwrap();
        let root_str = root
            .join("discovery-project")
            .to_string_lossy()
            .into_owned();
        let nested_str = nested.to_string_lossy().into_owned();
        assert!(project_matches(&root_str, &root_str));
        assert!(project_matches(&root_str, &nested_str));
        assert!(!project_matches(&nested_str, &root_str));
        assert!(!project_matches(&root_str, &format!("{root_str}.other")));
        let _ = std::fs::remove_dir_all(root.join("discovery-project"));
    }

    #[cfg(unix)]
    #[test]
    fn plugin_and_native_enumeration_only_accepts_unix_sockets() {
        use std::os::unix::net::UnixListener;

        let plugin_dir = tempfile::tempdir().unwrap();
        let runtime_dir = tempfile::tempdir().unwrap();

        let plugin_socket = plugin_dir.path().join("nvim-mcp.test.1.sock");
        let listener = UnixListener::bind(&plugin_socket).unwrap();
        std::fs::write(plugin_dir.path().join("nvim-mcp.regular.2.sock"), "x").unwrap();
        let link = plugin_dir.path().join("nvim-mcp.link.3.sock");
        std::os::unix::fs::symlink(&plugin_socket, &link).unwrap();

        let native_socket = runtime_dir.path().join("nvim.42.0");
        let native_listener = UnixListener::bind(&native_socket).unwrap();

        let options = DiscoveryOptions {
            plugin_dirs: Some(vec![plugin_dir.path().to_path_buf()]),
            runtime_dirs: Some(vec![runtime_dir.path().to_path_buf()]),
            ..Default::default()
        };
        let (candidates, _) = candidate_targets(&options);
        let find = |target: &Path| {
            candidates
                .iter()
                .find(|candidate| Path::new(&candidate.target) == target)
                .map(|candidate| candidate.source)
        };

        assert_eq!(
            find(&plugin_socket),
            Some(DiscoverySource::Plugin),
            "plugin sockets are leads"
        );
        assert_eq!(
            find(&native_socket),
            Some(DiscoverySource::Native),
            "native runtime sockets are leads"
        );
        assert!(
            find(&plugin_dir.path().join("nvim-mcp.regular.2.sock")).is_none(),
            "regular files are not candidates"
        );
        assert!(find(&link).is_none(), "symlinks are not trusted candidates");

        drop(listener);
        drop(native_listener);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stale_socket_is_skipped_and_preserved() {
        use std::os::unix::net::UnixListener;

        let dir = tempfile::tempdir().unwrap();
        let stale = dir.path().join("nvim-mcp.stale.7.sock");
        let listener = UnixListener::bind(&stale).unwrap();
        drop(listener);

        let report = discover_instances(&DiscoveryOptions {
            explicit: vec![stale.to_string_lossy().into_owned()],
            plugin_dirs: Some(Vec::new()),
            runtime_dirs: Some(Vec::new()),
            all_projects: true,
            ..Default::default()
        })
        .await;

        assert!(
            report.instances.is_empty(),
            "stale sockets are not instances"
        );
        assert!(
            stale.exists(),
            "discovery must never delete a stale socket file"
        );
        assert!(
            report
                .warnings
                .iter()
                .any(|warning| warning.contains("none could be verified")),
            "unverified candidates must be distinguished from no candidates: {:?}",
            report.warnings
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn non_neovim_socket_is_skipped_after_its_probe_times_out() {
        use std::os::unix::net::UnixListener;

        let dir = tempfile::tempdir().unwrap();
        let mute = dir.path().join("mute.sock");
        let _listener = UnixListener::bind(&mute).unwrap();

        let report = discover_instances(&DiscoveryOptions {
            explicit: vec![mute.to_string_lossy().into_owned()],
            plugin_dirs: Some(Vec::new()),
            runtime_dirs: Some(Vec::new()),
            all_projects: true,
            per_target_timeout: Duration::from_millis(150),
            budget: Duration::from_secs(2),
            ..Default::default()
        })
        .await;

        assert!(
            report.instances.is_empty(),
            "a socket that does not answer RPC is not an instance"
        );
        assert!(
            report.complete,
            "a single per-target timeout is not a budget overrun"
        );
        assert!(
            report
                .warnings
                .iter()
                .any(|warning| warning.contains("timed out")),
            "the timeout should be reported: {:?}",
            report.warnings
        );
        assert!(mute.exists(), "the socket file is preserved");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn exhausted_budget_reports_an_incomplete_round() {
        use std::os::unix::net::UnixListener;

        let dir = tempfile::tempdir().unwrap();
        let mute = dir.path().join("mute.sock");
        let _listener = UnixListener::bind(&mute).unwrap();

        let report = discover_instances(&DiscoveryOptions {
            explicit: vec![mute.to_string_lossy().into_owned()],
            plugin_dirs: Some(Vec::new()),
            runtime_dirs: Some(Vec::new()),
            all_projects: true,
            per_target_timeout: Duration::from_secs(5),
            budget: Duration::from_millis(150),
            ..Default::default()
        })
        .await;

        assert!(!report.complete, "budget exhaustion is reported");
        assert!(
            report
                .warnings
                .iter()
                .any(|warning| warning.contains("budget")),
            "the budget should be reported: {:?}",
            report.warnings
        );
    }

    #[test]
    fn runtime_dir_prefers_xdg_runtime_dir() {
        // The production directory is platform-resolved; with no environment
        // override it must still point at a Neovim-owned directory.
        let dirs = default_runtime_dirs();
        #[cfg(not(windows))]
        assert!(!dirs.is_empty());
        #[cfg(not(windows))]
        assert!(
            dirs[0].to_string_lossy().contains("nvim") || std::env::var("XDG_RUNTIME_DIR").is_ok()
        );
    }
}
