//! Health summary aggregation (R9, KTD6).
//!
//! Health checks are run in separate copies of a confirmed configuration. The
//! summary keeps per-component provenance, original severity, duplicate counts,
//! truncation markers and the distinction between not installed, not
//! collected, partial failure and actual report errors.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Default maximum report lines kept for one component.
pub const DEFAULT_COMPONENT_LINES: usize = 200;
/// Default maximum characters kept for one diagnostic message.
pub const DEFAULT_MESSAGE_CHARS: usize = 512;
/// Maximum number of merged diagnostic entries kept in one summary.
pub const MAX_SUMMARY_DIAGNOSTICS: usize = 400;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealthBudget {
    pub max_lines_per_component: usize,
    pub max_message_chars: usize,
    pub max_diagnostics: usize,
}

impl Default for HealthBudget {
    fn default() -> Self {
        Self {
            max_lines_per_component: DEFAULT_COMPONENT_LINES,
            max_message_chars: DEFAULT_MESSAGE_CHARS,
            max_diagnostics: MAX_SUMMARY_DIAGNOSTICS,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthDiagnostic {
    /// Normalized severity: error, warning, info, ok or note.
    pub level: String,
    /// Original severity token from the source line (for example ERROR).
    pub original_level: String,
    pub message: String,
    /// Provenance label (component/section, messages or plugin load errors).
    pub source: String,
    /// Number of times this exact (severity, message, source) appeared.
    pub count: usize,
    /// True when the message itself was shortened to fit the budget.
    pub truncated: bool,
}

fn normalize_level(raw: &str) -> String {
    match raw.to_ascii_uppercase().as_str() {
        "ERROR" | "ERR" | "FAIL" | "FAILED" => "error".to_string(),
        "WARN" | "WARNING" => "warning".to_string(),
        "INFO" | "MESSAGE" => "info".to_string(),
        "OK" | "SUCCESS" => "ok".to_string(),
        _ => "note".to_string(),
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> (String, bool) {
    if text.chars().count() <= max_chars {
        return (text.to_string(), false);
    }
    let mut shortened: String = text.chars().take(max_chars.saturating_sub(24)).collect();
    let omitted = text.chars().count().saturating_sub(shortened.chars().count());
    shortened.push_str(&format!("…[truncated {omitted} chars]"));
    (shortened, true)
}

fn sanitize_message(text: &str) -> String {
    // Keep the message readable without embedding control characters that
    // could alter terminal output or logs.
    text.chars()
        .map(|character| {
            if character == '\t' {
                ' '
            } else if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect::<String>()
        .trim()
        .to_string()
}

fn parse_level_line(trimmed: &str) -> Option<(String, String)> {
    let without_bullet = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
        .or_else(|| trimmed.strip_prefix("• "))
        .unwrap_or(trimmed);
    let (token, rest) = without_bullet.split_once(':')?;
    let token = token.trim();
    if token.is_empty()
        || !token
            .chars()
            .all(|character| character.is_ascii_alphabetic() || character == '_')
    {
        return None;
    }
    let upper = token.to_ascii_uppercase();
    if !matches!(
        upper.as_str(),
        "ERROR" | "ERR" | "FAIL" | "FAILED" | "WARN" | "WARNING" | "INFO" | "OK" | "SUCCESS"
    ) {
        return None;
    }
    Some((upper, rest.trim().to_string()))
}

/// Parse checkhealth report lines into diagnostics with provenance. A header
/// line (a non-level line ending with a colon or containing a module/script
/// name) becomes the source label for following entries. Identical severity,
/// message and source lines are combined and keep their original level and
/// repetition count.
pub fn parse_report_lines(
    lines: &[String],
    base_source: &str,
    max_message_chars: usize,
) -> Vec<HealthDiagnostic> {
    let mut diagnostics: Vec<HealthDiagnostic> = Vec::new();
    let mut current_source = base_source.to_string();
    for raw in lines {
        if raw.trim().is_empty() {
            continue;
        }
        let trimmed = raw.trim();
        let (original_level, message) = match parse_level_line(trimmed) {
            Some(parsed) => parsed,
            None => {
                // A plausible section header updates provenance only when it
                // looks like a module/source label rather than prose.
                if !trimmed.starts_with('-')
                    && !trimmed.starts_with('*')
                    && (trimmed.ends_with(':')
                        || trimmed.contains("health")
                        || trimmed.contains(".lua")
                        || trimmed.contains(": "))
                {
                    let header = trimmed.trim_end_matches(':');
                    if header.len() <= 160 {
                        current_source = format!("{base_source}::{header}");
                    }
                }
                continue;
            }
        };
        let cleaned = sanitize_message(&message);
        if cleaned.is_empty() {
            continue;
        }
        let (message, truncated) = truncate_chars(&cleaned, max_message_chars);
        if let Some(existing) = diagnostics.iter_mut().find(|entry| {
            entry.original_level == original_level
                && entry.message == message
                && entry.source == current_source
        }) {
            existing.count += 1;
            continue;
        }
        diagnostics.push(HealthDiagnostic {
            level: normalize_level(&original_level),
            original_level,
            message,
            source: current_source.clone(),
            count: 1,
            truncated,
        });
    }
    diagnostics
}

/// Parse startup messages into diagnostics. Duplicate messages keep count and
/// maintain their original severity where recognizable.
pub fn parse_startup_messages(
    lines: &[String],
    max_message_chars: usize,
) -> Vec<HealthDiagnostic> {
    let mut diagnostics: Vec<HealthDiagnostic> = Vec::new();
    for raw in lines {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let (original_level, message) = if let Some(parsed) = parse_level_line(trimmed) {
            parsed
        } else if let Some(rest) = trimmed.strip_prefix("Error detected while processing") {
            ("ERROR".to_string(), format!("Error detected while processing{rest}"))
        } else if trimmed.starts_with('E') && trimmed.contains(':') {
            ("ERROR".to_string(), trimmed.to_string())
        } else if trimmed.to_ascii_uppercase().starts_with("WARNING") {
            ("WARNING".to_string(), trimmed.to_string())
        } else {
            ("MESSAGE".to_string(), trimmed.to_string())
        };
        let cleaned = sanitize_message(&message);
        let (message, truncated) = truncate_chars(&cleaned, max_message_chars);
        if let Some(existing) = diagnostics
            .iter_mut()
            .find(|entry| entry.original_level == original_level && entry.message == message)
        {
            existing.count += 1;
            continue;
        }
        diagnostics.push(HealthDiagnostic {
            level: normalize_level(&original_level),
            original_level,
            message,
            source: "messages".to_string(),
            count: 1,
            truncated,
        });
    }
    diagnostics
}

/// Merge diagnostics, combining equal entries and preserving different
/// sources as separate rows.
pub fn merge_diagnostics(
    groups: Vec<Vec<HealthDiagnostic>>,
    max_entries: usize,
) -> (Vec<HealthDiagnostic>, usize) {
    let mut merged: Vec<HealthDiagnostic> = Vec::new();
    for group in groups {
        for entry in group {
            if let Some(existing) = merged.iter_mut().find(|candidate| {
                candidate.original_level == entry.original_level
                    && candidate.message == entry.message
                    && candidate.source == entry.source
            }) {
                existing.count += entry.count;
                existing.truncated |= entry.truncated;
            } else {
                merged.push(entry);
            }
        }
    }
    let total = merged.len();
    if merged.len() > max_entries {
        merged.truncate(max_entries);
    }
    (merged, total.saturating_sub(max_entries))
}

fn as_status(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_string)
}

fn normalize_lazy(plugin_info: Option<&Value>) -> Value {
    let Some(plugin_info) = plugin_info else {
        return json!({
            "installed": false,
            "loaded": false,
            "status": "not_installed",
            "source": "probe_absent",
        });
    };
    let lazy = plugin_info
        .get("lazy")
        .or_else(|| plugin_info.get("lazy_nvim"))
        .unwrap_or(plugin_info);
    let installed = lazy
        .get("installed")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| {
            as_status(lazy, "status")
                .is_some_and(|status| status != "not_installed")
        });
    let loaded = lazy
        .get("loaded")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let status = if let Some(status) = as_status(lazy, "status") {
        status
    } else if !installed {
        "not_installed".to_string()
    } else if loaded {
        "loaded".to_string()
    } else {
        // Installed but not yet loaded by a lazy manager is normal deferred
        // loading, never a load failure.
        "deferred".to_string()
    };
    let status: String = if installed && status == "not_installed" {
        if loaded { "loaded" } else { "deferred" }.to_string()
    } else {
        status
    };
    json!({
        "installed": installed,
        "loaded": loaded,
        "status": status,
        "load_errors": lazy.get("load_errors").cloned().unwrap_or(Value::Null),
        "source": "separate_copy",
    })
}

pub struct ComponentInput {
    pub component: String,
    /// Ok(report) from the isolated copy, or Err(status_code, message).
    pub result: Result<Value, (&'static str, String)>,
    pub duration_ms: u64,
}

/// Build the aggregated health summary. Each component keeps its own
/// provenance, reason and truncated report; one unavailable component never
/// hides the evidence of another.
pub fn summarize_components(
    inputs: Vec<ComponentInput>,
    plugin_info: Option<&Value>,
    startup_lines: Vec<String>,
    total_ms: u64,
    budget: &HealthBudget,
) -> Value {
    let mut items = Vec::new();
    let mut diagnostic_groups: Vec<Vec<HealthDiagnostic>> = Vec::new();
    let mut component_diagnostic_groups: Vec<Vec<HealthDiagnostic>> = Vec::new();
    let mut counts = json!({
        "ok": 0,
        "error": 0,
        "not_installed": 0,
        "not_collected": 0,
        "timeout": 0,
    });
    let mut complete = true;
    let mut truncated_any = false;
    let mut warnings: Vec<String> = Vec::new();

    for input in inputs {
        let mut item = json!({
            "component": input.component,
            "source": "separate_copy",
            "duration_ms": input.duration_ms,
            "truncated": false,
            "truncated_lines": 0,
            "original_line_count": 0,
            "diagnostics_truncated": 0,
        });
        match input.result {
            Ok(report) => {
                let original_status =
                    as_status(&report, "status").unwrap_or_else(|| "check_failed".to_string());
                let report_lines: Vec<String> = report
                    .get("report")
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                let original_line_count = report_lines.len();
                let truncated_lines = original_line_count
                    .saturating_sub(budget.max_lines_per_component);
                let kept_lines: Vec<String> = report_lines
                    .into_iter()
                    .take(budget.max_lines_per_component)
                    .collect();
                let original_errors = report
                    .get("errors")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let original_warnings = report
                    .get("warnings")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let base_source = format!("component:{}", input.component);
                let diagnostics = parse_report_lines(
                    &kept_lines,
                    &base_source,
                    budget.max_message_chars,
                );
                let (diagnostics, _) =
                    merge_diagnostics(vec![diagnostics], usize::MAX);
                let per_item_truncated = diagnostics.len().saturating_sub(budget.max_diagnostics);
                let displayed_diagnostics: Vec<HealthDiagnostic> = diagnostics
                    .iter()
                    .take(budget.max_diagnostics)
                    .cloned()
                    .collect();
                component_diagnostic_groups.push(diagnostics.clone());
                let status = match original_status.as_str() {
                    "checked" | "ok" => {
                        if original_errors > 0 {
                            "error"
                        } else {
                            "ok"
                        }
                    }
                    "component_missing" => "not_installed",
                    other if other == "timeout" => "timeout",
                    _ => "not_collected",
                };
                let healthy = status == "ok";
                if !matches!(status, "ok") {
                    complete = false;
                }
                let bucket = match status {
                    "ok" => "ok",
                    "error" => "error",
                    "not_installed" => "not_installed",
                    "timeout" => "timeout",
                    _ => "not_collected",
                };
                counts[bucket] = json!(counts[bucket].as_u64().unwrap_or(0) + 1);
                if truncated_lines > 0 || per_item_truncated > 0 {
                    truncated_any = true;
                    item["truncated"] = json!(true);
                }
                item["status"] = json!(status);
                item["healthy"] = json!(healthy);
                item["original_status"] = json!(original_status);
                item["errors"] = json!(original_errors);
                item["warnings"] = json!(original_warnings);
                item["report"] = json!(kept_lines);
                item["original_line_count"] = json!(original_line_count);
                item["truncated_lines"] = json!(truncated_lines);
                item["diagnostics_truncated"] = json!(per_item_truncated);
                item["diagnostics"] = json!(displayed_diagnostics);
                item["message"] = report.get("message").cloned().unwrap_or(Value::Null);
                item["cleanup"] = report.get("cleanup").cloned().unwrap_or(Value::Null);
                if let Some(map) = item.as_object_mut() {
                    map.insert(
                        "reason".to_string(),
                        match status {
                            "ok" => json!("checked: no errors"),
                            "error" => json!(format!(
                                "checked: {original_errors} error(s), {original_warnings} warning(s)"
                            )),
                            "not_installed" => json!("component is not installed"),
                            "timeout" => json!(report.get("message").cloned().unwrap_or(json!("check timed out"))),
                            _ => json!(report.get("message").cloned().unwrap_or(json!("check could not be collected"))),
                        },
                    );
                }
                diagnostic_groups.push(displayed_diagnostics);
            }
            Err((code, message)) => {
                let status = match code {
                    "timeout" => "timeout",
                    "not_installed" => "not_installed",
                    _ => "not_collected",
                };
                let bucket = status;
                counts[bucket] = json!(counts[bucket].as_u64().unwrap_or(0) + 1);
                complete = false;
                let truncated_note = truncate_chars(&sanitize_message(&message), budget.max_message_chars);
                item["status"] = json!(status);
                item["healthy"] = json!(false);
                item["original_status"] = json!(code);
                item["errors"] = json!(0);
                item["warnings"] = json!(0);
                item["report"] = json!([]);
                item["message"] = json!(truncated_note.0);
                item["message_truncated"] = json!(truncated_note.1);
                item["diagnostics"] = json!([]);
                item["reason"] = json!(truncated_note.0);
                if truncated_note.1 {
                    truncated_any = true;
                    item["truncated"] = json!(true);
                }
            }
        }
        items.push(item);
    }

    let startup_diagnostics =
        parse_startup_messages(&startup_lines, budget.max_message_chars);
    let startup_errors: u64 = startup_diagnostics
        .iter()
        .filter(|entry| entry.level == "error")
        .map(|entry| entry.count as u64)
        .sum();
    let startup_warnings: u64 = startup_diagnostics
        .iter()
        .filter(|entry| entry.level == "warning")
        .map(|entry| entry.count as u64)
        .sum();

    let lazy = normalize_lazy(plugin_info);
    let lazy_status = lazy.get("status").and_then(Value::as_str).unwrap_or("unknown");
    if lazy_status == "not_installed" {
        warnings.push("lazy.nvim is not installed; other checks were still collected".to_string());
    }
    if lazy_status == "deferred" {
        warnings.push(
            "lazy.nvim is installed but not loaded yet; deferred plugins are not load failures"
                .to_string(),
        );
    }
    if lazy_status == "error" {
        warnings.push("lazy.nvim reported a plugin load error".to_string());
    }
    if truncated_any {
        warnings.push(
            "some health output was truncated; counts preserve the original error and warning totals"
                .to_string(),
        );
    }

    let mut plugin_load_diagnostics = Vec::new();
    if let Some(load_errors) = lazy.get("load_errors").and_then(Value::as_array) {
        let source_lines: Vec<String> = load_errors
            .iter()
            .filter_map(|value| match value {
                Value::String(text) => Some(text.clone()),
                Value::Object(map) => map
                    .get("error")
                    .and_then(Value::as_str)
                    .map(|error| format!("ERROR: {error}")),
                _ => None,
            })
            .collect();
        plugin_load_diagnostics =
            parse_startup_messages(&source_lines, budget.max_message_chars);
        for entry in &mut plugin_load_diagnostics {
            entry.source = "plugin_load_errors".to_string();
        }
    }

    diagnostic_groups.extend(component_diagnostic_groups);
    diagnostic_groups.push(startup_diagnostics.clone());
    diagnostic_groups.push(plugin_load_diagnostics);
    let (diagnostics, diagnostics_truncated) =
        merge_diagnostics(diagnostic_groups, budget.max_diagnostics);
    if diagnostics_truncated > 0 {
        truncated_any = true;
        warnings.push(format!(
            "{diagnostics_truncated} diagnostic entries were dropped by the summary budget"
        ));
    }

    let all_ok = items.iter().all(|item| {
        item.get("status").and_then(Value::as_str) == Some("ok")
    });
    let any_failed = items
        .iter()
        .any(|item| item.get("status").and_then(Value::as_str) != Some("ok"));
    let status = if all_ok && startup_errors == 0 {
        "healthy"
    } else if items.len() > 1 && (any_failed || startup_errors > 0) {
        "partial_failure"
    } else if !any_failed && startup_errors > 0 {
        "error"
    } else {
        match items
            .first()
            .and_then(|item| item.get("status"))
            .and_then(Value::as_str)
            .unwrap_or("failed")
        {
            "ok" => "error",
            "error" => "error",
            "not_installed" => "not_installed",
            "timeout" => "timeout",
            "not_collected" => "not_collected",
            _ => "partial_failure",
        }
    };
    let healthy = status == "healthy";
    let mut summary = json!({
        "status": status,
        "healthy": healthy,
        "all_healthy": healthy,
        "complete": complete && diagnostics_truncated == 0,
        "counts": counts,
        "component_count": items.len(),
        "total_ms": total_ms,
        "startup_errors": startup_errors,
        "startup_warnings": startup_warnings,
        "diagnostics_total": diagnostics.len() + diagnostics_truncated,
        "diagnostics_dropped": diagnostics_truncated,
        "truncated": truncated_any,
        "source": "separate_copy",
        "budget": {
            "max_lines_per_component": budget.max_lines_per_component,
            "max_message_chars": budget.max_message_chars,
            "max_diagnostics": budget.max_diagnostics,
        },
        "warnings": warnings,
    });
    if let Some(map) = summary.as_object_mut() {
        map.insert("components".to_string(), Value::Array(items));
        map.insert(
            "plugins".to_string(),
            json!({ "lazy_nvim": lazy, "source": "separate_copy" }),
        );
        map.insert(
            "startup_messages".to_string(),
            Value::Array(
                diagnostics
                    .iter()
                    .filter(|entry| entry.source == "messages")
                    .map(|entry| serde_json::to_value(entry).unwrap_or(Value::Null))
                    .collect(),
            ),
        );
        map.insert(
            "diagnostics".to_string(),
            Value::Array(
                diagnostics
                    .iter()
                    .map(|entry| serde_json::to_value(entry).unwrap_or(Value::Null))
                    .collect(),
            ),
        );
    }
    summary
}

/// Convert a raw check report into the summary component result shape without
/// spawning anything. Used by tests and callers aggregating already-collected
/// reports.
pub fn component_from_report(component: &str, report: Value) -> ComponentInput {
    ComponentInput {
        component: component.to_string(),
        result: Ok(report),
        duration_ms: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn t051_timeout_and_error_components_aggregate_as_partial_failure() {
        let inputs = vec![
            ComponentInput {
                component: "slow".to_string(),
                result: Err(("timeout", "no answer within 100 ms".to_string())),
                duration_ms: 100,
            },
            ComponentInput {
                component: "broken".to_string(),
                result: Ok(json!({
                    "status": "checked",
                    "errors": 1,
                    "warnings": 0,
                    "report": ["ERROR: broken thing"]
                })),
                duration_ms: 12,
            },
        ];
        let summary = summarize_components(inputs, None, vec![], 110, &HealthBudget::default());
        assert_eq!(summary["status"], json!("partial_failure"));
        assert_eq!(summary["healthy"], json!(false));
        assert_eq!(summary["complete"], json!(false));
        assert_eq!(summary["counts"]["timeout"], json!(1));
        assert_eq!(summary["counts"]["error"], json!(1));
        let components = summary["components"].as_array().unwrap();
        assert_eq!(components[0]["status"], json!("timeout"));
        assert_eq!(components[1]["status"], json!("error"));
        assert_eq!(components[1]["report"][0], json!("ERROR: broken thing"));
        assert!(!components[1]["report"].as_array().unwrap().is_empty());
    }

    #[test]
    fn t052_missing_lazy_nvim_is_marked_not_installed_and_others_stay_usable() {
        let inputs = vec![ComponentInput {
            component: "vim.lsp".to_string(),
            result: Ok(json!({"status": "checked", "errors": 0, "warnings": 0, "report": []})),
            duration_ms: 5,
        }];
        let summary = summarize_components(
            inputs,
            Some(&json!({"lazy": {"installed": false, "loaded": false}})),
            vec![],
            5,
            &HealthBudget::default(),
        );
        assert_eq!(summary["plugins"]["lazy_nvim"]["status"], json!("not_installed"));
        assert_eq!(summary["components"][0]["status"], json!("ok"));
        assert_eq!(summary["healthy"], json!(true));
        assert!(
            summary["warnings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|warning| warning.as_str().unwrap().contains("lazy.nvim is not installed"))
        );
    }

    #[test]
    fn t053_deferred_lazy_plugin_is_not_a_load_failure() {
        let inputs = vec![ComponentInput {
            component: "vim.lsp".to_string(),
            result: Ok(json!({"status": "checked", "errors": 0, "warnings": 0, "report": []})),
            duration_ms: 5,
        }];
        let summary = summarize_components(
            inputs,
            Some(&json!({"lazy": {"installed": true, "loaded": false, "status": "deferred"}})),
            vec![],
            5,
            &HealthBudget::default(),
        );
        assert_eq!(summary["plugins"]["lazy_nvim"]["status"], json!("deferred"));
        assert_eq!(summary["healthy"], json!(true));
        assert_eq!(summary["status"], json!("healthy"));
    }

    #[test]
    fn t054_duplicate_warnings_and_same_text_different_sources_keep_provenance_and_counts() {
        let lines = vec![
            "plugin_a: check".to_string(),
            "WARNING: duplicate warning".to_string(),
            "WARNING: duplicate warning".to_string(),
            "plugin_b: check".to_string(),
            "WARNING: duplicate warning".to_string(),
            "  - ERROR: other failure".to_string(),
        ];
        let parsed = parse_report_lines(&lines, "component:plugin_a", 512);
        let duplicate_warning = parsed
            .iter()
            .find(|entry| entry.message == "duplicate warning" && entry.original_level == "WARNING")
            .unwrap();
        assert_eq!(duplicate_warning.count, 2); // count per source
        let sources: std::collections::BTreeSet<&str> = parsed
            .iter()
            .filter(|entry| entry.message == "duplicate warning")
            .map(|entry| entry.source.as_str())
            .collect();
        assert_eq!(sources.len(), 2);
        let error = parsed
            .iter()
            .find(|entry| entry.original_level == "ERROR")
            .unwrap();
        assert_eq!(error.level, "error");

        let startup = parse_startup_messages(
            &[
                "ERROR: startup failure".to_string(),
                "ERROR: startup failure".to_string(),
                "plugin_b: check".to_string(),
                "ERROR: startup failure".to_string(),
            ],
            512,
        );
        let startup_error = startup
            .iter()
            .find(|entry| entry.message == "startup failure")
            .unwrap();
        assert_eq!(startup_error.count, 3);
        assert_eq!(startup_error.original_level, "ERROR");
        assert_eq!(startup_error.source, "messages");

        // Merging preserves distinct sources while combining identical ones.
        let a = parse_report_lines(
            &["WARNING: same".to_string()],
            "component:a",
            512,
        );
        let b = parse_report_lines(
            &["WARNING: same".to_string()],
            "component:b",
            512,
        );
        let (merged, dropped) = merge_diagnostics(vec![a.clone(), a, b], 100);
        assert_eq!(dropped, 0);
        assert_eq!(merged.len(), 2);
        let combined_a = merged.iter().find(|entry| entry.source == "component:a").unwrap();
        assert_eq!(combined_a.count, 2);
        assert!(merged.iter().any(|entry| entry.source == "component:b"));
    }

    #[test]
    fn t055_missing_component_is_distinguishable_from_report_text_error() {
        let missing = summarize_components(
            vec![component_from_report(
                "nope",
                json!({"status": "component_missing", "errors": 0, "warnings": 0, "report": []}),
            )],
            None,
            vec![],
            1,
            &HealthBudget::default(),
        );
        assert_eq!(missing["components"][0]["status"], json!("not_installed"));
        assert_eq!(missing["components"][0]["errors"], json!(0));
        assert_eq!(missing["status"], json!("not_installed"));

        let report_error = summarize_components(
            vec![component_from_report(
                "vim.lsp",
                json!({"status": "checked", "errors": 1, "warnings": 0, "report": ["ERROR in report text"]}),
            )],
            None,
            vec![],
            1,
            &HealthBudget::default(),
        );
        assert_eq!(report_error["components"][0]["status"], json!("error"));
        assert_eq!(report_error["components"][0]["errors"], json!(1));
        assert_eq!(report_error["status"], json!("error"));
        assert_ne!(missing["components"][0]["status"], report_error["components"][0]["status"]);
    }

    #[test]
    fn t056_long_messages_keep_total_count_truncation_marker_and_sanitized_summary() {
        let long = format!("ERROR: {}\u{0007}", "x".repeat(5_000));
        let budget = HealthBudget {
            max_lines_per_component: 2,
            max_message_chars: 64,
            max_diagnostics: 100,
        };
        let report_lines: Vec<String> = (0..10)
            .map(|index| format!("WARNING: line {index} {}", "y".repeat(200)))
            .chain(std::iter::once(long))
            .collect();
        let diagnostics = parse_report_lines(&report_lines, "component:huge", 64);
        let long_entry = diagnostics.iter().find(|entry| entry.truncated).unwrap();
        assert!(long_entry.truncated);
        assert!(long_entry.message.chars().count() <= 80);
        assert!(long_entry.message.contains("[truncated"));
        assert!(!long_entry.message.contains('\u{0007}'));

        let summary = summarize_components(
            vec![component_from_report(
                "huge",
                json!({
                    "status": "checked",
                    "errors": 1,
                    "warnings": 10,
                    "report": report_lines
                }),
            )],
            None,
            vec![],
            3,
            &budget,
        );
        let item = &summary["components"][0];
        assert_eq!(item["original_line_count"], json!(11));
        assert_eq!(item["errors"], json!(1));
        assert_eq!(item["warnings"], json!(10));
        assert_eq!(item["truncated"], json!(true));
        assert_eq!(item["truncated_lines"], json!(9));
        assert_eq!(summary["truncated"], json!(true));
        assert_eq!(summary["components"][0]["report"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn t056b_diagnostic_budget_reports_dropped_count() {
        let lines: Vec<String> = (0..20)
            .map(|index| format!("WARNING: unique {index}"))
            .collect();
        let budget = HealthBudget {
            max_lines_per_component: 100,
            max_message_chars: 512,
            max_diagnostics: 5,
        };
        let summary = summarize_components(
            vec![component_from_report(
                "many",
                json!({"status": "checked", "errors": 0, "warnings": 20, "report": lines}),
            )],
            None,
            vec![],
            1,
            &budget,
        );
        assert_eq!(summary["diagnostics_dropped"], json!(15));
        assert_eq!(summary["diagnostics"].as_array().unwrap().len(), 5);
        assert_eq!(summary["truncated"], json!(true));
    }
}
