use std::{collections::HashSet, fs, path::PathBuf, process::Command};

const BIN: &str = env!("CARGO_BIN_EXE_nvim-mcp");

fn source_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("skills")
}

fn source_skill_names() -> HashSet<String> {
    fs::read_dir(source_root())
        .expect("read source skills directory")
        .filter_map(Result::ok)
        .filter(|entry| entry.path().is_dir())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name != "shared")
        .collect()
}

fn installed_names(stdout: &str) -> Vec<String> {
    stdout
        .lines()
        .map(|line| {
            let (name, summary) = line.split_once('\t').expect("name<TAB>summary");
            assert!(!name.is_empty(), "empty skill name");
            assert!(!summary.trim().is_empty(), "empty summary for {name}");
            name.to_string()
        })
        .collect()
}

#[test]
fn lists_ten_unique_skills_outside_the_source_tree() {
    let temp = tempfile::TempDir::new().unwrap();
    let output = Command::new(BIN)
        .args(["skills", "list"])
        .current_dir(temp.path())
        .env("HOME", temp.path())
        .env("XDG_CONFIG_HOME", temp.path().join("config"))
        .output()
        .expect("run skills list");

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let names = installed_names(&stdout);
    assert_eq!(names.len(), 10, "listed: {names:?}");
    let unique: HashSet<_> = names.iter().cloned().collect();
    assert_eq!(unique.len(), 10);
    assert!(!unique.contains("shared"), "shared is not an entry");

    let source = source_skill_names();
    assert_eq!(unique, source, "list and source directories differ");
}

#[test]
fn every_source_skill_has_matching_frontmatter() {
    for name in source_skill_names() {
        let skill_md = source_root().join(&name).join("SKILL.md");
        assert!(skill_md.is_file(), "{} lacks SKILL.md", name);
        let contents = fs::read_to_string(&skill_md).unwrap();
        let declared = frontmatter_name(&contents);
        assert_eq!(
            declared.as_deref(),
            Some(name.as_str()),
            "{name} frontmatter"
        );
        assert!(
            contents.contains("references/connection-safety.md"),
            "{name} must reference the shared safety file"
        );
        assert!(
            contents.contains("references/connection-operations.md"),
            "{name} must reference the shared connection operations file"
        );
    }
}

#[test]
fn catalog_does_not_depend_on_the_current_directory() {
    let temp = tempfile::TempDir::new().unwrap();
    let nested = temp.path().join("empty").join("working").join("dir");
    fs::create_dir_all(&nested).unwrap();
    let output = Command::new(BIN)
        .args(["skills", "list"])
        .current_dir(&nested)
        .output()
        .expect("run skills list");
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap().lines().count(),
        10
    );
}

fn frontmatter_name(contents: &str) -> Option<String> {
    let mut lines = contents.lines();
    if lines.next()? != "---" {
        return None;
    }
    for line in lines {
        if line == "---" {
            break;
        }
        if let Some(name) = line.strip_prefix("name:") {
            return Some(name.trim().to_string());
        }
    }
    None
}

#[test]
fn standalone_skill_references_resolve_within_the_installed_skill() {
    for name in source_skill_names() {
        let skill_dir = source_root().join(&name);
        let skill_md = fs::read_to_string(skill_dir.join("SKILL.md")).unwrap();
        for line in skill_md.lines() {
            let mut rest = line;
            while let Some(start) = rest.find("references/") {
                let after = &rest[start..];
                let end = after
                    .find(|c: char| c.is_whitespace() || matches!(c, '`' | ')' | ',' | ';'))
                    .unwrap_or(after.len());
                let reference = &after[..end];
                let relative = reference.trim_end_matches(['.', ':', '`']);
                if relative.ends_with(".md") {
                    let shared = relative
                        .strip_prefix("references/")
                        .filter(|name| {
                            matches!(
                                *name,
                                "connection-safety.md"
                                    | "connection-operations.md"
                                    | "ui-automation.md"
                                    | "live-debug.md"
                                    | "lua-runtime-debug.md"
                                    | "interaction-state.md"
                                    | "authorized-repair.md"
                                    | "async-execution.md"
                            )
                        })
                        .map(|name| source_root().join("shared").join(name))
                        .unwrap_or_else(|| skill_dir.join(relative));
                    assert!(
                        shared.is_file(),
                        "{name} references missing local file {relative}"
                    );
                }
                rest = &after[end.max(1)..];
            }
        }
    }
}

#[test]
fn plugin_dev_skill_ships_references_and_templates() {
    let plugin_dev = source_root().join("nvim-plugin-dev");
    for relative in [
        "references/connection-safety.md",
        "references/exploration.md",
        "references/ui-testing.md",
        "references/mini-test.md",
        "references/regression.md",
        "references/live-debug.md",
        "references/lua-runtime-debug.md",
        "templates/minimal_init.lua",
        "templates/test_plugin.lua",
        "templates/test_ui.lua",
    ] {
        let path = if relative == "references/connection-safety.md" {
            source_root().join("shared").join("connection-safety.md")
        } else if relative == "references/live-debug.md" {
            source_root().join("shared").join("live-debug.md")
        } else if relative == "references/lua-runtime-debug.md" {
            source_root().join("shared").join("lua-runtime-debug.md")
        } else {
            plugin_dev.join(relative)
        };
        assert!(path.is_file(), "missing nvim-plugin-dev {relative}");
    }
}

#[test]
fn ui_automation_reference_is_distributed_to_the_role_skills() {
    let shared = fs::read_to_string(source_root().join("shared").join("ui-automation.md")).unwrap();
    for needle in [
        "refresh_basis",
        "text_at",
        "pattern",
        "has_evidence",
        "structuredContent",
        "nvim://sandbox/",
        "not subscribable",
    ] {
        assert!(
            shared.contains(needle),
            "shared ui-automation lacks: {needle}"
        );
    }
    for name in [
        "nvim-mcp",
        "nvim-debug",
        "nvim-plugin-dev",
        "nvim-theme-dev",
        "nvim-config-fix",
    ] {
        let contents = fs::read_to_string(source_root().join(name).join("SKILL.md")).unwrap();
        assert!(
            contents.contains("references/ui-automation.md"),
            "{name} must reference the shared UI automation guide"
        );
    }
    for name in [
        "nvim-context",
        "nvim-lsp-debug",
        "nvim-performance",
        "generate-safe-nvim-lua",
        "rewrite-unsafe-nvim-lua",
    ] {
        let contents = fs::read_to_string(source_root().join(name).join("SKILL.md")).unwrap();
        assert!(
            !contents.contains("references/ui-automation.md"),
            "{name} should not carry the UI automation guide"
        );
    }
}

#[test]
fn live_debug_and_lua_runtime_references_are_distributed_for_p1() {
    let shared = fs::read_to_string(source_root().join("shared").join("live-debug.md")).unwrap();
    for needle in [
        "debug_session",
        "read_grace_ms",
        "capture_busy",
        "collector_install_failed",
        "unknown",
        "NvimMcpDebugRevoke",
        "pending",
        "confirmed",
        "debug_breakpoint",
        "debug_stack",
        "draft_hash",
        "draft_gaps_blocked",
        "hook_replaced",
        "jit.flush",
    ] {
        assert!(shared.contains(needle), "live-debug lacks {needle}");
    }
    let runtime =
        fs::read_to_string(source_root().join("shared").join("lua-runtime-debug.md")).unwrap();
    for needle in [
        "debug_breakpoint",
        "debug_stack",
        "hit_id",
        "source_changed",
        "hook_conflict",
        "hook_replaced",
        "jit.flush",
        "denied_variable",
        "unauthorized_variable",
        "hit_evicted",
        "draft_gaps_blocked",
        "confirmation_required",
        "plugin_incompatible",
        "older server",
        "Interactive DAP pause",
    ] {
        assert!(runtime.contains(needle), "lua-runtime-debug lacks {needle}");
    }
    let live_skills = ["nvim-debug", "nvim-plugin-dev"];
    let runtime_skills = [
        "nvim-debug",
        "nvim-plugin-dev",
        "nvim-config-fix",
        "nvim-performance",
        "nvim-lsp-debug",
    ];
    for name in source_skill_names() {
        let contents = fs::read_to_string(source_root().join(&name).join("SKILL.md")).unwrap();
        assert_eq!(
            contents.contains("references/live-debug.md"),
            live_skills.contains(&name.as_str()),
            "{name} live-debug distribution"
        );
        assert_eq!(
            contents.contains("references/lua-runtime-debug.md"),
            runtime_skills.contains(&name.as_str()),
            "{name} lua-runtime-debug distribution"
        );
    }
    let nvim_debug = fs::read_to_string(source_root().join("nvim-debug").join("SKILL.md")).unwrap();
    assert!(nvim_debug.contains("references/live-debug.md"));
    assert!(nvim_debug.contains("references/lua-runtime-debug.md"));
}

#[test]
fn shared_safety_defines_old_server_fallbacks() {
    let contents =
        fs::read_to_string(source_root().join("shared").join("connection-safety.md")).unwrap();
    for needle in [
        "older server",
        "mode: \"show\"",
        "Do not silently fall back",
        "copyable text",
        "do not write Lua",
        "resident listener",
        "never edits client\n  configuration",
        "debug_session",
        "fabricate an event sequence",
    ] {
        assert!(contents.contains(needle), "shared safety lacks: {needle}");
    }
    let operations = fs::read_to_string(
        source_root()
            .join("shared")
            .join("connection-operations.md"),
    )
    .unwrap();
    for needle in [
        "Live capture consent",
        "debug_session",
        "NvimMcpDebugRevoke",
        "Remote hosts over SSH",
        "StrictHostKeyChecking=yes",
        "remote host",
        "Quickfix and review lists",
        "Review marks",
        "debug_trace",
        "debug_snapshot",
    ] {
        assert!(
            operations.contains(needle),
            "shared connection operations lacks: {needle}"
        );
    }
    let repair =
        fs::read_to_string(source_root().join("shared").join("authorized-repair.md")).unwrap();
    for needle in [
        "nvim-config-fix",
        "Persistent configuration",
        "Effective value in the target instance",
        "Original function result",
        "never automatically resend",
    ] {
        assert!(repair.contains(needle), "authorized-repair lacks: {needle}");
    }
    let async_guide =
        fs::read_to_string(source_root().join("shared").join("async-execution.md")).unwrap();
    for needle in [
        "interaction-state.md",
        "vim.wait",
        "execution_status",
        "result_unknown",
        "never resend",
        "callback",
    ] {
        assert!(
            async_guide.contains(needle),
            "async-execution lacks: {needle}"
        );
    }
}

#[test]
fn theme_skill_packages_workflow_errors_and_examples() {
    let skill_dir = source_root().join("nvim-theme-dev");
    let skill_md = fs::read_to_string(skill_dir.join("SKILL.md")).unwrap();
    for needle in [
        "theme_inspect_cursor",
        "theme_get_highlight",
        "theme_get_palette",
        "theme_inspect_region",
        "theme_get_screen",
        "theme_check_contrast",
        "debug_snapshot",
        "nvim://sandbox/",
        "references/connection-safety.md",
        "references/connection-operations.md",
        "references/ui-automation.md",
        "continuation_invalidated",
        "unsupported_capability",
        "experiment_unavailable",
        "frame_evicted",
        "region_boundary",
        "exec_lua",
    ] {
        assert!(skill_md.contains(needle), "nvim-theme-dev lacks {needle}");
    }
    for shared in [
        "shared/connection-safety.md",
        "shared/connection-operations.md",
        "shared/ui-automation.md",
    ] {
        assert!(source_root().join(shared).is_file(), "missing {shared}");
    }
    // Embedded JSON examples parse and name only bundled theme tools.
    let mut examples = 0usize;
    for block in skill_md.split("```json\n").skip(1) {
        let Some((json, _)) = block.split_once("```") else {
            continue;
        };
        let value: serde_json::Value = serde_json::from_str(json)
            .unwrap_or_else(|error| panic!("invalid nvim-theme-dev example: {error}: {json}"));
        if let Some(tool) = value.get("tool").and_then(|tool| tool.as_str()) {
            assert!(tool.starts_with("theme_"), "unknown example tool {tool}");
            assert!(
                value.get("arguments").is_some(),
                "example lacks arguments: {value}"
            );
            examples += 1;
        }
    }
    assert!(
        examples >= 4,
        "expected executable theme examples, got {examples}"
    );
}
