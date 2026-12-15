//! Measuring start-up, callback and Lua cost in experiment instances (R11).
//!
//! Instrumentation exists only in the reproduction process (KTD6): a live
//! instance is never wrapped. Every number carries its samples, its unit and
//! the conditions it was measured under.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rmcp::ErrorData as McpError;
use serde_json::{Value, json};

use super::replay::{DEFAULT_STEP_TIMEOUT, Step, run_steps};
use super::sandbox::{LaunchOptions, ResolvedInput, Sandbox, SandboxSpec, resolve};
use super::{LUA_PROFILE, now_rfc3339};

/// Loaded with `--cmd` before the configuration, so it can wrap Lua autocmd
/// registration without changing what the configuration does.
pub const INSTRUMENT_LUA: &str = include_str!("../lua/debug/instrument.lua");

pub const DEFAULT_SAMPLES: usize = 3;
pub const MAX_SAMPLES: usize = 10;

#[derive(Debug, Clone)]
pub struct ProfileOptions {
    /// Any of `startup`, `callbacks`, `lua`.
    pub measures: Vec<String>,
    pub samples: usize,
    pub steps: Vec<Step>,
    pub timeout: Duration,
}

impl Default for ProfileOptions {
    fn default() -> Self {
        Self {
            measures: vec!["startup".to_string(), "callbacks".to_string()],
            samples: DEFAULT_SAMPLES,
            steps: Vec::new(),
            timeout: DEFAULT_STEP_TIMEOUT,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct StartupEntry {
    pub since_start_ms: f64,
    pub self_ms: f64,
    pub name: String,
}

/// Parse `--startuptime` output. Returns `None` when no line could be parsed.
///
/// Real Neovim output has two line shapes after the header:
/// - `clock elapsed: name` (two numeric columns; elapsed is the line's own
///   time),
/// - `clock self+sourced self: name` (three numeric columns; the third
///   column is self time and the second includes sourced scripts).
///
/// Lines whose time columns are missing or not numeric are skipped so unknown
/// durations are not added to any self-time total.
pub fn parse_startuptime(text: &str) -> Option<Vec<StartupEntry>> {
    let mut entries = Vec::new();
    for line in text.lines() {
        let Some((times, name)) = line.split_once(": ") else {
            continue;
        };
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        let columns: Vec<&str> = times.split_whitespace().collect();
        let (since, self_ms) = match columns.as_slice() {
            [since, elapsed] => {
                let (Ok(since), Ok(elapsed)) = (since.parse::<f64>(), elapsed.parse::<f64>())
                else {
                    continue;
                };
                (since, elapsed)
            }
            [since, self_plus_sourced, self_ms] => {
                let parsed = (
                    since.parse::<f64>(),
                    self_plus_sourced.parse::<f64>(),
                    self_ms.parse::<f64>(),
                );
                let (Ok(since), Ok(_), Ok(self_ms)) = parsed else {
                    continue;
                };
                (since, self_ms)
            }
            _ => continue,
        };
        entries.push(StartupEntry {
            since_start_ms: since,
            self_ms,
            name: name.to_string(),
        });
    }
    (!entries.is_empty()).then_some(entries)
}

pub fn median(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mid = sorted.len() / 2;
    Some(if sorted.len() % 2 == 1 {
        sorted[mid]
    } else {
        (sorted[mid - 1] + sorted[mid]) / 2.0
    })
}

fn round3(value: f64) -> f64 {
    (value * 1000.0).round() / 1000.0
}

/// Whether `path` is equal to `root` or inside it by whole path components.
/// This prevents `/tmp/plugin-1` from matching `/tmp/plugin-10/...`.
fn path_under_root(path: &Path, root: &Path) -> bool {
    let mut path_components = path.components();
    for root_component in root.components() {
        match path_components.next() {
            Some(component) if component == root_component => {}
            _ => return false,
        }
    }
    true
}

/// Extract a recognizable source path from a startup entry or callback
/// definition. Inline callbacks, internal events and module names yield none.
fn extract_source_path(name: &str) -> Option<String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix("sourcing ") {
        let rest = rest.trim().trim_matches(|c| c == '"' || c == '\'');
        if !rest.is_empty() {
            return Some(rest.to_string());
        }
    }
    // Quoted paths such as require('/abs/path/file.lua').
    let mut quote = None;
    for (index, character) in trimmed.char_indices() {
        if matches!(character, '\'' | '"' | '`') {
            quote = Some((index, character));
            break;
        }
    }
    if let Some((start, marker)) = quote {
        let rest = &trimmed[start + marker.len_utf8()..];
        if let Some(end) = rest.find(marker) {
            let value = &rest[..end];
            if value.contains('/') || value.contains('\\') {
                return Some(value.to_string());
            }
        }
    }
    // Fallback: token beginning with `/` or a Windows drive prefix.
    for (index, character) in trimmed.char_indices() {
        let bytes = trimmed.as_bytes();
        let drive = character.is_ascii_alphabetic()
            && index + 2 < bytes.len()
            && bytes[index + 1] == b':'
            && (bytes[index + 2] == b'\\' || bytes[index + 2] == b'/');
        if character != '/' && !drive {
            continue;
        }
        let rest = &trimmed[index..];
        let end = rest
            .find(|c: char| c.is_whitespace() || matches!(c, ')' | ',' | ';' | '"' | '\''))
            .unwrap_or(rest.len());
        let token = &rest[..end];
        if !token.is_empty() {
            return Some(token.to_string());
        }
    }
    None
}

fn plugin_for_path(raw: &str, plugin_roots: &[(String, PathBuf)]) -> String {
    let extracted = extract_source_path(raw).or_else(|| {
        let trimmed = raw.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    });
    let Some(extracted) = extracted else {
        return "unknown".to_string();
    };
    let path = PathBuf::from(extracted);
    let canonical = path.canonicalize().ok();
    let mut best: Option<(usize, usize, &str)> = None;
    for (name, root) in plugin_roots {
        let root_canonical = root.canonicalize().unwrap_or_else(|_| root.clone());
        let matched = path_under_root(&path, root)
            || path_under_root(&path, &root_canonical)
            || canonical.as_deref().is_some_and(|path| {
                path_under_root(path, root) || path_under_root(path, &root_canonical)
            });
        if !matched {
            continue;
        }
        let components = root.components().count();
        let length = root_canonical.as_os_str().len();
        if best.is_none_or(|(best_components, best_length, _)| {
            components > best_components || (components == best_components && length > best_length)
        }) {
            best = Some((components, length, name.as_str()));
        }
    }
    best.map(|(_, _, name)| name.to_string())
        .unwrap_or_else(|| "unknown".to_string())
}

fn startup_report(path: &Path, plugin_roots: &[(String, PathBuf)]) -> Value {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    match parse_startuptime(&text) {
        Some(entries) => {
            let total = entries
                .last()
                .map(|entry| entry.since_start_ms)
                .unwrap_or(0.0);
            let self_total: f64 = entries.iter().map(|entry| entry.self_ms).sum();
            let mut by_plugin: BTreeMap<String, (f64, usize)> = BTreeMap::new();
            let entries_json: Vec<Value> = entries
                .iter()
                .map(|entry| {
                    let plugin = plugin_for_path(&entry.name, plugin_roots);
                    let slot = by_plugin.entry(plugin.clone()).or_default();
                    slot.0 += entry.self_ms;
                    slot.1 += 1;
                    json!({
                        "since_start_ms": entry.since_start_ms,
                        "self_ms": entry.self_ms,
                        "name": entry.name,
                        "plugin": plugin,
                    })
                })
                .collect();
            let by_plugin_json: BTreeMap<String, Value> = by_plugin
                .into_iter()
                .map(|(plugin, (self_ms, count))| {
                    let source = if plugin_is_known(&plugin) {
                        "observed"
                    } else {
                        "unknown"
                    };
                    (
                        plugin,
                        json!({
                            "self_ms": round3(self_ms),
                            "entries": count,
                            "unit": "ms",
                            "source": source,
                        }),
                    )
                })
                .collect();
            json!({
                "parsed": true,
                "total_ms": round3(total),
                "self_total_ms": round3(self_total),
                "unit": "ms",
                "scope": "time since process start until the last --startuptime entry",
                "entries": entries_json,
                "by_plugin": by_plugin_json,
                "attribution_basis": "recognized source path matched by path components and longest prefix against copied or linked plugin directories; unmatched internal events stay unknown",
            })
        }
        None => json!({
            "parsed": false,
            "total_ms": Value::Null,
            "unit": "ms",
            "scope": "the --startuptime log could not be parsed; raw samples are kept",
            "raw": text.lines().take(200).collect::<Vec<_>>(),
        }),
    }
}

fn plugin_is_known(name: &str) -> bool {
    name != "unknown"
}

fn attribute_callbacks(callbacks: &mut Value, plugin_roots: &[(String, PathBuf)]) {
    let Some(items) = callbacks.as_array_mut() else {
        return;
    };
    for callback in items {
        let definition = callback
            .get("definition")
            .and_then(Value::as_str)
            .unwrap_or("");
        let plugin = plugin_for_path(definition, plugin_roots);
        if let Some(object) = callback.as_object_mut() {
            object.insert("plugin".to_string(), Value::String(plugin));
        }
    }
}

/// Copy the XDG tree of a finished run so the next instance starts warm.
fn save_seed(sandbox: &Sandbox) -> Option<tempfile::TempDir> {
    let seed = tempfile::Builder::new()
        .prefix("nvim-mcp-dbg-seed-")
        .tempdir()
        .ok()?;
    let source = sandbox.root_path()?.join("xdg");
    super::sandbox::copy_tree(&source, &seed.path().join("xdg"), &source).ok()?;
    Some(seed)
}

#[derive(Default)]
struct CallbackAggregate {
    count: u64,
    total_ms: f64,
    max_ms: f64,
    errors: u64,
    /// Indices of the instances in which the callback group was seen.
    runs: std::collections::BTreeSet<usize>,
}

fn aggregate_callbacks(runs: &[Value]) -> Vec<Value> {
    let mut by_event: BTreeMap<(String, String, String), CallbackAggregate> = BTreeMap::new();
    for (index, run) in runs.iter().enumerate() {
        let Some(callbacks) = run.get("callbacks").and_then(Value::as_array) else {
            continue;
        };
        for callback in callbacks {
            let key = (
                callback
                    .get("event")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                callback
                    .get("pattern")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                callback
                    .get("plugin")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_string(),
            );
            let entry = by_event.entry(key).or_default();
            entry.count += callback.get("count").and_then(Value::as_u64).unwrap_or(0);
            entry.total_ms += callback
                .get("total_ms")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            entry.max_ms = entry.max_ms.max(
                callback
                    .get("max_ms")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0),
            );
            entry.errors += callback.get("errors").and_then(Value::as_u64).unwrap_or(0);
            entry.runs.insert(index);
        }
    }
    by_event
        .into_iter()
        .map(|((event, pattern, plugin), entry)| {
            json!({
                "event": event,
                "pattern": pattern,
                "plugin": plugin,
                "plugin_source": if plugin == "unknown" { "unknown" } else { "observed" },
                "count": entry.count,
                "runs": entry.runs.len(),
                "total_ms": round3(entry.total_ms),
                "max_ms": round3(entry.max_ms),
                "mean_ms": if entry.count > 0 { round3(entry.total_ms / entry.count as f64) } else { 0.0 },
                "errors": entry.errors,
                "unit": "ms",
                "measured": "wall time around each Lua autocmd callback (uv.hrtime) in instrumented instances; plugin is attributed from the callback definition path",
            })
        })
        .collect()
}

fn aggregate_callbacks_by_plugin(runs: &[Value]) -> Vec<Value> {
    let mut by_plugin: BTreeMap<String, CallbackAggregate> = BTreeMap::new();
    for (index, run) in runs.iter().enumerate() {
        let Some(callbacks) = run.get("callbacks").and_then(Value::as_array) else {
            continue;
        };
        for callback in callbacks {
            let plugin = callback
                .get("plugin")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_string();
            let entry = by_plugin.entry(plugin).or_default();
            entry.count += callback.get("count").and_then(Value::as_u64).unwrap_or(0);
            entry.total_ms += callback
                .get("total_ms")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            entry.max_ms = entry.max_ms.max(
                callback
                    .get("max_ms")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0),
            );
            entry.errors += callback.get("errors").and_then(Value::as_u64).unwrap_or(0);
            entry.runs.insert(index);
        }
    }
    by_plugin
        .into_iter()
        .map(|(plugin, entry)| {
            json!({
                "plugin": plugin,
                "source": if plugin == "unknown" { "unknown" } else { "observed" },
                "count": entry.count,
                "runs": entry.runs.len(),
                "total_ms": round3(entry.total_ms),
                "max_ms": round3(entry.max_ms),
                "mean_ms": if entry.count > 0 { round3(entry.total_ms / entry.count as f64) } else { 0.0 },
                "errors": entry.errors,
                "unit": "ms",
                "measured": "wall time around each Lua autocmd callback (uv.hrtime) in instrumented instances",
            })
        })
        .collect()
}

/// Profile an experiment configuration in fresh instrumented instances.
#[allow(dead_code)]
///
/// The first instance starts cold (empty XDG directories); later instances
/// start warm from the first instance's XDG tree. Every instance is destroyed
/// before the next one starts, including when a step times out or the caller
/// goes away.
pub async fn run_profile(spec: &SandboxSpec, options: &ProfileOptions) -> Result<Value, McpError> {
    let resolved = resolve(spec).map_err(|message| {
        McpError::invalid_params(message, Some(json!({ "error_type": "invalid_plan" })))
    })?;
    run_profile_resolved(spec, &resolved, options).await
}

/// Profile using inputs that were already resolved and checked by the caller.
pub async fn run_profile_resolved(
    spec: &SandboxSpec,
    resolved: &ResolvedInput,
    options: &ProfileOptions,
) -> Result<Value, McpError> {
    let samples = options.samples.clamp(1, MAX_SAMPLES);
    let want_startup = options.measures.iter().any(|m| m == "startup");
    let want_callbacks = options.measures.iter().any(|m| m == "callbacks");
    let want_lua = options.measures.iter().any(|m| m == "lua");
    let instrument = want_callbacks || want_lua;

    let mut runs = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut seed: Option<tempfile::TempDir> = None;
    let mut _seed_failed = false;

    for index in 0..samples {
        let condition = if index == 0 || seed.is_none() {
            "cold"
        } else {
            "warm"
        };
        let launch = LaunchOptions {
            instrument,
            startuptime: want_startup,
            enabled_plugins: spec.plugins.clone(),
            seed_xdg: seed.as_ref().map(|dir| dir.path().join("xdg")),
            profile_measures: options.measures.clone(),
        };
        let mut sandbox =
            Sandbox::create_resolved(&format!("profile-{index}"), spec, resolved, &launch)
                .await
                .map_err(|e| {
                    McpError::internal_error(
                        format!("profile instance {index} did not start: {e}"),
                        Some(json!({
                            "error_type": "sandbox_start_failed",
                            "stage": e.stage,
                            "cleanup": e.cleanup,
                        })),
                    )
                })?;

        let mut run = json!({
            "index": index,
            "condition": condition,
            "pid": sandbox.pid,
        });

        let heap_before = if want_lua {
            sandbox
                .eval(LUA_PROFILE, &json!({ "op": "heap" }), options.timeout)
                .await
                .ok()
                .and_then(|value| {
                    value
                        .get("data")
                        .and_then(|data| data.get("heap_kb"))
                        .cloned()
                })
        } else {
            None
        };

        let steps = run_steps(&sandbox, &options.steps, options.timeout).await;
        run["steps"] = steps.to_json();

        if instrument {
            let profile = sandbox
                .eval(LUA_PROFILE, &json!({ "op": "report" }), options.timeout)
                .await
                .map_err(|e| {
                    McpError::internal_error(format!("profile report failed: {e}"), None)
                })?;
            let data = profile.get("data").cloned().unwrap_or(Value::Null);
            run["instrumentation"] = json!({
                "wrapped": data.get("wrapped"),
                "conflict": data.get("conflict"),
                "skipped_reason": data.get("skipped_reason"),
            });
            if want_callbacks {
                let mut callbacks = data.get("callbacks").cloned().unwrap_or(json!([]));
                attribute_callbacks(&mut callbacks, &sandbox.plugin_roots);
                run["callbacks"] = callbacks;
            }
            if want_lua {
                let heap_after = data.get("heap_kb").cloned();
                let delta = match (
                    heap_before.as_ref().and_then(Value::as_f64),
                    heap_after.as_ref().and_then(Value::as_f64),
                ) {
                    (Some(before), Some(after)) => Some(round3(after - before)),
                    _ => None,
                };
                run["lua"] = json!({
                    "heap_kb": { "before": heap_before, "after": heap_after, "delta": delta },
                    "sampler": data.get("sampler"),
                    "unit": "KiB",
                });
            }
        }

        if want_startup {
            run["startup"] = sandbox
                .startuptime_path
                .as_deref()
                .map(|path| startup_report(path, &sandbox.plugin_roots))
                .unwrap_or(json!({ "parsed": false, "total_ms": Value::Null }));
        }

        if index == 0 && samples > 1 {
            seed = save_seed(&sandbox);
            if seed.is_none() {
                _seed_failed = true;
                warnings.push(
                    "the warm seed could not be saved; later samples ran with cold, empty XDG directories"
                        .to_string(),
                );
            }
        }
        let cleanup = sandbox.destroy().await;
        if !cleanup.ok() {
            warnings.push(format!(
                "sample {index} cleanup was incomplete: {}",
                json!(cleanup)
            ));
        }
        run["cleanup"] = json!(cleanup);
        runs.push(run);
    }

    let mut startup = serde_json::Map::new();
    for condition in ["cold", "warm"] {
        let values: Vec<f64> = runs
            .iter()
            .filter(|run| run["condition"] == json!(condition))
            .filter_map(|run| run["startup"]["total_ms"].as_f64())
            .collect();
        if values.is_empty() {
            continue;
        }
        startup.insert(
            condition.to_string(),
            json!({
                "samples_ms": values,
                "median_ms": median(&values).map(round3),
                "unit": "ms",
                "condition": if condition == "cold" {
                    "empty XDG directories"
                } else {
                    "XDG directories populated by the cold run"
                },
            }),
        );
    }

    Ok(json!({
        "collected_at": now_rfc3339(),
        "measures": options.measures,
        "instances": runs.len(),
        "warnings": warnings,
        "startup": startup,
        "callbacks": if want_callbacks { Value::Array(aggregate_callbacks(&runs)) } else { Value::Null },
        "callbacks_by_plugin": if want_callbacks { Value::Array(aggregate_callbacks_by_plugin(&runs)) } else { Value::Null },
        "runs": runs,
        "not_covered": [
            "callback timing only covers Lua callbacks registered through vim.api.nvim_create_autocmd",
            "string commands and callbacks registered before instrumentation are not timed",
            "plugin attribution uses the callback definition path or --startuptime entry path matched by path components; unmatched inline callbacks, internal events or unrelated paths stay unknown, and unparsable startup lines are excluded from self-time totals",
        ],
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_startuptime() {
        let text = "000.012  000.012: --- NVIM STARTING ---\n\
                    001.500  000.200: --- NVIM STARTED ---\n\
                    garbage line\n";
        let entries = parse_startuptime(text).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[1].name, "--- NVIM STARTED ---");
        assert!((entries[1].since_start_ms - 1.5).abs() < f64::EPSILON);
        assert!(parse_startuptime("nothing useful").is_none());
        assert!(parse_startuptime("").is_none());
    }

    #[test]
    fn test_parse_real_startuptime_sample_uses_third_column_for_sourced_scripts() {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("src/testdata/debug/startuptime-sample.txt");
        let sample = std::fs::read_to_string(&path).expect("sample fixture");
        let entries = parse_startuptime(&sample).expect("sample parses");
        assert_eq!(entries.len(), 7, "{entries:?}");
        let sourced = entries
            .iter()
            .find(|entry| entry.name.contains("plugin-10"))
            .expect("plugin-10 entry");
        // Three-column sourcing line: second column includes sourced time,
        // third column is self time.
        assert!((sourced.since_start_ms - 1.000).abs() < 1e-9);
        assert!((sourced.self_ms - 0.010).abs() < 1e-9, "{sourced:?}");
        let init_event = entries
            .iter()
            .find(|entry| entry.name == "event init")
            .expect("event line");
        assert!((init_event.self_ms - 0.050).abs() < 1e-9);
        let self_total: f64 = entries.iter().map(|entry| entry.self_ms).sum();
        assert!((self_total - 0.281).abs() < 1e-9, "{self_total}");

        // Invalid timing columns are excluded from every total.
        let with_bad = format!(
            "{sample}001.200  000.010  not-a-number: sourcing /workspace/nvim-mcp-profile/plugin-1/plugin/bad.lua\n"
        );
        let entries = parse_startuptime(&with_bad).expect("valid lines still parse");
        assert_eq!(entries.len(), 7);
        let bad_total: f64 = entries.iter().map(|entry| entry.self_ms).sum();
        assert!((bad_total - self_total).abs() < 1e-9);
    }

    #[test]
    fn test_plugin_for_path_matches_components_and_keeps_unknowns() {
        let roots = vec![
            (
                "plugin-1".to_string(),
                PathBuf::from("/workspace/nvim-mcp-profile/plugin-1"),
            ),
            (
                "plugin-10".to_string(),
                PathBuf::from("/workspace/nvim-mcp-profile/plugin-10"),
            ),
            (
                "copied-helper".to_string(),
                PathBuf::from("/workspace/nvim-mcp-profile/copy/plugin-0"),
            ),
        ];
        assert_eq!(
            plugin_for_path(
                "sourcing /workspace/nvim-mcp-profile/plugin-10/lua/init.lua",
                &roots
            ),
            "plugin-10"
        );
        assert_eq!(
            plugin_for_path(
                "sourcing /workspace/nvim-mcp-profile/plugin-1/lua/init.lua",
                &roots
            ),
            "plugin-1"
        );
        assert_eq!(
            plugin_for_path(
                "sourcing /workspace/nvim-mcp-profile/copy/plugin-0/plugin/startup.lua",
                &roots
            ),
            "copied-helper"
        );
        assert_eq!(
            plugin_for_path("/workspace/nvim-mcp-profile/plugin-10/file.lua:42", &roots),
            "plugin-10"
        );
        for unknown in [
            "require('vim._core.options')",
            "--- NVIM STARTED ---",
            "event init",
            "/workspace/nvim-mcp-profile/plugin-1-sibling/file.lua",
            "[string \":lua\"]",
            "",
        ] {
            assert_eq!(plugin_for_path(unknown, &roots), "unknown", "{unknown}");
        }
    }

    #[test]
    fn test_startup_report_totals_match_entries_and_keep_unknown() {
        let fixture =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("src/testdata/debug/startuptime-sample.txt");
        let roots = vec![
            (
                "plugin-1".to_string(),
                PathBuf::from("/workspace/nvim-mcp-profile/plugin-1"),
            ),
            (
                "plugin-10".to_string(),
                PathBuf::from("/workspace/nvim-mcp-profile/plugin-10"),
            ),
            (
                "copied-helper".to_string(),
                PathBuf::from("/workspace/nvim-mcp-profile/copy/plugin-0"),
            ),
        ];
        let report = startup_report(&fixture, &roots);
        assert_eq!(report["parsed"], true);
        assert_eq!(report["self_total_ms"], json!(0.281));
        let by_plugin = report["by_plugin"].as_object().unwrap();
        let plugin_10 = &by_plugin["plugin-10"];
        assert_eq!(plugin_10["self_ms"], json!(0.01));
        assert_eq!(plugin_10["source"], json!("observed"));
        assert_eq!(by_plugin["plugin-1"]["self_ms"], json!(0.005));
        assert_eq!(by_plugin["copied-helper"]["self_ms"], json!(0.012));
        let unknown = &by_plugin["unknown"];
        assert_eq!(unknown["source"], json!("unknown"));
        let attributed_sum: f64 = by_plugin
            .values()
            .map(|entry| entry["self_ms"].as_f64().unwrap())
            .sum();
        assert!(
            (attributed_sum - 0.281).abs() < 0.002,
            "by_plugin sum {attributed_sum} must match self_total_ms"
        );
        let entries_sum: f64 = report["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["self_ms"].as_f64().unwrap())
            .sum();
        assert!((entries_sum - 0.281).abs() < 1e-9);
    }

    #[test]
    fn test_median() {
        assert_eq!(median(&[]), None);
        assert_eq!(median(&[3.0]), Some(3.0));
        assert_eq!(median(&[3.0, 1.0]), Some(2.0));
        assert_eq!(median(&[5.0, 1.0, 3.0]), Some(3.0));
    }

    #[test]
    fn test_aggregate_callbacks_sums_across_runs() {
        let runs = vec![
            json!({ "callbacks": [
                { "event": "BufWritePre", "pattern": "*", "count": 1, "total_ms": 2.0, "max_ms": 2.0, "errors": 0 },
                { "event": "BufWritePre", "pattern": "*", "count": 1, "total_ms": 1.0, "max_ms": 1.0, "errors": 0 },
            ] }),
            json!({ "callbacks": [{ "event": "BufWritePre", "pattern": "*", "count": 1, "total_ms": 4.0, "max_ms": 4.0, "errors": 1 }] }),
        ];
        let aggregated = aggregate_callbacks(&runs);
        assert_eq!(aggregated.len(), 1);
        assert_eq!(aggregated[0]["count"], json!(3));
        // Two instances, although three callbacks were recorded.
        assert_eq!(aggregated[0]["runs"], json!(2));
        assert_eq!(aggregated[0]["total_ms"], json!(7.0));
        assert_eq!(aggregated[0]["max_ms"], json!(4.0));
        assert_eq!(aggregated[0]["mean_ms"], json!(2.333));
        assert_eq!(aggregated[0]["errors"], json!(1));
    }
}
