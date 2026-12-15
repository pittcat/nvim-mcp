//! Configuration snapshots and their differences (KTD4).
//!
//! Snapshots keep normalized data in Rust memory, so two snapshots can be
//! compared after the source connection is gone and without visiting the
//! original instance again. Entries are paired by a stable key built from the
//! canonical file path, the scope and the definition identity; duplicates are
//! treated as a multiset. Instance-internal identifiers never take part in
//! pairing or comparison.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde_json::{Value, json};

use super::session::ConnectionRef;
use super::{LUA_CONFIG, LUA_HIGHLIGHTS, LUA_LANGUAGE, LUA_RUNTIME, now_rfc3339, run_probe};
use crate::neovim::NeovimClientTrait;

/// Sections a snapshot can hold, with the probe that collects each one.
pub const SECTION_PROBES: &[(&str, &str, &str)] = &[
    ("options", LUA_CONFIG, "collect_options"),
    ("keymaps", LUA_CONFIG, "collect_keymaps"),
    ("commands", LUA_CONFIG, "collect_commands"),
    ("autocmds", LUA_CONFIG, "collect_autocmds"),
    ("plugins", LUA_RUNTIME, "collect_plugins"),
    ("modules", LUA_RUNTIME, "collect_modules"),
    ("runtimepath", LUA_RUNTIME, "collect_runtimepath"),
    ("lsp", LUA_LANGUAGE, "collect_lsp"),
    ("highlights", LUA_HIGHLIGHTS, "collect_highlights"),
];

pub const ALL_SECTIONS: &[&str] = &[
    "options",
    "keymaps",
    "commands",
    "autocmds",
    "plugins",
    "modules",
    "runtimepath",
    "lsp",
    "highlights",
];

/// Fields that carry instance-internal identifiers and are dropped before
/// comparison.
const VOLATILE_FIELDS: &[&str] = &[
    "id",
    "sid",
    "buffer",
    "bufnr",
    "win",
    "window",
    "ns",
    "ns_id",
    "changedtick",
    "loaded_at",
    "pid",
];

/// Fields that identify a definition inside its section.
fn identity_fields(section: &str) -> &'static [&'static str] {
    match section {
        "options" => &["name", "scope"],
        "keymaps" => &["mode", "lhs", "scope"],
        "commands" => &["name", "scope"],
        "autocmds" => &["group", "event", "pattern", "scope"],
        "plugins" => &["name"],
        "modules" => &["module"],
        "runtimepath" => &["name"],
        "lsp" => &["name"],
        "highlights" => &["group"],
        _ => &["name"],
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Entry {
    pub key: String,
    pub value: Value,
}

#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
pub struct Section {
    pub entries: Vec<Entry>,
    /// The collection was cut short; absence does not prove removal.
    pub partial: bool,
    /// Records or notes that cannot be paired across instances.
    pub uncomparable: Vec<Value>,
}

pub struct Snapshot {
    pub id: String,
    pub label: Option<String>,
    pub connection: ConnectionRef,
    pub target: Option<String>,
    /// Start of the collection window.
    pub collection_started_at: String,
    /// End of the collection window.
    pub collected_at: String,
    pub sections: BTreeMap<String, Section>,
    pub bytes: usize,
    pub last_used: AtomicU64,
}

impl Snapshot {
    pub fn last_used_ms(&self) -> u64 {
        self.last_used.load(Ordering::SeqCst)
    }

    pub fn touch(&self, now_ms: u64) {
        self.last_used.store(now_ms, Ordering::SeqCst);
    }

    pub fn describe(&self) -> Value {
        let sections: serde_json::Map<String, Value> = self
            .sections
            .iter()
            .map(|(name, section)| {
                (
                    name.clone(),
                    json!({
                        "entries": section.entries.len(),
                        "partial": section.partial,
                        "uncomparable": section.uncomparable.len(),
                    }),
                )
            })
            .collect();
        json!({
            "id": self.id,
            "label": self.label,
            "connection_id": self.connection.connection_id,
            "generation": self.connection.generation,
            "target": self.target,
            "collection_started_at": self.collection_started_at,
            "collected_at": self.collected_at,
            "sections": sections,
            "bytes": self.bytes,
        })
    }
}

/// True when a scope cannot be paired with another instance.
fn scope_is_unstable(scope: &str) -> bool {
    scope.contains("<unnamed>") || scope.contains("<id:")
}

fn strip_volatile(value: &Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.iter()
                .filter(|(key, _)| !VOLATILE_FIELDS.contains(&key.as_str()))
                .map(|(key, value)| (key.clone(), strip_volatile(value)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(strip_volatile).collect()),
        other => other.clone(),
    }
}

fn field_str(record: &Value, field: &str) -> String {
    match record.get(field) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    }
}

/// Turn the raw records of one section into paired entries.
///
/// Records whose scope is not stable across instances (for example a buffer
/// without a file name) are kept under `uncomparable` instead of being paired.
pub fn normalize_section(section: &str, raw: &Value) -> Section {
    let mut out = Section::default();
    // A collector may return `{ records = [...], partial = true }` when it had
    // to cut the list short.
    let records = match raw {
        Value::Array(items) => items.clone(),
        Value::Object(map) if map.get("records").is_some_and(Value::is_array) => {
            out.partial = map.get("partial").and_then(Value::as_bool).unwrap_or(false);
            map["records"].as_array().cloned().unwrap_or_default()
        }
        Value::Object(_) => vec![raw.clone()],
        _ => Vec::new(),
    };
    let fields = identity_fields(section);

    for record in records {
        let scope = field_str(&record, "scope");
        if scope_is_unstable(&scope) {
            out.uncomparable.push(json!({
                "reason": "scope cannot be paired across instances",
                "record": record,
            }));
            continue;
        }
        let key = fields
            .iter()
            .map(|field| field_str(&record, field))
            .collect::<Vec<_>>()
            .join("|");
        if key.replace('|', "").is_empty() {
            out.uncomparable.push(json!({
                "reason": "record has no stable identity",
                "record": record,
            }));
            continue;
        }
        out.entries.push(Entry {
            key,
            value: strip_volatile(&record),
        });
    }
    out
}

#[derive(Debug, Clone, PartialEq)]
pub struct SectionDiff {
    pub section: String,
    /// `compared`, `partial` or `missing`.
    pub status: &'static str,
    pub added: Vec<Value>,
    pub removed: Vec<Value>,
    pub changed: Vec<Value>,
    pub uncomparable: Vec<Value>,
}

impl SectionDiff {
    pub fn to_json(&self) -> Value {
        json!({
            "section": self.section,
            "status": self.status,
            "added": self.added,
            "removed": self.removed,
            "changed": self.changed,
            "uncomparable": self.uncomparable,
        })
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.added.is_empty()
            && self.removed.is_empty()
            && self.changed.is_empty()
            && self.uncomparable.is_empty()
    }
}

fn canonical(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

/// Multiset difference of two record lists that share a key.
fn diff_multiset(before: &[&Value], after: &[&Value]) -> (Vec<Value>, Vec<Value>) {
    let mut remaining_after: Vec<&Value> = after.to_vec();
    let mut removed = Vec::new();
    for value in before.iter() {
        let text = canonical(value);
        if let Some(index) = remaining_after.iter().position(|v| canonical(v) == text) {
            remaining_after.remove(index);
        } else {
            removed.push((*value).clone());
        }
    }
    let added = remaining_after.into_iter().cloned().collect();
    (removed, added)
}

/// Compare two snapshots section by section.
pub fn diff_snapshots(a: &Snapshot, b: &Snapshot) -> Vec<SectionDiff> {
    let mut names: Vec<&String> = a.sections.keys().chain(b.sections.keys()).collect();
    names.sort();
    names.dedup();

    names
        .into_iter()
        .map(|name| {
            let (Some(left), Some(right)) = (a.sections.get(name), b.sections.get(name)) else {
                let present_in = if a.sections.contains_key(name) {
                    &a.id
                } else {
                    &b.id
                };
                return SectionDiff {
                    section: name.clone(),
                    status: "missing",
                    added: Vec::new(),
                    removed: Vec::new(),
                    changed: Vec::new(),
                    uncomparable: vec![json!({
                        "reason": format!("section was not collected in the other snapshot (present in {present_in})"),
                    })],
                };
            };

            let mut diff = SectionDiff {
                section: name.clone(),
                status: "compared",
                added: Vec::new(),
                removed: Vec::new(),
                changed: Vec::new(),
                uncomparable: left.uncomparable.iter().chain(right.uncomparable.iter()).cloned().collect(),
            };

            let mut before: BTreeMap<&str, Vec<&Value>> = BTreeMap::new();
            let mut after: BTreeMap<&str, Vec<&Value>> = BTreeMap::new();
            for entry in &left.entries {
                before.entry(&entry.key).or_default().push(&entry.value);
            }
            for entry in &right.entries {
                after.entry(&entry.key).or_default().push(&entry.value);
            }

            let mut keys: Vec<&str> = before.keys().chain(after.keys()).copied().collect();
            keys.sort();
            keys.dedup();

            let mut uncertain = Vec::new();
            for key in keys {
                let lhs = before.get(key).cloned().unwrap_or_default();
                let rhs = after.get(key).cloned().unwrap_or_default();
                let (removed, added) = diff_multiset(&lhs, &rhs);
                if removed.is_empty() && added.is_empty() {
                    continue;
                }
                if left.partial || right.partial {
                    uncertain.push(json!({
                        "key": key,
                        "reason": "a section was truncated during collection",
                        "before": removed,
                        "after": added,
                    }));
                    continue;
                }
                match (removed.is_empty(), added.is_empty()) {
                    (true, false) => diff.added.extend(added),
                    (false, true) => diff.removed.extend(removed),
                    (false, false) => diff.changed.push(json!({
                        "key": key,
                        "before": removed[0],
                        "after": added[0],
                        "extra_removed": removed[1..].to_vec(),
                        "extra_added": added[1..].to_vec(),
                    })),
                    (true, true) => {}
                }
            }

            if left.partial || right.partial {
                diff.status = "partial";
                diff.uncomparable.extend(uncertain);
                diff.added.clear();
                diff.removed.clear();
                diff.changed.clear();
            }
            diff
        })
        .collect()
}

/// Result of collecting one section.
pub struct CollectedSection {
    pub name: String,
    pub section: Section,
    pub warnings: Vec<String>,
}

fn collected_section(name: &str, data: &Value, warnings: Vec<String>) -> CollectedSection {
    CollectedSection {
        name: name.to_string(),
        section: normalize_section(name, data),
        warnings,
    }
}

fn failed_section(name: &str, error: &str) -> CollectedSection {
    CollectedSection {
        name: name.to_string(),
        section: Section {
            partial: true,
            uncomparable: vec![json!({
                "reason": format!("collection failed: {error}"),
            })],
            ..Default::default()
        },
        warnings: vec![format!("section '{name}' could not be collected: {error}")],
    }
}

/// Collect sections from a live connection.
pub async fn collect_from_client(
    client: &dyn NeovimClientTrait,
    sections: &[String],
    buffer: Option<u64>,
    timeout: Duration,
) -> Vec<CollectedSection> {
    let mut out = Vec::new();
    for (name, lua, op) in SECTION_PROBES {
        if !sections.iter().any(|wanted| wanted == name) {
            continue;
        }
        let params = json!({ "op": op, "buffer": buffer });
        match run_probe(client, lua, &params, timeout).await {
            Ok((data, warnings)) => out.push(collected_section(name, &data, warnings)),
            Err(e) => out.push(failed_section(name, &e.to_string())),
        }
    }
    out
}

/// Collect sections from a sandbox through its own RPC channel.
pub async fn collect_from_sandbox(
    sandbox: &super::sandbox::Sandbox,
    sections: &[String],
    buffer: Option<u64>,
    timeout: Duration,
) -> Vec<CollectedSection> {
    let mut out = Vec::new();
    for (name, lua, op) in SECTION_PROBES {
        if !sections.iter().any(|wanted| wanted == name) {
            continue;
        }
        let params = json!({ "op": op, "buffer": buffer });
        match sandbox.eval(lua, &params, timeout).await {
            Ok(result) => match result.get("error") {
                Some(error) => out.push(failed_section(name, &error.to_string())),
                None => {
                    let data = result.get("data").cloned().unwrap_or(Value::Null);
                    let warnings = result
                        .get("warnings")
                        .and_then(Value::as_array)
                        .map(|items| {
                            items
                                .iter()
                                .filter_map(|item| item.as_str().map(str::to_string))
                                .collect()
                        })
                        .unwrap_or_default();
                    out.push(collected_section(name, &data, warnings));
                }
            },
            Err(e) => out.push(failed_section(name, &e)),
        }
    }
    out
}

/// Build a snapshot from collected sections. `started_at` is the collection
/// window start; `collected_at` is set when the snapshot is built.
pub fn build_snapshot(
    id: String,
    label: Option<String>,
    connection: ConnectionRef,
    target: Option<String>,
    collected: Vec<CollectedSection>,
    started_at: String,
    now_ms: u64,
) -> (Snapshot, Vec<String>) {
    let mut warnings = Vec::new();
    let mut sections = BTreeMap::new();
    for item in collected {
        warnings.extend(item.warnings);
        if item.section.partial {
            warnings.push(format!(
                "section '{}' is partial; missing entries are not reported as removals",
                item.name
            ));
        }
        sections.insert(item.name, item.section);
    }
    let collected_at = now_rfc3339();
    // The budget covers every retained field, not only the sections map.
    let bytes = serde_json::to_vec(&json!({
        "id": id,
        "label": label,
        "connection_id": connection.connection_id,
        "generation": connection.generation,
        "target": target,
        "collection_started_at": started_at,
        "collected_at": collected_at,
        "sections": sections,
    }))
    .map(|v| v.len())
    .unwrap_or(0);
    (
        Snapshot {
            id,
            label,
            connection,
            target,
            collection_started_at: started_at,
            collected_at,
            sections,
            bytes,
            last_used: AtomicU64::new(now_ms),
        },
        warnings,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(id: &str, sections: &[(&str, Section)]) -> Snapshot {
        Snapshot {
            id: id.to_string(),
            label: None,
            connection: ConnectionRef {
                connection_id: "conn".to_string(),
                generation: 1,
            },
            target: None,
            collection_started_at: "2026-12-14T00:00:00Z".to_string(),
            collected_at: "2026-12-14T00:00:01Z".to_string(),
            sections: sections
                .iter()
                .map(|(name, section)| ((*name).to_string(), section.clone()))
                .collect(),
            bytes: 0,
            last_used: AtomicU64::new(0),
        }
    }

    fn section(entries: &[(&str, Value)]) -> Section {
        Section {
            entries: entries
                .iter()
                .map(|(key, value)| Entry {
                    key: (*key).to_string(),
                    value: value.clone(),
                })
                .collect(),
            partial: false,
            uncomparable: Vec::new(),
        }
    }

    #[test]
    fn test_normalize_pairs_by_identity_and_drops_internal_ids() {
        let raw = json!([
            {"name": "gd", "mode": "n", "lhs": "gd", "scope": "buffer:/work/main.go",
             "rhs": "<Cmd>lua vim.lsp.buf.definition()<CR>", "buffer": 7, "id": 3},
            {"name": "gd", "mode": "n", "lhs": "gd", "scope": "global", "rhs": "G", "sid": 12},
        ]);
        let normalized = normalize_section("keymaps", &raw);
        assert_eq!(normalized.entries.len(), 2);
        assert_eq!(normalized.entries[0].key, "n|gd|buffer:/work/main.go");
        assert_eq!(normalized.entries[1].key, "n|gd|global");
        assert!(normalized.entries[0].value.get("buffer").is_none());
        assert!(normalized.entries[1].value.get("sid").is_none());
        assert!(normalized.uncomparable.is_empty());
    }

    #[test]
    fn test_normalize_marks_truncated_collectors_partial() {
        let raw = json!({"records": [{"module": "a", "loaded": true}], "partial": true});
        let normalized = normalize_section("modules", &raw);
        assert_eq!(normalized.entries.len(), 1);
        assert!(normalized.partial);
    }

    #[test]
    fn test_normalize_keeps_unnamed_buffers_uncomparable() {
        let raw = json!([
            {"name": "x", "scope": "buffer:<unnamed>", "value": 1},
            {"name": "y", "scope": "global", "value": 2},
        ]);
        let normalized = normalize_section("options", &raw);
        assert_eq!(normalized.entries.len(), 1);
        assert_eq!(normalized.uncomparable.len(), 1);
    }

    #[test]
    fn test_diff_ignores_internal_id_changes() {
        let a = snapshot(
            "a",
            &[(
                "keymaps",
                normalize_section(
                    "keymaps",
                    &json!([{"mode": "n", "lhs": "gd", "scope": "global", "rhs": "G", "sid": 4}]),
                ),
            )],
        );
        let b = snapshot(
            "b",
            &[(
                "keymaps",
                normalize_section(
                    "keymaps",
                    &json!([{"mode": "n", "lhs": "gd", "scope": "global", "rhs": "G", "sid": 9}]),
                ),
            )],
        );
        let diffs = diff_snapshots(&a, &b);
        assert_eq!(diffs.len(), 1);
        assert!(diffs[0].is_empty(), "{:?}", diffs[0]);
        assert_eq!(diffs[0].status, "compared");
    }

    #[test]
    fn test_diff_reports_only_the_changed_duplicate() {
        let a = snapshot(
            "a",
            &[(
                "autocmds",
                section(&[
                    ("g|BufWritePre|*|global", json!({"command": "echo 1"})),
                    ("g|BufWritePre|*|global", json!({"command": "echo 1"})),
                ]),
            )],
        );
        let b = snapshot(
            "b",
            &[(
                "autocmds",
                section(&[
                    ("g|BufWritePre|*|global", json!({"command": "echo 1"})),
                    ("g|BufWritePre|*|global", json!({"command": "echo 1"})),
                    ("g|BufWritePre|*|global", json!({"command": "echo 2"})),
                ]),
            )],
        );
        let diffs = diff_snapshots(&a, &b);
        assert_eq!(diffs[0].added, vec![json!({"command": "echo 2"})]);
        assert!(diffs[0].removed.is_empty());
        assert!(diffs[0].changed.is_empty());
    }

    #[test]
    fn test_diff_reports_removal_and_modification() {
        let a = snapshot(
            "a",
            &[(
                "options",
                section(&[
                    ("sw|global", json!({"value": 4})),
                    ("ts|global", json!({"value": 8})),
                ]),
            )],
        );
        let b = snapshot(
            "b",
            &[(
                "options",
                section(&[
                    ("sw|global", json!({"value": 2})),
                    ("et|global", json!({"value": true})),
                ]),
            )],
        );
        let diffs = diff_snapshots(&a, &b);
        assert_eq!(diffs[0].removed, vec![json!({"value": 8})]);
        assert_eq!(diffs[0].added, vec![json!({"value": true})]);
        assert_eq!(diffs[0].changed.len(), 1);
        assert_eq!(diffs[0].changed[0]["key"], json!("sw|global"));
    }

    #[test]
    fn test_partial_section_reports_no_false_removals() {
        let mut truncated = section(&[("a|global", json!({"value": 1}))]);
        truncated.partial = true;
        let a = snapshot("a", &[("options", truncated)]);
        let b = snapshot(
            "b",
            &[(
                "options",
                section(&[
                    ("a|global", json!({"value": 1})),
                    ("b|global", json!({"value": 2})),
                ]),
            )],
        );
        let diffs = diff_snapshots(&a, &b);
        assert_eq!(diffs[0].status, "partial");
        assert!(diffs[0].added.is_empty());
        assert!(diffs[0].removed.is_empty());
        assert!(diffs[0].changed.is_empty());
        assert_eq!(diffs[0].uncomparable.len(), 1);
    }

    #[test]
    fn test_missing_section_is_uncomparable() {
        let a = snapshot("a", &[("options", section(&[]))]);
        let b = snapshot("b", &[("keymaps", section(&[]))]);
        let diffs = diff_snapshots(&a, &b);
        assert_eq!(diffs.len(), 2);
        assert!(diffs.iter().all(|d| d.status == "missing"));
        assert!(diffs.iter().all(|d| !d.uncomparable.is_empty()));
    }

    #[test]
    fn test_unnamed_buffer_entries_are_not_paired_across_instances() {
        let raw = json!([{"name": "x", "scope": "buffer:<unnamed>", "value": 1}]);
        let normalized = normalize_section("options", &raw);
        let a = snapshot("a", &[("options", normalized.clone())]);
        let b = snapshot("b", &[("options", normalized)]);
        let diffs = diff_snapshots(&a, &b);
        assert!(diffs[0].added.is_empty());
        assert!(diffs[0].removed.is_empty());
        assert_eq!(diffs[0].uncomparable.len(), 2);
    }

    #[test]
    fn test_all_sections_have_probes() {
        for name in ALL_SECTIONS {
            assert!(
                SECTION_PROBES.iter().any(|(section, _, _)| section == name),
                "missing probe for {name}"
            );
        }
    }
    #[test]
    fn test_snapshot_window_and_budget_include_label() {
        let started = "2026-12-14T00:00:00.000Z".to_string();
        let (snapshot, _) = build_snapshot(
            "snap-1".to_string(),
            Some("大标签".repeat(2000)),
            ConnectionRef {
                connection_id: "c".to_string(),
                generation: 1,
            },
            Some("t".to_string()),
            vec![CollectedSection {
                name: "options".to_string(),
                section: section(&[]),
                warnings: Vec::new(),
            }],
            started.clone(),
            0,
        );
        assert_eq!(snapshot.collection_started_at, started);
        assert!(snapshot.collected_at.ends_with('Z'));
        assert!(snapshot.bytes > "大标签".repeat(2000).len());
        let described = snapshot.describe();
        assert_eq!(described["collection_started_at"], json!(started));
        assert_eq!(described["bytes"], json!(snapshot.bytes));
    }
}
