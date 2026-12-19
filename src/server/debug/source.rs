//! Source identity resolution for Lua call traces (R9, R11, KTD6).
//!
//! The target hook records only the raw Lua source name and normalized path;
//! file-system checks and digests happen in the server process after a batch
//! is pulled, never on the hook path. The registry records what was observed,
//! canonicalizes symlinks, compares explicit-file baselines from capture start
//! and marks modified or missing files as unverified instead of guessing.

use std::collections::{BTreeMap, HashMap};
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde_json::{Value, json};

/// Largest file hashed for source identity. Larger files are still identified
/// by metadata but their digest is explicitly reported as unavailable.
const MAX_HASH_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Debug, Clone)]
struct FileFingerprint {
    digest: Option<String>,
    size: u64,
    mtime_ms: Option<u64>,
    error: Option<String>,
}

#[derive(Debug, Clone)]
struct Baseline {
    fingerprint: FileFingerprint,
}

#[derive(Debug, Clone)]
struct SourceRecord {
    source: String,
    raw_path: String,
    canonical_path: String,
    symlink: bool,
    included: bool,
    status: String,
    reason: String,
    observed: Option<FileFingerprint>,
    baseline_present: bool,
    baseline_match: Option<bool>,
    observed_at_ms: u64,
}

#[derive(Debug, Default)]
pub struct SourceRegistry {
    cwd: Option<PathBuf>,
    exact: Vec<PathBuf>,
    roots: Vec<PathBuf>,
    baselines: HashMap<String, Baseline>,
    records: BTreeMap<String, SourceRecord>,
    identity_cache: BTreeMap<String, Value>,
}

/// Whether a `debug_session` start with the `calls` scope names at least one
/// file or root filter. Calls tracing is opt-in per file, never global.
pub fn calls_filters_configured(filters: Option<&Value>) -> bool {
    let (files, roots) = parse_filter_lists(filters);
    !files.is_empty() || !roots.is_empty()
}

fn parse_filter_lists(filters: Option<&Value>) -> (Vec<String>, Vec<String>) {
    let Some(filters) = filters else {
        return (Vec::new(), Vec::new());
    };
    let calls = filters.get("calls").unwrap_or(filters);
    let mut files = Vec::new();
    let mut roots = Vec::new();
    if let Some(calls) = calls.as_object() {
        for key in ["files", "include"] {
            if let Some(items) = calls.get(key).and_then(Value::as_array) {
                for item in items {
                    if let Some(path) = item.as_str()
                        && !path.is_empty()
                    {
                        files.push(path.to_string());
                    }
                }
                break;
            }
        }
        for key in ["roots", "include_roots"] {
            if let Some(items) = calls.get(key).and_then(Value::as_array) {
                for item in items {
                    if let Some(path) = item.as_str()
                        && !path.is_empty()
                    {
                        roots.push(path.to_string());
                    }
                }
                break;
            }
        }
    } else if let Some(items) = calls.as_array() {
        for item in items {
            if let Some(path) = item.as_str()
                && !path.is_empty()
            {
                files.push(path.to_string());
            }
        }
    }
    (files, roots)
}

fn parse_variable_lists(filters: Option<&Value>) -> (Vec<String>, Vec<String>, Vec<String>) {
    let mut files = Vec::new();
    let mut roots = Vec::new();
    let mut names = Vec::new();
    let Some(variables) = filters.and_then(|f| f.get("variables")) else {
        return (files, roots, names);
    };
    if let Some(object) = variables.as_object() {
        for key in ["files", "include"] {
            if let Some(items) = object.get(key).and_then(Value::as_array) {
                for item in items {
                    if let Some(path) = item.as_str()
                        && !path.is_empty()
                    {
                        files.push(path.to_string());
                    }
                }
                break;
            }
        }
        for key in ["roots", "include_roots"] {
            if let Some(items) = object.get(key).and_then(Value::as_array) {
                for item in items {
                    if let Some(path) = item.as_str()
                        && !path.is_empty()
                    {
                        roots.push(path.to_string());
                    }
                }
                break;
            }
        }
        for key in ["names", "fields"] {
            if let Some(items) = object.get(key).and_then(Value::as_array) {
                for item in items {
                    if let Some(name) = item.as_str()
                        && !name.is_empty()
                    {
                        names.push(name.to_string());
                    }
                }
                break;
            }
        }
    }
    (files, roots, names)
}

fn normalize_path(raw: &str, cwd: Option<&Path>) -> Option<PathBuf> {
    if raw.is_empty() {
        return None;
    }
    let path = Path::new(raw);
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd?.join(path)
    };
    let mut out = PathBuf::new();
    for component in joined.components() {
        match component {
            Component::RootDir => out.push(Path::new("/")),
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(part) => out.push(part),
        }
    }
    if out.as_os_str().is_empty() {
        None
    } else {
        Some(out)
    }
}

fn path_string(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn fingerprint(path: &Path) -> FileFingerprint {
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) => {
            return FileFingerprint {
                digest: None,
                size: 0,
                mtime_ms: None,
                error: Some(format!("source file is unavailable: {error}")),
            };
        }
    };
    let size = metadata.len();
    let mtime_ms = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as u64);
    if size > MAX_HASH_BYTES {
        return FileFingerprint {
            digest: None,
            size,
            mtime_ms,
            error: Some(format!(
                "source file exceeds {MAX_HASH_BYTES} bytes; digest unavailable"
            )),
        };
    }
    match std::fs::read(path) {
        Ok(bytes) => FileFingerprint {
            digest: Some(blake3::hash(&bytes).to_hex().to_string()),
            size,
            mtime_ms,
            error: None,
        },
        Err(error) => FileFingerprint {
            digest: None,
            size,
            mtime_ms,
            error: Some(format!("source file could not be read: {error}")),
        },
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or_default()
}

impl SourceRegistry {
    pub fn new(cwd: Option<&str>, filters: Option<&Value>) -> Self {
        let cwd_path = cwd.map(PathBuf::from);
        let mut registry = Self {
            cwd: cwd_path.clone(),
            ..Self::default()
        };
        let (files, roots) = parse_filter_lists(filters);
        for raw in files {
            let Some(normalized) = normalize_path(&raw, registry.cwd.as_deref()) else {
                continue;
            };
            // Authorization binds the real path after resolving symlinks.
            // A path that cannot be resolved is not authorized by fallback.
            let Ok(canonical) = std::fs::canonicalize(&normalized) else {
                continue;
            };
            if !registry.exact.contains(&canonical) {
                registry.exact.push(canonical.clone());
            }
            registry.baselines.insert(
                path_string(&canonical),
                Baseline {
                    fingerprint: fingerprint(&canonical),
                },
            );
        }
        for raw in roots {
            let Some(normalized) = normalize_path(&raw, registry.cwd.as_deref()) else {
                continue;
            };
            let Ok(canonical) = std::fs::canonicalize(&normalized) else {
                continue;
            };
            if !registry.roots.contains(&canonical) {
                registry.roots.push(canonical);
            }
        }
        // Snapshot variables-filter files too so breakpoint set can detect a
        // source changed between capture start and breakpoint creation.
        let (var_files, _var_roots, _var_names) = parse_variable_lists(filters);
        for raw in var_files {
            let Some(normalized) = normalize_path(&raw, registry.cwd.as_deref()) else {
                continue;
            };
            let Ok(canonical) = std::fs::canonicalize(&normalized) else {
                continue;
            };
            registry
                .baselines
                .entry(path_string(&canonical))
                .or_insert_with(|| Baseline {
                    fingerprint: fingerprint(&canonical),
                });
        }
        registry
    }

    /// Compare a file against its capture-start baseline when one exists.
    pub fn baseline_check(&self, file: &Path) -> Option<bool> {
        let normalized = normalize_path(file.to_str()?, self.cwd.as_deref())?;
        let canonical = std::fs::canonicalize(&normalized).ok()?;
        let baseline = self.baseline_for(&normalized, &canonical)?;
        let current = fingerprint(&canonical);
        Some(match (&baseline.fingerprint.digest, &current.digest) {
            (Some(a), Some(b)) => a == b,
            _ => {
                baseline.fingerprint.error.is_none()
                    && current.error.is_none()
                    && baseline.fingerprint.size == current.size
                    && baseline.fingerprint.mtime_ms == current.mtime_ms
            }
        })
    }

    fn is_included(&self, path: &Path) -> bool {
        if self.exact.iter().any(|exact| exact == path) {
            return true;
        }
        self.roots
            .iter()
            .any(|root| path == root || path.starts_with(root))
    }

    fn baseline_for(&self, normalized: &Path, canonical: &Path) -> Option<&Baseline> {
        self.baselines
            .get(&path_string(canonical))
            .or_else(|| self.baselines.get(&path_string(normalized)))
    }

    fn raw_source_path(source: &str) -> Option<&str> {
        source.strip_prefix('@').filter(|path| !path.is_empty())
    }

    fn observe(
        &mut self,
        source: &str,
        raw_path: &str,
        canonical_path: &str,
        symlink: bool,
        included: bool,
    ) -> SourceRecord {
        let key = raw_path.to_string();
        if let Some(existing) = self.records.get(&key) {
            return existing.clone();
        }
        let path = Path::new(canonical_path);
        let observed = fingerprint(path);
        let normalized = Path::new(raw_path);
        let baseline = self.baseline_for(normalized, Path::new(canonical_path));
        let baseline_present = baseline.is_some();
        let baseline_match =
            baseline.map(
                |baseline| match (&baseline.fingerprint.digest, &observed.digest) {
                    (Some(a), Some(b)) => a == b,
                    _ => {
                        baseline.fingerprint.error.is_none()
                            && observed.error.is_none()
                            && baseline.fingerprint.size == observed.size
                            && baseline.fingerprint.mtime_ms == observed.mtime_ms
                    }
                },
            );
        let (status, reason) = if let Some(error) = &observed.error {
            ("missing".to_string(), error.clone())
        } else if baseline_match == Some(false) {
            (
                "changed_since_capture_start".to_string(),
                "the source file differs from the capture-start snapshot; the executed chunk version is unverified".to_string(),
            )
        } else {
            (
                "observed".to_string(),
                "preloaded chunk digest is unavailable; the executed source version is unverified unless reloaded from a trusted copy".to_string(),
            )
        };
        let record = SourceRecord {
            source: source.to_string(),
            raw_path: raw_path.to_string(),
            canonical_path: canonical_path.to_string(),
            symlink,
            included,
            status,
            reason,
            observed: Some(observed),
            baseline_present,
            baseline_match,
            observed_at_ms: now_ms(),
        };
        self.records.insert(key, record.clone());
        record
    }

    fn record_json(&self, record: &SourceRecord) -> Value {
        let observed = record.observed.as_ref();
        json!({
            "source": record.source,
            "raw_path": record.raw_path,
            "path": record.canonical_path,
            "symlink": record.symlink,
            "included": record.included,
            "status": record.status,
            "verified": false,
            "loaded_version": "unverified",
            "reason": record.reason,
            "digest": observed.and_then(|fp| fp.digest.clone()),
            "size": observed.map(|fp| fp.size),
            "mtime_ms": observed.and_then(|fp| fp.mtime_ms),
            "observed_at_ms": record.observed_at_ms,
            "baseline_present": record.baseline_present,
            "baseline_match": record.baseline_match,
        })
    }

    /// Attach a source identity object to one call event. Only call events
    /// and call-related gaps pass through here; other channels stay untouched.
    pub fn enrich_entry(&mut self, entry: &mut Value) {
        let Some(object) = entry.as_object_mut() else {
            return;
        };
        let entry_type = object
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if !entry_type.starts_with("call_") {
            return;
        }
        if object.get("source_identity").is_some() {
            return;
        }
        let source = object
            .get("source")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let file_hint = object
            .get("file")
            .and_then(Value::as_str)
            .map(str::to_string);
        if let Some(file) = &file_hint
            && file.starts_with('/')
            && let Some(identity) = self.identity_cache.get(file)
        {
            object.insert("source_identity".to_string(), identity.clone());
            return;
        }
        let raw_path = file_hint.or_else(|| Self::raw_source_path(&source).map(str::to_string));
        let Some(raw_path) = raw_path else {
            let identity = json!({
                "source": source,
                "raw_path": Value::Null,
                "path": Value::Null,
                "symlink": false,
                "included": false,
                "status": "dynamic_source",
                "verified": false,
                "loaded_version": "unverified",
                "reason": "chunk source has no @file path; file identity is unavailable and the chunk is not traced",
                "digest": Value::Null,
            });
            object.insert("source_identity".to_string(), identity);
            return;
        };
        let Some(normalized) = normalize_path(&raw_path, self.cwd.as_deref()) else {
            let identity = json!({
                "source": source,
                "raw_path": raw_path,
                "path": raw_path,
                "symlink": false,
                "included": false,
                "status": "path_unresolved",
                "verified": false,
                "loaded_version": "unverified",
                "reason": "relative source path has no known working directory",
                "digest": Value::Null,
            });
            object.insert("source_identity".to_string(), identity);
            return;
        };
        let normalized_string = path_string(&normalized);
        if let Some(identity) = self.identity_cache.get(&normalized_string) {
            object.insert("source_identity".to_string(), identity.clone());
            return;
        }
        let canonical = match std::fs::canonicalize(&normalized) {
            Ok(canonical) => canonical,
            Err(_) => {
                let identity = json!({
                    "source": source,
                    "raw_path": normalized_string,
                    "path": Value::Null,
                    "symlink": false,
                    "included": false,
                    "status": "path_unresolved",
                    "verified": false,
                    "loaded_version": "unverified",
                    "reason": "source path could not be resolved; no lexical fallback identity is used",
                    "digest": Value::Null,
                });
                self.identity_cache
                    .insert(normalized_string, identity.clone());
                object.insert("source_identity".to_string(), identity);
                return;
            }
        };
        let canonical_string = path_string(&canonical);
        let symlink = canonical != normalized;
        let included = self.is_included(&canonical);
        let record = self.observe(
            &source,
            &normalized_string,
            &canonical_string,
            symlink,
            included,
        );
        let identity = self.record_json(&record);
        self.identity_cache
            .insert(normalized_string, identity.clone());
        object.insert("source_identity".to_string(), identity);
    }

    /// Refresh identities and return the bounded source summary. A file that
    /// changed after first observation is marked unverified; no automatic
    /// patching or reload is attempted.
    pub fn summary(&mut self) -> Value {
        let keys: Vec<String> = self.records.keys().cloned().collect();
        for key in keys {
            let Some(record) = self.records.get_mut(&key) else {
                continue;
            };
            let current = fingerprint(Path::new(&record.canonical_path));
            if let Some(observed) = &record.observed {
                if let Some(error) = &current.error {
                    if record.status != "missing" {
                        record.status = "missing".to_string();
                        record.reason =
                            format!("source file became unavailable after observation: {error}");
                    }
                } else if (current.digest != observed.digest
                    || current.size != observed.size
                    || current.mtime_ms != observed.mtime_ms)
                    && record.status != "modified_after_observation"
                {
                    record.status = "modified_after_observation".to_string();
                    record.reason = "source file changed after observation; the executed source version is unverified and no automatic patch or reload was attempted".to_string();
                }
            }
        }
        let mut refreshed = Vec::with_capacity(self.records.len());
        for (key, record) in &self.records {
            let json = self.record_json(record);
            self.identity_cache.insert(key.clone(), json.clone());
            refreshed.push(json);
        }
        let items: Vec<Value> = refreshed;
        let modified = self
            .records
            .values()
            .filter(|r| {
                matches!(
                    r.status.as_str(),
                    "modified_after_observation" | "changed_since_capture_start"
                )
            })
            .count();
        let symlink_count = self.records.values().filter(|r| r.symlink).count();
        let unverified = self
            .records
            .values()
            .filter(|r| !r.included || r.status != "observed")
            .count();
        json!({
            "count": items.len(),
            "modified": modified,
            "symlinks": symlink_count,
            "unverified_or_excluded": unverified,
            "items": items,
            "limits": {
                "loaded_version": "the target hook does not expose a load-time digest; preloaded chunks are reported unverified until reloaded from a trusted copy",
                "modified_files": "post-load file changes are reported as unverified and never trigger automatic patching or reload",
                "dynamic_sources": "chunks loaded from strings have no @file source and are not traced",
                "symlinks": "raw and canonical paths are both reported; identity uses the canonical path",
                "path_scope": "only paths under the configured calls files/roots are traced; wrong-copy paths receive zero call events",
            },
        })
    }
}
