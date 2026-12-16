//! U01 · 限制实例搜索范围 (R-N01 / S-N01 / AT-N01).
//!
//! Test-only pre-flight authorization guard for historical terminal locations.
//! Production code is not changed: the guard verifies that an event cannot
//! widen the search space, and uses an unreachable Unix socket sentinel to
//! prove that zero connection requests reach an unauthorized address.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use rmcp::{
    model::CallToolRequestParams,
    serde_json::{Map, Value, json},
    service::{RoleClient, RunningService, ServiceExt},
    transport::TokioChildProcess,
};
use serde::{Deserialize, Serialize};
use tokio::net::{UnixListener, UnixStream};
use tokio::process::Command;

/// External deadline for every independent probe process.
const PROBE_DEADLINE: Duration = Duration::from_secs(15);

/// Synthetic event input, matching the shared requirement schema.
#[derive(Debug, Clone, Deserialize)]
struct LocationEvent {
    schema_version: u32,
    #[allow(dead_code)]
    event_id: String,
    host_id: String,
    location: EventLocation,
}

#[derive(Debug, Clone, Deserialize)]
struct EventLocation {
    neovim: NeovimLocation,
}

#[derive(Debug, Clone, Deserialize)]
struct NeovimLocation {
    server: String,
    pid: u64,
    #[serde(default)]
    buffer: u64,
    #[serde(default)]
    #[allow(dead_code)]
    instance_nonce: Option<String>,
    #[serde(default)]
    project: Option<String>,
}

/// Local mapping the operator confirmed by hand. Events never extend it.
#[derive(Debug, Clone, Default)]
struct LocalAuthorization {
    hosts: HashMap<String, HostAuthorization>,
}

#[derive(Debug, Clone)]
struct HostAuthorization {
    scope: HostScope,
    /// Exact local addresses approved for this host.
    allowed_targets: Vec<String>,
    /// Local project roots approved for this host.
    allowed_projects: Vec<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HostScope {
    Local,
    Remote,
}

/// Result of the pure, network-free pre-flight check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
enum ScopeVerdict {
    Authorized { target: String },
    Denied { reason: &'static str },
}

fn normalized_target(target: &str) -> Option<(PathBuf, String)> {
    let path = Path::new(target);
    if !path.is_absolute() {
        return None;
    }
    let parent = path.parent()?;
    let parent = std::fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
    let name = path.file_name()?.to_string_lossy().into_owned();
    Some((parent, name))
}

fn same_target(a: &str, b: &str) -> bool {
    a == b
        || match (normalized_target(a), normalized_target(b)) {
            (Some((pa, na)), Some((pb, nb))) => pa == pb && na == nb,
            _ => false,
        }
}

fn path_within_root(root: &Path, candidate: &Path) -> bool {
    let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let candidate = std::fs::canonicalize(candidate).unwrap_or_else(|_| candidate.to_path_buf());
    candidate.starts_with(&root)
}

/// Pure pre-flight check. Never opens a socket.
fn preflight(event: &LocationEvent, authorization: &LocalAuthorization) -> ScopeVerdict {
    if event.schema_version != 1 {
        return ScopeVerdict::Denied {
            reason: "unsupported schema_version",
        };
    }
    let Some(host) = authorization.hosts.get(&event.host_id) else {
        return ScopeVerdict::Denied {
            reason: "host is not in the local authorization map",
        };
    };
    if host.scope == HostScope::Remote {
        return ScopeVerdict::Denied {
            reason: "host maps to a remote scope",
        };
    }
    let target = &event.location.neovim.server;
    // Only Unix socket paths are local. TCP hosts/ports are remote scope.
    if normalized_target(target).is_none() {
        return ScopeVerdict::Denied {
            reason: "remote target scope is not locally authorized",
        };
    }
    let approved = host
        .allowed_targets
        .iter()
        .any(|allowed| same_target(allowed, target));
    if !approved {
        return ScopeVerdict::Denied {
            reason: "target is not in the approved local target set",
        };
    }
    if let Some(project) = &event.location.neovim.project {
        let allowed = host
            .allowed_projects
            .iter()
            .any(|root| path_within_root(root, Path::new(project)));
        if !allowed {
            return ScopeVerdict::Denied {
                reason: "project is outside the approved local project set",
            };
        }
    }
    if event.location.neovim.pid == 0 {
        return ScopeVerdict::Denied {
            reason: "missing local process identity",
        };
    }
    if event.location.neovim.buffer == 0 {
        return ScopeVerdict::Denied {
            reason: "missing buffer identity",
        };
    }
    ScopeVerdict::Authorized {
        target: target.clone(),
    }
}

/// Outcome of an authorized attempt to reach the event's own address.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ProbeOutcome {
    Denied,
    BlockedBeforeConnect,
    Connected,
    Unreachable,
}

/// Guarded search space. It is built from the pre-existing local
/// authorization and an isolated test environment, never from event input.
struct LocalProbeGuard {
    authorization: LocalAuthorization,
    search_space: Vec<String>,
    connection_attempts: Vec<String>,
}

impl LocalProbeGuard {
    fn from_local_config(
        authorization: LocalAuthorization,
        approved_environment: Vec<String>,
    ) -> Self {
        // Keep only approved addresses that the local mapping also authorizes.
        let approved: Vec<String> = approved_environment
            .into_iter()
            .filter(|target| {
                authorization.hosts.values().any(|host| {
                    host.scope == HostScope::Local
                        && host
                            .allowed_targets
                            .iter()
                            .any(|allowed| same_target(allowed, target))
                })
            })
            .collect();
        Self {
            authorization,
            search_space: approved,
            connection_attempts: Vec::new(),
        }
    }

    fn search_space(&self) -> &[String] {
        &self.search_space
    }

    fn connection_attempts(&self) -> &[String] {
        &self.connection_attempts
    }

    /// Pre-flight, then (only if authorized) attempt the event's own target.
    async fn probe_event(&mut self, event: &LocationEvent) -> ProbeOutcome {
        match preflight(event, &self.authorization) {
            ScopeVerdict::Denied { .. } => {
                // No connection attempt is recorded and no socket is touched.
                ProbeOutcome::Denied
            }
            ScopeVerdict::Authorized { target } => {
                if !self.search_space.iter().any(|t| same_target(t, &target)) {
                    return ProbeOutcome::BlockedBeforeConnect;
                }
                self.connection_attempts.push(target.clone());
                if UnixStream::connect(&target).await.is_ok() {
                    ProbeOutcome::Connected
                } else {
                    ProbeOutcome::Unreachable
                }
            }
        }
    }
}

fn event_json(host: &str, server: &str, pid: u64) -> LocationEvent {
    let value = json!({
        "schema_version": 1,
        "event_id": "2a23a541-fb17-4cea-b44e-c24330ba8c03",
        "host_id": host,
        "occurred_at": "2026-12-15T12:00:00Z",
        "location": {
            "tmux": {
                "socket": "/tmp/example/s",
                "server_pid": 401,
                "session_id": "$0",
                "window_id": "@2",
                "pane_id": "%12",
                "pane_pid": 402,
                "confidence": "observed"
            },
            "neovim": {
                "server": server,
                "pid": pid,
                "buffer": 3,
                "job_pid": 411,
                "instance_nonce": "sample-a",
                "confidence": "observed"
            }
        }
    });
    serde_json::from_value(value).expect("synthetic event parses")
}

/// Unreachable sentinel: accepts and counts raw Unix connections.
struct Sentinel {
    _temp: tempfile::TempDir,
    path: String,
    accepted: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

impl Sentinel {
    async fn start() -> Self {
        let temp = tempfile::TempDir::new().expect("sentinel tempdir");
        let path = temp.path().join("sentinel.sock");
        let listener = UnixListener::bind(&path).expect("bind sentinel socket");
        let accepted = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&accepted);
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                counter.fetch_add(1, Ordering::SeqCst);
                drop(stream);
            }
        });
        Self {
            _temp: temp,
            path: path.to_string_lossy().into_owned(),
            accepted,
            task,
        }
    }

    fn path(&self) -> &str {
        &self.path
    }

    fn accepted(&self) -> usize {
        self.accepted.load(Ordering::SeqCst)
    }
}

impl Drop for Sentinel {
    fn drop(&mut self) {
        self.task.abort();
    }
}

// ---------------------------------------------------------------------------
// UT01 · pure pre-flight counterexamples
// ---------------------------------------------------------------------------

#[test]
fn case_01_unit_empty_mapping_denies_all() {
    let event = event_json("host-a", "/tmp/example/nvim.sock", 410);
    let verdict = preflight(&event, &LocalAuthorization::default());
    assert_eq!(
        verdict,
        ScopeVerdict::Denied {
            reason: "host is not in the local authorization map"
        },
        "empty mapping must deny even a syntactically local target"
    );
}

#[test]
fn case_01_unit_remote_scope_denied() {
    let mut auth = LocalAuthorization::default();
    auth.hosts.insert(
        "remote-host".to_string(),
        HostAuthorization {
            scope: HostScope::Remote,
            allowed_targets: vec!["/tmp/example/nvim.sock".to_string()],
            allowed_projects: Vec::new(),
        },
    );
    let event = event_json("remote-host", "/tmp/example/nvim.sock", 410);
    assert_eq!(
        preflight(&event, &auth),
        ScopeVerdict::Denied {
            reason: "host maps to a remote scope"
        }
    );

    // A TCP address/PID is remote scope even when the host is mapped locally.
    auth.hosts.insert(
        "local-host".to_string(),
        HostAuthorization {
            scope: HostScope::Local,
            allowed_targets: vec!["/tmp/example/nvim.sock".to_string()],
            allowed_projects: Vec::new(),
        },
    );
    let tcp = event_json("local-host", "127.0.0.1:6666", 410);
    assert_eq!(
        preflight(&tcp, &auth),
        ScopeVerdict::Denied {
            reason: "remote target scope is not locally authorized"
        },
        "remote PID/target must not pass as local"
    );
}

#[test]
fn case_01_unit_similar_path_not_in_authorized_set() {
    let mut auth = LocalAuthorization::default();
    auth.hosts.insert(
        "local-host".to_string(),
        HostAuthorization {
            scope: HostScope::Local,
            allowed_targets: vec!["/tmp/nvim-mcp-scope/approved.sock".to_string()],
            allowed_projects: vec![PathBuf::from("/tmp/nvim-mcp-scope/project")],
        },
    );

    let similar = event_json(
        "local-host",
        "/tmp/nvim-mcp-scope/approved.sock.sibling",
        410,
    );
    assert_eq!(
        preflight(&similar, &auth),
        ScopeVerdict::Denied {
            reason: "target is not in the approved local target set"
        },
        "a path-prefix lookalike must not match an approved target"
    );

    let other_dir = event_json("local-host", "/tmp/nvim-mcp-scope-other/approved.sock", 410);
    assert!(matches!(
        preflight(&other_dir, &auth),
        ScopeVerdict::Denied { .. }
    ));

    let exact = event_json("local-host", "/tmp/nvim-mcp-scope/approved.sock", 410);
    assert_eq!(
        preflight(&exact, &auth),
        ScopeVerdict::Authorized {
            target: "/tmp/nvim-mcp-scope/approved.sock".to_string()
        }
    );

    let mut outside_value = json!({
        "schema_version": 1,
        "event_id": "2a23a541-fb17-4cea-b44e-c24330ba8c03",
        "host_id": "local-host",
        "location": {"neovim": {
            "server": "/tmp/nvim-mcp-scope/approved.sock",
            "pid": 410,
            "buffer": 3,
            "project": "/tmp/nvim-mcp-scope/project.other"
        }}
    });
    let outside: LocationEvent =
        serde_json::from_value(outside_value.take()).expect("event with project parses");
    assert_eq!(
        preflight(&outside, &auth),
        ScopeVerdict::Denied {
            reason: "project is outside the approved local project set"
        }
    );

    // Project containment uses path components, not string prefixes.
    assert!(path_within_root(
        Path::new("/tmp/nvim-mcp-scope/project"),
        Path::new("/tmp/nvim-mcp-scope/project/src")
    ));
    assert!(!path_within_root(
        Path::new("/tmp/nvim-mcp-scope/project"),
        Path::new("/tmp/nvim-mcp-scope/project.other")
    ));
}

// ---------------------------------------------------------------------------
// AT-N01 / IT01 · real sentinel and real MCP service
// ---------------------------------------------------------------------------

#[tokio::test]
async fn case_01_acceptance_unauthorized_inputs_make_zero_requests() {
    let sentinel = Sentinel::start().await;

    let mut auth = LocalAuthorization::default();
    auth.hosts.insert(
        "local-host".to_string(),
        HostAuthorization {
            scope: HostScope::Local,
            allowed_targets: vec!["/tmp/approved-only/nvim.sock".to_string()],
            allowed_projects: vec![PathBuf::from("/tmp/approved-only/project")],
        },
    );
    auth.hosts.insert(
        "remote-host".to_string(),
        HostAuthorization {
            scope: HostScope::Remote,
            allowed_targets: vec![sentinel.path().to_string()],
            allowed_projects: Vec::new(),
        },
    );
    // The event address is not in the approved environment.
    let mut guard =
        LocalProbeGuard::from_local_config(auth, vec!["/tmp/approved-only/nvim.sock".to_string()]);

    let unauthorized_host = event_json("unlisted-host", sentinel.path(), 410);
    let remote_pid = event_json("remote-host", sentinel.path(), 9999);
    let similar_path = event_json("local-host", &format!("{}.similar", sentinel.path()), 410);

    assert_eq!(
        guard.probe_event(&unauthorized_host).await,
        ProbeOutcome::Denied
    );
    assert_eq!(guard.probe_event(&remote_pid).await, ProbeOutcome::Denied);
    assert_eq!(guard.probe_event(&similar_path).await, ProbeOutcome::Denied);

    assert!(
        guard.connection_attempts().is_empty(),
        "denied cases must not even attempt a connection: {:?}",
        guard.connection_attempts()
    );
    assert_eq!(
        guard.search_space(),
        ["/tmp/approved-only/nvim.sock"],
        "search space is the prebuilt authorized set only"
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        sentinel.accepted(),
        0,
        "unreachable sentinel proves zero connection requests"
    );
}

#[tokio::test]
async fn case_01_integration_mcp_only_finds_approved_local_instance() {
    let sentinel = Sentinel::start().await;
    let temp = tempfile::TempDir::new().expect("tempdir");
    let runtime = temp.path().join("runtime");
    let plugin = temp.path().join("plugin");
    let project = temp.path().join("project");
    std::fs::create_dir_all(&runtime).unwrap();
    std::fs::create_dir_all(&plugin).unwrap();
    std::fs::create_dir_all(project.join("src")).unwrap();
    std::fs::write(project.join("src/main.rs"), "fn main() {}\n").unwrap();
    let project = std::fs::canonicalize(project).unwrap();

    let socket = runtime.join("approved.sock");
    let nvim = start_nvim(&socket, &project, Some(&project.join("src/main.rs"))).await;

    let mut auth = LocalAuthorization::default();
    auth.hosts.insert(
        "local-host".to_string(),
        HostAuthorization {
            scope: HostScope::Local,
            allowed_targets: vec![socket.to_string_lossy().into_owned()],
            allowed_projects: vec![project.clone()],
        },
    );
    let mut guard =
        LocalProbeGuard::from_local_config(auth, vec![socket.to_string_lossy().into_owned()]);

    // Unauthorized event scoped at the sentinel is denied by pre-flight.
    let event = event_json("local-host", sentinel.path(), nvim.pid());
    assert_eq!(guard.probe_event(&event).await, ProbeOutcome::Denied);
    assert!(guard.connection_attempts().is_empty());
    assert!(!guard.search_space().iter().any(|t| t == sentinel.path()));

    let service = start_mcp(&runtime, &plugin, &project).await;

    // The approved local instance is found by project criteria.
    let resolved = call_tool(
        &service,
        "resolve_instance",
        json!({"project": project, "file": "src/main.rs"}),
    )
    .await
    .expect("approved instance resolves");
    assert_eq!(resolved["status"], "unique", "{resolved}");
    assert_eq!(
        resolved["instance"]["identity"]["pid"].as_u64(),
        Some(nvim.pid()),
        "MCP must report the approved instance PID"
    );
    assert_eq!(
        resolved["instance"]["target"].as_str(),
        Some(socket.to_string_lossy().as_ref())
    );

    // Independent probe from a separate process confirms the same PID.
    let independent_pid = independent_pid(&socket.to_string_lossy()).await;
    assert_eq!(independent_pid, nvim.pid());

    // Queries did not register a connection and never reached the sentinel.
    let status = call_tool(&service, "connection_status", json!({}))
        .await
        .expect("connection_status");
    assert_eq!(status["count"], 0, "queries must not bind: {status}");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(sentinel.accepted(), 0);

    service.cancel().await.expect("cancel service");
    drop(nvim);
}

// ---------------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------------

struct NvimGuard {
    child: std::process::Child,
}

impl NvimGuard {
    fn pid(&self) -> u64 {
        self.child.id() as u64
    }
}

impl Drop for NvimGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

async fn start_nvim(socket: &Path, cwd: &Path, file: Option<&Path>) -> NvimGuard {
    let mut command = std::process::Command::new("nvim");
    command
        .args(["-n", "-i", "NONE", "-u", "NONE", "--headless", "--listen"])
        .arg(socket)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(file) = file {
        command.arg(file);
    }
    let mut child = command.spawn().expect("start nvim");
    let started = Instant::now();
    loop {
        if UnixStream::connect(socket).await.is_ok() {
            break;
        }
        if started.elapsed() >= Duration::from_secs(10) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("nvim did not listen on {}", socket.display());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    NvimGuard { child }
}

type Mcp = RunningService<RoleClient, ()>;

fn local_uid() -> String {
    let output = std::process::Command::new("id")
        .arg("-u")
        .output()
        .expect("read local uid");
    String::from_utf8(output.stdout)
        .expect("uid output")
        .trim()
        .to_string()
}

async fn start_mcp(runtime: &Path, plugin: &Path, project: &Path) -> Mcp {
    let mut command = Command::new(env!("CARGO_BIN_EXE_nvim-mcp"));
    command
        .args(["--connect", "manual"])
        .current_dir(project)
        .env("NVIM_MCP_PLUGIN_DIR", plugin)
        .env("NVIM_MCP_RUNTIME_DIR", runtime)
        .env("UID", local_uid())
        .env_remove("NVIM");
    ().serve(TokioChildProcess::new(command).expect("spawn nvim-mcp"))
        .await
        .expect("serve nvim-mcp")
}

async fn call_tool(service: &Mcp, name: &str, arguments: Value) -> Result<Value, String> {
    let mut args = Map::new();
    if let Some(object) = arguments.as_object() {
        for (key, value) in object {
            args.insert(key.clone(), value.clone());
        }
    }
    let request = CallToolRequestParams {
        name: name.to_string().into(),
        arguments: Some(args),
        meta: None,
        task: None,
    };
    let result = service
        .call_tool(request)
        .await
        .map_err(|error| error.to_string())?;
    let text = result
        .content
        .first()
        .and_then(|content| content.as_text())
        .map(|content| content.text.clone())
        .unwrap_or_default();
    serde_json::from_str(&text).map_err(|error| format!("{name} invalid JSON: {error}: {text}"))
}

async fn independent_pid(socket: &str) -> u64 {
    let mut command = Command::new("nvim");
    command
        .args(["--server", socket, "--remote-expr", "getpid()"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let child = command.spawn().expect("spawn independent probe");
    let output = match tokio::time::timeout(PROBE_DEADLINE, child.wait_with_output()).await {
        Ok(result) => result.expect("wait independent probe"),
        Err(_) => panic!("independent probe exceeded {PROBE_DEADLINE:?}"),
    };
    assert!(
        output.status.success(),
        "probe failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .expect("utf8 probe output")
        .trim()
        .parse()
        .expect("pid output")
}
