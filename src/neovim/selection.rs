//! Selection of one Neovim instance from a discovery snapshot (R5, R7).
//!
//! Filtering is pure over [`InstanceFacts`]; the async resolver only adds the
//! read-only loaded-buffer probe needed by a file criterion. No connection is
//! registered: every probe channel is closed before the answer is returned.

use std::path::Path;

use serde::Serialize;
use tracing::debug;

use crate::neovim::{
    DiscoveryOptions, NeovimError,
    discovery::{
        DiscoveredInstance, connect_candidate, current_project_root, discover_instances,
        project_matches,
    },
};

/// What the caller knows about the instance it wants.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SelectionCriteria {
    pub pid: Option<u64>,
    /// Exact address, or one of the instance's aliases.
    pub target: Option<String>,
    /// Project root or a subdirectory of it.
    pub project: Option<String>,
    /// File that must be loaded in the instance.
    pub file: Option<String>,
}

impl SelectionCriteria {
    pub fn is_empty(&self) -> bool {
        self.pid.is_none() && self.target.is_none() && self.project.is_none() && self.file.is_none()
    }
}

/// A discovered instance plus the read-only facts collected for selection.
#[derive(Debug, Clone)]
pub struct InstanceFacts {
    pub instance: DiscoveredInstance,
    pub loaded_buffers: Vec<String>,
}

/// Serialized form shared by the CLI and MCP list interfaces.
#[derive(Debug, Clone, Serialize)]
pub struct InstanceSummary {
    pub target: String,
    pub source: &'static str,
    pub aliases: Vec<String>,
    pub pid: Option<u64>,
    pub cwd: Option<String>,
    pub project_root: Option<String>,
    pub servername: Option<String>,
    pub version: Option<String>,
}

impl InstanceSummary {
    fn from_instance(instance: &DiscoveredInstance) -> Self {
        Self {
            target: instance.target.clone(),
            source: instance.source.as_str(),
            aliases: instance.aliases.clone(),
            pid: instance.identity.pid,
            cwd: instance.identity.cwd.clone(),
            project_root: instance.project_root.clone(),
            servername: instance.identity.servername.clone(),
            version: instance.identity.version.clone(),
        }
    }
}

impl From<&DiscoveredInstance> for InstanceSummary {
    fn from(instance: &DiscoveredInstance) -> Self {
        Self::from_instance(instance)
    }
}

/// Machine-readable list shared by `instances list`, `list_instances` and the
/// `nvim-instances://` resource.
#[derive(Debug, Clone, Serialize)]
pub struct InstanceList {
    pub instances: Vec<InstanceSummary>,
    pub warnings: Vec<String>,
    pub complete: bool,
}

/// Outcome of matching criteria against discovered instances.
#[derive(Debug, Clone)]
pub enum SelectionResolution {
    Unique(InstanceFacts),
    Ambiguous(Vec<DiscoveredInstance>),
    NotFound { reason: String },
}

/// Result of one resolution round, with discovery diagnostics preserved.
#[derive(Debug, Clone)]
pub struct SelectionReport {
    pub resolution: SelectionResolution,
    pub warnings: Vec<String>,
    pub complete: bool,
}

/// Whether a loaded buffer path satisfies a file criterion.
///
/// A relative criterion matches on path-component suffix (`src/main.rs`
/// matches `/p/src/main.rs`) or on the bare file name when it has no
/// directory component. The file is never opened.
pub fn file_matches(buffer_name: &str, query: &str) -> bool {
    if buffer_name == query {
        return true;
    }
    let query = query.trim_start_matches("./");
    if query.contains('/') {
        buffer_name.ends_with(&format!("/{query}"))
    } else {
        Path::new(buffer_name)
            .file_name()
            .and_then(|name| name.to_str())
            == Some(query)
    }
}

fn facts_match(facts: &InstanceFacts, criteria: &SelectionCriteria) -> bool {
    let instance = &facts.instance;
    if let Some(pid) = criteria.pid
        && instance.identity.pid != Some(pid)
    {
        return false;
    }
    if let Some(target) = &criteria.target
        && instance.target != *target
        && !instance.aliases.iter().any(|alias| alias == target)
    {
        return false;
    }
    if let Some(project) = &criteria.project {
        let root = instance
            .project_root
            .as_deref()
            .or(instance.identity.cwd.as_deref());
        if !root.is_some_and(|root| project_matches(root, project)) {
            return false;
        }
    }
    if let Some(file) = &criteria.file
        && !facts
            .loaded_buffers
            .iter()
            .any(|buffer| file_matches(buffer, file))
    {
        return false;
    }
    true
}

/// Match criteria against already-collected facts.
pub fn match_facts(facts: &[InstanceFacts], criteria: &SelectionCriteria) -> SelectionResolution {
    let matches: Vec<&InstanceFacts> = facts
        .iter()
        .filter(|facts| facts_match(facts, criteria))
        .collect();
    match matches.len() {
        0 => SelectionResolution::NotFound {
            reason: describe(criteria),
        },
        1 => SelectionResolution::Unique(matches[0].clone()),
        _ => SelectionResolution::Ambiguous(
            matches
                .into_iter()
                .map(|facts| facts.instance.clone())
                .collect(),
        ),
    }
}

fn describe(criteria: &SelectionCriteria) -> String {
    let mut parts = Vec::new();
    if let Some(pid) = criteria.pid {
        parts.push(format!("pid={pid}"));
    }
    if let Some(target) = &criteria.target {
        parts.push(format!("target={target}"));
    }
    if let Some(project) = &criteria.project {
        parts.push(format!("project={project}"));
    }
    if let Some(file) = &criteria.file {
        parts.push(format!("file={file}"));
    }
    if parts.is_empty() {
        "no selection criteria were provided".to_string()
    } else {
        format!("no instance matched {}", parts.join(", "))
    }
}

/// Discovery options for a selection query.
///
/// An explicit address or PID already narrows the search, so it is not limited
/// to the current project; everything else defaults to the current project.
pub fn selection_options(criteria: &SelectionCriteria, all_projects: bool) -> DiscoveryOptions {
    let explicit_scope = criteria.target.is_some() || criteria.pid.is_some();
    let all_projects = all_projects || (explicit_scope && criteria.project.is_none());
    let project_root = if all_projects {
        None
    } else {
        Some(
            criteria
                .project
                .clone()
                .unwrap_or_else(current_project_root),
        )
    };
    let mut options = DiscoveryOptions {
        project_root,
        all_projects,
        ..Default::default()
    };
    if let Some(target) = &criteria.target {
        // A single explicit address is the whole search space.
        options.explicit = vec![target.clone()];
        options.plugin_dirs = Some(Vec::new());
        options.runtime_dirs = Some(Vec::new());
    }
    options
}

const LOADED_BUFFERS_LUA: &str = r#"
    local out = {}
    for _, buf in ipairs(vim.api.nvim_list_bufs()) do
        if vim.api.nvim_buf_is_loaded(buf) then
            local name = vim.api.nvim_buf_get_name(buf)
            if name ~= "" then table.insert(out, name) end
        end
    end
    return vim.json.encode(out)
"#;

async fn loaded_buffer_names(target: &str) -> Result<Vec<String>, NeovimError> {
    let client = connect_candidate(target).await?;
    let result = client
        .execute_lua_bounded(LOADED_BUFFERS_LUA, Vec::new(), SELECTION_PROBE_TIMEOUT)
        .await;
    let _ = client.disconnect().await;
    let value = result?;
    let raw = value
        .as_str()
        .ok_or_else(|| NeovimError::Api("Invalid loaded buffer format".to_string()))?;
    serde_json::from_str(raw)
        .map_err(|e| NeovimError::Api(format!("Failed to parse loaded buffers: {e}")))
}

/// Discover instances and resolve them against the criteria.
pub async fn resolve_instances(
    criteria: &SelectionCriteria,
    all_projects: bool,
) -> SelectionReport {
    let options = selection_options(criteria, all_projects);
    let report = discover_instances(&options).await;
    let mut warnings = report.warnings;

    let mut facts = Vec::with_capacity(report.instances.len());
    for instance in report.instances {
        let loaded_buffers = if criteria.file.is_some() {
            match loaded_buffer_names(&instance.target).await {
                Ok(names) => names,
                Err(error) => {
                    debug!(
                        connection_target = %instance.target,
                        "Could not read loaded buffers for selection: {error}"
                    );
                    warnings.push(format!(
                        "could not read loaded buffers from {}: {error}",
                        instance.target
                    ));
                    Vec::new()
                }
            }
        } else {
            Vec::new()
        };
        facts.push(InstanceFacts {
            instance,
            loaded_buffers,
        });
    }

    if !report.complete {
        warnings.push(
            "instance discovery did not finish within its budget; the result may be incomplete"
                .to_string(),
        );
    }

    SelectionReport {
        resolution: match_facts(&facts, criteria),
        warnings,
        complete: report.complete,
    }
}

/// List verified instances, optionally across every project, adding explicit
/// candidate addresses to the default discovery sources.
pub(crate) async fn list_instances_with_targets(
    all_projects: bool,
    targets: &[String],
) -> InstanceList {
    let report = discover_instances(&DiscoveryOptions {
        all_projects,
        explicit: targets.to_vec(),
        ..Default::default()
    })
    .await;
    InstanceList {
        instances: report
            .instances
            .iter()
            .map(InstanceSummary::from_instance)
            .collect(),
        warnings: report.warnings,
        complete: report.complete,
    }
}

/// List verified instances, optionally across every project.
pub async fn list_instances(all_projects: bool) -> InstanceList {
    list_instances_with_targets(all_projects, &[]).await
}

/// Loaded-buffer summary used by `inspect_instance`.
#[derive(Debug, Clone, Serialize)]
pub struct BufferSummary {
    pub total: usize,
    pub loaded: Vec<String>,
    pub truncated: bool,
}

const MAX_SUMMARY_BUFFERS: usize = 50;

impl From<Vec<String>> for BufferSummary {
    fn from(mut buffers: Vec<String>) -> Self {
        buffers.sort();
        let total = buffers.len();
        let truncated = total > MAX_SUMMARY_BUFFERS;
        buffers.truncate(MAX_SUMMARY_BUFFERS);
        Self {
            total,
            loaded: buffers,
            truncated,
        }
    }
}

/// Probe one target for its loaded buffers; returns an empty summary on error.
pub async fn buffer_summary(target: &str) -> (BufferSummary, Option<String>) {
    match loaded_buffer_names(target).await {
        Ok(names) => (BufferSummary::from(names), None),
        Err(error) => (
            BufferSummary::from(Vec::new()),
            Some(format!(
                "could not read loaded buffers from {target}: {error}"
            )),
        ),
    }
}

/// How long a selection probe may take end to end.
pub const SELECTION_PROBE_TIMEOUT: std::time::Duration =
    crate::neovim::discovery::DEFAULT_PROBE_TIMEOUT;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::neovim::discovery::DiscoverySource;
    use crate::neovim::{IdentityScope, InstanceIdentity};

    fn instance(target: &str, pid: u64, cwd: &str) -> DiscoveredInstance {
        DiscoveredInstance {
            target: target.to_string(),
            source: DiscoverySource::Plugin,
            aliases: Vec::new(),
            identity: InstanceIdentity {
                scope: IdentityScope::Local,
                pid: Some(pid),
                cwd: Some(cwd.to_string()),
                servername: None,
                version: None,
            },
            project_root: Some(cwd.to_string()),
        }
    }

    fn facts(instance: DiscoveredInstance, buffers: &[&str]) -> InstanceFacts {
        InstanceFacts {
            instance,
            loaded_buffers: buffers.iter().map(|name| name.to_string()).collect(),
        }
    }

    #[test]
    fn file_matches_uses_components_not_substrings() {
        assert!(file_matches("/p/src/main.rs", "src/main.rs"));
        assert!(file_matches("/p/src/main.rs", "./src/main.rs"));
        assert!(file_matches("/p/src/main.rs", "main.rs"));
        assert!(file_matches("/p/src/main.rs", "/p/src/main.rs"));
        assert!(!file_matches("/p/xsrc/main.rs", "src/main.rs"));
        assert!(!file_matches("/p/src/main.rs", "other.rs"));
    }

    #[test]
    fn pid_and_target_filter_to_one_instance() {
        let a = facts(instance("/tmp/a.sock", 1, "/p/a"), &[]);
        let b = facts(instance("/tmp/b.sock", 2, "/p/b"), &[]);
        let facts = vec![a, b];

        let by_pid = match_facts(
            &facts,
            &SelectionCriteria {
                pid: Some(2),
                ..Default::default()
            },
        );
        assert!(matches!(
            by_pid,
            SelectionResolution::Unique(ref found) if found.instance.target == "/tmp/b.sock"
        ));

        let by_target = match_facts(
            &facts,
            &SelectionCriteria {
                target: Some("/tmp/a.sock".to_string()),
                ..Default::default()
            },
        );
        assert!(matches!(
            by_target,
            SelectionResolution::Unique(ref found) if found.instance.identity.pid == Some(1)
        ));
    }

    #[test]
    fn aliases_match_the_same_instance() {
        let mut instance = instance("/tmp/a.sock", 1, "/p/a");
        instance.aliases.push("/tmp/a-alias.sock".to_string());
        let facts = vec![facts(instance, &[])];
        let resolution = match_facts(
            &facts,
            &SelectionCriteria {
                target: Some("/tmp/a-alias.sock".to_string()),
                ..Default::default()
            },
        );
        assert!(matches!(resolution, SelectionResolution::Unique(_)));
    }

    #[test]
    fn file_criterion_requires_a_loaded_buffer() {
        let a = facts(instance("/tmp/a.sock", 1, "/p"), &["/p/src/main.rs"]);
        let b = facts(instance("/tmp/b.sock", 2, "/p"), &["/p/README.md"]);
        let facts = vec![a, b];

        let resolution = match_facts(
            &facts,
            &SelectionCriteria {
                file: Some("src/main.rs".to_string()),
                ..Default::default()
            },
        );
        assert!(matches!(
            resolution,
            SelectionResolution::Unique(ref found) if found.instance.target == "/tmp/a.sock"
        ));
    }

    #[test]
    fn duplicate_file_matches_are_ambiguous() {
        let a = facts(instance("/tmp/a.sock", 1, "/p"), &["/p/src/main.rs"]);
        let b = facts(instance("/tmp/b.sock", 2, "/p"), &["/p/src/main.rs"]);
        let resolution = match_facts(
            &[a, b],
            &SelectionCriteria {
                file: Some("src/main.rs".to_string()),
                ..Default::default()
            },
        );
        match resolution {
            SelectionResolution::Ambiguous(candidates) => assert_eq!(candidates.len(), 2),
            other => panic!("expected ambiguity, got {other:?}"),
        }
    }

    #[test]
    fn empty_match_explains_the_criteria() {
        let resolution = match_facts(
            &[facts(instance("/tmp/a.sock", 1, "/p"), &[])],
            &SelectionCriteria {
                pid: Some(9),
                ..Default::default()
            },
        );
        match resolution {
            SelectionResolution::NotFound { reason } => {
                assert!(reason.contains("pid=9"), "{reason}");
            }
            other => panic!("expected not found, got {other:?}"),
        }
    }

    #[test]
    fn explicit_target_is_the_only_candidate() {
        let options = selection_options(
            &SelectionCriteria {
                target: Some("/tmp/only.sock".to_string()),
                ..Default::default()
            },
            false,
        );
        assert_eq!(options.explicit, vec!["/tmp/only.sock".to_string()]);
        assert!(options.all_projects);
        assert_eq!(options.plugin_dirs, Some(Vec::new()));
        assert_eq!(options.runtime_dirs, Some(Vec::new()));
    }
}
