use std::time::Duration;

use crate::neovim::NeovimClientTrait;
use crate::neovim::NeovimError;

/// Where an identity was observed. Only local scopes trust the reported PID;
/// a remote TCP PID is never merged with a local PID.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IdentityScope {
    Local,
    Remote,
}

/// A read-only snapshot of who an instance is, collected over a live channel.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct InstanceIdentity {
    pub scope: IdentityScope,
    /// PID reported by `vim.fn.getpid()`. Only trustworthy for local sockets.
    pub pid: Option<u64>,
    /// Working directory reported by the instance.
    pub cwd: Option<String>,
    /// `vim.v.servername`.
    pub servername: Option<String>,
    /// Neovim version string.
    pub version: Option<String>,
}

impl InstanceIdentity {
    /// Whether two identities describe the same physical instance.
    ///
    /// Two local scopes compare PIDs; everything else compares server names
    /// (and never merges across scopes).
    pub fn is_same_instance(&self, other: &InstanceIdentity) -> bool {
        if self.scope != other.scope {
            return false;
        }
        match (self.pid, other.pid) {
            (Some(a), Some(b)) if self.scope == IdentityScope::Local => a == b,
            _ => self
                .servername
                .as_ref()
                .zip(other.servername.as_ref())
                .is_some_and(|(a, b)| a == b),
        }
    }
}

/// Collect identity information from a live instance using a read-only probe.
///
/// The Lua only reads (`getpid`, `getcwd`, `v:servername`, `vim.version`);
/// it never loads plugins, registers tools, or mutates state.
pub async fn probe_identity(
    client: &dyn NeovimClientTrait,
    scope: IdentityScope,
    timeout: Duration,
) -> Result<InstanceIdentity, NeovimError> {
    let lua = r#"
        return vim.json.encode({
            pid = vim.fn.getpid(),
            cwd = vim.fn.getcwd(),
            servername = vim.v.servername,
            version = tostring(vim.version().major) .. "."
                .. tostring(vim.version().minor) .. "."
                .. tostring(vim.version().patch),
        })
    "#;

    let value = client.execute_lua_bounded(lua, Vec::new(), timeout).await?;
    let raw = value
        .as_str()
        .ok_or_else(|| NeovimError::Api("Invalid identity probe format".to_string()))?;
    let parsed: ProbeResult = serde_json::from_str(raw)
        .map_err(|e| NeovimError::Api(format!("Failed to parse identity probe: {e}")))?;

    Ok(InstanceIdentity {
        scope,
        pid: parsed.pid,
        cwd: parsed.cwd,
        servername: parsed.servername,
        version: parsed.version,
    })
}

#[derive(Debug, serde::Deserialize)]
struct ProbeResult {
    pid: Option<u64>,
    cwd: Option<String>,
    servername: Option<String>,
    version: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_instance_compares_local_pids() {
        let a = InstanceIdentity {
            scope: IdentityScope::Local,
            pid: Some(42),
            cwd: Some("/x".to_string()),
            servername: None,
            version: None,
        };
        let b = InstanceIdentity {
            scope: IdentityScope::Local,
            pid: Some(42),
            cwd: Some("/y".to_string()),
            servername: None,
            version: None,
        };
        let c = InstanceIdentity {
            scope: IdentityScope::Local,
            pid: Some(43),
            cwd: Some("/x".to_string()),
            servername: None,
            version: None,
        };
        assert!(a.is_same_instance(&b));
        assert!(!a.is_same_instance(&c));
    }

    #[test]
    fn same_instance_never_merges_across_scopes() {
        let local = InstanceIdentity {
            scope: IdentityScope::Local,
            pid: Some(42),
            cwd: None,
            servername: Some("sock".to_string()),
            version: None,
        };
        let remote = InstanceIdentity {
            scope: IdentityScope::Remote,
            pid: Some(42),
            cwd: None,
            servername: Some("sock".to_string()),
            version: None,
        };
        assert!(!local.is_same_instance(&remote));
    }

    #[test]
    fn same_instance_falls_back_to_servername_for_remote() {
        let a = InstanceIdentity {
            scope: IdentityScope::Remote,
            pid: Some(7),
            cwd: None,
            servername: Some("A".to_string()),
            version: None,
        };
        let b = InstanceIdentity {
            scope: IdentityScope::Remote,
            pid: Some(8),
            cwd: None,
            servername: Some("A".to_string()),
            version: None,
        };
        let c = InstanceIdentity {
            scope: IdentityScope::Remote,
            pid: Some(7),
            cwd: None,
            servername: Some("B".to_string()),
            version: None,
        };
        assert!(a.is_same_instance(&b));
        assert!(!a.is_same_instance(&c));
    }
}
