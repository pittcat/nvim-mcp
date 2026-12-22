/// One file shipped inside a skill directory.
pub struct SkillFile {
    /// Path relative to the skill directory, using `/` separators.
    pub relative_path: &'static str,
    pub contents: &'static str,
}

/// A skill that can be listed, previewed and installed on its own.
pub struct Skill {
    pub name: &'static str,
    pub summary: &'static str,
    pub files: &'static [SkillFile],
}

const CONNECTION_SAFETY: &str = include_str!("../../skills/shared/connection-safety.md");
const CONNECTION_SAFETY_PATH: &str = "references/connection-safety.md";
const UI_AUTOMATION: &str = include_str!("../../skills/shared/ui-automation.md");
const UI_AUTOMATION_PATH: &str = "references/ui-automation.md";
const LIVE_DEBUG: &str = include_str!("../../skills/shared/live-debug.md");
const LIVE_DEBUG_PATH: &str = "references/live-debug.md";
const LUA_RUNTIME_DEBUG: &str = include_str!("../../skills/shared/lua-runtime-debug.md");
const LUA_RUNTIME_DEBUG_PATH: &str = "references/lua-runtime-debug.md";
const INTERACTION_STATE: &str = include_str!("../../skills/shared/interaction-state.md");
const INTERACTION_STATE_PATH: &str = "references/interaction-state.md";
const CONNECTION_OPERATIONS: &str = include_str!("../../skills/shared/connection-operations.md");
const CONNECTION_OPERATIONS_PATH: &str = "references/connection-operations.md";
const AUTHORIZED_REPAIR: &str = include_str!("../../skills/shared/authorized-repair.md");
const AUTHORIZED_REPAIR_PATH: &str = "references/authorized-repair.md";
const ASYNC_EXECUTION: &str = include_str!("../../skills/shared/async-execution.md");
const ASYNC_EXECUTION_PATH: &str = "references/async-execution.md";

pub const SKILLS: &[Skill] = &[
    Skill {
        name: "nvim-mcp",
        summary: "Connect to verified Neovim instances, read/subscribe to resources and configure opt-in edit hooks",
        files: &[
            SkillFile {
                relative_path: "SKILL.md",
                contents: include_str!("../../skills/nvim-mcp/SKILL.md"),
            },
            SkillFile {
                relative_path: CONNECTION_SAFETY_PATH,
                contents: CONNECTION_SAFETY,
            },
            SkillFile {
                relative_path: INTERACTION_STATE_PATH,
                contents: INTERACTION_STATE,
            },
            SkillFile {
                relative_path: UI_AUTOMATION_PATH,
                contents: UI_AUTOMATION,
            },
            SkillFile {
                relative_path: CONNECTION_OPERATIONS_PATH,
                contents: CONNECTION_OPERATIONS,
            },
            SkillFile {
                relative_path: AUTHORIZED_REPAIR_PATH,
                contents: AUTHORIZED_REPAIR,
            },
            SkillFile {
                relative_path: ASYNC_EXECUTION_PATH,
                contents: ASYNC_EXECUTION,
            },
        ],
    },
    Skill {
        name: "nvim-context",
        summary: "Read live cursor, selection and unsaved context, show locations without stealing focus and manage review marks",
        files: &[
            SkillFile {
                relative_path: "SKILL.md",
                contents: include_str!("../../skills/nvim-context/SKILL.md"),
            },
            SkillFile {
                relative_path: CONNECTION_SAFETY_PATH,
                contents: CONNECTION_SAFETY,
            },
            SkillFile {
                relative_path: CONNECTION_OPERATIONS_PATH,
                contents: CONNECTION_OPERATIONS,
            },
        ],
    },
    Skill {
        name: "nvim-debug",
        summary: "Diagnose editor behavior, Quickfix lists, review findings and review marks",
        files: &[
            SkillFile {
                relative_path: "SKILL.md",
                contents: include_str!("../../skills/nvim-debug/SKILL.md"),
            },
            SkillFile {
                relative_path: "references/symptoms.md",
                contents: include_str!("../../skills/nvim-debug/references/symptoms.md"),
            },
            SkillFile {
                relative_path: "references/plugin-state.md",
                contents: include_str!("../../skills/nvim-debug/references/plugin-state.md"),
            },
            SkillFile {
                relative_path: LIVE_DEBUG_PATH,
                contents: LIVE_DEBUG,
            },
            SkillFile {
                relative_path: LUA_RUNTIME_DEBUG_PATH,
                contents: LUA_RUNTIME_DEBUG,
            },
            SkillFile {
                relative_path: INTERACTION_STATE_PATH,
                contents: INTERACTION_STATE,
            },
            SkillFile {
                relative_path: CONNECTION_SAFETY_PATH,
                contents: CONNECTION_SAFETY,
            },
            SkillFile {
                relative_path: UI_AUTOMATION_PATH,
                contents: UI_AUTOMATION,
            },
            SkillFile {
                relative_path: CONNECTION_OPERATIONS_PATH,
                contents: CONNECTION_OPERATIONS,
            },
            SkillFile {
                relative_path: AUTHORIZED_REPAIR_PATH,
                contents: AUTHORIZED_REPAIR,
            },
            SkillFile {
                relative_path: ASYNC_EXECUTION_PATH,
                contents: ASYNC_EXECUTION,
            },
        ],
    },
    Skill {
        name: "nvim-plugin-dev",
        summary: "Reproduce and verify a plugin fix in an isolated instance",
        files: &[
            SkillFile {
                relative_path: "SKILL.md",
                contents: include_str!("../../skills/nvim-plugin-dev/SKILL.md"),
            },
            SkillFile {
                relative_path: LIVE_DEBUG_PATH,
                contents: LIVE_DEBUG,
            },
            SkillFile {
                relative_path: LUA_RUNTIME_DEBUG_PATH,
                contents: LUA_RUNTIME_DEBUG,
            },
            SkillFile {
                relative_path: INTERACTION_STATE_PATH,
                contents: INTERACTION_STATE,
            },
            SkillFile {
                relative_path: "references/exploration.md",
                contents: include_str!("../../skills/nvim-plugin-dev/references/exploration.md"),
            },
            SkillFile {
                relative_path: "references/ui-testing.md",
                contents: include_str!("../../skills/nvim-plugin-dev/references/ui-testing.md"),
            },
            SkillFile {
                relative_path: "references/mini-test.md",
                contents: include_str!("../../skills/nvim-plugin-dev/references/mini-test.md"),
            },
            SkillFile {
                relative_path: "references/regression.md",
                contents: include_str!("../../skills/nvim-plugin-dev/references/regression.md"),
            },
            SkillFile {
                relative_path: "templates/minimal_init.lua",
                contents: include_str!("../../skills/nvim-plugin-dev/templates/minimal_init.lua"),
            },
            SkillFile {
                relative_path: "templates/test_plugin.lua",
                contents: include_str!("../../skills/nvim-plugin-dev/templates/test_plugin.lua"),
            },
            SkillFile {
                relative_path: "templates/test_ui.lua",
                contents: include_str!("../../skills/nvim-plugin-dev/templates/test_ui.lua"),
            },
            SkillFile {
                relative_path: "templates/run_regression.lua",
                contents: include_str!("../../skills/nvim-plugin-dev/templates/run_regression.lua"),
            },
            SkillFile {
                relative_path: CONNECTION_SAFETY_PATH,
                contents: CONNECTION_SAFETY,
            },
            SkillFile {
                relative_path: UI_AUTOMATION_PATH,
                contents: UI_AUTOMATION,
            },
            SkillFile {
                relative_path: CONNECTION_OPERATIONS_PATH,
                contents: CONNECTION_OPERATIONS,
            },
        ],
    },
    Skill {
        name: "nvim-theme-dev",
        summary: "Inspect theme colors and highlights read-only, verify visual changes in a persistent sandbox and check contrast",
        files: &[
            SkillFile {
                relative_path: "SKILL.md",
                contents: include_str!("../../skills/nvim-theme-dev/SKILL.md"),
            },
            SkillFile {
                relative_path: CONNECTION_SAFETY_PATH,
                contents: CONNECTION_SAFETY,
            },
            SkillFile {
                relative_path: CONNECTION_OPERATIONS_PATH,
                contents: CONNECTION_OPERATIONS,
            },
            SkillFile {
                relative_path: UI_AUTOMATION_PATH,
                contents: UI_AUTOMATION,
            },
        ],
    },
    Skill {
        name: "nvim-config-fix",
        summary: "Diagnose a configuration read-only, verify a fix in a sandbox copy and output a diff suggestion",
        files: &[
            SkillFile {
                relative_path: "SKILL.md",
                contents: include_str!("../../skills/nvim-config-fix/SKILL.md"),
            },
            SkillFile {
                relative_path: LUA_RUNTIME_DEBUG_PATH,
                contents: LUA_RUNTIME_DEBUG,
            },
            SkillFile {
                relative_path: CONNECTION_SAFETY_PATH,
                contents: CONNECTION_SAFETY,
            },
            SkillFile {
                relative_path: UI_AUTOMATION_PATH,
                contents: UI_AUTOMATION,
            },
            SkillFile {
                relative_path: CONNECTION_OPERATIONS_PATH,
                contents: CONNECTION_OPERATIONS,
            },
            SkillFile {
                relative_path: AUTHORIZED_REPAIR_PATH,
                contents: AUTHORIZED_REPAIR,
            },
        ],
    },
    Skill {
        name: "nvim-lsp-debug",
        summary: "Explain LSP attachment, jump, diagnostics, formatter state and review publication",
        files: &[
            SkillFile {
                relative_path: "SKILL.md",
                contents: include_str!("../../skills/nvim-lsp-debug/SKILL.md"),
            },
            SkillFile {
                relative_path: LUA_RUNTIME_DEBUG_PATH,
                contents: LUA_RUNTIME_DEBUG,
            },
            SkillFile {
                relative_path: CONNECTION_SAFETY_PATH,
                contents: CONNECTION_SAFETY,
            },
            SkillFile {
                relative_path: CONNECTION_OPERATIONS_PATH,
                contents: CONNECTION_OPERATIONS,
            },
        ],
    },
    Skill {
        name: "nvim-performance",
        summary: "Measure startup, callback and Lua cost and narrow plugin conflicts",
        files: &[
            SkillFile {
                relative_path: "SKILL.md",
                contents: include_str!("../../skills/nvim-performance/SKILL.md"),
            },
            SkillFile {
                relative_path: LUA_RUNTIME_DEBUG_PATH,
                contents: LUA_RUNTIME_DEBUG,
            },
            SkillFile {
                relative_path: INTERACTION_STATE_PATH,
                contents: INTERACTION_STATE,
            },
            SkillFile {
                relative_path: CONNECTION_SAFETY_PATH,
                contents: CONNECTION_SAFETY,
            },
            SkillFile {
                relative_path: CONNECTION_OPERATIONS_PATH,
                contents: CONNECTION_OPERATIONS,
            },
        ],
    },
    Skill {
        name: "generate-safe-nvim-lua",
        summary: "Generate conservative, template-first Lua for exec_lua",
        files: &[
            SkillFile {
                relative_path: "SKILL.md",
                contents: include_str!("../../skills/generate-safe-nvim-lua/SKILL.md"),
            },
            SkillFile {
                relative_path: "templates.json",
                contents: include_str!("../../skills/generate-safe-nvim-lua/templates.json"),
            },
            SkillFile {
                relative_path: "lint_rules.py",
                contents: include_str!("../../skills/generate-safe-nvim-lua/lint_rules.py"),
            },
            SkillFile {
                relative_path: CONNECTION_SAFETY_PATH,
                contents: CONNECTION_SAFETY,
            },
            SkillFile {
                relative_path: CONNECTION_OPERATIONS_PATH,
                contents: CONNECTION_OPERATIONS,
            },
        ],
    },
    Skill {
        name: "rewrite-unsafe-nvim-lua",
        summary: "Rewrite unsafe or deprecated Neovim Lua into safe templates",
        files: &[
            SkillFile {
                relative_path: "SKILL.md",
                contents: include_str!("../../skills/rewrite-unsafe-nvim-lua/SKILL.md"),
            },
            SkillFile {
                relative_path: "lint_rules.py",
                contents: include_str!("../../skills/rewrite-unsafe-nvim-lua/lint_rules.py"),
            },
            SkillFile {
                relative_path: CONNECTION_SAFETY_PATH,
                contents: CONNECTION_SAFETY,
            },
            SkillFile {
                relative_path: CONNECTION_OPERATIONS_PATH,
                contents: CONNECTION_OPERATIONS,
            },
        ],
    },
];

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::SKILLS;

    fn frontmatter_name(contents: &str) -> Option<&str> {
        let mut lines = contents.lines();
        if lines.next()? != "---" {
            return None;
        }
        for line in lines {
            if line == "---" {
                break;
            }
            if let Some(name) = line.strip_prefix("name:") {
                return Some(name.trim());
            }
        }
        None
    }

    #[test]
    fn names_are_unique_and_complete() {
        let names: Vec<_> = SKILLS.iter().map(|skill| skill.name).collect();
        let unique: HashSet<_> = names.iter().copied().collect();
        assert_eq!(names.len(), 10);
        assert_eq!(unique.len(), names.len());
        for expected in [
            "nvim-mcp",
            "nvim-context",
            "nvim-debug",
            "nvim-plugin-dev",
            "nvim-theme-dev",
            "nvim-config-fix",
            "nvim-lsp-debug",
            "nvim-performance",
            "generate-safe-nvim-lua",
            "rewrite-unsafe-nvim-lua",
        ] {
            assert!(unique.contains(expected), "missing skill {expected}");
        }
        assert!(!unique.contains("shared"), "shared files are not an entry");
    }

    #[test]
    fn frontmatter_matches_directory_name() {
        for skill in SKILLS {
            let skill_md = skill
                .files
                .iter()
                .find(|file| file.relative_path == "SKILL.md")
                .expect("every skill ships SKILL.md");
            assert_eq!(
                frontmatter_name(skill_md.contents),
                Some(skill.name),
                "frontmatter name for {}",
                skill.name
            );
        }
    }

    #[test]
    fn file_paths_are_relative_and_unique() {
        for skill in SKILLS {
            let mut seen = HashSet::new();
            for file in skill.files {
                let path = std::path::Path::new(file.relative_path);
                assert!(
                    path.is_relative(),
                    "{} has absolute path {}",
                    skill.name,
                    file.relative_path
                );
                assert!(
                    !file.relative_path.contains(".."),
                    "{} escapes its directory",
                    skill.name
                );
                assert!(
                    !file.relative_path.contains('\\'),
                    "{} uses a non-portable separator",
                    skill.name
                );
                assert!(
                    seen.insert(file.relative_path),
                    "{} duplicates {}",
                    skill.name,
                    file.relative_path
                );
            }
        }
    }

    #[test]
    fn files_have_content_and_summaries_are_set() {
        for skill in SKILLS {
            assert!(!skill.summary.trim().is_empty(), "{} summary", skill.name);
            for file in skill.files {
                assert!(
                    !file.contents.trim().is_empty(),
                    "{} ships empty {}",
                    skill.name,
                    file.relative_path
                );
            }
        }
    }

    #[test]
    fn shared_safety_file_is_expanded_for_every_skill() {
        for skill in SKILLS {
            assert!(
                skill
                    .files
                    .iter()
                    .any(|file| file.relative_path == "references/connection-safety.md"),
                "{} lacks the shared safety reference",
                skill.name
            );
        }
    }

    #[test]
    fn interaction_state_reference_is_expanded_for_role_skills() {
        let role_skills = [
            "nvim-mcp",
            "nvim-debug",
            "nvim-plugin-dev",
            "nvim-performance",
        ];
        let mut reference: Option<&str> = None;
        for name in role_skills {
            let skill = SKILLS.iter().find(|skill| skill.name == name).unwrap();
            let shared = skill
                .files
                .iter()
                .find(|file| file.relative_path == "references/interaction-state.md")
                .unwrap_or_else(|| panic!("{name} lacks interaction-state reference"));
            if let Some(first) = reference {
                assert_eq!(first, shared.contents, "{name} reference drifted");
            } else {
                reference = Some(shared.contents);
            }
            let skill_md = skill
                .files
                .iter()
                .find(|file| file.relative_path == "SKILL.md")
                .unwrap()
                .contents;
            assert!(
                skill_md.contains("references/interaction-state.md"),
                "{name} SKILL.md must point to the shared reference"
            );
            assert!(shared.contents.contains("execution_status"));
            assert!(shared.contents.contains("get_editor_state"));
            assert!(shared.contents.contains("auto_dismiss"));
        }
        assert!(reference.expect("reference present").contains("draft"));
    }

    #[test]
    fn connection_operations_is_distributed_to_every_skill() {
        for skill in SKILLS {
            let operations = skill
                .files
                .iter()
                .find(|file| file.relative_path == "references/connection-operations.md")
                .unwrap_or_else(|| panic!("{} lacks connection-operations", skill.name));
            assert!(operations.contents.contains("Remote hosts over SSH"));
            assert!(operations.contents.contains("Quickfix and review lists"));
            assert!(operations.contents.contains("Review marks"));
            let skill_md = skill
                .files
                .iter()
                .find(|file| file.relative_path == "SKILL.md")
                .unwrap()
                .contents;
            assert!(
                skill_md.contains("references/connection-operations.md"),
                "{} SKILL.md must point to connection operations",
                skill.name
            );
        }
    }

    #[test]
    fn repair_async_and_plugin_state_references_follow_role_matrix() {
        for name in ["nvim-mcp", "nvim-debug", "nvim-config-fix"] {
            let skill = SKILLS.iter().find(|skill| skill.name == name).unwrap();
            let repair = skill
                .files
                .iter()
                .find(|file| file.relative_path == "references/authorized-repair.md")
                .unwrap_or_else(|| panic!("{name} lacks authorized-repair"));
            assert!(repair.contents.contains("nvim-config-fix"));
            let skill_md = skill
                .files
                .iter()
                .find(|file| file.relative_path == "SKILL.md")
                .unwrap()
                .contents;
            assert!(
                skill_md.contains("references/authorized-repair.md"),
                "{name} SKILL.md must point to authorized-repair"
            );
        }
        for name in ["nvim-mcp", "nvim-debug"] {
            let skill = SKILLS.iter().find(|skill| skill.name == name).unwrap();
            let async_guide = skill
                .files
                .iter()
                .find(|file| file.relative_path == "references/async-execution.md")
                .unwrap_or_else(|| panic!("{name} lacks async-execution"));
            assert!(async_guide.contents.contains("interaction-state.md"));
            let skill_md = skill
                .files
                .iter()
                .find(|file| file.relative_path == "SKILL.md")
                .unwrap()
                .contents;
            assert!(
                skill_md.contains("references/async-execution.md"),
                "{name} SKILL.md must point to async-execution"
            );
        }
        for skill in SKILLS {
            let has_async = skill
                .files
                .iter()
                .any(|file| file.relative_path == "references/async-execution.md");
            assert_eq!(
                has_async,
                matches!(skill.name, "nvim-mcp" | "nvim-debug"),
                "{} async-execution distribution",
                skill.name
            );
            let has_repair = skill
                .files
                .iter()
                .any(|file| file.relative_path == "references/authorized-repair.md");
            assert_eq!(
                has_repair,
                matches!(skill.name, "nvim-mcp" | "nvim-debug" | "nvim-config-fix"),
                "{} authorized-repair distribution",
                skill.name
            );
            let skill_md = skill
                .files
                .iter()
                .find(|file| file.relative_path == "SKILL.md")
                .unwrap()
                .contents;
            if skill.name == "nvim-config-fix" {
                assert!(!skill_md.contains("references/async-execution.md"));
                assert!(!skill_md.contains("references/interaction-state.md"));
            }
        }
        let debug = SKILLS
            .iter()
            .find(|skill| skill.name == "nvim-debug")
            .unwrap();
        let plugin_state = debug
            .files
            .iter()
            .find(|file| file.relative_path == "references/plugin-state.md")
            .expect("nvim-debug ships plugin-state");
        for needle in ["observed", "inferred", "unknown", "format", "timeout_ms"] {
            assert!(plugin_state.contents.contains(needle), "{needle}");
        }
    }

    #[test]
    fn static_diagnostic_loading_stays_below_baseline() {
        let debug = SKILLS
            .iter()
            .find(|skill| skill.name == "nvim-debug")
            .unwrap();
        let skill_md = debug
            .files
            .iter()
            .find(|file| file.relative_path == "SKILL.md")
            .unwrap();
        let lines = skill_md.contents.lines().count();
        assert!(
            (80..=120).contains(&lines),
            "nvim-debug SKILL.md has {lines} lines; expected 80-120"
        );
        let required = [
            "SKILL.md",
            "references/connection-safety.md",
            "references/symptoms.md",
            "references/plugin-state.md",
            "references/connection-operations.md",
        ];
        let total: usize = required
            .iter()
            .map(|path| {
                debug
                    .files
                    .iter()
                    .find(|file| file.relative_path == *path)
                    .unwrap_or_else(|| panic!("missing {path}"))
                    .contents
                    .len()
            })
            .sum();
        assert!(
            total < 36_423,
            "static diagnostic loading is {total} bytes; baseline is 36,423"
        );
    }

    #[test]
    fn required_skill_sections_are_present() {
        let config_fix = SKILLS
            .iter()
            .find(|skill| skill.name == "nvim-config-fix")
            .expect("nvim-config-fix");
        let text = config_fix
            .files
            .iter()
            .find(|file| file.relative_path == "SKILL.md")
            .unwrap()
            .contents;
        assert!(text.contains("不写入用户真实配置"));
        assert!(text.contains("输出 diff 建议"));
        for name in ["generate-safe-nvim-lua", "rewrite-unsafe-nvim-lua"] {
            let skill = SKILLS.iter().find(|skill| skill.name == name).unwrap();
            let text = skill
                .files
                .iter()
                .find(|file| file.relative_path == "SKILL.md")
                .unwrap()
                .contents;
            assert!(text.contains("# Scope"), "{name} lacks scope section");
            assert!(
                text.contains("confirm_trusted") && text.contains("trust_digest"),
                "{name} must require confirm_trusted and the matching trust_digest"
            );
            assert!(
                !text.contains("- `require(...)` for unknown modules\n"),
                "{name} still bans require unconditionally"
            );
        }
    }
}
